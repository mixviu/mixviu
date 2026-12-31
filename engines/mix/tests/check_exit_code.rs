// SPDX-License-Identifier: MIT OR Apache-2.0
//! `mix check` is a gate: its exit code says whether every file parses.

use std::process::{Command, Output};

/// `mix check`, without the prelude and the settings of whoever runs the test.
fn mix_check(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mix"));
    command
        .arg("check")
        .args(args)
        .env("HOME", "/nonexistent")
        .env("MIX_STATS", "off")
        .env_remove("MIX_ROOT")
        .env_remove("MIX_ETC")
        .env_remove("MIX_ENGINE_HANDOFF");
    command
}

fn check(args: &[&str]) -> Output {
    mix_check(args).output().expect("run mix check")
}

#[test]
fn the_exit_code_says_whether_every_file_parses() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
    let (good, bad, missing) = (path("good.mix"), path("bad.mix"), path("missing.mix"));
    std::fs::write(&good, "print(1)\n").unwrap();
    std::fs::write(&bad, "if 1 ==\n").unwrap();

    let out = check(&[&good]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("OK: {good}\n"),
        "checked, not run"
    );

    for args in [vec![bad.as_str()], vec![missing.as_str()], vec![]] {
        let out = check(&args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty() && !out.stderr.is_empty(), "{args:?}");
    }

    // A bad file counts wherever it stands, and the others are still checked.
    for args in [[&bad, &good], [&good, &bad]] {
        let out = check(&[args[0], args[1]]);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("good.mix"));
        assert!(String::from_utf8_lossy(&out.stderr).contains("bad.mix: Parse error"));
    }

    let (second, unclosed) = (path("second.mix"), path("unclosed.mix"));
    std::fs::write(&second, "print(2)\n").unwrap();
    std::fs::write(&unclosed, "print(\"a)\n").unwrap();
    let out = check(&[&good, &second]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("OK: {good}\nOK: {second}\n")
    );
    // This one never gets as far as the parser.
    assert_eq!(check(&[&unclosed]).status.code(), Some(1));
}

#[test]
fn a_warning_that_nobody_reads_does_not_end_the_check() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.mix");
    std::fs::write(&old, "loop\n  break\ndone\n").unwrap();
    let old = old.to_str().unwrap();
    let warned = check(&[old]);
    assert!(
        String::from_utf8_lossy(&warned.stderr).contains("deprecated"),
        "the file must give a warning, or this test shows nothing"
    );

    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = mix_check(&[old, old])
        .stdout(std::process::Stdio::piped())
        .stderr(writer)
        .spawn()
        .expect("run mix check")
        .wait_with_output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("OK: {old}\nOK: {old}\n")
    );
}
