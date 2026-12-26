// SPDX-License-Identifier: MIT OR Apache-2.0
use super::{ObjectId, PointerEventKind, SeatInput};
use crate::tooltip::TooltipResponse;
use egui::{Context, Event, Pos2, Rect, Response, pos2, vec2};
use smithay_client_toolkit::seat::pointer::{AxisScroll, BTN_LEFT, BTN_RIGHT};

const CLOCK: Pos2 = pos2(20.0, 9.0);

#[derive(Default)]
struct Bar {
    seat: SeatInput,
    ctx: Context,
    events: Vec<Event>,
    tip: bool,
}

impl Bar {
    fn send(&mut self, kind: PointerEventKind) {
        self.events.extend(
            self.seat
                .pointer_event(&ObjectId::null(), true, &kind, CLOCK, 1.0),
        );
    }

    fn enter(&mut self) {
        self.send(PointerEventKind::Enter { serial: 1 });
    }

    fn button(&mut self, pressed: bool) {
        self.send(if pressed {
            PointerEventKind::Press {
                time: 1,
                button: BTN_LEFT,
                serial: 2,
            }
        } else {
            release(BTN_LEFT)
        });
    }

    fn hide(&mut self) {
        self.seat.forget_pointer(&ObjectId::null());
        super::hide_input(
            &self.ctx,
            &mut Default::default(),
            &mut self.events,
            &mut None,
            &mut false,
        );
    }

    fn draw(&mut self, time: f64) -> Response {
        let mut clock = None;
        let output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 120.0))),
                time: Some(time),
                events: std::mem::take(&mut self.events),
                ..Default::default()
            },
            |ui| {
                clock = Some(ui.button("Clock").with_tooltip("Saturday"));
            },
        );
        self.tip = output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "Saturday")
        });
        output.drop_without_applying_deltas();
        clock.unwrap()
    }

    fn hovered() -> Self {
        let mut bar = Self::default();
        bar.draw(0.0);
        bar.enter();
        assert!(bar.draw(0.1).hovered());
        assert!(bar.draw(0.8).hovered());
        assert!(bar.tip);
        bar
    }
}

#[test]
fn remount_without_input_clears_hover_and_tip() {
    let mut bar = Bar::hovered();
    bar.hide();
    let clock = bar.draw(1.0);
    assert_eq!((clock.hovered(), bar.tip), (false, false));
}

#[test]
fn remount_cancels_held_button_without_clicking() {
    let mut bar = Bar::hovered();
    bar.button(true);
    assert!(bar.draw(0.9).is_pointer_button_down_on());
    bar.hide();
    let clock = bar.draw(1.0);
    assert!(!clock.clicked());
    assert!(!bar.ctx.input(|i| i.pointer.any_down()));
    bar.enter();
    bar.button(false);
    assert!(!bar.draw(1.1).clicked());
    bar.button(true);
    assert!(bar.draw(1.2).is_pointer_button_down_on());
    bar.button(false);
    assert!(bar.draw(1.3).clicked());
}

#[test]
fn remount_accepts_enter_even_before_first_draw() {
    let mut bar = Bar::hovered();
    bar.hide();
    assert!(!bar.draw(1.0).hovered());
    bar.enter();
    assert!(bar.draw(1.1).hovered());
    bar.hide();
    bar.enter();
    assert!(bar.draw(1.2).hovered());
}

fn release(button: u32) -> PointerEventKind {
    PointerEventKind::Release {
        time: 2,
        button,
        serial: 3,
    }
}

#[test]
fn remount_motion_without_enter_restores_hover() {
    let mut bar = Bar::hovered();
    bar.hide();
    assert!(!bar.draw(1.0).hovered());
    bar.send(PointerEventKind::Motion { time: 1 });
    assert!(bar.draw(1.1).hovered());
    assert!(bar.seat.over(&ObjectId::null()));
}

#[test]
fn remount_click_without_enter_or_motion() {
    let mut bar = Bar::hovered();
    bar.hide();
    assert!(!bar.draw(1.0).hovered());
    bar.button(true);
    bar.button(false);
    assert!(bar.draw(1.1).clicked());
    assert!(bar.seat.over(&ObjectId::null()));
}

#[test]
fn remount_scroll_without_enter_restores_focus() {
    let mut bar = Bar::hovered();
    bar.hide();
    assert!(!bar.draw(1.0).hovered());
    bar.send(PointerEventKind::Axis {
        time: 1,
        horizontal: AxisScroll::default(),
        vertical: AxisScroll {
            discrete: 1,
            ..Default::default()
        },
        source: None,
    });
    assert!(matches!(
        bar.events.as_slice(),
        [Event::MouseWheel { delta, .. }] if delta.y == -1.0
    ));
    assert!(bar.seat.over(&ObjectId::null()));
}

#[test]
fn remount_unknown_button_does_not_claim_the_pointer() {
    let mut bar = Bar::hovered();
    bar.hide();
    bar.send(PointerEventKind::Press {
        time: 1,
        button: 0x117, // BTN_TASK
        serial: 2,
    });
    assert!(bar.events.is_empty());
    assert!(!bar.seat.over(&ObjectId::null()));
}

#[test]
fn remount_rejects_unmatched_releases_even_after_enter() {
    let mut bar = Bar::hovered();
    bar.button(true);
    assert!(bar.draw(0.9).is_pointer_button_down_on());
    bar.hide();
    let hidden_press = PointerEventKind::Press {
        time: 1,
        button: BTN_LEFT,
        serial: 4,
    };
    let wl = ObjectId::null();
    let ignored = bar
        .seat
        .pointer_event(&wl, false, &hidden_press, CLOCK, 1.0);
    assert!(ignored.is_none());
    assert!(!bar.seat.over(&wl));
    bar.button(false);
    assert!(bar.events.is_empty());
    assert!(!bar.draw(1.0).clicked());
    bar.enter();
    bar.draw(1.1);
    bar.button(false);
    assert!(bar.events.is_empty());
    bar.button(true);
    bar.send(release(BTN_RIGHT));
    assert_eq!(bar.events.len(), 1);
    bar.button(false);
    assert!(bar.draw(1.2).clicked());
}
