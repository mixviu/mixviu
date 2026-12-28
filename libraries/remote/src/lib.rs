// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Native remote-file I/O. Providers expose typed evidence and codes while
//! the service owns policy, tickets, persistence and the Bus.

mod error;
mod path;
mod provider;
mod trust;

pub use error::{ErrorCode, Result};
pub use path::{ByteName, BytePath, ByteString};
pub use provider::*;
pub use trust::*;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;
