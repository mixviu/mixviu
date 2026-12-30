// SPDX-License-Identifier: MIT OR Apache-2.0
//! Initial placement from one-shot launch hints and persistent app rules.
use super::{CompState, FloatGeometry, Placement, TileSlot};
use comp_model::{
    reply::ControlReply,
    request::{ExpectPlacement, PlacementKind, WindowCommand, WindowOp, parse_window_command},
};
use protocols::window::{ident, shell};
use serde_json::{Value, json};
use smithay::{
    desktop::{Space, Window},
    output::Output,
    utils::{Logical, Rectangle},
};
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};
use surfaces::SurfaceId;

#[derive(Default)]
pub struct Pending(
    Vec<(Instant, ExpectPlacement)>,
    BTreeMap<String, VecDeque<ExpectPlacement>>,
);

impl Pending {
    pub fn restore_session(&mut self, windows: &Value, workspace_count: u32) {
        self.1.clear();
        for (app_id, rows) in windows.as_object().into_iter().flatten().take(64) {
            let places: VecDeque<_> = rows
                .as_array()
                .into_iter()
                .flatten()
                .take(8)
                .filter_map(|row| {
                    if row["open_at_shutdown"] != true {
                        return None;
                    }
                    let mut args = json!({"app_id": app_id, "remembered": true});
                    for key in [
                        "workspace",
                        "placement",
                        "slot",
                        "output",
                        "keep_above",
                        "all_workspaces",
                        "title_bar",
                    ] {
                        if let Some(value) = row.get(key).filter(|value| !value.is_null()) {
                            args[key] = value.clone();
                        }
                    }
                    if !row["float_geometry"].is_null() {
                        args["geometry"] = row["float_geometry"].clone();
                    }
                    let Ok(WindowCommand::Op(WindowOp::Expect(place))) =
                        parse_window_command("comp.window.expect", &args)
                    else {
                        return None;
                    };
                    if place.workspace.is_some_and(|index| index > workspace_count) {
                        return None;
                    }
                    Some(place)
                })
                .collect();
            if !places.is_empty() {
                self.1.insert(config::app_id::canonical(app_id), places);
            }
        }
    }

    pub fn forget_session(&mut self, app_id: Option<&str>) {
        if let Some(app_id) = app_id {
            self.1.remove(&config::app_id::canonical(app_id));
        } else {
            self.1.clear();
        }
    }

