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
mod window_actions;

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
    retarget_stationary_at(lp, None)
}

/// Reproject the same hardware cursor after a change in output scale. False
/// while the session cannot take it: the caller keeps the change pending.
pub fn retarget_scaled(lp: &mut world::state::Loop) -> bool {
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    use smithay::utils::Point;
    use world::camera::transform::translate::transform::Transform;
    use world::state::CoordinateTrait;

    if lp.inner.host_space().state.outputs().next().is_none() {
        return false;
    }

    let raw = lp.inner.pointer().motion;
    let Some(screen) = world::comp::output_scale::physical_size(lp.inner.current_output()) else {
        return false;
    };
    let physical =
        world::comp::corners::clamp_to_last_output_pixel(Point::from((raw.x, raw.y)), screen);
    let context = lp.pointer_context(physical);
    let point: Transform = (physical, context).into();
    retarget_stationary_at(lp, Some(point.into_storage_point_f64()))
}

fn retarget_stationary_at(
    lp: &mut world::state::Loop,
    location: Option<smithay::utils::Point<f64, smithay::utils::Logical>>,
) -> bool {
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
    // A grab keeps its focus and follows the cursor to its new position. Left
    // behind, it would jump there at the next motion or when it ends.
    if pointer.is_grabbed() && location.is_none() {
        return false;
    }
    let location = location.unwrap_or_else(|| pointer.current_location());
    let time = world::seat::event_time_ms();
    native_motion::dispatch::dispatch(
        lp, time, None, // Geometry reconciliation is not a user input event.
        pointer, location, None, false,
    );
    true
}
