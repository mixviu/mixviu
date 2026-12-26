// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The harness drives a pointer button through the server's primary seat and
//! the client receives it with a serial it can hand to `xdg_toplevel.move` /
//! `.resize` (the harness half; the real-grab tests build on this).

use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use policy_host::input::try_retarget_pointer;
use smithay::backend::input::ButtonState;
use smithay::input::pointer::{ButtonEvent, MotionEvent};
use smithay::utils::SERIAL_COUNTER;
use testkit::{Harness, client::protocol_id};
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
        let mut h = Harness::new();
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

    fn configure_panel(&mut self) {
        // Null-buffer unmap resets the layer-shell role state.
        self.layer.set_layer(Layer::Top);
        self.layer.set_anchor(Anchor::Top | Anchor::Left);
        self.layer.set_margin(40, 0, 0, 20);
        self.layer.set_size(100, 30);
        self.panel.commit();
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
