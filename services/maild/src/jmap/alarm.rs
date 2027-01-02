// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

//! The Alarm token is a push watermark. Read the document even on a token hit.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use anyhow::Result;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use datetime::{DateTime, SecondsFormat, Utc};
use davproto::ical::{self, WrittenTime, Zones};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::types::JmapMethodError;
use crate::calendar_alarm::{Ringing, acknowledge};
use crate::db::{Db, calendar, calendar::alarm, changelog};

const PAGE: usize = 200;
const READ_TIME: Duration = Duration::from_secs(2);

#[cfg(test)]
mod tests;

fn invalid(message: &str) -> JmapMethodError {
    JmapMethodError {
        error_type: "invalidArguments".into(),
        description: Some(message.into()),
    }
}

// A UUID, a fingerprint of the document key and occurrence, and the original
// written date. No client-supplied clock or alarm key is ever used in an edit.
fn id(item: Uuid, occurrence: Option<&str>, key: &str) -> String {
    let date = occurrence.unwrap_or_default();
    let hash = blake3::hash(format!("{key}/{date}").as_bytes());
    let mut bytes = item.as_bytes().to_vec();
    bytes.extend_from_slice(&hash.as_bytes()[..12]);
    bytes.extend_from_slice(date.as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

fn decode(value: &str) -> Option<(Uuid, Option<String>)> {
    if value.len() > 64 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(value).ok()?;
    let item = Uuid::from_slice(bytes.get(..16)?).ok()?;
    let date = std::str::from_utf8(bytes.get(28..)?).ok()?;
    if date.is_empty() {
        return Some((item, None));
    }
    let local = date.strip_suffix('Z').unwrap_or(date);
    let written = if date.len() == 10 {
        json!({"date":date})
    } else {
        json!({"local":local})
    };
    (WrittenTime::from_json(&written)?.key() == local).then(|| (item, Some(date.to_owned())))
}

fn value(
    key: &str,
    item: Uuid,
    model: &Value,
    detached: bool,
    ring: &Ringing,
    zones: &Zones,
    zone: Option<&str>,
    limited: bool,
) -> Result<Value> {
    let original = ring.occurrence.as_deref();
    let patch = &model["changes"][original.unwrap_or_default()]["patch"];
    let field = |name: &str| {
        if detached {
            &patch[name]
        } else {
            patch.get(name).unwrap_or(&model[name])
        }
    };
    let written = |time: &WrittenTime| {
        let mut result = time.json();
        super::item::use_calendar_zone(&mut result, zone);
        result
    };
    let end = ring
        .start
        .as_ref()
        .and_then(|start| zones.local_at(ring.end?.div_euclid(1000), start));
    let utc = |ms: i64| {
        DateTime::<Utc>::from_timestamp_millis(ms)
            .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true))
            .ok_or_else(|| anyhow::anyhow!("alarm time outside UTC range"))
    };
    // A date belongs to no moment, so it has none to convert.
    let at = match &ring.start {
        None | Some(WrittenTime::Date(_)) => None,
        Some(_) => ring.instant.map(utc).transpose()?,
    };
    let mut result = json!({
        "id":key, "itemId":item.to_string(),
        "occurrence":original, "kind":model["kind"],
        "title":field("title").as_str().unwrap_or_default(), "place":field("place"),
        "text":ring.text, "due":utc(ring.due)?, "at":at,
        "start":ring.start.as_ref().map(written), "end":end.as_ref().map(written)
    });
    if limited {
        result["limited"] = json!(true);
    }
    Ok(result)
}

struct Row {
    due: i64,
    key: String,
    value: Value,
}

