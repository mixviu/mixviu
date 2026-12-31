// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
// Adapted from craft-libs crates/ui-widgets/src/display/progress.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

use crate::chrome::Chrome;
use egui::{Color32, Rect, Response, Sense, Ui, WidgetInfo, pos2, vec2};

/// A determinate progress track. The optional readout sits beside the groove.
pub fn show(ui: &mut Ui, fraction: f32, fill: Option<Color32>, readout: bool) -> Response {
    let chrome = Chrome::of(ui.ctx());
    let p = &chrome.palette;
    let fraction = fraction.clamp(0.0, 1.0);
    let thickness = 2.0 * chrome.style.slider_plain_track as f32;
    let galley = readout.then(|| {
        let font = egui::TextStyle::Small.resolve(ui.style());
        ui.painter()
            .layout_no_wrap(format!("{:.0}%", fraction * 100.0), font, p.text)
    });
    let gap = chrome.style.space_sm as f32;
    let width = galley.as_ref().map_or(0.0, |g| g.size().x + gap);
    let height =
        (chrome.style.control_small as f32).max(galley.as_ref().map_or(thickness, |g| g.size().y));
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let y = rect.center().y;
    let track = Rect::from_min_max(
        pos2(rect.left(), y - thickness / 2.0),
        pos2((rect.right() - width).max(rect.left()), y + thickness / 2.0),
    );
    let radius = thickness / 2.0;
    ui.painter().rect_filled(track, radius, p.field_border);
    if fraction > 0.0 {
        let end = egui::lerp(track.x_range(), fraction);
        let filled = Rect::from_min_max(track.min, pos2(end, track.bottom()));
        ui.painter()
            .rect_filled(filled, radius, fill.unwrap_or(p.accent));
    }
    if let Some(galley) = galley {
        ui.painter().galley(
            pos2(track.right() + gap, y - galley.size().y / 2.0),
            galley,
            p.text,
        );
    }
    response.widget_info(|| WidgetInfo::new(egui::Role::ProgressIndicator));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(100.0);
        node.set_numeric_value(f64::from(fraction) * 100.0);
    });
    response
}
