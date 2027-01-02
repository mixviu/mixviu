// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! On/off controls (chrome specification §3.16): the checkbox, the Studio
//! switch, and [`Toggle`], the style's on/off control: the checkbox in Pro
//! (every Pro on/off toggle is one) and the switch otherwise.
//!
// Adapted from craft-libs crates/ui-contract/src/primitives/glyph.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

//! **Checkbox.** A 16 pt box at radius 3 and its label 4 pt after in
//! `text_dim`; the label is part of the click target. Off: `field` with a
//! 1.5 pt outline inside, `text_faint` (`text_dim` on hover). On: `accent`
//! with a white 1.5 pt tick.
//!
//! **Switch.** A 32 x 16 fully round track, `accent` on and `field_border`
//! off (Classic: a sunken bevel box in `accent` or `field`), and a white
//! knob of radius 6 whose centre travels from 8 pt in on the left to
//! 8 pt in on the right over egui's animation time. The label follows,
//! `text` on and `text_dim` off.

use crate::chrome::{self, Chrome};
use crate::tooltip::TooltipResponse;
use design::family::style::{Switch as SwitchStyle, Toggle as ToggleStyle};
use egui::accesskit::Action;
use egui::emath::GuiRounding;
use egui::{
    Color32, Event, Key, PointerButton, Rect, Response, Role, Sense, Stroke, StrokeKind, TextStyle,
    Ui, Vec2, Widget, WidgetInfo, pos2, vec2,
};

/// Whether this frame's activation should flip a control with two states.
///
/// Egui reports a click for every auto-repeat of a Space or Enter held on the
/// focused control, which would leave it in whichever state the last repeat
/// gave it. Repeats alone do not count. The first press does, and so does a
/// click from the pointer or from an accessibility client.
pub fn flipped(response: &Response) -> bool {
    response.clicked()
        && (response.clicked_by(PointerButton::Primary)
            || response.ctx.input(|i| {
                if i.has_accesskit_action_request(response.id, Action::Click) {
                    return true;
                }
                let mut held = false;
                for event in &i.events {
                    if let Event::Key {
                        key: Key::Space | Key::Enter,
                        pressed: true,
                        repeat,
                        ..
                    } = event
                    {
                        if !repeat {
                            return true;
                        }
                        held = true;
                    }
                }
                !held
            }))
}

/// A checkbox.
#[must_use = "add it with `ui.add`"]
pub struct Checkbox<'a> {
    checked: &'a mut bool,
    label: String,
}

impl<'a> Checkbox<'a> {
    pub fn new(checked: &'a mut bool, label: impl Into<String>) -> Self {
        Self {
            checked,
            label: label.into(),
        }
    }
}

