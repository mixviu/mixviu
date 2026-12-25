// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! TODO-mix P2: process lifetime — deadline escalation (`grace`), descendant
//! reaping, and the option validation around them.
//!
//! The acceptance shape: start a parent that forks a child, cancel it at a
//! deadline, prove the descendant is gone, and read the reason from the
//! result map — never from terminal text.

#![cfg(target_os = "linux")]

use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mix::error::MixError;
use mix::evaluator::{Evaluator, SharedBuf};
use mix::lexer::Lexer;
use mix::parser::Parser;

struct ReapChild(Child);

impl Drop for ReapChild {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[tokio::test]
async fn keep_option_refusals_explain_the_valid_options() {
    for (opts, advice) in [
        ("keep: true", "add exit_event:true"),
        (
            "exit_event: true, keep: true, die_with_parent: true",
            "omit die_with_parent",
        ),
    ] {
        let output = run_ok(&format!(
            "try\n spawn([\"/no/such/keep-fixture\"], {{{opts}}})\ncatch $msg, $err\n print($err.code)\n print($msg)\nend"
        )).await;
        assert!(output.starts_with("OPTION_INVALID\n"), "{output}");
        assert!(output.contains(advice), "{output}");
    }
}

#[tokio::test]
async fn wrong_start_ticks_refuses_adoption_without_signalling() {
    let child = ReapChild(Command::new("sleep").arg("60").spawn().unwrap());
    let pid = child.0.id();
    let output = run_ok(&format!(
        r#"$pid = {pid}
try
    proc_adopt($pid, {{start_ticks: proc_start_ticks($pid) + 1}})
catch $msg, $err
    print($err.code)
end
print(process_alive($pid))
"#
    ))
    .await;
    assert_eq!(output, "PROC_GONE\ntrue\n");
}

#[tokio::test]
async fn adopting_our_zombie_reports_its_actual_exit_once() {
    let mut child = ReapChild(Command::new("false").spawn().unwrap());
    let pid = child.0.id();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pid_is_gone(pid) {
        assert!(Instant::now() < deadline, "child did not exit");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let stdout = SharedBuf::new();
    let mut e = Evaluator::with_output(Box::new(stdout.clone()), Box::new(SharedBuf::new()));
    e.execute_script_source(&format!(
        r#"on proc.exited
    print(json_encode($event.args))
end
proc_adopt({pid}, {{tag: "zombie", start_ticks: proc_start_ticks({pid})}})
"#
    ))
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), e.run_event_pump())
        .await
        .unwrap()
        .unwrap();
    let event: serde_json::Value = serde_json::from_str(&stdout.to_string_lossy()).unwrap();
    assert_eq!(
        event,
        serde_json::json!({
            "pid": pid, "tag": "zombie", "exit_code": 1, "signal": null, "adopted": true
        })
    );
    assert_eq!(
        child.0.wait().unwrap_err().raw_os_error(),
        Some(libc::ECHILD)
    );
}

async fn run(source: &str) -> Result<String, MixError> {
    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize()?;
    let mut parser = Parser::new(tokens, source);
    let statements = parser.parse_program()?;
    let stdout = SharedBuf::new();
    let stderr = SharedBuf::new();
    let mut evaluator = Evaluator::with_output(Box::new(stdout.clone()), Box::new(stderr.clone()));
    evaluator.execute(&statements).await?;
    Ok(stdout.to_string_lossy())
}

async fn run_ok(source: &str) -> String {
    run(source)
        .await
        .unwrap_or_else(|error| panic!("script should succeed, got: {error}"))
}

