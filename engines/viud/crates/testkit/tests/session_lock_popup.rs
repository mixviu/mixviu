// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! While the session is locked, no client but the lock's gets the keyboard
//! or the pointer:
//!
//! - from the moment the lock request is accepted (before any policy pass),
//!   keys, buttons and focus on both seats reach no client window, and an
//!   input method's keyboard grab is ended;
//! - a grabbing `xdg_popup` asked for while locked (Locking, Locked and
//!   Orphaned, either seat) is answered `popup_done` and takes nothing;
//! - popup grabs and focus from before the lock end, on both seats;
//!   text-input focus follows the keyboard off the window; a later focus on
//!   either seat does not stick, and input viud routes after one set past
//!   its focus hook reaches no client even before the next pass;
//! - a lock given up before `locked` gives the keyboard back at once; given
//!   up before any pass, the pass after it puts the pointer on what is under
//!   it then (another window, or the window under the lock surface), so a
//!   click in place reaches that window; a scroll, click, pinch phase or
//!   pen-binding wheel routed before that pass gets there first (a motion
//!   naming its target does not settle it), and an agent's targeted button or
//!   scroll settles the main pointer too; a lock accepted before that pass
//!   cancels the owed retarget;
//! - a pinch (begin, update or end), a swipe or hold, a pen-binding key or
//!   wheel and a constrained relative motion routed while locked reach no
//!   client; a motion while Locked lands on the lock surface, and one naming
//!   a window does not reach it; a touch sequence from before the lock is
//!   cancelled when the lock is accepted, and one on the lock surface when
//!   it ends, so the next finger finds the window;
//! - input methods are suspended: no keyboard grab, no text-input forwards,
//!   no commits; one that grabs again after unlock keeps its new grab when
//!   it destroys the old object;
//! - a drag, an xdg move or resize and a window menu do not start while
//!   locked, even naming a press held since before the lock, and an
//!   interactive move from before the lock ends. Super/Alt and client moves
//!   leave an armed zone uncommitted even if the lock is given up before
//!   entry. A region selection ends even on that path, and a resize dropped
//!   at entry or by Abandon sends its closing configure.
//!
//! Lock entry and each locked pass are production `session_lock::service`
//! (`enter`, then `keep_keyboard_on_lock`, the agent seat's pass and the
//! `locked` confirmation), run on a renderer-free policy `Loop` that is given
//! the harness's dispatch state and comp state for the call and sees the
//! harness's output and windows. Most clicks on the lock surface are
//! delivered to it directly; routed motion and touch go through the locked
//! hit test (`session_lock::hit`). Routed input goes through the seat
//! crate's own entry points on that `Loop` (`inject`, `native_motion`,
//! `pinch`, `touch::client`, `tablet::inject`, `delegate_main`) and
//! policy-host `input::input`, as the backends and `comp.input` deliver.

use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use comp_model::reply::ControlReply;
use comp_model::request::InputOp;
use comp_model::snapshot::{PortSnapshot, ReadScopes, dispatch_read};
use dispatcher::state::Dispatch as Engine;
use dispatcher::wayland::grab::interactive::InteractiveGrab;
use dispatcher::wayland::sessionlock::Phase;
use dispatcher::wire::trait_::surface_event::WindowRequest;
use serde_json::{Value, json};
use smithay::input::Seat;
use smithay::input::keyboard::{FilterResult, KeyboardHandle};
use smithay::input::pointer::{ButtonEvent, MotionEvent};
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerSurface;
use smithay::utils::{Point, SERIAL_COUNTER, Serial};
use smithay::wayland::input_method::InputMethodSeat;
use smithay::wayland::text_input::TextInputSeat;
use testkit::Harness;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_callback, wl_callback::WlCallback, wl_compositor::WlCompositor,
    wl_keyboard, wl_keyboard::WlKeyboard, wl_output::WlOutput, wl_pointer, wl_pointer::WlPointer,
    wl_registry, wl_registry::WlRegistry, wl_seat::WlSeat, wl_shm, wl_shm::WlShm,
    wl_shm_pool::WlShmPool, wl_surface::WlSurface, wl_touch, wl_touch::WlTouch,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::XdgPopup,
    xdg_surface::XdgSurface,
    xdg_toplevel::{ResizeEdge, State, XdgToplevel},
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_keyboard_grab_v2::{self, ZwpInputMethodKeyboardGrabV2},
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
};
use world::state::{Loader, Loop, Orchestrator};

const EV_A: u32 = 30;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
/// What the lock client's text field holds.
const TYPED: &str = "typed at the lock";
/// The harness client's seats ([`testkit::TestClient::seat`]).
const PRIMARY: usize = 0;
const AGENT: usize = 1;

/// What a second client (the lock client, or an input method) records.
#[derive(Default)]
struct PeerState {
    globals: Vec<(u32, String, u32)>,
    syncs: u64,
    locked: bool,
    /// Lock surface configures, acked as they arrive: `(width, height)`.
    configures: Vec<(u32, u32)>,
    keyboard_enters: u64,
    /// `(evdev key, pressed)`.
    keys: Vec<(u32, bool)>,
    pointer_enters: u64,
    /// `wl_touch` downs and cancels on the lock surface.
    touch_downs: u64,
    touch_cancels: u64,
    /// `(button, pressed)`.
    buttons: Vec<(u32, bool)>,
    /// Keys an input method's keyboard grab received.
    grabbed_keys: Vec<u32>,
    /// What an input method was told: `activate`s and surrounding texts.
    activations: u64,
    surrounding: Vec<String>,
    /// Text an input method committed into this client's text input.
    committed: Vec<String>,
}

/// A second client on its own connection: the lock client, or an input
/// method.
struct Peer {
    conn: Connection,
    queue: EventQueue<PeerState>,
    qh: QueueHandle<PeerState>,
    state: PeerState,
    registry: WlRegistry,
    /// The globals the harness advertised (the policy `Loop`, made at the
    /// first pass, advertises a second set after them).
    harness_globals: usize,
    syncs_sent: u64,
    files: Vec<File>,
    /// The lock, its surface and its lock surface, once [`Self::lock`] ran.
    lock: Option<(ExtSessionLockV1, WlSurface, ExtSessionLockSurfaceV1)>,
    input_method: Option<ZwpInputMethodV2>,
    grabs: Vec<ZwpInputMethodKeyboardGrabV2>,
}

impl Peer {
    fn connect(d: &mut Desk) -> Self {
        assert!(
            d.policy.is_none(),
            "connect every client before the first policy pass: the policy Loop \
             advertises a second set of globals"
        );
        let h = &mut d.h;
        let (server_end, client_end) = UnixStream::pair().expect("socketpair");
        h.attach_external(server_end);
        client_end.set_nonblocking(true).unwrap();
        let conn = Connection::from_socket(client_end).expect("wayland-client");
        let queue = conn.new_event_queue::<PeerState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            qh,
            state: PeerState::default(),
            registry,
            harness_globals: 0,
            syncs_sent: 0,
            files: Vec::new(),
            lock: None,
            input_method: None,
            grabs: Vec::new(),
        };
        client.settle(h);
        client.harness_globals = client.state.globals.len();
        client
    }

    fn global(&self, interface: &str) -> (u32, u32) {
        self.state.globals[..self.harness_globals]
            .iter()
            .find(|(_, name, _)| name == interface)
            .map(|(name, _, version)| (*name, *version))
            .unwrap_or_else(|| panic!("viud advertised no {interface}"))
    }

    fn read(&mut self) {
        self.queue.dispatch_pending(&mut self.state).unwrap();
        if let Some(guard) = self.queue.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("peer read failed: {e}"),
            }
        }
        self.queue.dispatch_pending(&mut self.state).unwrap();
    }

    /// A `wl_display.sync` round trip through the harness, both clients pumped.
    fn settle(&mut self, h: &mut Harness) {
        self.conn.display().sync(&self.qh, ());
        self.syncs_sent += 1;
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.state.syncs < self.syncs_sent {
            let _ = self.conn.flush();
            h.pump();
            self.read();
            assert!(Instant::now() < deadline, "peer sync timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
        h.roundtrip();
    }

    fn buffer(&mut self, width: i32, height: i32) -> WlBuffer {
        let (name, _) = self.global("wl_shm");
        let shm: WlShm = self.registry.bind(name, 1, &self.qh, ());
        let stride = width * 4;
        let size = stride * height;
        let fd = unsafe { libc::memfd_create(c"lock-popup".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0);
        let file = unsafe { File::from_raw_fd(fd) };
        file.set_len(size as u64).unwrap();
        let pool = shm.create_pool(file.as_fd(), size, &self.qh, ());
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            stride,
            wl_shm::Format::Xrgb8888,
            &self.qh,
            (),
        );
        pool.destroy();
        self.files.push(file);
        buffer
    }

    /// Every harness seat this client sees, bound, the primary first.
    fn seats(&self) -> Vec<WlSeat> {
        self.state.globals[..self.harness_globals]
            .iter()
            .filter(|(_, interface, _)| interface == "wl_seat")
            .map(|(name, _, version)| self.registry.bind(*name, (*version).min(7), &self.qh, ()))
            .collect()
    }

    /// A text input on the primary seat that, on each enter, enables itself
    /// with [`TYPED`] as its surrounding text.
    fn text_input(&mut self, h: &mut Harness) {
        let seat = self.seats().remove(0);
        let (name, _) = self.global("zwp_text_input_manager_v3");
        let manager: ZwpTextInputManagerV3 = self.registry.bind(name, 1, &self.qh, ());
        manager.get_text_input(&seat, &self.qh, ());
        self.settle(h);
    }

    /// Ask to lock the session and give the harness output a drawn lock
    /// surface, with a keyboard and a pointer on every seat. The lock is
    /// accepted (Locking); the policy has not entered it yet.
    fn lock(&mut self, h: &mut Harness) {
        for seat in self.seats() {
            seat.get_keyboard(&self.qh, ());
            seat.get_pointer(&self.qh, ());
            seat.get_touch(&self.qh, ());
        }
        let (name, version) = self.global("wl_compositor");
        let compositor: WlCompositor = self.registry.bind(name, version.min(6), &self.qh, ());
        let (name, version) = self.global("wl_output");
        let output: WlOutput = self.registry.bind(name, version.min(4), &self.qh, ());
        let (name, _) = self.global("ext_session_lock_manager_v1");
        let manager: ExtSessionLockManagerV1 = self.registry.bind(name, 1, &self.qh, ());
        let lock = manager.lock(&self.qh, ());
        let surface = compositor.create_surface(&self.qh, ());
        let lock_surface = lock.get_lock_surface(&surface, &output, &self.qh, ());
        self.settle(h);
        let &(width, height) = self
            .state
            .configures
            .last()
            .expect("the lock surface was configured");
        let buffer = self.buffer(width as i32, height as i32);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, width as i32, height as i32);
        surface.commit();
        self.settle(h);
        self.lock = Some((lock, surface, lock_surface));
        assert_eq!(h.wire.state.session_lock.phase(), Phase::Locking);
    }

    /// The lock client unlocks (once `locked`), or, while Locking, gives up
    /// the lock (`destroy`).
    fn unlock(&mut self, h: &mut Harness) {
        let (lock, surface, lock_surface) = self.lock.take().expect("a lock");
        if self.state.locked {
            lock.unlock_and_destroy();
        } else {
            lock.destroy();
        }
        lock_surface.destroy();
        surface.destroy();
        self.settle(h);
        assert_eq!(h.wire.state.session_lock.phase(), Phase::Unlocked);
    }

    /// The lock client dies without unlocking: its connection is shut.
    fn die(self, h: &mut Harness) {
        let fd = self.conn.backend().poll_fd().as_raw_fd();
        assert_eq!(unsafe { libc::shutdown(fd, libc::SHUT_RDWR) }, 0);
        assert!(
            h.pump_until(|h| h.wire.state.session_lock.phase() == Phase::Orphaned),
            "the lock was not orphaned: {:?}",
            h.wire.state.session_lock.phase()
        );
        drop(self);
    }

    /// Become the primary seat's input method.
    fn input_method(&mut self, h: &mut Harness) {
        let seat = self.seats().remove(0);
        let (name, _) = self.global("zwp_input_method_manager_v2");
        let manager: ZwpInputMethodManagerV2 = self.registry.bind(name, 1, &self.qh, ());
        self.input_method = Some(manager.get_input_method(&seat, &self.qh, ()));
        self.settle(h);
    }

    /// The input method asks to grab its seat's keyboard.
    fn grab_keyboard(&mut self, h: &mut Harness) {
        let method = self.input_method.as_ref().expect("an input method");
        self.grabs.push(method.grab_keyboard(&self.qh, ()));
        self.settle(h);
    }

    /// The input method commits `text` into the focused text input.
    fn commit_string(&mut self, h: &mut Harness, text: &str) {
        let method = self.input_method.as_ref().expect("an input method");
        method.commit_string(text.into());
        method.commit(0);
        self.settle(h);
    }
}

/// The server's lock surface (the first output's), if the lock has one.
fn server_lock_surface(h: &Harness) -> Option<ServerSurface> {
    h.wire
        .state
        .session_lock
        .surfaces()
        .next()
        .map(|(_, lock)| lock.wl_surface().clone())
}

