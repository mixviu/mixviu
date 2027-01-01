// SPDX-License-Identifier: MIT OR Apache-2.0
//! Process-level oracles. Unsafe below is confined to fixture setup in
//! isolated processes and a signal-zero probe of an isolated process group.
#![cfg(target_os = "linux")]
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Output, Stdio};

const MIX: &str = env!("CARGO_BIN_EXE_mix");

fn run(source: &str) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("probe.mix");
    std::fs::write(&script, source).unwrap();
    Command::new(MIX)
        .arg("--no-prelude")
        .arg(script)
        .env("MIX_STATS", "off")
        .output()
        .unwrap()
}

fn text(out: &Output) -> String {
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn shell_command(source: &str) -> Command {
    let mut command = Command::new(MIX);
    command
        .args(["--no-prelude", "-c", source])
        .env("MIX_STATS", "off");
    command
}

#[test]
fn shell_exec_accepts_path_lookup_absolute_path_and_no_command() {
    for source in ["exec true", "exec /usr/bin/true", "exec"] {
        let child = Command::new(MIX)
            .args(["-c", source])
            .env("MIX_STATS", "off")
            .env("PATH", "/usr/bin")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pgid = i32::try_from(child.id()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{source}: {out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
        // SAFETY: signal 0 only probes the process group; it sends no signal.
        assert_eq!(
            unsafe { libc::kill(-pgid, 0) },
            -1,
            "{source}: group still exists"
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }
}

#[test]
fn shell_exec_preserves_pid_argv_and_proxy_stdio() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("proxy.mix"),
        "eprint(json_encode([pid(), args()]))\nwrite_stdout(read_stdin_bytes())\n",
    )
    .unwrap();
    for name in ["a.proxy-arg", "b.proxy-arg"] {
        std::fs::write(dir.path().join(name), "").unwrap();
    }
    let mut child = shell_command(
        r#"exec "$PROXY_FIXTURE" --no-prelude ./proxy.mix "" "two words" '$HOME' '*.proxy-arg' *.proxy-arg ";" "$PROXY_WORD""#,
    )
    .env("PROXY_FIXTURE", MIX)
    .env("PROXY_WORD", "expanded word")
    .current_dir(dir.path())
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let pid = child.id();
    let bytes = b"SSH-2.0-proxy\r\n\0\xff\xfe";
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, bytes);
    let identity: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        identity,
        serde_json::json!([
            pid,
            [
                "",
                "two words",
                "$HOME",
                "*.proxy-arg",
                "a.proxy-arg",
                "b.proxy-arg",
                ";",
                "expanded word"
            ]
        ])
    );
}

#[test]
fn shell_exec_reports_missing_and_non_executable_targets() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("denied"), "target").unwrap();
    std::fs::set_permissions(
        dir.path().join("denied"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    for (target, status, reason) in [
        ("missing-proxy", 127, "No such file or directory"),
        ("denied", 126, "Permission denied"),
    ] {
        let out = shell_command(&format!("exec {target}"))
            .env("PATH", dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(status), "{stderr}");
        assert!(
            stderr.contains(target) && stderr.contains(reason),
            "{stderr}"
        );
    }
}

#[test]
fn shell_exec_refuses_unsupported_plumbing() {
    let dir = tempfile::tempdir().unwrap();
    for (source, reason) in [
        ("exec>out", "redirect the target"),
        ("exec true | cat", "pipelines"),
        ("printf ignored | exec true", "pipelines"),
        ("exec true &", "background jobs"),
        ("exec true && printf ignored", "command lists"),
        ("exec true; printf ignored", "command lists"),
        ("printf ignored; exec true", "command lists"),
    ] {
        let out = shell_command(source)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{source}: {out:?}");
        assert!(out.stdout.is_empty(), "{source}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(reason),
            "{source}: {out:?}"
        );
    }
    assert!(!dir.path().join("out").exists());
}

fn fixture_command(mode: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "fixture", "--nocapture"])
        .env("EXEC_FIXTURE", mode)
        .env("MIX_STATS", "off");
    cmd
}