async fn bounded_run_ok(source: &str, within: Duration) -> String {
    // A blocking builtin must not stall the watchdog's runtime. A detached
    // thread also avoids waiting forever for a hung blocking task at shutdown.
    let source = source.to_owned();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(run_ok(&source))
        });
        let _ = sender.send(result);
    });
    match tokio::time::timeout(within, receiver)
        .await
        .expect("process fixture attempt timed out")
        .expect("process fixture thread disappeared")
    {
        Ok(output) => output,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

#[tokio::test]
#[should_panic(expected = "process fixture attempt timed out")]
async fn blocking_process_attempt_cannot_stall_the_watchdog() {
    bounded_run_ok(
        "run_argv([\"sleep\", \"0.2\"], {timeout: 0})",
        Duration::from_millis(20),
    )
    .await;
}

/// A deadline starts before exec, so a shell-side wait alone cannot exclude
/// startup from it. Readiness is sampled on return, not necessarily before
/// the runner's deadline. Once present, every result assertion is final.
/// Bound elapsed time spent on unready attempts; an accepted attempt still
/// gets its full timeout and grace. The budget may overrun by one attempt.
async fn run_ready(source: &str, ready: &std::path::Path, reset: &[&std::path::Path]) -> String {
    let startup_deadline = Instant::now() + Duration::from_secs(5);
    let mut attempts = 0;
    loop {
        attempts += 1;
        let _ = std::fs::remove_file(ready);
        for path in reset {
            let _ = std::fs::remove_file(path);
        }
        let output = bounded_run_ok(source, Duration::from_secs(10)).await;
        if ready.exists() {
            eprintln!(
                "FIXTURE_READY retries={} path={}",
                attempts - 1,
                ready.display()
            );
            let _ = std::fs::remove_file(ready);
            return output;
        }
        eprintln!(
            "FIXTURE_DISCARDED attempt={attempts} path={} output={output:?}",
            ready.display()
        );
        assert!(
            Instant::now() < startup_deadline,
            "fixture never reached readiness after {attempts} attempts; last output: {output:?}; source: {source}"
        );
    }
}

/// A pid is gone when /proc no longer lists it, or lists it as a zombie
/// (dead, only awaiting its new parent's reap — no longer running anything).
fn pid_is_gone(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit_once(')')
            .map(|(_, rest)| rest.trim_start().starts_with('Z'))
            .unwrap_or(false),
    }
}

fn wait_gone(pid: u32, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if pid_is_gone(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn kill_leftover(pid: u32) {
    // SAFETY: plain kill(2) on a pid this test created; a stale pid is ESRCH.
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
}

fn parse_lines(output: &str) -> Vec<String> {
    output.lines().map(str::to_string).collect()
}

/// Acceptance: a parent that IGNORES SIGTERM forks a child that ignores it
/// too. At the deadline Mix sends SIGTERM, waits the grace, then SIGKILLs the
/// group: the result says timed out + signal 9, the call took at least
/// timeout + grace, and the descendant is gone.
#[tokio::test]
async fn deadline_grace_escalates_to_sigkill_and_reaps_the_descendant() {
    let ready = marker_path("escalate-ready");
    let r = ready.display();
    let output = run_ready(&format!(
        "$r = run_argv([\"sh\", \"-c\", \"trap '' TERM; sleep 60 & echo $!; echo ready > {r}; wait\"], {{timeout: 0.3, grace: 0.6}})\n\
         print($r.timed_out .. \" \" .. $r.signal .. \" \" .. $r.ok .. \" \" .. ($r.duration_ms >= 850))\n\
         print(trim($r.stdout))\n",
    ), &ready, &[])
    .await;
    let lines = parse_lines(&output);
    assert_eq!(lines[0], "true 9 false true", "full output: {output:?}");
    let descendant: u32 = lines[1].parse().expect("descendant pid on stdout");
    let gone = wait_gone(descendant, Duration::from_secs(5));
    if !gone {
        kill_leftover(descendant);
    }
    assert!(
        gone,
        "descendant {descendant} outlived the escalated deadline"
    );
}

/// The grace belongs to the whole GROUP, not the leader: the leader honours
/// SIGTERM at once (signal 15 is the reported reason), but its descendant
/// ignores SIGTERM, so the call waits out the grace and the descendant is
/// SIGKILLed AT the grace deadline — never left running as an orphan.
#[tokio::test]
async fn term_ignoring_descendant_is_killed_at_the_grace_deadline() {
    let ready = marker_path("ignore-ready");
    let r = ready.display();
    let output = run_ready(&format!(
        "$r = run_argv([\"sh\", \"-c\", \"(trap '' TERM; echo ready > {r}; exec sleep 60) & echo $!; wait\"], {{timeout: 0.3, grace: 1}})\n\
         print($r.timed_out .. \" \" .. $r.signal .. \" \" .. ($r.duration_ms >= 1250) .. \" \" .. ($r.duration_ms < 5000))\n\
         print(trim($r.stdout))\n",
    ), &ready, &[])
    .await;
    let lines = parse_lines(&output);
    assert_eq!(lines[0], "true 15 true true", "full output: {output:?}");
    let descendant: u32 = lines[1].parse().expect("descendant pid on stdout");
    let gone = wait_gone(descendant, Duration::from_secs(5));
    if !gone {
        kill_leftover(descendant);
    }
    assert!(gone, "TERM-ignoring descendant {descendant} was orphaned");
}

fn marker_path(label: &str) -> std::path::PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "mix-grace-{label}-{}-{nonce}-{sequence}",
        std::process::id()
    ))
}

