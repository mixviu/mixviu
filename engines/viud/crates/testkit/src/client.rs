// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! [`TestClient`]: an in-process `wayland-client` connection.
//!
//! Never blocks: [`TestClient::read`] reads only what is already on the socket,
//! and the harness interleaves it with the server's dispatch. Configures are
//! acked as they arrive (xdg_surface and layer surface), so a test writes the
//! protocol sequence a well-behaved client sends: role, commit, roundtrip,
//! attach, commit, roundtrip.

use std::collections::HashMap;
use std::fs::File;
use std::os::fd::{AsFd, FromRawFd};
use std::os::unix::net::UnixStream;

use wayland_client::backend::WaylandError;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_callback::WlCallback,
    wl_compositor::WlCompositor,
    wl_keyboard,
    wl_keyboard::WlKeyboard,
    wl_pointer,
    wl_pointer::WlPointer,
    wl_registry::WlRegistry,
    wl_seat::WlSeat,
    wl_shm,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface,
    wl_touch::{self, WlTouch},
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::ExtSessionLockV1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_hold_v1::{self, ZwpPointerGestureHoldV1},
    zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
    zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
    zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
};
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::{self, XdgActivationTokenV1},
    xdg_activation_v1::XdgActivationV1,
};
#[path = "tablet.rs"]
pub mod tablet;
use wayland_protocols::xdg::shell::client::{
    xdg_popup::{self, XdgPopup},
    xdg_positioner::XdgPositioner,
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1, zwlr_layer_shell_v1::ZwlrLayerShellV1, zwlr_layer_surface_v1,
    zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1, zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

/// What the client's event handlers record.
#[derive(Default)]
pub struct ClientState {
    pub output_scales: Vec<i32>,
    pub output_sizes: Vec<(i32, i32)>,
    pub fractional_scales: Vec<u32>,
    /// `(layer_surface protocol id, width, height)` in receive order.
    pub layer_configure_sizes: Vec<(u32, u32, u32)>,
    pub keyboard_enter_serial: Option<u32>,
    pub activation_tokens: Vec<String>,
    pub idle_events: Vec<bool>,
    pub tablet: tablet::State,
    pub touch_focus: Option<WlSurface>,
    pub touch_motions: usize,
    /// `(name, interface, version)` of every advertised global.
    pub globals: Vec<(u32, String, u32)>,
    /// `wl_display.sync` callbacks that have come back.
    pub syncs: u64,
    pub frame_callbacks: u64,
    pub close_requests: Vec<u32>,
    /// `xdg_popup.popup_done` events received, on any popup.
    pub popup_dones: u64,
    /// Configures acked (xdg_surface and layer surface together).
    pub configures: u64,
    /// Default false preserves automatic ACK for existing fixtures. Tests may
    /// hold an xdg configure while independently controlling buffer commits.
    pub hold_xdg_configures: bool,
    /// `(xdg_surface protocol id, serial)` in receive order, including held ACKs.
    pub xdg_configures: Vec<(u32, u32)>,
    /// `(layer_surface protocol id, serial)` in receive order.
    pub layer_configures: Vec<(u32, u32)>,
    /// Latest configured width and height by layer surface protocol id.
    pub layer_sizes: HashMap<u32, (u32, u32)>,
    /// Actual toplevel configure sizes/states, associated with their object.
    pub toplevel_configures: Vec<ToplevelConfigure>,
    /// (popup protocol id, [x, y, width, height]) in receive order.
    pub popup_configures: Vec<(u32, [i32; 4])>,
    pub popup_repositioned: Vec<(u32, u32)>,
    /// The serial of the last `wl_pointer.enter`, on any bound seat.
    pub enter_serial: Option<u32>,
    pub pointer_enters: Vec<(u32, f64, f64)>,
    pub pointer_leaves: Vec<u32>,
    pub pointer_motions: usize,
    /// Focus transitions and frame boundaries by seat, in wire order.
    pub pointer_events: Vec<(usize, &'static str)>,
    /// Every `wl_pointer.button` received: `(serial, button, pressed, seat)`, with
    /// `seat` an index into the client's bound seats ([`TestClient::seat`]). The
    /// serial and that seat are what `xdg_toplevel.move` / `.resize` must name.
    pub buttons: Vec<(u32, u32, bool, usize)>,
    /// How many `wl_pointer.axis` events arrived, on any bound seat.
    pub axes: usize,
    /// `zwp_pointer_gesture_pinch_v1` events after [`TestClient::bind_pinch`]:
    /// `begin`, `end`, or `cancelled` (an end with `cancelled` set).
    pub pinches: Vec<&'static str>,
    /// Swipe and hold gesture events, after [`TestClient::bind_swipe_and_hold`].
    pub swipe_hold_events: usize,
    /// `zwp_relative_pointer_v1.relative_motion` events, after
    /// [`TestClient::bind_relative_pointer`].
    pub relative_motions: usize,
    /// Every screencopy frame's events, by the index [`TestClient::capture`] returned.
    pub frames: Vec<FrameEvents>,
    /// Dock-facing handles and their advertised app IDs.
    pub foreign_toplevels: Vec<(ZwlrForeignToplevelHandleV1, String)>,
    /// Every `wl_keyboard.key` received after [`TestClient::bind_keyboards`]:
    /// `(evdev key, pressed)`.
    pub keys: Vec<(u32, bool)>,
    /// Every `wl_keyboard` event but the keymap and repeat info, after
    /// [`TestClient::bind_keyboards`], and every selection announced, in wire
    /// order.
    pub keyboard_log: Vec<KeyboardEvent>,
    /// `(width, height)` of every lock surface configure, acked as it arrives.
    pub lock_configure_sizes: Vec<(u32, u32)>,
    /// Clipboard offers, selections and served pastes ([`crate::clipboard`]).
    pub clipboard: crate::clipboard::ClipboardState,
}

/// One entry of [`ClientState::keyboard_log`]. Keys are evdev codes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyboardEvent {
    /// The keys the enter listed as held.
    Enter(Vec<u32>),
    Leave,
    Key(u32, bool),
    /// The depressed modifier mask.
    Modifiers(u32),
    /// A clipboard selection was announced on a bound data device, with an
    /// offer or with none.
    Clipboard(bool),
    /// The same for the primary selection.
    Primary(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToplevelConfigure {
    pub toplevel: u32,
    pub size: (i32, i32),
    pub states: Vec<u32>,
}

pub struct TestClient {
    conn: Connection,
    queue: EventQueue<ClientState>,
    qh: QueueHandle<ClientState>,
    pub state: ClientState,
    registry: WlRegistry,
    syncs_sent: u64,
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    layer_shell: Option<ZwlrLayerShellV1>,
    /// Every advertised `wl_seat` (the primary and the agent seat), each with
    /// its `wl_pointer`.
    seats: Vec<(WlSeat, WlPointer)>,
    /// The first advertised `wl_output`, and `zwlr_screencopy_manager_v1`.
    output: Option<WlOutput>,
    screencopy: Option<ZwlrScreencopyManagerV1>,
    /// Pool backing files, held for the client's lifetime.
    files: Vec<File>,
    /// `wl_data_device_manager` and one data device per seat, once
    /// [`TestClient::bind_data_devices`] has run.
    pub(crate) data_manager:
        Option<wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager>,
    pub(crate) data_devices: Vec<wayland_client::protocol::wl_data_device::WlDataDevice>,
    pub(crate) primary_manager: Option<wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1>,
    pub(crate) primary_devices: Vec<wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1>,
}

impl TestClient {
    pub fn watch_fractional_scale(&self, surface: &WlSurface) -> WpFractionalScaleV1 {
        let (name, _) = find_in(&self.state.globals, "wp_fractional_scale_manager_v1");
        let manager: WpFractionalScaleManagerV1 = self.registry.bind(name, 1, &self.qh, ());
        let scale = manager.get_fractional_scale(surface, &self.qh, ());
        manager.destroy();
        scale
    }

    pub fn watch_logical_output(&self) -> ZxdgOutputV1 {
        let (name, version) = find_in(&self.state.globals, "zxdg_output_manager_v1");
        let manager: ZxdgOutputManagerV1 = self.registry.bind(name, version.min(3), &self.qh, ());
        let output = manager.get_xdg_output(self.output.as_ref().unwrap(), &self.qh, ());
        manager.destroy();
        output
    }

    pub fn activation(&self) -> XdgActivationV1 {
        let (name, _) = find_in(&self.state.globals, "xdg_activation_v1");
        self.registry.bind(name, 1, &self.qh, ())
    }

    pub fn activation_token(&self, serial: Option<u32>, surface: Option<&WlSurface>) {
        let manager = self.activation();
        let token = manager.get_activation_token(&self.qh, ());
        if let Some(serial) = serial {
            token.set_serial(serial, self.seat(0));
        }
        if let Some(surface) = surface {
            token.set_surface(surface);
        }
        token.commit();
        manager.destroy();
    }
    pub fn inhibit(&self, surface: &WlSurface) -> ZwpIdleInhibitorV1 {
        let name = self
            .state
            .globals
            .iter()
            .find(|(_, name, _)| name == "zwp_idle_inhibit_manager_v1")
            .unwrap()
            .0;
        let manager: ZwpIdleInhibitManagerV1 = self.registry.bind(name, 1, &self.qh, ());
        let inhibitor = manager.create_inhibitor(surface, &self.qh, ());
        manager.destroy();
        inhibitor
    }

    /// Ask to lock the session (ext-session-lock-v1).
    pub fn lock_session(&self) -> ExtSessionLockV1 {
        let (name, _) = find_in(&self.state.globals, "ext_session_lock_manager_v1");
        let manager: ExtSessionLockManagerV1 = self.registry.bind(name, 1, &self.qh, ());
        let lock = manager.lock(&self.qh, ());
        manager.destroy();
        lock
    }

    /// `surface` becomes `lock`'s surface on the bound output.
    pub fn lock_surface(
        &self,
        lock: &ExtSessionLockV1,
        surface: &WlSurface,
    ) -> ExtSessionLockSurfaceV1 {
        lock.get_lock_surface(
            surface,
            self.output.as_ref().expect("globals bound"),
            &self.qh,
            (),
        )
    }

    pub fn idle_notification(&self, timeout_ms: u32) -> ExtIdleNotificationV1 {
        let name = self
            .state
            .globals
            .iter()
            .find(|(_, name, _)| name == "ext_idle_notifier_v1")
            .unwrap()
            .0;
        let manager: ExtIdleNotifierV1 = self.registry.bind(name, 1, &self.qh, ());
        let notification = manager.get_idle_notification(timeout_ms, self.seat(0), &self.qh, ());
        manager.destroy();
        notification
    }
    pub fn new(stream: UnixStream) -> Self {
        stream
            .set_nonblocking(true)
            .expect("client socket nonblocking");
        let conn = Connection::from_socket(stream).expect("wayland-client over the socketpair");
        let queue = conn.new_event_queue::<ClientState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Self {
            conn,
            queue,
            qh,
            state: ClientState::default(),
            registry,
            syncs_sent: 0,
            compositor: None,
            shm: None,
            wm_base: None,
            layer_shell: None,
            seats: Vec::new(),
            output: None,
            screencopy: None,
            files: Vec::new(),
            data_manager: None,
            data_devices: Vec::new(),
            primary_manager: None,
            primary_devices: Vec::new(),
        }
    }

    /// Send everything queued. A full socket is not an error here: the next
    /// pump flushes the rest.
    pub fn flush(&mut self) {
        match self.conn.flush() {
            Ok(()) => {}
            Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => panic!("client flush failed: {e}"),
        }
    }

    /// The existing display connection, for testing native window adapters.
    pub fn connection(&self) -> Connection {
        self.conn.clone()
    }

    /// Read whatever the server has sent so far and run the handlers.
    pub fn read(&mut self) {
        if let Err(e) = self.try_read() {
            panic!("client read failed (protocol error from viud?): {e}");
        }
    }

    /// [`Self::read`] that hands back the connection's failure instead of
    /// panicking — for tests that expect viud to post a protocol error.
    pub fn try_read(&mut self) -> Result<(), WaylandError> {
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(dispatch_error)?;
        if let Some(guard) = self.queue.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(dispatch_error)?;
        Ok(())
    }

    /// The protocol error viud posted on this connection, if any.
    pub fn protocol_error(&self) -> Option<wayland_client::backend::protocol::ProtocolError> {
        self.conn.protocol_error()
    }

    /// Ask for a `wl_display.sync`; returns the `syncs` count that means it
    /// came back.
    pub fn sync(&mut self) -> u64 {
        self.conn.display().sync(&self.qh, ());
        self.syncs_sent += 1;
        self.syncs_sent
    }

    /// Bind the globals the tests use (after the first roundtrip delivered
    /// them). Panics if viud did not advertise one.
    pub fn bind_globals(&mut self) {
        let find = |interface: &str| {
            self.state
                .globals
                .iter()
                .find(|(_, name, _)| name == interface)
                .map(|(name, _, version)| (*name, *version))
                .unwrap_or_else(|| panic!("viud advertised no {interface}"))
        };
        let (name, version) = find("wl_compositor");
        self.compositor = Some(self.registry.bind(name, version.min(6), &self.qh, ()));
        let (name, _) = find("wl_shm");
        self.shm = Some(self.registry.bind(name, 1, &self.qh, ()));
        let (name, version) = find("xdg_wm_base");
        self.wm_base = Some(self.registry.bind(name, version.min(6), &self.qh, ()));
        let (name, version) = find("zwlr_layer_shell_v1");
        self.layer_shell = Some(self.registry.bind(name, version.min(4), &self.qh, ()));
        // Every seat, each with a pointer: the harness drives input through the
        // server's primary seat, and the client cannot tell which global that is
        // before binding it.
        let seats: Vec<(u32, u32)> = self
            .state
            .globals
            .iter()
            .filter(|(_, interface, _)| interface == "wl_seat")
            .map(|(name, _, version)| (*name, *version))
            .collect();
        for (name, version) in seats {
            let seat: WlSeat = self.registry.bind(name, version.min(7), &self.qh, ());
            let pointer = seat.get_pointer(&self.qh, self.seats.len());
            self.seats.push((seat, pointer));
        }
        assert!(!self.seats.is_empty(), "viud advertised no wl_seat");
        let (name, version) = find_in(&self.state.globals, "wl_output");
        self.output = Some(self.registry.bind(name, version.min(4), &self.qh, ()));
        let (name, version) = find_in(&self.state.globals, "zwlr_screencopy_manager_v1");
        self.screencopy = Some(self.registry.bind(name, version.min(3), &self.qh, ()));
    }

    /// The bound seat with this index (see [`ClientState::buttons`]).
    pub fn seat(&self, index: usize) -> &WlSeat {
        &self.seats[index].0
    }

    /// How many seats are bound (the primary seat, then the agent seat).
    pub fn seat_count(&self) -> usize {
        self.seats.len()
    }

    pub(crate) fn registry(&self) -> &WlRegistry {
        &self.registry
    }

    pub(crate) fn qh(&self) -> &QueueHandle<ClientState> {
        &self.qh
    }

    /// A `wl_keyboard` on every bound seat, recording keys in
    /// [`ClientState::keys`]. Opt-in: most tests never touch the keyboard.
    pub fn bind_keyboards(&mut self) {
        for (seat, _) in &self.seats {
            seat.get_keyboard(&self.qh, ());
        }
    }

    pub fn bind_touch(&mut self, seat: usize) {
        self.seat(seat).get_touch(&self.qh, ());
    }

    /// A pinch gesture on this seat's pointer, recording begin and end in
    /// [`ClientState::pinches`]. Opt-in.
    pub fn bind_pinch(&mut self, seat: usize) {
        let (name, version) = find_in(&self.state.globals, "zwp_pointer_gestures_v1");
        let gestures: ZwpPointerGesturesV1 = self.registry.bind(name, version.min(1), &self.qh, ());
        gestures.get_pinch_gesture(&self.seats[seat].1, &self.qh, ());
    }

    /// Swipe and hold gestures on this seat's pointer, counting their events
    /// in [`ClientState::swipe_hold_events`]. Opt-in.
    pub fn bind_swipe_and_hold(&mut self, seat: usize) {
        let (name, version) = find_in(&self.state.globals, "zwp_pointer_gestures_v1");
        let gestures: ZwpPointerGesturesV1 = self.registry.bind(name, version.min(3), &self.qh, ());
        let pointer = &self.seats[seat].1;
        gestures.get_swipe_gesture(pointer, &self.qh, ());
        assert!(version >= 3, "viud advertises pointer gestures v{version}");
        gestures.get_hold_gesture(pointer, &self.qh, ());
    }

    /// A relative pointer on this seat's pointer, counting its motions in
    /// [`ClientState::relative_motions`]. Opt-in.
    pub fn bind_relative_pointer(&mut self, seat: usize) {
        let (name, _) = find_in(&self.state.globals, "zwp_relative_pointer_manager_v1");
        let manager: ZwpRelativePointerManagerV1 = self.registry.bind(name, 1, &self.qh, ());
        manager.get_relative_pointer(&self.seats[seat].1, &self.qh, ());
    }

    /// Bind the dock protocol on demand; ordinary fixtures need no mirror.
    pub fn bind_foreign_toplevels(&mut self) {
        let (name, version) = find_in(&self.state.globals, "zwlr_foreign_toplevel_manager_v1");
        let _: ZwlrForeignToplevelManagerV1 =
            self.registry.bind(name, version.min(3), &self.qh, ());
    }

    pub fn activate_foreign(&self, app_id: &str) {
        let (handle, _) = self
            .state
            .foreign_toplevels
            .iter()
            .find(|(_, id)| id == app_id)
            .expect("the dock knows the target toplevel");
        handle.activate(self.seat(0));
    }

    pub fn create_surface(&mut self) -> WlSurface {
        self.compositor
            .as_ref()
            .expect("globals bound")
            .create_surface(&self.qh, ())
    }

    /// `surface` becomes an xdg toplevel.
    pub fn toplevel(&mut self, surface: &WlSurface) -> (XdgSurface, XdgToplevel) {
        let xdg = self
            .wm_base
            .as_ref()
            .expect("globals bound")
            .get_xdg_surface(surface, &self.qh, ());
        let toplevel = xdg.get_toplevel(&self.qh, ());
        (xdg, toplevel)
    }

    /// `surface` becomes an xdg popup of `parent`, 20x20 off its top-left.
    pub fn popup(&mut self, surface: &WlSurface, parent: &XdgSurface) -> (XdgSurface, XdgPopup) {
        let positioner = self.positioner();
        positioner.set_size(20, 20);
        positioner.set_anchor_rect(0, 0, 1, 1);
        let popup = self.popup_with_positioner(surface, Some(parent), &positioner);
        positioner.destroy();
        popup
    }

    pub fn positioner(&self) -> XdgPositioner {
        self.wm_base
            .as_ref()
            .expect("globals bound")
            .create_positioner(&self.qh, ())
    }

    pub fn popup_with_positioner(
        &self,
        surface: &WlSurface,
        parent: Option<&XdgSurface>,
        positioner: &XdgPositioner,
    ) -> (XdgSurface, XdgPopup) {
        let wm_base = self.wm_base.as_ref().expect("globals bound");
        let xdg = wm_base.get_xdg_surface(surface, &self.qh, ());
        let popup = xdg.get_popup(parent, positioner, &self.qh, ());
        (xdg, popup)
    }

    /// `surface` becomes a 100x30 layer surface on the top layer, output left
    /// to the compositor.
    pub fn layer(&mut self, surface: &WlSurface, namespace: &str) -> ZwlrLayerSurfaceV1 {
        self.layer_on_output(surface, namespace, None)
    }

    pub fn layer_on_output(
        &self,
        surface: &WlSurface,
        namespace: &str,
        output: Option<&WlOutput>,
    ) -> ZwlrLayerSurfaceV1 {
        let layer = self
            .layer_shell
            .as_ref()
            .expect("globals bound")
            .get_layer_surface(
                surface,
                output,
                zwlr_layer_shell_v1::Layer::Top,
                namespace.to_string(),
                &self.qh,
                (),
            );
        layer.set_size(100, 30);
        layer
    }

    pub fn bind_output(&self, index: usize) -> WlOutput {
        let &(name, _, version) = self
            .state
            .globals
            .iter()
            .filter(|(_, interface, _)| interface == "wl_output")
            .nth(index)
            .expect("advertised output");
        self.registry.bind(name, version.min(4), &self.qh, ())
    }

    pub fn subsurface(&self, child: &WlSurface, parent: &WlSurface) -> WlSubsurface {
        let name = self
            .state
            .globals
            .iter()
            .find(|(_, interface, _)| interface == "wl_subcompositor")
            .unwrap()
            .0;
        let manager: WlSubcompositor = self.registry.bind(name, 1, &self.qh, ());
        let sub = manager.get_subsurface(child, parent, &self.qh, ());
        manager.destroy();
        sub
    }

    /// Retire the layer role and its per-role configure observations together.
    pub fn destroy_layer(&mut self, layer: &ZwlrLayerSurfaceV1) {
        let id = protocol_id(layer);
        self.state.layer_configures.retain(|(seen, _)| *seen != id);
        self.state.layer_sizes.remove(&id);
        layer.destroy();
    }

    /// Commit `surface` with no change.
    pub fn commit(&mut self, surface: &WlSurface) {
        surface.commit();
    }

    pub fn request_frame(&self, surface: &WlSurface) {
        surface.frame(&self.qh, Frame);
        surface.commit();
    }

    pub fn set_opaque_rect(&self, surface: &WlSurface, rect: Option<(i32, i32, i32, i32)>) {
        if let Some((x, y, width, height)) = rect {
            let region = self
                .compositor
                .as_ref()
                .unwrap()
                .create_region(&self.qh, ());
            region.add(x, y, width, height);
            surface.set_opaque_region(Some(&region));
            region.destroy();
        } else {
            surface.set_opaque_region(None);
        }
    }

    pub fn set_empty_input_region(&self, surface: &WlSurface, empty: bool) {
        let compositor = self.compositor.as_ref().unwrap();
        if empty {
            let region = compositor.create_region(&self.qh, ());
            surface.set_input_region(Some(&region));
            region.destroy();
        } else {
            surface.set_input_region(None);
        }
    }

    /// Attach a fresh `width` x `height` ARGB shm buffer, damage it, commit.
    pub fn attach(&mut self, surface: &WlSurface, width: i32, height: i32) {
        let buffer = self.shm_buffer(width, height);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, width, height);
        surface.commit();
    }

    /// Attach the null buffer and commit: the client unmaps the surface.
    pub fn attach_null(&mut self, surface: &WlSurface) {
        surface.attach(None, 0, 0);
        surface.commit();
    }

    fn shm_buffer(&mut self, width: i32, height: i32) -> WlBuffer {
        self.shm_buffer_with(width, height, width * 4, wl_shm::Format::Argb8888)
            .0
    }

    /// An shm buffer of any layout, and the index of its backing file for
    /// [`Self::read_buffer`].
    pub fn shm_buffer_with(
        &mut self,
        width: i32,
        height: i32,
        stride: i32,
        format: wl_shm::Format,
    ) -> (WlBuffer, usize) {
        let size = stride * height;
        let fd = unsafe { libc::memfd_create(c"testkit".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0, "memfd_create: {}", std::io::Error::last_os_error());
        let file = unsafe { File::from_raw_fd(fd) };
        file.set_len(size as u64).expect("size the shm pool");
        let pool: WlShmPool =
            self.shm
                .as_ref()
                .expect("globals bound")
                .create_pool(file.as_fd(), size, &self.qh, ());
        let buffer = pool.create_buffer(0, width, height, stride, format, &self.qh, ());
        pool.destroy();
        self.files.push(file);
        (buffer, self.files.len() - 1)
    }

    /// The bytes of a buffer made by [`Self::shm_buffer_with`].
    pub fn read_buffer(&self, index: usize) -> Vec<u8> {
        use std::os::unix::fs::FileExt;
        let file = &self.files[index];
        let len = file.metadata().expect("shm file metadata").len() as usize;
        let mut bytes = vec![0; len];
        file.read_exact_at(&mut bytes, 0)
            .expect("read the shm file");
        bytes
    }

    /// Fill a client shm buffer before committing it.
    pub fn write_buffer(&self, index: usize, bytes: &[u8]) {
        use std::os::unix::fs::FileExt;
        self.files[index]
            .write_all_at(bytes, 0)
            .expect("write shm buffer");
    }

    /// `zwlr_screencopy_manager_v1.capture_output` (or `_region` with `region`
    /// as `(x, y, width, height)` in output-local logical coordinates) of the
    /// first `wl_output`. Its events land in [`ClientState::frames`] under the
    /// returned index.
    pub fn capture(
        &mut self,
        region: Option<(i32, i32, i32, i32)>,
    ) -> (ZwlrScreencopyFrameV1, usize) {
        self.capture_with(region, false)
    }

    /// [`capture`](Self::capture) with `overlay_cursor` chosen (`capture` asks
    /// for no cursor, as grim does by default).
    pub fn capture_with(
        &mut self,
        region: Option<(i32, i32, i32, i32)>,
        overlay_cursor: bool,
    ) -> (ZwlrScreencopyFrameV1, usize) {
        let cursor = i32::from(overlay_cursor);
        let manager = self.screencopy.as_ref().expect("globals bound");
        let output = self.output.as_ref().expect("globals bound");
        let index = self.state.frames.len();
        self.state.frames.push(FrameEvents::default());
        let frame = match region {
            None => manager.capture_output(cursor, output, &self.qh, index),
            Some((x, y, w, h)) => {
                manager.capture_output_region(cursor, output, x, y, w, h, &self.qh, index)
            }
        };
        (frame, index)
    }
}

impl Dispatch<WlTouch, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down { surface, .. } => state.touch_focus = Some(surface),
            wl_touch::Event::Motion { .. } => state.touch_motions += 1,
            wl_touch::Event::Up { .. } | wl_touch::Event::Cancel => state.touch_focus = None,
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGesturePinchV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGesturePinchV1,
        event: zwp_pointer_gesture_pinch_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { .. } => state.pinches.push("begin"),
            zwp_pointer_gesture_pinch_v1::Event::End { cancelled: 0, .. } => {
                state.pinches.push("end")
            }
            zwp_pointer_gesture_pinch_v1::Event::End { .. } => state.pinches.push("cancelled"),
            _ => {}
        }
    }
}