/// The window's client, its window (and the server's side of it), and the
/// serial of its keyboard enter; the policy `Loop`, made at the first pass.
struct Desk {
    h: Harness,
    window: WlSurface,
    server_window: ServerSurface,
    xdg: XdgSurface,
    toplevel: XdgToplevel,
    serial: u32,
    // The Loop before its event loop: fields drop in order.
    policy: Option<(Loop, EventLoop<'static, Loop>)>,
}

fn seat(h: &Harness, which: usize) -> Seat<Engine> {
    let seats = &h.wire.state.seat;
    match which {
        PRIMARY => seats.seat.clone(),
        _ => seats.agent.clone().expect("the agent seat"),
    }
}

/// Both seats' keyboards and pointers are on the window.
fn desk() -> Desk {
    desk_with_size(64, 48)
}

fn desk_with_size(width: i32, height: i32) -> Desk {
    let mut h = Harness::new();
    h.client.bind_keyboards();
    h.client.bind_data_devices();
    h.roundtrip();
    assert_eq!(h.client.seat_count(), 2, "the primary and the agent seat");
    let (window, xdg, toplevel) = h.mapped_toplevel(width, height);
    h.focus_keyboard(&window);
    h.focus_agent_keyboard(&window);
    let serial = h
        .client
        .state
        .keyboard_enter_serial
        .expect("the window had the keyboard");
    let space = &h.wire.inner.space.state;
    let element = space.elements().next().unwrap();
    let server_window = element.toplevel().unwrap().wl_surface().clone();
    for which in [PRIMARY, AGENT] {
        let pointer = seat(&h, which).get_pointer().unwrap();
        pointer.motion(
            &mut h.wire.state,
            Some((server_window.clone(), Point::from((0.0, 0.0)))),
            &MotionEvent {
                location: Point::from((10.0, 10.0)),
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
            },
        );
        pointer.frame(&mut h.wire.state);
    }
    h.roundtrip();
    Desk {
        h,
        window,
        server_window,
        xdg,
        toplevel,
        serial,
        policy: None,
    }
}

/// A renderer-free policy `Loop` over the harness's output, as
/// `tests/idle_inhibit.rs` builds one, with viud's main-world systems (the
/// seat routing reads their slots).
fn policy_loop(h: &mut Harness) -> (Loop, EventLoop<'static, Loop>) {
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    let event_loop: EventLoop<'static, Loop> = EventLoop::try_new().unwrap();
    let kernel = Default::default();
    let worlds = world::world::manager::WorldManager::new(
        world::kind::build::base::spatial(
            world::world::manager::MAIN_WORLD,
            "main",
            // viud's main-world systems (`main.rs`).
            vec![
                Box::new(world::camera::system::base::CameraSystem),
                Box::new(world::window::system::base::WindowSystem),
                Box::new(world::surface::system::base::SurfaceSystem),
                Box::new(world::canvas::system::base::CanvasSystem),
                Box::new(world::seat::system::pointer::base::PointerSystem),
            ],
            &kernel,
        ),
        world::kind::build::base::overlay(
            world::world::manager::KERNEL,
            "kernel",
            vec![Box::new(world::surface::system::base::SurfaceSystem)],
            &kernel,
        ),
        &kernel,
    );
    let dh = h.wire.state.output.display_handle.clone();
    let inner = Orchestrator::new(
        world::environment::type_::base::Environment {
            gpu: String::new(),
            desktop_name: "testkit".into(),
        },
        false,
        Loader {
            socket_name: "testkit-lock".into(),
            display_handle: dh.clone(),
            loop_signal: event_loop.get_signal(),
        },
        kernel,
        worlds,
    );
    let mut lp = Loop::new(inner, &dh, None, event_loop.handle());
    lp.inner
        .host_space_mut()
        .state
        .map_output(&h.wire.inner.output, (0, 0));
    h.roundtrip();
    (lp, event_loop)
}

/// One production lock pass, in viud's loop order (policy-host
/// `release_keys_for_lock` and `retarget_after_given_up_lock`, then
/// `world::comp::session_lock::service`), on the harness's dispatch and comp
/// state, the policy space showing the harness's
/// windows: lock entry on the first pass of a lock (or unlock's restore), the
/// keyboards kept off client windows, the `locked` confirmation once every
/// output presented.
fn pass(d: &mut Desk) {
    on_loop(d, |lp| {
        policy_host::input::release_keys_for_lock(lp);
        policy_host::input::retarget_after_given_up_lock(lp);
        world::comp::session_lock::service(lp);
    });
}

/// `f` on the policy `Loop`, given the harness's dispatch and comp state for
/// the call, the policy space showing the harness's windows.
fn on_loop(d: &mut Desk, f: impl FnOnce(&mut Loop)) {
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    if d.policy.is_none() {
        d.policy = Some(policy_loop(&mut d.h));
    }
    let (lp, _) = d.policy.as_mut().unwrap();
    let space = &mut lp.inner.host_space_mut().state;
    for window in d.h.wire.inner.space.state.elements() {
        if !space.elements().any(|known| known == window) {
            let at = d.h.wire.inner.space.state.element_location(window).unwrap();
            space.map_element(window.clone(), at, false);
        }
    }
    space.refresh();
    std::mem::swap(&mut lp.state, &mut d.h.wire.state);
    std::mem::swap(&mut lp.inner.comp, &mut d.h.wire.inner.comp);
    f(lp);
    std::mem::swap(&mut lp.inner.comp, &mut d.h.wire.inner.comp);
    std::mem::swap(&mut lp.state, &mut d.h.wire.state);
    d.h.roundtrip();
}

/// A grabbing popup of the window on `seat`, asked for as a client does:
/// `get_popup`, `grab`, then the initial commit (a grab after the popup is
/// mapped is a protocol error).
fn grabbing_popup(d: &mut Desk, seat: usize) -> (WlSurface, XdgSurface, XdgPopup) {
    let surface = d.h.client.create_surface();
    let (xdg, popup) = d.h.client.popup(&surface, &d.xdg);
    popup.grab(d.h.client.seat(seat), d.serial);
    d.h.client.commit(&surface);
    d.h.roundtrip();
    (surface, xdg, popup)
}

/// The lock is asked for and entered by a policy pass; if `confirm`, its
/// frame presented first, so that pass confirms it (`locked`).
fn lock(d: &mut Desk, locker: &mut Peer, confirm: bool) {
    locker.lock(&mut d.h);
    if confirm {
        let output = d.h.wire.inner.output.name();
        let lock = &mut d.h.wire.state.session_lock;
        lock.mark_built(&output);
        lock.mark_presented(&output);
    }
    pass(d);
    locker.settle(&mut d.h);
    assert_eq!(locker.state.locked, confirm);
    let expected = if confirm {
        Phase::Locked
    } else {
        Phase::Locking
    };
    assert_eq!(d.h.wire.state.session_lock.phase(), expected);
}

/// One pointer edge on `surface` (where the locked hit test puts the
/// pointer: only lock surfaces take it); returns its serial.
fn button(d: &mut Desk, surface: &ServerSurface, pressed: bool) -> Serial {
    let state = &mut d.h.wire.state;
    let pointer = state.seat.seat.get_pointer().unwrap();
    pointer.motion(
        state,
        Some((surface.clone(), Point::from((0.0, 0.0)))),
        &MotionEvent {
            location: Point::from((10.0, 10.0)),
            serial: SERIAL_COUNTER.next_serial(),
            time: 0,
        },
    );
    pointer.frame(state);
    let serial = SERIAL_COUNTER.next_serial();
    pointer.button(state, &edge(serial, BTN_LEFT, pressed));
    pointer.frame(state);
    d.h.roundtrip();
    serial
}

fn edge(serial: Serial, button: u32, pressed: bool) -> ButtonEvent {
    ButtonEvent {
        serial,
        time: 0,
        button,
        state: if pressed {
            smithay::backend::input::ButtonState::Pressed
        } else {
            smithay::backend::input::ButtonState::Released
        },
    }
}

/// A click on `which` seat's pointer where it is now (no motion first).
fn click_in_place(d: &mut Desk, which: usize) {
    let pointer = seat(&d.h, which).get_pointer().unwrap();
    for pressed in [true, false] {
        let event = edge(SERIAL_COUNTER.next_serial(), BTN_RIGHT, pressed);
        pointer.button(&mut d.h.wire.state, &event);
        pointer.frame(&mut d.h.wire.state);
    }
    d.h.roundtrip();
}

fn agent_keyboard(d: &Desk) -> KeyboardHandle<Engine> {
    seat(&d.h, AGENT)
        .get_keyboard()
        .expect("the agent keyboard")
}

/// A key edge on the agent seat's keyboard, forwarded to its focus.
fn agent_key(d: &mut Desk, pressed: bool) {
    let keyboard = agent_keyboard(d);
    keyboard.input::<(), _>(
        &mut d.h.wire.state,
        smithay::input::keyboard::Keycode::new(EV_A + 8),
        if pressed {
            smithay::backend::input::KeyState::Pressed
        } else {
            smithay::backend::input::KeyState::Released
        },
        SERIAL_COUNTER.next_serial(),
        0,
        |_, _, _| FilterResult::Forward,
    );
    d.h.roundtrip();
}

/// Clear what the window's client has seen from the seats.
fn forget(d: &mut Desk) {
    let state = &mut d.h.client.state;
    state.keyboard_enter_serial = None;
    state.enter_serial = None;
    state.buttons.clear();
    state.keys.clear();
    state.popup_dones = 0;
}

/// A point over the second window ([`second_window`]).
const OTHER_AT: (f64, f64) = (210.0, 10.0);

/// A second 64 x 48 window, from another client, beside the first: the first
/// is placed at the origin, this one at x 200. Returns that client's index
/// and the server's side of the window.
fn second_window(d: &mut Desk) -> (usize, ServerSurface) {
    let other = d.h.add_client();
    let client = &mut d.h.extra_clients[other];
    let surface = client.create_surface();
    let (_xdg, _toplevel) = client.toplevel(&surface);
    client.commit(&surface);
    d.h.roundtrip_client(other);
    d.h.extra_clients[other].attach(&surface, 64, 48);
    d.h.roundtrip_client(other);
    d.h.tick_frame();
    let space = &mut d.h.wire.inner.space.state;
    let elements: Vec<_> = space.elements().cloned().collect();
    let mut server_other = None;
    for element in elements {
        let surface = element.toplevel().unwrap().wl_surface().clone();
        let at = if surface == d.server_window {
            (0, 0)
        } else {
            server_other = Some(surface);
            (200, 0)
        };
        space.map_element(element, at, false);
    }
    space.refresh();
    d.h.roundtrip();
    (other, server_other.expect("the second window"))
}

/// The main pointer moved to `at` by smithay's own call, its focus `focus`
/// (origin 0, 0), as the locked routing would leave it.
fn move_pointer(d: &mut Desk, focus: Option<ServerSurface>, at: (f64, f64)) {
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    pointer.motion(
        &mut d.h.wire.state,
        focus.map(|surface| (surface, Point::from((0.0, 0.0)))),
        &MotionEvent {
            location: Point::from(at),
            serial: SERIAL_COUNTER.next_serial(),
            time: 0,
        },
    );
    pointer.frame(&mut d.h.wire.state);
    d.h.roundtrip();
}

/// `which` seats' keyboards and pointers put on the window by smithay's own
/// calls, past viud's focus hook (as a path that skipped it would).
fn stray_focus(d: &mut Desk, which: &[usize]) {
    for &which in which {
        let seat = seat(&d.h, which);
        let window = d.server_window.clone();
        let serial = SERIAL_COUNTER.next_serial();
        let keyboard = seat.get_keyboard().unwrap();
        keyboard.set_focus(&mut d.h.wire.state, Some(window.clone()), serial);
        let pointer = seat.get_pointer().unwrap();
        pointer.motion(
            &mut d.h.wire.state,
            Some((window, Point::from((0.0, 0.0)))),
            &MotionEvent {
                location: Point::from((10.0, 10.0)),
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
            },
        );
        pointer.frame(&mut d.h.wire.state);
    }
    d.h.roundtrip();
}

/// A key on both seats and a click on the agent seat through viud's own
/// routing, bindings included (seat `inject::key_on` / `button_on`: where
/// the backends and an admitted `comp.input` deliver), with no lock pass.
/// Returns the keys and buttons the window's client got from them.
fn routed_input(d: &mut Desk) -> (Vec<(u32, bool)>, usize) {
    use surfaces::SeatKind;
    forget(d);
    let key = smithay::input::keyboard::Keycode::new(EV_A + 8);
    on_loop(d, |lp| {
        for kind in [SeatKind::Human, SeatKind::Agent] {
            for pressed in [true, false] {
                ::seat::inject::key_on(lp, kind, key, pressed, 0);
            }
        }
        for pressed in [true, false] {
            ::seat::inject::button_on(lp, SeatKind::Agent, BTN_LEFT, pressed, 0);
        }
    });
    let client = &d.h.client.state;
    (client.keys.clone(), client.buttons.len())
}

/// Under the lock viud swallows the user keys. That is a taken press with Alt
/// down, but the lock surface gets no leave and enter for it: it could clear
/// its password field (`Dispatch::press_taken`).
#[test]
fn a_chord_taken_under_the_lock_sends_the_lock_surface_no_leave() {
    const EV_RALT: u32 = 100;
    const EV_RIGHT: u32 = 106;
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    lock(&mut d, &mut locker, true);
    let enters = locker.state.keyboard_enters;
    locker.state.keys.clear();
    for (key, pressed) in [
        (EV_RALT, true),
        (EV_RIGHT, true),
        (EV_RIGHT, false),
        (EV_RALT, false),
    ] {
        on_loop(&mut d, |lp| {
            ::seat::inject::key(lp, (key + 8).into(), pressed, 0);
        });
    }
    locker.settle(&mut d.h);
    assert_eq!(locker.state.keys, [(EV_RALT, true), (EV_RALT, false)]);
    assert_eq!(locker.state.keyboard_enters, enters);
}

/// A wheel step on the main seat where its pointer rests, through viud's
/// own routing (seat `inject::scroll`), with no lock pass.
fn routed_scroll(d: &mut Desk) {
    on_loop(d, |lp| {
        let scroll = ::seat::inject::Scroll {
            time: 0,
            horizontal: None,
            vertical: Some(15.0),
            v120: (None, Some(120)),
            source: smithay::backend::input::AxisSource::Wheel,
        };
        ::seat::inject::scroll(lp, scroll);
    });
}

/// A left click on the main seat where its pointer rests, through viud's own
/// routing (seat `inject::button_on`), with no lock pass.
fn routed_click(d: &mut Desk) {
    on_loop(d, |lp| {
        for pressed in [true, false] {
            ::seat::inject::button_on(lp, surfaces::SeatKind::Human, BTN_LEFT, pressed, 0);
        }
    });
}

/// A two-finger touchpad pinch (begin, end) on the main seat where its
/// pointer rests, through viud's own routing (seat `pointer::input::pinch`,
/// as the gesture delegate calls it), with no lock pass.
fn routed_pinch(d: &mut Desk) {
    routed_pinch_phases(d, &["begin", "end"]);
}

/// The named phases of a two-finger pinch (`begin`, `update`, `end`), in
/// order, as [`routed_pinch`] routes them.
fn routed_pinch_phases(d: &mut Desk, phases: &[&str]) {
    use ::seat::pointer::input::pinch;
    use ::seat::pointer::input::touch::backend::{PinchEvent, TouchEmu};
    let event = PinchEvent {
        time: 0,
        fingers: 2,
        scale: 1.5,
        dx: 1.0,
        dy: 1.0,
        cancelled: false,
    };
    on_loop(d, |lp| {
        for phase in phases {
            match *phase {
                "begin" => pinch::begin::<TouchEmu>(&event, lp),
                "update" => pinch::update::<TouchEmu>(&event, lp),
                _ => pinch::end::<TouchEmu>(&event, lp),
            }
        }
    });
}

/// One `comp.input` op on the agent seat, as the Bus delivers it
/// (policy-host `input::input`), with no lock pass.
fn agent_op(d: &mut Desk, op: InputOp) -> ControlReply {
    let mut reply = None;
    on_loop(d, |lp| {
        let op = InputOp::OnSeat {
            seat: surfaces::SeatKind::Agent,
            op: Box::new(op),
        };
        reply = Some(policy_host::input::input(lp, &op));
    });
    reply.expect("the op ran")
}

/// A lock accepted with the pointer on the first window, the pointer moved
/// over the second while Locking, then the lock given up: no pass yet.
/// Returns the second window's client index, its server side and the lock
/// client.
fn given_up_over_the_second_window(d: &mut Desk) -> (usize, ServerSurface, Peer) {
    let (other, server_other) = second_window(d);
    let mut locker = Peer::connect(d);
    locker.lock(&mut d.h);
    move_pointer(d, None, OTHER_AT);
    locker.unlock(&mut d.h);
    assert!(d.h.wire.state.session_lock.retarget_owed());
    (other, server_other, locker)
}

/// A main-seat motion through viud's own motion routing (seat
/// `native_motion::dispatch_on`, where the backends' motion lands) to `at`:
/// with `delta`, a relative motion too; `constrained`, as under a
/// pointer-lock constraint (no motion, relative only); `named`, a target the
/// caller names (`None` for the hit test).
fn routed_motion(
    d: &mut Desk,
    at: (f64, f64),
    delta: Option<(f64, f64)>,
    constrained: bool,
    named: Option<Option<ServerSurface>>,
) {
    use ::seat::pointer::input::native_motion::dispatch::dispatch_on;
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    let delta = delta.map(|(x, y)| (Point::from((x, y)), Point::from((x, y))));
    let named = named.map(|focus| focus.map(|surface| (surface, Point::from((0.0, 0.0)))));
    on_loop(d, |lp| {
        dispatch_on(
            lp,
            0,
            None,
            pointer,
            Point::from(at),
            delta,
            constrained,
            surfaces::SeatKind::Human,
            named,
        );
    });
}

/// One touch-screen point, through viud's touch routing (seat
/// `touch::client`, the locked hit test included), then a frame.
fn routed_touch_down(d: &mut Desk, id: i32, at: (f64, f64)) {
    use ::seat::pointer::input::touch::client;
    on_loop(d, |lp| {
        client::down(lp, id, Point::from(at), 0);
        client::frame(lp);
    });
}

/// A touchpad backend with swipe and hold gestures (the seat crate's own
/// synthetic backends carry neither); every other event is smithay's
/// uninhabited `UnusedEvent`.
mod swipe_pad {
    use ::seat::pointer::input::touch::backend::EmuDevice;
    use smithay::backend::input::{
        Event, GestureBeginEvent, GestureEndEvent, GestureHoldBeginEvent, GestureHoldEndEvent,
        GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, InputBackend,
        UnusedEvent,
    };

