// SPDX-License-Identifier: MIT OR Apache-2.0
#[path = "support/bus.rs"]
#[allow(dead_code)]
mod bus;

#[test]
fn private_broker_diagnoses_exit_and_retries_only_bind_conflicts() {
    let temp = tempfile::TempDir::new().expect("create temporary test directory");
    let root = temp.path();
    let output = std::process::Command::new(
        test_binaries::binary("mix", env!("CARGO_MANIFEST_DIR")).into_os_string(),
    )
    .arg(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/support/broker-startup.mix"
    ))
    .arg(&root)
    .arg(bus::binary("noded"))
    .output()
    .unwrap();
    assert!(output.status.success(), "{output:?}");
}

use bus::test_binaries;
