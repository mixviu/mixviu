// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Which passes carried input from a seat other than the person's own. The
//! compositor gives agents a seat of their own, and one egui context merges
//! the events of every seat.

/// The seat of the person at the desk: `PRIMARY_SEAT` in viud's dispatcher.
pub(super) const HUMAN_SEAT: &str = "seat0";

/// Set the surface's human keyboard focus before presentation.
pub fn set_human_keyboard(ctx: &egui::Context, focused: bool) {
    ctx.data_mut(|data| data.insert_temp(egui::Id::unique("toolkit-human-keyboard"), focused));
}

/// Whether the person at the desk owns the keyboard focus on this surface.
pub fn has_human_keyboard(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp(egui::Id::unique("toolkit-human-keyboard")))
        .unwrap_or(false)
}

/// One surface's record of it, from queued events to finished passes.
#[derive(Default)]
pub(super) struct Origin {
    pending: bool,
    held: bool,
    press: Option<u32>,
    released: bool,
}

impl Origin {
    /// An event was queued for the next pass, from the seat of this name.
    pub(super) fn queued(&mut self, seat: Option<&str>) {
        self.pending |= seat != Some(HUMAN_SEAT);
    }

    /// A button press was queued, with its Wayland serial. Behind a release in
    /// the same pass, that pass can't tell which press a click came from.
    pub(super) fn pressed(&mut self, serial: u32) {
        self.press = (!self.released).then_some(serial);
    }

    pub(super) fn released(&mut self) {
        self.released = true;
    }

    /// The queued events were thrown away, as a hidden surface does. A press
    /// egui has already seen stays marked.
    pub(super) fn dropped(&mut self) {
        self.pending = false;
    }

    /// Just before a pass.
    pub(super) fn begin(&mut self, ctx: &egui::Context) {
        self.held |= std::mem::take(&mut self.pending);
        set_other_seat_input(ctx, self.held);
        self.released = false;
        let press = self.press;
        ctx.data_mut(|data| data.insert_temp(press_key(), press));
    }

    /// Just after it. Another seat's press marks every pass until no button
    /// is down, whoever lets it go.
    pub(super) fn end(&mut self, ctx: &egui::Context) {
        self.held &= ctx.input(|i| i.pointer.any_down());
    }
}

fn key() -> egui::Id {
    egui::Id::new("toolkit-other-seat-input")
}

fn press_key() -> egui::Id {
    egui::Id::new("toolkit-press-serial")
}

/// The Wayland serial of this surface's last button press, if this pass can
/// only be about that one.
pub fn press_serial(ctx: &egui::Context) -> Option<u32> {
    ctx.data(|data| data.get_temp(press_key())).flatten()
}

/// Mark the passes that follow. The layer host does this; a program needs it
/// only in tests.
pub fn set_other_seat_input(ctx: &egui::Context, other: bool) {
    ctx.data_mut(|data| data.insert_temp(key(), other));
}

/// Whether this pass carried input from a seat that isn't the person's own,
/// or finishes a press that did.
pub fn other_seat_input(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp(key())).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: egui::pos2(20.0, 20.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// One pass with these events: whether it was marked.
    fn pass(
        ctx: &egui::Context,
        origin: &mut Origin,
        events: Vec<(Option<&str>, egui::Event)>,
    ) -> bool {
        let mut marked = false;
        let events = events
            .into_iter()
            .map(|(seat, event)| {
                origin.queued(seat);
                event
            })
            .collect();
        origin.begin(ctx);
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| marked = other_seat_input(ui.ctx()),
        )
        .drop_without_applying_deltas();
        origin.end(ctx);
        marked
    }

    #[test]
    fn only_the_human_seats_own_press_is_unmarked() {
        let human = Some(HUMAN_SEAT);
        for (press, release, want) in [
            (human, human, (false, false)),
            (Some("agent"), Some("agent"), (true, true)),
            (Some("agent"), human, (true, true)),
            (human, Some("agent"), (false, true)),
            (None, None, (true, true)),
        ] {
            let ctx = egui::Context::default();
            let mut origin = Origin::default();
            let got = (
                pass(&ctx, &mut origin, vec![(press, button(true))]),
                pass(&ctx, &mut origin, vec![(release, button(false))]),
            );
            assert_eq!(got, want, "{press:?} then {release:?}");
            // With every button up, the person's next press is their own.
            assert!(!pass(&ctx, &mut origin, vec![(human, button(true))]));
        }
    }

    #[test]
    fn hiding_forgets_dropped_events_but_not_a_press() {
        let ctx = egui::Context::default();
        let mut origin = Origin::default();
        origin.queued(Some("agent"));
        origin.dropped();
        assert!(!pass(&ctx, &mut origin, vec![]));
        assert!(pass(&ctx, &mut origin, vec![(Some("agent"), button(true))]));
        origin.dropped();
        let release = vec![(Some(HUMAN_SEAT), button(false))];
        assert!(pass(&ctx, &mut origin, release));
    }

    #[test]
    fn a_pass_names_its_press_unless_two_clicks_share_it() {
        let ctx = egui::Context::default();
        let mut origin = Origin::default();
        let serial = |origin: &mut Origin| {
            pass(&ctx, origin, vec![]);
            press_serial(&ctx)
        };
        assert_eq!(serial(&mut origin), None);
        origin.pressed(7);
        assert_eq!(serial(&mut origin), Some(7));
        origin.released();
        assert_eq!(serial(&mut origin), Some(7));
        origin.pressed(8);
        origin.released();
        assert_eq!(serial(&mut origin), Some(8));
        origin.released();
        origin.pressed(9);
        assert_eq!(serial(&mut origin), None);
        origin.pressed(10);
        assert_eq!(serial(&mut origin), Some(10));
    }

    #[test]
    fn seats_sharing_a_pass_mark_it() {
        let ctx = egui::Context::default();
        let mut origin = Origin::default();
        let events = vec![
            (Some("agent"), button(true)),
            (Some(HUMAN_SEAT), button(false)),
        ];
        assert!(pass(&ctx, &mut origin, events));
        assert!(!pass(&ctx, &mut origin, vec![]));
    }
}