    pub enum SwipePad {}

    pub struct Gesture;

    impl Event<SwipePad> for Gesture {
        fn time(&self) -> u64 {
            0
        }
        fn device(&self) -> EmuDevice {
            EmuDevice
        }
    }
    impl GestureBeginEvent<SwipePad> for Gesture {
        fn fingers(&self) -> u32 {
            3
        }
    }
    impl GestureEndEvent<SwipePad> for Gesture {
        fn cancelled(&self) -> bool {
            false
        }
    }
    impl GestureSwipeBeginEvent<SwipePad> for Gesture {}
    impl GestureSwipeUpdateEvent<SwipePad> for Gesture {
        fn delta_x(&self) -> f64 {
            4.0
        }
        fn delta_y(&self) -> f64 {
            0.0
        }
    }
    impl GestureSwipeEndEvent<SwipePad> for Gesture {}
    impl GestureHoldBeginEvent<SwipePad> for Gesture {}
    impl GestureHoldEndEvent<SwipePad> for Gesture {}

    impl InputBackend for SwipePad {
        type Device = EmuDevice;
        type KeyboardKeyEvent = UnusedEvent;
        type PointerAxisEvent = UnusedEvent;
        type PointerButtonEvent = UnusedEvent;
        type PointerMotionEvent = UnusedEvent;
        type PointerMotionAbsoluteEvent = UnusedEvent;
        type GestureSwipeBeginEvent = Gesture;
        type GestureSwipeUpdateEvent = Gesture;
        type GestureSwipeEndEvent = Gesture;
        type GesturePinchBeginEvent = UnusedEvent;
        type GesturePinchUpdateEvent = UnusedEvent;
        type GesturePinchEndEvent = UnusedEvent;
        type GestureHoldBeginEvent = Gesture;
        type GestureHoldEndEvent = Gesture;
        type TouchDownEvent = UnusedEvent;
        type TouchUpEvent = UnusedEvent;
        type TouchMotionEvent = UnusedEvent;
        type TouchCancelEvent = UnusedEvent;
        type TouchFrameEvent = UnusedEvent;
        type TabletToolAxisEvent = UnusedEvent;
        type TabletToolProximityEvent = UnusedEvent;
        type TabletToolTipEvent = UnusedEvent;
        type TabletToolButtonEvent = UnusedEvent;
        type SwitchToggleEvent = UnusedEvent;
        type SpecialEvent = ();
    }
}

/// Every lock rule the seats break now: a seat, popup or input-method grab
/// is in force; an input method is not suspended; the main keyboard or its
/// text input is on a surface other than `lock_surface`; the agent keyboard,
/// text input or pointer, or the main pointer, is on a client window.
fn seat_rules(d: &Desk, lock_surface: Option<ServerSurface>) -> Vec<String> {
    let mut broken = Vec::new();
    let state = &d.h.wire.state;
    let primary = seat(&d.h, PRIMARY);
    let agent = seat(&d.h, AGENT);
    let focus = primary.get_keyboard().unwrap().current_focus();
    if focus != lock_surface {
        broken.push(format!(
            "the keyboard is on {focus:?}, not the lock surface {lock_surface:?}"
        ));
    }
    if primary.text_input().focus() != lock_surface {
        broken.push(format!(
            "text input is on {:?}, not the lock surface",
            primary.text_input().focus()
        ));
    }
    if let Some(focus) = agent.get_keyboard().unwrap().current_focus() {
        broken.push(format!("the agent keyboard is on {focus:?}"));
    }
    if let Some(focus) = agent.text_input().focus() {
        broken.push(format!("agent text input is on {focus:?}"));
    }
    for (name, seat) in [("primary", &primary), ("agent", &agent)] {
        if let Some(focus) = seat.get_pointer().and_then(|p| p.current_focus())
            && !state.session_lock.owns(&focus)
        {
            broken.push(format!("the {name} pointer is on {focus:?}"));
        }
        if seat.get_keyboard().is_some_and(|k| k.is_grabbed()) {
            broken.push(format!("a keyboard grab is in force on the {name} seat"));
        }
        if seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
            broken.push(format!("a pointer grab is in force on the {name} seat"));
        }
        if seat.input_method().keyboard_grabbed() {
            broken.push(format!("an input method holds the {name} keyboard"));
        }
        if !seat.input_method().is_suspended() {
            broken.push(format!("the {name} seat's input method is not suspended"));
        }
    }
    if state.popup_grab.is_some() || state.agent_popup_grab.is_some() {
        broken.push("a popup grab is kept".into());
    }
    broken
}

/// Keys and clicks on both seats, then what the window's client got that it
/// must not have: a keyboard enter, pointer input, a key, or a `popup_done`
/// count outside `popup_dones` (all since [`forget`]).
fn input_rules(d: &mut Desk, popup_dones: std::ops::RangeInclusive<u64>) -> Vec<String> {
    let mut broken = Vec::new();
    d.h.key(EV_A + 8, true, true);
    d.h.key(EV_A + 8, false, true);
    agent_key(d, true);
    agent_key(d, false);
    click_in_place(d, PRIMARY);
    click_in_place(d, AGENT);
    let client = &d.h.client.state;
    if let Some(serial) = client.keyboard_enter_serial {
        broken.push(format!(
            "the window's client got a keyboard enter (serial {serial})"
        ));
    }
    if !client.keys.is_empty() {
        broken.push(format!(
            "the window's client received keys typed while locked: {:?}",
            client.keys
        ));
    }
    if client.enter_serial.is_some() || !client.buttons.is_empty() {
        broken.push(format!(
            "the window's client got pointer input: enter {:?}, buttons {:?}",
            client.enter_serial, client.buttons
        ));
    }
    if !popup_dones.contains(&client.popup_dones) {
        broken.push(format!(
            "the window's client got {} popup_done, not {popup_dones:?}",
            client.popup_dones
        ));
    }
    broken
}

/// Every lock rule broken since [`forget`], after one more policy pass: the
/// seat rules, the input rules, and the lock surface missed the main seat's
/// key.
fn broken_rules(
    d: &mut Desk,
    locker: Option<&mut Peer>,
    popup_dones: std::ops::RangeInclusive<u64>,
) -> Vec<String> {
    pass(d);
    let mut broken = seat_rules(d, server_lock_surface(&d.h));
    let keys_before = locker.as_ref().map_or(0, |locker| locker.state.keys.len());
    broken.extend(input_rules(d, popup_dones));
    if let Some(locker) = locker {
        locker.settle(&mut d.h);
        let keys = &locker.state.keys[keys_before..];
        if keys != [(EV_A, true), (EV_A, false)] {
            broken.push(format!("the lock surface got keys {keys:?}"));
        }
    }
    broken
}

fn assert_kept(phase: &str, broken: Vec<String>) {
    assert!(
        broken.is_empty(),
        "{phase}: the lock rules broke:\n{}",
        broken.join("\n")
    );
}

#[test]
fn input_from_the_lock_request_on_reaches_no_client_before_any_pass() {
    let mut d = desk();
    let mut method = Peer::connect(&mut d);
    method.input_method(&mut d.h);
    method.grab_keyboard(&mut d.h);
    assert!(seat(&d.h, PRIMARY).input_method().keyboard_grabbed());
    let mut locker = Peer::connect(&mut d);
    forget(&mut d);
    method.state.grabbed_keys.clear();
    // The request is accepted (Locking); no policy pass runs before the input.
    locker.lock(&mut d.h);
    let mut broken = seat_rules(&d, None);
    broken.extend(input_rules(&mut d, 0..=0));
    method.settle(&mut d.h);
    if !method.state.grabbed_keys.is_empty() {
        broken.push(format!(
            "the input method got keys typed while locking: {:?}",
            method.state.grabbed_keys
        ));
    }
    assert_kept("before the first pass", broken);
}

#[test]
fn a_popup_cannot_take_the_keyboard_or_pointer_while_the_session_is_locked() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    lock(&mut d, &mut locker, true);
    assert_eq!(locker.state.keyboard_enters, 1);
    forget(&mut d);

    // A popup asking for the primary seat, with a serial from before the lock.
    let _popup = grabbing_popup(&mut d, PRIMARY);
    let mut broken = broken_rules(&mut d, Some(&mut locker), 1..=1);

    // A click on the lock surface reaches it.
    let lock_surface = server_lock_surface(&d.h).unwrap();
    button(&mut d, &lock_surface, true);
    button(&mut d, &lock_surface, false);
    locker.settle(&mut d.h);
    let client = &d.h.client.state;
    if client.enter_serial.is_some() || !client.buttons.is_empty() {
        broken.push(format!(
            "the window's client got the click: enter {:?}, buttons {:?}",
            client.enter_serial, client.buttons
        ));
    }
    if locker.state.buttons != [(BTN_LEFT, true), (BTN_LEFT, false)] {
        broken.push(format!(
            "the lock surface got buttons {:?}",
            locker.state.buttons
        ));
    }
    assert_kept("locked", broken);
}

