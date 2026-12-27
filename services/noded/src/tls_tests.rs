// SPDX-License-Identifier: MIT OR Apache-2.0
use bus::native_session::TransportIdentity;

#[tokio::test]
async fn absent_listen_preserves_hostname_bind_and_explicit_list_is_complete() {
    // Exercise the production binding path with an owned ephemeral port: no
    // drop/rebind window and no numeric parse can substitute for DNS binding.
    let mut listeners = super::bind_tcp_listeners("localhost:0", None, None)
        .await
        .unwrap();
    assert_eq!(listeners.len(), 1);
    let (listener, encrypted) = listeners.pop().unwrap();
    assert!(!encrypted);
    let address = listener.local_addr().unwrap();
    assert!(address.ip().is_loopback());
    assert_ne!(address.port(), 0);
    let client = tokio::net::TcpStream::connect(address).await.unwrap();
    let (_, remote) = listener.accept().await.unwrap();
    assert_eq!(remote, client.local_addr().unwrap());
    let listeners = super::bind_tcp_listeners("localhost:0", None, Some(listener))
        .await
        .unwrap();
    assert_eq!(listeners[0].0.local_addr().unwrap(), address);
    let explicit = [
        config::node::NodedListener {
            addr: "127.0.0.1:0".parse().unwrap(),
            tls: false,
        },
        config::node::NodedListener {
            addr: "127.0.0.1:0".parse().unwrap(),
            tls: true,
        },
    ];
    let listeners = super::bind_tcp_listeners("invalid legacy address", Some(&explicit), None)
        .await
        .unwrap();
    assert_eq!(listeners.len(), 2);
    assert!(!listeners[0].1);
    assert!(listeners[1].1);
    assert!(
        super::bind_tcp_listeners("invalid legacy address", Some(&[]), None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn legacy_posture_ignores_tls_listener_order_and_tls_only_has_no_mesh_bind() {
    let legacy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = legacy.local_addr().unwrap().port();
    let tls = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let mut listeners = vec![(legacy, false), (tls, true)];
    let before =
        super::legacy_listener_posture("ignored:0", true, &listeners, "127.0.0.1").unwrap();
    assert_eq!(before, (format!("127.0.0.1:{port}"), port, true));
    listeners.swap(0, 1);
    assert_eq!(
        super::legacy_listener_posture("ignored:0", true, &listeners, "127.0.0.1").unwrap(),
        before
    );
    listeners.pop();
    let (listen, port, mesh_bound) =
        super::legacy_listener_posture("127.0.0.1:4200", true, &listeners, "127.0.0.1").unwrap();
    assert_eq!((listen.as_str(), port, mesh_bound), ("", 0, false));
    assert_eq!(
        super::admission_effective(AdmissionMode::Enforce, mesh_bound, true),
        ("refuse-all", "non-mesh-bind")
    );
}

fn tls_credential(seed: u8) -> mesh::tls::Credential {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::temp_dir().join(format!("tls-seed-{:032x}", rand::random::<u128>()));
    std::fs::write(&path, [seed; 32]).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let credential = mesh::tls::Credential::new(mesh::tls::load_seed(&path).unwrap()).unwrap();
    std::fs::remove_file(path).unwrap();
    credential
}

async fn tls_brokers() -> (
    Vec<AppState>,
    Vec<PeerConfig>,
    Vec<tokio::task::JoinHandle<()>>,
) {
    tls_brokers_with_policy(None).await
}

async fn tls_brokers_with_policy(
    policy: Option<&std::path::Path>,
) -> (
    Vec<AppState>,
    Vec<PeerConfig>,
    Vec<tokio::task::JoinHandle<()>>,
) {
    use base64::Engine as _;
    let mut listeners = Vec::new();
    let mut peers = Vec::new();
    let credentials: Vec<_> = (1..=3).map(tls_credential).collect();
    for name in ["alpha", "beta", "gamma"] {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        peers.push(PeerConfig {
            name: name.into(),
            mesh_ip: address.ip(),
            noded_port: address.port(),
            transport: Some(mesh_trust::routing::EndpointTransport::Tls),
        });
        listeners.push(tcp);
    }
    let mut posture = reload_posture(
        1,
        peers
            .iter()
            .map(|p| active_route(&p.name, p.mesh_ip, p.noded_port))
            .collect(),
    );
    if let crate::authority::Posture::Verified(a) = &mut posture {
        for member in &mut a.routing_view {
            if let crate::authority::RoutingMember::ActiveBus { mesh_ip, noded_port, endpoints, .. } = member {
                *endpoints = Some(vec![mesh_trust::routing::Endpoint { addr: std::net::SocketAddr::new(*mesh_ip, *noded_port), transport: mesh_trust::routing::EndpointTransport::Tls }]);
            }
        }
        a.mesh = "example.test".into();
        for (i, peer) in peers.iter().enumerate() {
            let b64 = base64::engine::general_purpose::STANDARD;
            let d2 = ed25519_dalek::SigningKey::from_bytes(&[11 + i as u8; 32]);
            a.members_full.insert(peer.name.clone(), serde_json::json!({"name":peer.name,"status":"active","bus":true,
                "credentials":[{"kind":"d2","pubkey":b64.encode(d2.verifying_key().to_bytes()),"from_epoch":1},
                {"kind":"bus-tls","pubkey":b64.encode(mesh::tls::public_key(&credentials[i].certificate).unwrap()),"from_epoch":1}]}));
        }
    }
    let mut states = Vec::new();
    let mut tasks = Vec::new();
    for (i, (credential, tcp)) in credentials.into_iter().zip(listeners).enumerate() {
        let name = &peers[i].name;
        let mut state = reload_test_state(posture.clone(), peers.clone()).await;
        state.node_name = name.clone();
        if let Some(root) = policy {
            state.remote_identity_mode = AdmissionMode::Enforce;
            let store = super::allows::Store::open(&root.join(name), &[], |_| None).unwrap();
            state.remote_gate = Some(Arc::new(super::remote_gate::Gate::new(store, Default::default())));
        }
        state.d2_seed = Some(mesh::seed::D2Seed::new([11 + i as u8; 32]));
        state.frame_policy = AdmissionMode::Enforce;
        let mut authority = crate::routing::RoutingAuthority::new(
            posture.clone(),
            name,
            "127.0.0.1",
            peers[i].noded_port,
            &peers,
        );
        authority.select(true, config::node::LegacyTransport::Allow);
        let tls = Arc::new(mesh::TlsRuntime {
            credential,
            sessions: mesh::tls_limits::Sessions::new(8),
            source_rate: Arc::new(std::sync::Mutex::new(mesh::tls_limits::SourceRate::new(
                10, 20,
            ))),
            authority: Arc::new(std::sync::RwLock::new(authority.tls_keys.clone())),
        });
        let (incoming, _rx) = mpsc::unbounded_channel();
        state.mesh = Arc::new(MeshPeers::new(
            MeshConfig {
                node_name: name.clone(),
                peers: peers.clone(),
                d2_seed: state.d2_seed.clone(),
            },
            incoming,
        ));
        state.mesh.set_tls(tls.clone()).await;
        state.mesh.set_frame_enforce(true).await;
        state.mesh.set_advertise_delivery_identity(policy.is_some()).await;
        super::reconcile_transport_authority(&state.mesh, &authority).await;
        state.authority.store(Arc::new(authority));
        state.tls = Some(tls.clone());
        let listener = crate::tls_ingress::TlsListener::new(
            tcp,
            &tls,
            &Default::default(),
            state.tls_refusals.clone(),
        )
        .unwrap();
        let app = axum::Router::new()
            .route("/ws", axum::routing::get(super::tls_ws_handler))
            .with_state(state.clone());
        tasks.push(tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<crate::tls_ingress::TlsPeer>(),
            )
            .await
            .unwrap();
        }));
        states.push(state);
    }
    (states, peers, tasks)
}

