// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Buttons (chrome specification §3.8, §3.13): square icon buttons for bars,
//! the title bar and the icon rail; the default-action ("primary") and
//! secondary push buttons of dialogs; and a frameless text link.
//!
//! Icon button states (§3.8):
//!
//! | state | fill | outline | icon tint |
//! |---|---|---|---|
//! | rest | none | none | `icon` |
//! | hover | `hover` | none | `text` |
//! | selected | `accent_soft` | 1 pt `accent_border` inside | `accent_text` |
//!
//! The rail variant is `card` with a 1 pt `card_border` and `text` when on,
//! `hover` and `text` on hover, and `text_faint` at rest.
//!
//! Push buttons and scene buttons share the Craft face geometry. The caller
//! supplies the state colours from its own resolved theme.
//!
//! Disabled buttons need nothing here: a disabled `Ui` paints at
//! `disabled_alpha` (50%, §1.4).

use crate::chrome::Chrome;
use crate::icons::{self, Icon};
use crate::tooltip::TooltipResponse;
use design::ButtonSize;
use design::family::{button as tokens, style::{PushShape, SecondaryButton}};
use egui::emath::GuiRounding;
use egui::{
    Color32, CornerRadius, FontId, Rect, Response, Role, Sense, Stroke, StrokeKind, Ui, Vec2,
    Widget, WidgetInfo, pos2, vec2,
};
use std::sync::Arc;

/// The shape, colours and content shared by native and scene buttons.
pub struct Face {
    pub radius: f32,
    pub fill: Option<Color32>,
    pub border: Stroke,
    pub focus: Stroke,
    pub ink: Color32,
}

impl Face {
    pub fn paint(
        self,
        ui: &Ui,
        rect: Rect,
        label: Option<Arc<egui::Galley>>,
        icon: Option<(Icon, f32)>,
    ) {
        let painter = ui.painter();
        if let Some(fill) = self.fill {
            painter.rect_filled(rect, self.radius, fill);
        }
        painter.rect_stroke(rect, self.radius, self.border, StrokeKind::Inside);
        painter.rect_stroke(rect, self.radius, self.focus, StrokeKind::Middle);

        let text_width = label.as_ref().map_or(0.0, |text| text.size().x);
        let gap = if label.is_some() && icon.is_some() {
            tokens::ICON_GAP
        } else {
            0.0
        };
        let icon_width = icon.map_or(0.0, |(_, side)| side);
        let start = rect.center().x - (text_width + gap + icon_width) / 2.0;
        if let Some((icon, side)) = icon {
            let centre = if label.is_some() {
                pos2(start + side / 2.0, rect.center().y)
            } else {
                rect.center()
            };
            paint_icon(ui, icon, centre, side, self.ink);
        }
        if let Some(label) = label {
            let at = pos2(
                start + icon_width + gap,
                rect.center().y - label.size().y / 2.0,
            );
            painter.galley(
                at.round_to_pixels(painter.pixels_per_point()),
                label,
                self.ink,
            );
        }
    }
}

/// Which family of icon button (§3.8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IconKind {
    /// Title bar and options bar.
    #[default]
    Bar,
    /// The icon rail's toggles.
    Rail,
}

/// A square button showing one Lucide icon.
#[must_use = "add it with `ui.add`"]
pub struct IconButton {
    icon: Icon,
    size: Option<f32>,
    selected: bool,
    kind: IconKind,
    tooltip: Option<String>,
    titlebar: bool,
    control_size: ButtonSize,
}

impl IconButton {
    pub fn new(icon: Icon) -> Self {
        Self {
            icon,
            size: None,
            selected: false,
            kind: IconKind::Bar,
            tooltip: None,
            titlebar: false,
            control_size: ButtonSize::default(),
        }
    }

    /// The box's side; the icon is 52% of it.
    pub fn size(mut self, size: f32) -> Self {
        self.size = Some(size);
        self
    }

    /// The semantic size of an icon button without an explicit box size.
    pub fn control_size(mut self, size: ButtonSize) -> Self {
        self.control_size = size;
        self
    }

    /// Toggled on.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Title-band actions share the menu titles' ink, retaining their fills.
    pub fn titlebar(mut self) -> Self {
        self.titlebar = true;
        self
    }

    /// The icon rail's colours.
    pub fn rail(mut self) -> Self {
        self.kind = IconKind::Rail;
        self
    }

    /// The tooltip, which is also the button's accessible name.
    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }
}

