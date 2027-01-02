// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The window's bars (chrome specification §2.6, §3.9): the options bar
//! under the title bar, the status bar, the tool bar and the icon rail, all
//! in the `chrome` role, and the gaps that group controls inside bars. Bars
//! have no edge rules: space sets them apart from the window's content.
//!
//! | bar | Legacy Pro | House / Studio / Classic |
//! |---|---|---|
//! | options bar (height) | 36 | 42 |
//! | status bar (height) | 24 | 30 |
//! | tool bar (width) | 40 | 50 |
//! | icon rail (width) | 40 | 50 |
//!
//! Each is an egui panel of exact size, so call them in egui's panel order:
//! after the title bar and before the central panel.

use crate::chrome::Chrome;
use egui::{
    Align, Frame, InnerResponse, Layout, Margin, Panel, Rect, Sense, Stroke, Ui, pos2, vec2,
};

/// A bar's size along its short side, from the style (§2.6:
/// [`crate::chrome::Metrics::bars`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizes {
    pub options: f32,
    pub status: f32,
    pub tool: f32,
    /// A tool-bar button and the tool bar's side margin.
    pub tool_button: f32,
    pub tool_margin: f32,
    pub rail: f32,
    pub rail_button: f32,
}

fn frame(ui: &Ui, margin: Margin) -> Frame {
    Frame::new()
        .fill(Chrome::of(ui.ctx()).palette.chrome)
        .inner_margin(margin)
}

fn rule(ui: &Ui, from: egui::Pos2, to: egui::Pos2) {
    let colour = Chrome::of(ui.ctx()).palette.separator;
    // A layer painter: the rail's rule lies outside the rail.
    let painter = ui.ctx().layer_painter(ui.layer_id());
    let stroke = Stroke::new(Chrome::of(ui.ctx()).style.hairline_width as f32, colour);
    if from.y == to.y {
        painter.hline(from.x..=to.x, painter.round_to_pixel_center(from.y), stroke);
    } else {
        painter.vline(painter.round_to_pixel_center(from.x), from.y..=to.y, stroke);
    }
}

/// The options bar: a row of controls, centred vertically.
pub fn options<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    let size = Chrome::of(ui.ctx()).metrics.bars.options;
    let frame = frame(
        ui,
        Margin::symmetric(
            crate::chrome::Chrome::of(ui.ctx()).style.space_md.round() as i8,
            Chrome::of(ui.ctx()).style.bar_padding_y.round() as i8,
        ),
    );
    Panel::top("toolkit-options-bar")
        .exact_size(size)
        .show_separator_line(false)
        .frame(frame)
        .show(ui, |ui| {
            ui.with_layout(Layout::left_to_right(Align::Center), contents)
                .inner
        })
}

/// The status bar: a row of controls, centred vertically.
pub fn status<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    let size = Chrome::of(ui.ctx()).metrics.bars.status;
    let frame = frame(
        ui,
        Margin::symmetric(
            crate::chrome::Chrome::of(ui.ctx()).style.space_md.round() as i8,
            Chrome::of(ui.ctx()).style.bar_padding_y.round() as i8,
        ),
    );
    Panel::bottom("toolkit-status-bar")
        .exact_size(size)
        .show_separator_line(false)
        .frame(frame)
        .show(ui, |ui| {
            ui.with_layout(Layout::left_to_right(Align::Center), contents)
                .inner
        })
}

/// The tool bar at the window's left: a column of tool buttons.
pub fn tools<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    tool_panel(ui, 0.0, contents)
}

fn tool_panel_width(sizes: Sizes, gutter: f32) -> f32 {
    let margin = f32::from(tool_margin(sizes));
    sizes.tool.max(sizes.tool_button + 2.0 * margin) + gutter
}

fn tool_margin(sizes: Sizes) -> i8 {
    sizes.tool_margin as i8
}

#[cfg(test)]
#[test]
fn scrolling_width_uses_the_same_integral_margin_as_the_frame() {
    let theme = crate::Theme::embedded().with_ui(crate::ui_scale::CommonUi {
        density: 0.85,
        ..Default::default()
    });
    let mut style = theme.style();
    style.tool_bar = 1.0;
    style.tool_margin = 6.8;
    let scrollbar = crate::style::scroll_style(&style).allocated_width();
    assert_eq!(
        scrolling_tools_width(&style),
        style.control + 12.0 + f64::from(scrollbar)
    );
}

/// The tool bar's total width, including a gutter for a vertical scroll area.
pub fn scrolling_tools_width(style: &design::ResolvedStyle) -> f64 {
    f64::from(tool_panel_width(
        crate::chrome::Metrics::of(style).bars,
        crate::style::scroll_style(style).allocated_width(),
    ))
}

pub fn scrolling_tools<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    let chrome = Chrome::of(ui.ctx());
    let scrollbar = crate::style::scroll_style(&chrome.style);
    tool_panel(ui, scrollbar.allocated_width(), |ui| {
        ui.spacing_mut().scroll = scrollbar;
        let right = ui.available_rect_before_wrap().right();
        ui.scope_builder(
            egui::UiBuilder::new().ui_stack_info(crate::pane_scroll::boundary(right)),
            contents,
        )
        .inner
    })
}

