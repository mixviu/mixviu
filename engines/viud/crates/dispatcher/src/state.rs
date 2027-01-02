// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

// #![feature(trait_alias)]

pub use protocols::fractional::state as fractional_base;
pub mod bounds;
pub mod deferred;

use crate::state::deferred::Deferred;
use crate::wayland::grab::paired::Paired;
/// Every redraw names its reason; re-exported so the
/// crates above reach it through the wrappers' own crate.
pub use protocols::redraw::schedule::RedrawReason;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::input::dnd::DndGrabHandler;
use smithay::input::keyboard::LedState;
use smithay::input::pointer::CursorImageStatus;
use smithay::input::pointer::PointerHandle;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::Weak;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::CompositorHandler;
use smithay::wayland::dmabuf::DmabufHandler;
use smithay::wayland::dmabuf::{DmabufGlobal, ImportNotifier};
use smithay::wayland::drm_syncobj::DrmSyncPointSource;
use smithay::wayland::fractional_scale::FractionalScaleHandler;
use smithay::wayland::output::OutputHandler;
use smithay::wayland::pointer_constraints::with_pointer_constraint;
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::selection::data_device::{DataDeviceHandler, WaylandDndGrabHandler};
use smithay::wayland::shell::wlr_layer::WlrLayerShellHandler;
use smithay::wayland::shell::xdg::XdgShellHandler;
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shm::ShmHandler;
use smithay::wayland::xdg_activation::XdgActivationHandler;
use std::collections::HashMap;
use x11_wm::focus as xwayland_focus;

// 1. Define the trait with your desired traits as bounds (supertraits)
pub trait DispatchWire:
    SeatHandler<PointerFocus = WlSurface>
    + XdgShellHandler
    + SelectionHandler
    + DataDeviceHandler
    + CompositorHandler
    + DmabufHandler
    + XdgDecorationHandler
    + OutputHandler
    + WlrLayerShellHandler
    + DndGrabHandler
    + FractionalScaleHandler
    + WaylandDndGrabHandler
    + XdgActivationHandler
    + ShmHandler
    + BufferHandler
    + 'static
{
}

// 2. Provide a blanket implementation for any type 'T' that satisfies the bounds
// impl<T: XdgShellHandler + SeatHandler> HandleBASE for T {}
// pub trait DispatchWire: XdgShellHandler + SeatHandler {}
// SeatHandler<KeyboardFocus = WlSurface, PointerFocus = WlSurface, TouchFocus = WlSurface>

pub struct WindowMenuPress {
    serial: smithay::utils::Serial,
    release: Option<smithay::utils::Serial>,
    button: u32,
    surface: WlSurface,
    at: std::time::Instant,
}

pub struct PopupWindowBounds {
    pub surface: WlSurface,
    pub area: Rectangle<i32, Logical>,
    pub origin: Point<i32, Logical>,
}

// ── Dispatch: the concrete, non-generic wayland protocol state ─────────────────
// The wayland dispatch type `D` IS this struct now. It defers no trait bound to a generic handler type; the seat is
// `Seat<Dispatch>`, so `impl SeatHandler for Dispatch` MUST live here (it is
// required at the struct definition). ALL the other smithay handler impls also
// live in this crate (orphan rule — see the `handler_impls` module below).
pub struct Dispatch {
    pub hover: crate::hover::Hover,
    pub last_menu_press: Option<WindowMenuPress>,
    /// A held press keeps its connection across surface destruction. None
    /// means no client still owns the press, including after lock entry.
    pub button_clients: HashMap<(PointerHandle<Dispatch>, u32), Option<ClientId>>,
    pub(crate) foreign_release: Option<Serial>,
    pub title_lower_pressed: bool,
    /// Presses the window shortcuts took, by device and button, until their releases.
    pub window_action_buttons: crate::window_actions::ShortcutPresses,
    pub dmabuf: protocols::dmabuf::state::DMABufState,
    pub clipboard: protocols::clipboard::state::Clipboard,
    pub seat: protocols::seat::state::Seat<Dispatch>,
    pub xdg_shell: protocols::xdg::shell::state::XDGShell,
    pub xdg_activation: protocols::xdg::activation::state::Activation,
    pub xdg_decoration: protocols::xdg::decoration::state::Decoration,
    pub xdg_foreign_state: protocols::xdg::foreign::state::Foreign,
    pub xdg_dialog: protocols::xdg::dialog::state::Dialog,
    pub shm: protocols::shm::state::SHMState,
    pub output: protocols::output::state::OutputState,
    pub popup: protocols::popup::state::PopupState,
    pub layershell: protocols::layershell::state::Layershell,
    pub foreign: protocols::foreign::base::ForeignToplevel,
    // `space` moved out of Dispatch: the window Space is now owned by the
    // spatial world. Smithay
    // handlers reach it via `WireTrait::host_space[_mut]`.
    pub compositor: protocols::compositor::state::Compositor,
    pub presentation: protocols::presentation::state::Presentation,
    pub viewporter: protocols::viewporter::state::Viewporter,
    pub cursor_shape: protocols::cursor::shape::state::CursorShape,
    pub fractional: protocols::fractional::state::Fractional,
    /// ext-idle-notify-v1: notifications per wl_seat, one-shot timeouts on the loop.
    pub idle_notifier: smithay::wayland::idle_notify::IdleNotifierState<Dispatch>,
    pub inhibitors: crate::idle_inhibit::Inhibitors,
    pub text_input: protocols::text::input::state::TextInput,
    pub dnd: protocols::dnd::state::DNDState,
    pub singlepixel: protocols::singlepixel::state::SinglePixel,
    /// External `zwp_tablet_manager_v2` state (tool + pad). Hand-rolled — smithay
    /// hides its tablet-seat instances and has no pad support (see `mod tablet_impls`).
    pub tablet: crate::wire::tablet::TabletState,
    /// External `xdg_session_management_v1` store: which toplevel names exist in
    /// which session id (see `mod session_impls`). Only the identity index lives
    /// here — the geometry a session restores to is the placeholder's, and the
    /// durable copy of the identity is persisted with it.
    pub session: protocols::session::store::SessionStore,
    /// Which protocol object currently manages which session id — the
    /// `replaced` / `in_use` half of session management (see `mod session_impls`).
    pub session_live: crate::wire::session::SessionLive,
    /// `xdg_toplevel_drag_v1`: which `wl_data_source` owns which drag object.
    pub toplevel_drag: protocols::dispatch::wire::drag::ToplevelDragState,
    /// Redraw scheduling, per pipe: request epoch, each output's rendered
    /// epoch and in-flight flag, and the loop wake. The kernel registers pipes
    /// and reports queue/complete; the handlers here only make requests.
    pub redraw: protocols::redraw::schedule::Schedule,
    /// XWayland: the `xwayland_shell_v1` global, the X11 window manager and the
    /// X11-side outboxes. Present whether or not Xwayland ever starts — the global
    /// has to exist before its first roundtrip (see `xwayland.factory`).
    pub xwayland: protocols::xwm::base::Xwayland,
    /// `zwp_primary_selection_device_manager_v1` (middle-click paste).
    pub primary_selection: smithay::wayland::selection::primary_selection::PrimarySelectionState,
    /// `zwlr_data_control_manager_v1` — clipboard
    /// managers and `wl-copy`/`wl-paste`. Open to every client (agentic-first).
    pub wlr_data_control: smithay::wayland::selection::wlr_data_control::DataControlState,
    /// `ext_data_control_manager_v1`, the standard
    /// successor of the wlr protocol; same store, same openness.
    pub ext_data_control: smithay::wayland::selection::ext_data_control::DataControlState,

    /// Set by a source that DISPATCHED protocol traffic this iteration, consumed by
    /// `Wire::drain_protocol`.
    ///
    /// The drain cannot live inside a source any more — wayland and X11 arrive on two,
    /// and one ordered application point is what keeps a frame's events from being
    /// applied in fd-readiness order. But the loop's per-iteration callback runs on
    /// EVERY wake, vblank-only ones included, where the drain's tail is pure allocation
    /// for no queued work (`foreign_reconcile` snapshots a title, an app id and an
    /// output list per window; the geometry mirror rebuilds a map of all of them). This
    /// marker keeps the drain on protocol traffic and nothing else — the cadence it had
    /// when it WAS a statement inside the wayland source — while still giving the two
    /// protocols one shared, ordered point.
    ///
    /// **The rule is one line: whatever WRITES a drained queue arms it, through
    /// [`arm_drain`](Self::arm_drain).** The protocol sources arm it for their own
    /// dispatch; every other writer arms it where it writes.
    ///
    /// What must NOT arm it is the input SOURCE. Marking there would run the drain on
    /// every pointer motion — the highest-frequency event there is — and its tail is
    /// pure allocation with nothing queued. That is the trade being protected, and it
    /// survives untouched: the three writers reachable from input
    /// (`PointerConstraintsHandler::remove_constraint`, the deferred constraint
    /// activation in `focus_changed`, and the `xdg_toplevel_drag_v1` settle in
    /// `dropped`/`cancelled`) arm at the write, which happens when a lock is released, a
    /// focus changes or a drag ends — none of them dense, so one extra drain apiece.
    ///
    /// They used to wait for the next protocol dispatch instead, on the argument that
    /// anything on screen produces client traffic continuously. True in practice, and it
    /// never bit — but it made every new writer a judgement call about the density of
    /// its own callers, and the list of exempt writers went stale the first time one was
    /// added (the drag settle). A rule that holds without a list is worth one drain per
    /// unlock.
    pub protocol_pending: bool,

    // Protocol outboxes — handlers record here (world-free); the rim drains them
    // after dispatch_clients + applies world effects.
    pub committed: Vec<(WlSurface, RedrawReason)>,
    /// Surface lifecycle events for the comp registry, in ARRIVAL order; the drain
    /// hands them to `WireTrait::surface_event` (see `wire::trait_::surface_event`).
    pub surface_events: Vec<crate::wire::trait_::surface_event::SurfaceEvent>,
    /// Newest serial used for a primary keyboard focus change.
    pub keyboard_focus_serial: Option<Serial>,
    pub agent_keyboard_focus_serial: Option<Serial>,
    /// Scoped provenance for focus moved by an active grab.
    pub guarded_focus: bool,
    /// Deferred world effects — window map/destroy/fullscreen, layer map/destroy,
    /// pointer-constraint restoration — in ARRIVAL order. See `state.deferred`: one
    /// queue, because separate ones can only be drained in a fixed sequence and that
    /// sequence then outranks the order things actually happened.
    pub deferred: Vec<crate::state::deferred::Deferred>,
    /// `wp_image_description_info_v1` objects whose events are sent and whose `done`
    /// is owed. `done` is a destructor event: sent inside the `get_information`
    /// handler it frees the object wayland-backend is about to give its data to
    /// (a use-after-free, viud SIGSEGV on Firefox's first query, 2026-11-09). The
    /// drain sends it after dispatch.
    pub pending_info_done: Vec<smithay::reexports::wayland_protocols::wp::color_management::v1::server::wp_image_description_info_v1::WpImageDescriptionInfoV1>,
    /// The `bool` is "was this toplevel being carried by a live
    /// `xdg_toplevel_drag_v1` at the moment it was destroyed" — sampled at
    /// destroy time rather than at drain time, since the drag may well have
    /// ended by the time the drain runs.
    /// Destroyed windows, xdg and X11 in ARRIVAL order. One buffer rather than one
    /// per protocol: these are ordered signals, and draining X11 separately meant an
    /// X11 destroy was applied after `foreign_reconcile` had already published the
    /// frame's dock state, so the window lingered there for a frame.
    /// (un)fullscreen requests, xdg and X11 in arrival order. Same reasoning.
    pub pending_dmabuf: Vec<(DmabufGlobal, Dmabuf, ImportNotifier)>,
    /// What the drain did with each import (`dmabuf.*` on the Bus).
    pub dmabuf_ledger: crate::wayland::dmabuf::ledger::Ledger,
    /// ext-session-lock-v1 (integration batch C).
    pub session_lock: crate::wayland::sessionlock::SessionLock,
    /// The layer holding the exclusive-keyboard latch (world
    /// `comp::latch`, integration F2): a popup grab rooted elsewhere is denied.
    pub exclusive_latch: Option<WlSurface>,
    pub geometries: HashMap<WlSurface, Rectangle<i32, Logical>>,
    // Outputs and logical geometry mirrored from the host Space each drain.
    pub outputs_snapshot: Vec<(smithay::output::Output, Rectangle<i32, Logical>)>,
    // Window bounds mirrored before Wayland dispatch for synchronous popup configures.
    pub(crate) popup_windows: Vec<PopupWindowBounds>,
    // Primary popup stack, installed by `establish_popup_grab`. Query its
    // live ended state: Escape and client dismissal need no later button
    // to stop guarding focus. This also distinguishes it from DnD.
    pub popup_grab: Option<smithay::desktop::PopupGrab<Dispatch>>,
    /// The agent seat's live popup grab, kept so
    /// `release_all` and a lost input authority can dismiss the agent's popups.
    /// `popup_grab` stays the primary seat's.
    pub agent_popup_grab: Option<smithay::desktop::PopupGrab<Dispatch>>,
    // Pointer-constraint restoration tokens (seat warp); drain performs them.
    // Syncobj fence sources recorded by the pre-commit hook (which has no
    // loop_handle); the rim drain inserts them via `Wire::loop_handle`.
    pub pending_blockers: Vec<(Weak<WlSurface>, DrmSyncPointSource)>,
    // Deferred pointer-constraint activate-on-focus: `focus_changed` records the newly
    // focused surface here (it can't touch the pointer inline — see that handler), and
    // the drain does the is-pointer-over check + `constraint.activate()` with the pointer
    // unlocked. `None` = nothing pending.
    pub pending_constraint_activation: Option<WlSurface>,
}

/// Timestamp for an input event the compositor produces itself, on libinput's
/// clock (`CLOCK_MONOTONIC` milliseconds, wrapped to u32).
///
/// Every event a seat sends must share one time base. Real device events carry
/// libinput's; so must synthesized releases, replayed motion, Bus-injected input
/// and focus-loss key releases. Not wall-clock time and not time since viud
/// started: either puts a synthesized event at an arbitrary offset from the
/// real ones around it. `world::seat::event_time_ms` is this one.
pub fn event_time_ms() -> u32 {
    smithay::utils::Clock::<smithay::utils::Monotonic>::new()
        .now()
        .as_millis()
}

// ── Redraw scheduling (inlined; handlers call these on Dispatch) ──────────────
impl Dispatch {
    /// Read the live popup stack: Escape and client dismissal end it without
    /// waiting for a later button event. No seat mutex is acquired here.
    pub fn in_popup_grab(&mut self) -> bool {
        // This handle has no Drop side effect; active keyboard/pointer grabs
        // retain their own clones. Release our ended bookkeeping handle.
        if self
            .popup_grab
            .as_ref()
            .is_some_and(|grab| grab.has_ended())
        {
            self.popup_grab = None;
        }
        self.popup_grab
            .as_ref()
            .is_some_and(|grab| !grab.has_ended())
    }

    /// A modal policy's entry or restore remains guarded even after its latch
    /// or grab has been unset. Preserve that cause through the queued event.
    pub fn focus_keyboard_guarded(
        &mut self,
        keyboard: &smithay::input::keyboard::KeyboardHandle<Self>,
        focus: Option<WlSurface>,
        serial: Serial,
    ) {
        let previous = self.guarded_focus;
        self.guarded_focus = true;
        self.focus_keyboard(keyboard, focus, serial);
        self.guarded_focus = previous;
    }

    pub fn note_keyboard_focus(&mut self, serial: Serial) {
        // An input wrapper may observe a change later with an older event
        // serial. Keep the strongest native barrier, including across wrap.
        if self.keyboard_focus_serial.is_none_or(|last| serial > last) {
            self.keyboard_focus_serial = Some(serial);
        }
    }

    /// viud took a press (a key or a button) that the client with the human
    /// keyboard will never see. `before` had the keyboard when it arrived.
    ///
    /// A client that saw Alt go down would see it go up with nothing between,
    /// and take that for a bare tap, which opens its menu bar. So its view of
    /// the keyboard is kept true with the one core event that ends a key
    /// sequence: a leave, then an enter that lists the held keys, at once and
    /// once for each hold of Alt. A lock surface has no menu bar and could
    /// clear its password field on the leave: under a session lock it gets none.
    ///
    /// On the wire only. The keyboard focus does not move, so nothing here
    /// calls `focus_changed`: no focus event, no Bus traffic. Like any key the
    /// client gets, the modifiers count as the person's input to that surface
    /// (`surface_input`).
    pub fn press_taken(&mut self, before: Option<&WlSurface>) {
        use smithay::input::keyboard::{KeyboardTarget, keysyms};
        use smithay::reexports::wayland_server::Resource as _;
        use smithay::wayland::input_method::InputMethodSeat as _;
        use smithay::wayland::selection::data_device::set_data_device_focus;
        use smithay::wayland::selection::primary_selection::set_primary_focus;
        let seat = self.seat.seat.clone();
        let Some(keyboard) = seat.get_keyboard() else {
            return;
        };
        let modifiers = keyboard.modifier_state();
        if self.seat.alt_chord_told
            || !modifiers.alt
            || self.session_lock.phase().active()
            || keyboard.is_grabbed()
            || seat.input_method().keyboard_grabbed()
        {
            return;
        }
        // If the press moved the focus, the new client's enter has already
        // told it that Alt is held.
        let Some(surface) = keyboard
            .current_focus()
            .filter(|surface| Some(surface) == before)
        else {
            return;
        };
        let forwarded = keyboard.forwarded_pressed_keys();
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let told = keyboard.with_pressed_keysyms(|held| {
            let held: Vec<_> = held
                .into_iter()
                .filter(|key| forwarded.contains(&key.raw_code()))
                .collect();
            // A client that did not get the press of Alt has no tap to
            // cancel, and would not get the release this enter calls for.
            if !held.iter().any(|key| {
                key.raw_syms().iter().any(|sym| {
                    matches!(
                        sym.raw(),
                        keysyms::KEY_Alt_L
                            | keysyms::KEY_Alt_R
                            | keysyms::KEY_Meta_L
                            | keysyms::KEY_Meta_R
                    )
                })
            }) {
                return false;
            }
            KeyboardTarget::leave(&surface, &seat, self, serial);
            KeyboardTarget::enter(&surface, &seat, self, held, serial);
            true
        });
        if !told {
            return;
        }
        KeyboardTarget::modifiers(&surface, &seat, self, modifiers, serial);
        self.seat.alt_chord_told = true;
        // The leave ended the client's selection offers, and Smithay sends new
        // ones only when the focused client changes. Without these a toolkit
        // that drops them could not paste until the next copy. The order on
        // the wire is that of a real focus change (`focus_changed`).
        let display = self.output.display_handle.clone();
        let client = display.get_client(surface.id()).ok();
        set_data_device_focus(&display, &seat, None);
        set_primary_focus(&display, &seat, None);
        set_data_device_focus(&display, &seat, client.clone());
        set_primary_focus(&display, &seat, client);
    }

    /// All future focus-moving paths must use this hook, including activation.
    /// Record the actual serial only after a seat's keyboard focus changes;
    /// no keyboard lock is held while recording recency.
    pub fn focus_keyboard(
        &mut self,
        keyboard: &smithay::input::keyboard::KeyboardHandle<Self>,
        focus: Option<WlSurface>,
        serial: Serial,
    ) {
        use smithay::wayland::input_method::InputMethodSeat as _;
        // While the session is locked, either seat's keyboard goes only to a
        // lock surface or to nothing: a move to any other surface is refused
        // (a keyboard on a lock surface stays there, any other goes to nothing).
        let lock = &self.session_lock;
        let focus = if lock.phase().active() && focus.as_ref().is_some_and(|s| !lock.owns_tree(s)) {
            keyboard.current_focus().filter(|s| lock.owns_tree(s))
        } else {
            focus
        };
        let guarded = self.guarded_focus;
        let primary = self.seat.seat.get_keyboard().as_ref() == Some(keyboard);
        let agent = self
            .seat
            .agent
            .as_ref()
            .filter(|seat| seat.get_keyboard().as_ref() == Some(keyboard));
        let main_grab = primary && self.seat.seat.input_method().keyboard_grabbed();
        let agent_grab = agent.is_some_and(|seat| seat.input_method().keyboard_grabbed());
        let agent = agent.is_some();
        self.guarded_focus |= keyboard.is_grabbed() || main_grab || agent_grab;
        let before = keyboard.current_focus();
        keyboard.set_focus(self, focus, serial);
        self.guarded_focus = guarded;
        if keyboard.current_focus() != before {
            if primary {
                self.note_keyboard_focus(serial);
            } else if agent
                && self
                    .agent_keyboard_focus_serial
                    .is_none_or(|last| serial > last)
            {
                self.agent_keyboard_focus_serial = Some(serial);
            }
        }
    }