impl Widget for IconButton {
    fn ui(self, ui: &mut Ui) -> Response {
        let Self {
            icon,
            size,
            selected,
            kind,
            tooltip,
            titlebar,
            control_size,
        } = self;
        let chrome = Chrome::of(ui.ctx());
        let geometry = tokens::ButtonGeometry::for_size(control_size);
        let chrome_button = titlebar || kind == IconKind::Rail;
        let custom_glyph = size.is_some() || chrome_button;
        let size = size.unwrap_or(if chrome_button {
            chrome.style.icon_button as f32
        } else {
            geometry.height
        });
        let (rect, response) = ui.allocate_exact_size(
            Vec2::splat(size),
            crate::titlebar::sense(ui, Sense::click()),
        );
        let name = tooltip.clone().unwrap_or_else(|| icon.name().to_owned());
        response
            .widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), selected, &name));
        if ui.is_rect_visible(rect) {
            let p = &chrome.palette;
            let hot = response.hovered() || response.is_pointer_button_down_on();
            let (fill, outline, tint) = match kind {
                IconKind::Bar if selected => {
                    (Some(p.accent_soft), Some(p.accent_border), p.accent_text)
                }
                IconKind::Bar if !chrome_button && response.is_pointer_button_down_on() => {
                    (Some(p.pressed), None, p.text)
                }
                IconKind::Bar if hot => (Some(p.hover), None, p.text),
                IconKind::Bar => (None, None, p.icon),
                IconKind::Rail if selected => (Some(p.card), Some(p.card_border), p.text),
                IconKind::Rail if hot => (Some(p.hover), None, p.text),
                IconKind::Rail => (None, None, p.text_faint),
            };
            let tint = if titlebar { p.text_dim } else { tint };
            let glyph = if custom_glyph {
                let glyph = size / crate::ui_scale::of(ui.ctx()).density as f32
                    * chrome.style.button_icon_share as f32;
                glyph.round()
            } else {
                geometry.glyph
            };
            let (radius, line) = if custom_glyph {
                (
                    f32::from(chrome.metrics.radius_sm),
                    chrome.style.hairline_width as f32,
                )
            } else {
                (tokens::ICON_RADIUS, tokens::BORDER_WIDTH)
            };
            Face {
                radius,
                fill,
                border: outline.map_or(Stroke::NONE, |ink| Stroke::new(line, ink)),
                focus: if !chrome_button && response.has_focus() {
                    Stroke::new(tokens::FOCUS_WIDTH, p.accent)
                } else {
                    Stroke::NONE
                },
                ink: tint,
            }
            .paint(ui, rect, None, Some((icon, glyph)));
        }
        match tooltip {
            Some(text) => response.with_tooltip(text),
            None => response,
        }
    }
}

/// `icon`, `side` points square, centred on `centre` and tinted `tint`, in
/// the context's icon stroke.
pub fn paint_icon(ui: &Ui, icon: Icon, centre: egui::Pos2, side: f32, tint: Color32) {
    let rect =
        Rect::from_center_size(centre, Vec2::splat(side)).round_to_pixels(ui.pixels_per_point());
    icons::image_of(ui.ctx(), icon, side, tint).paint_at(ui, rect);
}

/// The two push-button kinds (§3.13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The default action: `primary_bg` with `primary_text` ink.
    Primary,
    Secondary,
}

/// A dialog push button.
#[must_use = "add it with `ui.add`"]
pub struct PushButton {
    label: String,
    kind: Kind,
    min_width: f32,
    size: ButtonSize,
    icon: Option<Icon>,
}

impl PushButton {
    pub fn primary(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: Kind::Primary,
            min_width: 0.0,
            size: ButtonSize::default(),
            icon: None,
        }
    }

    pub fn secondary(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: Kind::Secondary,
            min_width: 0.0,
            size: ButtonSize::default(),
            icon: None,
        }
    }

    /// At least `width` wide.
    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    pub fn control_size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Intrinsic width for containers that measure before placing the widget.
    pub fn width(&self, ui: &Ui) -> f32 {
        self.layout(ui).1.x
    }

    fn layout(&self, ui: &Ui) -> (Arc<egui::Galley>, Vec2) {
        let galley = ui.painter().layout_no_wrap(
            self.label.clone(),
            label_font(ui.ctx()),
            Color32::PLACEHOLDER,
        );
        let geometry = tokens::ButtonGeometry::for_size(self.size);
        let icon_width = self.icon.map_or(0.0, |_| geometry.icon + tokens::ICON_GAP);
        // Keep existing live padding edits relative to the shipped face.
        let density = crate::ui_scale::of(ui.ctx()).density;
        let padding_adjustment = (Chrome::of(ui.ctx()).style.button_push_padding / density
            - crate::style::default_tokens().button_push_padding)
            as f32;
        let padding = (2.0 * geometry.padding() + padding_adjustment).max(0.0);
        let size = vec2(
            (galley.size().x + icon_width + padding).max(self.min_width),
            geometry.height.max(galley.size().y),
        );
        (galley, size)
    }
}