#[tokio::test]
async fn remote_allow_defaults_to_live_tls_transport() {
    use bus::native_session::{AgentMarker, AssertedAccount, HexBytes, OriginAssertion, PeerContext, PeerIdentity};
    let root = std::env::temp_dir().join(format!("noded-tls-allow-{:032x}", rand::random::<u128>()));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let (states, peers, tasks) = tls_brokers_with_policy(Some(&root)).await;
    let claim = OriginAssertion {
        origin_node: "alpha".into(),
        broker_epoch: HexBytes([2; 16]),
        account: AssertedAccount { name: "fixture-account".into(), uid: 1000, name_resolved: true },
        session: None,
        agent: AgentMarker::Unclassified,
    };
    let message = BusMessage::new()
        .with_header("command", "noded.info")
        .with_header("to", "noded")
        .with_header("from", "probe.alpha.bus")
        .with_header("type", "request")
        .with_header(bus::native_session::ORIGIN_ASSERTION_HEADER, &claim.encode().unwrap());
    let call = || states[0].mesh.call_with_verdict(peers[1].clone(), message.clone());
    let denied = call().await.unwrap();
    assert_eq!(denied.message.rc(), Some(10));
    assert_eq!(denied.verdict.unwrap().unwrap().decision, bus::native_session::RemoteDecision::Refused);
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let operator = PeerContext {
        identity: PeerIdentity::UnixPeer { uid, pid: std::process::id() },
        transport: Some(TransportIdentity::LocalUnix { uid, gid, peer_pid: std::process::id() }),
        address: None,
    };
    let grant = serde_json::json!({
        "node":"alpha","account":"fixture-account","service":"noded","commands":["noded.info"]
    });
    let mut wrong = grant.clone();
    wrong["transport"] = "ws-d2".into();
    assert!(super::operator_allow_command(&states[1], &operator, "noded.allow.grant", &wrong.to_string()).await.0.is_ok());
    assert_eq!(call().await.unwrap().message.rc(), Some(10));
    let saved = super::operator_allow_command(&states[1], &operator, "noded.allow.grant", &grant.to_string()).await.0.unwrap();
    assert_eq!(saved["transport"],"tls");
    let accepted = call().await.unwrap();
    assert_eq!(accepted.message.rc(), Some(0));
    assert_eq!(accepted.verdict.unwrap().unwrap().allow.as_deref(), saved["id"].as_str());
    for task in tasks {
        task.abort();
    }
}

