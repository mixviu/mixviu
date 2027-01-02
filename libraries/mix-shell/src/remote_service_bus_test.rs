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

#[path = "../../../tools/remote-ftps/tests/proftpd.rs"]
pub(super) mod proftpd;
#[allow(dead_code)]
#[path = "../../remote/tests/sftp_openssh.rs"]
mod sftp_openssh;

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
    eval.register(
        "remote_queue_fault",
        sync_ext(|args| {
            let [MixValue::String(point)] = args.as_slice() else {
                panic!("expected a fault name")
            };
            super::transfer::fixture_fault(point);
            Ok(MixValue::Nil)
        }),
    );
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
    fault: Option<&'static str>,
    persistent: bool,
    plain: bool,
    lose_rename: bool,
    real_ftps: bool,
    real_sftp: Option<std::path::PathBuf>,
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
            "queue.mix",
            "queue_policy.mix",
            "queue_runtime.mix",
            "queue_store.mix",
        ] {
            fs::copy(scripts.join(file), root.join(file)).unwrap();
        }
        let entry = root.join("remoted.mix");
        let script = fs::read_to_string(&entry).unwrap();
        let fixture = r#"
$fixture_store = require("queue_store.mix")
on remote.fixture
  $cmd = $event.args.cmd
  $arg = $event.args.arg
  if $cmd == "receipt_limit" then $state.receipt_limit = $arg end
  if $cmd == "record_interrupt" then
    $saved = $fixture_store.get($state.db, $arg.id)
    $fixture_store.save($state.db, $saved, {state: $arg.state}, [])
  end
  if $cmd == "age_receipt" and $state.receipts[$arg].until != nil then
    $state.receipts[$arg].until = monotonic() - 1
  end
  $body = if $cmd == "receipt" then $state.receipts[$arg]
    elif $cmd == "connection" then $event.headers.broker_connection
    elif $cmd == "run" then $state.run
    elif $cmd == "queue_handles" then {connections: len($state.queue_connections), workers: len($state.queue_active)}
    elif $cmd == "queue_offset" then {offset: $fixture_store.get($state.db, $arg).row.partial.offset}
    elif $cmd == "record_interrupt" then {}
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
            fault: None,
            persistent: false,
            plain: false,
            lose_rename: false,
            real_ftps: false,
            real_sftp: None,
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
            .env_remove("REMOTED_PROOF_FAULT")
            .env_remove("REMOTED_PROOF_FAKE_ROOT")
            .env_remove("REMOTED_PROOF_PLAIN")
            .env_remove("REMOTED_PROOF_LOSE_RENAME")
            .env_remove(paths::env::REMOTE_CHECKPOINT_BYTES)
            .env_remove("REMOTED_PROOF_REAL_FTPS")
            .env_remove("REMOTED_PROOF_REAL_SFTP")
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr));
        if changed {
            cmd.env("REMOTED_PROOF_NEW_PEER", "1");
        }
        if events {
            cmd.env("REMOTED_PROOF_EVENTS", "1");
        }
        if let Some(fault) = self.fault {
            cmd.env("REMOTED_PROOF_FAULT", fault).env(
                paths::env::REMOTE_CHECKPOINT_BYTES,
                if self.real_sftp.is_some() || matches!(fault, "before_rename" | "verified_copy") {
                    "131072"
                } else {
                    "4"
                },
            );
        }
        if self.persistent {
            let path = root.join("fake");
            fs::create_dir_all(&path).unwrap();
            cmd.env("REMOTED_PROOF_FAKE_ROOT", path);
        }
        if self.plain {
            cmd.env("REMOTED_PROOF_PLAIN", "1");
        }
        if self.lose_rename {
            cmd.env("REMOTED_PROOF_LOSE_RENAME", "1");
        }
        if self.real_ftps {
            cmd.env("REMOTED_PROOF_REAL_FTPS", "1");
        }
        if let Some(config) = &self.real_sftp {
            cmd.env("REMOTED_PROOF_REAL_SFTP", config);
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
        self.reopen(caller, true).await;
    }

    async fn reopen(&mut self, caller: &NodedClient, changed: bool) {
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
        self.start(caller, changed, false).await;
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
        assert_eq!(meta.mode() & 0o7777, 0o755, "{mask}: {}", parent.display());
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

fn local_operand(path: &Path) -> Value {
    json!({"scheme":"file","path":{"utf8":path.to_str().unwrap()}})
}

async fn queue_row(client: &NodedClient, id: &Value) -> Value {
    execute(
        client,
        "queue.list",
        json!({"cursor":null,"limit":1,"item_id":id}),
    )
    .await["items"][0]
        .clone()
}

async fn wait_queue(client: &NodedClient, id: &Value, desired: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let row = queue_row(client, id).await;
        if row["state"] == desired {
            return row;
        }
        assert!(
            Instant::now() < deadline
                && !matches!(
                    row["state"].as_str(),
                    Some("failed" | "needs_review" | "cancelled")
                ),
            "waiting for {desired}: {row}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_for_transfer_fault(root: &Path, point: &str) {
    let deadline = Instant::now() + WAIT;
    while fs::read_to_string(root.join("fault")).as_deref().ok() != Some(point) {
        assert!(Instant::now() < deadline, "worker did not reach {point}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn queue_move_preserves_source_after_zero_or_later_checkpoint_timeout() {
    for (missed, has_budget) in [("0", true), ("4", true), ("4", false)] {
        let mut fixture = Fixture::new();
        fixture.persistent = true;
        fixture.fault = Some("checkpoint_size");
        let runtime = fixture.dir.path().join("queue_runtime.mix");
        let script = fs::read_to_string(&runtime).unwrap();
        fs::write(&runtime, script.replace("  remote_queue_checkpoint($worker, $data.token)", &format!(
            "  if $row.attempt != 1 or $data.offset != \"{missed}\" then remote_queue_checkpoint($worker, $data.token) end"
        ))).unwrap();
        if !has_budget {
            let queue = fixture.dir.path().join("queue.mix");
            let script = fs::read_to_string(&queue).unwrap();
            fs::write(
                queue,
                script.replacen("budget: 3, due: nil", "budget: 0, due: nil", 1),
            )
            .unwrap();
        }
        let desktop = fixture.client("dopus").await;
        let client = desktop.client();
        fixture.start(client, false, false).await;
        let site = add_site(client, "r1", "password").await;
        login(client, &site).await;
        let target = fixture.dir.path().join("target");
        let admitted = execute(client, "queue.add", json!({"request_id":req(),"kind":"move","entries":[{
            "source":location(&site,json!({"b64":"L3ZpZGVvL/8="})), "destination":local_operand(&target)
        }]})).await;
        let id = &admitted["item_ids"][0];
        if !has_budget {
            let paused = wait_queue(client, id, "paused").await;
            assert_eq!(paused["error_code"], "TIMEOUT");
            execute(
                client,
                "queue.resume",
                json!({
                    "request_id":req(),"item_id":id,"if_attempt":paused["attempt"]
                }),
            )
            .await;
        }
        let row = wait_queue(client, id, "done").await;
        assert_eq!(row["attempt"], 2);
        assert_eq!(row["source_deleted"], false);
        assert_eq!(fs::read(&target).unwrap(), b"fixture file payload");
        let calls = fs::read_to_string(fixture.dir.path().join("fake/calls")).unwrap();
        assert!(!calls.lines().any(|line| line.starts_with("delete ")));
    }
}

#[tokio::test]
async fn queue_retry_retains_an_unbound_partial_by_exact_name() {
    let mut fixture = Fixture::new();
    fixture.fault = Some("partial_created");
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let target = fixture.dir.path().join("target");
    let admitted = execute(client, "queue.add", json!({"request_id":req(),"kind":"copy","entries":[{
        "source":location(&site,json!({"b64":"L3ZpZGVvL/8="})), "destination":local_operand(&target)
    }]})).await;
    let id = &admitted["item_ids"][0];
    wait_for_transfer_fault(&fixture.state_home(), "partial_created").await;
    fixture.stop();
    let partial = fs::read_dir(fixture.dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "part"))
        .unwrap();
    fs::write(&partial, b"unbound partial").unwrap();
    fixture.fault = None;
    fixture.reopen(client, false).await;
    let paused = wait_queue(client, id, "paused").await;
    execute(
        client,
        "queue.resume",
        json!({"request_id":req(),"item_id":id,"if_attempt":paused["attempt"]}),
    )
    .await;
    let row = wait_queue(client, id, "done").await;
    assert_eq!(row["leftovers"][0]["path"], local_operand(&partial)["path"]);
    assert_eq!(fs::read(&target).unwrap(), b"fixture file payload");
    assert_eq!(fs::read(&partial).unwrap(), b"unbound partial");
    let cleanup = execute(
        client,
        "queue.delete-partial",
        json!({
            "request_id":req(),"item_id":id,"if_attempt":row["attempt"]
        }),
    )
    .await;
    assert_eq!(wait_op(client, &cleanup, false).await["state"], "done");
    assert!(!partial.exists());
}

#[tokio::test]
async fn queue_refuses_upload_with_unconfirmed_size() {
    let mut fixture = Fixture::new();
    fixture.persistent = true;
    fixture.fault = Some("short_completion");
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let source = fixture.dir.path().join("source");
    fs::write(&source, b"upload content").unwrap();
    let admitted = execute(client, "queue.add", json!({"request_id":req(),"kind":"move","entries":[{
        "source":local_operand(&source), "destination":location(&site,json!({"utf8":"/video/target"}))
    }]})).await;
    let row = wait_queue(client, &admitted["item_ids"][0], "failed").await;
    assert_eq!(row["error_code"], "INTEGRITY");
    assert!(source.is_file());
    let calls = fs::read_to_string(fixture.dir.path().join("fake/calls")).unwrap();
    assert!(!calls.lines().any(|line| line.starts_with("rename ")));
}

#[tokio::test]
async fn queue_terminal_store_error_leaves_other_workers_live() {
    let mut fixture = Fixture::new();
    fixture.fault = Some("first_byte");
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let left = fixture.dir.path().join("left");
    let right = fixture.dir.path().join("right");
    let remote = location(&site, json!({"b64":"L3ZpZGVvL/8="}));
    let admitted = execute(
        client,
        "queue.add",
        json!({"request_id":req(),"kind":"copy","entries":[
            {"source":remote,"destination":local_operand(&left)},
            {"source":remote,"destination":local_operand(&right)}
        ]}),
    )
    .await;
    let ids = admitted["item_ids"].as_array().unwrap();
    wait_for_transfer_fault(&fixture.state_home(), "first_byte").await;
    wait_queue(client, &ids[1], "running").await;
    let db = rusqlite::Connection::open(fixture.state_home().join("mix/remoted/sites.db")).unwrap();
    db.execute_batch("CREATE TABLE refused_row (id TEXT);")
        .unwrap();
    db.execute(
        "INSERT INTO refused_row VALUES (?)",
        [ids[0].as_str().unwrap()],
    )
    .unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_publication BEFORE UPDATE ON queue_items
        WHEN NEW.state = 'publishing' AND NEW.item_id IN (SELECT id FROM refused_row)
        BEGIN SELECT RAISE(FAIL, 'fixture'); END;",
    )
    .unwrap();
    fs::write(fixture.state_home().join("fault-release"), "").unwrap();
    let row = wait_queue(client, &ids[0], "failed").await;
    assert_eq!(row["error_code"], "IO");
    wait_queue(client, &ids[1], "done").await;
    assert!(!left.exists());
    assert_eq!(fs::read(&right).unwrap(), b"fixture file payload");
    execute(
        client,
        "sites.remove",
        json!({"request_id":req(),"site_id":site["site_id"],"if_rev":1}),
    )
    .await;
}

#[tokio::test]
async fn queue_folder_child_conflict_fails_the_parent() {
    use std::os::unix::ffi::OsStrExt;
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let root = fixture.dir.path().join("folder");
    fs::create_dir(&root).unwrap();
    let name = root.join(std::ffi::OsStr::from_bytes(b"\xff"));
    fs::write(&name, b"existing file").unwrap();
    let encoded = remote::BytePath::new(name.as_os_str().as_bytes().to_vec()).unwrap();
    let blocker = execute(
        client,
        "queue.add",
        json!({"request_id":req(),"kind":"copy","entries":[{
            "source":location(&site,json!({"b64":"L3ZpZGVvL/8="})),
            "destination":{"scheme":"file","path":encoded}
        }]}),
    )
    .await;
    let blocked = wait_queue(client, &blocker["item_ids"][0], "waiting").await;
    let folder = execute(
        client,
        "queue.add",
        json!({"request_id":req(),"kind":"copy","entries":[{
            "source":location(&site,json!({"utf8":"/video"})), "destination":local_operand(&root)
        }]}),
    )
    .await;
    let row = wait_queue(client, &folder["item_ids"][0], "failed").await;
    assert_eq!(row["error_code"], "CONFLICT");
    assert_eq!(fs::read(&name).unwrap(), b"existing file");
    execute(
        client,
        "queue.cancel",
        json!({"request_id":req(),"item_id":blocked["item_id"],"if_attempt":blocked["attempt"]}),
    )
    .await;
    execute(
        client,
        "sites.remove",
        json!({"request_id":req(),"site_id":site["site_id"],"if_rev":1}),
    )
    .await;
}

#[tokio::test]
async fn queue_scan_resolves_missing_kinds_before_copying() {
    for unresolved in [false, true] {
        let mut fixture = Fixture::new();
        fixture.persistent = true;
        let fake = fixture.dir.path().join("fake");
        fs::create_dir(&fake).unwrap();
        fs::write(
            fake.join("files.json"),
            json!([
                [{"utf8":"/"},null], [{"utf8":"/video"},null],
                [{"utf8":"/video/sub"},null], [{"utf8":"/video/sub/child"},[42]]
            ])
            .to_string(),
        )
        .unwrap();
        fs::write(fake.join("omit-list-kind"), "").unwrap();
        if unresolved {
            fs::write(fake.join("omit-stat-kind"), "/video/sub").unwrap();
        }
        let desktop = fixture.client("dopus").await;
        let client = desktop.client();
        fixture.start(client, false, false).await;
        let site = add_site(client, "r1", "password").await;
        login(client, &site).await;
        let target = fixture.dir.path().join("folder");
        let ticket = execute(
            client,
            "queue.add",
            json!({"request_id":req(),"kind":"copy","entries":[{
                "source":location(&site,json!({"utf8":"/video"})),
                "destination":local_operand(&target)
            }]}),
        )
        .await;
        let id = &ticket["item_ids"][0];
        if unresolved {
            let row = wait_queue(client, id, "failed").await;
            assert_eq!(row["error_code"], "UNSUPPORTED");
            assert!(!target.exists());
        } else {
            wait_queue(client, id, "done").await;
            assert_eq!(fs::read(target.join("sub/child")).unwrap(), [42]);
        }
    }
}

#[tokio::test]
async fn queue_scans_stop_at_the_limit_and_observe_cancel() {
    for (fault, local) in [
        ("small_scan_limit", true),
        ("scan_child", true),
        ("scan_child", false),
    ] {
        let mut fixture = Fixture::new();
        fixture.fault = Some(fault);
        if !local {
            fixture.persistent = true;
            let fake = fixture.dir.path().join("fake");
            fs::create_dir(&fake).unwrap();
            fs::write(
                fake.join("files.json"),
                json!([
                    [{"utf8":"/"},null], [{"utf8":"/video"},null],
                    [{"utf8":"/video/a"},[1]], [{"utf8":"/video/b"},[2]], [{"utf8":"/video/c"},[3]]
                ])
                .to_string(),
            )
            .unwrap();
        }
        let desktop = fixture.client("dopus").await;
        let client = desktop.client();
        fixture.start(client, false, false).await;
        let site = add_site(client, "r1", "password").await;
        login(client, &site).await;
        let source = fixture.dir.path().join("folder");
        if local {
            fs::create_dir(&source).unwrap();
            for child in ["a", "b", "c"] {
                fs::write(source.join(child), b"child").unwrap();
            }
        }
        let remote = location(&site, json!({"utf8":"/video"}));
        let (from, to) = if local {
            (
                local_operand(&source),
                location(&site, json!({"utf8":"/video/folder"})),
            )
        } else {
            (remote, local_operand(&source))
        };
        let admitted = execute(
            client,
            "queue.add",
            json!({"request_id":req(),"kind":"copy","entries":[{
                "source":from,"destination":to
            }]}),
        )
        .await;
        let id = &admitted["item_ids"][0];
        if fault == "scan_child" {
            wait_for_transfer_fault(&fixture.state_home(), fault).await;
            let active = queue_row(client, id).await;
            execute(
                client,
                "queue.cancel",
                json!({"request_id":req(),"item_id":id,"if_attempt":active["attempt"]}),
            )
            .await;
            fs::write(fixture.state_home().join("fault-release"), "").unwrap();
            wait_queue(client, id, "cancelled").await;
            assert_eq!(
                fs::read_to_string(fixture.state_home().join("fault-hits")).unwrap(),
                "scan_child\n"
            );
        } else {
            assert_eq!(
                wait_queue(client, id, "failed").await["error_code"],
                "UNSUPPORTED"
            );
        }
        assert_eq!(
            execute(client, "queue.list", json!({"cursor":null,"limit":200})).await["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
}

#[tokio::test]
async fn queue_folder_move_checks_the_source_once_after_a_lost_delete_reply() {
    let mut fixture = Fixture::new();
    fixture.lose_rename = true;
    fixture.persistent = true;
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let target = fixture.dir.path().join("folder");
    let admitted = execute(
        client,
        "queue.add",
        json!({"request_id":req(),"kind":"move","entries":[{
            "source":location(&site,json!({"utf8":"/video"})), "destination":local_operand(&target)
        }]}),
    )
    .await;
    let row = wait_queue(client, &admitted["item_ids"][0], "done").await;
    assert_eq!(row["source_deleted"], true);
    let calls = fs::read_to_string(fixture.dir.path().join("fake/calls")).unwrap();
    let root_delete = r#"delete {"utf8":"/video"}"#;
    let root_stat = r#"stat {"utf8":"/video"}"#;
    assert_eq!(calls.lines().filter(|line| *line == root_delete).count(), 1);
    assert_eq!(
        calls
            .split_once(root_delete)
            .unwrap()
            .1
            .lines()
            .filter(|line| *line == root_stat)
            .count(),
        1
    );
}

#[tokio::test]
async fn queue_download_upload_and_move_round_trip() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let file = fixture.dir.path().join("private-queue-target");
    let download = json!({
        "request_id":req(),"kind":"copy","entries":[{
            "source":location(&site, json!({"b64":"L3ZpZGVvL/8="})), "destination":local_operand(&file)
        }]
    });
    let ticket = execute(client, "queue.add", download.clone()).await;
    assert_eq!(execute(client, "queue.add", download).await, ticket);
    let row = wait_queue(client, &ticket["item_ids"][0], "done").await;
    assert_eq!(row["source_deleted"], false);
    assert_eq!(fs::read(&file).unwrap(), b"fixture file payload");

    let target = location(&site, json!({"utf8":"/video/private-upload-target"}));
    let upload = json!({
        "request_id":req(),"kind":"move","entries":[{"source":local_operand(&file),"destination":target}]
    });
    let ticket = execute(client, "queue.add", upload).await;
    let row = wait_queue(client, &ticket["item_ids"][0], "done").await;
    assert_eq!(row["source_deleted"], true);
    assert!(!file.exists());
    let back = execute(client, "queue.add", json!({
        "request_id":req(),"kind":"copy","entries":[{"source":target,"destination":local_operand(&file)}]
    })).await;
    wait_queue(client, &back["item_ids"][0], "done").await;
    assert_eq!(fs::read(&file).unwrap(), b"fixture file payload");
    let (rc, history) = raw(client, "remote.history", json!({"limit":1000}))
        .await
        .unwrap();
    assert_eq!(rc, 0);
    let history = history.to_string();
    for private in [
        "private-queue-target",
        "private-upload-target",
        "fixture file payload",
        "L3ZpZGVvL/8=",
    ] {
        assert!(!history.contains(private), "history exposed {private}");
    }
}

#[tokio::test]
async fn queue_folder_retry_skips_verified_children() {
    let mut fixture = Fixture::new();
    fixture.persistent = true;
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let folder = fixture.dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("good"), b"folder content").unwrap();
    std::os::unix::fs::symlink("good", folder.join("repair")).unwrap();
    let ticket = execute(
        client,
        "queue.add",
        json!({
            "request_id":req(),"kind":"copy","entries":[{"source":local_operand(&folder),
                "destination":location(&site, json!({"utf8":"/video/folder"}))}]
        }),
    )
    .await;
    let id = &ticket["item_ids"][0];
    let row = wait_queue(client, id, "failed").await;
    let snapshot = execute(client, "queue.list", json!({"cursor":null,"limit":200})).await;
    let children: Vec<_> = snapshot["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|child| child["parent_id"] == *id)
        .collect();
    assert_eq!(children.len(), 2);
    assert!(
        children.iter().any(|child| child["state"] == "done"),
        "{children:?}"
    );
    assert!(
        children
            .iter()
            .any(|child| child["error_code"] == "UNSUPPORTED"),
        "{children:?}"
    );
    fs::remove_file(folder.join("repair")).unwrap();
    fs::write(folder.join("repair"), b"repaired").unwrap();
    execute(
        client,
        "queue.retry",
        json!({"request_id":req(),"item_id":id,"if_attempt":row["attempt"]}),
    )
    .await;
    wait_queue(client, id, "done").await;
    let calls = fs::read_to_string(fixture.dir.path().join("fake/calls")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.starts_with("upload ") && line.contains("/good."))
            .count(),
        1,
        "{calls}"
    );
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.starts_with("upload ") && line.contains("/repair."))
            .count(),
        1,
        "{calls}"
    );
}

#[tokio::test]
async fn queue_pin_replacement_requeues_bound_partial() {
    let mut fixture = Fixture::new();
    fixture.fault = Some("checkpoint");
    fixture.persistent = true;
    crash_points(fixture.dir.path());
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let file = fixture.dir.path().join("pin-transfer");
    let ticket = execute(
        client,
        "queue.add",
        json!({"request_id":req(),"kind":"copy","entries":[{
            "source":location(&site,json!({"b64":"L3ZpZGVvL/8="})),"destination":local_operand(&file)
        }]}),
    )
    .await;
    let id = &ticket["item_ids"][0];
    let deadline = Instant::now() + Duration::from_secs(12);
    while !fixture.state_home().join("fault").is_file() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    fixture.fault = None;
    fixture.reopen(client, true).await;
    let paused = wait_queue(client, id, "paused").await;
    assert_eq!(paused["bytes"], "4");
    let partial = fs::read_dir(fixture.dir.path())
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
        .unwrap();
    fs::write(partial.path(), b"XXXX").unwrap();
    execute(
        client,
        "queue.resume",
        json!({"request_id":req(),"item_id":id,"if_attempt":paused["attempt"]}),
    )
    .await;
    let changed = wait_queue(client, id, "paused").await;
    assert_eq!(changed["error_code"], "TRUST_CHANGED");
    let review = connect(client, &site, 1).await;
    let approval = question(client, &review).await;
    let answer = execute(
        client,
        "trust.replace",
        json!({"request_id":req(),"challenge_id":approval["challenge_id"],"decision":"accept",
            "site_id":site["site_id"],"if_rev":1}),
    )
    .await;
    assert_eq!(
        wait_op(client, &answer, false).await["result"]["requeued"],
        1
    );
    wait_queue(client, id, "done").await;
    assert_eq!(fs::read(&file).unwrap(), b"fixture file payload");
    let journal = fs::read_to_string(fixture.dir.path().join("fake/calls")).unwrap();
    assert_eq!(
        journal
            .lines()
            .filter(|line| line.starts_with("read "))
            .count(),
        3,
        "{journal}"
    );
}

#[tokio::test]
async fn queue_admission_controls_and_history_during_two_transfers() {
    let mut fixture = Fixture::new();
    fixture.fault = Some("first_byte");
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    let observer = NodedClient::connect("example-queue-observer", &fixture.broker.url)
        .await
        .unwrap();
    let mut events = observer.incoming_async().await.unwrap();
    observer
        .call_with_headers(
            "noded",
            "topic.subscribe",
            &BTreeMap::from([("name".into(), "remote.op".into())]),
            "",
        )
        .await
        .unwrap();
    fixture.start(client, false, true).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let from = location(&site, json!({"b64":"L3ZpZGVvL/8="}));
    let entries = ["one", "two"].map(
        |name| json!({"source":from,"destination":local_operand(&fixture.dir.path().join(name))}),
    );
    let admitted = execute(
        client,
        "queue.add",
        json!({"request_id":req(),"kind":"copy","entries":entries}),
    )
    .await;
    let ids = admitted["item_ids"].as_array().unwrap();
    assert_eq!(
        call(
            client,
            "queue.add",
            json!({"request_id":req(),"kind":"copy","entries":[entries[0]]})
        )
        .await
        .1["error_code"],
        "CONFLICT"
    );
    assert_eq!(
        call(
            client,
            "sites.remove",
            json!({"request_id":req(),"site_id":site["site_id"],"if_rev":1})
        )
        .await
        .1["error_code"],
        "BUSY"
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    while fs::read_to_string(fixture.state_home().join("fault-hits"))
        .unwrap_or_default()
        .lines()
        .count()
        < 2
    {
        assert!(
            Instant::now() < deadline,
            "two transfers did not reach native I/O"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        execute(client, "queue.list", json!({"cursor":null,"limit":200})).await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let row = queue_row(client, &ids[0]).await;
    let history = fixture.state_home().join("mix/remoted/history");
    let saved = history.with_extension("saved");
    fs::rename(&history, &saved).unwrap();
    fs::write(&history, "").unwrap();
    let rejected = json!({"request_id":req(),"kind":"copy","entries":[{"source":from,
        "destination":local_operand(&fixture.dir.path().join("third"))}]});
    assert_eq!(
        call(client, "queue.add", rejected).await.1["error_code"],
        "HISTORY_DEGRADED"
    );
    execute(
        client,
        "queue.pause",
        json!({"request_id":req(),"item_id":ids[0],"if_attempt":row["attempt"]}),
    )
    .await;
    fs::write(fixture.state_home().join("fault-release"), "").unwrap();
    let paused = wait_queue(client, &ids[0], "paused").await;
    let finished = wait_queue(client, &ids[1], "done").await;
    assert_eq!(
        call(
            client,
            "queue.resume",
            json!({"request_id":req(),"item_id":ids[0],"if_attempt":paused["attempt"]})
        )
        .await
        .1["error_code"],
        "HISTORY_DEGRADED"
    );
    execute(
        client,
        "queue.cancel",
        json!({"request_id":req(),"item_id":ids[0],"if_attempt":paused["attempt"]}),
    )
    .await;
    let removal = execute(
        client,
        "queue.delete-partial",
        json!({"request_id":req(),"item_id":ids[0],"if_attempt":paused["attempt"]}),
    )
    .await;
    assert_eq!(wait_op(client, &removal, false).await["state"], "done");
    assert_eq!(queue_row(client, &ids[0]).await["partial"], false);
    fs::remove_file(&history).unwrap();
    fs::rename(&saved, &history).unwrap();
    // The subscribed stream includes queue metadata, but neither operand
    // nor its contents. A terminal during the outage may be dropped.
    let saw_queue = tokio::time::timeout(WAIT, async {
        while let Some(event) = events.recv().await {
            if event.command != "remote.op" {
                continue;
            }
            let view: Value = serde_json::from_str(&event.body).unwrap();
            if view["op_id"] == finished["op_id"] {
                for private in [
                    "utf8",
                    "b64",
                    "path",
                    "fixture file payload",
                    "L3ZpZGVvL/8=",
                ] {
                    assert!(
                        !event.body.contains(private),
                        "queue event exposed {private}"
                    );
                }
                assert_eq!(view["item_id"], ids[1]);
                return true;
            }
        }
        false
    })
    .await
    .unwrap();
    assert!(saw_queue);
}

fn seed_video_file(fixture: &mut Fixture, path: &str, bytes: &[u8]) -> PathBuf {
    fixture.persistent = true;
    let fake = fixture.dir.path().join("fake");
    fs::create_dir(&fake).unwrap();
    fs::write(
        fake.join("files.json"),
        json!([
            [{"utf8":"/"},null], [{"utf8":"/video"},null], [{"utf8":path},bytes]
        ])
        .to_string(),
    )
    .unwrap();
    fake
}

#[tokio::test]
async fn queue_resumed_overwrite_rejects_a_resized_verified_part() {
    check_verified_download(false, Reopen::Resume, true).await;
}

#[tokio::test]
async fn queue_second_resume_rejects_a_rewritten_prefix() {
    check_verified_download(false, Reopen::ResumeTwice, false).await;
}

#[tokio::test]
async fn queue_retry_after_refusal_rejects_a_rewritten_prefix() {
    check_verified_download(false, Reopen::Retry, false).await;
}

#[tokio::test]
async fn queue_folder_resume_finishes_verified_child() {
    check_verified_download(true, Reopen::Resume, false).await;
}

#[tokio::test]
async fn queue_folder_retry_after_refusal_finishes_verified_child() {
    check_verified_download(true, Reopen::Retry, false).await;
}

enum Reopen {
    Resume,
    ResumeTwice,
    Retry,
}

async fn check_verified_download(folder: bool, reopen: Reopen, resize: bool) {
    let mut fixture = Fixture::new();
    fixture.fault = Some("before_rename");
    let mut bytes = vec![42u8; 131072];
    let fake = seed_video_file(&mut fixture, "/video/source", &bytes);
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let destination = fixture.dir.path().join("target");
    let (source, target) = if folder {
        ("/video", destination.join("source"))
    } else {
        ("/video/source", destination.clone())
    };
    let ticket = execute(
        client,
        "queue.add",
        json!({"request_id":req(),"kind":"move","entries":[{
            "source":location(&site,json!({"utf8":source})), "destination":local_operand(&destination)
        }]}),
    )
    .await;
    let owner = &ticket["item_ids"][0];
    wait_for_transfer_fault(&fixture.state_home(), "before_rename").await;
    let page = execute(client, "queue.list", json!({"cursor":null,"limit":10})).await;
    let id = if folder {
        &page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["parent_id"] == *owner)
            .unwrap()["item_id"]
    } else {
        owner
    };
    fs::write(&target, b"keep").unwrap();
    fs::write(fixture.state_home().join("fault-release"), "").unwrap();
    let mut waiting = wait_queue(client, id, "waiting").await;
    assert_eq!(waiting["bytes"], "131072");
    assert_eq!(
        control(client, "queue_offset", id.clone()).await["offset"],
        "131072"
    );
    let part = fs::read_dir(target.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "part"))
        .unwrap();
    assert_eq!(fs::read(&part).unwrap(), bytes);
    let rounds = if matches!(reopen, Reopen::ResumeTwice) {
        2
    } else {
        1
    };
    let mut pause_code = Value::Null;
    for attempt in 1..=rounds {
        let params = || json!({"request_id":req(),"item_id":owner,"if_attempt":attempt});
        let action = if matches!(reopen, Reopen::Retry) {
            let q = question(client, &waiting).await;
            execute(
                client,
                "overwrite.answer",
                json!({"request_id":req(),"challenge_id":q["challenge_id"],"decision":"refuse"}),
            )
            .await;
            wait_queue(client, owner, "failed").await;
            let failed = queue_row(client, id).await;
            assert_eq!(failed["error_code"], "OVERWRITE_REFUSED");
            "queue.retry"
        } else {
            execute(client, "queue.pause", params()).await;
            let paused = wait_queue(client, id, "paused").await;
            pause_code = paused["error_code"].clone();
            "queue.resume"
        };
        if !folder && attempt == rounds {
            // Leave the 64 KiB immediately before the checkpoint untouched.
            bytes[0] = 7;
            if resize {
                bytes.push(8);
            }
            fs::write(&part, &bytes).unwrap();
        }
        execute(client, action, params()).await;
        waiting = wait_queue(client, id, "waiting").await;
        assert_eq!(waiting["attempt"], attempt + 1);
    }
    let approval = question(client, &waiting).await;
    execute(client, "overwrite.answer", accept(&approval)).await;
    let op = wait_op(client, &waiting, false).await;
    if !matches!(reopen, Reopen::Retry) {
        assert_eq!(pause_code, "OVERWRITE_REQUIRED");
    }
    let row = queue_row(client, id).await;
    if folder {
        assert_eq!(row["state"], "done", "{op}");
        wait_queue(client, owner, "done").await;
        assert_eq!(fs::read(&target).unwrap(), bytes);
    } else {
        assert_eq!(op["error_code"], "INTEGRITY", "{row}");
        assert_eq!(
            control(client, "queue_offset", id.clone()).await["offset"],
            "0"
        );
        assert_eq!(row["state"], "failed");
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert_eq!(fs::read(&part).unwrap(), bytes);
    }
    assert_eq!(row["source_deleted"], false);
    let calls = fs::read_to_string(fake.join("calls")).unwrap();
    assert_eq!(calls.matches("read ").count(), 1, "{calls}");
}

#[tokio::test]
async fn queue_verified_copy_paused_at_worker_completion_checks_the_whole_part() {
    let mut fixture = Fixture::new();
    fixture.fault = Some("verified_copy");
    let mut bytes = vec![42u8; 131072];
    let fake = seed_video_file(&mut fixture, "/video/source", &bytes);
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let target = fixture.dir.path().join("target");
    let ticket = execute(client, "queue.add", json!({"request_id":req(),"kind":"move","entries":[{
        "source":location(&site,json!({"utf8":"/video/source"})), "destination":local_operand(&target)
    }]})).await;
    let id = &ticket["item_ids"][0];
    wait_for_transfer_fault(&fixture.state_home(), "verified_copy").await;
    let params = || json!({"request_id":req(),"item_id":id,"if_attempt":1});
    execute(client, "queue.pause", params()).await;
    fs::write(fixture.state_home().join("fault-release"), "").unwrap();
    wait_queue(client, id, "paused").await;
    let part = fs::read_dir(fixture.dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "part"))
        .unwrap();
    bytes[0] = 7;
    fs::write(&part, &bytes).unwrap();
    execute(client, "queue.resume", params()).await;
    let failed = wait_queue(client, id, "failed").await;
    assert_eq!(failed["error_code"], "INTEGRITY");
    assert!(!target.exists());
    assert_eq!(fs::read(&part).unwrap(), bytes);
    let calls = fs::read_to_string(fake.join("calls")).unwrap();
    assert_eq!(calls.matches("read ").count(), 1, "{calls}");
}

#[tokio::test]
async fn queue_verified_upload_reuses_on_resume_only() {
    for retry in [true, false] {
        let mut fixture = Fixture::new();
        fixture.fault = Some("before_rename");
        let fake = seed_video_file(&mut fixture, "/video/other", &[1]);
        let desktop = fixture.client("dopus").await;
        let client = desktop.client();
        fixture.start(client, false, false).await;
        let site = add_site(client, "r1", "password").await;
        let session = login(client, &site).await;
        let source = fixture.dir.path().join("source");
        fs::write(&source, b"replacement").unwrap();
        let target = location(&site, json!({"utf8":"/video/target"}));
        let ticket = execute(
            client,
            "queue.add",
            json!({"request_id":req(),"kind":"move","entries":[{
                "source":local_operand(&source),"destination":target
            }]}),
        )
        .await;
        let id = &ticket["item_ids"][0];
        wait_for_transfer_fault(&fixture.state_home(), "before_rename").await;
        let rename = execute(
            client,
            "rename",
            json!({"request_id":req(),"session_id":session,"pane_generation":7,
                "from":location(&site,json!({"utf8":"/video/other"})),"to":target}),
        )
        .await;
        assert_eq!(wait_op(client, &rename, false).await["state"], "done");
        fs::write(fixture.state_home().join("fault-release"), "").unwrap();
        let mut waiting = wait_queue(client, id, "waiting").await;
        for attempt in 1..=if retry { 1 } else { 2 } {
            let params = || json!({"request_id":req(),"item_id":id,"if_attempt":attempt});
            if retry {
                let q = question(client, &waiting).await;
                execute(
                    client,
                    "overwrite.answer",
                    json!({"request_id":req(),"challenge_id":q["challenge_id"],"decision":"refuse"}),
                )
                .await;
                execute(client, "queue.retry", params()).await;
            } else {
                execute(client, "queue.pause", params()).await;
                execute(client, "queue.resume", params()).await;
            }
            waiting = wait_queue(client, id, "waiting").await;
        }
        let approval = question(client, &waiting).await;
        execute(client, "overwrite.answer", accept(&approval)).await;
        let row = wait_queue(client, id, "done").await;
        assert_eq!(row["source_deleted"], false);
        let calls = fs::read_to_string(fake.join("calls")).unwrap();
        let uploads: Vec<_> = calls.lines().filter(|s| s.starts_with("upload ")).collect();
        if retry {
            assert_eq!(uploads.len(), 2);
            assert_ne!(uploads[0], uploads[1]);
        } else {
            assert_eq!(uploads.len(), 1);
        }
    }
}

#[tokio::test]
async fn queue_rewritten_part_with_restored_mtime_is_kept_for_review() {
    let mut fixture = Fixture::new();
    fixture.fault = Some("before_rename");
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let target = fixture.dir.path().join("target");
    let ticket = execute(client, "queue.add", json!({"request_id":req(),"kind":"move","entries":[{
        "source":location(&site,json!({"b64":"L3ZpZGVvL/8="})), "destination":local_operand(&target)
    }]})).await;
    let id = &ticket["item_ids"][0];
    wait_for_transfer_fault(&fixture.state_home(), "before_rename").await;
    let part = fs::read_dir(fixture.dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "part"))
        .unwrap();
    let file = fs::File::open(&part).unwrap();
    let modified = file.metadata().unwrap().modified().unwrap();
    let changed = vec![42; fs::read(&part).unwrap().len()];
    fs::write(&part, &changed).unwrap();
    file.set_modified(modified).unwrap();
    fs::write(fixture.state_home().join("fault-release"), "").unwrap();
    let row = wait_queue(client, id, "needs_review").await;
    assert_eq!(row["source_deleted"], false);
    assert!(!target.exists());
    assert_eq!(fs::read(part).unwrap(), changed);
}

