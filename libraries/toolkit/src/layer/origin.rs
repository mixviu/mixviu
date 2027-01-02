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
    key_seats: Vec<egui::Id>,
    press: Option<u32>,
    escape: Option<u32>,
    button: Option<u32>,
    human_enter: Option<u32>,
    pointer_keyboard: bool,
    activation: Activation,
    released: bool,
}

/// Input behind this pass's actions, recorded before egui merges the seats.
#[derive(Clone, Copy, Default)]
pub struct Activation {
    /// The person's pointer press in this pass.
    pub down: Option<u32>,
    /// The press completed by the person's pointer release in this pass.
    pub up: Option<u32>,
    /// Enter or Space.
    pub key: Option<u32>,
    /// A button or key from another seat could also have fired a control.
    pub other_action: bool,
}

impl Origin {
    // viud uses the button's serial for the keyboard enter it causes.
    // Keep the origin for this whole focus stay, including a second click
    // that overtakes a return. A keyboard grant has a different serial.
    pub(super) fn human_entered(&mut self, serial: u32) {
        self.human_enter = Some(serial);
        self.pointer_keyboard = self.button == Some(serial);
    }

    /// An event was queued for the next pass, from the seat of this name.
    pub(super) fn queued(&mut self, seat: Option<&str>, event: &egui::Event, button: Option<u32>) {
        if matches!(event, egui::Event::Key { .. } | egui::Event::Text(_)) {
            self.key_seats.push(egui::Id::unique(seat));
        }
        if seat != Some(HUMAN_SEAT) {
            self.pending = true;
            self.activation.other_action |= matches!(
                event,
                egui::Event::PointerButton { .. } | egui::Event::Key { .. }
            );
        } else if let (egui::Event::PointerButton { pressed, .. }, Some(serial)) = (event, button) {
            if *pressed {
                self.pressed(serial);
            } else {
                self.released();
            }
        }
    }

    /// A button press was queued, with its Wayland serial. Behind a release in
    /// the same pass, that pass can't tell which press a click came from.
    fn pressed(&mut self, serial: u32) {
        self.press = (!self.released).then_some(serial);
        self.button = Some(serial);
        self.pointer_keyboard |= self.human_enter == Some(serial);
        self.activation.down.get_or_insert(serial);
    }

    fn released(&mut self) {
        self.released = true;
        self.activation.up = self.activation.up.or(self.button.take());
    }

    pub(super) fn key_pressed(&mut self, key: Option<egui::Key>, serial: u32) {
        match key {
            Some(egui::Key::Escape) => {
                self.escape.get_or_insert(serial);
            }
            Some(egui::Key::Enter | egui::Key::Space) => {
                self.activation.key.get_or_insert(serial);
            }
            _ => {}
        }
    }

    /// The queued events were thrown away, as a hidden surface does. A press
    /// egui has already seen stays marked.
    pub(super) fn dropped(&mut self) {
        self.pending = false;
        self.key_seats.clear();
        self.escape = None;
        self.activation = Activation::default();
    }

    /// Just before a pass.
    pub(super) fn begin(&mut self, ctx: &egui::Context) {
        self.held |= std::mem::take(&mut self.pending);
        set_other_seat_input(ctx, self.held);
        self.released = false;
        let press = self.press;
        // A release and the next press make only this pass ambiguous.
        // The button still down owns the next release.
        self.press = self.press.or(self.button);
        ctx.data_mut(|data| {
            data.insert_temp(key_seats_id(), std::mem::take(&mut self.key_seats));
            data.insert_temp(press_key(), press);
            data.insert_temp(escape_key(), self.escape.take());
            data.insert_temp(activation_key(), std::mem::take(&mut self.activation));
            data.insert_temp(pointer_keyboard_key(), self.pointer_keyboard);
        });
    }

    /// Just after it. Another seat's press marks every pass until no button
    /// is down, whoever lets it go.
    pub(super) fn end(&mut self, ctx: &egui::Context) {
        self.held &= ctx.input(|i| i.pointer.any_down());
    }
}

fn key() -> egui::Id {
    egui::Id::unique("toolkit-other-seat-input")
}

fn key_seats_id() -> egui::Id {
    egui::Id::unique("toolkit-key-seats")
}

/// Seats in raw Key and Text order, before any input appended by the driver.
/// These identify a hold across passes and confer no authority to act.
pub fn key_seats(ctx: &egui::Context) -> Vec<egui::Id> {
    ctx.data(|data| data.get_temp(key_seats_id()))
        .unwrap_or_default()
}

fn press_key() -> egui::Id {
    egui::Id::unique("toolkit-press-serial")
}

/// The Wayland serial of this surface's last button press, if this pass can
/// only be about that one.
pub fn press_serial(ctx: &egui::Context) -> Option<u32> {
    ctx.data(|data| data.get_temp(press_key())).flatten()
}

fn escape_key() -> egui::Id {
    egui::Id::unique("toolkit-escape-serial")
}

/// The Escape press in this pass, even if another key followed it.
pub fn escape_serial(ctx: &egui::Context) -> Option<u32> {
    ctx.data(|data| data.get_temp(escape_key())).flatten()
}

fn activation_key() -> egui::Id {
    egui::Id::unique("toolkit-activation")
}

fn pointer_keyboard_key() -> egui::Id {
    egui::Id::unique("toolkit-pointer-keyboard")
}

/// Whether a button brought the person's keyboard to this surface.
pub fn pointer_keyboard(ctx: &egui::Context) -> bool {
    has_human_keyboard(ctx)
        && ctx.data(|data| data.get_temp(pointer_keyboard_key()).unwrap_or(false))
}