async fn tls_ping(state: &AppState, peer: &PeerConfig) {
    let reply = tokio::time::timeout(
        Duration::from_secs(3),
        state.mesh.call(
            peer.clone(),
            BusMessage::new()
                .with_header("command", "noded.ping")
                .with_header("to", "noded")
                .with_header("from", &format!("probe.{}.bus", state.node_name)),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(reply.rc(), Some(0));
}

async fn tls_info(state: &AppState) -> serde_json::Value {
    let (tx, mut rx) = mpsc::channel(2);
    super::handle_noded_command(
        &BusMessage::new()
            .with_header("command", "noded.info")
            .with_header("from", "probe")
            .with_header("id", "info"),
        &tx,
        state,
        &mut None,
        "info-probe",
        &state.peer_context,
        &mut crate::observe::Outcome::BrokerHandled,
    )
    .await;
    let reply = bus::wire::parse(&rx.recv().await.unwrap()).unwrap();
    serde_json::from_str(&reply.body).unwrap()
}

#[tokio::test]
async fn directed_events_deliver_one_frame_per_reader_without_replies() {
    let (states, _, mut tasks) = tls_brokers().await;
    // Pin the sender to real Unix ingress so enforce mode allows mesh egress.
    let root = std::path::PathBuf::from(format!("/tmp/noded-events-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&root).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let mut urls = Vec::new();
    for state in &states[..2] {
        let path = root.join(&state.node_name);
        let (listener, guard) = crate::native_ingress::bind(&path).await.unwrap();
        urls.push(format!("unix://{}", path.display()));
        let app = axum::Router::new()
            .route("/ws", axum::routing::get(super::unix_ws_handler))
            .with_state(state.clone());
        tasks.push(tokio::spawn(async move {
            let _guard = guard;
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<crate::native_ingress::UnixPeer>(),
            )
            .await
            .unwrap();
        }));
    }
    let (mut sender, mut replies) = raw_connect(&urls[0]).await;
    raw_register(&mut sender, &mut replies, "writer").await;
    let mut readers = Vec::new();
    for (node, name, address) in [
        (0, "first", "first"),
        (0, "second", "second"),
        (1, "third", "third.beta.bus"),
    ] {
        let (mut sink, mut stream) = raw_connect(&urls[node]).await;
        raw_register(&mut sink, &mut stream, name).await;
        readers.push((address, sink, stream));
    }
    async fn frame(stream: &mut (impl StreamExt<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin)) -> BusMessage {
        let frame = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .expect("delivery timeout")
            .expect("socket closed")
            .expect("WebSocket frame");
        let WsMessage::Text(text) = frame else {
            panic!("expected a Bus frame, got {frame:?}");
        };
        bus_mod::parse(&text).unwrap()
    }
    for (address, _, _) in &readers {
        let mut event = BusMessage::new()
            .with_header("type", "event")
            .with_header("command", "article.changed")
            .with_header("to", address)
            .with_body(r#"{"id":42}"#);
        if *address == "third.beta.bus" {
            event.set("id", "legacy-event-id");
        }
        sender.send(WsMessage::Text(event.to_wire().into())).await.unwrap();
    }
    for (address, sink, stream) in &mut readers {
        let event = frame(stream).await;
        assert_eq!(event.message_type(), Some("event"));
        assert_eq!(event.command_name(), Some("article.changed"));
        assert_eq!(event.get("id"), None, "event acquired a correlation ID");
        assert_eq!(event.body, r#"{"id":42}"#);
        // An old reader answers the event as if it were a command.
        let return_address = if *address == "third.beta.bus" {
            "writer.alpha.bus"
        } else {
            "writer"
        };
        let mut reply = BusMessage::new()
            .with_header("command", event.command_name().unwrap())
            .with_header("to", return_address)
            .with_header("rc", "0");
        if *address != "second" {
            reply.set("type", "response");
        }
        sink.send(WsMessage::Text(reply.to_wire().into())).await.unwrap();
    }
    // Missing local and remote recipients must also leave the sender silent.
    for address in ["missing", "missing.beta.bus"] {
        let event = BusMessage::new()
            .with_header("type", "event")
            .with_header("command", "article.changed")
            .with_header("to", address);
        sender.send(WsMessage::Text(event.to_wire().into())).await.unwrap();
    }
    for (address, sink, stream) in &mut readers {
        let request = BusMessage::new()
            .with_header("type", "request")
            .with_header("command", "article.read")
            .with_header("to", address)
            .with_header("id", "read-42");
        sender.send(WsMessage::Text(request.to_wire().into())).await.unwrap();
        let received = frame(stream).await;
        assert_eq!(received.command_name(), Some("article.read"));
        assert_eq!(received.message_type(), Some("request"));
        let response = BusMessage::new()
            .with_header("type", "response")
            .with_header("command", "article.read")
            .with_header("id", received.get("id").unwrap())
            .with_header("rc", "0")
            .with_body("answer");
        sink.send(WsMessage::Text(response.to_wire().into())).await.unwrap();
        let reply = frame(&mut replies).await;
        assert_eq!(reply.message_type(), Some("response"));
        assert_eq!(reply.get("id"), Some("read-42"));
        assert_eq!(reply.body, "answer");
    }
    for (address, sink, stream) in &mut readers[..2] {
        let subscribe = BusMessage::new()
            .with_header("command", "topic.subscribe")
            .with_header("name", "articles")
            .with_header("id", address);
        assert_eq!(raw_call(sink, stream, subscribe, address).await.rc(), Some(0));
    }
    let topic_event = BusMessage::new()
        .with_header("type", "event")
        .with_header("id", "old-topic-event")
        .with_header("command", "article.changed")
        .with_body(r#"{"id":43}"#);
    let publish = BusMessage::new()
        .with_header("command", "topic.publish")
        .with_header("id", "publish")
        .with_header("name", "articles")
        .with_body(&topic_event.to_wire());
    sender.send(WsMessage::Text(publish.to_wire().into())).await.unwrap();
    // The publish itself is an RPC. The two inner event deliveries have no replies.
    let receipt = frame(&mut replies).await;
    assert_eq!(receipt.get("id"), Some("publish"));
    assert_eq!(receipt.rc(), Some(0));
    for (_, _, stream) in &mut readers[..2] {
        let event = frame(stream).await;
        assert_eq!(event.message_type(), Some("event"));
        assert_eq!(event.command_name(), Some("article.changed"));
        assert_eq!(event.get("topic"), Some("articles"));
        assert_eq!(event.get("id"), None);
        assert_eq!(event.body, r#"{"id":43}"#);
    }
    for (target, command) in [
        ("noded", "noded.ping"),
        ("alpha.bus", "noded.ping"),
        ("noded.beta.bus", "noded.ping"),
        ("beta.bus", "noded.ping"),
        ("noded", "noded.session.open"),
    ] {
        let event = BusMessage::new()
            .with_header("type", "event")
            .with_header("command", command)
            .with_header("to", target);
        sender.send(WsMessage::Text(event.to_wire().into())).await.unwrap();
        let refusal = frame(&mut replies).await;
        assert_eq!(refusal.message_type(), Some("response"));
        assert_eq!(refusal.get("id"), None);
        assert_eq!(refusal.rc(), Some(10));
        assert_eq!(refusal.get("error_code"), Some("REQUEST_REQUIRED"));
        assert!(refusal.error_message().contains("Broker commands require send"));
    }
    for stream in readers.iter_mut().map(|(_, _, stream)| stream).chain([&mut replies]) {
        assert!(tokio::time::timeout(Duration::from_millis(100), stream.next()).await.is_err());
    }
    println!("directed event frames: local=2, remote=1, command frames from legacy replies=0; request replies: local=2, remote=1; topic events=2, topic event replies=0");
    for task in tasks {
        task.abort();
    }
}

#[tokio::test]
async fn tls_brokers_prove_both_directions_and_revoke_either_exact_key_only() {
    for revoked in [None, Some("d2"), Some("bus-tls")] {
        let (states, peers, tasks) = tls_brokers().await;
        for other in 1..3 {
            tls_ping(&states[0], &peers[other]).await;
            tls_ping(&states[other], &peers[0]).await;
            let context = states[0]
                .mesh
                .peer_context(&peers[other].name)
                .await
                .unwrap();
            let Some(TransportIdentity::MeshTls {
                member,
                tls_key,
                d2_key,
                ..
            }) = &context.transport
            else {
                panic!("typed TLS context")
            };
            assert_eq!(member, &peers[other].name);
            assert_ne!(tls_key, d2_key);
            assert_eq!(context.mesh_peer().unwrap(), (member.as_str(), d2_key));
        }
        assert_eq!(states[0].live_sessions.read().await.len(), 2);
        let info = tls_info(&states[0]).await;
        assert_eq!(info["mesh_addr"], info["wg_ip"]);
        assert_eq!(info["meta"]["tls_sessions_per_member"]["beta"], 2);
        assert_eq!(info["meta"]["tls_inbound"]["outcomes"]["admitted"], 2);
        assert!(
            info["meta"]["tls_dial"]["outcomes"]["admitted"]
                .as_u64()
                .unwrap()
                >= 2
        );
        assert!(info["meta"]["reload_to_drop_ms"].is_null());
        // D2-only reconciliation preserves the current TLS authority.
        let authority = states[0].authority.load_full();
        let report = states[0]
            .mesh
            .reconcile_identity(
                authority.routes.desired_endpoints(),
                authority.revision(),
                authority.keys.clone(),
                "example.test".into(),
            )
            .await;
        assert_eq!(report.connections_retained, 2);
        assert!(report.connections_retired.is_empty());
        states[0]
            .mesh
            .reconcile_endpoints(authority.routes.desired_endpoints(), authority.revision())
            .await;
        // Endpoint-only reconciliation clears both authorities symmetrically.
        // Install the accepted security snapshot again before sending frames.
        super::reconcile_transport_authority(&states[0].mesh, &authority).await;
        for peer in &peers[1..] {
            assert!(states[0].mesh.peer_context(&peer.name).await.is_some());
            tls_ping(&states[0], peer).await;
        }
        let beta_context = states[0].mesh.peer_context("beta").await.unwrap();
        let mut next = states[0].authority.load().posture.clone();
        if let crate::authority::Posture::Verified(a) = &mut next {
            a.epoch += 1;
            if let Some(kind) = revoked {
                for key in a.members_full.get_mut("beta").unwrap()["credentials"]
                    .as_array_mut()
                    .unwrap()
                {
                    if key["kind"] == kind {
                        key["until_epoch"] = serde_json::json!(a.epoch);
                    }
                }
            }
        }
        super::apply_observed_inventory_reload(&states[0], next).await;
        assert!(states[0].reload_to_drop_ms.lock().unwrap().is_some());
        assert!(tls_info(&states[0]).await["meta"]["reload_to_drop_ms"].is_u64());
        assert_eq!(
            states[0].mesh.peer_context("beta").await.is_some(),
            revoked.is_none()
        );
        assert!(states[0].mesh.peer_context("gamma").await.is_some());
        let live = states[0].live_sessions.read().await;
        assert_eq!(live.len(), if revoked.is_some() { 1 } else { 2 });
        assert!(
            live.values()
                .all(|s| matches!(s.transport, Some(TransportIdentity::MeshTls { .. })))
        );
        let snapshot = states[0].authority.load_full();
        assert_eq!(
            mesh_trust::identity::link_refusal(&beta_context, &snapshot.keys, &snapshot.tls_keys),
            revoked.map(|kind| if kind == "d2" {
                "d2-key-revoked"
            } else {
                "tls-key-revoked"
            })
        );
        for s in live.values() {
            if let Some(TransportIdentity::MeshTls { tls_key, .. }) = &s.transport {
                let member = states[0]
                    .tls
                    .as_ref()
                    .unwrap()
                    .authority
                    .read()
                    .unwrap()
                    .member_for(tls_key)
                    .unwrap();
                assert_eq!(member.epoch, snapshot.keys.epoch());
                assert_eq!(
                    member.revision,
                    snapshot.tls_keys.member_for(tls_key).unwrap().revision
                );
            }
        }
        drop(live);
        tls_ping(&states[0], &peers[2]).await;
        for task in tasks {
            task.abort();
        }
    }
}

#[tokio::test]
async fn tls_pin_failure_refuses_a_different_signed_member() {
    let (states, peers, tasks) = tls_brokers().await;
    let mut wrong = peers[1].clone();
    wrong.name = "gamma".into();
    let snapshot = states[0].authority.load_full();
    states[0]
        .mesh
        .reconcile_security(
            std::collections::HashMap::from([("gamma".into(), wrong.noded_addr())]),
            snapshot.revision(),
            snapshot.keys.clone(),
            "example.test".into(),
            snapshot.tls_keys.clone(),
        )
        .await;
    let before = mesh::tls::DIAL_REFUSALS.total();
    assert!(
        states[0]
            .mesh
            .send(wrong, BusMessage::empty())
            .await
            .is_err()
    );
    assert!(mesh::tls::DIAL_REFUSALS.total() > before);
    for task in tasks {
        task.abort();
    }
}

#[test]
fn legacy_refuse_counts_exactly_five_peer_refusals() {
    if log_capture_subprocess("legacy_refuse_counts_exactly_five_peer_refusals") { return; }
    let view = (1..=6).map(|i| active_route(&format!("node{i}"), format!("192.0.2.{i}").parse().unwrap(), 4200)).collect();
    let mut authority = crate::routing::RoutingAuthority::new(reload_posture(27, view), "node1", "192.0.2.1", 4200, &[]);
    authority.select(false, config::node::LegacyTransport::Refuse);
    assert!(authority.routes.desired_endpoints().is_empty());
    assert_eq!(mesh::tls::DIAL_REFUSALS.snapshot()["classes"]["legacy-refused"], 5);
}

#[tokio::test]
async fn signed_selection_retries_tls_in_order_without_legacy_fallback() {
    use mesh_trust::routing::{Endpoint, EndpointTransport::{Tls, WsWg}};
    let (states, peers, tasks) = tls_brokers().await;
    let failed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let failed_addr = failed.local_addr().unwrap();
    let legacy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let legacy_addr = legacy.local_addr().unwrap();
    let failure = tokio::spawn(async move {
        let (mut tcp, _) = failed.accept().await.unwrap();
        use tokio::io::AsyncWriteExt;
        tcp.write_all(b"not a TLS handshake").await.unwrap();
    });
    let mut posture = states[0].authority.load().posture.clone();
    if let crate::authority::Posture::Verified(a) = &mut posture {
        a.epoch += 1;
        for member in &mut a.routing_view {
            if let crate::authority::RoutingMember::ActiveBus { name, endpoints, .. } = member
                && name == "beta" {
                *endpoints = Some(vec![Endpoint { addr: failed_addr, transport: Tls }, Endpoint { addr: peers[1].noded_addr(), transport: Tls }, Endpoint { addr: legacy_addr, transport: WsWg }]);
            }
        }
    }
    super::apply_observed_inventory_reload(&states[0], posture).await;
    let selected = states[0].authority.load().routes.resolve("beta").unwrap().into_peer();
    assert_eq!(selected.noded_addr(), failed_addr);
    assert_eq!(selected.transport, Some(Tls));
    tls_ping(&states[0], &selected).await;
    tokio::time::timeout(Duration::from_secs(1), failure).await.unwrap().unwrap();
    // Removing the working alternate must retire the connection even though
    // its first-choice address is unchanged. All remaining TLS attempts fail.
    let mut posture = states[0].authority.load().posture.clone();
    if let crate::authority::Posture::Verified(a) = &mut posture {
        a.epoch += 1;
        for member in &mut a.routing_view {
            if let crate::authority::RoutingMember::ActiveBus { name, endpoints, .. } = member
                && name == "beta" {
                *endpoints = Some(vec![Endpoint { addr: failed_addr, transport: Tls }, Endpoint { addr: legacy_addr, transport: WsWg }]);
            }
        }
    }
    super::apply_observed_inventory_reload(&states[0], posture).await;
    assert!(states[0].mesh.peer_context("beta").await.is_none());
    assert!(states[0].mesh.send(selected, BusMessage::empty()).await.is_err());
    assert!(tokio::time::timeout(Duration::from_millis(100), legacy.accept()).await.is_err());
    for task in tasks { task.abort(); }
}

#[tokio::test]
async fn failed_alternate_tls_dial_is_attributed_to_its_actual_address() {
    if log_capture_subprocess("failed_alternate_tls_dial_is_attributed_to_its_actual_address") { return; }
    use tracing_subscriber::{Layer, layer::Context, prelude::*};
    struct Peers(Arc<StdMutex<Vec<String>>>);
    impl<S: tracing::Subscriber> Layer<S> for Peers {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            struct Visitor<'a>(&'a mut Vec<String>);
            impl tracing::field::Visit for Visitor<'_> {
                fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                    if field.name() == "peer" { self.0.push(format!("{value:?}")); }
                }
            }
            if *event.metadata().level() == tracing::Level::WARN {
                event.record(&mut Visitor(&mut self.0.lock().unwrap()));
            }
        }
    }
    let captured = Arc::new(StdMutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Peers(captured.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
    let (states, _, tasks) = tls_brokers().await;
    let mut endpoints = Vec::new();
    let mut servers = Vec::new();
    for host in ["127.0.0.42:0", "127.0.0.43:0"] {
        let tcp = tokio::net::TcpListener::bind(host).await.unwrap();
        endpoints.push(mesh_trust::routing::Endpoint { addr: tcp.local_addr().unwrap(), transport: mesh_trust::routing::EndpointTransport::Tls });
        servers.push(tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let (mut tcp, _) = tcp.accept().await.unwrap();
            tcp.write_all(b"invalid TLS").await.unwrap();
        }));
    }
    let snapshot = states[0].authority.load_full();
    let peer = PeerConfig { name: "beta".into(), mesh_ip: endpoints[0].addr.ip(), noded_port: endpoints[0].addr.port(), transport: Some(mesh_trust::routing::EndpointTransport::Tls) };
    states[0].mesh.reconcile_selected(vec![(peer.clone(), endpoints.clone())], snapshot.revision(), Some((snapshot.keys.clone(), "example.test".into())), snapshot.tls_keys.clone()).await;
    assert!(states[0].mesh.send(peer, BusMessage::empty()).await.is_err());
    for server in servers { server.await.unwrap(); }
    let lines = captured.lock().unwrap();
    for endpoint in endpoints { assert!(lines.iter().any(|line| line == &endpoint.addr.to_string()), "{lines:?}"); }
    for task in tasks { task.abort(); }
}

#[tokio::test]
async fn signed_reload_changes_plain_link_to_tls_and_dropped_legacy_cannot_redial() {
    use mesh_trust::routing::{Endpoint, EndpointTransport::{Tls, WsWg}};
    use futures_util::StreamExt;
    let (states, peers, tasks) = tls_brokers().await;
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = tcp.local_addr().unwrap();
    let legacy = tokio::spawn(async move {
        loop {
            let (tcp, _) = tcp.accept().await.unwrap();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                while ws.next().await.is_some() {}
            });
        }
    });
    let update = |mut posture: crate::authority::Posture, endpoints: Vec<Endpoint>| {
        if let crate::authority::Posture::Verified(a) = &mut posture {
            a.epoch += 1;
            for member in &mut a.routing_view {
                if let crate::authority::RoutingMember::ActiveBus { name, endpoints: listed, .. } = member
                    && name == "beta" { *listed = Some(endpoints.clone()); }
            }
        }
        posture
    };
    states[0].mesh.set_frame_enforce(false).await;
    let plain = Endpoint { addr: address, transport: WsWg };
    let tls = Endpoint { addr: peers[1].noded_addr(), transport: Tls };
    let posture = update(states[0].authority.load().posture.clone(), vec![plain.clone()]);
    super::apply_observed_inventory_reload(&states[0], posture).await;
    let old = states[0].authority.load().routes.resolve("beta").unwrap().into_peer();
    states[0].mesh.send(old.clone(), BusMessage::empty()).await.unwrap();
    assert!(states[0].mesh.peer_context("beta").await.is_some());
    let posture = update(states[0].authority.load().posture.clone(), vec![tls.clone(), plain.clone()]);
    super::apply_observed_inventory_reload(&states[0], posture).await;
    assert!(states[0].mesh.peer_context("beta").await.is_none());
    assert!(states[0].mesh.send(old, BusMessage::empty()).await.is_err());
    let chosen = states[0].authority.load().routes.resolve("beta").unwrap().into_peer();
    assert_eq!(chosen.transport, Some(Tls));
    tls_ping(&states[0], &chosen).await;

    let posture = update(states[0].authority.load().posture.clone(), vec![plain]);
    let state = reload_test_state(posture, peers.clone()).await;
    super::apply_observed_inventory_reload(&state, state.authority.load().posture.clone()).await;
    let old = state.authority.load().routes.resolve("beta").unwrap().into_peer();
    state.mesh.send(old.clone(), BusMessage::empty()).await.unwrap();
    let posture = update(state.authority.load().posture.clone(), vec![tls]);
    super::apply_observed_inventory_reload(&state, posture).await;
    assert!(state.authority.load().routes.resolve("beta").is_none());
    assert!(state.mesh.peer_context("beta").await.is_none());
    assert!(state.mesh.send(old, BusMessage::empty()).await.is_err());
    legacy.abort();
    for task in tasks { task.abort(); }
}

#[tokio::test]
async fn tls_socket_closes_for_a_valid_d2_proof_naming_another_member() {
    let (states, peers, tasks) = tls_brokers().await;
    let (incoming, _rx) = mpsc::unbounded_channel();
    // TLS authenticates alpha, but this independently valid D2 prover is gamma.
    let impostor = MeshPeers::new(
        MeshConfig {
            node_name: "gamma".into(),
            peers: vec![peers[1].clone()],
            d2_seed: Some(mesh::seed::D2Seed::new([13; 32])),
        },
        incoming,
    );
    impostor.set_tls(states[0].tls.clone().unwrap()).await;
    super::reconcile_transport_authority(&impostor, &states[0].authority.load_full()).await;
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        impostor.send(peers[1].clone(), BusMessage::empty()),
    )
    .await
    .unwrap();
    assert!(result.is_err());
    assert!(impostor.peer_context("beta").await.is_none());
    assert!(states[1].live_sessions.read().await.is_empty());
    assert!(!states[1].registry.read().await.contains_key("bridge-gamma"));
    for task in tasks {
        task.abort();
    }
}