    /// Animation continuation: keep an already-running cycle going for the next
    /// frame. Called from inside the scene build by perpetual sources — the
    /// parallax background re-arms this on EVERY composited frame, which is what
    /// makes the compositor free-run without any client involvement.
    ///
    /// That is exactly what exclusive pacing must stop. Gating only client
    /// commits is not enough: the background alone sustains the loop, so the
    /// pacer's cadence could never reach the flip rate. Under exclusive pacing
    /// the tagged client is the sole continuation source, and the floor watchdog
    /// (`pacer::FLOOR`) is what keeps animation alive at 30fps regardless.
    ///
    /// UI continuation is also allowed: a control may have rasterised a new
    /// page into a pipelined texture that still needs publishing. Dropping that
    /// continuation leaves the old page on screen until unrelated input.
    #[inline]
    pub fn schedule_redraw_post_vblank(&mut self, reason: RedrawReason) {
        if reason != RedrawReason::Ui && protocols::tearing::gate::engaged() {
            return;
        }
        self.redraw.request_silent_for(reason);
    }
    /// Event-driven redraw (input, window lifecycle, popups, OSK, capture …).
    ///
    /// Bus controls and input must make progress even when the paced client
    /// stops committing. Keep their reasons and wake any idle output now;
    /// outputs with a flip in flight render on their own completion. Continuous
    /// background animation remains gated in `schedule_redraw_post_vblank`, and client
    /// commits still pass through the surface admission gate.
    #[inline]
    pub fn schedule_redraw(&mut self, reason: RedrawReason) {
        self.schedule_redraw_unchecked(reason);
    }
    /// The scheduling body, bypassing the exclusive-pacing gate. Used for the
    /// pacer's own commits, which by definition must always be able to drive a
    /// frame — they are the cadence. Every call wakes the loop if any pipe is
    /// idle: a wake is idempotent (pings coalesce) and the executor renders only
    /// pipes behind the epoch, so there is nothing to suppress — and suppressing
    /// it is how paced commits once went unserviced until the floor watchdog.
    #[inline]
    pub fn schedule_redraw_unchecked(&mut self, reason: RedrawReason) {
        self.redraw.request_for(reason);
    }
    /// Unconditional wake: rescues (watchdogs, rate-cap timer) and hotplug, where
    /// an idle cycle must restart whatever the in-flight bookkeeping says.
    #[inline]
    pub fn force_redraw(&mut self, reason: RedrawReason) {
        self.redraw.force_for(reason);
    }
    /// Arm the protocol drain: something was queued that `Wire::drain_protocol` has to
    /// apply, and this wake may not be a protocol dispatch.
    ///
    /// Call it wherever a drained queue is WRITTEN. See [`protocol_pending`](Self::protocol_pending)
    /// for why the input *source* must not arm it while these individual writers must.
    #[inline]
    pub fn arm_drain(&mut self) {
        self.protocol_pending = true;
    }
    /// Primary-seat moves may restore maximised windows. Fullscreen moves and
    /// maximised resizes remain refused; the host also enforces placement state.
    /// Nothing moves or resizes while the session is locked.
    pub fn interactive_allowed(
        &self,
        surface: &smithay::wayland::shell::xdg::ToplevelSurface,
        seat: &smithay::reexports::wayland_server::protocol::wl_seat::WlSeat,
        edges: u32,
    ) -> bool {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
        if self.session_lock.phase().active() {
            return false;
        }
        let requester = smithay::input::Seat::<Dispatch>::from_resource(seat);
        if requester.is_some() && requester.as_ref() == self.seat.agent.as_ref() {
            trace!("refused agent-seat interactive move/resize");
            return false;
        }
        if requester.as_ref() != Some(&self.seat.seat) {
            return false;
        }
        if surface.with_pending_state(|state| state.states.contains(State::Fullscreen)) {
            return false;
        }
        !surface.with_committed_state(|state| {
            state.is_some_and(|state| {
                (edges != 0 && state.states.contains(State::Maximized))
                    || state.states.contains(State::Fullscreen)
            })
        })
    }
    /// An X11 `_NET_WM_MOVERESIZE`: start the interactive grab (`edges` 0 = move).
    /// Refused while the session is locked.
    pub fn x11_interactive(&mut self, window: &smithay::xwayland::X11Surface, edges: u32) {
        if self.session_lock.phase().active()
            || (edges != 0 && window.is_maximized())
            || window.is_fullscreen()
        {
            return;
        }
        let Some(surface) = window.wl_surface() else {
            return;
        };
        let handle = crate::wire::trait_::surface_event::SurfaceHandle::x11(window);
        if !crate::wayland::grab::interactive::start(self, &surface, handle, None, edges) {
            trace!("x11 move/resize without a pointer grab over the window");
        }
    }
    /// Queue a registry event and arm the drain that delivers it.
    pub fn push_surface_event(&mut self, event: crate::wire::trait_::surface_event::SurfaceEvent) {
        self.surface_events.push(event);
        self.arm_drain();
    }

    pub fn note_window_menu_press(
        &mut self,
        mut surface: WlSurface,
        serial: smithay::utils::Serial,
        button: u32,
    ) {
        while let Some(parent) = smithay::wayland::compositor::get_parent(&surface) {
            surface = parent;
        }
        self.last_menu_press = Some(WindowMenuPress {
            serial,
            release: None,
            button,
            surface,
            at: std::time::Instant::now(),
        });
    }

    pub fn note_window_menu_release(&mut self, serial: smithay::utils::Serial, button: u32) {
        if let Some(press) = self.last_menu_press.as_mut()
            && press.button == button
            && press.release.is_none()
            && self
                .seat
                .seat
                .get_pointer()
                .is_some_and(|p| p.has_grab(press.serial))
        {
            // Winit uses the last button serial, which can be this press's
            // release when the icon activates on click.
            press.release = Some(serial);
        }
    }
    /// Mark every pipe stale WITHOUT a wake, for callers that invoke the executor
    /// themselves (session resume, the off-thread publish wake).
    #[inline]
    pub fn bump_redraw_epoch(&mut self, reason: RedrawReason) {
        self.redraw.request_silent_for(reason);
    }
}

