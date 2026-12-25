// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! While the session is locked, a popup cannot take the keyboard or the
//! pointer, and no drag starts.
//!
//! - A client that asks for a grabbing `xdg_popup` on its own window while
//!   locked (in the Locking, Locked and Orphaned phases) is answered
//!   `popup_done`, gets no keyboard enter and none of the keys typed into the
//!   lock surface; no seat grab is set.
//! - A popup grab taken before the lock, on either seat, is ended at lock entry.
//! - A drag naming the serial of a press on the lock surface does not start.
//!
//! The lock client is a second, minimal connection (ext-session-lock-v1, a
//! keyboard and a pointer on every seat). The harness has no world loop (its
//! host is a `TestHost`, not the `Orchestrator` the loop functions take), so
//! the test calls the production seat functions of lock entry and of each
//! locked pass, `world::comp::session_lock::release_seats` and
//! `keep_keyboard_on_lock`, and confirms the lock as the policy does. For the
//! same reason the click is delivered to the lock surface directly, not
//! through `session_lock::hit`.

use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use dispatcher::state::Dispatch as Engine;
use dispatcher::wayland::sessionlock::Phase;
use smithay::input::keyboard::KeyboardHandle;
use smithay::input::pointer::{ButtonEvent, MotionEvent};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerSurface;
use smithay::utils::{Point, SERIAL_COUNTER, Serial};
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
use wayland_protocols::xdg::shell::client::{xdg_popup::XdgPopup, xdg_surface::XdgSurface};

const EV_A: u32 = 30;
const BTN_LEFT: u32 = 0x110;
/// The harness client's seats ([`testkit::TestClient::seat`]).
const PRIMARY: usize = 0;
const AGENT: usize = 1;

#[derive(Default)]
struct LockState {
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
}

struct LockClient {
    conn: Connection,
    queue: EventQueue<LockState>,
    qh: QueueHandle<LockState>,
    state: LockState,
    registry: WlRegistry,
    syncs_sent: u64,
    files: Vec<File>,
    /// The lock, its surface and its lock surface, once [`Self::lock`] ran.
    objects: Option<(ExtSessionLockV1, WlSurface, ExtSessionLockSurfaceV1)>,
}

