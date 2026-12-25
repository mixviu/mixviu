// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use dispatcher::state::Dispatch;
use protocols::window::find;
use smithay::input::pointer::{MotionEvent, PointerHandle, RelativeMotionEvent};
use smithay::utils::{Logical, Physical, Point, Serial};
use world::state::CoordinateTrait;
use world::state::Loop;
use world::surface::interface::hit::SurfaceHit;
use world::surface::interface::hit::{self, surface_under_filtered};
use world::window::interface::draw::visible::DrawWindow;

/// Some(user_serial) requires a real delivered motion/button/tablet event.
/// Geometry repair, warp and grab-end reconciliation must pass None.
pub fn dispatch(
    _loop: &mut Loop,
    event_time: u32,
    user_serial: Option<Serial>,
    pointer: PointerHandle<Dispatch>,
    position_normalized: Point<f64, Logical>,
    delta: Option<(Point<f64, Logical>, Point<f64, Logical>)>,
    was_constrain_locked: bool,
) {
    dispatch_on(
        _loop,
        event_time,
        user_serial,
        pointer,
        position_normalized,
        delta,
        was_constrain_locked,
        surfaces::SeatKind::Human,
        None,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn dispatch_on(
    _loop: &mut Loop,
    event_time: u32,
    user_serial: Option<Serial>,
    pointer: PointerHandle<Dispatch>,
    position_normalized: Point<f64, Logical>,
    delta: Option<(Point<f64, Logical>, Point<f64, Logical>)>,
    was_constrain_locked: bool,
    seat: surfaces::SeatKind,
    admitted_focus: Option<
        Option<(
            smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
            Point<f64, Logical>,
        )>,
    >,
) {
    let serial = user_serial.unwrap_or_else(|| smithay::utils::SERIAL_COUNTER.next_serial());
    // Real input was recorded by its routing Scope before any consumer.
    // A window carried by `xdg_toplevel_drag_v1` is excluded from the hit test:
    // it tracks the cursor, so it would otherwise be the answer to every hit and
    // the drop target underneath would never be reached. Computed before the
    // filter so the closure does not also borrow `_loop`.
    let carried = _loop.state.toplevel_drag.carried_surface(seat);
    let under = surface_under_filtered(_loop, position_normalized, &|hit| {
        if let (Some(carried), Some(window)) = (carried.as_ref(), hit.window())
            && find::is_surface(window, carried)
        {
            return false;
        }
        if let Some(window) = hit.window() {
            return window.visible(_loop);
        };

        true
    });

    let ui_target = under.as_ref().and_then(|h| h.ui_handle());
    // Server-side chrome under the pointer (decor), for hover and the
    // resize cursor once the motion has gone out.
    let chrome_target = crate::pointer::input::chrome::target(under.as_ref());
    let ui_screen_point = match under.as_ref().and_then(|h| h.screen_point()) {
        Some(p) => p,
        None => {
            // Pane context → TRUE physical cursor (screen-space UI lives in
            // physical pixels; full-output projection would be wrong when split).
            let ctx = _loop.focus_pane_context();
            let t: world::camera::transform::translate::transform::Transform =
                (position_normalized, ctx).into();
            let p: Point<f64, Physical> = t.into();
            p
        }
    };

    let mut under_hit: Option<_> = None;

    if let Some(under) = under {
        match under {
            SurfaceHit::UI { .. } => {}
            // Letterbox bars. Leaving `under_hit` unset gives the pointer no
            // focus, so smithay sends the previously-focused client a leave —
            // which is the truth: the cursor is over compositor pixels, not over
            // the client. Delivering an edge coordinate instead would have it
            // tracking a pointer that had left it.
            SurfaceHit::WindowChrome { .. } => {}
            SurfaceHit::Window {
                surface, position, ..
            }
            | SurfaceHit::Layer {
                surface,
                position_space: position,
                ..
            } => {
                // Make sure it is acknowledged for pointer motion.
                under_hit = Some((surface, position))
            }
        }
    }

    let (ui_transform, ui_output_size) = hit::ui_camera(_loop);
    // A target a caller or a grab names is not what is under the pointer.
    let grab_named = pointer.grab_start_data().and_then(|grab| grab.focus);
    let named = admitted_focus.is_some() || grab_named.is_some();
    if let Some(admitted) = admitted_focus {
        under_hit = admitted;
    }

    if let Some((surface, _)) = pointer.grab_start_data().and_then(|grab| grab.focus) {
        if hit::grabbed_surface_suppressed(_loop, &surface) {
            pointer.unset_grab_without_focus_restore(&mut _loop.state, serial, event_time);
            under_hit = None;
        } else if !_loop.state.dnd.for_seat(seat).active
            && let Some(origin) = hit::grabbed_surface_origin(_loop, &surface, position_normalized)
        {
            under_hit = Some((surface, origin));
        }
    }
    // The session lock's rule at routing: locked, the motion focuses a lock
    // surface or nothing, whatever target the hit test, a caller or a grab
    // named (dispatcher `lock_admits`).
    under_hit = under_hit.filter(|(surface, _)| _loop.state.lock_admits(surface));
    // And for the seat's current focus, which a constrained (locked) pointer
    // keeps: its relative motion below goes there, with no motion first.
    if let Some(handle) = world::comp::injection::seat(_loop, seat) {
        _loop.state.keep_seat_off_clients(&handle);
    }
    // A human motion that resolves the pointer from what is under it settles
    // any retarget a given-up lock owed. One that names its target, or that a
    // pointer-lock constraint keeps from moving the focus, leaves it owed.
    if seat == surfaces::SeatKind::Human && !named && !was_constrain_locked {
        _loop.state.session_lock.retargeted();
    }

    if seat == surfaces::SeatKind::Human
        && let Some(registry) = _loop.inner.surface_mut().registry.as_mut()
    {
        registry.route_pointer_to(ui_target, ui_screen_point, &ui_transform, ui_output_size);
    }

    // CHECK: Improve to not use cloning and for the latter call.(the focus check)

    let prev_focus = pointer.current_focus();

    // Under the hand tool the canvas owns the pointer: the cursor still moves
    // (that is what `motion` is for) but no client is its focus — the one under
    // it gets `leave` when the tool engages and `enter` when it is released, the
    // same shape as a compositor grab, and consistent with the withheld button
    // and relative motion. Compositor UI above keeps its hover.
    let hand =
        seat == surfaces::SeatKind::Human && crate::pointer::input::constraint::hand_active(_loop);
    // BEFORE the enter goes out. If the surface the pointer is moving onto belongs to an
    // X11 window, that window has to be top of the X STACK first: the X server hit-tests
    // its own tree at the coordinate Xwayland derives, so a raise that lands after the
    // enter leaves the first events of a crossing routed against the old order — which is
    // how this failed when it was tried on the focus-change branch below. See
    // `Dispatch::raise_x11_for_pointer`; xwayland-satellite raises in the same breath as
    // its enter for the same reason. Passed as a plain surface — whether it is X11 at all
    // is not the rim's business — and a no-op for wayland windows.
    //
    // Only on a CROSSING, not every motion. The raise is a request written and flushed on
    // the X socket (never waited for — see `X11Wm::raise_window` for why a round trip
    // here would be a hang), and re-issuing it for every motion event would put one on
    // the input path at pointer frequency to re-assert something already true.
    let entering = under_hit.as_ref().map(|(surface, _)| surface.clone());
    if !hand && entering != prev_focus {
        _loop.state.raise_x11_for_pointer(entering.as_ref());
    }
    if !was_constrain_locked {
        pointer.motion(
            &mut _loop.state,
            if hand { None } else { under_hit.clone() },
            &MotionEvent {
                location: position_normalized,
                serial,
                time: event_time,
            },
        );
    }

    // Not under the hand tool: the deltas are the canvas pan, and a game that was
    // locked a moment ago must not keep turning with them.
    if let Some((delta, delta_unaccelerated)) = delta.filter(|_| !hand) {
        pointer.relative_motion(
            &mut _loop.state,
            under_hit.clone(),
            &RelativeMotionEvent {
                delta,
                delta_unaccel: delta_unaccelerated,
                utime: event_time as u64 * 1000, // RelativeMotionEvent uses microseconds
            },
        );
    } else {
        // tracing::warn!("delta was None — relative_motion skipped");
    }

    if user_serial.is_some()
        && !hand
        && (!was_constrain_locked || delta.is_some())
        && let Some(surface) = pointer.current_focus()
    {
        // Physical pointer entry records recency without granting keyboard focus.
        if world::comp::panels::input::kind() == Some(world::comp::panels::input::Kind::Operator) {
            world::comp::panels::note_input(&mut _loop.inner.comp, &surface, serial);
        } else {
            world::comp::panels::note_delivery(&mut _loop.inner.comp, &surface, serial);
        }
    }
    pointer.frame(&mut _loop.state);

    if seat == surfaces::SeatKind::Human {
        crate::pointer::input::chrome::motion(_loop, if hand { None } else { chrome_target });
    }

    // The focus actually handed to `motion` above — none under the hand tool.
    let new_focus = if hand {
        None
    } else {
        under_hit.map(|(target, _)| target)
    };

    if prev_focus.as_ref() != new_focus.as_ref() {
        // The unlock-restoration warp is queued by `remove_constraint` (smithay
        // announces every deactivation there now) and applied by the drain, rather
        // than inline here — the pointer's mutex is held on this path.
        _loop.state.reevaluate_pointer_constraints(
            &pointer,
            prev_focus.as_ref(),
            new_focus.as_ref(),
        );
    }
    // Arm edge dwell from this motion, even if no client commits another frame.
    if seat == surfaces::SeatKind::Human {
        world::comp::fullscreen::reveal::service(_loop);
    }
}
