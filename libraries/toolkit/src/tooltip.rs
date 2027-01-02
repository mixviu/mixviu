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
    Color32, Context, FontFamily, FontId, Galley, Id, LayerId, Order, Painter, Rect, Response,
    Stroke, StrokeKind, TextFormat, Vec2, pos2, text::LayoutJob, vec2,
};

/// A tooltip's dwell state. One instance serves neighbouring controls.
#[derive(Clone, Debug, Default)]
pub struct Dwell {
    subject: Option<Id>,
    since: f64,
    shown: bool,
    closed: Option<f64>,
    dismissed: bool,
}

#[derive(Debug, PartialEq)]
pub enum Visibility {
    Hidden,
    Waiting(Duration),
    Visible,
}

// Adapted from craft-libs crates/ui-contract/src/contract/tooltip.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
impl Dwell {
    /// `scrolled` as from [`scrolled`]: whether the wheel has just turned.
    pub fn pass(
        &mut self,
        now: f64,
        subject: Option<Id>,
        pressed: bool,
        scrolled: bool,
    ) -> Visibility {
        if self.subject != subject {
            self.subject = subject;
            self.since = now;
            self.dismissed = false;
            self.close(now);
            // The content moved, not the pointer. What comes next waits the
            // whole delay, or every row that passes would show its tip over
            // the list being read.
            if scrolled {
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

/// Whether the wheel turned within the time in which one tip hands over to
/// the next.
pub fn scrolled(input: &egui::InputState) -> bool {
    f64::from(input.time_since_last_scroll()) < tokens::GRACE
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
        let style = crate::chrome::Chrome::of(ctx).style;
        let pad = style.space_snug as f32;
        let gap = style.space_sm as f32;
        let max_width = (viewport_width * tokens::WIDTH_SHARE - 2.0 * pad).max(0.0);
        let preview = preview.map(|size| size * (max_width / size.x.max(1.)).min(1.0));
        let mut width = preview.map_or(0.0, |size| size.x);
        let mut y = preview.map_or(0.0, |size| size.y + gap);
        let text: Vec<_> = lines
            .into_iter()
            .filter(|line| !line.text.is_empty())
            .map(|line| {
                if line.gap_before {
                    y += gap;
                }
                let family = if line.bold {
                    FontFamily::Name(crate::fonts::HEADING.into())
                } else {
                    FontFamily::Proportional
                };
                let format = TextFormat {
                    font_id: FontId::new(style.text_caption as f32 * scale, family),
                    line_height: Some(style.line_height.max(style.text_caption) as f32 * scale),
                    ..Default::default()
                };
                let mut job = LayoutJob::simple_format(line.text.to_owned(), format);
                job.wrap.max_width = max_width;
                let galley = ctx.fonts_mut(|fonts| fonts.layout_job(job));
                width = width.max(galley.size().x);
                let at = vec2(pad, y);
                y += galley.size().y;
                (at, galley)
            })
            .collect();
        let size = vec2(
            (width + 2.0 * pad).ceil(),
            y.max(style.tooltip_min_height as f32).ceil(),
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
        let style = crate::chrome::Chrome::of(painter.ctx()).style;
        painter.rect(
            rect,
            style.control_radius as f32,
            fill,
            Stroke::new(style.hairline_width as f32, border),
            StrokeKind::Inside,
        );
        let painter = painter.with_clip_rect(rect);
        let offset = ((self.size.y - rect.height()) / 2.0).max(0.0);
        for (at, galley) in &self.text {
            let origin = rect.min + vec2(at.x, at.y - offset.min(self.text[0].0.y));
            painter.galley_with_override_text_color(origin, galley.clone(), ink);
        }
    }
}

/// Place below the leading edge, flipping above if needed and keeping inside
/// the viewport. A menu's help sits outside the whole menu.
pub fn place(ctx: &Context, bounds: Rect, anchor: Rect, size: Vec2, menu: Option<Rect>) -> Rect {
    let size = size.min(bounds.size()).max(Vec2::ZERO);
    if let Some(menu) = menu {
        let left = menu.left() - bounds.left();
        let right = bounds.right() - menu.right();
        if left.max(right) >= crate::chrome::Chrome::of(ctx).style.tooltip_menu_side_room as f32 {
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
    let (now, pressed, down, pointer, scrolled) = ctx.input(|input| {
        (
            input.time,
            input.pointer.any_pressed(),
            input.pointer.any_down(),
            input.pointer.hover_pos(),
            scrolled(input),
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
                .pass(now, Some(response.id), pressed || down, scrolled);
            let anchor = if at_pointer && visibility == Visibility::Visible {
                *state.pointer_anchor.get_or_insert_with(|| {
                    pointer.map_or(response.rect, |pos| {
                        Rect::from_min_max(
                            pos - vec2(0.0, tokens::POINTER_CLEARANCE_ABOVE),
                            pos + vec2(0.0, tokens::POINTER_CLEARANCE_BELOW),
                        )
                    })
                })
            } else {
                response.rect
            };
            Some((visibility, anchor))
        } else {
            if state.dwell.subject == Some(response.id) {
                state.dwell.pass(now, None, false, scrolled);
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
            let rect = place(ctx, bounds, anchor, card.size, menu);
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

    #[test]
    fn a_tall_tuned_card_keeps_ink_in_the_placed_rectangle() {
        let ctx = Context::default();
        let mut overlay = crate::theme::Overlay::default();
        overlay.style.insert(
            "tooltip_min_height".into(),
            design::StyleValueSource::Number(60.),
        );
        crate::install(
            &ctx,
            &crate::Theme::embedded().with_overlay(overlay).unwrap(),
        );
        let bounds = Rect::from_min_size(egui::Pos2::ZERO, vec2(200., 26.));
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let line = Line {
                text: "Hint",
                bold: false,
                gap_before: false,
            };
            let card = Card::layout(&ctx, bounds.width(), 1., [line], None);
            assert_eq!(card.size.y, 60.);
            let placed = place(&ctx, bounds, bounds, card.size, None);
            card.paint(
                ui.painter(),
                placed,
                Color32::BLACK,
                Color32::WHITE,
                Color32::BLACK,
            );
        });
        output.textures_delta.clear();
        assert!(output.shapes.iter().any(|item| match &item.shape {
            egui::Shape::Text(text) =>
                bounds.contains_rect(Rect::from_min_size(text.pos, text.galley.size())),
            _ => false,
        }));
    }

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
    fn the_text_follows_the_interface_size() {
        let width = |size| {
            let ctx = Context::default();
            let overlay = crate::theme::Overlay {
                size,
                ..Default::default()
            };
            crate::install(
                &ctx,
                &crate::Theme::embedded().with_overlay(overlay).unwrap(),
            );
            let at = pos2(40.0, 20.0);
            assert!(tooltip_frame(&ctx, 0.0, at, false).is_none());
            assert!(tooltip_frame(&ctx, 0.1, at, false).is_none());
            tooltip_frame(&ctx, 0.75, at, false).unwrap().1.width()
        };
        let (plain, large) = (width(None), width(Some(28.0)));
        assert!(large > 1.4 * plain, "{plain} {large}");
    }

    #[test]
    fn with_pointer_tooltip_clears_the_cursor_on_either_side() {
        for (pointer, flips) in [(pos2(40.0, 30.0), false), (pos2(40.0, 190.0), true)] {
            let ctx = Context::default();
            assert!(tooltip_frame(&ctx, 0.0, pointer, true).is_none());
            assert!(tooltip_frame(&ctx, 0.1, pointer, true).is_none());
            let (_, card) = tooltip_frame(&ctx, 0.75, pointer, true).unwrap();
            // The picture is 24 points high, below the hot spot.
            let (clearance, expected) = if flips {
                (pointer.y - card.bottom(), 8.0)
            } else {
                (card.top() - pointer.y, 24.0)
            };
            assert_eq!(clearance, expected);
        }
    }

    #[test]
    fn dwell_waits_then_hands_off_during_grace_and_dismisses_on_press() {
        let mut dwell = Dwell::default();
        let a = Some(Id::unique("a"));
        let b = Some(Id::unique("b"));
        assert_eq!(
            dwell.pass(0.0, a, false, false),
            Visibility::Waiting(Duration::from_millis(600))
        );
        assert!(matches!(
            dwell.pass(0.599, a, false, false),
            Visibility::Waiting(_)
        ));
        assert_eq!(dwell.pass(0.600, a, false, false), Visibility::Visible);
        assert_eq!(dwell.pass(0.700, None, false, false), Visibility::Hidden);
        assert_eq!(dwell.pass(0.999, b, false, false), Visibility::Visible);
        assert_eq!(dwell.pass(1.000, b, true, false), Visibility::Hidden);
        assert_eq!(dwell.pass(1.300, b, false, false), Visibility::Hidden);
        assert!(matches!(
            dwell.pass(1.301, a, false, false),
            Visibility::Waiting(_)
        ));
    }

    #[test]
    fn a_row_that_the_wheel_brings_waits_the_whole_delay() {
        let [a, b, c] = ["a", "b", "c"].map(|id| Some(Id::unique(id)));
        let whole = Visibility::Waiting(Duration::from_millis(600));
        let shown = || {
            let mut dwell = Dwell::default();
            dwell.pass(0.0, a, false, false);
            assert_eq!(dwell.pass(0.6, a, false, false), Visibility::Visible);
            dwell
        };
        // The wheel alone does not take down the tip of a row that stays.
        let mut dwell = shown();
        assert_eq!(dwell.pass(0.9, a, false, true), Visibility::Visible);
        // One row, then another; the one that stays shows its tip.
        assert_eq!(dwell.pass(1.0, b, false, true), whole);
        assert_eq!(dwell.pass(1.1, c, false, true), whole);
        assert_eq!(dwell.pass(1.75, c, false, false), Visibility::Visible);
        // The gap between two rows comes first.
        let mut dwell = shown();
        assert_eq!(dwell.pass(1.0, None, false, true), Visibility::Hidden);
        assert_eq!(dwell.pass(1.05, b, false, true), whole);
        // The row that left had scrolled away; the next one is slow to come.
        let mut dwell = shown();
        assert_eq!(dwell.pass(1.25, None, false, true), Visibility::Hidden);
        assert_eq!(dwell.pass(1.35, b, false, false), whole);
        // Without the wheel the same steps hand over at once.
        let mut dwell = shown();
        assert_eq!(dwell.pass(1.0, None, false, false), Visibility::Hidden);
        assert_eq!(dwell.pass(1.05, b, false, false), Visibility::Visible);
    }

    #[test]
    fn a_turn_of_the_wheel_counts_for_the_time_of_a_hand_over() {
        let ctx = Context::default();
        let frame = |time: f64, events: Vec<egui::Event>| {
            ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |_| {},
            )
            .drop_without_applying_deltas();
            ctx.input(scrolled)
        };
        assert!(!frame(1.0, Vec::new()));
        let turn = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -20.0),
            source: egui::MouseWheelSource::Wheel,
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(frame(2.0, vec![turn]));
        assert!(frame(2.2, Vec::new()));
        assert!(!frame(2.4, Vec::new()));
    }

    #[test]
    fn placement_aligns_to_start_and_flips_at_the_bottom_edge() {
        let bounds = Rect::from_min_size(egui::Pos2::ZERO, vec2(440.0, 200.0));
        let ctx = Context::default();
        let size = vec2(120.0, 24.0);
        let high = Rect::from_min_size(pos2(20.0, 10.0), vec2(30.0, 24.0));
        assert_eq!(
            place(&ctx, bounds, high, size, None).min,
            high.left_bottom()
        );
        let low = high.translate(vec2(390.0, 170.0));
        let flipped = place(&ctx, bounds, low, size, None);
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
