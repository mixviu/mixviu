// SPDX-License-Identifier: MIT OR Apache-2.0
//! Matrix cryptography only. The Mix citizen owns every HTTP request.
pub const COMPONENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub mod boundary;
pub mod citizen;
mod daemon;
mod requests;
mod provision;
pub mod store;
pub use daemon::main;
#[cfg(test)]
mod crypto_tests;