impl LockClient {
    fn connect(h: &mut Harness) -> Self {
        let (server_end, client_end) = UnixStream::pair().expect("socketpair");
        h.attach_external(server_end);
        client_end.set_nonblocking(true).unwrap();
        let conn = Connection::from_socket(client_end).expect("wayland-client");
        let queue = conn.new_event_queue::<LockState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut client = Self {
            conn,
            queue,
            qh,
            state: LockState::default(),
            registry,
            syncs_sent: 0,
            files: Vec::new(),
            objects: None,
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
                Err(e) => panic!("lock client read failed: {e}"),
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
            assert!(Instant::now() < deadline, "lock client sync timed out");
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

    /// Lock the session and give the harness output a drawn lock surface,
    /// with a keyboard and a pointer on every seat.
    fn lock(&mut self, h: &mut Harness) {
        let seats: Vec<(u32, u32)> = self
            .state
            .globals
            .iter()
            .filter(|(_, interface, _)| interface == "wl_seat")
            .map(|(name, _, version)| (*name, *version))
            .collect();
        for (name, version) in seats {
            let seat: WlSeat = self.registry.bind(name, version.min(7), &self.qh, ());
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
        self.objects = Some((lock, surface, lock_surface));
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

/// The window's client, its window, and the serial of its keyboard enter.
struct Desk {
    h: Harness,
    xdg: XdgSurface,
    serial: u32,
}

fn desk() -> Desk {
    let mut h = Harness::new();
    h.client.bind_keyboards();
    h.client.bind_data_devices();
    h.roundtrip();
    assert_eq!(h.client.seat_count(), 2, "the primary and the agent seat");
    let (window, xdg, _toplevel) = h.mapped_toplevel(64, 48);
    h.focus_keyboard(&window);
    h.focus_agent_keyboard(&window);
    let serial = h
        .client
        .state
        .keyboard_enter_serial
        .expect("the window had the keyboard");
    Desk { h, xdg, serial }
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

/// Lock entry as the policy runs it on the seats (production
/// `release_seats`, then the locked pass's `keep_keyboard_on_lock`), and, if
/// `confirm`, the `locked` confirmation once the lock frame presented.
fn lock(d: &mut Desk, locker: &mut LockClient, confirm: bool) {
    locker.lock(&mut d.h);
    let state = &mut d.h.wire.state;
    assert!(state.session_lock.phase().active(), "the lock was accepted");
    world::comp::session_lock::release_seats(state, 0);
    world::comp::session_lock::keep_keyboard_on_lock(state);
    if confirm {
        let output = d.h.wire.inner.output.name();
        let lock = &mut d.h.wire.state.session_lock;
        lock.mark_built(&output);
        lock.mark_presented(&output);
        assert!(lock.confirm_if_presented([output.as_str()]));
    }
    locker.settle(&mut d.h);
    assert_eq!(locker.state.locked, confirm);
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

/// Clear what the window's client has seen from the seats.
fn forget(d: &mut Desk) {
    let state = &mut d.h.client.state;
    state.keyboard_enter_serial = None;
    state.enter_serial = None;
    state.buttons.clear();
    state.keys.clear();
    state.popup_dones = 0;
}

/// Every lock rule broken since [`forget`]: the window's client got a
/// keyboard enter, pointer input or a key; a seat grab is in force; the
/// primary keyboard is off the lock surface (or nothing, with none); the
/// lock surface missed the key. `popup_dones` is what the window's client
/// must have been sent. A key is typed on the primary seat.
fn broken_rules(d: &mut Desk, locker: Option<&mut LockClient>, popup_dones: u64) -> Vec<String> {
    let mut broken: Vec<String> = Vec::new();
    // The locked pass that follows.
    world::comp::session_lock::keep_keyboard_on_lock(&mut d.h.wire.state);
    d.h.roundtrip();
    let state = &d.h.wire.state;
    let lock_surface = server_lock_surface(&d.h);
    let keyboard = state.seat.seat.get_keyboard().unwrap();
    if keyboard.current_focus() != lock_surface {
        broken.push(format!(
            "the keyboard is on {:?}, not the lock surface {lock_surface:?}",
            keyboard.current_focus()
        ));
    }
    for (name, seat) in [
        ("primary", Some(&state.seat.seat)),
        ("agent", state.seat.agent.as_ref()),
    ] {
        let seat = seat.expect("the seat exists");
        if seat
            .get_keyboard()
            .is_some_and(|keyboard| keyboard.is_grabbed())
        {
            broken.push(format!("a keyboard grab is in force on the {name} seat"));
        }
        if seat
            .get_pointer()
            .is_some_and(|pointer| pointer.is_grabbed())
        {
            broken.push(format!("a pointer grab is in force on the {name} seat"));
        }
    }
    if state.popup_grab.is_some() || state.agent_popup_grab.is_some() {
        broken.push("a popup grab is kept".into());
    }
    let keys_before = locker.as_ref().map_or(0, |locker| locker.state.keys.len());
    d.h.key(EV_A + 8, true, true);
    d.h.key(EV_A + 8, false, true);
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
    if client.popup_dones != popup_dones {
        broken.push(format!(
            "the window's client got {} popup_done, not {popup_dones}",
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

fn agent_keyboard(d: &Desk) -> KeyboardHandle<Engine> {
    let agent = d.h.wire.state.seat.agent.as_ref().expect("the agent seat");
    agent.get_keyboard().expect("the agent keyboard")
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
    let mut locker = LockClient::connect(&mut d.h);
    lock(&mut d, &mut locker, true);
    assert_eq!(d.h.wire.state.session_lock.phase(), Phase::Locked);
    assert_eq!(locker.state.keyboard_enters, 1);
    forget(&mut d);

    // A popup asking for the primary seat, with a serial from before the lock.
    let _popup = grabbing_popup(&mut d, PRIMARY);
    let mut broken = broken_rules(&mut d, Some(&mut locker), 1);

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
    let mut locker = LockClient::connect(&mut d.h);
    lock(&mut d, &mut locker, true);
    forget(&mut d);
    let agent = agent_keyboard(&d);
    let before = agent.current_focus();
    let _popup = grabbing_popup(&mut d, AGENT);
    let mut broken = broken_rules(&mut d, Some(&mut locker), 1);
    if agent.current_focus() != before {
        broken.push(format!(
            "the agent keyboard moved to {:?}",
            agent.current_focus()
        ));
    }
    assert_kept("locked, agent seat", broken);
}

#[test]
fn a_popup_is_refused_while_the_lock_waits_for_its_confirmation() {
    let mut d = desk();
    let mut locker = LockClient::connect(&mut d.h);
    lock(&mut d, &mut locker, false);
    assert_eq!(d.h.wire.state.session_lock.phase(), Phase::Locking);
    forget(&mut d);
    let _popup = grabbing_popup(&mut d, PRIMARY);
    let broken = broken_rules(&mut d, Some(&mut locker), 1);
    assert_kept("locking", broken);
}

#[test]
fn a_popup_is_refused_after_the_lock_client_dies() {
    let mut d = desk();
    let mut locker = LockClient::connect(&mut d.h);
    lock(&mut d, &mut locker, true);
    locker.die(&mut d.h);
    assert!(server_lock_surface(&d.h).is_none());
    forget(&mut d);
    let _popup = grabbing_popup(&mut d, PRIMARY);
    let broken = broken_rules(&mut d, None, 1);
    assert_kept("orphaned", broken);
}

#[test]
fn popup_grabs_from_before_the_lock_end_when_it_begins_on_both_seats() {
    let mut d = desk();
    let _primary = grabbing_popup(&mut d, PRIMARY);
    let _agent = grabbing_popup(&mut d, AGENT);
    {
        let state = &d.h.wire.state;
        assert!(state.popup_grab.is_some() && state.agent_popup_grab.is_some());
        assert!(state.seat.seat.get_keyboard().unwrap().is_grabbed());
        let agent = state.seat.agent.as_ref().unwrap();
        assert!(agent.get_keyboard().unwrap().is_grabbed());
    }
    let mut locker = LockClient::connect(&mut d.h);
    forget(&mut d);
    lock(&mut d, &mut locker, true);
    // Both popups were dismissed at lock entry.
    let broken = broken_rules(&mut d, Some(&mut locker), 2);
    assert_kept("grabs from before the lock", broken);
}

#[test]
fn a_drag_cannot_start_from_the_lock_surface_press() {
    let mut d = desk();
    let mut locker = LockClient::connect(&mut d.h);
    lock(&mut d, &mut locker, true);
    let lock_surface = server_lock_surface(&d.h).unwrap();
    // A press on the lock surface opens the seat's only implicit grab; the
    // window's client names its serial for a drag from its own window.
    let press = button(&mut d, &lock_surface, true);
    let origin = d.h.client.create_surface();
    d.h.client
        .start_drag(PRIMARY, &origin, u32::from(press), b"payload");
    d.h.roundtrip();
    locker.settle(&mut d.h);
    let mut broken = Vec::new();
    let dnd = &d.h.wire.state.dnd;
    if dnd.for_seat(surfaces::SeatKind::Human).active {
        broken.push("a drag started".to_string());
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

impl Dispatch<WlRegistry, ()> for LockState {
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

impl Dispatch<WlCallback, ()> for LockState {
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

impl Dispatch<ExtSessionLockV1, ()> for LockState {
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

impl Dispatch<ExtSessionLockSurfaceV1, ()> for LockState {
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

impl Dispatch<WlKeyboard, ()> for LockState {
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

impl Dispatch<WlPointer, ()> for LockState {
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

delegate_noop!(LockState: WlCompositor);
delegate_noop!(LockState: WlShmPool);
delegate_noop!(LockState: ExtSessionLockManagerV1);
delegate_noop!(LockState: ignore WlShm);
delegate_noop!(LockState: ignore WlBuffer);
delegate_noop!(LockState: ignore WlSurface);
delegate_noop!(LockState: ignore WlSeat);
delegate_noop!(LockState: ignore WlOutput);