pub fn label_font(ctx: &egui::Context) -> FontId {
    crate::fonts::bound(ctx, FontId::proportional(tokens::LABEL_SIZE))
}

impl Widget for PushButton {
    fn ui(self, ui: &mut Ui) -> Response {
        let chrome = Chrome::of(ui.ctx());
        let (style, p) = (&chrome.style, &chrome.palette);
        let (galley, size) = self.layout(ui);
        let (rect, response) =
            ui.allocate_exact_size(size, crate::titlebar::sense(ui, Sense::click()));
        response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), &self.label));
        if !ui.is_rect_visible(rect) {
            return response;
        }
        let pressed = response.is_pointer_button_down_on();
        let hovered = response.hovered();
        let (fill, border, ink) = match self.kind {
            Kind::Primary => {
                // Primary hover and pressed opacities (§1.4).
                let [hover, press] = chrome.metrics.primary_alpha;
                let alpha = if pressed {
                    press
                } else if hovered {
                    hover
                } else {
                    1.0
                };
                (
                    Some(p.primary_bg.gamma_multiply(alpha)),
                    Stroke::NONE,
                    p.primary_text,
                )
            }
            Kind::Secondary if style.secondary_button == SecondaryButton::Outline => {
                let outline = if hovered || pressed {
                    p.text
                } else {
                    p.text_dim
                };
                let fill = if pressed {
                    Some(p.pressed)
                } else {
                    hovered.then_some(p.hover)
                };
                (fill, Stroke::new(tokens::BORDER_WIDTH, outline), p.text)
            }
            Kind::Secondary => {
                // "85% when pressed" is read as the hover fill at 85%, the
                // primary's pressed rule (§3.13; undetermined, §5.4).
                let fill = if pressed {
                    p.hover.gamma_multiply(chrome.metrics.primary_alpha[1])
                } else if hovered {
                    p.hover
                } else {
                    p.field
                };
                (
                    Some(fill),
                    Stroke::new(tokens::BORDER_WIDTH, p.field_border),
                    p.text,
                )
            }
        };
        Face {
            radius: size.y / 2.0,
            fill,
            border,
            focus: if response.has_focus() {
                Stroke::new(tokens::FOCUS_WIDTH, p.accent)
            } else {
                Stroke::NONE
            },
            ink,
        }
        .paint(
            ui,
            rect,
            Some(galley),
            self.icon
                .map(|icon| (icon, tokens::ButtonGeometry::for_size(self.size).icon)),
        );
        response
    }
}

/// The keyboard focus ring round `rect` of corner radius `radius` (§3.13):
/// 2 pt `accent`, 2 pt outside, its radius grown to match.
pub fn focus_ring(ui: &Ui, rect: Rect, radius: f32, chrome: &Chrome) {
    let ring = rect.expand(crate::chrome::Chrome::of(ui.ctx()).style.focus_offset as f32);
    let corner = CornerRadius::same(
        (radius + crate::chrome::Chrome::of(ui.ctx()).style.focus_offset as f32).round() as u8,
    );
    ui.painter().rect_stroke(
        ring,
        corner,
        Stroke::new(
            crate::chrome::Chrome::of(ui.ctx()).style.focus_ring as f32,
            chrome.palette.accent,
        ),
        StrokeKind::Inside,
    );
}

/// A frameless link: a 14 pt icon and a 12 pt `text_dim` label, `text` on
/// hover (the hover ink is undetermined, §5.4).
#[must_use = "add it with `ui.add`"]
pub struct Link {
    icon: Icon,
    label: String,
}

impl Link {
    pub fn new(icon: Icon, label: impl Into<String>) -> Self {
        Self {
            icon,
            label: label.into(),
        }
    }

