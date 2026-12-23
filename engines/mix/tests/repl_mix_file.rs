// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The REPL's `mix` dispatcher shares meta names with the one-shot CLI, then
//! falls back to a script file. Exercise the real process boundary: this is
//! where clean scope, positional argv, stdout/stderr routing, and meta-name
//! precedence meet.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
fn temp_dir(label: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("mix-repl-{label}-"))
        .tempdir()
        .expect("create temporary test directory")
}

fn run_repl(cwd: &Path, input: &str) -> Output {
    let home = cwd.join("home");
    fs::create_dir(&home).expect("create isolated HOME");

    let mut child = Command::new(env!("CARGO_BIN_EXE_mix"))
        .arg("-i")
        .current_dir(cwd)
        .env("HOME", &home)
        .env("MIX_STATS", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn Mix REPL");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(input.as_bytes())
        .expect("write REPL input");
    child.wait_with_output().expect("wait for Mix REPL")
}

fn output_text(output: &Output) -> (String, String) {
    assert!(
        output.status.success(),
        "REPL exited {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn trailing_concat_drives_the_real_repl_accumulator() {
    let dir = temp_dir("concat-continuation");
    let input = "$s = \"left\" ..\n\"right\"\nprint($s)\n";

    let (stdout, stderr) = output_text(&run_repl(dir.path(), input));
    assert!(stdout.contains("leftright"), "stdout:\n{stdout}");
    assert!(
        !stderr.contains("Parse error"),
        "the first line must retain the REPL buffer, not error:\n{stderr}"
    );
}

#[test]
fn mix_file_runs_with_positionals_and_returns_to_repl() {
    let dir = temp_dir("file");
    let script = dir.path().join("hello.mix");
    fs::write(&script, "print(\"ran: \" .. $1)\n").expect("write script");
    let input = format!(
        "mix {} alpha\nprint(\"repl survived\")\n",
        script.to_string_lossy()
    );

    let (stdout, stderr) = output_text(&run_repl(dir.path(), &input));
    assert!(stdout.contains("ran: alpha"), "stdout:\n{stdout}");
    assert!(stdout.contains("repl survived"), "stdout:\n{stdout}");
    assert!(!stdout.contains("mix meta-commands:"), "stdout:\n{stdout}");
    assert!(stderr.is_empty(), "stderr:\n{stderr}");
}

#[test]
fn meta_name_wins_over_same_named_file_in_cwd() {
    let dir = temp_dir("precedence");
    fs::write(dir.path().join("status"), "print(\"wrong script\")\n")
        .expect("write shadowed script");

    let (stdout, stderr) = output_text(&run_repl(dir.path(), "mix status\n"));
    assert!(
        stdout.contains(&format!("mix {}", mix_shell::COMPONENT_VERSION)),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("pid:"), "stdout:\n{stdout}");
    assert!(!stdout.contains("wrong script"), "stdout:\n{stdout}");
    assert!(stderr.is_empty(), "stderr:\n{stderr}");
}

#[test]
fn unknown_non_file_names_token_then_shows_help() {
    let dir = temp_dir("unknown");

    let (stdout, stderr) = output_text(&run_repl(dir.path(), "mix not-a-command\n"));
    assert!(stdout.contains("mix meta-commands:"), "stdout:\n{stdout}");
    assert!(
        stderr.contains("mix: unknown meta-command 'not-a-command' (and no such file)"),
        "stderr:\n{stderr}"
    );
}

#[test]
fn non_zero_script_status_is_reported_and_repl_survives() {
    let dir = temp_dir("non-zero");
    let script = dir.path().join("fail.mix");
    fs::write(&script, "exit(7)\n").expect("write failing script");
    let good = dir.path().join("good.mix");
    fs::write(&good, "print(1)\n").expect("write passing script");
    let input = format!(
        "mix {}\nprint(\"after failure\")\nprint(\"status=${{status}}\")\n\
         mix {}\nprint(\"then=${{status}}\")\n",
        script.to_string_lossy(),
        good.to_string_lossy()
    );

    let (stdout, stderr) = output_text(&run_repl(dir.path(), &input));
    assert!(stdout.contains("after failure"), "stdout:\n{stdout}");
    assert!(
        stderr.contains("exited with exit status: 7"),
        "stderr:\n{stderr}"
    );
    assert!(stdout.contains("status=7"), "stdout:\n{stdout}");
    assert!(stdout.contains("then=0"), "stdout:\n{stdout}");
}

/// A line that opens with a flag is the `mix` command line, not a
/// meta-command: it used to print the general help and run nothing.
#[test]
fn a_leading_flag_runs_the_command_line_and_sets_status() {
    let dir = temp_dir("flags");
    let input = "mix -c 'print(6 * 7)'\n\
                 print(\"first=${status}\")\n\
                 mix --no-lint -c 'print(8 * 8); exit(5)'\n\
                 print(\"second=${status}\")\n\
                 mix --help\n\
                 print(\"third=${status}\")\n\
                 mix --bogus\n\
                 print(\"fourth=${status}\")\n\
                 mix --version\n\
                 print(\"fifth=${status}\")\n";

    let (stdout, stderr) = output_text(&run_repl(dir.path(), input));
    for want in [
        "42", "first=0", "64", "second=5", "third=0", "fourth=1", "fifth=0",
    ] {
        assert!(stdout.contains(want), "no {want:?} in stdout:\n{stdout}");
    }
    assert!(!stdout.contains("mix meta-commands:"), "stdout:\n{stdout}");
    assert!(
        stderr.contains("mix: unknown option '--bogus'"),
        "stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("unknown meta-command"),
        "stderr:\n{stderr}"
    );
}
