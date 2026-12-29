// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Real `run_serve` hot-reload lifecycle acceptance (SPEC 18 RELOAD /
//! post-commit handover): the built `mix --serve` subprocess booted
//! against a real embedded `noded` broker (term-native-test-broker),
//! controlled ONLY over native ABP (a verified Unix `NodedClient`), and
//! observed through a test-owned trace file the citizen appends to. No
//! source mocks, no seam assertions:
//!
//! - an invalid-parse RELOAD and a parsed-but-raising candidate both leave
//!   the boot generation's children running, launch no successor, and leave
//!   `lifecycle.generation` unchanged;
//! - a committed swap retires the old generation's children BEFORE the
//!   `lifecycle.commit` hook launches its successor (the hook itself
//!   records the observation in the trace), launches exactly one successor,
//!   advances the generation by exactly one, and keeps the candidate's own
//!   legacy child;
//! - a wire-spoofed `lifecycle.commit` is refused (rc:10) with no side
//!   effects and is not advertised in HELP;
//! - the local commit event dispatches with the broker CUT during candidate
//!   preparation and the citizen reconciles (reconnect/re-register) when
//!   the broker returns at the same address — no stranded child;
//! - SIGTERM shuts down the whole child group from inside candidate passive
//!   prep and from inside the dispatching commit hook;
//! - the offloaded retirement grace keeps the reactor responsive while a
//!   TERM-ignoring child is being swept (the candidate's heartbeat task
//!   keeps appending through the whole ~2 s grace), and the grace really
//!   waited rather than retiring an empty registry.
//!
//! Every phase waits on trace-file events or ABP replies — no sleeps-and-
//! hopes. The citizen subprocess runs in its own process group and the
//! test guard SIGKILLs the whole group on panic/drop, so a failed
//! assertion cannot leak infinite sleep-producer children.
//!
//! Build the sibling service engine with `cargo build --locked -p mixd`,
//! then run `cargo test --locked -p mix --test serve_reload_lifecycle`.
//!      (the workspace gate runs it: `cargo test --workspace`)
#![cfg(target_os = "linux")]

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ::bus::native_client::{NodedClient, UnixConnectOutcome, VerifiedConnection};
use serde_json::{Value, json};
use test_broker::Broker;

const SVC: &str = "rel-probe";
const HARD: Duration = Duration::from_secs(15);
const RECONCILE: Duration = Duration::from_secs(90);

/// One whole fixture at a time: the fixed TCP port reservation and the
/// embedded broker must not race sibling tests in this binary.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn lock() -> tokio::sync::MutexGuard<'static, ()> {
    LOCK.lock().await
}

// ── fixture scaffolding ──────────────────────────────────────────────────

/// Test-owned temp dir: node.conf, scripts, trace, citizen stderr.
struct Dir(tempfile::TempDir);

impl Dir {
    fn new(tag: &str) -> Self {
        Self(
            tempfile::Builder::new()
                .prefix(&format!("mix-reload-{tag}-"))
                .tempdir()
                .expect("create temporary test directory"),
        )
    }
    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let p = self.0.path().join(name);
        std::fs::write(&p, contents).unwrap();
        p
    }
    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.path().join(name)).unwrap_or_default()
    }
}

/// The `mix --serve` subprocess, in its own process group. Drop SIGKILLs
/// the whole group unless the test observed a clean exit.
struct Citizen {
    pgid: libc::pid_t,
    child: Child,
    exited: bool,
}

impl Citizen {
    fn spawn(bin: &Path, dir: &Dir, node_conf: &Path, script: &Path) -> Citizen {
        let stderr = File::create(dir.0.path().join("citizen.stderr")).unwrap();
        let mut cmd = Command::new(bin);
        cmd.args([
            "--no-prelude",
            "--serve",
            script.to_str().unwrap(),
            "--name",
            SVC,
        ])
        .env("MIX_NODE_CONFIG", node_conf)
        .env("MIX_ETC", dir.0.path())
        .env("REL_TRACE", dir.0.path().join("trace"))
        .env("REL_STATE", dir.0.path().join("state"))
        .env("MIX_STATS", "off")
        .env_remove("MIX_SESSION_FD")
        .env_remove("MIX_NODED_URL")
        .env_remove("MIX_BUS_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr));
        // Own process group: the test (and the guard) signals the citizen's
        // whole tree, mirroring a supervisor stop.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().unwrap();
        Citizen {
            pgid: child.id() as libc::pid_t,
            child,
            exited: false,
        }
    }

    fn sigterm(&self) {
        unsafe { libc::kill(-self.pgid, libc::SIGTERM) };
    }

    fn wait_exit(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                self.exited = true;
                return status;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("citizen did not exit within {timeout:?}");
    }
}

impl Drop for Citizen {
    fn drop(&mut self) {
        if !self.exited {
            unsafe { libc::kill(-self.pgid, libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }
}

// Exercise production local discovery rather than deriving a TCP endpoint.
fn node_conf_text(broker: &Broker) -> String {
    format!("noded: {{ unix_socket: {:?} }}\n", broker.endpoint)
}

// ── trace (test-owned file, appended by the real citizen) ────────────────

#[derive(Debug)]
struct TraceLine {
    fields: Value,
    t: f64,
}

fn parse_trace(dir: &Dir, event: &str) -> Vec<TraceLine> {
    dir.read("trace")
        .lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, '|');
            if parts.next()? != event {
                return None;
            }
            let fields: Value = serde_json::from_str(parts.next()?).ok()?;
            let t = parts.next()?.trim_start_matches("t=").parse::<f64>().ok()?;
            Some(TraceLine { fields, t })
        })
        .collect()
}

fn trace(dir: &Dir) -> String {
    dir.read("trace")
}

fn wait_trace(dir: &Dir, needle: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if trace(dir).contains(needle) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "trace marker {needle:?} not seen within {timeout:?}; trace:\n{}",
        trace(dir)
    );
}

