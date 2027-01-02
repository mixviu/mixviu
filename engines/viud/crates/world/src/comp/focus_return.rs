// SPDX-License-Identifier: MIT OR Apache-2.0
//! Return the Human keyboard without raising a window or recording input.

use std::collections::BTreeSet;

use dispatcher::wire::trait_::{surface_event::SurfaceHandle, wire_trait::WireTrait};
use smithay::desktop::{PopupKeyboardGrab, Window};
use smithay::reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface};
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::compositor::{get_parent, with_states};
use smithay::wayland::input_method::InputMethodSeat as _;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, LayerSurfaceCachedState};
use surfaces::{SurfaceId, SurfaceRole};

use super::CompState;
use crate::state::Loop;
use crate::surface::interface::hit::surface_under_filtered;

#[derive(Debug, Default)]
pub(super) struct Return {
    // Keep the lender while a menu, popup, layer or lock owns the keyboard.
    lender: Option<SurfaceId>,
    pending: Option<Loss>,
    panel_return: Option<Pick>,
}

#[derive(Debug, Default)]
struct Loss {
    parent: Option<(SurfaceId, u64)>,
    // A popup grab remembers a wl_surface across changes of layer role.
    released_latches: BTreeSet<SurfaceId>,
}

fn parent_of(comp: &CompState, id: SurfaceId) -> Option<(SurfaceId, u64)> {
    let parent = *comp.registry.placement_chain(id).get(1)?;
    Some((parent, comp.registry.get(parent)?.generation()))
}

impl CompState {
    pub(super) fn forget_latch(&mut self, id: SurfaceId) {
        if let Some(loss) = &mut self.focus_return.pending {
            loss.released_latches.remove(&id);
        }
    }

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

