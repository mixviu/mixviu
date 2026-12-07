// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! The fixture broker runs as the test's effective uid, not the system noded.
pub fn broker_account() -> String {
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buffer = vec![0_u8; 65536];
    let mut result = std::ptr::null_mut();
    // SAFETY: the output entry and backing buffer remain live through copying
    // pw_name; geteuid has no preconditions.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    assert!(rc == 0 && !result.is_null(), "fixture account lookup: {rc}");
    // SAFETY: successful lookup returned an initialised entry; its C string
    // points into buffer, which is still alive.
    unsafe {
        std::ffi::CStr::from_ptr(entry.assume_init().pw_name)
            .to_str()
            .unwrap()
            .to_owned()
    }
}