#[test]
fn a_popup_on_the_agent_seat_is_refused_while_the_session_is_locked() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    lock(&mut d, &mut locker, true);
    forget(&mut d);
    let _popup = grabbing_popup(&mut d, AGENT);
    let broken = broken_rules(&mut d, Some(&mut locker), 1..=1);
    assert_kept("locked, agent seat", broken);
}

#[test]
fn a_popup_is_refused_while_the_lock_waits_for_its_confirmation() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    lock(&mut d, &mut locker, false);
    forget(&mut d);
    let _popup = grabbing_popup(&mut d, PRIMARY);
    let broken = broken_rules(&mut d, Some(&mut locker), 1..=1);
    assert_kept("locking", broken);
}

#[test]
fn a_popup_is_refused_after_the_lock_client_dies() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    lock(&mut d, &mut locker, true);
    locker.die(&mut d.h);
    assert!(server_lock_surface(&d.h).is_none());
    forget(&mut d);
    let _popup = grabbing_popup(&mut d, PRIMARY);
    let broken = broken_rules(&mut d, None, 1..=1);
    assert_kept("orphaned", broken);
}

#[test]
fn grabs_and_focus_from_before_the_lock_end_when_it_begins_on_both_seats() {
    let mut d = desk();
    let _primary = grabbing_popup(&mut d, PRIMARY);
    let _agent = grabbing_popup(&mut d, AGENT);
    {
        let state = &d.h.wire.state;
        assert!(state.popup_grab.is_some() && state.agent_popup_grab.is_some());
        assert!(state.seat.seat.get_keyboard().unwrap().is_grabbed());
        assert!(agent_keyboard(&d).is_grabbed());
    }
    let mut locker = Peer::connect(&mut d);
    forget(&mut d);
    lock(&mut d, &mut locker, true);
    // Each popup grab ends when the lock is accepted (`popup_done` to its
    // popup), and lock entry dismisses every popup by root again; a second
    // `popup_done` for one popup is harmless to clients, so 2 to 4 are
    // accepted for the two.
    let broken = broken_rules(&mut d, Some(&mut locker), 2..=4);
    assert_kept("grabs from before the lock", broken);
}

#[test]
fn a_later_focus_on_either_seat_does_not_stick_while_locked() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    // Unlocked, viud's routing delivers to the window (the positive control).
    let (keys, buttons) = routed_input(&mut d);
    assert_eq!(keys.len(), 4, "both seats' keys reach the window: {keys:?}");
    assert_eq!(buttons, 2, "the agent's click reaches the window");
    lock(&mut d, &mut locker, true);
    // Through viud's focus hook: refused at once, on both seats.
    let lock_surface = server_lock_surface(&d.h);
    for which in [PRIMARY, AGENT] {
        let keyboard = seat(&d.h, which).get_keyboard().unwrap();
        let window = Some(d.server_window.clone());
        let serial = SERIAL_COUNTER.next_serial();
        d.h.wire.state.focus_keyboard(&keyboard, window, serial);
    }
    d.h.roundtrip();
    let mut broken = seat_rules(&d, lock_surface);
    // Around the hook (smithay's own focus call), the next pass takes the
    // agent seat's keyboard and pointer back off the window.
    stray_focus(&mut d, &[AGENT]);
    forget(&mut d);
    broken.extend(broken_rules(&mut d, Some(&mut locker), 0..=0));
    // Around the hook again, on both seats, and input routed before any
    // pass: nothing reaches the window. A key whose seat keyboard is not on
    // a lock surface goes nowhere at the bindings (world `bindings::key_on`,
    // `unheld`); the agent's click is kept off it at delivery
    // (`keep_seat_off_clients`), which takes the agent seat off the window.
    // (`forget` drops only the enters the stray focus sent.)
    stray_focus(&mut d, &[PRIMARY, AGENT]);
    let (keys, buttons) = routed_input(&mut d);
    if !keys.is_empty() || buttons != 0 {
        broken.push(format!(
            "routed input reached the window: keys {keys:?}, {buttons} button(s)"
        ));
    }
    let agent = seat(&d.h, AGENT);
    let keyboard = agent.get_keyboard().unwrap().current_focus();
    let pointer = agent.get_pointer().unwrap().current_focus();
    let lock = &d.h.wire.state.session_lock;
    for focus in [keyboard, pointer].into_iter().flatten() {
        if !lock.owns(&focus) {
            broken.push(format!("after routed input the agent seat is on {focus:?}"));
        }
    }
    assert_kept("a later focus", broken);
}

#[test]
fn an_input_method_release_cannot_take_the_next_panel_click() {
    release_under_input_method(ReturnTo::Window);
}

#[test]
fn an_input_method_grab_cannot_leave_a_menu_pointing_at_a_closed_panel() {
    release_under_input_method(ReturnTo::Menu);
}

#[derive(Clone, Copy, PartialEq)]
enum ReturnTo {
    Window,
    Menu,
    LateMenu,
    CloseUnderGrab,
    ReleaseBeforeMenu,
    Same,
    Button,
    Key,
    Twice,
    Sibling,
    KeyOnly,
}

#[test]
fn input_method_menu_hold_after_release_forgets_the_opener() {
    release_under_input_method(ReturnTo::LateMenu);
}

#[test]
fn input_method_menu_destroyed_before_ungrab_restores_window() {
    release_under_input_method(ReturnTo::CloseUnderGrab);
}

#[test]
fn input_method_release_before_menu_focus_restores_window() {
    release_under_input_method(ReturnTo::ReleaseBeforeMenu);
}

#[test]
fn input_method_click_while_focused_reopens_the_panel() {
    release_under_input_method(ReturnTo::Same);
}

#[test]
fn input_method_click_then_button_before_service() {
    release_under_input_method(ReturnTo::Button);
}

#[test]
fn input_method_click_then_key_before_service() {
    release_under_input_method(ReturnTo::Key);
}

#[test]
fn input_method_two_enters_count_one_press() {
    release_under_input_method(ReturnTo::Twice);
}

#[test]
fn input_method_sibling_press_reopens_the_launcher() {
    release_under_input_method(ReturnTo::Sibling);
}

#[test]
fn input_method_key_alone_does_not_reopen_the_panel() {
    release_under_input_method(ReturnTo::KeyOnly);
}

fn panel_click(lp: &mut Loop, x: f64) {
    let pointer = lp.state.seat.seat.get_pointer().unwrap();
    pointer.motion(
        &mut lp.state,
        None,
        &MotionEvent {
            location: (x, 15.0).into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: 0,
        },
    );
    pointer.frame(&mut lp.state);
    policy_host::input::try_retarget_pointer(lp);
    for pressed in [true, false] {
        ::seat::inject::button(lp, BTN_LEFT, pressed, 0);
    }
}