fn tool_panel<R>(
    ui: &mut Ui,
    gutter: f32,
    contents: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    let chrome = Chrome::of(ui.ctx());
    let sizes = chrome.metrics.bars;
    let margin = Margin::symmetric(tool_margin(sizes), tool_margin(sizes));
    let frame = frame(ui, margin);
    Panel::left("toolkit-tool-bar")
        .exact_size(tool_panel_width(sizes, gutter))
        .resizable(false)
        .show_separator_line(false)
        .frame(frame)
        .show(ui, |ui| {
            if chrome.style.tool_bar_rule {
                let r = ui.max_rect().expand(f32::from(tool_margin(sizes)));
                rule(
                    ui,
                    pos2(r.right() - 0.5, r.top()),
                    pos2(r.right() - 0.5, r.bottom()),
                );
            }
            ui.with_layout(Layout::top_down(Align::Center), contents)
                .inner
        })
}

/// The icon rail at the window's right: a column of rail toggles.
pub fn rail<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    let sizes = Chrome::of(ui.ctx()).metrics.bars;
    let inset = ((sizes.rail - sizes.rail_button) / 2.0) as i8;
    let frame = frame(ui, Margin::symmetric(inset, inset));
    Panel::right("toolkit-rail")
        .exact_size(sizes.rail)
        .resizable(false)
        .show_separator_line(false)
        .frame(frame)
        .show(ui, |ui| {
            ui.with_layout(Layout::top_down(Align::Center), contents)
                .inner
        })
}

/// The right dock behind the panel groups: `dock` fill, the style's width
/// by default (290 pt Pro, 300 otherwise), resizable from 250 to 520, with
/// the style's inner margin (2 pt Pro, 8 otherwise; §2.6).
pub fn dock<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    let width = Chrome::of(ui.ctx()).metrics.dock_width;
    Panel::right("toolkit-dock")
        .default_size(width)
        .size_range(250.0..=520.0)
        .resizable(true)
        .show_separator_line(false)
        .frame(dock_frame(ui.ctx()))
        .show(ui, |ui| {
            // Stacked panel rows are 4 pt apart, not egui's 6 (§2.2).
            ui.spacing_mut().item_spacing.y =
                crate::chrome::Chrome::of(ui.ctx()).style.space_sm as f32;
            contents(ui)
        })
}

/// The dock's frame, for any panel that holds panel groups: `dock` with the
/// style's margin (§2.6).
pub fn dock_frame(ctx: &egui::Context) -> Frame {
    let chrome = Chrome::of(ctx);
    Frame::new()
        .fill(chrome.palette.dock)
        .inner_margin(Margin::same(chrome.metrics.dock_margin as i8))
}

/// The gap between two groups of controls in a bar: a 9 pt slot `height`
/// tall ([`DIVIDER_HEIGHT`] in the options bar), with nothing painted in it.
pub fn divider(ui: &mut Ui, height: f32) {
    ui.allocate_exact_size(
        vec2(
            crate::chrome::Chrome::of(ui.ctx()).style.divider_slot as f32,
            height,
        ),
        Sense::hover(),
    );
}

/// A full-width 1 pt section break. It paints nothing: the item spacing on
/// each side of it is what sets the sections apart.
pub fn hairline(ui: &mut Ui) -> Rect {
    ui.allocate_exact_size(
        vec2(
            ui.available_width(),
            crate::chrome::Chrome::of(ui.ctx()).style.hairline_width as f32,
        ),
        Sense::hover(),
    )
    .0
}

/// The installed value of the former `ROW_GAP` constant.
pub fn row_gap_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.space_sm as f32
}

/// The installed value of the former `DIVIDER_SLOT` constant.
pub fn divider_slot_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.divider_slot as f32
}

/// The installed value of the former `DIVIDER_HEIGHT` constant.
pub fn divider_height_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.divider_height as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Theme;
    use design::{DesignContext, Mode, Scheme};

    #[test]
    fn bars_take_the_style_sizes() {
        let sizes = |scheme| {
            Chrome::for_theme(&Theme::for_context(DesignContext {
                scheme,
                mode: Mode::Dark,
                ..DesignContext::default()
            }))
            .metrics
            .bars
        };
        let (ocean, mono) = (sizes(Scheme::Ocean), sizes(Scheme::Mono));
        assert_eq!(
            (ocean.options, ocean.status, ocean.tool, ocean.rail),
            (44.0, 30.0, 50.0, 50.0)
        );
        assert_eq!(
            (mono.options, mono.status, mono.tool, mono.rail),
            (44.0, 30.0, 50.0, 50.0)
        );
        // A button plus its two side margins fills the tool bar.
        assert_eq!(ocean.tool_button + 2.0 * ocean.tool_margin, ocean.tool);
        assert_eq!(mono.tool_button + 2.0 * mono.tool_margin, mono.tool);
    }
}
