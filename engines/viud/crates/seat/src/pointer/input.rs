// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
pub mod axis;
pub mod button;
pub mod chrome;
pub mod constraint;
pub mod extent;
pub mod hover;
pub mod motion;
pub mod native_axis;
pub mod native_motion;
pub mod native_press;
pub mod pinch;
pub mod tablet;
pub mod touch;

/// A lock given up before the policy entered it owes the main pointer a
/// retarget (dispatcher `SessionLock::retarget_owed`). Settled by the next
/// policy pass, or first by input delivery, so a click, scroll or gesture in
/// the same dispatch as the abort finds what is under the pointer, not
/// nothing. (A motion settles it itself: `native_motion::dispatch_on`.)
pub fn settle_lock_retarget(lp: &mut world::state::Loop) {
    if lp.state.session_lock.retarget_owed() && retarget_stationary(lp) {
        lp.state.session_lock.retargeted();
    }
}

/// The session lock's rule before a delivery to the main seat that its
/// routing does not filter (gestures, pen bindings): locked, its keyboard
/// and pointer are on a lock surface or on nothing, whatever focused them
/// (dispatcher `keep_seat_off_clients`).
pub fn keep_main_seat_off_clients(lp: &mut world::state::Loop) {
    let human = lp.state.seat.seat.clone();
    lp.state.keep_seat_off_clients(&human);
}

/// Reconcile the stationary human pointer through its existing routing owner.
/// No accumulator, velocity, corner sample or relative delta is manufactured.
/// False retains a pending geometry notification until input can resume.
pub fn retarget_stationary(lp: &mut world::state::Loop) -> bool {
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    if matches!(lp.inner.status_session, world::state::StatusSession::Paused)
        || world::comp::session_lock::active(lp)
        || WireTrait::active_output(&lp.inner).is_none_or(|output| {
            output
                .current_mode()
                .is_none_or(|mode| mode.size.w <= 0 || mode.size.h <= 0)
        })
        || lp.inner.host_space().state.outputs().next().is_none()
        || lp.inner.host_space().state.outputs().any(|output| {
            output
                .current_mode()
                .is_none_or(|mode| mode.size.w <= 0 || mode.size.h <= 0)
        })
        || constraint::constraint_active(lp)
        || lp
            .inner
            .surface()
            .registry
            .as_ref()
            .is_some_and(|registry| registry.pointer_grab().is_some())
    {
        return false;
    }
    let Some(pointer) = lp.state.seat.seat.get_pointer() else {
        return false;
    };
    if pointer.is_grabbed() {
        return false;
    }
    let location = pointer.current_location();
    let time = world::seat::event_time_ms();
    native_motion::dispatch::dispatch(
        lp, time, None, // Geometry reconciliation is not a user input event.
        pointer, location, None, false,
    );
    true
}
