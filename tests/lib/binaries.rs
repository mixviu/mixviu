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
    let path = profile_dir(manifest).join(name);
    assert!(
        executable(&path),
        "build the tree's {name} first: cargo build -p {name}, or set {variable}"
    );
    path
}

pub fn profile_dir(manifest: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("test executable path");
    let root = Path::new(manifest)
        .ancestors()
        .find(|dir| {
            std::fs::read_to_string(dir.join("Cargo.toml"))
                .is_ok_and(|text| text.contains("[workspace]"))
        })
        .expect("test belongs to a Cargo workspace");
    let target = override_path(std::env::var_os("CARGO_TARGET_DIR"))
        .or_else(|| override_path(std::env::var_os("CARGO_BUILD_TARGET_DIR")))
        .unwrap_or_else(|| root.join("target"));
    let target = if target.is_absolute() {
        target
    } else {
        root.join(target)
    };
    let target = target.canonicalize().unwrap_or(target);
    profile_under_target(&exe, &target)
        .map(Path::to_path_buf)
        .or_else(|| {
            // The prebuilt CI lane can run a harness beside its supplied engines.
            let noded = override_path(std::env::var_os("MIX_TEST_NODED_EXE"))?;
            let bin = noded.parent()?.canonicalize().ok()?;
            exe.starts_with(&bin).then_some(bin)
        })
        .unwrap_or_else(|| {
            panic!(
                "test executable {} is outside {}",
                exe.display(),
                target.display()
            )
        })
}

fn profile_under_target<'a>(exe: &'a Path, target: &Path) -> Option<&'a Path> {
    exe.ancestors()
        .skip(1)
        .find(|dir| dir.parent() == Some(target))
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

#[test]
fn finds_profile_in_both_cargo_layouts() {
    let target = Path::new("/build/custom-target");
    let profile = target.join("debug");
    for relative in [
        "deps/capture-0123",
        "build/headless/0123/out/capture-0123",
        "deps/ci-capture-tests",
    ] {
        assert_eq!(
            profile_under_target(&profile.join(relative), target),
            Some(profile.as_path())
        );
    }
    assert_eq!(
        profile_under_target(Path::new("/opt/mix/bin/capture"), target),
        None
    );
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}