#[tokio::test]
async fn tls_enabled_broker_still_accepts_a_legacy_websocket() {
    let (states, _, tasks) = tls_brokers().await;
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/ws", tcp.local_addr().unwrap());
    let app = axum::Router::new()
        .route("/ws", axum::routing::get(super::ws_handler))
        .with_state(states[0].clone());
    let legacy = tokio::spawn(async move {
        axum::serve(
            tcp,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws.close(None).await.unwrap();
    legacy.abort();
    for task in tasks {
        task.abort();
    }
}

#[test]
fn tls_refusal_logs_once_per_peer_and_class_and_counts_every_attempt() {
    if log_capture_subprocess("tls_refusal_logs_once_per_peer_and_class_and_counts_every_attempt") {
        return;
    }
    #[derive(Clone)]
    struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let capture = Capture(Default::default());
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let refusals = mesh::tls::Refusals::default();
    for port in 1..=1000 {
        refusals.record(
            std::net::SocketAddr::from(([192, 0, 2, 1], port)),
            "timeout",
        );
    }
    assert_eq!(refusals.total(), 1000);
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");
    for (peer, class) in [
        ("192.0.2.1:4200", "protocol-or-key"),
        ("192.0.2.2:4200", "timeout"),
    ] {
        for _ in 0..10 {
            refusals.record(peer.parse().unwrap(), class);
        }
    }
    assert_eq!(refusals.total(), 1020);
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert_eq!(log.lines().count(), 3, "{log}");
}

#[tokio::test]
async fn tls_startup_requires_inventory_seed_mode_and_current_own_key() {
    use std::os::unix::fs::PermissionsExt;
    let (states, _, tasks) = tls_brokers().await;
    let path = std::env::temp_dir().join(format!("tls-startup-{:032x}", rand::random::<u128>()));
    let settings = config::node::NodedTls {
        key: path.to_str().unwrap().into(),
        ..Default::default()
    };
    let posture = states[0].authority.load().posture.clone();
    assert!(crate::tls_ingress::prepare(&posture, "alpha", &settings).is_err());
    std::fs::write(&path, [1; 32]).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(crate::tls_ingress::prepare(&posture, "alpha", &settings).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(crate::tls_ingress::prepare(&posture, "alpha", &settings).is_ok());
    assert!(crate::tls_ingress::prepare(&posture, "beta", &settings).is_err());
    assert!(
        crate::tls_ingress::prepare(
            &crate::authority::Posture::Unverified {
                reason: "fixture".into()
            },
            "alpha",
            &settings
        )
        .is_err()
    );
    std::fs::remove_file(path).unwrap();
    for task in tasks {
        task.abort();
    }
}

#[test]
fn outbound_only_tls_startup_refuses_zero_shared_limits() {
    use base64::Engine as _;
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::temp_dir().join(format!("tls-limits-{:032x}", rand::random::<u128>()));
    std::fs::write(&path, [1; 32]).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let credential = mesh::tls::Credential::new(mesh::tls::load_seed(&path).unwrap()).unwrap();
    let mut posture = reload_posture(
        1,
        vec![active_route("alpha", "127.0.0.1".parse().unwrap(), 4200)],
    );
    if let crate::authority::Posture::Verified(a) = &mut posture {
        a.members_full.insert(
            "alpha".into(),
            serde_json::json!({
                "name": "alpha", "status": "active", "bus": true,
                "credentials": [{"kind": "bus-tls", "from_epoch": 1,
                    "pubkey": base64::engine::general_purpose::STANDARD.encode(
                        mesh::tls::public_key(&credential.certificate).unwrap())}]
            }),
        );
    }
    let settings = config::node::NodedTls {
        key: path.to_str().unwrap().into(),
        ..Default::default()
    };
    // Outbound TLS startup prepares the runtime without constructing a
    // TlsListener. Valid credentials must not hide invalid shared limits.
    assert!(crate::tls_ingress::prepare(&posture, "alpha", &settings).is_ok());
    for field in [
        "per_source_rate",
        "per_source_burst",
        "max_sessions_per_member",
    ] {
        let mut invalid = settings.clone();
        match field {
            "per_source_rate" => invalid.per_source_rate = 0,
            "per_source_burst" => invalid.per_source_burst = 0,
            "max_sessions_per_member" => invalid.max_sessions_per_member = 0,
            _ => unreachable!(),
        }
        let error = crate::tls_ingress::prepare(&posture, "alpha", &invalid)
            .err()
            .expect("outbound-only startup must reject zero limits");
        assert_eq!(
            error.to_string(),
            "TLS rate, burst and session cap must be positive",
            "{field}"
        );
    }
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn tls_d2_binding_refuses_zero_relay_and_another_member() {
    let (states, peers, tasks) = tls_brokers().await;
    let mut verifier = states[0].clone();
    let member = verifier
        .tls
        .as_ref()
        .unwrap()
        .authority
        .read()
        .unwrap()
        .member_for(
            &mesh::tls::public_key(&states[1].tls.as_ref().unwrap().credential.certificate)
                .unwrap(),
        )
        .unwrap();
    verifier.tls_peer = Some(crate::tls_ingress::TlsPeer {
        address: peers[1].noded_addr(),
        member,
        binding: [7; 32],
    });
    for (binding, node, seed, accepted) in [
        ([0; 32], "beta", 12, false),
        ([8; 32], "beta", 12, false),
        ([7; 32], "gamma", 13, false),
        ([7; 32], "beta", 12, true),
    ] {
        let issued = verifier
            .challenge_table
            .issue(1, "example.test", "alpha")
            .await
            .unwrap();
        let challenge = BusMessage::new()
            .with_header("id", &issued.id)
            .with_body(&issued.body);
        let (wire, _) = mesh::build_bound_admit_response(
            &challenge,
            node,
            &Some(mesh::seed::D2Seed::new([seed; 32])),
            "alpha",
            "example.test",
            1,
            &binding,
            false,
        )
        .unwrap();
        let outcome = super::process_admit_response(
            &verifier,
            &bus_mod::parse(&wire).unwrap(),
            "tls",
            "127.0.0.1",
            Some(&issued.id),
        )
        .await;
        assert_eq!(
            matches!(outcome, Some(super::AdmitOutcome::Admit(..))),
            accepted
        );
        let snapshot = verifier.authority.load_full();
        let response: serde_json::Value =
            serde_json::from_str(&bus_mod::parse(&wire).unwrap().body).unwrap();
        let challenge: serde_json::Value = serde_json::from_str(&issued.body).unwrap();
        assert_eq!(
            snapshot
                .keys
                .authenticate_bound_response(&challenge, &response, "beta", Some(&[7; 32]))
                .is_some(),
            accepted
        );
    }
    for task in tasks {
        task.abort();
    }
}

#[tokio::test]
async fn explicit_port_zero_uses_matching_prebound_listener() {
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let actual = tcp.local_addr().unwrap();
    let configured = [config::node::NodedListener {
        addr: "127.0.0.1:0".parse().unwrap(),
        tls: true,
    }];
    let bound = super::bind_tcp_listeners("127.0.0.1:0", Some(&configured), Some(tcp))
        .await
        .unwrap();
    assert_eq!(bound.len(), 1);
    assert_eq!(bound[0].0.local_addr().unwrap(), actual);
    assert!(bound[0].1);
    assert!(!super::prebound_matches(
        Some(actual),
        Some("192.0.2.1:0".parse().unwrap())
    ));
    assert!(!super::prebound_matches(None, None));
}

#[test]
fn legacy_node_config_warns_once_and_new_name_loads() {
    if log_capture_subprocess("legacy_node_config_warns_once_and_new_name_loads") {
        return;
    }
    #[derive(Clone, Default)]
    struct Capture(Arc<StdMutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let path = std::env::temp_dir().join(format!(
        "pr4c-node-{:032x}.conf.mix",
        rand::random::<u128>()
    ));
    for key in ["wg_ip", "wg_ip", "mesh_addr"] {
        std::fs::write(&path, format!("{key}: '192.0.2.1'\n")).unwrap();
        assert_eq!(
            config::node::load_from(&path).unwrap().mesh_addr,
            "192.0.2.1"
        );
    }
    std::fs::write(&path, "wg_ip: '192.0.2.1'\nmesh_addr: '192.0.2.1'\n").unwrap();
    assert!(config::node::load_from(&path).is_err());
    std::fs::remove_file(path).unwrap();
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert_eq!(
        log.matches("wg_ip is deprecated; use mesh_addr").count(),
        1,
        "{log}"
    );
}

#[tokio::test]
async fn tls_dial_timeout_is_counted_and_coalesced() {
    if log_capture_subprocess("tls_dial_timeout_is_counted_and_coalesced") {
        return;
    }
    #[derive(Clone, Default)]
    struct Capture(Arc<StdMutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let (states, peers, tasks) = tls_brokers().await;
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut peer = peers[1].clone();
    peer.noded_port = tcp.local_addr().unwrap().port();
    peer.transport = Some(mesh_trust::routing::EndpointTransport::Tls);
    let hold = tokio::spawn(async move {
        let mut sockets = Vec::new();
        loop {
            sockets.push(tcp.accept().await.unwrap().0);
        }
    });
    let authority = states[0].authority.load_full();
    states[0]
        .mesh
        .reconcile_security(
            std::collections::HashMap::from([(peer.name.clone(), peer.noded_addr())]),
            authority.revision(),
            authority.keys.clone(),
            "example.test".into(),
            authority.tls_keys.clone(),
        )
        .await;
    for _ in 0..2 {
        let result = states[0]
            .mesh
            .call(
                peer.clone(),
                BusMessage::new()
                    .with_header("command", "noded.ping")
                    .with_header("to", "noded"),
            )
            .await;
        assert!(result.unwrap_err().to_string().contains("timed out"));
    }
    let info = tls_info(&states[0]).await;
    assert_eq!(info["meta"]["tls_dial"]["classes"]["timeout"], 2);
    assert_eq!(info["meta"]["tls_dial"]["outcomes"]["timeout"], 2);
    assert_eq!(info["meta"]["tls_refusals"], 2);
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("TLS attempt: timeout"))
            .count(),
        1,
        "{log}"
    );
    hold.abort();
    for task in tasks {
        task.abort();
    }
}

#[tokio::test]
async fn tls_rate_limit_precedes_handshake_and_isolates_source_addresses() {
    use tokio::io::AsyncReadExt;
    let (states, _, tasks) = tls_brokers().await;
    let runtime = states[0].tls.as_ref().unwrap();
    *runtime.source_rate.lock().unwrap() = mesh::tls_limits::SourceRate::new(1, 1);
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let refusals = Arc::new(mesh::tls::Refusals::default());
    let _listener =
        crate::tls_ingress::TlsListener::new(tcp, runtime, &Default::default(), refusals.clone())
            .unwrap();
    let _first = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut excess = tokio::net::TcpStream::connect(addr).await.unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_millis(500), excess.read(&mut [0; 1])).await,
        Ok(Ok(0)) | Ok(Err(_))
    ));
    assert_eq!(refusals.snapshot()["classes"]["rate-limited"], 1);
    assert!(refusals.snapshot()["classes"].get("timeout").is_none());
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.2:0".parse().unwrap()).unwrap();
    let mut other = socket.connect(addr).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), other.read(&mut [0; 1]))
            .await
            .is_err()
    );
    assert_eq!(refusals.total(), 1);
    for task in tasks {
        task.abort();
    }
}