/// What rings of one item, latest first. `None` when the time ran out.
fn read(
    doc: &alarm::Document,
    now: i64,
    deadline: Instant,
    wanted: Option<&BTreeSet<String>>,
) -> Result<Option<Vec<Row>>> {
    let raw = doc.raw()?;
    let zone = doc.zone.as_deref();
    let found = doc.alarms(&raw, now, deadline)?;
    if found.timed_out {
        return Ok(None);
    }
    if found.ringing.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let item = doc.id.parse()?;
    let (model, detached) = super::calendar::stored_event_item(&raw, zone)?;
    let zones = Zones::from_ics(&raw, zone)?;
    found
        .ringing
        .iter()
        .map(|ring| (id(item, ring.occurrence.as_deref(), &ring.alarm), ring))
        .filter(|(key, _)| wanted.is_none_or(|ids| ids.contains(key)))
        .take(super::MAX_OBJECTS_PER_CALL)
        .map(|(key, ring)| {
            let value = value(
                &key,
                item,
                &model,
                detached,
                ring,
                &zones,
                zone,
                found.limited,
            )?;
            Ok(Row {
                due: ring.due,
                key,
                value,
            })
        })
        .collect::<Result<_>>()
        .map(Some)
}

pub(super) async fn get(db: &Db, account: i32, args: Value) -> Result<Value> {
    get_within(db, account, args, READ_TIME).await
}

async fn get_within(db: &Db, account: i32, args: Value, total: Duration) -> Result<Value> {
    let mut wanted = if args["ids"].is_null() {
        None
    } else {
        let ids = args["ids"]
            .as_array()
            .ok_or_else(|| invalid("ids must be an array or null"))?;
        if ids.len() > super::MAX_OBJECTS_PER_CALL {
            return Err(invalid("too many ids").into());
        }
        Some(
            ids.iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| invalid("ids must be strings"))
                })
                .collect::<Result<BTreeSet<_>, _>>()?,
        )
    };
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || -> Result<Value> {
        let items = wanted.as_ref().map(|ids| {
            json!(
                ids.iter()
                    .filter_map(|key| decode(key).map(|(id, _)| id.to_string()))
                    .collect::<BTreeSet<_>>()
            )
            .to_string()
        });
        let lock = || conn.lock().map_err(|e| anyhow::anyhow!("{e}"));
        let now = Utc::now().timestamp_millis();
        let (state, items) = {
            let guard = lock()?;
            let state = changelog::current_state_conn(&guard, account, "Alarm")?;
            if !alarm::ready(&guard, account)? {
                calendar::refresh(conn.clone(), account);
                return Ok(json!({"accountId":account.to_string(),"state":state,
                    "pending":true,"list":[],"notFound":[],"more":false}));
            }
            (
                state,
                alarm::candidates(&guard, account, now, items.as_deref())?,
            )
        };
        let mut rows: Vec<Row> = Vec::new();
        let mut pending = false;
        let mut more = false;
        let clock = Instant::now();
        for item in items {
            if clock.elapsed() >= total {
                pending = true;
                break;
            }
            let doc = {
                let db = lock()?;
                alarm::Document::read(&db, account, &item)?
            };
            let Some(doc) = doc else { continue };
            let deadline = Instant::now() + Duration::from_millis(100);
            let found = match read(&doc, now, deadline, wanted.as_ref()) {
                Ok(Some(found)) => found,
                Ok(None) => {
                    pending = true;
                    continue;
                }
                // One broken item must not hide the others.
                Err(error) => {
                    tracing::warn!(%error, %item, "cannot read calendar alarms");
                    continue;
                }
            };
            for row in found {
                let at = rows.partition_point(|old| old.due >= row.due);
                if let Some(ids) = &mut wanted {
                    ids.remove(&row.key);
                } else if rows.len() == PAGE {
                    more = true;
                    if at == PAGE {
                        break;
                    }
                    rows.pop();
                }
                rows.insert(at, row);
            }
        }
        let list: Vec<_> = rows.into_iter().map(|row| row.value).collect();
        // What was not looked at is not missing.
        if pending {
            wanted = None;
        }
        Ok(
            json!({"accountId":account.to_string(),"state":state,"list":list,
            "notFound":wanted.unwrap_or_default(),"more":more,"pending":pending}),
        )
    })
    .await?
}

enum Mark {
    Updated,
    Silent,
}

type Marks = BTreeMap<String, Mark>;