/// The control's rect and its label galley, laid out in one row of the
/// interact height with the label `LABEL_GAP` after `control`.
fn row(
    ui: &mut Ui,
    control: Vec2,
    label: &str,
    checked: bool,
    role: Role,
) -> (Rect, Response, Option<std::sync::Arc<egui::Galley>>) {
    let chrome = Chrome::of(ui.ctx());
    let gap = chrome.style.space_sm as f32;
    let width = if ui.layout().main_wrap {
        ui.max_rect().width()
    } else {
        ui.available_width()
    };
    let room = (width - control.x - gap).max(0.0);
    let galley = (!label.is_empty()).then(|| {
        let font = TextStyle::Body.resolve(ui.style());
        let mut job = egui::text::LayoutJob::single_section(
            label.to_owned(),
            egui::TextFormat::simple(font, Color32::PLACEHOLDER),
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(room);
        ui.painter().layout_job(job)
    });
    // Without room for even one letter the label is left to the tooltip. A
    // layout may exceed its limit by a fraction of a point.
    let galley = galley.filter(|g| g.size().x <= room + 1.0);
    let elided = !label.is_empty() && galley.as_ref().is_none_or(|g| g.elided);
    let width = control.x + galley.as_ref().map_or(0.0, |g| gap + g.size().x.min(room));
    let height = (chrome.style.control_small as f32)
        .max(control.y)
        .max(galley.as_ref().map_or(0.0, |g| g.size().y));
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    response.widget_info(|| WidgetInfo::selected(role, ui.is_enabled(), checked, label));
    let control = Rect::from_min_size(
        pos2(rect.left(), rect.center().y - control.y / 2.0),
        control,
    );
    (
        control.round_to_pixels(ui.pixels_per_point()),
        if elided {
            response.with_tooltip(label)
        } else {
            response
        },
        galley,
    )
}

/// egui normally applies the disabled fade when creating the UI scope. Cap
/// the opacity here so local visuals cannot bypass the token or stack it twice.
fn choice_painter(ui: &Ui, response: &Response, chrome: &Chrome) -> egui::Painter {
    let mut painter = ui.painter().clone();
    if !response.enabled() {
        painter.set_opacity(painter.opacity().min(chrome.style.disabled_alpha as f32));
    }
    painter
}

fn paint_label(
    painter: &egui::Painter,
    control: Rect,
    galley: Option<std::sync::Arc<egui::Galley>>,
    ink: Color32,
) {
    if let Some(galley) = galley {
        let at = pos2(
            control.right() + Chrome::of(painter.ctx()).style.space_sm as f32,
            control.center().y - galley.size().y / 2.0,
        );
        painter.galley(at.round_to_pixels(painter.pixels_per_point()), galley, ink);
    }
}

/// The tick inside a checkbox, expressed as fractions of the mark bounds.
pub fn tick(b: Rect) -> [egui::Pos2; 3] {
    [(0.22, 0.52), (0.42, 0.72), (0.78, 0.30)].map(|(x, y)| b.min + vec2(x, y) * b.size())
}

impl Widget for Checkbox<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let (b, mut response, galley) = row(
            ui,
            Vec2::splat(crate::chrome::Chrome::of(ui.ctx()).style.checkbox_box as f32),
            &self.label,
            *self.checked,
            Role::CheckBox,
        );
        if flipped(&response) {
            *self.checked = !*self.checked;
            response.mark_changed();
        }
        if ui.is_rect_visible(response.rect) {
            let chrome = Chrome::of(ui.ctx());
            let p = &chrome.palette;
            let painter = choice_painter(ui, &response, &chrome);
            let outline = if response.hovered() {
                p.text_dim
            } else {
                p.text_faint
            };
            paint_box(&painter, p, b, *self.checked, outline);
            if response.hovered() && *self.checked {
                painter.rect_stroke(
                    b,
                    chrome.style.toggle_box_radius as f32,
                    Stroke::new(chrome.style.toggle_outline as f32, outline),
                    StrokeKind::Inside,
                );
            }
            paint_label(&painter, b, galley, p.text_dim);
            if response.has_focus() && response.enabled() {
                chrome::control_focus_ring(ui, b, chrome.style.toggle_box_radius as f32, &chrome);
            }
        }
        response
    }
}

/// A checkbox's box `b` as [`Checkbox`] draws it, with `outline` round an
/// unchecked one: also the read-only mark of a Markdown task.
pub fn paint_box(
    painter: &egui::Painter,
    p: &chrome::Palette,
    b: Rect,
    checked: bool,
    outline: Color32,
) {
    if checked {
        painter.rect_filled(
            b,
            Chrome::of(painter.ctx()).style.toggle_box_radius as f32,
            p.accent,
        );
        painter.add(egui::Shape::line(
            tick(b).to_vec(),
            Stroke::new(
                Chrome::of(painter.ctx()).style.toggle_tick as f32,
                crate::style::token_colour(Chrome::of(painter.ctx()).style.toggle_mark),
            ),
        ));
    } else {
        painter.rect_filled(
            b,
            Chrome::of(painter.ctx()).style.toggle_box_radius as f32,
            p.field,
        );
        painter.rect_stroke(
            b,
            Chrome::of(painter.ctx()).style.toggle_box_radius as f32,
            Stroke::new(
                Chrome::of(painter.ctx()).style.toggle_outline as f32,
                outline,
            ),
            StrokeKind::Inside,
        );
    }
}

/// A labelled radio choice.
pub fn radio(ui: &mut Ui, selected: bool, label: &str) -> Response {
    let side = box_of(ui.ctx());
    let (mark, response, galley) = row(ui, Vec2::splat(side), label, selected, Role::RadioButton);
    paint_radio(ui, mark, &response, selected, None);
    let chrome = Chrome::of(ui.ctx());
    paint_label(
        &choice_painter(ui, &response, &chrome),
        mark,
        galley,
        chrome.palette.text,
    );
    response
}

/// Palette roles for a radio indicator on a surface with its own palette.
pub struct RadioAppearance {
    pub selected: Color32,
    pub well: Color32,
    pub outline: Color32,
    pub hover: Color32,
    pub dot: Color32,
}

