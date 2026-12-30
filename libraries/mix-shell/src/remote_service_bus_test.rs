// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::{DropProbe, FixtureCredentials, Native};
use ::bus::native_client::{NodedClient, UnixConnectOutcome, VerifiedConnection};
use mix::{
    error::MixError,
    evaluator::{Evaluator, sync_ext},
    native_workers::WorkerRegistrar,
    value::Value as MixValue,
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(3);

#[test]
fn child() {
    if std::env::var_os("REMOTED_PROOF_CHILD").is_some() {
        if let Ok(mask) = std::env::var("REMOTED_PROOF_UMASK") {
            // SAFETY: this is the fixture child, before the service starts.
            unsafe { libc::umask(u32::from_str_radix(&mask, 8).unwrap() as libc::mode_t) };
        }
        std::process::exit(crate::run_serve("remoted.mix", "remote", true));
    }
}

pub(super) fn install_fixture(
    eval: &mut Evaluator,
    native: Arc<Native>,
    registrar: WorkerRegistrar,
    credentials: FixtureCredentials,
) {
    let held = RefCell::new(Vec::new());
    eval.register(
        "remote_fixture",
        sync_ext(move |args| {
            let [MixValue::String(command), arg] = args.as_slice() else {
                return Err(MixError::structured(
                    "ARGUMENT",
                    "Expected a fixture command.",
                ));
            };
            let body = match command.as_str() {
                "hold" => {
                    native
                        .fixture
                        .hold_session_result
                        .store(matches!(arg, MixValue::Bool(true)), Relaxed);
                    json!({})
                }
                "handles" => json!({
                    "sessions": native.sessions.lock().unwrap().keys().cloned().collect::<Vec<_>>(),
                    "questions": native.pending.lock().unwrap().keys().cloned().collect::<Vec<_>>(),
                }),
                "disconnect_next" => {
                    native.fixture.disconnect_next.store(true, Relaxed);
                    json!({})
                }
                "watch_drop" => {
                    let MixValue::List(args) = arg else {
                        panic!("expected session and marker")
                    };
                    let [MixValue::String(id), MixValue::String(marker)] = args.as_slice() else {
                        panic!("expected session and marker");
                    };
                    let started = format!("{marker}.start");
                    let release = format!("{marker}.release");
                    let done = format!("{marker}.done");
                    native.slot(id).unwrap().browse.lock().unwrap()._drop_probe =
                        Some(DropProbe(Some(Box::new(move || {
                            fs::write(started, std::thread::current().name().unwrap()).unwrap();
                            let deadline = Instant::now() + Duration::from_secs(15);
                            while !Path::new(&release).is_file() && Instant::now() < deadline {
                                std::thread::sleep(Duration::from_millis(10));
                            }
                            fs::write(done, "").unwrap();
                        }))));
                    json!({})
                }
                "omit_acceptability" => {
                    native.fixture.omit_acceptability.store(true, Relaxed);
                    json!({})
                }
                "age_listing" => {
                    let MixValue::String(id) = arg else {
                        panic!("expected session ID")
                    };
                    let slot = native.slot(id).unwrap();
                    for listing in slot.browse.try_lock().unwrap().listings.values_mut() {
                        listing.touched -= super::SNAPSHOT_IDLE;
                    }
                    json!({})
                }
                "fill_workers" => {
                    let mut held = held.borrow_mut();
                    while let Ok(sender) = registrar.register() {
                        held.push(sender);
                    }
                    json!({"held": held.len()})
                }
                "release_workers" => {
                    for sender in held.borrow_mut().drain(..) {
                        sender.finish(json!({}));
                    }
                    json!({})
                }
                "has_password" => {
                    let MixValue::String(id) = arg else {
                        panic!("expected site ID")
                    };
                    json!({"has_password": !credentials.forgotten.lock().unwrap().contains(id)})
                }
                _ => unreachable!(),
            };
            Ok(crate::bus::json_to_value(&body))
        }),
    );
}

struct Fixture {
    dir: tempfile::TempDir,
    broker: test_broker::Broker,
    process: Option<Child>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let broker = test_broker::Broker::start();
        let root = dir.path();
        fs::write(
            root.join("node.conf.mix"),
            format!("noded: {{ unix_socket: {:?} }}\n", broker.endpoint),
        )
        .unwrap();
        let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../services/remoted/scripts");
        for file in [
            "remoted.mix",
            "actions.mix",
            "policy.mix",
            "state.mix",
            "execute.mix",
        ] {
            fs::copy(scripts.join(file), root.join(file)).unwrap();
        }
        let entry = root.join("remoted.mix");
        let script = fs::read_to_string(&entry).unwrap();
        let fixture = r#"
on remote.fixture
  $cmd = $event.args.cmd
  $arg = $event.args.arg
  if $cmd == "receipt_limit" then $state.receipt_limit = $arg end
  if $cmd == "age_receipt" and $state.receipts[$arg].until != nil then
    $state.receipts[$arg].until = monotonic() - 1
  end
  $body = if $cmd == "receipt" then $state.receipts[$arg]
    elif $cmd == "connection" then $event.headers.broker_connection
    elif $cmd == "run" then $state.run
    elif $cmd == "receipt_limit" or $cmd == "age_receipt" then {}
    else remote_fixture($cmd, $arg) end
  reply(0, json_encode($body))
end
"#;
        fs::write(entry, format!("{script}\n{fixture}")).unwrap();
        Self {
            dir,
            broker,
            process: None,
        }
    }

    async fn client(&self, name: &str) -> VerifiedConnection {
        let UnixConnectOutcome::VerifiedUnix(connection) =
            NodedClient::connect_unix(name, &self.broker.url, &self.broker.options(), None)
                .await
                .unwrap()
        else {
            panic!("expected verified Unix");
        };
        connection
    }

    fn state_home(&self) -> PathBuf {
        self.dir.path().join("xdg/state")
    }

    fn spawn(&mut self, changed: bool, events: bool, umask: &str) {
        let root = self.dir.path();
        let stderr = fs::File::create(root.join("stderr")).unwrap();
        let account = Command::new("id").arg("-un").output().unwrap();
        assert!(account.status.success());
        let account = String::from_utf8(account.stdout).unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "remote_service::bus_test::child", "--nocapture"])
            .current_dir(root)
            .env("REMOTED_PROOF_CHILD", "1")
            .env("REMOTED_PROOF_SLOW_LIST", "1")
            .env("REMOTED_PROOF_UMASK", umask)
            .env("MIX_NODE_CONFIG", root.join("node.conf.mix"))
            .env("MIX_BROKER_ACCOUNT", account.trim())
            .env("MIX_ETC", root)
            .env("MIX_STATS", "off")
            // The test harness normally gives the child a smaller stack
            // than the process main thread used by mixd.
            .env("RUST_MIN_STACK", (8 * 1024 * 1024).to_string())
            .env("XDG_STATE_HOME", self.state_home())
            .env_remove("MIX_SESSION_FD")
            .env_remove("MIX_NODED_URL")
            .env_remove("MIX_BUS_SOCKET")
            .env_remove("REMOTED_PROOF_EVENTS")
            .env_remove("REMOTED_PROOF_NEW_PEER")
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr));
        if changed {
            cmd.env("REMOTED_PROOF_NEW_PEER", "1");
        }
        if events {
            cmd.env("REMOTED_PROOF_EVENTS", "1");
        }
        self.process = Some(cmd.spawn().unwrap());
    }

    async fn start(&mut self, caller: &NodedClient, changed: bool, events: bool) {
        self.start_with_umask(caller, changed, events, "022").await;
    }

    async fn start_with_umask(
        &mut self,
        caller: &NodedClient,
        changed: bool,
        events: bool,
        umask: &str,
    ) {
        self.spawn(changed, events, umask);
        let root = self.dir.path();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let ready = raw(caller, "remote.actions", json!({})).await;
            if matches!(ready, Some((0, _))) {
                return;
            }
            assert!(
                Instant::now() < deadline
                    && self.process.as_mut().unwrap().try_wait().unwrap().is_none(),
                "ready: {ready:?}\n{}",
                fs::read_to_string(root.join("stderr")).unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn restart(&mut self, caller: &NodedClient) {
        self.stop();
        let deadline = Instant::now() + WAIT;
        while caller
            .list_services()
            .await
            .unwrap()
            .iter()
            .any(|s| s == "remote")
        {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.start(caller, true, false).await;
    }

    fn stop(&mut self) {
        if let Some(mut process) = self.process.take() {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop();
        if std::thread::panicking() {
            eprintln!(
                "remoted stderr:\n{}",
                fs::read_to_string(self.dir.path().join("stderr")).unwrap_or_default()
            );
        }
    }
}

async fn raw(client: &NodedClient, command: &str, args: Value) -> Option<(u8, Value)> {
    raw_text(client, command, &args.to_string()).await
}

async fn raw_text(client: &NodedClient, command: &str, args: &str) -> Option<(u8, Value)> {
    let (rc, body, _) = client
        .call_with_headers_raw_within("remote", command, &BTreeMap::new(), args, WAIT)
        .await
        .ok()?;
    Some((
        rc,
        serde_json::from_str(&body).unwrap_or_else(|_| json!(body)),
    ))
}

async fn call(client: &NodedClient, id: &str, params: Value) -> (u8, Value) {
    raw(
        client,
        "remote.execute",
        json!({"id": id, "params": params}),
    )
    .await
    .unwrap_or_else(|| panic!("no reply to {id}"))
}

async fn execute(client: &NodedClient, id: &str, params: Value) -> Value {
    let (rc, body) = call(client, id, params).await;
    assert_eq!(rc, 0, "{id}: {body}");
    body
}

async fn control(client: &NodedClient, cmd: &str, arg: Value) -> Value {
    let (rc, body) = raw(client, "remote.fixture", json!({"cmd":cmd,"arg":arg}))
        .await
        .unwrap();
    assert_eq!(rc, 0, "{body}");
    body
}

async fn wait_handles(client: &NodedClient, count: usize) {
    let deadline = Instant::now() + WAIT;
    loop {
        let sessions = control(client, "handles", Value::Null).await["sessions"].clone();
        if sessions.as_array().unwrap().len() == count {
            return;
        }
        assert!(Instant::now() < deadline, "{sessions}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn add_site(client: &NodedClient, scheme: &str, kind: &str) -> Value {
    execute(
        client,
        "sites.add",
        json!({
            "request_id":req(),"label":"Fixture site","scheme":scheme,"host":"files.example.org",
            "port":21,"user":"viewer","start":{"utf8":"/video"},
            "auth":{"kind":kind,"profile_ref":null}
        }),
    )
    .await
}

async fn connect(client: &NodedClient, site: &Value, rev: u64) -> Value {
    execute(
        client,
        "connect",
        json!({
            "request_id":req(),"site_id":site["site_id"],"if_rev":rev,"pane_generation":7,
        }),
    )
    .await
}

async fn question(client: &NodedClient, ticket: &Value) -> Value {
    assert_eq!(wait_op(client, ticket, true).await["state"], "waiting");
    execute(client, "challenge.get", json!({"op_id":ticket["op_id"]})).await
}

fn accept(question: &Value) -> Value {
    json!({"request_id":req(),"challenge_id":question["challenge_id"],"decision":"accept"})
}

async fn login(client: &NodedClient, site: &Value) -> Value {
    let ticket = connect(client, site, 1).await;
    execute(
        client,
        "trust.answer",
        accept(&question(client, &ticket).await),
    )
    .await;
    let done = wait_op(client, &ticket, false).await;
    assert_eq!(done["state"], "done", "{done}");
    done["result"]["session_id"].clone()
}

#[tokio::test]
async fn trust_wait_only_belongs_to_the_service_that_connected() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let viewer = fixture.client("example-viewer").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    let untrusted = connect(viewer.client(), &site, 1).await;
    assert_eq!(
        wait_op(client, &untrusted, false).await["error_code"],
        "TRUST_REQUIRED"
    );
    assert_eq!(
        call(client, "challenge.get", json!({"op_id":untrusted["op_id"]}))
            .await
            .1["error_code"],
        "FORBIDDEN"
    );
    assert_eq!(
        control(client, "handles", Value::Null).await["questions"],
        json!([])
    );
    login(client, &site).await;
}

#[tokio::test]
async fn receipts_evict_only_after_the_operation_retention() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    control(client, "receipt_limit", json!(2)).await;
    let mut first = json!({
        "request_id":req(),"label":"First","scheme":"r1","host":"files.example.org","port":21,
        "user":"viewer","start":{"utf8":"/"},"auth":{"kind":"password","profile_ref":null}
    });
    let site = execute(client, "sites.add", first.clone()).await;
    let connect_args =
        json!({"request_id":req(),"site_id":site["site_id"],"if_rev":1,"pane_generation":null});
    let pending = execute(client, "connect", connect_args.clone()).await;
    wait_op(client, &pending, true).await;
    assert!(
        control(client, "receipt", connect_args["request_id"].clone()).await["until"].is_null()
    );
    let mut next = first.clone();
    next["request_id"] = json!(req());
    assert_eq!(
        call(client, "sites.add", next.clone()).await.1["error_code"],
        "BUSY"
    );
    assert_eq!(execute(client, "sites.add", first.clone()).await, site);
    control(client, "age_receipt", first["request_id"].clone()).await;
    execute(client, "sites.add", next.clone()).await;
    assert!(
        control(client, "receipt", first["request_id"].clone())
            .await
            .is_null()
    );
    assert_eq!(execute(client, "connect", connect_args).await, pending);
    control(client, "age_receipt", next["request_id"].clone()).await;
    first["label"] = json!("New request");
    assert_ne!(
        execute(client, "sites.add", first).await["site_id"],
        site["site_id"]
    );
}

#[tokio::test]
async fn connect_and_answer_receipts_expire_together() {
    connect_receipt_lifetime(false).await;
}

#[tokio::test]
async fn interleaved_operation_does_not_take_the_answer_receipt() {
    connect_receipt_lifetime(true).await;
}

async fn connect_receipt_lifetime(interleave: bool) {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    control(client, "receipt_limit", json!(2)).await;
    let mut site_args = json!({
        "request_id":req(),"label":"Fixture site","scheme":"r1","host":"files.example.org",
        "port":21,"user":"viewer","start":{"utf8":"/"},"auth":{"kind":"password","profile_ref":null}
    });
    let site = execute(client, "sites.add", site_args.clone()).await;
    control(client, "age_receipt", site_args["request_id"].clone()).await;
    let connect_args =
        json!({"request_id":req(),"site_id":site["site_id"],"if_rev":1,"pane_generation":null});
    let connect = execute(client, "connect", connect_args.clone()).await;
    let answer_args = accept(&question(client, &connect).await);
    if interleave {
        site_args["request_id"] = json!(req());
        execute(client, "sites.add", site_args.clone()).await;
        control(client, "receipt_limit", json!(3)).await;
    }

    control(client, "hold", json!(true)).await;
    let answer = execute(client, "trust.answer", answer_args.clone()).await;
    assert_eq!(
        execute(client, "connect", connect_args.clone()).await,
        connect
    );
    assert_eq!(
        execute(client, "trust.answer", answer_args.clone()).await,
        answer
    );

    let requests = [&connect_args["request_id"], &answer_args["request_id"]];
    for request in requests {
        // Advance only deadlines that the service has already assigned.
        control(client, "age_receipt", request.clone()).await;
    }
    site_args["request_id"] = json!(req());
    assert_eq!(
        call(client, "sites.add", site_args.clone()).await.1["error_code"],
        "BUSY"
    );
    assert_eq!(
        execute(client, "op.get", json!({"op_id":connect["op_id"]})).await["state"],
        "running"
    );

    control(client, "hold", json!(false)).await;
    assert_eq!(wait_op(client, &connect, false).await["state"], "done");
    assert_eq!(
        execute(client, "connect", connect_args.clone()).await,
        connect
    );
    assert_eq!(
        execute(client, "trust.answer", answer_args.clone()).await,
        answer
    );
    let first = control(client, "receipt", requests[0].clone()).await;
    let second = control(client, "receipt", requests[1].clone()).await;
    assert_eq!(first["op_id"], connect["op_id"]);
    assert_eq!(second["op_id"], connect["op_id"]);
    assert!(first["until"].is_number());
    assert_eq!(first["until"], second["until"]);
    assert_eq!(
        call(client, "sites.add", site_args.clone()).await.1["error_code"],
        "BUSY"
    );
    for request in requests {
        control(client, "age_receipt", request.clone()).await;
    }
    execute(client, "sites.add", site_args).await;
    assert!(
        control(client, "receipt", requests[0].clone())
            .await
            .is_null()
    );
    assert_eq!(
        control(client, "receipt", requests[1].clone()).await["body"],
        answer
    );
}

#[tokio::test]
async fn storage_modes_with_umask_000() {
    check_storage_modes("000").await;
}

#[tokio::test]
async fn storage_modes_with_umask_777() {
    check_storage_modes("777").await;
}

async fn check_storage_modes(mask: &str) {
    use std::os::unix::fs::MetadataExt;

    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    fixture
        .start_with_umask(desktop.client(), false, false, mask)
        .await;
    let state = fixture.state_home();
    let dir = state.join("mix/remoted");
    let owner = fs::metadata(fixture.dir.path()).unwrap().uid();
    for parent in [state.parent().unwrap(), &state, &state.join("mix")] {
        let meta = fs::metadata(parent).unwrap();
        assert_eq!(
            meta.mode() & 0o7777,
            0o755,
            "{mask}: {}",
            parent.display()
        );
        assert_eq!(meta.uid(), owner);
    }
    let meta = fs::metadata(&dir).unwrap();
    assert_eq!(meta.mode() & 0o7777, 0o700);
    assert_eq!(meta.uid(), owner);
    for name in ["sites.db", "sites.db-wal", "sites.db-shm"] {
        let meta = fs::metadata(dir.join(name)).unwrap();
        assert_eq!(meta.mode() & 0o7777, 0o600, "{mask}: {name}");
        assert_eq!(meta.nlink(), 1);
        assert_eq!(meta.uid(), owner);
    }
}

#[tokio::test]
async fn storage_refuses_unsafe_base_mode() {
    use std::os::unix::fs::PermissionsExt;

    let mut fixture = Fixture::new();
    let base = fixture.state_home().join("mix");
    fs::create_dir_all(&base).unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o775)).unwrap();
    fixture.spawn(false, false, "022");
    check_storage_refusal(&mut fixture, "base mode").await;
}

#[tokio::test]
async fn private_site_storage_refusals() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    for fault in [
        "directory",
        "mode",
        "database_link",
        "journal_link",
        "shared_memory",
        "hard_link",
    ] {
        let mut fixture = Fixture::new();
        let root = fixture.dir.path();
        let base = fixture.state_home().join("mix");
        let dir = base.join("remoted");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let database = dir.join("sites.db");
        let sentinel = root.join("unrelated");
        fs::write(&sentinel, b"unchanged").unwrap();
        fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o600)).unwrap();
        match fault {
            "directory" => fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap(),
            "mode" => {
                fs::write(&database, "").unwrap();
                fs::set_permissions(&database, fs::Permissions::from_mode(0o644)).unwrap();
            }
            "database_link" => symlink(&sentinel, database).unwrap(),
            "journal_link" => symlink(&sentinel, dir.join("sites.db-journal")).unwrap(),
            "shared_memory" => symlink(dir.join("missing"), dir.join("sites.db-shm")).unwrap(),
            "hard_link" => fs::hard_link(&sentinel, database).unwrap(),
            _ => unreachable!(),
        }
        fixture.spawn(false, false, "022");
        check_storage_refusal(&mut fixture, fault).await;
        assert_eq!(
            fs::read(fixture.dir.path().join("unrelated")).unwrap(),
            b"unchanged"
        );
    }
}

