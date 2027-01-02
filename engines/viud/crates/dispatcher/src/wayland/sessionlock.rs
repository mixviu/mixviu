// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! ext-session-lock-v1 (integration batch C).
//!
//! What the protocol must decide on the spot is decided here, in the
//! handlers: whether a lock is accepted (none active, the owner alive, an
//! output to show it on), which lock object may create surfaces, each lock
//! surface's immediate configure at its output's size, and the
//! Locking → Unlocked abort / Locked → Orphaned transitions when the lock
//! object or its client goes. The seats are released, and input methods
//! suspended, the moment a lock is accepted ([`Dispatch::release_seats`]), so
//! no input reaches a client before the policy's next pass. The rest of what
//! the lock does to the compositor (focus arbitration, drawing, the Bus
//! surface) is the comp policy's, in world `comp::session_lock`, which reads
//! [`SessionLock`].
//!
//! `locked` is sent only once every output has PRESENTED a lock frame (the
//! blank, plus whatever lock surface it has) since the lock began: the scene
//! marks a frame built ([`SessionLock::mark_built`]), the present path marks
//! it presented ([`SessionLock::mark_presented`]), and the policy confirms
//! ([`SessionLock::confirm_if_presented`]). There is no deadline, and an
//! orphaned lock (owner gone while Locked) stays until restart.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use smithay::output::Output;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::wayland::session_lock::{
    LockSurface, LockSurfaceConfigure, SessionLockHandler, SessionLockManagerState, SessionLocker,
};

use crate::state::{Dispatch, RedrawReason};
use crate::wire::trait_::surface_event::{SurfaceEvent, SurfaceHandle};

/// `focus.session_lock` (the wire values; `unlocking` is a KMS-gate phase
/// with no viud counterpart yet).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Unlocked,
    Locking,
    Locked,
    /// The owner died while Locked: the blank stays, nothing can unlock it.
    Orphaned,
}

impl Phase {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Unlocked => "none",
            Self::Locking => "locking",
            Self::Locked => "locked",
            Self::Orphaned => "orphaned",
        }
    }

    pub const fn active(self) -> bool {
        !matches!(self, Self::Unlocked)
    }
}

pub struct SessionLock {
    manager: SessionLockManagerState,
    phase: Phase,
    resource: Option<ExtSessionLockV1>,
    locker: Option<SessionLocker>,
    /// Bumped by every accepted lock.
    generation: u64,
    /// The lock surfaces, by output name.
    surfaces: BTreeMap<String, LockSurface>,
    /// Outputs that drew / presented a lock frame in this generation. Cells:
    /// the scene and the present path hold the loop shared.
    built: RefCell<BTreeSet<String>>,
    presented: RefCell<BTreeSet<String>>,
    /// The main keyboard's focus when the lock was accepted, kept until the
    /// lock ends: an abort gives it back at once, whether or not the policy
    /// entered the lock (it holds its own copy for unlock, [`Self::entered`]).
    prior_focus: Option<WlSurface>,
    /// Accepted and not yet entered by the policy.
    before_entry: bool,
    /// A lock was given up before the policy entered it: the main pointer
    /// owes a retarget to what is under it now, settled by the next pass or
    /// first by pointer input (seat `pointer::input::settle_lock_retarget`;
    /// a lock the policy entered is retargeted at viud's `lock_ended`).
    /// Cleared when a lock is accepted, so none fires into the next lock.
    retarget_owed: bool,
}

