// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

#[allow(dead_code, non_camel_case_types, unused_imports, clippy::all)]
mod protocol {
    use smithay::reexports::wayland_server;
    use wayland_server::protocol::*;
    mod __interfaces {
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/mixviu-surface-visibility-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/mixviu-surface-visibility-v1.xml");
}

use std::sync::Mutex;

use comp_model::snapshot::{LayerVisibility, LayerVisibilityReason};
use protocol::mixviu_surface_visibility_manager_v1::{
    self as manager, MixviuSurfaceVisibilityManagerV1,
};
use protocol::mixviu_surface_visibility_v1::{self as watch, MixviuSurfaceVisibilityV1};
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};
use smithay::utils::{Logical, Rectangle, Size};
use smithay::wayland::compositor::{
    RectangleKind, RegionAttributes, SurfaceAttributes, get_children, get_role, with_states,
};
use smithay::wayland::shell::wlr_layer::{
    Anchor, ExclusiveZone, LAYER_SURFACE_ROLE, Layer, LayerSurfaceCachedState,
};

use crate::state::RedrawReason;

#[derive(PartialEq)]
struct Placement {
    requested: Size<i32, Logical>,
    // The renderer's destination after buffer scale, transform and viewport.
    // None is an unmapped surface.
    size: Option<Size<i32, Logical>>,
    anchor: Anchor,
    margins: [i32; 4],
    zone: ExclusiveZone,
    edge: Option<Anchor>,
}

#[derive(Default)]
struct CommitHistory {
    background: Option<Placement>,
    declared: Vec<(bool, Rectangle<i32, Logical>)>,
    opaque: Vec<Rectangle<i32, Logical>>,
}

impl CommitHistory {
    fn record(
        &mut self,
        layer: LayerSurfaceCachedState,
        size: Option<Size<i32, Logical>>,
        declared: Option<&RegionAttributes>,
        opaque: &[Rectangle<i32, Logical>],
    ) -> RedrawReason {
        if layer.layer != Layer::Background {
            self.background = None;
            return RedrawReason::Commit;
        }
        let margin = layer.margin;
        let placement = Placement {
            requested: layer.size,
            size,
            anchor: layer.anchor,
            margins: [margin.top, margin.right, margin.bottom, margin.left],
            zone: layer.exclusive_zone,
            edge: layer.exclusive_edge,
        };
        // A region-only commit can precede the renderer refreshing its opaque
        // rectangles. A buffer format change can also change opacity on its own.
        let rects = declared
            .into_iter()
            .flat_map(|region| &region.rects)
            .map(|(kind, rect)| (matches!(kind, RectangleKind::Add), *rect));
        // Bufferless commits still need the initial/remap configure handshake.
        if size.is_some()
            && self.background.as_ref() == Some(&placement)
            && self.opaque == opaque
            && self.declared.iter().copied().eq(rects.clone())
        {
            return RedrawReason::Background;
        }
        self.background = Some(placement);
        self.declared.clear();
        self.declared.extend(rects);
        opaque.clone_into(&mut self.opaque);
        RedrawReason::Commit
    }
}

/// Classify after Smithay has applied this commit. Buffer identity and damage
/// still drive redraw and capture, but cannot change the wallpaper's coverage.
pub(crate) fn commit_reason(surface: &WlSurface) -> RedrawReason {
    if get_role(surface) != Some(LAYER_SURFACE_ROLE) {
        return RedrawReason::Commit;
    }
    // Positions, stacking and synchronised buffers take effect on the parent
    // commit. Query children outside with_states (both lock the same surface).
    if !get_children(surface).is_empty() {
        // The first leaf commit after removal must also refresh coverage.
        with_states(surface, |states| {
            if let Some(history) = states.data_map.get::<Mutex<CommitHistory>>() {
                history.lock().unwrap().background = None;
            }
        });
        return RedrawReason::Commit;
    }
    with_states(surface, |states| {
        let layer = *states
            .cached_state
            .get::<LayerSurfaceCachedState>()
            .current();
        let mut attrs = states.cached_state.get::<SurfaceAttributes>();
        let renderer = states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .map(|data| data.lock().unwrap());
        let history = states
            .data_map
            .get_or_insert_threadsafe(Mutex::<CommitHistory>::default);
        history.lock().unwrap().record(
            layer,
            renderer.as_ref().and_then(|r| r.surface_size()),
            attrs.current().opaque_region.as_ref(),
            renderer
                .as_ref()
                .and_then(|r| r.opaque_regions())
                .unwrap_or_default(),
        )
    })
}

type Server = crate::state::Dispatch;

#[derive(Default)]
struct Slot {
    visibility: Option<LayerVisibility>,
    watchers: Vec<Weak<MixviuSurfaceVisibilityV1>>,
}

pub fn create_global(display: &DisplayHandle) {
    display.create_global::<Server, MixviuSurfaceVisibilityManagerV1, ()>(1, ());
}

pub fn get(surface: &WlSurface) -> Option<LayerVisibility> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<Mutex<Slot>>()?
            .lock()
            .unwrap()
            .visibility
    })
}