async fn check_storage_refusal(fixture: &mut Fixture, fault: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(exit) = fixture.process.as_mut().unwrap().try_wait().unwrap() {
            assert!(!exit.success(), "{fault}");
            break;
        }
        assert!(Instant::now() < deadline, "storage accepted {fault}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        fs::read_to_string(fixture.dir.path().join("stderr"))
            .unwrap()
            .contains("STORAGE_UNSAFE"),
        "{fault}"
    );
}

async fn wait_op(client: &NodedClient, ticket: &Value, waiting: bool) -> Value {
    let until = Instant::now() + WAIT;
    loop {
        let status = execute(client, "op.get", json!({"op_id": ticket["op_id"]})).await;
        if ["done", "failed", "cancelled"].contains(&status["state"].as_str().unwrap())
            || (waiting && status["state"] == "waiting")
        {
            return status;
        }
        assert!(Instant::now() < until, "{status}");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn req() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "00000000-0000-4000-8000-{:012x}",
        NEXT.fetch_add(1, Relaxed)
    )
}

fn location(site: &Value, path: Value) -> Value {
    json!({"site_id": site["site_id"], "scheme": "r1", "path": path})
}

#[tokio::test]
async fn fake_provider_bus_round_trip() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let other = fixture.client("example-client").await;
    let agent = fixture.client("mcp-example").await;
    let client = desktop.client();
    let legacy = NodedClient::connect("example-legacy", &fixture.broker.url)
        .await
        .unwrap();
    let mut legacy_events = legacy.incoming_async().await.unwrap();
    legacy
        .call_with_headers(
            "noded",
            "topic.subscribe",
            &BTreeMap::from([("name".into(), "remote.op".into())]),
            "",
        )
        .await
        .unwrap();
    fixture.start(client, false, true).await;
    let actions = raw(client, "remote.actions", json!({})).await.unwrap().1;
    assert_eq!(actions["actions"].as_array().unwrap().len(), 27);
    let providers = execute(agent.client(), "providers", json!({})).await;
    assert!(
        providers["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["scheme"] == "r1")
    );
    assert_eq!(
        call(
            agent.client(),
            "sites.list",
            json!({"cursor":null,"limit":1})
        )
        .await
        .1["hint"],
        "Drive Dopus."
    );
    assert_eq!(
        call(&legacy, "providers", json!({})).await.1["error_code"],
        "FORBIDDEN"
    );
    assert_eq!(
        call(client, "queue.list", json!({"cursor":null,"limit":1}))
            .await
            .1["error_code"],
        "UNSUPPORTED"
    );

    let mut params = json!({
        "request_id":req(),"label":"Fixture site","scheme":"r1","host":"files.example.org",
        "port":21,"user":"viewer","start":{"utf8":"/video"},
        "auth":{"kind":"password","profile_ref":null}
    });
    let site = execute(client, "sites.add", params.clone()).await;
    let reordered = format!(
        r#"{{"params":{{"auth":{{"profile_ref":null,"kind":"password"}},"start":{{"utf8":"/video"}},"user":"viewer","port":21,"host":"files.example.org","scheme":"r1","label":"Fixture site","request_id":{}}},"id":"sites.add"}}"#,
        params["request_id"]
    );
    assert_eq!(
        raw_text(client, "remote.execute", &reordered).await,
        Some((0, site.clone()))
    );
    let receipt = control(client, "receipt", params["request_id"].clone()).await;
    assert!(receipt["until"].is_number());
    assert_eq!(receipt["digest"].as_str().unwrap().len(), 64);
    assert_eq!(receipt["body"], site);
    params["start"] = json!({"b64":"L3ZpZGVv"});
    assert_eq!(execute(client, "sites.add", params.clone()).await, site);
    params["label"] = json!("Conflicting label");
    assert_eq!(
        call(client, "sites.add", params).await.1["error_code"],
        "CONFLICT"
    );
    let event = tokio::time::timeout(WAIT, async {
        while let Some(event) = legacy_events.recv().await {
            if event.command == "remote.op" {
                return event;
            }
        }
        panic!("event stream closed");
    })
    .await
    .unwrap();
    assert_eq!(event.command, "remote.op");
    let data: Value = serde_json::from_str(&event.body).unwrap();
    assert_eq!(data["site_id"], site["site_id"]);
    assert!(!data.as_object().unwrap().contains_key("result"));
    assert!(!event.body.contains("files.example.org"));

    let open = execute(
        client,
        "connect",
        json!({
            "request_id":req(),"site_id":site["site_id"],"if_rev":1,"pane_generation":7
        }),
    )
    .await;
    assert_eq!(wait_op(client, &open, true).await["state"], "waiting");
    assert_eq!(
        call(
            other.client(),
            "challenge.get",
            json!({"op_id":open["op_id"]})
        )
        .await
        .1["error_code"],
        "FORBIDDEN"
    );
    let question = execute(client, "challenge.get", json!({"op_id":open["op_id"]})).await;
    assert_eq!(question["details"]["identity_kind"], "certificate_pin");
    for field in ["names_match_host", "signature_ok", "dates_ok", "acceptable"] {
        assert_eq!(question["details"][field], true, "{question}");
    }
    let approve =
        json!({"request_id":req(),"challenge_id":question["challenge_id"],"decision":"accept"});
    assert_eq!(
        call(other.client(), "trust.answer", approve.clone())
            .await
            .1["error_code"],
        "FORBIDDEN"
    );
    let answer = execute(client, "trust.answer", approve.clone()).await;
    assert_eq!(execute(client, "trust.answer", approve).await, answer);
    let ready = wait_op(client, &open, false).await;
    assert_eq!(ready["result"]["effective_caps"]["no_clobber_rename"], true);
    assert_eq!(
        call(
            client,
            "trust.answer",
            json!({
                "request_id":req(),"challenge_id":question["challenge_id"],"decision":"accept"
            })
        )
        .await
        .1["error_code"],
        "CHALLENGE_EXPIRED"
    );
    let session = &ready["result"]["session_id"];
    let mkdir = execute(
        client,
        "mkdir",
        json!({"request_id":req(),"session_id":session,
        "location":location(&site,json!({"utf8":"/video/aaa"})),"pane_generation":7}),
    )
    .await;
    assert_eq!(
        wait_op(client, &mkdir, false).await["result"]["created"],
        true
    );
    let mut page = json!({
        "session_id":session,"location":location(&site,json!({"utf8":"/video"})),
        "cursor":null,"limit":1,"pane_generation":7
    });
    let start = Instant::now();
    let first = execute(client, "list", page.clone()).await;
    let running = execute(other.client(), "op.get", json!({"op_id":first["op_id"]})).await;
    assert_eq!(running["state"], "running");
    assert!(start.elapsed() < Duration::from_millis(350));
    page["cursor"] = wait_op(client, &first, false).await["result"]["next"].clone();
    assert!(page["cursor"].is_string());
    let second = execute(client, "list", page).await;
    assert_eq!(
        wait_op(client, &second, false).await["result"]["entries"][0]["name"],
        json!({"b64":"/w=="})
    );

    let path = location(&site, json!({"b64":"L3ZpZGVvL/8="}));
    let stat = execute(
        client,
        "stat",
        json!({"session_id":session,"location":path,"pane_generation":7}),
    )
    .await;
    let status = wait_op(client, &stat, false).await;
    assert_eq!(status["result"]["meta"]["type"], "file");
    assert_eq!(
        execute(client, "op.get", json!({"op_id":stat["op_id"]})).await,
        status
    );
    let refused = execute(
        client,
        "stat",
        json!({"session_id":session,
        "location":location(&site,json!({"utf8":"/refused"})),"pane_generation":7}),
    )
    .await;
    assert_eq!(
        wait_op(client, &refused, false).await["error_code"],
        "REMOTE_REFUSED"
    );
    let dest = location(&site, json!({"b64":"L3ZpZGVvL/4="}));
    let rename = execute(
        client,
        "rename",
        json!({"request_id":req(),"session_id":session,
        "from":path,"to":dest,"pane_generation":7}),
    )
    .await;
    assert_eq!(
        wait_op(client, &rename, false).await["result"]["renamed"],
        true
    );
    let stat_dest = execute(
        client,
        "stat",
        json!({"session_id":session,
        "location":dest,"pane_generation":7}),
    )
    .await;
    assert_eq!(
        wait_op(client, &stat_dest, false).await["result"],
        status["result"]
    );
    let deleted = execute(
        client,
        "delete",
        json!({"request_id":req(),"session_id":session,
        "location":dest,"pane_generation":7}),
    )
    .await;
    assert_eq!(
        wait_op(client, &deleted, false).await["result"]["deleted"],
        true
    );

    let history = raw(client, "remote.history", json!({"limit": 1000}))
        .await
        .unwrap();
    assert_eq!(history.0, 0, "{}", history.1);
    assert!(
        history.1["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["ref"] == rename["op_id"])
    );
    assert!(
        history.1["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["kind"] != "query"
                && row["data"]["action"] != "list"
                && row["data"]["action"] != "stat")
    );
    for marker in [
        "/video",
        "L3ZpZGVvL/8=",
        "L3ZpZGVvL/4=",
        "files.example.org",
        "Fixture site",
        "fixture file payload",
    ] {
        assert!(!history.1.to_string().contains(marker), "{marker}");
    }
    assert!(!status.to_string().contains("fixture file payload"));
    let root = fixture.state_home().join("mix/remoted");
    fs::rename(root.join("history"), root.join("saved-history")).unwrap();
    fs::write(root.join("history"), "").unwrap();
    let edit = json!({"request_id":req(),"site_id":site["site_id"],"if_rev":1,"changes":{"label":"Updated"}});
    assert_eq!(
        call(client, "sites.edit", edit.clone()).await.1["error_code"],
        "HISTORY_DEGRADED"
    );
    assert_eq!(
        execute(client, "sites.list", json!({"cursor":null,"limit":1})).await["sites"][0]["label"],
        "Fixture site"
    );
    let interrupted = execute(
        client,
        "list",
        json!({"session_id":session,"location":location(&site,json!({"utf8":"/video"})),
            "cursor":null,"limit":10,"pane_generation":7}),
    )
    .await;
    let disconnect = execute(
        client,
        "disconnect",
        json!({"request_id":req(),"session_id":session}),
    )
    .await;
    assert_eq!(
        wait_op(client, &disconnect, false).await["result"]["disconnected"],
        true
    );
    assert_eq!(
        wait_op(client, &interrupted, false).await["state"],
        "cancelled"
    );
    fs::remove_file(root.join("history")).unwrap();
    fs::rename(root.join("saved-history"), root.join("history")).unwrap();
    assert_eq!(execute(client, "sites.edit", edit).await["rev"], 2);

    fixture.restart(client).await;
    assert_eq!(
        call(client, "op.get", json!({"op_id":stat["op_id"]}))
            .await
            .1["error_code"],
        "NOT_FOUND"
    );
    assert_eq!(
        execute(client, "sites.list", json!({"cursor":null,"limit":1})).await["sites"][0]["label"],
        "Updated"
    );
    let request =
        || json!({"request_id":req(),"site_id":site["site_id"],"if_rev":2,"pane_generation":8});
    let changed = execute(client, "connect", request()).await;
    assert_ne!(changed["run"], open["run"]);
    assert_eq!(
        wait_op(client, &changed, false).await["error_code"],
        "TRUST_CHANGED"
    );
    let review_args = request();
    let review = execute(client, "connect", review_args.clone()).await;
    assert_eq!(wait_op(client, &review, true).await["state"], "waiting");
    let question = execute(client, "challenge.get", json!({"op_id":review["op_id"]})).await;
    assert_eq!(question["kind"], "trust_replace");
    let replace_args = json!({"request_id":req(),"site_id":site["site_id"],
        "if_rev":2,"challenge_id":question["challenge_id"],"decision":"accept"});
    let replacement = execute(client, "trust.replace", replace_args.clone()).await;
    let done = wait_op(client, &review, false).await;
    assert_eq!(
        done["result"],
        json!({"session_id":null,"review":{
            "challenge_id":question["challenge_id"],"decision":"accepted","site_rev":3
        }})
    );
    let connect_receipt = control(client, "receipt", review_args["request_id"].clone()).await;
    let replace_receipt = control(client, "receipt", replace_args["request_id"].clone()).await;
    assert_eq!(replace_receipt["op_id"], review["op_id"]);
    assert!(connect_receipt["until"].is_number());
    assert_eq!(replace_receipt["until"], connect_receipt["until"]);
    assert_eq!(
        execute(client, "trust.replace", replace_args).await,
        replacement
    );
    let replay = raw(client, "remote.history", json!({"limit": 1000}))
        .await
        .unwrap()
        .1;
    assert!(
        replay["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["ref"] == rename["op_id"])
    );
    let outside = NodedClient::connect("example-outside", &fixture.broker.url)
        .await
        .unwrap();
    let mut events = outside.incoming_async().await.unwrap();
    outside
        .call_with_headers(
            "noded",
            "topic.subscribe",
            &BTreeMap::from([("name".into(), "remote.op".into())]),
            "",
        )
        .await
        .unwrap();
    let current = execute(
        client,
        "connect",
        json!({
            "request_id":req(),"site_id":site["site_id"],"if_rev":3,"pane_generation":9
        }),
    )
    .await;
    assert_eq!(wait_op(client, &current, false).await["state"], "done");
    assert!(
        tokio::time::timeout(Duration::from_millis(150), async {
            while let Some(record) = events.recv().await {
                if record.command == "remote.op" {
                    return;
                }
            }
        })
        .await
        .is_err()
    );
}

#[tokio::test]
async fn site_edits_rebind_or_cancel_questions_and_close_late_logins() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    let ticket = connect(client, &site, 1).await;
    let question = question(client, &ticket).await;
    execute(
        client,
        "sites.edit",
        json!({
            "request_id":req(),"site_id":site["site_id"],"if_rev":1,"changes":{"label":"Renamed"},
        }),
    )
    .await;
    control(client, "hold", json!(true)).await;
    execute(client, "trust.answer", accept(&question)).await;
    wait_handles(client, 1).await;
    execute(client, "sites.edit", json!({
        "request_id":req(),"site_id":site["site_id"],"if_rev":2,"changes":{"host":"other.example.org"},
    })).await;
    assert_eq!(wait_op(client, &ticket, false).await["error_code"], "STALE");
    control(client, "hold", json!(false)).await;
    wait_handles(client, 0).await;

    let waiting = add_site(client, "r1", "password").await;
    let pending = connect(client, &waiting, 1).await;
    assert_eq!(wait_op(client, &pending, true).await["state"], "waiting");
    assert_eq!(
        control(client, "handles", Value::Null).await["questions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    execute(
        client,
        "sites.remove",
        json!({
            "request_id":req(),"site_id":waiting["site_id"],"if_rev":1,
        }),
    )
    .await;
    assert_eq!(
        control(client, "handles", Value::Null).await["questions"],
        json!([])
    );
    assert_eq!(
        wait_op(client, &pending, false).await["error_code"],
        "STALE"
    );

    let pinned = add_site(client, "r1", "password").await;
    let session = login(client, &pinned).await;
    execute(
        client,
        "disconnect",
        json!({"request_id":req(),"session_id":session}),
    )
    .await;
    control(client, "hold", json!(true)).await;
    let late = connect(client, &pinned, 1).await;
    wait_handles(client, 1).await;
    execute(
        client,
        "sites.remove",
        json!({
            "request_id":req(),"site_id":pinned["site_id"],"if_rev":1,
        }),
    )
    .await;
    assert_eq!(wait_op(client, &late, false).await["error_code"], "STALE");
    control(client, "hold", json!(false)).await;
    wait_handles(client, 0).await;
}

#[tokio::test]
async fn reload_waits_for_fast_cleanup_and_leaves_slow_cleanup_running() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let root = fixture.dir.path();
    for (marker, slow) in [("fast-drop", false), ("slow-drop", true)] {
        let site = add_site(client, "r1", "password").await;
        let session = login(client, &site).await;
        let run = control(client, "run", Value::Null).await;
        let started_marker = root.join(format!("{marker}.start"));
        let release = root.join(format!("{marker}.release"));
        let done = root.join(format!("{marker}.done"));
        control(client, "watch_drop", json!([session, marker])).await;
        if !slow {
            // Hold the destructor for part of the reload so the test can
            // distinguish waiting for completion from leaving it detached.
            let release = release.clone();
            let started_marker = started_marker.clone();
            tokio::spawn(async move {
                tokio::time::timeout(WAIT, async {
                    while !started_marker.exists() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap();
                tokio::time::sleep(Duration::from_millis(250)).await;
                fs::write(release, "").unwrap();
            });
        }
        let started = Instant::now();
        assert_eq!(raw(client, "RELOAD", json!({})).await.unwrap().0, 0);
        tokio::time::timeout(Duration::from_millis(6200), async {
            loop {
                if let Some((0, current)) =
                    raw(client, "remote.fixture", json!({"cmd":"run","arg":null})).await
                    && current.is_string()
                    && current != run
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("reload waited beyond the cleanup budget");
        assert_eq!(
            fs::read_to_string(started_marker).unwrap(),
            "remote-cleanup"
        );
        assert_eq!(done.exists(), !slow);
        if slow {
            assert!(started.elapsed() >= super::CLEANUP_WAIT);
            fs::write(release, "").unwrap();
            tokio::time::timeout(WAIT, async {
                while !done.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
    }
}

#[tokio::test]
async fn refusal_is_recorded_as_soon_as_history_recovers() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    add_site(client, "r1", "password").await;
    let root = fixture.state_home().join("mix/remoted");
    fs::rename(root.join("history"), root.join("saved-history")).unwrap();
    fs::write(root.join("history"), "").unwrap();
    let params = json!({"cursor":null,"limit":1});
    assert_eq!(
        call(client, "queue.list", params.clone()).await.1["error_code"],
        "UNSUPPORTED"
    );
    fs::remove_file(root.join("history")).unwrap();
    fs::rename(root.join("saved-history"), root.join("history")).unwrap();
    for _ in 0..2 {
        assert_eq!(
            call(client, "queue.list", params.clone()).await.1["error_code"],
            "UNSUPPORTED"
        );
    }
    let (rc, journal) = raw(client, "remote.history", json!({"limit":100}))
        .await
        .unwrap();
    assert_eq!(rc, 0, "{journal}");
    let rows = journal["rows"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .filter(
                |row| row["data"]["action"] == "queue.list" && row["data"]["code"] == "UNSUPPORTED"
            )
            .count(),
        1
    );
    assert!(
        rows.iter()
            .any(|row| row["data"]["reason"] == "write_failure")
    );
}

#[tokio::test]
async fn a_profile_only_change_forgets_the_password_and_certificate_pin() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    let session = login(client, &site).await;
    assert!(session.is_string());
    let params = json!({"cursor":null,"limit":20});
    assert!(
        execute(client, "sites.list", params.clone()).await["sites"][0]["trust_ref"].is_string()
    );
    execute(
        client,
        "sites.edit",
        json!({
            "request_id":req(),"site_id":site["site_id"],"if_rev":1,
            "changes":{"auth":{"kind":"password","profile_ref":"example-profile"}},
        }),
    )
    .await;
    wait_handles(client, 0).await;
    assert_eq!(
        control(client, "has_password", site["site_id"].clone()).await["has_password"],
        false
    );
    assert!(execute(client, "sites.list", params).await["sites"][0]["trust_ref"].is_null());
    let ticket = connect(client, &site, 2).await;
    assert_eq!(question(client, &ticket).await["kind"], "trust");
}

#[tokio::test]
async fn disconnected_failed_and_expired_listings_require_new_sessions() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    let initial = login(client, &site).await;
    let mkdir = execute(
        client,
        "mkdir",
        json!({
            "request_id":req(),"session_id":initial,
            "location":location(&site,json!({"utf8":"/video/extra"})),"pane_generation":7,
        }),
    )
    .await;
    assert_eq!(wait_op(client, &mkdir, false).await["state"], "done");
    control(client, "disconnect_next", Value::Null).await;
    let stat = execute(client, "stat", json!({
        "session_id":initial,"location":location(&site,json!({"utf8":"/video"})),"pane_generation":7,
    })).await;
    assert_eq!(
        wait_op(client, &stat, false).await["error_code"],
        "DISCONNECTED"
    );
    wait_handles(client, 0).await;
    let ticket = connect(client, &site, 1).await;
    let after_stat = wait_op(client, &ticket, false).await["result"]["session_id"].clone();
    assert!(after_stat.is_string() && after_stat != initial);

    let missing = execute(
        client,
        "list",
        json!({
            "session_id":after_stat,"location":location(&site,json!({"utf8":"/absent"})),
            "cursor":null,"limit":1,"pane_generation":7,
        }),
    )
    .await;
    assert_eq!(
        wait_op(client, &missing, false).await["error_code"],
        "NOT_FOUND"
    );
    wait_handles(client, 0).await;
    let ticket = connect(client, &site, 1).await;
    let after_failure = wait_op(client, &ticket, false).await["result"]["session_id"].clone();
    assert!(after_failure.is_string() && after_failure != after_stat);

    let page = execute(
        client,
        "list",
        json!({
            "session_id":after_failure,"location":location(&site,json!({"utf8":"/video"})),
            "cursor":null,"limit":1,"pane_generation":7,
        }),
    )
    .await;
    assert!(wait_op(client, &page, false).await["result"]["next"].is_string());
    control(client, "age_listing", after_failure.clone()).await;
    wait_handles(client, 0).await;
    let ticket = connect(client, &site, 1).await;
    let after_expiry = wait_op(client, &ticket, false).await["result"]["session_id"].clone();
    assert!(after_expiry.is_string() && after_expiry != after_failure);

    let page = execute(
        client,
        "list",
        json!({
            "session_id":after_expiry,"location":location(&site,json!({"utf8":"/video"})),
            "cursor":null,"limit":1,"pane_generation":7,
        }),
    )
    .await;
    let cursor = wait_op(client, &page, false).await["result"]["next"].clone();
    let wrong_pane = execute(
        client,
        "list",
        json!({
            "session_id":after_expiry,"location":location(&site,json!({"utf8":"/video"})),
            "cursor":cursor,"limit":1,"pane_generation":8,
        }),
    )
    .await;
    assert_eq!(
        wait_op(client, &wrong_pane, false).await["error_code"],
        "CURSOR_EXPIRED"
    );
    wait_handles(client, 0).await;
    let ticket = connect(client, &site, 1).await;
    let after_drop = wait_op(client, &ticket, false).await["result"]["session_id"].clone();
    assert!(after_drop.is_string() && after_drop != after_expiry);
}

#[tokio::test]
async fn disconnect_and_site_retirement_work_with_all_workers_occupied() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let first = add_site(client, "r1", "password").await;
    let first_session = login(client, &first).await;
    let second = add_site(client, "r1", "password").await;
    login(client, &second).await;
    let slow = execute(
        client,
        "list",
        json!({
            "session_id":first_session,"location":location(&first,json!({"utf8":"/video"})),
            "cursor":null,"limit":1,"pane_generation":7,
        }),
    )
    .await;
    assert!(
        control(client, "fill_workers", Value::Null).await["held"]
            .as_u64()
            .unwrap()
            >= 127
    );
    let disconnect = execute(
        client,
        "disconnect",
        json!({"request_id":req(),"session_id":first_session}),
    )
    .await;
    assert_eq!(
        wait_op(client, &disconnect, false).await["result"]["disconnected"],
        true
    );
    assert_eq!(wait_op(client, &slow, false).await["state"], "cancelled");
    execute(
        client,
        "sites.remove",
        json!({"request_id":req(),"site_id":second["site_id"],"if_rev":1}),
    )
    .await;
    wait_handles(client, 0).await;
    control(client, "release_workers", Value::Null).await;
}

#[tokio::test]
async fn failed_saves_keep_the_previous_site_and_a_forgotten_password_stays_gone() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    let open = connect(client, &site, 1).await;
    let ask = question(client, &open).await;
    let db = rusqlite::Connection::open(fixture.state_home().join("mix/remoted/sites.db")).unwrap();
    let block_saves = || {
        db.execute_batch(
        "CREATE TRIGGER refuse_save BEFORE UPDATE ON sites BEGIN SELECT RAISE(FAIL, 'fixture'); END;",
    ).unwrap()
    };
    let allow_saves = || db.execute_batch("DROP TRIGGER refuse_save").unwrap();
    let saved = |site: &Value| -> Value {
        let row: String = db
            .query_row(
                "SELECT record FROM sites WHERE id = ?",
                [site["site_id"].as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&row).unwrap()
    };

    block_saves();
    let approval = accept(&ask);
    assert_eq!(
        call(client, "trust.answer", approval.clone()).await.1["error_code"],
        "IO"
    );
    assert!(saved(&site)["pin"].is_null());
    let list = || execute(client, "sites.list", json!({"cursor":null,"limit":20}));
    assert!(list().await["sites"][0]["trust_ref"].is_null());
    assert_eq!(wait_op(client, &open, true).await["state"], "waiting");
    allow_saves();
    execute(client, "trust.answer", approval).await;
    assert_eq!(wait_op(client, &open, false).await["state"], "done");

    fixture.restart(client).await;
    block_saves();
    for _ in 0..2 {
        let changed = connect(client, &site, 1).await;
        assert_eq!(wait_op(client, &changed, false).await["error_code"], "IO");
        assert_eq!(saved(&site)["trust_changed"], false);
    }
    assert_eq!(
        control(client, "has_password", site["site_id"].clone()).await["has_password"],
        true
    );
    let edit = json!({
        "request_id":req(),"site_id":site["site_id"],"if_rev":1,"changes":{"host":"new.example.org"},
    });
    assert_eq!(call(client, "sites.edit", edit).await.1["error_code"], "IO");
    assert_eq!(
        control(client, "has_password", site["site_id"].clone()).await["has_password"],
        false
    );
    assert_eq!(saved(&site)["host"], "files.example.org");
    assert_eq!(list().await["sites"][0]["host"], "files.example.org");
    assert_eq!(list().await["sites"][0]["rev"], 1);
}

#[tokio::test]
async fn ssh_key_change_has_no_certificate_review_state() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r2", "agent_key").await;
    for _ in 0..2 {
        let open = connect(client, &site, 1).await;
        assert_eq!(
            wait_op(client, &open, false).await["error_code"],
            "TRUST_CHANGED"
        );
    }
    let db = rusqlite::Connection::open(fixture.state_home().join("mix/remoted/sites.db")).unwrap();
    let row: String = db
        .query_row("SELECT record FROM sites", [], |row| row.get(0))
        .unwrap();
    let site: Value = serde_json::from_str(&row).unwrap();
    assert!(site["pin"].is_null());
    assert_eq!(site["trust_changed"], false);
}

#[tokio::test]
async fn missing_acceptability_does_not_authorise_a_trust_answer() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    control(client, "omit_acceptability", Value::Null).await;
    let open = connect(client, &site, 1).await;
    let question = question(client, &open).await;
    assert!(question["details"].get("acceptable").is_none());
    assert_eq!(
        call(client, "trust.answer", accept(&question)).await.1["error_code"],
        "TRUST_INVALID"
    );
    assert_eq!(wait_op(client, &open, true).await["state"], "waiting");
}

#[tokio::test]
async fn broker_refuses_forged_trust_headers_and_history_limits_refusals() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    let open = connect(client, &site, 1).await;
    let question = question(client, &open).await;
    let approval = accept(&question);
    let connection = control(client, "connection", Value::Null)
        .await
        .as_str()
        .unwrap()
        .to_owned();
    let endpoint = fixture.broker.endpoint.clone();
    let request = json!({"id":"trust.answer","params":approval}).to_string();
    // Use a test broker's Unix socket directly. The high-level Bus client
    // overwrites the caller's from header before it reaches the broker.
    tokio::task::spawn_blocking(move || {
        use ::bus::BusMessage;
        for service in ["example-other", "mcp-example-other"] {
            let socket = std::os::unix::net::UnixStream::connect(&endpoint).unwrap();
            socket.set_read_timeout(Some(WAIT)).unwrap();
            socket.set_write_timeout(Some(WAIT)).unwrap();
            let (mut ws, _) = tungstenite::client("ws://localhost/ws", socket).unwrap();
            let mut send = |id: &str, message: BusMessage| {
                let wire = message
                    .with_header("type", "request")
                    .with_header("id", id)
                    .to_wire();
                ws.send(tungstenite::Message::Text(wire.into())).unwrap();
                loop {
                    let frame = ws.read().unwrap();
                    if let tungstenite::Message::Text(text) = frame {
                        let reply = ::bus::bus::parse(&text).unwrap();
                        if reply.get("id") == Some(id) && reply.get("type") == Some("response") {
                            return reply;
                        }
                    }
                }
            };
            let registration = send(
                "register",
                BusMessage::new()
                    .with_header("to", "noded")
                    .with_header("from", service)
                    .with_header("command", "noded.register"),
            );
            assert_eq!(registration.rc(), Some(0), "{registration}");
            for (name, value) in [
                ("from", "dopus"),
                ("topic", "remote.execute"),
                ("broker_service", "dopus"),
                ("broker_connection", connection.as_str()),
            ] {
                let reply = send(
                    name,
                    BusMessage::new()
                        .with_header("to", "remote")
                        .with_header("from", service)
                        .with_header("command", "remote.execute")
                        .with_header(name, value)
                        .with_body(&request),
                );
                assert_eq!(reply.rc(), Some(10), "{name}: {reply}");
                assert_eq!(
                    serde_json::from_str::<Value>(&reply.body).unwrap()["error_code"],
                    "FORBIDDEN",
                    "{name}"
                );
            }
        }
    })
    .await
    .unwrap();
    for _ in 0..3 {
        assert_eq!(
            call(client, "queue.list", json!({"cursor":null,"limit":1}))
                .await
                .1["error_code"],
            "UNSUPPORTED"
        );
    }
    let (_, history) = raw(client, "remote.history", json!({"limit":1000}))
        .await
        .unwrap();
    let rows = history["rows"].as_array().unwrap();
    for (action, code) in [("trust.answer", "FORBIDDEN"), ("queue.list", "UNSUPPORTED")] {
        assert_eq!(
            rows.iter()
                .filter(|row| row["data"]["action"] == action && row["data"]["code"] == code)
                .count(),
            1
        );
    }
    execute(client, "trust.answer", approval).await;
    assert_eq!(wait_op(client, &open, false).await["state"], "done");
}

#[test]
fn installed_unit_leaves_margin_after_the_serve_backstop() {
    let unit = include_str!("../../../services/remoted/units/remoted@.service");
    let serve = include_str!("../../../docs/mix/serve.md");
    let (before, _) = serve
        .split_once(" seconds by default or the configured")
        .unwrap();
    let backstop: u64 = before.split_whitespace().last().unwrap().parse().unwrap();
    let stop: u64 = unit
        .lines()
        .find_map(|line| line.strip_prefix("TimeoutStopSec="))
        .unwrap()
        .parse()
        .unwrap();
    assert!(stop >= backstop + 5);
}
