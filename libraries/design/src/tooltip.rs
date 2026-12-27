// SPDX-License-Identifier: MIT OR Apache-2.0
// Adapted from craft-libs crates/theme/tests/dumps/tokens/artcraft-dark-standard-compact.txt @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

//! Compact tooltip metrics, in logical points unless otherwise specified.

pub const FONT_SIZE: f32 = 11.5;
pub const LINE_HEIGHT: f32 = 16.0;
pub const PAD_X: f32 = 6.0;
pub const MIN_HEIGHT: f32 = 24.0;
pub const RADIUS: f32 = 4.0;
pub const BORDER: f32 = 1.0;
/// Vertical gap between the pointer's hot spot and a tip above it.
pub const POINTER_CLEARANCE_ABOVE: f32 = 8.0;
/// The same for a tip below it: the pointer's picture hangs down from the hot
/// spot, and is 24 points high.
pub const POINTER_CLEARANCE_BELOW: f32 = 24.0;
pub const RICH_GAP: f32 = 4.0;
pub const PREVIEW_MAX: (f32, f32) = (240.0, 150.0);
pub const SHADOW_MARGIN: f32 = 12.0;

// crates/ui-contract/src/contract/overlay/props.rs @60f7753d93f0093503759d4dd3900073106fa601
pub const WIDTH_SHARE: f32 = 0.4;
// crates/ui-contract/src/contract/tooltip.rs @60f7753d93f0093503759d4dd3900073106fa601
pub const DELAY: f64 = 0.6;
pub const GRACE: f64 = 0.3;
pub const MENU_SIDE_ROOM: f32 = 120.0;