fn wait_lines(dir: &Dir, event: &str, count: usize, timeout: Duration) -> Vec<TraceLine> {
    let deadline = Instant::now() + timeout;
    loop {
        let v = parse_trace(dir, event);
        if v.len() >= count {
            return v;
        }
        assert!(
            Instant::now() < deadline,
            "expected {count} {event} lines within {timeout:?}; trace:\n{}",
            trace(dir)
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_stderr(dir: &Dir, needle: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if dir.read("citizen.stderr").contains(needle) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "stderr marker {needle:?} not seen within {timeout:?}; stderr:\n{}",
        dir.read("citizen.stderr")
    );
}

fn alive(pid: i64) -> bool {
    pid > 0 && unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

fn wait_dead(pid: i64, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(pid), "pid {pid} still alive after {timeout:?}");
}

// ── native ABP control ───────────────────────────────────────────────────

async fn connect(broker: &Broker) -> VerifiedConnection {
    let UnixConnectOutcome::VerifiedUnix(c) =
        NodedClient::connect_unix("", &broker.url, &broker.options(), None)
            .await
            .expect("native control connect")
    else {
        panic!("control must be a verified Unix connection");
    };
    c
}

async fn call(c: &VerifiedConnection, cmd: &str, args: Value) -> Result<Value, String> {
    c.client()
        .call(SVC, cmd, args)
        .await
        .map_err(|e| format!("{e:#}"))
}

async fn wait_service(c: &VerifiedConnection, dir: &Dir, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let result = call(c, "rel.state", json!({})).await;
        if result.is_ok() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "service {SVC} never answered within {timeout:?}: {result:?}\nstderr:\n{}",
            dir.read("citizen.stderr")
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn state(c: &VerifiedConnection) -> Value {
    call(c, "rel.state", json!({})).await.expect("rel.state")
}

async fn props_generation(c: &VerifiedConnection) -> i64 {
    let props = call(c, "rel-probe.props.get", json!({}))
        .await
        .expect("props.get");
    props["lifecycle"]["generation"]
        .as_i64()
        .expect("numeric lifecycle.generation")
}

const SLEEP_HANDLERS: &str = r#"
$TRACE = env("REL_TRACE")
$RELEASE = env("REL_STATE")
on HELP kind "intent"
  reply(0, json_encode({shadow: "HELP"}))
end
on QUIT
  reply(0, json_encode({shadow: "QUIT"}))
end
on RELOAD
  reply(0, json_encode({shadow: "RELOAD"}))
end
on rel.state kind "query"
  reply(0, json_encode({ordinary: true}))
end
fn wait_asleep()
  append_file($TRACE, "asleep\n")
  while not exists($RELEASE)
    sleep(0.05)
  end
  append_file($TRACE, "awake\n")
end
"#;

fn boot_sleep(dir: &Dir, broker: &Broker, body: &str) -> Citizen {
    let node_conf = dir.write("node.conf.mix", &node_conf_text(broker));
    let script = dir.write("svc.mix", &format!("{SLEEP_HANDLERS}{body}"));
    Citizen::spawn(
        Path::new(env!("CARGO_BIN_EXE_mix")),
        dir,
        &node_conf,
        &script,
    )
}

async fn call_during_sleep(c: &VerifiedConnection, command: &str) -> Value {
    tokio::time::timeout(HARD, call(c, command, json!({})))
        .await
        .expect("reply while sleep is held")
        .unwrap_or_else(|err| panic!("{command}: {err}"))
}

async fn assert_sleep_help(c: &VerifiedConnection) {
    let help = call_during_sleep(c, "HELP").await;
    let commands = help.as_array().unwrap_or_else(|| panic!("HELP: {help}"));
    let descriptor = |name| commands.iter().find(|item| item["name"] == name).unwrap();
    assert_eq!(descriptor("HELP")["read_only"], true);
    assert_eq!(descriptor("rel.state")["read_only"], true);
}

#[tokio::test]
async fn reserved_help_during_sleep_at_startup() {
    let _g = lock().await;
    let dir = Dir::new("sleep-startup");
    let broker = Broker::start();
    let _citizen = boot_sleep(&dir, &broker, "wait_asleep()\n");
    let c = connect(&broker).await;
    wait_trace(&dir, "asleep", HARD);
    assert_sleep_help(&c).await;
}

#[tokio::test]
async fn reserved_help_during_sleep_in_reload_init() {
    let _g = lock().await;
    let dir = Dir::new("sleep-reload");
    let broker = Broker::start();
    let _citizen = boot_sleep(&dir, &broker, "");
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;
    dir.write("svc.mix", &format!("{SLEEP_HANDLERS}wait_asleep()\n"));
    assert_eq!(call_during_sleep(&c, "RELOAD").await["reloading"], true);
    wait_trace(&dir, "asleep", HARD);
    assert_sleep_help(&c).await;
    dir.write("state", "");
    wait_trace(&dir, "awake", HARD);
}

#[tokio::test]
async fn reserved_help_during_sleep_in_async_handler() {
    let _g = lock().await;
    let dir = Dir::new("sleep-handler");
    let broker = Broker::start();
    let _citizen = boot_sleep(
        &dir,
        &broker,
        "on rel.hold async\n  reply(0, json_encode({started: true}))\n  wait_asleep()\nend\n",
    );
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;
    assert_eq!(call_during_sleep(&c, "rel.hold").await["started"], true);
    wait_trace(&dir, "asleep", HARD);
    assert_sleep_help(&c).await;
    dir.write("state", "");
    wait_trace(&dir, "awake", HARD);
}

#[tokio::test]
async fn ordinary_command_during_sleep_at_startup() {
    let _g = lock().await;
    let dir = Dir::new("sleep-ordinary");
    let broker = Broker::start();
    let _citizen = boot_sleep(&dir, &broker, "wait_asleep()\n");
    let c = connect(&broker).await;
    wait_trace(&dir, "asleep", HARD);
    assert_eq!(call_during_sleep(&c, "rel.state").await["ordinary"], true);
}

#[tokio::test]
async fn reload_during_sleep_waits_for_the_pump() {
    let _g = lock().await;
    let dir = Dir::new("sleep-reload-action");
    let broker = Broker::start();
    let _citizen = boot_sleep(&dir, &broker, "wait_asleep()\n");
    let c = connect(&broker).await;
    wait_trace(&dir, "asleep", HARD);
    dir.write(
        "svc.mix",
        &format!(
            "{SLEEP_HANDLERS}on lifecycle.commit\n  append_file($TRACE, \"committed\\n\")\nend\n"
        ),
    );
    assert_eq!(call_during_sleep(&c, "RELOAD").await["reloading"], true);
    assert_eq!(trace(&dir), "asleep\n");
    dir.write("state", "");
    wait_trace(&dir, "committed", HARD);
    assert_eq!(trace(&dir), "asleep\nawake\ncommitted\n");
}

#[tokio::test]
async fn quit_during_sleep_survives_a_failed_reload() {
    let _g = lock().await;
    let dir = Dir::new("sleep-quit-action");
    let broker = Broker::start();
    let mut citizen = boot_sleep(&dir, &broker, "");
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;
    dir.write(
        "svc.mix",
        &format!("{SLEEP_HANDLERS}wait_asleep()\nraise(\"FAIL\", \"failed init\")\n"),
    );
    assert_eq!(call_during_sleep(&c, "RELOAD").await["reloading"], true);
    wait_trace(&dir, "asleep", HARD);
    assert_eq!(call_during_sleep(&c, "QUIT").await, json!({}));
    assert!(citizen.child.try_wait().unwrap().is_none());
    dir.write("state", "");
    wait_stderr(&dir, "reload reverted", HARD);
    assert!(citizen.wait_exit(HARD).success());
    assert_eq!(trace(&dir), "asleep\nawake\n");
}

const TRACE_SLEEP_COMMIT: &str = r#"
on lifecycle.commit
  append_file($TRACE, "committed " .. to_string($event.args.generation) .. "\n")
end
"#;

#[tokio::test]
async fn quit_queued_during_sleep_waits_for_reloaded_generation() {
    let _g = lock().await;
    let dir = Dir::new("sleep-queued-quit");
    let broker = Broker::start();
    let mut citizen = boot_sleep(&dir, &broker, "wait_asleep()\n");
    let c = connect(&broker).await;
    wait_trace(&dir, "asleep", HARD);
    dir.write("svc.mix", &format!("{SLEEP_HANDLERS}{TRACE_SLEEP_COMMIT}"));
    assert_eq!(call_during_sleep(&c, "RELOAD").await["reloading"], true);

    // Keep the same call alive after checking that it has no early reply.
    let mut quit = std::pin::pin!(call_during_sleep(&c, "QUIT"));
    let early = tokio::time::timeout(Duration::from_secs(1), quit.as_mut()).await;
    assert!(early.is_err(), "QUIT replied before release: {early:?}");
    assert_eq!(trace(&dir), "asleep\n");

    dir.write("state", "");
    assert_eq!(quit.await, json!({}));
    assert!(citizen.wait_exit(HARD).success());
    assert_eq!(trace(&dir), "asleep\nawake\ncommitted 1\n");
}

#[tokio::test]
async fn successful_reload_commits_before_quit_accepted_during_sleep() {
    let _g = lock().await;
    let dir = Dir::new("sleep-commit-before-quit");
    let broker = Broker::start();
    let mut citizen = boot_sleep(&dir, &broker, "");
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;
    dir.write(
        "svc.mix",
        &format!("{SLEEP_HANDLERS}{TRACE_SLEEP_COMMIT}wait_asleep()\n"),
    );
    assert_eq!(call_during_sleep(&c, "RELOAD").await["reloading"], true);
    wait_trace(&dir, "asleep", HARD);
    assert_eq!(call_during_sleep(&c, "QUIT").await, json!({}));
    assert_eq!(trace(&dir), "asleep\n");

    dir.write("state", "");
    assert!(citizen.wait_exit(HARD).success());
    assert_eq!(trace(&dir), "asleep\nawake\ncommitted 1\n");
}

// ── the citizen under test ───────────────────────────────────────────────

const NORMAL_LEGACY: &str = r#"["sleep", "600"]"#;
const TERM_IGNORING_LEGACY: &str = "rust-term-ignoring-fixture";

#[tokio::test]
async fn process_watch_streams_while_serving_and_reaps_on_reload_and_shutdown() {
    let _g = lock().await;
    let dir = Dir::new("process-watch");
    let mut broker = Broker::start();
    let bin = Path::new(env!("CARGO_BIN_EXE_mix"));
    let child = dir.write(
        "child.mix",
        r#"
print(pid())
loop
  print("tick")
  sleep(0.03)
end
"#,
    );
    let source = format!(
        r#"
$count = 0
$TRACE = env("REL_TRACE")
fn start_watch()
  $watch = process_watch([{}, {}], {{tag: "serve-test"}})
end
on proc.line
  if $count == 0 then
    append_file($TRACE, "watch|" .. json_encode({{pid: to_number($event.args.line)}}) .. "|t=" .. monotonic() .. chr(10))
  end
  $count = $count + 1
end
on rel.state
  reply(0, json_encode({{count: $count}}))
end
on lifecycle.commit
  start_watch()
end
if not is_reload_candidate() then start_watch() end
"#,
        json!(bin.to_str().unwrap()),
        json!(child.to_str().unwrap())
    );
    let script_path = dir.write("service.mix", &source);
    let node_conf = dir.write("node.conf.mix", &node_conf_text(&broker));
    let mut citizen = Citizen::spawn(bin, &dir, &node_conf, &script_path);
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;
    let first = wait_lines(&dir, "watch", 1, HARD)[0].fields["pid"]
        .as_i64()
        .unwrap();
    assert!(alive(first));
    for _ in 0..5 {
        let result = call(&c, "rel.state", json!({})).await.unwrap();
        assert!(result["count"].as_u64().unwrap() > 0);
    }
    // A candidate that ignores the passive-init rule must be rejected,
    // without stopping the committed generation's stream.
    std::fs::write(
        &script_path,
        source.replace(
            "if not is_reload_candidate() then start_watch() end",
            "start_watch()",
        ),
    )
    .unwrap();
    call(&c, "RELOAD", json!({})).await.unwrap();
    wait_stderr(
        &dir,
        "process_watch cannot start during reload preparation",
        HARD,
    );
    assert!(alive(first));
    assert!(call(&c, "rel.state", json!({})).await.is_ok());
    std::fs::write(&script_path, &source).unwrap();
    call(&c, "RELOAD", json!({})).await.unwrap();
    let next = wait_lines(&dir, "watch", 2, HARD)[1].fields["pid"]
        .as_i64()
        .unwrap();
    assert_ne!(first, next);
    wait_dead(first, HARD);
    assert!(alive(next));
    assert!(call(&c, "rel.state", json!({})).await.is_ok());
    call(&c, "QUIT", json!({})).await.unwrap();
    assert!(citizen.wait_exit(HARD).success());
    wait_dead(next, HARD);
    broker.stop();
}

/// Native subprocess fixture; invoked only by the grace acceptance test.
#[test]
#[ignore = "subprocess helper, launched explicitly by the grace test"]
fn term_ignoring_child_fixture() {
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
    }
    // `create`: the citizen spawns this child before its first tlog() creates
    // the trace file, so a fast exec used to find no file and die silently.
    let mut trace = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(std::env::var_os("REL_TRACE").expect("fixture trace"))
        .unwrap();
    write_legacy_ready(&mut trace, std::process::id());
    loop {
        std::thread::park();
    }
}

fn write_legacy_ready(trace: &mut impl std::io::Write, pid: u32) {
    // Format before writing: writeln!(File, ...) splits at format arguments,
    // allowing the citizen's boot record to land in the middle of this line.
    trace
        .write_all(format!("legacy-ready|{{\"pid\":{pid}}}|t=0\n").as_bytes())
        .unwrap();
}

#[test]
fn legacy_ready_does_not_split_the_citizens_boot_record() {
    struct Interleaved(Vec<u8>);
    impl std::io::Write for Interleaved {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.extend_from_slice(bytes);
            // Force the competing append after the first write, where the
            // old writeln! had only emitted `legacy-ready|{"pid":`.
            self.0
                .extend_from_slice(b"boot|{\"legacy\":42,\"managed\":43}|t=1\n");
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Interleaved(Vec::new());
    write_legacy_ready(&mut writer, 42);
    let dir = Dir::new("trace-interleaving");
    dir.write("trace", std::str::from_utf8(&writer.0).unwrap());
    assert_eq!(parse_trace(&dir, "legacy-ready").len(), 1);
    assert_eq!(parse_trace(&dir, "boot").len(), 1);
}

#[derive(Clone, Copy)]
struct Variant {
    legacy_cmd: &'static str,
    candidate_sleep: f64,
    candidate_spawns_legacy: bool,
    candidate_raises: bool,
    candidate_heartbeat: bool,
    hook_slow: bool,
}

/// The citizen: boot generation spawns one legacy (`die_with_parent`) and
/// one managed (`die_with_parent` + `exit_event`) child and writes their
/// pids to durable state; a reload candidate rehydrates that state
/// (passive), optionally spawns its own legacy child, optionally raises,
/// and — when committed — its `lifecycle.commit` hook spawns ONE successor
/// while recording whether the old children were already gone.
fn script(v: &Variant) -> String {
    let legacy = if v.legacy_cmd == TERM_IGNORING_LEGACY {
        serde_json::to_string(&vec![
            std::env::current_exe()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string(),
            "--exact".to_string(),
            "term_ignoring_child_fixture".to_string(),
            "--ignored".to_string(),
            "--nocapture".to_string(),
        ])
        .unwrap()
    } else {
        v.legacy_cmd.to_string()
    };
    let cand_spawn = if v.candidate_spawns_legacy {
        "$s.cand_legacy = spawn([\"sleep\", \"600\"], {die_with_parent: true})\n  tlog(\"cand\", {step: \"spawned\", pid: $s.cand_legacy})\n"
    } else {
        ""
    };
    let cand_raise = if v.candidate_raises {
        "replace_must(\"abc\", \"xyz\", \"abc\")\n"
    } else {
        ""
    };
    let cand_hb = if v.candidate_heartbeat {
        // Lifetime is owned by the citizen, not a five-second wall-clock
        // budget that can expire before a loaded runner dispatches the task.
        "task_start(\"rel.heartbeat\", json_encode({}))\n"
    } else {
        ""
    };
    let hook_slow = if v.hook_slow {
        "tlog(\"hookstep\", {step: \"start\"})\n  $end = monotonic() + 2\n  while monotonic() < $end\n    $tick = monotonic()\n  end\n  tlog(\"hookstep\", {step: \"end\"})\n"
    } else {
        ""
    };
    format!(
        r#"$s = {{}}
$TRACE = env("REL_TRACE")
$STATE = env("REL_STATE")
fn tlog($what, $fields)
  append_file($TRACE, $what .. "|" .. json_encode($fields) .. "|t=" .. monotonic() .. chr(10))
end
on rel.state
  reply(0, json_encode({{generation: $s.gen ?? 0, legacy: $s.gen0_legacy, managed: $s.gen0_managed, successor: $s.successor ?? 0, cand_legacy: $s.cand_legacy ?? 0}}))
end
on lifecycle.commit
  if len(keys($event.headers)) != 0 then return end
  $s.gen = $event.args.generation
  $s.successor = spawn(["sleep", "600"], {{die_with_parent: true}})
  tlog("commit", {{gen: $s.gen, successor: $s.successor, old_managed: exists("/proc/" .. json_encode($s.gen0_managed)), old_legacy: exists("/proc/" .. json_encode($s.gen0_legacy)), cand_legacy_alive: exists("/proc/" .. json_encode($s.cand_legacy ?? 0))}})
  {hook_slow}end
on rel.heartbeat async
  loop
    append_file($TRACE, "hb|" .. monotonic() .. chr(10))
    sleep(0.05)
  end
end
if not is_reload_candidate() then
  $s.gen0_legacy = spawn({legacy}, {{die_with_parent: true}})
  $s.gen0_managed = spawn(["sleep", "600"], {{die_with_parent: true, exit_event: true, tag: "gen0-managed"}})
  tlog("boot", {{legacy: $s.gen0_legacy, managed: $s.gen0_managed}})
  write_file($STATE, json_encode({{legacy: $s.gen0_legacy, managed: $s.gen0_managed}}))
else
  $pids = json_parse(read_file($STATE))
  $s.gen0_legacy = $pids.legacy
  $s.gen0_managed = $pids.managed
  tlog("cand", {{step: "start"}})
  sleep({cand_sleep})
  {cand_spawn}{cand_raise}{cand_hb}tlog("cand", {{step: "done"}})
end
"#,
        legacy = legacy,
        cand_sleep = v.candidate_sleep,
        cand_spawn = cand_spawn,
        cand_raise = cand_raise,
        cand_hb = cand_hb,
        hook_slow = hook_slow,
    )
}

fn boot(citizen_script: &Variant, dir: &Dir, broker: &Broker) -> (PathBuf, Citizen) {
    let node_conf = dir.write("node.conf.mix", &node_conf_text(broker));
    let script = dir.write("svc.mix", &script(citizen_script));
    let citizen = Citizen::spawn(
        Path::new(env!("CARGO_BIN_EXE_mix")),
        dir,
        &node_conf,
        &script,
    );
    (node_conf, citizen)
}

// The test owns the exit pipe. On unwinding a connected fixture sees EOF,
// and a fixture that has yet to connect exits when the listener disappears.
struct KeepFixture {
    path: PathBuf,
    listener: UnixListener,
}

impl KeepFixture {
    fn new(dir: &Dir, name: &str) -> Self {
        let path = dir.0.path().join(name);
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self { path, listener }
    }

    fn argv(&self) -> Vec<String> {
        vec![
            std::env::current_exe()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned(),
            "--exact".into(),
            "keep_child_fixture".into(),
            "--ignored".into(),
        ]
    }

    fn spawn_line(&self) -> String {
        format!(
            "spawn({}, {{exit_event: true, keep: true, env: {{REL_KEEP_SOCKET: {}}}}})",
            json!(self.argv()),
            json!(self.path)
        )
    }

    fn accept(&self) -> UnixStream {
        let deadline = Instant::now() + HARD;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => return stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "fixture did not connect to {:?}",
                        self.path
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("fixture accept: {e}"),
            }
        }
    }
}

#[test]
#[ignore = "subprocess fixture"]
fn keep_child_fixture() {
    // Put spaces and closing parentheses in field 2 of /proc/PID/stat.
    std::fs::write("/proc/self/comm", "child ) [x]").unwrap();
    let Ok(mut stream) = UnixStream::connect(std::env::var_os("REL_KEEP_SOCKET").unwrap()) else {
        return;
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(90)))
        .unwrap();
    let mut code = [0];
    if stream.read_exact(&mut code).is_ok() {
        std::process::exit(i32::from(code[0]));
    }
}

