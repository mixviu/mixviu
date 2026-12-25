// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! While the session is locked, no client but the lock's gets the keyboard
//! or the pointer:
//!
//! - a grabbing `xdg_popup` asked for while locked (Locking, Locked and
//!   Orphaned, either seat) is answered `popup_done` and takes nothing;
//! - popup grabs and focus from before the lock end at lock entry, on both
//!   seats; text-input focus follows the keyboard off the window, and agent
//!   keys reach nothing;
//! - an input method's keyboard grab is not installed while locked, and one
//!   from before the lock is ended;
//! - a drag, an xdg move or resize and a window menu do not start while
//!   locked, even naming a press held since before the lock.
//!
//! Lock entry and each locked pass are production `session_lock::service`
//! (`enter`, so `release_seats`, then `keep_keyboard_on_lock` and the
//! `locked` confirmation), run on a renderer-free policy `Loop` that is given
//! the harness's dispatch state for the call and sees the harness's output
//! and windows. Clicks are delivered to the lock surface directly: the locked
//! hit test (`session_lock::hit`) is not exercised here.

use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use dispatcher::state::Dispatch as Engine;
use dispatcher::wayland::grab::interactive::InteractiveGrab;
use dispatcher::wayland::sessionlock::Phase;
use dispatcher::wire::trait_::surface_event::WindowRequest;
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
    wl_shm_pool::WlShmPool, wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::XdgPopup,
    xdg_surface::XdgSurface,
    xdg_toplevel::{ResizeEdge, XdgToplevel},
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_keyboard_grab_v2::{self, ZwpInputMethodKeyboardGrabV2},
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::ZwpInputMethodV2,
};
use world::state::{Loader, Loop, Orchestrator};

const EV_A: u32 = 30;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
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
    /// `(button, pressed)`.
    buttons: Vec<(u32, bool)>,
    /// Keys an input method's keyboard grab received.
    grabbed_keys: Vec<u32>,
}

/// A second client on its own connection: the lock client, or an input
/// method.
struct Peer {
    conn: Connection,
    queue: EventQueue<PeerState>,
    qh: QueueHandle<PeerState>,
    state: PeerState,
    registry: WlRegistry,
    syncs_sent: u64,
    files: Vec<File>,
    /// The lock, its surface and its lock surface, once [`Self::lock`] ran.
    lock: Option<(ExtSessionLockV1, WlSurface, ExtSessionLockSurfaceV1)>,
    input_method: Option<ZwpInputMethodV2>,
    grabs: Vec<ZwpInputMethodKeyboardGrabV2>,
}

