// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Sliders (chrome specification §3.18).
//!
//! A slider is a 24 pt row, the full width it is given (at least 60). Its
//! track is inset 6 pt each side: 3 pt high in `field_border` at radius 2
//! with the part left of the knob in `text_dim` (Classic: `accent`), or
//! 5 pt high for a gradient track. The knob is a 6 pt `#ECECEC` disc with
//! a 1 pt `#282828` ring in Pro, a 6 pt white disc in Studio, and a 10 x 16
//! raised `card` block in Classic; round knobs cast a black shadow (90/255,
//! half a point larger, 1 pt down). Hovered or dragged, a 2 pt `accent_soft`
//! halo of radius 9.5 rings the knob.
//!
//! Two optional gestures, for dialogs: a double-click (within 0.5 s and
//! 6 pt, nothing else between, counted the Windows way, so a third click
//! starts over) resets the value, and each wheel notch steps it (x10 with
//! Shift).
//!
//! A focused slider steps with Left and Right (x10 with Shift), and takes
//! AccessKit Increment, Decrement and SetValue, advertising its bounds and
//! step, so an agent or a screen reader adjusts it without a pointer.
//!
//! [`row`] is the slider row: the label in `text_dim` at the left and a
//! 74 pt value field at the right, the slider below, and 4 pt after.

use crate::chrome::{self, Chrome};
use crate::field::{self, ValueField};
use design::family::style::{Knob, SliderFill};
use egui::accesskit::{Action, ActionData};
use egui::emath::GuiRounding;
use egui::{
    Color32, Event, EventFilter, Key, Mesh, Pos2, Rect, Response, Sense, Shape, Stroke, TextStyle,
    Ui, Vec2, Widget, WidgetInfo, pos2, vec2,
};
use std::ops::RangeInclusive;

/// A horizontal slider.
#[must_use = "add it with `ui.add`"]
pub struct Slider<'a> {
    value: &'a mut f64,
    range: RangeInclusive<f64>,
    gradient: Option<Vec<Color32>>,
    reset: Option<f64>,
    wheel_step: Option<f64>,
    step: Option<f64>,
    snap: bool,
    width: Option<f32>,
    vertical_arrows: bool,
    unmodified_arrows: bool,
    label: String,
}

impl<'a> Slider<'a> {
    pub fn new(value: &'a mut f64, range: RangeInclusive<f64>) -> Self {
        Self {
            value,
            range,
            gradient: None,
            reset: None,
            wheel_step: None,
            step: None,
            snap: false,
            width: None,
            vertical_arrows: false,
            unmodified_arrows: false,
            label: String::new(),
        }
    }

    /// One arrow key or AccessKit Increment moves the value by `step`
    /// (default a hundredth of the range).
    pub fn step(mut self, step: f64) -> Self {
        self.step = Some(step);
        self
    }

    /// Snap pointer and accessibility values to steps from the lower bound. A
    /// key or a wheel notch then moves to the next step in its direction, also
    /// from a value between two steps.
    pub fn snap(mut self, step: f64) -> Self {
        self.step = Some(step);
        self.snap = step.is_finite() && step > 0.0;
        self
    }

    /// Set the allocated width instead of filling the available space.
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// Also accept Up and Down in a horizontal form row.
    pub fn vertical_arrows(mut self) -> Self {
        self.vertical_arrows = true;
        self
    }

    /// Leave modified arrow keys to the person's bindings.
    pub fn unmodified_arrows(mut self) -> Self {
        self.unmodified_arrows = true;
        self
    }

    /// A 5 pt gradient track through `stops`, left to right (hue and similar).
    pub fn gradient(mut self, stops: Vec<Color32>) -> Self {
        self.gradient = Some(stops);
        self
    }

    /// A double-click sets `value`.
    pub fn reset_to(mut self, value: f64) -> Self {
        self.reset = Some(value);
        self
    }

    /// While focused, each wheel notch moves the value by `step` (x10 with
    /// Shift), unless the gesture began in the surrounding scroll area.
    pub fn wheel(mut self, step: f64) -> Self {
        self.wheel_step = Some(step);
        self
    }

    /// The accessible name.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }
}