fn release_under_input_method(order: ReturnTo) {
    use ReturnTo::*;
    use comp_model::observation::PanelRequest;
    use policy_host::panel;
    use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
        Anchor, KeyboardInteractivity,
    };

    let mut d = desk();
    let mut method = Peer::connect(&mut d);
    let layer = |h: &mut Harness, name: &str| {
        let surface = h.client.create_surface();
        let role = h.client.layer(&surface, name);
        role.set_anchor(Anchor::Top | Anchor::Left);
        if name == "bar" {
            role.set_margin(0, 0, 0, 120);
        }
        role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        h.client.commit(&surface);
        h.roundtrip();
        h.client.attach(&surface, 100, 30);
        h.roundtrip();
        (surface, role)
    };
    let (surface, _role) = layer(&mut d.h, "launcher");
    let bar = (order == Sibling).then(|| layer(&mut d.h, "bar"));
    let id = d.h.record(&d.h.handle_of(&surface)).unwrap().id();
    let window_id =
        d.h.record(&d.h.handle_of(&d.window))
            .unwrap()
            .uuid()
            .unwrap();
    let output = d.h.wire.inner.output.name();
    let request = |lp: &mut Loop, verb, extra: Value| {
        let mut args = json!({"output":output,"edge":"left","surface":"launcher"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let mut op = PanelRequest::parse(verb, &args).unwrap();
        op.sender = "shell".into();
        op.sender_connection = Some("connection".into());
        let reply = panel::request(lp, &op).wire_json();
        assert_eq!(reply["accepted"], true, "{reply}");
    };
    on_loop(&mut d, |lp| {
        world::camera::pin::pin(&mut lp.inner);
        lp.inner.raise_drawable(window_id);
        request(lp, "comp.panel.mode", json!({"mode":"hidden"}));
        if bar.is_some() {
            request(
                lp,
                "comp.panel.mode",
                json!({"surface":"bar","edge":"bottom","mode":"docked"}),
            );
            panel_click(lp, 140.0);
            request(lp, "comp.panel.focus", json!({"acquire":true}));
            assert!(lp.inner.comp.panels.sibling_grants.contains_key(&id));
        }
    });
    if bar.is_none() {
        d.h.focus_keyboard(&surface);
    }
    on_loop(&mut d, |lp| {
        panel::service(lp, Instant::now());
        assert!(lp.inner.comp.panels.keyboard_returns.contains_key(&id));
    });
    let hold = |lp: &mut Loop| {
        request(
            lp,
            "comp.panel.hold",
            json!({"surface":"menu","holder":"popup","acquire":true}),
        );
    };
    let has_menu = matches!(order, Menu | LateMenu | CloseUnderGrab | ReleaseBeforeMenu);
    let mut menu = has_menu.then(|| {
        let (popup, role) = layer(&mut d.h, "menu");
        let menu = d.h.record(&d.h.handle_of(&popup)).unwrap().id();
        if order != LateMenu {
            on_loop(&mut d, hold);
        }
        if order == ReleaseBeforeMenu {
            return (popup, role, menu);
        }
        d.h.focus_keyboard(&popup);
        on_loop(&mut d, |lp| {
            panel::service(lp, Instant::now());
            let panels = &lp.inner.comp.panels;
            if order != LateMenu {
                assert_eq!(panels.popup_restores[&menu.0].prior, Some(id.0));
            }
            assert!(!panels.keyboard_returns.contains_key(&id));
        });
        (popup, role, menu)
    });
    method.input_method(&mut d.h);
    method.grab_keyboard(&mut d.h);
    let window = d.server_window.clone();
    on_loop(&mut d, |lp| {
        let keyboard = lp.state.seat.seat.get_keyboard().unwrap();
        assert!(lp.state.seat.seat.input_method().keyboard_grabbed());
        let launcher = keyboard.current_focus();
        if matches!(order, Window | Key | Button | Twice) {
            lp.state.focus_keyboard(
                &keyboard,
                Some(window.clone()),
                SERIAL_COUNTER.next_serial(),
            );
            assert_eq!(keyboard.current_focus(), Some(window.clone()));
            assert!(lp.inner.comp.panels.keyboard_returns.contains_key(&id));
        }
        request(lp, "comp.panel.focus", json!({"acquire":false}));
        assert!(lp.inner.comp.panels.released_returns.contains_key(&id));
        if order == LateMenu {
            hold(lp);
        } else if order == Twice {
            lp.state
                .focus_keyboard_guarded(&keyboard, launcher, SERIAL_COUNTER.next_serial());
            lp.state
                .focus_keyboard_guarded(&keyboard, None, SERIAL_COUNTER.next_serial());
            panel_click(lp, 20.0);
        } else if matches!(order, Same | Button | Key | Sibling) {
            panel_click(lp, if order == Sibling { 140.0 } else { 20.0 });
            if order == Button {
                panel_click(lp, 20.0);
            }
        }
    });
    if order == CloseUnderGrab {
        let (popup, role, _) = menu.take().unwrap();
        role.destroy();
        popup.destroy();
        d.h.roundtrip();
        on_loop(&mut d, |lp| {
            assert!(lp.state.seat.seat.input_method().keyboard_grabbed());
            panel::service(lp, Instant::now());
        });
    } else if order == ReleaseBeforeMenu {
        let (popup, _, menu) = menu.as_ref().unwrap();
        d.h.focus_keyboard(popup);
        on_loop(&mut d, |lp| {
            assert!(lp.state.seat.seat.input_method().keyboard_grabbed());
            panel::service(lp, Instant::now());
            let panels = &lp.inner.comp.panels;
            assert_eq!(panels.popup_restores[&menu.0].prior, Some(id.0));
            assert!(panels.released_returns.contains_key(&id));
        });
    }
    method.grabs.pop().unwrap().release();
    method.settle(&mut d.h);
    on_loop(&mut d, |lp| {
        if matches!(order, Key | KeyOnly) {
            for pressed in [true, false] {
                ::seat::inject::key(lp, (EV_A + 8).into(), pressed, 0);
            }
        }
        panel::service(lp, Instant::now());
        let panels = &lp.inner.comp.panels;
        assert!(!panels.released_returns.contains_key(&id));
        if matches!(order, Window | Menu | KeyOnly) {
            assert!(!panels.keyboard_returns.contains_key(&id));
        }
        if order == KeyOnly {
            let focus = lp.state.seat.seat.get_keyboard().unwrap().current_focus();
            assert_eq!(focus, Some(window.clone()));
        }
        if order == Twice {
            assert_eq!(panels.keyboard_openings[&id], 1);
        }
        if order == Sibling {
            assert!(!panels.sibling_grants.contains_key(&id));
            request(lp, "comp.panel.focus", json!({"acquire":true}));
        }
        if let Some((_, _, menu)) = &menu
            && order != ReleaseBeforeMenu
        {
            assert_eq!(lp.inner.comp.panels.popup_restores[&menu.0].prior, None);
        }
    });
    if order == KeyOnly {
        return;
    }
    if let Some((popup, role, _)) = menu {
        role.destroy();
        popup.destroy();
        d.h.roundtrip();
    }
    if has_menu {
        on_loop(&mut d, |lp| {
            panel::service(lp, Instant::now());
            let focus = lp.state.seat.seat.get_keyboard().unwrap().current_focus();
            assert_eq!(focus, Some(window));
        });
        d.h.key(EV_A + 8, true, false);
        d.h.key(EV_A + 8, false, false);
        assert_eq!(d.h.client.state.keys, [(EV_A, true), (EV_A, false)]);
    }
    d.h.client.state.keys.clear();
    on_loop(&mut d, |lp| {
        if has_menu || order == Window {
            panel_click(lp, 20.0);
        }
        panel::service(lp, Instant::now());
        let focus = lp.state.seat.seat.get_keyboard().unwrap().current_focus();
        assert_eq!(
            focus.and_then(|s| lp.inner.comp.id_for_surface(&s)),
            Some(id)
        );
    });
    d.h.key(EV_A + 8, true, false);
    d.h.key(EV_A + 8, false, false);
    assert_eq!(d.h.client.state.keys, [(EV_A, true), (EV_A, false)]);
}

#[test]
fn map_focus_guard_blocks_the_window_menu_and_exempts_the_input_method() {
    use ::seat::pointer::input::hover::focus_guarded;
    use smithay::input::keyboard::{ModifiersState, keysyms::KEY_space};

    let mut d = desk();
    let mut method = Peer::connect(&mut d);
    method.input_method(&mut d.h);
    method.grab_keyboard(&mut d.h);
    on_loop(&mut d, |lp| {
        let primary = &lp.state.seat.seat;
        assert!(primary.get_keyboard().unwrap().is_grabbed());
        assert!(primary.input_method().keyboard_grabbed());
        assert!(!focus_guarded(lp), "input method must permit map focus");
    });

    method.grabs.pop().unwrap().release();
    method.settle(&mut d.h);
    on_loop(&mut d, |lp| {
        assert!(!focus_guarded(lp), "the keyboard is ungrabbed");
        lp.inner.comp.bindings.ensure("nested");
        let alt = ModifiersState {
            alt: true,
            ..Default::default()
        };
        assert!(world::comp::bindings::key(
            lp,
            65,
            true,
            Some(KEY_space),
            &alt
        ));
        let primary = &lp.state.seat.seat;
        assert!(primary.get_keyboard().unwrap().is_grabbed());
        assert!(!primary.get_pointer().unwrap().is_grabbed());
        assert!(!primary.input_method().keyboard_grabbed());
        assert!(focus_guarded(lp), "window menu must block map focus");
    });
}

#[test]
fn an_input_method_is_suspended_while_the_session_is_locked() {
    let mut d = desk();
    let mut method = Peer::connect(&mut d);
    method.input_method(&mut d.h);
    // Unlocked, the grab is installed and gets the keys (the positive control).
    method.grab_keyboard(&mut d.h);
    assert!(seat(&d.h, PRIMARY).input_method().keyboard_grabbed());
    d.h.key(EV_A + 8, true, false);
    d.h.key(EV_A + 8, false, false);
    method.settle(&mut d.h);
    assert_eq!(method.state.grabbed_keys, vec![EV_A, EV_A]);

    // The lock client has a text field: it enables text input with its text
    // when its surface gets the keyboard.
    let mut locker = Peer::connect(&mut d);
    locker.text_input(&mut d.h);
    forget(&mut d);
    lock(&mut d, &mut locker, true);
    method.grab_keyboard(&mut d.h);
    method.state.grabbed_keys.clear();
    method.state.activations = 0;
    let mut broken = broken_rules(&mut d, Some(&mut locker), 0..=0);
    method.commit_string(&mut d.h, "injected");
    locker.settle(&mut d.h);
    if !method.state.grabbed_keys.is_empty() {
        broken.push(format!(
            "the input method got keys typed while locked: {:?}",
            method.state.grabbed_keys
        ));
    }
    if method.state.activations != 0 || !method.state.surrounding.is_empty() {
        broken.push(format!(
            "the input method was activated {} time(s) and told {:?}",
            method.state.activations, method.state.surrounding
        ));
    }
    if !locker.state.committed.is_empty() {
        broken.push(format!(
            "the input method committed {:?} into the lock",
            locker.state.committed
        ));
    }
    // Releasing its grab objects (one refused) leaves the seats alone.
    for grab in method.grabs.drain(..) {
        grab.release();
    }
    method.settle(&mut d.h);
    broken.extend(broken_rules(&mut d, Some(&mut locker), 0..=0));
    assert_kept("input method", broken);
}

#[test]
fn an_input_method_that_grabs_again_after_unlock_keeps_its_new_grab() {
    let mut d = desk();
    let mut method = Peer::connect(&mut d);
    method.input_method(&mut d.h);
    method.grab_keyboard(&mut d.h);
    let mut locker = Peer::connect(&mut d);
    lock(&mut d, &mut locker, true);
    assert!(!seat(&d.h, PRIMARY).input_method().keyboard_grabbed());

    locker.unlock(&mut d.h);
    pass(&mut d);
    let primary = seat(&d.h, PRIMARY);
    assert_eq!(
        primary.get_keyboard().unwrap().current_focus(),
        Some(d.server_window.clone()),
        "unlock gives the keyboard back to the window"
    );
    assert!(!primary.input_method().is_suspended());

    // Grab B, then destroy grab A (from before the lock): B keeps the keys.
    method.grab_keyboard(&mut d.h);
    let old = method.grabs.remove(0);
    old.release();
    method.settle(&mut d.h);
    method.state.grabbed_keys.clear();
    d.h.key(EV_A + 8, true, false);
    d.h.key(EV_A + 8, false, false);
    method.settle(&mut d.h);
    assert!(primary.input_method().keyboard_grabbed());
    assert_eq!(method.state.grabbed_keys, vec![EV_A, EV_A]);
}

#[test]
fn a_lock_given_up_before_any_pass_gives_the_keyboard_back_and_the_pointer_what_is_under_it() {
    let mut d = desk();
    let (other, server_other) = second_window(&mut d);
    let mut locker = Peer::connect(&mut d);
    locker.lock(&mut d.h);
    let primary = seat(&d.h, PRIMARY);
    assert!(primary.get_keyboard().unwrap().current_focus().is_none());
    assert!(primary.get_pointer().unwrap().current_focus().is_none());
    // While Locking the pointer moves over the other window (the locked
    // routing gives it no focus).
    move_pointer(&mut d, None, OTHER_AT);
    locker.unlock(&mut d.h);
    assert_eq!(
        primary.get_keyboard().unwrap().current_focus(),
        Some(d.server_window.clone()),
        "the keyboard is back at once"
    );
    assert!(!primary.input_method().is_suspended());
    // The policy's pass after the abort (viud runs it after every dispatch)
    // puts the pointer on what is under it now: the other window.
    pass(&mut d);
    assert_eq!(
        primary.get_pointer().unwrap().current_focus(),
        Some(server_other),
        "the pointer is on what is under it"
    );
    // A click where the pointer rests reaches that window, and only it.
    forget(&mut d);
    d.h.extra_clients[other].state.buttons.clear();
    click_in_place(&mut d, PRIMARY);
    d.h.roundtrip_client(other);
    let theirs = &d.h.extra_clients[other].state.buttons;
    assert_eq!(theirs.len(), 2, "the click reaches the window under it");
    let first = &d.h.client.state.buttons;
    assert!(first.is_empty(), "the first window got {first:?}");
    assert_eq!(
        primary.get_keyboard().unwrap().current_focus(),
        Some(d.server_window.clone())
    );
}

#[test]
fn a_lock_given_up_with_the_pointer_on_its_surface_gives_the_pointer_what_is_under_it() {
    let mut d = desk();
    let _ = second_window(&mut d);
    let mut locker = Peer::connect(&mut d);
    locker.lock(&mut d.h);
    // While Locking the pointer is on the lock surface, over the window.
    let lock_surface = server_lock_surface(&d.h).expect("the lock surface");
    move_pointer(&mut d, Some(lock_surface), (10.0, 10.0));
    locker.unlock(&mut d.h);
    pass(&mut d);
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_eq!(
        pointer.current_focus(),
        Some(d.server_window.clone()),
        "the pointer is on the window under it"
    );
    forget(&mut d);
    click_in_place(&mut d, PRIMARY);
    let buttons = &d.h.client.state.buttons;
    assert_eq!(
        buttons.len(),
        2,
        "the click reaches the window: {buttons:?}"
    );
}

#[test]
fn input_right_after_a_lock_given_up_reaches_what_is_under_the_pointer() {
    let mut d = desk();
    let (other, server_other) = second_window(&mut d);
    let mut locker = Peer::connect(&mut d);
    locker.lock(&mut d.h);
    move_pointer(&mut d, None, OTHER_AT);
    locker.unlock(&mut d.h);
    // No pass between (the abort and this input in one dispatch): a scroll
    // and a click where the pointer rests, through viud's routing, reach the
    // window under it and only that one.
    forget(&mut d);
    routed_scroll(&mut d);
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_eq!(pointer.current_focus(), Some(server_other));
    routed_click(&mut d);
    d.h.roundtrip_client(other);
    let theirs = &d.h.extra_clients[other].state;
    assert!(theirs.axes > 0, "the scroll reaches the window under it");
    assert_eq!(theirs.buttons.len(), 2, "the click reaches it");
    let first = &d.h.client.state;
    assert_eq!(
        (first.axes, first.buttons.len()),
        (0, 0),
        "the first window"
    );
}

#[test]
fn input_right_after_a_lock_given_up_on_its_surface_reaches_the_window_under_it() {
    let mut d = desk();
    let _ = second_window(&mut d);
    let mut locker = Peer::connect(&mut d);
    locker.lock(&mut d.h);
    let lock_surface = server_lock_surface(&d.h).expect("the lock surface");
    move_pointer(&mut d, Some(lock_surface), (10.0, 10.0));
    locker.unlock(&mut d.h);
    // No pass between: the scroll and the click reach the window under the
    // pointer, not the former lock surface.
    forget(&mut d);
    routed_scroll(&mut d);
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_eq!(pointer.current_focus(), Some(d.server_window.clone()));
    routed_click(&mut d);
    let client = &d.h.client.state;
    assert!(client.axes > 0, "the scroll reaches the window under it");
    assert_eq!(client.buttons.len(), 2, "the click reaches it");
}

#[test]
fn a_lock_accepted_after_one_given_up_before_any_pass_owes_no_retarget() {
    let mut d = desk();
    let mut first = Peer::connect(&mut d);
    let mut second = Peer::connect(&mut d);
    // The first lock is given up before any pass: a retarget is owed.
    first.lock(&mut d.h);
    first.unlock(&mut d.h);
    assert!(d.h.wire.state.session_lock.retarget_owed());
    // A second lock accepted before any pass clears it: nothing retargets
    // the pointer onto a client while that lock holds.
    second.lock(&mut d.h);
    assert!(
        !d.h.wire.state.session_lock.retarget_owed(),
        "a new lock clears the owed retarget"
    );
    forget(&mut d);
    let output = d.h.wire.inner.output.name();
    d.h.wire.state.session_lock.mark_built(&output);
    d.h.wire.state.session_lock.mark_presented(&output);
    pass(&mut d);
    second.settle(&mut d.h);
    assert!(second.state.locked);
    let mut broken = seat_rules(&d, server_lock_surface(&d.h));
    if let Some(serial) = d.h.client.state.enter_serial {
        broken.push(format!("the window got a pointer enter ({serial})"));
    }
    assert_kept("a lock after a given-up lock", broken);
    // Unlocked normally, input comes back.
    second.unlock(&mut d.h);
    pass(&mut d);
    let keyboard = seat(&d.h, PRIMARY).get_keyboard().unwrap();
    assert_eq!(keyboard.current_focus(), Some(d.server_window.clone()));
    forget(&mut d);
    d.h.key(EV_A + 8, true, false);
    d.h.key(EV_A + 8, false, false);
    assert_eq!(d.h.client.state.keys, vec![(EV_A, true), (EV_A, false)]);
}

#[test]
fn an_agent_targeted_button_right_after_a_lock_given_up_settles_the_main_pointer() {
    use comp_model::request::PressAction;
    let mut d = desk();
    let (_, server_other, _locker) = given_up_over_the_second_window(&mut d);
    // The agent's first op after the abort is a targeted release (its
    // preflight needs no pointer target): policy-host `targeted_button`.
    let record = d.h.record(&d.h.handle_of(&d.window)).expect("the record");
    let (id, generation) = (record.id().0, record.generation());
    let release = InputOp::PointerButton {
        button: BTN_LEFT,
        action: PressAction::Release,
    };
    let reply = agent_op(
        &mut d,
        InputOp::Targeted {
            id,
            generation,
            raise: false,
            op: Box::new(release),
        },
    );
    assert!(matches!(reply, ControlReply::Body(_)), "{reply:?}");
    assert!(!d.h.wire.state.session_lock.retarget_owed());
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_eq!(
        pointer.current_focus(),
        Some(server_other),
        "the main pointer is on what is under it"
    );
}

#[test]
fn an_agent_scroll_right_after_a_lock_given_up_settles_the_main_pointer() {
    use comp_model::request::ScrollSource;
    let mut d = desk();
    let (other, server_other, _locker) = given_up_over_the_second_window(&mut d);
    // The agent pointer back on the first window, as its own move leaves it.
    let agent = seat(&d.h, AGENT).get_pointer().unwrap();
    agent.motion(
        &mut d.h.wire.state,
        Some((d.server_window.clone(), Point::from((0.0, 0.0)))),
        &MotionEvent {
            location: Point::from((10.0, 10.0)),
            serial: SERIAL_COUNTER.next_serial(),
            time: 0,
        },
    );
    agent.frame(&mut d.h.wire.state);
    d.h.roundtrip();
    d.h.wire.inner.comp.injection.agent_pointer = Some((10.0, 10.0));
    // The agent's first op after the abort is a scroll: policy-host
    // `inject_scroll`.
    let reply = agent_op(
        &mut d,
        InputOp::PointerScroll {
            dx: None,
            dy: Some(15.0),
            source: ScrollSource::Wheel,
            v120: (None, Some(120)),
        },
    );
    assert!(matches!(reply, ControlReply::Body(_)), "{reply:?}");
    assert!(!d.h.wire.state.session_lock.retarget_owed());
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_eq!(
        pointer.current_focus(),
        Some(server_other),
        "the main pointer is on what is under it"
    );
    assert!(
        d.h.client.state.axes > 0,
        "the agent's scroll reaches its window"
    );
    d.h.roundtrip_client(other);
    assert_eq!(d.h.extra_clients[other].state.axes, 0);
}

#[test]
fn a_pinch_right_after_a_lock_given_up_reaches_what_is_under_the_pointer() {
    let mut d = desk();
    d.h.client.bind_pinch(PRIMARY);
    let (other, server_other, _locker) = given_up_over_the_second_window(&mut d);
    d.h.extra_clients[other].bind_pinch(PRIMARY);
    d.h.roundtrip_client(other);
    d.h.roundtrip();
    routed_pinch(&mut d);
    d.h.roundtrip_client(other);
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_eq!(pointer.current_focus(), Some(server_other));
    let theirs = &d.h.extra_clients[other].state.pinches;
    assert_eq!(
        theirs,
        &["begin", "end"],
        "the pinch reaches the window under it"
    );
    let first = &d.h.client.state.pinches;
    assert!(first.is_empty(), "the first window got {first:?}");
}

#[test]
fn a_pinch_while_locked_reaches_no_client() {
    let mut d = desk();
    d.h.client.bind_pinch(PRIMARY);
    d.h.roundtrip();
    let mut locker = Peer::connect(&mut d);
    lock(&mut d, &mut locker, true);
    // The main pointer put on the window past viud's focus hook, then a
    // pinch through viud's routing.
    stray_focus(&mut d, &[PRIMARY]);
    routed_pinch(&mut d);
    let pinches = &d.h.client.state.pinches;
    assert!(pinches.is_empty(), "the window got {pinches:?}");
    pass(&mut d);
    assert_kept(
        "a pinch while locked",
        seat_rules(&d, server_lock_surface(&d.h)),
    );
}

#[test]
fn a_touch_from_before_the_lock_is_cancelled_when_the_lock_is_accepted() {
    use ::seat::pointer::input::touch::client;
    let mut d = desk();
    d.h.client.bind_touch(PRIMARY);
    d.h.roundtrip();
    let mut locker = Peer::connect(&mut d);
    on_loop(&mut d, |lp| {
        client::down(lp, 0, Point::from((10.0, 10.0)), 0);
        client::frame(lp);
    });
    assert_eq!(
        d.h.client.state.touch_focus,
        Some(d.window.clone()),
        "the finger is down on the window"
    );
    locker.lock(&mut d.h);
    d.h.roundtrip();
    assert!(
        d.h.client.state.touch_focus.is_none(),
        "the window's touch is cancelled when the lock is accepted"
    );
    // The same finger moving on: nothing reaches the window.
    on_loop(&mut d, |lp| {
        client::motion(lp, 0, Point::from((20.0, 20.0)), 0);
        client::frame(lp);
    });
    assert_eq!(d.h.client.state.touch_motions, 0);
}

/// A finger held on the lock surface when the lock ends (unlock if
/// `confirm`, else given up while Locking): its point is cancelled, and the
/// next finger at the same place finds the window under it.
fn touch_held_on_the_lock_surface_as_it_ends(confirm: bool) {
    let mut d = desk();
    d.h.client.bind_touch(PRIMARY);
    d.h.roundtrip();
    let mut locker = Peer::connect(&mut d);
    if confirm {
        lock(&mut d, &mut locker, true);
    } else {
        locker.lock(&mut d.h);
    }
    routed_touch_down(&mut d, 0, (10.0, 10.0));
    locker.settle(&mut d.h);
    assert_eq!(
        locker.state.touch_downs, 1,
        "the finger is on the lock surface"
    );
    assert!(d.h.client.state.touch_focus.is_none());
    // The lock ends with the finger still down.
    locker.unlock(&mut d.h);
    assert_eq!(locker.state.touch_cancels, 1, "its point is cancelled");
    routed_touch_down(&mut d, 1, (10.0, 10.0));
    assert_eq!(
        d.h.client.state.touch_focus,
        Some(d.window.clone()),
        "the next finger finds the window under it"
    );
}

#[test]
fn a_touch_held_on_the_lock_surface_at_unlock_ends_and_the_next_finds_the_window() {
    touch_held_on_the_lock_surface_as_it_ends(true);
}

#[test]
fn a_touch_held_on_the_lock_surface_when_it_is_given_up_ends_and_the_next_finds_the_window() {
    touch_held_on_the_lock_surface_as_it_ends(false);
}

/// A pinch begun on the window before a lock; the lock accepted (the
/// pointer leaves the window, which ends its pinch, cancelled) and given up;
/// then the pinch's `phase` (update or end) before any pass: it settles the
/// owed retarget, and the ended pinch gets no more events.
fn pinch_tail_right_after_a_lock_given_up(phase: &str) {
    let mut d = desk();
    d.h.client.bind_pinch(PRIMARY);
    d.h.roundtrip();
    let mut locker = Peer::connect(&mut d);
    routed_pinch_phases(&mut d, &["begin"]);
    assert_eq!(d.h.client.state.pinches, ["begin"]);
    locker.lock(&mut d.h);
    assert_eq!(d.h.client.state.pinches, ["begin", "cancelled"]);
    locker.unlock(&mut d.h);
    assert!(d.h.wire.state.session_lock.retarget_owed());
    routed_pinch_phases(&mut d, &[phase]);
    assert!(
        !d.h.wire.state.session_lock.retarget_owed(),
        "the pinch {phase} settles the owed retarget"
    );
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_eq!(pointer.current_focus(), Some(d.server_window.clone()));
    assert_eq!(d.h.client.state.pinches, ["begin", "cancelled"]);
}

#[test]
fn a_pinch_update_right_after_a_lock_given_up_settles_the_pointer() {
    pinch_tail_right_after_a_lock_given_up("update");
}

#[test]
fn a_pinch_end_right_after_a_lock_given_up_settles_the_pointer() {
    pinch_tail_right_after_a_lock_given_up("end");
}

/// A pinch begun on the window before a lock, then, Locked, the main
/// pointer put on the window past the focus hook and the pinch's `phase`
/// routed: the phase's lock rule takes the pointer off the window, and the
/// window, whose pinch the lock ended, gets nothing more.
fn pinch_tail_while_locked(phase: &str) {
    let mut d = desk();
    d.h.client.bind_pinch(PRIMARY);
    d.h.roundtrip();
    let mut locker = Peer::connect(&mut d);
    routed_pinch_phases(&mut d, &["begin"]);
    lock(&mut d, &mut locker, true);
    stray_focus(&mut d, &[PRIMARY]);
    routed_pinch_phases(&mut d, &[phase]);
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_ne!(
        pointer.current_focus(),
        Some(d.server_window.clone()),
        "the pinch {phase} keeps the pointer off the window"
    );
    assert_eq!(d.h.client.state.pinches, ["begin", "cancelled"]);
}

#[test]
fn a_pinch_update_while_locked_reaches_no_client() {
    pinch_tail_while_locked("update");
}

#[test]
fn a_pinch_end_while_locked_reaches_no_client() {
    pinch_tail_while_locked("end");
}

#[test]
fn a_motion_naming_its_target_after_a_lock_given_up_leaves_the_retarget_owed() {
    let mut d = desk();
    let (_, server_other, _locker) = given_up_over_the_second_window(&mut d);
    // A motion over the second window that names the first as its target
    // (a caller's choice, not what is under the pointer) leaves the debt.
    let window = d.server_window.clone();
    routed_motion(&mut d, OTHER_AT, None, false, Some(Some(window)));
    assert!(d.h.wire.state.session_lock.retarget_owed());
    // The next input settles it to what is under the pointer.
    routed_scroll(&mut d);
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_eq!(pointer.current_focus(), Some(server_other));
}

/// Locked, the main keyboard and pointer put on the window past the focus
/// hook, and what the window's client has seen cleared.
fn locked_with_stray_focus(d: &mut Desk, locker: &mut Peer) {
    lock(d, locker, true);
    stray_focus(d, &[PRIMARY]);
    forget(d);
}

#[test]
fn a_pen_binding_key_while_locked_reaches_no_client() {
    use model::environment::preference::base::KeyBind;
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    locked_with_stray_focus(&mut d, &mut locker);
    let bind = KeyBind {
        mods: Vec::new(),
        key: EV_A + 8,
        hold: false,
    };
    on_loop(&mut d, |lp| {
        ::seat::pointer::input::tablet::inject::combo(lp, &bind, true, 0);
    });
    let keys = &d.h.client.state.keys;
    assert!(keys.is_empty(), "the window got {keys:?}");
}

#[test]
fn a_pen_binding_wheel_while_locked_reaches_no_client() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    locked_with_stray_focus(&mut d, &mut locker);
    on_loop(&mut d, |lp| {
        ::seat::pointer::input::tablet::inject::wheel(lp, &[], 120, 0);
    });
    assert_eq!(d.h.client.state.axes, 0);
}

