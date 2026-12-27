// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The harness drives a pointer button through the server's primary seat and
//! the client receives it with a serial it can hand to `xdg_toplevel.move` /
//! `.resize` (the harness half; the real-grab tests build on this).

use testkit::Harness;
use world::state::Loop;

const BTN_LEFT: u32 = 0x110;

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

fn over_window(h: &mut Harness, input: impl FnOnce(&mut Loop)) {
    let space = &h.wire.inner.space.state;
    let origin = space
        .element_location(space.elements().next().unwrap())
        .unwrap();
    let centre = (f64::from(origin.x) + 160.0, f64::from(origin.y) + 120.0);
    route(h, |lp| {
        let pointer = lp.state.seat.seat.get_pointer().unwrap();
        seat::pointer::input::native_motion::dispatch::dispatch(
            lp,
            1,
            None,
            pointer,
            centre.into(),
            None,
            false,
        );
        input(lp);
    });
}

#[test]
fn release_after_window_gone() {
    let mut h = Harness::new();
    let (a, xdg, top) = h.mapped_toplevel(320, 240);
    over_window(&mut h, |lp| seat::inject::button(lp, BTN_LEFT, true, 2));
    assert!(matches!(h.client.state.buttons.as_slice(), [(_, BTN_LEFT, true, _)]));
    top.destroy();
    xdg.destroy();
    a.destroy();
    h.roundtrip();

    let b = h.add_client();
    let surface = h.extra_clients[b].create_surface();
    let _window = h.extra_clients[b].toplevel(&surface);
    h.extra_clients[b].commit(&surface);
    h.roundtrip_client(b);
    h.extra_clients[b].attach(&surface, 320, 240);
    h.roundtrip_client(b);
    h.tick_frame();
    over_window(&mut h, |lp| seat::inject::button(lp, BTN_LEFT, false, 3));
    h.roundtrip_client(b);
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    assert!(pointer.current_pressed().is_empty());
    assert!(h.extra_clients[b].state.enter_serial.is_some());
    assert_eq!(h.extra_clients[b].state.buttons, []);

    route(&mut h, |lp| {
        seat::inject::button(lp, BTN_LEFT, true, 4);
        seat::inject::button(lp, BTN_LEFT, false, 5);
    });
    h.roundtrip_client(b);
    assert!(matches!(
        h.extra_clients[b].state.buttons.as_slice(),
        [(_, BTN_LEFT, true, _), (_, BTN_LEFT, false, _)]
    ));
}