/// Button and key transitions in this pass only.
pub fn activation(ctx: &egui::Context) -> Activation {
    ctx.data(|data| data.get_temp(activation_key()))
        .unwrap_or_default()
}

/// A release and the next press can share a frame. A control that fires
/// on press uses the down event, a normal click uses the completed pair.
pub fn activation_serial(ctx: &egui::Context, on_press: bool) -> Option<u32> {
    let event = activation(ctx);
    if on_press {
        event.down.or_else(|| press_serial(ctx))
    } else {
        event.up.or(event.key)
    }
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
                origin.queued(seat, &event, None);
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
    fn key_seats_follow_only_keys_and_text_in_this_pass() {
        let ctx = egui::Context::default();
        let mut origin = Origin::default();
        let human = Some(HUMAN_SEAT);
        let agent = Some("agent");
        let key = egui::Event::Key {
            key: egui::Key::X,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        origin.queued(human, &key, None);
        origin.dropped();
        pass(
            &ctx,
            &mut origin,
            vec![
                (agent, key.clone()),
                (agent, egui::Event::Text("x".into())),
                (human, button(true)),
                (human, key),
            ],
        );
        assert_eq!(key_seats(&ctx), [agent, agent, human].map(egui::Id::unique));
        pass(&ctx, &mut origin, vec![]);
        assert!(key_seats(&ctx).is_empty());
    }

    #[test]
    fn row_return_bare_agent_keys_mark_the_pass_without_a_button() {
        let ctx = egui::Context::default();
        let mut origin = Origin::default();
        for key in [egui::Key::ArrowDown, egui::Key::Enter] {
            let event = egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            assert!(pass(&ctx, &mut origin, vec![(Some("agent"), event)]));
            assert!(activation(&ctx).other_action);
            assert!(!pass(&ctx, &mut origin, vec![]));
        }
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
        origin.queued(Some("agent"), &button(true), Some(1));
        origin.dropped();
        assert!(!pass(&ctx, &mut origin, vec![]));
        assert!(pass(&ctx, &mut origin, vec![(Some("agent"), button(true))]));
        origin.dropped();
        let release = vec![(Some(HUMAN_SEAT), button(false))];
        assert!(pass(&ctx, &mut origin, release));
    }

    #[test]
    fn only_the_persons_release_completes_their_press() {
        let ctx = egui::Context::default();
        let mut origin = Origin::default();
        let human = Some(HUMAN_SEAT);
        origin.queued(human, &button(true), Some(11));
        origin.queued(Some("agent"), &button(true), Some(12));
        origin.queued(Some("agent"), &button(false), Some(13));
        origin.begin(&ctx);
        assert_eq!(activation(&ctx).down, Some(11));
        assert_eq!(activation(&ctx).up, None);
        assert!(activation(&ctx).other_action);

        origin.queued(Some("agent"), &egui::Event::PointerGone, None);
        origin.queued(human, &button(false), Some(14));
        origin.begin(&ctx);
        assert!(other_seat_input(&ctx));
        assert!(!activation(&ctx).other_action);
        assert_eq!(activation(&ctx).up, Some(11));
    }

    #[test]
    fn a_press_on_a_keyboard_grant_does_not_turn_it_into_a_pointer_loan() {
        let ctx = egui::Context::default();
        let mut origin = Origin::default();
        set_human_keyboard(&ctx, true);
        origin.human_entered(7);
        origin.pressed(8);
        pass(&ctx, &mut origin, vec![]);
        assert!(!pointer_keyboard(&ctx));
        origin.human_entered(9);
        origin.pressed(9);
        pass(&ctx, &mut origin, vec![]);
        assert!(pointer_keyboard(&ctx));
        origin.pressed(10);
        pass(&ctx, &mut origin, vec![]);
        assert!(pointer_keyboard(&ctx));
        set_human_keyboard(&ctx, false);
        assert!(!pointer_keyboard(&ctx));
    }

    #[test]
    fn a_second_release_has_its_serial_after_a_shared_pass() {
        let ctx = egui::Context::default();
        let mut origin = Origin::default();
        let human = Some(HUMAN_SEAT);
        origin.pressed(11);
        pass(&ctx, &mut origin, vec![(human, button(true))]);
        origin.released();
        origin.pressed(12);
        pass(
            &ctx,
            &mut origin,
            vec![(human, button(false)), (human, button(true))],
        );
        assert_eq!(press_serial(&ctx), None);
        assert_eq!(activation(&ctx).up, Some(11));
        origin.released();
        pass(&ctx, &mut origin, vec![(human, button(false))]);
        assert_eq!(press_serial(&ctx), Some(12));
        assert_eq!(activation(&ctx).up, Some(12));
    }

    #[test]
    fn a_release_and_the_next_press_in_one_pass_keep_both_serials() {
        let ctx = egui::Context::default();
        let mut origin = Origin::default();
        origin.pressed(11);
        pass(&ctx, &mut origin, vec![]);
        origin.released();
        origin.pressed(12);
        pass(&ctx, &mut origin, vec![]);
        assert_eq!(activation_serial(&ctx, false), Some(11));
        assert_eq!(activation_serial(&ctx, true), Some(12));
    }

    #[test]
    fn a_letter_does_not_replace_escape_or_the_pointer_press() {
        let ctx = egui::Context::default();
        let mut origin = Origin::default();
        origin.pressed(7);
        origin.key_pressed(Some(egui::Key::Escape), 8);
        origin.key_pressed(Some(egui::Key::A), 9);
        pass(&ctx, &mut origin, vec![]);
        assert_eq!(escape_serial(&ctx), Some(8));
        assert_eq!(press_serial(&ctx), Some(7));
        pass(&ctx, &mut origin, vec![]);
        assert_eq!(escape_serial(&ctx), None);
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