/// Establish a popup's explicit grab. Called INLINE from `XdgShellHandler::grab` (while the
/// popup is still alive — deferring it let clients tear the popup down first). The one seat
/// operation that used to deadlock from here — `is_pointer_over` via `focus_changed` inside a
/// `pointer.motion` teardown — is deferred separately (`pending_constraint_activation`), so
/// `set_grab`/`set_focus` are safe synchronously. Standard smithay popup-grab wiring: keeps
/// pointer/keyboard focus on the popup chain and dismisses it (popup_done) on an outside
/// interaction. `in_popup_grab` lets the seat press path drive this grab's buttons (see the
/// seat's button handler) without disturbing the DnD grab.
pub fn establish_popup_grab(
    dispatch: &mut Dispatch,
    surface: smithay::wayland::shell::xdg::PopupSurface,
    seat: smithay::reexports::wayland_server::protocol::wl_seat::WlSeat,
    serial: smithay::utils::Serial,
) {
    use smithay::desktop::{
        PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy,
        find_popup_root_surface,
    };
    use smithay::input::Seat;
    use smithay::input::pointer::Focus;

    let Some(seat) = Seat::<Dispatch>::from_resource(&seat) else {
        return;
    };
    let kind = PopupKind::Xdg(surface);
    let Ok(root) = find_popup_root_surface(&kind) else {
        return;
    };
    let mut grab = match dispatch.popup.state.grab_popup(root, kind, &seat, serial) {
        Ok(grab) => grab,
        Err(_) => return,
    };
    if let Some(keyboard) = seat.get_keyboard() {
        if keyboard.is_grabbed()
            && !(keyboard.has_grab(serial)
                || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
        {
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }
        dispatch.focus_keyboard_guarded(&keyboard, grab.current_grab(), serial);
        keyboard.set_grab(dispatch, PopupKeyboardGrab::new(&grab), serial);
    }
    if let Some(pointer) = seat.get_pointer() {
        if pointer.is_grabbed()
            && !(pointer.has_grab(serial)
                || pointer.has_grab(grab.previous_serial().unwrap_or(serial)))
        {
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }
        let popup = Paired(PopupPointerGrab::new(&grab));
        pointer.set_grab(dispatch, popup, serial, Focus::Keep);
    }
    if dispatch.seat.agent.as_ref() == Some(&seat) {
        dispatch.agent_popup_grab = Some(grab);
        dispatch.schedule_redraw(RedrawReason::Popup);
        return;
    }
    dispatch.popup_grab = Some(grab);
    dispatch.hover.cancel();
    dispatch.schedule_redraw(RedrawReason::Popup);
}

// ── Pointer-constraint helpers (moved down from `Seat<I>`) ────────────────────
// `PointerConstraintRef::deactivate` takes `&mut D` — it calls
// `PointerConstraintsHandler::remove_constraint`, so the constraint is dropped from
// the handler's own bookkeeping rather than merely being told to stop. A `Seat<I>`
// held INSIDE `D` cannot produce that borrow, so these live on `Dispatch`, which
// owns both halves. The state they read and write is still the seat's
// (`unlock_restoration_location`).
impl Dispatch {
    /// Deactivate any active constraint on `surface`.
    ///
    /// The unlock-restoration token is NOT returned: `deactivate` announces every
    /// deactivation through `PointerConstraintsHandler::remove_constraint`, which is
    /// where the token is harvested and queued. That is the one announcement point
    /// now, so a client destroying its own constraint restores on exactly the same
    /// path as the compositor deactivating one.
    pub fn deactivate_constraint_for(
        &mut self,
        surface: &WlSurface,
        pointer: &smithay::input::pointer::PointerHandle<Dispatch>,
    ) {
        with_pointer_constraint(surface, pointer, |c| {
            if let Some(c) = c
                && c.is_active()
            {
                c.deactivate(self, surface, pointer);
            }
        });
    }

    /// Take this surface's pending unlock-restoration token — the position the
    /// pointer must be warped to once it is free — if this surface owns one.
    pub fn take_restoration_for(
        &mut self,
        surface: &WlSurface,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let (hint_surface, hint_location) = self.seat.unlock_restoration_location.take()?;
        if &hint_surface == surface {
            return Some((hint_surface, hint_location));
        }
        self.seat.unlock_restoration_location = Some((hint_surface, hint_location));
        None
    }

    /// Focus moved: release the outgoing surface's constraint and arm the incoming
    /// one, but only while it also holds the KEYBOARD focus — a pointer lock on a
    /// window the user is not typing into is not something to re-activate silently.
    pub fn reevaluate_pointer_constraints(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<Dispatch>,
        previous: Option<&WlSurface>,
        updated: Option<&WlSurface>,
    ) {
        if let Some(old) = previous {
            self.deactivate_constraint_for(old, pointer);
        }
        let agent = self
            .seat
            .agent
            .as_ref()
            .and_then(|seat| seat.get_pointer())
            .as_ref()
            == Some(pointer);
        let keyboard_focused = |surface: &WlSurface| {
            if agent {
                self.seat
                    .agent
                    .as_ref()
                    .and_then(|seat| seat.get_keyboard())
                    .and_then(|keyboard| keyboard.current_focus())
                    .as_ref()
                    == Some(surface)
            } else {
                self.seat.is_keyboard_focused(surface)
            }
        };
        let suspended = if agent {
            self.seat.agent_corner_engaged
        } else {
            self.seat.constraints_suspended
        };
        if let Some(new_surface) = updated
            && keyboard_focused(new_surface)
            && !suspended
        {
            with_pointer_constraint(new_surface, pointer, |c| {
                if let Some(c) = c
                    && !c.is_active()
                {
                    c.activate();
                }
            });
        }
    }

    /// Raise the X11 window the pointer just entered to the top of the X stack.
    ///
    /// **This is the only lever a window manager has over which X client an ungrabbed
    /// pointer event reaches.** Xwayland turns a `wl_pointer` event into "window
    /// position + surface-local" and the X server hit-tests its own tree at the result, so where
    /// two X windows overlap — and they do, because X keeps its own layout, which owes
    /// nothing to the canvas — the STACK is the answer. There is nothing else to use:
    /// `XSendEvent` is flagged synthetic and toolkits ignore it, XTEST re-enters the same
    /// test, and geometry cannot be supplied honestly from an unbounded canvas into an
    /// `INT16` coordinate space.
    ///
    /// It is also exactly what xwayland-satellite does — `raise_to_top` in its
    /// `wl_pointer.enter` handler — which is the strongest evidence available that it is
    /// the right mechanism rather than a workaround.
    ///
    /// **Called BEFORE the enter is sent, and that ordering is load-bearing.** Raising
    /// afterwards leaves the first events of a crossing to be hit-tested against the old
    /// stack, which is how this failed the first time it was tried here. The rim calls it
    /// on pointer-focus change, ahead of `PointerHandle::motion`.
    ///
    /// Nothing may re-publish a competing order behind it: `Wire::sync_x11_stacking` used
    /// to push the canvas order every drain and undid this within a frame, which is the
    /// other reason it failed. It is gone.
    pub fn raise_x11_for_pointer(&mut self, focused: Option<&WlSurface>) {
        let Some(x11) = focused.and_then(xwayland_focus::indexed) else {
            return;
        };
        // Remembered for popup parenting: an X11 menu mostly names no parent, so the
        // window the user was last pointing at is what it belongs to.
        //
        // POPUPS ARE NOT RECORDED. The question is "which WINDOW does this chrome belong
        // to", and a menu is never that answer — it is chrome itself. `parent_offset`
        // resolves a parent among Space elements, which a tracked popup is not, so
        // recording one leaves the next tooltip unable to resolve a parent at all.
        //
        // Anchoring to the toplevel instead is exact, not an approximation: every X11
        // toplevel sits at `shell::X11_ORIGIN`, so a child's offset from it is that
        // child's own absolute X position, the same number a chained lookup would give.
        //
        // Answered from the surface alone, since this runs world-free. The RAISE below
        // still happens for popups — stacking is a separate question.
        if !protocols::window::ident::is_popup_x11_surface(&x11) {
            self.xwayland.map_position_parent_hover = Some(x11.window_id());
        }
        let Some(xwm) = self.xwayland.xwm.as_mut() else {
            return;
        };
        if let Err(err) = xwm.raise_window(&x11) {
            warn!("x11 raise for pointer failed: {err:?}");
        }
    }

    /// Map a new X11 window at the BOTTOM of the X stack.
    ///
    /// So it cannot take pointer events from whatever the pointer is already on before
    /// the pointer has reached it — [`raise_x11_for_pointer`](Self::raise_x11_for_pointer)
    /// is what brings it up, and only when the pointer actually arrives. satellite does
    /// the same thing, stacking `Below` in its `MapRequest` handler.
    fn lower_new_x11(&mut self, window: &smithay::xwayland::X11Surface) {
        let Some(xwm) = self.xwayland.xwm.as_mut() else {
            return;
        };
        if let Err(err) = xwm.lower_window(window) {
            warn!("x11 lower on map failed: {err:?}");
        }
    }

    /// Finish the capture of a clipboard whose owner just went away: admit what the
    /// worker finished, then drain each read still in flight to EOF in place. Safe
    /// without blocking: the owner's exit closed every write end, so the pipes drain
    /// straight to EOF (see `SelectionHandler::selection_source_destroyed`).
    pub fn finish_capture(&mut self) {
        // First, whatever the worker finished but the drain has not picked up yet.
        let ready = self
            .clipboard
            .worker
            .as_ref()
            .map(|worker| worker.collect())
            .unwrap_or_default();
        for done in ready {
            self.clipboard.capture.admit(
                done.generation,
                done.order,
                done.mime,
                done.bytes,
                protocols::clipboard::policy::BUDGET,
            );
        }
        let mut readers = self
            .clipboard
            .worker
            .as_ref()
            .map(|worker| worker.reclaim())
            .unwrap_or_default();
        for reader in readers.iter_mut() {
            // What the budget has left, not the whole budget: flavors are finished
            // one at a time here, and each is admitted before the next is read, so
            // `used` is the running total. Passing the full budget instead would let
            // every remaining flavor buffer all of it before `admit` refused it.
            let headroom = self
                .clipboard
                .capture
                .headroom(protocols::clipboard::policy::BUDGET);
            if !matches!(
                protocols::clipboard::pump::pump(reader, headroom),
                protocols::clipboard::pump::Pump::Eof
            ) {
                // Blocked means somebody else still holds the write end (a forked
                // child); nothing more will arrive for us. Don't spin — drop it.
                continue;
            }
            let bytes = std::mem::take(&mut reader.buffer);
            self.clipboard.capture.admit(
                reader.generation,
                reader.order,
                reader.mime.clone(),
                bytes,
                protocols::clipboard::policy::BUDGET,
            );
        }
    }

    /// A client set the clipboard on the AGENT seat. Nothing gives that seat keyboard
    /// focus, so its selection would be offered to no one: install a compositor offer
    /// on the primary seat with the same flavors, marked [`AGENT_SELECTION`]. A paste
    /// against it is answered by the agent-seat client (`send_selection`), and the
    /// capture snapshots that client so the copy survives it, exactly as an X11
    /// owner is mirrored. A cleared agent selection clears the mirror, and only the
    /// mirror: a primary-seat copy made since is left alone.
    ///
    /// [`AGENT_SELECTION`]: crate::state::xwm_impls::AGENT_SELECTION
    pub fn mirror_agent_selection(
        &mut self,
        source: Option<smithay::wayland::selection::SelectionSource>,
    ) {
        use crate::state::xwm_impls::AGENT_SELECTION;
        let dh = self.output.display_handle.clone();
        let seat = self.seat.seat.clone();
        let Some(source) = source else {
            if self.mirrors_agent() {
                trace!("agent-seat clipboard cleared; clearing its primary-seat mirror");
                smithay::wayland::selection::data_device::clear_data_device_selection::<Dispatch>(
                    &dh, &seat,
                );
            }
            return;
        };
        let mime_types = source.mime_types();
        // Invalidate FIRST, as every copy does, so a late capture of the previous
        // clipboard cannot refill the slot.
        let generation = self.clipboard.capture.arm(mime_types.len());
        if let Some(worker) = self.clipboard.worker.as_ref() {
            worker.arm(generation);
        }
        let ordered = protocols::clipboard::policy::ordered(&mime_types);
        trace!(
            "clipboard copy on the agent seat mirrored to the primary seat \
             generation={generation} flavors={}",
            mime_types.len()
        );
        smithay::wayland::selection::data_device::set_data_device_selection::<Dispatch>(
            &dh,
            &seat,
            mime_types,
            AGENT_SELECTION,
        );
        // Deferred like a wayland copy: smithay installs the agent-seat selection
        // after this hook returns, and the capture reads it from there.
        self.clipboard.pending_capture = Some((generation, ordered));
    }

    /// Whether the primary seat's offer is the mirror of an agent-seat clipboard.
    pub fn mirrors_agent(&self) -> bool {
        let held = smithay::wayland::selection::data_device::current_data_device_selection_userdata::<
            Dispatch,
        >(&self.seat.seat);
        held.is_some_and(|user_data| *user_data == crate::state::xwm_impls::AGENT_SELECTION)
    }

    /// The agent-seat clipboard owner is gone (or cannot answer): replace the
    /// primary seat's mirror with what was captured, in one transition, or clear
    /// it. The agent twin of `retire_x11_selection`. Guarded on the primary seat
    /// still holding the mirror, so a later primary-seat copy is never overwritten.
    pub fn retire_agent_selection(&mut self) {
        if !self.mirrors_agent() {
            return;
        }
        let dh = self.output.display_handle.clone();
        let seat = self.seat.seat.clone();
        let mime_types = self.clipboard.capture.mime_types();
        if mime_types.is_empty() {
            trace!("agent-seat clipboard owner gone with nothing captured");
            smithay::wayland::selection::data_device::clear_data_device_selection::<Dispatch>(
                &dh, &seat,
            );
            return;
        }
        let generation = self.clipboard.capture.generation();
        info!(
            "clipboard persisted across agent-seat owner exit generation={generation} \
             captured={} bytes={} mimes={mime_types:?}",
            mime_types.len(),
            self.clipboard.capture.used()
        );
        if let Some(xwm) = self.xwayland.xwm.as_mut()
            && let Err(err) = xwm.new_selection(
                smithay::wayland::selection::SelectionTarget::Clipboard,
                Some(mime_types.clone()),
            )
        {
            warn!("failed to claim the x11 selection for the persisted clipboard: {err:?}");
        }
        smithay::wayland::selection::data_device::set_data_device_selection::<Dispatch>(
            &dh, &seat, mime_types, generation,
        );
    }

    /// The X11 clipboard owner is gone — hand over what we captured, or clear.
    ///
    /// The parity half of `SelectionHandler::selection_source_destroyed`, which is what
    /// smithay asks us when a WAYLAND owner dies. X11 has no equivalent hook: nothing
    /// asks, so the three places that learn the X owner is gone call this instead —
    /// `XwmHandler::cleared_selection`, the failed-read path in
    /// `SelectionHandler::send_selection`, and `xwayland::died`.
    ///
    /// A REPLACEMENT, not a clear followed by a set. `set_data_device_selection` swaps
    /// the selection in one transition, so clients see a fresh offer with the surviving
    /// flavors — never `wl_data_device.selection(nil)` and then a new offer, which is a
    /// clipboard visibly blinking out and a paste racing the gap. That is exactly the
    /// shape smithay went to trouble to give the wayland path, and the only reason X11
    /// did not have it is that nobody was doing the capture.
    ///
    /// The new offer carries the capture's GENERATION as its user data rather than
    /// `X11_SELECTION`, which is what re-routes later pastes: from "ask the X server" to
    /// "serve from the slot", for wayland and X11 readers alike.
    ///
    /// Ownership is re-announced to the X server too, when there still is one. The X
    /// client that owned the selection took it with it when it died, so without a fresh
    /// `SetSelectionOwner` an X client pasting would find no owner and get nothing — the
    /// persisted clipboard would be visible to wayland clients only.
    ///
    /// Guarded on the seat still naming an X11 owner, so a wayland client that copied in
    /// the meantime is not overwritten: its copy already replaced this selection, and
    /// this is a late notification about a clipboard nobody holds any more.
    pub fn retire_x11_selection(&mut self) {
        let mirrored = {
            let held =
                smithay::wayland::selection::data_device::current_data_device_selection_userdata::<
                    Dispatch,
                >(&self.seat.seat);
            held.is_some_and(|user_data| *user_data == crate::state::xwm_impls::X11_SELECTION)
        };
        if !mirrored {
            return;
        }
        let dh = self.output.display_handle.clone();
        let seat = self.seat.seat.clone();
        let mime_types = self.clipboard.capture.mime_types();
        if mime_types.is_empty() {
            trace!("x11 clipboard owner gone with nothing captured");
            smithay::wayland::selection::data_device::clear_data_device_selection::<Dispatch>(
                &dh, &seat,
            );
            return;
        }
        let generation = self.clipboard.capture.generation();
        info!(
            "clipboard persisted across x11 owner exit generation={generation} \
             captured={} advertised={} bytes={} mimes={mime_types:?}",
            mime_types.len(),
            self.clipboard.capture.advertised(),
            self.clipboard.capture.used()
        );
        if let Some(xwm) = self.xwayland.xwm.as_mut()
            && let Err(err) = xwm.new_selection(
                smithay::wayland::selection::SelectionTarget::Clipboard,
                Some(mime_types.clone()),
            )
        {
            warn!("failed to claim the x11 selection for the persisted clipboard: {err:?}");
        }
        smithay::wayland::selection::data_device::set_data_device_selection::<Dispatch>(
            &dh, &seat, mime_types, generation,
        );
    }

    /// Drop the constraint under the pointer outright and forget any restoration —
    /// the canvas taking over the pointer, where there is no surface to give it back to.
    pub fn abandon_active_constraint(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<Dispatch>,
    ) {
        if let Some(surface) = pointer.current_focus() {
            self.deactivate_constraint_for(&surface, pointer);
        }
        // After the deactivate, so the token `remove_constraint` may have just queued
        // is dropped too: the canvas is not giving the pointer back to a surface.
        //
        // RETAIN, never `clear`. This queue used to be a dedicated `pending_restoration`
        // holding nothing but these tokens, so emptying it was the whole intent; it now
        // carries every deferred world effect, and clearing it would drop the frame's
        // window maps, destroys and layer events on the floor because the user grabbed
        // the canvas. Only this variant is ours to discard.
        self.deferred.retain(|d| {
            !matches!(
                d,
                Deferred::PointerRestore {
                    seat: surfaces::SeatKind::Human,
                    ..
                }
            )
        });
        self.seat.unlock_restoration_location = None;
    }

    /// The hand tool took the pointer: drop the active constraint and refuse to
    /// activate another (a game re-requests its lock the instant it is unlocked)
    /// until [`resume_constraints`](Self::resume_constraints).
    pub fn suspend_constraints(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<Dispatch>,
    ) {
        self.hover.cancel();
        self.seat.constraints_suspended = true;
        self.abandon_active_constraint(pointer);
    }

    /// The hand tool is off: honour constraints again, and arm the one under the
    /// pointer now if its surface also holds the keyboard — the same terms as a
    /// freshly requested one.
    pub fn resume_constraints(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<Dispatch>,
    ) {
        self.seat.constraints_suspended = false;
        if let Some(surface) = pointer.current_focus()
            && self.seat.is_keyboard_focused(&surface)
        {
            with_pointer_constraint(&surface, pointer, |c| {
                if let Some(c) = c
                    && !c.is_active()
                {
                    c.activate();
                }
            });
        }
    }
}

// ── SeatHandler for Dispatch (REQUIRED here: `Seat<Dispatch>` field) ──────────
// Inlined from seat.dispatch / seat.focus. Selection offers follow focus before
// the input event that caused it reaches the client.
impl SeatHandler for Dispatch {
    fn surface_input(&mut self, seat: &Seat<Self>, surface: &WlSurface) {
        self.note_forwarded_input(
            seat == &self.seat.seat && self.seat.human_input_dispatch,
            surface,
        );
        if seat != &self.seat.seat || !self.seat.human_input_dispatch {
            return;
        }
        use smithay::reexports::wayland_server::Resource;
        let now = std::time::Instant::now();
        self.seat.human_surface_input.retain(|(target, at)| {
            target.is_alive()
                && now.duration_since(*at) < std::time::Duration::from_millis(500)
                && target != surface
        });
        self.seat.human_surface_input.push((surface.clone(), now));
    }
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat.state
    }

    fn cursor_image(&mut self, seat: &Seat<Self>, image: CursorImageStatus) {
        // Only the primary seat accepts client cursor artwork. The agent
        // cursor and label are compositor-owned, drawn by seat::pointer::draw.
        if *seat != self.seat.seat {
            return;
        }
        self.seat.pointer_status = image;
        // `cursor_image` also runs inside pointer focus transitions while the
        // pointer's inner lock is held. last_enter uses the separate Wayland
        // serial lock; querying current_focus here would deadlock.
        self.seat.pointer_status_enter = if self.dnd.for_seat(surfaces::SeatKind::Human).active {
            None
        } else {
            seat.get_pointer().and_then(|p| p.last_enter())
        };
        self.schedule_redraw(RedrawReason::Cursor);
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        if *seat == self.seat.seat {
            self.hover.cancel();
            self.seat.alt_chord_told = false;
        }
        let client = focused
            .and_then(|s| self.output.display_handle.get_client(s.id()).ok())
            // X11 PRIMARY/CLIPBOARD are global, not per-seat. Only the primary
            // seat may grant selection focus to the XWayland bridge. Passing
            // None also revokes any previous Wayland focus on the agent seat.
            // A client cannot acquire focus before being identified as XWayland:
            // xwayland::start records its id immediately after spawn, before the
            // event loop can dispatch even its registry request (src/xwayland.rs).
            .filter(|client| *seat == self.seat.seat || !protocols::xwm::base::is_xwayland(client));
        // Selection authority follows THIS seat only, before pointer delivery.
        // A first middle press reads PRIMARY immediately. Publish
        // its offer before returning to pointer delivery, not in the later drain.
        // These helpers only update selection SeatData and enqueue protocol
        // events: they do not re-enter the keyboard/pointer locks held here.
        smithay::wayland::selection::data_device::set_data_device_focus(
            &self.output.display_handle,
            seat,
            client.clone(),
        );
        smithay::wayland::selection::primary_selection::set_primary_focus(
            &self.output.display_handle,
            seat,
            client,
        );

        // X11, constraints, registry and tablet-pad focus stay primary-only.
        if *seat != self.seat.seat {
            return;
        }
        // Every focusing path (including any future xdg-activation) must
        // carry ActivationOrigin and deny cover without valid input authority.
        // Popup keyboard grabs belong to their toplevel, not new cover owners.
        if let Some(old) = self.seat.fullscreen_focus_root.take() {
            protocols::window::ident::set_keyboard_focused(&old, false);
        }
        let root = focused.map(|surface| {
            self.popup
                .state
                .find_popup(surface)
                .and_then(|popup| smithay::desktop::find_popup_root_surface(&popup).ok())
                .unwrap_or_else(|| surface.clone())
        });
        if let Some(surface) = &root {
            protocols::window::ident::set_keyboard_focused(surface, true);
        }
        self.seat.fullscreen_focus_root = root;
        let target = focused.map(crate::wire::trait_::surface_event::SurfaceHandle::resolve);
        // Capture provenance now: a grab may end before the world drains this event.
        let event = if self.guarded_focus
            || self.session_lock.phase().active()
            || self.exclusive_latch.is_some()
            || self.in_popup_grab()
        {
            crate::wire::trait_::surface_event::SurfaceEvent::GuardedFocus(target)
        } else {
            crate::wire::trait_::surface_event::SurfaceEvent::Focus(target)
        };
        self.push_surface_event(event);
        // The X11 half of focus. `KeyboardFocus` here is the plain `WlSurface`, so
        // smithay's `KeyboardTarget for X11Surface` — which does this for a compositor
        // whose focus target is an enum — is never reached, and without it the X server
        // is never told which window has the input focus: X clients would receive no
        // keyboard input at all. Read `previous_focus` BEFORE the pointer block below
        // overwrites it.
        if let Some(x11) = self
            .seat
            .previous_focus
            .as_ref()
            .and_then(xwayland_focus::indexed)
        {
            x11.set_input_focus(false);
        }
        let newly = focused.and_then(xwayland_focus::indexed);
        if let Some(x11) = newly.as_ref() {
            x11.set_input_focus(true);
            // The other half of popup parenting: a menu opened from the keyboard belongs
            // to whatever holds it.
            //
            // Guarded exactly as the hover half is, and for the same reason — this is the
            // one that was missing it. `child::parent_offset` anchors a child to the
            // TOPLEVEL, and the arithmetic is only exact because every X11 toplevel sits
            // at `shell::X11_ORIGIN`, so a child's offset from it is that child's own
            // absolute X position. Recording a MENU here makes the anchor an intermediate
            // instead, and the invariant that makes the offset right no longer holds:
            // whatever placed the menu is inherited by everything opened off it. Unity's
            // context menus take the keyboard, so their submenus anchored to the menu —
            // and a menu that itself resolved no parent is camera-centred, which is how
            // a submenu's position ends up moving with zoom and pan.
            //
            // Focus still MOVES to the menu; only its use as a placement anchor is
            // refused, which is the same split the hover half already makes.
            if !protocols::window::ident::is_popup_x11_surface(x11) {
                self.xwayland.map_position_parent_focus = Some(x11.window_id());
            }
        }
        // Publish the active window EXPLICITLY, whether or not one is focused.
        //
        // `set_input_focus` above is not enough: it issues a `SetInputFocus` only for
        // some input models (`GloballyActive` sends `WM_TAKE_FOCUS` and no focus request;
        // `None` does nothing at all), and smithay maintains `_NET_ACTIVE_WINDOW` only as
        // a REACTION to the `FocusIn`/`FocusOut` that request would have produced. So a
        // client declaring either model — which games do, wanting to manage focus
        // themselves — was never told it had been deactivated, went on believing it was
        // the active window, and kept the pointer grab that goes with that.
        //
        // Called even when nothing is focused (`None` → `_NET_ACTIVE_WINDOW` unset),
        // because that is the half that releases a fullscreen client.
        if let Some(xwm) = self.xwayland.xwm.as_mut()
            && let Err(err) = xwm.set_active_window(newly.as_ref())
        {
            warn!("x11 set_active_window failed: {err:?}");
        }

        if let Some(pointer) = seat.get_pointer() {
            // Deactivate on whatever lost keyboard focus.
            if let Some(old_focus) = self.seat.previous_focus.as_ref().cloned() {
                // Queuing is `remove_constraint`'s job now.
                self.deactivate_constraint_for(&old_focus, &pointer);
            }
            // Activate-on-focus is DEFERRED to the drain. This callback can re-enter from
            // INSIDE `pointer.motion` (a popup-grab teardown restores keyboard focus while
            // motion holds the pointer's mutex); `is_pointer_over` → `pointer.current_focus()`
            // would re-lock that same non-reentrant mutex → deadlock. The drain runs with the
            // pointer unlocked, so the pointer-over check + constraint activate are safe there.
            self.pending_constraint_activation = focused.cloned();
            self.arm_drain();
        }
        // Keyboard-only seats must retire the old cover authority too.
        self.seat.previous_focus = focused.cloned();

        // Follow keyboard focus with tablet-pad focus: `leave` the old client's pad,
        // `enter` the new one, so pad button/ring/strip/dial/mode events are gated to
        // the focused client (external zwp_tablet_pad_v2 has no smithay focus model).
        self.tablet
            .set_pad_focus(focused.cloned(), SERIAL_COUNTER.next_serial());

        self.schedule_redraw(RedrawReason::Focus);
    }

    fn led_state_changed(&mut self, seat: &Seat<Self>, led_state: LedState) {
        // The physical keyboards belong to the primary seat; the agent seat's
        // (NumLock-on) keyboard must not drive their LEDs.
        if *seat != self.seat.seat {
            return;
        }
        // Mirror the xkb NumLock/CapsLock/ScrollLock state onto the physical
        // keyboard LEDs (udev backend). `keyboards` is empty under winit, so
        // this is a no-op there.
        for device in &mut self.seat.keyboards {
            device.led_update(led_state.into());
        }
    }
}

// ── delegate_dispatch2 + ALL smithay handler impls ────────────────────────────
// Every `impl ForeignTrait for Dispatch` (the smithay handler traits, the
// wayland_server `Dispatch`/`GlobalDispatch` from `delegate_dispatch2!`, and the
// color-management protocol impls) can ONLY live in the crate that DEFINES
// `Dispatch` — the orphan rule rejects all of them downstream in wire.base. So
// the handler bodies are INLINED here, depending only on the per-protocol state
// (`*.base`) crates this crate already owns + leaf helpers (no `*.dispatch`
// crate, which would form a cycle).
smithay::delegate_dispatch2!(@interpose Dispatch);

mod color_impls {
    use super::Dispatch;
    use crate::wire::color as cm;
    use crate::wire::color::{ImageDescData, ParamsState};
    use crate::wire::colorsurf as cs;
    use smithay::reexports::wayland_protocols::wp::color_management::v1::server::{
        wp_color_management_output_v1::{self, WpColorManagementOutputV1},
        wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
        wp_color_management_surface_v1::{self, WpColorManagementSurfaceV1},
        wp_color_manager_v1::{self, WpColorManagerV1},
        wp_image_description_creator_icc_v1::{self, WpImageDescriptionCreatorIccV1},
        wp_image_description_creator_params_v1::{self, WpImageDescriptionCreatorParamsV1},
        wp_image_description_info_v1::WpImageDescriptionInfoV1,
        wp_image_description_v1::{self, WpImageDescriptionV1},
    };
    use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
    use smithay::reexports::wayland_server::{
        Client, DataInit, Dispatch as WLDispatch, DisplayHandle, GlobalDispatch, New, Resource,
    };
    use std::sync::Mutex;

    use crate::wire::tearing as tc;
    use smithay::reexports::wayland_protocols::wp::tearing_control::v1::server::{
        wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
        wp_tearing_control_v1::{self, WpTearingControlV1},
    };

    impl GlobalDispatch<WpTearingControlManagerV1, ()> for Dispatch {
        /// NOT advertised to Xwayland.
        ///
        /// `wp_tearing_control_v1` asks the CLIENT whether it wants its flips to tear.
        /// Xwayland answers on behalf of X clients from the X Present extension's async
        /// flag — for every X window, restated on every Present, defaulting to `vsync` for
        /// anything not using async Present. That reply is Xwayland's policy rather than
        /// the application's statement, and the protocol has no events, so there is
        /// nothing to ask. The compositor answers the question for X windows itself, from
        /// process attribution (`outputs::tearing`).
        ///
        /// Hiding the global rather than ignoring the requests: a client that cannot see
        /// a global does not bind it, so nothing has to remember which surfaces carry an
        /// answer that should not be believed.
        fn can_view(client: Client, _: &()) -> bool {
            !protocols::xwm::base::is_xwayland(&client)
        }
        fn bind(
            _: &mut Self,
            _: &DisplayHandle,
            _: &Client,
            resource: New<WpTearingControlManagerV1>,
            _: &(),
            di: &mut DataInit<'_, Self>,
        ) {
            di.init(resource, ());
        }
    }
    impl WLDispatch<WpTearingControlManagerV1, ()> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &WpTearingControlManagerV1,
            request: wp_tearing_control_manager_v1::Request,
            _: &(),
            _: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            tc::dispatch_manager(request, di);
        }
    }
    impl WLDispatch<WpTearingControlV1, WlSurface> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &WpTearingControlV1,
            request: wp_tearing_control_v1::Request,
            surface: &WlSurface,
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
            tc::dispatch_control(request, surface);
        }
    }

    impl GlobalDispatch<WpColorManagerV1, ()> for Dispatch {
        fn bind(
            _: &mut Self,
            _: &DisplayHandle,
            _: &Client,
            resource: New<WpColorManagerV1>,
            _: &(),
            di: &mut DataInit<'_, Self>,
        ) {
            cm::bind_color_manager(di.init(resource, ()));
        }
    }
    impl WLDispatch<WpColorManagerV1, ()> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &WpColorManagerV1,
            request: wp_color_manager_v1::Request,
            _: &(),
            _: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            cs::dispatch_color_manager(request, di);
        }
    }
    impl WLDispatch<WpColorManagementOutputV1, String> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &WpColorManagementOutputV1,
            request: wp_color_management_output_v1::Request,
            output: &String,
            _: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            cs::dispatch_color_output(request, output, di);
        }
    }
    impl WLDispatch<WpColorManagementSurfaceV1, WlSurface> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            resource: &WpColorManagementSurfaceV1,
            request: wp_color_management_surface_v1::Request,
            surface: &WlSurface,
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
            cs::dispatch_color_surface(request, resource, surface);
        }
    }
    impl WLDispatch<WpColorManagementSurfaceFeedbackV1, WlSurface> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &WpColorManagementSurfaceFeedbackV1,
            request: wp_color_management_surface_feedback_v1::Request,
            _: &WlSurface,
            _: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            cs::dispatch_color_feedback(request, di);
        }
    }
    impl WLDispatch<WpImageDescriptionCreatorParamsV1, Mutex<ParamsState>> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &WpImageDescriptionCreatorParamsV1,
            request: wp_image_description_creator_params_v1::Request,
            data: &Mutex<ParamsState>,
            _: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            cs::dispatch_color_params(request, data, di);
        }
    }
    impl WLDispatch<WpImageDescriptionCreatorIccV1, ()> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &WpImageDescriptionCreatorIccV1,
            request: wp_image_description_creator_icc_v1::Request,
            _: &(),
            _: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            cs::dispatch_color_icc(request, di);
        }
    }
    impl WLDispatch<WpImageDescriptionV1, ImageDescData> for Dispatch {
        fn request(
            state: &mut Self,
            _: &Client,
            _: &WpImageDescriptionV1,
            request: wp_image_description_v1::Request,
            data: &ImageDescData,
            _: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            if let Some(info) = cs::dispatch_image_desc(request, data, di) {
                state.pending_info_done.push(info);
                state.arm_drain();
            }
        }
    }
    impl WLDispatch<WpImageDescriptionInfoV1, ()> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &WpImageDescriptionInfoV1,
            _: <WpImageDescriptionInfoV1 as Resource>::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
    }
}

