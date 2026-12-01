// SPDX-License-Identifier: MIT OR Apache-2.0
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_settingsd"))
}

#[test]
fn status_usage_errors_exit_one() {
    for args in [
        vec![],
        vec!["statuz"],
        vec!["status"],
        vec!["status", "--instance", "example", "--jsno"],
        vec!["status", "--instance"],
        vec!["init"],
        vec!["seed"],
        vec!["serve"],
        vec!["migrate"],
        vec!["downgrade"],
        vec!["retire"],
        vec!["rebind"],
    ] {
        let output = binary().args(&args).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "usage error must exit 1: {args:?}: {output:?}"
        );
        assert!(!output.stderr.is_empty());
        assert!(output.stdout.is_empty());
    }
    for args in [vec!["--help"], vec!["status", "--help"], vec!["--version"]] {
        assert!(binary().args(args).output().unwrap().status.success());
    }
}

#[test]
fn status_root_errors_and_closed_pipe_exit_one() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mtime = std::fs::metadata(root).unwrap().modified().unwrap();
    let run = |path: &std::path::Path| {
        let mut command = binary();
        command
            .args(["status", "--instance", "example", "--json", "--root"])
            .arg(path);
        command
    };
    let absent = root.join("absent");
    let output = run(&absent).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot access profile root"));
    assert!(!absent.exists());
    let output = run(root).output().unwrap();
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["verdict"], "missing");
    let (reader, writer) = UnixStream::pair().unwrap();
    drop(reader);
    let output = run(root)
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "closed output must exit 1: {output:?}"
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("panicked"));
    let (reader, writer) = UnixStream::pair().unwrap();
    drop(reader);
    let output = binary()
        .arg("--help")
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "failed help write: {output:?}"
    );
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
    assert_eq!(std::fs::metadata(root).unwrap().modified().unwrap(), mtime);
}
