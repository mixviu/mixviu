// SPDX-License-Identifier: MIT OR Apache-2.0
//! Resolve binaries built by this checkout, never the host installation.
use std::path::{Path, PathBuf};

pub fn binary(name: &str, manifest: &str) -> PathBuf {
    let variable = format!("MIX_TEST_{}_EXE", name.to_ascii_uppercase());
    if let Some(path) = override_path(std::env::var_os(&variable)) {
        assert!(
            executable(&path),
            "{variable} is not executable: {}",
            path.display()
        );
        return if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .expect("test working directory")
                .join(path)
        };
    }
    let root = Path::new(manifest)
        .ancestors()
        .find(|dir| {
            std::fs::read_to_string(dir.join("Cargo.toml"))
                .is_ok_and(|text| text.contains("[workspace]"))
        })
        .expect("test belongs to a Cargo workspace");
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let target = if target.is_absolute() {
        target
    } else {
        root.join(target)
    };
    let exe = std::env::current_exe().expect("test executable path");
    let parent = exe.parent().expect("test executable directory");
    let profile = if parent.file_name().is_some_and(|name| name == "deps") {
        parent.parent().expect("profile directory")
    } else {
        parent
    };
    let path = target
        .join(profile.file_name().expect("profile name"))
        .join(name);
    assert!(
        executable(&path),
        "build the tree's {name} first: cargo build -p {name}, or set {variable}"
    );
    path
}

fn override_path(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.filter(|value| !value.is_empty()).map(PathBuf::from)
}

#[test]
fn empty_override_is_unset() {
    assert_eq!(override_path(Some("".into())), override_path(None));
    assert_eq!(
        override_path(Some("mix".into())),
        Some(PathBuf::from("mix"))
    );
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}
