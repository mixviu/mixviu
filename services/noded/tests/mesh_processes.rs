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

#[path = "../../../tests/lib/ports.rs"]
mod ports;
use ports::Start as _;

#[test]
#[cfg(target_os = "linux")]
fn reservations_are_unique_below_the_ephemeral_range_and_hold_both_protocols() {
    use std::io::ErrorKind;
    use std::net::{TcpStream, UdpSocket};

    let ephemeral_start: u16 = fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let first = ports::reserve("127.0.0.4");
    let first_address = first.local_addr().unwrap();
    assert_eq!(
        TcpStream::connect(first_address).unwrap_err().kind(),
        ErrorKind::ConnectionRefused
    );
    ports::release(first);
    let second = ports::reserve("127.0.0.4");
    let second_address = second.local_addr().unwrap();

    let both = ports::reserve_tcp_udp("127.0.0.4");
    let address = both.0.local_addr().unwrap();
    assert_ne!(first_address.port(), second_address.port());
    assert_ne!(first_address.port(), address.port());
    assert_ne!(second_address.port(), address.port());
    assert!(first_address.port() < ephemeral_start);
    assert!(second_address.port() < ephemeral_start);
    assert!(address.port() < ephemeral_start);
    assert_eq!(both.1.local_addr().unwrap(), address);
    assert_eq!(
        ports::hold(address).unwrap_err().kind(),
        ErrorKind::AddrInUse
    );
    assert_eq!(
        UdpSocket::bind(address).unwrap_err().kind(),
        ErrorKind::AddrInUse
    );
    ports::release(both);
}

/// Other tests start children all the time, and each holds copies of this
/// process's sockets for a moment.
#[test]
fn a_released_port_is_free_at_once() {
    let first = ports::reserve("127.0.0.4");
    let address = first.local_addr().unwrap();
    ports::release(first);
    std::thread::scope(|scope| {
        let starters: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    for _ in 0..100 {
                        Command::new("true").start().unwrap().wait().unwrap();
                    }
                })
            })
            .collect();
        while !starters.iter().all(|starter| starter.is_finished()) {
            ports::release(ports::hold(address).unwrap());
        }
    });
}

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
fn remote_enforcement_refuses_startup_when_admission_is_off() {
    let stderr = startup_refusal_stderr(Some("enforce"), "off", "enforce");
    assert!(
        stderr.contains("noded.remote_policy enforce requires admission and frame_policy enforce"),
        "{stderr}"
    );
}

