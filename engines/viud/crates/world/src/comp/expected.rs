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
        if self.0.len() >= 512 {
            return ControlReply::refused("resource_limit", serde_json::json!({"limit":512}));
        }
        self.0
            .push((Instant::now() + Duration::from_millis(spec.ttl_ms), spec));
        ControlReply::Body(serde_json::json!({"status":"pending"}))
    }

    pub fn take(&mut self, pid: Option<u32>, app_id: Option<&str>) -> Option<ExpectPlacement> {
        self.0.retain(|(until, _)| *until > Instant::now());
        let token = self
            .0
            .iter()
            .position(|(_, s)| s.token.as_deref().is_some_and(|t| Some(t) == app_id));
        let exact = self.0.iter().position(|(_, s)| {
            s.token.is_none() && pid.is_some() && s.pid == pid && s.ordinal.unwrap_or(1) == 1
        });
        let index = token.or(exact).or_else(|| {
            self.0.iter().position(|(_, s)| {
                s.token.is_none()
                    && app_id.is_some()
                    && s.app_id.as_deref() == app_id
                    && s.ordinal.unwrap_or(1) == 1
            })
        });
        for (_, s) in &mut self.0 {
            if s.token.is_none()
                && ((app_id.is_some() && s.app_id.as_deref() == app_id)
                    || (pid.is_some() && s.pid == pid))
            {
                s.ordinal = s.ordinal.map(|n| n.saturating_sub(1));
            }
        }
        let index = index?;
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
    if let Some(value) = spec.skip_tasks {
        let _ = comp.registry.set_skip_tasks(id, value);
    }
    if let Some(value) = spec.no_focus_on_map {
        let _ = comp.registry.set_no_focus_on_map(id, value);
    }
    if let Some(band) = spec.band {
        let _ = comp.registry.set_band(id, band);
    }
    if let Some(value) = spec.all_workspaces {
        let _ = comp.registry.set_all_workspaces(id, value);
    }
    if let Some(value) = spec.restore {
        let _ = comp.registry.set_restore(id, value);
    }
    if let Some(ws) = spec.workspace.filter(|ws| *ws <= comp.workspaces.count) {
        comp.expected_workspaces.insert(id, ws);
        let _ = comp.registry.set_workspace(id, ws);
    }
    let output = space.outputs().find(|o| {
        spec.output.as_ref().is_none_or(|name| {
            o.name() == *name || comp_model::snapshot::output_key(&o.name()) == *name
        })
    });
    let output = output
        .or_else(|| {
            space.outputs().find(|o| {
                comp.default_output.as_ref().is_some_and(|n| {
                    o.name() == n.name || comp_model::snapshot::output_key(&o.name()) == n.key
                })
            })
        })
        .or_else(|| space.outputs().next());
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
    let floating = spec.geometry.and_then(|g| {
        let bounds = super::geometry::usable_area(
            output,
            space.output_geometry(output)?,
            comp.reserved
                .get(&output.name())
                .copied()
                .unwrap_or_default(),
        );
        let w = g.w.min(bounds.size.w).max(1);
        let h = g.h.min(bounds.size.h).max(1);
        Some(Rectangle::new(
            (
                g.x.clamp(bounds.loc.x, bounds.loc.x + (bounds.size.w - w).max(0)),
                g.y.clamp(bounds.loc.y, bounds.loc.y + (bounds.size.h - h).max(0)),
            )
                .into(),
            (w, h).into(),
        ))
    });
    let area = if placement == Placement::Floating {
        floating
    } else {
        super::geometry::placement_area(comp, space, id, window)
    };
    if let Some(area) = area {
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
            token: None,
            pid: Some(1),
            app_id: Some("app".into()),
            workspace: None,
            placement: None,
            output: None,
            ttl_ms: 15000,
            geometry: None,
            skip_tasks: None,
            no_focus_on_map: None,
            ordinal: None,
            band: None,
            all_workspaces: None,
            restore: None,
        }
    }
    #[test]
    fn window_token_beats_shared_pid_and_cannot_match_another_window() {
        let mut pending = Pending::default();
        pending.admit(spec());
        let mut second = spec();
        second.token = Some("dialog.second".into());
        pending.admit(second);
        assert_eq!(
            pending
                .take(Some(1), Some("dialog.second"))
                .unwrap()
                .token
                .as_deref(),
            Some("dialog.second")
        );
        assert!(
            pending
                .take(Some(1), Some("dialog.first"))
                .unwrap()
                .token
                .is_none()
        );
        let mut only = spec();
        only.token = Some("dialog.only".into());
        pending.admit(only);
        assert!(pending.take(Some(1), Some("app")).is_none());
        assert!(pending.take(Some(2), Some("dialog.only")).is_some());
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
        for _ in 0..512 {
            pending.admit(spec());
        }
        assert_eq!(pending.0.len(), 512);
        pending.admit(spec());
        assert_eq!(pending.0.len(), 512);
    }
}
