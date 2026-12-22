// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Two production brokers, separate roots and verified Unix clients. The hop
//! between brokers is native ABP; the fixture never relays application data.
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use bus::native_client::{BrokerAccount, NodedClient, UnixConnectOptions, UnixConnectOutcome};
use bus::native_session::{
    AgentMarker, AssertedAccount, Caller, DELIVERY_IDENTITY_ADVERTISEMENT, HexBytes,
    ORIGIN_ASSERTION_HEADER, OriginAssertion, PRINCIPAL_HEADER, REMOTE_VERDICT_HEADER,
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
use tokio::io::{AsyncRead, AsyncWrite};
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
    let stderr = startup_refusal_stderr(None, "off", "enforce");
    assert!(stderr.contains("no identity source"), "{stderr}");
}

#[test]
fn unknown_remote_policy_is_refused_at_startup() {
    let stderr = startup_refusal_stderr(Some("unknown"), "off", "enforce");
    assert!(
        stderr.contains("noded.remote_policy must be off, observe or enforce"),
        "{stderr}"
    );
}

#[test]
fn identity_link_observe_requires_enforced_admission() {
    for admission in ["off", "observe"] {
        let stderr = startup_refusal_stderr(Some("observe"), admission, "off");
        assert!(
            stderr.contains("noded.remote_policy observe requires admission enforce"),
            "{stderr}"
        );
    }
}

fn startup_refusal_stderr(
    remote_policy: Option<&str>,
    admission: &str,
    frame_policy: &str,
) -> String {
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
    let mut settings = json!({"node":"alpha","wg_ip":"127.0.0.1","noded":{"port":0,"frame_policy":frame_policy,"admission":admission,"unix_socket":fixture.root.join("run/bus.sock")}});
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

async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    message: &BusMessage,
) {
    socket
        .send(Message::Text(message.to_wire().into()))
        .await
        .unwrap();
}

