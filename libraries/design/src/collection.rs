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

impl Metrics {
    /// Resolve the table's requested presentation in the same place as lists.
    pub fn for_table(style: &crate::ResolvedStyle, comfortable: bool) -> Self {
        if comfortable {
            Self::comfortable(style)
        } else {
            Self::compact(style)
        }
    }

    pub fn compact(style: &crate::ResolvedStyle) -> Self {
        Self {
            row: style.collection_row as f32,
            pad: style.collection_padding as f32,
            icon: style.collection_icon as f32,
            gap: style.collection_gap as f32,
            body: style.collection_text as f32,
            caption: style.collection_caption as f32,
            header: style.collection_header as f32,
            sort_icon: style.collection_sort_icon as f32,
            sort_gap: style.collection_sort_gap as f32,
        }
    }

    pub fn comfortable(style: &crate::ResolvedStyle) -> Self {
        Self {
            row: style.collection_roomy_row as f32,
            pad: style.collection_roomy_padding as f32,
            icon: style.collection_roomy_icon as f32,
            gap: style.collection_roomy_gap as f32,
            body: style.collection_roomy_text as f32,
            caption: style.collection_roomy_caption as f32,
            header: style.collection_roomy_header as f32,
            sort_icon: style.collection_roomy_sort_icon as f32,
            sort_gap: style.collection_roomy_sort_gap as f32,
        }
    }
}

/// A row's hover and selection fill: a rounded shape inset from both ends of
/// the row, so it never touches the pane's edge. `pad` is measured from the
/// row's own edge and must stay clear of the inset.
pub const ROW_INSET: f32 = 4.0;

/// What a sidebar list adds to `pad` and to `gap`: its icons sit well inside
/// the selected row's shape, with a clear space before the label.
pub const SIDEBAR_SPACE: f32 = 4.0;

// Filled disclosure triangle, measured in fractions of the icon slot.
// Adapted from craft-libs crates/ui-widgets/src/controls/disclosure.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
pub const DISCLOSURE_BASE: f32 = 0.52;
pub const DISCLOSURE_DEPTH: f32 = 0.31;
