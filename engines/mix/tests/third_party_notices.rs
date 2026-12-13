// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Release closure checks need Cargo metadata and the fetched platform crates.
//! Run under ci/test_pool.mix's long test-binary budget, outside the standalone
//! Mix fixture tests. ci.mix fetches the locked dependencies before this pool.

use std::path::Path;
use std::process::Command;

#[test]
fn release_closure_notices() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mix = env!("CARGO_BIN_EXE_mix");
    let output = Command::new(mix)
        .current_dir(root)
        .arg("tools/third_party_notices_e2e.mix")
        .env("MIX_TEST_MIX_EXE", mix)
        .output()
        .expect("run third-party notices end-to-end check");
    assert!(
        output.status.success(),
        "notices check failed: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