async fn receive<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) -> BusMessage {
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

async fn fixture_dial(
    url: &str,
    advertised: bool,
) -> WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let (mut link, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let challenge = receive(&mut link).await;
    assert_eq!(challenge.command_name(), Some("noded.admit.challenge"));
    let body: Value = serde_json::from_str(&challenge.body).unwrap();
    assert_eq!(body[DELIVERY_IDENTITY_ADVERTISEMENT], 2);
    let seed = Some(mesh::seed::D2Seed::new([7; 32]));
    let wire =
        mesh::build_admit_response(&challenge, "alpha", &seed, "beta", "example.test", 1).unwrap();
    let mut proof = bus::parse(&wire).unwrap();
    if advertised {
        let mut body: Value = serde_json::from_str(&proof.body).unwrap();
        body[DELIVERY_IDENTITY_ADVERTISEMENT] = 2.into();
        proof.body = body.to_string();
    }
    send(&mut link, &proof).await;

    let mut register = BusMessage::new()
        .with_header("command", "noded.register")
        .with_header("to", "noded");
    register.originate_mesh("alpha");
    register.set("from", "bridge-alpha");
    send(&mut link, &register).await;
    assert_eq!(receive(&mut link).await.rc(), Some(0));
    link
}

fn fixture_assertion(origin: &str) -> String {
    OriginAssertion {
        origin_node: origin.into(),
        broker_epoch: HexBytes([1; 16]),
        account: AssertedAccount {
            name: "root".into(),
            uid: 0,
            name_resolved: true,
        },
        session: None,
        agent: AgentMarker::Unclassified,
    }
    .encode()
    .unwrap()
}

fn fixture_call(id: &str, assertion: &str) -> BusMessage {
    let mut message = request("echo.beta.bus", "echo.identity", id)
        .with_header("from", "fixture")
        .with_header(ORIGIN_ASSERTION_HEADER, assertion);
    message.originate_mesh("alpha");
    message
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identity_link_enforce_requires_current_advertisement() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (mut fixture, roots, urls, _) =
            spawn_mesh_with_policies([1, 1], "enforce", [None, Some("enforce")], false, Some(0));
        let service = connect(&roots[1], "echo", &urls[1], &mut fixture.children[0]).await;
        for advertised in [true, false] {
            let mut link = fixture_dial(&urls[1], advertised).await;
            send(
                &mut link,
                &fixture_call("root", &fixture_assertion("alpha")),
            )
            .await;
            let delivery = service.recv_shared().await.unwrap();
            assert_eq!(delivery.command().header("broker_peer"), Some("alpha"));
            assert!(delivery.command().header(ORIGIN_ASSERTION_HEADER).is_none());
            if advertised {
                let identity = delivery.delivery_identity().unwrap();
                assert_eq!(identity.account.name, "root");
                assert_eq!(identity.account.uid, 0);
            } else {
                assert_eq!(delivery.caller(), Caller::Anonymous);
            }
            service
                .client()
                .respond(delivery.command(), 0, "{}")
                .await
                .unwrap();
            assert_eq!(receive(&mut link).await.rc(), Some(0));
            let info = service
                .client()
                .call("noded", "noded.info", json!({}))
                .await
                .unwrap();
            assert_eq!(
                info["meta"]["unadvertised_origin_assertion_total"],
                u8::from(!advertised)
            );
            assert_eq!(
                info["meta"]["delivery_identity_links"],
                json!([{"peer":"alpha","direction":"inbound","advertised":advertised}])
            );

            if advertised {
                send(
                    &mut link,
                    &fixture_call("transit", &fixture_assertion("gamma")),
                )
                .await;
                let refused = receive(&mut link).await;
                assert_eq!(refused.rc(), Some(10));
                assert_eq!(refused.get("error"), Some("invalid_origin_assertion"));
            }
            link.close(None).await.unwrap();
            loop {
                let info = service
                    .client()
                    .call("noded", "noded.info", json!({}))
                    .await
                    .unwrap();
                if info["meta"]["delivery_identity_links"] == json!([]) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identity_link_observe_delivers_invalid_repeated_and_transit_assertions() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (mut fixture, roots, urls, _) =
            spawn_mesh_with_policies([1, 1], "off", [None, Some("observe")], false, Some(0));
        let service = connect(&roots[1], "echo", &urls[1], &mut fixture.children[0]).await;
        let mut link = fixture_dial(&urls[1], true).await;
        let direct = fixture_assertion("alpha");
        let header = format!("{ORIGIN_ASSERTION_HEADER}: {direct}\n");
        let repeated =
            fixture_call("repeated", &direct)
                .to_wire()
                .replacen(&header, &header.repeat(2), 1);
        for wire in [
            fixture_call("invalid", "{").to_wire(),
            repeated,
            fixture_call("transit", &fixture_assertion("gamma")).to_wire(),
            fixture_call("valid", &direct).to_wire(),
        ] {
            link.send(Message::Text(wire.into())).await.unwrap();
            let delivery = service.recv_shared().await.unwrap();
            assert_eq!(delivery.command().header("broker_peer"), Some("alpha"));
            assert!(delivery.command().header(ORIGIN_ASSERTION_HEADER).is_none());
            assert_eq!(delivery.caller(), Caller::Anonymous);
            service
                .client()
                .respond(delivery.command(), 0, "{}")
                .await
                .unwrap();
            assert_eq!(receive(&mut link).await.rc(), Some(0));
        }
        let info = service
            .client()
            .call("noded", "noded.info", json!({}))
            .await
            .unwrap();
        assert_eq!(info["meta"]["invalid_origin_assertion_total"], 3);
        assert_eq!(info["meta"]["unadvertised_origin_assertion_total"], 0);
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identity_link_malformed_challenges_fail_cleanly() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (mut fixture, roots, urls, listener) =
            spawn_mesh_with_policies([1, 1], "enforce", [Some("enforce"), None], false, Some(1));
        let listener = listener.unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let origin = connect(&roots[0], "caller", &urls[0], &mut fixture.children[0]).await;
        let headers = Default::default();
        for body in ["[]", "null", "42", r#""string""#] {
            let peer = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut link = tokio_tungstenite::accept_async(stream).await.unwrap();
                send(
                    &mut link,
                    &request("noded", "noded.admit.challenge", "malformed").with_body(body),
                )
                .await;
                let next = receive(&mut link).await;
                assert_eq!(
                    next.command_name(),
                    Some("noded.identity.challenge"),
                    "{body}"
                );
                link.close(None).await.unwrap();
            };
            let (reply, ()) = tokio::join!(
                origin.client().call_with_headers_raw(
                    "echo.beta.bus",
                    "echo.identity",
                    &headers,
                    "{}",
                ),
                peer,
            );
            let (rc, _, error) = reply.unwrap();
            assert_eq!(rc, 10, "{body}");
            assert!(
                error
                    .unwrap()
                    .contains("Dialled peer did not prove its identity"),
                "{body}"
            );
            let info = origin
                .client()
                .call("noded", "noded.info", json!({}))
                .await
                .unwrap();
            assert_eq!(info["meta"]["delivery_identity_links"], json!([]), "{body}");
        }
        let log = fs::read_to_string(roots[0].join("noded.log")).unwrap();
        assert!(!log.contains("panicked at"), "{log}");
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identity_link_dialler_interoperates_with_main_and_gates_outbound_assertions() {
    tokio::time::timeout(Duration::from_secs(20), async {
        for advertised in [false, true] {
            let (mut fixture, roots, urls, listener) = spawn_mesh_with_policies(
                [1, 1],
                "enforce",
                [Some("enforce"), None],
                false,
                Some(1),
            );
            let listener = listener.unwrap();
            listener.set_nonblocking(true).unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let origin = connect(&roots[0], "caller", &urls[0], &mut fixture.children[0]).await;
            let mut raw = raw_citizen(&roots[0], "raw-caller").await;
            let forged_account = fixture_assertion("alpha");
            let forged_call = forged(request("echo.beta.bus", "echo.identity", "call"))
                .with_header("BROKER_ACCOUNT", &forged_account)
                .with_body("{}");
            let mut forged_event = forged_call.clone();
            forged_event.set("type", "event");
            forged_event.set("command", "echo.identity-event");
            let inventory: SignedInventory = serde_json::from_slice(
                &fs::read(roots[0].join("var/noded/inventory.signed")).unwrap(),
            )
            .unwrap();
            let members = inventory
                .payload
                .members
                .as_array()
                .unwrap()
                .iter()
                .map(|member| (member["name"].as_str().unwrap().to_owned(), member.clone()))
                .collect();
            let authority = mesh_trust::identity::KeyAuthority::new(&members, 1, 0);
            let listener = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut link = tokio_tungstenite::accept_async(stream).await.unwrap();
                let mut body = json!({
                    "admit_version": mesh_trust::admission::ADMIT_DOMAIN_V1,
                    "mesh_fqdn": "example.test",
                    "verifying_broker_node": "beta",
                    "inventory_epoch": 1,
                    "session_id": B64.encode([1; 16]),
                    "server_nonce": B64.encode([2; 32]),
                    "profile": "origin-only",
                });
                if advertised {
                    body[DELIVERY_IDENTITY_ADVERTISEMENT] = 2.into();
                }
                let challenge = BusMessage::new()
                    .with_header("command", "noded.admit.challenge")
                    .with_header("type", "request")
                    .with_header("from", "beta")
                    .with_header("id", "adm-0")
                    .with_body(&body.to_string());
                send(&mut link, &challenge).await;
                let proof = receive(&mut link).await;
                assert_eq!(proof.command_name(), Some("noded.admit.response"));
                assert_eq!(proof.get("id"), Some("adm-0"));
                let proof_body: Value = serde_json::from_str(&proof.body).unwrap();
                assert_eq!(proof_body[DELIVERY_IDENTITY_ADVERTISEMENT], 2);
                assert!(
                    authority
                        .authenticate_response(&body, &proof_body, "alpha")
                        .is_some()
                );

                let reverse = receive(&mut link).await;
                assert_eq!(reverse.command_name(), Some("noded.identity.challenge"));
                let seed = Some(mesh::seed::D2Seed::new([8; 32]));
                let wire =
                    mesh::build_admit_response(&reverse, "beta", &seed, "alpha", "example.test", 1)
                        .unwrap();
                let mut proof = bus::parse(&wire).unwrap();
                proof.set("command", "noded.identity.response");
                send(&mut link, &proof).await;
                let register = receive(&mut link).await;
                assert_eq!(register.command_name(), Some("noded.register"));
                assert_eq!(register.from_addr(), Some("bridge-alpha"));
                for command in ["echo.identity", "echo.identity-event"] {
                    let mut frame = receive(&mut link).await;
                    assert_eq!(frame.command_name(), Some(command));
                    if advertised {
                        let wire = frame.to_wire();
                        assert_ne!(
                            frame.get(ORIGIN_ASSERTION_HEADER),
                            Some(forged_account.as_str())
                        );
                        let stamped = OriginAssertion::take(&mut frame, &wire, "alpha")
                            .unwrap()
                            .unwrap();
                        assert_ne!(stamped.broker_epoch, HexBytes([1; 16]));
                    }
                    assert_no_forged_headers(&frame);
                    assert!(
                        !frame
                            .headers
                            .keys()
                            .any(|key| key.eq_ignore_ascii_case(PRINCIPAL_HEADER))
                    );
                    if command == "echo.identity" {
                        send(
                            &mut link,
                            &response(&frame)
                                .with_header("from", "beta.bus")
                                .with_body("{}"),
                        )
                        .await;
                    }
                }
                link
            };
            let client = async {
                send(&mut raw, &forged_call).await;
                let reply = receive(&mut raw).await;
                assert_eq!(reply.rc(), Some(0));
                assert_eq!(reply.body.trim(), "{}");
                send(&mut raw, &forged_event).await;
            };
            let ((), _link) = tokio::join!(client, listener);
            let info = origin
                .client()
                .call("noded", "noded.info", json!({}))
                .await
                .unwrap();
            assert_eq!(
                info["meta"]["delivery_identity_links"],
                json!([{"peer":"beta","direction":"outbound","advertised":advertised}])
            );
        }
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
    let (fixture, roots, urls, _) = spawn_mesh_with_policies(
        [dialler_epoch, listener_epoch],
        frame_policy,
        identity.map(|enforce| enforce.then_some("enforce")),
        history,
        None,
    );
    (fixture, roots, urls)
}

fn spawn_mesh_with_policies(
    epochs: [u64; 2],
    frame_policy: &str,
    identity: [Option<&str>; 2],
    history: bool,
    fixture_index: Option<usize>,
) -> (Fixture, Vec<PathBuf>, Vec<String>, Option<TcpListener>) {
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
    let mut fixture_listener = None;
    for (i, reservation) in reservations.into_iter().enumerate() {
        if fixture_index == Some(i) {
            fixture_listener = Some(reservation);
        }
    }
    for i in 0..2 {
        if fixture_index == Some(i) {
            continue;
        }
        signed.payload.epoch = epochs[i];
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
        if let Some(policy) = identity[i] {
            config["noded"]["remote_policy"] = policy.into();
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
    (fixture, roots, urls, fixture_listener)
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