#[tokio::test]
async fn queue_same_stamp_swap_before_approval_is_detected() {
    check_same_stamp_swap(false).await;
}

#[tokio::test]
async fn queue_same_stamp_swap_before_rename_is_detected() {
    check_same_stamp_swap(true).await;
}

async fn check_same_stamp_swap(before_rename: bool) {
    let mut fixture = Fixture::new();
    if before_rename {
        fixture.fault = Some("before_rename");
    }
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let target = fixture.dir.path().join("target");
    let other = fixture.dir.path().join("other");
    fs::write(&target, b"old").unwrap();
    fs::write(&other, b"new").unwrap();
    let modified = target.metadata().unwrap().modified().unwrap();
    let replacement = fs::File::open(&other).unwrap();
    replacement.set_modified(modified).unwrap();
    let ticket = execute(
        client,
        "queue.add",
        json!({"request_id":req(),"kind":"move","entries":[{
            "source":location(&site,json!({"b64":"L3ZpZGVvL/8="})),
            "destination":local_operand(&target)
        }]}),
    )
    .await;
    let id = &ticket["item_ids"][0];
    let waiting = wait_queue(client, id, "waiting").await;
    let approval = question(client, &waiting).await;
    if !before_rename {
        fs::rename(&other, &target).unwrap();
    }
    execute(client, "overwrite.answer", accept(&approval)).await;
    if before_rename {
        wait_for_transfer_fault(&fixture.state_home(), "before_rename").await;
        fs::rename(&other, &target).unwrap();
        fs::write(fixture.state_home().join("fault-release"), "").unwrap();
    }
    let waiting = wait_queue(client, id, "waiting").await;
    let fresh = question(client, &waiting).await;
    assert_ne!(approval["challenge_id"], fresh["challenge_id"]);
    assert_eq!(approval["details"], fresh["details"]);
    execute(
        client,
        "overwrite.answer",
        json!({"request_id":req(),"challenge_id":fresh["challenge_id"],"decision":"refuse"}),
    )
    .await;
    let failed = wait_queue(client, id, "failed").await;
    assert_eq!(failed["source_deleted"], false);
    assert_eq!(fs::read(&target).unwrap(), b"new");
}

