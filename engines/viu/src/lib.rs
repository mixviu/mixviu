// SPDX-License-Identifier: MIT OR Apache-2.0
pub mod appearance;
mod cache;
pub mod command;
pub mod dev_loop;
pub mod freedesktop;
pub mod icons;
pub mod images;
pub mod mount;
pub mod panels;
pub mod preview;
pub mod runtime;
pub mod seat;
pub mod store;
pub mod templates;
pub mod view;
pub use command::SceneCommand;
pub const DEFAULT_SERVICE: &str = "shell";

mod thumbnails;
pub(crate) mod tooltip;

pub(crate) mod preferences;

#[cfg(test)]
#[path = "../../../tests/lib/binaries.rs"]
mod test_binaries;
