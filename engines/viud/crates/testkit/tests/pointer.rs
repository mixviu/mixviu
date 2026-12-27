// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The harness drives a pointer button through the server's primary seat and
//! the client receives it with a serial it can hand to `xdg_toplevel.move` /
//! `.resize` (the harness half; the real-grab tests build on this).

use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use policy_host::input::try_retarget_pointer;
use seat::inject::{button, button_on};
use smithay::backend::input::ButtonState;
use smithay::desktop::layer_map_for_output;
use smithay::input::pointer::{ButtonEvent, MotionEvent};
use smithay::output::Output;
use smithay::utils::SERIAL_COUNTER;
use surfaces::SeatKind::{self, Agent, Human};
use testkit::{Harness, client::protocol_id};
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::{
    xdg_surface::XdgSurface,
    xdg_toplevel::{ResizeEdge, XdgToplevel},
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, ZwlrLayerSurfaceV1,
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

struct PanelDesk {
    h: Harness,
    lp: Loop,
    panel: WlSurface,
    layer: ZwlrLayerSurfaceV1,
    window: WlSurface,
}

impl PanelDesk {
    fn new() -> Self {
        Self::with_harness(Harness::new())
    }

    fn with_harness(mut h: Harness) -> Self {
        let (window, _, _) = h.mapped_toplevel(500, 300);
        let space = &mut h.wire.inner.space.state;
        let mapped = space.elements().next().unwrap().clone();
        space.relocate_element(&mapped, (0, 0));
        let mut lp = h.policy_loop();
        world::camera::pin::pin(&mut lp.inner);
        let panel = h.client.create_surface();
        let layer = h.client.layer(&panel, "panel");
        let mut desk = Self {
            h,
            lp,
            panel,
            layer,
            window,
        };
        desk.configure_panel();
        desk.h.client.attach(&desk.panel, 100, 30);
        desk.h.dispatch_before_drain();
        // Establish focus with a single motion before testing stationary changes.
        desk.on_loop(|lp| {
            lp.drain_protocol();
            let pointer = lp.state.seat.seat.get_pointer().unwrap();
            pointer.motion(
                &mut lp.state,
                None,
                &MotionEvent {
                    location: (46.0, 51.0).into(),
                    serial: SERIAL_COUNTER.next_serial(),
                    time: 0,
                },
            );
            assert!(try_retarget_pointer(lp));
            lp.inner.comp.clear_input_geometry_dirty();
        });
        assert_eq!(
            desk.h.client.state.pointer_enters,
            [(protocol_id(&desk.panel), 26.0, 11.0)]
        );
        desk.clear_events();
        desk
    }

    fn commit_panel_config(&self) {
        // Null-buffer unmap resets the layer-shell role state.
        self.layer.set_layer(Layer::Top);
        self.layer.set_anchor(Anchor::Top | Anchor::Left);
        self.layer.set_margin(40, 0, 0, 20);
        self.layer.set_size(100, 30);
        self.panel.commit();
    }

    fn configure_panel(&mut self) {
        self.commit_panel_config();
        self.h.dispatch_before_drain();
        self.on_loop(Loop::drain_protocol);
    }

    fn on_loop(&mut self, f: impl FnOnce(&mut Loop)) {
        std::mem::swap(&mut self.lp.state, &mut self.h.wire.state);
        std::mem::swap(&mut self.lp.inner.comp, &mut self.h.wire.inner.comp);
        f(&mut self.lp);
        std::mem::swap(&mut self.lp.inner.comp, &mut self.h.wire.inner.comp);
        std::mem::swap(&mut self.lp.state, &mut self.h.wire.state);
        self.h.roundtrip();
    }

    fn reconcile(&mut self) -> bool {
        self.h.dispatch_before_drain();
        let mut ran = false;
        self.on_loop(|lp| {
            lp.drain_protocol();
            if lp.inner.comp.input_geometry_dirty() && try_retarget_pointer(lp) {
                lp.inner.comp.clear_input_geometry_dirty();
                ran = true;
            }
        });
        ran
    }

    fn button(&mut self, state: ButtonState) {
        let dispatch = &mut self.h.wire.state;
        let pointer = dispatch.seat.seat.get_pointer().unwrap();
        pointer.button(
            dispatch,
            &ButtonEvent {
                button: BTN_LEFT,
                state,
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
            },
        );
        pointer.frame(dispatch);
        self.h.roundtrip();
    }

    fn clear_events(&mut self) {
        self.h.client.state.pointer_enters.clear();
        self.h.client.state.pointer_leaves.clear();
        self.h.client.state.pointer_motions = 0;
    }

    fn assert_crossing(&self, from: &WlSurface, to: &WlSurface, x: f64, y: f64) {
        let state = &self.h.client.state;
        assert_eq!(state.pointer_leaves, [protocol_id(from)]);
        assert_eq!(state.pointer_enters, [(protocol_id(to), x, y)]);
        assert_eq!(state.pointer_motions, 0);
    }

    /// Move the camera, the human cursor and its focus to `output`.
    fn use_output(&mut self, output: &Output) {
        let origin = self
            .h
            .wire
            .inner
            .space
            .state
            .output_geometry(output)
            .unwrap()
            .loc;
        self.lp.inner.map_output_everywhere(output, origin);
        let key = world::state::output_key(output);
        self.lp.inner.output_views_mut().set_current(&key);
        self.lp.inner.cursor_output = Some(key);
        world::camera::pin::pin(&mut self.lp.inner);
        self.on_loop(|lp| {
            let pointer = lp.state.seat.seat.get_pointer().unwrap();
            pointer.motion(
                &mut lp.state,
                None,
                &MotionEvent {
                    location: (46.0, 51.0).into(),
                    serial: SERIAL_COUNTER.next_serial(),
                    time: 0,
                },
            );
        });
        self.clear_events();
    }

    fn recreate_panel(&mut self, mapped: bool, output: Option<&WlOutput>, target: &Output) {
        // One dispatch contains the null attach, role destruction, successor
        // creation and its initial commit. The root stays alive throughout.
        // `mapped` destroys the role while the panel still shows its buffer.
        if mapped {
            self.h.client.destroy_layer(&self.layer);
            self.h.client.attach_null(&self.panel);
        } else {
            self.h.client.attach_null(&self.panel);
            self.h.client.destroy_layer(&self.layer);
        }
        self.layer = self
            .h
            .client
            .layer_on_output(&self.panel, "successor", output);
        self.commit_panel_config();
        self.reconcile();
        self.assert_one_live_panel(target);
        assert!(
            self.h
                .client
                .state
                .pointer_enters
                .iter()
                .all(|(id, ..)| *id != protocol_id(&self.panel))
        );

        self.clear_events();
        self.h.client.attach(&self.panel, 100, 30);
        assert!(self.reconcile());
        assert_eq!(
            self.h.client.state.pointer_enters,
            [(protocol_id(&self.panel), 26.0, 11.0)]
        );
        assert_eq!(self.h.client.state.pointer_motions, 0);
        self.assert_one_live_panel(target);
        self.clear_events();
    }

    fn assert_one_live_panel(&self, target: &Output) {
        for output in self.lp.inner.host_space().state.outputs() {
            let map = layer_map_for_output(output);
            if output == target {
                assert_eq!(map.len(), 1, "exactly one layer on the target output");
                let layer = map.layers().next().unwrap();
                assert_eq!(layer.namespace(), "successor");
                assert!(layer.layer_surface().alive());
            } else {
                assert_eq!(map.len(), 0, "no layer left on the other output");
            }
        }
    }
}

#[test]
fn a_panel_hidden_and_shown_under_a_still_pointer_crosses_to_the_window_and_back() {
    let mut desk = PanelDesk::new();
    desk.h.client.attach_null(&desk.panel);
    assert!(
        desk.reconcile(),
        "unmapping the panel must request a retarget"
    );
    desk.assert_crossing(&desk.panel, &desk.window, 46.0, 51.0);
    desk.clear_events();

    desk.configure_panel();
    desk.h.client.attach(&desk.panel, 100, 30);
    assert!(
        desk.reconcile(),
        "mapping the panel must request a retarget"
    );
    desk.assert_crossing(&desk.window, &desk.panel, 26.0, 11.0);

    let before = desk.h.client.state.buttons.len();
    desk.button(ButtonState::Pressed);
    assert_eq!(desk.h.client.state.buttons.len(), before + 1);
    assert_eq!(
        desk.h
            .wire
            .state
            .seat
            .seat
            .get_pointer()
            .unwrap()
            .current_focus()
            .as_ref()
            .map(SurfaceHandle::wl),
        Some(desk.h.handle_of(&desk.panel))
    );
    desk.button(ButtonState::Released);
}

#[test]
fn destroying_the_layer_role_leaves_the_panel_and_enters_the_window() {
    let mut desk = PanelDesk::new();
    desk.layer.destroy();
    assert!(desk.reconcile());
    desk.assert_crossing(&desk.panel, &desk.window, 46.0, 51.0);
}

#[test]
fn destroying_the_panel_surface_enters_the_window() {
    let mut desk = PanelDesk::new();
    desk.panel.destroy();
    assert!(desk.reconcile());
    let state = &desk.h.client.state;
    assert_eq!(
        state.pointer_enters,
        [(protocol_id(&desk.window), 46.0, 51.0)]
    );
    assert!(state.pointer_leaves.is_empty());
    assert_eq!(state.pointer_motions, 0);
}

#[test]
fn resizing_the_panel_retargets_a_still_pointer() {
    let mut desk = PanelDesk::new();
    desk.layer.set_size(100, 10);
    desk.h.client.attach(&desk.panel, 100, 10);
    assert!(desk.reconcile());
    desk.assert_crossing(&desk.panel, &desk.window, 46.0, 51.0);
    desk.clear_events();

    desk.layer.set_size(100, 30);
    desk.h.client.attach(&desk.panel, 100, 30);
    assert!(desk.reconcile());
    desk.assert_crossing(&desk.window, &desk.panel, 26.0, 11.0);
}

#[test]
fn moving_the_panel_retargets_a_still_pointer() {
    let mut desk = PanelDesk::new();
    desk.layer.set_margin(100, 0, 0, 20);
    desk.panel.commit();
    assert!(desk.reconcile());
    desk.assert_crossing(&desk.panel, &desk.window, 46.0, 51.0);
    desk.clear_events();

    desk.layer.set_margin(45, 0, 0, 30);
    desk.panel.commit();
    assert!(desk.reconcile());
    desk.assert_crossing(&desk.window, &desk.panel, 16.0, 6.0);
}

#[test]
fn changing_the_panel_input_region_retargets_a_still_pointer() {
    let mut desk = PanelDesk::new();
    desk.h.client.set_empty_input_region(&desk.panel, true);
    desk.panel.commit();
    assert!(desk.reconcile());
    desk.assert_crossing(&desk.panel, &desk.window, 46.0, 51.0);
    desk.clear_events();

    desk.h.client.set_empty_input_region(&desk.panel, false);
    desk.panel.commit();
    assert!(desk.reconcile());
    desk.assert_crossing(&desk.window, &desk.panel, 26.0, 11.0);
}

#[test]
fn a_hundred_repaints_with_the_same_input_geometry_are_quiet() {
    let mut desk = PanelDesk::new();
    for frame in 0..100 {
        desk.h.client.attach(&desk.panel, 100, 30);
        assert!(!desk.reconcile(), "repaint {frame} requested a retarget");
    }
    let state = &desk.h.client.state;
    assert!(state.pointer_enters.is_empty());
    assert!(state.pointer_leaves.is_empty());
    assert_eq!(state.pointer_motions, 0);
}

#[test]
fn a_grab_keeps_focus_through_panel_visibility_changes_until_release() {
    let mut desk = PanelDesk::new();
    desk.h.client.attach_null(&desk.panel);
    desk.h.dispatch_before_drain();
    desk.on_loop(|lp| {
        lp.drain_protocol();
        assert!(try_retarget_pointer(lp));
        lp.inner.comp.clear_input_geometry_dirty();
    });
    desk.clear_events();
    desk.button(ButtonState::Pressed);
    let pointer = desk.h.wire.state.seat.seat.get_pointer().unwrap();
    assert!(pointer.is_grabbed());

    for _ in 0..2 {
        desk.configure_panel();
        desk.h.client.attach(&desk.panel, 100, 30);
        assert!(!desk.reconcile());
        assert!(pointer.is_grabbed());
        assert_eq!(
            pointer.current_focus().as_ref().map(SurfaceHandle::wl),
            Some(desk.h.handle_of(&desk.window))
        );
        assert!(desk.h.client.state.pointer_enters.is_empty());
        assert!(desk.h.client.state.pointer_leaves.is_empty());
        desk.h.client.attach_null(&desk.panel);
        assert!(!desk.reconcile());
        assert!(pointer.is_grabbed());
    }
    desk.configure_panel();
    desk.h.client.attach(&desk.panel, 100, 30);
    assert!(!desk.reconcile());
    desk.button(ButtonState::Released);
    assert!(!pointer.is_grabbed());
    desk.clear_events();
    assert!(
        desk.reconcile(),
        "the change must stay pending until the grab ends"
    );
    desk.assert_crossing(&desk.window, &desk.panel, 26.0, 11.0);
}

#[test]
fn recreating_a_panel_on_the_same_surface_twenty_times_keeps_one_layer() {
    let mut desk = PanelDesk::new();
    let output = desk.h.wire.inner.output.clone();
    for round in 0..20 {
        desk.recreate_panel(round % 2 == 1, None, &output);
    }
}

#[test]
fn recreating_a_panel_on_another_output_retires_the_old_layer() {
    let mut desk = PanelDesk::with_harness(Harness::two_outputs());
    let first = desk.h.wire.inner.output.clone();
    let second = desk
        .h
        .wire
        .inner
        .space
        .state
        .outputs()
        .find(|output| **output != first)
        .unwrap()
        .clone();
    let [on_first, on_second] = [0, 1].map(|index| desk.h.client.bind_output(index));
    // Both ways: the search for the old layer visits the outputs in order.
    for (mapped, client_output, output) in [
        (false, &on_second, &second),
        (false, &on_first, &first),
        (true, &on_second, &second),
        (true, &on_first, &first),
    ] {
        desk.use_output(output);
        desk.recreate_panel(mapped, Some(client_output), output);
    }
}

#[test]
fn panel_visibility_changes_keep_the_still_pointer_on_the_session_lock() {
    use dispatcher::wayland::sessionlock::Phase;
    use world::comp::session_lock;

    let mut desk = PanelDesk::new();
    let locker = desk.h.add_client();
    let client = &mut desk.h.extra_clients[locker];
    let lock = client.lock_session();
    let surface = client.create_surface();
    let _lock_surface = client.lock_surface(&lock, &surface);
    desk.h.roundtrip_client(locker);
    let client = &mut desk.h.extra_clients[locker];
    let (width, height) = client.state.lock_configure_sizes[0];
    client.attach(&surface, width as i32, height as i32);
    desk.h.roundtrip_client(locker);
    let output = desk.h.wire.inner.output.name();
    desk.on_loop(|lp| {
        lp.state.session_lock.mark_built(&output);
        lp.state.session_lock.mark_presented(&output);
        policy_host::input::release_keys_for_lock(lp);
        session_lock::service(lp);
        assert_eq!(session_lock::phase(lp), Phase::Locked);
        let pointer = lp.state.seat.seat.get_pointer().unwrap();
        let position = pointer.current_location();
        seat::pointer::input::native_motion::dispatch::dispatch(
            lp, 0, None, pointer, position, None, false,
        );
    });
    let pointer = desk.h.wire.state.seat.seat.get_pointer().unwrap();
    let focus = desk.h.handle_of_client(locker, &surface);
    assert_eq!(
        pointer.current_focus().as_ref().map(SurfaceHandle::wl),
        Some(focus.clone())
    );
    assert_eq!(
        desk.h.extra_clients[locker].state.pointer_enters,
        [(protocol_id(&surface), 46.0, 51.0)]
    );
    desk.clear_events();

    let assert_locked = |desk: &mut PanelDesk, change| {
        assert!(!desk.reconcile(), "retarget ran while locked on {change}");
        assert!(
            desk.h.comp().input_geometry_dirty(),
            "{change} must stay pending"
        );
        assert_eq!(
            pointer.current_focus().as_ref().map(SurfaceHandle::wl),
            Some(focus.clone())
        );
        assert!(desk.h.client.state.pointer_enters.is_empty());
        let lock_state = &desk.h.extra_clients[locker].state;
        assert_eq!(lock_state.pointer_enters.len(), 1);
        assert!(lock_state.pointer_leaves.is_empty());
        assert_eq!(lock_state.pointer_motions, 0);
    };
    desk.h.client.attach_null(&desk.panel);
    assert_locked(&mut desk, "unmap");
    desk.configure_panel();
    desk.h.client.attach(&desk.panel, 100, 30);
    assert_locked(&mut desk, "map");
    desk.panel.destroy();
    assert_locked(&mut desk, "destroy");

    lock.unlock_and_destroy();
    desk.h.dispatch_before_drain();
    desk.on_loop(|lp| {
        lp.drain_protocol();
        session_lock::service(lp);
        assert!(!session_lock::active(lp));
    });
    assert!(desk.reconcile());
    assert_eq!(
        desk.h.client.state.pointer_enters,
        [(protocol_id(&desk.window), 46.0, 51.0)]
    );
    assert_eq!(
        pointer.current_focus().as_ref().map(SurfaceHandle::wl),
        Some(desk.h.handle_of(&desk.window))
    );
}

#[test]
fn a_mode_change_can_move_a_panel_under_a_still_pointer() {
    let mut desk = PanelDesk::new();
    let output = desk.h.wire.inner.output.clone();
    let mut wider = output.current_mode().unwrap();
    wider.size.w += 100;
    desk.on_loop(|lp| lp.inner.change_output_mode(&output, wider));
    assert!(
        !desk.h.comp().input_geometry_dirty(),
        "a mode change that moves no panel must cost no retarget"
    );

    desk.layer.set_anchor(Anchor::Top);
    desk.layer.set_margin(40, 0, 0, 0);
    desk.panel.commit();
    assert!(desk.reconcile());
    desk.on_loop(|lp| {
        let pointer = lp.state.seat.seat.get_pointer().unwrap();
        let focus = pointer.current_focus().unwrap();
        pointer.motion(
            &mut lp.state,
            Some((focus, (0.0, 0.0).into())),
            &MotionEvent {
                location: (300.0, 51.0).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
            },
        );
    });
    desk.clear_events();

    let mut mode = output.current_mode().unwrap();
    mode.size.w = 640;
    desk.on_loop(|lp| {
        lp.inner.change_output_mode(&output, mode);
        world::camera::pin::pin(&mut lp.inner);
    });
    assert!(
        desk.reconcile(),
        "moving the panel during a mode change must request a retarget"
    );
    desk.assert_crossing(&desk.window, &desk.panel, 30.0, 11.0);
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

// A chord viud takes while Alt is down: the client that saw Alt go down gets a
// leave and an enter, so it does not take the release for a bare tap of Alt.

const EV_ALT: u32 = 56;
const EV_TAB: u32 = 15;
const EV_PRINT: u32 = 99;
const EV_SUPER: u32 = 125;
const EV_A: u32 = 30;
const MOD_ALT: u32 = 8;

/// A mapped window under the pointer with the human keyboard, viud's own
/// bindings, and an empty keyboard log.
fn chord_desk() -> (Harness, WlSurface) {
    let mut h = Harness::new();
    h.wire.inner.comp.bindings.ensure("headless");
    h.client.bind_keyboards();
    h.roundtrip();
    let (surface, _, _) = h.mapped_toplevel(320, 240);
    h.focus_keyboard(&surface);
    over_window(&mut h, Human, |_| {});
    h.client.state.keyboard_log.clear();
    h.client.state.buttons.clear();
    (h, surface)
}

/// Run `input` on viud's seat paths. The focus must not move, and no focus
/// event may be left for the policy (and so for the Bus).
fn chord_input(h: &mut Harness, input: impl FnOnce(&mut Loop)) {
    use dispatcher::wire::trait_::surface_event::SurfaceEvent;
    route(h, |lp| {
        let keyboard = lp.state.seat.seat.get_keyboard().unwrap();
        let focus = keyboard.current_focus();
        assert!(focus.is_some());
        lp.flush_surface_events();
        let focused = lp.inner.comp.focused();
        input(lp);
        assert_eq!(keyboard.current_focus(), focus);
        assert!(
            !lp.state.surface_events.iter().any(|event| matches!(
                event,
                SurfaceEvent::Focus(_) | SurfaceEvent::GuardedFocus(_)
            )),
            "a taken chord is no focus change"
        );
        assert_eq!(lp.inner.comp.focused(), focused);
    });
}

fn chord_key(h: &mut Harness, code: u32, pressed: bool) {
    chord_input(h, |lp| {
        seat::inject::key(lp, (code + 8).into(), pressed, 0);
    });
}

/// What the client hears of a hold of Alt in which viud took a chord.
fn told_once() -> Vec<testkit::client::KeyboardEvent> {
    use testkit::client::KeyboardEvent::{Enter, Key, Leave, Modifiers};
    vec![
        Modifiers(MOD_ALT),
        Key(EV_ALT, true),
        Leave,
        Enter(vec![EV_ALT]),
        Modifiers(MOD_ALT),
        Modifiers(0),
        Key(EV_ALT, false),
    ]
}

#[test]
fn alt_chord_key_sends_the_client_one_leave_and_enter() {
    let (mut h, _surface) = chord_desk();
    // Each hold of Alt is told once, however many chords it has.
    for keys in [&[EV_PRINT][..], &[EV_TAB, EV_TAB]] {
        chord_key(&mut h, EV_ALT, true);
        for &key in keys {
            chord_key(&mut h, key, true);
            chord_key(&mut h, key, false);
        }
        chord_key(&mut h, EV_ALT, false);
        assert_eq!(
            std::mem::take(&mut h.client.state.keyboard_log),
            told_once()
        );
    }
}

#[test]
fn alt_chord_button_sends_the_client_one_leave_and_enter() {
    let (mut h, _surface) = chord_desk();
    chord_key(&mut h, EV_ALT, true);
    chord_input(&mut h, |lp| button(lp, BTN_RIGHT, true, 1));
    chord_input(&mut h, |lp| button(lp, BTN_RIGHT, false, 2));
    chord_key(&mut h, EV_ALT, false);
    assert_eq!(h.client.state.keyboard_log, told_once());
    assert_eq!(h.client.state.buttons, [], "viud took the button");
}

/// The leave ends the client's selection offers; new ones come right before
/// the enter, as the protocol has it, so a paste after the chord still works.
#[test]
fn alt_chord_offers_the_selections_again() {
    use testkit::client::KeyboardEvent::{Clipboard, Enter, Key, Leave, Modifiers, Primary};
    let (mut h, _surface) = chord_desk();
    h.client.bind_data_devices();
    h.client.bind_primary_devices();
    let _source = h.client.set_selection(0, &["text/plain"], b"kept");
    let _primary = h.client.set_primary_selection(0, b"kept");
    h.roundtrip();
    let offer = h.client.state.clipboard.selections[&0].clone();
    assert!(offer.is_some());
    h.client.state.keyboard_log.clear();
    chord_key(&mut h, EV_ALT, true);
    chord_key(&mut h, EV_PRINT, true);
    assert_eq!(
        h.client.state.keyboard_log,
        [
            Modifiers(MOD_ALT),
            Key(EV_ALT, true),
            Leave,
            Clipboard(true),
            Primary(true),
            Enter(vec![EV_ALT]),
            Modifiers(MOD_ALT),
        ]
    );
    assert_ne!(h.client.state.clipboard.selections[&0], offer);
    let mimes = h.client.selection_mimes(0);
    assert_eq!(mimes, Some(vec!["text/plain".to_owned()]));
}

/// A real focus move in the middle of a hold: the new window's own enter says
/// that Alt is held, and its first chord is told again.
#[test]
fn alt_chord_leave_follows_a_real_focus_move() {
    use smithay::reexports::wayland_server::Resource as _;
    use testkit::client::KeyboardEvent::{Enter, Leave, Modifiers};
    let pair = [Leave, Enter(vec![EV_ALT]), Modifiers(MOD_ALT)];
    let (mut h, first) = chord_desk();
    let (second, _, _) = h.mapped_toplevel(320, 240);
    let space = &mut h.wire.inner.space.state;
    let window = space
        .elements()
        .find(|window| {
            window
                .toplevel()
                .is_some_and(|top| top.wl_surface().id().protocol_id() == protocol_id(&second))
        })
        .unwrap()
        .clone();
    space.relocate_element(&window, (900, 500));

    h.focus_keyboard(&first);
    chord_key(&mut h, EV_ALT, true);
    chord_key(&mut h, EV_PRINT, true);
    chord_key(&mut h, EV_PRINT, false);
    h.focus_keyboard(&second);
    h.client.state.keyboard_log.clear();
    chord_key(&mut h, EV_PRINT, true);
    chord_key(&mut h, EV_PRINT, false);
    assert_eq!(h.client.state.keyboard_log, pair, "a chord on the second");

    // The press itself moves the focus, back to the window under the pointer.
    h.client.state.keyboard_log.clear();
    route(&mut h, |lp| button(lp, BTN_RIGHT, true, 1));
    let keyboard = h.wire.state.seat.seat.get_keyboard().unwrap();
    let focus = keyboard.current_focus().unwrap();
    assert_eq!(focus.id().protocol_id(), protocol_id(&first));
    assert_eq!(h.client.state.keyboard_log, pair, "only the real move");
    route(&mut h, |lp| button(lp, BTN_RIGHT, false, 2));
}

/// A chord without Alt, a key the client gets, and an Alt the client never
/// saw go down send no leave.
#[test]
fn alt_chord_leave_needs_alt_and_a_taken_press() {
    use testkit::client::KeyboardEvent::Leave;
    let (mut h, _surface) = chord_desk();
    chord_key(&mut h, EV_SUPER, true);
    chord_input(&mut h, |lp| button(lp, BTN_LEFT, true, 1));
    chord_input(&mut h, |lp| button(lp, BTN_LEFT, false, 2));
    assert_eq!(h.client.state.buttons, [], "viud took the button");
    chord_key(&mut h, EV_SUPER, false);

    chord_key(&mut h, EV_ALT, true);
    chord_key(&mut h, EV_A, true);
    chord_key(&mut h, EV_A, false);
    chord_key(&mut h, EV_ALT, false);
    assert!(h.client.state.keys.contains(&(EV_A, true)));

    // Alt goes down where no client sees it, as under a scene dialog.
    let dispatch = &mut h.wire.state;
    let keyboard = dispatch.seat.seat.get_keyboard().unwrap();
    keyboard.input_intercept(
        dispatch,
        (EV_ALT + 8).into(),
        smithay::backend::input::KeyState::Pressed,
        |_, _, _| (),
    );
    chord_key(&mut h, EV_PRINT, true);
    chord_key(&mut h, EV_PRINT, false);
    assert!(!h.client.state.keyboard_log.contains(&Leave));
}