#[tokio::test]
async fn kept_children_are_released_and_the_successor_can_adopt() {
    let _g = lock().await;
    let dir = Dir::new("keep");
    let broker = Broker::start();
    let node_conf = dir.write("node.conf.mix", &node_conf_text(&broker));
    let tracked = KeepFixture::new(&dir, "tracked.sock");
    let forgotten = KeepFixture::new(&dir, "forgotten.sock");
    let survivor = KeepFixture::new(&dir, "survivor.sock");
    let fresh = KeepFixture::new(&dir, "fresh.sock");
    let script = dir.write(
        "svc.mix",
        &format!(
            r#"
$a = {tracked}
$b = {forgotten}
$c = {survivor}
$saved = {{
    tracked: $a, forgotten: $b, survivor: $c,
    tracked_ticks: proc_start_ticks($a), survivor_ticks: proc_start_ticks($c)
}}
write_file(env("REL_STATE"), json_encode($saved))
on rel.state
    reply(0, json_encode($saved))
end
"#,
            tracked = tracked.spawn_line(),
            forgotten = forgotten.spawn_line(),
            survivor = survivor.spawn_line()
        ),
    );
    let mut citizen = Citizen::spawn(
        Path::new(env!("CARGO_BIN_EXE_mix")),
        &dir,
        &node_conf,
        &script,
    );
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;
    let mut tracked_pipe = tracked.accept();
    let mut forgotten_pipe = forgotten.accept();
    let mut survivor_pipe = survivor.accept();
    let pids = state(&c).await;
    let tracked_pid = pids["tracked"].as_i64().unwrap();
    let forgotten_pid = pids["forgotten"].as_i64().unwrap();
    let survivor_pid = pids["survivor"].as_i64().unwrap();

    dir.write(
        "svc.mix",
        r#"
$saved = json_parse(read_file(env("REL_STATE")))
proc_adopt($saved.tracked, {start_ticks: $saved.tracked_ticks})
"#,
    );
    assert!(call(&c, "RELOAD", json!({})).await.is_ok());
    wait_stderr(
        &dir,
        "proc_adopt cannot run during reload preparation",
        HARD,
    );
    assert_eq!(state(&c).await, pids);
    assert_eq!(props_generation(&c).await, 0);
    assert!(alive(tracked_pid) && alive(forgotten_pid) && alive(survivor_pid));

    dir.write("svc.mix", &format!(r#"
$pids = json_parse(read_file(env("REL_STATE")))
$fresh = nil
on lifecycle.commit
    proc_adopt($pids.tracked, {{tag: "tracked", start_ticks: $pids.tracked_ticks}})
    proc_adopt($pids.survivor, {{tag: "survivor", start_ticks: $pids.survivor_ticks}})
    $fresh = {fresh}
    $again = nil
    try
        proc_adopt($pids.tracked, {{tag: "again", start_ticks: $pids.tracked_ticks}})
    catch $msg, $err
        $again = $err.code
    end
    append_file(env("REL_TRACE"), "adopt|" .. json_encode({{tracked: process_alive($pids.tracked), survivor: process_alive($pids.survivor), again: $again}}) .. "|t=0" .. chr(10))
end
on proc.exited
    append_file(env("REL_TRACE"), "exit|" .. json_encode($event.args) .. "|t=0" .. chr(10))
end
on rel.state
    reply(0, json_encode({{fresh: $fresh}}))
end
"#, fresh = fresh.spawn_line()));
    assert!(call(&c, "RELOAD", json!({})).await.is_ok());
    let adopted = wait_lines(&dir, "adopt", 1, HARD);
    assert_eq!(
        adopted[0].fields,
        json!({"tracked": true, "survivor": true, "again": "PROC_OWNED"})
    );
    assert_eq!(props_generation(&c).await, 1);
    let mut fresh_pipe = fresh.accept();
    let fresh_pid = state(&c).await["fresh"].as_i64().unwrap();
    assert!(alive(forgotten_pid), "unadopted child survived reload");

    tracked_pipe.write_all(&[37]).unwrap();
    let exits = wait_lines(&dir, "exit", 1, HARD);
    assert_eq!(
        exits[0].fields,
        json!({
            "pid": tracked_pid, "tag": "tracked", "exit_code": 37, "signal": null, "adopted": true
        })
    );
    forgotten_pipe.write_all(&[0]).unwrap();
    // kill(0) sees a zombie as alive. The PID must disappear without a
    // liveness call in Mix, which could otherwise reap an unmanaged child.
    wait_dead(forgotten_pid, HARD);
    wait_dead(tracked_pid, HARD);

    citizen.sigterm();
    assert_eq!(citizen.wait_exit(HARD).code(), Some(0));
    assert_eq!(parse_trace(&dir, "exit").len(), 1);
    assert!(alive(survivor_pid) && alive(fresh_pid));
    // Writing to both live fixtures also rules out unreaped zombies.
    survivor_pipe.write_all(&[0]).unwrap();
    fresh_pipe.write_all(&[0]).unwrap();
}

#[test]
fn a_separate_mix_process_adopts_a_non_child() {
    let dir = Dir::new("foreign");
    let fixture = KeepFixture::new(&dir, "foreign.sock");
    let child = Command::new(&fixture.argv()[0])
        .args(&fixture.argv()[1..])
        .env("REL_KEEP_SOCKET", &fixture.path)
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut child = Citizen {
        pgid: pid as i32,
        child,
        exited: false,
    };
    let _pipe = fixture.accept();
    let source = dir.write(
        "foreign.mix",
        &format!(
            r#"
on proc.exited
    print(json_encode($event.args))
end
proc_adopt({pid}, {{tag: "foreign", start_ticks: proc_start_ticks({pid})}})
if not process_alive({pid}) then raise("FIXTURE", "adopted child is gone") end
if not kill({pid}, 15) then raise("FIXTURE", "could not signal adopted child") end
"#
        ),
    );
    let stdout = File::create(dir.0.path().join("foreign.stdout")).unwrap();
    let watcher = Command::new(env!("CARGO_BIN_EXE_mix"))
        .arg("--no-prelude")
        .arg(source)
        .env("MIX_STATS", "off")
        .env("MIX_ETC", dir.0.path())
        .stdout(stdout)
        .process_group(0)
        .spawn()
        .unwrap();
    let mut watcher = Citizen {
        pgid: watcher.id() as i32,
        child: watcher,
        exited: false,
    };
    assert!(watcher.wait_exit(HARD).success());
    assert_eq!(child.wait_exit(HARD).signal(), Some(libc::SIGTERM));
    let event: Value = serde_json::from_str(&dir.read("foreign.stdout")).unwrap();
    assert_eq!(
        event,
        json!({
            "pid": pid, "tag": "foreign", "exit_code": null, "signal": null, "adopted": true
        })
    );
}

// ── acceptance 1: refusals leave the boot generation untouched ───────────

#[tokio::test]
async fn invalid_parse_and_raising_candidate_leave_the_boot_generation_running() {
    let _g = lock().await;
    let dir = Dir::new("refuse");
    let mut broker = Broker::start();
    let variant = Variant {
        legacy_cmd: NORMAL_LEGACY,
        candidate_sleep: 0.2,
        candidate_spawns_legacy: true,
        candidate_raises: true,
        candidate_heartbeat: false,
        hook_slow: false,
    };
    let (_node_conf, _citizen) = boot(&variant, &dir, &broker);
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;

    let boot = wait_lines(&dir, "boot", 1, HARD);
    assert_eq!(boot.len(), 1, "boot generation launches exactly once");
    let legacy = boot[0].fields["legacy"].as_i64().unwrap();
    let managed = boot[0].fields["managed"].as_i64().unwrap();
    assert!(
        alive(legacy) && alive(managed),
        "boot children must be running"
    );
    assert_eq!(props_generation(&c).await, 0);

    // Phase A — invalid parse: rc:10, the pump never breaks, nothing changes.
    dir.write("svc.mix", "on rel.state\n  reply(0, \"{\"\n");
    let err = call(&c, "RELOAD", json!({}))
        .await
        .expect_err("parse failure must answer rc:10");
    assert!(err.contains("does not parse"), "{err}");
    let st = state(&c).await;
    assert_eq!(st["generation"].as_i64().unwrap(), 0, "generation stable");
    assert_eq!(
        st["successor"].as_i64().unwrap(),
        0,
        "no successor launched"
    );
    assert!(alive(legacy) && alive(managed), "old children untouched");
    assert!(parse_trace(&dir, "commit").is_empty());

    // Phase B — parses, but the candidate init raises: the swap reverts,
    // the candidate's OWN legacy child is cleaned, the old children live.
    dir.write("svc.mix", &script(&variant));
    let ok = call(&c, "RELOAD", json!({}))
        .await
        .expect("valid source must be accepted with rc:0");
    assert_eq!(ok["reloading"], true);
    let deadline = Instant::now() + HARD;
    while !parse_trace(&dir, "cand")
        .iter()
        .any(|l| l.fields["step"] == "spawned")
    {
        assert!(
            Instant::now() < deadline,
            "candidate did not spawn: {}",
            trace(&dir)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wait_stderr(&dir, "reload reverted", HARD);
    let cand_legacy = parse_trace(&dir, "cand")
        .iter()
        .find(|l| l.fields["step"] == "spawned")
        .unwrap()
        .fields["pid"]
        .as_i64()
        .unwrap();
    wait_dead(cand_legacy, HARD);
    let st = state(&c).await; // serviced AFTER the revert (pump break serialises)
    assert_eq!(
        st["generation"].as_i64().unwrap(),
        0,
        "revert never advances"
    );
    assert_eq!(st["successor"].as_i64().unwrap(), 0);
    assert!(
        alive(legacy) && alive(managed),
        "old generation resumes with children intact"
    );
    assert!(parse_trace(&dir, "commit").is_empty());
    broker.stop();
}

// ── acceptance 1: committed swap retires the old generation, then ────────
// launches exactly one successor; ownership stays generation-scoped ───────

#[tokio::test]
async fn committed_reload_retires_old_children_then_launches_one_successor() {
    let _g = lock().await;
    let dir = Dir::new("commit");
    let mut broker = Broker::start();
    let variant = Variant {
        legacy_cmd: NORMAL_LEGACY,
        candidate_sleep: 0.1,
        candidate_spawns_legacy: true,
        candidate_raises: false,
        candidate_heartbeat: false,
        hook_slow: false,
    };
    let (_node_conf, _citizen) = boot(&variant, &dir, &broker);
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;

    let boot = wait_lines(&dir, "boot", 1, HARD);
    let legacy = boot[0].fields["legacy"].as_i64().unwrap();
    let managed = boot[0].fields["managed"].as_i64().unwrap();

    // Commit 1.
    let ok = call(&c, "RELOAD", json!({})).await.expect("rc:0");
    assert_eq!(ok["reloading"], true);
    let commits = wait_lines(&dir, "commit", 1, HARD);
    assert_eq!(commits.len(), 1, "exactly one launch per commit");
    let c0 = &commits[0];
    assert_eq!(c0.fields["gen"].as_i64().unwrap(), 1);
    assert_eq!(
        c0.fields["old_managed"], false,
        "the hook must observe the old managed child already reaped — no overlap"
    );
    assert_eq!(
        c0.fields["old_legacy"], false,
        "the old legacy child must be retired BEFORE the hook runs"
    );
    assert_eq!(
        c0.fields["cand_legacy_alive"], true,
        "candidate-owned legacy survives"
    );
    let successor1 = c0.fields["successor"].as_i64().unwrap();
    assert_ne!(successor1, 0);
    assert!(alive(successor1));
    wait_dead(legacy, HARD);
    wait_dead(managed, HARD);
    assert_eq!(props_generation(&c).await, 1, "advanced by exactly one");

    // Commit 2 retires generation 1's children (successor1 + its
    // candidate-owned legacy) while launching successor2.
    let cand1 = parse_trace(&dir, "cand")
        .iter()
        .rev()
        .find(|l| l.fields["step"] == "spawned")
        .unwrap()
        .fields["pid"]
        .as_i64()
        .unwrap();
    let ok = call(&c, "RELOAD", json!({})).await.expect("rc:0");
    assert_eq!(ok["reloading"], true);
    let commits = wait_lines(&dir, "commit", 2, HARD);
    assert_eq!(commits.len(), 2);
    let c1 = &commits[1];
    assert_eq!(c1.fields["gen"].as_i64().unwrap(), 2);
    let successor2 = c1.fields["successor"].as_i64().unwrap();
    assert_ne!(successor2, successor1);
    assert!(alive(successor2));
    wait_dead(successor1, HARD);
    wait_dead(cand1, HARD);
    assert_eq!(props_generation(&c).await, 2, "one advance per live swap");
    broker.stop();
}

// ── acceptance 2: wire-spoofed lifecycle.commit is refused, no side ──────
// effects, and HELP never advertises the native-only hook ─────────────────

#[tokio::test]
async fn wire_spoofed_lifecycle_commit_is_refused_without_side_effects() {
    let _g = lock().await;
    let dir = Dir::new("spoof");
    let mut broker = Broker::start();
    let variant = Variant {
        legacy_cmd: NORMAL_LEGACY,
        candidate_sleep: 0.1,
        candidate_spawns_legacy: false,
        candidate_raises: false,
        candidate_heartbeat: false,
        hook_slow: false,
    };
    let (_node_conf, _citizen) = boot(&variant, &dir, &broker);
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;

    let err = call(&c, "lifecycle.commit", json!({"generation": 0}))
        .await
        .expect_err("wire copies must answer rc:10");
    assert!(err.contains("not a callable command"), "{err}");
    assert!(parse_trace(&dir, "commit").is_empty(), "no commit hook ran");
    let st = state(&c).await;
    assert_eq!(st["generation"].as_i64().unwrap(), 0);
    assert_eq!(st["successor"].as_i64().unwrap(), 0);
    assert_eq!(
        trace(&dir).lines().count(),
        1,
        "no side-effect extra spawn: only boot logged"
    );
    let help = call(&c, "HELP", json!({})).await.expect("HELP");
    let names: Vec<&str> = help
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert!(names.contains(&"rel.state"));
    assert!(!names.contains(&"lifecycle.commit"), "{names:?}");
    broker.stop();
}

// ── acceptance 2: broker cut during candidate prep — the local commit ────
// still dispatches, and the citizen reconciles when the broker returns ────

#[tokio::test]
async fn broker_cut_during_candidate_prep_commit_dispatches_and_reconciles() {
    let _g = lock().await;
    let dir = Dir::new("cut");
    let mut broker = Broker::bounce_stable();
    let variant = Variant {
        legacy_cmd: NORMAL_LEGACY,
        candidate_sleep: 0.6,
        candidate_spawns_legacy: true,
        candidate_raises: false,
        candidate_heartbeat: false,
        hook_slow: false,
    };
    let (_node_conf, mut citizen) = boot(&variant, &dir, &broker);
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;
    let boot = wait_lines(&dir, "boot", 1, HARD);
    let legacy = boot[0].fields["legacy"].as_i64().unwrap();
    let managed = boot[0].fields["managed"].as_i64().unwrap();

    let ok = call(&c, "RELOAD", json!({})).await.expect("rc:0");
    assert_eq!(ok["reloading"], true);
    // The rc:0 reply precedes the swap, so the candidate is in its prep
    // sleep when this barrier is observed — cut the broker then.
    wait_trace(&dir, "cand|{\"step\":\"start\"}", HARD);
    broker.stop();

    // The commit hook is a LOCAL queue injection: it must dispatch with the
    // broker absent.
    let commits = wait_lines(&dir, "commit", 1, HARD);
    assert_eq!(commits[0].fields["gen"].as_i64().unwrap(), 1);
    assert_eq!(commits[0].fields["old_managed"], false);
    assert_eq!(commits[0].fields["old_legacy"], false);
    let successor = commits[0].fields["successor"].as_i64().unwrap();
    assert!(alive(successor), "no stranded or missing child");
    assert!(
        citizen.child.try_wait().unwrap().is_none(),
        "the supervised citizen must survive a transient broker cut"
    );
    wait_dead(legacy, HARD);
    wait_dead(managed, HARD);

    // Reconcile: broker back at the SAME address (bounce-stable port) —
    // the supervisor reconnects and re-registers on the native path.
    broker.bounce();
    let c2 = connect(&broker).await;
    wait_service(&c2, &dir, RECONCILE).await;
    let st = state(&c2).await;
    assert_eq!(
        st["generation"].as_i64().unwrap(),
        1,
        "durable commit survived the cut"
    );
    assert_eq!(st["successor"].as_i64().unwrap(), successor);
    assert!(alive(successor));
    let cand_legacy = parse_trace(&dir, "cand")
        .iter()
        .find(|l| l.fields["step"] == "spawned")
        .unwrap()
        .fields["pid"]
        .as_i64()
        .unwrap();
    assert!(
        alive(cand_legacy),
        "candidate-owned child survives the commit"
    );
    broker.stop();
}

// ── acceptance 2/3: SIGTERM from candidate prep and from inside the ──────
// dispatching commit hook shuts down the whole child group ────────────────

#[tokio::test]
async fn sigterm_shuts_down_the_child_group_from_prep_and_from_the_dispatching_hook() {
    let _g = lock().await;
    let dir = Dir::new("sigterm");
    let mut broker = Broker::start();

    // Phase A — candidate passive prep waiting (long prep sleep).
    let prep = Variant {
        legacy_cmd: NORMAL_LEGACY,
        candidate_sleep: 3.0,
        candidate_spawns_legacy: false,
        candidate_raises: false,
        candidate_heartbeat: false,
        hook_slow: false,
    };
    let (_node_conf, mut citizen_a) = boot(&prep, &dir, &broker);
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;
    let boot_a = wait_lines(&dir, "boot", 1, HARD);
    let legacy_a = boot_a[0].fields["legacy"].as_i64().unwrap();
    let managed_a = boot_a[0].fields["managed"].as_i64().unwrap();
    assert!(call(&c, "RELOAD", json!({})).await.is_ok());
    wait_trace(&dir, "cand|{\"step\":\"start\"}", HARD);
    citizen_a.sigterm();
    let status = citizen_a.wait_exit(HARD);
    assert_eq!(
        status.code(),
        Some(0),
        "clean deregister-before-exit shutdown"
    );
    assert!(
        parse_trace(&dir, "commit").is_empty(),
        "no commit, no successor"
    );
    wait_dead(legacy_a, HARD);
    wait_dead(managed_a, HARD);

    // Phase B — SIGTERM lands while the queued commit hook is dispatching
    // its cleanup (successor already spawned, hook busy).
    let slow = Variant {
        legacy_cmd: NORMAL_LEGACY,
        candidate_sleep: 0.1,
        candidate_spawns_legacy: false,
        candidate_raises: false,
        candidate_heartbeat: false,
        hook_slow: true,
    };
    dir.write("svc-b.mix", &script(&slow));
    let node_conf_b = dir.write("node-b.conf.mix", &node_conf_text(&broker));
    let script_b = dir.0.path().join("svc-b.mix");
    let mut citizen_b = Citizen::spawn(
        Path::new(env!("CARGO_BIN_EXE_mix")),
        &dir,
        &node_conf_b,
        &script_b,
    );
    let cb = connect(&broker).await;
    wait_service(&cb, &dir, HARD).await;
    let boot_b = wait_lines(&dir, "boot", 2, HARD);
    assert_eq!(
        boot_b.len(),
        2,
        "the second citizen appends to the same trace"
    );
    let legacy_b = boot_b[1].fields["legacy"].as_i64().unwrap();
    let managed_b = boot_b[1].fields["managed"].as_i64().unwrap();
    assert!(call(&cb, "RELOAD", json!({})).await.is_ok());
    wait_trace(&dir, "commit|", HARD);
    wait_trace(&dir, "hookstep|{\"step\":\"start\"}", HARD);
    let successor_b = parse_trace(&dir, "commit")[0].fields["successor"]
        .as_i64()
        .unwrap();
    assert!(
        alive(successor_b),
        "hook spawned its successor before the signal"
    );
    citizen_b.sigterm();
    let status_b = citizen_b.wait_exit(HARD);
    assert_eq!(status_b.code(), Some(0));
    wait_dead(successor_b, HARD);
    wait_dead(legacy_b, HARD);
    wait_dead(managed_b, HARD);
    assert!(
        parse_trace(&dir, "hookstep").len() <= 2,
        "hook did not continue past shutdown"
    );
    broker.stop();
}

// ── acceptance 3: offloaded grace keeps the reactor responsive while ─────
// sweeping a TERM-ignoring child (not only an empty registry) ─────────────

#[tokio::test]
async fn offloaded_grace_keeps_reactor_responsive_while_sweeping_a_term_ignoring_child() {
    let _g = lock().await;
    let dir = Dir::new("grace");
    let mut broker = Broker::start();
    let variant = Variant {
        legacy_cmd: TERM_IGNORING_LEGACY,
        candidate_sleep: 0.2,
        candidate_spawns_legacy: false,
        candidate_raises: false,
        candidate_heartbeat: true,
        hook_slow: false,
    };
    let (_node_conf, _citizen) = boot(&variant, &dir, &broker);
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;
    wait_trace(&dir, "legacy-ready|", HARD);
    let boot = wait_lines(&dir, "boot", 1, HARD);
    let legacy = boot[0].fields["legacy"].as_i64().unwrap();
    let managed = boot[0].fields["managed"].as_i64().unwrap();

    assert!(call(&c, "RELOAD", json!({})).await.is_ok());
    let commits = wait_lines(&dir, "commit", 1, HARD);
    let c0 = &commits[0];
    assert_eq!(c0.fields["gen"].as_i64().unwrap(), 1);
    assert_eq!(
        c0.fields["old_legacy"], false,
        "TERM-ignoring child was SIGKILLed after grace"
    );
    let successor = c0.fields["successor"].as_i64().unwrap();
    assert!(alive(successor));
    wait_dead(legacy, HARD);
    wait_dead(managed, HARD);

    // The sweep really waited the ~2 s grace (a TERM-ignoring group keeps
    // the registry non-empty), not an instant empty-registry retire.
    let cand_done = parse_trace(&dir, "cand")
        .iter()
        .find(|l| l.fields["step"] == "done")
        .unwrap()
        .t;
    let waited = c0.t - cand_done;
    assert!(waited >= 1.5, "sweep did not wait the grace: {waited:.2}s");

    // The reactor stayed live DURING that grace: the candidate's heartbeat
    // task kept appending. An inline (runtime-blocking) sweep would yield
    // zero stamps between candidate-done and commit. One observed stamp proves
    // progress; requiring five also measured scheduler throughput under load.
    let hbs: Vec<f64> = trace(&dir)
        .lines()
        .filter_map(|l| l.strip_prefix("hb|").and_then(|t| t.parse::<f64>().ok()))
        .collect();
    let during = hbs.iter().filter(|t| **t > cand_done && **t < c0.t).count();
    assert!(
        during >= 1,
        "only {during} heartbeats during the {waited:.2}s sweep window — the reactor was blocked"
    );
    broker.stop();
}
