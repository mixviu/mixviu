// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! The headless human seat keeps its keyboard, so a window can take focus.
//! Without a GPU: the real protocol engine through testkit, with the seat
//! stripped exactly as `headless::wire::wire` strips it.
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::seat::WaylandFocus;
use testkit::Harness;

#[test]
fn ending_an_agent_drag_preserves_human_drag_artwork_focus_and_holds() {
    use smithay::input::dnd::DndGrabHandler;
    use world::comp::injection::SeatKind::{Agent, Human};
    let mut h = Harness::new();
    let (a, _, _) = h.mapped_toplevel(64, 48);
    h.press(&a, 0x110);
    let human = h.wire.state.seat.seat.clone();
    let pointer = human.get_pointer().unwrap();
    let keyboard = human.get_keyboard().unwrap();
    let human_surface = pointer.current_focus().unwrap();
    let (b, _, _) = h.mapped_toplevel(64, 48);
    h.agent_press(&b, 0x111);
    let agent = h.wire.state.seat.agent.clone().unwrap();
    let agent_surface = agent.get_pointer().unwrap().current_focus().unwrap();
    let before = (
        pointer.current_location(),
        pointer.current_focus(),
        pointer.current_pressed(),
        keyboard.current_focus(),
        keyboard.pressed_keys(),
    );
    // Exercise the actual completion callbacks with simultaneous per-seat
    // protocol state. Native start/drop/Stop coverage is separate.
    for dropped in [false, true] {
        h.wire.state.dnd.for_seat_mut(Human).active = true;
        h.wire.state.dnd.for_seat_mut(Human).icon = Some(human_surface.clone());
        h.wire.state.dnd.for_seat_mut(Agent).active = true;
        h.wire.state.dnd.for_seat_mut(Agent).icon = Some(agent_surface.clone());
        h.wire.state.toplevel_drag.moves = vec![
            (Human, human_surface.clone(), (11.0, 17.0).into()),
            (Agent, agent_surface.clone(), (23.0, 29.0).into()),
        ];
        if dropped {
            h.wire
                .state
                .dropped(None, false, agent.clone(), (0.0, 0.0).into());
        } else {
            h.wire.state.cancelled(agent.clone(), (0.0, 0.0).into());
            assert_eq!(h.wire.state.toplevel_drag.moves.len(), 1);
        }
        assert!(h.wire.state.dnd.for_seat(Human).active);
        assert_eq!(
            h.wire.state.dnd.for_seat(Human).icon,
            Some(human_surface.clone())
        );
        assert!(!h.wire.state.dnd.for_seat(Agent).active);
        assert!(h.wire.state.dnd.for_seat(Agent).icon.is_none());
        assert_eq!(
            before,
            (
                pointer.current_location(),
                pointer.current_focus(),
                pointer.current_pressed(),
                keyboard.current_focus(),
                keyboard.pressed_keys(),
            )
        );
    }
}

#[test]
fn human_delivery_yields_only_its_recipient_for_500_ms() {
    use smithay::backend::input::ButtonState;
    use smithay::input::pointer::ButtonEvent;
    let mut h = Harness::new();
    let (a, _, _) = h.mapped_toplevel(64, 48);
    h.press(&a, 0x110);
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    let recipient = pointer.current_focus().unwrap();
    let (b, _, _) = h.mapped_toplevel(64, 48);
    h.agent_press(&b, 0x111);
    let other = h
        .wire
        .state
        .seat
        .agent
        .as_ref()
        .unwrap()
        .get_pointer()
        .unwrap()
        .current_focus()
        .unwrap();
    let keyboard = h.wire.state.seat.seat.get_keyboard().unwrap();
    keyboard.set_focus(
        &mut h.wire.state,
        Some(other.clone()),
        SERIAL_COUNTER.next_serial(),
    );
    h.wire.state.seat.human_surface_input.clear();
    h.wire.state.seat.human_input_dispatch = true;
    pointer.button(
        &mut h.wire.state,
        &ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time: 1,
            button: 0x111,
            state: ButtonState::Pressed,
        },
    );
    h.wire.state.seat.human_input_dispatch = false;
    let before = (
        pointer.current_location(),
        pointer.current_focus(),
        pointer.current_pressed(),
        keyboard.current_focus(),
        keyboard.pressed_keys(),
    );
    assert!(h.wire.state.seat.agent_yielded(&recipient));
    assert!(
        !h.wire.state.seat.agent_yielded(&other),
        "the unrelated keyboard focus must not yield"
    );
    h.wire.state.seat.human_surface_input[0].1 =
        std::time::Instant::now() - std::time::Duration::from_millis(501);
    assert!(!h.wire.state.seat.agent_yielded(&recipient));
    // The yield check itself never changes human input state.
    assert_eq!(
        before,
        (
            pointer.current_location(),
            pointer.current_focus(),
            pointer.current_pressed(),
            keyboard.current_focus(),
            keyboard.pressed_keys()
        )
    );
}

