// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use smithay::backend::session::libseat::LibSeatSession;
use smithay::input::pointer::{CursorIcon, CursorImageStatus, PointerHandle};
use smithay::input::{SeatHandler, SeatState};
use smithay::reexports::input::Device as InputDevice;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::seat::WaylandFocus;

pub type AgentClients = std::sync::Arc<
    std::sync::Mutex<
        std::collections::HashMap<smithay::reexports::wayland_server::backend::ClientId, bool>,
    >,
>;

pub struct Seat<Handler: SeatHandler> {
    pub state: SeatState<Handler>,
    pub seat: smithay::input::Seat<Handler>,
    /// The independent `agent` seat. Input policy selects it explicitly;
    /// primary-seat lifecycle callbacks never substitute it for `seat`.
    pub agent: Option<smithay::input::Seat<Handler>>,
    pub agent_corner_engaged: bool,
    /// Actual human-seat event recipients, retained for the 500 ms yield window.
    pub human_surface_input: Vec<(WlSurface, std::time::Instant)>,
    pub human_input_dispatch: bool,
    /// The focused client was already told, in this hold of Alt, that viud
    /// took a chord (`Dispatch::press_taken`). Cleared when Alt goes up and
    /// when the primary keyboard focus really moves. It follows the key events
    /// viud gets: if Alt's release never comes (a keyboard unplugged, a VT
    /// switch), it stays set, and the next chord in that window is not told.
    pub alt_chord_told: bool,
    pub agent_constraint_deferred: bool,
    pub agent_unlock_restoration_location: Option<(WlSurface, Point<f64, Logical>)>,
    /// First registry decision, fixed for this connection. Dead clients are pruned
    /// on disconnect; ClientId also distinguishes reconnects and PID reuse.
    pub agent_clients: AgentClients,
    /// Late advertisements for shell clients not admitted by executable policy.
    /// These refer to `agent`, not to additional input seats.
    pub agent_shell_globals: std::collections::HashMap<
        smithay::reexports::wayland_server::backend::ClientId,
        smithay::reexports::wayland_server::backend::GlobalId,
    >,
    pub pointer_status: CursorImageStatus,
    /// Enter epoch that authorised the pointer image. `None` is compositor or
    /// tablet state, never evidence of a client cursor for a listed take.
    pub pointer_status_enter: Option<smithay::utils::Serial>,
    pub relative_pointer_manager_state: RelativePointerManagerState,
    pub pointer_constraints_state: PointerConstraintsState,
    /// `zwp_pointer_gestures_v1` global — lets the focused window client receive
    /// native touchpad pinch/swipe gestures (the canvas zoom/pan repurposes them
    /// otherwise). Held to keep the global alive for the session.
    pub pointer_gestures_state: PointerGesturesState,
    /// Compositor-forced cursor icon that overrides client `set_cursor` while set.
    /// Used by the canvas hand tool to keep the grab cursor showing even when the
    /// pointer is over a window that sets its own cursor. `None` = clients win.
    pub force_cursor: Option<CursorIcon>,
    pub unlock_restoration_location: Option<(WlSurface, Point<f64, Logical>)>,
    /// The canvas owns the pointer (hand tool): no pointer lock/confine is
    /// honoured or activated while set. Driven by `Dispatch::suspend_constraints`
    /// / `resume_constraints`, which the seat's constraint path keeps in step
    /// with the hand tool.
    pub constraints_suspended: bool,
    /// Corner supremacy: a hot corner is engaged now, written
    /// by `comp::corners` on every pointer sample.
    pub corner_engaged: bool,
    /// Attempted pointer motion is on a fullscreen panel edge.
    /// Refreshed only by relative motion; absolute input and fullscreen exit clear it.
    pub fullscreen_edge: bool,
    /// A pointer constraint was broken, or declined at creation,
    /// because a corner was engaged; `comp::corners` re-activates the focused
    /// surface's constraint once the cursor leaves every corner.
    pub constraint_deferred: bool,
    pub previous_focus: Option<WlSurface>,
    /// Primary keyboard's owning toplevel, retained across popup teardown.
    pub fullscreen_focus_root: Option<WlSurface>,
    pub libseat: Option<LibSeatSession>,
    /// Physical (libinput) keyboard devices, tracked on DeviceAdded/Removed so
    /// `led_state_changed` can mirror the xkb NumLock/CapsLock/ScrollLock state onto
    /// their hardware LEDs. Only populated on the udev backend (winit has no LEDs).
    pub keyboards: Vec<InputDevice>,
    /// Connected touch devices for the settings Display tab's claim list (udev only).
    pub touch_devices: Vec<InputDevice>,
}

impl<I> Seat<I>
where
    I: SeatHandler + 'static,
    I::KeyboardFocus: WaylandFocus + 'static,
    I: SeatHandler<KeyboardFocus = WlSurface, PointerFocus = WlSurface, TouchFocus = WlSurface>,
{
    pub fn agent_yielded(&self, surface: &WlSurface) -> bool {
        self.human_surface_input.iter().any(|(target, at)| {
            target == surface && at.elapsed() < std::time::Duration::from_millis(500)
        })
    }

    pub fn is_keyboard_focused(&self, surface: &WlSurface) -> bool {
        let Some(kb) = self.seat.get_keyboard() else {
            return false;
        };
        let Some(kb) = kb.current_focus() else {
            return false;
        };
        let Some(kb_surface) = kb.wl_surface() else {
            return false;
        };
        kb_surface.as_ref() == surface
    }

    // The three pointer-constraint helpers that used to live here moved onto
    // `Dispatch` (state.base). Upstream smithay's `PointerConstraintRef::deactivate`
    // now takes `&mut D` — it calls `PointerConstraintsHandler::remove_constraint` —
    // and a `Seat<I>` held INSIDE `D` cannot hand out a borrow of its own container.
    // `unlock_restoration_location` below is still the state they read and write.

    pub fn is_pointer_over(&self, pointer: &PointerHandle<I>, surface: &WlSurface) -> bool {
        let Some(pointer) = pointer.current_focus() else {
            return false;
        };
        let Some(pointer) = pointer.wl_surface() else {
            return false;
        };
        pointer.as_ref() == surface
    }
}
