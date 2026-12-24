// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
pub mod completion;
#[cfg(feature = "native-scanout")]
pub mod in_;
#[cfg(feature = "native-scanout")]
pub mod out;
