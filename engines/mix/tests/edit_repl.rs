// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `mix edit` at the interactive Mix prompt.
//!
//! The subcommand exists for a one-line edit **from a prompt**, and Mix
//! is a login shell here — so the REPL is the prompt it has to work at.
//! The one-shot CLI intercepts `edit` before `meta::dispatch`, which the
//! REPL never reaches; without its own REPL arm the command comes back
//! as `unknown meta-command 'edit'` and the file is untouched, which is
//! the silent no-op this whole subcommand exists to refuse.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn repl(script: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mix"))
        .arg("-i")
        .env("MIX_STATS", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mix -i");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    child.wait_with_output().expect("wait")
}

fn workdir(tag: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("mix-edit-repl-{tag}-"))
        .tempdir()
        .expect("create temporary test directory")
}

#[test]
fn the_repl_dispatches_edit_and_actually_writes() {
    let temp = workdir("ok");
    let dir = temp.path();
    let p = dir.join("f.txt");
    fs::write(&p, "alpha\n").unwrap();

    let out = repl(&format!(
        "mix edit {} alpha BETA\nprint($status)\nexit\n",
        p.display()
    ));
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        !stderr.contains("unknown meta-command"),
        "the REPL did not route `mix edit`: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&p).unwrap(),
        "BETA\n",
        "the REPL reported no error but wrote nothing"
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains('0'),
        "$status should be 0 after a successful edit"
    );
}

/// A refusal at the prompt must land in `$status`, not vanish — the
/// exit code is the whole reason `edit` bypasses `meta::dispatch`.
#[test]
fn a_refusal_in_the_repl_sets_status_and_leaves_the_file_alone() {
    let temp = workdir("refuse");
    let dir = temp.path();
    let p = dir.join("two.txt");
    fs::write(&p, "x = 1\ny = 0\nx = 1\n").unwrap();

    let out = repl(&format!(
        "mix edit {} 'x = 1' 'x = 2'\nprint($status)\nexit\n",
        p.display()
    ));
    assert_eq!(
        fs::read_to_string(&p).unwrap(),
        "x = 1\ny = 0\nx = 1\n",
        "an ambiguous needle must not write"
    );
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        stdout.contains('2'),
        "$status should be 2 after an ambiguous refusal; stdout: {stdout:?}"
    );
}

/// A loop typed one line at a time was refused at its first line, and its body
/// and its `end` then ran alone.
#[test]
fn a_loop_can_be_typed_over_several_lines() {
    let out = repl(
        "for $i in [5,6]\nprint(\"in=${i}\")\nend\n\
         for $i = 7 to 8\nif $i == 8 then\nprint(\"to=${i}\")\nend\nend\n\
         $n = 0\nwhile $n < 2\n$n = $n + 1\nprint(\"while=${n}\")\nend\n\
         try\nraise(\"X\", \"no\")\ncatch $e\nprint(\"caught\")\nend\nexit\n",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    for wanted in ["in=5", "in=6", "to=8", "while=1", "while=2", "caught"] {
        assert!(
            stdout.contains(wanted),
            "missing {wanted}; stdout: {stdout} stderr: {stderr}"
        );
    }
    assert!(!stdout.contains("to=7"), "stdout: {stdout}");
    assert!(!stderr.contains("error"), "stderr: {stderr}");
}

/// A line that ended inside a quote ran at once, and each further line of the
/// text then ran by itself: an `exit(0)` among them ended the shell.
#[test]
fn a_quoted_text_can_be_typed_over_several_lines() {
    let mix = env!("CARGO_BIN_EXE_mix");
    let out = repl(&format!(
        "echo 'one\n\ntwo'\n\
         echo \"three\nit's four\" && echo five\n\
         {mix} -c 'print(\"in=\" .. (40 + 2))\nexit(0)'\n\
         print(\"still here\")\nexit\n"
    ));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    for wanted in [
        "one\n\ntwo\n",
        "three\nit's four\n",
        "five",
        "in=42",
        "still here",
    ] {
        assert!(
            stdout.contains(wanted),
            "missing {wanted:?}; stdout: {stdout} stderr: {stderr}"
        );
    }
    assert!(!stderr.contains("No such file"), "stderr: {stderr}");

    // The input ends first: nothing of it may run.
    let out = repl("echo 'one\ntwo\n");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stdout.contains("one"), "stdout: {stdout}");
    assert!(stderr.contains("unexpected EOF"), "stderr: {stderr}");
}

/// The prompt never waits for messages, so a handler typed there could not
/// fire. Its body used to run line by line as programs.
#[test]
fn a_handler_typed_at_the_prompt_is_read_whole_and_refused() {
    let temp = workdir("handler");
    let file = temp.path().join("svc.mix");
    fs::write(
        &file,
        "on demo.ping\n  print(\"body\")\nend\nfn twice($x) return $x * 2 end\n",
    )
    .unwrap();
    for typed in [
        "on demo.ping\nprint(\"body\")\nend",
        "if true then\non demo.ping\nprint(\"body\")\nend\nend",
        "print(\"first\"); on demo.ping print(\"body\") end",
    ] {
        let out = repl(&format!("{typed}\nprint(\"next\")\nexit\n"));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            stderr
                .matches("on demo.ping: a handler never runs at the prompt")
                .count(),
            1,
            "{typed}: {stderr}"
        );
        assert!(stderr.contains("`mix FILE`"), "{typed}: {stderr}");
        assert!(!stderr.contains("No such file"), "{typed}: {stderr}");
        assert!(!stdout.contains("body"), "{typed}: {stdout}");
        assert!(stdout.contains("next"), "{typed}: {stdout}");
    }
    // A service file still loads, so that its functions can be tried.
    let out = repl(&format!(
        "source \"{}\"\nprint(twice(21))\nexit\n",
        file.display()
    ));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.contains("42"), "stdout: {stdout} stderr: {stderr}");
    assert!(!stderr.contains("a handler never runs"), "{stderr}");
}

/// `remote`, `lint`, `try` and `install` had the same gap as `edit`. The last
/// two are asked for help only, so nothing is installed. The general help the
/// prompt used to print for some of them leaves `$status` alone, so it is set
/// first: it changes only if the command ran.
#[test]
fn the_other_reserved_commands_are_dispatched_too() {
    let temp = workdir("reserved");
    let script = temp.path().join("bad.mix");
    fs::write(&script, "if true then\n").unwrap();
    for (line, status) in [
        (format!("mix lint {}", script.display()), Some("status=1")),
        // Not installed under this prefix, which is rc 1 by name.
        ("mix remote list".to_owned(), Some("status=1")),
        ("mix try --help".to_owned(), None),
        ("mix install --help".to_owned(), None),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_mix"))
            .arg("-i")
            .env("MIX_STATS", "off")
            .env("MIX_PREFIX", temp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn mix -i");
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(
                format!("$status = 77\n{line}\nprint(\"status=${{status}}\")\nexit\n").as_bytes(),
            )
            .expect("write script");
        let out = child.wait_with_output().expect("wait");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("unknown meta-command"),
            "the prompt did not route `{line}`: {stderr}"
        );
        assert!(
            stdout.contains("status=") && !stdout.contains("status=77"),
            "`{line}` should set $status; stdout: {stdout} stderr: {stderr}"
        );
        if let Some(status) = status {
            assert!(
                stdout.contains(status),
                "`{line}` should end with {status}; stdout: {stdout} stderr: {stderr}"
            );
        }
        if line.starts_with("mix remote") {
            assert!(
                stderr.contains("mix remote:") && stderr.contains("not installed"),
                "`{line}` should name what is missing: {stderr}"
            );
        }
    }
}
