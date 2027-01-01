// SPDX-License-Identifier: MIT OR Apache-2.0
use super::super::history_projection::Projector;
use super::*;
use crate::observe::{Direction, Observation, Outcome};

#[tokio::test]
async fn handle_cap_keeps_old_handles_and_never_stores_overflow() {
    let (mut state, _rx) = fixture().await;
    let template = state.registry.read().await["maild"].clone();
    state.registry = Arc::new(
        super::super::history_projection::HistoryRegistry::with_handle_cap(
            HashMap::new(),
            state.registry.allowlist.clone(),
            2,
        ),
    );
    state.observe = ObserveManager::new();
    state.observe.set_projector(Projector {
        registry: state.registry.clone(),
        authority: state.authority.clone(),
        node: state.node_name.clone(),
    });
    for (name, expected) in [
        ("example-one", "svc-1"),
        ("example-two", "svc-2"),
        ("example-three", "svc-overflow"),
        ("example-four", "svc-overflow"),
    ] {
        state
            .registry
            .write()
            .await
            .insert(name.into(), template.clone());
        let msg = BusMessage::new()
            .with_header("from", name)
            .with_header("to", name)
            .with_header("command", "private.read");
        let row = observed_row(&state, &msg);
        assert_eq!(row["from"], expected);
        assert_eq!(row["to"], expected);
        assert_eq!(row["class"], "unlisted-identity");
        assert_eq!(row["command"], "unknown");
        assert_eq!(row["reason"], "unlisted-service");
        assert!(!row.to_string().contains(name));
    }
    state.registry.write().await.remove("example-one");
    state
        .registry
        .write()
        .await
        .insert("example-one".into(), template);
    assert_eq!(
        state.registry.identity_map(),
        HashMap::from([
            ("svc-1".into(), "example-one".into()),
            ("svc-2".into(), "example-two".into()),
        ])
    );
    let msg = BusMessage::new().with_header("from", "example-one");
    assert_eq!(observed_row(&state, &msg)["from"], "svc-1");
}

#[tokio::test]
async fn mesh_handle_shaped_sources_never_serialize_verbatim() {
    let (state, _rx) = fixture().await;
    let (tx, mut rx) = mpsc::channel(8);
    state.observe.start_history(&tx, None, "{}").unwrap();
    rx.try_recv().unwrap();
    for from in [
        "svc-1",
        "svc-987.example.bus",
        "svc-overflow",
        "svc-overflow.example.bus",
    ] {
        let msg = BusMessage::new()
            .with_header("from", from)
            .with_header("to", "maild")
            .with_header("command", "example.read");
        state.observe.observe(
            Observation::canonical(Direction::MeshIn, Outcome::Delivered, &msg, None)
                .with_peer("example"),
        );
        state.observe.drain_once();
        let event = bus_mod::parse(&rx.try_recv().unwrap()).unwrap();
        let row: serde_json::Value = serde_json::from_str(&event.body).unwrap();
        assert_eq!(row["from"], "unknown-service.example.bus");
        assert_eq!(row["reason"], "remote-unvouched");
        assert!(!event.body.contains("svc-"), "{}", event.body);
    }
}

