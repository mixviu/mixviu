// SPDX-License-Identifier: MIT OR Apache-2.0
#[test]
fn unreachable_broker_has_distinct_exit_status() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("node.conf.mix"), "{}").unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_maild"))
        .args(["account", "verify", "alice@example.com", "--stdin"])
        .env("MIX_BUS_SOCKET", tmp.path().join("missing.sock"))
        .env("MIX_RUN", tmp.path().join("run"))
        .env("MIX_NODE_CONFIG", tmp.path().join("node.conf.mix"))
        .env_remove("MIX_SESSION_FD")
        .env_remove("MIX_NODED_URL")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(69),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
