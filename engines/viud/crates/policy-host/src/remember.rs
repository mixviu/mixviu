// SPDX-License-Identifier: MIT OR Apache-2.0
//! Existing session memory; also saved when user placement flags change.
use dispatcher::wire::trait_::wire_trait::WireTrait;
use serde_json::{Value, json};
use smithay::wayland::seat::WaylandFocus;
use world::state::Loop;
use world::window::interface::record::window::LoopWindow;

pub fn snapshot(lp: &Loop) -> Result<(), String> {
    store(capture(lp))
}

pub fn capture(lp: &Loop) -> Value {
    capture_windows(
        &lp.inner.comp,
        lp.inner.all_world_spaces(),
        &lp.inner
            .drawable_order()
            .into_iter()
            .filter_map(|u| lp.inner.comp.registry.id_for_uuid(u))
            .collect::<Vec<_>>(),
        |w| {
            w.wl_surface()
                .is_some_and(|s| crate::input::agent_seat_offered(lp, &s))
        },
    )
}

pub fn capture_windows(
    comp: &world::comp::CompState,
    spaces: Vec<&protocols::space::state::SpaceState>,
    order: &[surfaces::SurfaceId],
    is_agent: impl Fn(&smithay::desktop::Window) -> bool,
) -> Value {
    let registry = &comp.registry;
    let mut records: Vec<_> = registry.windows().collect();
    records.sort_by_key(|r| {
        order
            .iter()
            .position(|id| *id == r.id())
            .unwrap_or(usize::MAX)
    });
    let mut apps = serde_json::Map::new();
    for record in records {
        if record.band().name() != "normal" {
            continue;
        }
        let Some(app_id) = record.app_id().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(window) =
            world::comp::window_for_handle(comp, spaces.iter().copied(), record.handle())
        else {
            continue;
        };
        if is_agent(&window) {
            continue;
        }
        let app_id = config::app_id::canonical(app_id);
        if !apps.contains_key(&app_id) && apps.len() >= 64 {
            continue;
        }
        let rows = apps
            .entry(app_id.clone())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .unwrap();
        if rows.len() >= 8 {
            continue;
        }
        let Some(space) = world::comp::live_window_space(comp, spaces.iter().copied(), &window)
        else {
            continue;
        };
        let location = space.state.element_location(&window).unwrap_or_default();
        let size = window.geometry().size;
        let placement = comp.placement(record.id());
        let saved = placement
            .constrained()
            .then(|| comp.float_snapshot(record.id()))
            .flatten();
        let output = placement
            .output()
            .map(str::to_owned)
            .or_else(|| saved.as_ref().map(|g| g.output.clone()))
            .or_else(|| {
                space
                    .state
                    .outputs_for_element(&window)
                    .first()
                    .map(|o| o.name())
            });
        let geometry = saved.map_or_else(
            || json!({"x":location.x,"y":location.y,"w":size.w,"h":size.h}),
            |g| json!({"x":g.x,"y":g.y,"w":g.w,"h":g.h}),
        );
        let (kind, slot) = if window.is_fullscreen() {
            ("maximized", None)
        } else {
            match placement {
                world::comp::Placement::Floating => ("floating", None),
                world::comp::Placement::Maximized { .. } => ("maximized", None),
                world::comp::Placement::Tiled { slot, .. } => ("tiled", Some(slot.name())),
            }
        };
        rows.push(json!({"keep_above":record.keep_above(),"all_workspaces":record.all_workspaces(),"app_id":app_id,"title":record.title(),"workspace":record.workspace(),"placement":kind,"slot":slot,"float_geometry":geometry,"output":output}));
    }
    Value::Object(apps)
}

pub fn read() -> Value {
    model::environment::preference::base::read_field("remembered_windows")
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

pub fn store(value: Value) -> Result<(), String> {
    model::environment::preference::base::save_fields(serde_json::Map::from_iter([(
        "remembered_windows".into(),
        value,
    )]))
}