delegate_noop!(ClientState: ignore ZwpPointerGesturesV1);
delegate_noop!(ClientState: ignore ZwpRelativePointerManagerV1);

impl Dispatch<ZwpPointerGestureSwipeV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGestureSwipeV1,
        _: zwp_pointer_gesture_swipe_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.swipe_hold_events += 1;
    }
}

impl Dispatch<ZwpPointerGestureHoldV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGestureHoldV1,
        _: zwp_pointer_gesture_hold_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.swipe_hold_events += 1;
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { .. } = event {
            state.relative_motions += 1;
        }
    }
}

pub(crate) fn find_in(globals: &[(u32, String, u32)], interface: &str) -> (u32, u32) {
    globals
        .iter()
        .find(|(_, name, _)| name == interface)
        .map(|(name, _, version)| (*name, *version))
        .unwrap_or_else(|| panic!("viud advertised no {interface}"))
}

fn dispatch_error(e: wayland_client::DispatchError) -> WaylandError {
    match e {
        wayland_client::DispatchError::Backend(e) => e,
        other => panic!("client dispatch failed: {other}"),
    }
}

/// What one screencopy frame has been told.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameEvents {
    /// `buffer`: (wl_shm format code, width, height, stride).
    pub buffer: Option<(u32, u32, u32, u32)>,
    pub buffer_done: bool,
    pub flags: Option<u32>,
    pub damage: Vec<(u32, u32, u32, u32)>,
    pub ready: bool,
    pub failed: bool,
}

