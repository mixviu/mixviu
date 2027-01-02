// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Extended attributes: ACLs, capabilities and anything else kept beside a
//! file. All of them are copied or the copy fails; none is dropped quietly.

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;

/// Make `to` carry exactly the attributes of `from`. A new file can inherit an
/// ACL from its directory that the original does not have, so extras go too.
pub fn copy(from: &File, to: &File) -> io::Result<()> {
    let wanted = list(from)?;
    for name in list(to)? {
        if !wanted.contains(&name) {
            // SAFETY: the name is NUL-terminated and outlives the call.
            check(unsafe { libc::fremovexattr(to.as_raw_fd(), name.as_ptr()) } as isize)?;
        }
    }
    for name in wanted {
        let value = get(from, &name)?;
        if get(to, &name).is_ok_and(|now| now == value) {
            continue;
        }
        // SAFETY: name and value are live, and the length is the value's own.
        check(unsafe {
            libc::fsetxattr(
                to.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        } as isize)?;
    }
    Ok(())
}

fn check(rc: isize) -> io::Result<usize> {
    usize::try_from(rc).map_err(|_| io::Error::last_os_error())
}

/// Ask for the size, then for the data; try again when it grew in between.
fn sized(mut call: impl FnMut(*mut u8, usize) -> isize) -> io::Result<Vec<u8>> {
    for _ in 0..8 {
        let size = check(call(std::ptr::null_mut(), 0))?;
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut out = vec![0u8; size];
        match check(call(out.as_mut_ptr(), out.len())) {
            Ok(n) => {
                out.truncate(n);
                return Ok(out);
            }
            Err(e) if e.raw_os_error() == Some(libc::ERANGE) => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("the attributes keep changing"))
}

fn list(file: &File) -> io::Result<Vec<CString>> {
    // SAFETY: the buffer and its length belong together (or are null and 0).
    let names = sized(|p, n| unsafe { libc::flistxattr(file.as_raw_fd(), p.cast(), n) });
    match names {
        Ok(names) => Ok(names
            .split_inclusive(|b| *b == 0)
            .filter_map(|n| CStr::from_bytes_with_nul(n).ok())
            .map(CStr::to_owned)
            .collect()),
        // A file system without attributes has none to keep.
        Err(e) if matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::ENOSYS)) => {
            Ok(Vec::new())
        }
        Err(e) => Err(e),
    }
}

fn get(file: &File, name: &CStr) -> io::Result<Vec<u8>> {
    // SAFETY: as in `list`, and the name is NUL-terminated.
    sized(|p, n| unsafe { libc::fgetxattr(file.as_raw_fd(), name.as_ptr(), p.cast(), n) })
}
