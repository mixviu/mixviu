// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The harness drives a pointer button through the server's primary seat and
//! the client receives it with a serial it can hand to `xdg_toplevel.move` /
//! `.resize` (the harness half; the real-grab tests build on this).

use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use policy_host::input::try_retarget_pointer;
use smithay::backend::input::ButtonState;
use smithay::desktop::layer_map_for_output;
use smithay::input::pointer::{ButtonEvent, MotionEvent};
use smithay::output::Output;
use smithay::utils::SERIAL_COUNTER;
use testkit::{Harness, client::protocol_id};
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, ZwlrLayerSurfaceV1,
};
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
