// SPDX-License-Identifier: MIT OR Apache-2.0
//! `mix check` is a gate: its exit code says whether every file parses.

use std::process::{Command, Output};

fn check(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mix"))
        .arg("check")
        .args(args)
        .output()
        .expect("run mix check")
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
}