    /// The width it takes in a row.
    pub fn width(ui: &Ui, label: &str) -> f32 {
        let font = egui::FontId::proportional(
            crate::chrome::Chrome::of(ui.ctx()).style.button_link_size as f32,
        );
        crate::chrome::Chrome::of(ui.ctx()).style.button_link_icon as f32
            + crate::chrome::Chrome::of(ui.ctx()).style.link_gap as f32
            + ui.painter()
                .layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER)
                .size()
                .x
    }
}

impl Widget for Link {
    fn ui(self, ui: &mut Ui) -> Response {
        let font = egui::FontId::proportional(
            crate::chrome::Chrome::of(ui.ctx()).style.button_link_size as f32,
        );
        let galley = ui
            .painter()
            .layout_no_wrap(self.label.clone(), font, Color32::PLACEHOLDER);
        let size = vec2(
            crate::chrome::Chrome::of(ui.ctx()).style.button_link_icon as f32
                + crate::chrome::Chrome::of(ui.ctx()).style.link_gap as f32
                + galley.size().x,
            ui.spacing().interact_size.y,
        );
        let (rect, response) =
            ui.allocate_exact_size(size, crate::titlebar::sense(ui, Sense::click()));
        response.widget_info(|| WidgetInfo::labeled(Role::Link, ui.is_enabled(), &self.label));
        if ui.is_rect_visible(rect) {
            let p = Chrome::of(ui.ctx()).palette;
            let ink = if response.hovered() {
                p.text
            } else {
                p.text_dim
            };
            paint_icon(
                ui,
                self.icon,
                pos2(
                    rect.left()
                        + crate::chrome::Chrome::of(ui.ctx()).style.button_link_icon as f32 / 2.0,
                    rect.center().y,
                ),
                crate::chrome::Chrome::of(ui.ctx()).style.button_link_icon as f32,
                ink,
            );
            let at = pos2(
                rect.left()
                    + crate::chrome::Chrome::of(ui.ctx()).style.button_link_icon as f32
                    + crate::chrome::Chrome::of(ui.ctx()).style.link_gap as f32,
                rect.center().y - galley.size().y / 2.0,
            );
            ui.painter()
                .galley(at.round_to_pixels(ui.pixels_per_point()), galley, ink);
        }
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    }
}

/// A selectable label (list rows, chips, tabs, combo items) that keeps its
/// place on hover. Use it instead of `Ui::selectable_label`.
///
/// egui lays out a frame's stroke inside its margin, and `button_style`
/// takes the stroke width back off the padding so a framed widget is the
/// same size in every state. `selectable_label` draws no frame while it is
/// inactive and unselected, though, and keeps the reduced padding: with
/// the chrome's 1 pt stroke at rest, every such row grew by the stroke on
/// hover and its text moved right and down. Here the frame is always laid
/// out, with a transparent fill and a transparent 1 pt border at rest, so
/// hover only changes colours.
pub fn selectable(ui: &mut Ui, selected: bool, text: impl Into<egui::WidgetText>) -> Response {
    let button = egui::Button::selectable(selected, text).frame_when_inactive(true);
    if selected {
        return ui.add(button);
    }
    let rest = ui.visuals().widgets.inactive;
    {
        let inactive = &mut ui.visuals_mut().widgets.inactive;
        inactive.weak_bg_fill = Color32::TRANSPARENT;
        inactive.bg_stroke.color = Color32::TRANSPARENT;
    }
    let response = ui.add(button);
    ui.visuals_mut().widgets.inactive = rest;
    response
}

/// The installed value of the former `ICON_BUTTON` constant.
pub fn icon_button_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.icon_button as f32
}

/// The installed value of the former `PUSH_SIZE` constant.
pub fn push_size_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.push_label_size as f32
}

/// The installed value of the former `FOCUS_RING` constant.
pub fn focus_ring_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.focus_ring as f32
}

