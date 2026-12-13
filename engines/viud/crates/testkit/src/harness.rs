// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! [`Harness`]: one viud engine and its clients, pumped in one thread.

use std::os::unix::net::UnixStream;
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use dispatcher::state::Dispatch;
use dispatcher::wire::Wire;
use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use protocols::wayland::connection::record::WaylandClientSession;
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerSurface;
use smithay::reexports::wayland_server::{Client, Display};
use smithay::wayland::compositor::CompositorClientState;
use surfaces::SurfaceRecord;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::{xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel};
use world::comp::CompState;

use crate::client::{TestClient, protocol_id};
use crate::host::TestHost;

/// Scheduling margin for protocol dispatch and asynchronous workers under load.
const WAIT_BOUND: Duration = Duration::from_secs(10);

pub struct Harness {
    pub clock: world::comp::clock::ManualClock,
    event_loop: EventLoop<'static, Wire<TestHost>>,
    display: Display<Dispatch>,
    /// viud's engine: the real `Dispatch` in `wire.state`, the test host in
    /// `wire.inner`.
    pub wire: Wire<TestHost>,
    /// The client as the server sees it.
    server_client: Client,
    pub client: TestClient,
    pub extra_clients: Vec<TestClient>,
    extra_server_clients: Vec<Client>,
}

impl Harness {
    /// A fresh engine with one connected client whose globals are bound.
    pub fn new() -> Self {
        isolate_config();
        let event_loop: EventLoop<'static, Wire<TestHost>> =
            EventLoop::try_new().expect("calloop event loop");
        let display: Display<Dispatch> = Display::new().expect("wayland display");
        let mut display_handle = display.handle();
        let mut host = TestHost::new(display_handle.clone());
        let clock = world::comp::clock::ManualClock::default();
        host.comp.clock = world::comp::clock::Clock::Manual(clock.clone());
        // The fake output as a `wl_output` clients can name (screencopy captures
        // one), and wlr-screencopy itself — advertised here as a backend would.
        host.output.create_global::<Dispatch>(&display_handle);
        screencopy::create_global(&display_handle);
        let wire = Wire::new(host, &display_handle, None, event_loop.handle());
        let (server_end, client_end) = UnixStream::pair().expect("socketpair");
        let server_client = display_handle
            .insert_client(
                server_end,
                Arc::new(WaylandClientSession {
                    compositor_state: CompositorClientState::default(),
                    proprietary: false,
                    agent_clients: Default::default(),
                }),
            )
            .expect("insert the test client");
        let client = TestClient::new(client_end);
        let mut harness = Self {
            clock,
            event_loop,
            display,
            wire,
            server_client,
            client,
            extra_clients: Vec::new(),
            extra_server_clients: Vec::new(),
        };
        harness.roundtrip();
        harness.client.bind_globals();
        harness.roundtrip();
        harness
    }