/// Marks the alarms in the text. `None` when it stays as it is.
fn mark(
    doc: &alarm::Document,
    raw: &str,
    item: Uuid,
    ids: &[String],
) -> Result<(Marks, Option<String>)> {
    let zone = doc.zone.as_deref();
    let deadline = Instant::now() + READ_TIME;
    let in_time = || {
        anyhow::ensure!(Instant::now() < deadline, "no time left, try again");
        Ok(())
    };
    let now = Utc::now().timestamp_millis();
    let found = doc.alarms(raw, now, deadline)?;
    anyhow::ensure!(!found.timed_out, "calendar expansion timed out, try again");
    let mut results = Marks::new();
    let mut keys = BTreeMap::new();
    let mut remaining: BTreeSet<_> = ids.iter().cloned().collect();
    for ring in &found.ringing {
        let request = id(item, ring.occurrence.as_deref(), &ring.alarm);
        if remaining.remove(&request) {
            // The latest due comes first. One mark covers earlier dates too.
            keys.entry(&ring.alarm).or_insert(ring.due);
            results.insert(request, Mark::Updated);
            if remaining.is_empty() {
                break;
            }
        }
    }
    if !remaining.is_empty() {
        let written = ical::alarms(raw, zone)?;
        for request in remaining {
            in_time()?;
            if let Some((_, original)) = decode(&request)
                && let Some(alarm) = written
                    .iter()
                    .find(|a| id(item, original.as_deref(), &a.key) == request)
            {
                let mark = if alarm.acknowledged.is_some() {
                    Mark::Updated
                } else {
                    Mark::Silent
                };
                results.insert(request, mark);
            }
        }
    }
    let mut patched = raw.to_owned();
    for (key, due) in keys {
        in_time()?;
        patched = acknowledge(&patched, zone, key, due, now)?
            .ok_or_else(|| anyhow::anyhow!("alarm disappeared during edit"))?;
    }
    ical::check_size(patched.len())?;
    Ok((results, (patched != raw).then_some(patched)))
}

/// Works the marks out without the database, and writes them only into the
/// text they were made for.
async fn mark_item(db: &Db, account: i32, item: Uuid, ids: &[String]) -> Result<Option<Marks>> {
    for _ in 0..3 {
        let conn = db.conn.clone();
        let wanted = ids.to_vec();
        let made = tokio::task::spawn_blocking(move || -> Result<_> {
            let doc = {
                let db = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
                alarm::Document::read(&db, account, &item.to_string())?
            };
            let Some(doc) = doc else { return Ok(None) };
            let raw = doc.raw()?;
            let (marks, patched) = mark(&doc, &raw, item, &wanted)?;
            Ok(Some((raw, marks, patched)))
        })
        .await??;
        let Some((raw, marks, patched)) = made else {
            return Ok(None);
        };
        let Some(patched) = patched else {
            return Ok(Some(marks));
        };
        let saved = calendar::edit_event(
            &db.conn,
            account,
            item,
            None,
            move |event, _| {
                let same = ical::raw_ical(&event.data)? == Some(raw.as_str());
                if same {
                    event.data[ical::RAW_ICAL_KEY] = Value::String(patched);
                }
                Ok((same, same))
            },
            true,
        )
        .await?;
        match saved {
            None => return Ok(None),
            Some(true) => return Ok(Some(marks)),
            Some(false) => {}
        }
    }
    anyhow::bail!("the item keeps changing, try again")
}