#[tokio::test]
async fn queue_fresh_look_protects_late_target_and_changed_source() {
    for changed_source in [false, true] {
        let mut fixture = Fixture::new();
        fixture.fault = Some("before_rename");
        let desktop = fixture.client("dopus").await;
        let client = desktop.client();
        fixture.start(client, false, false).await;
        let site = add_site(client, "r1", "password").await;
        login(client, &site).await;
        let file = fixture.dir.path().join("protected");
        fs::write(&file, b"initial").unwrap();
        let peer = location(
            &site,
            if changed_source {
                json!({"utf8":"/video/source-change"})
            } else {
                json!({"b64":"L3ZpZGVvL/8="})
            },
        );
        let (source, destination) = if changed_source {
            (local_operand(&file), peer)
        } else {
            (peer, local_operand(&file))
        };
        let ticket = execute(client, "queue.add", json!({"request_id":req(),"kind":"move","entries":[{"source":source,"destination":destination}]})).await;
        let id = &ticket["item_ids"][0];
        if !changed_source {
            let waiting = wait_queue(client, id, "waiting").await;
            let approval = question(client, &waiting).await;
            execute(client, "overwrite.answer", accept(&approval)).await;
        }
        let deadline = Instant::now() + Duration::from_secs(12);
        while !fixture.state_home().join("fault").is_file() {
            assert!(
                Instant::now() < deadline,
                "rename did not reach its last look: {}",
                queue_row(client, id).await
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        fs::write(&file, b"later version").unwrap();
        fs::write(fixture.state_home().join("fault-release"), "").unwrap();
        if !changed_source {
            let waiting = wait_queue(client, id, "waiting").await;
            let approval = question(client, &waiting).await;
            assert_eq!(approval["details"]["size"], "13");
            execute(client, "overwrite.answer", json!({"request_id":req(),"challenge_id":approval["challenge_id"],"decision":"refuse"})).await;
        }
        let failed = wait_queue(client, id, "failed").await;
        assert_eq!(
            failed["error_code"],
            if changed_source {
                "SOURCE_CHANGED"
            } else {
                "OVERWRITE_REFUSED"
            }
        );
        assert_eq!(failed["source_deleted"], false);
        assert_eq!(fs::read(&file).unwrap(), b"later version");
    }
}

#[tokio::test]
async fn queue_trust_refusal_and_waiting_cancel_drop_the_challenge() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    for action in ["refuse", "cancel", "refuse"] {
        let target = fixture.dir.path().join("protected");
        let ticket = execute(
            client,
            "queue.add",
            json!({"request_id":req(),"kind":"move","entries":[{
                "source":location(&site,json!({"b64":"L3ZpZGVvL/8="})),
                "destination":local_operand(&target)
            }]}),
        )
        .await;
        let id = &ticket["item_ids"][0];
        let waiting = wait_queue(client, id, "waiting").await;
        let trust = question(client, &waiting).await;
        if action == "refuse" {
            execute(
                client,
                "trust.answer",
                json!({"request_id":req(),"challenge_id":trust["challenge_id"],"decision":"refuse"}),
            )
            .await;
            let row = wait_queue(client, id, "failed").await;
            assert_eq!(row["error_code"], "TRUST_REFUSED");
        } else {
            execute(
                client,
                "queue.cancel",
                json!({"request_id":req(),"item_id":id,"if_attempt":waiting["attempt"]}),
            )
            .await;
            wait_queue(client, id, "cancelled").await;
        }
        assert!(!target.exists());
        let handles = control(client, "handles", Value::Null).await;
        assert_eq!(handles["questions"], json!([]));
        assert_eq!(handles["sessions"], json!([]));
    }
}

#[tokio::test]
async fn queue_folder_pause_releases_accepted_child() {
    check_accepted_control(true, "queue.pause", "paused").await;
}

#[tokio::test]
async fn queue_folder_cancel_releases_accepted_child() {
    check_accepted_control(true, "queue.cancel", "cancelled").await;
}

#[tokio::test]
async fn queue_direct_control_releases_accepted_item() {
    check_accepted_control(false, "queue.pause", "paused").await;
    check_accepted_control(false, "queue.cancel", "cancelled").await;
}

async fn check_accepted_control(folder: bool, action: &str, expected: &str) {
    let mut fixture = Fixture::new();
    // Hold the tick that would start the next probe after overwrite.answer.
    let runtime = fixture.dir.path().join("queue_runtime.mix");
    let script = fs::read_to_string(&runtime).unwrap();
    let probe = "    $state = probe($state, $row)";
    assert!(script.contains(probe));
    fs::write(runtime, script.replace(probe, "    return $state")).unwrap();
    let fake = seed_video_file(&mut fixture, "/video/target", &[1]);
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let dir = fixture.dir.path().join("folder");
    fs::create_dir(&dir).unwrap();
    let file = dir.join("target");
    fs::write(&file, b"replacement").unwrap();
    let (source, path) = if folder {
        (&dir, "/video")
    } else {
        (&file, "/video/target")
    };
    let ticket = execute(
        client,
        "queue.add",
        json!({"request_id":req(),"kind":"copy","entries":[{
            "source":local_operand(source),"destination":location(&site,json!({"utf8":path}))
        }]}),
    )
    .await;
    let id = &ticket["item_ids"][0];
    let deadline = Instant::now() + Duration::from_secs(12);
    let waiting = loop {
        let page = execute(client, "queue.list", json!({"cursor":null,"limit":10})).await;
        if let Some(row) = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["state"] == "waiting")
        {
            break row.clone();
        }
        assert!(Instant::now() < deadline, "{page}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    if folder {
        assert_eq!(waiting["parent_id"], *id);
    }
    let approval = question(client, &waiting).await;
    execute(client, "overwrite.answer", accept(&approval)).await;
    let item = &waiting["item_id"];
    assert_eq!(queue_row(client, item).await["state"], "running");
    assert_eq!(
        control(client, "queue_handles", Value::Null).await,
        json!({"connections":1,"workers":0})
    );
    wait_handles(client, 2).await;
    execute(
        client,
        action,
        json!({"request_id":req(),"item_id":id,"if_attempt":1}),
    )
    .await;
    assert_eq!(queue_row(client, item).await["state"], expected);
    assert_eq!(
        control(client, "queue_handles", Value::Null).await,
        json!({"connections":0,"workers":0})
    );
    wait_handles(client, 1).await;
    assert_eq!(
        wait_op(client, &waiting, false).await["error_code"],
        "CANCELLED"
    );
    assert_eq!(server_file(&fake).1, [1]);
}

#[tokio::test]
async fn queue_overwrite_refusals_free_both_site_slots() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    for name in ["first", "second", "third"] {
        let target = fixture.dir.path().join(name);
        if name != "third" {
            fs::write(&target, b"keep").unwrap();
        }
        let ticket = execute(
            client,
            "queue.add",
            json!({"request_id":req(),"kind":"copy","entries":[{
                "source":location(&site,json!({"b64":"L3ZpZGVvL/8="})),
                "destination":local_operand(&target)
            }]}),
        )
        .await;
        let id = &ticket["item_ids"][0];
        if name == "third" {
            wait_queue(client, id, "done").await;
            assert_eq!(fs::read(&target).unwrap(), b"fixture file payload");
            continue;
        }
        let waiting = wait_queue(client, id, "waiting").await;
        let approval = question(client, &waiting).await;
        execute(
            client,
            "overwrite.answer",
            json!({"request_id":req(),"challenge_id":approval["challenge_id"],"decision":"refuse"}),
        )
        .await;
        let row = wait_queue(client, id, "failed").await;
        assert_eq!(row["error_code"], "OVERWRITE_REFUSED");
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }
    wait_handles(client, 1).await; // Only the browse session remains.
}