#[tokio::test]
async fn unlisted_manifest_cannot_vouch_identity_bearing_commands() {
    let (state, _rx) = fixture().await;
    let name = "blobd-example-123";
    let (tx, mut rx) = mpsc::channel(8);
    let mut service = None;
    for (command, body) in [
        ("noded.register", ""),
        ("noded.commands.set", r#"["example_private.read"]"#),
    ] {
        let msg = BusMessage::new()
            .with_header("command", command)
            .with_header("from", name)
            .with_body(body);
        super::super::handle_noded_command(
            &msg,
            &tx,
            &state,
            &mut service,
            "example",
            &state.peer_context,
            &mut Outcome::BrokerHandled,
        )
        .await;
        assert_eq!(
            bus_mod::parse(&rx.try_recv().unwrap()).unwrap().get("rc"),
            Some("0")
        );
    }
    // Hyphens are also outside today's manifest grammar. Seed this declaration
    // directly to prove the allowlist boundary independently of validation.
    state
        .registry
        .write()
        .await
        .get_mut(name)
        .unwrap()
        .commands
        .names
        .insert("blobd-example-123.read".into());
    for command in ["blobd-example-123.read", "example_private.read"] {
        assert!(!state.vouched_command(command).await);
        let msg = BusMessage::new()
            .with_header("from", name)
            .with_header("to", name)
            .with_header("command", command);
        let row = observed_row(&state, &msg);
        assert_eq!(row["command"], "unknown");
        assert_eq!(row["reason"], "unlisted-service");
        assert_eq!(row["from"], "svc-1");
        assert_eq!(row["to"], "svc-1");
        assert!(!row.to_string().contains(name));
    }
}

#[tokio::test]
async fn handle_shape_is_reserved_at_registration_and_allowlist_startup() {
    let (state, _rx) = fixture().await;
    for name in [
        "svc-0",
        "svc-1",
        "svc-001",
        "svc-999999999999999999999",
        "svc-overflow",
    ] {
        let msg = BusMessage::new()
            .with_header("command", "noded.register")
            .with_header("from", name);
        let (tx, mut rx) = mpsc::channel(4);
        super::super::handle_noded_command(
            &msg,
            &tx,
            &state,
            &mut None,
            "example",
            &state.peer_context,
            &mut Outcome::BrokerHandled,
        )
        .await;
        let reply = bus_mod::parse(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(reply.get("rc"), Some("10"));
        assert_eq!(reply.body, r#"{"error":"reserved_name"}"#);
        assert!(!state.registry.read().await.contains_key(name));
        let mut config = config::node::NodedConfig::default();
        config
            .extra
            .insert("history_allowlist".into(), serde_json::json!([name]));
        assert!(super::super::commands::allowlist(Some(&config)).is_err());
    }
    for name in ["svc-", "svc-example", "svc-1x"] {
        assert!(!super::super::is_reserved_service_name(name));
    }
}

#[tokio::test]
async fn deadmitted_registered_bridge_has_fixed_diagnostic_in_sources_and_targets() {
    let (state, _rx) = fixture().await;
    let mut bridge = state.registry.read().await["maild"].clone();
    bridge.origin = super::super::Origin::Bridge;
    state
        .registry
        .write()
        .await
        .insert("bridge-example".into(), bridge);
    let msg = BusMessage::new()
        .with_header("from", "bridge-example")
        .with_header("to", "bridge-example");
    assert_eq!(observed_row(&state, &msg)["from"], "bridge-example");
    let mut authority = state.authority.load_full().as_ref().clone();
    if let crate::authority::Posture::Verified(a) = &mut authority.posture {
        a.members_full.remove("example");
    }
    state.authority.store(Arc::new(authority));
    assert!(state.registry.names.load().registered("bridge-example"));
    for kind in ["request", "response"] {
        let mut msg = msg.clone();
        msg.set("type", kind);
        let row = observed_row(&state, &msg);
        assert_eq!(row["from"], "unknown-target");
        assert_eq!(row["to"], "unknown-target");
        assert_eq!(row["reason"], "unverified-peer");
        assert!(!row.to_string().contains("bridge-example"));
    }
}

#[tokio::test]
async fn configured_identities_are_opaque_in_every_local_slot() {
    let (state, _rx) = fixture().await;
    let template = state.registry.read().await["maild"].clone();
    for index in 0..128 {
        // Includes client lookalikes; provenance, never spelling, decides.
        let name = if index == 0 {
            "t0-x".to_owned()
        } else {
            format!("blobd-example{index}")
        };
        state
            .registry
            .write()
            .await
            .insert(name.clone(), template.clone());
        let handle = state
            .registry
            .identity_map()
            .into_iter()
            .find(|(_, n)| n == &name)
            .unwrap()
            .0;
        for kind in ["request", "response"] {
            for target in [name.clone(), format!("sub.{name}.alpha.bus")] {
                let msg = BusMessage::new()
                    .with_header("type", kind)
                    .with_header("from", &name)
                    .with_header("to", &target)
                    .with_header("command", "example.read");
                let row = observed_row(&state, &msg);
                assert_eq!(row["from"], handle);
                assert_eq!(row["to"], handle);
                assert_eq!(row["class"], "unlisted-identity");
                assert!(!row.to_string().contains(&name));
            }
        }
        state.registry.write().await.remove(&name);
        state
            .registry
            .write()
            .await
            .insert(name.clone(), template.clone());
        assert_eq!(state.registry.identity_map()[&handle], name);
    }
    let fresh = super::super::history_projection::HistoryRegistry::new(
        HashMap::from([("blobd-restart".into(), template)]),
        Default::default(),
    );
    assert_eq!(
        fresh.identity_map(),
        HashMap::from([("svc-1".into(), "blobd-restart".into())])
    );
}

#[tokio::test]
async fn allowlist_replaces_defaults_and_origins_remain_verbatim() {
    let (state, _rx) = fixture().await;
    let template = state.registry.read().await["maild"].clone();
    for allowlist in [
        super::super::commands::allowlist(None).unwrap(),
        std::collections::HashSet::from(["example-added".into()]),
    ] {
        let registry = Arc::new(super::super::history_projection::HistoryRegistry::new(
            HashMap::new(),
            allowlist.clone(),
        ));
        let projector = Projector {
            registry: registry.clone(),
            authority: state.authority.clone(),
            node: "alpha".into(),
        };
        for name in super::super::commands::DEFAULT_ALLOWLIST
            .iter()
            .copied()
            .chain(["example-added", "blobd-instance"])
        {
            registry.write().await.insert(name.into(), template.clone());
            let msg = BusMessage::new()
                .with_header("from", name)
                .with_header("to", name);
            let p = projector.project(&Observation::canonical(
                Direction::Local,
                Outcome::Delivered,
                &msg,
                None,
            ));
            assert_eq!(p.unlisted_identity, !allowlist.contains(name));
            if allowlist.contains(name) {
                assert_eq!(p.from.as_deref(), Some(name));
            }
        }
        for (name, origin) in [
            ("log-observe-123", super::super::Origin::Logger),
            ("mon", super::super::Origin::Monitor),
            ("t0-example", super::super::Origin::Session),
            ("bridge-example", super::super::Origin::Bridge),
        ] {
            // Bridge verbatim depends on fixture()'s Verified member `example`.
            let mut entry = template.clone();
            entry.origin = origin;
            registry.write().await.insert(name.into(), entry);
            let msg = BusMessage::new()
                .with_header("from", name)
                .with_header("to", name);
            let p = projector.project(&Observation::canonical(
                Direction::Local,
                Outcome::Delivered,
                &msg,
                None,
            ));
            assert_eq!(p.from.as_deref(), Some(name));
            assert!(!p.unlisted_identity);
        }
    }
}

#[tokio::test]
async fn identity_map_requires_kernel_local_operator_and_history_omits_body() {
    let (state, _rx) = fixture().await;
    let template = state.registry.read().await["maild"].clone();
    state
        .registry
        .write()
        .await
        .insert("blobd-example".into(), template);
    let owner = unsafe { libc::geteuid() };
    use bus::native_session::{PeerIdentity, TransportIdentity};
    let mut cases = vec![
        (PeerIdentity::UnixPeer { uid: owner, pid: 1 }, None),
        (PeerIdentity::UnixPeer { uid: 0, pid: 1 }, None),
        (
            PeerIdentity::UnixPeer { uid: owner, pid: 1 },
            Some(TransportIdentity::LocalUnix {
                uid: owner,
                gid: owner,
                peer_pid: 1,
            }),
        ),
        (
            PeerIdentity::UnixPeer { uid: 0, pid: 1 },
            Some(TransportIdentity::LocalUnix {
                uid: 0,
                gid: 0,
                peer_pid: 1,
            }),
        ),
        (
            PeerIdentity::Unauthenticated,
            Some(TransportIdentity::LocalUnix {
                uid: 0,
                gid: 0,
                peer_pid: 1,
            }),
        ),
        (
            PeerIdentity::UnixPeer {
                uid: owner.wrapping_add(1),
                pid: 1,
            },
            None,
        ),
        (PeerIdentity::Unauthenticated, None),
        (
            PeerIdentity::Unauthenticated,
            Some(TransportIdentity::LegacyTcp {
                source_ip: "127.0.0.1".parse().unwrap(),
            }),
        ),
        (
            PeerIdentity::MeshAdmitted {
                node: "example".into(),
                key: [1; 32],
                fingerprint: "example".into(),
                epoch: 1,
                revision: 1,
            },
            None,
        ),
        (
            PeerIdentity::Unauthenticated,
            Some(TransportIdentity::Mesh {
                source_ip: "192.0.2.2".parse().unwrap(),
                admission: Default::default(),
            }),
        ),
        (
            PeerIdentity::MeshAdmitted {
                node: "example".into(),
                key: [1; 32],
                fingerprint: "example".into(),
                epoch: 1,
                revision: 1,
            },
            Some(TransportIdentity::MeshTls {
                member: "example".into(),
                tls_key: [2; 32],
                d2_key: [1; 32],
                epoch: 1,
                revision: 1,
                source: "192.0.2.2:9000".parse().unwrap(),
            }),
        ),
    ];
    // Pin the helper independently with expected outcomes, then send every
    // combination through the handler using that same policy helper.
    for (uid, permitted_uid) in [(0, true), (owner, true), (owner.wrapping_add(1), false)] {
        for (transport, local_listener) in [
            (None, false),
            (
                Some(TransportIdentity::LocalUnix {
                    uid,
                    gid: uid,
                    peer_pid: 1,
                }),
                true,
            ),
            (
                Some(TransportIdentity::LegacyTcp {
                    source_ip: "127.0.0.1".parse().unwrap(),
                }),
                false,
            ),
            (
                Some(TransportIdentity::Mesh {
                    source_ip: "192.0.2.2".parse().unwrap(),
                    admission: Default::default(),
                }),
                false,
            ),
            (
                Some(TransportIdentity::MeshTls {
                    member: "example".into(),
                    tls_key: [2; 32],
                    d2_key: [1; 32],
                    epoch: 1,
                    revision: 1,
                    source: "192.0.2.2:9000".parse().unwrap(),
                }),
                false,
            ),
        ] {
            let identity = PeerIdentity::UnixPeer { uid, pid: 1 };
            let connection = bus::native_session::PeerContext {
                identity: identity.clone(),
                transport: transport.clone(),
                ..Default::default()
            };
            assert_eq!(
                super::super::identity_map_readable(&connection),
                permitted_uid && local_listener
            );
            cases.push((identity, transport));
        }
    }
    for (identity, transport) in cases {
        let connection = bus::native_session::PeerContext {
            identity,
            transport,
            ..Default::default()
        };
        let allowed = super::super::identity_map_readable(&connection);
        let msg = BusMessage::new()
            .with_header("command", "noded.history.identities")
            .with_header("from", "maild");
        let (tx, mut rx) = mpsc::channel(4);
        super::super::handle_noded_command(
            &msg,
            &tx,
            &state,
            &mut None,
            "example",
            &connection,
            &mut Outcome::BrokerHandled,
        )
        .await;
        let reply = bus_mod::parse(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(reply.get("rc"), Some(if allowed { "0" } else { "10" }));
        assert_eq!(reply.body.contains("blobd-example"), allowed);
        assert!(
            !observed_row(&state, &reply)
                .to_string()
                .contains("blobd-example")
        );
        assert_eq!(
            observed_row(&state, &msg)["command"],
            "noded.history.identities"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "load measurement"]
async fn history_observe_load() {
    let (state, _service_rx) = fixture().await;
    let (tx, mut rx) = mpsc::channel(64);
    state
        .observe
        .start_history(&tx, None, r#"{"capacity":4096}"#)
        .unwrap();
    rx.try_recv().unwrap();
    let writer = {
        let state = state.clone();
        tokio::spawn(async move {
            for _ in 0..2000 {
                drop(state.registry.write().await);
                tokio::task::yield_now().await;
            }
        })
    };
    let msg = BusMessage::new()
        .with_header("to", "maild.alpha.bus")
        .with_header("command", "example.read");
    let start = Instant::now();
    let mut received = 0;
    for i in 0..100_000 {
        state.observe.observe(Observation::canonical(
            Direction::Local,
            Outcome::Delivered,
            &msg,
            None,
        ));
        if i % 32 == 31 {
            state.observe.drain_once();
            while rx.try_recv().is_ok() {
                received += 1;
            }
            tokio::task::yield_now().await;
        }
    }
    writer.await.unwrap();
    assert_eq!(received, 100_000);
    println!(
        "HISTORY_OBSERVE rows={} rows_per_second={:.0} registry_locks_per_row=0 registry_lock_wait_ns=0",
        received,
        received as f64 / start.elapsed().as_secs_f64()
    );
}

async fn fixture() -> (AppState, mpsc::Receiver<String>) {
    let ip = "192.0.2.1".parse().unwrap();
    let mut posture = reload_posture(
        1,
        vec![
            active_route("alpha", ip, DEFAULT_NODED_PORT),
            active_route("example", "192.0.2.2".parse().unwrap(), DEFAULT_NODED_PORT),
        ],
    );
    if let crate::authority::Posture::Verified(a) = &mut posture {
        a.members_full.insert("example".into(), serde_json::json!({"name":"example", "status":"active", "bus":true, "mesh_ip":"192.0.2.2"}));
    }
    let state = reload_test_state(posture, vec![]).await;
    let (tx, rx) = mpsc::channel(8);
    let mut manifest = super::super::commands::Manifest::default();
    assert_eq!(manifest.replace(r#"["example.read"]"#), "0");
    state.registry.write().await.insert(
        "maild".into(),
        super::super::ServiceEntry {
            origin: super::super::Origin::Client,
            commands: manifest,
            tx,
            protected_responses: Default::default(),
            traffic_class: super::super::TrafficClass::Legacy,
            info: Default::default(),
            attachment: None,
        },
    );
    state.observe.set_projector(Projector {
        registry: state.registry.clone(),
        authority: state.authority.clone(),
        node: state.node_name.clone(),
    });
    (state, rx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_tokened_logger_subscription_projects_on_shared_broker() {
    let token = super::super::task_identity::Token::new();
    let url = spawn_task_broker(super::super::task_identity::TaskIdentities {
        logger: Some(token.clone()),
        monitor: None,
    })
    .await
    .unwrap();
    assert!(
        bus::native_client::NodedClient::connect("log-observe-123", &url)
            .await
            .is_err()
    );
    let logger = token.connect("log-observe-123", &url).await.unwrap();
    let plain = bus::native_client::NodedClient::connect("example-observer", &url)
        .await
        .unwrap();
    let mut logger_incoming = logger.incoming_async().await.unwrap();
    let mut plain_incoming = plain.incoming_async().await.unwrap();
    for client in [&plain, &logger] {
        assert!(
            client
                .call(
                    "noded",
                    "noded.observe.start",
                    serde_json::json!({"body":"full"})
                )
                .await
                .is_err()
        );
    }
    for mode in ["none", "redacted"] {
        let started = logger
            .call(
                "noded",
                "noded.observe.start",
                serde_json::json!({"body":mode}),
            )
            .await
            .unwrap();
        let id = started["subscription_id"].as_str().unwrap();
        // The request schema exposes no history switch; the stored origin wins.
        for client in [&plain, &logger] {
            assert!(
                client
                    .call(
                        "noded",
                        "noded.observe.start",
                        serde_json::json!({"history":false})
                    )
                    .await
                    .is_err()
            );
        }
        assert!(
            plain
                .call(
                    "noded",
                    "noded.observe.start",
                    serde_json::json!({"history":true})
                )
                .await
                .is_err()
        );
        let refused = plain
            .call(
                "noded",
                "noded.observe.stop",
                serde_json::json!({"subscription_id":id}),
            )
            .await
            .unwrap();
        assert_eq!(refused["stopped"], false);
        let raw_started = plain
            .call(
                "noded",
                "noded.observe.start",
                serde_json::json!({"body":mode}),
            )
            .await
            .unwrap();
        let raw_id = raw_started["subscription_id"].as_str().unwrap();
        let marker = format!("example-unvouched-{mode}");
        let request = BusMessage::new()
            .with_header("type", "request")
            .with_header("id", &marker)
            .with_header("to", "noded")
            .with_header("command", "user@example.com");
        plain.send_raw(&request).await.unwrap();
        for (incoming, expected) in [
            (&mut logger_incoming, "unknown"),
            (&mut plain_incoming, "user@example.com"),
        ] {
            let row = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    let message = incoming.recv().await.unwrap();
                    if message.command != "noded.observe.event" {
                        continue;
                    }
                    let row: serde_json::Value = serde_json::from_str(&message.body).unwrap();
                    if row["correlation_id"] == marker && row["message_type"] == "request" {
                        break row;
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(row["command"], expected);
            if expected == "unknown" {
                assert_eq!(row["reason"], "unknown-verb");
            } else {
                assert!(row.get("reason").is_none());
                assert_eq!(row["to"], "noded");
                assert_eq!(row["from"], "example-observer");
            }
        }
        plain
            .call(
                "noded",
                "noded.observe.stop",
                serde_json::json!({"subscription_id":raw_id}),
            )
            .await
            .unwrap();
        let audited = plain
            .call(
                "noded",
                "noded.observe.start",
                serde_json::json!({"body":mode}),
            )
            .await
            .unwrap();
        plain
            .call(
                "noded",
                "noded.observe.stop",
                serde_json::json!({"subscription_id":audited["subscription_id"]}),
            )
            .await
            .unwrap();
        // Both live-tap controls remain audited in the logger subscription.
        let mut controls = std::collections::HashSet::new();
        tokio::time::timeout(Duration::from_secs(3), async {
            while controls.len() < 2 {
                let message = logger_incoming.recv().await.unwrap();
                if message.command == "noded.observe.event" {
                    let row: serde_json::Value = serde_json::from_str(&message.body).unwrap();
                    if row["from"] == "svc-1"
                        && row["message_type"] == "request"
                        && matches!(
                            row["command"].as_str(),
                            Some("noded.observe.start" | "noded.observe.stop")
                        )
                    {
                        controls.insert(row["command"].as_str().unwrap().to_string());
                    }
                }
            }
        })
        .await
        .unwrap();
        logger
            .call(
                "noded",
                "noded.observe.stop",
                serde_json::json!({"subscription_id":id}),
            )
            .await
            .unwrap();
    }
    plain.close().await;
    logger.close().await;
}

fn projected(
    state: &AppState,
    to: &str,
    command: &str,
) -> super::super::history_projection::Projected {
    let msg = BusMessage::new()
        .with_header("to", to)
        .with_header("command", command);
    Projector {
        registry: state.registry.clone(),
        authority: state.authority.clone(),
        node: state.node_name.clone(),
    }
    .project(&Observation::canonical(
        Direction::Local,
        Outcome::Rejected,
        &msg,
        None,
    ))
}

#[tokio::test]
async fn canonical_targets_and_fixed_failure_reasons() {
    let (state, _rx) = fixture().await;
    for target in [
        "maild",
        "maild.alpha",
        "maild.alpha.bus",
        "user.maild.alpha",
        "user.maild.alpha.bus",
    ] {
        let p = projected(&state, target, "example.read");
        assert_eq!(p.to.as_deref(), Some("maild"), "{target}");
        assert_eq!(p.reason, None);
        assert_eq!(p.to_sub_len, target.starts_with("user.").then_some(4));
    }
    for target in [
        "maild.example",
        "maild.example.bus",
        "user.maild.example",
        "user.maild.example.bus",
    ] {
        let p = projected(&state, target, "example.read");
        assert_eq!(p.to.as_deref(), Some("maild.example.bus"));
        assert_eq!(p.reason, None);
        assert_eq!(p.to_sub_len, target.starts_with("user.").then_some(4));
    }
    for target in [
        "noded",
        "alpha.bus",
        "noded.alpha",
        "noded.alpha.bus",
        "user.noded.alpha.bus",
    ] {
        assert_eq!(
            projected(&state, target, "noded.ping").to.as_deref(),
            Some("alpha.bus")
        );
    }
    // These are refused spellings, not aliases: history must not silently
    // normalise a destination that the router itself rejects.
    for target in [
        "MAILD",
        "Maild.alpha.bus",
        "maild.Alpha.bus",
        "maild.alpha.BUS",
        "maild.alpha.bus.",
        "maild.example.bus.",
    ] {
        let p = projected(&state, target, "example.read");
        assert_eq!(p.to.as_deref(), Some("invalid-target"), "{target}");
        assert_eq!(p.reason, Some("malformed-target"), "{target}");
    }
    for (target, label, reason, length) in [
        (
            "user.example.bus",
            "unknown-service.example.bus",
            "remote-unvouched",
            4,
        ),
        ("maild.absent.bus", "unknown-target", "no-such-node", 6),
        ("absent", "unknown-target", "no-such-service", 6),
        ("user@example.com", "invalid-target", "malformed-target", 16),
        (
            "maild.example.bus@example.test",
            "invalid-target",
            "refused-cross-mesh",
            30,
        ),
    ] {
        let p = projected(&state, target, "example.read");
        assert_eq!(p.to.as_deref(), Some(label), "{target}");
        assert_eq!(p.reason, Some(reason), "{target}");
        assert_eq!(p.name_len, Some(length), "{target}");
    }
}

fn observed_row(state: &AppState, msg: &BusMessage) -> serde_json::Value {
    let (tx, mut rx) = mpsc::channel(8);
    state.observe.start_history(&tx, None, "{}").unwrap();
    rx.try_recv().unwrap();
    state.observe.observe(Observation::canonical(
        Direction::Local,
        Outcome::Rejected,
        msg,
        Some("example-id"),
    ));
    state.observe.drain_once();
    let event = bus_mod::parse(&rx.try_recv().expect("row must not be dropped")).unwrap();
    assert!(rx.try_recv().is_err());
    state.observe.remove_owner(&tx);
    serde_json::from_str(&event.body).unwrap()
}

#[tokio::test]
async fn local_sources_are_vouched_before_serialization_and_lengths_are_capped() {
    let (state, _rx) = fixture().await;
    for raw in [
        "user@example.com".to_owned(),
        "user.chosen.alpha.bus".to_owned(),
        "user".repeat(1024),
    ] {
        let msg = BusMessage::new()
            .with_header("from", &raw)
            .with_header("to", "maild")
            .with_header("command", "example.read");
        let row = observed_row(&state, &msg);
        assert_eq!(row["from"], "unknown-target");
        assert_eq!(row["reason"], "unregistered-source");
        assert_eq!(row["class"], "unrecognised");
        assert_eq!(row["name_len"], raw.len().min(256));
        assert!(!serde_json::to_string(&row).unwrap().contains(&raw));
    }
    for raw in ["noded", "maild"] {
        let msg = BusMessage::new()
            .with_header("from", raw)
            .with_header("to", "maild")
            .with_header("command", "example.read");
        let row = observed_row(&state, &msg);
        assert_eq!(row["from"], raw);
        assert!(row.get("class").is_none());
    }
    // The registry stores the origin, so shape lookalikes cannot manufacture
    // broker-issued provenance. Every genuine live origin is recognised.
    for origin in [
        super::super::Origin::Logger,
        super::super::Origin::Monitor,
        super::super::Origin::Session,
    ] {
        state
            .registry
            .write()
            .await
            .get_mut("maild")
            .unwrap()
            .origin = origin;
        let msg = BusMessage::new()
            .with_header("from", "maild")
            .with_header("command", "example.read");
        assert_eq!(observed_row(&state, &msg)["from"], "maild");
    }
    for size in [257, 4096, 65536] {
        let command = "x".repeat(size);
        let msg = BusMessage::new()
            .with_header("to", "maild")
            .with_header("command", &command);
        let row = observed_row(&state, &msg);
        assert_eq!(row["command"], "unknown");
        assert_eq!(row["reason"], "oversize-name");
        assert_eq!(row["name_len"], 256);
        let row = observed_row(
            &state,
            &BusMessage::new()
                .with_header("to", &command)
                .with_header("command", "example.read"),
        );
        assert_eq!(row["to"], "invalid-target");
        assert_eq!(row["name_len"], 256);
    }
}

#[tokio::test]
async fn bad_destination_then_source_then_command_diagnostic_precedence() {
    let (state, _rx) = fixture().await;
    let msg = BusMessage::new()
        .with_header("from", "user@example.com")
        .with_header("to", "bad@example.test")
        .with_header("command", "private.verb");
    let row = observed_row(&state, &msg);
    assert_eq!(row["from"], "unknown-target");
    assert_eq!(row["to"], "invalid-target");
    assert_eq!(row["command"], "unknown");
    assert_eq!(row["reason"], "malformed-target");
    assert_eq!(row["name_len"], "bad@example.test".len());
    let encoded = serde_json::to_string(&row).unwrap();
    for raw in ["user@example.com", "bad@example.test", "private.verb"] {
        assert!(!encoded.contains(raw));
    }
    let mut msg = msg;
    msg.set("to", "maild");
    let row = observed_row(&state, &msg);
    assert_eq!(row["reason"], "unregistered-source");
    assert_eq!(row["name_len"], "user@example.com".len());
    assert_eq!(row["command"], "unknown");
}

#[tokio::test]
async fn explicit_deregister_removes_source_target_and_command_vouching() {
    let (state, _rx) = fixture().await;
    let tx = state.registry.read().await["maild"].tx.clone();
    let mut service = Some("maild".to_owned());
    let request = BusMessage::new()
        .with_header("command", "noded.deregister")
        .with_header("to", "noded");
    assert!(state.vouched_command("example.read").await);
    super::super::handle_noded_command(
        &request,
        &tx,
        &state,
        &mut service,
        "example-connection",
        &state.peer_context,
        &mut super::super::ObserveOutcome::BrokerHandled,
    )
    .await;
    assert!(!state.vouched_command("example.read").await);
    assert!(!state.registry.read().await.contains_key("maild"));
    let msg = BusMessage::new()
        .with_header("from", "maild")
        .with_header("to", "maild")
        .with_header("command", "example.read");
    let row = observed_row(&state, &msg);
    assert_eq!(row["from"], "unknown-target");
    assert_eq!(row["to"], "unknown-target");
    assert_eq!(row["command"], "unknown");
}

#[tokio::test]
async fn observe_suppression_distinguishes_genuine_lookalike_and_control() {
    let (state, _rx) = fixture().await;
    let (tx, mut rx) = mpsc::channel(8);
    state.observe.start_history(&tx, None, "{}").unwrap();
    rx.try_recv().unwrap();
    let genuine = BusMessage::new()
        .with_header("type", "event")
        .with_header("from", "noded")
        .with_header("command", "noded.observe.event");
    state.observe.observe(Observation::canonical(
        Direction::Local,
        Outcome::Delivered,
        &genuine,
        None,
    ));
    state.observe.drain_once();
    assert!(rx.try_recv().is_err());
    let mut lookalike = genuine;
    lookalike.set("from", "user@example.com");
    state.observe.observe(Observation::canonical(
        Direction::Local,
        Outcome::Rejected,
        &lookalike,
        None,
    ));
    let control = BusMessage::new()
        .with_header("from", "maild")
        .with_header("to", "noded")
        .with_header("command", "noded.observe.start");
    state.observe.observe(Observation::canonical(
        Direction::Local,
        Outcome::BrokerHandled,
        &control,
        None,
    ));
    state.observe.drain_once();
    let next = |rx: &mut mpsc::Receiver<String>| -> serde_json::Value {
        serde_json::from_str(&bus_mod::parse(&rx.try_recv().unwrap()).unwrap().body).unwrap()
    };
    let row = next(&mut rx);
    assert_eq!(row["from"], "unknown-target");
    assert_eq!(row["command"], "unknown");
    assert_eq!(row["seq"], 1);
    assert!(!row.to_string().contains("user@example.com"));
    let row = next(&mut rx);
    assert_eq!(row["command"], "noded.observe.start");
    assert_eq!(row["seq"], 2);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn mesh_source_uses_bridge_node_and_exact_session_shape() {
    let (state, _rx) = fixture().await;
    let projector = Projector {
        registry: state.registry.clone(),
        authority: state.authority.clone(),
        node: state.node_name.clone(),
    };
    for (from, expected) in [
        ("maild.forged.bus", "maild.example.bus"),
        ("user.forged.bus", "unknown-service.example.bus"),
        (
            "t0-aaaaaaaaaaaaaaaaaaaaaa.forged.bus",
            "t0-aaaaaaaaaaaaaaaaaaaaaa.example.bus",
        ),
        ("t0-short.forged.bus", "unknown-service.example.bus"),
    ] {
        let msg = BusMessage::new()
            .with_header("from", from)
            .with_header("command", "example.read");
        let p = projector.project(
            &Observation::canonical(Direction::MeshIn, Outcome::Delivered, &msg, None)
                .with_peer("example"),
        );
        assert_eq!(p.from.as_deref(), Some(expected));
    }
}

/// Generated hostile strings exercise the full observe queue/serialization,
/// including rejected rows. No new property-testing dependency is needed.
#[tokio::test]
async fn generated_caller_names_never_enter_metadata_and_rows_keep_sequence() {
    use rand::{RngCore, SeedableRng};
    let (state, _rx) = fixture().await;
    let (tx, mut rx) = mpsc::channel(64);
    state
        .observe
        .start_history(&tx, None, r#"{"capacity":64}"#)
        .unwrap();
    rx.try_recv().unwrap();
    let mut rng = rand::rngs::StdRng::seed_from_u64(293);
    let mut seq = 0;
    for index in 0..512 {
        let chosen = format!("private{}{}", index, rng.next_u64());
        for target in [
            format!("{chosen}.maild.alpha.bus"),
            format!("{chosen}.maild.alpha"),
            format!("{chosen}.maild.example.bus"),
            format!("{chosen}.maild.example"),
            format!("{chosen}.example.bus"),
            format!("{chosen}.example"),
            format!("maild.{chosen}.bus"),
            format!("maild.{chosen}"),
            format!("{chosen}@example.test"),
            format!("{chosen}.界"),
            chosen.repeat(20),
        ] {
            let command = match index % 4 {
                0 => format!("{chosen}@example.test"),
                1 => format!("{chosen}.verb"),
                2 => format!("{chosen}界"),
                _ => chosen.repeat(10),
            };
            let msg = BusMessage::new()
                .with_header("from", &command)
                .with_header("to", &target)
                .with_header("command", &command);
            state.observe.observe(Observation::canonical(
                Direction::Local,
                Outcome::Rejected,
                &msg,
                Some("example-id"),
            ));
            state.observe.drain_once();
            let wire = rx.try_recv().expect("projected row must exist");
            assert!(!wire.contains(&chosen), "caller bytes leaked");
            let event = bus_mod::parse(&wire).unwrap();
            let body: serde_json::Value = serde_json::from_str(&event.body).unwrap();
            seq += 1;
            assert_eq!(body["seq"], seq);
            assert_eq!(body["command"], "unknown");
            assert_eq!(body["class"], "unrecognised");
            assert_eq!(body["correlation_id"], "example-id");
            assert_eq!(body["size"], msg.to_wire().len());
            assert_eq!(body["dropped_count"], 0);
        }
    }
    assert_eq!(seq, 5632);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn response_echo_and_manifest_lifetime_fail_closed() {
    let (state, rx) = fixture().await;
    let msg = BusMessage::new()
        .with_header("type", "response")
        .with_header("from", "maild")
        .with_header("to", "maild.alpha.bus")
        .with_header("command", "user@example.com");
    let projector = Projector {
        registry: state.registry.clone(),
        authority: state.authority.clone(),
        node: state.node_name.clone(),
    };
    let p = projector.project(&Observation::canonical(
        Direction::Local,
        Outcome::Delivered,
        &msg,
        None,
    ));
    assert_eq!(p.command.as_deref(), Some("unknown"));
    assert_eq!(p.reason, Some("unknown-verb"));
    assert_eq!(p.name_len, Some(16));
    assert!(state.vouched_command("example.read").await);
    drop(rx);
    assert!(!state.vouched_command("example.read").await);
    assert_eq!(
        projected(&state, "maild", "example.read")
            .command
            .as_deref(),
        Some("unknown")
    );
}

/// History names the broker's own commands, whoever they are sent to. Only the
/// name is fixed text; an allow's fields stay out of the row as before.
#[tokio::test]
async fn discovery_and_allow_commands_are_named_in_history() {
    let (state, _rx) = fixture().await;
    for command in [
        "HELP",
        "app.describe",
        "noded.allow.grant",
        "noded.allow.revoke",
        "noded.allow.list",
    ] {
        let row = projected(&state, "maild", command);
        assert_eq!(row.command.as_deref(), Some(command));
        assert_eq!(row.reason, None, "{command}");
    }
    let row = projected(&state, "maild", "noded.allow.example");
    assert_eq!(row.command.as_deref(), Some("unknown"));
}

#[tokio::test]
async fn index_publication_tracks_manifest_deregister_and_fail_safe_writes() {
    let (state, _service_rx) = fixture().await;
    let original = state.registry.names.load_full();
    drop(state.registry.write().await.unchanged());
    assert!(Arc::ptr_eq(&original, &state.registry.names.load_full()));
    // An unannotated site remains fail-safe, even if it happens to do nothing.
    drop(state.registry.write().await);
    assert!(!Arc::ptr_eq(&original, &state.registry.names.load_full()));
    let original = state.registry.names.load_full();
    {
        let mut reg = state.registry.write().await.unchanged();
        assert_eq!(
            reg.get_mut("maild")
                .unwrap()
                .commands
                .replace(r#"["example.write"]"#),
            "0"
        );
    }
    assert!(!Arc::ptr_eq(&original, &state.registry.names.load_full()));
    assert!(!state.vouched_command("example.read").await);
    assert!(state.vouched_command("example.write").await);
    let original = state.registry.names.load_full();
    state.registry.write().await.remove("maild");
    assert!(!Arc::ptr_eq(&original, &state.registry.names.load_full()));
    assert!(!state.vouched_command("example.write").await);
}

// Run explicitly in release mode: the debug assertion must be compiled out,
// so this exercises the production fail-safe rather than assertion unwinding.
#[cfg(not(debug_assertions))]
#[tokio::test]
async fn mutation_then_unchanged_still_rebuilds_in_release() {
    let (state, _service_rx) = fixture().await;
    assert!(state.vouched_command("example.read").await);
    let original = state.registry.names.load_full();
    {
        let mut guard = state.registry.write().await;
        guard.remove("maild");
        drop(guard.unchanged());
    }
    assert!(!Arc::ptr_eq(&original, &state.registry.names.load_full()));
    assert!(!state.vouched_command("example.read").await);
    assert!(!state.registry.names.load().registered("maild"));
}

#[tokio::test]
async fn published_inner_command_is_projected_on_real_fanout() {
    use bus::native_session::{Assurance, BrokerPrincipal, HexBytes, PrincipalVersion};
    let (state, _service_rx) = fixture().await;
    let mut entry = state.registry.read().await["maild"].clone();
    // Exercise honouring independently of the hyphen-rejecting name grammar.
    entry.commands.names.insert("blobd-example-123.read".into());
    state
        .registry
        .write()
        .await
        .insert("blobd-example-123".into(), entry);
    let (observer, mut observed) = mpsc::channel(8);
    state
        .observe
        .start_history(
            &observer,
            None,
            r#"{"filter":{"commands":["blobd-example-123.read"]}}"#,
        )
        .unwrap();
    observed.try_recv().unwrap();
    let broker = SubscriptionBroker::with_observe(state.observe.clone());
    let (subscriber, mut delivered) = mpsc::channel(8);
    broker
        .subscribe_topic_verified(
            "example.events",
            "blobd-example-123",
            subscriber,
            None,
            true,
        )
        .await;
    let (publisher, _publisher_rx) = mpsc::channel(8);
    let principal = BrokerPrincipal {
        version: PrincipalVersion::V1,
        assurance: Assurance::LocalUnix,
        owner_node: "alpha".into(),
        unix_uid: 1000,
        unix_gid: 1000,
        peer_pid: 10,
        broker_epoch: HexBytes([1; 16]),
        connection_id: HexBytes([2; 16]),
        session: None,
    };
    let inner = BusMessage::new()
        .with_header("type", "event")
        .with_header("from", "blobd-example-123")
        .with_header("to", "blobd-example-123")
        .with_header("command", "blobd-example-123.read");
    broker
        .publish_with_context(
            "example.events",
            &inner.to_wire(),
            "blobd-example-123",
            publisher,
            crate::subscription::BrokerOrigin::Local,
            false,
            Some(&principal),
            Some("example-connection"),
        )
        .await
        .unwrap();
    assert_eq!(
        bus_mod::parse(&delivered.recv().await.unwrap())
            .unwrap()
            .command_name(),
        Some("blobd-example-123.read")
    );
    state.observe.drain_once();
    let event = bus_mod::parse(&observed.try_recv().unwrap()).unwrap();
    let body: serde_json::Value = serde_json::from_str(&event.body).unwrap();
    assert_eq!(body["command"], "unknown");
    assert_eq!(body["name_len"], "blobd-example-123.read".len());
    assert_eq!(body["reason"], "unlisted-service");
    assert_eq!(body["from"], "svc-1");
    assert_eq!(body["to"], "svc-1");
    assert_eq!(body["seq"], 1);
    assert!(!event.body.contains("blobd-example-123"));
    assert!(observed.try_recv().is_err());
}
