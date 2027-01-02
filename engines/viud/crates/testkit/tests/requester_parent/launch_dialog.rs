// SPDX-License-Identifier: MIT OR Apache-2.0
//! Real layer, xdg activation and toplevel requests through the production map path.
use super::*;
use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use frames::hook::window::interface::{drain_lifecycle, retry_launch_maps};
use smithay::input::keyboard::Keycode;
use smithay::reexports::wayland_server::Resource;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;

struct Desk {
    h: Harness,
    lp: Loop,
}

impl Desk {
    fn new() -> Self {
        let mut h = Harness::new();
        h.client.bind_keyboards();
        h.roundtrip();
        let lp = h.policy_loop();
        Self { h, lp }
    }

    // Keep the real seat (including press history), clock and lifecycle queue
    // across individual client round trips and production policy passes.
    fn service(&mut self, f: impl FnOnce(&mut Loop)) {
        let host = &mut self.h.wire.inner;
        let lp = &mut self.lp;
        let space = &mut lp.inner.host_space_mut().state;
        for w in host.space.state.elements() {
            if space.element_location(w).is_none() {
                space.map_element(
                    w.clone(),
                    host.space.state.element_location(w).unwrap(),
                    false,
                );
            }
        }
        space.refresh();
        lp.inner
            .window_lifecycle_mut()
            .incoming
            .append(&mut host.lifecycle[host.active_world]);
        std::mem::swap(&mut lp.state, &mut self.h.wire.state);
        std::mem::swap(&mut lp.inner.comp, &mut host.comp);
        lp.state.seat.human_input_dispatch = true;
        f(lp);
        lp.state.seat.human_input_dispatch = false;
        std::mem::swap(&mut lp.inner.comp, &mut host.comp);
        std::mem::swap(&mut lp.state, &mut self.h.wire.state);
        self.h.roundtrip();
    }

    fn key(&mut self, evdev: u32) {
        self.service(|lp| {
            for down in [true, false] {
                seat::inject::key_on(
                    lp,
                    surfaces::SeatKind::Human,
                    Keycode::new(evdev + 8),
                    down,
                    0,
                );
            }
        });
    }

    fn focus(&self) -> SurfaceHandle {
        let k = self.h.wire.state.seat.seat.get_keyboard().unwrap();
        SurfaceHandle::wl(&k.current_focus().expect("keyboard focus"))
    }

    fn map(
        &mut self,
        parent: Option<&XdgToplevel>,
        token: Option<String>,
    ) -> (WlSurface, XdgToplevel) {
        let h = &mut self.h;
        let surface = h.client.create_surface();
        let (_xdg, top) = h.client.toplevel(&surface);
        top.set_parent(parent);
        h.client.commit(&surface);
        h.roundtrip();
        if let Some(token) = token {
            h.client.activation().activate(token, &surface);
        }
        h.client.attach(&surface, 128, 96);
        h.roundtrip();
        self.service(drain_lifecycle);
        assert!(self.h.record(&self.h.handle_of(&surface)).unwrap().mapped());
        (surface, top)
    }

    fn launch(&mut self, deferred: bool) -> (WlSurface, XdgToplevel) {
        let h = &mut self.h;
        let shell = h.add_client();
        let client = &mut h.extra_clients[shell];
        client.bind_keyboards();
        let page = client.create_surface();
        let layer = client.layer(&page, "launch-page");
        layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        client.commit(&page);
        h.roundtrip_client(shell);
        h.extra_clients[shell].attach(&page, 100, 30);
        h.roundtrip_client(shell);
        h.focus_keyboard_client(shell, &page);
        self.key(28); // Enter launches the app.
        let state = &mut self.h.wire.state;
        let focus = state
            .seat
            .seat
            .get_keyboard()
            .unwrap()
            .current_focus()
            .unwrap();
        let token = state
            .mint_launch_token(focus.client().unwrap().id())
            .unwrap();

        let (previous, _, _) = self.h.mapped_toplevel(80, 60);
        let app = if deferred {
            let (root, top) = self.map(None, Some(token.clone()));
            let (_, middle) = self.map(Some(&top), None);
            let (leaf, _) = self.map(Some(&middle), None);
            // All three are above the leaf but none may receive the grant.
            let (hidden, _) = self.map(Some(&top), None);
            let (away, _) = self.map(Some(&top), None);
            let (gone, _) = self.map(Some(&top), None);
            let hidden = window(&self.h, &hidden).0;
            let away = window(&self.h, &away).0;
            let gone = window(&self.h, &gone).0;
            let registry = &mut self.h.wire.inner.comp.registry;
            registry.set_minimized(hidden, true).unwrap();
            registry.set_workspace(away, 2).unwrap();
            registry.set_mapped(gone, false).unwrap();
            assert_eq!(self.focus(), self.h.handle_of_client(shell, &page));
            self.key(1); // Escape closes the still-focused page.
            self.h.roundtrip_client(shell);
            assert!(self.h.extra_clients[shell].state.keys.contains(&(1, true)));
            Some((root, top, leaf))
        } else {
            None
        };
        self.h.extra_clients[shell].destroy_layer(&layer);
        page.destroy();
        self.h.roundtrip_client(shell);
        self.h.focus_keyboard(&previous);
        if let Some((root, top, leaf)) = app {
            self.service(retry_launch_maps);
            assert_eq!(self.focus(), self.h.handle_of(&leaf), "topmost dialog");
            (root, top)
        } else {
            let (root, top) = self.map(None, Some(token));
            assert_eq!(self.focus(), self.h.handle_of(&root), "launch grant");
            (root, top)
        }
    }
}

