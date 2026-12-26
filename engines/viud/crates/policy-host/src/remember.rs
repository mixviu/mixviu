// SPDX-License-Identifier: MIT OR Apache-2.0
//! Window places for session startup, updated on snapshots and ordinary closes.
use dispatcher::wire::trait_::wire_trait::WireTrait;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};
use world::state::Loop;

const MAX_APPS: usize = 64;
const MAX_WINDOWS: usize = 8;

/// Whether we wrote the places, and how many apps we kept without a window.
pub fn snapshot(lp: &Loop) -> Result<(bool, usize), String> {
    let now = capture(lp);
    let saved = read();
    if wipes(&now, &saved) {
        return Ok((false, saved.as_object().unwrap().len()));
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (places, kept) = merge(now, saved, stamp);
    store(places)?;
    Ok((true, kept))
}

/// Replace whole lists for open apps. All rows of an app share a stamp, so
/// the first row dates the list. Unstamped lists predate any stamped list.
fn merge(now: Value, saved: Value, stamp: u64) -> (Value, usize) {
    let (Value::Object(mut apps), Value::Object(saved)) = (now, saved) else {
        unreachable!("capture and read return objects");
    };
    for row in apps.values_mut().filter_map(Value::as_array_mut).flatten() {
        row["saved_at"] = json!(stamp);
    }
    let mut closed: Vec<_> = saved
        .into_iter()
        .filter(|(id, _)| !apps.contains_key(id))
        .collect();
    closed.sort_by_key(|(_, rows)| std::cmp::Reverse(rows[0]["saved_at"].as_u64()));
    closed.truncate(MAX_APPS.saturating_sub(apps.len()));
    let kept = closed.len();
    apps.extend(closed);
    (Value::Object(apps), kept)
}

/// The apps unit asks for a snapshot before closing its windows. A second
/// save during shutdown could shorten the list for a partly closed app.
pub fn at_shutdown(lp: &Loop) -> Result<(), String> {
    if just_saved(lp.inner.comp.places_saved.map(|at| at.elapsed())) {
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

fn remove_open_apps(rows: &mut Vec<Value>, open: &HashSet<String>) {
    rows.retain(|row| !open.contains(row["app_id"].as_str().unwrap()));
}

fn close_update(saved: Value, closed: Vec<Value>, stamp: u64) -> Option<Value> {
    let mut apps = Map::new();
    for row in closed {
        let app_id = row["app_id"].as_str().unwrap();
        let rows = apps
            .entry(app_id.to_owned())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .unwrap();
        if rows.len() < MAX_WINDOWS {
            rows.push(row);
        }
    }
    apps.retain(|id, rows| {
        let mut prior = saved[id].clone();
        for row in prior.as_array_mut().into_iter().flatten() {
            if let Some(row) = row.as_object_mut() {
                row.remove("saved_at");
            }
        }
        *rows != prior
    });
    if apps.is_empty() {
        return None;
    }
    let now = Value::Object(apps.into_iter().take(MAX_APPS).collect());
    Some(merge(now, saved, stamp).0)
}

pub fn closed(lp: &mut Loop) {
    let comp = &mut lp.inner.comp;
    let mut rows = std::mem::take(&mut comp.closed_places);
    if rows.is_empty() || just_saved(comp.places_saved.map(|at| at.elapsed())) {
        return;
    }
    let open = comp
        .registry
        .windows()
        .filter_map(world::comp::ordinary_app)
        .collect();
    remove_open_apps(&mut rows, &open);
    if rows.is_empty() {
        return;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if let Some(places) = close_update(read(), rows, stamp)
        && let Err(error) = store(places)
    {
        model::warn!("window places at close: {error}");
    }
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
        if rows.len() >= MAX_WINDOWS {
            continue;
        }
        let Some(space) = world::comp::live_window_space(comp, spaces.iter().copied(), &window)
        else {
            continue;
        };
        rows.push(world::comp::place_row(
            comp,
            record,
            &window,
            space,
            window.geometry().size,
            &app_id,
        ));
    }
    Value::Object(apps)
}

pub fn read() -> Value {
    read_places(model::environment::preference::base::read_field(
        "remembered_windows",
    ))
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
        "remembered_windows".into(),
        value,
    )]))
}

