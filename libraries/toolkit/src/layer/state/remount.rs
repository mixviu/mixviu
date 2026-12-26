// SPDX-License-Identifier: MIT OR Apache-2.0
use super::{ObjectId, PointerEventKind, SeatInput};
use crate::tooltip::TooltipResponse;
use egui::{Context, Event, PointerButton, Pos2, Rect, Response, pos2, vec2};

const CLOCK: Pos2 = pos2(20.0, 9.0);

#[derive(Default)]
struct Bar {
    seat: SeatInput,
    ctx: Context,
    events: Vec<Event>,
    tip: bool,
}

impl Bar {
    fn enter(&mut self) {
        // Wayland Enter delivers PointerMoved to the layer.
        let wl = ObjectId::null();
        let enter = PointerEventKind::Enter { serial: 1 };
        assert!(self.seat.accepts_pointer(&wl, &enter));
        self.seat.pointer_over = Some((wl, 1));
        self.events.push(Event::PointerMoved(CLOCK));
    }

    fn button(&mut self, pressed: bool) {
        self.events.push(Event::PointerButton {
            pos: CLOCK,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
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
    let motion = PointerEventKind::Motion { time: 1 };
    assert!(!bar.seat.accepts_pointer(&ObjectId::null(), &motion));
    bar.enter();
    assert!(bar.draw(1.1).hovered());
    bar.hide();
    bar.enter();
    assert!(bar.draw(1.2).hovered());
}
