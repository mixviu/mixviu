// SPDX-License-Identifier: MIT OR Apache-2.0
// Adapted from craft-libs crates/theme/tests/dumps/tokens/pro-dark-standard-compact.txt @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

pub const CONTROL_HEIGHT: f32 = 24.0;
pub const SMALL_CONTROL_HEIGHT: f32 = 20.0;
pub const CONTROL_RADIUS: u8 = 3;
pub const PADDING_X: i8 = 6;
pub const BODY_SIZE: f32 = 12.0;
pub const BODY_LINE_HEIGHT: f32 = 16.0;
pub const PADDING_Y: i8 = ((CONTROL_HEIGHT - BODY_LINE_HEIGHT) / 2.0) as i8;
pub const BORDER_WIDTH: f32 = 1.0;
pub const FOCUS_WIDTH: f32 = BORDER_WIDTH;
pub const CARET_WIDTH: f32 = 2.0;
pub const ICON_GAP: i8 = 4;
pub const SEARCH_ICON: i8 = 16;
pub const CLEAR_ICON: f32 = 10.0;
pub const CLEAR_INSET: f32 = (CONTROL_HEIGHT - SMALL_CONTROL_HEIGHT) / 2.0;
pub const FORM_LABEL_GAP: f32 = 12.0;

pub fn height(rows: usize) -> f32 {
    CONTROL_HEIGHT + rows.saturating_sub(1) as f32 * BODY_LINE_HEIGHT
}