#[test]
fn fixture() {
    let Ok(mode) = std::env::var("EXEC_FIXTURE") else {
        return;
    };
    if mode == "target" {
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
        let fields: Vec<_> = stat
            .rsplit_once(") ")
            .unwrap()
            .1
            .split_whitespace()
            .collect();
        println!("IDENTITY={} PGID={}", std::process::id(), fields[2]);
        println!("CWD={}", std::env::current_dir().unwrap().display());
        let entries: Vec<_> = std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        let mut fds: Vec<_> = entries
            .iter()
            .filter(|p| std::fs::read_link(p).is_ok())
            .map(|p| {
                p.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .parse::<i32>()
                    .unwrap()
            })
            .collect();
        fds.sort();
        println!("FDS={fds:?}");
        eprintln!("TARGET_STDERR");
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input).unwrap();
        println!("INPUT={input}");
        std::process::exit(37);
    }
    // This helper is already a separate process. Establish a parent's ignored
    // signal and blocked mask before replacing it with the real mix binary.
    unsafe {
        assert_ne!(libc::signal(libc::SIGTTOU, libc::SIG_IGN), libc::SIG_ERR);
        let mut mask = std::mem::zeroed();
        assert_eq!(libc::sigemptyset(&mut mask), 0);
        assert_eq!(libc::sigaddset(&mut mask, libc::SIGUSR1), 0);
        assert_eq!(libc::sigaddset(&mut mask, libc::SIGTERM), 0);
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut()),
            0
        );
        if mode == "planted" {
            let file = std::fs::File::open("/dev/null").unwrap();
            assert_eq!(libc::dup2(file.as_raw_fd(), 200), 200);
        }
        if mode == "pending" {
            // A pending default-fatal signal makes even a temporary unmask
            // observable: entering block A kills us before any rollback.
            // Thread-directed: libtest's main thread has a different mask.
            assert_eq!(libc::raise(libc::SIGUSR1), 0);
        }
    }
    let source = std::env::var("EXEC_SOURCE").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fixture.mix");
    std::fs::write(&script, source).unwrap();
    panic!(
        "mix exec failed: {}",
        Command::new(MIX).arg("--no-prelude").arg(script).exec()
    );
}

#[test]
fn replacement_preserves_identity_stdio_exit_and_cwd_without_owned_fds() {
    let dir = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    for planted in [false, true] {
        let source = format!(
            r#"$lock = flock({lock:?})
$db = sqlopen({db:?}, "rwc")
sqlexec($db, "CREATE TABLE IF NOT EXISTS exec_probe (x INTEGER)")
sqlexec($db, "INSERT INTO exec_probe VALUES (1)")
$socket = tcp_listen("127.0.0.1", 0)
$timer = timer_once(60, "exec-fd-probe")
$child = spawn(["/usr/bin/true"], {{exit_event: true}})
while process_alive($child)
  sleep(0.001)
end
$pidfd = false
$timerfd = false
for $fd in glob("/proc/self/fd/*")
  try
    $link = read_link($fd)
    if $link == "anon_inode:[pidfd]" then; $pidfd = true; end
    if $link == "anon_inode:[timerfd]" then; $timerfd = true; end
  catch $e
  end
end
if not $pidfd or not $timerfd then; die("fd fixture missing pidfd/timerfd"); end
print("BEFORE")
$deadline = monotonic() + 5
while true
  try
    exec_argv([{exe:?}, "--exact", "fixture", "--nocapture"], {{cwd: {cwd:?}, env: {{EXEC_FIXTURE: "target"}}}})
  catch $e, $error
    if $error.code != "EXEC_REFUSED" or monotonic() > $deadline then; die($e); end
    sleep(0.001)
  end
end
die("RETURNED")"#,
            lock = dir.path().join("lock"),
            db = dir.path().join("probe.db"),
            cwd = dir.path()
        );
        let script = dir.path().join("identity.mix");
        std::fs::write(&script, &source).unwrap();
        let mut cmd = if planted {
            fixture_command("planted")
        } else {
            let mut c = Command::new(MIX);
            c.arg("--no-prelude").arg(&script);
            c
        };
        cmd.env("EXEC_SOURCE", &source)
            .env("MIX_STATS", "off")
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let pid = child.id();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"inherited input")
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(37), "{out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains(&format!("IDENTITY={pid} PGID={pid}")),
            "{stdout}"
        );
        assert!(stdout.contains("BEFORE\n"), "{stdout}");
        assert!(stdout.contains("INPUT=inherited input"), "{stdout}");
        assert!(
            stdout.contains(&format!("CWD={}", dir.path().display())),
            "{stdout}"
        );
        let expected = if planted {
            "FDS=[0, 1, 2, 200]"
        } else {
            "FDS=[0, 1, 2]"
        };
        assert!(stdout.contains(expected), "{stdout}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("TARGET_STDERR"));
    }
}