    /// Two adjacent logical outputs, also mapped into the dormant world.
    pub fn two_outputs() -> Self {
        use smithay::output::{Output, PhysicalProperties, Subpixel};
        let mut h = Self::new();
        let output = Output::new(
            "testkit-1".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "testkit".into(),
                model: "headless".into(),
                serial_number: "testkit-1".into(),
            },
        );
        output.change_current_state(
            h.wire.inner.output.current_mode(),
            None,
            None,
            Some((1920, 0).into()),
        );
        output.create_global::<Dispatch>(&h.display.handle());
        h.wire.inner.space.state.map_output(&output, (1920, 0));
        h.wire
            .inner
            .other_space
            .state
            .map_output(&output, (1920, 0));
        h.roundtrip();
        h
    }

    /// Advance policy time without sleeping, input, frames or a renderer.
    /// Returns whether the production drag state requests a preview repaint.
    pub fn advance_time(&mut self, duration: Duration) -> bool {
        self.clock.advance(duration);
        let now = self.clock.now();
        self.wire
            .inner
            .comp
            .drag
            .as_mut()
            .is_some_and(|drag| drag.tick(now))
    }

    pub fn loop_handle(&self) -> smithay::reexports::calloop::LoopHandle<'static, Wire<TestHost>> {
        self.event_loop.handle()
    }

    /// One loop iteration as viud's `main` runs it: client writes land, the
    /// display dispatches them, the protocol outboxes drain, replies go out,
    /// the client reads them.
    pub fn pump(&mut self) {
        self.client.flush();
        for client in &mut self.extra_clients {
            client.flush();
        }
        self.event_loop
            .dispatch(Some(Duration::ZERO), &mut self.wire)
            .expect("calloop dispatch");
        self.display
            .dispatch_clients(&mut self.wire.state)
            .expect("dispatch the test client");
        self.wire.drain_protocol();
        self.display
            .flush_clients()
            .expect("flush to the test client");
        self.client.read();
        for client in &mut self.extra_clients {
            client.read();
        }
    }

    /// Attach an external process to the same renderer-free engine. Its socket
    /// must have been connected by that process so SO_PEERCRED names it.
    pub fn attach_external(&mut self, stream: UnixStream) {
        let client = self
            .display
            .handle()
            .insert_client(
                stream,
                Arc::new(WaylandClientSession {
                    compositor_state: CompositorClientState::default(),
                    proprietary: false,
                    agent_clients: Default::default(),
                }),
            )
            .expect("insert external client");
        self.extra_server_clients.push(client);
    }

    /// Connect another independent Wayland client and bind its globals.
    pub fn add_client(&mut self) -> usize {
        let (server_end, client_end) = UnixStream::pair().expect("socketpair");
        let server = self
            .display
            .handle()
            .insert_client(
                server_end,
                Arc::new(WaylandClientSession {
                    compositor_state: CompositorClientState::default(),
                    proprietary: false,
                    agent_clients: Default::default(),
                }),
            )
            .expect("insert another test client");
        let index = self.extra_clients.len();
        self.extra_clients.push(TestClient::new(client_end));
        self.extra_server_clients.push(server);
        self.roundtrip_client(index);
        self.extra_clients[index].bind_globals();
        self.roundtrip_client(index);
        index
    }

    /// Stand in for the XWayland bridge's client identity in selection tests.
    /// Run in a separate test binary: the production visibility filter is global.
    pub fn mark_client_xwayland(&self, index: usize) {
        protocols::xwm::base::set_filter_client(self.extra_server_clients[index].id());
    }

    /// Pump until the observed state holds, or the wall-clock deadline expires.
    /// Returns false on timeout so callers can report the state they expected.
    /// The predicate may poll an external receiver; it is checked after each pump.
    #[must_use = "a timeout returns false; assert on it"]
    pub fn pump_until(&mut self, mut ready: impl FnMut(&mut Self) -> bool) -> bool {
        let deadline = Instant::now() + WAIT_BOUND;
        loop {
            self.pump();
            if ready(self) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn roundtrip_client(&mut self, index: usize) {
        let target = self.extra_clients[index].sync();
        assert!(
            self.pump_until(|h| h.extra_clients[index].state.syncs >= target),
            "client {index} sync target {target}, observed {}",
            self.extra_clients[index].state.syncs
        );
    }

    /// Pump until everything the client sent so far has been handled and
    /// answered (a `wl_display.sync` round trip). Panics if it never is.
    /// Pump until viud posts a protocol error on the client, and return it.
    /// Panics if the round trip completes without one.
    pub fn roundtrip_expecting_error(
        &mut self,
    ) -> wayland_client::backend::protocol::ProtocolError {
        let target = self.client.sync();
        let deadline = Instant::now() + WAIT_BOUND;
        while Instant::now() < deadline {
            self.client.flush();
            let _ = self
                .event_loop
                .dispatch(Some(Duration::ZERO), &mut self.wire);
            let _ = self.display.dispatch_clients(&mut self.wire.state);
            self.wire.drain_protocol();
            let _ = self.display.flush_clients();
            if self.client.try_read().is_err() {
                return self
                    .client
                    .protocol_error()
                    .expect("the connection failed with a protocol error");
            }
            if self.client.state.syncs >= target {
                panic!("the round trip completed without a protocol error");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!(
            "no protocol error within {WAIT_BOUND:?}; sync target {target}, observed {}",
            self.client.state.syncs
        );
    }

    /// Service screencopy as a backend does after rendering a frame of the fake
    /// output, reading from a top-down pixman framebuffer whose pixel `(x, y)`
    /// is `pixel(x, y)` (`0x00RRGGBB`). `damage` is the frame's damage in output
    /// physical coordinates. The fake scene has no cursor, so a cursorless copy
    /// reads the same picture.
    pub fn service_screencopy(
        &mut self,
        pixel: impl Fn(i32, i32) -> u32,
        damage: Option<&[smithay::utils::Rectangle<i32, smithay::utils::Physical>]>,
    ) {
        self.service_screencopy_with(&pixel, &pixel, damage);
    }

    /// [`service_screencopy`](Self::service_screencopy) where the frame WITHOUT
    /// its cursor is `cursorless(x, y)`: rendered (a second pixman image) only
    /// when `screencopy::sources_due` asks for it, as a backend does. The
    /// picture shown (`pixel`) is offered every frame, as the nested backend does.
    /// Returns whether it was rendered.
    pub fn service_screencopy_with(
        &mut self,
        pixel: &dyn Fn(i32, i32) -> u32,
        cursorless: &dyn Fn(i32, i32) -> u32,
        damage: Option<&[smithay::utils::Rectangle<i32, smithay::utils::Physical>]>,
    ) -> bool {
        self.service_frame(pixel, cursorless, damage, true, false)
            .cursorless
    }

    /// Service a frame the way the NATIVE backend does: it has no readable
    /// picture of its own (it scans out a KMS swapchain buffer), so it renders
    /// only the pictures `screencopy::sources_due` asks for, the shown one
    /// (`pixel`) included. Returns what was due, i.e. rendered.
    pub fn service_screencopy_native(
        &mut self,
        pixel: &dyn Fn(i32, i32) -> u32,
        cursorless: &dyn Fn(i32, i32) -> u32,
        damage: Option<&[smithay::utils::Rectangle<i32, smithay::utils::Physical>]>,
    ) -> screencopy::SourcesDue {
        self.service_frame(pixel, cursorless, damage, true, true)
    }

    /// Service a frame but DROP the captures instead of finishing them (a
    /// backend that lost the frame): every copy it served must answer `failed`.
    pub fn service_screencopy_unfinished(&mut self, pixel: impl Fn(i32, i32) -> u32) {
        self.service_frame(&pixel, &pixel, None, false, false);
    }

    fn service_frame(
        &mut self,
        pixel: &dyn Fn(i32, i32) -> u32,
        cursorless: &dyn Fn(i32, i32) -> u32,
        damage: Option<&[smithay::utils::Rectangle<i32, smithay::utils::Physical>]>,
        finish: bool,
        native: bool,
    ) -> screencopy::SourcesDue {
        use smithay::backend::renderer::Bind;
        use smithay::backend::renderer::pixman::PixmanRenderer;
        use smithay::reexports::pixman::{FormatCode, Image};
        let output = self.wire.inner.output.clone();
        let (w, h) = crate::host::OUTPUT_SIZE;
        let paint = |pixel: &dyn Fn(i32, i32) -> u32| {
            let image = Image::new(FormatCode::X8R8G8B8, w as usize, h as usize, true)
                .expect("pixman image");
            let stride = image.stride() / 4;
            // SAFETY: the image owns `stride * h` u32s, alive while `image` is.
            let data = unsafe { std::slice::from_raw_parts_mut(image.data(), stride * h as usize) };
            for y in 0..h {
                for x in 0..w {
                    data[y as usize * stride + x as usize] = pixel(x, y);
                }
            }
            image
        };
        let due = screencopy::sources_due(&output, damage);
        let mut image = (!native || due.cursor).then(|| paint(pixel));
        let mut cursorless_image = due.cursorless.then(|| paint(cursorless));
        let readback = screencopy::Readback {
            size: (w, h).into(),
            origin_bottom_left: false,
        };
        let mut renderer = PixmanRenderer::new().expect("pixman renderer");
        // Both steps, in a backend's order: start the readbacks against the bound
        // frame, hand the frame away (here: drop the bindings), then finish.
        let captures = {
            let framebuffer = image
                .as_mut()
                .map(|image| renderer.bind(image).expect("bind the pixman image"));
            let cursorless_framebuffer = cursorless_image
                .as_mut()
                .map(|image| renderer.bind(image).expect("bind the cursorless image"));
            screencopy::service(
                &mut renderer,
                framebuffer.as_ref().map(|framebuffer| screencopy::Source {
                    framebuffer,
                    readback,
                }),
                cursorless_framebuffer
                    .as_ref()
                    .map(|framebuffer| screencopy::Source {
                        framebuffer,
                        readback,
                    }),
                &output,
                damage,
            )
        };
        if finish {
            captures.finish(&mut renderer);
        } else {
            drop(captures);
        }
        self.roundtrip();
        due
    }

    pub fn roundtrip(&mut self) {
        let target = self.client.sync();
        assert!(
            self.pump_until(|h| h.client.state.syncs >= target),
            "sync target {target}, observed {}",
            self.client.state.syncs
        );
    }

    /// Renderer-free lifecycle service after protocol draining, as on a parked VT.
    /// The host simulates placement; no rendering or frame callback is involved.
    pub fn service_lifecycle(&mut self) -> usize {
        let placed = self.wire.inner.service_lifecycle();
        if self.wire.state.protocol_pending {
            self.wire.drain_protocol();
        }
        placed
    }

    /// The active frame step services the same simulated lifecycle queue.
    pub fn tick_frame(&mut self) -> usize {
        self.wire.inner.tick_frame()
    }

    /// The comp registry.
    pub fn comp(&self) -> &CompState {
        &self.wire.inner.comp
    }

    /// The registry handle of a live client surface.
    pub fn handle_of(&self, surface: &WlSurface) -> SurfaceHandle {
        let server: ServerSurface = self
            .server_client
            .object_from_protocol_id(&self.display.handle(), protocol_id(surface))
            .expect("the server knows this surface");
        SurfaceHandle::wl(&server)
    }

    pub fn handle_of_client(&self, index: usize, surface: &WlSurface) -> SurfaceHandle {
        let server: ServerSurface = self.extra_server_clients[index]
            .object_from_protocol_id(&self.display.handle(), protocol_id(surface))
            .expect("the server knows this client's surface");
        SurfaceHandle::wl(&server)
    }

    /// Press `button` (a linux input code, e.g. `BTN_LEFT` = 0x110) over
    /// `surface` through the server's PRIMARY seat — what an input backend does —
    /// and return the button serial the client received. That serial is what
    /// `xdg_toplevel.move` / `.resize` must name for a real grab.
    ///
    /// The pointer is first moved onto the surface (its origin at the surface's
    /// top-left), so the press has a focus. Panics if the client never sees the
    /// button event.
    pub fn press(&mut self, surface: &WlSurface, button: u32) -> u32 {
        self.pointer_button(
            surface,
            button,
            smithay::backend::input::ButtonState::Pressed,
            false,
        )
    }

    /// A click-to-focus dispatch: keyboard focus and pointer press are queued
    /// in one server turn, with no client pump between them. This preserves the
    /// event ordering seen by a client's immediate middle-button paste handler.
    pub fn focus_and_press(&mut self, surface: &WlSurface, button: u32) -> u32 {
        self.pointer_button(
            surface,
            button,
            smithay::backend::input::ButtonState::Pressed,
            true,
        )
    }

    /// Release `button` over `surface` (see [`Self::press`]); returns its serial.
    pub fn release(&mut self, surface: &WlSurface, button: u32) -> u32 {
        self.pointer_button(
            surface,
            button,
            smithay::backend::input::ButtonState::Released,
            false,
        )
    }

    fn pointer_button(
        &mut self,
        surface: &WlSurface,
        button: u32,
        state: smithay::backend::input::ButtonState,
        focus_keyboard: bool,
    ) -> u32 {
        self.pointer_button_origin(surface, button, state, focus_keyboard, false)
    }

    /// Human injection fixture with the production blank source class.
    pub fn injected_button(&mut self, surface: &WlSurface, button: u32, pressed: bool) -> u32 {
        let state = if pressed {
            smithay::backend::input::ButtonState::Pressed
        } else {
            smithay::backend::input::ButtonState::Released
        };
        self.pointer_button_origin(surface, button, state, false, true)
    }

    fn pointer_button_origin(
        &mut self,
        surface: &WlSurface,
        button: u32,
        state: smithay::backend::input::ButtonState,
        focus_keyboard: bool,
        injected: bool,
    ) -> u32 {
        use smithay::input::pointer::{ButtonEvent, MotionEvent};
        use smithay::utils::{Point, SERIAL_COUNTER};
        let pressed = state == smithay::backend::input::ButtonState::Pressed;
        let edge = if injected {
            world::comp::blank::Edge::injected_button(button, pressed)
        } else {
            world::comp::blank::Edge::from_button(button, pressed)
        };
        let consumed = self.wire.inner.comp.blank.consume_edge(edge);
        self.wire.inner.comp.blank.blanked = false;
        if consumed {
            self.roundtrip();
            return 0;
        }
        if injected {
            self.wire.inner.comp.injection.human.note(
                None,
                policy::agent::Hold::Button(button),
                pressed,
            );
        }
        let server: ServerSurface = self
            .server_client
            .object_from_protocol_id(&self.display.handle(), protocol_id(surface))
            .expect("the server knows this surface");
        let pointer = self
            .wire
            .state
            .seat
            .seat
            .get_pointer()
            .expect("the primary seat has a pointer");
        let dispatch = &mut self.wire.state;
        pointer.motion(
            dispatch,
            Some((server.clone(), Point::from((0.0, 0.0)))),
            &MotionEvent {
                location: Point::from((1.0, 1.0)),
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
            },
        );
        pointer.frame(dispatch);
        if focus_keyboard {
            let keyboard = dispatch.seat.seat.get_keyboard().expect("primary keyboard");
            keyboard.set_focus(dispatch, Some(server), SERIAL_COUNTER.next_serial());
        }
        let serial = SERIAL_COUNTER.next_serial();
        pointer.button(
            dispatch,
            &ButtonEvent {
                serial,
                time: 0,
                button,
                state,
            },
        );
        pointer.frame(dispatch);
        self.roundtrip();
        let serial = u32::from(serial);
        assert!(
            self.client
                .state
                .buttons
                .iter()
                .any(|(s, b, _, _)| *s == serial && *b == button),
            "the client did not receive button {button:#x} with serial {serial}"
        );
        serial
    }

    pub fn clear_keyboard_focus(&mut self) {
        let keyboard = self
            .wire
            .state
            .seat
            .seat
            .get_keyboard()
            .expect("primary keyboard");
        keyboard.set_focus(
            &mut self.wire.state,
            None,
            smithay::utils::SERIAL_COUNTER.next_serial(),
        );
        self.roundtrip();
    }

    /// Give the primary seat's keyboard to a surface of extra client `index`.
    pub fn focus_keyboard_client(&mut self, index: usize, surface: &WlSurface) {
        use smithay::utils::SERIAL_COUNTER;
        let server: ServerSurface = self.extra_server_clients[index]
            .object_from_protocol_id(&self.display.handle(), protocol_id(surface))
            .expect("the server knows this client's surface");
        let keyboard = self
            .wire
            .state
            .seat
            .seat
            .get_keyboard()
            .expect("the primary seat has a keyboard");
        keyboard.set_focus(
            &mut self.wire.state,
            Some(server),
            SERIAL_COUNTER.next_serial(),
        );
        self.roundtrip();
    }

    /// Give the AGENT seat's keyboard to `surface` (the main client) — what an
    /// agent input lane does, retaining independent human focus.
    pub fn focus_agent_keyboard(&mut self, surface: &WlSurface) {
        use smithay::utils::SERIAL_COUNTER;
        let server: ServerSurface = self
            .server_client
            .object_from_protocol_id(&self.display.handle(), protocol_id(surface))
            .expect("the server knows this surface");
        let keyboard = self
            .wire
            .state
            .seat
            .agent
            .as_ref()
            .expect("viud has an agent seat")
            .get_keyboard()
            .expect("the agent seat has a keyboard");
        keyboard.set_focus(
            &mut self.wire.state,
            Some(server),
            SERIAL_COUNTER.next_serial(),
        );
        self.roundtrip();
    }

    pub fn focus_agent_keyboard_client(&mut self, index: usize, surface: &WlSurface) {
        let server: ServerSurface = self.extra_server_clients[index]
            .object_from_protocol_id(&self.display.handle(), protocol_id(surface))
            .expect("the server knows this client's surface");
        let keyboard = self
            .wire
            .state
            .seat
            .agent
            .as_ref()
            .unwrap()
            .get_keyboard()
            .unwrap();
        keyboard.set_focus(
            &mut self.wire.state,
            Some(server),
            smithay::utils::SERIAL_COUNTER.next_serial(),
        );
        self.roundtrip_client(index);
    }

    /// Agent-seat press through the real pointer handler, with its own keyboard focus.
    pub fn agent_press(&mut self, surface: &WlSurface, button: u32) {
        use smithay::input::pointer::{ButtonEvent, MotionEvent};
        use smithay::utils::{Point, SERIAL_COUNTER};
        self.focus_agent_keyboard(surface);
        let server: ServerSurface = self
            .server_client
            .object_from_protocol_id(&self.display.handle(), protocol_id(surface))
            .unwrap();
        let pointer = self
            .wire
            .state
            .seat
            .agent
            .as_ref()
            .unwrap()
            .get_pointer()
            .unwrap();
        pointer.motion(
            &mut self.wire.state,
            Some((server, Point::from((0.0, 0.0)))),
            &MotionEvent {
                location: Point::from((1.0, 1.0)),
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
            },
        );
        pointer.button(
            &mut self.wire.state,
            &ButtonEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
                button,
                state: smithay::backend::input::ButtonState::Pressed,
            },
        );
        pointer.frame(&mut self.wire.state);
        self.roundtrip();
    }

    /// Give the primary seat's keyboard to `surface`.
    pub fn focus_keyboard(&mut self, surface: &WlSurface) {
        use smithay::utils::SERIAL_COUNTER;
        let server: ServerSurface = self
            .server_client
            .object_from_protocol_id(&self.display.handle(), protocol_id(surface))
            .expect("the server knows this surface");
        let keyboard = self
            .wire
            .state
            .seat
            .seat
            .get_keyboard()
            .expect("the primary seat has a keyboard");
        keyboard.set_focus(
            &mut self.wire.state,
            Some(server),
            SERIAL_COUNTER.next_serial(),
        );
        self.roundtrip();
    }

    /// One human key edge (`keycode` in xkb space, evdev + 8) through the
    /// primary seat's keyboard as viud's seat path runs it: xkb first
    /// (`input_intercept`), then the user-key layer
    /// (`world::comp::bindings::user_key`, the same call `bindings::key`
    /// makes), then, if the layer did not take it, the focused client
    /// (`input_forward`). With a binding profile enabled, the native table
    /// also runs and queues its actions, as viud's control pass does.
    /// Returns whether either layer took the edge.
    pub fn key(&mut self, keycode: u32, pressed: bool, locked: bool) -> bool {
        self.key_origin(keycode, pressed, locked, false)
    }

    /// Human injection fixture with the production blank source class.
    pub fn injected_key(&mut self, keycode: u32, pressed: bool) -> bool {
        self.key_origin(keycode, pressed, false, true)
    }

    fn key_origin(&mut self, keycode: u32, pressed: bool, locked: bool, injected: bool) -> bool {
        use smithay::backend::input::KeyState;
        use smithay::utils::SERIAL_COUNTER;
        // TestHost has no production Loop/backend. Exercise the same policy
        // gate before xkb/bindings/client delivery, and model a successful
        // backend-free wake. Production injection owns the timer and CRTC call.
        let was_blanked = self.wire.inner.comp.blank.blanked;
        let edge = if injected {
            world::comp::blank::Edge::injected_key(keycode, pressed)
        } else {
            world::comp::blank::Edge::from_key(keycode, pressed)
        };
        let consumed = self.wire.inner.comp.blank.consume_edge(edge);
        if was_blanked {
            self.wire.inner.comp.blank.blanked = false;
        }
        if consumed {
            self.roundtrip();
            return true;
        }
        if injected {
            self.wire.inner.comp.injection.human.note(
                None,
                policy::agent::Hold::Key(keycode),
                pressed,
            );
        }
        let keyboard = self
            .wire
            .state
            .seat
            .seat
            .get_keyboard()
            .expect("the primary seat has a keyboard");
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let code = smithay::input::keyboard::Keycode::new(keycode);
        let ((modifier, sym, binding_sym), mods_changed) =
            keyboard.input_intercept(&mut self.wire.state, code, state, |_, _, handle| {
                (
                    handle.modified_sym().is_modifier_key(),
                    handle.modified_sym().raw(),
                    handle
                        .raw_latin_sym_or_raw_current_sym()
                        .map(|sym| sym.raw()),
                )
            });
        if world::comp::tiling::key(
            &mut self.wire.inner.comp,
            &mut self.wire.state,
            keycode,
            pressed,
            Some(sym),
            0,
        ) {
            self.roundtrip();
            return true;
        }
        let edge = world::comp::bindings::user_key(
            &mut self.wire.inner.comp.bindings,
            keycode,
            pressed,
            locked,
            modifier,
        );
        let mut took = edge.took;
        if !took {
            let mods = keyboard.modifier_state();
            let modifiers = policy::bindings::Modifiers {
                ctrl: mods.ctrl,
                alt: mods.alt,
                shift: mods.shift,
                logo: mods.logo,
                iso_level3_shift: mods.iso_level3_shift,
                iso_level5_shift: mods.iso_level5_shift,
                caps_lock: mods.caps_lock,
                num_lock: mods.num_lock,
            };
            match self.wire.inner.comp.bindings.table_key(
                keycode,
                pressed,
                binding_sym,
                &modifiers,
                locked,
            ) {
                policy::bindings::KeyDisposition::Forward => {}
                policy::bindings::KeyDisposition::SwallowRelease => took = true,
                policy::bindings::KeyDisposition::Act(action) => {
                    self.wire.inner.comp.bindings.queue_action(action);
                    took = true;
                }
            }
        }
        if !took {
            keyboard.input_forward(
                &mut self.wire.state,
                code,
                state,
                SERIAL_COUNTER.next_serial(),
                0,
                mods_changed,
            );
        }
        self.roundtrip();
        took
    }

    /// Backend-free blank transition using production human hold cleanup.
    pub fn blank(&mut self, on: bool) {
        if on && !self.wire.inner.comp.blank.blanked {
            world::comp::blank::release_human(&mut self.wire.state, &mut self.wire.inner.comp);
        }
        self.wire.inner.comp.blank.blanked = on;
        self.roundtrip();
    }

    /// The registry record behind `handle`, if it has one.
    pub fn record(&self, handle: &SurfaceHandle) -> Option<&SurfaceRecord<SurfaceHandle>> {
        let registry = &self.comp().registry;
        registry
            .id_for_handle(handle)
            .and_then(|id| registry.get(id))
    }

    /// A `width` x `height` xdg toplevel through the whole map sequence:
    /// role, initial commit, configure, buffer, frame.
    pub fn mapped_toplevel(
        &mut self,
        width: i32,
        height: i32,
    ) -> (WlSurface, XdgSurface, XdgToplevel) {
        let surface = self.client.create_surface();
        let (xdg, toplevel) = self.client.toplevel(&surface);
        self.client.commit(&surface);
        self.roundtrip();
        self.client.attach(&surface, width, height);
        self.roundtrip();
        self.tick_frame();
        (surface, xdg, toplevel)
    }
}

impl Default for Harness {
    fn default() -> Self {
        Self::new()
    }
}

/// Point the config dir (settings.json, preferences.json) at an empty
/// per-process directory, once, before anything reads it, and install the
/// default settings in place of the file viud's `main` would read. `Wire::new`
/// needs them: it asks `config::base::get().hdr` whether to advertise the
/// color-management global (`dispatcher::wire::color::create_global`).
fn isolate_config() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        model::environment::config::base::init_with(
            model::environment::config::base::default_settings(),
        );
        let dir = std::env::temp_dir().join(format!("testkit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the test config dir");
        // SAFETY: runs once, before this process's first engine exists; the
        // only concurrent readers are other tests' harnesses, which all wait on
        // this `Once` before reading the environment.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
    });
}