/// Paint a radio indicator for a row that owns the response and its label.
pub fn paint_radio(
    ui: &Ui,
    mark: Rect,
    response: &Response,
    selected: bool,
    appearance: Option<RadioAppearance>,
) {
    let chrome = Chrome::of(ui.ctx());
    let p = &chrome.palette;
    let painter = choice_painter(ui, response, &chrome);
    let appearance = appearance.unwrap_or_else(|| RadioAppearance {
        selected: p.accent,
        well: p.field,
        outline: p.text_faint,
        hover: p.text_dim,
        dot: crate::style::token_colour(chrome.style.toggle_mark),
    });
    let radius = mark.height() / 2.0;
    let fill = if selected {
        appearance.selected
    } else {
        appearance.well
    };
    let outline = if response.hovered() {
        appearance.hover
    } else {
        appearance.outline
    };
    painter.rect_filled(mark, radius, fill);
    if !selected || response.hovered() {
        painter.rect_stroke(
            mark,
            radius,
            Stroke::new(chrome.style.toggle_outline as f32, outline),
            StrokeKind::Inside,
        );
    }
    if selected {
        painter.circle_filled(mark.center(), mark.height() * 0.25, appearance.dot);
    }
    if response.has_focus() && response.enabled() {
        chrome::control_focus_ring(ui, mark, radius, &chrome);
    }
}

/// A switch.
#[must_use = "add it with `ui.add`"]
pub struct Switch<'a> {
    on: &'a mut bool,
    label: String,
    appearance: Option<SwitchAppearance>,
    accessible_label: Option<String>,
}

/// Palette roles for switches on surfaces with their own palette.
#[derive(Clone, Copy)]
pub struct SwitchAppearance {
    pub on: Color32,
    pub off: Color32,
    pub hover: Color32,
    pub thumb: Color32,
}

impl<'a> Switch<'a> {
    pub fn new(on: &'a mut bool, label: impl Into<String>) -> Self {
        Self {
            on,
            label: label.into(),
            appearance: None,
            accessible_label: None,
        }
    }

    pub fn appearance(mut self, appearance: SwitchAppearance) -> Self {
        self.appearance = Some(appearance);
        self
    }

    pub fn accessible_label(mut self, label: impl Into<String>) -> Self {
        self.accessible_label = Some(label.into());
        self
    }
}

/// The knob centre's x along `track` at animation position `t` (0 off, 1 on).
pub fn knob_x(track: Rect, t: f32) -> f32 {
    knob_x_with_inset(
        track,
        t,
        crate::style::default_tokens().toggle_knob_inset as f32,
    )
}

fn knob_x_with_inset(track: Rect, t: f32, inset: f32) -> f32 {
    egui::lerp(track.left() + inset..=track.right() - inset, t)
}

/// The inline control and placed scene leaf share a slide and a round
/// track. Their owners choose the colours, geometry and hover treatment.
pub struct RoundSwitch {
    pub on: Color32,
    pub off: Color32,
    pub hover: Option<Stroke>,
    pub thumb: Color32,
    pub thumb_radius: f32,
    pub inset: f32,
}

fn switch_centre(
    painter: &egui::Painter,
    track: Rect,
    id: egui::Id,
    on: bool,
    motion: bool,
    inset: f32,
) -> egui::Pos2 {
    let t = crate::scene_motion::scalar(
        painter.ctx(),
        id.with("slide"),
        if on { 1.0 } else { 0.0 },
        160.0,
        motion,
    );
    pos2(knob_x_with_inset(track, t, inset), track.center().y)
}

impl RoundSwitch {
    pub fn paint(self, painter: &egui::Painter, track: Rect, id: egui::Id, on: bool, motion: bool) {
        let centre = switch_centre(painter, track, id, on, motion, self.inset);
        let radius = track.height() / 2.0;
        painter.rect_filled(track, radius, if on { self.on } else { self.off });
        if let Some(hover) = self.hover {
            painter.rect_stroke(track, radius, hover, StrokeKind::Inside);
        }
        painter.circle_filled(centre, self.thumb_radius, self.thumb);
    }
}

