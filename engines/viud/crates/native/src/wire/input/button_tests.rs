// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::{drop_paused_event, release_held};
use seat::inject::{Btn, Injected};
use smithay::backend::input::ButtonState::{Pressed, Released};
use smithay::backend::input::{ButtonState, InputEvent};
use std::time::Duration;
use testkit::Harness;
use world::state::{CoordinateTrait, Loop, StatusSession};

const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;

fn button(lp: &mut Loop, code: u32, state: ButtonState, time: u32) {
    let paused = matches!(lp.inner.status_session, StatusSession::Paused);
    if !drop_paused_event(paused, false) {
        let event = Btn {
            button: code,
            state,
            time,
        };
        scenegraph::state::lifecycle::input::<Injected>(lp, &InputEvent::PointerButton { event });
    }
}

fn pause(lp: &mut Loop) {
    assert!(crate::wire::session::transition(lp, false));
    release_held(lp);
    let pointer = lp.state.seat.seat.get_pointer().unwrap();
    assert!(pointer.current_pressed().is_empty());
}

fn resume(lp: &mut Loop) {
    // Resume input without publishing the test display to the user session.
    super::resumed();
    lp.inner.status_session = StatusSession::Active;
}

fn sequence(finish_first_click: fn(&mut Loop)) -> Vec<(u32, bool)> {
    let mut h = Harness::new();
    let _window = h.mapped_toplevel(320, 240);
    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    let space = &h.wire.inner.space.state;
    let origin = space
        .element_location(space.elements().next().unwrap())
        .unwrap();
    let at = (f64::from(origin.x) + 160.0, f64::from(origin.y) + 120.0);
    let pointer = lp.state.seat.seat.get_pointer().unwrap();
    let over_window = |lp: &mut Loop, time| {
        pointer.motion(
            &mut lp.state,
            None,
            &smithay::input::pointer::MotionEvent {
                location: at.into(),
                serial: smithay::utils::SERIAL_COUNTER.next_serial(),
                time,
            },
        );
    };
    over_window(&mut lp, 0);
    button(&mut lp, LEFT, Pressed, 1);
    assert_eq!(pointer.current_pressed(), [LEFT]);
    assert!(pointer.current_focus().is_some(), "window at {at:?}");
    finish_first_click(&mut lp);
    assert!(pointer.current_pressed().is_empty());
    if pointer.current_location() != at.into() {
        over_window(&mut lp, 5);
    }
    button(&mut lp, LEFT, Pressed, 6);
    button(&mut lp, LEFT, Released, 7);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    h.roundtrip();
    h.client
        .state
        .buttons
        .iter()
        .map(|&(_, button, pressed, _)| (button, pressed))
        .collect()
}

fn client_buttons(finish_first_click: fn(&mut Loop)) -> Vec<(u32, bool)> {
    // Bound the entire sequence, including the harness's setup roundtrips.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(|| sequence(finish_first_click));
        let _ = tx.send(result);
    });
    match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
        Ok(buttons) => buttons,
        Err(error) => std::panic::resume_unwind(error),
    }
}

fn check_clicks(finish_first_click: fn(&mut Loop)) {
    let click = [(LEFT, true), (LEFT, false)];
    assert_eq!(client_buttons(finish_first_click), click.repeat(2));
}

#[test]
fn release_after_resume() {
    check_clicks(|lp| {
        pause(lp);
        resume(lp);
        button(lp, LEFT, Released, 2);
    });
}

#[test]
fn pause_releases_a_destroyed_target_before_the_next_click() {
    let mut h = Harness::new();
    let (a, xdg, top) = h.mapped_toplevel(320, 240);
    let mut lp = h.policy_loop();
    let space = &h.wire.inner.space.state;
    let origin = space
        .element_location(space.elements().next().unwrap())
        .unwrap();
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    pointer.set_location((f64::from(origin.x) + 160.0, f64::from(origin.y) + 120.0).into());
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    button(&mut lp, LEFT, Pressed, 1);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    h.roundtrip();
    assert_eq!(pointer.current_pressed(), [LEFT]);
    top.destroy();
    xdg.destroy();
    a.destroy();
    h.roundtrip();
    let _next = h.mapped_toplevel(320, 240);
    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    pause(&mut lp);
    resume(&mut lp);
    button(&mut lp, LEFT, Released, 2);
    button(&mut lp, LEFT, Pressed, 3);
    button(&mut lp, LEFT, Released, 4);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    h.roundtrip();
    assert!(matches!(
        h.client.state.buttons.as_slice(),
        [(_, LEFT, true, _), (_, LEFT, true, _), (_, LEFT, false, _)]
    ));
}

#[test]
fn release_before_resume() {
    check_clicks(|lp| {
        pause(lp);
        button(lp, LEFT, Released, 2);
        resume(lp);
    });
}

#[test]
fn a_second_press_of_a_held_button_reaches_the_client() {
    let buttons = client_buttons(|lp| {
        button(lp, LEFT, Pressed, 2);
        button(lp, LEFT, Released, 3);
        let pointer = lp.state.seat.seat.get_pointer().unwrap();
        assert!(pointer.current_pressed().is_empty());
        button(lp, LEFT, Released, 4);
    });
    let down = (LEFT, true);
    let up = (LEFT, false);
    assert_eq!(buttons, [down, down, up, down, up]);
}

#[test]
fn separator_drag_does_not_swallow_the_clients_release() {
    use world::viewport::state::{Slot, Viewport};

    check_clicks(|lp| {
        // Split the output equally and press right on the centre divider
        // while the client still has the left button down.
        let views = lp.inner.viewports_mut();
        let Viewport::Slots { slots, .. } = &mut views.root else {
            panic!("expected a tiled viewport");
        };
        slots.push(Slot {
            id: views.next_id,
            camera: Default::default(),
            content: None,
            weight: 1.0,
        });
        views.next_id += 1;
        let (w, h) = lp.size_ctx_all().screen_size_physical;
        seat::inject::pointer_to(lp, (w / 2.0, h / 2.0).into(), 2);
        button(lp, RIGHT, Pressed, 2);
        assert!(lp.inner.output_views().separator_drag.is_some());
        seat::inject::pointer_to(lp, (w / 2.0 + 32.0, h / 2.0).into(), 3);
        button(lp, LEFT, Released, 3);
        button(lp, RIGHT, Released, 4);
        assert!(lp.inner.output_views().separator_drag.is_none());
    });
}

/// The release of a shortcut goes to the other VT. The shortcut must not wait for
/// it: a later release of that key belongs to the client that saw its press.
#[test]
fn pause_forgets_a_shortcut_whose_key_is_down() {
    use smithay::input::keyboard::{ModifiersState, keysyms::KEY_Escape};
    fn escape(lp: &mut Loop, pressed: bool, modifiers: ModifiersState) -> bool {
        world::comp::bindings::key(lp, 9, pressed, Some(KEY_Escape), &modifiers)
    }
    let mut h = Harness::new();
    let _window = h.mapped_toplevel(320, 240);
    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    lp.inner.comp.bindings.ensure("kms-live");
    let chord = ModifiersState {
        ctrl: true,
        logo: true,
        ..ModifiersState::default()
    };
    assert!(escape(&mut lp, true, chord), "the stop-agent chord");
    pause(&mut lp);
    resume(&mut lp);
    let plain = ModifiersState::default();
    assert!(!escape(&mut lp, true, plain), "the client gets the press");
    assert!(!escape(&mut lp, false, plain), "and the release");
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    std::mem::swap(&mut lp.state, &mut h.wire.state);
}
