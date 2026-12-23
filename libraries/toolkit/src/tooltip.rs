// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Shared tooltip layout, placement and dwell.
//! A tooltip that carries a shortcut reads "Label (Shortcut)".

use crate::action::Action;
use crate::strings::Strings;

/// A tooltip's text: `label`, then `shortcut` in parentheses when it has one.
pub fn text(label: &str, shortcut: Option<&str>) -> String {
    match shortcut {
        Some(shortcut) if !shortcut.is_empty() => format!("{label} ({shortcut})"),
        _ => label.to_owned(),
    }
}

/// The tooltip of `command`: its label and its shortcut in the platform's
/// form.
pub fn for_command<S>(ctx: &egui::Context, command: &Action<S>, strings: &Strings) -> String {
    let shortcut = command.shortcut.map(|s| ctx.format_shortcut(&s));
    text(
        &crate::action::label_text(strings, command.label),
        shortcut.as_deref(),
    )
}

#[cfg(test)]
mod wording_tests {
    use super::*;

    #[test]
    fn a_shortcut_follows_in_parentheses() {
        assert_eq!(
            text("Search commands", Some("Ctrl+K")),
            "Search commands (Ctrl+K)"
        );
        assert_eq!(text("Close", None), "Close");
        assert_eq!(text("Close", Some("")), "Close");
    }
}

use std::{sync::Arc, time::Duration};

use design::tooltip as tokens;
use egui::{
    Color32, Context, FontFamily, FontId, Galley, Id, LayerId, Order, Painter, Pos2, Rect,
    Response, Stroke, StrokeKind, TextFormat, Vec2, pos2, text::LayoutJob, vec2,
};

/// A tooltip's dwell state. One instance serves neighbouring controls.
#[derive(Clone, Debug, Default)]
pub struct Dwell {
    subject: Option<Id>,
    since: f64,
    shown: bool,
    closed: Option<f64>,
    dismissed: bool,
    /// Where the pointer last counted as moved, and when.
    pointer: Option<Pos2>,
    moved: f64,
}

/// A pointer that has not moved for this long is at rest. It allows for a
/// hover that is noticed a few frames after the move that caused it.
const REST: f64 = 0.1;

/// A hand on the wheel shakes the pointer. Within this many points of where
/// it last counted as moved, it has not moved.
const DRIFT: f32 = 4.0;

#[derive(Debug, PartialEq)]
pub enum Visibility {
    Hidden,
    Waiting(Duration),
    Visible,
}

// Adapted from craft-libs crates/ui-contract/src/contract/tooltip.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
impl Dwell {
    /// `pointer` is where the pointer is, or `None` when there is none or the
    /// caller does not know.
    pub fn pass(
        &mut self,
        now: f64,
        subject: Option<Id>,
        pressed: bool,
        pointer: Option<Pos2>,
    ) -> Visibility {
        let moved = match (self.pointer, pointer) {
            (Some(from), Some(to)) => from.distance(to) > DRIFT,
            (from, to) => from != to,
        };
        if moved {
            self.pointer = pointer;
            self.moved = now;
        }
        if self.subject != subject {
            self.subject = subject;
            self.since = now;
            self.dismissed = false;
            self.close(now);
            // The subject went from under a pointer at rest: the content
            // scrolled. What comes next waits the whole delay, or every row
            // that passes would show its tip over the list being read.
            if pointer.is_some() && now - self.moved > REST {
                self.closed = None;
            }
        }
        self.dismissed |= subject.is_some() && pressed;
        if subject.is_none() || self.dismissed {
            self.close(now);
            return Visibility::Hidden;
        }
        let remaining = tokens::DELAY - (now - self.since);
        let quick = self
            .closed
            .is_some_and(|closed| now - closed < tokens::GRACE);
        if !self.shown && !quick && remaining > 0.0 {
            return Visibility::Waiting(Duration::from_secs_f64(remaining));
        }
        self.shown = true;
        Visibility::Visible
    }

    fn close(&mut self, now: f64) {
        if self.shown {
            self.closed = Some(now);
            self.shown = false;
        }
    }
}