impl SessionLock {
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            // Any client may lock (agentic-first: no gate on who).
            manager: SessionLockManagerState::new::<Dispatch, _>(display, |_client: &Client| true),
            phase: Phase::Unlocked,
            resource: None,
            locker: None,
            generation: 0,
            surfaces: BTreeMap::new(),
            built: RefCell::new(BTreeSet::new()),
            presented: RefCell::new(BTreeSet::new()),
            prior_focus: None,
            before_entry: false,
            retarget_owed: false,
        }
    }

    /// The policy entered the lock: the main keyboard's focus when the lock
    /// was accepted, for the policy to restore at unlock (the lock keeps its
    /// own copy for an abort). The pointer is the policy's from here.
    pub fn entered(&mut self) -> Option<WlSurface> {
        self.before_entry = false;
        self.prior_focus.clone()
    }

    /// Whether the main pointer owes a retarget: a lock was given up before
    /// the policy entered it.
    pub fn retarget_owed(&self) -> bool {
        self.retarget_owed
    }

    /// The owed retarget ran.
    pub fn retargeted(&mut self) {
        self.retarget_owed = false;
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The lock surface on `output`, if the lock has one there.
    pub fn surface_for(&self, output: &str) -> Option<&LockSurface> {
        self.surfaces.get(output)
    }

    /// Whether `surface` is one of this lock's surfaces.
    pub fn owns(&self, surface: &WlSurface) -> bool {
        self.surfaces
            .values()
            .any(|lock| lock.wl_surface() == surface)
    }

    /// Whether `surface` is one of this lock's surfaces or a subsurface of
    /// one (the locked hit test can put the pointer on either).
    pub fn owns_tree(&self, surface: &WlSurface) -> bool {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        self.owns(&root)
    }

    pub fn surfaces(&self) -> impl Iterator<Item = (&String, &LockSurface)> {
        self.surfaces.iter()
    }

    /// The scene drew a lock frame for `output` in this generation.
    pub fn mark_built(&self, output: &str) {
        if self.phase.active() {
            self.built.borrow_mut().insert(output.to_string());
        }
    }

    /// `output` presented a frame; it counts only if a lock frame was built
    /// for it in this generation.
    pub fn mark_presented(&self, output: &str) {
        if self.phase == Phase::Locking && self.built.borrow().contains(output) {
            self.presented.borrow_mut().insert(output.to_string());
        }
    }

    /// Send `locked` once every one of `outputs` presented a lock frame.
    /// Returns whether the lock was confirmed now.
    pub fn confirm_if_presented<'a>(&mut self, outputs: impl IntoIterator<Item = &'a str>) -> bool {
        if self.phase != Phase::Locking {
            return false;
        }
        let presented = self.presented.borrow();
        let mut any = false;
        for output in outputs {
            any = true;
            if !presented.contains(output) {
                return false;
            }
        }
        drop(presented);
        if !any {
            return false;
        }
        if let Some(locker) = self.locker.take() {
            locker.lock();
        }
        self.phase = Phase::Locked;
        true
    }

    /// Back to Unlocked: the lock is gone (unlocked, or aborted while
    /// Locking). A pending locker is dropped, which answers `finished`.
    fn clear(&mut self) {
        self.phase = Phase::Unlocked;
        self.resource = None;
        self.locker = None;
        self.surfaces.clear();
        self.built.borrow_mut().clear();
        self.presented.borrow_mut().clear();
        self.prior_focus = None;
        self.before_entry = false;
    }
}

/// A timestamp on libinput's clock for events the lock synthesizes (as world
/// `seat::event_time_ms`).
fn event_time_ms() -> u32 {
    smithay::utils::Clock::<smithay::utils::Monotonic>::new()
        .now()
        .as_millis()
}

/// Release to the keyboard's focus every held non-modifier key whose press it
/// saw (forwarded, not taken by a binding), before focus leaves it: a client
/// that tracks its own key state would otherwise come back to a stuck key.
/// The same rule as seat `release_held_keys`, which the policy runs when it
/// enters the lock and which then finds nothing left.
fn release_held_keys(
    state: &mut Dispatch,
    keyboard: &smithay::input::keyboard::KeyboardHandle<Dispatch>,
    time: u32,
) {
    use smithay::backend::input::KeyState;
    use smithay::input::keyboard::FilterResult;
    let forwarded = keyboard.forwarded_pressed_keys();
    let held: Vec<_> = keyboard.with_pressed_keysyms(|syms| {
        syms.iter()
            .filter(|sym| forwarded.contains(&sym.raw_code()))
            .filter(|sym| !matches!(sym.modified_sym().raw(), 0xffe1..=0xffee | 0xff7f | 0xfe01..=0xfe13))
            .map(|sym| sym.raw_code())
            .collect()
    });
    for key in held {
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let _ = keyboard.input::<(), _>(state, key, KeyState::Released, serial, time, |_, _, _| {
            FilterResult::Forward
        });
    }
}

impl Dispatch {
    // Both pointers cross a lock boundary. Even the same connection must
    // start fresh on the other side. Smithay still needs the physical ups.
    fn reset_button_clients(&mut self) {
        for owner in self.button_clients.values_mut() {
            *owner = None;
        }
    }

