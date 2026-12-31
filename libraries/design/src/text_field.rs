// SPDX-License-Identifier: MIT OR Apache-2.0
// Adapted from craft-libs crates/theme/tests/dumps/tokens/pro-dark-standard-compact.txt @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

/// Used only by the settings browser's own form grid.
pub const FORM_LABEL_GAP: f32 = 12.0;

pub fn height(style: &crate::ResolvedStyle, rows: usize) -> f32 {
    style.field_text_height as f32 + rows.saturating_sub(1) as f32 * style.field_line_height as f32
}
