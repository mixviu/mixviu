// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The harness drives a pointer button through the server's primary seat and
//! the client receives it with a serial it can hand to `xdg_toplevel.move` /
//! `.resize` (the harness half; the real-grab tests build on this).

use seat::inject::{button, button_on};
use surfaces::SeatKind::{self, Agent, Human};
use testkit::Harness;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::{
    xdg_surface::XdgSurface,
    xdg_toplevel::{ResizeEdge, XdgToplevel},
};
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
    other_window(h).0
}

fn other_window(h: &mut Harness) -> (usize, WlSurface, XdgSurface, XdgToplevel) {
    let b = h.add_client();
    let surface = h.extra_clients[b].create_surface();
    let (xdg, top) = h.extra_clients[b].toplevel(&surface);
    h.extra_clients[b].commit(&surface);
    h.roundtrip_client(b);
    h.extra_clients[b].attach(&surface, 320, 240);
    h.roundtrip_client(b);
    h.tick_frame();
    (b, surface, xdg, top)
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
    assert!(
        matches!(events.as_slice(), [(_, BTN_RIGHT, true, _)]),
        "A {:?}, B {events:?}",
        h.client.state.buttons
    );
    assert_eq!(h.client.state.buttons.len(), 1);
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

fn next_click(h: &mut Harness, seat: SeatKind) {
    route(h, |lp| {
        button_on(lp, seat, BTN_LEFT, true, 6);
        button_on(lp, seat, BTN_LEFT, false, 7);
    });
}

fn assert_click(events: &[(u32, u32, bool, usize)]) {
    assert!(
        matches!(events, [(_, BTN_LEFT, true, _), (_, BTN_LEFT, false, _)]),
        "{events:?}"
    );
}

#[test]
fn desktop_press_then_window_maps_under_the_pointer() {
    let mut h = Harness::new();
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    pointer.set_location((160.0, 120.0).into());
    route(&mut h, |lp| button(lp, BTN_LEFT, true, 1));
    assert_eq!(pointer.current_pressed(), [BTN_LEFT]);
    assert!(pointer.current_focus().is_none());
    let _window = h.mapped_toplevel(320, 240);
    route(&mut h, |lp| {
        seat::pointer::input::retarget_stationary(lp);
        button(lp, BTN_LEFT, false, 2);
    });
    assert!(pointer.current_pressed().is_empty());
    assert_eq!(h.client.state.buttons, []);
    next_click(&mut h, Human);
    assert_click(&h.client.state.buttons);
}

fn lock_cycle(press_before_lock: bool, release_before_unlock: bool) {
    let mut h = Harness::new();
    let _window = h.mapped_toplevel(320, 240);
    over_window(&mut h, Human, |lp| {
        if press_before_lock {
            button(lp, BTN_LEFT, true, 1);
        }
    });
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    h.client.state.pointer_events.clear();
    let lock = h.client.lock_session();
    h.roundtrip();
    assert!(pointer.current_focus().is_none());
    // wl_pointer.leave without a same-frame enter resets client button state.
    let events = &h.client.state.pointer_events;
    assert!(events.starts_with(&[(0, "leave"), (0, "frame")]));
    if !press_before_lock {
        // Between acceptance and policy entry there is no lock surface.
        // Press over bare canvas, outside the window hidden by the lock.
        pointer.set_location((1700.0, 900.0).into());
        route(&mut h, |lp| button(lp, BTN_LEFT, true, 2));
        assert!(pointer.current_focus().is_none());
    }
    assert_eq!(pointer.current_pressed(), [BTN_LEFT]);
    let output = h.wire.inner.output.name();
    h.wire.state.session_lock.mark_built(&output);
    h.wire.state.session_lock.mark_presented(&output);
    route(&mut h, world::comp::session_lock::service);
    if release_before_unlock {
        route(&mut h, |lp| button(lp, BTN_LEFT, false, 3));
    }
    lock.unlock_and_destroy();
    h.roundtrip();
    assert!(!h.wire.state.session_lock.phase().active());
    route(&mut h, world::comp::session_lock::service);
    over_window(&mut h, Human, |lp| {
        assert!(pointer.current_focus().is_some());
        if !release_before_unlock {
            button(lp, BTN_LEFT, false, 4);
        }
    });
    assert!(pointer.current_pressed().is_empty());
    assert_eq!(h.client.state.buttons.len(), usize::from(press_before_lock));
    next_click(&mut h, Human);
    assert_click(&h.client.state.buttons[usize::from(press_before_lock)..]);
}

#[test]
fn lock_surface_press_does_not_follow_its_client_across_unlock() {
    let mut h = Harness::new();
    let _window = h.mapped_toplevel(320, 240);
    let lock = h.client.lock_session();
    h.roundtrip();
    let surface = h.client.create_surface();
    let role = h.client.lock_surface(&lock, &surface);
    h.roundtrip();
    let (w, height) = h.client.state.lock_configure_sizes[0];
    h.client.attach(&surface, w as i32, height as i32);
    h.roundtrip();
    let output = h.wire.inner.output.name();
    h.wire.state.session_lock.mark_built(&output);
    h.wire.state.session_lock.mark_presented(&output);
    route(&mut h, world::comp::session_lock::service);
    over_window(&mut h, Human, |lp| button(lp, BTN_LEFT, true, 1));
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    let focus = pointer.current_focus().unwrap();
    assert!(h.wire.state.session_lock.owns(&focus));
    assert!(matches!(
        h.client.state.buttons[..],
        [(_, BTN_LEFT, true, _)]
    ));
    lock.unlock_and_destroy();
    role.destroy();
    surface.destroy();
    h.roundtrip();
    route(&mut h, world::comp::session_lock::service);
    over_window(&mut h, Human, |lp| {
        assert_ne!(pointer.current_focus().unwrap(), focus);
        button(lp, BTN_LEFT, false, 2);
    });
    assert!(pointer.current_pressed().is_empty());
    assert_eq!(h.client.state.buttons.len(), 1);
    next_click(&mut h, Human);
    assert_click(&h.client.state.buttons[1..]);
}

#[test]
fn lock_screen_press_without_focus_does_not_escape_on_unlock() {
    lock_cycle(false, false);
}

#[test]
fn lock_resets_a_client_press_and_the_next_click_works() {
    lock_cycle(true, true);
}

#[test]
fn held_across_unlock_does_not_release_a_reset_press() {
    lock_cycle(true, false);
}

#[test]
fn blank_owns_the_physical_release_even_if_the_seat_release_was_consumed() {
    use world::comp::blank::Edge;

    for move_first in [false, true] {
        let mut h = close_while_pressed(Human, &[BTN_LEFT]);
        let b = map_other_client(&mut h);
        if move_first {
            over_window(&mut h, Human, |_| {});
        }
        h.blank(true);
        h.blank(false);
        let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
        assert!(pointer.current_pressed().is_empty());
        let blank = &mut h.wire.inner.comp.blank;
        assert!(blank.consume_edge(Edge::from_button(BTN_LEFT, false)));
        assert!(!blank.consume_edge(Edge::from_button(BTN_LEFT, true)));
        next_click(&mut h, Human);
        h.roundtrip_client(b);
        assert_click(&h.extra_clients[b].state.buttons);
    }
}

#[test]
fn agent_pointer_off_after_destruction_allows_a_fresh_click() {
    let mut h = close_while_pressed(Agent, &[BTN_LEFT]);
    let b = map_other_client(&mut h);
    route(&mut h, policy_host::input::pointer_off);
    let seats = &h.wire.state.seat;
    let agent = seats.agent.as_ref().unwrap().get_pointer().unwrap();
    assert!(agent.current_focus().is_none());
    assert!(agent.current_pressed().is_empty());
    over_window(&mut h, Agent, |_| {});
    next_click(&mut h, Agent);
    h.roundtrip_client(b);
    assert_click(&h.extra_clients[b].state.buttons);
}

fn grabbed_by_b(kind: &str) -> (Harness, usize, u32) {
    let mut h = close_while_pressed(Human, &[BTN_LEFT]);
    let (b, surface, xdg, top) = other_window(&mut h);
    route(&mut h, |lp| button(lp, BTN_RIGHT, true, 3));
    h.roundtrip_client(b);
    let client = &mut h.extra_clients[b];
    let (serial, _, _, seat) = client.state.buttons[0];
    match kind {
        "popup" => {
            let menu = client.create_surface();
            let (_xdg, popup) = client.popup(&menu, &xdg);
            popup.grab(client.seat(seat), serial);
            client.commit(&menu);
            h.roundtrip_client(b);
            h.extra_clients[b].attach(&menu, 20, 20);
        }
        "move" => top._move(client.seat(seat), serial),
        "resize" => top.resize(client.seat(seat), serial, ResizeEdge::BottomRight),
        "dnd" => {
            client.bind_data_devices();
            client.start_drag(seat, &surface, serial, b"payload");
        }
        _ => unreachable!(),
    }
    h.roundtrip_client(b);
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    assert!(pointer.has_grab(serial.into()));
    assert_eq!(pointer.current_pressed(), [BTN_LEFT, BTN_RIGHT]);
    (h, b, serial)
}

fn foreign_release(kind: &str) {
    let (mut h, b, serial) = grabbed_by_b(kind);
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    let active = |h: &mut Harness| match kind {
        "popup" => h.wire.state.in_popup_grab(),
        "dnd" => h.wire.state.dnd.for_seat(Human).active,
        _ => h.comp().interactive.is_some_and(|grab| !grab.ended),
    };
    assert!(active(&mut h));
    route(&mut h, |lp| button(lp, BTN_LEFT, false, 4));
    h.roundtrip_client(b);
    assert_eq!(pointer.current_pressed(), [BTN_RIGHT]);
    assert!(pointer.has_grab(serial.into()));
    assert!(active(&mut h));
    route(&mut h, |lp| button(lp, BTN_RIGHT, false, 5));
    h.roundtrip_client(b);
    assert!(pointer.current_pressed().is_empty());
    // A menu stays up after the release that opened it.
    assert_eq!(active(&mut h), kind == "popup");
    assert_eq!(pointer.is_grabbed(), kind == "popup");
    let events = &h.extra_clients[b].state.buttons;
    let edges: Vec<_> = events.iter().map(|&(_, b, down, _)| (b, down)).collect();
    if matches!(kind, "move" | "resize") {
        assert_eq!(edges, [(BTN_RIGHT, true)]);
    } else {
        assert_eq!(edges, [(BTN_RIGHT, true), (BTN_RIGHT, false)]);
    }
}

#[test]
fn foreign_release_during_popup_grab() {
    foreign_release("popup");
}

#[test]
fn foreign_release_during_move() {
    foreign_release("move");
}

#[test]
fn foreign_release_during_resize() {
    foreign_release("resize");
}

#[test]
fn foreign_release_during_drag() {
    foreign_release("dnd");
}

#[test]
fn drag_can_finish_if_the_foreign_button_is_last() {
    let (mut h, b, _) = grabbed_by_b("dnd");
    route(&mut h, |lp| {
        button(lp, BTN_RIGHT, false, 4);
        button(lp, BTN_LEFT, false, 5);
    });
    h.roundtrip_client(b);
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    assert!(pointer.current_pressed().is_empty());
    assert!(!pointer.is_grabbed());
    assert!(!h.wire.state.dnd.for_seat(Human).active);
    let state = &h.extra_clients[b].state;
    assert_eq!(state.clipboard.drag_events, 0);
    let events = &state.buttons;
    let edges: Vec<_> = events.iter().map(|&(_, b, down, _)| (b, down)).collect();
    assert_eq!(edges, [(BTN_RIGHT, true), (BTN_RIGHT, false)]);
}

#[test]
fn a_new_press_through_a_live_grab_keeps_its_own_release() {
    for kind in ["popup", "dnd"] {
        let (mut h, b, serial) = grabbed_by_b(kind);
        route(&mut h, |lp| button(lp, BTN_LEFT, false, 4));
        h.roundtrip_client(b);
        h.extra_clients[b].state.buttons.clear();
        next_click(&mut h, Human);
        h.roundtrip_client(b);
        assert_click(&h.extra_clients[b].state.buttons);
        let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
        assert!(pointer.has_grab(serial.into()));
        assert_eq!(pointer.current_pressed(), [BTN_RIGHT]);
        route(&mut h, |lp| button(lp, BTN_RIGHT, false, 9));
    }
}

#[test]
fn destroying_a_grabbed_popup_root_does_not_target_the_next_window() {
    let mut h = Harness::new();
    let (a, xdg, top) = h.mapped_toplevel(320, 240);
    over_window(&mut h, Human, |lp| button(lp, BTN_LEFT, true, 2));
    let (serial, _, _, seat) = h.client.state.buttons[0];
    let menu = h.client.create_surface();
    let (_xdg, popup) = h.client.popup(&menu, &xdg);
    popup.grab(h.client.seat(seat), serial);
    h.client.commit(&menu);
    h.roundtrip();
    h.client.attach(&menu, 20, 20);
    h.roundtrip();
    assert!(h.wire.state.in_popup_grab());
    top.destroy();
    xdg.destroy();
    a.destroy();
    h.roundtrip();
    let b = map_other_client(&mut h);
    route(&mut h, |lp| button(lp, BTN_LEFT, false, 3));
    h.roundtrip_client(b);
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    assert!(pointer.current_pressed().is_empty());
    assert!(!pointer.is_grabbed());
    assert_eq!(h.extra_clients[b].state.buttons, []);
    next_click(&mut h, Human);
    h.roundtrip_client(b);
    assert_click(&h.extra_clients[b].state.buttons);
}

#[test]
fn destroying_a_move_resize_or_drag_origin_does_not_target_the_next_window() {
    for kind in ["move", "resize", "dnd"] {
        let mut h = Harness::new();
        h.client.bind_data_devices();
        let (a, xdg, top) = h.mapped_toplevel(320, 240);
        over_window(&mut h, Human, |lp| button(lp, BTN_LEFT, true, 2));
        let (serial, _, _, seat) = h.client.state.buttons[0];
        match kind {
            "move" => top._move(h.client.seat(seat), serial),
            "resize" => top.resize(h.client.seat(seat), serial, ResizeEdge::BottomRight),
            _ => {
                h.client.start_drag(seat, &a, serial, b"payload");
            }
        }
        h.roundtrip();
        let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
        assert!(pointer.is_grabbed());
        if kind == "dnd" {
            assert!(h.wire.state.dnd.for_seat(Human).active);
        } else {
            assert!(h.comp().interactive.is_some());
        }
        top.destroy();
        xdg.destroy();
        a.destroy();
        h.roundtrip();
        let b = map_other_client(&mut h);
        h.extra_clients[b].bind_data_devices();
        h.roundtrip_client(b);
        route(&mut h, |lp| button(lp, BTN_LEFT, false, 3));
        h.roundtrip_client(b);
        assert!(pointer.current_pressed().is_empty(), "{kind}");
        assert!(!pointer.is_grabbed(), "{kind}");
        assert!(!h.wire.state.dnd.for_seat(Human).active);
        assert!(h.comp().interactive.is_none_or(|grab| grab.ended));
        assert_eq!(h.extra_clients[b].state.clipboard.drag_events, 0);
        // The explicit grab started on A and there was never motion to B.
        // A synthetic pointer crossing here would target B during teardown.
        assert!(h.extra_clients[b].state.enter_serial.is_none(), "{kind}");
        assert_eq!(h.extra_clients[b].state.buttons, []);
        next_click(&mut h, Human);
        assert_click(&h.extra_clients[b].state.buttons);
    }
}