/// The review's `pg_dump | gzip` case: the leader (`sh`) dies on SIGTERM at
/// once, but its child traps SIGTERM, takes a second to clean up and writes a
/// marker. With grace 5 it must be allowed to finish — the call returns once
/// the group is empty, well before the grace runs out.
#[tokio::test]
async fn term_honouring_descendant_gets_the_grace_to_finish() {
    let marker = marker_path("honour");
    let ready = marker_path("honour-ready");
    let r = ready.display();
    let m = marker.display();
    let output = run_ready(&format!(
        "$r = run_argv([\"sh\", \"-c\", \"(trap 'sleep 1; echo done > {m}; exit 0' TERM; echo ready > {r}; while true; do sleep 0.1; done) & wait\"], {{timeout: 0.3, grace: 5}})\n\
         print($r.timed_out .. \" \" .. $r.signal .. \" \" .. ($r.duration_ms >= 1200) .. \" \" .. ($r.duration_ms < 4500))\n",
    ), &ready, &[&marker])
    .await;
    let finished = marker.exists();
    let _ = std::fs::remove_file(&marker);
    assert_eq!(output, "true 15 true true\n", "full output: {output:?}");
    assert!(
        finished,
        "the TERM-honouring descendant was killed before its cleanup"
    );
}

/// The capture-drain deadline uses the same escalation: the leader has
/// already exited, a TERM-honouring descendant still holds stdout, and when
/// the deadline fires it gets SIGTERM and the grace — not an instant SIGKILL.
#[tokio::test]
async fn drain_deadline_honours_grace_for_a_pipe_holding_descendant() {
    let marker = marker_path("drain");
    let ready = marker_path("drain-ready");
    let r = ready.display();
    let m = marker.display();
    let output = run_ready(&format!(
        "$r = run_argv([\"sh\", \"-c\", \"(trap 'sleep 0.5; echo done > {m}; exit 0' TERM; echo ready > {r}; while true; do sleep 0.1; done) &\"], {{timeout: 0.3, grace: 5}})\n\
         print($r.timed_out .. \" \" .. $r.exit_code .. \" \" .. ($r.duration_ms < 4500))\n",
    ), &ready, &[&marker])
    .await;
    let finished = marker.exists();
    let _ = std::fs::remove_file(&marker);
    assert_eq!(output, "true 0 true\n", "full output: {output:?}");
    assert!(
        finished,
        "the drain deadline SIGKILLed a TERM-honouring descendant"
    );
}

/// The default is unchanged: no grace means SIGKILL at the deadline.
#[tokio::test]
async fn deadline_without_grace_still_kills_at_once() {
    let output = run_ok(
        "$r = run_argv([\"sh\", \"-c\", \"trap '' TERM; sleep 60\"], {timeout: 0.3})\n\
         print($r.timed_out .. \" \" .. $r.signal .. \" \" .. ($r.duration_ms < 2000))\n",
    )
    .await;
    assert_eq!(output, "true 9 true\n");
}

/// grace is validated like timeout, and a grace with no deadline — a silent
/// no-op — is refused.
#[tokio::test]
async fn grace_option_is_validated() {
    let output = run_ok(
        "try\n  run_argv([\"true\"], {timeout: 0, grace: 1})\ncatch $m, $e\n  print($e.code)\nend\n\
         try\n  run_argv([\"true\"], {grace: \"1\"})\ncatch $m, $e\n  print($e.code)\nend\n\
         try\n  run_argv([\"true\"], {grace: -1})\ncatch $m, $e\n  print($e.code)\nend\n\
         print(run_argv([\"true\"], {grace: 0}).ok)\n\
         print(run_argv_must([\"printf\", \"x\"], {timeout: 5, grace: 1}))\n",
    )
    .await;
    assert_eq!(
        output,
        "OPTION_INVALID\nOPTION_INVALID\nOPTION_INVALID\ntrue\nx\n"
    );
}