impl Widget for Switch<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let (track, mut response, galley) = row(
            ui,
            vec2(
                crate::chrome::Chrome::of(ui.ctx()).style.switch_track_w as f32,
                crate::chrome::Chrome::of(ui.ctx()).style.switch_track_h as f32,
            ),
            &self.label,
            *self.on,
            Role::Switch,
        );
        if flipped(&response) {
            *self.on = !*self.on;
            response.mark_changed();
        }
        if let Some(label) = self.accessible_label.as_deref() {
            response.widget_info(|| {
                WidgetInfo::selected(Role::Switch, ui.is_enabled(), *self.on, label)
            });
        }
        if ui.is_rect_visible(response.rect) {
            let chrome = Chrome::of(ui.ctx());
            let p = &chrome.palette;
            let motion = ui.style().animation_time != 0.0;
            let painter = choice_painter(ui, &response, &chrome);
            let inset = chrome.style.toggle_knob_inset as f32;
            if chrome.style.switch == SwitchStyle::Block {
                let centre = switch_centre(&painter, track, response.id, *self.on, motion, inset);
                // Classic's knob is undetermined (§5.4): a raised `card`
                // block the knob's diameter square, as its slider knob is.
                painter.rect_filled(
                    track,
                    Chrome::of(ui.ctx()).style.square_radius,
                    if *self.on { p.accent } else { p.field },
                );
                chrome::bevel(&painter, track, false, p);
                let knob = Rect::from_center_size(
                    centre,
                    Vec2::splat(2.0 * crate::chrome::Chrome::of(ui.ctx()).style.toggle_knob as f32),
                )
                .round_to_pixels(ui.pixels_per_point());
                painter.rect_filled(knob, Chrome::of(ui.ctx()).style.square_radius, p.card);
                chrome::bevel(&painter, knob, true, p);
            } else {
                let appearance = self.appearance.unwrap_or_else(|| SwitchAppearance {
                    on: p.accent,
                    off: p.field_border,
                    hover: p.text_faint,
                    thumb: crate::style::token_colour(chrome.style.toggle_mark),
                });
                RoundSwitch {
                    on: appearance.on,
                    off: appearance.off,
                    hover: response
                        .hovered()
                        .then(|| Stroke::new(chrome.style.hairline_width as f32, appearance.hover)),
                    thumb: appearance.thumb,
                    thumb_radius: chrome.style.toggle_knob as f32,
                    inset,
                }
                .paint(&painter, track, response.id, *self.on, motion);
            }
            if response.has_focus() && response.enabled() {
                chrome::control_focus_ring(ui, track, track.height() / 2.0, &chrome);
            }
            paint_label(
                &painter,
                track,
                galley,
                if *self.on { p.text } else { p.text_dim },
            );
        }
        response
    }
}

/// The style's on/off toggle: a [`Checkbox`] (Pro) or a [`Switch`].
#[must_use = "add it with `ui.add`"]
pub struct Toggle<'a> {
    on: &'a mut bool,
    label: String,
}

impl<'a> Toggle<'a> {
    pub fn new(on: &'a mut bool, label: impl Into<String>) -> Self {
        Self {
            on,
            label: label.into(),
        }
    }
}

impl Widget for Toggle<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        match Chrome::of(ui.ctx()).style.toggle {
            ToggleStyle::Checkbox => ui.add(Checkbox::new(self.on, self.label)),
            ToggleStyle::Switch => ui.add(Switch::new(self.on, self.label)),
        }
    }
}

/// The installed value of the former `BOX` constant.
pub fn box_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.checkbox_box as f32
}

