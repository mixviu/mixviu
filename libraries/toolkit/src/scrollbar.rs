// SPDX-License-Identifier: MIT OR Apache-2.0
//! Vertical scrollbar geometry for native viewports. Toolkit scroll areas
//! use the same style via egui's ScrollArea.

use egui::{Color32, Painter, Rect, pos2, style::ScrollStyle};

/// Full-width track and hit target, including while the thumb is thin.
pub fn track(viewport: Rect, style: &ScrollStyle) -> Rect {
    let right = (viewport.right() - style.bar_outer_margin).max(viewport.left());
    Rect::from_min_max(
        pos2(
            (right - style.bar_width).max(viewport.left()),
            viewport.top(),
        ),
        pos2(right, viewport.bottom()),
    )
}

/// A thumb's length is the visible share of the track, with a token floor.
pub fn thumb_length(track: Rect, visible_fraction: f32, style: &ScrollStyle) -> f32 {
    let length = track.height().max(0.0);
    (length * visible_fraction).clamp(style.handle_min_length.min(length), length)
}

// Adapted from craft-libs crates/ui-contract/src/primitives/scroll_bar.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
/// Place the thumb along travel and keep its cross-axis width at the outer edge.
pub fn thumb(track: Rect, length: f32, fraction: f32, width: f32) -> Rect {
    let top = track.top() + fraction.clamp(0.0, 1.0) * (track.height() - length);
    Rect::from_min_max(
        pos2(track.right() - width.min(track.width()), top),
        pos2(track.right(), top + length),
    )
}

pub fn thumb_width(style: &ScrollStyle, hot: bool, active: bool) -> f32 {
    if !style.floating || hot || active {
        style.bar_width
    } else {
        style.floating_width
    }
}

/// Paint the full track and edge-aligned thumb with the existing style roles.
pub fn paint(
    painter: &Painter,
    style: &ScrollStyle,
    track: Rect,
    thumb: Rect,
    ink: Color32,
    (hot, active): (bool, bool),
) {
    if !track.is_positive() {
        return;
    }
    let (handle, background) = if active {
        (style.active_handle_opacity, style.active_background_opacity)
    } else if hot {
        (
            style.interact_handle_opacity,
            style.interact_background_opacity,
        )
    } else {
        (
            style.dormant_handle_opacity,
            style.dormant_background_opacity,
        )
    };
    let radius = |rect: Rect| rect.width().min(rect.height()) / 2.0;
    if background > 0.0 {
        painter.rect_filled(track, radius(track), ink.gamma_multiply(background));
    }
    painter.rect_filled(thumb, radius(thumb), ink.gamma_multiply(handle));
}
