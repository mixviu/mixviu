// SPDX-License-Identifier: MIT OR Apache-2.0
//! Initial placement from one-shot launch hints and persistent app rules.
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
use surfaces::SurfaceId;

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
        let exact = self
            .0
            .iter()
            .position(|(_, s)| pid.is_some() && s.pid == pid && s.ordinal.unwrap_or(1) == 1);
        let index = exact.or_else(|| {
            self.0.iter().position(|(_, s)| {
                app_id.is_some() && s.app_id.as_deref() == app_id && s.ordinal.unwrap_or(1) == 1
            })
        });
        for (_, s) in &mut self.0 {
            if (app_id.is_some() && s.app_id.as_deref() == app_id)
                || (pid.is_some() && s.pid == pid)
            {
                s.ordinal = s.ordinal.map(|n| n.saturating_sub(1).max(1));
            }
        }
        let index = index?;
        Some(self.0.remove(index).1)
    }
}

/// Geometry retained until initial map; the frame hook must not centre it again.
pub struct InitialArea(pub std::sync::Mutex<Option<Rectangle<i32, Logical>>>);

struct Expected;

pub fn prepare(comp: &mut CompState, space: &Space<Window>, window: &Window, pid: Option<u32>) {
    let Some(id) = window_id(comp, window) else {
        return;
    };
    let names = ident::names(window);
    let Some(spec) = comp.expected.take(pid, names.app_id.as_deref()) else {
        return;
    };
    window.user_data().insert_if_missing(|| Expected);
    apply(comp, space, id, window, &spec);
}

/// Read the current rules at the actual first map, after any launch hint
/// was offered in the initial xdg configure.
pub fn prepare_map(comp: &mut CompState, space: &Space<Window>, window: &Window) {
    if window.user_data().get::<Expected>().is_some() {
        return;
    }
    let Some(id) = window_id(comp, window) else {
        return;
    };
    let Some(row) = comp
        .registry
        .get(id)
        .filter(|row| row.role().managed_toplevel())
    else {
        return;
    };
    if comp.placed.contains(&id) {
        return;
    }
    let names = ident::names(window);
    let app = names.app_id.as_deref();
    // X11 has no initial xdg configure, so consume its launch hint here.
    let expected = if window.is_x11() {
        comp.expected
            .take(row.pid().and_then(|pid| pid.try_into().ok()), app)
    } else {
        None
    };
    if let Some(spec) = expected
        .or_else(|| app.and_then(|app| comp_model::rules::matching(app, comp.workspaces.count)))
    {
        apply(comp, space, id, window, &spec);
    }
}

fn window_id(comp: &CompState, window: &Window) -> Option<SurfaceId> {
    let handle = dispatcher::wire::trait_::surface_event::SurfaceHandle::of_window(window)?;
    comp.registry.id_for_handle(&handle)
}

fn apply(
    comp: &mut CompState,
    space: &Space<Window>,
    id: SurfaceId,
    window: &Window,
    spec: &ExpectPlacement,
) {
    let _ = comp.registry.set_keep_above(id, spec.keep_above);
    let _ = comp.registry.set_all_workspaces(id, spec.all_workspaces);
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
            keep_above: false,
            all_workspaces: false,
            pid: Some(1),
            app_id: Some("app".into()),
            workspace: None,
            placement: None,
            output: None,
            ttl_ms: 15000,
            geometry: None,
            ordinal: None,
        }
    }
    #[test]
    fn two_expects_for_one_app_both_restore() {
        for pid in [None, Some(1)] {
            let mut pending = Pending::default();
            for workspace in [2, 3] {
                let mut hint = spec();
                hint.ordinal = Some(1);
                hint.workspace = Some(workspace);
                pending.admit(hint);
            }
            assert_eq!(pending.take(pid, Some("app")).unwrap().workspace, Some(2));
            assert_eq!(pending.take(pid, Some("app")).unwrap().workspace, Some(3));
            assert!(pending.0.is_empty());
        }
    }

    #[test]
    fn later_ordinals_advance_to_the_next_window() {
        let mut pending = Pending::default();
        for ordinal in [1, 2, 3] {
            let mut hint = spec();
            hint.ordinal = Some(ordinal);
            hint.workspace = Some(ordinal.into());
            pending.admit(hint);
        }
        for workspace in [1, 2, 3] {
            assert_eq!(
                pending.take(None, Some("app")).unwrap().workspace,
                Some(workspace)
            );
        }
        assert!(pending.0.is_empty());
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