    fn take_session(&mut self, app_id: &str) -> Option<ExpectPlacement> {
        self.1
            .get_mut(&config::app_id::canonical(app_id))?
            .pop_front()
    }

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
        let index = self
            .0
            .iter()
            .enumerate()
            .filter(|(_, (_, s))| {
                s.ordinal.unwrap_or(1) == 1
                    && ((pid.is_some() && s.pid == pid)
                        || (app_id.is_some() && s.app_id.as_deref() == app_id))
            })
            .min_by_key(|(_, (_, s))| (s.remembered, pid.is_none() || s.pid != pid))
            .map(|(i, _)| i);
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

/// Set at a Wayland window's first placement. A re-shown window takes its
/// initial commit again, and rules only place new windows.
struct Offered;

/// Once per toplevel, even if it later unmaps and sends a new initial commit.
struct SessionOffered;

fn take_session(
    comp: &mut CompState,
    space: &Space<Window>,
    window: &Window,
    app: Option<&str>,
    hint: Option<&ExpectPlacement>,
) -> Option<ExpectPlacement> {
    // A PID hint can win before a Wayland client supplies its app ID.
    // Keep that decision through first map and leave the session row queued.
    if hint.is_some_and(|hint| hint.pid.is_some() && !hint.remembered) {
        window.user_data().insert_if_missing(|| SessionOffered);
        return None;
    }
    let app = app?;
    if space.outputs().next().is_none()
        || shell::has_parent(window)
        || ident::is_ephemeral_x11(window)
        || !window.user_data().insert_if_missing(|| SessionOffered)
    {
        return None;
    }
    comp.expected.take_session(app)
}

/// Decide where a Wayland window opens, before its first configure: an explicit
/// PID hint, the session's returning window, then the normal launch policy.
/// `dragged` says the window's client is dragging a tab.
pub fn prepare(
    comp: &mut CompState,
    space: &Space<Window>,
    window: &Window,
    pid: Option<u32>,
    dragged: bool,
) {
    let Some(id) = window_id(comp, window) else {
        return;
    };
    let new = window.user_data().insert_if_missing(|| Offered);
    let names = ident::names(window);
    let app = names.app_id.as_deref();
    let hint = comp.expected.take(pid, app);
    if dragged {
        window.user_data().insert_if_missing(|| SessionOffered);
    }
    let spec = take_session(comp, space, window, app, hint.as_ref()).or_else(|| {
        let rule = (new && !dragged)
            .then(|| rule_for(comp, space, window, app))
            .flatten();
        initial_placement(hint, rule)
    });
    if let Some(spec) = spec {
        apply(comp, space, id, window, &spec);
    }
}

/// X11 has no initial configure. Wayland may supply its app id after configure.
pub fn prepare_map(comp: &mut CompState, space: &Space<Window>, window: &Window) {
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
    let pid = row.pid().and_then(|pid| pid.try_into().ok());
    let names = ident::names(window);
    let app = names.app_id.as_deref();
    if !window.is_x11() {
        if let Some(spec) = take_session(comp, space, window, app, None) {
            apply(comp, space, id, window, &spec);
        }
        return;
    }
    let hint = comp.expected.take(pid, app);
    let spec = take_session(comp, space, window, app, hint.as_ref())
        .or_else(|| initial_placement(hint, rule_for(comp, space, window, app)));
    if let Some(spec) = spec {
        apply(comp, space, id, window, &spec);
    }
}

/// The rule for an application's own new window. A dialog (xdg parent, X11
/// transient or ephemeral window) opens where it would without one.
fn rule_for(
    comp: &CompState,
    space: &Space<Window>,
    window: &Window,
    app: Option<&str>,
) -> Option<ExpectPlacement> {
    if shell::has_parent(window) || ident::is_ephemeral_x11(window) {
        return None;
    }
    let spec = comp_model::rules::matching(app?, comp.workspaces.count)?;
    if let Some(name) = &spec.output
        && named_output(space, name).is_none()
        && comp_model::rules::first_missing_output(name)
    {
        warn!(
            "windows.rules: no output {name:?} for app_id {app:?}; using the default output (correct the rule's output in settingsd)"
        );
    }
    Some(spec)
}

fn initial_placement(
    hint: Option<ExpectPlacement>,
    rule: Option<ExpectPlacement>,
) -> Option<ExpectPlacement> {
    if hint.as_ref().is_some_and(|s| !s.remembered) {
        return hint;
    }
    rule.or(hint)
}

fn named_output<'a>(space: &'a Space<Window>, name: &str) -> Option<&'a Output> {
    space
        .outputs()
        .find(|o| o.name() == name || comp_model::snapshot::output_key(&o.name()) == name)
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
    // Before the placement below, whose area depends on the frame. The per-app
    // memory still applies when there is no choice.
    if let Some(show) = spec.title_bar {
        decor::title_bar::set_person(window, show);
    }
    if let Some(ws) = spec.workspace.filter(|ws| *ws <= comp.workspaces.count) {
        comp.expected_workspaces.insert(id, ws);
        let _ = comp.registry.set_workspace(id, ws);
    }
    let output = match &spec.output {
        Some(name) => named_output(space, name),
        None => space.outputs().next(),
    };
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
    // A first map has no previous tile geometry to keep while held.
    let placement = if super::tile_layout::holds_placement(comp, id, &placement) {
        Placement::Floating
    } else {
        placement
    };
    // A saved place is measured against today's area, so the record keeps it.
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
        Some((
            Rectangle::new(
                (
                    g.x.clamp(bounds.loc.x, bounds.loc.x + (bounds.size.w - w).max(0)),
                    g.y.clamp(bounds.loc.y, bounds.loc.y + (bounds.size.h - h).max(0)),
                )
                    .into(),
                (w, h).into(),
            ),
            bounds,
        ))
    });
    // Save the clamped rectangle: the saved display or scale may be gone after a
    // restart, and un-tile/un-maximise reuses this geometry unclamped.
    if placement.constrained()
        && let Some((area, bounds)) = floating
    {
        comp.save_float_geometry(
            id,
            FloatGeometry {
                location: area.loc,
                size: area.size,
                output: output.name(),
                usable: Some(bounds),
            },
        );
    }
    comp.set_placement(id, window, placement.clone());
    let area = if placement == Placement::Floating {
        floating.map(|(area, _)| area)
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
            remembered: false,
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
            title_bar: None,
        }
    }
    fn rule() -> ExpectPlacement {
        let mut rule = spec();
        rule.pid = None;
        rule.workspace = Some(2);
        rule
    }

    fn saved() -> ExpectPlacement {
        let mut saved = spec();
        saved.remembered = true;
        saved.workspace = Some(3);
        saved
    }

    #[test]
    fn explicit_expect_beats_rule_and_saved_place() {
        let mut pending = Pending::default();
        pending.admit(saved());
        pending.admit(spec());
        let hint = pending.take(Some(1), Some("app"));
        assert_eq!(initial_placement(hint, Some(rule())), Some(spec()));
    }

    #[test]
    fn rule_beats_saved_place() {
        assert_eq!(initial_placement(Some(saved()), Some(rule())), Some(rule()));
    }

    #[test]
    fn saved_place_beats_default() {
        assert_eq!(initial_placement(Some(saved()), None), Some(saved()));
    }

    #[test]
    fn nothing_leaves_default_placement() {
        assert_eq!(initial_placement(None, None), None);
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
