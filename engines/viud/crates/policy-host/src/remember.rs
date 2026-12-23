// SPDX-License-Identifier: MIT OR Apache-2.0
//! Existing session memory; also saved when user placement flags change.
use dispatcher::wire::trait_::wire_trait::WireTrait;
use serde_json::{Value, json};
use world::state::Loop;
use world::window::interface::record::window::LoopWindow;

/// True if the places were written, false if the old ones were kept.
pub fn snapshot(lp: &Loop) -> Result<bool, String> {
    let now = capture(lp);
    if wipes(&now, &read()) {
        return Ok(false);
    }
    store(now).map(|()| true)
}

/// At shutdown. The apps stop before viud, so the unit that holds them asks for a
/// snapshot as it stops. A second one now would find their windows gone. If a window
/// from outside that unit were still open, it alone would replace all their places.
pub fn at_shutdown(lp: &Loop) -> Result<(), String> {
    if just_saved(lp.inner.comp.places_saved.map(|at| at.elapsed())) {
        model::info!("window places: saved as the apps stopped");
    } else if snapshot(lp)? {
        model::info!("window places: saved at shutdown; the apps did not ask for it first");
    } else {
        model::info!("window places: no window to remember; kept the places saved before");
    }
    Ok(())
}

/// With no window open there is nothing new to save, and the places from before are
/// still wanted: the apps may have gone first. `comp.windows.forget` clears them.
fn wipes(now: &Value, saved: &Value) -> bool {
    let empty = |places: &Value| places.as_object().is_none_or(|apps| apps.is_empty());
    empty(now) && !empty(saved)
}

/// Longer than the apps and then viud may take to stop (10 s each).
fn just_saved(age: Option<std::time::Duration>) -> bool {
    age.is_some_and(|age| age < std::time::Duration::from_secs(30))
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
    )
}

/// Every ordinary window with an application name, whoever may drive it. The agent
/// seat is offered per application, so it says nothing about who opened a window.
/// Titles are left out: nothing reads them back, and one can hold a path or a command.
pub fn capture_windows(
    comp: &world::comp::CompState,
    spaces: Vec<&protocols::space::state::SpaceState>,
    order: &[surfaces::SurfaceId],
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
        rows.push(json!({"keep_above":record.keep_above(),"all_workspaces":record.all_workspaces(),"app_id":app_id,"workspace":record.workspace(),"placement":kind,"slot":slot,"float_geometry":geometry,"output":output}));
    }
    Value::Object(apps)
}

pub fn read() -> Value {
    let mut saved = model::environment::preference::base::read_field("remembered_windows")
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    drop_titles(&mut saved);
    saved
}

/// Places saved by an older viud still hold window titles.
fn drop_titles(saved: &mut Value) {
    let apps = saved
        .as_object_mut()
        .into_iter()
        .flat_map(|apps| apps.values_mut());
    for row in apps.filter_map(Value::as_array_mut).flatten() {
        if let Some(row) = row.as_object_mut() {
            row.remove("title");
        }
    }
}

pub fn store(value: Value) -> Result<(), String> {
    model::environment::preference::base::save_fields(serde_json::Map::from_iter([(
        "remembered_windows".into(),
        value,
    )]))
}

#[cfg(test)]
mod tests {
    use super::{drop_titles, just_saved, wipes};
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn only_a_fresh_snapshot_replaces_the_one_at_shutdown() {
        assert!(just_saved(Some(Duration::from_secs(20))));
        assert!(!just_saved(Some(Duration::from_secs(30))));
        assert!(!just_saved(None));
    }

    #[test]
    fn titles_saved_by_an_older_viud_are_not_served() {
        let mut saved = json!({"mix.term": [{"title": "~/private", "workspace": 2}]});
        drop_titles(&mut saved);
        assert_eq!(saved, json!({"mix.term": [{"workspace": 2}]}));
    }

    #[test]
    fn an_empty_desktop_does_not_wipe_saved_places() {
        let saved = json!({"mix.term": [{"workspace": 2}]});
        assert!(wipes(&json!({}), &saved));
        assert!(!wipes(&saved, &saved));
        assert!(!wipes(&json!({}), &json!({})));
    }
}
