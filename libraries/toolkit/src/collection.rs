// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared collection row and header painting.

use crate::chrome::Chrome;
use crate::icons::{Icon, image_of};
use design::collection::{
    COMFORTABLE, COMPACT, DISCLOSURE_BASE, DISCLOSURE_DEPTH, Metrics, ROW_RADIUS,
};
use egui::{Color32, FontId, Rect, Response, Stroke, StrokeKind, TextStyle, Ui, pos2, vec2};

pub fn metrics(ui: &Ui) -> Metrics {
    if crate::ui_scale::of(ui.ctx()).density > 1.0 {
        COMFORTABLE
    } else {
        COMPACT
    }
}

pub fn font(ui: &Ui, size: f32) -> FontId {
    let mut font = TextStyle::Body.resolve(ui.style());
    font.size = size * crate::ui_scale::of(ui.ctx()).text_scale as f32;
    font
}

pub fn height(ui: &Ui, metrics: Metrics) -> f32 {
    let font = font(ui, metrics.body);
    metrics
        .row
        .max(ui.fonts_mut(|fonts| fonts.row_height(&font)) + 2.0 * metrics.gap)
}

pub fn row_ink(ui: &Ui, selected: bool, secondary: bool) -> Color32 {
    let palette = Chrome::of(ui.ctx()).palette;
    if selected {
        palette.menu_highlight_text
    } else if secondary {
        ui.visuals().weak_text_color()
    } else {
        ui.visuals().text_color()
    }
}

pub fn row_surface(ui: &Ui, rect: Rect, selected: bool, hovered: bool) {
    let palette = Chrome::of(ui.ctx()).palette;
    if selected || hovered {
        let fill = if selected {
            palette.menu_highlight
        } else {
            ui.visuals().widgets.hovered.weak_bg_fill
        };
        ui.painter().rect_filled(rect, ROW_RADIUS, fill);
    }
}

pub fn focus(ui: &Ui, rect: Rect, radius: f32) {
    let chrome = Chrome::of(ui.ctx());
    focus_at(ui.painter(), rect, radius, &chrome);
}

pub(crate) fn focus_at(painter: &egui::Painter, rect: Rect, radius: f32, chrome: &Chrome) {
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(chrome.style.focus_ring as f32, chrome.palette.accent),
        StrokeKind::Middle,
    );
}

pub fn empty(ui: &Ui, rect: Rect, text: &str, metrics: Metrics) {
    ui.painter_at(rect).text(
        rect.center_top() + vec2(0.0, metrics.gap),
        egui::Align2::CENTER_TOP,
        text,
        font(ui, metrics.caption),
        row_ink(ui, false, true),
    );
}

pub fn label(ui: &Ui, rect: Rect, text: &str, font: FontId, ink: Color32, end: bool) {
    let painter = ui.painter_at(rect);
    let mut job =
        egui::text::LayoutJob::single_section(text.into(), egui::TextFormat::simple(font, ink));
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width().max(0.0));
    let galley = painter.layout_job(job);
    let x = if end {
        rect.right() - galley.size().x
    } else {
        rect.left()
    };
    painter.galley(
        pos2(x, rect.center().y - galley.size().y / 2.0),
        galley,
        ink,
    );
}

pub fn leading_icon(ui: &Ui, mut rect: Rect, name: &str, metrics: Metrics, ink: Color32) -> Rect {
    if let Some(icon) = Icon::from_name(name) {
        let slot = Rect::from_center_size(
            rect.left_center() + vec2(metrics.icon / 2.0, 0.0),
            egui::Vec2::splat(metrics.icon),
        );
        image_of(ui.ctx(), icon, metrics.icon, ink).paint_at(ui, slot.intersect(rect));
        rect.min.x = (slot.right() + metrics.gap).min(rect.right());
    }
    rect
}

// Adapted from craft-libs crates/ui-contract/src/contract/items/header.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
pub fn header(
    ui: &Ui,
    response: &Response,
    label: &str,
    end: bool,
    descending: Option<bool>,
    metrics: Metrics,
    divider: bool,
) {
    header_with_surface(
        ui,
        response,
        label,
        end,
        descending,
        metrics,
        HeaderSurface {
            rect: response.rect,
            divider,
        },
    );
}

pub(crate) struct HeaderSurface {
    pub rect: Rect,
    pub divider: bool,
}

/// Allow a table's hover fill and rules to reach through its resize gutter.
/// Content and focus stay in the column's hit rectangle.
pub(crate) fn header_with_surface(
    ui: &Ui,
    response: &Response,
    label: &str,
    end: bool,
    descending: Option<bool>,
    metrics: Metrics,
    surface: HeaderSurface,
) {
    let rect = response.rect;
    let painter = ui.painter_at(rect);
    let rule = ui.visuals().widgets.noninteractive.bg_stroke;
    if response.hovered() {
        row_surface(ui, surface.rect, false, true);
    }
    let ink = row_ink(ui, false, descending.is_none());
    let left = rect.left() + metrics.gap;
    let right = rect.right() + metrics.gap - header_insets(metrics, descending.is_some());
    let mut job = egui::text::LayoutJob::single_section(
        label.into(),
        egui::TextFormat::simple(font(ui, metrics.header), ink),
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - left).max(0.0));
    let galley = painter.layout_job(job);
    let x = if end {
        (right - galley.size().x).max(left)
    } else {
        left
    };
    let text_end = x + galley.size().x;
    painter.galley(
        pos2(x, rect.center().y - galley.size().y / 2.0),
        galley,
        ink,
    );
    if let Some(descending) = descending {
        let icon = if descending {
            Icon::ArrowDown
        } else {
            Icon::ArrowUp
        };
        let slot = Rect::from_center_size(
            pos2(
                text_end + metrics.sort_gap + metrics.sort_icon / 2.0,
                rect.center().y,
            ),
            vec2(metrics.sort_icon, metrics.sort_icon),
        );
        image_of(ui.ctx(), icon, metrics.sort_icon, ink).paint_at(ui, slot.intersect(rect));
    }
    let rules = ui.painter_at(surface.rect);
    rules.hline(
        surface.rect.x_range(),
        rect.bottom() - rule.width / 2.0,
        rule,
    );
    if surface.divider {
        rules.vline(
            surface.rect.right() - rule.width / 2.0,
            rect.y_range(),
            rule,
        );
    }
    if response.has_focus() {
        focus(ui, rect, ROW_RADIUS);
    }
}

pub fn header_insets(metrics: Metrics, sorted: bool) -> f32 {
    2.0 * metrics.gap
        + if sorted {
            metrics.sort_icon + metrics.sort_gap
        } else {
            0.0
        }
}

pub fn disclosure(ui: &Ui, rect: Rect, expanded: bool, ink: Color32) {
    let center = rect.center();
    let half = rect.width() * DISCLOSURE_BASE / 2.0;
    let depth = rect.width() * DISCLOSURE_DEPTH / 2.0;
    let points = [vec2(-depth, -half), vec2(-depth, half), vec2(depth, 0.0)];
    ui.painter().add(egui::Shape::convex_polygon(
        points
            .into_iter()
            .map(|p| center + if expanded { vec2(-p.y, p.x) } else { p })
            .collect(),
        ink,
        Stroke::NONE,
    ));
}
