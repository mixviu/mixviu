// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Two production brokers, separate roots and verified Unix clients. The hop
//! between brokers is native ABP; the fixture never relays application data.
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use bus::native_client::{BrokerAccount, NodedClient, UnixConnectOptions, UnixConnectOutcome};
use bus::native_session::{
    AgentMarker, Caller, ORIGIN_ASSERTION_HEADER, PRINCIPAL_HEADER, REMOTE_VERDICT_HEADER,
    read_principal,
};
use bus::wire::BusMessage;
use ed25519_dalek::{Signer as _, SigningKey};
use futures_util::{SinkExt, StreamExt};
use mesh_trust::inventory::{
    ALG_ED25519, CANONICAL_ENCODING_V1, InvSignature, InventoryPayload, KeyStatus, SignedInventory,
    VerifyKey,
};
use serde_json::{Value, json};
use std::{
    fs,
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::net::UnixStream;
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

struct Fixture {
    root: PathBuf,
    children: Vec<Child>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        if std::thread::panicking() {
            eprintln!("mesh process evidence retained at {}", self.root.display());
        } else {
            fs::remove_dir_all(&self.root).expect("remove owned fixture root");
        }
    }
}

fn write(path: &Path, value: &impl serde::Serialize) {
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

#[test]
fn frame_enforcement_refuses_startup_without_identity_source() {
    let stderr = startup_refusal_stderr(None);
    assert!(stderr.contains("no identity source"), "{stderr}");
}

#[test]
fn unknown_remote_policy_is_refused_at_startup() {
    let stderr = startup_refusal_stderr(Some("unknown"));
    assert!(
        stderr.contains("noded.remote_policy must be off, observe or enforce"),
        "{stderr}"
    );
}

fn startup_refusal_stderr(remote_policy: Option<&str>) -> String {
    let root = std::env::temp_dir().join(format!(
        "noded-no-authority-{:032x}",
        rand::random::<u128>()
    ));
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o711)).unwrap();
    let fixture = Fixture {
        root,
        children: Vec::new(),
    };
    for dir in ["etc", "var", "run", "home"] {
        fs::create_dir(fixture.root.join(dir)).unwrap();
    }
    let config = fixture.root.join("etc/node.conf.mix");
    let mut settings = json!({"node":"alpha","wg_ip":"127.0.0.1","noded":{"port":0,"frame_policy":"enforce","admission":"off","unix_socket":fixture.root.join("run/bus.sock")}});
    if let Some(policy) = remote_policy {
        settings["noded"]["remote_policy"] = policy.into();
    }
    write(&config, &settings);
    let result = Command::new(env!("CARGO_BIN_EXE_noded"))
        .args(["serve", "--no-monitor", "--no-log"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", fixture.root.join("home"))
        .env("MIX_ETC", fixture.root.join("etc"))
        .env("MIX_VAR", fixture.root.join("var"))
        .env("MIX_RUN", fixture.root.join("run"))
        .env("MIX_NODE_CONFIG", config)
        .output()
        .unwrap();
    assert!(!result.status.success());
    String::from_utf8_lossy(&result.stderr).into_owned()
}

async fn connect(
    root: &Path,
    name: &str,
    url: &str,
    child: &mut Child,
) -> bus::native_client::VerifiedConnection {
    let mut options = UnixConnectOptions::new(BrokerAccount {
        // SAFETY: process credentials, never an application-supplied identity.
        uid: unsafe { libc::geteuid() },
        gid: unsafe { libc::getegid() },
    });
    options.endpoint = Some(root.join("run/bus.sock"));
    options.default_endpoints = Vec::new();
    options.require_native_session = true;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            child.try_wait().unwrap().is_none(),
            "broker exited; see {}",
            root.display()
        );
        let error = match NodedClient::connect_unix(name, url, &options, None).await {
            Ok(UnixConnectOutcome::VerifiedUnix(connection)) => return connection,
            Ok(_) => panic!("Unix verification cannot fall back to TCP"),
            Err(error) => error,
        };
        assert!(
            tokio::time::Instant::now() < deadline,
            "broker readiness deadline: {}: {error}",
            root.display(),
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

type RawCitizen = WebSocketStream<UnixStream>;

async fn send(socket: &mut RawCitizen, message: &BusMessage) {
    socket
        .send(Message::Text(message.to_wire().into()))
        .await
        .unwrap();
}

async fn receive(socket: &mut RawCitizen) -> BusMessage {
    loop {
        if let Message::Text(wire) = socket.next().await.unwrap().unwrap() {
            return bus::parse(&wire).unwrap();
        }
    }
}

async fn register_raw_citizen(root: &Path, name: &str) -> (RawCitizen, BusMessage) {
    let stream = UnixStream::connect(root.join("run/bus.sock"))
        .await
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::client_async("ws://localhost/ws", stream)
        .await
        .unwrap();
    let registration = request("noded", "noded.register", "register").with_header("from", name);
    send(&mut socket, &registration).await;
    let reply = receive(&mut socket).await;
    assert_eq!(reply.get("id"), Some("register"));
    assert_eq!(reply.rc(), Some(0));
    (socket, reply)
}

async fn raw_citizen(root: &Path, name: &str) -> RawCitizen {
    register_raw_citizen(root, name).await.0
}

fn request(to: &str, command: &str, id: &str) -> BusMessage {
    BusMessage::new()
        .with_header("to", to)
        .with_header("command", command)
        .with_header("id", id)
        .with_header("type", "request")
}

fn response(delivery: &BusMessage) -> BusMessage {
    BusMessage::new()
        .with_header("id", delivery.get("id").unwrap())
        .with_header("type", "response")
        .with_header("rc", "0")
}

fn forged(message: BusMessage) -> BusMessage {
    message
        .with_header("Broker_Principal", "fixture-principal")
        .with_header("BROKER_ACCOUNT", "fixture-account")
        .with_header("Broker_Remote_Verdict", "fixture-verdict")
}

fn assert_no_forged_headers(message: &BusMessage) {
    for (key, value) in &message.headers {
        assert!(!key.eq_ignore_ascii_case(ORIGIN_ASSERTION_HEADER), "{key}");
        assert!(!key.eq_ignore_ascii_case(REMOTE_VERDICT_HEADER), "{key}");
        if key.eq_ignore_ascii_case(PRINCIPAL_HEADER) {
            assert_eq!(key, PRINCIPAL_HEADER);
            assert!(!value.contains("fixture-principal"));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_receives_unstamped_delivery_and_manifest_can_negotiate_v2() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [true; 2], false);
        let origin = connect(&roots[0], "origin", &urls[0], &mut fixture.children[0]).await;
        let local = connect(&roots[1], "local", &urls[1], &mut fixture.children[1]).await;
        let (mut legacy, registration) = register_raw_citizen(&roots[1], "legacy").await;
        let registered: Value = serde_json::from_str(&registration.body).unwrap();
        assert_eq!(registered["principal_version"], 1);
        let listed_version = async || {
            let services = local.client().call("noded", "noded.list", json!({})).await.unwrap();
            services.as_array().unwrap().iter()
                .find(|entry| entry["name"] == "legacy").unwrap()["meta"]["noded.principal_version"].clone()
        };
        assert_eq!(listed_version().await, 1);

        for _ in 0..2 {
            let legacy_delivery = async {
                let delivery = receive(&mut legacy).await;
                assert_eq!(delivery.command_name(), Some("legacy.echo"));
                assert_eq!(delivery.get("broker_peer"), Some("alpha"));
                assert!(delivery.get(PRINCIPAL_HEADER).is_none());
                assert_no_forged_headers(&delivery);
                send(&mut legacy, &response(&delivery)).await;
            };
            let (reply, ()) = tokio::join!(
                origin.client().call("legacy.beta.bus", "legacy.echo", json!({})),
                legacy_delivery,
            );
            assert!(reply.is_ok());
        }
        assert_eq!(listed_version().await, 1);

        let local_service = async {
            let delivery = receive(&mut legacy).await;
            assert_eq!(delivery.command_name(), Some("legacy.local"));
            assert!(read_principal(&delivery).unwrap().is_some());
            send(&mut legacy, &response(&delivery)).await;
        };
        let (reply, ()) = tokio::join!(
            local.client().call("legacy", "legacy.local", json!({})),
            local_service,
        );
        assert!(reply.is_ok());

        let manifest = request("noded", "noded.commands.set", "manifest")
            .with_header("principal_versions", "[2]")
            .with_body(r#"["legacy.echo"]"#);
        send(&mut legacy, &manifest).await;
        let reply = receive(&mut legacy).await;
        assert_eq!(reply.rc(), Some(0));
        let result: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(result["principal_version"], 2);
        assert_eq!(listed_version().await, 2);
        let result = local.client().call_typed("legacy", "legacy.local", json!({})).await.unwrap();
        assert!(matches!(result, bus::PortReply::AppError { rc: 10, message } if message.contains("unsupported_principal_version")));
        let remote_service = async {
            let delivery = receive(&mut legacy).await;
            assert_eq!(delivery.command_name(), Some("legacy.echo"));
            assert!(bus::native_session::DeliveryIdentity::read(&delivery).unwrap().is_some());
            send(&mut legacy, &response(&delivery)).await;
        };
        let (reply, ()) = tokio::join!(
            origin.client().call("legacy.beta.bus", "legacy.echo", json!({})),
            remote_service,
        );
        assert!(reply.is_ok());
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verified_v2_delivery_is_metadata_and_local_forged_headers_are_stripped() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [true; 2], false);
        let _ready = connect(&roots[0], "", &urls[0], &mut fixture.children[0]).await;
        let service = connect(&roots[1], "echo", &urls[1], &mut fixture.children[1]).await;
        // This name gives the broker no agent information.
        let mut origin = raw_citizen(&roots[0], "mcp-s-example").await;
        send(
            &mut origin,
            &forged(request("echo.beta.bus", "echo.tag", "remote")),
        )
        .await;
        let delivery = service.recv_shared().await.unwrap();
        let identity = delivery.delivery_identity().unwrap();
        assert_eq!(
            delivery.caller(),
            bus::native_session::Caller::Remote(identity)
        );
        assert_eq!(identity.node, "alpha");
        assert_eq!(identity.account.uid, unsafe { libc::geteuid() });
        assert_eq!(identity.agent, AgentMarker::Unclassified);
        assert_eq!(identity.service.as_deref(), Some("mcp-s-example"));
        assert!(identity.kind.is_none());
        assert!(identity.allow.is_none());
        assert!(delivery.trusted_context().is_none());
        let command = delivery.command();
        assert_no_forged_headers(&BusMessage {
            headers: command.headers.clone(),
            body: command.body.clone(),
        });

        service
            .client()
            .send_raw(&forged(
                BusMessage::new()
                    .with_header("id", command.id.as_deref().unwrap())
                    .with_header("type", "response")
                    .with_header("rc", "0"),
            ))
            .await
            .unwrap();
        let reply = receive(&mut origin).await;
        assert_eq!(reply.get("id"), Some("remote"));
        assert_eq!(reply.rc(), Some(0));
        assert_no_forged_headers(&reply);
        assert_eq!(reply.get(PRINCIPAL_HEADER), None);

        let mut local = raw_citizen(&roots[1], "local-events").await;
        let event = forged(with_forged_routing_identity(
            BusMessage::new()
                .with_header("to", "echo")
                .with_header("type", "event")
                .with_header("command", "echo.local-event"),
        ));
        for _ in 0..2 {
            send(&mut local, &event).await;
            let delivery = service.recv_shared().await.unwrap();
            assert_eq!(delivery.command().command, "echo.local-event");
            assert_local_routing_identity(&delivery);
            assert_no_forged_headers(&BusMessage {
                headers: delivery.command().headers.clone(),
                body: delivery.command().body.clone(),
            });
        }

        let headers = std::collections::BTreeMap::from([("name".into(), "probe.local".into())]);
        let (rc, _, _) = service
            .client()
            .call_with_headers_raw("noded", "topic.subscribe", &headers, "")
            .await
            .unwrap();
        assert_eq!(rc, 0);
        for id in ["publish-first", "publish-second"] {
            let publish = request("noded", "topic.publish", id)
                .with_header("name", "probe.local")
                .with_body(&event.to_wire());
            send(&mut local, &publish).await;
            let reply = receive(&mut local).await;
            assert_eq!(reply.get("id"), Some(id));
            assert_eq!(reply.rc(), Some(0));
            let delivery = service.recv_shared().await.unwrap();
            assert_eq!(delivery.command().topic(), Some("probe.local"));
            assert_local_routing_identity(&delivery);
        }
    })
    .await
    .unwrap();
}

fn with_forged_routing_identity(message: BusMessage) -> BusMessage {
    message
        .with_header("Broker_Origin", "mesh")
        .with_header("Broker_Peer", "forged-peer")
        .with_header("Broker_Service", "forged-service")
}

fn assert_local_routing_identity(delivery: &bus::native_client::VerifiedCommand) {
    assert!(matches!(delivery.caller(), Caller::Local(_)));
    let command = delivery.command();
    assert_eq!(command.header("broker_origin"), Some("local"));
    for name in ["Broker_Origin", "broker_peer", "broker_service"] {
        assert!(
            !command
                .headers
                .keys()
                .any(|key| { key != "broker_origin" && key.eq_ignore_ascii_case(name) })
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_2c_origin_delivers_without_identity_to_enforcing_receiver() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [false, true], false);
        let origin = connect(&roots[0], "legacy", &urls[0], &mut fixture.children[0]).await;
        let service = connect(&roots[1], "echo", &urls[1], &mut fixture.children[1]).await;
        let receive = async {
            let delivery = service.recv_shared().await.unwrap();
            assert_eq!(delivery.command().header("broker_peer"), Some("alpha"));
            assert_eq!(delivery.command().command, "echo.pre-2c");
            assert_eq!(delivery.caller(), Caller::Anonymous);
            service
                .client()
                .send_raw(
                    &BusMessage::new()
                        .with_header("type", "response")
                        .with_header("id", delivery.command().id.as_deref().unwrap())
                        .with_header("rc", "0")
                        .with_body(r#"{"legacy":true}"#),
                )
                .await
                .unwrap();
        };
        let (reply, ()) = tokio::join!(
            origin
                .client()
                .call("echo.beta.bus", "echo.pre-2c", json!({})),
            receive,
        );
        assert_eq!(reply.unwrap(), json!({"legacy":true}));
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_production_brokers_route_verified_native_clients() {
    production_mesh(1, 1, "enforce", false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admission_enforce_routes_to_newer_inventory_with_frame_observe() {
    production_mesh(7, 8, "observe", false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admission_enforce_routes_to_older_inventory_with_frame_observe() {
    production_mesh(7, 6, "observe", false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_session_caller_crosses_an_admitted_bridge() {
    production_mesh(1, 1, "enforce", true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asserted_session_crosses_an_admitted_bridge_as_v2_metadata() {
    production_mesh(1, 1, "enforce", true, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absent_remote_policy_preserves_legacy_delivery_and_history_bytes() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [false; 2], true);
        let ready = connect(&roots[0], "", &urls[0], &mut fixture.children[0]).await;
        let _receiver_ready = connect(&roots[1], "", &urls[1], &mut fixture.children[1]).await;
        let mut origin = raw_citizen(&roots[0], "maild").await;
        let mut citizen = raw_citizen(&roots[1], "maild").await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let subscribed = ready.client()
                    .call("log", "log.props.get", json!({"path": "lifecycle.tap_subscribed"}))
                    .await;
                if subscribed.is_ok_and(|value| value == true) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("history observer did not subscribe");
        let manifest = request("noded", "noded.commands.set", "manifest")
            .with_body(r#"["maild.status"]"#);
        send(&mut origin, &manifest).await;
        assert_eq!(receive(&mut origin).await.rc(), Some(0));

        let call = request("maild.beta.bus", "maild.status", "default-off")
            .with_header("request_id", "wire-proof")
            .with_header("deadline", "4102444800000")
            .with_body("{}");
        send(&mut origin, &call).await;
        let delivery = receive(&mut citizen).await;
        let connection = delivery.get("broker_connection").unwrap();
        let caller_connection = connection.strip_prefix("alpha/").unwrap();
        let delivery_id = delivery.get("id").unwrap();
        // Legacy wire layout from the pre-2c route. Substitute only the
        // connection and request IDs generated by the fixture brokers.
        assert_eq!(delivery.to_wire(), format!(
            "---\nbroker_connection: {connection}\nbroker_origin: mesh\nbroker_peer: alpha\nbroker_service: maild\ncommand: maild.status\ndeadline: 4102444800000\nfrom: bridge-alpha\nhop_limit: 0\nid: {delivery_id}\nrequest_id: wire-proof\nto: maild.beta.bus\ntype: request\n---\n{{}}\n"
        ));
        send(&mut citizen, &response(&delivery)).await;
        assert_eq!(receive(&mut origin).await.rc(), Some(0));

        let history = roots[0].join("log/alpha/bus.jsonl");
        let (line, row) = loop {
            let log = fs::read_to_string(&history).unwrap();
            if let Some(record) = log.lines().find_map(|line| {
                let row: Value = serde_json::from_str(line).ok()?;
                (row["direction"] == "mesh_out" && row["correlation_id"] == "default-off")
                    .then(|| (line.to_owned(), row))
            }) {
                break record;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let legacy_egress = call
            .with_header("broker_connection", caller_connection)
            .with_header("broker_protected", "true")
            .with_header("from", "maild")
            .with_header("mesh_from", "maild");
        let expected = json!({
            "command": "maild.status",
            "correlation_id": "default-off",
            "direction": "mesh_out",
            "dropped_count": 0,
            "from": "maild",
            "kind": "message",
            "message_type": "request",
            "node": "alpha",
            "outcome": "delivered",
            "peer": "beta",
            "rc": null,
            "seq": row["seq"],
            "size": legacy_egress.to_wire().len(),
            "to": "maild.beta.bus",
            "ts_utc": row["ts_utc"],
            "v": 1,
        });
        assert_eq!(line, serde_json::to_string(&expected).unwrap());
    }).await.unwrap();
}

fn spawn_mesh(
    dialler_epoch: u64,
    listener_epoch: u64,
    frame_policy: &str,
    identity: [bool; 2],
    history: bool,
) -> (Fixture, Vec<PathBuf>, Vec<String>) {
    let root = std::env::temp_dir().join(format!(
        "noded-mesh-{}-{:032x}",
        std::process::id(),
        rand::random::<u128>()
    ));
    fs::create_dir(&root).unwrap();
    // Native ingress serves separate UIDs and refuses non-traversable
    // existing ancestors. No directory listing or write access is granted.
    fs::set_permissions(&root, fs::Permissions::from_mode(0o711)).unwrap();
    let mut fixture = Fixture {
        root,
        children: Vec::new(),
    };
    let names = ["alpha", "beta"];
    let ips = ["127.0.0.2", "127.0.0.3"];
    let reservations: Vec<_> = ips
        .iter()
        .map(|ip| TcpListener::bind((*ip, 0)).unwrap())
        .collect();
    let ports: Vec<_> = reservations
        .iter()
        .map(|listener| listener.local_addr().unwrap().port())
        .collect();
    let signing_key = SigningKey::from_bytes(&rand::random::<[u8; 32]>());
    let pubkey = B64.encode(signing_key.verifying_key().to_bytes());
    let payload = InventoryPayload {
        schema_version: 1,
        canonical_encoding: CANONICAL_ENCODING_V1.into(),
        mesh: "example.test".into(),
        subnet: "127.0.0.0/24".into(),
        epoch: 1,
        signed_at: datetime::Utc::now().to_rfc3339(),
        valid_until: (datetime::Utc::now() + datetime::Duration::minutes(10)).to_rfc3339(),
        hub: vec!["alpha".into()],
        verify_keys: vec![VerifyKey {
            key_id: "genesis".into(),
            pubkey: pubkey.clone(),
            key_type: ALG_ED25519.into(),
            status: KeyStatus::Active,
        }],
        members: json!([
            {"name":"alpha", "mesh_ip":ips[0], "bus":true, "status":"active", "noded_port":ports[0],
             "credentials":[{"kind":"d2","pubkey":B64.encode(SigningKey::from_bytes(&[7;32]).verifying_key().to_bytes()),"from_epoch":1,"until_epoch":null}]},
            {"name":"beta", "mesh_ip":ips[1], "bus":true, "status":"active", "noded_port":ports[1],
             "credentials":[{"kind":"d2","pubkey":B64.encode(SigningKey::from_bytes(&[8;32]).verifying_key().to_bytes()),"from_epoch":1,"until_epoch":null}]}
        ]),
        recovery: None,
        recovery_generation: None,
    };
    let mut signed = SignedInventory {
        signatures: vec![InvSignature {
            key_id: "genesis".into(),
            alg: ALG_ED25519.into(),
            sig: B64.encode(signing_key.sign(&payload.canonical_bytes()).to_bytes()),
        }],
        payload,
    };
    let roots: Vec<_> = names.iter().map(|name| fixture.root.join(name)).collect();
    let urls: Vec<_> = ips
        .iter()
        .zip(&ports)
        .map(|(ip, port)| format!("ws://{ip}:{port}/ws"))
        .collect();
    drop(reservations);
    for i in 0..2 {
        signed.payload.epoch = if i == 0 {
            dialler_epoch
        } else {
            listener_epoch
        };
        signed.signatures[0].sig = B64.encode(
            signing_key
                .sign(&signed.payload.canonical_bytes())
                .to_bytes(),
        );
        let root = &roots[i];
        for dir in ["etc/noded", "var/noded", "run", "home", "log"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("etc/noded/genesis.pub"), &pubkey).unwrap();
        fs::write(
            root.join("etc/noded/d2.seed"),
            B64.encode([7 + i as u8; 32]),
        )
        .unwrap();
        fs::set_permissions(
            root.join("etc/noded/d2.seed"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        write(&root.join("var/noded/inventory.signed"), &signed);
        let mut config = json!({
            "node":names[i], "wg_ip":ips[i],
            "noded":{"port":ports[i],"unix_socket":root.join("run/bus.sock"),"admission":"enforce","frame_policy":frame_policy}
        });
        if identity[i] {
            config["noded"]["remote_policy"] = "enforce".into();
        }
        write(&root.join("etc/node.conf.mix"), &config);
        write(
            &root.join("etc/mesh.conf.mix"),
            &json!({"node_name":names[i],"peers":[]}),
        );
        let log = fs::File::create(root.join("noded.log")).unwrap();
        let mut broker = Command::new(env!("CARGO_BIN_EXE_noded"));
        broker.args(["serve", "--no-monitor"]);
        if !history {
            broker.arg("--no-log");
        }
        fixture.children.push(
            broker
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", root.join("home"))
                .env("MIX_ETC", root.join("etc"))
                .env("MIX_VAR", root.join("var"))
                .env("MIX_RUN", root.join("run"))
                .env("MIX_NODE_CONFIG", root.join("etc/node.conf.mix"))
                .env("LOGS_DIRECTORY", root.join("log"))
                .env("RUST_LOG", "info")
                .stdout(Stdio::from(log.try_clone().unwrap()))
                .stderr(Stdio::from(log))
                .spawn()
                .unwrap(),
        );
    }
    (fixture, roots, urls)
}

async fn production_mesh(
    dialler_epoch: u64,
    listener_epoch: u64,
    frame_policy: &str,
    session_caller: bool,
    identity: bool,
) {
    tokio::time::timeout(Duration::from_secs(30), async {
        let (mut fixture, roots, urls) = spawn_mesh(
            dialler_epoch,
            listener_epoch,
            frame_policy,
            [identity; 2],
            false,
        );
        let first = connect(&roots[0], "caller-one", &urls[0], &mut fixture.children[0]).await;
        let second = connect(&roots[0], "caller-two", &urls[0], &mut fixture.children[0]).await;
        let service = connect(&roots[1], "echo", &urls[1], &mut fixture.children[1]).await;
        let session = if session_caller {
            let key = SigningKey::from_bytes(&rand::random::<[u8; 32]>());
            let record = first
                .session_allocate(&key, bus::native_session::Policy::DefaultOpen)
                .await
                .unwrap()
                .record;
            assert!(record.name.starts_with(&format!("t{}-", record.owner_uid)));
            Some(record)
        } else {
            None
        };
        for client in [first.client(), second.client(), service.client()] {
            let inventory = client
                .call("noded", "noded.inventory", json!({}))
                .await
                .unwrap();
            assert_eq!(inventory["posture"], "verified", "{inventory}");
            let peers = client
                .call("noded", "noded.peers", json!({}))
                .await
                .unwrap();
            assert_eq!(peers["source"], "signed-inventory", "{peers}");
            assert!(
                peers["peers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|peer| peer["name"] == "beta" || peer["name"] == "alpha")
            );
        }
        let responder = async {
            let mut checked = false;
            for _ in 0..2 {
                let delivery = service.recv_shared().await.unwrap();
                let command = delivery.command();
                assert_eq!(command.command, "echo.tag");
                let value: Value = serde_json::from_str(&command.body).unwrap();
                if value["tag"] == "one" {
                    checked = true;
                    // These are produced by the real alpha sender and beta
                    // receiver, not supplied by this fixture's request.
                    assert_eq!(
                        command.header("broker_service"),
                        Some(
                            session
                                .as_ref()
                                .map_or("caller-one", |session| session.name.as_str())
                        )
                    );
                    assert_eq!(command.header("broker_peer"), Some("alpha"));
                    assert_eq!(command.header("broker_origin"), Some("mesh"));
                    assert!(
                        delivery.trusted_context().is_none(),
                        "remote session is not a local principal"
                    );
                    if identity {
                        let actual = delivery
                            .delivery_identity()
                            .unwrap()
                            .session
                            .as_ref()
                            .unwrap();
                        let expected = session.as_ref().unwrap();
                        assert_eq!(actual.id, expected.instance_id);
                        assert_eq!(actual.role, expected.role);
                    } else {
                        assert!(delivery.delivery_identity().is_none());
                    }
                }
                service
                    .client()
                    .respond(command, 0, &value.to_string())
                    .await
                    .unwrap();
            }
            if session_caller {
                assert!(checked, "session caller delivery assertions must run");
            }
        };
        // Both fresh connections use the same call counter. The mesh must
        // restore each caller's correlation ID without exchanging their replies.
        let (one, two, ()) = tokio::join!(
            first
                .client()
                .call("echo.beta.bus", "echo.tag", json!({"tag":"one"})),
            second
                .client()
                .call("echo.beta.bus", "echo.tag", json!({"tag":"two"})),
            responder
        );
        assert_eq!(one.unwrap(), json!({"tag":"one"}));
        assert_eq!(two.unwrap(), json!({"tag":"two"}));
        // Alpha's outgoing transport is registered on beta as bridge-alpha.
        // It is visible in discovery but is not a command-serving endpoint.
        for command in ["HELP", "x.ping"] {
            let reply = tokio::time::timeout(
                Duration::from_millis(250),
                service
                    .client()
                    .call_typed("bridge-alpha", command, json!({})),
            )
            .await
            .expect("link refusal must be immediate")
            .unwrap();
            match reply {
                bus::PortReply::AppError { rc, message } => {
                    assert_eq!(rc, 10);
                    assert!(message.contains("UNKNOWN_COMMAND"), "{message}");
                }
                reply => panic!("expected link refusal, got {reply:?}"),
            }
        }
        let drain = async {
            let delivery = service.recv_shared().await.unwrap();
            let command = delivery.command();
            service.client().deregister().await.unwrap();
            service
                .client()
                .respond(command, 16, r#"{"error_code":"HANDLER_CANCELLED"}"#)
                .await
                .unwrap();
        };
        let (cancelled, ()) = tokio::join!(
            first
                .client()
                .call_typed("echo.beta.bus", "echo.tag", json!({"tag":"shutdown"})),
            drain,
        );
        match cancelled.unwrap() {
            bus::PortReply::AppError { rc, message } => {
                assert_eq!(rc, 16);
                assert!(message.contains("HANDLER_CANCELLED"), "{message}");
            }
            reply => panic!("expected shutdown refusal, got {reply:?}"),
        }
        assert!(
            first
                .client()
                .call("echo.unknown.bus", "echo.tag", json!({}))
                .await
                .is_err()
        );
        assert_eq!(
            first
                .client()
                .call("noded", "noded.ping", json!({}))
                .await
                .unwrap()["pong"],
            true
        );
        if session_caller {
            // Deregistration refuses an attached session; close disconnects its binding.
            first.client().close().await;
        } else {
            first.client().deregister().await.unwrap();
        }
        second.client().deregister().await.unwrap();
        service.client().close().await;
    })
    .await
    .expect("native two-process mesh acceptance deadline");
}