    /// The seat half of lock entry, on both seats: no grab or focus survives
    /// into the lock. Called twice: by `SessionLockHandler::lock` when a lock
    /// is accepted, so no input reaches a client between the request and the
    /// policy's first pass, and again by world `comp::session_lock::enter`
    /// at the policy's entry. Each seat's popup
    /// grab is ended (its popups get `popup_done`), its input method's
    /// keyboard grab is forgotten, its keyboard and pointer grabs are unset,
    /// its keyboard and pointer leave every surface, and its touch sequences
    /// are cancelled; text-input focus follows the keyboard, so an input
    /// method can reach only a lock surface (and is suspended besides). Held
    /// keys the focus saw are released to it before it loses the keyboard.
    /// Unlock and an abort restore the main keyboard; the main pointer is
    /// retargeted to what is under it (viud's `lock_ended`, or, for an abort
    /// before entry, the next pointer input or pass).
    pub fn release_seats(&mut self, time: u32) {
        use smithay::desktop::PopupUngrabStrategy;
        use smithay::input::pointer::MotionEvent;
        use smithay::utils::SERIAL_COUNTER;
        use smithay::wayland::input_method::InputMethodSeat;
        // Every seat release abandons a move where it stands, so this
        // deliberately has no lock-state guard. Generic pointer teardown
        // would send End and could commit a zone. Covered at accept by
        // a_lock_given_up_before_any_pass_commits_no_zone_for_a_super_drag
        // and a_lock_given_up_before_any_pass_commits_no_zone_for_a_client_move.
        crate::wayland::grab::interactive::abandon_move(self, time);
        self.reset_button_clients();
        for mut grab in [self.popup_grab.take(), self.agent_popup_grab.take()]
            .into_iter()
            .flatten()
        {
            let _ = grab.ungrab(PopupUngrabStrategy::All);
        }
        let seats: Vec<_> = std::iter::once(self.seat.seat.clone())
            .chain(self.seat.agent.clone())
            .collect();
        for seat in seats {
            seat.input_method().forget_keyboard_grab();
            if let Some(keyboard) = seat.get_keyboard() {
                keyboard.unset_grab(self);
                // A delivery to a client other than the lock's after a lock
                // is accepted, and deliberate: releases of keys this
                // focus itself saw pressed before the lock (forwarded, not
                // taken by a binding), so it does not come back to a stuck
                // key. Nothing typed after the lock rides on it. Main sends
                // the same releases at lock entry, phase already active:
                // policy-host `input::release_keys_for_lock` (input.rs:130,
                // "the client that still holds the keyboard gets the releases
                // of every held non-modifier key now, before the lock takes
                // focus away") runs seat `release_held_keys`
                // (keyboard/input/keyboard.rs:17) when `session_lock::entering`
                // — from viud's loop (main.rs:719) and Bus pass (comp.rs:516).
                // Here it runs at accept instead, where focus now leaves.
                release_held_keys(self, &keyboard, time);
                let serial = SERIAL_COUNTER.next_serial();
                self.focus_keyboard_guarded(&keyboard, None, serial);
            }
            let serial = SERIAL_COUNTER.next_serial();
            if let Some(pointer) = seat.get_pointer() {
                // Without the focus restore: an ended grab would otherwise
                // hand the pointer back to the window it was over first.
                pointer.unset_grab_without_focus_restore(self, serial, time);
                let location = pointer.current_location();
                pointer.motion(
                    self,
                    None,
                    &MotionEvent {
                        location,
                        serial,
                        time,
                    },
                );
                pointer.frame(self);
            }
        }
        // A touch sequence from before the lock ends: its implicit grab would
        // carry the finger's later points to its client. A new touch hits the
        // lock surface or nothing.
        self.cancel_touches();
    }

    /// End every touch sequence on both seats: `wl_touch.cancel` to each
    /// client with a point down, and the seat's touch grab back to the
    /// default, so the next finger finds the surface under it rather than
    /// the old sequence's focus (an implicit down grab routes later downs to
    /// its first touch's focus). Run when a lock is accepted (from before
    /// it) and when it ends, by unlock or abort (points held on the lock
    /// surface). No `wl_touch.frame` follows the cancel: the protocol says
    /// none is required, and smithay's `TouchHandle::frame` after a cancel
    /// has no point left to frame.
    pub fn cancel_touches(&mut self) {
        let seats: Vec<_> = std::iter::once(self.seat.seat.clone())
            .chain(self.seat.agent.clone())
            .collect();
        for seat in seats {
            if let Some(touch) = seat.get_touch() {
                touch.cancel(self);
                touch.unset_grab(self);
            }
        }
    }

