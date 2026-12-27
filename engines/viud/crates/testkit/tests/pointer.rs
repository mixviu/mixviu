// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The harness drives a pointer button through the server's primary seat and
//! the client receives it with a serial it can hand to `xdg_toplevel.move` /
//! `.resize` (the harness half; the real-grab tests build on this).

use seat::inject::{button, button_on};
use surfaces::SeatKind::{self, Agent, Human};
use testkit::Harness;
use world::state::Loop;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

#[test]
fn a_press_reaches_the_client_with_a_serial_and_its_seat() {
    let mut h = Harness::new();
    let (surface, _xdg, _toplevel) = h.mapped_toplevel(64, 48);
    let serial = h.press(&surface, BTN_LEFT);
    assert!(
        h.client.state.enter_serial.is_some(),
        "the pointer entered the surface first"
    );
    let (_, button, pressed, seat) = *h
        .client
        .state
        .buttons
        .iter()
        .find(|(s, ..)| *s == serial)
        .expect("the press arrived");
    assert_eq!(button, BTN_LEFT);
    assert!(pressed);
    // The seat it came from is the one a move/resize request must name.
    let _primary = h.client.seat(seat);
    let released = h.release(&surface, BTN_LEFT);
    assert_ne!(released, serial, "each button event has its own serial");
}

// Drive viud's actual press and release paths with the harness's live seats.
fn route(h: &mut Harness, input: impl FnOnce(&mut Loop)) {
    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    input(&mut lp);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    h.roundtrip();
}

fn over_window(h: &mut Harness, seat: SeatKind, input: impl FnOnce(&mut Loop)) {
    let space = &h.wire.inner.space.state;
    let origin = space
        .element_location(space.elements().next().unwrap())
        .unwrap();
    let centre = (f64::from(origin.x) + 160.0, f64::from(origin.y) + 120.0);
    route(h, |lp| {
        let handle = world::comp::injection::seat(lp, seat).unwrap();
        seat::pointer::input::native_motion::dispatch::dispatch_on(
            lp,
            1,
            None,
            handle.get_pointer().unwrap(),
            centre.into(),
            None,
            false,
            seat,
            None,
        );
        input(lp);
    });
}

fn close_while_pressed(seat: SeatKind, buttons: &[u32]) -> Harness {
    let mut h = Harness::new();
    let (a, xdg, top) = h.mapped_toplevel(320, 240);
    over_window(&mut h, seat, |lp| {
        for &code in buttons {
            button_on(lp, seat, code, true, 2);
        }
    });
    assert_eq!(h.client.state.buttons.len(), buttons.len());
    for (&(_, code, pressed, _), &expected) in h.client.state.buttons.iter().zip(buttons) {
        assert_eq!((code, pressed), (expected, true));
    }
    top.destroy();
    xdg.destroy();
    a.destroy();
    h.roundtrip();
    h
}

fn map_other_client(h: &mut Harness) -> usize {
    let b = h.add_client();
    let surface = h.extra_clients[b].create_surface();
    let _window = h.extra_clients[b].toplevel(&surface);
    h.extra_clients[b].commit(&surface);
    h.roundtrip_client(b);
    h.extra_clients[b].attach(&surface, 320, 240);
    h.roundtrip_client(b);
    h.tick_frame();
    b
}

#[test]
fn release_after_window_gone() {
    let mut h = close_while_pressed(Human, &[BTN_LEFT]);
    let b = map_other_client(&mut h);
    over_window(&mut h, Human, |lp| button(lp, BTN_LEFT, false, 3));
    h.roundtrip_client(b);
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    assert!(pointer.current_pressed().is_empty());
    assert!(pointer.current_focus().is_some());
    assert!(h.extra_clients[b].state.enter_serial.is_some());
    assert_eq!(h.extra_clients[b].state.buttons, []);

    route(&mut h, |lp| {
        button(lp, BTN_LEFT, true, 4);
        button(lp, BTN_LEFT, false, 5);
    });
    h.roundtrip_client(b);
    assert!(matches!(
        h.extra_clients[b].state.buttons.as_slice(),
        [(_, BTN_LEFT, true, _), (_, BTN_LEFT, false, _)]
    ));
}

#[test]
fn release_without_motion_after_destruction() {
    for desktop in [true, false] {
        let mut h = close_while_pressed(Human, &[BTN_LEFT]);
        let b = (!desktop).then(|| map_other_client(&mut h));
        route(&mut h, |lp| button(lp, BTN_LEFT, false, 3));
        let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
        assert!(pointer.current_pressed().is_empty());
        assert!(!pointer.is_grabbed());
        assert_eq!(pointer.current_focus().is_none(), desktop);
        if let Some(b) = b {
            h.roundtrip_client(b);
            assert!(h.extra_clients[b].state.enter_serial.is_some());
            assert_eq!(h.extra_clients[b].state.buttons, []);
        }
    }
}

#[test]
fn both_releases_stay_with_the_original_client() {
    let mut h = close_while_pressed(Human, &[BTN_LEFT, BTN_RIGHT]);
    let b = map_other_client(&mut h);
    over_window(&mut h, Human, |lp| {
        let pointer = lp.state.seat.seat.get_pointer().unwrap();
        button(lp, BTN_LEFT, false, 3);
        assert_eq!(pointer.current_pressed(), [BTN_RIGHT]);
        button(lp, BTN_RIGHT, false, 4);
        assert!(pointer.current_pressed().is_empty());
    });
    h.roundtrip_client(b);
    assert_eq!(h.extra_clients[b].state.buttons, []);
}