/// Text in the interface face, with optional emphasis for a rich card title.
pub struct Line<'a> {
    pub text: &'a str,
    pub bold: bool,
    pub gap_before: bool,
}

pub struct Card {
    pub size: Vec2,
    pub preview: Option<Rect>,
    text: Vec<(Vec2, Arc<Galley>)>,
}

impl Card {
    pub fn layout<'a>(
        ctx: &Context,
        viewport_width: f32,
        scale: f32,
        lines: impl IntoIterator<Item = Line<'a>>,
        preview: Option<Vec2>,
    ) -> Self {
        let max_width = (viewport_width * tokens::WIDTH_SHARE - 2.0 * tokens::PAD_X).max(0.0);
        let preview = preview.map(|size| size * (max_width / size.x).min(1.0));
        let mut width = preview.map_or(0.0, |size| size.x);
        let mut y = preview.map_or(0.0, |size| size.y + tokens::RICH_GAP);
        let text: Vec<_> = lines
            .into_iter()
            .filter(|line| !line.text.is_empty())
            .map(|line| {
                if line.gap_before {
                    y += tokens::RICH_GAP;
                }
                let family = if line.bold {
                    FontFamily::Name(crate::fonts::HEADING.into())
                } else {
                    FontFamily::Proportional
                };
                let format = TextFormat {
                    font_id: FontId::new(tokens::FONT_SIZE * scale, family),
                    line_height: Some(tokens::LINE_HEIGHT * scale),
                    ..Default::default()
                };
                let mut job = LayoutJob::simple_format(line.text.to_owned(), format);
                job.wrap.max_width = max_width;
                let galley = ctx.fonts_mut(|fonts| fonts.layout_job(job));
                width = width.max(galley.size().x);
                let at = vec2(tokens::PAD_X, y);
                y += galley.size().y;
                (at, galley)
            })
            .collect();
        let size = vec2(
            (width + 2.0 * tokens::PAD_X).ceil(),
            y.max(tokens::MIN_HEIGHT).ceil(),
        );
        let top = (size.y - y) / 2.0;
        Self {
            size,
            preview: preview.map(|size_of_preview| {
                Rect::from_min_size(
                    pos2((size.x - size_of_preview.x) / 2.0, top),
                    size_of_preview,
                )
            }),
            text: text
                .into_iter()
                .map(|(at, g)| (at + vec2(0.0, top), g))
                .collect(),
        }
    }

    /// The card uses the caller's current theme roles.
    pub fn paint(
        &self,
        painter: &Painter,
        rect: Rect,
        fill: Color32,
        ink: Color32,
        border: Color32,
    ) {
        painter.rect(
            rect,
            tokens::RADIUS,
            fill,
            Stroke::new(tokens::BORDER, border),
            StrokeKind::Inside,
        );
        let painter = painter.with_clip_rect(rect);
        for (at, galley) in &self.text {
            painter.galley_with_override_text_color(rect.min + *at, galley.clone(), ink);
        }
    }
}

/// Place below the leading edge, flipping above if needed and keeping inside
/// the viewport. A menu's help sits outside the whole menu.
pub fn place(bounds: Rect, anchor: Rect, size: Vec2, menu: Option<Rect>) -> Rect {
    let size = size.min(bounds.size()).max(Vec2::ZERO);
    if let Some(menu) = menu {
        let left = menu.left() - bounds.left();
        let right = bounds.right() - menu.right();
        if left.max(right) >= tokens::MENU_SIDE_ROOM {
            let x = if size.x > right && left > right {
                menu.left() - size.x
            } else {
                menu.right()
            };
            return Rect::from_min_size(
                pos2(x, anchor.top()).clamp(bounds.min, bounds.max - size),
                size,
            );
        }
        return vertical(bounds, menu, size, true);
    }
    vertical(bounds, anchor, size, false)
}

fn vertical(bounds: Rect, anchor: Rect, size: Vec2, prefer_above: bool) -> Rect {
    let above = anchor.top() - bounds.top();
    let below = bounds.bottom() - anchor.bottom();
    let flip_up = if prefer_above {
        above >= size.y || above >= below
    } else {
        below < size.y && above > below
    };
    let y = if flip_up {
        anchor.top() - size.y
    } else {
        anchor.bottom()
    };
    Rect::from_min_size(
        pos2(anchor.left(), y).clamp(bounds.min, bounds.max - size),
        size,
    )
}