/// Where a pointer at `x` puts the value: the track spans `track`.
pub fn value_at(track: Rect, x: f32, range: &RangeInclusive<f64>) -> f64 {
    let t = f64::from(((x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0));
    range.start() + t * (range.end() - range.start())
}

/// The value's position along `track`.
pub fn x_of(track: Rect, value: f64, range: &RangeInclusive<f64>) -> f32 {
    let span = range.end() - range.start();
    let t = if span == 0.0 {
        0.0
    } else {
        ((value - range.start()) / span).clamp(0.0, 1.0)
    };
    egui::lerp(track.x_range(), t as f32)
}

/// One input to a slider's [`Gesture`], in the order it arrived.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    /// The primary button went down over the slider.
    Press(Pos2),
    Release(Pos2),
    Move(Pos2),
    /// Anything else that adjusts the slider between clicks: a wheel turn,
    /// a key or an AccessKit step or value.
    Interrupt,
}

/// What an input does to the value, applied in order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    /// The knob follows the pointer to this x.
    Follow(f32),
    /// A double click: the value goes back to its default.
    Reset,
}

/// A press waiting for its release.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pending {
    at: Pos2,
    time: f64,
    /// The pointer went beyond the click slop: a drag, not a click.
    moved: bool,
}

/// One slider's pointer gesture, kept across frames and fed every input in
/// the order it arrives, so frames can split or coalesce events freely: a
/// press held, then its release; clicks counted the Windows way (§3.18),
/// the second click within 0.5 s and 6 pt of the first, with nothing
/// between, being a double click and the next starting over.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Gesture {
    pending: Option<Pending>,
    /// The last click, while it can still begin a double click.
    last_click: Option<(f64, Pos2)>,
}

const WHEEL_GESTURE_GAP: f64 = 0.3;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum WheelOwner {
    #[default]
    ScrollArea,
    AwaitingDirection,
    Slider,
}

/// Each slider observes wheel events even outside its bounds. A gesture
/// beginning in the surrounding scroll area cannot be taken over on hover.
#[derive(Clone, Copy, Default)]
struct WheelLatch {
    last: Option<f64>,
    owner: WheelOwner,
    active: bool,
}

impl WheelLatch {
    fn feed(&mut self, time: f64, phase: egui::TouchPhase, delta: Vec2, eligible: bool) -> bool {
        let directional_owner = if delta.y != 0.0 {
            WheelOwner::Slider
        } else {
            WheelOwner::ScrollArea
        };
        if phase == egui::TouchPhase::Start
            || (!self.active && self.last.is_none_or(|last| time - last > WHEEL_GESTURE_GAP))
        {
            self.owner = if !eligible {
                WheelOwner::ScrollArea
            } else if phase == egui::TouchPhase::Start && delta == Vec2::ZERO {
                // A trackpad can begin with a phase marker before reporting motion.
                WheelOwner::AwaitingDirection
            } else {
                directional_owner
            };
        } else if self.owner == WheelOwner::AwaitingDirection && delta != Vec2::ZERO {
            self.owner = directional_owner;
        }
        match phase {
            egui::TouchPhase::Start => self.active = true,
            egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                self.active = false;
                if self.owner == WheelOwner::AwaitingDirection {
                    self.owner = WheelOwner::ScrollArea;
                }
            }
            egui::TouchPhase::Move => {}
        }
        self.last = Some(time);
        self.owner == WheelOwner::Slider
    }
}

impl Gesture {
    /// Feed `input`, arriving at `time`; push what it does to `out`.
    pub fn feed(&mut self, time: f64, input: Input, out: &mut Vec<Effect>) {
        self.feed_with_tokens(time, input, out, &crate::style::default_tokens());
    }

    fn feed_with_tokens(
        &mut self,
        time: f64,
        input: Input,
        out: &mut Vec<Effect>,
        tokens: &design::ResolvedStyle,
    ) {
        match input {
            Input::Press(at) => {
                self.pending = Some(Pending {
                    at,
                    time,
                    moved: false,
                });
                out.push(Effect::Follow(at.x));
            }
            Input::Move(to) => {
                if let Some(pending) = &mut self.pending {
                    out.push(Effect::Follow(to.x));
                    if pending.at.distance(to) > tokens.slider_double_click_distance as f32 {
                        pending.moved = true;
                        self.last_click = None;
                    }
                }
            }
            Input::Release(at) => {
                let Some(pending) = self.pending.take() else {
                    return;
                };
                out.push(Effect::Follow(at.x));
                let click = !pending.moved
                    && pending.at.distance(at) <= tokens.slider_double_click_distance as f32
                    && time - pending.time <= tokens.slider_long_press;
                if !click {
                    self.last_click = None;
                    return;
                }
                match self.last_click {
                    Some((last, from))
                        if time - last <= tokens.slider_double_click
                            && from.distance(at) <= tokens.slider_double_click_distance as f32 =>
                    {
                        self.last_click = None;
                        out.push(Effect::Reset);
                    }
                    _ => self.last_click = Some((time, at)),
                }
            }
            Input::Interrupt => self.last_click = None,
        }
    }
}

