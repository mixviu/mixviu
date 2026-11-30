// SPDX-License-Identifier: MIT OR Apache-2.0
use sha2::{Digest, Sha256};

#[test]
fn revision_one_fixture_bytes_are_immutable() {
    let bytes = include_bytes!("fixtures/format6-revision1.conf.mix");
    assert_eq!(
        format!("{:x}", Sha256::digest(bytes)),
        "112cb1d4aa25572912f2fd92e86364bbe2bd55894455f966b0ddaf8807cda799"
    );
}