/// spawn's lifetime option: refused on a thread no host has enabled (the
/// embedder case — a pooled evaluator thread), validated, contradictory with
/// detach, and once enabled the child leads its own process group.
#[tokio::test(flavor = "current_thread")]
async fn spawn_die_with_parent_needs_a_host_leads_its_group_and_refuses_detach() {
    let refused = run_ok(
        "try\n  spawn([\"true\"], {die_with_parent: true})\ncatch $m, $e\n  print($e.code .. \" \" .. contains($m, \"owns the evaluator thread\"))\nend\n",
    )
    .await;
    assert_eq!(
        refused, "OPTION_INVALID true\n",
        "un-hosted spawn must be refused"
    );

    assert!(
        mix::builtins::owned_spawns::enable(),
        "this thread becomes the host"
    );
    assert!(
        mix::builtins::owned_spawns::enable(),
        "idempotent on the host thread"
    );
    let other = std::thread::spawn(mix::builtins::owned_spawns::enable)
        .join()
        .unwrap();
    assert!(!other, "a second thread cannot take over and is told so");
    let elsewhere = std::thread::spawn(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run_ok(
                "try\n  spawn([\"true\"], {die_with_parent: true})\ncatch $m, $e\n  print($e.code .. \" \" .. contains($m, \"another thread\"))\nend\n",
            ))
    })
    .join()
    .unwrap();
    assert_eq!(
        elsewhere, "OPTION_INVALID true\n",
        "the refusal names the other host thread"
    );
    let output = run_ok(
        "try\n  spawn([\"true\"], {die_with_parent: true, detach: true})\ncatch $m, $e\n  print($e.code)\nend\n\
         try\n  spawn([\"true\"], {die_with_parent: 1})\ncatch $m, $e\n  print($e.code)\nend\n\
         print(spawn([\"sleep\", \"60\"], {die_with_parent: true}))\n",
    )
    .await;
    let lines = parse_lines(&output);
    assert_eq!(
        &lines[..2],
        ["OPTION_INVALID", "OPTION_INVALID"],
        "full output: {output:?}"
    );
    let pid: i32 = lines[2].parse().expect("spawn returns the pid");
    // SAFETY: getpgid on a child of this process.
    let pgid = unsafe { libc::getpgid(pid) };
    kill_leftover(pid as u32);
    // SAFETY: reap our own child so the test leaves no zombie behind.
    unsafe {
        let mut status = 0;
        libc::waitpid(pid, &mut status, 0);
    }
    assert_eq!(
        pgid, pid,
        "die_with_parent child must lead its own process group"
    );
    let marker = marker_path("expected-parent");
    let source = format!(
        "$child = spawn([which(\"printenv\"), \"MIX_EXPECTED_PARENT_PID\"], {{die_with_parent: true, clear_env: true, env: {{MIX_EXPECTED_PARENT_PID: \"wrong\"}}, stdout: {{file: \"{}\"}}}})\n\
         for $attempt = 1 to 100\n  if not process_alive($child) then break end\n  sleep(0.01)\nend\n\
         print(trim(read_file(\"{}\")) == to_string(pid()))\n",
        marker.display(),
        marker.display()
    );
    assert_eq!(run_ok(&source).await, "true\n");
    let _ = std::fs::remove_file(marker);
}

/// A top-level run_parallel timeout replaces each job's own, so a job's
/// `{timeout: 0, grace: 1}` is a job WITH a deadline there, not a refused
/// grace-without-deadline; without the override it is still refused.
#[tokio::test]
async fn run_parallel_timeout_override_applies_before_grace_validation() {
    let output = run_ok(
        "$r = run_parallel([{argv: [\"true\"], timeout: 0, grace: 1}], {timeout: 5})\n\
         print($r[0].ok)\n\
         try\n  run_parallel([{argv: [\"true\"], timeout: 0, grace: 1}])\ncatch $m, $e\n  print($e.code)\nend\n",
    )
    .await;
    assert_eq!(output, "true\nOPTION_INVALID\n");
}

/// Review R6: a STOPPED member never handles SIGTERM until it is continued.
/// The escalation sends SIGCONT before SIGTERM, so a stopped member
/// that traps SIGTERM still runs its cleanup inside the grace.
#[tokio::test]
async fn a_stopped_member_is_continued_so_it_can_honour_sigterm() {
    check_stopped_member(true).await;
}