#[cfg(test)]
mod delivery_tests {
    use super::*;
    use smithay::wayland::seat::WaylandFocus;
    #[test]
    fn agent_delivery_records_neither_credit_nor_revocation() {
        use surfaces::{SeatKind, SurfaceRole};
        use world::comp::panels::{
            self,
            input::{Kind, Scope},
        };
        let mut h = Harness::new();
        let _window = h.mapped_toplevel(64, 48);
        let surface = h
            .wire
            .inner
            .space
            .state
            .elements()
            .next()
            .unwrap()
            .wl_surface()
            .unwrap()
            .into_owned();
        let mut comp = CompState::default();
        let (id, _) = comp
            .registry
            .take_role(SurfaceHandle::wl(&surface), SurfaceRole::Layer, None)
            .unwrap();
        comp.registry.set_mapped(id, true).unwrap();
        {
            let _human = Scope::begin(&mut comp, Kind::Deliberate, SeatKind::Human);
            panels::note_input(&mut comp, &surface, panels::input::serial());
        }
        let before = format!("{:?}", comp.panels);
        for kind in [Kind::Motion, Kind::Deliberate, Kind::Operator, Kind::Revoke] {
            let _agent = Scope::begin(&mut comp, kind, SeatKind::Agent);
            let serial = panels::input::serial();
            panels::note_input(&mut comp, &surface, serial);
            panels::note_delivery(&mut comp, &surface, serial);
            panels::note_routed_input(&mut comp, serial);
            panels::note_protocol_input(&mut comp, serial);
            assert_eq!(
                format!("{:?}", comp.panels),
                before,
                "Agent delivery touched Human authority"
            );
        }
    }
    #[test]
    fn agent_hook_leaves_human_panels_and_barrier_identical() {
        let mut h = Harness::new();
        let _window = h.mapped_toplevel(64, 48);
        let server = h
            .wire
            .inner
            .space
            .state
            .elements()
            .next()
            .unwrap()
            .wl_surface()
            .unwrap()
            .into_owned();
        h.wire
            .inner
            .comp
            .panels
            .input_authority
            .insert(surfaces::SurfaceId(1), (1, 17.into()));
        h.wire
            .inner
            .comp
            .panels
            .keyboard_returns
            .insert(surfaces::SurfaceId(1), (1, Some(surfaces::SurfaceId(2))));
        let before = format!("{:?}", h.wire.inner.comp.panels);
        let barrier = h.wire.state.keyboard_focus_serial;
        let guarded = h.wire.state.guarded_focus;
        let keyboard = h
            .wire
            .state
            .seat
            .agent
            .as_ref()
            .unwrap()
            .get_keyboard()
            .unwrap();
        h.wire.state.focus_keyboard_guarded(
            &keyboard,
            Some(server.clone()),
            smithay::utils::SERIAL_COUNTER.next_serial(),
        );
        h.wire.flush_surface_events();
        assert_eq!(keyboard.current_focus(), Some(server));
        assert_eq!(
            h.wire.state.keyboard_focus_serial, barrier,
            "Agent hook advanced Human barrier"
        );
        assert_eq!(h.wire.state.guarded_focus, guarded);
        assert_eq!(
            format!("{:?}", h.wire.inner.comp.panels),
            before,
            "Agent hook changed Panels"
        );
    }
    #[test]
    fn same_serial_delivery_cannot_resurrect_an_earlier_grant() {
        use smithay::wayland::seat::WaylandFocus;
        use world::comp::panels::*;
        let mut h = Harness::new();
        let _window = h.mapped_toplevel(64, 48);
        let panel = h
            .wire
            .inner
            .space
            .state
            .elements()
            .next()
            .unwrap()
            .wl_surface()
            .unwrap()
            .into_owned();
        let _second = h.mapped_toplevel(32, 24);
        let other = h
            .wire
            .inner
            .space
            .state
            .elements()
            .find_map(|w| {
                let s = w.wl_surface()?.into_owned();
                (s != panel).then_some(s)
            })
            .unwrap();
        for elsewhere in [Some(&other), None] {
            let mut comp = world::comp::CompState::default();
            let (id, _) = comp
                .registry
                .take_role(
                    dispatcher::wire::trait_::surface_event::SurfaceHandle::wl(&panel),
                    surfaces::SurfaceRole::Layer,
                    None,
                )
                .unwrap();
            comp.registry.set_mapped(id, true).unwrap();
            {
                let _grant = input::Scope::begin(
                    &mut comp,
                    input::Kind::Deliberate,
                    surfaces::SeatKind::Human,
                );
                note_input(&mut comp, &panel, input::serial());
            }
            assert!(input_is_current(&panel, &comp, None));
            let _event =
                input::Scope::begin(&mut comp, input::Kind::Revoke, surfaces::SeatKind::Human);
            let serial = input::serial();
            if let Some(other) = elsewhere {
                note_delivery(&mut comp, other, serial);
            } else {
                note_protocol_input(&mut comp, serial);
            }
            let _nested =
                input::Scope::begin(&mut comp, input::Kind::Motion, surfaces::SeatKind::Human);
            note_delivery(&mut comp, &panel, serial);
            assert!(
                !input_is_current(&panel, &comp, None),
                "same-serial delivery resurrected earlier grant"
            );
        }
    }

