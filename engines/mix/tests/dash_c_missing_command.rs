// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `mix -c` with a missing bareword command must report command-not-found.
//!
//! A bare word that is not on PATH fell to the classifier's last resort,
//! where it parses as a Mix String literal — and a discarded literal prints
//! nothing and exits 0. So `mix -c 'nosuchcmd'`, `mix -c 'nosuchcmd --x'`
//! (`--x` opens a Mix comment), `mix -c 'nosuchcmd --x foo'` and
//! `mix -c 'nosuchcmd | head -1'` (PipeToExternal feeds the string's text
//! to `head`) all reported success for a command that does not exist: the
//! silent false-green shape, where a script that never ran looks exactly
//! like one that ran and did nothing. `nosuchcmd foo` already answered
//! 127 — two adjacent barewords fail the Mix parse and hit the
//! command-like tie-break — so the answer existed; the one-word and
//! option shapes just did not reach it.
//!
//! The fix routes a pipeline of simple commands over an unfound bareword
//! head to the shell path, so the stage-0 spawn failure names the command
//! on stderr and exits 127 with nothing on stdout. Both directions are
//! pinned here: the bug rows must report 127, and every Mix reading that
//! must survive — `nil`, builtins, subtraction, calls, refusals, script
//! files, `mix -` — is pinned unchanged.
//!
//! Round 2 extends the same disease to real command lines: when the head
//! is followed by `--` with a letter or digit glued to it, the Mix reading
//! is a discarded String and a comment that swallows the REST of the line,
//! so `nosuchcmd --check src/main.rs`, `nosuchcmd --x 2>&1 | tail -5`,
//! `nosuchcmd --x && echo done` and `nosuchcmd --x > out.txt` all exited
//! 0 in silence. That shape is a command whatever follows; a space after
//! `--` (`nosuchcmd -- some words`) is how a person writes a Mix comment
//! and stays Mix.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn temp_dir(label: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("mix-dash-c-{label}-"))
        .tempdir()
        .expect("create temporary test directory")
}

fn isolated_home(dir: &Path) -> std::path::PathBuf {
    let home = dir.join("home");
    fs::create_dir_all(&home).expect("create isolated HOME");
    home
}

fn install_command(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}")).expect("write test command");
    let mut permissions = fs::metadata(&path)
        .expect("stat test command")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("make test command executable");
}

/// `mix -c` with PATH isolated to `dir`: nothing outside the test's own
/// stubs can be found, so a missing head is missing unambiguously.
fn run_c(dir: &Path, line: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mix"))
        .args(["-c", line])
        .env("MIX_STATS", "off")
        .env_remove("MIXRC")
        .env("HOME", isolated_home(dir))
        .env("PATH", dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run mix -c")
}

/// `mix -c` with the inherited PATH: for the shapes that must still run a
/// real `sh -c` (Mix's PipeToExternal resolves `sh` through PATH).
fn run_c_with_system_path(dir: &Path, line: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mix"))
        .args(["-c", line])
        .env("MIX_STATS", "off")
        .env_remove("MIXRC")
        .env("HOME", isolated_home(dir))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run mix -c")
}

fn missing(out: &Output, line: &str, name: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(127),
        "line: {line}\nstderr:\n{stderr}"
    );
    assert!(
        out.stdout.is_empty(),
        "line: {line}\nstdout must be empty, got: {:?}",
        out.stdout
    );
    assert!(
        stderr.contains(&format!("{name}: No such file or directory")),
        "line: {line}\nstderr:\n{stderr}"
    );
}

/// The bug rows: a missing bareword — alone, with options, with arguments,
/// and piped — must name the command and exit 127. The `head`/`wc` stubs
/// print a marker if they ever run: stage 0's spawn failure must win
/// before any downstream stage speaks, so stdout stays empty.
#[test]
fn missing_bareword_commands_report_command_not_found() {
    let dir = temp_dir("bare");
    install_command(
        dir.path(),
        "head",
        "IFS= read -r line && printf 'HEAD-STUB %s\\n' \"$line\"",
    );
    install_command(dir.path(), "wc", "printf 'WC-STUB\\n'");

    for line in [
        "nosuchcmd",
        "nosuchcmd --x",
        "nosuchcmd --x foo",
        "nosuchcmd -1",
        "nosuchcmd | head -1",
        "nosuchcmd|head -1",
        "nosuchcmd| head -1",
        "nosuchcmd | \"head\" a/b -",
        "nosuchcmd | head -1 | wc -l",
    ] {
        missing(&run_c(dir.path(), line), line, "nosuchcmd");
    }
}