#[test]
fn a_pen_binding_wheel_right_after_a_lock_given_up_reaches_what_is_under_the_pointer() {
    let mut d = desk();
    let (other, server_other, _locker) = given_up_over_the_second_window(&mut d);
    on_loop(&mut d, |lp| {
        ::seat::pointer::input::tablet::inject::wheel(lp, &[], 120, 0);
    });
    d.h.roundtrip_client(other);
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_eq!(pointer.current_focus(), Some(server_other));
    assert!(d.h.extra_clients[other].state.axes > 0);
    assert_eq!(d.h.client.state.axes, 0);
}

#[test]
fn a_constrained_relative_motion_while_locked_reaches_no_client() {
    let mut d = desk();
    d.h.client.bind_relative_pointer(PRIMARY);
    d.h.roundtrip();
    let mut locker = Peer::connect(&mut d);
    locked_with_stray_focus(&mut d, &mut locker);
    routed_motion(&mut d, (10.0, 10.0), Some((3.0, 2.0)), true, None);
    assert_eq!(d.h.client.state.relative_motions, 0);
}

#[test]
fn a_swipe_or_hold_while_locked_reaches_no_client() {
    use smithay::backend::input::InputEvent;
    use swipe_pad::{Gesture, SwipePad};
    let mut d = desk();
    d.h.client.bind_swipe_and_hold(PRIMARY);
    d.h.roundtrip();
    let mut locker = Peer::connect(&mut d);
    locked_with_stray_focus(&mut d, &mut locker);
    // Through the seat delegate the backends feed (`delegate_main`).
    on_loop(&mut d, |lp| {
        let events: [InputEvent<SwipePad>; 5] = [
            InputEvent::GestureSwipeBegin { event: Gesture },
            InputEvent::GestureSwipeUpdate { event: Gesture },
            InputEvent::GestureSwipeEnd { event: Gesture },
            InputEvent::GestureHoldBegin { event: Gesture },
            InputEvent::GestureHoldEnd { event: Gesture },
        ];
        for event in &events {
            ::seat::delegate::delegate_main::process_input_event(lp, event);
        }
    });
    assert_eq!(d.h.client.state.swipe_hold_events, 0);
}

#[test]
fn a_motion_while_locked_lands_on_the_lock_surface() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    lock(&mut d, &mut locker, true);
    forget(&mut d);
    let enters = locker.state.pointer_enters;
    // A real motion over the window, no target named: the hit test.
    routed_motion(&mut d, (12.0, 12.0), None, false, None);
    locker.settle(&mut d.h);
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_eq!(pointer.current_focus(), server_lock_surface(&d.h));
    assert!(locker.state.pointer_enters > enters, "the lock surface");
    assert_eq!(d.h.client.state.enter_serial, None, "not the window");
}

#[test]
fn a_motion_naming_a_window_while_locked_does_not_reach_it() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    lock(&mut d, &mut locker, true);
    forget(&mut d);
    let window = d.server_window.clone();
    routed_motion(&mut d, (12.0, 12.0), None, false, Some(Some(window)));
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    assert_ne!(pointer.current_focus(), Some(d.server_window.clone()));
    assert_eq!(d.h.client.state.enter_serial, None, "not the window");
}

/// The window's placement and where it stands in the policy space.
type Stands = (
    world::comp::Placement,
    Option<Point<i32, smithay::utils::Logical>>,
);