// ── external zwp_tablet_manager_v2 (tool + pad) ────────────────────────────────
// Hand-rolled like `color_impls`: smithay implements only the tool protocol AND
// hides its seat instances (`pub(crate)`), so we can't advertise pads through it.
// We own the whole stack. Userdata is `()` (state lives in `Dispatch.tablet`),
// cleaned up in `destroyed`. Coexists with `delegate_dispatch2!` because our `()`
// userdata never matches smithay's tablet `Dispatch2` impls (GlobalData/…UserData).
mod tablet_impls {
    use super::Dispatch;
    use super::RedrawReason;
    use smithay::reexports::wayland_protocols::wp::tablet::zv2::server::{
        zwp_tablet_manager_v2::{self, ZwpTabletManagerV2},
        zwp_tablet_pad_dial_v2::{self, ZwpTabletPadDialV2},
        zwp_tablet_pad_group_v2::{self, ZwpTabletPadGroupV2},
        zwp_tablet_pad_ring_v2::{self, ZwpTabletPadRingV2},
        zwp_tablet_pad_strip_v2::{self, ZwpTabletPadStripV2},
        zwp_tablet_pad_v2::{self, ZwpTabletPadV2},
        zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
        zwp_tablet_tool_v2::{self, ZwpTabletToolV2},
        zwp_tablet_v2::{self, ZwpTabletV2},
    };
    use smithay::reexports::wayland_server::{
        Client, DataInit, Dispatch as WLDispatch, DisplayHandle, GlobalDispatch, New, Resource,
        backend::ClientId,
    };

    impl GlobalDispatch<ZwpTabletManagerV2, ()> for Dispatch {
        fn bind(
            _: &mut Self,
            _: &DisplayHandle,
            _: &Client,
            resource: New<ZwpTabletManagerV2>,
            _: &(),
            di: &mut DataInit<'_, Self>,
        ) {
            di.init(resource, ());
        }
    }
    impl WLDispatch<ZwpTabletManagerV2, ()> for Dispatch {
        fn request(
            state: &mut Self,
            client: &Client,
            _: &ZwpTabletManagerV2,
            request: zwp_tablet_manager_v2::Request,
            _: &(),
            dh: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            if let zwp_tablet_manager_v2::Request::GetTabletSeat { tablet_seat, .. } = request {
                // The compositor is single-seat: track every bound tablet-seat flatly.
                let seat = di.init(tablet_seat, ());
                state.tablet.add_seat::<Dispatch>(dh, &seat, client);
            }
        }
    }
    impl WLDispatch<ZwpTabletSeatV2, ()> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &ZwpTabletSeatV2,
            _: zwp_tablet_seat_v2::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
        fn destroyed(state: &mut Self, _: ClientId, seat: &ZwpTabletSeatV2, _: &()) {
            state.tablet.remove_seat(&seat.id());
        }
    }
    impl WLDispatch<ZwpTabletV2, ()> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &ZwpTabletV2,
            _: zwp_tablet_v2::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
        fn destroyed(state: &mut Self, _: ClientId, tablet: &ZwpTabletV2, _: &()) {
            // NB: `ZwpTabletV2::id` is also a protocol event method — disambiguate.
            state.tablet.remove_tablet_resource(&Resource::id(tablet));
        }
    }
    impl WLDispatch<ZwpTabletToolV2, ()> for Dispatch {
        // Honor `set_cursor`: install the client's tool cursor surface (+ hotspot) as
        // the pointer image, exactly like `wl_pointer::set_cursor` (the cursor follows
        // the pen). `force_cursor` (e.g. the canvas Hand grab) still overrides it at
        // render time; the pen session reverts it on proximity-out.
        fn request(
            state: &mut Self,
            _: &Client,
            tool: &ZwpTabletToolV2,
            request: zwp_tablet_tool_v2::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
            if let zwp_tablet_tool_v2::Request::SetCursor {
                surface,
                hotspot_x,
                hotspot_y,
                ..
            } = request
                && let Some(status) =
                    state
                        .tablet
                        .set_tool_cursor(tool, surface, (hotspot_x, hotspot_y).into())
            {
                state.seat.pointer_status = status;
                state.seat.pointer_status_enter = None;
                state.schedule_redraw(RedrawReason::Cursor);
            }
        }
        fn destroyed(state: &mut Self, _: ClientId, tool: &ZwpTabletToolV2, _: &()) {
            state.tablet.remove_tool_resource(&tool.id());
        }
    }
    // ── pad objects (server-created via seat.pad_added; no globals) ──────────────
    impl WLDispatch<ZwpTabletPadV2, ()> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &ZwpTabletPadV2,
            _: zwp_tablet_pad_v2::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
        fn destroyed(state: &mut Self, _: ClientId, pad: &ZwpTabletPadV2, _: &()) {
            state.tablet.remove_pad_resource(&pad.id());
        }
    }
    impl WLDispatch<ZwpTabletPadGroupV2, ()> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &ZwpTabletPadGroupV2,
            _: zwp_tablet_pad_group_v2::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
    }
    impl WLDispatch<ZwpTabletPadRingV2, ()> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &ZwpTabletPadRingV2,
            _: zwp_tablet_pad_ring_v2::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
        fn destroyed(state: &mut Self, _: ClientId, ring: &ZwpTabletPadRingV2, _: &()) {
            state.tablet.remove_pad_resource(&ring.id());
        }
    }
    impl WLDispatch<ZwpTabletPadStripV2, ()> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &ZwpTabletPadStripV2,
            _: zwp_tablet_pad_strip_v2::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
        fn destroyed(state: &mut Self, _: ClientId, strip: &ZwpTabletPadStripV2, _: &()) {
            state.tablet.remove_pad_resource(&strip.id());
        }
    }
    impl WLDispatch<ZwpTabletPadDialV2, ()> for Dispatch {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &ZwpTabletPadDialV2,
            _: zwp_tablet_pad_dial_v2::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
        fn destroyed(state: &mut Self, _: ClientId, dial: &ZwpTabletPadDialV2, _: &()) {
            state.tablet.remove_pad_resource(&dial.id());
        }
    }
}

// ── xdg_session_management_v1 impls (orphan-required here) ─────────────────────
// Hand-rolled like `color_impls` / `tablet_impls`: smithay has no module for the
// protocol and `wayland-protocols` ships the staging XML without bindings, so
// `wire.session` scans it and owns the request logic; the store lives on
// `Dispatch.session`.
mod session_impls {
    use super::Dispatch;
    use crate::wire::session::{
        self, SessionData, SessionResource, ToplevelSessionData, XdgSessionManagerV1, XdgSessionV1,
        XdgToplevelSessionV1, XxSessionManagerV1, XxSessionV1, XxToplevelSessionV1,
        xdg_session_manager_v1, xdg_session_v1, xdg_toplevel_session_v1, xx_session_manager_v1,
        xx_session_v1, xx_toplevel_session_v1,
    };
    use smithay::reexports::wayland_server::{
        Client, DataInit, Dispatch as WLDispatch, DisplayHandle, GlobalDispatch, New,
        backend::ClientId,
    };

    impl GlobalDispatch<XdgSessionManagerV1, ()> for Dispatch {
        fn bind(
            _: &mut Self,
            _: &DisplayHandle,
            _: &Client,
            resource: New<XdgSessionManagerV1>,
            _: &(),
            di: &mut DataInit<'_, Self>,
        ) {
            di.init(resource, ());
        }
    }
    impl WLDispatch<XdgSessionManagerV1, ()> for Dispatch {
        fn request(
            state: &mut Self,
            client: &Client,
            manager: &XdgSessionManagerV1,
            request: xdg_session_manager_v1::Request,
            _: &(),
            dh: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            session::dispatch_manager(
                &mut state.session,
                &mut state.session_live,
                manager,
                client,
                dh,
                request,
                di,
            );
        }
    }
    impl WLDispatch<XdgSessionV1, SessionData> for Dispatch {
        fn request(
            state: &mut Self,
            _: &Client,
            session: &XdgSessionV1,
            request: xdg_session_v1::Request,
            data: &SessionData,
            _: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            session::dispatch_session(&mut state.session, session, &data.session_id, request, di);
        }
        // Release the live claim; the REMEMBERED names stay, which is what makes
        // the next run restorable. Only an explicit `remove` erases those.
        fn destroyed(state: &mut Self, _: ClientId, resource: &XdgSessionV1, data: &SessionData) {
            session::destroyed_session(
                &mut state.session_live,
                data,
                SessionResource::Xdg(resource.clone()),
            );
        }
    }
    impl WLDispatch<XdgToplevelSessionV1, ToplevelSessionData> for Dispatch {
        fn request(
            state: &mut Self,
            _: &Client,
            _: &XdgToplevelSessionV1,
            request: xdg_toplevel_session_v1::Request,
            data: &ToplevelSessionData,
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
            if let Some(renamed) =
                session::dispatch_toplevel_session(&mut state.session, data, request)
            {
                state.session_live.renames.push(renamed);
            }
        }
        fn destroyed(
            state: &mut Self,
            _: ClientId,
            _: &XdgToplevelSessionV1,
            data: &ToplevelSessionData,
        ) {
            session::destroyed_toplevel_session(&mut state.session, data);
        }
    }

    // The same protocol under its pre-rename `xx_` namespace — what GTK 4.22,
    // Qt 6.11 and Chrome 151 bind. Separate impls because the wire shapes
    // genuinely differ (see `wire.session::legacy`); the store behind them is
    // the same one.
    impl GlobalDispatch<XxSessionManagerV1, ()> for Dispatch {
        fn bind(
            _: &mut Self,
            _: &DisplayHandle,
            _: &Client,
            resource: New<XxSessionManagerV1>,
            _: &(),
            di: &mut DataInit<'_, Self>,
        ) {
            di.init(resource, ());
        }
    }
    impl WLDispatch<XxSessionManagerV1, ()> for Dispatch {
        fn request(
            state: &mut Self,
            client: &Client,
            manager: &XxSessionManagerV1,
            request: xx_session_manager_v1::Request,
            _: &(),
            dh: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            session::dispatch_legacy_manager(
                &mut state.session,
                &mut state.session_live,
                manager,
                client,
                dh,
                request,
                di,
            );
        }
    }
    impl WLDispatch<XxSessionV1, SessionData> for Dispatch {
        fn request(
            state: &mut Self,
            _: &Client,
            session: &XxSessionV1,
            request: xx_session_v1::Request,
            data: &SessionData,
            _: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            session::dispatch_legacy_session(
                &mut state.session,
                session,
                &data.session_id,
                request,
                di,
            );
        }
        fn destroyed(state: &mut Self, _: ClientId, resource: &XxSessionV1, data: &SessionData) {
            session::destroyed_session(
                &mut state.session_live,
                data,
                SessionResource::Xx(resource.clone()),
            );
        }
    }
    impl WLDispatch<XxToplevelSessionV1, ToplevelSessionData> for Dispatch {
        fn request(
            state: &mut Self,
            _: &Client,
            _: &XxToplevelSessionV1,
            request: xx_toplevel_session_v1::Request,
            data: &ToplevelSessionData,
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
            session::dispatch_legacy_toplevel_session(&mut state.session, data, request);
        }
        fn destroyed(
            state: &mut Self,
            _: ClientId,
            _: &XxToplevelSessionV1,
            data: &ToplevelSessionData,
        ) {
            session::destroyed_toplevel_session(&mut state.session, data);
        }
    }
}

// ── xdg_toplevel_drag_v1 impls (orphan-required here) ─────────────────────────
// Unlike the session protocol, `wayland-protocols` DOES generate bindings for
// this one (staging feature, already on via smithay), so `wire.drag` owns only
// the request logic; the source→drag registry lives on `Dispatch.toplevel_drag`.
mod drag_impls {
    use super::Dispatch;
    use protocols::dispatch::wire::drag::{
        self, ToplevelDragData, XdgToplevelDragManagerV1, XdgToplevelDragV1,
        xdg_toplevel_drag_manager_v1, xdg_toplevel_drag_v1,
    };
    use smithay::reexports::wayland_server::{
        Client, DataInit, Dispatch as WLDispatch, DisplayHandle, GlobalDispatch, New,
    };

    impl GlobalDispatch<XdgToplevelDragManagerV1, ()> for Dispatch {
        fn bind(
            _: &mut Self,
            _: &DisplayHandle,
            _: &Client,
            resource: New<XdgToplevelDragManagerV1>,
            _: &(),
            di: &mut DataInit<'_, Self>,
        ) {
            di.init(resource, ());
        }
    }
    impl WLDispatch<XdgToplevelDragManagerV1, ()> for Dispatch {
        fn request(
            state: &mut Self,
            _: &Client,
            manager: &XdgToplevelDragManagerV1,
            request: xdg_toplevel_drag_manager_v1::Request,
            _: &(),
            _: &DisplayHandle,
            di: &mut DataInit<'_, Self>,
        ) {
            drag::dispatch_manager(&mut state.toplevel_drag, manager, request, di);
        }
    }
    impl WLDispatch<XdgToplevelDragV1, ToplevelDragData> for Dispatch {
        fn request(
            state: &mut Self,
            _: &Client,
            resource: &XdgToplevelDragV1,
            request: xdg_toplevel_drag_v1::Request,
            data: &ToplevelDragData,
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
            drag::dispatch_drag(&mut state.toplevel_drag, resource, request, data);
        }
    }
}

// ── wlr-foreign-toplevel-management impls (orphan-required here) ────────────────
// smithay has no wlr foreign-toplevel handler, so the manager + handle
// GlobalDispatch/Dispatch impls are hand-written against the raw wlr bindings and
// delegate to `foreign.base` (state + emit). Inbound control requests are queued
// world-free onto `self.foreign`; the rim drains + applies them.
mod foreign_impls {
    use super::Dispatch;
    use protocols::foreign::base::{ForeignManagerGlobalData, ForeignRequest, ToplevelHandleData};
    use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::{
        zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
        zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
    };
    use smithay::reexports::wayland_server::{
        Client, DataInit, Dispatch as WLDispatch, DisplayHandle, GlobalDispatch, New,
        backend::ClientId,
    };
    use smithay::wayland::foreign_toplevel_list::{
        ForeignToplevelListHandler, ForeignToplevelListState,
    };

    // ext_foreign_toplevel_list_v1: smithay drives the protocol (Dispatch/GlobalDispatch
    // come from `delegate_dispatch2!(Dispatch)`); we only supply the state accessor.
    impl ForeignToplevelListHandler for Dispatch {
        fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
            self.foreign.ext_state()
        }
    }

    impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ForeignManagerGlobalData> for Dispatch {
        fn bind(
            state: &mut Self,
            _dh: &DisplayHandle,
            _client: &Client,
            resource: New<ZwlrForeignToplevelManagerV1>,
            _data: &ForeignManagerGlobalData,
            di: &mut DataInit<'_, Self>,
        ) {
            let manager = di.init(resource, ());
            state.foreign.bind_manager::<Dispatch>(manager);
        }
    }

    impl WLDispatch<ZwlrForeignToplevelManagerV1, ()> for Dispatch {
        fn request(
            state: &mut Self,
            _client: &Client,
            manager: &ZwlrForeignToplevelManagerV1,
            request: zwlr_foreign_toplevel_manager_v1::Request,
            _data: &(),
            _dh: &DisplayHandle,
            _di: &mut DataInit<'_, Self>,
        ) {
            if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
                state.foreign.remove_manager(manager);
                manager.finished();
            }
        }
        fn destroyed(
            state: &mut Self,
            _client: ClientId,
            manager: &ZwlrForeignToplevelManagerV1,
            _data: &(),
        ) {
            state.foreign.remove_manager(manager);
        }
    }

    impl WLDispatch<ZwlrForeignToplevelHandleV1, ToplevelHandleData> for Dispatch {
        fn request(
            state: &mut Self,
            _client: &Client,
            _handle: &ZwlrForeignToplevelHandleV1,
            request: zwlr_foreign_toplevel_handle_v1::Request,
            data: &ToplevelHandleData,
            _dh: &DisplayHandle,
            _di: &mut DataInit<'_, Self>,
        ) {
            use zwlr_foreign_toplevel_handle_v1::Request as R;
            let surface = data.surface.clone();
            match request {
                // Supported set only. maximize/minimize are intentionally NOT handled — the
                // compositor has no such window model, so they fall through to the ignore arm rather than
                // manufacturing a request the rim discards (docks then don't act on them).
                R::Activate { .. } => state
                    .foreign
                    .push_request(surface, ForeignRequest::Activate),
                R::Close => state.foreign.push_request(surface, ForeignRequest::Close),
                R::SetFullscreen { .. } => state
                    .foreign
                    .push_request(surface, ForeignRequest::Fullscreen(true)),
                R::UnsetFullscreen => state
                    .foreign
                    .push_request(surface, ForeignRequest::Fullscreen(false)),
                // set_maximized/unset_maximized, set_minimized/unset_minimized, set_rectangle,
                // destroy: accepted by the protocol, ignored by us.
                _ => {}
            }
        }
        fn destroyed(
            state: &mut Self,
            _client: ClientId,
            handle: &ZwlrForeignToplevelHandleV1,
            _data: &ToplevelHandleData,
        ) {
            state.foreign.remove_handle(handle);
        }
    }
}

// ── Marker impls ───────────────────────────────────────────────────────────────
// `DispatchWire` is local to this crate → impl here. `FactoryBounds` is local to
// state.bounds (which deps on this crate), so `impl FactoryBounds for Dispatch`
// lives THERE to avoid a dependency cycle.
impl DispatchWire for Dispatch {}

// ── All smithay handler impls (inlined; bodies use only `*.base` state +
// smithay + leaf helpers — no `*.dispatch` crate, to avoid a dependency cycle).
mod handler_impls {
    use super::{Paired, RedrawReason};
    use crate::state::deferred::Deferred;