    #[test]
    fn collapsed_serial_grant_before_elsewhere_stays_revoked() {
        collapsed_serial_grant_stays_revoked(true);
    }

    #[test]
    fn collapsed_serial_grant_after_elsewhere_stays_revoked() {
        collapsed_serial_grant_stays_revoked(false);
    }

    fn collapsed_serial_grant_stays_revoked(grant_first: bool) {
        use smithay::wayland::seat::WaylandFocus;
        use world::comp::panels::*;
        let mut h = Harness::new();
        let _window = h.mapped_toplevel(64, 48);
        let panel = h
            .wire
            .inner
            .space
            .state
            .elements()
            .next()
            .unwrap()
            .wl_surface()
            .unwrap()
            .into_owned();
        let _second = h.mapped_toplevel(32, 24);
        let other = h
            .wire
            .inner
            .space
            .state
            .elements()
            .find_map(|w| {
                let s = w.wl_surface()?.into_owned();
                (s != panel).then_some(s)
            })
            .unwrap();
        let mut comp = world::comp::CompState::default();
        let (id, _) = comp
            .registry
            .take_role(
                dispatcher::wire::trait_::surface_event::SurfaceHandle::wl(&panel),
                surfaces::SurfaceRole::Layer,
                None,
            )
            .unwrap();
        comp.registry.set_mapped(id, true).unwrap();
        {
            let _event = input::Scope::begin(
                &mut comp,
                input::Kind::Deliberate,
                surfaces::SeatKind::Human,
            );
            let serial = input::serial();
            if grant_first {
                note_input(&mut comp, &panel, serial);
                assert!(input_is_current(&panel, &comp, None));
                note_delivery(&mut comp, &other, serial);
            } else {
                note_delivery(&mut comp, &other, serial);
                note_input(&mut comp, &panel, serial);
            }
            assert!(!input_is_current(&panel, &comp, None));
        }
        {
            let _motion =
                input::Scope::begin(&mut comp, input::Kind::Motion, surfaces::SeatKind::Human);
            note_delivery(&mut comp, &panel, input::serial());
            assert!(
                !input_is_current(&panel, &comp, None),
                "collapsed-serial grant resurrected after panel motion: grant_first={grant_first}"
            );
        }
    }
}