#[test]
fn wildcard_standing_allow_is_refused_at_startup() {
    let stderr = startup_refusal_for_settings(json!({
        "remote_policy":"observe",
        "admission":"enforce",
        "frame_policy":"observe",
        "remote":{"allow":[{
            "node":"beta","account":"*","service":"probe","commands":["probe.poke"],
            "transport":"ws-d2","note":"example flow"
        }]}
    }));
    assert!(
        stderr.contains("standing allow requires one named account"),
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
    let mut settings = json!({"frame_policy":frame_policy,"admission":admission});
    if let Some(policy) = remote_policy {
        settings["remote_policy"] = policy.into();
    }
    startup_refusal_for_settings(settings)
}

fn startup_refusal_for_settings(mut noded: Value) -> String {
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
    noded["port"] = 0.into();
    noded["unix_socket"] = json!(fixture.root.join("run/bus.sock"));
    let settings = json!({"node":"alpha","wg_ip":"127.0.0.1","noded":noded});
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
        .start_for_output()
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
    register_citizen_with_meta(root, name, json!({})).await
}

async fn register_citizen_with_meta(
    root: &Path,
    name: &str,
    meta: Value,
) -> (RawCitizen, BusMessage) {
    let stream = UnixStream::connect(root.join("run/bus.sock"))
        .await
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::client_async("ws://localhost/ws", stream)
        .await
        .unwrap();
    let registration = request("noded", "noded.register", "register")
        .with_header("from", name)
        .with_body(&meta.to_string());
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
        send(&mut legacy, &request("noded", "noded.commands.set", "kinds")
            .with_body(r#"[{"name":"legacy.echo","kind":"query"}]"#)).await;
        assert_eq!(receive(&mut legacy).await.rc(), Some(0));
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
            .with_body(r#"[{"name":"legacy.echo","kind":"query"}]"#);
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
        declare_query(&service, "echo.tag").await;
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
        assert_eq!(identity.kind, Some(bus::native_session::RemoteKind::Query));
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
        declare_query(&service, "echo.pre-2c").await;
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
    listener_posture: &str,
) -> WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let (mut link, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let challenge = receive(&mut link).await;
    assert_eq!(challenge.command_name(), Some("noded.admit.challenge"));
    let body: Value = serde_json::from_str(&challenge.body).unwrap();
    assert_eq!(
        body[DELIVERY_IDENTITY_ADVERTISEMENT].as_u64(),
        (listener_posture != "off").then_some(2)
    );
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
async fn unadvertised_origin_counter_moves_in_every_identity_posture() {
    tokio::time::timeout(Duration::from_secs(20), async {
        for posture in ["off", "observe", "enforce"] {
            let (mut fixture, roots, urls, _) =
                spawn_mesh_with_policies([1, 1], "enforce", [None, Some(posture)], false, Some(0));
            let service = connect(&roots[1], "echo", &urls[1], &mut fixture.children[0]).await;
            declare_query(&service, "echo.identity").await;
            let mut link = fixture_dial(&urls[1], false, posture).await;

            let before = service
                .client()
                .call("noded", "noded.info", json!({}))
                .await
                .unwrap();
            send(
                &mut link,
                &fixture_call("unadvertised", &fixture_assertion("alpha")),
            )
            .await;
            let delivery = service.recv_shared().await.unwrap();
            assert!(delivery.command().header(ORIGIN_ASSERTION_HEADER).is_none());
            assert_eq!(delivery.caller(), Caller::Anonymous);
            service
                .client()
                .respond(delivery.command(), 0, "{}")
                .await
                .unwrap();
            assert_eq!(receive(&mut link).await.rc(), Some(0));

            let after = service
                .client()
                .call("noded", "noded.info", json!({}))
                .await
                .unwrap();
            for (before, after) in [
                (
                    &before["meta"]["unadvertised_origin_assertion_total"],
                    &after["meta"]["unadvertised_origin_assertion_total"],
                ),
                (
                    &before["meta"]["refusal_totals"]["frame_refusals"],
                    &after["meta"]["refusal_totals"]["frame_refusals"],
                ),
            ] {
                assert_eq!(
                    after.as_u64().unwrap(),
                    before.as_u64().unwrap() + 1,
                    "{posture}"
                );
            }
        }
    })
    .await
    .expect("unadvertised-origin accounting fixture timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identity_link_enforce_requires_current_advertisement() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (mut fixture, roots, urls, _) =
            spawn_mesh_with_policies([1, 1], "enforce", [None, Some("enforce")], false, Some(0));
        let service = connect(&roots[1], "echo", &urls[1], &mut fixture.children[0]).await;
        declare_query(&service, "echo.identity").await;
        for advertised in [true, false] {
            let mut link = fixture_dial(&urls[1], advertised, "enforce").await;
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
        let mut link = fixture_dial(&urls[1], true, "observe").await;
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
                    } else {
                        assert!(frame.get(ORIGIN_ASSERTION_HEADER).is_none(), "{command}");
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
        let registration = request("noded", "noded.register", "legacy-register")
            .with_header("from", "maild")
            .with_header("principal_versions", "[2]");
        send(&mut origin, &registration).await;
        let registered = receive(&mut origin).await;
        assert_eq!(registered.rc(), Some(0));
        assert_eq!(registered.body, r#"{"registered": "maild"}"#);
        let (rc, ping) = operator(&mut origin, "noded.ping", json!({})).await;
        assert_eq!(rc, 0);
        assert!(ping.pointer("/meta/remote_policy").is_none());
        assert!(ping.get("remote_policy").is_none());
        assert!(ping["extensions"].get("delivery-identity").is_none());
        let mut local = raw_citizen(&roots[0], "local-probe").await;
        let local_call = request("local-probe", "probe.local", "local-off").with_body("{}");
        send(&mut origin, &local_call).await;
        let local_delivery = receive(&mut local).await;
        let local_connection = local_delivery.get("broker_connection").unwrap();
        let local_id = local_delivery.get("id").unwrap();
        let local_principal = local_delivery.get(PRINCIPAL_HEADER).unwrap();
        let principal: Value = serde_json::from_str(local_principal).unwrap();
        let legacy_principal = json!({
            "version": 1,
            "assurance": "local-unix",
            "owner_node": "alpha",
            "unix_uid": unsafe { libc::geteuid() },
            "unix_gid": unsafe { libc::getegid() },
            "peer_pid": std::process::id(),
            "broker_epoch": principal["broker_epoch"],
            "connection_id": principal["connection_id"],
            "session": null
        });
        assert_eq!(principal, legacy_principal);
        let expected = local_call
            .with_header("broker_connection", local_connection)
            .with_header("broker_origin", "local")
            .with_header(PRINCIPAL_HEADER, local_principal)
            .with_header("from", "maild")
            .with_header("id", local_id);
        assert_eq!(local_delivery.to_wire(), expected.to_wire());
        send(&mut local, &response(&local_delivery)).await;
        assert_eq!(receive(&mut origin).await.rc(), Some(0));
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
            .with_header("principal_versions", "[2]")
            .with_body(r#"["maild.status"]"#);
        send(&mut origin, &manifest).await;
        let manifest_reply = receive(&mut origin).await;
        assert_eq!(manifest_reply.rc(), Some(0));
        assert!(manifest_reply.body.is_empty());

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
    let mut reservations: Vec<_> = ips.iter().map(|ip| Some(ports::reserve(ip))).collect();
    let ports: Vec<_> = reservations
        .iter()
        .map(|held| held.as_ref().unwrap().local_addr().unwrap().port())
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
    // The fixture answers from the start, before the other broker dials it.
    let fixture_listener = fixture_index.map(|i| {
        let held = reservations[i].take().unwrap();
        held.listen(16).unwrap().into_std().unwrap()
    });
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
        ports::release(reservations[i].take().unwrap());
        fixture.children.push(spawn_broker(root, history));
    }
    (fixture, roots, urls, fixture_listener)
}

fn broker_command(root: &Path, history: bool) -> Command {
    let mut broker = Command::new(env!("CARGO_BIN_EXE_noded"));
    broker.args(["serve", "--no-monitor"]);
    if !history {
        broker.arg("--no-log");
    }
    broker
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("MIX_ETC", root.join("etc"))
        .env("MIX_VAR", root.join("var"))
        .env("MIX_RUN", root.join("run"))
        .env("MIX_NODE_CONFIG", root.join("etc/node.conf.mix"))
        .env("LOGS_DIRECTORY", root.join("log"))
        .env("RUST_LOG", "info");
    broker
}

fn spawn_broker(root: &Path, history: bool) -> Child {
    let log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(root.join("noded.log"))
        .unwrap();
    broker_command(root, history)
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log))
        .start()
        .unwrap()
}

async fn declare_query(connection: &bus::native_client::VerifiedConnection, command: &str) {
    connection
        .client()
        .call_with_headers(
            "noded",
            "noded.commands.set",
            &std::collections::BTreeMap::new(),
            &json!([{"name":command,"kind":"query"}]).to_string(),
        )
        .await
        .unwrap();
}

async fn gate_probe(root: &Path) -> RawCitizen {
    let mut probe = raw_citizen(root, "probe").await;
    let manifest = request("noded", "noded.commands.set", "probe-manifest")
        .with_header("principal_versions", "[1,2]")
        .with_body(
            r#"[
            {"name":"probe.peek","kind":"query"},
            {"name":"probe.diary","kind":"private"},
            {"name":"probe.execute","kind":"query","selector":"id"},
            {"name":"probe.history","kind":"query"},
            {"name":"probe.poke","kind":"intent"},
            {"name":"probe.notice","kind":"query"}
        ]"#,
        );
    send(&mut probe, &manifest).await;
    assert_eq!(receive(&mut probe).await.rc(), Some(0));
    probe
}

async fn operator(socket: &mut RawCitizen, command: &str, args: Value) -> (u8, Value) {
    let query = request("noded", command, "operator").with_body(&args.to_string());
    send(socket, &query).await;
    let reply = receive(socket).await;
    assert_eq!(reply.get("id"), Some("operator"));
    (
        reply.rc().unwrap(),
        serde_json::from_str(&reply.body).unwrap(),
    )
}

async fn echo_probe(
    origin: &mut RawCitizen,
    probe: &mut RawCitizen,
    message: &BusMessage,
) -> BusMessage {
    send(origin, message).await;
    let delivery = tokio::time::timeout(Duration::from_secs(2), receive(probe))
        .await
        .expect("probe did not receive permitted call");
    assert_eq!(delivery.command_name(), message.command_name());
    send(probe, &response(&delivery)).await;
    let reply = receive(origin).await;
    assert_eq!(reply.get("id"), message.get("id"));
    assert_eq!(reply.rc(), Some(0), "{}", reply.body);
    assert_no_forged_headers(&reply);
    delivery
}

async fn remote_refused(origin: &mut RawCitizen, message: &BusMessage) -> Value {
    send(origin, message).await;
    let reply = receive(origin).await;
    assert_eq!(reply.get("id"), message.get("id"));
    assert_eq!(reply.rc(), Some(10), "{}", reply.body);
    assert_no_forged_headers(&reply);
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(body["error"], "remote_not_allowed");
    body
}

#[tokio::test]
async fn remote_agent_marker_comes_from_registration_and_reaches_history() {
    use bus::native_session::{AgentMarker, DeliveryIdentity};

    tokio::time::timeout(Duration::from_secs(20), async {
        let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [true; 2], true);
        let _origin = connect(&roots[0], "", &urls[0], &mut fixture.children[0]).await;
        let receiver = connect(&roots[1], "", &urls[1], &mut fixture.children[1]).await;
        history_ready(&receiver).await;
        let mut probe = gate_probe(&roots[1]).await;
        let mut previous = 0;
        for (name, command, meta, marker) in [
            (
                "mcp-s-example-1234",
                "probe.peek",
                json!({}),
                AgentMarker::Unclassified,
            ),
            (
                "plain",
                "probe.notice",
                json!({"meta":{"agent":true}}),
                AgentMarker::Agent,
            ),
        ] {
            let (mut origin, _) = register_citizen_with_meta(&roots[0], name, meta).await;
            let call = request("probe.beta.bus", command, name);
            let delivery = echo_probe(&mut origin, &mut probe, &call).await;
            let identity = DeliveryIdentity::read(&delivery).unwrap().unwrap();
            assert_eq!(identity.agent, marker);
            let row = wait_for_history(&roots[1], "beta", |row| {
                row["direction"] == "mesh_in"
                    && row["caller"]["node"] == "alpha"
                    && row["caller"]["decision"] == "free"
                    && row["seq"].as_u64().is_some_and(|seq| seq > previous)
            })
            .await;
            previous = row["seq"].as_u64().unwrap();
            let agent = &row["caller"]["agent"];
            if marker == AgentMarker::Agent {
                assert!(
                    agent
                        .as_str()
                        .is_some_and(|value| value.starts_with("agent-"))
                );
            } else {
                assert!(agent.is_null(), "{row}");
            }
        }
    })
    .await
    .expect("remote agent registration and history fixture timed out");
}

async fn wait_for_history(root: &Path, node: &str, predicate: impl Fn(&Value) -> bool) -> Value {
    let path = root.join("log").join(node).join("bus.jsonl");
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Ok(log) = fs::read_to_string(&path)
                && let Some(row) = log
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .find(&predicate)
            {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no matching row in {}", path.display()))
}

async fn history_ready(conn: &bus::native_client::VerifiedConnection) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if conn
                .client()
                .call(
                    "log",
                    "log.props.get",
                    json!({"path":"lifecycle.tap_subscribed"}),
                )
                .await
                .is_ok_and(|value| value == true)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("logger did not subscribe");
}

async fn ready_probe(connection: &bus::native_client::VerifiedConnection) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if connection
                .client()
                .call("probe", "probe.count", json!({}))
                .await
                .is_ok_and(|value| value["pokes"].is_number())
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("probe did not answer its local counter command");
}

async fn ready_probe_links(
    connections: &[bus::native_client::VerifiedConnection],
    roots: &[PathBuf],
    observe: bool,
) {
    for (connection, destination) in connections
        .iter()
        .zip(["probe.beta.bus", "probe.alpha.bus"])
    {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if connection
                    .client()
                    .call(destination, "probe.whoami", json!({}))
                    .await
                    .is_ok_and(|reply| {
                        if observe {
                            reply.is_null()
                        } else {
                            reply["kind"] == "query"
                        }
                    })
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            for root in roots {
                let path = root.join("probe.err");
                let stderr = fs::read_to_string(&path).unwrap_or_else(|error| error.to_string());
                eprintln!("{}:\n{stderr}", path.display());
            }
            let expected = if observe {
                "an anonymous reply"
            } else {
                "an attributed query reply"
            };
            panic!("Timed out waiting for {destination} probe.whoami to return {expected}");
        });
    }
}

#[tokio::test]
async fn production_probe_ring_and_printed_grant_command() {
    let test_exe = std::env::current_exe().unwrap();
    let bin = test_exe.parent().unwrap().parent().unwrap();
    let mix = std::env::var_os("MIX_TEST_MIX_EXE").map_or_else(|| bin.join("mix"), PathBuf::from);
    let mixd = std::env::var_os("MIX_TEST_MIXD_EXE")
        .map_or_else(|| mix.with_file_name("mixd"), PathBuf::from);
    if !mix.is_file() || !mixd.is_file() {
        assert!(
            std::env::var_os("MIX_TEST_MIX_EXE").is_none()
                && std::env::var_os("MIX_TEST_MIXD_EXE").is_none(),
            "explicit fixture binaries are missing: mix={}, mixd={}",
            mix.display(),
            mixd.display()
        );
        eprintln!("production probe fixture requires the mix and mixd engines");
        return;
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let account = Command::new("id").arg("-un").start_for_output().unwrap();
    assert!(account.status.success());
    let account = String::from_utf8(account.stdout).unwrap();
    let account = account.trim();
    let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [true; 2], true);
    let prefix = fixture.root.join("prefix");
    fs::create_dir_all(prefix.join("lib/noded")).unwrap();
    for script in ["remote_cli.mix", "operator_read.mix"] {
        fs::copy(
            repo.join("services/noded/scripts").join(script),
            prefix.join("lib/noded").join(script),
        )
        .unwrap();
    }
    let engine_path = format!(
        "{}:{}:/usr/bin:/bin",
        mix.parent().unwrap().display(),
        mixd.parent().unwrap().display()
    );
    let mix_cmd = |root: &Path| {
        let mut command = Command::new(&mix);
        let endpoint = root.join("run/bus.sock");
        command
            .env_clear()
            .env("PATH", &engine_path)
            .env("HOME", root.join("home"))
            .env("MIX_PREFIX", &prefix)
            .env("MIX_NODE_CONFIG", root.join("etc/node.conf.mix"))
            .env("MIX_RUN", root.join("run"))
            .env("MIX_VAR", root.join("var"))
            .env("MIX_BUS_SOCKET", &endpoint)
            .env("MIX_NODED_URL", format!("unix://{}", endpoint.display()))
            .env("MIX_BROKER_ACCOUNT", account);
        command
    };
    let probe_script = repo.join("services/noded/scripts/bus_probe.mix");
    let lint = mix_cmd(&roots[0])
        .arg("lint")
        .arg(&probe_script)
        .start_for_output()
        .unwrap();
    assert!(
        lint.status.success(),
        "{}",
        String::from_utf8_lossy(&lint.stdout)
    );
    let spawn_probe = |root: &Path, script: &Path| {
        let mut probe = mix_cmd(root);
        probe
            .arg("--serve")
            .arg(script)
            .args(["--name", "probe", "--no-prelude"])
            .stderr(fs::File::create(root.join("probe.err")).unwrap());
        probe.start().unwrap()
    };
    let mut ready = Vec::new();
    for (i, root) in roots.iter().enumerate() {
        let connection = connect(root, "", &urls[i], &mut fixture.children[i]).await;
        history_ready(&connection).await;
        fixture.children.push(spawn_probe(root, &probe_script));
        ready_probe(&connection).await;
        ready.push(connection);
    }
    ready_probe_links(&ready, &roots, false).await;
    ready[1]
        .client()
        .call("probe", "probe.publish", json!({}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let counters = ready[1]
                .client()
                .call("probe", "probe.count", json!({}))
                .await
                .unwrap();
            if counters["solicited"] == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("solicited event was delivered");
    let mut origin = raw_citizen(&roots[0], "hint-origin").await;
    let poke = request("probe.beta.bus", "probe.poke", "hint-poke");
    let refused = remote_refused(&mut origin, &poke).await;
    let hint = refused["hint"]["command"].as_str().unwrap();
    let result = mix_cmd(&roots[1])
        .args(["-c", hint])
        .start_for_output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let entry: Value = serde_json::from_slice(&result.stdout).unwrap();
    send(&mut origin, &poke).await;
    let reply = receive(&mut origin).await;
    assert_eq!(reply.rc(), Some(0), "{}", reply.body);
    let receipt: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(receipt["caller"]["allow"], entry["id"]);
    let allowed = wait_for_history(&roots[1], "beta", |row| {
        row["direction"] == "mesh_in"
            && row["caller"]["decision"] == "allowed"
            && row["caller"]["allow"] == entry["id"]
    })
    .await;
    let allowed_seq = allowed["seq"].as_u64().unwrap();
    let result = mix_cmd(&roots[1])
        .args(["remote", "revoke", entry["id"].as_str().unwrap()])
        .start_for_output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let revoked = request("probe.beta.bus", "probe.poke", "hint-revoked");
    remote_refused(&mut origin, &revoked).await;
    wait_for_history(&roots[0], "alpha", |row| {
        row["direction"] == "mesh_out" && row["correlation_id"] == "hint-revoked"
    })
    .await;
    wait_for_history(&roots[1], "beta", |row| {
        row["direction"] == "mesh_in"
            && row["caller"]["decision"] == "refused"
            && row["seq"].as_u64().is_some_and(|seq| seq > allowed_seq)
    })
    .await;
    send(
        &mut origin,
        &request("noded", "noded.deregister", "hint-origin-deregister"),
    )
    .await;
    assert_eq!(receive(&mut origin).await.rc(), Some(0));
    drop(origin);
    let catalogue = fixture.root.join("ring.json");
    let inventory = ["alpha", "beta"]
        .into_iter()
        .zip(&roots)
        .map(|(name, root)| {
            let kind = if name == "alpha" {
                "system"
            } else {
                "desk-session"
            };
            json!({"name":name, "kind":kind, "account":account, "broker_account":account,
            "socket":root.join("run/bus.sock"),
            "history":root.join("log").join(name).join("bus.jsonl")})
        })
        .collect::<Vec<_>>();
    write(&catalogue, &inventory);

    // Finish the frame audit before readiness sends its own cross-node queries.
    let run_ring = |mode, outcome, check| {
        let receipts = fixture.root.join(format!("ring-receipts-{mode}"));
        let output = mix_cmd(&roots[0])
            .arg(repo.join("tools/bus_ring.mix"))
            .arg(&catalogue)
            .arg(&receipts)
            .start_for_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode} ring stdout: {} stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let summary: Value =
            serde_json::from_slice(&fs::read(receipts.join("summary.json")).unwrap()).unwrap();
        assert_eq!(summary["passed"], true, "{summary}");
        let pairs = summary["pairs"].as_array().unwrap();
        assert_eq!(pairs.len(), 2);
        for pair in pairs {
            assert_eq!(pair["outcome"], outcome, "{pair}");
            assert!(
                pair["checks"].as_array().unwrap().contains(&json!(check)),
                "{pair}"
            );
        }
        for name in ["alpha", "beta"] {
            let zero = json!({
                "unadvertised_origin_assertion_total":0,
                "invalid_origin_assertion_total":0
            });
            assert_eq!(summary["identity_counters"][name]["before"], zero);
            assert_eq!(summary["identity_counters"][name]["after"], zero);
        }
    };
    run_ring("enforce", "passed", "T1");

    let output = mix_cmd(&roots[0])
        .args(["remote", "readiness"])
        .arg(&catalogue)
        .start_for_output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let readiness: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(readiness["ready"], false, "{readiness}");
    let nodes = readiness["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    for node in nodes {
        assert_eq!(node["remote_policy"], "enforce", "{node}");
        assert!(node["build"]["git_sha"].is_string(), "{node}");
        assert_eq!(node["unadvertised_origin_assertion_total"], 0);
        assert_eq!(node["invalid_origin_assertion_total"], 0);
        assert_eq!(node["probe_query_errors"], json!([]), "{node}");
    }
    let links = readiness["links"].as_array().unwrap();
    assert_eq!(links.len(), 2);
    assert_eq!(links[0]["origin"], "alpha");
    assert_eq!(links[0]["target"], "beta");
    assert_eq!(links[1]["origin"], "beta");
    assert_eq!(links[1]["target"], "alpha");
    assert!(
        links.iter().all(|link| link["advertised"] == true),
        "{links:?}"
    );
    let output = mix_cmd(&roots[1])
        .arg(repo.join("tools/bus_preflip.mix"))
        .arg(&catalogue)
        .arg("beta")
        .start_for_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["remote_policy"], "enforce");
    assert_eq!(status["ready"], true, "{status}");

    let legacy_script = fixture.root.join("legacy_probe.mix");
    fs::write(
        &legacy_script,
        fs::read_to_string(&probe_script)
            .unwrap()
            .replace(" kind \"query\"", ""),
    )
    .unwrap();
    let beta_probe = &mut fixture.children[roots.len() + 1];
    beta_probe.kill().unwrap();
    beta_probe.wait().unwrap();
    *beta_probe = spawn_probe(&roots[1], &legacy_script);
    ready_probe(&ready[1]).await;
    for command in ["probe.whoami", "probe.count"] {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let reply = ready[0]
                    .client()
                    .call_with_headers_raw_within(
                        "probe.beta.bus",
                        command,
                        &Default::default(),
                        "{}",
                        Duration::from_millis(500),
                    )
                    .await;
                if reply.is_ok_and(|(rc, body, _)| {
                    rc == 10
                        && serde_json::from_str::<Value>(&body).is_ok_and(|body| {
                            body["error"] == "remote_not_allowed" && body["kind"] == "intent"
                        })
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!("Timed out waiting for probe.beta.bus {command} intent refusal")
        });
    }
    let output = mix_cmd(&roots[0])
        .args(["remote", "readiness"])
        .arg(&catalogue)
        .start_for_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let readiness: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(readiness["ready"], false, "{readiness}");
    assert_eq!(readiness["nodes"][0]["probe_query_errors"], json!([]));
    let errors = readiness["nodes"][1]["probe_query_errors"]
        .as_array()
        .unwrap();
    for command in ["probe.whoami", "probe.count"] {
        let expected = format!("{command} is an intent under enforce");
        assert!(
            errors.iter().any(|error| error
                .as_str()
                .is_some_and(|message| message.starts_with(&expected))),
            "{readiness}"
        );
    }

    ready.clear();
    for (i, root) in roots.iter().enumerate() {
        let probe = &mut fixture.children[i + roots.len()];
        probe.kill().unwrap();
        probe.wait().unwrap();
        stop_broker(&mut fixture.children[i]);
        set_remote_mode(root, "observe");
    }
    for (i, root) in roots.iter().enumerate() {
        fixture.children[i] = spawn_broker(root, true);
        let connection = connect(root, "", &urls[i], &mut fixture.children[i]).await;
        history_ready(&connection).await;
        fixture.children[i + roots.len()] = spawn_probe(root, &probe_script);
        ready_probe(&connection).await;
        ready.push(connection);
    }
    ready_probe_links(&ready, &roots, true).await;
    run_ring("observe", "observed", "T9");

    // Model an SSH login whose Unix peer UID gets the public noded.info view.
    let ssh = fixture.root.join("ssh");
    fs::write(
        &ssh,
        format!(
            "#!{}\nprint(json_encode({{info:{{node:\"beta\",meta:{{unadvertised_origin_assertion_total:0}}}}}}))\n",
            mix.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
    let mut redacted = inventory;
    redacted[1] = json!({"name":"beta","host":"beta.example","kind":"desk-session",
        "socket": roots[1].join("run/bus.sock")});
    write(&catalogue, &redacted);
    let output = mix_cmd(&roots[0])
        .env("PATH", format!("{}:{engine_path}", fixture.root.display()))
        .args(["remote", "readiness"])
        .arg(&catalogue)
        .start_for_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let readiness: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(readiness["ready"], false, "{readiness}");
    assert!(
        readiness["nodes"][1]["error"]
            .as_str()
            .unwrap()
            .contains("delivery_identity_links needs a local operator read"),
        "{readiness}"
    );
    assert!(
        status["citizens"]
            .as_array()
            .unwrap()
            .iter()
            .any(|citizen| citizen["name"] == "probe" && citizen["principal_version"] == 2)
    );
}

fn grant(account: &str, commands: &[&str]) -> Value {
    json!({"node":"alpha","account":account,"service":"probe","commands":commands,"seconds":120})
}

fn second_kernel_account(root: &Path, child_test: &str) -> bool {
    use std::os::unix::process::CommandExt;
    // CBC commonly runs Cargo unprivileged. The same subprocess fixture is
    // used by native_session_tests; use the existing isolated nobody account.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("second UID unavailable: test runner has no setuid authority");
        return false;
    }
    let account = unsafe { libc::getpwnam(c"nobody".as_ptr()) };
    assert!(!account.is_null(), "fixture requires the nobody account");
    let (uid, gid) = unsafe { ((*account).pw_uid, (*account).pw_gid) };
    assert_ne!(uid, 0);
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", child_test, "--nocapture"])
        .env_clear()
        .env("NODED_TEST_FIXTURE_ROOT", root)
        .env("NODED_TEST_FIXTURE_UID", uid.to_string())
        .uid(uid)
        .gid(gid)
        .start_for_output()
        .unwrap();
    assert!(
        output.status.success(),
        "second UID proof failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    true
}

#[tokio::test]
#[ignore = "child of the privileged two-account process fixture"]
async fn remote_gate_second_uid_child() {
    let root = PathBuf::from(std::env::var_os("NODED_TEST_FIXTURE_ROOT").unwrap());
    let uid: u32 = std::env::var("NODED_TEST_FIXTURE_UID")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(unsafe { libc::geteuid() }, uid);
    assert_ne!(uid, 0);
    let mut caller = raw_citizen(&root, "second-uid").await;
    remote_refused(
        &mut caller,
        &request("probe.beta.bus", "probe.poke", "second-uid"),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_gate_grant_matrix_transport_events_and_history_privacy() {
    tokio::time::timeout(Duration::from_secs(35), async {
        let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [true; 2], true);
        let origin_ready = connect(&roots[0], "", &urls[0], &mut fixture.children[0]).await;
        let target_ready = connect(&roots[1], "", &urls[1], &mut fixture.children[1]).await;
        history_ready(&origin_ready).await;
        history_ready(&target_ready).await;
        let mut origin = raw_citizen(&roots[0], "origin").await;
        let mut probe = gate_probe(&roots[1]).await;
        let mut admin = raw_citizen(&roots[1], "operator").await;
        let mut observer = raw_citizen(&roots[1], "observer").await;
        let mut tap = raw_citizen(&roots[1], "raw-tap").await;
        assert_eq!(
            operator(
                &mut observer,
                "noded.observe.start",
                json!({
                    "body":"redacted","filter":{"commands":["probe.peek","probe.poke"]}
                })
            )
            .await
            .0,
            0
        );
        assert_eq!(operator(&mut tap, "noded.tap", json!({})).await.0, 0);

        let peek = request("probe.beta.bus", "probe.peek", "gate-peek");
        let identity = bus::native_session::DeliveryIdentity::read(
            &echo_probe(&mut origin, &mut probe, &peek).await,
        )
        .unwrap()
        .unwrap();
        assert_eq!(identity.kind, Some(bus::native_session::RemoteKind::Query));
        assert_eq!(identity.account.uid, unsafe { libc::geteuid() });
        assert_eq!(
            identity.link.transport,
            bus::native_session::MeshTransport::WsD2
        );
        let account = identity.account.name;
        let observation = receive(&mut observer).await;
        assert!(!observation.body.contains("operator_fields"));
        assert!(!observation.body.contains("broker_principal"));
        // A local request gives the tap a positive delivery control.
        send(&mut admin, &request("probe", "probe.local", "tap-control")).await;
        let delivered = receive(&mut probe).await;
        send(&mut probe, &response(&delivered)).await;
        assert_eq!(receive(&mut admin).await.rc(), Some(0));
        assert!(
            tokio::time::timeout(Duration::from_millis(200), receive(&mut tap))
                .await
                .is_err()
        );

        let poke = request("probe.beta.bus", "probe.poke", "gate-poke");
        let refusal = remote_refused(&mut origin, &poke).await;
        let hint = refusal["hint"]["command"].as_str().unwrap();
        let encoded = hint
            .strip_prefix("mix remote grant '")
            .unwrap()
            .strip_suffix('\'')
            .unwrap();
        let args: Value = serde_json::from_str(encoded).unwrap();
        assert_eq!(args["node"], "alpha");
        assert_eq!(args["account"], account);
        assert_eq!(args["service"], "probe");
        assert_eq!(args["commands"], json!(["probe.poke"]));
        assert_eq!(args["transport"], "ws-d2");

        let (rc, discovery) = operator(&mut admin, "noded.actions", json!({})).await;
        assert_eq!(rc, 0);
        let actions = discovery["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 4);
        assert!(actions.iter().all(|row| row["enabled"] == true));
        let (rc, entry) = operator(
            &mut admin,
            "noded.execute",
            json!({"id":"allow.grant", "params":args}),
        )
        .await;
        assert_eq!(rc, 0, "{entry}");
        let (rc, listed) = operator(&mut admin, "noded.execute", json!({"id":"allow.list"})).await;
        assert_eq!(rc, 0);
        assert_eq!(listed, json!([entry]));
        let (rc, shown) = operator(
            &mut admin,
            "noded.execute",
            json!({"id":"allow.show", "params":{"id":entry["id"]}}),
        )
        .await;
        assert_eq!((rc, shown), (0, entry.clone()));
        assert_eq!(
            operator(
                &mut admin,
                "noded.execute",
                json!({"id":"allow.revoke", "params":{"id":entry["id"]}}),
            )
            .await,
            (0, json!({"id":entry["id"]})),
        );

        let discovery_commands = ["noded.list", "noded.inventory"];
        for command in discovery_commands {
            let body = remote_refused(&mut origin, &request("beta.bus", command, command)).await;
            assert!(body.get("hint").is_some(), "{body}");
        }
        let mut discovery_grant = grant(&account, &discovery_commands);
        discovery_grant["service"] = "noded".into();
        let (rc, discovery_grant) =
            operator(&mut admin, "noded.allow.grant", discovery_grant).await;
        assert_eq!(rc, 0, "{discovery_grant}");
        for command in discovery_commands {
            send(&mut origin, &request("beta.bus", command, command)).await;
            let reply = receive(&mut origin).await;
            assert_eq!(reply.rc(), Some(0), "{}", reply.body);
            let body: Value = serde_json::from_str(&reply.body).unwrap();
            match command {
                "noded.list" => assert!(
                    body.as_array()
                        .unwrap()
                        .iter()
                        .any(|row| row["name"] == "probe")
                ),
                "noded.inventory" => assert_eq!(body["posture"], "verified"),
                _ => unreachable!(),
            }
        }
        let history = remote_refused(
            &mut origin,
            &request("beta.bus", "noded.history.identities", "identity-map"),
        )
        .await;
        assert!(history.get("hint").is_none(), "{history}");
        assert_eq!(
            operator(
                &mut admin,
                "noded.allow.revoke",
                json!({"id":discovery_grant["id"]})
            )
            .await
            .0,
            0
        );

        for (command, kind) in [
            ("probe.diary", "private"),
            ("probe.execute", "intent"),
            ("probe.history", "intent"),
            ("probe.mystery", "intent"),
        ] {
            let body =
                remote_refused(&mut origin, &request("probe.beta.bus", command, command)).await;
            assert_eq!(body["kind"], kind);
        }
        for account in ["*", "alice*", "a?ice", "[a]lice", "invalid-account"] {
            let (rc, body) = operator(
                &mut admin,
                "noded.allow.grant",
                grant(account, &["probe.poke"]),
            )
            .await;
            assert_eq!(rc, 10, "{account}");
            assert_eq!(body["error"], "standing allow requires one named account");
        }
        let mut wrong_transport = grant(&account, &["probe.poke"]);
        wrong_transport["transport"] = "tls".into();
        let (rc, _) = operator(&mut admin, "noded.allow.grant", wrong_transport).await;
        assert_eq!(rc, 0);
        remote_refused(&mut origin, &poke).await;
        let (rc, granted) = operator(
            &mut admin,
            "noded.allow.grant",
            grant(&account, &["probe.poke"]),
        )
        .await;
        assert_eq!(rc, 0, "{granted}");
        assert_eq!(granted["transport"], "ws-d2");
        let allowed = echo_probe(&mut origin, &mut probe, &poke).await;
        let identity = bus::native_session::DeliveryIdentity::read(&allowed)
            .unwrap()
            .unwrap();
        assert_eq!(identity.allow.as_deref(), granted["id"].as_str());
        if !second_kernel_account(&roots[0], "remote_gate_second_uid_child") {
            let (rc, _) = operator(
                &mut admin,
                "noded.allow.revoke",
                json!({"id":granted["id"]}),
            )
            .await;
            assert_eq!(rc, 0);
            let other = if account == "nobody" {
                "root"
            } else {
                "nobody"
            };
            let (rc, _) = operator(
                &mut admin,
                "noded.allow.grant",
                grant(other, &["probe.poke"]),
            )
            .await;
            assert_eq!(rc, 0);
            remote_refused(&mut origin, &poke).await;
        }

        let mut selected = grant(&account, &["probe.execute"]);
        selected["ids"] = json!(["a"]);
        assert_eq!(
            operator(&mut admin, "noded.allow.grant", selected).await.0,
            0
        );
        let execute = request("probe.beta.bus", "probe.execute", "gate-execute");
        echo_probe(
            &mut origin,
            &mut probe,
            &execute.clone().with_body(r#"{"id":"a"}"#),
        )
        .await;
        remote_refused(&mut origin, &execute.with_body(r#"{"id":"b"}"#)).await;
        let event = BusMessage::new()
            .with_header("type", "event")
            .with_header("to", "probe.beta.bus")
            .with_header("command", "probe.notice");
        // This event is declared query as an RPC. Directed one-way delivery
        // still needs an allow.
        tokio::time::sleep(Duration::from_secs(1)).await;
        send(&mut origin, &event).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), receive(&mut probe))
                .await
                .is_err()
        );
        assert_eq!(
            operator(
                &mut admin,
                "noded.allow.grant",
                grant(&account, &["probe.notice"])
            )
            .await
            .0,
            0
        );
        send(&mut origin, &event).await;
        assert_eq!(
            receive(&mut probe).await.command_name(),
            Some("probe.notice")
        );

        let topic = "probe.solicited";
        send(
            &mut probe,
            &request("noded", "topic.subscribe", "subscribe").with_header("name", topic),
        )
        .await;
        assert_eq!(receive(&mut probe).await.rc(), Some(0));
        for command in ["topic.publish", "noded.commands.set"] {
            let mut permission = grant(&account, &[command]);
            permission["service"] = "noded".into();
            let (_, body) = operator(&mut admin, "noded.allow.grant", permission).await;
            assert_eq!(body["error"], "invalid_grant");
            let reply = remote_refused(&mut origin, &request("beta.bus", command, command)).await;
            assert!(reply.get("hint").is_none(), "{reply}");
        }
        let topic_event = BusMessage::new()
            .with_header("type", "event")
            .with_header("command", "probe.solicited");
        send(
            &mut admin,
            &request("noded", "topic.publish", "publish")
                .with_header("name", topic)
                .with_header("retain", "false")
                .with_body(&topic_event.to_wire()),
        )
        .await;
        assert_eq!(receive(&mut admin).await.rc(), Some(0));
        assert_eq!(receive(&mut probe).await.get("topic"), Some(topic));

        let row = wait_for_history(&roots[0], "alpha", |row| {
            row["direction"] == "mesh_out" && row["correlation_id"] == "gate-peek"
        })
        .await;
        assert_eq!(row["caller"]["decision"], "free");
        assert_eq!(row["privacy"], "operator");
        let row = wait_for_history(&roots[1], "beta", |row| {
            row["message_type"] == "event" && row["caller"]["decision"] == "refused"
        })
        .await;
        assert_eq!(row["caller"]["account"], format!("{account}@alpha"));
        let row = wait_for_history(&roots[0], "alpha", |row| {
            row["message_type"] == "event" && row["caller"]["decision"] == "unknown"
        })
        .await;
        assert_eq!(row["privacy"], "operator");
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enforce_refuses_undeclared_verb_after_manifest_owner_disconnects() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [true; 2], false);
        let _origin_ready = connect(&roots[0], "", &urls[0], &mut fixture.children[0]).await;
        let target = connect(&roots[1], "", &urls[1], &mut fixture.children[1]).await;
        let mut origin = raw_citizen(&roots[0], "origin").await;
        let mut service = raw_citizen(&roots[1], "probe").await;
        send(
            &mut service,
            &request("noded", "noded.commands.set", "manifest")
                .with_body(r#"[{"name":"probe.peek","kind":"query"}]"#),
        )
        .await;
        assert_eq!(receive(&mut service).await.rc(), Some(0));
        echo_probe(
            &mut origin,
            &mut service,
            &request("probe.beta.bus", "probe.peek", "declared"),
        )
        .await;
        drop(service);

        loop {
            let services = target
                .client()
                .call("noded", "noded.list", json!({}))
                .await
                .unwrap();
            if !services
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["name"] == "probe")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _service = raw_citizen(&roots[1], "probe").await;
        let refusal = remote_refused(
            &mut origin,
            &request("probe.beta.bus", "probe.peek", "undeclared"),
        )
        .await;
        assert_eq!(refusal["kind"], "intent");
    })
    .await
    .expect("manifest disconnect regression timed out");
}

fn stop_broker(child: &mut Child) {
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    assert!(child.wait().unwrap().success());
}

fn set_remote_mode(root: &Path, mode: &str) {
    let path = root.join("etc/node.conf.mix");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["noded"]["remote_policy"] = mode.into();
    write(&path, &config);
}

#[tokio::test]
async fn observe_with_no_log_skips_history_permissions_and_creates_no_history() {
    let history_enabled = false;
    let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [false; 2], history_enabled);
    let stop = |child: &mut Child| {
        child.kill().unwrap();
        child.wait().unwrap();
    };
    stop(&mut fixture.children[1]);
    set_remote_mode(&roots[1], "observe");
    let history = roots[1].join("log/beta/bus.jsonl");
    fs::create_dir_all(history.parent().unwrap()).unwrap();
    fs::write(&history, "untouched").unwrap();
    fs::set_permissions(&history, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        broker_command(&roots[1], history_enabled)
            .get_args()
            .any(|arg| arg == "--no-log")
    );
    fixture.children[1] = spawn_broker(&roots[1], history_enabled);
    connect(&roots[1], "", &urls[1], &mut fixture.children[1]).await;
    stop(&mut fixture.children[1]);
    assert_eq!(fs::read_to_string(&history).unwrap(), "untouched");
    fs::remove_file(&history).unwrap();
    fixture.children[1] = spawn_broker(&roots[1], history_enabled);
    connect(&roots[1], "", &urls[1], &mut fixture.children[1]).await;
    stop(&mut fixture.children[1]);
    assert!(!history.exists());
}

#[tokio::test]
async fn allow_commands_reply_with_an_error_when_remote_policy_is_off() {
    let history_enabled = false;
    let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [false; 2], history_enabled);
    let _ready = connect(&roots[1], "", &urls[1], &mut fixture.children[1]).await;
    let mut admin = raw_citizen(&roots[1], "operator").await;
    for command in [
        "noded.allow.grant",
        "noded.allow.revoke",
        "noded.allow.list",
    ] {
        let (rc, body) = tokio::time::timeout(
            Duration::from_secs(2),
            operator(&mut admin, command, json!({})),
        )
        .await
        .unwrap_or_else(|_| panic!("{command} must reply in off mode"));
        assert_eq!(rc, 10, "{command}");
        assert_eq!(body["error"], "remote_policy_off", "{command}");
    }
}

#[tokio::test]
#[ignore = "requires root to exercise a second kernel UID"]
async fn authenticated_non_operator_cannot_list_or_grant_allows() {
    assert_eq!(
        unsafe { libc::geteuid() },
        0,
        "run as root to exercise a second kernel UID"
    );
    tokio::time::timeout(Duration::from_secs(20), async {
        let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [false, true], false);
        for (i, root) in roots.iter().enumerate() {
            let _ready = connect(root, "", &urls[i], &mut fixture.children[i]).await;
        }
        let mut admin = raw_citizen(&roots[1], "operator").await;
        let mut seeded = grant("root", &["probe.poke"]);
        seeded["transport"] = "ws-d2".into();
        let (rc, entry) = operator(&mut admin, "noded.allow.grant", seeded).await;
        assert_eq!(rc, 0, "{entry}");
        let (rc, before) = operator(&mut admin, "noded.allow.list", json!({})).await;
        assert_eq!(rc, 0);
        assert_eq!(before, json!([entry]));

        for root in &roots {
            assert!(second_kernel_account(root, "non_operator_allow_child"));
        }

        let (rc, after) = operator(&mut admin, "noded.allow.list", json!({})).await;
        assert_eq!(rc, 0);
        assert_eq!(after, before);
        eprintln!("operator refusal proven with a second kernel UID in both postures");
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "child of the privileged operator refusal process fixture"]
async fn non_operator_allow_child() {
    let root = PathBuf::from(std::env::var_os("NODED_TEST_FIXTURE_ROOT").unwrap());
    let uid: u32 = std::env::var("NODED_TEST_FIXTURE_UID")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(unsafe { libc::geteuid() }, uid);
    assert_ne!(uid, 0);
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut caller = raw_citizen(&root, "second-uid").await;
        let (rc, info) = operator(&mut caller, "noded.info", json!({})).await;
        assert_eq!(rc, 0);
        let meta = &info["meta"];
        assert!(meta["unadvertised_origin_assertion_total"].is_u64());
        assert!(meta.get("delivery_identity_links").is_none());
        assert!(meta.get("invalid_origin_assertion_total").is_none());
        assert!(
            meta["refusal_totals"]
                .get("malformed_remote_verdicts")
                .is_none()
        );
        let mut new_grant = grant("root", &["probe.other"]);
        new_grant["transport"] = "ws-d2".into();
        for (command, args) in [
            ("noded.allow.list", json!({})),
            ("noded.allow.grant", new_grant),
        ] {
            let (rc, body) = operator(&mut caller, command, args).await;
            assert_eq!(rc, 10, "{command}");
            assert_eq!(body, json!({"error":"local_only"}), "{command}");
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_gate_observe_enforce_rollback_persists_revokes_and_expires() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let (mut fixture, roots, urls) = spawn_mesh(1, 1, "enforce", [true; 2], true);
        let origin_ready = connect(&roots[0], "", &urls[0], &mut fixture.children[0]).await;
        let target_ready = connect(&roots[1], "", &urls[1], &mut fixture.children[1]).await;
        history_ready(&target_ready).await;
        let mut origin = raw_citizen(&roots[0], "origin").await;
        let mut probe = gate_probe(&roots[1]).await;
        let peek = request("probe.beta.bus", "probe.peek", "flip-peek");
        let delivery = echo_probe(&mut origin, &mut probe, &peek).await;
        let account = bus::native_session::DeliveryIdentity::read(&delivery)
            .unwrap()
            .unwrap()
            .account
            .name;
        drop(probe);
        stop_broker(&mut fixture.children[1]);
        set_remote_mode(&roots[1], "observe");
        let history = roots[1].join("log/beta/bus.jsonl");
        fs::set_permissions(&history, fs::Permissions::from_mode(0o644)).unwrap();
        let result = broker_command(&roots[1], true).start_for_output().unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("history file mode is loose"));
        fs::set_permissions(&history, fs::Permissions::from_mode(0o600)).unwrap();
        fixture.children[1] = spawn_broker(&roots[1], true);
        let target_ready = connect(&roots[1], "", &urls[1], &mut fixture.children[1]).await;
        history_ready(&target_ready).await;
        let mut probe = gate_probe(&roots[1]).await;
        let mut admin = raw_citizen(&roots[1], "operator").await;
        assert_eq!(
            operator(&mut admin, "noded.ping", json!({})).await.1["meta"]["remote_policy"],
            "observe"
        );
        let poke = request("probe.beta.bus", "probe.poke", "flip-observe");
        let delivery = echo_probe(&mut origin, &mut probe, &poke).await;
        assert!(delivery.get(PRINCIPAL_HEADER).is_none());
        let row = wait_for_history(&roots[1], "beta", |row| {
            row["caller"]["decision"] == "would-refuse"
        })
        .await;
        assert_eq!(row["caller"]["allow"], Value::Null);
        let row_seq = row["seq"].as_u64();
        let unmatched = request("probe.beta.bus", "probe.unmatched", "flip-unmatched");
        echo_probe(&mut origin, &mut probe, &unmatched).await;
        let observe_unmatched = wait_for_history(&roots[1], "beta", |row| {
            row["seq"].as_u64() > row_seq && row["caller"]["decision"] == "would-refuse"
        })
        .await;
        let observe_event = BusMessage::new()
            .with_header("type", "event")
            .with_header("to", "probe.beta.bus")
            .with_header("command", "probe.notice");
        send(&mut origin, &observe_event).await;
        assert_eq!(
            receive(&mut probe).await.command_name(),
            Some("probe.notice")
        );
        let mut staged = grant(&account, &["probe.poke"]);
        staged["transport"] = "ws-d2".into();
        let (rc, entry) = operator(&mut admin, "noded.allow.grant", staged).await;
        assert_eq!(rc, 0, "{entry}");
        assert!(
            echo_probe(&mut origin, &mut probe, &poke)
                .await
                .get(PRINCIPAL_HEADER)
                .is_none()
        );
        let observe_allowed = wait_for_history(&roots[1], "beta", |row| {
            row["caller"]["decision"] == "allowed" && row["caller"]["allow"] == entry["id"]
        })
        .await;
        drop((admin, probe));
        stop_broker(&mut fixture.children[1]);
        set_remote_mode(&roots[1], "enforce");
        fixture.children[1] = spawn_broker(&roots[1], true);
        let target_ready = connect(&roots[1], "", &urls[1], &mut fixture.children[1]).await;
        history_ready(&target_ready).await;
        let mut probe = gate_probe(&roots[1]).await;
        let mut admin = raw_citizen(&roots[1], "operator").await;
        assert_eq!(
            operator(&mut admin, "noded.ping", json!({})).await.1["meta"]["remote_policy"],
            "enforce"
        );
        remote_refused(&mut origin, &unmatched).await;
        let enforce_unmatched = wait_for_history(&roots[1], "beta", |row| {
            row["caller"]["decision"] == "refused"
                && row["caller"]["kind"] == observe_unmatched["caller"]["kind"]
        })
        .await;
        assert_eq!(
            observe_unmatched["caller"]["allow"],
            enforce_unmatched["caller"]["allow"]
        );
        send(
            &mut origin,
            &request("probe.beta.bus", "probe.poke", "in-flight"),
        )
        .await;
        let delivery = receive(&mut probe).await;
        let identity = bus::native_session::DeliveryIdentity::read(&delivery)
            .unwrap()
            .unwrap();
        assert_eq!(identity.allow.as_deref(), entry["id"].as_str());
        assert_eq!(
            operator(&mut admin, "noded.allow.revoke", json!({"id":entry["id"]}))
                .await
                .0,
            0
        );
        let mut next = raw_citizen(&roots[0], "next-origin").await;
        remote_refused(
            &mut next,
            &request("probe.beta.bus", "probe.poke", "after-revoke"),
        )
        .await;
        // The reply from the already-enqueued request retains its verdict.
        send(&mut probe, &response(&delivery)).await;
        assert_eq!(receive(&mut origin).await.rc(), Some(0));
        history_ready(&origin_ready).await;
        let row = wait_for_history(&roots[0], "alpha", |row| {
            row["correlation_id"] == "in-flight" && row["direction"] == "mesh_out"
        })
        .await;
        assert_eq!(row["caller"]["decision"], "allowed");
        assert_eq!(row["caller"]["allow"], entry["id"]);
        for field in ["kind", "decision", "allow"] {
            assert_eq!(observe_allowed["caller"][field], row["caller"][field]);
        }
        let mut expiring = grant(&account, &["probe.poke"]);
        expiring["seconds"] = 1.into();
        let (rc, expiring) = operator(&mut admin, "noded.allow.grant", expiring).await;
        assert_eq!(rc, 0, "{expiring}");
        wait_for_history(&roots[1], "beta", |row| {
            row["allow_change"]["operation"] == "expired"
                && row["allow_change"]["allow"]["id"] == expiring["id"]
        })
        .await;
        remote_refused(
            &mut next,
            &request("probe.beta.bus", "probe.poke", "after-expiry"),
        )
        .await;
        send(
            &mut origin,
            &request("probe.beta.bus", "probe.peek", "dropped-reply"),
        )
        .await;
        assert_eq!(receive(&mut probe).await.command_name(), Some("probe.peek"));
        drop((admin, probe));
        stop_broker(&mut fixture.children[1]);
        assert_eq!(receive(&mut origin).await.rc(), Some(10));
        let row = wait_for_history(&roots[0], "alpha", |row| {
            row["correlation_id"] == "dropped-reply" && row["direction"] == "mesh_out"
        })
        .await;
        assert_eq!(row["caller"]["decision"], "unknown");
        set_remote_mode(&roots[1], "observe");
        fixture.children[1] = spawn_broker(&roots[1], true);
        let _ready = connect(&roots[1], "", &urls[1], &mut fixture.children[1]).await;
        let mut probe = gate_probe(&roots[1]).await;
        let mut admin = raw_citizen(&roots[1], "operator").await;
        let roll_back = request("probe.beta.bus", "probe.poke", "flip-rollback");
        assert!(
            echo_probe(&mut origin, &mut probe, &roll_back)
                .await
                .get(PRINCIPAL_HEADER)
                .is_none()
        );
        let (rc, list) = operator(&mut admin, "noded.allow.list", json!({})).await;
        assert_eq!(rc, 0);
        assert_eq!(list, json!([]));
    })
    .await
    .unwrap();
}

async fn production_mesh(
    dialler_epoch: u64,
    listener_epoch: u64,
    frame_policy: &str,
    session_caller: bool,
    identity: bool,
) {
    let (mut fixture, roots, urls) = spawn_mesh(
        dialler_epoch,
        listener_epoch,
        frame_policy,
        [identity; 2],
        false,
    );
    let mut phase = "connect to the two brokers";
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        let first = connect(&roots[0], "caller-one", &urls[0], &mut fixture.children[0]).await;
        let second = connect(&roots[0], "caller-two", &urls[0], &mut fixture.children[0]).await;
        let service = connect(&roots[1], "echo", &urls[1], &mut fixture.children[1]).await;
        phase = "declare the query and allocate the session";
        if identity {
            declare_query(&service, "echo.tag").await;
        }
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
        phase = "read both brokers' inventory and peer status";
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
            Ok(())
        };
        // Both fresh connections use the same call counter. The mesh must
        // restore each caller's correlation ID without exchanging their replies.
        phase = "correlate the two simultaneous mesh requests";
        let (one, two, ()) = tokio::try_join!(
            first
                .client()
                .call("echo.beta.bus", "echo.tag", json!({"tag":"one"})),
            second
                .client()
                .call("echo.beta.bus", "echo.tag", json!({"tag":"two"})),
            responder
        )
        .expect("simultaneous mesh requests");
        assert_eq!(one, json!({"tag":"one"}));
        assert_eq!(two, json!({"tag":"two"}));
        // Alpha's outgoing transport is registered on beta as bridge-alpha.
        // It is visible in discovery but is not a command-serving endpoint.
        phase = "check link-lane refusals";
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
        phase = "deregister the recipient with a request in flight";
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
        phase = "check a missing mesh node and local ping";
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
        if identity {
            phase = "check both brokers' identity refusal counters";
            for client in [first.client(), service.client()] {
                let info = client.call("noded", "noded.info", json!({})).await.unwrap();
                assert_eq!(info["meta"]["unadvertised_origin_assertion_total"], 0);
                assert_eq!(info["meta"]["invalid_origin_assertion_total"], 0);
            }
        }
        phase = "close fixture clients";
        if session_caller {
            // Deregistration refuses an attached session; close disconnects its binding.
            first.client().close().await;
        } else {
            first.client().deregister().await.unwrap();
        }
        second.client().deregister().await.unwrap();
        service.client().close().await;
    })
    .await;
    if result.is_err() {
        for root in &roots {
            if let Ok(log) = fs::read_to_string(root.join("noded.log")) {
                eprintln!("{log}");
            }
        }
        panic!("native two-process mesh acceptance deadline while trying to {phase}");
    }
}