pub(super) async fn set(db: &Db, account: i32, args: Value) -> Result<Value> {
    let old = changelog::current_state(&db.conn, account, "Alarm").await?;
    if !args["ifInState"].is_null() && args["ifInState"] != old {
        return Err(JmapMethodError {
            error_type: "stateMismatch".into(),
            description: None,
        }
        .into());
    }
    let mut reply = json!({"accountId":account.to_string(),"oldState":old,
        "created":null,"destroyed":null,"updated":null,
        "notCreated":null,"notDestroyed":null,"notUpdated":null});
    let size = |key: &str| match &args[key] {
        Value::Object(rows) => rows.len(),
        Value::Array(rows) => rows.len(),
        _ => 0,
    };
    if size("create") + size("update") + size("destroy") > super::MAX_OBJECTS_PER_CALL {
        return Err(invalid("too many changes").into());
    }
    let hint = json!({"type":"forbidden","description":"Edit alarms on the calendar item with CalendarEvent/set"});
    if let Some(creates) = args["create"].as_object() {
        for key in creates.keys() {
            reply["notCreated"][key] = hint.clone();
        }
    }
    if let Some(destroys) = args["destroy"].as_array() {
        for key in destroys.iter().filter_map(Value::as_str) {
            reply["notDestroyed"][key] = hint.clone();
        }
    }
    let mut items: BTreeMap<Uuid, Vec<String>> = BTreeMap::new();
    let mut failures = Map::new();
    if let Some(updates) = args["update"].as_object() {
        for (key, patch) in updates {
            if *patch != json!({"acknowledged":true}) {
                failures.insert(
                    key.clone(),
                    json!({"type":"invalidProperties","properties":["acknowledged"]}),
                );
            } else if let Some((item, _)) = decode(key) {
                items.entry(item).or_default().push(key.clone());
            } else {
                failures.insert(key.clone(), json!({"type":"notFound"}));
            }
        }
    }
    for (item, ids) in items {
        let result = mark_item(db, account, item, &ids).await;
        for key in ids {
            match result
                .as_ref()
                .map(|r| r.as_ref().and_then(|m| m.get(&key)))
            {
                Ok(Some(Mark::Updated)) => reply["updated"][&key] = Value::Null,
                Ok(Some(Mark::Silent)) => {
                    failures.insert(
                        key,
                        json!({"type":"invalidProperties","description":"This alarm is not ringing"}),
                    );
                }
                Ok(None) => {
                    failures.insert(key, json!({"type":"notFound"}));
                }
                Err(error) => {
                    tracing::warn!(%error, "cannot acknowledge calendar alarm");
                    failures.insert(key, json!({"type":"serverFail"}));
                }
            }
        }
    }
    if !failures.is_empty() {
        reply["notUpdated"] = Value::Object(failures);
    }
    reply["newState"] = json!(changelog::current_state(&db.conn, account, "Alarm").await?);
    Ok(reply)
}

#[cfg(all(test, not(debug_assertions)))]
pub(super) async fn release_proof(db: &Db) {
    let count: i64 = db
        .conn
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM calendar_alarm", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 2_000);
    let mut reads = Vec::new();
    let mut writes = [Vec::new(), Vec::new()];
    for _ in 0..25 {
        let clock = Instant::now();
        let page = get(db, 1, json!({"ids":null})).await.unwrap();
        reads.push(clock.elapsed());
        assert_eq!(page["list"].as_array().unwrap().len(), PAGE);
        assert_eq!(page["more"], false);
        // Two weekly series with identical recurrence and index work.
        for (times, item) in writes.iter_mut().zip([2_001, 1_001]) {
            let clock = Instant::now();
            assert!(
                calendar::update_event(&db.conn, 1, Uuid::from_u128(item), None, |event, _| {
                    let raw = event.document()?;
                    let (from, to) = if raw.contains("SUMMARY:Event") {
                        ("SUMMARY:Event", "SUMMARY:Edited")
                    } else {
                        ("SUMMARY:Edited", "SUMMARY:Event")
                    };
                    event.data[ical::RAW_ICAL_KEY] = json!(raw.replace(from, to));
                    Ok(())
                })
                .await
                .unwrap()
            );
            times.push(clock.elapsed());
        }
    }
    reads.sort_unstable();
    for times in &mut writes {
        times.sort_unstable();
    }
    let extra = writes[1][12].saturating_sub(writes[0][12]);
    println!(
        "ALARM items=10000 alarms=2000 get={:?} p95={:?} write_extra={extra:?}",
        reads[12], reads[23]
    );
    assert!(extra < Duration::from_millis(5));
    assert!(reads[12] < Duration::from_millis(50));
}
