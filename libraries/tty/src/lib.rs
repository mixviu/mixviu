// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! What a full-screen terminal program needs, and no more.
//!
//! - [`keys`]: the one table of key sequences. [`keys::encode`] is what a
//!   terminal emulator sends for a key and [`Decoder`] what a program reads, so
//!   a key added there works on both sides.
//! - [`Decoder`]: bytes to [`Key`]s. Keys only; what a key does is the
//!   program's business.
//! - [`Screen`]: raw mode and the alternate screen, always restored, with a
//!   painter that rewrites only the rows that changed.

mod decoder;
pub mod keys;
mod screen;

pub use decoder::{Decoder, Key};
pub use keys::{Mods, Named};
pub use screen::{Frame, Input, Screen};
