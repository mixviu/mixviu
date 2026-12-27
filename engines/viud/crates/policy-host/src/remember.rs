// SPDX-License-Identifier: MIT OR Apache-2.0
//! Window and workspace layout captured at the session stop edge.
use dispatcher::wire::trait_::wire_trait::WireTrait;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use world::state::Loop;
use world::window::interface::record::window::LoopWindow;

const MAX_APPS: usize = 64;
const WINDOWS: &str = "remembered_windows";
const SPLITS: &str = "remembered_tile_splits";

/// Whether we wrote the places, and how many apps we kept without a window.
pub fn snapshot(lp: &Loop) -> Result<(bool, usize), String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (fields, replaced, kept) = snapshot_fields(
        capture(lp),
        read(),
        stamp,
        lp.inner.comp.saved_tile_splits(),
    );
    model::environment::preference::base::save_fields(fields)?;
    Ok((replaced, kept))
}

pub fn snapshot_fields(
    now: Value,
    saved: Value,
    stamp: u64,
    splits: Value,
) -> (serde_json::Map<String, Value>, bool, usize) {
    let replaced = !wipes(&now, &saved);
    let (places, kept) = if replaced {
        merge(now, saved, stamp)
    } else {
        let kept = saved.as_object().unwrap().len();
        (saved, kept)
    };
    (
        serde_json::Map::from_iter([(WINDOWS.into(), places), (SPLITS.into(), splits)]),
        replaced,
        kept,
    )
}

pub fn restore(comp: &mut world::comp::CompState) {
    let splits = model::environment::preference::base::read_field(SPLITS);
    restore_fields(comp, &read(), &splits.unwrap_or(Value::Null));
}

pub fn restore_fields(comp: &mut world::comp::CompState, windows: &Value, splits: &Value) {
    comp.restore_tile_splits(splits);
    comp.expected
        .restore_session(windows, comp.workspaces.count);
}

/// Replace whole lists for open apps. All rows of an app share a stamp, so
/// the first row dates the list. Unstamped lists predate any stamped list.
fn merge(now: Value, saved: Value, stamp: u64) -> (Value, usize) {
    let (Value::Object(mut apps), Value::Object(saved)) = (now, saved) else {
        unreachable!("capture and read return objects");
    };
    for row in apps.values_mut().filter_map(Value::as_array_mut).flatten() {
        row["saved_at"] = json!(stamp);
        row["open_at_shutdown"] = json!(true);
    }
    let mut closed: Vec<_> = saved
        .into_iter()
        .filter(|(id, _)| !apps.contains_key(id))
        .collect();
    closed.sort_by_key(|(_, rows)| {
        std::cmp::Reverse(rows.get(0).and_then(|r| r["saved_at"].as_u64()))
    });
    closed.truncate(MAX_APPS.saturating_sub(apps.len()));
    for row in closed
        .iter_mut()
        .filter_map(|(_, rows)| rows.as_array_mut())
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        row.remove("open_at_shutdown");
    }
    let kept = closed.len();
    apps.extend(closed);
    (Value::Object(apps), kept)
}

/// The apps unit asks for a snapshot before closing its windows. A second
/// window capture could shorten the list for a partly closed app. The split
/// specs can still change between that snapshot and compositor shutdown.
pub fn at_shutdown(lp: &Loop) -> Result<(), String> {
    if just_saved(lp.inner.comp.places_saved.map(|at| at.elapsed())) {
        let splits = lp.inner.comp.saved_tile_splits();
        if model::environment::preference::base::read_field(SPLITS).as_ref() != Some(&splits) {
            model::environment::preference::base::save_fields(serde_json::Map::from_iter([(
                SPLITS.into(),
                splits,
            )]))?;
        }
        model::info!("window places: saved as the apps stopped");
    } else if snapshot(lp)?.0 {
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
        if !apps.contains_key(&app_id) && apps.len() >= MAX_APPS {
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
        let size = world::camera::transform::translate::slot::size_of(&window)
            .unwrap_or_else(|| window.geometry().size);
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
                world::comp::geometry::window_output(&space.state, &window).map(|o| o.name())
            });
        let geometry = if placement.constrained() {
            saved.map(|g| json!({"x":g.x,"y":g.y,"w":g.w,"h":g.h}))
        } else {
            let (location, size) = window.fullscreen().map_or((location, size), |restore| {
                (restore.restore_loc, restore.restore_size)
            });
            (size.w > 0 && size.h > 0)
                .then(|| json!({"x":location.x,"y":location.y,"w":size.w,"h":size.h}))
        };
        let (kind, slot) = match placement {
            world::comp::Placement::Floating => ("floating", None),
            world::comp::Placement::Maximized { .. } => ("maximized", None),
            world::comp::Placement::Tiled { slot, .. } => ("tiled", Some(slot.name())),
        };
        let mut row = json!({"keep_above":record.keep_above(),"all_workspaces":record.all_workspaces(),"app_id":app_id,"workspace":record.workspace(),"placement":kind,"slot":slot,"float_geometry":geometry,"output":output});
        // Only a choice made on this window. The per-app memory has its own
        // preference and the rules theirs, so an unchanged window writes nothing.
        // It is saved even when viud draws no title bar here: server-side title
        // bars may only be switched off for now, and the choice must outlive that.
        if let Some(show) = decor::title_bar::choices(&window).person {
            row["title_bar"] = json!(show);
        }
        rows.push(row);
    }
    Value::Object(apps)
}

