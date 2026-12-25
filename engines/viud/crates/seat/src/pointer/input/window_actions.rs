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

pub(super) fn press(lp: &mut Loop, button: u32, serial: Serial) -> bool {
    // A new press proves the last one ended, even if its release was lost
    // (a VT switch, an unplugged mouse): its release must not be taken.
    lp.state.window_action_buttons.remove(&button);
    let seat = &lp.state.seat.seat;
    let (Some(pointer), Some(keyboard)) = (seat.get_pointer(), seat.get_keyboard()) else {
        return false;
    };
    // The drag takes every button until its own is released, so no client sees
    // the release of a press it never got.
    if interactive::shortcut_active(&lp.state) {
        lp.state.window_action_buttons.insert(button);
        return true;
    }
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
    lp.state.window_action_buttons.insert(button);
    true
}

pub(super) fn release(lp: &mut Loop, button: u32, serial: Serial, time: u32) -> bool {
    if !lp.state.window_action_buttons.remove(&button) {
        return false;
    }
    interactive::release_shortcut(&mut lp.state, button, serial, time);
    true
}