/// The policy's interactive step (`apply_interactive`, as viud's loop and
/// Bus pass run it after the lock's service), on the surface events flushed
/// so far; then where the window stands.
fn apply_interactive(d: &mut Desk, window: &smithay::desktop::Window) -> Stands {
    use dispatcher::wire::trait_::surface_event::SurfaceHandle;
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    d.h.roundtrip();
    let handle = SurfaceHandle::of_window(window).unwrap();
    let mut stands = None;
    on_loop(d, |lp| {
        policy_host::control::apply_interactive(lp);
        let id = lp.inner.comp.registry.id_for_handle(&handle).unwrap();
        let spaces = lp.inner.all_world_spaces();
        let at = world::comp::live_window_space(&lp.inner.comp, spaces, window)
            .and_then(|space| space.state.element_location(window));
        stands = Some((lp.inner.comp.placement(id), at));
    });
    stands.unwrap()
}

/// A Super/Alt drag (seat `window_actions`' `start_shortcut`) of the window
/// carried to the left edge, where a tiling zone arms (as
/// `tests/interactive.rs` arms one). Returns the window and where it stands.
fn super_drag_over_a_zone(d: &mut Desk) -> (smithay::desktop::Window, Stands) {
    use dispatcher::wayland::grab::interactive;
    let space = &d.h.wire.inner.space.state;
    let window = space.elements().next().unwrap().clone();
    let state = &mut d.h.wire.state;
    assert!(interactive::start_shortcut(state, &window, 0, BTN_LEFT));
    assert!(interactive::shortcut_window(&d.h.wire.state).is_some());
    let stands = move_over_a_zone(d, &window);
    (window, stands)
}

fn move_over_a_zone(d: &mut Desk, window: &smithay::desktop::Window) -> Stands {
    apply_interactive(d, window);
    interactive_motion(d, (0.0, 540.0));
    let stands = apply_interactive(d, window);
    let drag = d.h.comp().drag.as_ref().expect("the drag is under way");
    assert!(drag.armed.is_some(), "a zone is armed");
    assert_eq!(stands.0, world::comp::Placement::Floating);
    stands
}

fn interactive_motion(d: &mut Desk, at: (f64, f64)) {
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    pointer.motion(
        &mut d.h.wire.state,
        None,
        &MotionEvent {
            location: Point::from(at),
            serial: SERIAL_COUNTER.next_serial(),
            time: 0,
        },
    );
    pointer.frame(&mut d.h.wire.state);
}

/// What a lock leaves of a move: no grab, no host drag, and the
/// window where it stood, its armed zone not committed.
fn assert_drag_ended_in_place(d: &mut Desk, window: &smithay::desktop::Window, before: &Stands) {
    let after = apply_interactive(d, window);
    assert!(!interactive_grab(d));
    assert_eq!(&after, before, "the window stands where the drag left it");
    assert!(d.h.comp().interactive.is_none(), "no host grab");
    assert!(d.h.comp().drag.is_none(), "no host drag");
}

fn give_up_before_entry(d: &mut Desk, locker: &mut Peer) {
    locker.unlock(&mut d.h);
    assert!(
        d.h.wire.state.session_lock.retarget_owed(),
        "the abort only owes a retarget if lock entry never ran"
    );
}

#[test]
fn a_lock_given_up_before_any_pass_commits_no_zone_for_a_super_drag() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    let (window, before) = super_drag_over_a_zone(&mut d);
    locker.lock(&mut d.h);
    let shortcut = dispatcher::wayland::grab::interactive::shortcut_window(&d.h.wire.state);
    assert!(shortcut.is_none(), "the lock request ends the drag");
    give_up_before_entry(&mut d, &mut locker);
    assert_drag_ended_in_place(&mut d, &window, &before);
}

#[test]
fn a_lock_given_up_before_any_pass_commits_no_zone_for_a_client_move() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    let window =
        d.h.wire
            .inner
            .space
            .state
            .elements()
            .next()
            .unwrap()
            .clone();
    let surface = d.server_window.clone();
    let press = button(&mut d, &surface, true);
    d.toplevel._move(d.h.client.seat(PRIMARY), u32::from(press));
    d.h.roundtrip();
    assert!(interactive_grab(&d));
    let before = move_over_a_zone(&mut d, &window);
    locker.lock(&mut d.h);
    give_up_before_entry(&mut d, &mut locker);
    assert_drag_ended_in_place(&mut d, &window, &before);
}

#[test]
fn a_lock_given_up_before_any_pass_ends_the_region_selection() {
    use world::comp::region::Outcome;
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    let keyboard = seat(&d.h, PRIMARY).get_keyboard().unwrap();
    assert_eq!(keyboard.current_focus(), Some(d.server_window.clone()));
    on_loop(&mut d, |lp| {
        policy_host::region::start(lp, None, Duration::from_secs(10), Instant::now(), false)
            .expect("a region selection can begin");
    });
    assert!(d.h.comp().region.suspended());
    assert_eq!(keyboard.current_focus(), None, "the selection took focus");
    locker.lock(&mut d.h);
    give_up_before_entry(&mut d, &mut locker);
    pass(&mut d);
    assert_eq!(
        d.h.comp().region.run.as_ref().unwrap().result,
        Some(Outcome::Locked)
    );
    assert_eq!(keyboard.current_focus(), Some(d.server_window.clone()));
}

#[test]
fn lock_entry_ends_a_region_selection_started_after_accept() {
    use world::comp::region::{self, Outcome, Run};
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    locker.lock(&mut d.h);
    let output = d.h.wire.inner.output.name();
    on_loop(&mut d, |lp| {
        assert!(world::comp::session_lock::entering(lp));
        let now = Instant::now();
        assert!(matches!(
            policy_host::region::start(lp, None, Duration::from_secs(10), now, false),
            Err(ControlReply::Locked)
        ));
        // Seed the world directly to exercise entry's backstop after the
        // request path has already refused a selection.
        let run = Run::new(
            lp.inner.comp.region.next_id(),
            lp.inner.comp.output_generation(&output),
            output.clone(),
            None,
            (1920.0, 1080.0),
            1.0,
            (10.0, 10.0),
            now + Duration::from_secs(10),
            now + Duration::from_secs(13),
        );
        region::begin(lp, run);
    });
    assert!(d.h.comp().region.suspended());
    d.h.wire.state.session_lock.mark_built(&output);
    d.h.wire.state.session_lock.mark_presented(&output);
    pass(&mut d);
    locker.settle(&mut d.h);
    assert!(locker.state.locked);
    assert_eq!(
        d.h.comp().region.run.as_ref().unwrap().result,
        Some(Outcome::Locked)
    );
    locker.unlock(&mut d.h);
    pass(&mut d);
    assert!(!d.h.comp().region.suspended());
}

fn resizing_window(d: &mut Desk) -> smithay::desktop::Window {
    let window =
        d.h.wire
            .inner
            .space
            .state
            .elements()
            .next()
            .unwrap()
            .clone();
    let surface = d.server_window.clone();
    let press = button(d, &surface, true);
    d.toplevel.resize(
        d.h.client.seat(PRIMARY),
        u32::from(press),
        ResizeEdge::BottomRight,
    );
    d.h.roundtrip();
    assert!(interactive_grab(d));
    apply_interactive(d, &window);
    interactive_motion(d, (80.0, 70.0));
    apply_interactive(d, &window);
    assert!(
        d.h.client
            .state
            .toplevel_configures
            .last()
            .unwrap()
            .states
            .contains(&(State::Resizing as u32)),
        "the client received a resizing configure"
    );
    d.h.client.state.toplevel_configures.clear();
    window
}

fn assert_resize_finished(d: &Desk) {
    let configures = &d.h.client.state.toplevel_configures;
    assert_eq!(configures.len(), 1, "exactly one closing configure");
    assert!(!configures[0].states.contains(&(State::Resizing as u32)));
    assert!(d.h.comp().interactive.is_none(), "no host grab");
}

fn window_identity() -> policy_host::Identity {
    policy_host::Identity {
        service: "comp".into(),
        version: "0".into(),
        backend: "nested",
        engine: "test",
        instance: "test".into(),
        binding_profile: "nested",
        port: PortSnapshot {
            level: "ok",
            event_seq: 0,
            lost_count: 0,
            queue_depth: 0,
            reply_timeouts: 0,
            publish_timeouts: 0,
            slug_collisions: 0,
            broker: "test",
        },
    }
}

fn window_rows(d: &mut Desk) -> Value {
    let mut rows = Value::Null;
    on_loop(d, |lp| {
        let snapshot = policy_host::project::project(lp, window_identity(), &ReadScopes::All);
        let (rc, body) = dispatch_read(&snapshot, "comp.windows.list", &json!({}));
        assert_eq!(rc, 0, "{body}");
        rows = serde_json::from_str::<Value>(&body).unwrap()["windows"].take();
    });
    rows
}

fn assert_window_operation(d: &mut Desk, interactive: Value, resizing: bool) {
    let rows = window_rows(d);
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("interactive"), Some(&interactive));
    assert_eq!(rows[0]["resizing"], resizing);
}

#[test]
fn an_agent_seat_xdg_move_leaves_the_window_row_idle() {
    let mut d = desk();
    d.h.agent_press(&d.window, BTN_LEFT);
    let &(serial, button_code, pressed, which) = d.h.client.state.buttons.last().unwrap();
    assert_eq!((button_code, pressed, which), (BTN_LEFT, true, AGENT));
    let agent = d.h.client.seat(AGENT).clone();
    d.toplevel._move(&agent, serial);
    d.h.roundtrip();
    assert_window_operation(&mut d, Value::Null, false);

    // A serial accepted by the primary pointer still cannot authorise a
    // request naming the agent seat.
    let surface = d.server_window.clone();
    let primary_serial = u32::from(button(&mut d, &surface, true));
    d.toplevel._move(&agent, primary_serial);
    d.h.roundtrip();
    assert_window_operation(&mut d, Value::Null, false);
}

#[test]
fn a_title_bar_press_and_drag_reports_the_chrome_source() {
    use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;

    let mut d = desk_with_size(640, 480);
    decor::window::install(decor::ChromeTheme::from_source(
        decor::ChromeStyle::Win11,
        None,
    ));
    let space = &mut d.h.wire.inner.space.state;
    let window = space.elements().next().unwrap().clone();
    // The test host maps the buffer without the production placement step that
    // sets the content slot used by the native chrome hit test.
    world::camera::transform::translate::slot::set_expected_size(&window, window.geometry().size);
    space.map_element(window.clone(), (400, 300), false);
    space.refresh();
    let toplevel = window.toplevel().unwrap();
    dispatcher::wayland::xdg::decoration::mode::configure(toplevel, Some(Mode::ServerSide));
    d.h.roundtrip();
    d.h.client.commit(&d.window);
    d.h.roundtrip();

    let extents = decor::window::extents(&window).unwrap();
    let title_bar_y = -f64::from(extents.top) / 2.0;
    let hit = decor::window::hit(&window, (320.0, title_bar_y), window.geometry().size).unwrap();
    assert_eq!(hit.part, decor::ChromePart::TitlebarDrag);
    assert_window_operation(&mut d, Value::Null, false);
    let mut at = (0.0, 0.0);
    on_loop(&mut d, |lp| {
        use dispatcher::wire::trait_::wire_trait::WireTrait;
        use world::surface::interface::hit::{SurfaceHit, surface_under_filtered};

        let space = &lp.inner.host_space_mut().state;
        let origin = space.element_location(&window).unwrap();
        at = (
            f64::from(origin.x) + 320.0,
            f64::from(origin.y) + title_bar_y,
        );
        let under = surface_under_filtered(lp, at.into(), &|_| true);
        assert!(
            matches!(
                under,
                Some(SurfaceHit::WindowChrome { chrome: Some(chrome), .. })
                    if chrome.part == decor::ChromePart::TitlebarDrag
            ),
            "the policy hit test reaches the title bar at {at:?}"
        );
        let pointer = lp.state.seat.seat.get_pointer().unwrap();
        pointer.motion(
            &mut lp.state,
            None,
            &MotionEvent {
                location: at.into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
            },
        );
        pointer.frame(&mut lp.state);
        ::seat::inject::button(lp, BTN_LEFT, true, 0);
    });
    assert!(
        interactive_grab(&d),
        "the native title-bar press starts a grab"
    );
    let before = apply_interactive(&mut d, &window);
    let active = json!({"op":"move","edges":0,"seat":"human","source":"chrome"});
    assert_window_operation(&mut d, active.clone(), false);
    interactive_motion(&mut d, (at.0 + 60.0, at.1 + 20.0));
    let after = apply_interactive(&mut d, &window);
    assert_ne!(after.1.unwrap(), before.1.unwrap());
    assert_window_operation(&mut d, active, false);
    on_loop(&mut d, |lp| ::seat::inject::button(lp, BTN_LEFT, false, 0));
    apply_interactive(&mut d, &window);
    assert_window_operation(&mut d, Value::Null, false);
}

