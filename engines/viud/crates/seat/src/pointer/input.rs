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

/// Reconcile the stationary human pointer through its existing routing owner.
/// No accumulator, velocity, corner sample or relative delta is manufactured.
/// False retains a pending geometry notification until input can resume.
pub fn retarget_stationary(lp: &mut world::state::Loop) -> bool {
    retarget_stationary_at(lp, None)
}

/// Reproject the same hardware cursor after a change in output scale.
pub fn retarget_scaled(lp: &mut world::state::Loop) -> bool {
    use smithay::utils::Point;
    use world::camera::transform::translate::transform::Transform;
    use world::state::CoordinateTrait;

    let raw = lp.inner.pointer().motion;
    let screen = lp.size_ctx_all().screen_size_physical;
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
    if pointer.is_grabbed() {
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
