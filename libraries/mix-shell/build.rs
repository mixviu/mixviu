// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

fn main() {
    if std::env::var_os("CARGO_FEATURE_TEST_HOOKS").is_some() {
        assert_eq!(
            std::env::var("PROFILE").as_deref(),
            Ok("debug"),
            "test-hooks is forbidden outside the debug test profile"
        );
    }
    buildinfo::emit();
}