/// The common worker & wait topology: the leader has no TERM trap. Continue
/// the stopped worker before TERM can kill the leader and orphan the group,
/// otherwise the kernel's SIGHUP can kill the worker before its TERM trap.
#[tokio::test]
async fn stopped_member_honours_sigterm_when_its_untrapped_leader_dies() {
    use std::os::unix::process::CommandExt;

    const CHILD: &str = "MIX_TEST_ORPHAN_SESSION";
    if std::env::var_os(CHILD).is_some() {
        check_stopped_member(false).await;
        return;
    }
    // A build-service subreaper in the same session can adopt the worker
    // without orphaning its group. Isolate this test so adoption outside the
    // test process cannot suppress the kernel's orphan-group behaviour.
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "stopped_member_honours_sigterm_when_its_untrapped_leader_dies",
            "--exact",
            "--nocapture",
        ])
        .env(CHILD, "1");
    // SAFETY: setsid is a raw syscall, and this forked child is not yet a
    // process-group leader. No allocation or locking runs before exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let output = command.output().expect("launch isolated orphan-group test");
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "isolated orphan-group test failed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

async fn check_stopped_member(keep_leader: bool) {
    let marker = marker_path("stopped");
    let installed = marker_path("stopped-installed");
    let ready = marker_path("stopped-ready");
    let helper = marker_path("stopper-sh");
    std::fs::write(
        &helper,
        format!(
            "trap 'echo done > {}; exit 0' TERM\necho ready > {}\nkill -STOP $$\nwhile :; do :; done\n",
            marker.display(), installed.display()
        ),
    )
    .unwrap();
    let h = helper.display();
    let i = installed.display();
    let r = ready.display();
    // The trapped variant isolates native SIGCONT from the kernel's orphan
    // SIGCONT; the untrapped variant tests protection from orphan SIGHUP.
    let term_trap = if keep_leader {
        "trap 'wait' TERM; "
    } else {
        ""
    };
    // Reopen stat on every poll. EOF, Z and X mean the child exited; the
    // bounded loop cannot wait forever if it never stops. T follows trap
    // installation in the helper, and is required before writing ready.
    let output = run_ready(&format!(
        "$r = run_argv([\"sh\", \"-c\", \"{term_trap}sh {h} & child=$!; polls=0; while test $polls -lt 100; do if ! read -r pid comm state rest < /proc/$child/stat; then break; fi; case $state in T) if test -f {i}; then echo ready > {r}; break; fi ;; Z|X) break ;; esac; polls=$((polls + 1)); sleep 0.01; done; wait\"], {{timeout: 0.5, grace: 3}})\n\
         print($r.timed_out .. \" \" .. ($r.signal == 15) .. \" \" .. ($r.duration_ms < 4500))\n\
         print($r.duration_ms)\n",
    ), &ready, &[&marker, &installed])
    .await;
    let finished = marker.exists();
    let _ = std::fs::remove_file(&marker);
    let _ = std::fs::remove_file(&helper);
    let _ = std::fs::remove_file(&installed);
    let expected = if keep_leader {
        "true false true\n"
    } else {
        "true true true\n"
    };
    assert!(output.starts_with(expected), "full output: {output:?}");
    // Require both cooperative trap completion and a generous return bound
    // covering timeout + grace + reaping and pool bookkeeping.
    assert!(
        finished,
        "the stopped member never ran its SIGTERM trap; full output: {output:?}"
    );
}

/// Run only on a build worker in an exclusive checkout. The Mix driver
/// mutates the signal sequence, rebuilds, checks the expected failures,
/// and restores the source even when a control fails.
#[test]
#[ignore = "requires MIX_PROCESS_LIFETIME_NEGATIVE=1 and an exclusive build-worker checkout"]
fn process_lifetime_negative_controls() {
    assert_eq!(
        std::env::var("MIX_PROCESS_LIFETIME_NEGATIVE").as_deref(),
        Ok("1"),
        "negative controls require explicit opt-in on a build worker"
    );
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output =
        std::process::Command::new(test_binaries::binary("mix", env!("CARGO_MANIFEST_DIR")))
            .arg("libraries/mix/tests/process_lifetime_negative.mix")
            .current_dir(root)
            .output()
            .expect("launch installed Mix negative-control driver");
    print!("{}", String::from_utf8_lossy(&output.stdout));
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "negative-control driver failed");
}

#[cfg(test)]
#[path = "../../../tests/lib/binaries.rs"]
mod test_binaries;
