// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared collection row and header painting.

use crate::chrome::Chrome;
use crate::icons::{Icon, image_of};
use design::collection::{DISCLOSURE_BASE, DISCLOSURE_DEPTH, Metrics};
use egui::{Color32, FontId, Rect, Response, Stroke, StrokeKind, TextStyle, Ui, pos2, vec2};

pub fn metrics(ui: &Ui) -> Metrics {
    Metrics::of(&Chrome::of(ui.ctx()).style)
}

pub fn font(ui: &Ui, size: f32) -> FontId {
    let mut font = TextStyle::Body.resolve(ui.style());
    font.size = size * crate::ui_scale::of(ui.ctx()).text_scale as f32;
    font
}

/// The primary label face shared by forms and collections.
pub fn body_font(ui: &Ui) -> FontId {
    TextStyle::Body.resolve(ui.style())
}

/// A navigation row's font: the selected place is semibold, so it reads even
/// where the fill is faint.
pub fn row_font(ui: &Ui, selected: bool) -> FontId {
    let font = body_font(ui);
    if selected {
        crate::fonts::bound_or(ui.ctx(), crate::fonts::medium(font.size), font.family)
    } else {
        font
    }
}

pub fn height(ui: &Ui, metrics: Metrics) -> f32 {
    let font = font(ui, metrics.body);
    let text = ui.fonts_mut(|fonts| fonts.row_height(&font));
    design::geometry::even_min(metrics.row.max(text))
}

/// The metrics of a sidebar list: a place or a page on each row.
pub fn sidebar_metrics(ui: &Ui) -> Metrics {
    let metrics = metrics(ui);
    Metrics {
        pad: metrics.pad + metrics.inset,
        gap: metrics.gap + metrics.inset,
        ..metrics
    }
}

/// Where a sidebar row draws its icon and label. The label may run closer to
/// the end of the row's shape than the icon sits from its start.
pub fn sidebar_content(row: Rect, metrics: Metrics) -> Rect {
    let mut content = row.shrink2(vec2(metrics.pad, 0.0));
    content.max.x = row.right() - 2.0 * metrics.inset;
    content
}

/// A sidebar icon's colour: the accent, or the row's own ink where the accent
/// would be hard to see on `panel` or on the selected row.
pub fn sidebar_icon(ui: &Ui, panel: Color32, selected: bool) -> Color32 {
    let palette = Chrome::of(ui.ctx()).palette;
    let accent = palette.accent_text;
    let fill = if selected {
        panel.blend(palette.menu_highlight)
    } else {
        panel
    };
    let linear = |c: Color32| design::roles::from_bytes(c.to_array());
    if design::contrast_ratio(linear(fill.blend(accent)), linear(fill)) >= 3.0 {
        accent
    } else {
        row_ink(ui, selected, false)
    }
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
    if selected || hovered {
        let chrome = Chrome::of(ui.ctx());
        let fill = if selected {
            chrome.palette.menu_highlight
        } else {
            ui.visuals().widgets.hovered.weak_bg_fill
        };
        let radius = chrome.style.control_radius as f32;
        ui.painter()
            .rect_filled(row_shape(rect, &chrome), radius, fill);
    }
}

/// The selection of a table that is not the active one of a pair: the quiet
/// neutral fill, under ordinary ink ([`row_ink`] with `selected` false).
pub fn row_surface_inactive(ui: &Ui, rect: Rect) {
    row_surface(ui, rect, false, true);
}

/// Where a row's fill and focus ring are drawn inside the row.
fn row_shape(rect: Rect, chrome: &Chrome) -> Rect {
    rect.shrink2(vec2(
        (chrome.style.space_sm as f32).min(rect.width() / 4.0),
        0.0,
    ))
}

/// The focus ring round a row's fill.
pub fn row_focus(ui: &Ui, rect: Rect) {
    let chrome = Chrome::of(ui.ctx());
    focus_at(
        ui.painter(),
        row_shape(rect, &chrome),
        chrome.style.control_radius as f32,
        &chrome,
    );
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
) {
    header_with_surface(ui, response, label, end, descending, metrics, response.rect);
}

/// Allow a table's hover fill to reach through its resize gutter.
/// Content and focus stay in the column's hit rectangle.
pub(crate) fn header_with_surface(
    ui: &Ui,
    response: &Response,
    label: &str,
    end: bool,
    descending: Option<bool>,
    metrics: Metrics,
    surface: Rect,
) {
    let rect = response.rect;
    let painter = ui.painter_at(rect);
    if response.hovered() {
        row_surface(ui, surface, false, true);
    }
    let ink = row_ink(ui, false, descending.is_none());
    let mark = descending.map_or(0.0, |_| metrics.sort_icon + metrics.sort_gap);
    // The cells' own padding, so a heading lines up with its column.
    let left = rect.left() + metrics.pad;
    let right = rect.right() - metrics.pad;
    let mut job = egui::text::LayoutJob::single_section(
        label.into(),
        egui::TextFormat::simple(font(ui, metrics.header), ink),
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - left - mark).max(0.0));
    let galley = painter.layout_job(job);
    let x = if end {
        (right - galley.size().x - mark).max(left)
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
    if response.has_focus() {
        row_focus(ui, rect);
    }
}

/// The width a heading needs beside its text: the padding that
/// `header_with_surface` paints with, and the sort mark.
pub fn header_insets(metrics: Metrics, sorted: bool) -> f32 {
    2.0 * metrics.pad
        + if sorted {
            metrics.sort_icon + metrics.sort_gap
        } else {
            0.0
        }
}

pub fn header_width(ui: &Ui, label: &str, metrics: Metrics, sorted: bool) -> f32 {
    let ink = ui.visuals().text_color();
    (ui.painter()
        .layout_no_wrap(label.to_owned(), font(ui, metrics.header), ink)
        .size()
        .x
        + header_insets(metrics, sorted))
    .ceil()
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