/// The installed value of the former `TRACK` constant.
pub fn track_of(ctx: &egui::Context) -> Vec2 {
    vec2(
        crate::chrome::Chrome::of(ctx).style.switch_track_w as f32,
        crate::chrome::Chrome::of(ctx).style.switch_track_h as f32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tick_follows_the_specified_path() {
        let b = Rect::from_min_size(
            pos2(0.0, 0.0),
            Vec2::splat(crate::style::default_tokens().checkbox_box as f32),
        );
        assert_eq!(
            tick(b),
            [pos2(3.52, 8.32), pos2(6.72, 11.52), pos2(12.48, 4.8)]
        );
    }

    #[test]
    fn the_knob_travels_between_its_insets() {
        let track = Rect::from_min_size(
            pos2(10.0, 0.0),
            vec2(
                crate::style::default_tokens().switch_track_w as f32,
                crate::style::default_tokens().switch_track_h as f32,
            ),
        );
        assert_eq!(knob_x(track, 0.0), 18.0);
        assert_eq!(knob_x(track, 1.0), 34.0);
    }

    #[test]
    fn a_long_label_ends_where_its_row_ends() {
        let ctx = egui::Context::default();
        chrome::install(&ctx, &Chrome::for_theme(&crate::Theme::embedded()));
        let long = "Show the traffic of every service on this desk";
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(260.0, 200.0));
        let row = egui::Layout::left_to_right(egui::Align::Center);
        for layout in [
            row,
            row.with_main_wrap(true),
            egui::Layout::top_down(egui::Align::Min),
        ] {
            // Down to a row with no room for anything but the control.
            for (taken, switch, label) in (120..=244).step_by(4).flat_map(|taken| {
                [true, false]
                    .map(|switch| (taken, switch, long))
                    .into_iter()
                    .chain([true, false].map(|switch| (taken, switch, "W")))
            }) {
                let control = if switch { 32 } else { 16 };
                let left = 260 - taken;
                if left < control {
                    continue;
                }
                let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let builder = egui::UiBuilder::new().max_rect(area).layout(layout);
                    ui.scope_builder(builder, |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.allocate_exact_size(vec2(taken as f32, 20.0), Sense::hover());
                        let mut on = true;
                        let rect = if switch {
                            ui.add(Switch::new(&mut on, label)).rect
                        } else {
                            ui.add(Checkbox::new(&mut on, label)).rect
                        };
                        assert!(rect.right() <= area.right() + 0.5, "{layout:?} {rect}");
                        if layout.main_wrap && label == long {
                            assert!(rect.top() >= 20.0 && rect.width() > 200.0);
                        }
                    });
                });
                let mut drawn = false;
                for shape in &output.shapes {
                    if let egui::Shape::Text(text) = &shape.shape {
                        drawn = true;
                        let right = text.pos.x + text.galley.size().x;
                        assert!(right <= area.right() + 1.0, "{layout:?} {taken} {right}");
                    }
                }
                // Only a row that can't wrap runs out of room.
                let tight = layout.is_horizontal() && !layout.main_wrap && left < control + 4 + 16;
                assert!(drawn || tight, "{layout:?} {taken} {switch}");
                output.drop_without_applying_deltas();
            }
        }
    }

    #[test]
    fn disabled_switch_paints_track_and_thumb_at_the_token_alpha() {
        let ctx = egui::Context::default();
        let chrome = Chrome::for_theme(&crate::Theme::embedded());
        chrome::install(&ctx, &chrome);
        let alpha = chrome.style.disabled_alpha as f32;
        let size = track_of(&ctx);
        let palette = &chrome.palette;
        let thumb = crate::style::token_colour(chrome.style.toggle_mark);

        for egui_alpha in [alpha, 1.0] {
            for (mut on, track) in [(true, palette.accent), (false, palette.field_border)] {
                let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    ui.visuals_mut().disabled_alpha = egui_alpha;
                    assert!(!ui.add_enabled(false, Switch::new(&mut on, "")).enabled());
                });
                assert!(output.shapes.iter().any(|shape| matches!(
                    &shape.shape,
                    egui::Shape::Rect(rect) if rect.rect.size() == size
                        && rect.fill == track.gamma_multiply(alpha)
                )));
                assert!(output.shapes.iter().any(|shape| matches!(
                    &shape.shape,
                    egui::Shape::Circle(circle) if circle.fill == thumb.gamma_multiply(alpha)
                )));
                output.drop_without_applying_deltas();
            }
        }
    }

    #[test]
    fn disabled_checkbox_and_radio_paint_their_marks_at_the_token_alpha() {
        let ctx = egui::Context::default();
        let chrome = Chrome::for_theme(&crate::Theme::embedded());
        chrome::install(&ctx, &chrome);
        let alpha = chrome.style.disabled_alpha as f32;
        let fill = chrome.palette.accent.gamma_multiply(alpha);
        let ink = crate::style::token_colour(chrome.style.toggle_mark).gamma_multiply(alpha);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.visuals_mut().disabled_alpha = 1.0;
            ui.add_enabled_ui(false, |ui| {
                let mut checked = true;
                ui.add(Checkbox::new(&mut checked, ""));
                radio(ui, true, "");
            });
        });
        assert_eq!(
            output
                .shapes
                .iter()
                .filter(|shape| matches!(
                    &shape.shape, egui::Shape::Rect(rect) if rect.fill == fill
                ))
                .count(),
            2
        );
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Path(path)
                if matches!(&path.stroke.color, egui::epaint::ColorMode::Solid(colour) if *colour == ink)
        )));
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Circle(circle) if circle.fill == ink
        )));
        output.drop_without_applying_deltas();
    }
}