impl Widget for Slider<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let Self {
            value,
            range,
            gradient,
            reset,
            wheel_step,
            step,
            snap,
            width,
            vertical_arrows,
            unmodified_arrows,
            label,
        } = self;
        let width = width
            .unwrap_or_else(|| ui.available_width())
            .max(crate::chrome::Chrome::of(ui.ctx()).style.slider_min_width as f32);
        let (rect, mut response) = ui.allocate_exact_size(
            vec2(
                width,
                crate::chrome::Chrome::of(ui.ctx()).style.slider_height as f32,
            ),
            Sense::click_and_drag(),
        );
        let track_x = rect
            .x_range()
            .shrink(crate::chrome::Chrome::of(ui.ctx()).style.slider_inset as f32);
        let before = *value;
        let clamp = |v: f64| v.clamp(*range.start(), *range.end());
        let span = Rect::from_x_y_ranges(track_x, rect.y_range());

        let step = step.unwrap_or_else(|| {
            (range.end() - range.start())
                * crate::chrome::Chrome::of(ui.ctx())
                    .style
                    .slider_key_step_share
        });
        let value_on_step = |v: f64| {
            if snap && v > *range.start() && v < *range.end() {
                clamp(*range.start() + ((v - range.start()) / step).round() * step)
            } else {
                v
            }
        };
        // With stops, a move goes to a stop: the next one in its direction, or
        // further by as many stops as the amount holds.
        let moved_by = |v: f64, amount: f64| {
            if snap && amount != 0.0 {
                let stops = (amount.abs() / step).round().max(1.0);
                clamp(crate::field::along(
                    clamp(v),
                    &range,
                    step,
                    stops.copysign(amount),
                ))
            } else {
                clamp(v + amount)
            }
        };
        let id = response.id;
        let enabled = ui.is_enabled();
        let focused = enabled && response.has_focus();
        if focused {
            let lock = EventFilter {
                horizontal_arrows: true,
                vertical_arrows,
                ..EventFilter::default()
            };
            ui.memory_mut(|m| m.set_focus_lock_filter(id, lock));
        }
        // Every input this frame, in the order it arrived, through one
        // gesture kept across frames. Each changes the value at once: the
        // knob follows a press, a drag and a release; a double click resets;
        // a wheel notch, a key or an AccessKit step or value adjusts, and
        // ends any double click in progress. A disabled slider takes none.
        let mut gesture: Gesture = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        if !enabled {
            // Disabled mid-gesture: drop the press and the last click, so
            // nothing left over follows the pointer once enabled again.
            gesture = Gesture::default();
        }
        let wheel = wheel_step.filter(|_| enabled);
        let hovered = response.hovered();
        // A press counts only where the slider is visible (its clip, as in a
        // scroll area) and where egui's own hit test makes this slider the
        // click target, not a control drawn over it: being the drag
        // candidate under a button is not enough.
        let visible = rect.intersect(ui.clip_rect());
        let click_target = ui
            .ctx()
            .viewport(|v| v.hits.click.is_some_and(|w| w.id == id));
        let owned = click_target || response.clicked();
        let layer = ui.layer_id();
        let ctx = ui.ctx().clone();
        let over_us = |pos: Pos2| {
            owned && visible.contains(pos) && ctx.layer_id_at(pos).is_none_or(|l| l == layer)
        };
        let wheel_id = id.with("wheel-latch");
        let mut latch: WheelLatch = ui.data(|d| d.get_temp(wheel_id)).unwrap_or_default();
        if !enabled || wheel.is_none() {
            latch = WheelLatch::default();
        }
        let mut stepped_wheel = false;
        let (time, events, shift) = ui.input(|i| (i.time, i.events.clone(), i.modifiers.shift));
        let mut effects = Vec::new();
        for event in &events {
            if !enabled {
                break;
            }
            let adjust =
                |amount: f64, effects: &mut Vec<Effect>, gesture: &mut Gesture, value: &mut f64| {
                    gesture.feed_with_tokens(
                        time,
                        Input::Interrupt,
                        effects,
                        &Chrome::of(ui.ctx()).style,
                    );
                    *value = moved_by(*value, amount);
                };
            match event {
                Event::PointerMoved(to) => gesture.feed_with_tokens(
                    time,
                    Input::Move(*to),
                    &mut effects,
                    &Chrome::of(ui.ctx()).style,
                ),
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    ..
                } if over_us(*pos) => {
                    gesture.feed_with_tokens(
                        time,
                        Input::Press(*pos),
                        &mut effects,
                        &Chrome::of(ui.ctx()).style,
                    );
                }
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    ..
                } => {
                    gesture.feed_with_tokens(
                        time,
                        Input::Release(*pos),
                        &mut effects,
                        &Chrome::of(ui.ctx()).style,
                    );
                }
                Event::MouseWheel { delta, phase, .. } => {
                    // Even an unused wheel turn separates two clicks. Keep
                    // that reset-gesture rule without taking the scroll.
                    if hovered && delta.y != 0.0 {
                        gesture.feed_with_tokens(
                            time,
                            Input::Interrupt,
                            &mut effects,
                            &Chrome::of(ui.ctx()).style,
                        );
                    }
                    let eligible = hovered && focused && wheel.is_some();
                    if !latch.feed(time, *phase, *delta, eligible) || !focused || delta.y == 0.0 {
                        continue;
                    }
                    let notch = f64::from(delta.y.signum()) * if shift { 10.0 } else { 1.0 };
                    stepped_wheel |= wheel.is_some();
                    adjust(
                        wheel.map_or(0.0, |per| notch * per),
                        &mut effects,
                        &mut gesture,
                        value,
                    );
                }
                Event::Key {
                    key: key @ (Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown),
                    pressed: true,
                    modifiers,
                    ..
                } if focused
                    && (vertical_arrows || matches!(key, Key::ArrowLeft | Key::ArrowRight))
                    && (!unmodified_arrows || modifiers.is_none()) =>
                {
                    let size = if modifiers.shift {
                        crate::chrome::Chrome::of(ui.ctx()).style.slider_big_step
                    } else {
                        1.0
                    };
                    let sign = if matches!(key, Key::ArrowRight | Key::ArrowUp) {
                        1.0
                    } else {
                        -1.0
                    };
                    adjust(sign * size * step, &mut effects, &mut gesture, value);
                }
                Event::AccessKitActionRequest(request)
                    if request.target_node == id.accesskit_id() =>
                {
                    match request.action {
                        Action::Increment => adjust(step, &mut effects, &mut gesture, value),
                        Action::Decrement => adjust(-step, &mut effects, &mut gesture, value),
                        Action::SetValue => {
                            if let Some(ActionData::NumericValue(target)) = request.data
                                && target.is_finite()
                            {
                                gesture.feed_with_tokens(
                                    time,
                                    Input::Interrupt,
                                    &mut effects,
                                    &Chrome::of(ui.ctx()).style,
                                );
                                *value = value_on_step(clamp(target));
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            // This event's effects, now, before the next event's.
            for effect in effects.drain(..) {
                match effect {
                    Effect::Follow(x) => *value = value_on_step(value_at(span, x, &range)),
                    Effect::Reset => {
                        if let Some(reset) = reset {
                            *value = value_on_step(clamp(reset));
                        }
                    }
                }
            }
        }
        ui.data_mut(|d| d.insert_temp(id, gesture));
        ui.data_mut(|d| d.insert_temp(wheel_id, latch));
        // Keep the vertical tail of egui's smoothed scroll with its owner.
        if stepped_wheel
            || (latch.owner == WheelOwner::Slider
                && focused
                && latch
                    .last
                    .is_some_and(|last| time - last <= WHEEL_GESTURE_GAP))
        {
            // The slider took the wheel: the area around it does not scroll.
            ui.input_mut(|i| {
                for event in &mut i.events {
                    if let Event::MouseWheel { delta, .. } = event {
                        delta.y = 0.0;
                    }
                }
                i.events.retain(
                    |e| !matches!(e, Event::MouseWheel { delta, .. } if *delta == egui::Vec2::ZERO),
                );
                i.smooth_scroll_delta.y = 0.0;
            });
        }
        if *value != before {
            response.mark_changed();
        }
        response.widget_info(|| WidgetInfo::slider(enabled, *value, &label));
        let current = *value;
        ui.ctx().accesskit_node_builder(id, |builder| {
            builder.set_min_numeric_value(*range.start());
            builder.set_max_numeric_value(*range.end());
            builder.set_numeric_value_step(step);
            if !enabled {
                return;
            }
            builder.add_action(Action::SetValue);
            if current < *range.end() {
                builder.add_action(Action::Increment);
            }
            if current > *range.start() {
                builder.add_action(Action::Decrement);
            }
        });

        if ui.is_rect_visible(rect) {
            let chrome = Chrome::of(ui.ctx());
            let p = &chrome.palette;
            let painter = ui.painter();
            let ppp = ui.pixels_per_point();
            let cy = rect.center().y;
            let knob_x = x_of(span, *value, &range);
            match &gradient {
                Some(stops) => {
                    let track = Rect::from_x_y_ranges(
                        track_x,
                        cy - crate::chrome::Chrome::of(ui.ctx())
                            .style
                            .slider_gradient_track as f32
                            / 2.0
                            ..=cy
                                + crate::chrome::Chrome::of(ui.ctx())
                                    .style
                                    .slider_gradient_track as f32
                                    / 2.0,
                    );
                    painter.add(Shape::mesh(gradient_mesh(
                        track.round_to_pixels(ppp),
                        stops,
                    )));
                }
                None => {
                    let track = Rect::from_x_y_ranges(
                        track_x,
                        cy - crate::chrome::Chrome::of(ui.ctx()).style.slider_plain_track as f32
                            / 2.0
                            ..=cy
                                + crate::chrome::Chrome::of(ui.ctx()).style.slider_plain_track
                                    as f32
                                    / 2.0,
                    );
                    painter.rect_filled(
                        track,
                        crate::chrome::Chrome::of(ui.ctx())
                            .style
                            .slider_track_radius as f32,
                        p.field_border,
                    );
                    let fill = match chrome.style.slider_fill {
                        SliderFill::Accent => p.accent,
                        SliderFill::TextDim => p.text_dim,
                    };
                    let filled = Rect::from_min_max(track.min, pos2(knob_x, track.max.y));
                    painter.rect_filled(
                        filled,
                        crate::chrome::Chrome::of(ui.ctx())
                            .style
                            .slider_track_radius as f32,
                        fill,
                    );
                }
            }
            let centre = pos2(knob_x, cy);
            if focused {
                crate::chrome::control_focus_ring(
                    ui,
                    rect,
                    chrome.style.field_radius as f32,
                    &chrome,
                );
            }
            if chrome.style.knob == Knob::Block {
                let knob = Rect::from_center_size(
                    centre,
                    vec2(
                        crate::chrome::Chrome::of(ui.ctx())
                            .style
                            .slider_knob_classic_w as f32,
                        crate::chrome::Chrome::of(ui.ctx())
                            .style
                            .slider_knob_classic_h as f32,
                    ),
                )
                .round_to_pixels(ppp);
                painter.rect_filled(knob, Chrome::of(ui.ctx()).style.square_radius, p.card);
                chrome::bevel(painter, knob, true, p);
            } else {
                let (radius, fill, ring) = if chrome.style.knob == Knob::Ringed {
                    (
                        crate::chrome::Chrome::of(ui.ctx()).style.slider_knob_pro as f32,
                        crate::style::token_colour(
                            crate::chrome::Chrome::of(ui.ctx())
                                .style
                                .slider_knob_pro_fill,
                        ),
                        Some(crate::style::token_colour(
                            crate::chrome::Chrome::of(ui.ctx())
                                .style
                                .slider_knob_pro_ring,
                        )),
                    )
                } else {
                    (
                        crate::chrome::Chrome::of(ui.ctx()).style.slider_knob_studio as f32,
                        crate::style::token_colour(
                            crate::chrome::Chrome::of(ui.ctx())
                                .style
                                .slider_knob_studio_fill,
                        ),
                        None,
                    )
                };
                if response.hovered() || response.dragged() {
                    painter.circle_stroke(
                        centre,
                        crate::chrome::Chrome::of(ui.ctx()).style.slider_halo_radius as f32,
                        Stroke::new(
                            crate::chrome::Chrome::of(ui.ctx()).style.slider_halo_width as f32,
                            p.accent_soft,
                        ),
                    );
                }
                painter.circle_filled(
                    centre + vec2(0.0, 1.0),
                    radius + 0.5,
                    crate::style::token_colour(
                        crate::chrome::Chrome::of(ui.ctx()).style.slider_shadow,
                    ),
                );
                painter.circle_filled(centre, radius, fill);
                if let Some(ring) = ring {
                    painter.circle_stroke(
                        centre,
                        radius,
                        Stroke::new(Chrome::of(ui.ctx()).style.hairline_width as f32, ring),
                    );
                }
            }
        }
        response
    }
}

/// A horizontal gradient through evenly spaced `stops` over `rect`.
fn gradient_mesh(rect: Rect, stops: &[Color32]) -> Mesh {
    let mut mesh = Mesh::default();
    let n = stops.len();
    if n == 0 {
        return mesh;
    }
    for (i, colour) in stops.iter().enumerate() {
        let t = if n == 1 {
            0.0
        } else {
            i as f32 / (n - 1) as f32
        };
        let x = egui::lerp(rect.x_range(), t);
        mesh.colored_vertex(pos2(x, rect.top()), *colour);
        mesh.colored_vertex(pos2(x, rect.bottom()), *colour);
        if i > 0 {
            let at = (2 * i) as u32;
            mesh.add_triangle(at - 2, at - 1, at);
            mesh.add_triangle(at - 1, at, at + 1);
        }
    }
    mesh
}

/// The slider row: `label` and a value field on one line, the slider below.
/// Returns the slider's response, changed when either part changed the value.
pub fn row(
    ui: &mut Ui,
    label: &str,
    value: &mut f64,
    range: RangeInclusive<f64>,
    unit: Option<&str>,
) -> Response {
    let dim = Chrome::of(ui.ctx()).palette.text_dim;
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(label)
                .color(dim)
                .text_style(TextStyle::Body),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut field =
                ValueField::new(&mut *value, range.clone()).width(field::value_width_of(ui.ctx()));
            if let Some(unit) = unit {
                field = field.unit(unit);
            }
            changed |= ui.add(field).accessible_name(label).changed();
        });
    });
    let mut response = ui.add(Slider::new(value, range).label(label));
    ui.add_space(crate::chrome::Chrome::of(ui.ctx()).style.slider_row_gap as f32);
    if changed {
        response.mark_changed();
    }
    response
}