// The mask of blocked signals (`SigBlk`) belongs to a thread. `/proc/self/status`
// shows the first one, where libc blocks all that it can for a moment while it
// starts another. A script runs on a thread of its own, so it reads
// `/proc/thread-self/status`.
fn sigfield(status: &str, name: &str) -> u64 {
    u64::from_str_radix(
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .unwrap()
            .trim(),
        16,
    )
    .unwrap()
}

#[test]
fn target_signal_state_comes_from_real_exec_not_rust_startup() {
    let out = fixture_command("signals")
        .env(
            "EXEC_SOURCE",
            "exec_argv([\"/usr/bin/cat\", \"/proc/self/status\"])",
        )
        .output()
        .unwrap();
    let status = text(&out);
    let ignored = sigfield(&status, "SigIgn:");
    assert_ne!(ignored & (1 << (libc::SIGTTOU - 1)), 0);
    assert_eq!(ignored & (1 << (libc::SIGPIPE - 1)), 0);
    assert_eq!(sigfield(&status, "SigBlk:"), 0);
    assert_eq!(sigfield(&status, "SigCgt:"), 0);
}

#[test]
fn target_signal_and_path_env_options() {
    let out = run("exec_argv([\"/usr/bin/kill\", \"-TERM\", to_string(pid())])");
    assert_eq!(out.status.signal(), Some(libc::SIGTERM), "{out:?}");
    let out = run(
        "exec_argv([\"env\"], {clear_env: true, env: {PATH: \"/usr/bin\", SENTINEL: \"kept\"}})",
    );
    let stdout = text(&out);
    assert!(stdout.contains("SENTINEL=kept\n"), "{stdout}");
    assert!(!stdout.contains("MIX_STATS="));
}

#[test]
fn executable_text_without_shebang_matches_run_argv() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("plain-text");
    std::fs::write(&target, "/usr/bin/printf 'fallback parity\\n'\nexit 23\n").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    let direct = run(&format!("print(json_encode(run_argv([{target:?}])))"));
    let result: serde_json::Value = serde_json::from_str(text(&direct).trim()).unwrap();
    let replaced = run(&format!(
        "try; exec_argv([{target:?}]); catch $e; print($e); exit(126); end"
    ));
    if let Some(rc) = result["exit_code"].as_i64() {
        assert_eq!(replaced.status.code(), Some(rc as i32), "{replaced:?}");
        assert_eq!(
            String::from_utf8_lossy(&replaced.stdout),
            result["stdout"].as_str().unwrap()
        );
        assert_eq!(
            String::from_utf8_lossy(&replaced.stderr),
            result["stderr"].as_str().unwrap()
        );
    } else {
        assert!(
            result["error"].as_str().unwrap().contains("os error 8"),
            "{result}"
        );
        assert_eq!(replaced.status.code(), Some(126), "{replaced:?}");
        assert!(
            String::from_utf8_lossy(&replaced.stdout).contains("ENOEXEC"),
            "{replaced:?}"
        );
    }
}

#[test]
fn failures_restore_state_env_and_cwd_and_continue() {
    let dir = tempfile::tempdir().unwrap();
    let denied = dir.path().join("denied");
    std::fs::write(&denied, "not executable").unwrap();
    for (target, errno) in [
        ("/no/such/exec_argv", "ENOENT"),
        (denied.to_str().unwrap(), "EACCES"),
    ] {
        let source = format!(
            r#"$before = read_file("/proc/thread-self/status")
$cwd = cwd()
try
  exec_argv([{target:?}], {{cwd: {dir:?}, clear_env: true, env: {{EXEC_SENTINEL: "changed"}}}})
catch $e
  print($e)
end
print("CWD_SAME=" .. (cwd() == $cwd))
print("ENV_SAME=" .. (env("EXEC_SENTINEL") == ""))
write_file({before:?}, $before)
write_file({after:?}, read_file("/proc/thread-self/status"))
print("CONTINUED")"#,
            dir = dir.path(),
            before = dir.path().join("before"),
            after = dir.path().join("after")
        );
        let out = fixture_command("signals")
            .env("EXEC_SOURCE", source)
            .output()
            .unwrap();
        let stdout = text(&out);
        assert!(
            stdout.contains(errno)
                && stdout.contains("CONTINUED")
                && stdout.contains("CWD_SAME=true")
                && stdout.contains("ENV_SAME=true"),
            "{stdout}"
        );
        let before = std::fs::read_to_string(dir.path().join("before")).unwrap();
        let after = std::fs::read_to_string(dir.path().join("after")).unwrap();
        for field in ["SigIgn:", "SigBlk:", "SigCgt:"] {
            assert_eq!(sigfield(&before, field), sigfield(&after, field), "{field}");
        }
        assert_ne!(sigfield(&after, "SigIgn:") & (1 << (libc::SIGPIPE - 1)), 0);
    }
}