pub fn read() -> Value {
    read_places(model::environment::preference::base::read_field(WINDOWS))
}

fn read_places(field: Option<Value>) -> Value {
    let mut saved = field.filter(Value::is_object).unwrap_or_else(|| json!({}));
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
        WINDOWS.into(),
        value,
    )]))
}

#[cfg(test)]
mod tests {
    use super::{drop_titles, just_saved, merge, read_places, wipes};
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn snapshot_keeps_closed_apps_and_dates_only_open_windows() {
        let saved = json!({
            "prefs": [{"workspace": 2, "saved_at": 7, "open_at_shutdown": true}, {"workspace": 3, "saved_at": 7}],
            "term": [{"workspace": 4, "saved_at": 8}]
        });
        let now = json!({"term": [{"workspace": 1}, {"workspace": 2}]});
        let (places, kept) = merge(now, saved.clone(), 10);
        assert_eq!(
            places["prefs"],
            json!([{"workspace": 2, "saved_at": 7}, {"workspace": 3, "saved_at": 7}])
        );
        assert_eq!(kept, 1);
        assert_eq!(
            places["term"],
            json!([{"workspace": 1, "saved_at": 10, "open_at_shutdown": true}, {"workspace": 2, "saved_at": 10, "open_at_shutdown": true}])
        );
    }

    #[test]
    fn snapshot_replaces_all_three_saved_windows_with_one() {
        let saved = json!({"term": [{"workspace": 1}, {"workspace": 2}, {"workspace": 3}]});
        let (places, kept) = merge(json!({"term": [{"workspace": 4}]}), saved, 10);
        assert_eq!(
            places["term"],
            json!([{"workspace": 4, "saved_at": 10, "open_at_shutdown": true}])
        );
        assert_eq!(kept, 0);
    }

    #[test]
    fn snapshot_reserves_space_for_open_apps_then_keeps_the_newest() {
        let mut now = json!({});
        for i in 0..60 {
            now[format!("open{i}")] = json!([{}]);
        }
        let mut saved = json!({"legacy": [{"workspace": 1}]});
        for (i, stamp) in [8, 2, 5, 9, 1, 7, 4, 6, 3].into_iter().enumerate() {
            saved[format!("closed{i}")] = json!([{"saved_at": stamp}]);
        }
        // Even a clock that has gone backwards cannot evict an open app.
        let (places, kept) = merge(now, saved.clone(), 0);
        assert_eq!(places.as_object().unwrap().len(), 64);
        assert_eq!(kept, 4);
        for i in 0..60 {
            assert_eq!(
                places[format!("open{i}")],
                json!([{"saved_at": 0, "open_at_shutdown": true}])
            );
        }
        for i in [0, 3, 5, 7] {
            let id = format!("closed{i}");
            assert_eq!(places[&id], saved[&id]);
        }
    }

    #[test]
    fn snapshot_keeps_old_places_without_their_titles() {
        let field = json!({"prefs": [{"workspace": 2, "title": "private"}]});
        let saved = read_places(Some(field));
        let (places, _) = merge(json!({"term": [{}]}), saved, 10);
        assert_eq!(places["prefs"], json!([{"workspace": 2}]));
    }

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