    use smithay::reexports::wayland_server::backend::ClientId;
    use smithay::backend::allocator::dmabuf::Dmabuf;
    use smithay::backend::renderer::utils::on_commit_buffer_handler;
    use smithay::desktop::{PopupKind, PopupManager, WindowSurfaceType, find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output};
    use smithay::input::{Seat, SeatState};
    use smithay::input::dnd::{DnDGrab, DndGrabHandler, GrabType, Source};
    use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
    use protocols::dispatch::wire::drag::{ToplevelDragData, ToplevelDragHost};
    use protocols::grab::drag::state::drag_state::ToplevelDragGrab;
    use smithay::input::pointer::{Focus, PointerHandle};
    use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
    use smithay::reexports::wayland_server::{Client, Resource};
    use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_output::WlOutput, wl_seat::WlSeat, wl_surface::WlSurface};
    use smithay::utils::{Logical, Point, Rectangle, Serial};
    use smithay::wayland::buffer::BufferHandler;
    use smithay::wayland::compositor::{self, CompositorClientState, CompositorHandler, CompositorState, BufferAssignment, SurfaceAttributes, add_blocker, add_pre_commit_hook};
    use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};
    use smithay::wayland::drm_syncobj::{DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState};
    use smithay::wayland::fractional_scale::FractionalScaleHandler;
    use smithay::wayland::input_method::InputMethodHandler;
    use smithay::wayland::output::OutputHandler;
    use smithay::wayland::pointer_constraints::{PointerConstraintsHandler, with_pointer_constraint};
    use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};
    use smithay::wayland::selection::data_device::{DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler};
    use protocols::clipboard::policy;
    use smithay::wayland::shell::wlr_layer::{Layer, LayerSurface, WlrLayerShellHandler, WlrLayerShellState};
    use smithay::wayland::shell::xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState};
    use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
    use smithay::wayland::shell::xdg::dialog::{ToplevelDialogHint, XdgDialogHandler};
    use smithay::wayland::shm::{ShmHandler, ShmState};
    use smithay::input::tablet::TabletSeatHandler;
    use smithay::wayland::xdg_activation::{XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData};
    use smithay::wayland::xdg_foreign::{XdgForeignHandler, XdgForeignState};
    use smithay::wayland::xdg_toplevel_icon::XdgToplevelIconHandler;
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel;
    use crate::wire::redraw as rd;

    use super::Dispatch;

    fn popup_bounds(
        dispatch: &Dispatch,
        root: &WlSurface,
    ) -> Option<(Rectangle<i32, Logical>, Point<i32, Logical>)> {
        if let Some(window) = dispatch
            .popup_windows
            .iter()
            .find(|window| window.surface == *root)
        {
            return Some((window.area, window.origin));
        }
        dispatch
            .outputs_snapshot
            .iter()
            .find_map(|(output, geometry)| {
                let map = layer_map_for_output(output);
                let layer = map.layer_for_surface(root, WindowSurfaceType::TOPLEVEL)?;
                let layer_geometry = map.layer_geometry(layer)?;
                Some((*geometry, geometry.loc + layer_geometry.loc))
            })
    }

    fn popup_target(
        area: Rectangle<i32, Logical>,
        root_origin: Point<i32, Logical>,
        parent_offset: Point<i32, Logical>,
    ) -> Option<Rectangle<i32, Logical>> {
        (area.size.w > 0 && area.size.h > 0)
            .then(|| Rectangle::new(area.loc - root_origin - parent_offset, area.size))
    }

    /// The first commit may arrive in the same dispatch as `get_popup`. Set the
    /// geometry here so that commit sends the constrained initial configure.
    fn constrain_popup(dispatch: &Dispatch, popup: &PopupSurface) {
        let kind = PopupKind::Xdg(popup.clone());
        let target = find_popup_root_surface(&kind)
            .ok()
            .and_then(|root| popup_bounds(dispatch, &root))
            .and_then(|(area, origin)| popup_target(area, origin, get_popup_toplevel_coords(&kind)))
            .unwrap_or_else(|| {
                Rectangle::new((-100_000, -100_000).into(), (200_000, 200_000).into())
            });
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }

    #[cfg(test)]
    mod popup_tests {
        use super::popup_target;
        use smithay::desktop::{Space, Window};
        use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
        use smithay::utils::{Logical, Rectangle};

        #[test]
        fn popup_target_uses_parent_relative_coordinates() {
            // (area origin, area size, window origin, parent offset, target origin)
            for (area, size, window, parent, target) in [
                ((0, 0), (1536, 864), (0, 0), (0, 0), (0, 0)), // fullscreen
                ((0, 0), (1536, 824), (0, 0), (0, 0), (0, 0)), // bottom panel
                ((0, 32), (1536, 792), (80, 100), (0, 0), (-80, -68)),
                ((0, 32), (1536, 792), (80, 100), (30, 50), (-110, -118)),
                ((1600, -120), (1536, 864), (1720, -80), (0, 0), (-120, -40)),
            ] {
                assert_eq!(
                    popup_target(
                        Rectangle::new(area.into(), size.into()),
                        window.into(),
                        parent.into(),
                    ),
                    Some(Rectangle::new(target.into(), size.into())),
                );
            }
            assert_eq!(
                popup_target(
                    Rectangle::new((0, 0).into(), (1536, 0).into()),
                    (0, 0).into(),
                    (0, 0).into(),
                ),
                None,
            );
        }

        #[test]
        fn popup_target_reaches_logical_right_and_bottom_edges() {
            let output = Output::new(
                "test".into(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "test".into(),
                    model: "test".into(),
                    serial_number: "test".into(),
                },
            );
            let mut space = Space::<Window>::default();
            space.map_output(&output, (1600, 120));
            // All nine stops (Mark, 2026-12-12). smithay's output_geometry
            // rounds the logical size up (`to_i32_ceil`), so 1.75, 2.25 and
            // 2.75 give 2195x1235, 1707x960 and 1397x786 on 3840x2160.
            // This can extend up to 1.75 physical pixels past the mode
            // (1397 × 2.75 = 3841.75). Rounding up avoids losing the last
            // logical column or row at the edge (#430).
            for (scale, width, height) in [
                (1.0, 3840, 2160),
                (1.25, 3072, 1728),
                (1.5, 2560, 1440),
                (1.75, 2195, 1235),
                (2.0, 1920, 1080),
                (2.25, 1707, 960),
                (2.5, 1536, 864),
                (2.75, 1397, 786),
                (3.0, 1280, 720),
            ] {
                output.change_current_state(
                    Some(Mode {
                        size: (3840, 2160).into(),
                        refresh: 60_000,
                    }),
                    None,
                    Some(Scale::Fractional(scale)),
                    None,
                );
                let area = space.output_geometry(&output).unwrap();
                assert_eq!(area.size, (width, height).into(), "scale {scale}");
                let target = popup_target(area, (1640, 180).into(), (10, 20).into()).unwrap();
                let last_pixel =
                    Rectangle::<i32, Logical>::new((width - 51, height - 81).into(), (1, 1).into());
                assert_eq!(
                    target.intersection(last_pixel),
                    Some(last_pixel),
                    "scale {scale}"
                );
                assert_eq!(target.loc.x + target.size.w, width - 50, "scale {scale}");
                assert_eq!(target.loc.y + target.size.h, height - 80, "scale {scale}");
                assert!(!target.contains((width - 50, height - 80)), "scale {scale}");
            }
        }
    }

    impl PointerConstraintsHandler for Dispatch {
        fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
            if self
                .seat
                .agent
                .as_ref()
                .and_then(|seat| seat.get_pointer())
                .as_ref()
                == Some(pointer)
            {
                let keyboard_focused = self
                    .seat
                    .agent
                    .as_ref()
                    .and_then(|seat| seat.get_keyboard())
                    .and_then(|keyboard| keyboard.current_focus())
                    .as_ref()
                    == Some(surface);
                if !keyboard_focused || pointer.current_focus().as_ref() != Some(surface) {
                    return;
                }
                if self.seat.agent_corner_engaged {
                    self.seat.agent_constraint_deferred = true;
                    return;
                }
                with_pointer_constraint(surface, pointer, |constraint| {
                    if let Some(constraint) = constraint
                        && !constraint.is_active()
                    {
                        constraint.activate();
                    }
                });
                return;
            }
            let pointer_focused = pointer
                .current_focus()
                .map(|f| &f == surface)
                .unwrap_or(false);
            if !pointer_focused {
                return;
            }
            if !self.seat.is_keyboard_focused(surface) {
                return;
            }
            // Hand tool: the request stays registered but inactive; `resume_constraints` arms it.
            if self.seat.constraints_suspended {
                return;
            }
            // A constraint created at a hot corner or fullscreen panel edge
            // stays pending until departure (comp::corners re-activates it).
            if self.seat.corner_engaged || self.seat.fullscreen_edge {
                self.seat.constraint_deferred = true;
                return;
            }
            with_pointer_constraint(surface, pointer, |c| {
                if let Some(c) = c
                    && !c.is_active()
                {
                    c.activate();
                }
            });
        }
        /// The ONE place a constraint going away is announced — a client destroying
        /// it, or `PointerConstraintRef::deactivate` from our own paths. Harvest the
        /// unlock-restoration hint here so both routes warp the pointer identically.
        /// Queued rather than applied: this can run from inside `pointer.motion`,
        /// where warping would re-enter the pointer's own (non-reentrant) mutex.
        fn remove_constraint(
            &mut self,
            surface: &WlSurface,
            pointer: &PointerHandle<Self>,
            _constraint: Option<&smithay::wayland::pointer_constraints::PointerConstraint>,
        ) {
            if self
                .seat
                .agent
                .as_ref()
                .and_then(|seat| seat.get_pointer())
                .as_ref()
                == Some(pointer)
            {
                if let Some((hint_surface, at)) = self.seat.agent_unlock_restoration_location.take()
                {
                    if &hint_surface == surface {
                        self.deferred.push(Deferred::PointerRestore {
                            seat: surfaces::SeatKind::Agent,
                            surface: hint_surface,
                            at,
                        });
                        self.arm_drain();
                    } else {
                        self.seat.agent_unlock_restoration_location = Some((hint_surface, at));
                    }
                }
                return;
            }
            if let Some(token) = self.take_restoration_for(surface) {
                self.deferred.push(Deferred::PointerRestore {
                    seat: surfaces::SeatKind::Human,
                    surface: token.0,
                    at: token.1,
                });
                self.arm_drain();
            }
        }
        fn cursor_position_hint(
            &mut self,
            surface: &WlSurface,
            pointer: &PointerHandle<Self>,
            location: Point<f64, Logical>,
        ) {
            with_pointer_constraint(surface, pointer, |c| {
                if c.is_some() {
                    if self
                        .seat
                        .agent
                        .as_ref()
                        .and_then(|seat| seat.get_pointer())
                        .as_ref()
                        == Some(pointer)
                    {
                        self.seat.agent_unlock_restoration_location =
                            Some((surface.clone(), location));
                    } else {
                        self.seat.unlock_restoration_location = Some((surface.clone(), location));
                    }
                }
            });
        }
    }

    impl DrmSyncobjHandler for Dispatch {
        fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
            self.dmabuf.syncobj_state.as_mut()
        }
    }
    /// smithay's tablet infrastructure now carries a tool-focus target type. This
    /// crate's tablet support is hand-rolled (`wire.tablet`) and routes tool events to the
    /// focused surface directly, so the plain `WlSurface` — the same focus type the
    /// seat uses — is the target here.
    impl TabletSeatHandler for Dispatch {
        type ToolFocus = WlSurface;
    }
    impl InputMethodHandler for Dispatch {
        fn new_popup(&mut self, surface: smithay::wayland::input_method::PopupSurface) {
            self.push_surface_event(
                crate::wire::trait_::surface_event::SurfaceEvent::RoleTaken {
                    handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(
                        surface.wl_surface(),
                    ),
                    role: surfaces::SurfaceRole::ImePopup,
                    parent: None,
                },
            );
            if let Err(err) = self.popup.state.track_popup(PopupKind::from(surface)) {
                warn!("failed to track input-method popup err={err:?}");
            }
            self.schedule_redraw(RedrawReason::Popup);
        }
        fn dismiss_popup(&mut self, surface: smithay::wayland::input_method::PopupSurface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Dormant(
                crate::wire::trait_::surface_event::SurfaceHandle::wl(surface.wl_surface()),
            ));
            // IME-scoped: untrack ONLY this popup from the shared PopupManager, never a
            // blanket clear (xdg popups live in the same manager). smithay calls this from
            // deactivate / re-activate while the popup still holds its (old) parent, so the
            // root surface is resolvable and we remove exactly this node.
            let kind = PopupKind::from(surface);
            if let Ok(root) = find_popup_root_surface(&kind) {
                let _ = PopupManager::dismiss_popup(&root, &kind);
            }
            self.schedule_redraw(RedrawReason::Popup);
        }
        fn popup_repositioned(&mut self, _surface: smithay::wayland::input_method::PopupSurface) {
            // The popup's location is read live from the surface at render time
            // (`PopupKind::location()` → `set_text_input_rectangle`), so a reposition only
            // needs a repaint — there is no cached position to update here.
            self.schedule_redraw(RedrawReason::Popup);
        }
        fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
            self.geometries.get(parent).copied().unwrap_or_default()
        }
    }
    impl XdgForeignHandler for Dispatch {
        fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
            &mut self.xdg_foreign_state.xdg_foreign_state
        }
    }
    impl XdgDialogHandler for Dispatch {
        /// Latch modality onto the surface while it is still true.
        ///
        /// `xdg_dialog_v1`'s destructor resets the hint back to `Unknown`, and a
        /// well-behaved client fires it alongside the toplevel — so a reader at
        /// teardown would see nothing. The mark is sticky for that reason.
        ///
        /// Only `Modal` marks. A plain `Dialog` is a client saying "I am
        /// subordinate", which floating find/replace panels and tool palettes also
        /// say; it is logged so the decision to widen can be made on evidence.
        fn dialog_hint_changed(&mut self, toplevel: ToplevelSurface, hint: ToplevelDialogHint) {
            match hint {
                ToplevelDialogHint::Modal => {
                    protocols::ephemeral::mark::mark(toplevel.wl_surface());
                    trace!("xdg-dialog: toplevel marked modal");
                }
                ToplevelDialogHint::Dialog => {
                    trace!("xdg-dialog: toplevel marked dialog (non-modal)")
                }
                ToplevelDialogHint::Unknown => trace!("xdg-dialog: toplevel hint cleared"),
            }
        }
    }
    impl FractionalScaleHandler for Dispatch {
        fn new_fractional_scale(&mut self, surface: WlSurface) {
            let Some(scale) = self.fractional.last_emitted() else {
                return;
            };
            rd::new_fractional_scale(scale, &surface);
        }
    }
    fn creator_owns(data: &XdgActivationTokenData, surface: &WlSurface) -> bool {
        data.client_id.as_ref().is_some_and(|creator| {
            surface
                .client()
                .is_some_and(|client| client.id() == *creator)
        })
    }

    impl XdgActivationHandler for Dispatch {
        fn token_created(
            &mut self,
            _token: XdgActivationToken,
            data: XdgActivationTokenData,
        ) -> bool {
            use protocols::xdg::activation::request::ActivationGrant;
            let keyboard = self.seat.seat.get_keyboard();
            let focus = keyboard
                .as_ref()
                .and_then(|keyboard| keyboard.current_focus());
            let refusal = ::policy::window::activation_grant(
                data.serial.is_some(),
                data.serial.as_ref().is_some_and(|(_, seat)| {
                    smithay::input::Seat::<Dispatch>::from_resource(seat).as_ref()
                        == Some(&self.seat.seat)
                }),
                focus
                    .as_ref()
                    .is_some_and(|surface| creator_owns(&data, surface)),
                data.serial.as_ref().is_some_and(|(serial, _)| {
                    keyboard
                        .as_ref()
                        .and_then(|keyboard| keyboard.last_enter())
                        .is_some_and(|enter| serial.is_no_older_than(&enter))
                }),
                data.surface
                    .as_ref()
                    .is_none_or(|surface| creator_owns(&data, surface)),
            );
            data.user_data
                .insert_if_missing_threadsafe(|| ActivationGrant::new(refusal));
            crate::wayland::xdg::activation::dispatch::wire::prune_tokens(self);
            true
        }
        fn activation_state(&mut self) -> &mut XdgActivationState {
            &mut self.xdg_activation.xdg_activation
        }
        fn request_activation(
            &mut self,
            token: XdgActivationToken,
            token_data: XdgActivationTokenData,
            surface: WlSurface,
        ) {
            protocols::xdg::activation::request::request_activation(
                surface.clone(),
                token,
                token_data.clone(),
            );
            let grant = token_data
                .user_data
                .get::<protocols::xdg::activation::request::ActivationGrant>();
            if let Some(grant) = grant.filter(|grant| grant.launch.is_some()) {
                // The first-map consumer decides whether to spend this grant.
                grant.note_presented();
                return;
            }
            let creator_focused = self
                .seat
                .seat
                .get_keyboard()
                .and_then(|keyboard| keyboard.current_focus())
                .as_ref()
                .is_some_and(|surface| creator_owns(&token_data, surface));
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Request {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(&surface),
                request: crate::wire::trait_::surface_event::WindowRequest::TokenActivation {
                    refusal: grant.map_or(Some("no_grant"), |grant| grant.refusal),
                    created: token_data.timestamp,
                    spent: grant.is_some_and(|grant| grant.spend()),
                    creator_focused,
                },
            });
        }
    }
    impl XdgShellHandler for Dispatch {
        fn xdg_shell_state(&mut self) -> &mut XdgShellState {
            &mut self.xdg_shell.state
        }
        // The comp policy's window model answers these: queued for the
        // host, answered after the drain with a configure either way.
        fn maximize_request(&mut self, surface: ToplevelSurface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Request {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(surface.wl_surface()),
                request: crate::wire::trait_::surface_event::WindowRequest::Maximize(true),
            });
        }
        fn unmaximize_request(&mut self, surface: ToplevelSurface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Request {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(surface.wl_surface()),
                request: crate::wire::trait_::surface_event::WindowRequest::Maximize(false),
            });
        }
        fn minimize_request(&mut self, surface: ToplevelSurface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Request {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(surface.wl_surface()),
                request: crate::wire::trait_::surface_event::WindowRequest::Minimize,
            });
        }
        fn title_changed(&mut self, surface: ToplevelSurface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::xdg_names(
                &surface,
            ));
        }
        fn app_id_changed(&mut self, surface: ToplevelSurface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::xdg_names(
                &surface,
            ));
        }
        fn parent_changed(&mut self, surface: ToplevelSurface) {
            self.push_surface_event(
                crate::wire::trait_::surface_event::SurfaceEvent::TransientFor {
                    handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(
                        surface.wl_surface(),
                    ),
                    owner: surface
                        .parent()
                        .as_ref()
                        .map(crate::wire::trait_::surface_event::SurfaceHandle::wl),
                },
            );
        }
        fn new_toplevel(&mut self, surface: ToplevelSurface) {
            self.push_surface_event(
                crate::wire::trait_::surface_event::SurfaceEvent::RoleTaken {
                    handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(
                        surface.wl_surface(),
                    ),
                    role: surfaces::SurfaceRole::Toplevel,
                    parent: None,
                },
            );
            self.deferred
                .push(Deferred::WindowMapped(crate::state::deferred::Mapped::Xdg(
                    smithay::desktop::Window::new_wayland_window(surface),
                )));
            self.schedule_redraw(RedrawReason::Map);
        }
        fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
            XdgForeignState::revoke_toplevel(self, surface.wl_surface());
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Dormant(
                crate::wire::trait_::surface_event::SurfaceHandle::wl(surface.wl_surface()),
            ));
            // A dead toplevel holds no session name (see `SessionStore::release_toplevel`).
            self.session
                .release_toplevel(surface.xdg_toplevel().id().protocol_id());
            // Carried right now, or abandoned by a cancel of ours. Consumed on the
            // way past: the verdict belongs to this one destroy.
            let abandoned = self
                .toplevel_drag
                .abandoned
                .iter()
                .position(|s| s == surface.wl_surface());
            if let Some(at) = abandoned {
                self.toplevel_drag.abandoned.remove(at);
            }
            let carried =
                abandoned.is_some() || self.toplevel_drag.is_carrying(surface.wl_surface());
            self.deferred.push(Deferred::WindowDestroyed {
                window: protocols::window::find::Shell::Xdg(surface),
                drag_discard: carried,
            });
            self.schedule_redraw(RedrawReason::Unmap);
        }
        fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
            self.push_surface_event(
                crate::wire::trait_::surface_event::SurfaceEvent::RoleTaken {
                    handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(
                        surface.wl_surface(),
                    ),
                    role: surfaces::SurfaceRole::Popup,
                    parent: surface.get_parent_surface().map(|parent| {
                        crate::wire::trait_::surface_event::SurfaceHandle::wl(&parent)
                    }),
                },
            );
            constrain_popup(self, &surface);
            let _ = self.popup.state.track_popup(PopupKind::Xdg(surface));
            self.schedule_redraw(RedrawReason::Popup);
        }
        fn popup_destroyed(&mut self, surface: PopupSurface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Dormant(
                crate::wire::trait_::surface_event::SurfaceHandle::wl(surface.wl_surface()),
            ));
            self.schedule_redraw(RedrawReason::Popup);
        }
        fn fullscreen_request(&mut self, surface: ToplevelSurface, _: Option<WlOutput>) {
            self.deferred.push(Deferred::WindowFullscreen {
                window: protocols::window::find::Shell::Xdg(surface),
                on: true,
            });
            self.schedule_redraw(RedrawReason::WindowState);
        }
        fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
            self.deferred.push(Deferred::WindowFullscreen {
                window: protocols::window::find::Shell::Xdg(surface),
                on: false,
            });
            self.schedule_redraw(RedrawReason::WindowState);
        }
        // Interactive move: refused for the agent seat or fullscreen, and only on the primary seat's
        // implicit grab that `serial` names, over this window.
        fn move_request(&mut self, surface: ToplevelSurface, seat: WlSeat, serial: Serial) {
            if !self.interactive_allowed(&surface, &seat, 0) {
                return;
            }
            let handle =
                crate::wire::trait_::surface_event::SurfaceHandle::wl(surface.wl_surface());
            if !crate::wayland::grab::interactive::start(
                self,
                surface.wl_surface(),
                handle,
                Some(serial),
                0,
            ) {
                trace!("xdg move request without a matching pointer grab");
            }
        }
        fn show_window_menu(
            &mut self,
            surface: ToplevelSurface,
            seat: WlSeat,
            serial: Serial,
            location: Point<i32, Logical>,
        ) {
            let refusal = match self.last_menu_press.as_ref() {
                _ if self.session_lock.phase().active() => Some("session locked"),
                _ if smithay::input::Seat::<Dispatch>::from_resource(&seat).as_ref()
                    != Some(&self.seat.seat) =>
                {
                    Some("wrong seat")
                }
                None => Some("no recorded button press"),
                Some(press) if &press.surface != surface.wl_surface() => Some("wrong surface"),
                Some(press) if press.at.elapsed() >= std::time::Duration::from_secs(5) => {
                    Some("button press expired")
                }
                Some(press) if serial != press.serial && press.release != Some(serial) => {
                    Some("serial matches neither the press nor its release")
                }
                Some(_) => None,
            };
            if let Some(reason) = refusal {
                info!("xdg window menu refused: serial={serial:?} {reason}");
                return;
            }
            self.last_menu_press = None;
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Request {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(surface.wl_surface()),
                request: crate::wire::trait_::surface_event::WindowRequest::Menu(location),
            });
        }
        fn resize_request(
            &mut self,
            surface: ToplevelSurface,
            seat: WlSeat,
            serial: Serial,
            edges: ResizeEdge,
        ) {
            let edges = u32::from(edges);
            if edges == 0 || !self.interactive_allowed(&surface, &seat, edges) {
                info!("xdg resize refused by interactive policy: serial={serial:?} edges={edges}");
                return;
            }
            let handle =
                crate::wire::trait_::surface_event::SurfaceHandle::wl(surface.wl_surface());
            if !crate::wayland::grab::interactive::start(
                self,
                surface.wl_surface(),
                handle,
                Some(serial),
                edges,
            ) {
                info!(
                    "xdg resize refused without a matching pointer grab: serial={serial:?} edges={edges}"
                );
            }
        }
        fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
            // While the session is locked, no popup takes the keyboard or the
            // pointer: a popup grab ignores later focus changes, so it would hold
            // the keyboard against the lock surface. Lock surfaces have no popups.
            if self.session_lock.phase().active() {
                surface.send_popup_done();
                return;
            }
            // viud (integration F2): while a layer holds the exclusive-keyboard
            // latch, a popup grab rooted anywhere else is denied.
            if let Some(latched) = self.exclusive_latch.as_ref() {
                let kind = smithay::desktop::PopupKind::Xdg(surface.clone());
                if smithay::desktop::find_popup_root_surface(&kind)
                    .ok()
                    .as_ref()
                    != Some(latched)
                {
                    surface.send_popup_done();
                    return;
                }
            }
            // Honor the client's explicit popup grab (menus / GTK popovers — incl. old GTK
            // apps like GIMP that DISMISS the popup if the grab isn't honored). This is the
            // ONLY grab we accept; window move/resize grabs stay disabled by design.
            //
            // Establish it INLINE, while the popup is still alive. Deferring to the drain let
            // the client tear the popup down first (we observed alive=false at drain → the grab
            // silently no-op'd → GTK re-tried → the "click twice" bug). The re-entrant deadlock
            // that once motivated deferral was the `is_pointer_over` call in `focus_changed`
            // (only reachable via a grab teardown inside `pointer.motion`); that is now deferred
            // on its own (`pending_constraint_activation`), so the seat grab is safe here.
            super::establish_popup_grab(self, surface, seat, serial);
            self.schedule_redraw(RedrawReason::Popup);
        }
        fn reposition_request(
            &mut self,
            surface: PopupSurface,
            positioner: PositionerState,
            token: u32,
        ) {
            surface.with_pending_state(|state| {
                state.positioner = positioner;
            });
            constrain_popup(self, &surface);
            surface.send_repositioned(token);
            self.schedule_redraw(RedrawReason::Popup);
        }
    }
    impl BufferHandler for Dispatch {
        fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
    }
    // ── Clipboard persistence ────────────────────────────────────────────────
    // A wayland selection is a live `wl_data_source` owned by the copying client, and
    // there is no OS-level clipboard behind it — so when the app exits, the clipboard
    // is gone. These three hooks snapshot the bytes while the source is alive and hand
    // them back at the moment it dies. `clipboard.capture` holds the slot; the reads
    // and writes themselves are pumped by `wire.clipboard` on the event loop.
    //
    // Nothing here may log clipboard CONTENT — mime names, byte counts and generations
    // only.
    impl SelectionHandler for Dispatch {
        // The capture generation the selection was installed against, so a read that
        // raced a newer copy is refused instead of served stale.
        type SelectionUserData = u64;

        fn new_selection(
            &mut self,
            ty: SelectionTarget,
            source: Option<SelectionSource>,
            seat: Seat<Self>,
        ) {
            // A wayland client took the clipboard: tell the X server there is a new
            // owner, so an X client that pastes asks US for the bytes (arriving back as
            // `XwmHandler::send_selection`). Done before the `Clipboard`-only filter
            // below because it is the ownership handover, not the capture.
            if let Some(xwm) = self.xwayland.xwm.as_mut() {
                let mimes = source.as_ref().map(|s| s.mime_types());
                if let Err(err) = xwm.new_selection(ty, mimes) {
                    warn!("failed to announce the wayland selection to xwayland: {err:?}");
                }
            }
            if ty != SelectionTarget::Clipboard {
                return;
            }
            // A copy on the AGENT seat: nothing focuses that seat, so its selection would
            // be offered to nobody. Mirror it onto the primary seat instead.
            if self.seat.agent.as_ref() == Some(&seat) {
                self.mirror_agent_selection(source);
                return;
            }
            // Invalidate FIRST: bump the generation and drop the head before a single
            // byte of the new selection is read. Without this an in-flight capture that
            // completes late would refill the slot with the copy the user just replaced.
            let advertised = source.as_ref().map(|s| s.mime_types().len()).unwrap_or(0);
            let generation = self.clipboard.capture.arm(advertised);
            // Cancel whatever the worker is still reading, including when the clipboard was
            // merely CLEARED — that path returns below without ever reaching the drain, so
            // this is the only thing that stops the superseded reads.
            if let Some(worker) = self.clipboard.worker.as_ref() {
                worker.arm(generation);
            }
            let Some(source) = source else {
                trace!("clipboard cleared by client generation={generation}");
                return;
            };
            let mime_types = policy::ordered(&source.mime_types());
            trace!(
                "clipboard copy generation={generation} flavors={advertised} \
                 mimes={mime_types:?}"
            );
            // Deferred, NOT captured here: smithay calls us before it installs the new
            // selection, so reading now would read the previous clipboard.
            self.clipboard.pending_capture = Some((generation, mime_types));
        }

        fn selection_source_destroyed(
            &mut self,
            ty: SelectionTarget,
            seat: &Seat<Self>,
        ) -> Option<(Vec<String>, Self::SelectionUserData)> {
            if ty != SelectionTarget::Clipboard {
                return None;
            }
            // The agent seat's owner went away: the copy users see is the primary
            // seat's mirror, so that is what gets the persisted bytes. The agent seat
            // itself keeps nothing (it is offered to no one).
            if self.seat.agent.as_ref() == Some(seat) {
                self.finish_capture();
                self.retire_agent_selection();
                return None;
            }
            // The owning client is gone and smithay is about to clear the clipboard.
            // Answering here rather than re-installing afterwards is what keeps this to
            // ONE state transition: clients never see `selection(nil)` followed by a
            // fresh offer.
            //
            // Reads still in flight are taken back from the worker and finished in place.
            // Safe without blocking: the client's exit closed every write end (that is why
            // we are in its destructor) and our own copy was dropped at arm time, so the
            // pipes have no writer left and drain straight to EOF. This is what rescues the
            // common copy-then-immediately-close, where a transfer is still moving at exit.
            //
            // No redraw is scheduled: this runs inside `dispatch_clients`, and the
            // clipboard has no on-screen representation of its own.
            let generation = self.clipboard.capture.generation();
            self.finish_capture();

            if self.clipboard.capture.is_empty() {
                trace!("clipboard owner gone with nothing captured generation={generation}");
                return None;
            }
            let mime_types = self.clipboard.capture.mime_types();
            // captured < advertised means the offer shrank across the exit — the one
            // thing a receiver can observe that the user never asked for.
            info!(
                "clipboard persisted across client exit generation={generation} \
                 captured={} advertised={} bytes={} mimes={mime_types:?}",
                mime_types.len(),
                self.clipboard.capture.advertised(),
                self.clipboard.capture.used()
            );
            Some((mime_types, generation))
        }

        fn send_selection(
            &mut self,
            ty: SelectionTarget,
            mime_type: String,
            fd: std::os::fd::OwnedFd,
            _seat: Seat<Self>,
            user_data: &Self::SelectionUserData,
            client: ClientId,
        ) {
            if ty != SelectionTarget::Clipboard {
                return;
            }
            // The primary seat's mirror of an agent-seat clipboard: the agent-seat
            // client still owns the bytes, so the pipe goes to it.
            if *user_data == crate::state::xwm_impls::AGENT_SELECTION {
                let sent = match self.seat.agent.clone() {
                    Some(agent) => {
                        smithay::wayland::selection::data_device::request_data_device_client_selection(
                            &agent, mime_type, fd,
                        )
                        .map_err(|e| format!("{e:?}"))
                    }
                    None => Err("no agent seat".into()),
                };
                if let Err(err) = sent {
                    warn!("agent-seat clipboard read failed: {err}; retiring the mirror");
                    self.retire_agent_selection();
                }
                return;
            }
            // The clipboard is owned by an X client: the bytes live in the X server, not
            // in our capture, so the pipe goes back over the X connection and the
            // generation check below does not apply.
            if *user_data == crate::state::xwm_impls::X11_SELECTION {
                let sent = match self.xwayland.xwm.as_mut() {
                    Some(xwm) => xwm
                        .send_selection(ty, mime_type, fd)
                        .map_err(|e| format!("{e:?}")),
                    None => Err("no x11 window manager".into()),
                };
                if let Err(err) = sent {
                    // The offer names an owner that cannot answer — the X connection is
                    // gone, or the owning client died between advertising and this read.
                    // Dropping the fd alone would give this paste nothing and leave the
                    // dead offer standing for every paste after it, so retire the
                    // selection: clients see it go away, and the next copy by anyone
                    // installs a live one. One empty paste, not a stuck clipboard.
                    warn!(
                        "failed to read the x11 clipboard for a wayland client: {err};                            retiring the stale offer"
                    );
                    self.retire_x11_selection();
                }
                return;
            }
            // Async: a payload past the pipe buffer would block the compositor if it
            // were written inline. Dropping `fd` on a mismatch closes the pipe, which
            // the pasting client reads as an empty transfer.
            if !self.clipboard.capture.is_current(*user_data) {
                trace!("clipboard read refused, stale generation={user_data}");
                return;
            }
            // No redraw: `receive` is handled inside `dispatch_clients`, so `serve` arms
            // the writer in the same iteration's drain, and what the user actually sees
            // is the PASTING client committing a buffer — which schedules its own redraw
            // through the normal commit path.
            self.clipboard
                .pending_sends
                .push((*user_data, client, mime_type, fd));
        }
    }
    impl DataDeviceHandler for Dispatch {
        fn data_device_state(&mut self) -> &mut DataDeviceState {
            &mut self.clipboard.data_device_state
        }
    }
    // The selection protocols beside wl_data_device. They
    // share `SelectionHandler` (above), so a primary or data-control selection reaches
    // the same ownership path (Xwayland handover included); clipboard persistence
    // still captures only the `Clipboard` target.
    impl smithay::wayland::selection::primary_selection::PrimarySelectionHandler for Dispatch {
        fn primary_selection_state(
            &mut self,
        ) -> &mut smithay::wayland::selection::primary_selection::PrimarySelectionState {
            &mut self.primary_selection
        }
    }
    impl smithay::wayland::selection::wlr_data_control::DataControlHandler for Dispatch {
        fn data_control_state(
            &mut self,
        ) -> &mut smithay::wayland::selection::wlr_data_control::DataControlState {
            &mut self.wlr_data_control
        }
    }
    impl smithay::wayland::selection::ext_data_control::DataControlHandler for Dispatch {
        fn data_control_state(
            &mut self,
        ) -> &mut smithay::wayland::selection::ext_data_control::DataControlState {
            &mut self.ext_data_control
        }
    }

    fn install_syncobj_blocker_hook(surface: &WlSurface) {
        trace!("installing syncobj blocker hook surface={surface:?}");
        add_pre_commit_hook::<Dispatch, _>(surface, |state: &mut Dispatch, _dh, surface| {
            let maybe_acquire = compositor::with_states(surface, |states| {
                let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
                cached.pending().acquire_point.clone()
            });
            let Some(acquire) = maybe_acquire else {
                return;
            };
            let has_new_buffer = compositor::with_states(surface, |states| {
                let mut cached = states.cached_state.get::<SurfaceAttributes>();
                matches!(
                    cached.pending().buffer,
                    Some(BufferAssignment::NewBuffer(_))
                )
            });
            if !has_new_buffer {
                trace!("syncobj: acquire point but no new buffer; skipping blocker");
                return;
            }
            // viud F6: once explicit sync has faulted, no new explicit-sync
            // use is accepted.
            if !crate::wayland::dmabuf::explicit_sync::healthy() {
                refuse_explicit_sync(surface, _dh, "explicit sync faulted");
                return;
            }
            let (blocker, source) = match acquire.generate_blocker() {
                Ok(pair) => pair,
                Err(err) => {
                    // This commit's acquire fence cannot be waited on, so its
                    // buffer would be sampled before the client finished it:
                    // refuse the commit. NOT a global fault: the failure can be
                    // per-commit and transient (an fd limit), and latching would
                    // disconnect every explicit-sync client for the session.
                    warn!("failed to generate syncobj blocker err={err:?}; refusing the commit");
                    refuse_explicit_sync(surface, _dh, "syncobj blocker unavailable");
                    return;
                }
            };
            add_blocker(surface, blocker);
            state.pending_blockers.push((surface.downgrade(), source));
        });
    }

    /// Signal the refused commit's release point (the client is not left
    /// waiting on it) and disconnect the client, rather than accept a buffer
    /// viud cannot release correctly.
    fn refuse_explicit_sync(
        surface: &WlSurface,
        dh: &smithay::reexports::wayland_server::DisplayHandle,
        why: &str,
    ) {
        compositor::with_states(surface, |states| {
            let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
            if let Some(release) = cached.pending().release_point.take()
                && let Err(err) = release.signal()
            {
                warn!("failed to signal a refused syncobj release point err={err}");
            }
        });
        if let Some(client) = surface.client() {
            client.kill(
                dh,
                smithay::reexports::wayland_server::backend::protocol::ProtocolError {
                    code: 0,
                    object_id: 0,
                    object_interface: "wl_display".into(),
                    message: format!("explicit-sync release use unavailable: {why}"),
                },
            );
        }
    }

    /// The surface's commit counter as the pacer last saw it, in its `UserDataMap`:
    /// a gated commit is admitted only when this advanced (new pixels).
    struct LastPacedCommit(
        std::sync::Mutex<Option<smithay::backend::renderer::utils::CommitCounter>>,
    );

    impl CompositorHandler for Dispatch {
        fn compositor_state(&mut self) -> &mut CompositorState {
            &mut self.compositor.state
        }
        fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
            protocols::compositor::client::client_compositor_state(client)
        }
        fn new_surface(&mut self, surface: &WlSurface) {
            crate::exit_capture::register::<Dispatch>(surface);
            install_syncobj_blocker_hook(surface);
            // The comp registry's destroy edge, for every role (a surface with no
            // record, e.g. a cursor or an Xwayland-backed one, is ignored there).
            smithay::wayland::compositor::add_destruction_hook::<Dispatch, _>(
                surface,
                |state: &mut Dispatch, surface: &WlSurface| {
                    use crate::wire::trait_::surface_event::{SurfaceEvent, SurfaceHandle};
                    state.push_surface_event(SurfaceEvent::Destroyed(SurfaceHandle::wl(surface)));
                    if compositor::get_role(surface)
                        == Some(smithay::wayland::shell::wlr_layer::LAYER_SURFACE_ROLE)
                    {
                        state
                            .deferred
                            .push(Deferred::LayerDestroyed(surface.clone()));
                        state.schedule_redraw(RedrawReason::Layer);
                    }
                },
            );
            let Some(scale) = self.fractional.last_emitted() else {
                return;
            };
            rd::new_surface_fractional(scale, surface);
        }
        fn new_subsurface(&mut self, surface: &WlSurface, parent: &WlSurface) {
            use crate::wire::trait_::surface_event::{SurfaceEvent, SurfaceHandle};
            self.push_surface_event(SurfaceEvent::RoleTaken {
                handle: SurfaceHandle::wl(surface),
                role: surfaces::SurfaceRole::Subsurface,
                parent: Some(SurfaceHandle::wl(parent)),
            });
        }
        fn commit(&mut self, surface: &WlSurface) {
            // PROTOCOL only — buffer handling + popup commit; the world effect is
            // applied at drain via `apply_commit`
            on_commit_buffer_handler::<Dispatch>(surface);
            if compositor::get_role(surface)
                == Some(smithay::wayland::shell::xdg::XDG_TOPLEVEL_ROLE)
                && smithay::backend::renderer::utils::with_renderer_surface_state(
                    surface,
                    |state| state.buffer().is_some(),
                )
                .unwrap_or(false)
            {
                protocols::xdg::activation::request::seal_first_map(surface);
            }
            // Committed colour descriptions reach the composite with their buffer.
            crate::wire::color::on_commit(surface);
            self.popup.state.commit(surface);
            if let Some(popup) = self.popup.state.find_popup(surface) {
                match popup {
                    PopupKind::Xdg(ref xdg) => {
                        if !xdg.is_initial_configure_sent() {
                            xdg.send_configure()
                                .unwrap_or_else(|e| abort!("initial configure failed: {e:?}"));
                        }
                    }
                    PopupKind::InputMethod(ref _im) => {}
                    // No initial-configure handshake to complete. An X11 popup is a
                    // window the client already sized and positioned for itself before
                    // anyone presented it as a popup; it is waiting on nothing.
                    PopupKind::X11(_) => {}
                }
            }
            let reason = crate::wire::background_visibility::commit_reason(surface);
            self.committed.push((surface.clone(), reason));
            // Exclusive pacing: while a tagged client is visible, only tagged
            // clients' commits may drive the flip cadence — that is what makes
            // every flip carry exactly one of their frames. The commit itself is
            // still fully processed above; only the redraw trigger is withheld,
            // so a neighbour's content is simply picked up by the next composite
            // a pacer causes.
            //
            // Scoped to CLIENT commits on purpose. Input, camera and animation
            // redraws all reach `schedule_redraw` by other paths and stay live,
            // which is what lets you pan away from a pacer that has stopped
            // committing instead of being stuck looking at it.
            {
                use protocols::tearing::gate;
                use protocols::tearing::pacer;
                let g = gate::get();
                if g == gate::Gate::Off {
                    self.schedule_redraw(reason);
                } else {
                    // Each gate asks a different question of the surface, so the
                    // properties are resolved here rather than assuming the tag:
                    // `Focused` admits the focused window whether or not it is
                    // tagged, and `Visible` admits anything the scene drew.
                    //
                    // The gate's properties belong to the WINDOW, which is the
                    // tree's root surface: keyboard focus is held by the root, and
                    // the scene stamps the root as visible. The commit, though, may
                    // arrive on a SUBSURFACE — native games commonly present their
                    // swapchain on one under the xdg toplevel, and smithay invokes
                    // this handler once per surface of a transaction — so a
                    // subsurface's frame must be judged by its root, or the game
                    // never passes the gate and the loop runs at the floor.
                    let root = {
                        let mut r = surface.clone();
                        while let Some(p) = compositor::get_parent(&r) {
                            r = p;
                        }
                        r
                    };
                    // Focus is resolved ONLY for the gates that read it. It costs
                    // a seat lookup plus a focus-target clone, and this runs on
                    // every client commit — thousands a second under tearing —
                    // while `Tagged` and `Visible` never look at it.
                    let focused = matches!(g, gate::Gate::TaggedFocused | gate::Gate::Focused)
                        && self
                            .seat
                            .seat
                            .get_keyboard()
                            .and_then(|kb| kb.current_focus())
                            .is_some_and(|f| f == root);
                    let frame = gate::frame();
                    let visible = compositor::with_states(&root, |states| {
                        states
                            .data_map
                            .get::<gate::VisibleSurface>()
                            .is_some_and(|v| v.fresh(frame))
                    });
                    // Window-level, like the scene's engagement test: a tag
                    // anywhere in the tree makes every pixel-carrying commit of
                    // that window a frame. Otherwise a game's HUD or overlay
                    // subsurface would engage the gate yet never tick it.
                    //
                    // Resolved through `Verdict`, the SAME path the scene uses to
                    // decide `Scene::target_visible` (`native.render`). It has to be
                    // the same or the two disagree about one window: this gate would
                    // let a client tick the cadence that the scene does not consider a
                    // target at all.
                    let tagged = {
                        use smithay::wayland::compositor::{
                            TraversalAction, with_surface_tree_downward,
                        };
                        let mut verdict = pacer::Verdict::default();
                        with_surface_tree_downward(
                            &root,
                            (),
                            |_, _, _| TraversalAction::DoChildren(()),
                            |_, states, _| {
                                if let Some(tag) = states.data_map.get::<pacer::TearingTag>() {
                                    verdict.absorb(tag);
                                }
                            },
                            |_, _, _| true,
                        );
                        verdict.is_target()
                    };
                    // Only a commit that carries NEW PIXELS is a frame. Smithay's
                    // per-surface commit counter advances exactly when a commit
                    // attaches a new buffer with damage; a commit that attaches
                    // none — a frame-callback request, an input-region or
                    // cursor-hint update — leaves it where it was. Xwayland (via
                    // satellite) commits a game's toplevel on every pointer event
                    // that way, ~1000/s under a wired mouse, and each one used to
                    // tick the pacer: composites above the client's frame rate,
                    // every one a tear spent on nothing new.
                    let advanced = {
                        use smithay::backend::renderer::utils::with_renderer_surface_state;
                        let now = with_renderer_surface_state(surface, |s| s.current_commit());
                        compositor::with_states(surface, |states| {
                            states
                                .data_map
                                .insert_if_missing(|| LastPacedCommit(std::sync::Mutex::new(None)));
                            let slot = states.data_map.get::<LastPacedCommit>().unwrap();
                            let mut last = slot.0.lock().unwrap_or_else(|e| e.into_inner());
                            let advanced = now.is_some() && now != *last;
                            *last = now;
                            advanced
                        })
                    };
                    // The surface passed the commit admission gate. Event-driven
                    // redraws do not consult that gate a second time.
                    if advanced && g.admits(tagged, focused, visible) {
                        self.schedule_redraw_unchecked(reason);
                    } else if reason == RedrawReason::Commit {
                        // The gate withholds the wake, but the next admitted
                        // frame must still see this change to coverage.
                        self.redraw.withhold_commit();
                    }
                }
            }
        }
    }
    impl DmabufHandler for Dispatch {
        fn dmabuf_state(&mut self) -> &mut DmabufState {
            &mut self.dmabuf.state
        }
        fn dmabuf_imported(
            &mut self,
            global: &DmabufGlobal,
            dmabuf: Dmabuf,
            notifier: ImportNotifier,
        ) {
            self.pending_dmabuf.push((*global, dmabuf, notifier));
        }
    }
    impl ToplevelDragHost for Dispatch {
        fn queue_toplevel_drag_move(
            &mut self,
            seat: surfaces::SeatKind,
            surface: WlSurface,
            location: Point<f64, Logical>,
        ) {
            // Last write wins: the grab emits one of these per motion event, and
            // only the newest position is meaningful by the time the drain runs.
            if let Some(slot) = self
                .toplevel_drag
                .moves
                .iter_mut()
                .find(|(owner, s, _)| *owner == seat && *s == surface)
            {
                slot.2 = location;
            } else {
                self.toplevel_drag.moves.push((seat, surface, location));
            }
            self.schedule_redraw(RedrawReason::WindowState);
        }
    }
    impl DndGrabHandler for Dispatch {
        fn cancelled(&mut self, seat: Seat<Self>, _: Point<f64, Logical>) {
            let kind = if seat == self.seat.seat {
                surfaces::SeatKind::Human
            } else {
                surfaces::SeatKind::Agent
            };
            self.dnd.for_seat_mut(kind).active = false;
            if let Some(icon) = self.dnd.for_seat_mut(kind).icon.take() {
                self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Dormant(
                    crate::wire::trait_::surface_event::SurfaceHandle::wl(&icon),
                ));
            }
            self.toplevel_drag
                .settled
                .extend(self.toplevel_drag.carried_surface(kind));
            self.arm_drain();
            // Anything the grab queued on its last motion is now a position for a
            // drag that is over. The frame hook applies these, so leaving them
            // would move the window once more after the carry ended.
            self.toplevel_drag
                .moves
                .retain(|(owner, _, _)| *owner != kind);
            self.toplevel_drag.deactivate_seat(kind);
            self.schedule_redraw(RedrawReason::Input);
        }
        fn dropped(
            &mut self,
            _: Option<smithay::input::dnd::DndTarget<'_, Self>>,
            _: bool,
            seat: Seat<Self>,
            _: Point<f64, Logical>,
        ) {
            let kind = if seat == self.seat.seat {
                surfaces::SeatKind::Human
            } else {
                surfaces::SeatKind::Agent
            };
            self.dnd.for_seat_mut(kind).active = false;
            if let Some(icon) = self.dnd.for_seat_mut(kind).icon.take() {
                self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Dormant(
                    crate::wire::trait_::surface_event::SurfaceHandle::wl(&icon),
                ));
            }
            // The dragged toplevel keeps the position it was carried to: the
            // spec settles it "as if a xdg_toplevel_move operation ended".
            // Read the carried surface BEFORE deactivating — that is what
            // `carried_surface` filters on.
            //
            // This runs with the drag still active: on a physical drop the inner
            // `DnDGrab` is what gets unset (it passes ITSELF to `unset_grab`), so
            // the wrapper's `unset` — which clears `active` — only runs afterwards.
            self.toplevel_drag
                .settled
                .extend(self.toplevel_drag.carried_surface(kind));
            self.arm_drain();
            self.toplevel_drag.deactivate_seat(kind);
            self.schedule_redraw(RedrawReason::Input);
        }
    }
    impl WaylandDndGrabHandler for Dispatch {
        // Smithay validates the source's serial and implicit grab on this seat,
        // but not that the requester owns the surface that grab started on.
        // While the session is locked the only implicit grab is a press on a
        // lock surface, so no drag starts: a guessed serial would otherwise let
        // any client turn the lock surface's press into a drag.
        fn can_start_drag(&mut self, seat: &Seat<Dispatch>) -> bool {
            !self.session_lock.phase().active()
                && (*seat == self.seat.seat || self.seat.agent.as_ref() == Some(seat))
        }
        fn dnd_requested<Src: Source>(
            &mut self,
            source: Src,
            icon: Option<WlSurface>,
            seat: Seat<Dispatch>,
            serial: Serial,
            type_: GrabType,
        ) {
            match type_ {
                GrabType::Pointer => {
                    let Some(ptr) = seat.get_pointer() else {
                        return;
                    };
                    let Some(start_data) = ptr.grab_start_data() else {
                        return;
                    };
                    // `Src` is concretely `WlDataSource` on the wayland path
                    // (`data_device::device`), which is how a toplevel drag
                    // created for this source is recovered. Downcast rather
                    // than widen the handler: other Source impls (xwayland,
                    // client-local) have no drag object and must stay plain.
                    let attached = (&source as &dyn std::any::Any)
                        .downcast_ref::<WlDataSource>()
                        .and_then(|s| self.toplevel_drag.for_source(s).cloned());
                    // Where the drag started, captured before `start_data` is
                    // consumed by the grab. A drag that goes on to attach THIS
                    // toplevel has torn nothing off — see `ToplevelDragData::live`.
                    let origin = start_data.focus.as_ref().map(|(s, _)| s.clone());
                    if let Some(icon) = icon.as_ref() {
                        self.push_surface_event(
                            crate::wire::trait_::surface_event::SurfaceEvent::RoleTaken {
                                handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(icon),
                                role: surfaces::SurfaceRole::DragIcon,
                                parent: None,
                            },
                        );
                    }
                    let kind = if seat == self.seat.seat {
                        surfaces::SeatKind::Human
                    } else {
                        surfaces::SeatKind::Agent
                    };
                    self.dnd.for_seat_mut(kind).icon = icon;
                    self.dnd.for_seat_mut(kind).active = true;
                    if kind == surfaces::SeatKind::Human {
                        self.hover.cancel();
                    }
                    let grab =
                        DnDGrab::new_pointer(&self.output.display_handle, start_data, source, seat);
                    match attached {
                        Some(drag) => {
                            if let Some(d) = drag.data::<ToplevelDragData>() {
                                d.set_seat(kind);
                                d.set_active(true);
                                d.set_origin(origin.as_ref());
                            }
                            ptr.set_grab(
                                self,
                                Paired(ToplevelDragGrab::new(grab, drag)),
                                serial,
                                Focus::Keep,
                            );
                        }
                        None => ptr.set_grab(self, Paired(grab), serial, Focus::Keep),
                    }
                }
                GrabType::Touch => {
                    source.cancel();
                }
            }
        }
    }
    impl WlrLayerShellHandler for Dispatch {
        fn shell_state(&mut self) -> &mut WlrLayerShellState {
            &mut self.layershell.wlr
        }
        fn new_layer_surface(
            &mut self,
            surface: LayerSurface,
            output: Option<WlOutput>,
            layer: Layer,
            namespace: String,
        ) {
            if namespace == "viu-osd" {
                use smithay::reexports::wayland_server::Resource;
                let Some(client) = surface.wl_surface().client() else {
                    surface.send_close();
                    return;
                };
                if !protocols::layershell::osd::authorized(&client, &self.output.display_handle) {
                    surface.send_close();
                    return;
                }
                let Some(mark) = protocols::layershell::osd::Mark::for_client(&client) else {
                    surface.send_close();
                    return;
                };
                smithay::wayland::compositor::with_states(surface.wl_surface(), |state| {
                    state.data_map.insert_if_missing(|| mark);
                });
            }
            self.push_surface_event(
                crate::wire::trait_::surface_event::SurfaceEvent::RoleTaken {
                    handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(
                        surface.wl_surface(),
                    ),
                    role: surfaces::SurfaceRole::Layer,
                    parent: None,
                },
            );
            self.push_surface_event(
                crate::wire::trait_::surface_event::SurfaceEvent::LayerBinding {
                    handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(
                        surface.wl_surface(),
                    ),
                    explicit: output.is_some(),
                },
            );
            self.deferred.push(Deferred::LayerMapped {
                surface,
                output,
                layer,
                namespace,
            });
            self.schedule_redraw(RedrawReason::Layer);
        }
        // The comp policy's panel liveness probe is a re-sent
        // configure; the ack is the answer.
        fn ack_configure(
            &mut self,
            surface: WlSurface,
            configure: smithay::wayland::shell::wlr_layer::LayerSurfaceConfigure,
        ) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::LayerAck {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(&surface),
                serial: configure.serial,
            });
        }
        fn layer_destroyed(&mut self, surface: LayerSurface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Dormant(
                crate::wire::trait_::surface_event::SurfaceHandle::wl(surface.wl_surface()),
            ));
            self.deferred
                .push(Deferred::LayerDestroyed(surface.wl_surface().clone()));
            self.schedule_redraw(RedrawReason::Layer);
        }
        // A popup created with a NULL xdg parent has its layer parent by this
        // callback. Track it in the
        // shared PopupManager so the commit handler sends its initial configure and the
        // draw + hit paths (which walk `PopupManager::popups_for_surface`) find it.
        fn new_popup(
            &mut self,
            parent: LayerSurface,
            popup: smithay::wayland::shell::xdg::PopupSurface,
        ) {
            constrain_popup(self, &popup);
            self.push_surface_event(
                crate::wire::trait_::surface_event::SurfaceEvent::RoleTaken {
                    handle: crate::wire::trait_::surface_event::SurfaceHandle::wl(
                        popup.wl_surface(),
                    ),
                    role: surfaces::SurfaceRole::Popup,
                    parent: Some(crate::wire::trait_::surface_event::SurfaceHandle::wl(
                        parent.wl_surface(),
                    )),
                },
            );
            let _ = self.popup.state.track_popup(PopupKind::Xdg(popup));
            self.schedule_redraw(RedrawReason::Popup);
        }
    }
    impl OutputHandler for Dispatch {}
    /// `xdg_toplevel_icon_v1`. The icon itself is double-buffered on the surface
    /// (`ToplevelIconCachedState`) and read from there on demand by the
    /// introspection extraction — nothing to record here. The redraw is for the
    /// overview's hover card, which paints whatever the surface currently names.
    impl XdgToplevelIconHandler for Dispatch {
        fn set_icon(&mut self, _toplevel: XdgToplevel, _wl_surface: WlSurface) {
            self.schedule_redraw(RedrawReason::WindowState);
        }
    }
    impl ShmHandler for Dispatch {
        fn shm_state(&self) -> &ShmState {
            &self.shm.state
        }
    }
    /// Decoration requests all arrive BEFORE the initial configure for the clients that
    /// matter here (Chromium sets its mode ~16ms before we configure). Sending a configure
    /// from these handlers is what produced the configure→reconfigure pair: the mode
    /// request emitted sequence #1, the initial configure emitted an identical sequence #2,
    /// and Chromium's xx-session-management code CHECK-crashes when a second
    /// `xdg_toplevel.configure` is dispatched before it has acked the first.
    ///
    /// So: record the mode only, and let the initial configure carry it. Once the client is
    /// configured (a mode toggle on a live window) the configure is sent as before.
    ///
    /// The answer itself (server-side unless the client asked for client-side or
    /// SSD is off) is `wayland::xdg::decoration::mode`.
    impl XdgDecorationHandler for Dispatch {
        fn new_decoration(&mut self, toplevel: ToplevelSurface) {
            crate::wayland::xdg::decoration::mode::configure(&toplevel, None);
        }
        fn request_mode(&mut self, toplevel: ToplevelSurface, mode: Mode) {
            crate::wayland::xdg::decoration::mode::configure(&toplevel, Some(mode));
        }
        fn unset_mode(&mut self, toplevel: ToplevelSurface) {
            crate::wayland::xdg::decoration::mode::configure(&toplevel, None);
        }
        /// The client draws its own decorations from now on: drop the chrome
        /// (one frame to show it gone).
        fn decoration_destroyed(&mut self, toplevel: ToplevelSurface) {
            crate::wayland::xdg::decoration::mode::destroyed(&toplevel);
            self.schedule_redraw(RedrawReason::WindowState);
        }
    }

    // Silence unused-import for SeatState (referenced via SeatHandler in state.rs).
    #[allow(dead_code)]
    fn _seatstate_marker(_: &SeatState<Dispatch>) {}
}

