// SPDX-License-Identifier: MIT OR Apache-2.0
//! Select a test interpreter independently of the libtest executable.
use std::path::{Path, PathBuf};

pub fn executable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path_c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: path_c is NUL-terminated and alive for this effective-ID check.
    path.is_file()
        && unsafe {
            libc::faccessat(
                libc::AT_FDCWD,
                path_c.as_ptr(),
                libc::X_OK,
                libc::AT_EACCESS,
            ) == 0
        }
}

#[path = "binaries.rs"]
mod binaries;

/// Use the same checkout resolver as the other interpreter tests.
pub fn select() -> Result<Option<PathBuf>, String> {
    Ok(Some(binaries::binary("mix", env!("CARGO_MANIFEST_DIR"))))
}