impl Dispatch<ZwlrScreencopyFrameV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _frame: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        index: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let record = &mut state.frames[*index];
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                let format = match format {
                    wayland_client::WEnum::Value(f) => f as u32,
                    wayland_client::WEnum::Unknown(f) => f,
                };
                record.buffer = Some((format, width, height, stride));
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => record.buffer_done = true,
            zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                record.flags = Some(match flags {
                    wayland_client::WEnum::Value(f) => f.bits(),
                    wayland_client::WEnum::Unknown(f) => f,
                });
            }
            zwlr_screencopy_frame_v1::Event::Damage {
                x,
                y,
                width,
                height,
            } => {
                record.damage.push((x, y, width, height));
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => record.ready = true,
            zwlr_screencopy_frame_v1::Event::Failed => record.failed = true,
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, ()> for ClientState {
    fn event(
        state: &mut Self,
        _registry: &WlRegistry,
        event: wayland_client::protocol::wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wayland_client::protocol::wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((name, interface, version));
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for ClientState {
    wayland_client::event_created_child!(ClientState, ZwlrForeignToplevelManagerV1, [
        0 => (ZwlrForeignToplevelHandleV1, ())
    ]);

    fn event(
        state: &mut Self,
        _manager: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            state.foreign_toplevels.push((toplevel, String::new()));
        }
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                state
                    .foreign_toplevels
                    .iter_mut()
                    .find(|(candidate, _)| candidate == handle)
                    .expect("the manager announced this handle")
                    .1 = app_id;
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                state
                    .foreign_toplevels
                    .retain(|(candidate, _)| candidate != handle);
                handle.destroy();
            }
            _ => {}
        }
    }
}