// ── XWayland impls (orphan-required here) ─────────────────────────────────────
// The X11 window manager runs against `Dispatch`, not against `Loop`: smithay's
// `xwayland_shell_v1` registers a PRE-COMMIT HOOK typed on the wayland dispatch
// state (`XWaylandShellState::new::<D>` → `serial_commit_hook::<D>`), and that hook
// is what associates an X11 window with its wl_surface — so `D` there is
// necessarily `Dispatch` and `Dispatch: XwmHandler` is forced. That turns out to be
// the right shape anyway: like every other handler here these run world-free and
// record onto outboxes the rim drains.
//
// The X11 event source therefore lives on a NESTED calloop loop whose data is
// `Dispatch`; the loader owns it and pumps it from the outer loop (see
// `kernel.loader/…/execute.base/xwayland.rs`).
pub mod xwm_impls {
    use super::Dispatch;
    use super::RedrawReason;
    use crate::state::deferred::Deferred;
    use protocols::window::find::Shell;

    use smithay::reexports::wayland_server::Resource;
    use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
    use smithay::utils::{Logical, Rectangle};
    use smithay::wayland::selection::SelectionTarget;
    use smithay::wayland::selection::data_device::request_data_device_client_selection;
    use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
    use smithay::xwayland::xwm::{Reorder, ResizeEdge, XwmId};
    use smithay::xwayland::{X11Surface, X11Wm, XWaylandClientData, XwmHandler};
    use std::os::fd::OwnedFd;
    use x11_wm::focus as xwayland_focus;

