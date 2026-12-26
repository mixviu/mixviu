// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! blobd at Bus principal v2 on real brokers under enforce (Fable's
//! 25 Dec lanes ruling, section 7, L2): three brokers admit each other by a
//! signed inventory; alpha fetches from beta; gamma is a peer that beta
//! has set to `none`. Gated like the other broker tests: run with
//! `MIX_TEST_NODED_EXE` naming an exact-revision noded and `--ignored`,
//! after `cargo build -p blobd -p noded`: no integration test builds the
//! blobd binary for a `--lib` run (`MIX_TEST_BLOBD_EXE` overrides it).
//!
//! The members sit on loopback addresses, and the real blobd refuses a
//! loopback lane bind (L1). So the real binary runs on beta for the Bus
//! side with no lane, one more spawn proves that refusal, and beta's lane
//! is served in-process: a real Store and Citizen from this crate, and the
//! lane module on a listener this test binds on beta's address. That is
//! why this test lives in the crate: only `#[cfg(test)]` code can hand
//! the lane an unproven listener, and production has no such knob.
use crate::citizen::{Citizen, serve_until};
use crate::core::store::{PutOptions, Store};
use crate::fetch::test_support::{NullPeers, NullResolver, TestSink};
use crate::fetch::{ClientSlot, FetchConfig, Fetcher};
use crate::lane::MeshProvenBind;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use bus::native_client::{
    BrokerAccount, IncomingCommand, NodedClient, UnixConnectOptions, UnixConnectOutcome,
    VerifiedConnection,
};
use bus::native_session::RemoteKind;
use bus::wire::BusMessage;
use ed25519_dalek::{Signer as _, SigningKey};
use futures_util::{SinkExt, StreamExt};
use mesh_trust::inventory::{
    ALG_ED25519, CANONICAL_ENCODING_V1, InvSignature, InventoryPayload, KeyStatus, SignedInventory,
    VerifyKey,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    net::IpAddr,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::net::{TcpListener, TcpSocket, UnixStream};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

use crate::ports::{self, Start as _};

const NAMES: [&str; 3] = ["alpha", "beta", "gamma"];
const ALPHA: usize = 0;
const BETA: usize = 1;
const GAMMA: usize = 2;
/// A host no member has: what the double on beta names as its lane.
const OTHER_HOST: &str = "127.0.0.9";
/// The largest Bus frame one fetch may cost.
const FRAME_LIMIT: usize = 1024;

struct Process(Option<Child>);
impl Drop for Process {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn ip(i: usize) -> String {
    format!("127.0.0.{}", i + 2)
}

/// The login name of this process's uid: the broker account the
/// daemons verify, and the account a remote caller is vouched as.
fn account_name() -> String {
    let out = Command::new("id").arg("-un").start_for_output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Three private brokers under admission, frame and remote enforce, and
/// the blobd daemons under test. Evidence is kept when a test fails.
struct Mesh {
    root: tempfile::TempDir,
    roots: Vec<PathBuf>,
    processes: Vec<Process>,
}
impl Drop for Mesh {
    fn drop(&mut self) {
        self.processes.clear();
        if std::thread::panicking() {
            self.root.disable_cleanup(true);
            eprintln!(
                "blobd bus evidence retained at {}",
                self.root.path().display()
            );
        }
    }
}
impl Mesh {
    fn start() -> Self {
        let root = tempfile::Builder::new()
            .prefix("blobd-bus-")
            .tempdir_in("/tmp")
            .unwrap();
        // Native ingress refuses non-traversable ancestors; no listing.
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o711)).unwrap();
        let reservations: Vec<_> = (0..NAMES.len()).map(|i| ports::reserve(&ip(i))).collect();
        let ports: Vec<_> = reservations
            .iter()
            .map(|socket| socket.local_addr().unwrap().port())
            .collect();
        let signing_key = SigningKey::from_bytes(&[42; 32]);
        let pubkey = B64.encode(signing_key.verifying_key().to_bytes());
        let members: Vec<Value> = NAMES
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let d2 = SigningKey::from_bytes(&[7 + i as u8; 32]).verifying_key();
                json!({"name": name, "mesh_ip": ip(i), "bus": true, "status": "active",
                    "noded_port": ports[i],
                    "credentials": [{"kind": "d2", "pubkey": B64.encode(d2.to_bytes()),
                        "from_epoch": 1, "until_epoch": null}]})
            })
            .collect();
        let payload = InventoryPayload {
            schema_version: 1,
            canonical_encoding: CANONICAL_ENCODING_V1.into(),
            mesh: "example.test".into(),
            subnet: "127.0.0.0/24".into(),
            epoch: 1,
            signed_at: datetime::Utc::now().to_rfc3339(),
            valid_until: (datetime::Utc::now() + datetime::Duration::minutes(30)).to_rfc3339(),
            hub: vec![NAMES[0].into()],
            verify_keys: vec![VerifyKey {
                key_id: "genesis".into(),
                pubkey: pubkey.clone(),
                key_type: ALG_ED25519.into(),
                status: KeyStatus::Active,
            }],
            members: Value::Array(members),
            recovery: None,
            recovery_generation: None,
        };
        let signed = SignedInventory {
            signatures: vec![InvSignature {
                key_id: "genesis".into(),
                alg: ALG_ED25519.into(),
                sig: B64.encode(signing_key.sign(&payload.canonical_bytes()).to_bytes()),
            }],
            payload,
        };
        let mut mesh = Self {
            roots: NAMES.iter().map(|n| root.path().join(n)).collect(),
            root,
            processes: Vec::new(),
        };
        for (i, (name, reservation)) in NAMES.iter().zip(reservations).enumerate() {
            let broker = mesh.roots[i].clone();
            for dir in ["etc/noded", "var/noded", "run", "home", "blobs"] {
                fs::create_dir_all(broker.join(dir)).unwrap();
            }
            fs::write(broker.join("etc/noded/genesis.pub"), &pubkey).unwrap();
            let seed = broker.join("etc/noded/d2.seed");
            fs::write(&seed, B64.encode([7 + i as u8; 32])).unwrap();
            fs::set_permissions(&seed, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(
                broker.join("var/noded/inventory.signed"),
                serde_json::to_vec_pretty(&signed).unwrap(),
            )
            .unwrap();
            let mut noded = json!({"port": ports[i], "unix_socket": broker.join("run/bus.sock"),
                "admission": "enforce", "frame_policy": "enforce", "remote_policy": "enforce"});
            if i == BETA {
                noded["remote"] = json!({"peers": {"gamma": "none"}});
            }
            fs::write(
                broker.join("etc/node.conf.mix"),
                serde_json::to_vec_pretty(&json!({"node": name, "wg_ip": ip(i), "noded": noded}))
                    .unwrap(),
            )
            .unwrap();
            fs::write(
                broker.join("etc/mesh.conf.mix"),
                serde_json::to_vec_pretty(&json!({"node_name": name, "peers": []})).unwrap(),
            )
            .unwrap();
            let process =
                mesh.spawn(
                    i,
                    "noded",
                    Command::new(test_binaries::binary("noded", env!("CARGO_MANIFEST_DIR")))
                        .args(["serve", "--no-monitor", "--no-log"]),
                    Some(reservation),
                );
            mesh.processes.push(process);
        }
        mesh
    }

    fn spawn(
        &self,
        i: usize,
        label: &str,
        command: &mut Command,
        reservation: Option<TcpSocket>,
    ) -> Process {
        let root = &self.roots[i];
        let log = fs::File::options()
            .create(true)
            .append(true)
            .open(root.join(format!("{label}.log")))
            .unwrap();
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.join("home"))
            .env("MIX_ETC", root.join("etc"))
            .env("MIX_VAR", root.join("var"))
            .env("MIX_RUN", root.join("run"))
            .env("MIX_NODE_CONFIG", root.join("etc/node.conf.mix"))
            .env("MIX_BROKER_ACCOUNT", account_name())
            .env("RUST_LOG", "info,blobd=debug")
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        if let Some(reservation) = reservation {
            ports::release(reservation);
        }
        Process(Some(command.start().unwrap()))
    }

    /// The real blobd binary on broker `i`, with no lane.
    fn blobd(&mut self, i: usize) {
        let path = self.blobd_config(i, "blobd", None);
        let process = self.spawn(
            i,
            "blobd",
            Command::new(test_binaries::binary("blobd", env!("CARGO_MANIFEST_DIR")))
                .arg("-c")
                .arg(&path),
            None,
        );
        self.processes.push(process);
    }

    fn blobd_config(&self, i: usize, label: &str, lane_bind: Option<&str>) -> PathBuf {
        let root = &self.roots[i];
        let mut config = format!(
            "root: {}\ncas_group: blobd-test-no-such-group\n",
            root.join(format!("{label}-blobs")).display()
        );
        if let Some(bind) = lane_bind {
            config.push_str(&format!("lane_bind: {bind}\n"));
        }
        let path = root.join(format!("etc/{label}.conf.mix"));
        fs::write(&path, config).unwrap();
        path
    }

    /// The real binary given beta's own loopback address as its lane: L1
    /// refuses it, exit 2, with the class named.
    async fn loopback_lane_is_refused(&self) {
        // The daemon rejects the address before binding, so keep it held.
        let reservation = ports::reserve(&ip(BETA));
        let bind = reservation.local_addr().unwrap().to_string();
        let path = self.blobd_config(BETA, "loopback", Some(&bind));
        let mut process = self.spawn(
            BETA,
            "loopback",
            Command::new(test_binaries::binary("blobd", env!("CARGO_MANIFEST_DIR")))
                .arg("-c")
                .arg(&path),
            None,
        );
        let child = process.0.as_mut().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "blobd with a loopback lane_bind did not exit: is {} built from this tree? (cargo build -p blobd)",
                test_binaries::binary("blobd", env!("CARGO_MANIFEST_DIR")).display()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let log = fs::read_to_string(self.roots[BETA].join("loopback.log")).unwrap();
        assert_eq!(status.code(), Some(2), "{log}");
        assert!(
            log.contains(&format!("lane_bind {bind} is refused as loopback")),
            "{log}"
        );
    }

    /// beta's lane, in-process: a real Store with the blob at `source`,
    /// the lane module on a listener bound on beta's address, and a real
    /// Citizen registered on beta's broker as `blobd-lane`. Returns the
    /// lane's port.
    async fn lane_in_process(&self, source: &std::path::Path) -> u16 {
        let store = Arc::new(
            Store::open(
                self.roots[BETA].join("lane-blobs"),
                crate::lane::test_support::options_for("beta"),
            )
            .unwrap(),
        );
        store.put(source, &PutOptions::new("filesd")).unwrap();
        let listener = tokio::net::TcpListener::bind((ip(BETA).as_str(), 0))
            .await
            .unwrap();
        let bind = listener.local_addr().unwrap();
        tokio::spawn(crate::lane::serve_lane(
            MeshProvenBind::unproven_for_tests(listener),
            Arc::clone(&store),
            4,
            Duration::from_secs(60),
        ));
        let fetcher = Fetcher::new(
            Arc::clone(&store),
            FetchConfig::default(),
            Some(bind),
            "lane".into(),
            ClientSlot::default(),
            Arc::new(NullResolver),
            Arc::new(NullPeers),
            Arc::new(TestSink::default()),
        );
        let citizen = Arc::new(Citizen::new(
            store,
            "blobd-lane".into(),
            "lane".into(),
            Some(bind),
            Arc::new(fetcher),
        ));
        let options = self.options(BETA);
        tokio::spawn(async move {
            serve_until(
                citizen,
                2,
                std::future::pending(),
                crate::shutdown::Shutdown::default(),
                "ws://127.0.0.1:1/ws",
                &options,
            )
            .await
        });
        bind.port()
    }

    fn options(&self, i: usize) -> UnixConnectOptions {
        let mut options = UnixConnectOptions::new(BrokerAccount {
            // SAFETY: process credentials, never an application-supplied identity.
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
        });
        options.endpoint = Some(self.roots[i].join("run/bus.sock"));
        options.default_endpoints = Vec::new();
        options.require_native_session = true;
        options
    }

    /// A verified local caller on broker `i`.
    async fn client(&self, i: usize, name: &str) -> VerifiedConnection {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            match NodedClient::connect_unix(name, "ws://127.0.0.1:1/ws", &self.options(i), None)
                .await
            {
                Ok(UnixConnectOutcome::VerifiedUnix(connection)) => return connection,
                Ok(_) => panic!("Unix verification cannot fall back to TCP"),
                Err(error) => assert!(
                    tokio::time::Instant::now() < deadline,
                    "broker {} readiness: {error}",
                    NAMES[i]
                ),
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// A topic watcher on broker `i`.
    async fn watcher(
        &self,
        i: usize,
        topic: &str,
    ) -> (NodedClient, UnboundedReceiver<IncomingCommand>) {
        let url = format!("unix://{}", self.roots[i].join("run/bus.sock").display());
        let client = NodedClient::connect(&format!("watch-{}", NAMES[i]), &url)
            .await
            .unwrap();
        let events = client.incoming_async().await.unwrap();
        client
            .call_with_headers(
                "noded",
                "topic.subscribe",
                &BTreeMap::from([("name".into(), topic.into())]),
                "",
            )
            .await
            .unwrap();
        (client, events)
    }

    /// A raw registered connection on broker `i`, for observation.
    async fn raw(&self, i: usize, name: &str) -> WebSocketStream<UnixStream> {
        let stream = UnixStream::connect(self.roots[i].join("run/bus.sock"))
            .await
            .unwrap();
        let (mut socket, _) = tokio_tungstenite::client_async("ws://localhost/ws", stream)
            .await
            .unwrap();
        let register = request("noded", "noded.register", "register").with_header("from", name);
        socket
            .send(Message::Text(register.to_wire().into()))
            .await
            .unwrap();
        let reply = receive(&mut socket).await;
        assert_eq!(reply.get("rc"), Some("0"), "{}", reply.body);
        socket
    }
}

fn request(to: &str, command: &str, id: &str) -> BusMessage {
    BusMessage::new()
        .with_header("to", to)
        .with_header("command", command)
        .with_header("id", id)
        .with_header("type", "request")
}

async fn receive(socket: &mut WebSocketStream<UnixStream>) -> BusMessage {
    loop {
        if let Message::Text(wire) = socket.next().await.unwrap().unwrap() {
            return bus::parse(&wire).unwrap();
        }
    }
}

/// The raw answer: rc and the parsed body.
async fn call(client: &VerifiedConnection, to: &str, command: &str, body: Value) -> (u8, Value) {
    let (rc, text, _) = client
        .client()
        .call_with_headers_raw(to, command, &BTreeMap::new(), &body.to_string())
        .await
        .unwrap();
    (rc, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// Call until it answers rc 0 (a daemon starting, a link coming up, a
/// manifest landing), then return the answer.
async fn until_ok(client: &VerifiedConnection, to: &str, command: &str, body: Value) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let (rc, answer) = call(client, to, command, body.clone()).await;
        if rc == 0 {
            return answer;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{to} {command}: rc {rc} {answer}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn refused(rc: u8, body: &Value, what: &str) {
    assert_eq!(rc, 10, "{what}: {body}");
    assert_eq!(body["error"], "remote_not_allowed", "{what}: {body}");
}

/// Call until the remote gate answers (the link is up), and return its
/// answer: a refusal is what the caller then checks.
async fn gate_answer(
    client: &VerifiedConnection,
    to: &str,
    command: &str,
    body: Value,
) -> (u8, Value) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let (rc, answer) = call(client, to, command, body.clone()).await;
        if rc == 0 || answer["error"] == "remote_not_allowed" {
            return (rc, answer);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{to} {command}: rc {rc} {answer}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The next `blob.fetched` event for `blob`.
async fn fetched(events: &mut UnboundedReceiver<IncomingCommand>, blob: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let event = tokio::time::timeout_at(deadline, events.recv())
            .await
            .expect("no blob.fetched event")
            .unwrap();
        if event.topic() != Some("blob.fetched") {
            continue;
        }
        let body: Value = serde_json::from_str(&event.body).unwrap();
        if body["blob"] == blob {
            return body;
        }
    }
}

/// A listener that only counts the connections it is offered.
fn counting_listener(listener: TcpListener) -> Arc<AtomicUsize> {
    let count = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    });
    count
}

/// A v2 citizen on beta that answers `blob.lane.get` with a lane on a
/// host no member has: the source of a `lane_host_mismatch`.
async fn other_host_source(mesh: &Mesh, port: u16) -> Arc<VerifiedConnection> {
    let connection = Arc::new(mesh.client(BETA, "blobd-other").await);
    connection
        .client()
        .set_command_manifest(vec![bus::CommandManifestEntry::Kind {
            name: "blob.lane.get".into(),
            kind: RemoteKind::Query,
        }]);
    let serving = Arc::clone(&connection);
    tokio::spawn(async move {
        while let Some(delivery) = serving.recv_shared().await {
            let command = delivery.command();
            if command.is_topic_delivery() {
                continue;
            }
            let body = json!({"port": port, "host": OTHER_HOST}).to_string();
            let _ = serving
                .client()
                .respond_parts(
                    &command.from,
                    &command.command,
                    command.id.as_deref(),
                    0,
                    &body,
                )
                .await;
        }
    });
    connection
}

/// Observation events from a raw observer, until it is quiet.
async fn drain(observer: &mut WebSocketStream<UnixStream>, quiet: Duration) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(message) = tokio::time::timeout(quiet, receive(observer)).await {
        if message.command_name() == Some("noded.observe.event") {
            out.push(serde_json::from_str(&message.body).unwrap());
        }
    }
    out
}

fn involves(event: &Value, needle: &str) -> bool {
    ["from", "to", "command"]
        .iter()
        .any(|k| event[k].as_str().is_some_and(|v| v.contains(needle)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires exact-revision noded (MIX_TEST_NODED_EXE)"]
async fn blobd_v2_remote_reach_owner_lane_host_and_frame_budget() {
    let mut mesh = Mesh::start();
    tokio::time::timeout(Duration::from_secs(120), async {
        let alpha = mesh.client(ALPHA, "tester").await;
        let beta = mesh.client(BETA, "tester").await;
        let gamma = mesh.client(GAMMA, "tester").await;
        // L1: the real binary refuses a loopback lane, whatever mesh_addr says.
        mesh.loopback_lane_is_refused().await;
        mesh.blobd(ALPHA);
        mesh.blobd(BETA);
        until_ok(&alpha, "blobd", "blob.info", json!({})).await;
        until_ok(&beta, "blobd", "blob.info", json!({})).await;

        // A blob held on beta, put by a local caller; the in-process lane
        // holds the same bytes.
        let source = mesh.roots[BETA].join("home/source.bin");
        let bytes: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        fs::write(&source, &bytes).unwrap();
        let put = until_ok(
            &beta,
            "blobd",
            "blob.put",
            json!({"path": source, "owner": "filesd"}),
        )
        .await;
        let id = put["blob"].as_str().unwrap().to_string();
        let lane_port = mesh.lane_in_process(&source).await;

        // Free to every admitted member: blob.has and blob.lane.get. The
        // real binary has no lane: its refusal still passes the gate.
        let has = until_ok(&alpha, "blobd.beta", "blob.has", json!({"blobs": [id]})).await;
        assert_eq!(has["present"], json!([id]));
        let (rc, body) = call(&alpha, "blobd.beta", "blob.lane.get", json!({"blob": id})).await;
        assert_eq!(rc, 10, "{body}");
        assert_eq!(body["error"], "no_lane", "{body}");
        assert!(body["hint"].as_str().is_some_and(|h| !h.is_empty()), "{body}");
        let lane = until_ok(&alpha, "blobd-lane.beta", "blob.lane.get", json!({"blob": id})).await;
        assert_eq!(lane, json!({"port": lane_port}));
        // blobd's own refusal passes the gate, with a hint.
        let missing = format!("b3:{}", "ab".repeat(32));
        let (rc, body) =
            call(&alpha, "blobd-lane.beta", "blob.lane.get", json!({"blob": missing})).await;
        assert_eq!(rc, 10, "{body}");
        assert_eq!(body["error"], "not_held");
        assert!(body["hint"].as_str().is_some_and(|h| !h.is_empty()), "{body}");

        // Refused without an allow, each with the grant to ask for.
        let mut account = None;
        for (command, args, kind) in [
            ("blob.list", json!({}), "private"),
            ("blob.stat", json!({"blob": id}), "private"),
            ("blob.put", json!({"path": source}), "intent"),
            ("blob.fetch", json!({"blob": id, "from": "alpha"}), "intent"),
            ("blob.pin", json!({"blob": id, "owner": "forged"}), "intent"),
        ] {
            let (rc, body) = call(&alpha, "blobd.beta", command, args).await;
            refused(rc, &body, command);
            assert_eq!(body["kind"], kind, "{command}: {body}");
            let hint = body["hint"]["command"].as_str().unwrap_or_else(|| panic!("{body}"));
            let grant: Value = serde_json::from_str(
                hint.strip_prefix("mix remote grant '")
                    .and_then(|h| h.strip_suffix('\''))
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(grant["service"], "blobd");
            account = grant["account"].as_str().map(String::from);
        }
        let account = account.unwrap();

        // A peer set to none reaches nothing, queries included.
        for (command, args) in [
            ("blob.has", json!({"blobs": [id]})),
            ("blob.lane.get", json!({"blob": id})),
            ("blob.list", json!({})),
            ("blob.put", json!({"path": source})),
            ("blob.fetch", json!({"blob": id})),
            ("blob.pin", json!({"blob": id})),
        ] {
            let (rc, body) = gate_answer(&gamma, "blobd.beta", command, args).await;
            refused(rc, &body, &format!("gamma {command}"));
        }

        // Owner: a remote owner argument is ignored, a local one honoured.
        let (rc, grant) = call(
            &beta,
            "noded",
            "noded.allow.grant",
            json!({"node": "alpha", "account": account, "service": "blobd",
                "commands": ["blob.pin"], "seconds": 120}),
        )
        .await;
        assert_eq!(rc, 0, "{grant}");
        let pinned = until_ok(
            &alpha,
            "blobd.beta",
            "blob.pin",
            json!({"blob": id, "owner": "forged"}),
        )
        .await;
        let vouched = format!("{account}@alpha");
        assert_eq!(pinned["owner"], vouched, "{pinned}");
        let pinned = until_ok(&beta, "blobd", "blob.pin", json!({"blob": id, "owner": "chosen"})).await;
        assert_eq!(pinned["owner"], "chosen");
        let stat = until_ok(&beta, "blobd", "blob.stat", json!({"blob": id})).await;
        let pins: Vec<&str> = stat["pins"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(pins.contains(&vouched.as_str()), "{stat}");
        assert!(pins.contains(&"chosen"), "{stat}");
        assert!(!pins.contains(&"forged"), "{stat}");

        // lane_host_mismatch: a source naming another host is never dialled.
        let beta_ip: IpAddr = ip(BETA).parse().unwrap();
        let (other_socket, beta_socket) = ports::reserve_with(OTHER_HOST, |mut address| {
            let other_socket = ports::hold(address)?;
            address.set_ip(beta_ip);
            Ok((other_socket, ports::hold(address)?))
        });
        let decoy = other_socket.local_addr().unwrap().port();
        let to_other = counting_listener(other_socket.listen(128).unwrap());
        let to_beta = counting_listener(beta_socket.listen(128).unwrap());
        let _other = other_host_source(&mesh, decoy).await;
        until_ok(&alpha, "blobd-other.beta", "blob.lane.get", json!({"blob": missing})).await;
        let (_watch, mut events) = mesh.watcher(ALPHA, "blob.fetched").await;
        let reply = until_ok(
            &alpha,
            "blobd",
            "blob.fetch",
            json!({"blob": {"blob": missing, "origin": "beta", "instance": "other"}}),
        )
        .await;
        assert_eq!(reply["accepted"], true, "{reply}");
        let event = fetched(&mut events, &missing).await;
        assert_eq!(event["outcome"], "lane_host_mismatch", "{event}");
        assert!(event["hint"].as_str().unwrap().contains("mesh_addr"), "{event}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(to_other.load(Ordering::SeqCst), 0, "connects to the named host");
        assert_eq!(to_beta.load(Ordering::SeqCst), 0, "connects to the named port");

        // One real fetch, beta to alpha, with every Bus frame observed on
        // both brokers.
        let mut observers = Vec::new();
        for i in [ALPHA, BETA] {
            let mut observer = mesh.raw(i, "observer").await;
            let start = request("noded", "noded.observe.start", "observe")
                .with_body(&json!({"body": "none"}).to_string());
            observer
                .send(Message::Text(start.to_wire().into()))
                .await
                .unwrap();
            let ack = receive(&mut observer).await;
            assert_eq!(ack.get("rc"), Some("0"), "{}", ack.body);
            observers.push(observer);
        }
        let reply = until_ok(
            &alpha,
            "blobd",
            "blob.fetch",
            json!({"blob": {"blob": id, "origin": "beta", "instance": "lane"}}),
        )
        .await;
        assert_eq!(reply["accepted"], true, "{reply}");
        let event = fetched(&mut events, &id).await;
        assert_eq!(event["outcome"], "ok", "{event}");

        // Every frame of the window: the fetch command and its reply, and
        // what blobd sends and receives for it. The topic delivery to this
        // test's watcher is not the fetch's cost.
        let mut report = Vec::new();
        for (observer, node) in observers.iter_mut().zip(["alpha", "beta"]) {
            let seen = drain(observer, Duration::from_millis(500)).await;
            // The topic delivery to this test's watcher (no from or to) is
            // the subscriber's, not the fetch's; the publish is counted.
            let frames: Vec<&Value> = seen
                .iter()
                .filter(|e| !involves(e, "watch-") && !(e["from"].is_null() && e["to"].is_null()))
                .collect();
            for e in &frames {
                eprintln!(
                    "FRAME {node} {} {} {} {} -> {} {} bytes",
                    e["direction"], e["message_type"], e["command"], e["from"], e["to"], e["size"]
                );
            }
            // A frame leaves for the other node as mesh_out on the origin,
            // or as the local hand-off to the peer's bridge on the
            // destination; it arrives as mesh_in.
            let outbound = |e: &&&Value| {
                e["direction"] == "mesh_out"
                    || (e["direction"] == "local"
                        && e["to"].as_str().is_some_and(|to| to.starts_with("bridge-")))
            };
            let sizes = |pick: &dyn Fn(&&&Value) -> bool| -> Vec<u64> {
                frames
                    .iter()
                    .filter(pick)
                    .map(|e| e["size"].as_u64().unwrap())
                    .collect()
            };
            let mesh_out = sizes(&outbound);
            let mesh_in = sizes(&|e: &&&Value| e["direction"] == "mesh_in");
            let local = sizes(&|e: &&&Value| e["direction"] == "local" && !outbound(e));
            let largest = frames.iter().map(|e| e["size"].as_u64().unwrap()).max().unwrap_or(0);
            report.push(format!(
                "{node}: mesh_out {mesh_out:?}, mesh_in {mesh_in:?}, local {} frames {} bytes, largest {largest}",
                local.len(),
                local.iter().sum::<u64>()
            ));
            assert!(!mesh_out.is_empty() && !mesh_in.is_empty(), "{node}: {seen:?}");
            assert!(mesh_out.len() <= 3, "{node} mesh_out {mesh_out:?}");
            assert!(mesh_in.len() <= 3, "{node} mesh_in {mesh_in:?}");
            for e in &frames {
                // noded's own roster reply grows with the membership; it is
                // reported, not budgeted (no targeted member read exists).
                if e["command"] == "noded.peers" && e["message_type"] == "response" {
                    report.push(format!("{node}: noded.peers reply {} bytes", e["size"]));
                    continue;
                }
                assert!(
                    e["size"].as_u64().unwrap() <= FRAME_LIMIT as u64,
                    "{node}: frame over {FRAME_LIMIT} bytes: {e}"
                );
            }
        }
        // The broker answers noded.peers itself, so observation does not
        // show the reply blobd reads for the lane host: size it here.
        let (rc, peers, _) = alpha
            .client()
            .call_with_headers_raw("noded", "noded.peers", &BTreeMap::new(), "{}")
            .await
            .unwrap();
        assert_eq!(rc, 0);
        report.push(format!(
            "alpha: noded.peers reply body {} bytes with {} members",
            peers.len(),
            NAMES.len()
        ));
        eprintln!("FRAME BUDGET per fetch: {}", report.join("; "));
        let stat = until_ok(&alpha, "blobd", "blob.stat", json!({"blob": id})).await;
        assert_eq!(stat["present"], true, "{stat}");
    })
    .await
    .expect("blobd v2 broker fixture timed out");
}

#[cfg(test)]
#[path = "../../../tests/lib/binaries.rs"]
mod test_binaries;