#[test]
fn an_agent_constraint_restoration_never_consumes_or_warps_the_human_pointer() {
    use smithay::wayland::pointer_constraints::PointerConstraintsHandler;
    let mut h = Harness::new();
    let (surface, _, _) = h.mapped_toplevel(64, 48);
    h.press(&surface, 0x110);
    h.agent_press(&surface, 0x111);
    let human = h.wire.state.seat.seat.get_pointer().unwrap();
    let agent = h
        .wire
        .state
        .seat
        .agent
        .as_ref()
        .unwrap()
        .get_pointer()
        .unwrap();
    let server = agent.current_focus().unwrap();
    let before = (
        human.current_location(),
        human.current_focus(),
        human.current_pressed(),
        human.is_grabbed(),
    );
    let human_hint = (server.clone(), (17.0, 19.0).into());
    h.wire.state.seat.unlock_restoration_location = Some(human_hint.clone());
    h.wire.state.seat.agent_unlock_restoration_location =
        Some((server.clone(), (23.0, 29.0).into()));
    h.wire.state.remove_constraint(&server, &agent, None);
    assert_eq!(
        h.wire.state.seat.unlock_restoration_location,
        Some(human_hint.clone())
    );
    h.roundtrip();
    assert_eq!(
        h.wire.state.seat.unlock_restoration_location,
        Some(human_hint)
    );
    assert_eq!(
        before,
        (
            human.current_location(),
            human.current_focus(),
            human.current_pressed(),
            human.is_grabbed()
        )
    );
    assert_ne!(agent.current_location(), human.current_location());
}

#[test]
fn agent_corner_and_binding_state_preserve_the_human_pointer_focus_and_holds() {
    use smithay::backend::input::KeyState;
    use smithay::input::keyboard::{FilterResult, Keycode};
    use world::comp::injection::SeatKind;
    let mut h = Harness::new();
    let (surface, _, _) = h.mapped_toplevel(64, 48);
    h.press(&surface, 0x110);
    let primary = h.wire.state.seat.seat.clone();
    let pointer = primary.get_pointer().unwrap();
    let keyboard = primary.get_keyboard().unwrap();
    keyboard.input::<(), _>(
        &mut h.wire.state,
        Keycode::new(38),
        KeyState::Pressed,
        SERIAL_COUNTER.next_serial(),
        1,
        |_, _, _| FilterResult::Forward,
    );
    let before = (
        pointer.current_location(),
        pointer.current_focus(),
        pointer.current_pressed(),
        keyboard.current_focus(),
        keyboard.pressed_keys(),
    );
    h.agent_press(&surface, 0x111);
    let corners = &mut h.wire.inner.comp.corners;
    let mut config = corners.config();
    config.dwell_ms = 0;
    corners.set_config(config);
    corners.for_seat_mut(SeatKind::Agent).sample(
        "example",
        (1280.0, 720.0),
        (1.0, 1.0),
        (0.0, 0.0),
        false,
    );
    std::thread::sleep(std::time::Duration::from_millis(2));
    corners.tick_seats();
    assert!(corners.engaged().is_none());
    assert!(
        corners
            .for_seat_mut(SeatKind::Agent)
            .press(0x110, vec![], false)
    );
    assert!(!corners.release(0x110));
    assert!(corners.for_seat_mut(SeatKind::Agent).release(0x110));
    let bindings = &mut h.wire.inner.comp.bindings;
    bindings.ensure("headless");
    let modifier = policy::bindings::Modifiers {
        logo: true,
        ..Default::default()
    };
    assert!(matches!(
        bindings.for_seat_mut(SeatKind::Agent).table_key(
            113,
            true,
            Some(smithay::input::keyboard::keysyms::KEY_Left),
            &modifier,
            false
        ),
        policy::bindings::KeyDisposition::Act(_)
    ));
    assert_eq!(
        bindings.table_key(
            113,
            false,
            Some(smithay::input::keyboard::keysyms::KEY_Left),
            &modifier,
            false
        ),
        policy::bindings::KeyDisposition::Forward
    );
    let after = (
        pointer.current_location(),
        pointer.current_focus(),
        pointer.current_pressed(),
        keyboard.current_focus(),
        keyboard.pressed_keys(),
    );
    assert_eq!(before, after);
}

#[test]
fn headless_human_seat_keeps_a_keyboard_so_a_window_takes_focus() {
    let mut h = Harness::new();
    headless::wire::human_seat_without_sources(&mut h.wire.state.seat.seat);
    let seat = h.wire.state.seat.seat.clone();
    assert!(seat.get_pointer().is_none(), "seat0 has no pointer source");
    assert!(seat.get_touch().is_none(), "seat0 has no touch source");
    let keyboard = seat
        .get_keyboard()
        .expect("seat0 keeps its keyboard: window focus lives there");

    let (_surface, _xdg, _toplevel) = h.mapped_toplevel(64, 48);
    h.roundtrip();
    let window = h.wire.inner.space.state.elements().next().unwrap().clone();
    let server = window.wl_surface().unwrap().into_owned();
    let id = h.wire.inner.comp.id_for_surface(&server).expect("a record");

    // What `comp.window.focus` does (`focus_keyboard`), then its read-back.
    keyboard.set_focus(
        &mut h.wire.state,
        Some(server.clone()),
        SERIAL_COUNTER.next_serial(),
    );
    h.roundtrip();
    let focused = keyboard
        .current_focus()
        .and_then(|surface| h.wire.inner.comp.id_for_surface(&surface));
    assert_eq!(focused, Some(id), "comp.window.focus would answer refused");
}