struct Frame;

impl Dispatch<WlCallback, Frame> for ClientState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        _: wayland_client::protocol::wl_callback::Event,
        _: &Frame,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.frame_callbacks += 1;
    }
}

impl Dispatch<WlCallback, ()> for ClientState {
    fn event(
        state: &mut Self,
        _callback: &WlCallback,
        event: wayland_client::protocol::wl_callback::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wayland_client::protocol::wl_callback::Event::Done { .. } = event {
            state.syncs += 1;
        }
    }
}

impl Dispatch<XdgWmBase, ()> for ClientState {
    fn event(
        _state: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for ClientState {
    fn event(
        state: &mut Self,
        xdg: &XdgSurface,
        event: xdg_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.xdg_configures.push((protocol_id(xdg), serial));
            if !state.hold_xdg_configures {
                xdg.ack_configure(serial);
            }
            state.configures += 1;
        }
    }
}

impl Dispatch<XdgToplevel, ()> for ClientState {
    fn event(
        state: &mut Self,
        toplevel: &XdgToplevel,
        event: wayland_protocols::xdg::shell::client::xdg_toplevel::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        use wayland_protocols::xdg::shell::client::xdg_toplevel::Event;
        if let Event::Close = event {
            state.close_requests.push(protocol_id(toplevel));
        }
        if let Event::Configure {
            width,
            height,
            states,
        } = event
        {
            state.toplevel_configures.push(ToplevelConfigure {
                toplevel: protocol_id(toplevel),
                size: (width, height),
                states: states
                    .chunks_exact(4)
                    .map(|bytes| u32::from_ne_bytes(bytes.try_into().expect("four-byte state")))
                    .collect(),
            });
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            let id = protocol_id(layer);
            state.layer_configures.push((id, serial));
            state.layer_sizes.insert(id, (width, height));
            layer.ack_configure(serial);
            state.configures += 1;
        }
        if let zwlr_layer_surface_v1::Event::Configure { width, height, .. } = event {
            let size = (protocol_id(layer), width, height);
            state.layer_configure_sizes.push(size);
        }
    }
}

impl Dispatch<WlPointer, usize> for ClientState {
    fn event(
        state: &mut Self,
        _pointer: &WlPointer,
        event: wl_pointer::Event,
        seat: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                state.enter_serial = Some(serial);
                state
                    .pointer_enters
                    .push((protocol_id(&surface), surface_x, surface_y));
                state.pointer_events.push((*seat, "enter"));
            }
            wl_pointer::Event::Leave { surface, .. } => {
                state.pointer_leaves.push(protocol_id(&surface));
                state.pointer_events.push((*seat, "leave"));
            }
            wl_pointer::Event::Motion { .. } => state.pointer_motions += 1,
            wl_pointer::Event::Frame => state.pointer_events.push((*seat, "frame")),
            wl_pointer::Event::Button {
                serial,
                button,
                state: pressed,
                ..
            } => {
                let pressed = matches!(
                    pressed,
                    wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed)
                );
                state.buttons.push((serial, button, pressed, *seat));
                if pressed && button == 0x112 {
                    crate::clipboard::primary_middle_press(state, serial, *seat);
                }
            }
            wl_pointer::Event::Axis { .. } => state.axes += 1,
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, ()> for ClientState {
    fn event(
        state: &mut Self,
        _keyboard: &WlKeyboard,
        event: wl_keyboard::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Enter { serial, .. } = &event {
            state.keyboard_enter_serial = Some(*serial);
        }
        let logged = match &event {
            wl_keyboard::Event::Enter { keys, .. } => Some(KeyboardEvent::Enter(
                keys.chunks_exact(4)
                    .map(|key| u32::from_ne_bytes(key.try_into().unwrap()))
                    .collect(),
            )),
            wl_keyboard::Event::Leave { .. } => Some(KeyboardEvent::Leave),
            wl_keyboard::Event::Key { key, state, .. } => Some(KeyboardEvent::Key(
                *key,
                matches!(
                    state,
                    wayland_client::WEnum::Value(wl_keyboard::KeyState::Pressed)
                ),
            )),
            wl_keyboard::Event::Modifiers { mods_depressed, .. } => {
                Some(KeyboardEvent::Modifiers(*mods_depressed))
            }
            _ => None,
        };
        state.keyboard_log.extend(logged);
        if let wl_keyboard::Event::Key {
            key,
            state: pressed,
            ..
        } = event
        {
            let pressed = matches!(
                pressed,
                wayland_client::WEnum::Value(wl_keyboard::KeyState::Pressed)
            );
            state.keys.push((key, pressed));
        }
    }
}

// No events at all.
delegate_noop!(ClientState: XdgActivationV1);
impl Dispatch<XdgActivationTokenV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        object: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            state.activation_tokens.push(token);
            object.destroy();
        }
    }
}
delegate_noop!(ClientState: WlCompositor);
delegate_noop!(ClientState: wayland_client::protocol::wl_region::WlRegion);
delegate_noop!(ClientState: WlSubcompositor);
delegate_noop!(ClientState: WlSubsurface);
delegate_noop!(ClientState: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(ClientState: ignore ZwpIdleInhibitorV1);
delegate_noop!(ClientState: ignore ExtIdleNotifierV1);
delegate_noop!(ClientState: ignore ExtSessionLockManagerV1);
delegate_noop!(ClientState: ignore ExtSessionLockV1);
impl Dispatch<ExtSessionLockSurfaceV1, ()> for ClientState {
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
            state.lock_configure_sizes.push((width, height));
        }
    }
}
impl Dispatch<ExtIdleNotificationV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => state.idle_events.push(true),
            ext_idle_notification_v1::Event::Resumed => state.idle_events.push(false),
            _ => {}
        }
    }
}
delegate_noop!(ClientState: WlShmPool);
delegate_noop!(ClientState: XdgPositioner);
delegate_noop!(ClientState: ZwlrLayerShellV1);
delegate_noop!(ClientState: WpFractionalScaleManagerV1);
delegate_noop!(ClientState: ZxdgOutputManagerV1);
impl Dispatch<WpFractionalScaleV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.fractional_scales.push(scale);
        }
    }
}

