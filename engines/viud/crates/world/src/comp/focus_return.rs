// SPDX-License-Identifier: MIT OR Apache-2.0
//! Return the Human keyboard without raising a window or recording input.

use dispatcher::wire::trait_::{surface_event::SurfaceHandle, wire_trait::WireTrait};
use smithay::desktop::{PopupKeyboardGrab, Window};
use smithay::reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface};
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::input_method::InputMethodSeat as _;
use surfaces::{SurfaceId, SurfaceRole};

use super::CompState;
use crate::state::Loop;
use crate::surface::interface::hit::surface_under_filtered;

#[derive(Debug, Default)]
pub(super) struct Return {
    // Keep the lender while a menu, popup, layer or lock owns the keyboard.
    lender: Option<SurfaceId>,
    pending: Option<Loss>,
}

#[derive(Debug)]
struct Loss {
    parent: Option<(SurfaceId, u64)>,
}

impl CompState {
    pub(super) fn keyboard_moved(&mut self, next: Option<SurfaceId>, guarded: bool) {
        if let Some(id) = next {
            if let Some((window, _)) = self.window_of(id) {
                self.focus_return.lender = Some(SurfaceId(window));
                self.focus_return.pending = None;
            }
        } else if !guarded {
            self.focus_return = Return::default();
        }
    }

    pub(super) fn losing_window(&mut self, id: SurfaceId) {
        let Some(record) = self.registry.get(id) else {
            return;
        };
        if !record.role().managed_toplevel()
            || (self.focused != Some(id) && self.focus_return.lender != Some(id))
        {
            return;
        }
        let parent = self.registry.placement_chain(id).get(1).and_then(|&id| {
            self.registry
                .get(id)
                .map(|record| (id, record.generation()))
        });
        self.focus_return.lender = None;
        self.focus_return.pending = Some(Loss { parent });
        if self.focused == Some(id) {
            self.focused = None;
            let _ = self.registry.set_focused(id, false);
            self.causes.note("focus", "wayland.focus");
        }
    }
}

fn shown(comp: &CompState, id: SurfaceId) -> bool {
    comp.registry.get(id).is_some_and(|record| {
        record.role().managed_toplevel() && record.mapped() && !comp.hidden_id(id)
    })
}

/// A subsurface may have no registry row. Its live root must still be
/// shown. A panel which lent its keyboard to the lock retains its own return.
pub(super) fn can_restore(lp: &Loop, surface: &WlSurface) -> bool {
    if !surface.is_alive() {
        return false;
    }
    let comp = &lp.inner.comp;
    let mut root = surface.clone();
    while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
        if comp
            .id_for_surface(&root)
            .is_some_and(|id| comp.registry.get(id).is_none_or(|r| !r.mapped()))
        {
            return false;
        }
        root = parent;
    }
    comp.id_for_surface(&root).is_some_and(|id| {
        shown(comp, id)
            || comp.registry.get(id).is_some_and(|r| {
                r.role() == SurfaceRole::Layer && r.mapped() && !super::panels::concealed(&root)
            })
    })
}

fn under_pointer(lp: &Loop) -> Option<SurfaceId> {
    if !decor::window::focus_policy().follows {
        return None;
    }
    let comp = &lp.inner.comp;
    let location = lp.state.seat.seat.get_pointer()?.current_location();
    let id = |window: &Window| {
        comp.registry
            .id_for_handle(&SurfaceHandle::of_window(window)?)
    };
    let hit = surface_under_filtered(lp, location, &|hit| {
        hit.window()
            .is_none_or(|w| id(w).is_some_and(|id| shown(comp, id)))
    })?;
    id(hit.window()?)
}

/// Resolve the surface *inside* the search: X11 association can lag mapping.
pub(super) fn pick(lp: &mut Loop) -> Option<WlSurface> {
    let loss = lp.inner.comp.focus_return.pending.take();
    let comp = &lp.inner.comp;
    let parent = loss
        .and_then(|loss| loss.parent)
        .and_then(|(id, generation)| {
            (comp.registry.get(id)?.generation() == generation).then_some(id)
        });
    let spaces = lp.inner.all_world_spaces();
    let target = parent
        .into_iter()
        .chain(under_pointer(lp))
        .chain(
            lp.inner
                .drawable_order()
                .into_iter()
                .filter_map(|uuid| comp.registry.id_for_uuid(uuid)),
        )
        .find_map(|id| {
            if !shown(comp, id) {
                return None;
            }
            let handle = comp.registry.get(id)?.handle();
            let window = super::window_for_handle(comp, spaces.iter().copied(), handle)?;
            let surface = protocols::window::ident::surface(&window)?;
            surface.is_alive().then_some((window, surface))
        });
    lp.inner
        .set_activated_exclusive(target.as_ref().map(|(window, _)| window));
    target.map(|(_, surface)| surface)
}

/// Run after lock and latch arbitration. A newer focus (including a launch
/// mapped in the same dispatch) wins even before its registry event drains.
pub(super) fn service(lp: &mut Loop) {
    if lp.inner.comp.focus_return.pending.is_none()
        || super::session_lock::active(lp)
        || super::latch::active(lp)
        || lp.inner.comp.window_menu.is_some()
        || lp.inner.comp.region.suspended()
        || lp.state.seat.seat.input_method().keyboard_grabbed()
        || lp.state.in_popup_grab()
    {
        return;
    }
    let Some(keyboard) = lp.state.seat.seat.get_keyboard() else {
        return;
    };
    // An ended popup grab can still be installed until the next key. Give
    // its live bar back first: only the bar knows when its page is done.
    if let Some(popup) =
        keyboard.with_grab(|_, grab| grab.is::<PopupKeyboardGrab<dispatcher::state::Dispatch>>())
    {
        if !popup {
            return;
        }
        if let Some(root) = keyboard.grab_start_data().and_then(|start| start.focus)
            && can_restore(lp, &root)
        {
            lp.state
                .focus_keyboard_guarded(&keyboard, Some(root), SERIAL_COUNTER.next_serial());
            return;
        }
    }
    if let Some(current) = keyboard.current_focus()
        && can_restore(lp, &current)
    {
        if lp
            .inner
            .comp
            .id_for_surface(&current)
            .is_some_and(|id| shown(&lp.inner.comp, id))
        {
            lp.inner.comp.focus_return.pending = None;
        }
        return;
    }
    let target = pick(lp);
    lp.state
        .focus_keyboard_guarded(&keyboard, target, SERIAL_COUNTER.next_serial());
}