#[derive(Clone, Debug, Default)]
struct AppHover {
    dwell: Dwell,
    frame: Option<u64>,
    pointer_anchor: Option<Rect>,
}

pub trait TooltipResponse {
    fn with_tooltip(self, text: impl Into<String>) -> Self;
    fn with_disabled_tooltip(self, text: impl Into<String>) -> Self;
    fn with_pointer_tooltip(self, text: impl Into<String>) -> Self;
}

impl TooltipResponse for Response {
    fn with_tooltip(self, text: impl Into<String>) -> Self {
        attach(&self, &text.into(), false, None);
        self
    }

    fn with_disabled_tooltip(self, text: impl Into<String>) -> Self {
        if !self.enabled() {
            attach(&self, &text.into(), false, None);
        }
        self
    }

    fn with_pointer_tooltip(self, text: impl Into<String>) -> Self {
        attach(&self, &text.into(), true, None);
        self
    }
}

pub fn attach(response: &Response, text: &str, at_pointer: bool, menu: Option<Rect>) {
    attach_lines(response, &[(text, false)], at_pointer, menu);
}

pub fn attach_lines(
    response: &Response,
    lines: &[(&str, bool)],
    at_pointer: bool,
    menu: Option<Rect>,
) {
    let ctx = &response.ctx;
    let (now, pressed, down, pointer) = ctx.input(|input| {
        (
            input.time,
            input.pointer.any_pressed(),
            input.pointer.any_down(),
            input.pointer.hover_pos(),
        )
    });
    let id = crate::window_id(ctx.viewport_id(), "toolkit.tooltip");
    let wants = (response.hovered()
        || (!response.enabled() && response.contains_pointer())
        || (!at_pointer && response.has_focus() && pointer.is_none()))
        && lines.iter().any(|(text, _)| !text.is_empty());
    let frame = ctx.cumulative_frame_nr();
    let visibility = ctx.data_mut(|data| {
        let state = data.get_temp_mut_or_default::<AppHover>(id);
        if wants {
            if state
                .frame
                .is_some_and(|last| frame.saturating_sub(last) > 1)
            {
                state.dwell = Dwell::default();
            }
            if state.dwell.subject != Some(response.id) {
                state.pointer_anchor = None;
            }
            state.frame = Some(frame);
            let visibility = state
                .dwell
                .pass(now, Some(response.id), pressed || down, pointer);
            let anchor = if at_pointer && visibility == Visibility::Visible {
                *state.pointer_anchor.get_or_insert_with(|| {
                    pointer.map_or(response.rect, |pos| {
                        let clearance = vec2(0.0, tokens::POINTER_CLEARANCE);
                        Rect::from_min_max(pos - clearance, pos + clearance)
                    })
                })
            } else {
                response.rect
            };
            Some((visibility, anchor))
        } else {
            if state.dwell.subject == Some(response.id) {
                state.dwell.pass(now, None, false, pointer);
                // The subject left cleanly. Keep its timed grace through blank
                // frames; the frame fence is only for a subject that disappeared.
                state.frame = None;
            }
            None
        }
    });
    match visibility {
        Some((Visibility::Waiting(after), _)) => ctx.request_repaint_after(after),
        Some((Visibility::Visible, anchor)) => {
            let bounds = ctx.content_rect();
            let card = Card::layout(
                ctx,
                bounds.width(),
                crate::ui_scale::of(ctx).text_scale as f32,
                lines.iter().map(|&(text, bold)| Line {
                    text,
                    bold,
                    gap_before: false,
                }),
                None,
            );
            let rect = place(bounds, anchor, card.size, menu);
            let style = ctx.global_style();
            let visuals = &style.visuals;
            let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, id.with(response.id)));
            card.paint(
                &painter,
                rect,
                visuals.window_fill,
                visuals.text_color(),
                visuals.window_stroke.color,
            );
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tooltip_frame(
        ctx: &Context,
        time: f64,
        pointer: egui::Pos2,
        at_pointer: bool,
    ) -> Option<(String, Rect)> {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 200.0));
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events: vec![egui::Event::PointerMoved(pointer)],
                ..Default::default()
            },
            |ui| {
                for (label, x) in [("First tip", 20.0), ("Second tip", 100.0)] {
                    let rect = Rect::from_min_size(pos2(x, 0.0), vec2(40.0, 200.0));
                    let response = ui.interact(rect, Id::unique(label), egui::Sense::hover());
                    if at_pointer {
                        response.with_pointer_tooltip(label);
                    } else {
                        response.with_tooltip(label);
                    }
                }
            },
        );
        let shapes = std::mem::take(&mut output.shapes);
        output.drop_without_applying_deltas();
        let mut card = None;
        for clipped in &shapes {
            match &clipped.shape {
                egui::Shape::Rect(shape) => card = Some(shape.rect),
                egui::Shape::Text(text)
                    if ["First tip", "Second tip"].contains(&text.galley.text()) =>
                {
                    return Some((text.galley.text().to_owned(), card.unwrap()));
                }
                _ => {}
            }
        }
        None
    }

    #[test]
    fn with_tooltip_keeps_neighbour_grace_across_blank_frames() {
        for blank_frames in [1, 3] {
            let ctx = Context::default();
            let first = pos2(40.0, 20.0);
            let blank = pos2(80.0, 20.0);
            let second = pos2(120.0, 20.0);
            assert!(tooltip_frame(&ctx, 0.0, first, false).is_none());
            assert!(tooltip_frame(&ctx, 0.1, first, false).is_none());
            assert_eq!(
                tooltip_frame(&ctx, 0.75, first, false).unwrap().0,
                "First tip"
            );
            for offset in 0..blank_frames {
                assert!(
                    tooltip_frame(&ctx, 0.8 + f64::from(offset) * 0.05, blank, false).is_none()
                );
            }
            assert_eq!(
                tooltip_frame(&ctx, 1.0, second, false).unwrap().0,
                "Second tip"
            );
            assert!(tooltip_frame(&ctx, 1.1, blank, false).is_none());
            assert!(tooltip_frame(&ctx, 1.5, first, false).is_none());
        }
    }

    #[test]
    fn with_pointer_tooltip_clears_the_cursor_on_either_side() {
        for (pointer, flips) in [(pos2(40.0, 30.0), false), (pos2(40.0, 190.0), true)] {
            let ctx = Context::default();
            assert!(tooltip_frame(&ctx, 0.0, pointer, true).is_none());
            assert!(tooltip_frame(&ctx, 0.1, pointer, true).is_none());
            let (_, card) = tooltip_frame(&ctx, 0.75, pointer, true).unwrap();
            let clearance = if flips {
                pointer.y - card.bottom()
            } else {
                card.top() - pointer.y
            };
            assert_eq!(clearance, tokens::POINTER_CLEARANCE);
        }
    }

    #[test]
    fn dwell_waits_then_hands_off_during_grace_and_dismisses_on_press() {
        let mut dwell = Dwell::default();
        let a = Some(Id::unique("a"));
        let b = Some(Id::unique("b"));
        let at = |x: f32| Some(pos2(x, 0.0));
        assert_eq!(
            dwell.pass(0.0, a, false, at(0.0)),
            Visibility::Waiting(Duration::from_millis(600))
        );
        assert!(matches!(
            dwell.pass(0.599, a, false, at(0.0)),
            Visibility::Waiting(_)
        ));
        assert_eq!(dwell.pass(0.600, a, false, at(0.0)), Visibility::Visible);
        assert_eq!(dwell.pass(0.700, None, false, at(10.0)), Visibility::Hidden);
        assert_eq!(dwell.pass(0.999, b, false, at(20.0)), Visibility::Visible);
        assert_eq!(dwell.pass(1.000, b, true, at(20.0)), Visibility::Hidden);
        assert_eq!(dwell.pass(1.300, b, false, at(20.0)), Visibility::Hidden);
        assert!(matches!(
            dwell.pass(1.301, a, false, at(30.0)),
            Visibility::Waiting(_)
        ));
    }

    /// A dwell whose tip for `a` has shown under a pointer at `at`.
    fn shown(a: Option<Id>, at: Option<Pos2>) -> Dwell {
        let mut dwell = Dwell::default();
        dwell.pass(0.0, a, false, at);
        assert_eq!(dwell.pass(0.6, a, false, at), Visibility::Visible);
        dwell
    }

    #[test]
    fn a_row_that_scrolls_under_a_resting_pointer_waits_the_whole_delay() {
        let [a, b, c] = ["a", "b", "c"].map(|id| Some(Id::unique(id)));
        let at = Some(pos2(5.0, 5.0));
        let whole = Visibility::Waiting(Duration::from_millis(600));
        // The next row directly, then another; the last one to stay shows.
        let mut dwell = shown(a, at);
        assert_eq!(dwell.pass(1.0, b, false, at), whole);
        assert_eq!(dwell.pass(1.1, c, false, at), whole);
        assert_eq!(dwell.pass(1.75, c, false, at), Visibility::Visible);
        // The gap between two rows comes first.
        let mut dwell = shown(a, at);
        assert_eq!(dwell.pass(1.0, None, false, at), Visibility::Hidden);
        assert_eq!(dwell.pass(1.05, b, false, at), whole);
        // The hand on the wheel shakes the pointer in every frame.
        let mut dwell = shown(a, at);
        for (frame, subject) in [a, a, b, b, c, c].into_iter().enumerate() {
            let shake = Some(pos2(5.0 + (frame % 3) as f32, 5.0));
            let seen = dwell.pass(1.0 + frame as f64 * 0.016, subject, false, shake);
            assert_eq!(seen == Visibility::Visible, subject == a, "frame {frame}");
        }
    }

    #[test]
    fn a_pointer_that_moves_between_neighbours_still_hands_over_at_once() {
        let [a, b] = ["a", "b"].map(|id| Some(Id::unique(id)));
        let at = |x: f32| Some(pos2(x, 0.0));
        // The old control leaves and the new one arrives in one frame.
        let mut dwell = shown(a, at(0.0));
        assert_eq!(dwell.pass(1.0, None, false, at(9.0)), Visibility::Hidden);
        assert_eq!(dwell.pass(1.0, b, false, at(9.0)), Visibility::Visible);
        // The hover is noticed a frame after the move.
        let mut dwell = shown(a, at(0.0));
        assert_eq!(dwell.pass(1.0, a, false, at(9.0)), Visibility::Visible);
        assert_eq!(dwell.pass(1.02, b, false, at(9.0)), Visibility::Visible);
        // The pointer leaves the window and comes back to the same place.
        let mut dwell = shown(a, at(0.0));
        assert_eq!(dwell.pass(1.0, None, false, None), Visibility::Hidden);
        assert_eq!(dwell.pass(1.2, a, false, at(0.0)), Visibility::Visible);
        // Keyboard focus moves with no pointer in the window.
        let mut dwell = shown(a, None);
        assert_eq!(dwell.pass(1.0, b, false, None), Visibility::Visible);
    }

    #[test]
    fn placement_aligns_to_start_and_flips_at_the_bottom_edge() {
        let bounds = Rect::from_min_size(egui::Pos2::ZERO, vec2(440.0, 200.0));
        let size = vec2(120.0, tokens::MIN_HEIGHT);
        let high = Rect::from_min_size(pos2(20.0, 10.0), vec2(30.0, 24.0));
        assert_eq!(place(bounds, high, size, None).min, high.left_bottom());
        let low = high.translate(vec2(390.0, 170.0));
        let flipped = place(bounds, low, size, None);
        assert_eq!(flipped.bottom(), low.top());
        assert_eq!(flipped.right(), bounds.right());
    }

    #[test]
    fn long_tooltip_text_wraps_within_the_viewport_share() {
        let ctx = Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let card = Card::layout(ui.ctx(), 400.0, 1.0, [Line {
                text: "A long tooltip with a word that exceeds the wrap width: abcdefghijklmnopqrstuvwxyz",
                bold: false,
                gap_before: false,
            }], None);
            assert!(card.size.x <= 160.0);
            assert!(card.text[0].1.rows.len() > 1);
        }).drop_without_applying_deltas();
    }
}