impl Peer {
    fn connect(h: &mut Harness) -> Self {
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
            syncs_sent: 0,
            files: Vec::new(),
            lock: None,
            input_method: None,
            grabs: Vec::new(),
        };
        client.settle(h);
        client
    }

    fn global(&self, interface: &str) -> (u32, u32) {
        self.state
            .globals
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

    /// Every seat this client sees, bound, the primary first.
    fn seats(&self) -> Vec<WlSeat> {
        self.state
            .globals
            .iter()
            .filter(|(_, interface, _)| interface == "wl_seat")
            .map(|(name, _, version)| self.registry.bind(*name, (*version).min(7), &self.qh, ()))
            .collect()
    }

    /// Ask to lock the session and give the harness output a drawn lock
    /// surface, with a keyboard and a pointer on every seat. The lock is
    /// accepted (Locking); the policy has not entered it yet.
    fn lock(&mut self, h: &mut Harness) {
        for seat in self.seats() {
            seat.get_keyboard(&self.qh, ());
            seat.get_pointer(&self.qh, ());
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

/// The window's client, its window, and the serial of its keyboard enter;
/// the policy `Loop`, made at the first pass.
struct Desk {
    h: Harness,
    window: WlSurface,
    xdg: XdgSurface,
    toplevel: XdgToplevel,
    serial: u32,
    // The Loop before its event loop: fields drop in order.
    policy: Option<(Loop, EventLoop<'static, Loop>)>,
}

fn desk() -> Desk {
    let mut h = Harness::new();
    h.client.bind_keyboards();
    h.client.bind_data_devices();
    h.roundtrip();
    assert_eq!(h.client.seat_count(), 2, "the primary and the agent seat");
    let (window, xdg, toplevel) = h.mapped_toplevel(64, 48);
    h.focus_keyboard(&window);
    h.focus_agent_keyboard(&window);
    let serial = h
        .client
        .state
        .keyboard_enter_serial
        .expect("the window had the keyboard");
    Desk {
        h,
        window,
        xdg,
        toplevel,
        serial,
        policy: None,
    }
}

/// A renderer-free policy `Loop` over the harness's output and windows, as
/// `tests/idle_inhibit.rs` builds one. Its own dispatch state advertises a
/// second set of globals, so it is made only once every client has bound.
fn policy_loop(h: &mut Harness) -> (Loop, EventLoop<'static, Loop>) {
    let event_loop: EventLoop<'static, Loop> = EventLoop::try_new().unwrap();
    let kernel = Default::default();
    let worlds = world::world::manager::WorldManager::new(
        world::kind::build::base::spatial(
            world::world::manager::MAIN_WORLD,
            "main",
            vec![],
            &kernel,
        ),
        world::kind::build::base::overlay(world::world::manager::KERNEL, "kernel", vec![], &kernel),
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
    let space = &mut lp.inner.host_space_mut().state;
    space.map_output(&h.wire.inner.output, (0, 0));
    for window in h.wire.inner.space.state.elements() {
        space.map_element(
            window.clone(),
            h.wire.inner.space.state.element_location(window).unwrap(),
            false,
        );
    }
    space.refresh();
    h.roundtrip();
    (lp, event_loop)
}

/// One production lock pass, `world::comp::session_lock::service`, on the
/// harness's dispatch state: lock entry on the first pass of a lock, the
/// keyboard kept on the lock surface, the `locked` confirmation once every
/// output presented.
fn pass(d: &mut Desk) {
    if d.policy.is_none() {
        d.policy = Some(policy_loop(&mut d.h));
    }
    let (lp, _) = d.policy.as_mut().unwrap();
    std::mem::swap(&mut lp.state, &mut d.h.wire.state);
    world::comp::session_lock::service(lp);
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
    pointer.button(
        state,
        &ButtonEvent {
            serial,
            time: 0,
            button: BTN_LEFT,
            state: if pressed {
                smithay::backend::input::ButtonState::Pressed
            } else {
                smithay::backend::input::ButtonState::Released
            },
        },
    );
    pointer.frame(state);
    d.h.roundtrip();
    serial
}

fn agent_keyboard(d: &Desk) -> KeyboardHandle<Engine> {
    let agent = d.h.wire.state.seat.agent.as_ref().expect("the agent seat");
    agent.get_keyboard().expect("the agent keyboard")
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

/// Every lock rule broken since [`forget`], after one more policy pass: a
/// seat, popup or input-method grab is in force; the primary keyboard or its
/// text input is off the lock surface; the agent keyboard, text input or
/// pointer is on anything; the window's client got a keyboard enter, pointer
/// input or a key typed on either seat, or a `popup_done` count outside
/// `popup_dones`; the lock surface missed the primary seat's key.
fn broken_rules(
    d: &mut Desk,
    locker: Option<&mut Peer>,
    popup_dones: std::ops::RangeInclusive<u64>,
) -> Vec<String> {
    let mut broken: Vec<String> = Vec::new();
    pass(d);
    let state = &d.h.wire.state;
    let lock_surface = server_lock_surface(&d.h);
    let primary = &state.seat.seat;
    let agent = state.seat.agent.as_ref().expect("the agent seat");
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
    if let Some(focus) = agent.get_pointer().and_then(|p| p.current_focus()) {
        broken.push(format!("the agent pointer is on {focus:?}"));
    }
    for (name, seat) in [("primary", primary), ("agent", agent)] {
        if seat.get_keyboard().is_some_and(|k| k.is_grabbed()) {
            broken.push(format!("a keyboard grab is in force on the {name} seat"));
        }
        if seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
            broken.push(format!("a pointer grab is in force on the {name} seat"));
        }
        if seat.input_method().keyboard_grabbed() {
            broken.push(format!("an input method holds the {name} keyboard"));
        }
    }
    if state.popup_grab.is_some() || state.agent_popup_grab.is_some() {
        broken.push("a popup grab is kept".into());
    }
    let keys_before = locker.as_ref().map_or(0, |locker| locker.state.keys.len());
    d.h.key(EV_A + 8, true, true);
    d.h.key(EV_A + 8, false, true);
    agent_key(d, true);
    agent_key(d, false);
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
fn a_popup_cannot_take_the_keyboard_or_pointer_while_the_session_is_locked() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d.h);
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
    let mut locker = Peer::connect(&mut d.h);
    lock(&mut d, &mut locker, true);
    forget(&mut d);
    let _popup = grabbing_popup(&mut d, AGENT);
    let broken = broken_rules(&mut d, Some(&mut locker), 1..=1);
    assert_kept("locked, agent seat", broken);
}

#[test]
fn a_popup_is_refused_while_the_lock_waits_for_its_confirmation() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d.h);
    lock(&mut d, &mut locker, false);
    forget(&mut d);
    let _popup = grabbing_popup(&mut d, PRIMARY);
    let broken = broken_rules(&mut d, Some(&mut locker), 1..=1);
    assert_kept("locking", broken);
}

#[test]
fn a_popup_is_refused_after_the_lock_client_dies() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d.h);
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
    let mut locker = Peer::connect(&mut d.h);
    forget(&mut d);
    lock(&mut d, &mut locker, true);
    // Production lock entry ends each popup grab (`popup_done` to its popup)
    // and then dismisses every popup by root again; a second `popup_done` for
    // one popup is harmless to clients, so 2 to 4 are accepted for the two.
    let broken = broken_rules(&mut d, Some(&mut locker), 2..=4);
    assert_kept("grabs from before the lock", broken);
}

