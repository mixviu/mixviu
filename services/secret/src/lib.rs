// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Local login collection. Passphrases enter only through the Rust Store API.
mod access;
mod bus_loop;
mod codec;
mod crypto;
mod disk;
mod format;
mod history;
mod items;
mod service;
mod store;
use std::process::ExitCode;
pub use store::Store;
pub const COMPONENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Invalid,
    Tampered,
    WrongPassphrase,
    KeyMissing,
    Changed,
    Unsafe,
    Busy,
    Io,
    DirectorySync,
    ResetIncomplete,
    Crypto,
    Locked,
    Missing,
    Forbidden,
    Unavailable,
}
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}
fn harden() -> Result<()> {
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: no pointers except the live, correctly sized rlimit input.
    unsafe {
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0
            || libc::setrlimit(libc::RLIMIT_CORE, &limit) != 0
            || libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) != 0
        {
            return Err(Error::Unsafe);
        }
    }
    Ok(())
}
pub fn main() -> ExitCode {
    if harden().is_err() {
        return ExitCode::FAILURE;
    }
    match bus_loop::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("secret: cannot start or continue safely");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod crash;
#[cfg(test)]
mod format_tests;
#[cfg(test)]
mod loop_tests;
#[cfg(test)]
mod review_tests;
#[cfg(test)]
mod service_tests;
#[cfg(test)]
mod tests;