/// Report all state changes to the snapshot and only boolean edges to clients.
pub fn set(surface: &WlSurface, visibility: LayerVisibility) -> bool {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(Mutex::<Slot>::default);
        let mut slot = states
            .data_map
            .get::<Mutex<Slot>>()
            .unwrap()
            .lock()
            .unwrap();
        let previous = slot.visibility.replace(visibility);
        if previous.unwrap_or_else(unmapped).visible != visibility.visible {
            slot.watchers.retain(|watcher| {
                let Ok(watcher) = watcher.upgrade() else {
                    return false;
                };
                send(&watcher, visibility);
                true
            });
        }
        previous != Some(visibility)
    })
}

fn unmapped() -> LayerVisibility {
    LayerVisibility::new(LayerVisibilityReason::Unmapped)
}

fn send(watcher: &MixviuSurfaceVisibilityV1, state: LayerVisibility) {
    let reason = match state.reason {
        LayerVisibilityReason::Exposed => watch::Reason::Exposed,
        LayerVisibilityReason::Covered => watch::Reason::Covered,
        LayerVisibilityReason::OutputOff => watch::Reason::OutputOff,
        LayerVisibilityReason::Blanked => watch::Reason::Blanked,
        LayerVisibilityReason::Parked => watch::Reason::Parked,
        LayerVisibilityReason::Locked => watch::Reason::Locked,
        LayerVisibilityReason::Unmapped => watch::Reason::Unmapped,
        LayerVisibilityReason::Concealed => watch::Reason::Concealed,
    };
    watcher.visibility(u32::from(state.visible), reason);
}

impl GlobalDispatch<MixviuSurfaceVisibilityManagerV1, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<MixviuSurfaceVisibilityManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<MixviuSurfaceVisibilityManagerV1, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &MixviuSurfaceVisibilityManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetVisibility { id, surface } = request {
            let watcher = init.init(id, surface.downgrade());
            with_states(&surface, |states| {
                states
                    .data_map
                    .insert_if_missing_threadsafe(Mutex::<Slot>::default);
                let mut slot = states
                    .data_map
                    .get::<Mutex<Slot>>()
                    .unwrap()
                    .lock()
                    .unwrap();
                send(&watcher, slot.visibility.unwrap_or_else(unmapped));
                slot.watchers.push(watcher.downgrade());
            });
        }
    }
}

impl Dispatch<MixviuSurfaceVisibilityV1, Weak<WlSurface>> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &MixviuSurfaceVisibilityV1,
        _: watch::Request,
        _: &Weak<WlSurface>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        _: &mut Self,
        _: smithay::reexports::wayland_server::backend::ClientId,
        watcher: &MixviuSurfaceVisibilityV1,
        surface: &Weak<WlSurface>,
    ) {
        if let Ok(surface) = surface.upgrade() {
            with_states(&surface, |states| {
                if let Some(slot) = states.data_map.get::<Mutex<Slot>>() {
                    slot.lock()
                        .unwrap()
                        .watchers
                        .retain(|entry| entry.id() != watcher.id());
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocols::redraw::schedule::Schedule;
    use smithay::wayland::compositor::RectangleKind;
    use smithay::wayland::shell::wlr_layer::Anchor;

    #[test]
    fn only_background_content_commits_reuse_coverage() {
        let mut history = CommitHistory::default();
        let mut schedule = Schedule::new();
        let mut commit = |layer, size, declared: &RegionAttributes, opaque: &[_]| {
            let before = schedule.coverage_revision();
            let capture = schedule.capture_request_revision();
            schedule.request_for(history.record(layer, size, Some(declared), opaque));
            assert_ne!(capture, schedule.capture_request_revision());
            schedule.coverage_revision() != before
        };
        let mut layer = LayerSurfaceCachedState {
            layer: Layer::Background,
            ..Default::default()
        };
        let mut region = RegionAttributes::default();
        let size = Some((100, 80).into());
        assert!(commit(layer, None, &region, &[]));
        assert!(commit(layer, size, &region, &[]), "map");
        assert!(!commit(layer, size, &region, &[]), "next video frame");
        assert!(commit(layer, None, &region, &[]), "unmap");
        assert!(commit(layer, None, &region, &[]), "remap handshake");
        assert!(commit(layer, size, &region, &[]), "remap");
        let rect = Rectangle::from_size((120, 80).into());
        let size = Some(rect.size);
        assert!(commit(layer, size, &region, &[]), "viewport resize");
        layer.size.w = 120;
        assert!(commit(layer, size, &region, &[]), "requested size");
        layer.anchor = Anchor::TOP;
        assert!(commit(layer, size, &region, &[]), "anchor");
        layer.margin.top = 1;
        assert!(commit(layer, size, &region, &[]), "margin");
        region.rects.push((RectangleKind::Add, rect));
        assert!(commit(layer, size, &region, &[]), "declared opacity");
        assert!(commit(layer, size, &region, &[rect]), "buffer opacity");
        assert!(!commit(layer, size, &region, &[rect]));
        layer.layer = Layer::Bottom;
        assert!(commit(layer, size, &region, &[rect]), "raise");
        assert!(commit(layer, size, &region, &[rect]), "higher content");
        layer.layer = Layer::Background;
        assert!(commit(layer, size, &region, &[rect]), "lower");
    }
}
