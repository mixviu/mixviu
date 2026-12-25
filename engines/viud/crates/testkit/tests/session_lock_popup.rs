// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! While the session is locked, a popup cannot take the keyboard or the
//! pointer: a client that opens a grabbing `xdg_popup` on its own window gets
//! no keyboard enter and none of the keys typed into the lock surface, and a
//! click on the lock surface reaches the lock surface.
//!
//! The lock client is a second, minimal connection (ext-session-lock-v1, a
//! keyboard and a pointer on every seat). The harness runs no world loop, so
//! the lock's keyboard rule is applied here as `world::comp::session_lock`
//! applies it on entry and on every loop pass.

use std::fs::File;
use std::os::fd::{AsFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use smithay::input::pointer::{ButtonEvent, MotionEvent};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerSurface;
use smithay::utils::{Point, SERIAL_COUNTER};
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

const EV_A: u32 = 30;
const BTN_LEFT: u32 = 0x110;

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
    fn lock(&mut self, h: &mut Harness) -> (ExtSessionLockV1, WlSurface, ExtSessionLockSurfaceV1) {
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
        (lock, surface, lock_surface)
    }
}

/// The server's lock surface (the first output's), as
/// `session_lock::keep_keyboard_on_lock` picks it.
fn server_lock_surface(h: &Harness) -> ServerSurface {
    h.wire
        .state
        .session_lock
        .surfaces()
        .next()
        .map(|(_, lock)| lock.wl_surface().clone())
        .expect("the lock has a surface")
}

/// `world::comp::session_lock::keep_keyboard_on_lock`, which the loop runs on
/// every pass while locked: the keyboard is on a lock surface.
fn keep_keyboard_on_lock(h: &mut Harness) {
    let keyboard = h.wire.state.seat.seat.get_keyboard().unwrap();
    let current = keyboard.current_focus();
    if current
        .as_ref()
        .is_some_and(|surface| h.wire.state.session_lock.owns(surface))
    {
        return;
    }
    let target = Some(server_lock_surface(h));
    if current == target {
        return;
    }
    h.wire
        .state
        .focus_keyboard_guarded(&keyboard, target, SERIAL_COUNTER.next_serial());
}

/// The seat part of `world::comp::session_lock::enter`, then the keyboard on
/// the lock surface and the lock confirmed (`service`).
fn enter_lock(h: &mut Harness) {
    let state = &mut h.wire.state;
    assert!(state.session_lock.phase().active(), "the lock was accepted");
    let keyboard = state.seat.seat.get_keyboard().unwrap();
    keyboard.unset_grab(state);
    state.focus_keyboard_guarded(&keyboard, None, SERIAL_COUNTER.next_serial());
    let pointer = state.seat.seat.get_pointer().unwrap();
    pointer.unset_grab(state, SERIAL_COUNTER.next_serial(), 0);
    keep_keyboard_on_lock(h);
    let output = h.wire.inner.output.name();
    let lock = &mut h.wire.state.session_lock;
    lock.mark_built(&output);
    lock.mark_presented(&output);
    assert!(lock.confirm_if_presented([output.as_str()]));
}

/// A press and release over `surface`, which the locked hit test resolves
/// the pointer to (`session_lock::hit`: only lock surfaces take it).
fn click(h: &mut Harness, surface: &ServerSurface) {
    let state = &mut h.wire.state;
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
    for pressed in [true, false] {
        pointer.button(
            state,
            &ButtonEvent {
                serial: SERIAL_COUNTER.next_serial(),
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
    }
}

#[test]
fn a_popup_cannot_take_the_keyboard_or_pointer_while_the_session_is_locked() {
    let mut h = Harness::new();
    h.client.bind_keyboards();
    h.roundtrip();
    let (window, xdg, _toplevel) = h.mapped_toplevel(64, 48);
    h.focus_keyboard(&window);
    let serial = h
        .client
        .state
        .keyboard_enter_serial
        .expect("the window had the keyboard");

    let mut locker = LockClient::connect(&mut h);
    let (_lock, _surface, _lock_surface) = locker.lock(&mut h);
    enter_lock(&mut h);
    locker.settle(&mut h);
    assert!(locker.state.locked);
    let lock_surface = server_lock_surface(&h);
    let keyboard = h.wire.state.seat.seat.get_keyboard().unwrap();
    assert_eq!(keyboard.current_focus(), Some(lock_surface.clone()));
    assert_eq!(locker.state.keyboard_enters, 1);

    // From here on the window's client may receive nothing from the seat.
    h.client.state.keyboard_enter_serial = None;
    h.client.state.enter_serial = None;
    h.client.state.buttons.clear();
    h.client.state.keys.clear();

    // The window's client opens a popup and asks for an explicit grab, naming
    // a serial it was given before the lock.
    let popup_surface = h.client.create_surface();
    let (_popup_xdg, popup) = h.client.popup(&popup_surface, &xdg);
    popup.grab(h.client.seat(0), serial);
    h.client.commit(&popup_surface);
    h.roundtrip();
    locker.settle(&mut h);
    // The loop's next pass while locked.
    keep_keyboard_on_lock(&mut h);
    locker.settle(&mut h);

    // Every broken rule is reported, not only the first.
    let mut broken: Vec<String> = Vec::new();
    if let Some(serial) = h.client.state.keyboard_enter_serial {
        broken.push(format!(
            "the popup's client got a keyboard enter (serial {serial})"
        ));
    }
    if keyboard.current_focus() != Some(lock_surface.clone()) {
        broken.push(format!(
            "the keyboard left the lock surface for {:?}",
            keyboard.current_focus()
        ));
    }
    if keyboard.is_grabbed() {
        broken.push("a keyboard grab is in force".into());
    }
    if h.wire.state.seat.seat.get_pointer().unwrap().is_grabbed() {
        broken.push("a pointer grab is in force".into());
    }

    // A key typed into the lock screen.
    h.key(EV_A + 8, true, true);
    h.key(EV_A + 8, false, true);
    locker.settle(&mut h);
    if !h.client.state.keys.is_empty() {
        broken.push(format!(
            "the popup's client received keys typed while locked: {:?}",
            h.client.state.keys
        ));
    }
    if locker.state.keys != [(EV_A, true), (EV_A, false)] {
        broken.push(format!("the lock surface got keys {:?}", locker.state.keys));
    }

    // A click on the lock surface.
    click(&mut h, &lock_surface);
    h.roundtrip();
    locker.settle(&mut h);
    if h.client.state.enter_serial.is_some() || !h.client.state.buttons.is_empty() {
        broken.push(format!(
            "the popup's client got pointer events: enter {:?}, buttons {:?}",
            h.client.state.enter_serial, h.client.state.buttons
        ));
    }
    if locker.state.buttons != [(BTN_LEFT, true), (BTN_LEFT, false)]
        || locker.state.pointer_enters != 1
    {
        broken.push(format!(
            "the lock surface got {} pointer enter(s) and buttons {:?}",
            locker.state.pointer_enters, locker.state.buttons
        ));
    }
    assert!(broken.is_empty(), "while locked:\n{}", broken.join("\n"));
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