#[test]
fn page_closed_by_escape_grants_to_the_topmost_nested_dialog() {
    Desk::new().launch(true);
}

#[test]
fn ordinary_launch_passes_focus_once_to_a_later_dialog() {
    let mut d = Desk::new();
    let (_, top) = d.launch(false);
    let (first, dialog) = d.map(Some(&top), None);
    assert_eq!(d.focus(), d.h.handle_of(&first), "first dialog");
    d.map(Some(&dialog), None);
    assert_eq!(d.focus(), d.h.handle_of(&first), "no second handoff");
}

#[test]
fn first_map_passes_focus_to_a_later_dialog_without_a_press() {
    let mut d = Desk::new();
    let (root, top) = d.map(None, None);
    assert_eq!(d.focus(), d.h.handle_of(&root));
    let (dialog, _) = d.map(Some(&top), None);
    assert_eq!(d.focus(), d.h.handle_of(&dialog));
}

#[test]
fn handoff_expires_at_thirty_seconds() {
    for seconds in [30, 29] {
        let mut d = Desk::new();
        let (root, top) = d.launch(false);
        d.h.clock.advance(Duration::from_secs(seconds));
        let (child, _) = d.map(Some(&top), None);
        let wanted = if seconds == 30 { root } else { child };
        assert_eq!(d.focus(), d.h.handle_of(&wanted), "at {seconds}s");
    }
}

#[test]
fn another_clients_press_cancels_the_handoff() {
    use smithay::backend::input::ButtonState;
    use smithay::input::pointer::{ButtonEvent, MotionEvent};
    use smithay::utils::SERIAL_COUNTER;

    for pressed in [true, false] {
        let mut d = Desk::new();
        let (root, top) = d.launch(false);
        let h = &mut d.h;
        let other = h.add_client();
        let peer = h.extra_clients[other].create_surface();
        let (_xdg, _top) = h.extra_clients[other].toplevel(&peer);
        h.extra_clients[other].commit(&peer);
        h.roundtrip_client(other);
        h.extra_clients[other].attach(&peer, 64, 48);
        h.roundtrip_client(other);
        d.service(drain_lifecycle);
        let handle = d.h.handle_of_client(other, &peer);
        d.service(|lp| {
            let target = lp
                .inner
                .host_space()
                .state
                .elements()
                .find_map(|w| {
                    let s = protocols::window::ident::surface(w)?;
                    (SurfaceHandle::wl(&s) == handle).then_some(s)
                })
                .unwrap();
            let pointer = lp.state.seat.seat.get_pointer().unwrap();
            pointer.motion(
                &mut lp.state,
                Some((target, (0., 0.).into())),
                &MotionEvent {
                    location: (5., 5.).into(),
                    serial: SERIAL_COUNTER.next_serial(),
                    time: 0,
                },
            );
            if pressed {
                for state in [ButtonState::Pressed, ButtonState::Released] {
                    let serial = SERIAL_COUNTER.next_serial();
                    lp.state.hover.forwarding =
                        Some(dispatcher::hover::Forwarding::Button(state, serial));
                    pointer.button(
                        &mut lp.state,
                        &ButtonEvent {
                            serial,
                            time: 0,
                            button: 272,
                            state,
                        },
                    );
                    lp.state.hover.forwarding = None;
                }
            }
            pointer.frame(&mut lp.state);
        });
        d.h.roundtrip_client(other);
        assert_eq!(!d.h.extra_clients[other].state.buttons.is_empty(), pressed);
        assert_eq!(d.focus(), d.h.handle_of(&root));
        let (child, _) = d.map(Some(&top), None);
        let wanted = if pressed { root } else { child };
        assert_eq!(d.focus(), d.h.handle_of(&wanted), "pressed={pressed}");
    }
}

#[test]
fn foreign_parent_link_alone_conveys_no_keyboard_authority() {
    foreign_dialog(false);
}

/// The file requester: another client, which names the app's window as its
/// parent. The press that asked for it lets it take the keyboard.
#[test]
fn a_press_on_the_parent_gives_a_foreign_requester_the_keyboard() {
    foreign_dialog(true);
}

fn foreign_dialog(pressed: bool) {
    let mut d = Desk::new();
    let (root, top) = d.map(None, None);
    if pressed {
        d.key(24);
    }
    let h = &mut d.h;
    let native = Arc::new(Native {
        conn: h.client.connection(),
        surface: root.clone(),
    });
    let export = while_pumping(h, move || toolkit::window_parent::Export::new(native)).unwrap();
    let other = h.add_client();
    let child = h.extra_clients[other].create_surface();
    let (_xdg, _top) = h.extra_clients[other].toplevel(&child);
    let (ctx, native) = requester(h, other, &child);
    let _import = bind(&ctx, &native, export.handle());
    h.extra_clients[other].commit(&child);
    h.roundtrip_client(other);
    h.extra_clients[other].attach(&child, 64, 48);
    h.roundtrip_client(other);
    d.service(drain_lifecycle);
    let foreign = d.h.handle_of_client(other, &child);
    assert_eq!(
        d.h.record(&foreign).unwrap().transient_for(),
        Some(&d.h.handle_of(&root))
    );
    if pressed {
        assert_eq!(d.focus(), foreign, "the requester the press asked for");
        return;
    }
    assert_eq!(d.focus(), d.h.handle_of(&root));
    let (own, _) = d.map(Some(&top), None);
    assert_eq!(d.focus(), d.h.handle_of(&own), "own dialog still eligible");
}