#[test]
fn agent_release_does_not_disturb_the_human_click() {
    let mut h = close_while_pressed(Agent, &[BTN_LEFT]);
    let b = map_other_client(&mut h);
    over_window(&mut h, Human, |lp| button(lp, BTN_LEFT, true, 3));
    over_window(&mut h, Agent, |lp| {
        button_on(lp, Agent, BTN_LEFT, false, 4);
        let agent = lp.state.seat.agent.as_ref().unwrap().get_pointer().unwrap();
        assert!(agent.current_pressed().is_empty());
        let human = lp.state.seat.seat.get_pointer().unwrap();
        assert_eq!(human.current_pressed(), [BTN_LEFT]);
        button(lp, BTN_LEFT, false, 5);
    });
    h.roundtrip_client(b);
    assert!(matches!(
        h.extra_clients[b].state.buttons.as_slice(),
        [(_, BTN_LEFT, true, 0), (_, BTN_LEFT, false, 0)]
    ));
}

fn close_pressed_popup() -> Harness {
    use smithay::desktop::PopupManager;
    use smithay::input::pointer::{ButtonEvent, MotionEvent};
    use smithay::utils::SERIAL_COUNTER;

    let mut h = Harness::new();
    let (_, parent, _) = h.mapped_toplevel(320, 240);
    let menu = h.client.create_surface();
    let (xdg, popup) = h.client.popup(&menu, &parent);
    h.client.commit(&menu);
    h.roundtrip();
    h.client.attach(&menu, 20, 20);
    h.roundtrip();
    let root = h.wire.inner.space.state.elements().next().unwrap();
    let root = root.toplevel().unwrap().wl_surface();
    let (target, _) = PopupManager::popups_for_surface(root).next().unwrap();
    let state = &mut h.wire.state;
    let pointer = state.seat.seat.get_pointer().unwrap();
    pointer.motion(
        state,
        Some((target.wl_surface().clone(), (159.0, 119.0).into())),
        &MotionEvent {
            location: (160.0, 120.0).into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: 1,
        },
    );
    world::seat::send_button(
        &pointer,
        state,
        &ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time: 2,
            button: BTN_LEFT,
            state: smithay::backend::input::ButtonState::Pressed,
        },
    );
    pointer.frame(state);
    h.roundtrip();
    assert!(matches!(
        h.client.state.buttons.as_slice(),
        [(_, BTN_LEFT, true, _)]
    ));
    popup.destroy();
    xdg.destroy();
    menu.destroy();
    h.roundtrip();
    h
}

#[test]
fn popup_release_can_reach_its_own_parent() {
    let mut h = close_pressed_popup();
    over_window(&mut h, Human, |lp| button(lp, BTN_LEFT, false, 3));
    assert!(matches!(
        h.client.state.buttons.as_slice(),
        [(_, BTN_LEFT, true, _), (_, BTN_LEFT, false, _)]
    ));
}

#[test]
fn popup_over_another_client_does_not_redirect_the_release() {
    let mut h = close_pressed_popup();
    // Keep the parent mapped, away from the pointer. B is under the popup.
    let space = &mut h.wire.inner.space.state;
    let parent = space.elements().next().unwrap().clone();
    space.map_element(parent.clone(), (500, 400), false);
    let b = map_other_client(&mut h);
    let space = &mut h.wire.inner.space.state;
    let other = space.elements().find(|w| **w != parent).unwrap().clone();
    space.map_element(other, (0, 0), false);
    route(&mut h, |lp| button(lp, BTN_LEFT, false, 3));
    h.roundtrip_client(b);
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    assert!(pointer.current_pressed().is_empty());
    assert!(h.extra_clients[b].state.enter_serial.is_some());
    assert_eq!(h.extra_clients[b].state.buttons, []);
    assert!(matches!(
        h.client.state.buttons.as_slice(),
        [(_, BTN_LEFT, true, _)]
    ));
}

#[test]
fn stationary_right_press_after_left_target_dies() {
    let mut h = close_while_pressed(Human, &[BTN_LEFT]);
    let b = map_other_client(&mut h);
    route(&mut h, |lp| button(lp, BTN_RIGHT, true, 3));
    h.roundtrip_client(b);
    let events = &h.extra_clients[b].state.buttons;
    assert!(matches!(events.as_slice(), [(_, BTN_RIGHT, true, _)]), "{events:?}");
    route(&mut h, |lp| {
        let pointer = lp.state.seat.seat.get_pointer().unwrap();
        let serial = pointer.with_grab(|serial, _| serial).unwrap();
        button(lp, BTN_LEFT, false, 4);
        assert!(pointer.has_grab(serial));
        assert_eq!(pointer.current_pressed(), [BTN_RIGHT]);
        button(lp, BTN_RIGHT, false, 5);
        assert!(pointer.current_pressed().is_empty());
        assert!(!pointer.is_grabbed());
    });
    h.roundtrip_client(b);
    assert!(matches!(
        h.extra_clients[b].state.buttons.as_slice(),
        [(_, BTN_RIGHT, true, _), (_, BTN_RIGHT, false, _)]
    ));
}

#[test]
fn lock_keeps_a_held_release_off_the_window() {
    let mut h = Harness::new();
    let _window = h.mapped_toplevel(320, 240);
    over_window(&mut h, Human, |lp| button(lp, BTN_LEFT, true, 2));
    let _lock = h.client.lock_session();
    h.roundtrip();
    assert!(h.wire.state.session_lock.phase().active());
    route(&mut h, |lp| button(lp, BTN_LEFT, false, 3));
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    assert!(pointer.current_pressed().is_empty());
    assert!(pointer.current_focus().is_none());
    assert!(matches!(
        h.client.state.buttons.as_slice(),
        [(_, BTN_LEFT, true, _)]
    ));
}