/// The REPL shares the classifier: a missing bareword must report the
/// spawn failure and keep the session alive, not echo the string value.
#[test]
fn repl_missing_bareword_reports_not_echoes() {
    let dir = temp_dir("repl");
    let mut child = Command::new(env!("CARGO_BIN_EXE_mix"))
        .arg("-i")
        .env("HOME", isolated_home(dir.path()))
        .env("MIX_STATS", "off")
        .env_remove("MIXRC")
        .env("PATH", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn Mix REPL");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(b"nosuchcmd\nprint(\"ok\")\n")
        .expect("write REPL input");
    let out = child.wait_with_output().expect("wait for Mix REPL");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}");
    assert!(stdout.contains("ok"), "stdout:\n{stdout}");
    assert!(
        stderr.contains("nosuchcmd: No such file or directory"),
        "stderr:\n{stderr}"
    );
    // The old reading echoed the bareword's string value on stdout.
    assert!(!stdout.contains("nosuchcmd"), "stdout:\n{stdout}");
}

/// Retention: shapes that already answered 127 through the failed-parse
/// tie-break keep answering it — the guard must not regress them.
#[test]
fn already_reported_shapes_keep_reporting_127() {
    let dir = temp_dir("retained");
    for (line, name) in [
        ("nosuchcmd foo", "nosuchcmd"),
        ("nosuchcmd \"a b\"", "nosuchcmd"),
        ("nosuchcmd > /dev/null", "nosuchcmd"),
        ("and", "and"),
    ] {
        missing(&run_c(dir.path(), line), line, name);
    }
}

/// Retention: a command that IS found still runs, options and all.
#[test]
fn found_commands_still_run() {
    let dir = temp_dir("found");
    install_command(dir.path(), "zqxcmd", "printf 'ran zqxcmd %s\\n' \"$1\"");
    install_command(
        dir.path(),
        "head",
        "IFS= read -r line && printf '%s\\n' \"$line\"",
    );

    let out = run_c(dir.path(), "zqxcmd --x");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ran zqxcmd --x\n");

    let out = run_c(dir.path(), "zqxcmd --x | head -1");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ran zqxcmd --x\n");
}

/// Retention: Mix code under `-c` keeps running exactly as before — the
/// guard only moves lines whose Mix reading silently discards them.
#[test]
fn mix_code_still_runs() {
    let dir = temp_dir("mix");
    for (line, expected) in [
        ("print(1)", "1\n"),
        ("$x = 5; print($x)", "5\n"),
        ("1 + 2", ""),
        ("'quoted text'", ""),
        ("for $x in [1] print($x) end", "1\n"),
        ("nil", ""),
        ("upper", ""),
    ] {
        let out = run_c(dir.path(), line);
        assert_eq!(out.status.code(), Some(0), "line: {line}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected,
            "line: {line}"
        );
    }
}

/// Retention: Mix runtime errors still surface as runtime errors.
#[test]
fn mix_runtime_errors_still_surface() {
    let dir = temp_dir("runtime");

    let out = run_c(dir.path(), "foo(1)");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("undefined function 'foo'"));

    let out = run_c(dir.path(), "a - b");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot use 'a' as number"));
}

