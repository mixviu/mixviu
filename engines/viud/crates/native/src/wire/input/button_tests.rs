// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::{drop_paused_event, release_held};
use seat::inject::{Btn, Injected};
use smithay::backend::input::ButtonState::{Pressed, Released};
use smithay::backend::input::{ButtonState, InputEvent};
use std::time::Duration;
use testkit::Harness;
use world::state::{Loop, StatusSession};

const LEFT: u32 = 0x110;

fn button(lp: &mut Loop, state: ButtonState, time: u32) {
    let paused = matches!(lp.inner.status_session, StatusSession::Paused);
    if !drop_paused_event(paused, false) {
        let event = Btn {
            button: LEFT,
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
    pointer.motion(
        &mut lp.state,
        None,
        &smithay::input::pointer::MotionEvent {
            location: at.into(),
            serial: smithay::utils::SERIAL_COUNTER.next_serial(),
            time: 0,
        },
    );
    button(&mut lp, Pressed, 1);
    assert_eq!(pointer.current_pressed(), [LEFT]);
    assert!(pointer.current_focus().is_some(), "window at {at:?}");
    finish_first_click(&mut lp);
    assert!(pointer.current_pressed().is_empty());
    button(&mut lp, Pressed, 5);
    button(&mut lp, Released, 6);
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

fn check_clicks(finish_first_click: fn(&mut Loop)) {
    // Bound the entire sequence, including the harness's setup roundtrips.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(sequence(finish_first_click)).unwrap());
    let click = [(LEFT, true), (LEFT, false)];
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        click.repeat(2)
    );
}

#[test]
fn release_after_resume() {
    check_clicks(|lp| {
        pause(lp);
        resume(lp);
        button(lp, Released, 2);
    });
}

#[test]
fn release_before_resume() {
    check_clicks(|lp| {
        pause(lp);
        button(lp, Released, 2);
        resume(lp);
    });
}

#[test]
fn overlapping_left_buttons_share_one_seat_hold() {
    check_clicks(|lp| {
        button(lp, Pressed, 2);
        button(lp, Released, 3);
        let pointer = lp.state.seat.seat.get_pointer().unwrap();
        assert!(pointer.current_pressed().is_empty());
        button(lp, Released, 4);
    });
}