    // Workspace and visibility changes need not unmap the surface. Check
    // the lender before arbitration, including a give-back in the same pass.
    fn notice_hidden_lender(&mut self) {
        if let Some(id) = self.focus_return.lender
            && !shown(self, id)
        {
            self.losing_window(id);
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
        self.focus_return.lender = None;
        self.focus_return.panel_return = None;
        let parent = parent_of(self, id);
        self.focus_return.pending.get_or_insert_default().parent = parent;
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

/// An unregistered subsurface follows its root. A known unmapped one
/// cannot receive the keyboard even when the root is still shown.
fn root_of(comp: &CompState, surface: &WlSurface) -> Option<(SurfaceId, WlSurface)> {
    if !surface.is_alive() {
        return None;
    }
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        if comp
            .id_for_surface(&root)
            .is_some_and(|id| comp.registry.get(id).is_none_or(|r| !r.mapped()))
        {
            return None;
        }
        root = parent;
    }
    Some((comp.id_for_surface(&root)?, root))
}

/// A panel can retain its on-demand focus. Exclusive layers must win
/// the live latch arbitration, even when their surface is still mapped.
pub(super) fn can_restore(lp: &Loop, surface: &WlSurface) -> bool {
    let comp = &lp.inner.comp;
    let Some((id, root)) = root_of(comp, surface) else {
        return false;
    };
    let pending = comp.focus_return.pending.as_ref();
    shown(comp, id)
        || comp.registry.get(id).is_some_and(|r| {
            r.role() == SurfaceRole::Layer
                && pending.is_none_or(|loss| !loss.released_latches.contains(&id))
                && r.mapped()
                && !super::panels::concealed(&root)
                && with_states(&root, |states| {
                    states
                        .cached_state
                        .get::<LayerSurfaceCachedState>()
                        .current()
                        .keyboard_interactivity
                        == KeyboardInteractivity::OnDemand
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

#[derive(Debug)]
struct Pick(Option<(Window, WlSurface, u64)>);

impl Pick {
    fn surface(&self) -> Option<WlSurface> {
        self.0.as_ref().map(|(_, surface, _)| surface.clone())
    }

    fn confirm(self, lp: &mut Loop) {
        let Some(keyboard) = lp.state.seat.seat.get_keyboard() else {
            return;
        };
        if keyboard.current_focus() != self.surface() {
            return;
        }
        // A panel's pick can span a dispatch. Role generations are unique
        // across surfaces, including a replacement on the same wl_surface.
        let comp = &lp.inner.comp;
        if let Some((_, surface, generation)) = &self.0
            && !comp.id_for_surface(surface).is_some_and(|id| {
                shown(comp, id)
                    && comp
                        .registry
                        .get(id)
                        .is_some_and(|r| r.generation() == *generation)
            })
        {
            return;
        }
        lp.inner
            .set_activated_exclusive(self.0.as_ref().map(|(window, _, _)| window));
        lp.inner.comp.focus_return.pending = None;
    }
}

/// Resolve the surface *inside* the search: X11 association can lag mapping.
fn pick(lp: &Loop) -> Pick {
    let comp = &lp.inner.comp;
    let parent = comp
        .focus_return
        .pending
        .as_ref()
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
            let record = comp.registry.get(id)?;
            let window = super::window_for_handle(comp, spaces.iter().copied(), record.handle())?;
            let surface = protocols::window::ident::surface(&window)?;
            surface
                .is_alive()
                .then_some((window, surface, record.generation()))
        });
    Pick(target)
}

/// A panel installs the returned focus itself. Confirm it on the next pass.
pub(super) fn panel_return(lp: &mut Loop) -> Option<WlSurface> {
    lp.inner.comp.notice_hidden_lender();
    let target = pick(lp);
    let surface = target.surface();
    lp.inner.comp.focus_return.panel_return = Some(target);
    surface
}

/// A live prior window can have lost workspace visibility without unmapping.
/// Prefer an existing loss, whose parent was saved before teardown.
pub(super) fn give_back(lp: &mut Loop, prior: Option<WlSurface>) {
    let comp = &mut lp.inner.comp;
    comp.notice_hidden_lender();
    if comp.focus_return.pending.is_none() {
        let parent = prior
            .as_ref()
            .and_then(|surface| root_of(comp, surface))
            .filter(|(id, _)| {
                comp.registry
                    .get(*id)
                    .is_some_and(|r| r.role().managed_toplevel())
            })
            .and_then(|(id, _)| parent_of(comp, id));
        comp.focus_return.pending = Some(Loss {
            parent,
            released_latches: BTreeSet::new(),
        });
    }
    if !guarded(lp) {
        install(lp);
    }
}

/// A handover between two exclusive layers also ends the first claim.
pub(super) fn release_latch(lp: &mut Loop, id: SurfaceId) {
    if lp.inner.comp.registry.get(id).is_some()
        && (lp.inner.comp.focus_return.pending.is_some() || guarded(lp))
    {
        let loss = lp.inner.comp.focus_return.pending.get_or_insert_default();
        loss.released_latches.insert(id);
    }
}

fn guarded(lp: &mut Loop) -> bool {
    lp.inner.comp.window_menu.is_some()
        || lp.inner.comp.region.suspended()
        || lp.state.seat.seat.input_method().keyboard_grabbed()
        || lp.state.in_popup_grab()
}

fn install(lp: &mut Loop) {
    let Some(keyboard) = lp.state.seat.seat.get_keyboard() else {
        return;
    };
    let target = pick(lp);
    lp.state
        .focus_keyboard_guarded(&keyboard, target.surface(), SERIAL_COUNTER.next_serial());
    target.confirm(lp);
}

/// Run after lock and latch arbitration. A newer focus (including a launch
/// mapped in the same dispatch) wins even before its registry event drains.
pub(super) fn service(lp: &mut Loop) {
    if let Some(target) = lp.inner.comp.focus_return.panel_return.take() {
        target.confirm(lp);
    }
    lp.inner.comp.notice_hidden_lender();
    if lp.inner.comp.focus_return.pending.is_none()
        || super::session_lock::active(lp)
        || super::latch::active(lp)
        || guarded(lp)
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
    install(lp);
}