    /// The `SelectionUserData` (a clipboard capture generation everywhere else) that
    /// means "this selection is owned by an X11 client". A paste against it is routed
    /// back over the X connection instead of served from the capture, and no real
    /// generation can collide with it — `Capture::arm` counts up from zero, one per
    /// copy.
    pub const X11_SELECTION: u64 = u64::MAX;

    /// The `SelectionUserData` of the primary seat's offer that mirrors a
    /// clipboard a client set on the AGENT seat. A paste against it is answered by
    /// that client through the agent seat (`request_data_device_client_selection`),
    /// exactly as [`X11_SELECTION`] routes to the X server; the capture snapshots
    /// the same client so the copy survives it (`retire_agent_selection`). Like
    /// `X11_SELECTION`, no capture generation can reach it.
    pub const AGENT_SELECTION: u64 = u64::MAX - 1;

    impl XWaylandShellHandler for Dispatch {
        fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
            &mut self.xwayland.shell
        }
        /// The X11 window found its wl_surface. Indexed for the focus path, which has
        /// only a `WlSurface` to go on (see `xwayland_focus::indexed`), and a frame is
        /// asked for: this is the moment the window becomes drawable.
        fn surface_associated(&mut self, _xwm: XwmId, surface: WlSurface, window: X11Surface) {
            // A tearing verdict reached before this moment has been waiting on the
            // `X11Surface` for somewhere to go — see `shell::mark_tearing_target`. This is
            // that moment.
            protocols::window::shell::promote_tearing_target(&window, &surface);
            // First association is first drawable, which ends the window's self-sizing
            // period — see `shell::may_self_size`. Latched, so a remap does not reopen it.
            protocols::window::shell::mark_shown(&window);
            // A popup candidate was NOT queued at map time, because the popup/window
            // decision needs this surface and it did not exist yet (`queue_x11_map`).
            // This is the entry that carries it.
            //
            // The LATCH decides, never the classifier a second time. `is_popup_x11_surface`
            // reads properties the client may change between the map request and this
            // moment, so re-asking is asking a question whose answer can have moved: held
            // there and declined here means nothing ever queues the window. Taking the
            // latch also means an association alone cannot queue a map — it is driven by a
            // client message that checks nothing about map state.
            if protocols::window::shell::take_held_map(&window) {
                self.deferred
                    .push(Deferred::WindowMapped(crate::state::deferred::Mapped::X11(
                        Box::new(window.clone()),
                    )));
            }
            // An activation that found no surface to focus (focus-on-map can run
            // before Xwayland associates one, `activate_window`): focus it now, if
            // it is still the activated window and nothing took the keyboard since.
            if protocols::window::shell::take_deferred_focus(&window)
                && window.is_activated()
                && let Some(keyboard) = self.seat.seat.get_keyboard()
                && keyboard.current_focus().is_none()
            {
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                self.focus_keyboard(&keyboard, Some(surface.clone()), serial);
                self.hover.dialog_associated(window.window_id(), serial);
            }
            xwayland_focus::index(&surface, window);
            self.schedule_redraw(RedrawReason::Map);
        }
    }

    /// Queue an X11 map for the drain — unless it is a popup CANDIDATE with no
    /// `wl_surface` yet, in which case LATCH it and let `surface_associated` queue it.
    ///
    /// The drain could only HOLD such an entry (`child::as_popup` needs the surface), and
    /// `surface_associated` queues the one that carries it. Pushing here as well was a
    /// second entry for one map: the drain resolves identity against the Space, which a
    /// tracked popup is not in, so the duplicate minted a second `Window` and a second
    /// popup node for the same surface — a menu drawn and hit-tested twice.
    ///
    /// The classification is made HERE and only here. Every input to it except
    /// override-redirect is an ordinary X property the client may change at any moment
    /// and smithay re-reads on `PropertyNotify`, so deciding again at the association
    /// asked the same question of different facts — and the two could disagree in the
    /// direction that queues nothing at all. The latch carries this answer forward
    /// instead; the drain's own dedup goes back to being a safety net rather than the
    /// thing that makes the duplicate harmless.
    fn queue_x11_map(dispatch: &mut Dispatch, window: X11Surface) {
        if window.wl_surface().is_none() && protocols::window::ident::is_popup_x11_surface(&window)
        {
            protocols::window::shell::hold_map_for_surface(&window);
            return;
        }
        dispatch
            .deferred
            .push(Deferred::WindowMapped(crate::state::deferred::Mapped::X11(
                Box::new(window),
            )));
        dispatch.schedule_redraw(RedrawReason::Map);
    }

    impl XwmHandler for Dispatch {
        fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
            self.xwayland
                .xwm
                .as_mut()
                .unwrap_or_else(|| abort!("xwm event dispatched with no window manager"))
        }

        // Creation is not mapping: an X11 client creates windows it may never show. The
        // compositor learns about one when it asks to be mapped, below.
        fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}
        fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

        /// A managed X11 window wants to be shown. It joins `deferred` beside xdg
        /// toplevels rather than getting an outbox of its own, so one drain arm maps
        /// both kinds and an X11 window picks up the same uuid, placeholder, draw-order
        /// and introspection treatment as any other window.
        fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
            // What the compositor will and will not do for this window, before the client can ask —
            // notably NOT move or resize, which `move_request`/`resize_request` refuse.
            protocols::window::shell::declare_managed(&window);
            // At the BOTTOM of the X stack: a new window must not take pointer events
            // from whatever the pointer is already on before the pointer reaches it.
            self.lower_new_x11(&window);
            if let Err(err) = window.set_mapped(true) {
                warn!("x11 map failed: {err:?}");
                return;
            }
            queue_x11_map(self, window);
        }

        /// Menus, tooltips and drag icons. The compositor deliberately treats these as ORDINARY
        /// windows — same outbox, same uuid, same placeholder, same resize and scale
        /// functions — rather than as chrome that every consumer has to filter out.
        /// The client asked the X server that no window manager touch it; we manage it
        /// anyway, which is what makes it behave like everything else on the canvas.
        fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
            queue_x11_map(self, window);
        }

        /// WITHDRAWN — the window leaves the Space, but its identity is kept so a remap
        /// resolves the same uuid and slot. See [`Deferred::WindowWithdrawn`].
        ///
        /// X11 cannot tell "hidden and coming back" from "closed for good", because they
        /// are the same operation: a client withdraws by unmapping, keeps the window id,
        /// and may map it again whenever it likes. Only `DestroyNotify` means gone. So
        /// this does not try to guess — it retires the window from the Space and leaves a
        /// placeholder, which is the representation of BOTH ("this was here, you can get
        /// it back"), and keeps enough to restore it exactly if a map does come back.
        ///
        /// It used to keep the element in the Space instead, treating the unmap as a pure
        /// hide. That fixed the identity half — a Wine/SDL windowed↔fullscreen toggle or a
        /// GTK/Qt hide()/show() no longer remapped camera-centred under a new uuid — but
        /// it left a window in the Space that could never be shown, and every consumer
        /// that trusts `elements()` had to be taught about it one at a time. The
        /// decoration was the one that gave it away: a closed Steam left its border drawn
        /// around nothing.
        ///
        /// The X server dying still retires everything (`xwayland::died`), the withdrawn
        /// record included.
        fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
            // `set_mapped` is a window-manager operation, and an override-redirect
            // window is the one kind that must never receive one: it told the X server
            // no WM may touch it, and unlike placement this cannot be overridden from
            // our side.
            if !window.is_override_redirect()
                && let Err(err) = window.set_mapped(false)
            {
                warn!("x11 unmap failed: {err:?}");
            }
            crate::wayland::grab::interactive::abandon_shortcut_of(
                self,
                &crate::wire::trait_::surface_event::SurfaceHandle::x11(&window),
            );
            self.deferred
                .push(Deferred::WindowWithdrawn(Box::new(window)));
            self.schedule_redraw(RedrawReason::Unmap);
        }

        fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
            self.hover.forget_x11(window.window_id());
            // Nothing to un-index: the surface→X11 mapping the focus path reads lives
            // on the wl_surface itself (`xwayland_focus::indexed`) and goes away with it.
            self.deferred.push(Deferred::WindowDestroyed {
                window: Shell::X11(Box::new(window)),
                drag_discard: false,
            });
            self.schedule_redraw(RedrawReason::Unmap);
        }

        /// The client asks for a geometry.
        ///
        /// Its SIZE is honoured only while the window may still size itself
        /// (`shell::may_self_size`): before it has first been shown, or for its whole
        /// life if it is a child. That is the one X11 request with no wayland equivalent
        /// — an xdg client cannot ask to be resized at all — so it is narrowed to the
        /// period that does have one, the settling before first map where the client
        /// states how big it wants to be and the initial map reads it straight back off
        /// `last_configure`. Afterwards the compositor owns the size, and granting would
        /// desync `last_configure` from what `shell::stage` staged for no visible effect.
        ///
        /// Its POSITION is honoured only for a CHILD (`WM_TRANSIENT_FOR`). A child keeps
        /// the position its client chose, because the parent-relative DIFFERENCE is the
        /// one geometric fact that crosses the X boundary (`child::parent_offset`,
        /// `shell::flush_pending`) — and a dialog created at (0,0) and moved to centre on
        /// its parent BEFORE mapping (Wine, GTK2, Tk, Java all do this) arrives here as a
        /// ConfigureRequest, not as a CreateWindow geometry. Refusing it anchored every
        /// such dialog at its parent's top-left corner. A MAPPED toplevel's position is
        /// refused: every toplevel lives at `shell::X11_ORIGIN`, exactly as an xdg
        /// toplevel has no say in its placement. Before it maps, its x/y is granted:
        /// the initial placement reads it from `last_configure`.
        fn configure_request(
            &mut self,
            _xwm: XwmId,
            window: X11Surface,
            x: Option<i32>,
            y: Option<i32>,
            w: Option<u32>,
            h: Option<u32>,
            reorder: Option<Reorder>,
        ) {
            use protocols::window::shell;
            let last = window.last_configure();
            let mut geometry = last;
            // A toplevel's x/y is also honoured BEFORE it is mapped. A pre-map
            // ConfigureRequest is how an X client states where it wants to appear;
            // it lands in `last_configure`, which the initial placement
            // (`x11_place::initial`) reads. Once mapped, the compositor owns the position.
            if window.is_transient_for().is_some() || !window.is_mapped() {
                if let Some(x) = x {
                    geometry.loc.x = x;
                }
                if let Some(y) = y {
                    geometry.loc.y = y;
                }
            }
            if shell::may_self_size(&window) {
                if let Some(w) = w {
                    geometry.size.w = w as i32;
                }
                if let Some(h) = h {
                    geometry.size.h = h as i32;
                }
            }
            // Nothing granted. ICCCM 4.1.5 requires the window manager to say so with a
            // SYNTHETIC ConfigureNotify carrying the unchanged geometry — the real one
            // only arrives if the server actually reconfigured something — and a client
            // that never hears back cannot tell "declined" from "lost". `configure(None)`
            // is smithay's spelling of exactly that.
            let sent = match geometry == last {
                true => window.configure(None),
                false => window.configure(geometry),
            };
            if let Err(err) = sent {
                warn!("x11 configure failed: {err:?}");
            }
            // Only a raise to the top is honoured: the compositor owns the
            // stacking, so relative restacks (Above/Below a sibling, Bottom) are
            // ignored. The policy answers it as `comp.window.raise` (no focus).
            if matches!(reorder, Some(Reorder::Top)) && !window.is_override_redirect() {
                self.push_surface_event(
                    crate::wire::trait_::surface_event::SurfaceEvent::Request {
                        handle: crate::wire::trait_::surface_event::SurfaceHandle::x11(&window),
                        request: crate::wire::trait_::surface_event::WindowRequest::Raise,
                    },
                );
            }
        }

        /// The X server reporting a window's geometry.
        ///
        /// For a MANAGED window this is the echo of the compositor's own configure, and acting on it
        /// would let a client walk itself around the canvas. An OVERRIDE-REDIRECT window
        /// is the opposite: the compositor never configures one, and the client keeps repositioning
        /// and resizing it after it is mapped. Nothing is applied here — smithay has
        /// already written `last_configure`, which the popup offset and window path read
        /// live — but the REDRAW is owed, since the geometry changed with no commit.
        fn configure_notify(
            &mut self,
            _xwm: XwmId,
            window: X11Surface,
            _geometry: Rectangle<i32, Logical>,
            _above: Option<u32>,
        ) {
            if window.is_override_redirect() {
                self.schedule_redraw(RedrawReason::WindowState);
            }
        }

        fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
            self.deferred.push(Deferred::WindowFullscreen {
                window: Shell::X11(Box::new(window)),
                on: true,
            });
            self.schedule_redraw(RedrawReason::WindowState);
        }

        fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
            self.deferred.push(Deferred::WindowFullscreen {
                window: Shell::X11(Box::new(window)),
                on: false,
            });
            self.schedule_redraw(RedrawReason::WindowState);
        }

        /// The X connection closed under us. Recorded, not acted on: the teardown needs
        /// the loader — it owns the pump, `DISPLAY` and the session env — and the pump
        /// reads this flag right after the dispatch that set it (see
        /// `kernel.loader/…/execute.base/xwayland.rs`). Without it an orderly Xwayland
        /// exit was invisible: smithay reports it as `Ok` plus this callback, never as
        /// the dispatch error the pump was watching for.
        fn disconnected(&mut self, _xwm: XwmId) {
            self.xwayland.disconnected = true;
        }

        // Client-driven move/resize grabs are refused for X11 for the same reason they
        // are for xdg (`XdgShellHandler::move_request`/`resize_request` are empty):
        // windows are moved and sized on the canvas, by the user.
        // Client-driven grabs are refused, the same as the xdg `move_request` /
        // `resize_request` stubs above. Verified not to be reached in practice: Firefox
        // never sent one while its CSD strip was unclickable, which is what ruled
        // `_NET_WM_MOVERESIZE` out as the cause of that.
        // `_NET_WM_MOVERESIZE`: the same grab as xdg's, on
        // whatever implicit pointer grab the client is holding (the message carries
        // no serial). Refused for a maximised or fullscreen window.
        fn resize_request(
            &mut self,
            _xwm: XwmId,
            window: X11Surface,
            _button: u32,
            edges: ResizeEdge,
        ) {
            let edges = match edges {
                ResizeEdge::Top => 1,
                ResizeEdge::Bottom => 2,
                ResizeEdge::Left => 4,
                ResizeEdge::TopLeft => 5,
                ResizeEdge::BottomLeft => 6,
                ResizeEdge::Right => 8,
                ResizeEdge::TopRight => 9,
                ResizeEdge::BottomRight => 10,
            };
            self.x11_interactive(&window, edges);
        }
        fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
            self.x11_interactive(&window, 0);
        }

        /// Title, class, icon, hints. Nothing is cached on the compositor's side — `window.ident` reads
        /// them off the surface on demand — so this mostly only has to make sure whatever
        /// paints them repaints.
        ///
        /// `Hints` and `Protocols` are the exception, and they are a FOCUS concern rather
        /// than a paint one. `X11Surface::set_input_focus` dispatches on
        /// `input_model()`, which is `(WM_HINTS.input, WM_PROTOCOLS ∋ WM_TAKE_FOCUS)` read
        /// from smithay's cache — and `WmInputModel::None` (both absent/false) makes it
        /// return having done NOTHING: no `SetInputFocus`, no `WM_TAKE_FOCUS`. A client
        /// that sets those properties AFTER we focused it is therefore focused as far as
        /// the compositor and `_NET_ACTIVE_WINDOW` are concerned while the X server's input focus
        /// never moved, so its keys go elsewhere. It looks like "the window won't take the
        /// keyboard until I click away and back a few times" — each click being another
        /// roll of the same race.
        ///
        /// So when the model's inputs change, re-assert focus for the window that
        /// currently holds it. Idempotent, and the same shape as
        /// `shell::promote_tearing_target`: a decision made once, replayed when the fact
        /// it depended on finally arrives.
        fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Request {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::x11(&window),
                request: crate::wire::trait_::surface_event::WindowRequest::Maximize(true),
            });
        }
        fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Request {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::x11(&window),
                request: crate::wire::trait_::surface_event::WindowRequest::Maximize(false),
            });
        }
        fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Request {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::x11(&window),
                request: crate::wire::trait_::surface_event::WindowRequest::Minimize,
            });
        }
        // viud (integration E2): the four requests the comp policy answers
        // (policy-host `apply_client_requests`); queued like `minimize_request`.
        fn unminimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Request {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::x11(&window),
                request: crate::wire::trait_::surface_event::WindowRequest::Unminimize,
            });
        }
        // The XWM dispatches `_NET_ACTIVE_WINDOW` ONLY as `activate_request`
        // (its default forwards to `active_window_request`).
        fn activate_request(
            &mut self,
            _xwm: XwmId,
            window: X11Surface,
            _source: u32,
            _timestamp: u32,
            _current: Option<X11Surface>,
        ) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Request {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::x11(&window),
                request: crate::wire::trait_::surface_event::WindowRequest::Activate,
            });
        }
        fn desktop_request(&mut self, _xwm: XwmId, window: X11Surface, desktop: u32, _source: u32) {
            self.push_surface_event(crate::wire::trait_::surface_event::SurfaceEvent::Request {
                handle: crate::wire::trait_::surface_event::SurfaceHandle::x11(&window),
                request: crate::wire::trait_::surface_event::WindowRequest::Desktop(desktop),
            });
        }
        fn current_desktop_request(&mut self, _xwm: XwmId, desktop: u32, _timestamp: u32) {
            self.push_surface_event(
                crate::wire::trait_::surface_event::SurfaceEvent::CurrentDesktop(desktop),
            );
        }
        fn property_notify(
            &mut self,
            _xwm: XwmId,
            window: X11Surface,
            property: smithay::xwayland::xwm::WmWindowProperty,
        ) {
            use smithay::xwayland::xwm::WmWindowProperty;
            if matches!(property, WmWindowProperty::Title | WmWindowProperty::Class) {
                self.push_surface_event(
                    crate::wire::trait_::surface_event::SurfaceEvent::x11_names(&window),
                );
            }
            // viud (integration E4): the owner a move follows to OR children.
            if matches!(property, WmWindowProperty::TransientFor) {
                self.push_surface_event(
                    crate::wire::trait_::surface_event::SurfaceEvent::x11_transient_for(&window),
                );
            }
            if matches!(
                property,
                WmWindowProperty::Hints | WmWindowProperty::Protocols
            ) {
                // `window_id()`, never `==`: `X11Surface`'s `PartialEq` folds in an
                // aliveness test, so a surface smithay has marked dead equals nothing —
                // not even itself.
                let focused = self
                    .seat
                    .seat
                    .get_keyboard()
                    .and_then(|kb| kb.current_focus())
                    .and_then(|surface| xwayland_focus::indexed(&surface))
                    .is_some_and(|focused| focused.window_id() == window.window_id());
                if focused {
                    window.set_input_focus(true);
                }
            }
            self.schedule_redraw(RedrawReason::WindowState);
        }

        // ── Selection bridge ──────────────────────────────────────────────────────
        // X11 and wayland selections are two ownership models over one clipboard. The
        // rule here: whoever copied last owns it, and the other side is told there is a
        // new owner so it can ask for the bytes when a paste happens.

        /// An X client asks to read the selection. Granted only while an X11 window
        /// holds keyboard focus — otherwise any X client could poll the clipboard of
        /// whatever the user is actually working in.
        fn allow_selection_access(&mut self, _xwm: XwmId, _selection: SelectionTarget) -> bool {
            let Some(keyboard) = self.seat.seat.get_keyboard() else {
                return false;
            };
            let Some(focus) = keyboard.current_focus() else {
                return false;
            };
            let Ok(client) = self.output.display_handle.get_client(focus.id()) else {
                return false;
            };
            client.get_data::<XWaylandClientData>().is_some()
        }

        /// An X client is reading a selection the WAYLAND side owns: get the bytes into
        /// the pipe the X server handed us.
        ///
        /// Two owners hide behind "the wayland side", and they are served differently.
        /// A live client answers through `request_data_device_client_selection`, which
        /// hands it the fd. A clipboard the compositor PERSISTED past its owner's exit is a
        /// compositor-provided selection, and that function refuses one outright
        /// (`SelectionRequestError::ServerSideSelection`) — having already consumed the
        /// fd, so the paste comes back empty and the caller cannot retry. Routing it to
        /// the capture instead is what gives an X client the same persisted clipboard a
        /// wayland client gets: without it, copy in a wayland app, close it, paste in an
        /// X app is silently empty.
        ///
        /// `current_data_device_selection_userdata` is the discriminator, and an exact
        /// one — it answers `Some` for a COMPOSITOR-provided selection and `None` for a
        /// client-provided one, which is the very distinction that decides the route.
        fn send_selection(
            &mut self,
            _xwm: XwmId,
            selection: SelectionTarget,
            mime_type: String,
            fd: OwnedFd,
        ) {
            if selection != SelectionTarget::Clipboard {
                return;
            }
            // Scoped: the `Ref` borrows the seat's `RefCell`, and everything below wants
            // `&mut self`.
            let compositor_owned = {
                let held = smithay::wayland::selection::data_device::current_data_device_selection_userdata::<Dispatch>(
                    &self.seat.seat,
                );
                held.map(|user_data| *user_data)
            };
            match compositor_owned {
                // The X server asking us for a selection the X server itself owns. smithay
                // does not do this — it calls here only while we are the X-side owner — so
                // this is an impossible state rather than a case to serve, and answering it
                // would ask the X server for bytes it is waiting on us for.
                Some(X11_SELECTION) => {
                    warn!("xwayland asked us for the clipboard it owns itself; dropping the read");
                }
                // An X client pasting the mirror of an agent-seat clipboard: the
                // agent-seat client answers, as for a wayland reader.
                Some(AGENT_SELECTION) => {
                    let sent = match self.seat.agent.clone() {
                        Some(agent) => request_data_device_client_selection(&agent, mime_type, fd)
                            .map_err(|e| format!("{e:?}")),
                        None => Err("no agent seat".into()),
                    };
                    if let Err(err) = sent {
                        warn!("xwayland read of the agent-seat clipboard failed: {err}");
                        self.retire_agent_selection();
                    }
                }
                // A persisted clipboard: queue it exactly as a wayland paste is queued.
                // `serve` re-checks the generation and closes the pipe (an empty transfer)
                // for a flavor the capture did not keep, which is the same answer a wayland
                // client gets for one.
                Some(generation) => {
                    let Some(client) = self.xwayland.client.clone() else {
                        warn!("clipboard read for xwayland with no client recorded");
                        return;
                    };
                    self.clipboard
                        .pending_sends
                        .push((generation, client, mime_type, fd));
                }
                None => {
                    if let Err(err) =
                        request_data_device_client_selection(&self.seat.seat, mime_type, fd)
                    {
                        warn!("xwayland clipboard read from the wayland owner failed: {err:?}");
                    }
                }
            }
        }

        /// An X client took the clipboard. The wayland side is pointed at it with the
        /// [`X11_SELECTION`] marker as its user data, which is what routes a later
        /// paste back over the X connection.
        fn new_selection(
            &mut self,
            _xwm: XwmId,
            selection: SelectionTarget,
            mime_types: Vec<String>,
        ) {
            if selection != SelectionTarget::Clipboard {
                return;
            }
            trace!(
                "clipboard taken by an x11 client flavors={}",
                mime_types.len()
            );
            // Invalidate FIRST, exactly as the wayland `new_selection` does: bump the
            // generation and drop the head before a byte of the new selection is read,
            // so an in-flight capture that finishes late cannot refill the slot with the
            // copy the user just replaced.
            let advertised = mime_types.len();
            let generation = self.clipboard.capture.arm(advertised);
            if let Some(worker) = self.clipboard.worker.as_ref() {
                worker.arm(generation);
            }
            let ordered = protocols::clipboard::policy::ordered(&mime_types);
            let dh = self.output.display_handle.clone();
            let seat = self.seat.seat.clone();
            // The offer goes in BEFORE the capture is queued, and here that ordering is
            // free: we install the selection ourselves, synchronously. (The wayland side
            // has to defer for the opposite reason — smithay calls its hook *before*
            // installing, so reading there would read the previous clipboard.) `arm`
            // reads the owner back off the seat, so it must find this one already set.
            smithay::wayland::selection::data_device::set_data_device_selection::<Dispatch>(
                &dh,
                &seat,
                mime_types,
                X11_SELECTION,
            );
            // Captured for the same reason a wayland copy is: the bytes live in the X
            // client, so they die with it. While that client is alive the offer above
            // routes pastes to it and this snapshot is unused; `retire_x11_selection`
            // is what promotes the snapshot when it exits.
            self.clipboard.pending_capture = Some((generation, ordered));
        }

        fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
            if selection != SelectionTarget::Clipboard {
                return;
            }
            // Asked of the SEAT, not of a flag we maintain alongside it. "Does an X
            // client own the clipboard right now" is already recorded, exactly once, as
            // the selection's user data — a duplicate `bool` could only ever agree with
            // it or be a bug, and the bug is silent in both directions: stuck true
            // clears a wayland client's clipboard, stuck false leaves a dead X offer
            // standing.
            //
            // The `Ref` is dropped before the clear below, which takes the same seat.
            let mirrored = {
                let held = smithay::wayland::selection::data_device::current_data_device_selection_userdata::<Dispatch>(
                    &self.seat.seat,
                );
                held.is_some_and(|user_data| *user_data == X11_SELECTION)
            };
            if !mirrored {
                return;
            }
            // Retire, not clear: the X owner going away is the moment the capture taken
            // when it copied becomes the clipboard. `retire_x11_selection` falls back to
            // a clear when nothing was captured.
            self.retire_x11_selection();
        }
    }
}
