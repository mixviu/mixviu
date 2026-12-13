// SPDX-License-Identifier: MIT OR Apache-2.0
//! Matrix cryptography only. The Mix citizen owns every HTTP request.
pub const COMPONENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub mod boundary;
pub mod citizen;
mod daemon;
mod provision;
pub mod registry;
mod requests;
mod rotation;
pub mod store;
pub use daemon::{handle_delivery, main};
#[cfg(test)]
mod crypto_tests;