/// A missing program is a failure to `&&` and `||`. As a Mix text it counted
/// as true: `nosuchcmd && print(1)` printed 1, `nosuchcmd || print(1)` did
/// nothing, and both exited 0.
#[test]
fn a_missing_program_fails_its_chain() {
    let dir = temp_dir("chain-missing");
    install_command(dir.path(), "zqxnext", "printf 'NEXT %s\\n' \"$1\"");

    for line in [
        "nosuchcmd && print(1)",
        "nosuchcmd&&print(1)",
        "nosuchcmd -x && print(1)",
        "nosuchcmd \"a && b\" && print(1)",
        "nosuchcmd || print(1)",
        "nosuchcmd && nosuchother",
        "nosuchcmd && zqxnext a",
        "nosuchcmd && \"a\nb\"",
        "nosuchcmd || \"a\nb\"",
    ] {
        missing(&run_c(dir.path(), line), line, "nosuchcmd");
    }

    // The shell path has no chain over a line end yet: refused, nothing runs.
    for line in [
        "nosuchcmd &&\nprint(1)",
        "nosuchcmd ||\nprint(1)",
        "nosuchcmd --x &&\nprint(1)",
    ] {
        let out = run_c(dir.path(), line);
        assert_eq!(out.status.code(), Some(1), "line: {line}");
        assert!(out.stdout.is_empty(), "line: {line}");
        assert!(!out.stderr.is_empty(), "line: {line}");
    }

    // `||` runs what follows, and the chain takes its exit code.
    for (line, expected) in [
        ("nosuchcmd || zqxnext b", "NEXT b\n"),
        ("nosuchcmd && zqxnext a || zqxnext b", "NEXT b\n"),
    ] {
        let out = run_c(dir.path(), line);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "line: {line}\n{stderr}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{line}");
        assert!(
            stderr.contains("nosuchcmd: No such file or directory"),
            "line: {line}\n{stderr}"
        );
    }
}

/// Retention: a chain whose head is Mix code stays Mix, and the typed
/// refusals fire before any classification outcome runs.
#[test]
fn mix_chains_and_refusals_unchanged() {
    let dir = temp_dir("chains");

    for (line, expected) in [
        ("print(1) && print(2)", "1\n2\n"),
        ("\"text\" && print(1)", "1\n"),
        ("upper && print(1)", "1\n"),
        // `||` looks at the last exit code, not at the value.
        ("nil || print(1)", ""),
        ("$x = 1; $x == 1 && print(1)", "1\n"),
    ] {
        let out = run_c(dir.path(), line);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "line: {line}\n{stderr}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{line}");
    }

    let out = run_c(dir.path(), "x = 1");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("write `$x = 1`"));

    let out = run_c(dir.path(), "nosuchcmd $?");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("is bash syntax"));
}

/// Retention: a bare word in a SCRIPT FILE or on `mix -` stdin is Mix
/// source text, not a command — the change is `-c` (and the REPL, which
/// shares the classifier) only.
#[test]
fn script_files_and_stdin_keep_the_text_reading() {
    let dir = temp_dir("script");

    let script = dir.path().join("bare.mix");
    fs::write(&script, "nosuchcmd\n").expect("write script");
    let out = Command::new(env!("CARGO_BIN_EXE_mix"))
        .arg(&script)
        .env("MIX_STATS", "off")
        .env_remove("MIXRC")
        .env("HOME", isolated_home(dir.path()))
        .env("PATH", dir.path())
        .output()
        .expect("run mix script");
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
    assert!(out.stderr.is_empty());

    let mut child = Command::new(env!("CARGO_BIN_EXE_mix"))
        .arg("-")
        .env("MIX_STATS", "off")
        .env_remove("MIXRC")
        .env("HOME", isolated_home(dir.path()))
        .env("PATH", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mix -");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(b"nosuchcmd\n")
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait for mix -");
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
    assert!(out.stderr.is_empty());
}

/// Retention: a legitimate Mix pipe still pipes — `print` is a keyword, so
/// the guard never sees this shape, and the piped text reaches `head`.
#[test]
fn legitimate_mix_pipes_still_pipe() {
    let dir = temp_dir("pipe");
    let out = run_c_with_system_path(dir.path(), "print(\"x\") | head -1");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "x\n");
}

/// Round 2: the glued `--option` shape. A missing bareword head followed by
/// `--` with a letter or digit glued to it is a command whatever follows —
/// paths, redirects, chains, globs, quotes — because the Mix reading is a
/// discarded String and a comment that swallows the rest of the line, so
/// nothing useful is lost. The `tail` stub prints a marker if it ever runs:
/// stage 0's spawn failure must win before any downstream stage speaks.
#[test]
fn long_option_shapes_report_command_not_found() {
    let dir = temp_dir("longopt");
    install_command(dir.path(), "tail", "printf 'TAIL-STUB\\n'");

    for line in [
        "nosuchcmd --check src/main.rs",
        "nosuchcmd --x 2>&1",
        "nosuchcmd --x 2>&1 | tail -5",
        "nosuchcmd --x && echo done",
        "nosuchcmd --file=a.b c.d",
        "nosuchcmd --x \"$HOME\"",
        "nosuchcmd --x *.rs",
    ] {
        missing(&run_c(dir.path(), line), line, "nosuchcmd");
    }
}