#[tokio::test]
async fn tls_member_session_cap_releases_with_transport_and_isolates_members() {
    use tokio::io::AsyncReadExt;
    let (states, _, tasks) = tls_brokers().await;
    let runtime = mesh::TlsRuntime {
        credential: tls_credential(1),
        authority: states[0].tls.as_ref().unwrap().authority.clone(),
        sessions: mesh::tls_limits::Sessions::new(1),
        source_rate: Arc::new(std::sync::Mutex::new(mesh::tls_limits::SourceRate::new(
            10, 20,
        ))),
    };
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let refusals = Arc::new(mesh::tls::Refusals::default());
    let _listener =
        crate::tls_ingress::TlsListener::new(tcp, &runtime, &Default::default(), refusals.clone())
            .unwrap();
    let mut clients = Vec::new();
    for seed in [2, 2, 3] {
        let credential = tls_credential(seed);
        let config = credential
            .client_config(runtime.authority.clone(), "alpha".into())
            .unwrap();
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut client = tokio_rustls::TlsConnector::from(config)
            .connect(
                tokio_rustls::rustls::pki_types::ServerName::try_from("bus.example.test").unwrap(),
                tcp,
            )
            .await
            .unwrap();
        if seed == 2 && !clients.is_empty() {
            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(1), client.read(&mut [0; 1])).await,
                Ok(Ok(0)) | Ok(Err(_))
            ));
        } else {
            clients.push(client);
        }
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while refusals.snapshot()["outcomes"]["admitted"] != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(refusals.snapshot()["classes"]["session-cap"], 1);
    assert_eq!(runtime.sessions.snapshot()["beta"], 1);
    assert_eq!(runtime.sessions.snapshot()["gamma"], 1);
    drop(_listener); // queued accepted transports own their leases too
    assert!(runtime.sessions.snapshot().is_empty());
    for task in tasks {
        task.abort();
    }
}