/// The installed value of the former `HEIGHT` constant.
pub fn height_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.slider_height as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_in_a_prefs_style_scrolling_list_requires_focus_and_keeps_its_owner() {
        use egui::MouseWheelSource::{Trackpad, Wheel};
        use egui::TouchPhase::{Move, Start};

        let ctx = egui::Context::default();
        let mut value = 50.0;
        let mut rect = Rect::NOTHING;
        let mut frame = |time: f64, pointer: Pos2, wheel, focus, enabled| {
            let mut offset = 0.0;
            let mut horizontal_passed = false;
            let mut events = vec![Event::PointerMoved(pointer)];
            if let Some((source, phase, delta)) = wheel {
                events.push(Event::MouseWheel {
                    source,
                    phase,
                    unit: egui::MouseWheelUnit::Point,
                    delta,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let shown = egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.label("Preferences");
                        let response =
                            ui.add_enabled(enabled, Slider::new(&mut value, 0.0..=100.0).wheel(1.0));
                        rect = response.rect;
                        if focus {
                            response.request_focus();
                        }
                        horizontal_passed = ui.input(|input| {
                            input.smooth_scroll_delta.x < 0.0
                                && input.events.iter().any(|event| {
                                    matches!(event, Event::MouseWheel { delta, .. } if *delta == vec2(-12.0, 0.0))
                                })
                        });
                        ui.add_space(800.0);
                    });
                    offset = shown.state.clamped_offset().y;
                },
            )
            .drop_without_applying_deltas();
            (value, rect, offset, horizontal_passed)
        };
        let vertical = vec2(0.0, -12.0);
        let horizontal = vec2(-12.0, 0.0);
        let trackpad = |phase, delta| Some((Trackpad, phase, delta));
        let mouse_wheel = Some((Wheel, Move, vertical));
        let (_, slider, _, _) = frame(0.0, Pos2::ZERO, None, false, true);
        frame(0.01, slider.center(), None, false, true);
        let (value, _, offset, _) = frame(0.02, slider.center(), mouse_wheel, false, true);
        assert_eq!(value, 50.0);
        assert!(offset > 0.0, "unfocused slider lets the list scroll");
        let (_, slider, _, _) = frame(1.0, slider.center(), None, true, true);
        let (_, _, before_wheel, _) = frame(1.01, slider.center(), None, true, true);
        let (value, _, wheel_offset, _) = frame(1.02, slider.center(), mouse_wheel, true, true);
        assert_eq!(
            value, 49.0,
            "a focused slider takes a phaseless mouse wheel"
        );
        assert_eq!(wheel_offset, before_wheel);

        let (value, _, offset_before, _) = frame(
            1.03,
            slider.center(),
            trackpad(Start, Vec2::ZERO),
            true,
            true,
        );
        assert_eq!(value, 49.0, "a phase marker does not adjust the slider");
        let (value, _, trackpad_offset, _) =
            frame(1.04, slider.center(), trackpad(Move, vertical), true, true);
        assert_eq!(
            value, 48.0,
            "the first vertical motion latches the trackpad"
        );
        assert_eq!(trackpad_offset, offset_before);
        let (value, _, _, horizontal_passed) = frame(
            1.05,
            slider.center(),
            trackpad(Move, horizontal),
            true,
            true,
        );
        assert_eq!(value, 48.0);
        assert!(
            horizontal_passed,
            "a slider-owned gesture passes horizontal input through"
        );
        let (value, _, offset_after, _) = frame(
            1.06,
            pos2(200.0, 150.0),
            trackpad(Move, vertical),
            true,
            true,
        );
        assert_eq!(
            value, 47.0,
            "the wheel stays with the slider outside its bounds"
        );
        assert_eq!(offset_before, offset_after);

        frame(
            1.07,
            slider.center(),
            trackpad(Start, Vec2::ZERO),
            false,
            false,
        );
        let (value, _, disabled_offset, _) = frame(
            1.08,
            slider.center(),
            trackpad(Move, vertical),
            false,
            false,
        );
        assert_eq!(value, 47.0, "a disabled slider leaves the value alone");
        assert!(
            disabled_offset > offset_after,
            "a disabled slider lets the list scroll"
        );

        let (_, slider, _, _) = frame(2.0, slider.center(), None, true, true);
        frame(2.01, slider.center(), None, true, true);
        frame(
            2.02,
            slider.center(),
            trackpad(Start, Vec2::ZERO),
            true,
            true,
        );
        let (value, _, before_vertical, _) = frame(
            2.03,
            slider.center(),
            trackpad(Move, horizontal),
            true,
            true,
        );
        let (value_after_vertical, _, after_vertical, _) =
            frame(2.04, slider.center(), trackpad(Move, vertical), true, true);
        assert_eq!(
            value_after_vertical, value,
            "a trackpad gesture that first moves horizontally cannot latch"
        );
        assert!(
            after_vertical > before_vertical,
            "vertical input stays with the list"
        );

        let mut latch = WheelLatch::default();
        assert!(!latch.feed(1.0, Move, vertical, false));
        assert!(
            !latch.feed(1.1, Move, vertical, true),
            "focus acquired mid-scroll cannot steal it"
        );
        assert!(latch.feed(1.5, Start, vertical, true));
        assert!(
            latch.feed(2.6, Move, vertical, false),
            "device phases survive a pause"
        );
        assert!(latch.feed(2.7, egui::TouchPhase::End, Vec2::ZERO, false));
        assert!(!latch.feed(3.1, Move, vertical, false));
        assert!(!latch.feed(3.2, Start, horizontal, true));
        assert!(!latch.feed(3.3, Move, vertical, true));
        assert!(!latch.feed(4.0, Start, Vec2::ZERO, true));
        assert!(!latch.feed(4.1, egui::TouchPhase::End, Vec2::ZERO, true));
        assert!(!latch.feed(4.2, Move, vertical, true));
    }

    #[test]
    fn the_pointer_maps_onto_the_range_and_back() {
        let track = Rect::from_min_max(pos2(7.0, 0.0), pos2(107.0, 18.0));
        assert_eq!(value_at(track, 57.0, &(0.0..=200.0)), 100.0);
        assert_eq!(value_at(track, -50.0, &(0.0..=200.0)), 0.0);
        assert_eq!(x_of(track, 50.0, &(0.0..=200.0)), 32.0);
    }

    const A: Pos2 = pos2(20.0, 9.0);
    const B: Pos2 = pos2(160.0, 9.0);

    /// `(time, input)` in order: what a gesture from rest does.
    fn run(inputs: &[(f64, Input)]) -> Vec<Effect> {
        let mut gesture = Gesture::default();
        let mut out = Vec::new();
        for (time, input) in inputs {
            gesture.feed(*time, *input, &mut out);
        }
        out
    }

    /// A press and release at `at`, at `time`.
    fn click(time: f64, at: Pos2) -> [(f64, Input); 2] {
        [(time, Input::Press(at)), (time, Input::Release(at))]
    }

    fn resets(effects: &[Effect]) -> usize {
        effects.iter().filter(|e| **e == Effect::Reset).count()
    }

    #[test]
    fn a_press_in_one_frame_and_its_release_in_the_next_is_a_click() {
        let inputs = [(0.0, Input::Press(A)), (0.1, Input::Release(A))];
        assert_eq!(run(&inputs), [Effect::Follow(A.x), Effect::Follow(A.x)]);
        let double = [inputs.as_slice(), &click(0.2, A)].concat();
        assert_eq!(resets(&run(&double)), 1, "and pairs with the next click");
    }

    /// sol confirmation 1: frame A has the first press; frame B its release
    /// and then a whole second click. The release ends the first click, so
    /// the second is a double click.
    #[test]
    fn a_click_spanning_frames_pairs_with_a_whole_click_after_it() {
        let inputs = [
            vec![(0.0, Input::Press(A)), (0.1, Input::Release(A))],
            click(0.1, A).to_vec(),
        ]
        .concat();
        let effects = run(&inputs);
        assert_eq!(effects.last(), Some(&Effect::Reset), "{effects:?}");
        assert_eq!(resets(&effects), 1);
    }

    /// sol confirmation 2: one click, then two coalesced: click 2 resets,
    /// click 3 is kept (its own place, its own tracking), so a fourth pairs
    /// with it.
    #[test]
    fn coalesced_clicks_after_a_click_each_count_and_a_fourth_pairs() {
        let three = [
            click(0.0, A).to_vec(),
            click(0.2, A).to_vec(),
            click(0.2, A).to_vec(),
        ]
        .concat();
        let effects = run(&three);
        assert_eq!(resets(&effects), 1, "click 2 resets");
        let after_reset = effects.iter().position(|e| *e == Effect::Reset).unwrap();
        assert!(
            effects[after_reset + 1..].contains(&Effect::Follow(A.x)),
            "click 3 still moves the knob after the reset"
        );
        assert_eq!(
            effects.last(),
            Some(&Effect::Follow(A.x)),
            "click 3 is not overwritten by a late reset"
        );
        let four = [three, click(0.4, A).to_vec()].concat();
        assert_eq!(resets(&run(&four)), 2, "the fourth pairs with the third");
    }

    #[test]
    fn distant_clicks_coalesced_in_one_frame_only_move_the_knob() {
        let effects = run(&[click(0.0, A), click(0.0, B)].concat());
        assert_eq!(resets(&effects), 0);
        assert_eq!(
            effects.last(),
            Some(&Effect::Follow(B.x)),
            "the value is the second click's"
        );
    }

    #[test]
    fn a_wheel_turn_between_clicks_is_no_double_click() {
        let effects = run(&[
            click(0.0, A).to_vec(),
            vec![(0.1, Input::Interrupt)],
            click(0.2, A).to_vec(),
        ]
        .concat());
        assert_eq!(resets(&effects), 0);
    }

    #[test]
    fn a_third_click_starts_over_and_slow_or_dragged_clicks_never_pair() {
        let triple = [click(0.0, A), click(0.1, A), click(0.2, A)].concat();
        assert_eq!(
            resets(&run(&triple)),
            1,
            "the second resets; the third starts over"
        );
        assert_eq!(
            resets(&run(&[click(0.0, A), click(0.7, A)].concat())),
            0,
            "over 0.5 s apart"
        );
        let dragged = [
            vec![
                (0.0, Input::Press(A)),
                (0.0, Input::Move(B)),
                (0.1, Input::Move(A)),
                (0.1, Input::Release(A)),
            ],
            click(0.2, A).to_vec(),
        ]
        .concat();
        assert_eq!(resets(&run(&dragged)), 0, "a drag is no click");
        let long = [
            vec![(0.0, Input::Press(A)), (1.0, Input::Release(A))],
            click(1.1, A).to_vec(),
        ]
        .concat();
        assert_eq!(resets(&run(&long)), 0, "a long press is no click");
    }
}