impl Dispatch<ZxdgOutputV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_output_v1::Event::LogicalSize { width, height } = event {
            state.output_sizes.push((width, height));
        }
    }
}

impl Dispatch<WlOutput, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Scale { factor } = event {
            state.output_scales.push(factor);
        }
    }
}

// Events the tests do not read.
delegate_noop!(ClientState: ignore WlSurface);
delegate_noop!(ClientState: ignore WlSeat);
delegate_noop!(ClientState: ZwlrScreencopyManagerV1);
delegate_noop!(ClientState: ignore WlShm);
delegate_noop!(ClientState: ignore WlBuffer);
impl Dispatch<XdgPopup, ()> for ClientState {
    fn event(
        state: &mut Self,
        popup: &XdgPopup,
        event: xdg_popup::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let id = protocol_id(popup);
        match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => {
                state.popup_configures.push((id, [x, y, width, height]));
            }
            xdg_popup::Event::Repositioned { token } => {
                state.popup_repositioned.push((id, token));
            }
            xdg_popup::Event::PopupDone => state.popup_dones += 1,
            _ => {}
        }
    }
}

/// The client half of a proxy's id, for the server-side lookup.
pub fn protocol_id(proxy: &impl Proxy) -> u32 {
    proxy.id().protocol_id()
}
