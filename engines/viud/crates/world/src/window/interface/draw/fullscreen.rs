// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::camera::transform::translate::slot;
use crate::state::Loop;
use crate::window::interface::record::data::WindowFullscreen;
use crate::window::interface::record::window::LoopWindow;
use dispatcher::state::RedrawReason;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use protocols::window::find;
use protocols::window::shell;
use smithay::desktop::Window;
use smithay::utils::{Logical, Point, Rectangle, Size};

#[derive(Default)]
struct Pending(std::cell::Cell<bool>);

pub fn pending(window: &Window) -> bool {
    window
        .user_data()
        .get::<Pending>()
        .is_some_and(|p| p.0.get())
}

pub(crate) fn mark_pending(window: &Window, value: bool) {
    window.user_data().insert_if_missing(Pending::default);
    window.user_data().get::<Pending>().unwrap().0.set(value);
}

/// Apply (or clear) fullscreen on a window.
///
/// Fullscreen fills the owning output, including its panel reserve. Without
/// output geometry the request stays pending, with no protocol flag or slot
/// change. The compositor records the old slot only when it can apply both.
///
/// The window is raised to the top of the stack so it stays above its peers
/// and captures input within its bounds. Pre-fullscreen geometry is stored so
/// it can be restored on un-fullscreen.
pub fn fullscreen_set(_loop: &mut Loop, window: Window, fullscreen: bool) {
    if !fullscreen || window.is_fullscreen() {
        _loop.inner.comp.fullscreen.set_pending(&window, false);
    }
    if crate::comp::live_window_space(&_loop.inner.comp, _loop.inner.all_world_spaces(), &window)
        .is_none()
    {
        _loop.inner.comp.fullscreen.set_pending(&window, false);
        return;
    }
    if window.is_fullscreen() == fullscreen {
        return;
    }
    let owner_world = _loop
        .inner
        .world_of_window(&window)
        .expect("a live window has an owning world");
    let activate = owner_world == _loop.inner.worlds.spawn_target();
    let target = fullscreen
        .then(|| crate::comp::fullscreen::target(_loop, &window))
        .flatten();
    let (comp, space) = _loop.inner.comp_space_of_mut(owner_world);
    if !fullscreen_set_in_space(comp, space, &window, fullscreen, target, activate) {
        return;
    }
    _loop.inner.comp.settings_changed("stack", "comp.window");
    if fullscreen && let Some(uuid) = window.uuid() {
        _loop.inner.raise_drawable_of(owner_world, uuid);
    }
    _loop.schedule_redraw(RedrawReason::WindowState);
}

/// Renderer-free fullscreen geometry and protocol state, on the resolved owner.
/// Shared with testkit so off-world regressions assert the real restore path.
/// A parked owner's geometry request must not take activation from the current world.
pub fn fullscreen_set_in_space(
    comp: &mut crate::comp::CompState,
    space: &mut smithay::desktop::Space<Window>,
    window: &Window,
    fullscreen: bool,
    target: Option<(Point<i32, Logical>, Size<i32, Logical>)>,
    activate: bool,
) -> bool {
    if !fullscreen {
        comp.fullscreen.set_pending(window, false);
    }
    let Some(current_loc) = space.element_location(window) else {
        return false;
    };
    let id = dispatcher::wire::trait_::surface_event::SurfaceHandle::of_window(window)
        .and_then(|handle| comp.registry.id_for_handle(&handle));
    if fullscreen {
        if window.is_fullscreen() {
            comp.fullscreen.set_pending(window, false);
            return false;
        }
        let Some((target_loc, target_size)) = target else {
            if !pending(window) {
                logging::debug!("deferring fullscreen until the owning Space has output geometry");
            }
            comp.fullscreen.set_pending(window, true);
            return false;
        };
        comp.fullscreen.set_pending(window, false);
        // The window's PRE-fullscreen slot (what it's rendered at + what the group bbox uses).
        let current_size = slot::expected_size(window)
            .filter(|s| s.w > 0 && s.h > 0)
            .unwrap_or_else(|| window.geometry().size);

        // Fullscreen covers an output's whole geometry, since world
        // coordinates are output-logical.

        // The place was measured against the output's usable area, and takes
        // over whatever a covered title bar still waits for.
        let usable = id.and_then(|id| {
            let (output, today) = crate::comp::geometry::target(comp, space, id, window)?;
            Some(crate::comp::geometry::restore_bounds(
                comp, id, &output, today,
            ))
        });
        window.set_fullscreen(Some(WindowFullscreen {
            restore_loc: current_loc,
            restore_size: current_size,
            usable,
        }));

        // Move into place and raise above peers (exclusive within its bounds).
        space.map_element(window.clone(), target_loc, activate);
        space.raise_element(window, activate);

        // The compositor-decided slot IS the fullscreen size — without this the render keeps
        // fitting the stale (pre-fullscreen) slot and the window never grows. The group bbox uses
        // the restore rect (above), so it doesn't feed back off this new slot.
        slot::set_expected_size(window, target_size);

        shell::set_fullscreen(window, true);
        shell::stage(window, target_size, false);
        shell::send(window);
    } else {
        let Some(restore) = window.fullscreen() else {
            return false;
        };
        window.set_fullscreen(None);

        // Recompute constrained placement. Floating uses this restore slot,
        // updated if it left a constrained placement while fullscreen.
        let placement =
            id.and_then(|id| crate::comp::geometry::placement_area(comp, space, id, window));
        let area = placement.unwrap_or_else(|| {
            crate::comp::geometry::restore_floating_area(
                comp,
                space,
                window,
                Rectangle::new(restore.restore_loc, restore.restore_size),
                restore.usable,
            )
        });

        space.map_element(window.clone(), area.loc, false);

        slot::set_expected_size(window, area.size);

        shell::set_fullscreen(window, false);
        if let Some(id) = id {
            shell::set_maximized(window, comp.placement(id).maximized());
        }
        shell::stage(window, area.size, false);
        shell::send(window);
    }

    true
}

/// Recovery action: clear fullscreen on the keyboard-focused window, only if it is
/// currently fullscreen (set via the protocol). Never enters fullscreen.
/// Returns `true` when it actually un-fullscreened a window (so the key is
/// consumed), `false` otherwise (so the key falls through to the client).
pub fn fullscreen_unset_focused(_loop: &mut Loop) -> bool {
    let Some(window) = focused_window(_loop) else {
        return false;
    };
    if !window.is_fullscreen() {
        return false;
    }
    fullscreen_set(_loop, window, false);
    _loop.state.seat.fullscreen_edge = false;
    true
}

/// The window backing the current keyboard focus, if any.
fn focused_window(_loop: &Loop) -> Option<Window> {
    let focus = _loop
        .state
        .seat
        .seat
        .get_keyboard()
        .and_then(|kb| kb.current_focus())?;
    // A popup keyboard grab belongs to its toplevel, as in the focus stamp.
    let focus = _loop
        .state
        .popup
        .state
        .find_popup(&focus)
        .and_then(|popup| smithay::desktop::find_popup_root_surface(&popup).ok())
        .unwrap_or(focus);

    _loop
        .inner
        .space_state()
        .state
        .elements()
        .find(|w| find::is_surface(w, &focus))
        .cloned()
}