/// Round 2: `nosuchcmd --x > out.txt` must not leave a file that looks
/// like a result. The redirect target is opened before the spawn, so
/// `out.txt` is created and left EMPTY — exactly what bash does with the
/// same line — and the spawn failure still reports 127 with the command
/// named. An empty file carries no result; the exit code tells the truth.
#[test]
fn long_option_redirect_file_stays_empty() {
    let dir = temp_dir("longopt-redirect");
    let line = "nosuchcmd --x > out.txt";
    let out = Command::new(env!("CARGO_BIN_EXE_mix"))
        .args(["-c", line])
        .env("MIX_STATS", "off")
        .env_remove("MIXRC")
        .env("HOME", isolated_home(dir.path()))
        .env("PATH", dir.path())
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run mix -c");
    missing(&out, line, "nosuchcmd");
    let meta = fs::metadata(dir.path().join("out.txt"))
        .expect("out.txt exists: the redirect opens it before the spawn fails");
    assert_eq!(
        meta.len(),
        0,
        "out.txt must be empty — created-but-empty is not a result"
    );
}

/// The rule's carve-out: a space after `--` is how a person writes a Mix
/// comment, so `nosuchcmd -- some words` stays Mix — discarded text, exit
/// 0, nothing on either stream. A trailing `--` (no words after it) keeps
/// the command reading the simple-command scanner gave it.
#[test]
fn spaced_dash_dash_stays_mix_trailing_is_a_command() {
    let dir = temp_dir("dashdash");
    let line = "nosuchcmd -- some words";
    let out = run_c(dir.path(), line);
    assert_eq!(
        out.status.code(),
        Some(0),
        "line: {line}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.is_empty(),
        "line: {line}\nstdout: {:?}",
        out.stdout
    );
    assert!(
        out.stderr.is_empty(),
        "line: {line}\nstderr: {:?}",
        out.stderr
    );

    missing(
        &run_c(dir.path(), "nosuchcmd --"),
        "nosuchcmd --",
        "nosuchcmd",
    );
}

/// Retention: an unquoted newline is a `;` in the shell parser, so a
/// multi-line `-c` line over a bareword head is a shell command LIST —
/// the semicolon-list guard routes it before the glued-`--option` rule
/// is consulted, and round 2 changes nothing here. Every piece is
/// attempted and fails at spawn: the first names the command, `print(1)`
/// is never run as Mix, and stdout stays empty.
#[test]
fn multiline_program_with_option_first_line_is_a_shell_list() {
    let dir = temp_dir("multiline");
    let out = run_c(dir.path(), "nosuchcmd --x\nprint(1)");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(127), "stderr:\n{stderr}");
    assert!(
        stderr.contains("nosuchcmd: No such file or directory"),
        "stderr:\n{stderr}"
    );
    assert!(
        out.stdout.is_empty(),
        "stdout must be empty, got: {:?}",
        out.stdout
    );
}

/// Retention: the shapes that already answered 127 before round 2 keep
/// answering it — the new rule must not regress them.
#[test]
fn round_two_retained_shapes_keep_reporting_127() {
    let dir = temp_dir("retained2");
    for (line, name) in [
        ("nosuchcmd src/main.rs", "nosuchcmd"),
        ("nosuchcmd -v src/main.rs", "nosuchcmd"),
        ("nosuchcmd 2>&1", "nosuchcmd"),
        ("cd /tmp && nosuchcmd --x", "nosuchcmd"),
    ] {
        missing(&run_c(dir.path(), line), line, name);
    }

    // `echo a; nosuchcmd --x b/c` needs a real `echo`: run with the
    // inherited PATH. The first piece prints, the second reports 127.
    let line = "echo a; nosuchcmd --x b/c";
    let out = run_c_with_system_path(dir.path(), line);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(127),
        "line: {line}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert_eq!(stdout, "a\n", "line: {line}\nstdout:\n{stdout}");
    assert!(
        stderr.contains("nosuchcmd: No such file or directory"),
        "line: {line}\nstderr:\n{stderr}"
    );
}
