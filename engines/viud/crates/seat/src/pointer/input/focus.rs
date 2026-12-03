// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Sloppy keyboard focus, armed only inside the physical device entry point.
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::Serial;
use std::time::Duration;
use world::state::Loop;
use world::surface::interface::hit::SurfaceHit;

fn suppressed(lp: &Loop) -> bool {
    world::comp::session_lock::active(lp)
        || world::comp::latch::blocks_window_focus(lp)
        || super::constraint::hand_active(lp)
        || super::constraint::constraint_active(lp)
        || lp
            .state
            .seat
            .seat
            .get_pointer()
            .is_none_or(|p| p.is_grabbed())
        || lp
            .state
            .seat
            .seat
            .get_keyboard()
            .is_none_or(|k| k.is_grabbed())
        || lp
            .inner
            .surface()
            .registry
            .as_ref()
            .is_some_and(|r| r.pointer_grab().is_some() || r.keyboard_focus().is_some())
}

pub fn motion(lp: &mut Loop, hit: Option<&SurfaceHit>, serial: Serial) {
    let target = hit
        .and_then(SurfaceHit::window)
        .and_then(protocols::window::ident::surface);
    let allowed = lp.inner.pointer().device_motion
        && lp.inner.pointer().focus_follows_cursor
        && !suppressed(lp);
    let target = target.filter(|_| allowed);
    if lp.inner.pointer().focus_target == target {
        return;
    }
    let state = lp.inner.pointer_mut();
    state.focus_target = target.clone();
    state.focus_generation = state.focus_generation.wrapping_add(1);
    let generation = state.focus_generation;
    let delay = state.focus_delay_ms;
    let Some(target) = target else { return };
    let _ = lp.loop_handle.insert_source(
        Timer::from_duration(Duration::from_millis(u64::from(delay))),
        move |_, _, lp| {
            if lp.inner.pointer().focus_generation == generation
                && lp.inner.pointer().focus_target.as_ref() == Some(&target)
                && lp.inner.pointer().focus_follows_cursor
                && !suppressed(lp)
                && let Some(pointer) = lp.state.seat.seat.get_pointer()
                && let Some(hit) = world::surface::interface::hit::surface_under_filtered(
                    lp,
                    pointer.current_location(),
                    &|_| true,
                )
                && hit
                    .window()
                    .and_then(protocols::window::ident::surface)
                    .as_ref()
                    == Some(&target)
                && let Some(keyboard) = lp.state.seat.seat.get_keyboard()
            {
                super::native_press::press::apply_focus_with_raise(
                    lp, &hit, &keyboard, serial, false,
                );
            }
            TimeoutAction::Drop
        },
    );
}