#[test]
fn failed_exec_restores_epipe_not_sigpipe_death() {
    let dir = tempfile::tempdir().unwrap();
    let denied = dir.path().join("denied");
    std::fs::write(&denied, "not executable").unwrap();
    for (index, target) in ["/no/such/exec_argv", denied.to_str().unwrap()]
        .iter()
        .enumerate()
    {
        let case = dir.path().join(index.to_string());
        std::fs::create_dir(&case).unwrap();
        let ready = case.join("ready");
        let go = case.join("go");
        let result = case.join("result");
        let source = format!(
            r#"try
  exec_argv([{target:?}], {{cwd: {case:?}}})
catch $e
  write_file({ready:?}, "ready")
end
while not exists({go:?})
  sleep(0.01)
end
try
  write_file("/proc/self/fd/1", "closed pipe")
catch $e
  write_file({result:?}, to_string($e))
end"#
        );
        let mut child = fixture_command("signals")
            .env("EXEC_SOURCE", source)
            .env("MIX_STATS", "off")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !ready.exists() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(child.stdout.take());
        std::fs::write(go, "go").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let error = std::fs::read_to_string(result).unwrap();
        assert!(
            error.contains("Broken pipe") || error.contains("os error 32"),
            "{error}"
        );
    }
}

#[test]
fn relative_executable_uses_requested_cwd_and_argv_is_literal() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/usr/bin/printf", dir.path().join("target")).unwrap();
    let out = run(&format!(
        r#"exec_argv(["./target", "%s\n", "$HOME", "*", "a b", ";"], {{cwd: {:?}}})"#,
        dir.path()
    ));
    assert_eq!(text(&out), "$HOME\n*\na b\n;\n");
}

#[test]
fn bad_cwd_fails_before_signal_changes() {
    let dir = tempfile::tempdir().unwrap();
    let before = dir.path().join("before");
    let after = dir.path().join("after");
    let first = dir.path().join("first");
    let source = format!(
        r#"write_file({first:?}, read_file("/proc/self/status"))
write_file({before:?}, read_file("/proc/thread-self/status"))
$cwd = cwd()
try
  exec_argv(["/usr/bin/true"], {{cwd: "/no/such/exec_argv/cwd"}})
catch $e
  print($e)
end
print("CWD_SAME=" .. (cwd() == $cwd))
write_file({after:?}, read_file("/proc/thread-self/status"))"#
    );
    let out = fixture_command("pending")
        .env("EXEC_SOURCE", source)
        .output()
        .unwrap();
    let stdout = text(&out);
    assert!(
        stdout.contains("ENOENT") && stdout.contains("CWD_SAME=true"),
        "{stdout}"
    );
    let before = std::fs::read_to_string(before).unwrap();
    let after = std::fs::read_to_string(after).unwrap();
    for field in ["SigIgn:", "SigBlk:", "SigCgt:"] {
        assert_eq!(sigfield(&before, field), sigfield(&after, field), "{field}");
    }
    let inherited = 1 << (libc::SIGUSR1 - 1) | 1 << (libc::SIGTERM - 1);
    assert_eq!(sigfield(&before, "SigBlk:") & inherited, inherited);
    // The fixture raised the signal on the thread that is mix's first now.
    let first = std::fs::read_to_string(first).unwrap();
    let pending = sigfield(&first, "SigPnd:") | sigfield(&first, "ShdPnd:");
    assert_ne!(
        pending & (1 << (libc::SIGUSR1 - 1)),
        0,
        "ordering oracle was not armed"
    );
}