    /// One locked pass for the agent seat (the main keyboard's is world's
    /// `keep_keyboard_on_lock`): the backstop behind
    /// [`Self::keep_seat_off_clients`] at routing.
    pub fn keep_agent_seat_off_clients(&mut self) {
        if let Some(agent) = self.seat.agent.clone() {
            self.keep_seat_off_clients(&agent);
        }
    }

    /// Whether, under the session lock, input may go to `surface`: always
    /// unlocked; while a lock is active only to the lock's own surfaces and
    /// their subsurfaces.
    pub fn lock_admits(&self, surface: &WlSurface) -> bool {
        !self.session_lock.phase.active() || self.session_lock.owns_tree(surface)
    }

    /// The lock rule at routing time, for one seat: called where a key,
    /// button or axis event is delivered to `seat`, before the delivery.
    /// While a lock is active the seat's keyboard and pointer are on a lock
    /// surface or on nothing, whatever focused them (a focus set past
    /// `focus_keyboard` included), so the event reaches no other client.
    /// Motion filters its target with [`Self::lock_admits`] instead. A
    /// no-op unlocked, and for a seat that already keeps the rule.
    pub fn keep_seat_off_clients(&mut self, seat: &smithay::input::Seat<Self>) {
        use smithay::input::pointer::MotionEvent;
        use smithay::utils::SERIAL_COUNTER;
        if !self.session_lock.phase.active() {
            return;
        }
        let stray = |lock: &SessionLock, focus: Option<WlSurface>| {
            focus.is_some_and(|surface| !lock.owns_tree(&surface))
        };
        if let Some(keyboard) = seat.get_keyboard()
            && stray(&self.session_lock, keyboard.current_focus())
        {
            self.focus_keyboard_guarded(&keyboard, None, SERIAL_COUNTER.next_serial());
        }
        if let Some(pointer) = seat.get_pointer()
            && stray(&self.session_lock, pointer.current_focus())
        {
            // A grab there would keep the focus: it ends too.
            let time = event_time_ms();
            pointer.unset_grab_without_focus_restore(self, SERIAL_COUNTER.next_serial(), time);
            let location = pointer.current_location();
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            pointer.frame(self);
        }
    }

    /// Suspend (while a lock is active) or resume both seats' input methods:
    /// see `InputMethodHandle::set_suspended`.
    fn suspend_input_methods(&mut self, suspended: bool) {
        use smithay::wayland::input_method::InputMethodSeat;
        self.seat.seat.input_method().set_suspended(suspended);
        if let Some(agent) = self.seat.agent.as_ref() {
            agent.input_method().set_suspended(suspended);
        }
    }
}

/// An output's logical size (mode through transform and scale): what a lock
/// surface on it is configured to.
fn logical_size(output: &Output) -> Option<(u32, u32)> {
    let size = output.logical_size()?;
    Some((u32::try_from(size.w).ok()?, u32::try_from(size.h).ok()?))
}

pub fn output_scale_changed(dispatch: &Dispatch, output: &Output) {
    let (Some(surface), Some(size)) = (
        dispatch.session_lock.surface_for(&output.name()),
        logical_size(output),
    ) else {
        return;
    };
    // As for layers: the scale is known before the size asks for a buffer.
    protocols::fractional::state::emit_to_surfaces(
        output.current_scale().fractional_scale(),
        [surface.wl_surface()],
    );
    surface.with_pending_state(|state| state.size = Some(size.into()));
    surface.send_configure();
}

