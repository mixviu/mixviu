// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The workspace suppression on the engine's input path (the workspace
//! hit-test gap).
//!
//! `CompState::hidden` (carries a workspace, and minimised or off the
//! current workspace) already gates the draw through `DrawWindow::visible`,
//! but the central hit driver (`surface_under_filtered_cx`, used by touch,
//! tablet and the canvas press) reads only the window itself.
//! [`sync_hidden`] stamps the decision on each window (`ident::set_hidden`),
//! and the driver reads `ident::is_shown` (`is_drawn && !is_hidden`).
//! `is_drawn` is untouched: it feeds the wire-visible `windows.*.visible`
//! (whose projection already adds the hidden term), the truth lists and the
//! chrome. The foreign-toplevel mirror stays on `is_drawn` too: it exports
//! minimised and off-workspace windows, so a dock can restore them.

use std::cell::Cell;

use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use protocols::window::ident;

use crate::state::Loop;
use crate::window::interface::record::window::LoopWindow;

thread_local! {
    /// The CompState revision the last stamp ran at.
    static STAMPED: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
}

/// One loop pass: stamp every world window with the policy's hidden decision,
/// when CompState moved since the last stamp. Returns whether any stamp
/// changed.
pub fn sync_hidden(lp: &mut Loop) -> bool {
    let revision = (
        lp.inner.comp.revision(),
        smithay::desktop::space::membership_revision(),
    );
    if STAMPED.with(Cell::get) == Some(revision) {
        return false;
    }
    STAMPED.with(|stamped| stamped.set(Some(revision)));
    sync_tiers(lp);
    // Space ownership may change without a visibility revision. Reconcile the
    // persistent request in the owning world's order before draw or hit testing.
    let updates: Vec<_> = lp
        .inner
        .all_world_spaces()
        .into_iter()
        .flat_map(|s| s.state.elements())
        .filter_map(|w| {
            let id = comp_id(lp, w)?;
            Some((
                lp.inner.world_of_window(w)?,
                lp.inner.comp.registry.uuid_for(id)?,
                lp.inner.comp.visual(id).z,
            ))
        })
        .collect();
    for (owner, uuid, z) in updates {
        lp.inner
            .worlds
            .get_mut(owner)
            .storage_mut()
            .get_mut(&crate::order::track::base::DRAW_ORDER_MUT)
            .set_z(crate::order::track::base::ComponentId(uuid), z);
    }
    let comp = &lp.inner.comp;
    let mut changed = false;
    for space in lp.inner.all_world_spaces() {
        for window in space.state.elements() {
            let visual = SurfaceHandle::of_window(window)
                .and_then(|h| comp.registry.id_for_handle(&h))
                .map(|id| comp.visual(id))
                .unwrap_or_default();
            *window
                .user_data()
                .get_or_insert(|| {
                    std::sync::Mutex::new(comp_model::request::VisualAttributes::default())
                })
                .lock()
                .unwrap() = visual;
            let hidden =
                SurfaceHandle::of_window(window).is_some_and(|handle| comp.hidden(&handle));
            changed |= ident::set_hidden(window, hidden);
        }
    }
    changed
}

/// Reconcile the one draw/input authority, including protocol fullscreen and
/// focus changes. Tier changes retain each window's focus/raise sequence.
pub fn sync_tiers(lp: &mut Loop) {
    use crate::order::track::base::{ComponentId, DRAW_ORDER_MUT, DrawLayer};
    let comp = &lp.inner.comp;
    // Popup grabs mark their toplevel; transient dialogs mark themselves.
    // Either keeps the fullscreen placement owner active, subject to the
    // focused surface's existing cover-authority gate.
    let focused_chain: std::collections::HashSet<_> = lp
        .inner
        .all_world_spaces()
        .into_iter()
        .flat_map(|s| s.state.elements())
        .filter(|w| {
            ident::surface(w)
                .is_some_and(|s| ident::keyboard_focused(&s) && ident::fullscreen_cover_allowed(&s))
        })
        .filter_map(|w| SurfaceHandle::of_window(w).and_then(|h| comp.registry.id_for_handle(&h)))
        .flat_map(|id| comp.registry.placement_chain(id))
        .collect();
    let fullscreen: std::collections::HashSet<_> = lp
        .inner
        .all_world_spaces()
        .into_iter()
        .flat_map(|s| s.state.elements())
        .filter(|w| {
            w.is_fullscreen()
                && ident::surface(w).is_some_and(|s| ident::fullscreen_cover_allowed(&s))
        })
        .filter_map(|w| SurfaceHandle::of_window(w).and_then(|h| comp.registry.id_for_handle(&h)))
        .filter(|id| focused_chain.contains(id))
        .collect();
    let windows: std::collections::HashMap<_, _> = lp
        .inner
        .all_world_spaces()
        .into_iter()
        .flat_map(|s| s.state.elements())
        .filter_map(|w| {
            let id = comp.registry.id_for_handle(&SurfaceHandle::of_window(w)?)?;
            Some((
                id,
                (
                    lp.inner.world_of_window(w)?,
                    ComponentId(comp.registry.uuid_for(id)?),
                ),
            ))
        })
        .collect();
    let updates: Vec<_> = windows
        .iter()
        .filter_map(|(&id, &(world, component))| {
            let record = comp.registry.get(id)?;
            let chain = comp.registry.placement_chain(id);
            let fullscreen_owner = chain
                .iter()
                .rev()
                .find(|id| fullscreen.contains(*id))
                .copied();
            let above_owner = chain
                .iter()
                .rev()
                .find(|id| comp.registry.get(**id).is_some_and(|r| r.keep_above()))
                .copied();
            let active_fullscreen = fullscreen_owner.is_some();
            let above = above_owner.is_some();
            let layer = if active_fullscreen {
                DrawLayer::FULLSCREEN
            } else if above {
                DrawLayer::ABOVE
            } else if record.band() == surfaces::StackBand::Bottom {
                crate::comp::band::BOTTOM
            } else {
                DrawLayer::CONTENT
            };
            Some((
                world,
                component,
                layer,
                chain
                    .get(1)
                    .and_then(|parent| windows.get(parent))
                    .filter(|(parent_world, _)| *parent_world == world)
                    .map(|(_, parent)| *parent),
            ))
        })
        .collect();
    for (owner, id, layer, parent) in updates {
        let order = lp
            .inner
            .worlds
            .get_mut(owner)
            .storage_mut()
            .get_mut(&DRAW_ORDER_MUT);
        order.set_layer(id, layer);
        order.set_parent(id, parent);
    }
}

fn comp_id(lp: &Loop, window: &smithay::desktop::Window) -> Option<surfaces::SurfaceId> {
    let id = lp
        .inner
        .comp
        .registry
        .id_for_handle(&SurfaceHandle::of_window(window)?)?;
    lp.inner
        .comp
        .registry
        .get(id)?
        .role()
        .managed_toplevel()
        .then_some(id)
}