#[test]
fn nul_fields_are_rejected_before_cwd_and_signal_changes() {
    for (call, field, code) in [
        (
            r#"exec_argv(["/usr/bin/tr\u{0}ue"], {cwd: "/no/such/exec-nul-cwd"})"#,
            "argv[0]",
            "TYPE_MISMATCH",
        ),
        (
            r#"exec_argv(["/usr/bin/true", "arg\u{0}value"], {cwd: "/no/such/exec-nul-cwd"})"#,
            "argv[1]",
            "TYPE_MISMATCH",
        ),
        (
            r#"exec_argv(["/usr/bin/true"], {env: {"BAD\u{0}KEY": "value"}, cwd: "/no/such/exec-nul-cwd"})"#,
            "env key",
            "OPTION_INVALID",
        ),
        (
            r#"exec_argv(["/usr/bin/true"], {env: {KEY: "bad\u{0}value"}, cwd: "/no/such/exec-nul-cwd"})"#,
            "KEY",
            "OPTION_INVALID",
        ),
        (
            r#"exec_argv(["/usr/bin/true"], {cwd: "bad\u{0}cwd"})"#,
            "cwd",
            "OPTION_INVALID",
        ),
    ] {
        let source = format!(
            "$cwd = cwd()\ntry\n  {call}\ncatch $e, $error\n  print($error.code .. \":\" .. $e)\nend\nprint(\"CWD_SAME=\" .. (cwd() == $cwd))\n"
        );
        let out = fixture_command("pending")
            .env("EXEC_SOURCE", source)
            .output()
            .unwrap();
        let stdout = text(&out);
        assert!(
            stdout.contains(code)
                && stdout.contains(field)
                && stdout.contains("NUL")
                && stdout.contains("CWD_SAME=true"),
            "{stdout}"
        );
        assert!(
            !stdout.contains("errno None")
                && !stdout.contains("Some(")
                && !stdout.contains("ENOENT"),
            "{stdout}"
        );
    }
}

#[test]
fn refuses_managed_children_handlers_and_unknown_options() {
    for source in [
        "$p = spawn([\"/usr/bin/sleep\", \"30\"], {exit_event: true}); exec_argv([\"/usr/bin/true\"])",
        "$p = spawn([\"/usr/bin/sleep\", \"30\"], {die_with_parent: true}); exec_argv([\"/usr/bin/true\"])",
        "on timer.tick; exec_argv([\"/usr/bin/true\"]); end; $t = timer_once(0.01, \"exec\"); sleep(0.2)",
    ] {
        let out = run(source);
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("exec_argv refused"),
            "{out:?}"
        );
    }
    for opts in [
        "{timeout: 1}",
        "{stdout: \"null\"}",
        "{env: {BAD: []}}",
        "{cwd: 2}",
        "{clear_env: 1}",
    ] {
        let out = run(&format!(
            "try; exec_argv([\"/usr/bin/true\"], {opts}); catch $e; print($e); end; print(\"continued\")"
        ));
        let stdout = text(&out);
        assert!(
            stdout.contains("exec_argv") && stdout.contains("continued"),
            "{stdout}"
        );
    }
}

#[test]
fn serve_init_refuses_replacement() {
    let mut broker = test_broker::Broker::start();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("node.conf.mix");
    std::fs::write(
        &config,
        format!("noded: {{ unix_socket: {:?} }}\n", broker.endpoint),
    )
    .unwrap();
    let script = dir.path().join("refuse.mix");
    std::fs::write(
        &script,
        "exec_argv([\"/usr/bin/true\"])\non probe.ping\n reply(0, \"pong\")\nend\n",
    )
    .unwrap();
    let out = Command::new(MIX)
        .arg("--no-prelude")
        .arg("--serve")
        .arg(script)
        .args(["--name", "exec-refusal"])
        .env("HOME", dir.path())
        .env("MIX_NODE_CONFIG", config)
        .env("MIX_ETC", dir.path())
        .env("MIX_STATS", "off")
        .env_remove("MIX_SESSION_FD")
        .env_remove("MIX_NODED_URL")
        .env_remove("MIX_BUS_SOCKET")
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("exec_argv refused: --serve"), "{stderr}");
    broker.stop();
}