impl SessionLockHandler for Dispatch {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock.manager
    }

    /// A lock request: refused (the dropped locker answers `finished`) while
    /// a lock is active, when the owner is gone, or with no output to show it
    /// on.
    fn lock(&mut self, confirmation: SessionLocker) {
        let lock = &mut self.session_lock;
        if lock.phase.active() {
            return;
        }
        if confirmation.ext_session_lock().client().is_none() {
            return;
        }
        if self.outputs_snapshot.is_empty() {
            return;
        }
        lock.generation = lock.generation.wrapping_add(1);
        lock.phase = Phase::Locking;
        self.hover.lock();
        lock.resource = Some(confirmation.ext_session_lock().clone());
        lock.locker = Some(confirmation);
        lock.surfaces.clear();
        lock.built.borrow_mut().clear();
        lock.presented.borrow_mut().clear();
        // From here no client but the lock's gets input: release the seats
        // now, not at the policy's next pass.
        // A grab that holds the keyboard away from every client (the window
        // menu) names the surface it goes back to.
        let prior = self.seat.seat.get_keyboard().and_then(|keyboard| {
            keyboard
                .current_focus()
                .or_else(|| keyboard.grab_start_data()?.focus)
        });
        // Order the snapshot with Dormant and Destroyed in the registry drain.
        let handle = prior.as_ref().map(SurfaceHandle::resolve);
        self.push_surface_event(SurfaceEvent::LockFocus(handle));
        self.session_lock.prior_focus = prior;
        self.session_lock.before_entry = true;
        self.session_lock.retarget_owed = false;
        self.suspend_input_methods(true);
        self.release_seats(event_time_ms());
        self.force_redraw(RedrawReason::Output);
    }

    /// The owner unlocked (the vendor calls this only for the owner).
    fn unlock(&mut self) {
        if self.session_lock.phase != Phase::Locked {
            return;
        }
        self.session_lock.clear();
        self.reset_button_clients();
        self.suspend_input_methods(false);
        // Points held on the lock surface end with it.
        self.cancel_touches();
        self.force_redraw(RedrawReason::Output);
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: WlOutput) {
        if !matches!(self.session_lock.phase, Phase::Locking | Phase::Locked) {
            return;
        }
        let Some(output) = Output::from_resource(&wl_output) else {
            return;
        };
        // One logical size for the output, configured at once: the initial
        // configure is immediate and exactly the output's size.
        if let Some(size) = logical_size(&output) {
            surface.with_pending_state(|state| state.size = Some(size.into()));
        }
        surface.send_configure();
        self.push_surface_event(SurfaceEvent::RoleTaken {
            handle: SurfaceHandle::wl(surface.wl_surface()),
            role: surfaces::SurfaceRole::Lock,
            parent: None,
        });
        self.session_lock.surfaces.insert(output.name(), surface);
        self.force_redraw(RedrawReason::Map);
    }

    fn ack_configure(&mut self, _surface: WlSurface, _configure: LockSurfaceConfigure) {}

    /// Only the active lock object creates surfaces.
    fn lock_object_may_create_surface(&self, lock: &ExtSessionLockV1) -> bool {
        matches!(self.session_lock.phase, Phase::Locking | Phase::Locked)
            && self.session_lock.resource.as_ref() == Some(lock)
    }

    fn lock_surface_destroyed(&mut self, surface: WlSurface) {
        let lock = &mut self.session_lock;
        let before = lock.surfaces.len();
        lock.surfaces
            .retain(|_, entry| entry.wl_surface() != &surface);
        if lock.surfaces.len() != before {
            self.push_surface_event(SurfaceEvent::Dormant(SurfaceHandle::wl(&surface)));
            self.force_redraw(RedrawReason::Unmap);
        }
    }

    /// The lock object went (destroyed, or its client died): Locking aborts
    /// to Unlocked; Locked becomes Orphaned (the blank stays).
    fn lock_destroyed(&mut self, lock: ExtSessionLockV1) {
        let ours = self.session_lock.resource.as_ref() == Some(&lock);
        if !ours {
            return;
        }
        match self.session_lock.phase {
            Phase::Locking => {
                // Aborted: the keyboard goes back now, whether or not the
                // policy entered the lock (its `leave` at the next pass then
                // finds it there already). The pointer finds what is under
                // it NOW at the policy's next pass, the same routing as an
                // unlocked stationary retarget: owed here if the policy never
                // entered the lock (after entry viud's `lock_ended` does it).
                let prior = self.session_lock.prior_focus.take();
                let owed = self.session_lock.before_entry;
                self.session_lock.clear();
                self.reset_button_clients();
                self.session_lock.retarget_owed = owed;
                self.suspend_input_methods(false);
                // Points held on the lock surface end with it.
                self.cancel_touches();
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                if let Some(keyboard) = self.seat.seat.get_keyboard()
                    && let Some(prior) = prior.filter(Resource::is_alive)
                {
                    self.focus_keyboard_guarded(&keyboard, Some(prior), serial);
                }
            }
            Phase::Locked => {
                let state = &mut self.session_lock;
                state.phase = Phase::Orphaned;
                state.resource = None;
                state.surfaces.clear();
            }
            Phase::Unlocked | Phase::Orphaned => {}
        }
        self.force_redraw(RedrawReason::Output);
    }
}