#[cfg(test)]
mod tests {
    use super::{
        close_update, drop_titles, just_saved, merge, read_places, remove_open_apps, wipes,
    };
    use serde_json::{Value, json};
    use std::time::Duration;

    fn term_at(workspace: u32) -> Value {
        json!({"app_id": "term", "workspace": workspace})
    }

    #[test]
    fn close_updates_only_the_closing_app() {
        let old = json!({
            "term": [{"app_id": "term", "workspace": 1, "saved_at": 7}],
            "other": [{"workspace": 2, "saved_at": 6}]
        });
        let places = close_update(old.clone(), vec![term_at(3)], 10).unwrap();
        assert_eq!(
            places["term"],
            json!([{"app_id": "term", "workspace": 3, "saved_at": 10}])
        );
        assert_eq!(places["other"], old["other"]);
    }

    #[test]
    fn close_skips_an_app_with_another_window() {
        let mut closed = vec![term_at(3)];
        remove_open_apps(&mut closed, &["term".to_owned()].into_iter().collect());
        assert!(close_update(json!({}), closed, 10).is_none());
    }

    #[test]
    fn close_replaces_the_list_with_only_this_pass() {
        let saved = json!({"term": [term_at(1), term_at(2), term_at(3)]});
        let places = close_update(saved.clone(), vec![term_at(6)], 10).unwrap();
        assert_eq!(
            places["term"],
            json!([{"app_id": "term", "workspace": 6, "saved_at": 10}])
        );

        let places = close_update(saved, vec![term_at(5), term_at(6)], 10).unwrap();
        assert_eq!(
            places["term"],
            json!([
                {"app_id": "term", "workspace": 5, "saved_at": 10},
                {"app_id": "term", "workspace": 6, "saved_at": 10}
            ])
        );
    }

    #[test]
    fn close_skips_unchanged_rows_even_with_an_old_stamp() {
        let saved = json!({"term": [{"app_id": "term", "workspace": 1, "saved_at": 7}]});
        assert!(close_update(saved, vec![term_at(1)], 10).is_none());
    }

    #[test]
    fn close_evicts_the_oldest_app_at_capacity() {
        let mut saved = json!({});
        for stamp in 0..64 {
            saved[format!("saved{stamp}")] = json!([{"saved_at": stamp}]);
        }
        let places = close_update(saved, vec![term_at(1)], 64).unwrap();
        assert_eq!(places.as_object().unwrap().len(), 64);
        assert!(places.get("saved0").is_none());
        assert_eq!(places["saved1"][0]["saved_at"], 1);
        assert_eq!(places["term"][0]["saved_at"], 64);
    }

    #[test]
    fn snapshot_keeps_closed_apps_and_dates_only_open_windows() {
        let saved = json!({
            "prefs": [{"workspace": 2, "saved_at": 7}, {"workspace": 3, "saved_at": 7}],
            "term": [{"workspace": 4, "saved_at": 8}]
        });
        let now = json!({"term": [{"workspace": 1}, {"workspace": 2}]});
        let (places, kept) = merge(now, saved.clone(), 10);
        assert_eq!(places["prefs"], saved["prefs"]);
        assert_eq!(kept, 1);
        assert_eq!(
            places["term"],
            json!([{"workspace": 1, "saved_at": 10}, {"workspace": 2, "saved_at": 10}])
        );
    }

    #[test]
    fn snapshot_replaces_all_three_saved_windows_with_one() {
        let saved = json!({"term": [{"workspace": 1}, {"workspace": 2}, {"workspace": 3}]});
        let (places, kept) = merge(json!({"term": [{"workspace": 4}]}), saved, 10);
        assert_eq!(places["term"], json!([{"workspace": 4, "saved_at": 10}]));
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
            assert_eq!(places[format!("open{i}")], json!([{"saved_at": 0}]));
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