#[test]
fn an_input_method_cannot_grab_the_keyboard_while_the_session_is_locked() {
    let mut d = desk();
    let mut method = Peer::connect(&mut d.h);
    method.input_method(&mut d.h);
    // Unlocked, the grab is installed and gets the keys (the positive control).
    method.grab_keyboard(&mut d.h);
    assert!(d.h.wire.state.seat.seat.input_method().keyboard_grabbed());
    d.h.key(EV_A + 8, true, false);
    d.h.key(EV_A + 8, false, false);
    method.settle(&mut d.h);
    assert_eq!(method.state.grabbed_keys, vec![EV_A, EV_A]);

    // Lock entry ends that grab; one asked for while locked is not installed.
    let mut locker = Peer::connect(&mut d.h);
    forget(&mut d);
    lock(&mut d, &mut locker, true);
    method.grab_keyboard(&mut d.h);
    method.state.grabbed_keys.clear();
    let mut broken = broken_rules(&mut d, Some(&mut locker), 0..=0);
    method.settle(&mut d.h);
    if !method.state.grabbed_keys.is_empty() {
        broken.push(format!(
            "the input method got keys typed while locked: {:?}",
            method.state.grabbed_keys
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
fn a_drag_cannot_start_from_the_lock_surface_press() {
    let mut d = desk();
    let mut locker = Peer::connect(&mut d.h);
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

/// A press held on the window since before the lock: its serial names the
/// implicit grab that move and resize ride on, and the menu press. Requests
/// naming it once the lock is accepted (before any policy pass has run)
/// start nothing.
#[test]
fn a_press_held_across_the_lock_cannot_move_resize_or_open_a_menu() {
    let mut d = desk();
    let server_window = d
        .h
        .wire
        .inner
        .space
        .state
        .elements()
        .next()
        .unwrap()
        .toplevel()
        .unwrap()
        .wl_surface()
        .clone();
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
    let mut locker = Peer::connect(&mut d.h);
    locker.lock(&mut d.h);

    let seat = d.h.client.seat(PRIMARY).clone();
    d.toplevel._move(&seat, press);
    d.toplevel.resize(&seat, press, ResizeEdge::BottomRight);
    d.toplevel.show_window_menu(&seat, press, 5, 5);
    d.h.roundtrip();

    let mut broken = Vec::new();
    let pointer = d.h.wire.state.seat.seat.get_pointer().unwrap();
    if pointer.with_grab(|_, grab| grab.is::<InteractiveGrab>()) == Some(true) {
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

delegate_noop!(PeerState: WlCompositor);
delegate_noop!(PeerState: WlShmPool);
delegate_noop!(PeerState: ExtSessionLockManagerV1);
delegate_noop!(PeerState: ZwpInputMethodManagerV2);
delegate_noop!(PeerState: ignore ZwpInputMethodV2);
delegate_noop!(PeerState: ignore WlShm);
delegate_noop!(PeerState: ignore WlBuffer);
delegate_noop!(PeerState: ignore WlSurface);
delegate_noop!(PeerState: ignore WlSeat);
delegate_noop!(PeerState: ignore WlOutput);
