// SPDX-License-Identifier: MIT OR Apache-2.0
// Adapted from craft-libs crates/theme/sizes/compact.json and comfortable.json @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

/// Shared list, table and tree sizing, in logical points.
#[derive(Clone, Copy)]
pub struct Metrics {
    pub row: f32,
    pub pad: f32,
    pub icon: f32,
    pub gap: f32,
    pub body: f32,
    pub caption: f32,
    pub header: f32,
    pub sort_icon: f32,
    pub sort_gap: f32,
}

pub const COMPACT: Metrics = Metrics {
    row: 24.0,
    pad: 10.0,
    icon: 16.0,
    gap: 4.0,
    body: 12.0,
    caption: 10.5,
    header: 11.5,
    sort_icon: 12.0,
    sort_gap: 6.0,
};

pub const COMFORTABLE: Metrics = Metrics {
    row: 30.0,
    pad: 12.0,
    icon: 18.0,
    gap: 6.0,
    body: 13.0,
    caption: 11.5,
    header: 12.5,
    sort_icon: 14.0,
    sort_gap: 8.0,
};

/// A row's hover and selection fill: a rounded shape inset from both ends of
/// the row, so it never touches the pane's edge. `pad` is measured from the
/// row's own edge and must stay clear of the inset.
pub const ROW_RADIUS: f32 = 6.0;
pub const ROW_INSET: f32 = 4.0;

/// What a sidebar list adds to `pad` and to `gap`: its icons sit well inside
/// the selected row's shape, with a clear space before the label.
pub const SIDEBAR_SPACE: f32 = 4.0;

// Filled disclosure triangle, measured in fractions of the icon slot.
// Adapted from craft-libs crates/ui-widgets/src/controls/disclosure.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
pub const DISCLOSURE_BASE: f32 = 0.52;
pub const DISCLOSURE_DEPTH: f32 = 0.31;
