// SPDX-License-Identifier: MIT OR Apache-2.0
#[allow(dead_code)]
#[path = "../../../tests/lib/binaries.rs"]
mod binaries;

use std::path::{Path, PathBuf};

use binaries::{override_path, prebuilt_profile, profile_under_target};

#[test]
fn empty_override_is_unset() {
    assert_eq!(override_path(Some("".into())), override_path(None));
    assert_eq!(
        override_path(Some("mix".into())),
        Some(PathBuf::from("mix"))
    );
}

#[test]
fn finds_profile_in_both_cargo_layouts_with_or_without_target_triple() {
    let target = Path::new("/build/custom-target");
    for profile in [
        target.join("debug"),
        target.join("x86_64-unknown-linux-gnu/debug"),
    ] {
        for relative in [
            "capture",
            "deps/capture-0123",
            "build/headless/0123/out/capture-0123",
            "deps/ci-capture-tests",
        ] {
            assert_eq!(
                profile_under_target(&profile.join(relative), target),
                Some(profile.as_path())
            );
        }
    }
    assert_eq!(
        profile_under_target(Path::new("/opt/mix/bin/capture"), target),
        None
    );
}

#[test]
fn prebuilt_profile_requires_harness_beside_its_engines() {
    let bin = PathBuf::from("/opt/mix/bin");
    assert_eq!(
        prebuilt_profile(&bin.join("deps/ci-capture-tests"), bin.clone()),
        Some(bin.clone())
    );
    assert_eq!(
        prebuilt_profile(Path::new("/opt/mix/bin-old/deps/ci-capture-tests"), bin),
        None
    );
}