/// The installed value of the former `FOCUS_OFFSET` constant.
pub fn focus_offset_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.focus_offset as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Adds one widget and returns its response.
    type Add = fn(&mut Ui) -> Response;

    /// A context styled for `context`.
    fn styled(context: design::DesignContext) -> egui::Context {
        let ctx = egui::Context::default();
        crate::install(&ctx, &crate::Theme::for_context(context));
        ctx
    }

    /// The rect a widget takes at rest and while hovered, in the default
    /// design.
    fn rest_and_hover(add: Add) -> (Rect, Rect) {
        rest_and_hover_in(&styled(design::DesignContext::default()), add)
    }

    /// The rect a widget takes at rest and while hovered in `ctx`. The
    /// pointer leaves first, so a context can measure one widget after
    /// another.
    fn rest_and_hover_in(ctx: &egui::Context, add: Add) -> (Rect, Rect) {
        let frame = |ctx: &egui::Context, input: egui::RawInput| {
            let mut rect = Rect::NOTHING;
            let mut output = ctx.run_ui(input, |ui| {
                ui.horizontal(|ui| rect = add(ui).rect);
            });
            output.textures_delta.clear();
            rect
        };
        let away = egui::RawInput {
            events: vec![egui::Event::PointerGone],
            ..Default::default()
        };
        frame(ctx, away.clone());
        let rest = frame(ctx, away);
        let hover = egui::RawInput {
            events: vec![egui::Event::PointerMoved(rest.center())],
            ..Default::default()
        };
        frame(ctx, hover.clone());
        let hovered = frame(ctx, hover);
        (rest, hovered)
    }

    #[test]
    fn a_selectable_keeps_its_place_on_hover() {
        let (rest, hovered) = rest_and_hover(|ui| selectable(ui, false, "Applications"));
        assert_eq!(rest, hovered);
        // Selected rows are framed in every state already.
        let (rest, hovered) = rest_and_hover(|ui| selectable(ui, true, "Applications"));
        assert_eq!(rest, hovered);
    }

    #[test]
    fn every_widget_keeps_its_place_on_hover() {
        use design::{DesignContext, Mode, Scheme};
        let widgets: [(&str, Add); 12] = [
            ("button", |ui| ui.button("Find next")),
            ("small_button", |ui| ui.small_button("Dismiss")),
            ("frameless image", |ui| {
                let image = icons::image_of(ui.ctx(), Icon::Ellipsis, 16.0, Color32::PLACEHOLDER);
                ui.add(egui::Button::image(image).frame(false))
            }),
            ("selectable", |ui| selectable(ui, false, "Applications")),
            ("icon", |ui| ui.add(IconButton::new(Icon::Ellipsis))),
            ("rail icon", |ui| {
                ui.add(IconButton::new(Icon::Ellipsis).rail())
            }),
            ("primary", |ui| ui.add(PushButton::primary("Apply"))),
            ("secondary", |ui| ui.add(PushButton::secondary("Cancel"))),
            ("label", |ui| ui.label("Published")),
            ("weak wrapped label", |ui| {
                ui.add(egui::Label::new(egui::RichText::new("Select an app").weak()).wrap())
            }),
            ("label with a tooltip", |ui| {
                ui.label("Update")
                    .with_tooltip("A newer release is published")
            }),
            ("section label", |ui| {
                crate::panel::section_label(ui, "Scheme")
            }),
        ];
        let mut moved = Vec::new();
        for scheme in Scheme::ALL {
            for mode in [Mode::Light, Mode::Dark] {
                let ctx = styled(DesignContext {
                    scheme,
                    mode,
                    ..DesignContext::default()
                });
                for (name, add) in widgets {
                    let (rest, hovered) = rest_and_hover_in(&ctx, add);
                    if rest != hovered {
                        moved.push(format!(
                            "{name} in {scheme:?} {mode:?}: {rest:?} -> {hovered:?}"
                        ));
                    }
                }
            }
        }
        assert!(moved.is_empty(), "moved on hover:\n{}", moved.join("\n"));
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn egui_selectable_label_keeps_its_place_on_hover() {
        // egui 0.37 fixes the former hover-dependent size change.
        let (rest, hovered) = rest_and_hover(|ui| ui.selectable_label(false, "Applications"));
        assert_eq!(rest, hovered);
    }

    #[test]
    fn push_buttons_follow_the_style() {
        use design::{DesignContext, Scheme};
        let height = |scheme| {
            Chrome::for_theme(&crate::Theme::for_context(DesignContext {
                scheme,
                ..DesignContext::default()
            }))
            .metrics
            .push_height
        };
        assert_eq!(
            (
                height(Scheme::Ocean),
                height(Scheme::Forest),
                height(Scheme::Mono)
            ),
            (30.0, 30.0, 30.0)
        );
    }

    #[test]
    fn the_icon_is_about_half_the_box() {
        assert_eq!(
            (crate::style::default_tokens().icon_button as f32
                * crate::style::default_tokens().button_icon_share as f32)
                .round(),
            15.0
        );
        assert_eq!(
            (22.0 * crate::style::default_tokens().button_icon_share as f32).round(),
            11.0
        );
    }
}
