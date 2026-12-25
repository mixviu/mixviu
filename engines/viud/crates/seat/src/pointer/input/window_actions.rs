// SPDX-License-Identifier: MIT OR Apache-2.0

use dispatcher::wayland::grab::interactive;
use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use smithay::{input::keyboard::Keysym, utils::Serial};
use world::state::Loop;
use world::surface::interface::hit::surface_under_filtered;
use world::window::interface::draw::visible::DrawWindow;

use super::touch::backend::{BTN_MIDDLE as MIDDLE, BTN_RIGHT as RIGHT};

const LEFT: u32 = super::chrome::BTN_LEFT;

pub(super) fn press(lp: &mut Loop, device: &str, button: u32, serial: Serial, time: u32) -> bool {
    let seat = &lp.state.seat.seat;
    let (Some(pointer), Some(keyboard)) = (seat.get_pointer(), seat.get_keyboard()) else {
        return false;
    };
    // A drag never outlives the session lock or its window. The lock entry
    // ends it too; this also covers a press that arrives first, and a window
    // that unmapped mid-drag. This press is then judged like any other: under
    // the lock it reaches the lock surface.
    if let Some(handle) = interactive::shortcut_window(&lp.state)
        && (world::comp::session_lock::active(lp) || !mapped(lp, &handle))
    {
        interactive::cancel_shortcut(&mut lp.state, time);
    }
    // The drag takes every press until it ends, so no client sees the release
    // of a press it never got. Its own button pressed again ends it: a second
    // device, or a release that was lost.
    if let Some(own) = interactive::shortcut_button(&lp.state) {
        if lp
            .state
            .window_action_buttons
            .press_in_drag(device, button, own)
        {
            interactive::release_shortcut(&mut lp.state, button, serial, time);
        }
        return true;
    }
    // Outside a drag this device pressing this button again proves its last
    // release was lost, so that release can no longer be owed; another
    // device's taken press keeps its count whatever happens to this one.
    lp.state.window_action_buttons.press_free(device, button);
    let (_, mods) = crate::keyboard::input::keyboard::nested_shortcut_view(
        lp,
        Keysym::new(0),
        keyboard.modifier_state(),
    );
    if mods.ctrl || mods.shift || mods.iso_level3_shift || mods.iso_level5_shift {
        return false;
    }
    let menu = mods.logo && !mods.alt && button == RIGHT;
    let moving = mods.logo && !mods.alt && button == LEFT;
    let resizing =
        (mods.logo && !mods.alt && button == MIDDLE) || (mods.alt && !mods.logo && button == RIGHT);
    if !(menu || moving || resizing)
        || world::comp::session_lock::active(lp)
        || world::comp::latch::active(lp)
        || pointer.is_grabbed()
        || super::constraint::constraint_active(lp)
    {
        return false;
    }
    let position = pointer.current_location();
    let Some(hit) = surface_under_filtered(lp, position, &|hit| {
        hit.window().is_none_or(|window| window.visible(lp))
    }) else {
        return false;
    };
    let Some(window) = hit.window() else {
        return false;
    };
    // Nothing to move or resize: the app keeps the button.
    if !menu && protocols::window::ident::states(window).fullscreen {
        return false;
    }
    let Some(handle) = SurfaceHandle::of_window(window) else {
        return false;
    };
    let Some(id) = lp.inner.comp.registry.id_for_handle(&handle) else {
        return false;
    };
    let Some(space) =
        world::comp::live_window_space(&lp.inner.comp, lp.inner.all_world_spaces(), window)
    else {
        return false;
    };
    let Some(origin) = space.state.element_location(window) else {
        return false;
    };
    let size = world::camera::transform::translate::slot::expected_size(window)
        .unwrap_or_else(|| window.geometry().size);
    let edges = if resizing {
        let east = position.x >= f64::from(origin.x) + f64::from(size.w) / 2.0;
        let south = position.y >= f64::from(origin.y) + f64::from(size.h) / 2.0;
        // The edge bits match xdg_toplevel::ResizeEdge.
        (if east { 8 } else { 4 }) | (if south { 2 } else { 1 })
    } else {
        0
    };
    super::native_press::press::apply_focus(lp, &hit, &keyboard, serial, position);
    if menu {
        world::comp::placement_menu::at_pointer(lp, id, window, position);
    } else {
        interactive::start_shortcut(&mut lp.state, window, edges, button);
    }
    lp.state.window_action_buttons.take(device, button, !menu);
    true
}

fn mapped(lp: &Loop, handle: &SurfaceHandle) -> bool {
    let registry = &lp.inner.comp.registry;
    registry
        .id_for_handle(handle)
        .and_then(|id| registry.get(id))
        .is_some_and(|record| record.mapped())
}

/// True when the release is of a press the shortcuts took: it is consumed,
/// and if it is the press that started the drag, the drag ends.
pub(super) fn release(lp: &mut Loop, device: &str, button: u32, serial: Serial, time: u32) -> bool {
    match lp.state.window_action_buttons.release(device, button) {
        None => false,
        Some(ends) => {
            if ends {
                interactive::release_shortcut(&mut lp.state, button, serial, time);
            }
            true
        }
    }
}
