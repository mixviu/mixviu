// SPDX-License-Identifier: MIT OR Apache-2.0
//! Only real Human motion proposes a keyboard target. Geometry retargets never enter here.
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::SERIAL_COUNTER;
use world::state::Loop;
use world::surface::interface::hit::{SurfaceHit, surface_under_filtered};
use world::window::interface::draw::visible::DrawWindow;

fn target(lp: &Loop) -> Option<smithay::desktop::Window> {
    let pointer = lp.state.seat.seat.get_pointer()?;
    let hit = surface_under_filtered(lp, pointer.current_location(), &|hit| {
        hit.window().is_none_or(|w| w.visible(lp))
    })?;
    candidate(hit)
}

fn candidate(hit: SurfaceHit) -> Option<smithay::desktop::Window> {
    match hit {
        SurfaceHit::Window { window, .. } | SurfaceHit::WindowChrome { window, .. }
            if !window
                .x11_surface()
                .is_some_and(|x| x.is_override_redirect()) =>
        {
            Some(window)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn compositor_ui_is_never_a_hover_keyboard_target() {
        for space in [ui_surface::UiSpace::Screen, ui_surface::UiSpace::World] {
            let hit = super::SurfaceHit::UI {
                handle: ui_surface::HandleId(1),
                space,
                layer: u64::MAX,
                screen_point: (50.0, 50.0).into(),
            };
            assert!(super::candidate(hit).is_none());
        }
    }
}

fn pointer_grabbed(lp: &Loop) -> bool {
    lp.state
        .seat
        .seat
        .get_pointer()
        .is_none_or(|p| p.is_grabbed())
        || lp.state.dnd.for_seat(surfaces::SeatKind::Human).active
        || matches!(
            lp.inner.canvas().grab,
            world::canvas::input::state::CanvasGrab::Active(_)
        )
        || lp.inner.output_views().separator_drag.is_some()
        || lp.inner.output_views().floating_drag.is_some()
        || lp
            .inner
            .surface()
            .registry
            .as_ref()
            .is_some_and(|r| r.pointer_grab().is_some())
}

/// Human focus guards shared by pointer crossings and initial maps.
pub fn focus_guarded(lp: &Loop) -> bool {
    use smithay::wayland::input_method::InputMethodKeyboardGrab;
    world::comp::session_lock::active(lp)
        || pointer_grabbed(lp)
        || lp.state.exclusive_latch.is_some()
        || super::native_press::press::exclusive_layer(lp).is_some()
        || lp.state.seat.seat.get_keyboard().is_none_or(|k| {
            k.with_grab(|_, grab| !grab.is::<InputMethodKeyboardGrab>())
                .unwrap_or(false)
        })
}

fn guarded(lp: &Loop) -> bool {
    focus_guarded(lp)
        || matches!(lp.inner.status_session, world::state::StatusSession::Paused)
        || super::constraint::constraint_active(lp)
        || super::constraint::hand_active(lp)
        || lp
            .inner
            .comp
            .region
            .run
            .as_ref()
            .is_some_and(|run| run.result.is_none())
}

/// The world/UI consumed real motion before native pointer delivery. Such a
/// non-target must retire a pending proposal, even though the seat pointer did
/// not move. Grabs and constraints still freeze the remembered edge.
pub fn consumed_motion(lp: &mut Loop) {
    lp.state.hover.cancel();
    if world::comp::session_lock::active(lp) {
        lp.state.hover.clear();
    } else if !super::constraint::constraint_active(lp)
        && !super::constraint::hand_active(lp)
        && !pointer_grabbed(lp)
    {
        lp.state.hover.target = None;
    }
}

/// An edge, including background, is remembered even when a keyboard modal vetoes it.
pub fn motion(lp: &mut Loop) {
    if world::comp::session_lock::active(lp) {
        lp.state.hover.clear();
        return;
    }
    // A pointer grab/constraint freezes the target, rather than following the drag.
    if super::constraint::constraint_active(lp)
        || super::constraint::hand_active(lp)
        || pointer_grabbed(lp)
    {
        lp.state.hover.cancel();
        return;
    }
    let window = target(lp);
    let surface = window.as_ref().and_then(protocols::window::ident::surface);
    if lp.state.hover.target == surface {
        return;
    }
    lp.state.hover.target = surface;
    lp.state.hover.cancel();
    let policy = decor::window::focus_policy();
    if !policy.follows || window.is_none() || guarded(lp) {
        return;
    }
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_millis(policy.delay_ms.into());
    let generation = decor::window::focus_generation();
    lp.state.hover.pending = Some(deadline);
    if policy.delay_ms == 0 {
        fire(lp, deadline, generation);
    } else if lp
        .loop_handle
        .insert_source(
            Timer::from_deadline(deadline),
            move |_, _, lp: &mut Loop| {
                fire(lp, deadline, generation);
                TimeoutAction::Drop
            },
        )
        .is_err()
    {
        lp.state.hover.cancel();
    }
}

fn fire(lp: &mut Loop, deadline: std::time::Instant, generation: u64) {
    if lp.state.hover.pending != Some(deadline) {
        return;
    }
    lp.state.hover.cancel();
    if generation != decor::window::focus_generation()
        || !decor::window::focus_policy().follows
        || guarded(lp)
    {
        return;
    }
    let Some(window) = target(lp) else { return };
    if protocols::window::ident::surface(&window) != lp.state.hover.target {
        return;
    }
    commit(lp, &window);
}

/// The sole hover commit: activate and focus, with no stacking operation.
fn commit(lp: &mut Loop, window: &smithay::desktop::Window) {
    for w in lp.inner.space_state().state.elements() {
        w.set_activated(w == window);
        protocols::window::shell::send_pending(w);
    }
    if let Some(keyboard) = lp.state.seat.seat.get_keyboard() {
        lp.state.focus_keyboard(
            &keyboard,
            protocols::window::ident::surface(window),
            SERIAL_COUNTER.next_serial(),
        );
    }
}