#[tokio::test]
async fn queue_stop_and_reload_drain_transfer_and_publication() {
    for mode in ["cancel", "pause", "stop", "uncooperative", "reload"] {
        let mut fixture = Fixture::new();
        fixture.fault = Some("first_byte,rename_sent");
        fixture.persistent = true;
        let desktop = fixture.client("dopus").await;
        let client = desktop.client();
        fixture.start(client, false, false).await;
        let site = add_site(client, "r1", "password").await;
        login(client, &site).await;
        let path = fixture.dir.path().join("download-at-stop");
        let local_source = fixture.dir.path().join("upload-at-stop");
        fs::write(&local_source, b"move must keep this source").unwrap();
        let ticket = execute(client, "queue.add", json!({"request_id":req(),"kind":"move","entries":[
            {"source": location(&site,json!({"b64":"L3ZpZGVvL/8="})), "destination":local_operand(&path)},
            {"source":local_operand(&local_source), "destination":location(&site,json!({"utf8":"/video/at-stop"}))}
        ]})).await;
        let ids = ticket["item_ids"].as_array().unwrap();
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let hits =
                fs::read_to_string(fixture.state_home().join("fault-hits")).unwrap_or_default();
            if hits.contains("first_byte") && hits.contains("rename_sent") {
                break;
            }
            assert!(Instant::now() < deadline, "{mode}: {hits}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if matches!(mode, "cancel" | "pause") {
            let active = queue_row(client, &ids[0]).await;
            execute(
                client,
                &format!("queue.{mode}"),
                json!({"request_id":req(),"item_id":ids[0],"if_attempt":active["attempt"]}),
            )
            .await;
        }
        if mode == "reload" {
            let quiet = async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                fs::write(fixture.state_home().join("fault-release"), "").unwrap();
            };
            let (reply, ()) = tokio::join!(raw(client, "RELOAD", json!({})), quiet);
            assert_eq!(reply.unwrap().0, 0);
            let until = Instant::now() + Duration::from_secs(10);
            while control(client, "run", Value::Null).await == ticket["run"] {
                assert!(Instant::now() < until);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        } else {
            let started = Instant::now();
            let pid = fixture.process.as_ref().unwrap().id() as libc::pid_t;
            // SAFETY: the PID belongs to this fixture's still-owned child.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
            if mode != "uncooperative" {
                tokio::time::sleep(Duration::from_millis(150)).await;
                fs::write(fixture.state_home().join("fault-release"), "").unwrap();
            }
            loop {
                if fixture
                    .process
                    .as_mut()
                    .unwrap()
                    .try_wait()
                    .unwrap()
                    .is_some()
                {
                    break;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(7),
                    "{mode} exceeded the drain deadline"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            fixture.fault = None;
            fixture.reopen(client, false).await;
        }
        let published = wait_queue(client, &ids[1], "done").await;
        assert_eq!(published["source_deleted"], false, "{mode}");
        assert_eq!(
            fs::read(&local_source).unwrap(),
            b"move must keep this source"
        );
        let wanted = match mode {
            "uncooperative" | "pause" => "paused",
            "cancel" => "cancelled",
            _ => "done",
        };
        let download = wait_queue(client, &ids[0], wanted).await;
        assert_eq!(download["source_deleted"], false, "{mode}");
        if mode == "uncooperative" {
            assert_eq!(download["error_code"], "RESTART_UNCLEAN");
        } else if matches!(mode, "cancel" | "pause") {
            assert_eq!(download["attempt"], 1);
            assert!(!path.exists());
            if mode == "pause" {
                assert!(download["error_code"].is_null());
            } else {
                assert_eq!(download["error_code"], "CANCELLED");
            }
        }
    }
}

fn crash_points(root: &Path) {
    let script = root.join("queue_runtime.mix");
    let mut text = fs::read_to_string(&script).unwrap();
    for (needle, addition) in [
        (
            "  return submit($state, $row, \"copy\",",
            "  remote_queue_fault(\"reservation\")\n",
        ),
        (
            "  remote_queue_checkpoint($worker, $data.token)",
            "  if $data.offset != \"0\" then remote_queue_fault(\"checkpoint\") end\n",
        ),
        (
            "  return names($state, $row, \"publish_look\")",
            "  remote_queue_fault(\"intent\")\n",
        ),
        (
            "  $state = terminal_op($q.release($state, $row), $row, nil)",
            "  remote_queue_fault(\"done\")\n",
        ),
    ] {
        assert!(text.contains(needle), "missing crash seam {needle}");
        text = text.replacen(needle, &format!("{addition}{needle}"), 1);
    }
    fs::write(script, text).unwrap();
}

async fn start_replacement(fault: &'static str) -> (Fixture, VerifiedConnection, Value, Value) {
    let mut fixture = Fixture::new();
    fixture.plain = true;
    fixture.fault = Some(fault);
    let fake = seed_video_file(&mut fixture, "/video/target", &[1]);
    if fault == "replacement_refused" {
        fs::write(fake.join("refuse-after-delete"), "").unwrap();
    }
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = add_site(client, "r1", "password").await;
    login(client, &site).await;
    let source = fixture.dir.path().join("source");
    fs::write(&source, b"replacement").unwrap();
    let ticket = execute(
        client,
        "queue.add",
        json!({"request_id":req(),"kind":"move","entries":[{
            "source":local_operand(&source),
            "destination":location(&site,json!({"utf8":"/video/target"}))
        }]}),
    )
    .await;
    let id = ticket["item_ids"][0].clone();
    let waiting = wait_queue(client, &id, "waiting").await;
    let approval = question(client, &waiting).await;
    execute(client, "overwrite.answer", accept(&approval)).await;
    wait_for_transfer_fault(&fixture.state_home(), fault).await;
    (fixture, desktop, site, id)
}

fn server_file(fake: &Path) -> (Value, Vec<u8>) {
    let files: Vec<(Value, Option<Vec<u8>>)> =
        serde_json::from_slice(&fs::read(fake.join("files.json")).unwrap()).unwrap();
    let mut files = files.into_iter().filter_map(|(p, b)| b.map(|b| (p, b)));
    let only = files.next().unwrap();
    assert!(files.next().is_none());
    only
}

async fn resolve_replacement(client: &NodedClient, id: &Value, decision: &str) -> Value {
    let ticket = execute(
        client,
        "queue.resolve",
        json!({"request_id":req(),"item_id":id,"if_attempt":1,"decision":decision}),
    )
    .await;
    wait_op(client, &ticket, false).await
}

#[tokio::test]
async fn queue_replacement_offline_cancel_then_recheck() {
    offline_replacement("recheck").await;
}

#[tokio::test]
async fn queue_replacement_offline_cancel_then_keep() {
    offline_replacement("keep").await;
}

async fn defer_replacement(fixture: &Fixture, client: &NodedClient, id: &Value) -> Value {
    let fake = fixture.dir.path().join("fake");
    let params = || json!({"request_id":req(),"item_id":id,"if_attempt":1});
    let busy = call(client, "queue.cancel", params()).await;
    assert_eq!(busy.1["error_code"], "BUSY");
    fs::write(fake.join("offline"), "").unwrap();
    fs::write(fixture.state_home().join("fault-release"), "").unwrap();
    let deadline = Instant::now() + WAIT;
    let before = loop {
        let row = queue_row(client, id).await;
        if row["error_code"] == "UNAVAILABLE" {
            break row;
        }
        assert!(Instant::now() < deadline, "{row}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(before["state"], "publishing");
    before
}

#[tokio::test]
async fn queue_deferred_replacement_reconnects_on_its_own() {
    let (fixture, desktop, _, id) = start_replacement("replacement_deleted").await;
    let client = desktop.client();
    defer_replacement(&fixture, client, &id).await;
    let fake = fixture.dir.path().join("fake");
    fs::remove_file(fake.join("offline")).unwrap();
    let row = wait_queue(client, &id, "done").await;
    assert_eq!(row["attempt"], 1);
    assert_eq!(row["source_deleted"], false);
    assert_eq!(server_file(&fake).1, b"replacement");
}

#[tokio::test]
async fn queue_deferred_replacement_wakes_on_another_transfer() {
    let (fixture, desktop, site, id) = start_replacement("replacement_deleted").await;
    let client = desktop.client();
    defer_replacement(&fixture, client, &id).await;
    let fake = fixture.dir.path().join("fake");
    let calls = || fs::read_to_string(fake.join("calls")).unwrap();
    let initial = calls().matches("offline").count();
    // Each backoff ends on the next housekeeping tick. Wait for the
    // last actual reconnect before checking that the site stays quiet.
    let deadline = Instant::now() + Duration::from_secs(15);
    while calls().matches("offline").count() < initial + 3 {
        assert!(Instant::now() < deadline, "missing retries: {}", calls());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let exhausted = calls();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(calls(), exhausted);
    fs::remove_file(fake.join("offline")).unwrap();
    let source = fixture.dir.path().join("other");
    fs::write(&source, b"other").unwrap();
    let ticket = execute(client, "queue.add", json!({"request_id":req(),"kind":"copy","entries":[{
        "source":local_operand(&source),"destination":location(&site,json!({"utf8":"/video/other"}))
    }]})).await;
    wait_queue(client, &ticket["item_ids"][0], "done").await;
    let row = wait_queue(client, &id, "done").await;
    assert_eq!(row["attempt"], 1);
    assert_eq!(row["source_deleted"], false);
    assert_eq!(exhausted.matches("offline").count(), initial + 3);
}

async fn offline_replacement(decision: &str) {
    let (fixture, desktop, site, id) = start_replacement("replacement_deleted").await;
    let client = desktop.client();
    let fake = fixture.dir.path().join("fake");
    let (part, bytes) = server_file(&fake);
    assert!(part["utf8"].as_str().unwrap().ends_with(".part"));
    assert_eq!(bytes, b"replacement");
    let params = || json!({"request_id":req(),"item_id":id,"if_attempt":1});
    let before = defer_replacement(&fixture, client, &id).await;
    let calls = fs::read(fake.join("calls")).unwrap();
    let cancel = execute(client, "queue.cancel", params()).await;
    let op = wait_op(client, &cancel, false).await;
    assert_eq!(op["state"], "done");
    assert_eq!(op["result"]["state"], "needs_review");
    assert_eq!(op["result"]["error_code"], "PUBLICATION_UNCERTAIN");
    let hint = op["result"]["hint"].as_str().unwrap();
    assert!(hint.contains("keep") && hint.contains("recheck"));
    let row = queue_row(client, &id).await;
    assert_eq!(row["state"], "needs_review");
    assert_eq!(row["error_code"], "PUBLICATION_UNCERTAIN");
    assert_eq!(row["partial"], true);
    assert_eq!(row["leftovers"], before["leftovers"]);
    assert_eq!(row["review"]["temporary"]["path"], part);
    assert_eq!(row["review"]["final"]["path"]["utf8"], "/video/target");
    for key in ["temporary", "final"] {
        assert_eq!(row["review"][key].get("present"), Some(&Value::Null));
    }
    let busy = call(client, "queue.delete-partial", params()).await;
    assert_eq!(busy.1["error_code"], "BUSY");
    assert_eq!(calls, fs::read(fake.join("calls")).unwrap());
    if decision == "recheck" {
        fs::remove_file(fake.join("offline")).unwrap();
    }
    let op = resolve_replacement(client, &id, decision).await;
    assert_eq!(op["state"], "done", "{op}");
    if decision == "recheck" {
        let row = wait_queue(client, &id, "done").await;
        assert_eq!(row["source_deleted"], false);
        assert_eq!(server_file(&fake), (json!({"utf8":"/video/target"}), bytes));
    } else {
        assert_eq!(queue_row(client, &id).await["state"], "removed");
        let removed = execute(
            client,
            "sites.remove",
            json!({"request_id":req(),"site_id":site["site_id"],"if_rev":1}),
        )
        .await;
        assert_eq!(removed["removed"], true);
        let stale = call(client, "queue.delete-partial", params()).await;
        assert_eq!(stale.1["error_code"], "STALE");
        assert_eq!(queue_row(client, &id).await["partial"], true);
        assert_eq!(server_file(&fake), (part, bytes));
        assert_eq!(calls, fs::read(fake.join("calls")).unwrap());
    }
    assert!(fixture.dir.path().join("source").is_file());
}

#[tokio::test]
async fn queue_kept_remote_part_is_stale_after_endpoint_edit() {
    let (fixture, desktop, site, id) = start_replacement("replacement_deleted").await;
    let client = desktop.client();
    let fake = fixture.dir.path().join("fake");
    let part = server_file(&fake);
    defer_replacement(&fixture, client, &id).await;
    let calls = fs::read(fake.join("calls")).unwrap();
    let params = || json!({"request_id":req(),"item_id":id,"if_attempt":1});
    execute(client, "queue.cancel", params()).await;
    let edit = || {
        json!({"request_id":req(),"site_id":site["site_id"],"if_rev":1,
        "changes":{"host":"other.example.org"}})
    };
    assert_eq!(
        call(client, "sites.edit", edit()).await.1["error_code"],
        "BUSY"
    );
    let kept = resolve_replacement(client, &id, "keep").await;
    assert_eq!(kept["state"], "done");
    assert_eq!(execute(client, "sites.edit", edit()).await["rev"], 2);
    let stale = call(client, "queue.delete-partial", params()).await;
    assert_eq!(stale.1["error_code"], "STALE");
    assert_eq!(server_file(&fake), part);
    assert_eq!(fs::read(fake.join("calls")).unwrap(), calls);
}

#[tokio::test]
async fn queue_replacement_interruption_allows_a_fresh_recheck() {
    for state in ["cancelling", "pausing"] {
        let (mut fixture, desktop, _, id) = start_replacement("replacement_deleted").await;
        let client = desktop.client();
        let fake = fixture.dir.path().join("fake");
        let part = server_file(&fake);
        // Model a persisted control at restart while the worker reply is held.
        control(client, "record_interrupt", json!({"id":id,"state":state})).await;
        fixture.fault = None;
        fixture.reopen(client, false).await;
        let row = wait_queue(client, &id, "needs_review").await;
        assert_eq!(row["review"]["temporary"]["present"], true);
        assert_eq!(row["review"]["final"]["present"], false);
        assert_eq!(server_file(&fake), part);
        let op = resolve_replacement(client, &id, "recheck").await;
        assert_eq!(op["state"], "done", "{op}");
        assert_eq!(queue_row(client, &id).await["state"], "done");
        assert_eq!(server_file(&fake).0["utf8"], "/video/target");
    }
}

#[tokio::test]
async fn queue_replacement_short_temporary_survives_recheck() {
    let (mut fixture, desktop, _, id) = start_replacement("replacement_deleted").await;
    let client = desktop.client();
    fixture.stop();
    let fake = fixture.dir.path().join("fake");
    let (part, _) = server_file(&fake);
    let path = fake.join("files.json");
    let mut files: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for file in files.as_array_mut().unwrap() {
        if file[0] == part {
            file[1] = json!([42]);
        }
    }
    fs::write(path, files.to_string()).unwrap();
    fixture.fault = None;
    fixture.reopen(client, false).await;
    let row = wait_queue(client, &id, "needs_review").await;
    assert_eq!(row["review"]["temporary"]["size"], "1");
    let op = resolve_replacement(client, &id, "recheck").await;
    assert_eq!(op["error_code"], "PUBLICATION_UNCERTAIN");
    let row = queue_row(client, &id).await;
    assert_eq!(row["state"], "needs_review");
    assert_eq!(row["attempt"], 1);
    assert_eq!(row["leftovers"], json!([]));
    assert_eq!(server_file(&fake), (part, vec![42]));
    let calls = fs::read_to_string(fake.join("calls")).unwrap();
    assert_eq!(calls.matches("delete ").count(), 1, "{calls}");
    assert_eq!(calls.matches("upload ").count(), 1, "{calls}");
}

#[tokio::test]
async fn queue_replacement_second_refusal_before_stop() {
    second_refusal(true).await;
}

#[tokio::test]
async fn queue_replacement_second_refusal_before_disconnect() {
    second_refusal(false).await;
}

async fn second_refusal(stop: bool) {
    let (mut fixture, desktop, _, id) = start_replacement("replacement_refused").await;
    let client = desktop.client();
    let fake = fixture.dir.path().join("fake");
    let part = server_file(&fake);
    if stop {
        let pid = fixture.process.as_ref().unwrap().id() as libc::pid_t;
        // SAFETY: the PID belongs to this fixture's still-owned child.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    fs::write(fixture.state_home().join("fault-release"), "").unwrap();
    if stop {
        let child = fixture.process.as_mut().unwrap();
        let deadline = Instant::now() + Duration::from_secs(7);
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        fs::remove_file(fake.join("offline")).unwrap();
        fs::remove_file(fake.join("refuse-after-delete")).unwrap();
        fixture.fault = None;
        fixture.reopen(client, false).await;
    }
    let row = wait_queue(client, &id, "needs_review").await;
    assert_eq!(row["review"]["temporary"]["path"], part.0);
    assert_eq!(server_file(&fake), part);
    let calls = fs::read_to_string(fake.join("calls")).unwrap();
    assert_eq!(calls.matches("rename ").count(), 2, "{calls}");
    assert!(!calls.contains("offline"), "{calls}");
}

#[tokio::test]
async fn queue_publication_crash_matrix() {
    for point in [
        "reservation",
        "first_byte",
        "checkpoint",
        "sync",
        "intent",
        "local_rename",
        "rename_sent",
        "reply_lost",
        "replacement_deleted",
        "done",
        "source_delete_sent",
    ] {
        let mut fixture = Fixture::new();
        fixture.persistent = true;
        fixture.fault = Some(if point == "local_rename" {
            "rename_sent"
        } else {
            point
        });
        fixture.plain = matches!(point, "replacement_deleted");
        fixture.lose_rename = point == "reply_lost";
        crash_points(fixture.dir.path());
        let desktop = fixture.client("dopus").await;
        let client = desktop.client();
        fixture.start(client, false, false).await;
        let site = add_site(client, "r1", "password").await;
        login(client, &site).await;
        let file = fixture.dir.path().join("crash-file");
        let remote_source = location(&site, json!({"b64":"L3ZpZGVvL/8="}));
        let new_target = location(&site, json!({"utf8":"/video/crash-target"}));
        let upload = matches!(point, "rename_sent" | "reply_lost" | "replacement_deleted");
        let (source, destination) = if upload {
            fs::write(&file, b"replacement").unwrap();
            (
                local_operand(&file),
                if point == "replacement_deleted" {
                    remote_source.clone()
                } else {
                    new_target
                },
            )
        } else {
            (remote_source.clone(), local_operand(&file))
        };
        let kind = if point == "done" { "copy" } else { "move" };
        let ticket = execute(client, "queue.add", json!({
            "request_id":req(),"kind":kind,"entries":[{"source":source,"destination":destination}]
        })).await;
        let id = &ticket["item_ids"][0];
        if point == "replacement_deleted" {
            let waiting = wait_queue(client, id, "waiting").await;
            let challenge = question(client, &waiting).await;
            execute(client, "overwrite.answer", accept(&challenge)).await;
        }
        let marker = fixture.state_home().join("fault");
        let deadline = Instant::now() + Duration::from_secs(12);
        while !marker.is_file() {
            assert!(
                Instant::now() < deadline,
                "crash point not reached: {point}, {}",
                queue_row(client, id).await
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        fixture.fault = None;
        fixture.lose_rename = false;
        fixture.reopen(client, false).await;
        let early = matches!(point, "reservation" | "first_byte" | "checkpoint" | "sync");
        let row = wait_queue(client, id, if early { "paused" } else { "done" }).await;
        assert_eq!(
            row["source_deleted"],
            point == "source_delete_sent",
            "{point}: {row}"
        );
        if early {
            assert_eq!(row["error_code"], "RESTART_UNCLEAN");
            assert!(!file.exists(), "{point}");
        } else {
            let expected = if upload {
                b"replacement".as_slice()
            } else {
                b"fixture file payload".as_slice()
            };
            assert_eq!(fs::read(&file).unwrap(), expected, "{point}");
        }
        let calls = fs::read_to_string(fixture.dir.path().join("fake/calls")).unwrap_or_default();
        let source_deletes = calls
            .lines()
            .filter(|line| line.starts_with("delete ") && line.contains("L3ZpZGVvL/8="))
            .count();
        assert_eq!(
            source_deletes,
            usize::from(matches!(
                point,
                "source_delete_sent" | "replacement_deleted"
            )),
            "{point}: {calls}"
        );
    }
}

#[tokio::test]
async fn queue_padded_list_leaves_existing_target_untouched() {
    let Some(program) = std::env::var_os("REMOTED_PROOF_FTPS_FIXTURE") else {
        println!("Queue padded LIST proof skipped: REMOTED_PROOF_FTPS_FIXTURE is unset");
        return;
    };
    let mut fixture = Fixture::new();
    fixture.real_ftps = true;
    let server = fixture.dir.path().join("server");
    let target = server.join("data/target");
    let ready = server.join("ready");
    fs::create_dir_all(server.join("certs")).unwrap();
    fs::create_dir(server.join("data")).unwrap();
    fs::write(&target, b"existing target").unwrap();
    fs::write(server.join("fixture-password"), proftpd::PASSWORD).unwrap();
    let identity = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    fs::write(server.join("certs/valid.der"), identity.cert.der()).unwrap();
    fs::write(
        server.join("certs/valid.key"),
        identity.key_pair.serialize_der(),
    )
    .unwrap();
    let _server = sftp_openssh::FixtureChild(
        Command::new(program)
            .arg(&server)
            .arg(&ready)
            .args(["--no-mlsd", "--pad-list"])
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + WAIT;
    let port: u16 = loop {
        if let Ok(text) = fs::read_to_string(&ready)
            && let Ok(port) = text.trim().parse()
        {
            break port;
        }
        assert!(Instant::now() < deadline, "FTPS fixture did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = execute(
        client,
        "sites.add",
        json!({
            "request_id":req(),"label":"Padded LIST","scheme":"ftps","host":"127.0.0.1","port":port,
            "user":"fixture","start":{"utf8":"/"},"auth":{"kind":"password","profile_ref":null}
        }),
    )
    .await;
    login(client, &site).await;
    let source = fixture.dir.path().join("source");
    fs::write(&source, b"move source").unwrap();
    let destination = json!({"scheme":"ftps","site_id":site["site_id"],"path":{"utf8":"/target"}});
    let admitted = execute(client, "queue.add", json!({
        "request_id":req(),"kind":"move","entries":[{"source":local_operand(&source),"destination":destination}]
    })).await;
    let row = wait_queue(client, &admitted["item_ids"][0], "failed").await;
    assert_eq!(row["error_code"], "PROTOCOL");
    assert_eq!(fs::read(source).unwrap(), b"move source");
    assert_eq!(fs::read(target).unwrap(), b"existing target");
    let events = fs::read_to_string(server.join("events")).unwrap();
    assert!(events.lines().any(|line| line == "LIST"));
    assert!(
        !events
            .lines()
            .any(|line| matches!(line, "STOR" | "RNFR" | "RNTO" | "DELE"))
    );
}

#[tokio::test]
async fn queue_real_proftpd_publication_and_recovery() {
    let Some(program) = std::env::var_os("REMOTE_FTPS_PROFTPD") else {
        println!("Queue ProFTPD proof skipped: REMOTE_FTPS_PROFTPD is unset");
        return;
    };
    let program = Path::new(&program);
    assert!(program.is_absolute() && program.is_file());
    for point in [
        None,
        Some("reservation"),
        Some("intent"),
        Some("rename_sent"),
        Some("reply_lost"),
        Some("replacement_deleted"),
        Some("done"),
        Some("source_delete_sent"),
    ] {
        let mut fixture = Fixture::new();
        fixture.real_ftps = true;
        fixture.fault = point;
        crash_points(fixture.dir.path());
        let server = fixture.dir.path().join("server");
        let data = server.join("data");
        fs::create_dir_all(&data).unwrap();
        let target = data.join("target");
        let replacing = point == Some("replacement_deleted") || point.is_none();
        if replacing {
            fs::write(&target, b"original").unwrap();
        }
        let (_daemon, port) = proftpd::start_fixture(program, &server, &data);
        let desktop = fixture.client("dopus").await;
        let client = desktop.client();
        fixture.start(client, false, false).await;
        let site = execute(client, "sites.add", json!({
            "request_id":req(),"label":"Private FTPS","scheme":"ftps","host":"127.0.0.1","port":port,
            "user":"fixture","start":{"utf8":data.to_str().unwrap()},"auth":{"kind":"password","profile_ref":null}
        })).await;
        login(client, &site).await;
        let source = fixture.dir.path().join("source");
        fs::write(&source, b"real FTPS queue file").unwrap();
        let destination = json!({"scheme":"ftps","site_id":site["site_id"],"path":{"utf8":target.to_str().unwrap()}});
        let kind = if point == Some("done") {
            "copy"
        } else {
            "move"
        };
        let admitted = execute(client, "queue.add", json!({
            "request_id": req(), "kind":kind, "entries":[{"source":local_operand(&source),"destination":destination}]
        })).await;
        let id = &admitted["item_ids"][0];
        if replacing {
            let waiting = wait_queue(client, id, "waiting").await;
            let approval = question(client, &waiting).await;
            assert_eq!(approval["details"]["size"], "8");
            execute(client, "overwrite.answer", accept(&approval)).await;
        }
        if let Some(point) = point {
            let marker = fixture.state_home().join("fault");
            let deadline = Instant::now() + Duration::from_secs(12);
            while !marker.is_file() {
                assert!(
                    Instant::now() < deadline,
                    "ProFTPD did not reach {point}: {}",
                    queue_row(client, id).await
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            fixture.stop();
            if point == "source_delete_sent" {
                assert!(!source.exists());
                fs::write(&source, b"new source").unwrap();
            }
            fixture.fault = None;
            fixture.reopen(client, false).await;
        }
        if point == Some("reservation") {
            let paused = wait_queue(client, id, "paused").await;
            assert_eq!(paused["error_code"], "RESTART_UNCLEAN");
            assert!(!target.exists());
            continue;
        }
        let row = wait_queue(client, id, "done").await;
        assert_eq!(
            fs::read(&target).unwrap(),
            b"real FTPS queue file",
            "{point:?}"
        );
        assert_eq!(fs::read_dir(&data).unwrap().count(), 1, "{point:?}");
        if point.is_none() {
            assert_eq!(row["source_deleted"], true);
            assert!(!source.exists());
        } else {
            assert_eq!(row["source_deleted"], false, "{point:?}");
            assert!(source.is_file(), "{point:?}");
        }
    }
}

#[tokio::test]
async fn queue_real_proftpd_settles_changed_names_and_unreachable_peer() {
    let Some(program) = std::env::var_os("REMOTE_FTPS_PROFTPD") else {
        println!("Queue ProFTPD settling proof skipped: REMOTE_FTPS_PROFTPD is unset");
        return;
    };
    let program = Path::new(&program);
    for evidence in [
        "wrong_extent",
        "alien_target",
        "alien_final",
        "missing_both",
        "unreachable",
    ] {
        let mut fixture = Fixture::new();
        fixture.real_ftps = true;
        fixture.fault = Some("intent");
        crash_points(fixture.dir.path());
        let server = fixture.dir.path().join("server");
        let data = server.join("data");
        fs::create_dir_all(&data).unwrap();
        let target = data.join("target");
        let (daemon, port) = proftpd::start_fixture(program, &server, &data);
        let mut daemon = Some(daemon);
        let desktop = fixture.client("dopus").await;
        let client = desktop.client();
        fixture.start(client, false, false).await;
        let site = execute(
            client,
            "sites.add",
            json!({"request_id":req(),"label":"Private FTPS","scheme":"ftps","host":"127.0.0.1",
                "port":port,"user":"fixture","start":{"utf8":data.to_str().unwrap()},
                "auth":{"kind":"password","profile_ref":null}}),
        )
        .await;
        login(client, &site).await;
        let source = fixture.dir.path().join("source");
        fs::write(&source, b"publication data").unwrap();
        let ticket = execute(
            client,
            "queue.add",
            json!({"request_id":req(),"kind":"move","entries":[{
                "source":local_operand(&source),
                "destination":{"scheme":"ftps","site_id":site["site_id"],"path":{"utf8":target.to_str().unwrap()}}
            }]}),
        )
        .await;
        let id = &ticket["item_ids"][0];
        let deadline = Instant::now() + Duration::from_secs(12);
        while !fixture.state_home().join("fault").is_file() {
            assert!(Instant::now() < deadline, "{evidence}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        fixture.stop();
        let part = fs::read_dir(&data).unwrap().next().unwrap().unwrap().path();
        assert!(part.extension().is_some_and(|ext| ext == "part"));
        match evidence {
            "wrong_extent" => fs::write(&part, b"x").unwrap(),
            "alien_target" => fs::write(&target, b"keep this different file").unwrap(),
            "alien_final" => {
                fs::remove_file(&part).unwrap();
                fs::write(&target, b"keep this different file").unwrap();
            }
            "missing_both" => fs::remove_file(&part).unwrap(),
            "unreachable" => drop(daemon.take()),
            _ => unreachable!(),
        }
        fixture.fault = None;
        fixture.reopen(client, false).await;
        match evidence {
            "wrong_extent" => {
                let row = wait_queue(client, id, "done").await;
                assert_eq!(row["attempt"], 2);
                assert_eq!(fs::read(&target).unwrap(), b"publication data");
            }
            "alien_target" | "alien_final" => {
                let row = wait_queue(client, id, "needs_review").await;
                assert_eq!(row["review"]["final"]["present"], true);
                assert_eq!(fs::read(&target).unwrap(), b"keep this different file");
                if evidence == "alien_target" {
                    assert!(part.is_file());
                    fs::remove_file(&target).unwrap();
                    let recheck = execute(
                        client,
                        "queue.resolve",
                        json!({"request_id":req(),"item_id":id,"if_attempt":row["attempt"],
                            "decision":"recheck"}),
                    )
                    .await;
                    assert_eq!(wait_op(client, &recheck, false).await["state"], "done");
                    wait_queue(client, id, "done").await;
                    assert_eq!(fs::read(&target).unwrap(), b"publication data");
                }
            }
            "missing_both" => {
                let row = wait_queue(client, id, "failed").await;
                assert_eq!(row["error_code"], "INTEGRITY");
            }
            "unreachable" => {
                let deadline = Instant::now() + Duration::from_secs(15);
                let row = loop {
                    let row = queue_row(client, id).await;
                    if row["error_code"] == "UNAVAILABLE" {
                        break row;
                    }
                    assert!(Instant::now() < deadline, "{row}");
                    tokio::time::sleep(Duration::from_millis(20)).await;
                };
                let cancel = execute(
                    client,
                    "queue.cancel",
                    json!({"request_id":req(),"item_id":id,"if_attempt":row["attempt"]}),
                )
                .await;
                assert_eq!(wait_op(client, &cancel, false).await["state"], "done");
                let row = queue_row(client, id).await;
                assert_eq!(row["state"], "cancelled");
                assert_eq!(row["leftovers"].as_array().unwrap().len(), 1);
                assert!(part.is_file());
            }
            _ => unreachable!(),
        }
        if evidence == "wrong_extent" {
            // The interrupted attempt was discarded. The fresh attempt sent
            // every byte and may complete the move.
            assert!(!source.exists());
        } else {
            assert!(source.is_file(), "{evidence}");
        }
    }
}

#[tokio::test]
async fn queue_private_openssh_resume_replace_and_move() {
    let Some(root) = std::env::var_os("REMOTED_PROOF_REAL_SFTP_ROOT") else {
        if std::env::var_os("REMOTED_PROOF_OPENSSH").is_some() {
            sftp_openssh::queue_namespace(
                "remote_service::bus_test::queue_private_openssh_resume_replace_and_move",
            );
        } else {
            println!("Queue OpenSSH proof skipped: REMOTED_PROOF_OPENSSH is unset");
        }
        return;
    };
    let root = Path::new(&root);
    let (_daemon, port, config) = sftp_openssh::queue_server(root);
    let content: Vec<u8> = (0..297_613).map(|index| (index % 251) as u8).collect();
    let remote_file = root.join("remote-file");
    fs::write(&remote_file, &content).unwrap();
    let mut fixture = Fixture::new();
    fixture.real_sftp = Some(config);
    fixture.fault = Some("checkpoint");
    crash_points(fixture.dir.path());
    let desktop = fixture.client("dopus").await;
    let client = desktop.client();
    fixture.start(client, false, false).await;
    let site = execute(client, "sites.add", json!({
        "request_id":req(),"label":"Private SSH","scheme":"sftp","host":"queue.example","port":port,
        "user":sftp_openssh::ACCOUNT,"start":{"utf8":root.to_str().unwrap()},"auth":{"kind":"key_file","profile_ref":null}
    })).await;
    let peer = json!({"scheme":"sftp","site_id":site["site_id"],"path":{"utf8":remote_file.to_str().unwrap()}});
    let file = fixture.dir.path().join("resumed");
    let ticket = execute(client, "queue.add", json!({
        "request_id": req(),"kind":"copy","entries":[{"source":peer,"destination":local_operand(&file)}]
    })).await;
    let id = &ticket["item_ids"][0];
    let deadline = Instant::now() + Duration::from_secs(12);
    while !fixture.state_home().join("fault").is_file() {
        assert!(
            Instant::now() < deadline,
            "OpenSSH did not reach a durable checkpoint: {}",
            queue_row(client, id).await
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    fixture.fault = None;
    fixture.reopen(client, false).await;
    let row = wait_queue(client, id, "paused").await;
    assert_eq!(row["bytes"], "131072");
    let temporary = fs::read_dir(fixture.dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .find(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
        .unwrap();
    use std::os::unix::fs::MetadataExt;
    let inode = temporary.metadata().unwrap().ino();
    execute(
        client,
        "queue.resume",
        json!({"request_id":req(),"item_id":id,"if_attempt":row["attempt"]}),
    )
    .await;
    wait_queue(client, id, "done").await;
    assert_eq!(fs::read(&file).unwrap(), content);
    assert_eq!(fs::metadata(&file).unwrap().ino(), inode);
    fs::write(&file, b"OpenSSH replacement").unwrap();
    let sent = execute(client, "queue.add", json!({
        "request_id":req(),"kind":"copy","entries":[{"source":local_operand(&file),"destination":peer}]
    })).await;
    let waiting = wait_queue(client, &sent["item_ids"][0], "waiting").await;
    let approval = question(client, &waiting).await;
    execute(client, "overwrite.answer", accept(&approval)).await;
    wait_queue(client, &sent["item_ids"][0], "done").await;
    assert_eq!(fs::read(&remote_file).unwrap(), b"OpenSSH replacement");
    let moved = fixture.dir.path().join("moved");
    let ticket = execute(client, "queue.add", json!({
        "request_id":req(),"kind":"move","entries":[{"source":peer,"destination":local_operand(&moved)}]
    })).await;
    let row = wait_queue(client, &ticket["item_ids"][0], "done").await;
    assert_eq!(row["source_deleted"], true);
    assert_eq!(fs::read(&moved).unwrap(), b"OpenSSH replacement");
    assert!(!remote_file.exists());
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
            .1["items"],
        json!([])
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
    let params = json!({"cursor":null,"limit":1,"item_id":"missing"});
    assert_eq!(
        call(client, "queue.list", params.clone()).await.1["error_code"],
        "NOT_FOUND"
    );
    fs::remove_file(root.join("history")).unwrap();
    fs::rename(root.join("saved-history"), root.join("history")).unwrap();
    for _ in 0..2 {
        assert_eq!(
            call(client, "queue.list", params.clone()).await.1["error_code"],
            "NOT_FOUND"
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
                |row| row["data"]["action"] == "queue.list" && row["data"]["code"] == "NOT_FOUND"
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
            call(
                client,
                "queue.list",
                json!({"cursor":null,"limit":1,"item_id":"missing"})
            )
            .await
            .1["error_code"],
            "NOT_FOUND"
        );
    }
    let (_, history) = raw(client, "remote.history", json!({"limit":1000}))
        .await
        .unwrap();
    let rows = history["rows"].as_array().unwrap();
    for (action, code) in [("trust.answer", "FORBIDDEN"), ("queue.list", "NOT_FOUND")] {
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
