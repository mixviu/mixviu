// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Native remote-file I/O. Providers expose typed evidence and codes while
//! the service owns policy, tickets, persistence and the Bus.
#![cfg_attr(
    not(feature = "test-support"),
    doc = r#"
External callers need the opt-in feature to use the fixture.

```compile_fail
use remote::fake::FakeProvider;
```
"#
)]

mod error;
mod path;
mod provider;
mod trust;

pub use error::{ErrorCode, ProviderError, Result};
pub use path::{ByteName, BytePath, ByteString};
pub use provider::*;
pub use trust::*;

#[cfg(any(test, feature = "test-support"))]
/// Fixture for dev-dependencies that opt into `test-support`.
///
/// ```
/// use remote::fake::FakeProvider;
/// let _provider = FakeProvider::new("example-protocol");
/// ```
pub mod fake;
// The codec is exercised independently until the provider has an enrolment seam.
#[cfg(test)]
mod sftp;
#[cfg(test)]
mod tests;