#[test]
fn window_rows_show_super_left_move_and_super_middle_resize() {
    const KEY_LEFTMETA: u32 = 125;
    const BTN_MIDDLE: u32 = 0x112;
    for (button, op, edges) in [(BTN_LEFT, "move", 0), (BTN_MIDDLE, "resize", 5)] {
        let mut d = desk();
        let space = &d.h.wire.inner.space.state;
        let window = space.elements().next().unwrap().clone();
        assert_window_operation(&mut d, Value::Null, false);
        on_loop(&mut d, |lp| {
            ::seat::inject::key_on(
                lp,
                surfaces::SeatKind::Human,
                smithay::input::keyboard::Keycode::new(KEY_LEFTMETA + 8),
                true,
                0,
            );
            ::seat::inject::button(lp, button, true, 0);
        });
        apply_interactive(&mut d, &window);
        let active = json!({"op":op,"edges":edges,"seat":"human","source":"shortcut"});
        assert_window_operation(&mut d, active.clone(), false);
        interactive_motion(&mut d, (80.0, 70.0));
        apply_interactive(&mut d, &window);
        assert_window_operation(&mut d, active, edges != 0);
        on_loop(&mut d, |lp| ::seat::inject::button(lp, button, false, 0));
        apply_interactive(&mut d, &window);
        assert_window_operation(&mut d, Value::Null, false);
    }
}

#[test]
fn window_rows_show_client_move_and_resize() {
    use comp_model::observation::{ObservationRecord, PropValue};
    for resize in [false, true] {
        let mut d = desk();
        let space = &d.h.wire.inner.space.state;
        let window = space.elements().next().unwrap().clone();
        let mut edges = policy_host::Edges::new();
        on_loop(&mut d, |lp| {
            edges.watch(lp, window_identity(), true);
        });
        let mut resize_changes = Vec::new();
        let mut observe = |d: &mut Desk| {
            on_loop(d, |lp| {
                for event in edges.pass(lp, window_identity) {
                    if let ObservationRecord::PropsChanged { path, old, new, .. } = event
                        && path.starts_with("windows.")
                        && path.ends_with(".resizing")
                    {
                        resize_changes.push((old, new));
                    }
                }
            });
        };
        let surface = d.server_window.clone();
        let press = u32::from(button(&mut d, &surface, true));
        let seat = d.h.client.seat(PRIMARY);
        let active = if resize {
            d.toplevel.resize(seat, press, ResizeEdge::BottomRight);
            json!({"op":"resize","edges":10,"seat":"human","source":"client"})
        } else {
            d.toplevel._move(seat, press);
            json!({"op":"move","edges":0,"seat":"human","source":"client"})
        };
        apply_interactive(&mut d, &window);
        assert_window_operation(&mut d, active.clone(), false);
        observe(&mut d);
        interactive_motion(&mut d, (80.0, 70.0));
        apply_interactive(&mut d, &window);
        assert_window_operation(&mut d, active, resize);
        observe(&mut d);
        button(&mut d, &surface, false);
        apply_interactive(&mut d, &window);
        assert_window_operation(&mut d, Value::Null, false);
        observe(&mut d);
        if resize {
            assert_eq!(
                resize_changes,
                [
                    (PropValue::Bool(false), PropValue::Bool(true)),
                    (PropValue::Bool(true), PropValue::Bool(false)),
                ]
            );
        } else {
            assert!(resize_changes.is_empty());
        }
    }
}

#[test]
fn window_rows_show_staged_xdg_resizing() {
    use protocols::window::shell;
    let mut d = desk();
    let space = &d.h.wire.inner.space.state;
    let window = space.elements().next().unwrap().clone();
    assert_window_operation(&mut d, Value::Null, false);
    shell::stage(&window, window.geometry().size, true);
    assert_window_operation(&mut d, Value::Null, true);
    shell::unstage_resizing(&window);
    assert_window_operation(&mut d, Value::Null, false);
}

#[test]
fn window_rows_clear_a_held_resize_across_session_lock() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    let window = resizing_window(&mut d);
    assert_window_operation(
        &mut d,
        json!({"op":"resize","edges":10,"seat":"human","source":"client"}),
        true,
    );
    lock(&mut d, &mut locker, true);
    assert_resize_finished(&d);
    assert_eq!(window_rows(&mut d), json!([]));
    locker.unlock(&mut d.h);
    pass(&mut d);
    apply_interactive(&mut d, &window);
    assert_window_operation(&mut d, Value::Null, false);
}

#[test]
fn lock_entry_sends_the_client_a_closing_resize_configure() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    resizing_window(&mut d);
    lock(&mut d, &mut locker, false);
    assert_resize_finished(&d);
    assert!(!interactive_grab(&d), "no dispatcher grab");
}

#[test]
fn abandoning_a_mapped_resize_sends_the_client_a_closing_configure() {
    use dispatcher::wire::trait_::surface_event::{InteractiveOp, SurfaceEvent, SurfaceHandle};
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    let mut d = desk();
    let window = resizing_window(&mut d);
    on_loop(&mut d, |lp| {
        lp.inner.surface_event(SurfaceEvent::Interactive {
            handle: SurfaceHandle::of_window(&window).unwrap(),
            op: InteractiveOp::Abandon,
        });
    });
    assert_resize_finished(&d);
}

#[test]
fn a_lock_ends_a_super_drag_where_the_window_stands() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    let (window, before) = super_drag_over_a_zone(&mut d);
    lock(&mut d, &mut locker, true);
    assert_drag_ended_in_place(&mut d, &window, &before);
    locker.unlock(&mut d.h);
    pass(&mut d);
    assert_drag_ended_in_place(&mut d, &window, &before);
}

#[test]
fn a_lock_given_up_after_lock_entry_gives_the_keyboard_back_at_once() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    // Accepted and entered by a policy pass, not yet `locked`.
    lock(&mut d, &mut locker, false);
    let primary = seat(&d.h, PRIMARY);
    let keyboard = primary.get_keyboard().unwrap();
    assert_ne!(keyboard.current_focus(), Some(d.server_window.clone()));
    // The lock client gives up before `locked`: the keyboard is back on the
    // window at once, not only at the policy's next pass.
    locker.unlock(&mut d.h);
    assert_eq!(
        keyboard.current_focus(),
        Some(d.server_window.clone()),
        "the keyboard is back with no pass"
    );
    assert!(!primary.input_method().is_suspended());
    // The next pass (the policy's `leave`) keeps it there, and keys reach it.
    pass(&mut d);
    assert_eq!(keyboard.current_focus(), Some(d.server_window.clone()));
    forget(&mut d);
    d.h.key(EV_A + 8, true, false);
    d.h.key(EV_A + 8, false, false);
    assert_eq!(d.h.client.state.keys, vec![(EV_A, true), (EV_A, false)]);
}

#[test]
fn a_drag_cannot_start_from_the_lock_surface_press() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d);
    lock(&mut d, &mut locker, true);
    let lock_surface = server_lock_surface(&d.h).unwrap();
    // A press on the lock surface opens the primary seat's only implicit
    // grab; the window's client names its serial for a drag from its own
    // window, on each seat.
    let press = button(&mut d, &lock_surface, true);
    for seat in [PRIMARY, AGENT] {
        d.h.client
            .start_drag(seat, &d.window, u32::from(press), b"payload");
    }
    d.h.roundtrip();
    locker.settle(&mut d.h);
    let mut broken = Vec::new();
    for kind in [surfaces::SeatKind::Human, surfaces::SeatKind::Agent] {
        if d.h.wire.state.dnd.for_seat(kind).active {
            broken.push(format!("a drag started on the {kind:?} seat"));
        }
    }
    button(&mut d, &lock_surface, false);
    locker.settle(&mut d.h);
    if locker.state.buttons != [(BTN_LEFT, true), (BTN_LEFT, false)] {
        broken.push(format!(
            "the lock surface got buttons {:?}",
            locker.state.buttons
        ));
    }
    assert_kept("drag", broken);
}

/// The window menu requests the harness passed on to the window registry.
fn menu_requests(d: &mut Desk) -> usize {
    d.h.wire
        .inner
        .comp
        .take_requests()
        .into_iter()
        .filter(|(_, request)| matches!(request, WindowRequest::Menu(_)))
        .count()
}

fn interactive_grab(d: &Desk) -> bool {
    let pointer = seat(&d.h, PRIMARY).get_pointer().unwrap();
    pointer.with_grab(|_, grab| grab.is::<InteractiveGrab>()) == Some(true)
}

/// A press held on the window since before the lock: its serial names the
/// implicit grab that move and resize ride on, and the menu press. Requests
/// naming it once the lock is accepted (before any policy pass has run)
/// start nothing.
#[test]
fn a_press_held_across_the_lock_cannot_move_resize_or_open_a_menu() {
    let mut d = desk();
    let server_window = d.server_window.clone();
    // Unlocked, a window menu request after a press is passed on (the
    // positive control for the menu check below).
    let menu_press = d.h.press(&d.window, BTN_RIGHT);
    d.h.wire.state.note_window_menu_press(
        server_window.clone(),
        Serial::from(menu_press),
        BTN_RIGHT,
    );
    d.toplevel
        .show_window_menu(d.h.client.seat(PRIMARY), menu_press, 5, 5);
    d.h.roundtrip();
    assert_eq!(menu_requests(&mut d), 1, "unlocked, the menu is passed on");
    d.h.release(&d.window, BTN_RIGHT);

    let press = d.h.press(&d.window, BTN_LEFT);
    d.h.wire
        .state
        .note_window_menu_press(server_window, Serial::from(press), BTN_LEFT);
    let mut locker = Peer::connect(&mut d);
    locker.lock(&mut d.h);

    let seat = d.h.client.seat(PRIMARY).clone();
    d.toplevel._move(&seat, press);
    d.toplevel.resize(&seat, press, ResizeEdge::BottomRight);
    d.toplevel.show_window_menu(&seat, press, 5, 5);
    d.h.roundtrip();

    let mut broken = Vec::new();
    if interactive_grab(&d) {
        broken.push("an interactive move/resize grab is in force".to_string());
    }
    if d.h.comp().interactive.is_some() {
        broken.push("an interactive move/resize began".to_string());
    }
    let menus = menu_requests(&mut d);
    if menus != 0 {
        broken.push(format!("{menus} window menu request(s) passed on"));
    }
    assert_kept("press held across the lock", broken);
}

/// An interactive move begun before the lock ends with it: no grab, and the
/// policy's `interactive` and `drag` records are cleared on the harness's
/// own comp state.
#[test]
fn an_interactive_move_from_before_the_lock_ends_at_lock_entry() {
    let mut d = desk();
    let press = d.h.press(&d.window, BTN_LEFT);
    d.toplevel._move(d.h.client.seat(PRIMARY), press);
    d.h.roundtrip();
    assert!(interactive_grab(&d), "unlocked, the move starts");
    assert!(d.h.comp().interactive.is_some());
    let mut locker = Peer::connect(&mut d);
    forget(&mut d);
    lock(&mut d, &mut locker, true);
    let mut broken = Vec::new();
    if interactive_grab(&d) {
        broken.push("the interactive grab survived lock entry".to_string());
    }
    if d.h.comp().interactive.is_some() {
        broken.push("comp.interactive survived lock entry".to_string());
    }
    if d.h.comp().drag.is_some() {
        broken.push("comp.drag survived lock entry".to_string());
    }
    broken.extend(broken_rules(&mut d, Some(&mut locker), 0..=0));
    assert_kept("interactive move", broken);
}

impl Dispatch<WlRegistry, ()> for PeerState {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((name, interface, version));
        }
    }
}

impl Dispatch<WlCallback, ()> for PeerState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.syncs += 1;
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for PeerState {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_v1::Event::Locked = event {
            state.locked = true;
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for PeerState {
    fn event(
        state: &mut Self,
        surface: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            surface.ack_configure(serial);
            state.configures.push((width, height));
        }
    }
}

impl Dispatch<WlKeyboard, ()> for PeerState {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { .. } => state.keyboard_enters += 1,
            wl_keyboard::Event::Key {
                key,
                state: pressed,
                ..
            } => state.keys.push((
                key,
                matches!(pressed, WEnum::Value(wl_keyboard::KeyState::Pressed)),
            )),
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for PeerState {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { .. } => state.pointer_enters += 1,
            wl_pointer::Event::Button {
                button,
                state: pressed,
                ..
            } => state.buttons.push((
                button,
                matches!(pressed, WEnum::Value(wl_pointer::ButtonState::Pressed)),
            )),
            _ => {}
        }
    }
}

impl Dispatch<WlTouch, ()> for PeerState {
    fn event(
        state: &mut Self,
        _: &WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down { .. } => state.touch_downs += 1,
            wl_touch::Event::Cancel => state.touch_cancels += 1,
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputMethodKeyboardGrabV2, ()> for PeerState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodKeyboardGrabV2,
        event: zwp_input_method_keyboard_grab_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_input_method_keyboard_grab_v2::Event::Key { key, .. } = event {
            state.grabbed_keys.push(key);
        }
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for PeerState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_v2::Event::Activate => state.activations += 1,
            zwp_input_method_v2::Event::SurroundingText { text, .. } => {
                state.surrounding.push(text)
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTextInputV3, ()> for PeerState {
    fn event(
        state: &mut Self,
        text_input: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { .. } => {
                text_input.enable();
                let end = TYPED.len() as i32;
                text_input.set_surrounding_text(TYPED.into(), end, end);
                text_input.commit();
            }
            zwp_text_input_v3::Event::CommitString { text: Some(text) } => {
                state.committed.push(text)
            }
            _ => {}
        }
    }
}

delegate_noop!(PeerState: WlCompositor);
delegate_noop!(PeerState: WlShmPool);
delegate_noop!(PeerState: ExtSessionLockManagerV1);
delegate_noop!(PeerState: ZwpInputMethodManagerV2);
delegate_noop!(PeerState: ZwpTextInputManagerV3);
delegate_noop!(PeerState: ignore WlShm);
delegate_noop!(PeerState: ignore WlBuffer);
delegate_noop!(PeerState: ignore WlSurface);
delegate_noop!(PeerState: ignore WlSeat);
delegate_noop!(PeerState: ignore WlOutput);
