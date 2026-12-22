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
            prebuilt_profile(&exe, bin)
        })
        .unwrap_or_else(|| {
            panic!(
                "test executable {} is outside {}",
                exe.display(),
                target.display()
            )
        })
}

pub(super) fn profile_under_target<'a>(exe: &'a Path, target: &Path) -> Option<&'a Path> {
    let dir = exe.parent()?;
    let profile = if dir.ends_with("deps") {
        dir.parent()?
    } else if dir.ends_with("out") {
        dir.ancestors()
            .nth(3)
            .filter(|build| build.ends_with("build"))
            .and_then(Path::parent)
            .unwrap_or(dir)
    } else {
        dir
    };
    // An explicit Cargo target inserts the target triple before the profile.
    let parent = profile.parent()?;
    (parent == target || parent.parent() == Some(target)).then_some(profile)
}

pub(super) fn prebuilt_profile(exe: &Path, canonical_noded_bin: PathBuf) -> Option<PathBuf> {
    exe.starts_with(&canonical_noded_bin)
        .then_some(canonical_noded_bin)
}

pub(super) fn override_path(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.filter(|value| !value.is_empty()).map(PathBuf::from)
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}
