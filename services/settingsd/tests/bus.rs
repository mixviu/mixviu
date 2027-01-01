// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Contract 1.0.0 on real brokers (key space v2 §5.1, §5.4): change-only
//! per-prefix topics on one broker, then an authority and a mirror on a
//! private broker pair. Gated like the other broker tests: run with
//! `MIX_TEST_NODED_EXE` naming an exact-revision noded and `--ignored`.
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use bus::native_client::{
    BrokerAccount, IncomingCommand, NodedClient, SupervisedClient, UnixConnectOptions,
};
use ed25519_dalek::{Signer as _, SigningKey};
use mesh_trust::inventory::{
    ALG_ED25519, CANONICAL_ENCODING_V1, InvSignature, InventoryPayload, KeyStatus, SignedInventory,
    VerifyKey,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::sync::mpsc::UnboundedReceiver;

struct Process(Option<Child>);
impl Process {
    fn stop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    /// A clean stop: SIGTERM, as systemd stops the unit.
    fn terminate(&mut self) {
        if let Some(mut child) = self.0.take() {
            // SAFETY: signalling our own child by its pid.
            unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while child.try_wait().unwrap().is_none() {
                assert!(std::time::Instant::now() < deadline, "no clean stop");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Every 1.0.0 topic of the default profile.
fn topics() -> Vec<String> {
    let mut all: Vec<String> = settings::topics::PREFIXES
        .iter()
        .map(|p| settings::topics::keys_topic("default", p))
        .collect();
    all.push(settings::topics::look_topic("default"));
    all.push(settings::topics::snapshot_topic("default"));
    all
}

fn keys(prefix: &str) -> String {
    settings::topics::keys_topic("default", prefix)
}

fn snapshot() -> String {
    settings::topics::snapshot_topic("default")
}

/// A private broker with its own roots and a local Unix endpoint.
struct Broker {
    root: PathBuf,
    process: Process,
}
impl Broker {
    fn url(&self) -> String {
        format!("unix://{}", self.root.join("run/bus.sock").display())
    }
    fn start(&mut self) {
        assert!(self.process.0.is_none());
        let root = &self.root;
        let log = fs::File::options()
            .create(true)
            .append(true)
            .open(root.join("noded.log"))
            .unwrap();
        self.process = Process(Some(
            Command::new(test_binaries::binary("noded", env!("CARGO_MANIFEST_DIR")))
                .args(["serve", "--no-monitor", "--no-log"])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", root.join("home"))
                .env("MIX_ETC", root.join("etc"))
                .env("MIX_VAR", root.join("var"))
                .env("MIX_RUN", root.join("run"))
                .env("MIX_NODE_CONFIG", root.join("etc/node.conf.mix"))
                .env("RUST_LOG", "info")
                .stdout(Stdio::from(log.try_clone().unwrap()))
                .stderr(Stdio::from(log))
                .spawn()
                .unwrap(),
        ));
    }
    /// A settingsd on this broker.
    fn settingsd(&self, args: &[&str], log: &Path) -> Process {
        let log = fs::File::options()
            .create(true)
            .append(true)
            .open(log)
            .unwrap();
        Process(Some(
            Command::new(env!("CARGO_BIN_EXE_settingsd"))
                .args(args)
                .env("MIX_NODED_URL", self.url())
                .env("MIX_NODE_CONFIG", self.root.join("etc/node.conf.mix"))
                .env("RUST_LOG", "settingsd=debug")
                .env("NO_COLOR", "1")
                .env("MIX_BROKER_ACCOUNT", broker_account())
                .stdout(Stdio::from(log.try_clone().unwrap()))
                .stderr(Stdio::from(log))
                .spawn()
                .unwrap(),
        ))
    }

    async fn verified(&self, name: &str) -> SupervisedClient {
        let endpoint = self.root.join("run/bus.sock");
        let metadata = fs::metadata(&endpoint).unwrap();
        let mut options = UnixConnectOptions::new(BrokerAccount {
            uid: metadata.uid(),
            gid: metadata.gid(),
        });
        options.endpoint = Some(endpoint);
        options.require_native_session = true;
        SupervisedClient::connect_options(name, &self.url())
            .verified_unix(options)
            .connect()
            .await
            .unwrap()
    }
}

fn broker_account() -> String {
    let output = Command::new("id").arg("-un").output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().into()
}

/// One broker, or a mesh of brokers that admit each other by a signed
/// inventory. Evidence is kept when a test fails.
struct Fixture {
    root: tempfile::TempDir,
    brokers: Vec<Broker>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for broker in &mut self.brokers {
            broker.process.stop();
        }
        if std::thread::panicking() {
            self.root.disable_cleanup(true);
            eprintln!(
                "settings bus evidence retained at {}",
                self.root.path().display()
            );
        }
    }
}
impl Fixture {
    fn new(names: &[&str]) -> Self {
        Self::with_remote_policy(names, "off")
    }

    fn with_remote_policy(names: &[&str], remote_policy: &str) -> Self {
        let root = tempfile::Builder::new()
            .prefix("settingsd-bus-")
            .tempdir()
            .expect("create temporary test directory");
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o711)).unwrap();
        let ips: Vec<String> = (0..names.len())
            .map(|i| format!("127.0.0.{}", i + 2))
            .collect();
        let reservations: Vec<_> = ips
            .iter()
            .map(|ip| std::net::TcpListener::bind((ip.as_str(), 0)).unwrap())
            .collect();
        let ports: Vec<u16> = reservations
            .iter()
            .map(|l| l.local_addr().unwrap().port())
            .collect();
        let signing_key = SigningKey::from_bytes(&[42; 32]);
        let pubkey = B64.encode(signing_key.verifying_key().to_bytes());
        let node_seeds: Vec<_> = (0..names.len()).map(|i| [7 + i as u8; 32]).collect();
        // Mirror control commands require the broker to identify the sending
        // node. The mesh links need D2 credentials for that identity stamp.
        let members: Vec<Value> = names
            .iter()
            .zip(&ips)
            .zip(&ports)
            .zip(&node_seeds)
            .map(|(((name, ip), port), seed)| {
                let d2 = B64.encode(SigningKey::from_bytes(seed).verifying_key().to_bytes());
                json!({"name":name, "mesh_ip":ip, "bus":true, "status":"active", "noded_port":port,
                    "credentials":[{"kind":"d2", "pubkey":d2, "from_epoch":1, "until_epoch":null}]})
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
            hub: vec![names[0].into()],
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
        drop(reservations);
        let mut brokers = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let broker_root = root.path().join(name);
            for dir in ["etc/noded", "var/noded", "run", "home"] {
                fs::create_dir_all(broker_root.join(dir)).unwrap();
            }
            fs::write(broker_root.join("etc/noded/genesis.pub"), &pubkey).unwrap();
            let seed_path = broker_root.join("etc/noded/d2.seed");
            fs::write(&seed_path, B64.encode(node_seeds[i])).unwrap();
            fs::set_permissions(seed_path, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(
                broker_root.join("var/noded/inventory.signed"),
                serde_json::to_vec_pretty(&signed).unwrap(),
            )
            .unwrap();
            let mut config = json!({
                "node": name, "wg_ip": ips[i],
                "noded": {"port": ports[i], "admission": "enforce", "remote_policy": remote_policy,
                    "unix_socket": broker_root.join("run/bus.sock")}
            });
            if remote_policy == "enforce" {
                let account = broker_account();
                let peers: Vec<_> = names.iter().filter(|peer| *peer != name).collect();
                config["noded"]["frame_policy"] = json!("enforce");
                config["noded"]["remote"] = json!({
                    "trusted": peers.iter().map(|peer| json!({
                        "node": peer, "account": account, "sensitive": true,
                        "transport": "ws-d2", "note": "Fixture operator"
                    })).collect::<Vec<_>>(),
                    "allow": peers.iter().map(|peer| json!({
                        "node": peer, "account": account, "service": "settingsd",
                        "commands": ["settings.mirror.attach", "settings.mirror.revision"],
                        "transport": "ws-d2", "note": "Fixture v1 mirrors and authorities"
                    })).collect::<Vec<_>>()
                });
            }
            fs::write(
                broker_root.join("etc/node.conf.mix"),
                serde_json::to_vec_pretty(&config).unwrap(),
            )
            .unwrap();
            fs::write(
                broker_root.join("etc/mesh.conf.mix"),
                serde_json::to_vec_pretty(&json!({"node_name": name, "peers": []})).unwrap(),
            )
            .unwrap();
            let mut broker = Broker {
                root: broker_root,
                process: Process(None),
            };
            broker.start();
            brokers.push(broker);
        }
        Self { root, brokers }
    }

    /// A fresh profile for `instance`, made by the binary under test.
    fn profile(&self, instance: &str) -> PathBuf {
        let root = self.root.path().join(format!("profile-{instance}"));
        let status = Command::new(env!("CARGO_BIN_EXE_settingsd"))
            .args(["init", "--instance", instance, "--root"])
            .arg(&root)
            .status()
            .unwrap();
        assert!(status.success(), "settingsd init");
        root
    }
}

async fn connect(url: &str, name: &str) -> NodedClient {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        match NodedClient::connect(name, url).await {
            Ok(client) => return client,
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "broker at {url}: {error}"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }
}

/// Call until it answers rc 0, then return the answer.
async fn ready(client: &NodedClient, to: &str, command: &str, body: Value) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        match client.call(to, command, body.clone()).await {
            Ok(value) => return value,
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "{to} {command}: {error}"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

/// The raw answer: rc and the parsed body.
async fn raw(client: &NodedClient, to: &str, command: &str, body: &Value) -> (u8, Value) {
    let (rc, text, _) = client
        .call_with_headers_raw(to, command, &BTreeMap::new(), &body.to_string())
        .await
        .unwrap();
    (rc, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn binding(instance: &str) -> Value {
    json!({"instance": instance, "profile": "default"})
}

/// Wait until `settings.status` at `to` satisfies `done`.
async fn status_until(
    client: &NodedClient,
    to: &str,
    instance: &str,
    what: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(status) = client
            .call(to, "settings.status", json!({"binding": binding(instance)}))
            .await
            && done(&status)
        {
            return status;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "status never {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A subscriber to every 1.0.0 topic: the latest body of each, and every
/// delivery in order.
struct Watch {
    client: NodedClient,
    events: UnboundedReceiver<IncomingCommand>,
    latest: BTreeMap<String, Value>,
    log: Vec<String>,
    /// Every delivery's topic and revision, retained replays included.
    history: Vec<(String, Value)>,
    deltas: Vec<Value>,
}
impl Watch {
    async fn new(url: &str, name: &str) -> Self {
        let client = connect(url, name).await;
        let events = client.incoming_async().await.unwrap();
        for topic in topics() {
            client
                .call_with_headers(
                    "noded",
                    "topic.subscribe",
                    &BTreeMap::from([("name".into(), topic)]),
                    "",
                )
                .await
                .unwrap();
        }
        Self {
            client,
            events,
            latest: BTreeMap::new(),
            log: Vec::new(),
            history: Vec::new(),
            deltas: Vec::new(),
        }
    }
    async fn subscribe_delta(&self) {
        self.client
            .call_with_headers(
                "noded",
                "topic.subscribe",
                &BTreeMap::from([("name".into(), settings::topics::delta_topic("default"))]),
                "",
            )
            .await
            .unwrap();
    }
    fn take(&mut self, event: IncomingCommand) {
        let Some(topic) = event.topic().map(str::to_owned) else {
            return;
        };
        let body: Value = serde_json::from_str(&event.body).unwrap();
        if topic == settings::topics::delta_topic("default") {
            self.deltas.push(body);
            return;
        }
        assert_eq!(body["schema"], 3, "{topic}");
        self.log.push(topic.clone());
        self.history.push((topic.clone(), body["revision"].clone()));
        self.latest.insert(topic, body);
    }
    /// Take deliveries until `done` holds.
    async fn until(&mut self, what: &str, done: impl Fn(&BTreeMap<String, Value>) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !done(&self.latest) {
            let event = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| {
                    let seen: BTreeMap<&String, (&Value, &Value)> = self
                        .latest
                        .iter()
                        .map(|(t, b)| (t, (&b["revision"], &b["changed_at"])))
                        .collect();
                    panic!("never {what}: {seen:?}")
                })
                .unwrap();
            self.take(event);
        }
    }
    /// Take whatever else arrives within `quiet`.
    async fn settle(&mut self, quiet: Duration) {
        while let Ok(Some(event)) = tokio::time::timeout(quiet, self.events.recv()).await {
            self.take(event);
        }
    }
    fn since(&mut self) -> BTreeSet<String> {
        std::mem::take(&mut self.log).into_iter().collect()
    }
}

/// Every topic present, each at `revision`.
fn all_at(latest: &BTreeMap<String, Value>, revision: &Value) -> bool {
    topics()
        .iter()
        .all(|t| latest.get(t).is_some_and(|b| &b["revision"] == revision))
}

fn at(latest: &BTreeMap<String, Value>, topic: &str, revision: &Value) -> bool {
    latest
        .get(topic)
        .is_some_and(|b| &b["revision"] == revision)
}

fn apply(instance: &str, status: &Value, operation: &str, changes: Value) -> Value {
    json!({"binding": binding(instance), "expected_incarnation": status["incarnation"],
        "expected_revision": status["revision"], "operation_id": operation, "changes": changes})
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
#[ignore = "requires exact-revision noded (MIX_TEST_NODED_EXE)"]
fn scoped_read_and_live_deltas_follow_the_revision_fence() {
    runtime().block_on(async {
        let fixture = Fixture::new(&["alpha"]);
        let profile = fixture.profile("alpha");
        let broker = &fixture.brokers[0];
        let _authority = broker.settingsd(
            &[
                "serve",
                "--instance",
                "alpha",
                "--root",
                profile.to_str().unwrap(),
            ],
            &fixture.root.path().join("authority.log"),
        );
        let mut watch = Watch::new(&broker.url(), "delta-observer").await;
        watch.subscribe_delta().await;
        let binding = binding("alpha");
        let scoped = json!({
            "binding": binding, "prefixes": ["appearance", "time.applet"],
            "keys": ["appearance.mode", "accessibility.invert"]
        });
        let read = ready(&watch.client, "settingsd", "settings.get", scoped.clone()).await;
        let values = read["values"].as_object().unwrap();
        assert!(values.contains_key("time.applet.show_seconds"));
        assert!(values.contains_key("accessibility.invert"));
        assert!(values.keys().all(|key| key.starts_with("appearance.")
            || key.starts_with("time.applet.")
            || key == "accessibility.invert"));
        assert_eq!(read["binding"], binding);
        assert!(read.get("changed_at").is_none());

        let initial = read["revision"].clone();
        watch
            .until("initial retained set", |latest| all_at(latest, &initial))
            .await;
        let golden = watch.latest.clone();
        let noop = apply(
            "alpha",
            &read,
            "already-default",
            json!({"time.applet.show_seconds": false}),
        );
        let reply = watch
            .client
            .call("settingsd", "settings.apply", noop)
            .await
            .unwrap();
        assert_eq!(reply["status"], "unchanged");
        assert_eq!(reply["receipt"]["revision"], initial);
        let mut prev = read;
        for (index, (changes, expected_changed)) in [
            (
                json!({"time.applet.show_seconds": true, "accessibility.invert": true}),
                json!({"time.applet.show_seconds": true, "accessibility.invert": true}),
            ),
            (
                json!({"appearance.mode": "light"}),
                json!({"appearance.mode": "light"}),
            ),
            (
                json!({"time.applet.show_seconds": false}),
                json!({"time.applet.show_seconds": false}),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let request = apply("alpha", &prev, &format!("delta-{index}"), changes);
            let reply = watch
                .client
                .call("settingsd", "settings.apply", request.clone())
                .await
                .unwrap();
            let current = watch
                .client
                .call("settingsd", "settings.get", scoped.clone())
                .await
                .unwrap();
            assert_eq!(reply["receipt"]["revision"], current["revision"]);
            assert_ne!(current["revision"], prev["revision"], "{reply}");
            watch.settle(Duration::from_millis(250)).await;
            let mut expected = json!({
                "schema": 1, "binding": binding, "incarnation": current["incarnation"],
                "prev": prev["revision"], "revision": current["revision"],
                "changed": expected_changed,
            });
            let resolved: serde_json::Map<_, _> = current["resolved"]
                .as_object()
                .unwrap()
                .iter()
                .filter(|(key, value)| prev["resolved"].get(*key) != Some(*value))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            if !resolved.is_empty() {
                expected["resolved"] = json!(resolved);
            }
            assert_eq!(watch.deltas.len(), index + 1);
            assert_eq!(watch.deltas[index], expected);
            if index == 1 {
                assert_eq!(expected["resolved"]["mode"], "light");
            } else {
                assert!(expected.get("resolved").is_none());
            }

            // Retained bodies keep the legacy fields and topic stamps.
            if index == 0 {
                assert_eq!(
                    watch.latest[&settings::topics::look_topic("default")],
                    golden[&settings::topics::look_topic("default")]
                );
                for (prefix, key) in [
                    ("time", "time.applet.show_seconds"),
                    ("accessibility", "accessibility.invert"),
                ] {
                    let name = keys(prefix);
                    let mut body = golden[&name].clone();
                    body["revision"] = current["revision"].clone();
                    body["changed_at"] = current["revision"].clone();
                    body["values"][key] = json!(true);
                    assert_eq!(watch.latest[&name], body);
                }
                let snapshot_reply = watch
                    .client
                    .call(
                        "settingsd",
                        "settings.get",
                        json!({"binding": binding, "view": "snapshot"}),
                    )
                    .await
                    .unwrap();
                assert_eq!(watch.latest[&snapshot()], snapshot_reply["snapshot"]);
            }
            // An idempotent replay neither moves the fence nor publishes.
            let replay = watch
                .client
                .call("settingsd", "settings.apply", request)
                .await
                .unwrap();
            assert_eq!(replay["replayed"], true);
            prev = current;
        }
        let mut fresh = Watch::new(&broker.url(), "delta-after-writes").await;
        fresh.subscribe_delta().await;
        fresh.settle(Duration::from_millis(250)).await;
        assert_eq!(fresh.latest, watch.latest);
        assert!(
            fresh.deltas.is_empty(),
            "a late subscriber received a delta"
        );
        watch.settle(Duration::from_millis(250)).await;
        assert_eq!(watch.deltas.len(), 3);
    });
}

#[test]
#[ignore = "requires exact-revision noded (MIX_TEST_NODED_EXE)"]
fn a_batch_publishes_exactly_its_prefixes_and_a_reconnect_republishes_every_topic() {
    runtime().block_on(async {
        let mut fixture = Fixture::new(&["alpha"]);
        let profile = fixture.profile("alpha");
        let log = fixture.root.path().join("authority.log");
        let broker = &fixture.brokers[0];
        let _authority = broker.settingsd(
            &[
                "serve",
                "--instance",
                "alpha",
                "--root",
                profile.to_str().unwrap(),
            ],
            &log,
        );
        let mut watch = Watch::new(&broker.url(), "topic-observer").await;
        let status = ready(
            &watch.client,
            "settingsd",
            "settings.status",
            json!({"binding": binding("alpha")}),
        )
        .await;
        let first = status["revision"].clone();
        watch
            .until("every topic retained", |l| all_at(l, &first))
            .await;
        watch.settle(Duration::from_millis(300)).await;
        watch.since();

        // A batch of two prefixes publishes those two and the snapshot. The
        // look is untouched (neither key is in it), so it stays quiet.
        let request = apply(
            "alpha",
            &status,
            "batch-two-prefixes",
            json!({
            "time.applet.show_seconds": true, "accessibility.invert": true}),
        );
        let changed = watch
            .client
            .call("settingsd", "settings.apply", request)
            .await
            .unwrap();
        assert_eq!(changed["status"], "changed", "{changed}");
        let second = changed["receipt"]["revision"].clone();
        watch
            .until("the batch", |l| {
                at(l, &keys("time"), &second)
                    && at(l, &keys("accessibility"), &second)
                    && at(l, &snapshot(), &second)
            })
            .await;
        watch.settle(Duration::from_millis(1500)).await;
        assert_eq!(
            watch.since(),
            BTreeSet::from([keys("time"), keys("accessibility"), snapshot()]),
            "exactly the changed prefixes"
        );
        let time = &watch.latest[&keys("time")];
        assert_eq!(time["values"]["time.applet.show_seconds"], true);
        assert_eq!(time["changed_at"], second);
        assert_eq!(time["schema"], 3);
        let window = &watch.latest[&keys("window")];
        assert_eq!(
            window["changed_at"], first,
            "an untouched prefix keeps its stamp"
        );
        // Publication completes: the transitional topics mark the revision
        // published, so nothing stays pending and nothing republishes.
        let settled = status_until(&watch.client, "settingsd", "alpha", "published", |s| {
            s["publication_pending"] == false
        })
        .await;
        assert_eq!(settled["published_revision"], second);

        // A restarted broker has none of the retained state: a fresh
        // subscriber sees every topic only because settingsd republished.
        let before = watch.latest.clone();
        watch.client.close().await;
        fixture.brokers[0].process.stop();
        fixture.brokers[0].start();
        let broker = &fixture.brokers[0];
        let mut fresh = Watch::new(&broker.url(), "after-reconnect").await;
        fresh
            .until("every topic republished", |l| all_at(l, &second))
            .await;
        for topic in topics() {
            let (old, new) = (&before[&topic], &fresh.latest[&topic]);
            assert_eq!(old["changed_at"], new["changed_at"], "{topic}");
            assert_eq!(old["values"], new["values"], "{topic}");
        }

        // The validate preview moves by content: under `auto`, a `state`
        // change also moves `appearance` (its resolved mode) and the look.
        let status = ready(
            &fresh.client,
            "settingsd",
            "settings.status",
            json!({"binding": binding("alpha")}),
        )
        .await;
        let auto = apply(
            "alpha",
            &status,
            "mode-auto",
            json!({"appearance.mode": "auto"}),
        );
        let changed = fresh
            .client
            .call("settingsd", "settings.apply", auto)
            .await
            .unwrap();
        assert_eq!(changed["status"], "changed", "{changed}");
        let status = ready(
            &fresh.client,
            "settingsd",
            "settings.status",
            json!({"binding": binding("alpha")}),
        )
        .await;
        let daylight = apply(
            "alpha",
            &status,
            "preview",
            json!({"state.appearance.daylight": true}),
        );
        let preview = fresh
            .client
            .call("settingsd", "settings.validate", daylight)
            .await
            .unwrap();
        let moved: BTreeSet<&str> = preview["moved"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap())
            .collect();
        assert_eq!(
            moved,
            BTreeSet::from(["appearance", "look", "state"]),
            "{preview}"
        );
        assert_eq!(
            preview["values"]["appearance"]["resolved"]["appearance.mode"],
            "light"
        );
        fresh.client.close().await;
    });
}

/// The v1 doubles below use the attach, push and refusal shapes from
/// cf4cbe43a9a1475a69cc1370450d5902f339b600 (settingsd service.rs and mirroring.rs).
fn old_push(authority: &settingsd::authority::Authority) -> Value {
    json!({
        "binding": authority.accepted.binding,
        "authority": "alpha",
        "cache": authority.cache("alpha").unwrap(),
        "changed": ["time"],
        "changed_at": authority.board.changed_at(),
    })
}

use settingsd::service::{MIRROR_ATTACH, MIRROR_REVISION};

async fn command_until(
    incoming: &mut UnboundedReceiver<IncomingCommand>,
    name: &str,
) -> IncomingCommand {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let event = incoming.recv().await.unwrap();
            if event.command == name {
                return event;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {name} received"))
}

fn lane_bytes(command: &IncomingCommand) -> usize {
    command.body.len()
        + command
            .headers
            .iter()
            .map(|(k, v)| k.len() + v.len())
            .sum::<usize>()
}

#[test]
#[ignore = "requires exact-revision noded (MIX_TEST_NODED_EXE)"]
fn v2_attach_accepts_large_replies_but_live_legacy_pushes_are_refused() {
    runtime().block_on(async {
        let fixture = Fixture::with_remote_policy(&["alpha", "beta"], "enforce");
        let profile = fixture.profile("alpha");
        let authority_log = fixture.root.path().join("authority.log");
        let mirror_log = fixture.root.path().join("mirror.log");
        let mirror_root = fixture.root.path().join("mirror");
        let [alpha, beta] = &fixture.brokers[..] else { unreachable!() };
        let binding: settings::Binding = serde_json::from_value(binding("alpha")).unwrap();
        let (store, accepted) = settingsd::store::Store::open(&profile, &binding).unwrap();
        let mut authority = settingsd::authority::Authority::new(store, accepted).unwrap();
        let old = connect(&alpha.url(), "settingsd").await;
        let mut incoming = old.incoming_async().await.unwrap();
        let probe = connect(&beta.url(), "observer").await;
        let mirror = beta.settingsd(
            &["serve", "--instance", "alpha", "--mirror-of", "alpha", "--root", mirror_root.to_str().unwrap()],
            &mirror_log,
        );

        let request = command_until(&mut incoming, MIRROR_ATTACH).await;
        assert_eq!(request.args["notices"], true);
        let message = "unknown field `notices`, expected one of `binding`, `node`, `revision` at line 1 column 75";
        old.respond(&request, 10, &json!({"status":"validation_failed","message":message}).to_string()).await.unwrap();
        let request = command_until(&mut incoming, MIRROR_ATTACH).await;
        assert_eq!(request.args, json!({"binding":binding,"node":"beta","revision":"0"}));
        fs::write(profile.join("mirrors.json"), r#"["beta"]"#).unwrap();
        let first = authority.accepted.revision;
        let answer = json!({"status":"attached","revision":first,"push":old_push(&authority)}).to_string();
        assert!(answer.len() > 500 * 1024, "attach reply: {} bytes", answer.len());
        old.respond(&request, 0, &answer).await.unwrap();
        eprintln!("v2 attach reply body: {} bytes", answer.len());

        let stale = status_until(&probe, "settingsd", "alpha", "v1 authority identified", |s| {
            s["stale_reason"] == "authority_requires_upgrade"
        }).await;
        assert_eq!(stale["stale"], true);
        assert_eq!(stale["revision"], json!(first));
        assert!(stale["hint"].as_str().unwrap().contains("alpha"));
        let services = probe.call("noded", "noded.list", json!({})).await.unwrap();
        assert!(services.as_array().unwrap().iter().any(|s|
            s["name"] == "settingsd" && s["meta"]["noded.principal_version"] == 2));

        let change = apply("alpha", &stale, "legacy-push", json!({"time.applet.show_seconds": true}));
        let changed = settingsd::service::dispatch(&mut authority, "settings.apply", &change.to_string()).unwrap();
        assert_eq!(changed["status"], "changed");
        let next = authority.accepted.revision;
        let (rc, body, error) = old.call_with_headers_raw_within(
            "settingsd.beta.bus", MIRROR_REVISION, &BTreeMap::new(),
            &old_push(&authority).to_string(), Duration::from_secs(3),
        ).await.unwrap();
        assert_eq!((rc, error.as_deref()), (10, Some("BUSY")), "{body}");
        let stale = ready(&probe, "settingsd", "settings.status", json!({"binding":binding})).await;
        assert_eq!(stale["revision"], json!(first));
        assert_eq!(stale["stale_reason"], "authority_requires_upgrade");

        old.deregister().await.unwrap();
        old.close().await;
        drop(authority);
        let _upgraded = alpha.settingsd(
            &["serve", "--instance", "alpha", "--root", profile.to_str().unwrap()],
            &authority_log,
        );
        let current = status_until(&probe, "settingsd", "alpha", "current after upgrade", |s| {
            s["stale"] == false && s["revision"] == json!(next)
        }).await;
        assert!(current.get("stale_reason").is_none());
        assert!(mirror.0.is_some(), "the mirror was never replaced");
        let current = ready(&probe, "settingsd.alpha.bus", "settings.status", json!({"binding":binding})).await;
        assert_eq!(current["mirrors"]["beta"]["mode"], "notice");
    });
}

#[test]
#[ignore = "requires exact-revision noded (MIX_TEST_NODED_EXE)"]
fn old_mirrors_get_full_pushes_and_unknown_old_mirrors_refuse_only_the_notice() {
    runtime().block_on(async {
        for unknown in [false, true] {
            let fixture = Fixture::with_remote_policy(&["alpha", "beta"], "enforce");
            let profile = fixture.profile("alpha");
            let log = fixture.root.path().join("authority.log");
            let [alpha, beta] = &fixture.brokers[..] else {
                unreachable!()
            };
            let old = connect(&beta.url(), "settingsd").await;
            let mut incoming = old.incoming_async().await.unwrap();
            if unknown {
                fs::write(profile.join("mirrors.json"), r#"["beta"]"#).unwrap();
            }
            let mut authority = alpha.settingsd(
                &[
                    "serve",
                    "--instance",
                    "alpha",
                    "--root",
                    profile.to_str().unwrap(),
                ],
                &log,
            );
            let operator = connect(&alpha.url(), "operator").await;
            let status = ready(
                &operator,
                "settingsd",
                "settings.status",
                json!({"binding": binding("alpha")}),
            )
            .await;
            if unknown {
                let notice = command_until(&mut incoming, MIRROR_REVISION).await;
                assert!(notice.args.get("cache").is_none());
                assert!(
                    notice
                        .header(settingsd::mirroring::NOTICE_REVISION)
                        .is_some()
                );
                assert!(lane_bytes(&notice) < 4096);
                old.respond(
                    &notice,
                    10,
                    r#"{"status":"not_confirmed","reason":"no record"}"#,
                )
                .await
                .unwrap();
                let push = command_until(&mut incoming, MIRROR_REVISION).await;
                assert_eq!(push.args["cache"]["revision"], status["revision"]);
                old.respond(
                    &push,
                    0,
                    &json!({"status":"current","revision":status["revision"]}).to_string(),
                )
                .await
                .unwrap();
            } else {
                let attached = ready(
                    &old,
                    "settingsd.alpha.bus",
                    MIRROR_ATTACH,
                    json!({"binding":binding("alpha"),"node":"beta","revision":"0"}),
                )
                .await;
                assert_eq!(attached["push"]["cache"]["revision"], status["revision"]);
                assert!(
                    tokio::time::timeout(Duration::from_millis(300), incoming.recv())
                        .await
                        .is_err()
                );
            }
            let changed = operator
                .call(
                    "settingsd",
                    "settings.apply",
                    apply(
                        "alpha",
                        &status,
                        "old-mirror",
                        json!({"time.applet.show_seconds":true}),
                    ),
                )
                .await
                .unwrap();
            let push = command_until(&mut incoming, MIRROR_REVISION).await;
            let revision = &changed["receipt"]["revision"];
            assert_eq!(&push.args["cache"]["revision"], revision);
            assert!(lane_bytes(&push) > 500 * 1024);
            assert!(push.header(settingsd::mirroring::NOTICE_REVISION).is_none());
            old.respond(
                &push,
                0,
                &json!({"status":"current","revision":revision}).to_string(),
            )
            .await
            .unwrap();
            status_until(&operator, "settingsd", "alpha", "old mirror current", |s| {
                s["mirrors"]["beta"]["revision"] == *revision
                    && s["mirrors"]["beta"]["mode"] == "full"
            })
            .await;
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(profile.join("mirrors.json")).unwrap())
                    .unwrap()["beta"],
                "full"
            );
            authority.stop();
        }
    });
}

#[test]
#[ignore = "requires exact-revision noded (MIX_TEST_NODED_EXE)"]
fn ten_commits_during_a_pull_cost_at_most_two_pulls() {
    runtime().block_on(async {
        use settingsd::mirroring::NOTICE_REVISION;
        let fixture = Fixture::with_remote_policy(&["alpha", "beta"], "enforce");
        let profile = fixture.profile("alpha");
        let [alpha, beta] = &fixture.brokers[..] else {
            unreachable!()
        };
        let log = fixture.root.path().join("mirror.log");
        let binding: settings::Binding = serde_json::from_value(binding("alpha")).unwrap();
        let (store, accepted) = settingsd::store::Store::open(&profile, &binding).unwrap();
        let mut authority = settingsd::authority::Authority::new(store, accepted).unwrap();
        let service = connect(&alpha.url(), "settingsd").await;
        let mut incoming = service.incoming_async().await.unwrap();
        let probe = connect(&beta.url(), "observer").await;
        let mirror_root = fixture.root.path().join("mirror");
        let _mirror = beta.settingsd(
            &[
                "serve",
                "--instance",
                "alpha",
                "--mirror-of",
                "alpha",
                "--root",
                mirror_root.to_str().unwrap(),
            ],
            &log,
        );
        let initial = command_until(&mut incoming, MIRROR_ATTACH).await;
        assert_eq!(initial.args["notices"], true);
        service
            .respond(
                &initial,
                0,
                &json!({"notices":true,"push":old_push(&authority)}).to_string(),
            )
            .await
            .unwrap();
        status_until(&probe, "settingsd", "alpha", "mirror attached", |s| {
            s["stale"] == false
        })
        .await;
        let mut first = None;
        let mut first_answer = Value::Null;
        for i in 0..10 {
            let status = authority.status(&binding, None).unwrap();
            let request = apply(
                "alpha",
                &status,
                &format!("burst-{i}"),
                json!({"time.applet.show_seconds": i % 2 == 0}),
            );
            let reply = settingsd::service::dispatch(
                &mut authority,
                "settings.apply",
                &request.to_string(),
            )
            .unwrap();
            assert_eq!(reply["status"], "changed");
            let revision = authority.accepted.revision;
            let headers = BTreeMap::from([(
                NOTICE_REVISION.into(),
                format!("{}/{}", authority.accepted.incarnation, revision.0),
            )]);
            let notice =
                json!({"binding":binding,"authority":"alpha","changed":["time"],"changed_at":{}});
            let (rc, body, _) = service
                .call_with_headers_raw_within(
                    "settingsd.beta.bus",
                    MIRROR_REVISION,
                    &headers,
                    &notice.to_string(),
                    Duration::from_secs(3),
                )
                .await
                .unwrap();
            assert_eq!(rc, 0, "{body}");
            if i == 0 {
                first = Some(command_until(&mut incoming, MIRROR_ATTACH).await);
                first_answer = json!({"notices":true,"push":old_push(&authority)});
            }
        }
        assert!(
            incoming.try_recv().is_err(),
            "a second pull was sent while the first was held"
        );
        service
            .respond(&first.unwrap(), 0, &first_answer.to_string())
            .await
            .unwrap();
        let last = command_until(&mut incoming, MIRROR_ATTACH).await;
        service
            .respond(
                &last,
                0,
                &json!({"notices":true,"push":old_push(&authority)}).to_string(),
            )
            .await
            .unwrap();
        status_until(&probe, "settingsd", "alpha", "last burst revision", |s| {
            s["revision"] == json!(authority.accepted.revision)
        })
        .await;
        let headers = BTreeMap::from([(
            NOTICE_REVISION.into(),
            format!(
                "{}/{}",
                authority.accepted.incarnation, authority.accepted.revision.0
            ),
        )]);
        let body = json!({"binding":binding,"authority":"alpha","changed":[],"changed_at":{}});
        let (rc, response, _) = service
            .call_with_headers_raw_within(
                "settingsd.beta.bus",
                MIRROR_REVISION,
                &headers,
                &body.to_string(),
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        assert_eq!(rc, 0, "{response}");
        assert!(
            tokio::time::timeout(Duration::from_millis(300), incoming.recv())
                .await
                .is_err()
        );
        eprintln!("ten-commit burst: 2 attach pulls, 0 for the held revision");
    });
}

#[test]
#[ignore = "requires exact-revision noded (MIX_TEST_NODED_EXE)"]
fn a_mirror_on_a_second_broker_republishes_forwards_serves_stale_and_catches_up() {
    runtime().block_on(async {
        let mut fixture = Fixture::with_remote_policy(&["alpha", "beta"], "enforce");
        let profile = fixture.profile("alpha");
        let mirror_root = fixture.root.path().join("mirror");
        let (authority_log, mirror_log) = (
            fixture.root.path().join("authority.log"),
            fixture.root.path().join("mirror.log"),
        );
        let authority_args = [
            "serve",
            "--instance",
            "alpha",
            "--root",
            profile.to_str().unwrap(),
        ];
        let mut authority = fixture.brokers[0].settingsd(&authority_args, &authority_log);
        let (alpha_url, beta_url) = (fixture.brokers[0].url(), fixture.brokers[1].url());
        let mut a = Watch::new(&alpha_url, "observer-alpha").await;
        let b_client = connect(&beta_url, "operator-beta").await;
        // The authority answers across the mesh before the mirror starts.
        ready(
            &b_client,
            "settingsd.alpha.bus",
            "settings.status",
            json!({"binding": binding("alpha")}),
        )
        .await;
        b_client.close().await;
        let _mirror = fixture.brokers[1].settingsd(
            &[
                "serve",
                "--instance",
                "alpha",
                "--mirror-of",
                "alpha",
                "--root",
                mirror_root.to_str().unwrap(),
            ],
            &mirror_log,
        );
        let mut b = Watch::new(&beta_url, "observer-beta").await;
        a.subscribe_delta().await;
        b.subscribe_delta().await;
        let status = status_until(&b.client, "settingsd", "alpha", "an attached mirror", |s| {
            s["role"] == "mirror" && s["stale"] == false
        })
        .await;
        assert_eq!(status["authority"], "alpha");
        let first = status["revision"].clone();
        let authority_status = ready(
            &a.client,
            "settingsd",
            "settings.status",
            json!({"binding": binding("alpha")}),
        )
        .await;
        assert_eq!(authority_status["role"], "authority");
        assert!(
            authority_status["mirrors"].get("beta").is_some(),
            "{authority_status}"
        );

        // The same topics at the same revision on both nodes.
        a.until("alpha's topics", |l| all_at(l, &first)).await;
        b.until("beta's topics", |l| all_at(l, &first)).await;
        assert_eq!(
            a.latest, b.latest,
            "the mirror's bodies are the authority's"
        );
        a.settle(Duration::from_millis(300)).await;
        b.settle(Duration::from_millis(300)).await;
        a.since();
        b.since();

        // Use a notice that fits the lane so sender verification handles it.
        // A local caller and another service on the authority's node cannot
        // advertise a revision for settingsd.
        let push = json!({"binding": binding("alpha"), "authority": "alpha",
            "changed": [], "changed_at": {}});
        let notice_headers = BTreeMap::from([(
            settingsd::mirroring::NOTICE_REVISION.into(),
            format!("{}/999", status["incarnation"].as_str().unwrap()),
        )]);
        let mut spoofed = notice_headers.clone();
        spoofed.extend([
            ("broker_peer".to_owned(), "alpha".to_owned()),
            ("broker_service".to_owned(), "settingsd".to_owned()),
            ("mesh_from".to_owned(), "settingsd".to_owned()),
        ]);
        let (rc, text, _) = b
            .client
            .call_with_headers_raw(
                "settingsd",
                "settings.mirror.revision",
                &spoofed,
                &push.to_string(),
            )
            .await
            .unwrap();
        assert!(rc >= 10 && text.contains("wrong_sender"), "{rc} {text}");
        let (rc, text, _) = a
            .client
            .call_with_headers_raw(
                "settingsd.beta.bus",
                "settings.mirror.revision",
                &notice_headers,
                &push.to_string(),
            )
            .await
            .unwrap();
        assert!(rc >= 10 && text.contains("wrong_sender"), "{rc} {text}");
        let mut stop = push.clone();
        stop["stopping"] = json!(true);
        let (rc, body) = raw(&b.client, "settingsd", "settings.mirror.revision", &stop).await;
        assert_eq!(
            (rc >= 10, &body["status"]),
            (true, &json!("wrong_sender")),
            "{body}"
        );
        let attach = json!({"binding": binding("alpha"), "node": "beta", "revision": "1"});
        let (rc, body) = raw(&a.client, "settingsd", "settings.mirror.attach", &attach).await;
        assert_eq!(
            (rc >= 10, &body["status"]),
            (true, &json!("wrong_sender")),
            "{body}"
        );
        let unmoved = status_until(&b.client, "settingsd", "alpha", "unmoved", |_| true).await;
        assert_eq!(
            unmoved["revision"], first,
            "the forged revision did not advance the mirror"
        );
        assert_eq!(unmoved["stale"], false, "nor did it touch stale");
        let mirror_log_before_commit = fs::metadata(&mirror_log).unwrap().len() as usize;

        // An authority commit: the mirror republishes the same topics (and so
        // was not wedged by the forged revision).
        let request = apply(
            "alpha",
            &authority_status,
            "on-the-authority",
            json!({"time.applet.show_seconds": true}),
        );
        let changed = a
            .client
            .call("settingsd", "settings.apply", request)
            .await
            .unwrap();
        let second = changed["receipt"]["revision"].clone();
        let moved = |l: &BTreeMap<String, Value>| {
            at(l, &keys("time"), &second) && at(l, &snapshot(), &second)
        };
        a.until("the commit on alpha", moved).await;
        b.until("the commit on beta", moved).await;
        a.settle(Duration::from_millis(1000)).await;
        b.settle(Duration::from_millis(1000)).await;
        let expected = BTreeSet::from([keys("time"), snapshot()]);
        assert_eq!(a.since(), expected);
        assert_eq!(
            b.since(),
            expected,
            "the mirror republishes only what moved"
        );
        assert_eq!(a.latest, b.latest);
        assert_eq!(a.deltas.len(), 1);
        assert_eq!(a.deltas, b.deltas);
        assert_eq!(b.deltas[0]["prev"], first);
        assert_eq!(b.deltas[0]["revision"], second);

        let received = fs::read_to_string(&mirror_log).unwrap();
        let notices: Vec<_> = received[mirror_log_before_commit..].lines().filter(|line|
            line.contains("settings request received") && line.contains("command=settings.mirror.revision")
        ).collect();
        assert_eq!(notices.len(), 1, "{received}");
        let bytes: usize = notices[0].split_once("bytes=").unwrap().1.split_whitespace().next().unwrap().parse().unwrap();
        assert!(bytes < 4096, "{bytes}");
        let sent = fs::read_to_string(&authority_log).unwrap();
        let pulls = sent.lines().filter(|line|
            line.contains("settings request received") && line.contains("command=settings.mirror.attach")
                && line.contains("from=bridge-beta")
        ).count();
        assert_eq!(pulls, 2, "one bootstrap and one pull after the commit");
        eprintln!("v2 notice case: 1 notice ({bytes} bytes with headers), 1 attach pull after commit, 1 bootstrap pull");

        // A write through the mirror gets the authority's receipt, and its
        // replay by operation_id returns the same one.
        let mirror_status = status_until(&b.client, "settingsd", "alpha", "current", |s| {
            s["revision"] == second
        })
        .await;
        let request = apply(
            "alpha",
            &mirror_status,
            "through-the-mirror",
            json!({"accessibility.invert": true}),
        );
        let through = b
            .client
            .call("settingsd", "settings.apply", request.clone())
            .await
            .unwrap();
        assert_eq!(through["status"], "changed", "{through}");
        assert_eq!(through["replayed"], false);
        let third = through["receipt"]["revision"].clone();
        let replay = b
            .client
            .call("settingsd", "settings.apply", request.clone())
            .await
            .unwrap();
        assert_eq!(replay["replayed"], true);
        assert_eq!(replay["receipt"], through["receipt"]);
        let receipt = a
            .client
            .call(
                "settingsd",
                "settings.status",
                json!({"binding": binding("alpha"), "operation_id": "through-the-mirror"}),
            )
            .await
            .unwrap();
        assert_eq!(
            receipt["receipt"], through["receipt"],
            "the authority holds the receipt"
        );
        let moved = |l: &BTreeMap<String, Value>| at(l, &keys("accessibility"), &third);
        a.until("the mirrored write on alpha", moved).await;
        b.until("the mirrored write on beta", moved).await;
        assert_eq!(
            a.latest[&keys("accessibility")],
            b.latest[&keys("accessibility")]
        );

        // The mirror serves its stale cache and relays the enforced broker's
        // refusal while the authority is stopped.
        authority.terminate();
        status_until(&b.client, "settingsd", "alpha", "stale", |s| {
            s["stale"] == true
        })
        .await;
        let cached = b
            .client
            .call(
                "settingsd",
                "settings.get",
                json!({"binding": binding("alpha"), "view": "values", "prefix": "accessibility"}),
            )
            .await
            .unwrap();
        assert_eq!(cached["revision"], third);
        assert_eq!(cached["values"]["accessibility.invert"], true);
        let mut refused = request.clone();
        refused["operation_id"] = json!("while-down");
        refused["expected_revision"] = third.clone();
        let (rc, body) = raw(&b.client, "settingsd", "settings.apply", &refused).await;
        assert!(rc >= 10, "{rc} {body}");
        assert_eq!(body["error"], "remote_not_allowed", "{body}");

        // The authority comes back: it pushes to the mirror it had attached.
        let mut authority = fixture.brokers[0].settingsd(&authority_args, &authority_log);
        status_until(&b.client, "settingsd", "alpha", "attached again", |s| {
            s["stale"] == false
        })
        .await;

        // A crash (kill -9) sends no notice and the mesh has no peer-down
        // event to tell the mirror: it still reports current, until its next
        // forwarded write finds the authority gone, refuses it, and goes
        // stale.
        authority.stop();
        let before = status_until(&b.client, "settingsd", "alpha", "read", |_| true).await;
        assert_eq!(before["stale"], false, "no event reaches the mirror");
        refused["operation_id"] = json!("after-the-crash");
        let (rc, body) = raw(&b.client, "settingsd", "settings.apply", &refused).await;
        assert!(rc >= 10, "{rc} {body}");
        assert_eq!(body["error"], "remote_not_allowed", "{body}");
        status_until(
            &b.client,
            "settingsd",
            "alpha",
            "stale after the refusal",
            |s| s["stale"] == true,
        )
        .await;
        let _authority = fixture.brokers[0].settingsd(&authority_args, &authority_log);
        status_until(
            &b.client,
            "settingsd",
            "alpha",
            "attached after the crash",
            |s| s["stale"] == false,
        )
        .await;

        // The mirror's own broker restarts while the authority commits: on
        // its reconnect the mirror re-attaches and catches up.
        b.client.close().await;
        fixture.brokers[1].process.stop();
        let current = ready(
            &a.client,
            "settingsd",
            "settings.status",
            json!({"binding": binding("alpha")}),
        )
        .await;
        let request = apply(
            "alpha",
            &current,
            "while-the-mirror-is-away",
            json!({"time.applet.show_date": false}),
        );
        let changed = a
            .client
            .call("settingsd", "settings.apply", request)
            .await
            .unwrap();
        let fourth = changed["receipt"]["revision"].clone();
        a.until("the commit while away", |l| at(l, &keys("time"), &fourth))
            .await;
        fixture.brokers[1].start();
        let mut b = Watch::new(&beta_url, "observer-beta-again").await;
        status_until(&b.client, "settingsd", "alpha", "caught up", |s| {
            s["revision"] == fourth && s["stale"] == false
        })
        .await;
        // A reconnect republishes every topic, at the revision the attach
        // brought, not the cache's.
        b.until("beta's topics after its reconnect", |l| all_at(l, &fourth))
            .await;
        // And the cache's revision never went out first: publication is held
        // while the attach is in flight.
        let early: Vec<_> = b.history.iter().filter(|(_, r)| *r == third).collect();
        assert!(early.is_empty(), "the stale cache was published: {early:?}");
        assert_eq!(a.latest[&keys("time")], b.latest[&keys("time")]);
        let mirror_log = fs::read_to_string(&mirror_log).unwrap();
        assert!(
            mirror_log.contains("mirror took the authority's revision"),
            "{mirror_log}"
        );

        // The authority's broker goes away. Whatever the mirror's broker then
        // answers is no authority's reply: the write is refused as
        // authority_unreachable and the cache goes stale.
        a.client.close().await;
        fixture.brokers[0].process.stop();
        let held = status_until(&b.client, "settingsd", "alpha", "read", |_| true).await;
        let lost = apply(
            "alpha",
            &held,
            "authority-broker-down",
            json!({"accessibility.invert": false}),
        );
        let (rc, body) = raw(&b.client, "settingsd", "settings.apply", &lost).await;
        assert!(rc >= 10, "{rc} {body}");
        assert_eq!(body["status"], "authority_unreachable", "{body}");
        assert_eq!(body["node"], "alpha");
        status_until(
            &b.client,
            "settingsd",
            "alpha",
            "stale with the authority's broker down",
            |s| s["stale"] == true,
        )
        .await;
        // Its broker back, the authority reconnects and tells the mirror,
        // which holds its revision and is current again.
        fixture.brokers[0].start();
        let healed = status_until(
            &b.client,
            "settingsd",
            "alpha",
            "current with the authority's broker back",
            |s| s["stale"] == false,
        )
        .await;
        assert_eq!(healed["revision"], held["revision"]);
        b.client.close().await;
    });
}

async fn observed_bytes(
    destination: &SupervisedClient,
    rpc: impl std::future::Future<Output = (u8, String, Option<String>)>,
    receive: &mut tokio::sync::mpsc::UnboundedReceiver<bus::SupervisedDelivery>,
) -> usize {
    let observe = async {
        let delivery = tokio::time::timeout(Duration::from_secs(5), receive.recv())
            .await
            .unwrap()
            .unwrap();
        let command = delivery.command();
        assert_eq!(command.command, "settings.apply");
        let bytes = lane_bytes(command);
        destination.respond(command, 0, "{}").await.unwrap();
        bytes
    };
    let (reply, bytes) = tokio::join!(rpc, observe);
    assert_eq!(reply.0, 0, "{reply:?}");
    bytes
}

fn accounts(count: usize) -> Value {
    Value::Array(
        (1..=count)
            .map(|n| {
                json!({
                    "id": format!("00000000-0000-7000-8000-{n:012}"),
                    "name": format!("User {n}"),
                    "url": "https://mail.example.com",
                    "email": format!("user{n}@example.com"),
                    "signature": "x".repeat(4096),
                    "ca_path": null,
                    "enabled": true,
                    "identities": [],
                })
            })
            .collect(),
    )
}

async fn apply_wire(client: &NodedClient, body: String) -> (u8, String, Option<String>) {
    client
        .call_with_headers_raw("settingsd", "settings.apply", &BTreeMap::new(), &body)
        .await
        .unwrap()
}

#[test]
#[ignore = "requires exact-revision noded (MIX_TEST_NODED_EXE)"]
fn remote_requests_without_a_principal_are_refused_on_every_protected_command() {
    runtime().block_on(async {
        let fixture = Fixture::with_remote_policy(&["alpha", "beta"], "observe");
        let profile = fixture.profile("alpha");
        let [alpha, beta] = &fixture.brokers[..] else {
            unreachable!()
        };
        let _authority = alpha.settingsd(
            &[
                "serve",
                "--instance",
                "alpha",
                "--root",
                profile.to_str().unwrap(),
            ],
            &fixture.root.path().join("authority.log"),
        );
        let local = connect(&alpha.url(), "operator").await;
        // Observe-mode ingress does not attach a verified remote principal.
        let remote = connect(&beta.url(), "remote-test").await;
        let status = ready(
            &local,
            "settingsd",
            "settings.status",
            json!({"binding":binding("alpha")}),
        )
        .await;
        let help = ready(&remote, "settingsd.alpha.bus", "HELP", json!({})).await;
        assert_eq!(
            ready(&remote, "settingsd.alpha.bus", "app.describe", json!({})).await,
            help
        );
        for command in settingsd::service::COMMANDS {
            let (rc, body) = raw(&remote, "settingsd.alpha.bus", command, &json!({})).await;
            assert_eq!(
                (rc, &body["status"]),
                (10, &json!("unverified_caller")),
                "{command}: {body}"
            );
        }
        let after = ready(
            &local,
            "settingsd",
            "settings.status",
            json!({"binding":binding("alpha")}),
        )
        .await;
        assert_eq!(status["revision"], after["revision"]);
    });
}

#[test]
#[ignore = "requires exact-revision noded (MIX_TEST_NODED_EXE)"]
fn real_apply_requests_obey_the_64_kib_lane_and_refusals_preserve_the_store() {
    runtime().block_on(async {
        let fixture = Fixture::with_remote_policy(&["alpha", "beta"], "enforce");
        let profile = fixture.profile("fixture");
        let [alpha, beta] = &fixture.brokers[..] else { unreachable!() };
        let a = connect(&alpha.url(), "operator").await;
        let b = connect(&beta.url(), "operator").await;
        let binding: settings::Binding = serde_json::from_value(binding("fixture")).unwrap();
        let (store, accepted) = settingsd::store::Store::open(&profile, &binding).unwrap();
        let status = json!({"incarnation":accepted.incarnation,"revision":accepted.revision});
        drop(store);
        let body15 = apply("fixture", &status, "00000000-0000-7000-8000-000000000015", json!({"email.accounts":accounts(15)})).to_string();
        let mut body16 = apply("fixture", &status, "00000000-0000-7000-8000-000000000016", json!({"email.accounts":accounts(16)}));
        let mut source = apply("fixture", &status, "valid-context-source",
            json!({"appearance.mode":"dark","appearance.source":design::EMBEDDED_DEFAULT_SOURCE}));
        source["reset"] = json!([]);
        source["request_digest"] = Value::Null;
        assert_eq!(source.to_string().len(), 44_650);

        // The recorders use verified v2 registrations and the same service
        // names as the real authority and mirror. Only their lane is unbounded,
        // so they can measure the frames the production lane would refuse.
        let recorder = alpha.verified("settingsd").await;
        let mirror_sender = beta.verified("settingsd").await;
        let mut a_frames = recorder.deliveries().unwrap();
        let mut b_frames = mirror_sender.deliveries().unwrap();
        let headers = BTreeMap::new();
        let mut lengths = Vec::new();
        for body in [&body15, &body16.to_string(), &source.to_string()] {
            let local = observed_bytes(&recorder, apply_wire(&a, body.clone()), &mut a_frames).await;
            let mirror = observed_bytes(&mirror_sender, apply_wire(&b, body.clone()), &mut b_frames).await;
            let mesh = observed_bytes(&recorder, async {
                mirror_sender.call_with_headers_raw("settingsd.alpha.bus", "settings.apply", &headers, body).await.unwrap()
            }, &mut a_frames).await;
            lengths.push((local, mirror, mesh));
        }
        eprintln!("command bytes with headers (authority local / mirror local / forwarded): 15 accounts {:?}, 16 accounts {:?}, design {:?}", lengths[0], lengths[1], lengths[2]);
        let (local15, mirror15, remote15) = lengths[0];
        assert!(local15 < 65536 && mirror15 < 65536 && remote15 < 65536);
        let (local16, mirror16, remote16) = lengths[1];
        assert!(local16 > 65536 && mirror16 > 65536 && remote16 > 65536);
        let (local_source, _, _) = lengths[2];
        assert!(local_source < 65536);
        recorder.deregister().await.unwrap();
        mirror_sender.deregister().await.unwrap();

        let authority_log = fixture.root.path().join("authority.log");
        let _authority = alpha.settingsd(&["serve", "--instance", "fixture", "--root", profile.to_str().unwrap()], &authority_log);
        ready(&a, "settingsd", "settings.status", json!({"binding":binding})).await;
        let accepted = serde_json::from_str::<Value>(&apply_wire(&a, body15.clone()).await.1).unwrap();
        assert_eq!(accepted["status"], "changed", "{accepted}");
        let revision = accepted["receipt"]["revision"].clone();
        let mirror_root = fixture.root.path().join("mirror");
        let _mirror = beta.settingsd(&["serve", "--instance", "fixture", "--mirror-of", "alpha", "--root",
            mirror_root.to_str().unwrap()], &fixture.root.path().join("mirror.log"));
        status_until(&b, "settingsd", "fixture", "mirror current", |s| s["stale"] == false).await;
        let before = fs::read(profile.join("desktop.conf.mix")).unwrap();
        body16["expected_revision"] = revision.clone();
        let busy = (10, r#"{"error_code":"BUSY","message":"incoming command queue is full"}"#.to_owned(), Some("BUSY".to_owned()));
        for client in [&a, &b] {
            let answer = tokio::time::timeout(Duration::from_secs(3), apply_wire(client, body16.to_string())).await.unwrap();
            assert_eq!(answer, busy);
        }

        // The identical 16-account body cannot get through the mirror's own
        // lane. Exercise actual refusal relay as well: pad a valid JSON body
        // enough that the extra verified mesh headers cross the lane limit.
        let padding = 65536 - remote15 + 24;
        assert!(mirror15 + padding + 8 < 65536, "mesh headers must be larger");
        let mut padded = body15;
        padded.insert_str(1, &" ".repeat(padding));
        let relayed = tokio::time::timeout(Duration::from_secs(3), apply_wire(&b, padded)).await.unwrap();
        assert_eq!(relayed, busy);
        let after = ready(&a, "settingsd", "settings.status", json!({"binding":binding})).await;
        assert_eq!(after["revision"], revision);
        assert_eq!(fs::read(profile.join("desktop.conf.mix")).unwrap(), before);
        source["expected_revision"] = revision;
        let imported = apply_wire(&a, source.to_string()).await;
        assert_eq!(imported.0, 0, "{imported:?}");
        assert_eq!(serde_json::from_str::<Value>(&imported.1).unwrap()["status"], "changed");
    });
}

#[cfg(test)]
#[path = "../../../tests/lib/binaries.rs"]
mod test_binaries;
