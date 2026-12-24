// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use std::process::Command;

#[test]
fn coverage_ignores_strings_and_comments_and_fails_closed() {
    let dir = tempfile::TempDir::new().expect("create temporary test directory");
    let scripts = dir.path().join("fixture");
    let state = dir.path().join("state");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("good.mix"),
        "-- len([1])\n$x = \"map($f, $xs)\"\nprint(length([1]))\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_mix"))
        .env_remove("MIX_STATS")
        .env("XDG_STATE_HOME", &state)
        .args(["stats", "coverage"])
        .arg(&scripts)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("length"));
    assert!(stdout.contains("Never-authored builtins:"));
    assert!(!state.join("mix/runs").exists(), "coverage records no run");

    std::fs::write(scripts.join("bad.mix"), "if true then\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_mix"))
        .env_remove("MIX_STATS")
        .env("XDG_STATE_HOME", &state)
        .args(["stats", "coverage"])
        .arg(&scripts)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Never-authored"));
}

#[cfg(unix)]
#[test]
fn coverage_follows_the_user_named_root_symlink_only() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::TempDir::new().expect("create temporary test directory");

    let real = dir.path().join("symlink-real");
    let link = dir.path().join("symlink-root");
    let state = dir.path().join("symlink-state");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("used.mix"), "print(length([1]))\n").unwrap();
    symlink(&real, &link).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_mix"))
        .env_remove("MIX_STATS")
        .env("XDG_STATE_HOME", &state)
        .args(["stats", "coverage"])
        .arg(&link)
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("1 .mix file(s)"));
    assert!(stdout.contains("length"));
}