#[tokio::test]
async fn tls_handshake_timeout_queue_and_refusals() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (states, peers, tasks) = tls_brokers().await;
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = tcp.local_addr().unwrap();
    let runtime = states[0].tls.as_ref().unwrap();
    let refusals = Arc::new(mesh::tls::Refusals::default());
    let listener = crate::tls_ingress::TlsListener::new(
        tcp,
        runtime,
        &config::node::NodedTls {
            handshake_timeout_s: 1,
            max_handshakes: 1,
            max_queue: 1,
            ..Default::default()
        },
        refusals.clone(),
    )
    .unwrap();
    let app = axum::Router::new()
        .route("/ws", axum::routing::get(super::tls_ws_handler))
        .with_state(states[0].clone());
    let driver = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<crate::tls_ingress::TlsPeer>(),
        )
        .await
        .unwrap();
    });
    let mut first = tokio::net::TcpStream::connect(address).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let mut second = tokio::net::TcpStream::connect(address).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let mut excess = tokio::net::TcpStream::connect(address).await.unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_millis(250), excess.read(&mut [0; 1])).await,
        Ok(Ok(0)) | Ok(Err(_))
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), second.read(&mut [0; 1]))
            .await
            .is_err()
    );
    let started = Instant::now();
    let _ = tokio::time::timeout(Duration::from_secs(2), first.read(&mut [0; 1]))
        .await
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(500));
    let _ = tokio::time::timeout(Duration::from_secs(2), second.read(&mut [0; 1]))
        .await
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(1500));
    assert_eq!(refusals.total(), 3);
    assert_eq!(refusals.snapshot()["outcomes"]["timeout"], 2);
    assert_eq!(refusals.snapshot()["classes"]["queue-full"], 1);
    let mut plaintext = tokio::net::TcpStream::connect(address).await.unwrap();
    plaintext
        .write_all(b"GET /ws HTTP/1.1\r\n\r\n")
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), plaintext.read(&mut [0; 32]))
        .await
        .unwrap();
    assert_eq!(refusals.total(), 4);
    for seed in [99, 2] {
        let credential = tls_credential(seed);
        let mut keys = states[0].authority.load().posture.clone();
        if seed == 2 {
            if let crate::authority::Posture::Verified(a) = &mut keys {
                a.members_full.remove("beta");
            }
            let keys =
                crate::routing::RoutingAuthority::new(keys, "alpha", "127.0.0.1", 4200, &peers);
            *runtime.authority.write().unwrap() = keys.tls_keys;
        }
        let config = credential
            .client_config(runtime.authority.clone(), "alpha".into())
            .unwrap();
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let result = tokio_rustls::TlsConnector::from(config)
            .connect(
                tokio_rustls::rustls::pki_types::ServerName::try_from("bus.example.test").unwrap(),
                stream,
            )
            .await;
        if let Ok(mut stream) = result {
            let _ = stream.read(&mut [0; 1]).await;
        }
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        while refusals.total() < 6 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(refusals.total(), 6);
    driver.abort();
    for task in tasks {
        task.abort();
    }
}
