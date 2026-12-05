// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded, one-shot placement hints. No polling or post-map window movement.
use super::{CompState, Placement, TileSlot};
use comp_model::{
    reply::ControlReply,
    request::{ExpectPlacement, PlacementKind},
};
use protocols::window::{ident, shell};
use smithay::{
    desktop::{Space, Window},
    utils::{Logical, Rectangle},
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Pending(Vec<(Instant, ExpectPlacement)>);

impl Pending {
    pub fn admit(&mut self, spec: ExpectPlacement) -> ControlReply {
        self.0.retain(|(until, _)| *until > Instant::now());
        if self.0.len() >= 32 {
            return ControlReply::refused("resource_limit", serde_json::json!({"limit":32}));
        }
        self.0
            .push((Instant::now() + Duration::from_millis(spec.ttl_ms), spec));
        ControlReply::Body(serde_json::json!({"status":"pending"}))
    }

    pub fn take(&mut self, pid: Option<u32>, app_id: Option<&str>) -> Option<ExpectPlacement> {
        self.0.retain(|(until, _)| *until > Instant::now());
        let index = self
            .0
            .iter()
            .position(|(_, s)| pid.is_some() && s.pid == pid)
            .or_else(|| {
                self.0
                    .iter()
                    .position(|(_, s)| app_id.is_some() && s.app_id.as_deref() == app_id)
            })?;
        Some(self.0.remove(index).1)
    }
}

/// Geometry retained until initial map; the frame hook must not centre it again.
pub struct InitialArea(pub std::sync::Mutex<Option<Rectangle<i32, Logical>>>);

pub fn prepare(comp: &mut CompState, space: &Space<Window>, window: &Window, pid: Option<u32>) {
    let names = ident::names(window);
    let Some(spec) = comp.expected.take(pid, names.app_id.as_deref()) else {
        return;
    };
    let Some(handle) = dispatcher::wire::trait_::surface_event::SurfaceHandle::of_window(window)
    else {
        return;
    };
    let Some(id) = comp.registry.id_for_handle(&handle) else {
        return;
    };
    if let Some(ws) = spec.workspace.filter(|ws| *ws <= comp.workspaces.count) {
        comp.expected_workspaces.insert(id, ws);
        let _ = comp.registry.set_workspace(id, ws);
    }
    let output = space.outputs().find(|o| {
        spec.output.as_ref().is_none_or(|name| {
            o.name() == *name || comp_model::snapshot::output_key(&o.name()) == *name
        })
    });
    let Some(output) = output else {
        return;
    };
    let placement = match spec.placement {
        Some(PlacementKind::Maximized) => Placement::Maximized {
            output: output.name(),
        },
        Some(PlacementKind::Tiled { slot }) => Placement::Tiled {
            slot: TileSlot::from_name(slot).expect("validated slot"),
            output: output.name(),
        },
        _ => Placement::Floating,
    };
    comp.set_placement(id, window, placement.clone());
    if let Some(area) = super::geometry::placement_area(comp, space, id, window) {
        shell::stage(window, area.size, false);
        shell::set_maximized(window, placement.maximized());
        let marker = window
            .user_data()
            .get_or_insert(|| InitialArea(std::sync::Mutex::new(None)));
        *marker.0.lock().unwrap() = Some(area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn spec() -> ExpectPlacement {
        ExpectPlacement {
            pid: Some(1),
            app_id: Some("app".into()),
            workspace: None,
            placement: None,
            output: None,
            ttl_ms: 15000,
        }
    }
    #[test]
    fn expires_and_consumes_once() {
        let mut pending = Pending::default();
        pending.admit(spec());
        assert!(pending.take(Some(2), Some("other")).is_none());
        assert!(pending.take(Some(2), Some("app")).is_some());
        assert!(pending.take(Some(1), None).is_none());
        pending
            .0
            .push((Instant::now() - Duration::from_secs(1), spec()));
        assert!(pending.take(Some(1), Some("app")).is_none());
        for _ in 0..32 {
            pending.admit(spec());
        }
        assert_eq!(pending.0.len(), 32);
        pending.admit(spec());
        assert_eq!(pending.0.len(), 32);
    }
}
