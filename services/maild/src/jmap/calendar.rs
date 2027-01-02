// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Calendar and CalendarEvent methods of the MixViu PIM capability.

use anyhow::Result;
use davproto::ical;
use uuid::Uuid;

use super::invitation::answer;
use super::types::*;
use crate::db::{self, Db};

#[cfg(test)]
#[path = "calendar_compat_tests.rs"]
mod compat_tests;

fn event_date(value: Option<&serde_json::Value>) -> Option<datetime::DateTime<datetime::Utc>> {
    // Dates are optional index metadata; preserve the supplied JSCalendar data
    // even when a blank, local or malformed date cannot populate that index.
    value.and_then(|v| v.as_str()).and_then(|s| s.parse().ok())
}

#[cfg(test)]
#[test]
fn calendar_date_fields_preserve_relaxed_parse() {
    for text in [
        "2024-1-5T9:5:0UTC",
        " 2024-01-05 09:05:00 +0000 ",
        "2024-01-05t09:05:00z",
    ] {
        let value = serde_json::json!(text);
        assert_eq!(event_date(Some(&value)).unwrap().timestamp(), 1_704_445_500);
    }
    assert!(event_date(None).is_none());
    assert!(event_date(Some(&serde_json::Value::Null)).is_none());
}

/// Calendar/get
pub async fn get(db: &Db, account_id: i32, args: serde_json::Value) -> Result<serde_json::Value> {
    let acct = account_id.to_string();
    let ids: Option<Vec<String>> = args
        .get("ids")
        .and_then(|v| serde_json::from_value(v.clone()).ok());

    let calendars = if let Some(ids) = ids {
        let uuids: Vec<Uuid> = ids.iter().filter_map(|s| s.parse().ok()).collect();
        db::calendar::get_by_ids(&db.conn, account_id, &uuids).await?
    } else {
        db::calendar::get_all(&db.conn, account_id).await?
    };

    let state = db::changelog::current_state(&db.conn, account_id, "Calendar").await?;
    let resp = GetResponse {
        account_id: acct,
        state,
        list: calendars,
        not_found: vec![],
    };
    Ok(serde_json::to_value(resp)?)
}

/// Calendar/query
pub async fn query(
    db: &Db,
    account_id: i32,
    _args: serde_json::Value,
) -> Result<serde_json::Value> {
    let acct = account_id.to_string();
    let ids = db::calendar::query_calendar_ids(&db.conn, account_id).await?;
    let state = db::changelog::current_state(&db.conn, account_id, "Calendar").await?;
    let total = ids.len() as u64;
    let resp = QueryResponse {
        account_id: acct,
        query_state: state,
        can_calculate_changes: false,
        position: 0,
        ids: ids.into_iter().map(|u| u.to_string()).collect(),
        total,
    };
    Ok(serde_json::to_value(resp)?)
}

/// Calendar/set
pub async fn set(db: &Db, account_id: i32, args: serde_json::Value) -> Result<serde_json::Value> {
    let acct = account_id.to_string();
    let old_state = db::changelog::current_state(&db.conn, account_id, "Calendar").await?;

    let mut created_map = std::collections::HashMap::new();
    let mut updated_map = std::collections::HashMap::new();
    let mut destroyed_list = Vec::new();
    let mut not_created = std::collections::HashMap::new();
    let mut not_updated = std::collections::HashMap::new();

    if let Some(create) = args.get("create").and_then(|v| v.as_object()) {
        for (client_id, obj) in create {
            if let Err(error) = validate_calendar_zone(obj) {
                not_created.insert(client_id.clone(), error);
                continue;
            }
            let name = obj
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Untitled");
            let color = obj.get("color").and_then(|v| v.as_str());
            let description = obj.get("description").and_then(|v| v.as_str());
            let timezone = obj.get("timezone").and_then(|v| v.as_str());
            let allowed_kinds = if let Some(kinds) = obj.get("allowedKinds") {
                kinds
                    .as_array()
                    .and_then(|values| {
                        values
                            .iter()
                            .map(|value| value.as_str())
                            .collect::<Option<Vec<_>>>()
                    })
                    .ok_or_else(|| anyhow::anyhow!("expected an array of calendar kinds"))?
            } else {
                vec!["event"]
            };

            match db::calendar::create_calendar(
                &db.conn,
                account_id,
                name,
                color,
                description,
                timezone,
                &allowed_kinds,
            )
            .await
            {
                Ok(id) => {
                    db::changelog::record(&db.conn, account_id, "Calendar", id, "created").await?;
                    created_map.insert(
                        client_id.clone(),
                        serde_json::json!({ "id": id.to_string() }),
                    );
                }
                Err(e) => tracing::warn!(error = %e, "Calendar create failed"),
            }
        }
    }

    if let Some(update) = args.get("update").and_then(|v| v.as_object()) {
        for (id_str, patch) in update {
            if let Err(error) = validate_calendar_zone(patch) {
                not_updated.insert(id_str.clone(), error);
                continue;
            }
            let Ok(id) = id_str.parse::<Uuid>() else {
                continue;
            };
            if db::calendar::update_calendar(&db.conn, account_id, id, patch).await? {
                updated_map.insert(id_str.clone(), serde_json::Value::Null);
            }
        }
    }

    if let Some(destroy) = args.get("destroy").and_then(|v| v.as_array()) {
        for id_val in destroy {
            let Some(id_str) = id_val.as_str() else {
                continue;
            };
            let Ok(id) = id_str.parse::<Uuid>() else {
                continue;
            };
            if db::calendar::delete_calendar(&db.conn, account_id, id).await? {
                destroyed_list.push(id_str.to_string());
            }
        }
    }

    let new_state = db::changelog::current_state(&db.conn, account_id, "Calendar").await?;
    let resp = SetResponse {
        account_id: acct,
        old_state,
        new_state,
        created: if created_map.is_empty() {
            None
        } else {
            Some(created_map)
        },
        updated: if updated_map.is_empty() {
            None
        } else {
            Some(updated_map)
        },
        destroyed: if destroyed_list.is_empty() {
            None
        } else {
            Some(destroyed_list)
        },
        not_created: (!not_created.is_empty()).then_some(not_created),
        not_updated: (!not_updated.is_empty()).then_some(not_updated),
        not_destroyed: None,
    };
    Ok(serde_json::to_value(resp)?)
}

fn validate_calendar_zone(object: &serde_json::Value) -> std::result::Result<(), SetError> {
    if let Some(zone) = object.get("timezone")
        && !zone.is_null()
        && !zone.as_str().is_some_and(ical::known_zone)
    {
        return Err(SetError {
            error_type: "invalidProperties".into(),
            description: Some("timezone must be a known calendar zone or null".into()),
            ..Default::default()
        });
    }
    Ok(())
}

/// Calendar/changes
pub async fn changes(
    db: &Db,
    account_id: i32,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    let acct = account_id.to_string();
    let since_state = args
        .get("sinceState")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let max = args
        .get("maxChanges")
        .and_then(|v| v.as_i64())
        .unwrap_or(500);
    let result =
        db::changelog::changes_since(&db.conn, account_id, "Calendar", since_state, max).await?;
    let resp = ChangesResponse {
        account_id: acct,
        old_state: since_state.to_string(),
        new_state: result.new_state,
        has_more_changes: result.has_more_changes,
        created: result.created,
        updated: result.updated,
        destroyed: result.destroyed,
        updated_properties: None,
    };
    Ok(serde_json::to_value(resp)?)
}

/// CalendarEvent/get
pub async fn event_get(
    db: &Db,
    account_id: i32,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    let acct = account_id.to_string();
    let ids = args
        .get("ids")
        .filter(|ids| !ids.is_null())
        .map(|ids| {
            let ids = ids.as_array().ok_or_else(|| JmapMethodError {
                error_type: "invalidArguments".into(),
                description: Some("ids must be a list".into()),
            })?;
            if ids.len() > super::MAX_OBJECTS_PER_CALL {
                return Err(JmapMethodError {
                    error_type: "requestTooLarge".into(),
                    description: Some(format!(
                        "ids is limited to {} entries",
                        super::MAX_OBJECTS_PER_CALL
                    )),
                });
            }
            Ok(ids)
        })
        .transpose()?;

    let uuids = ids.map(|ids| {
        ids.iter()
            .filter_map(|id| id.as_str()?.parse::<Uuid>().ok())
            .collect::<Vec<_>>()
    });
    let (events, has_more, histories) =
        db::calendar::get_readable_events(&db.conn, account_id, uuids.as_deref()).await?;

    let state = db::changelog::current_state(&db.conn, account_id, "CalendarEvent").await?;
    let calendars = db::calendar::get_all(&db.conn, account_id).await?;
    let account_zone = super::account_settings::read_zone(db, account_id).await?;
    let zones: std::collections::HashMap<_, _> = calendars
        .into_iter()
        .map(|calendar| {
            let zone = calendar.timezone.or_else(|| account_zone.clone());
            (calendar.id, zone)
        })
        .collect();
    let statuses = db::calendar::recurrence_statuses(
        &db.conn,
        account_id,
        events.iter().map(|event| event.id.clone()).collect(),
    )
    .await?;
    // Only an event with an organiser needs to know who the account is.
    let (events, organised) = tokio::task::spawn_blocking(move || {
        let organised = events.iter().any(|event| {
            event.document().is_ok_and(|raw| {
                raw.lines().any(|line| {
                    line.get(..9)
                        .is_some_and(|name| name.eq_ignore_ascii_case("ORGANIZER"))
                })
            })
        });
        (events, organised)
    })
    .await?;
    let addresses = if organised {
        super::invitation::account_addresses(db, account_id).await?
    } else {
        Vec::new()
    };
    // Reading up to a page of calendar documents is no work for the async thread.
    let list: Vec<_> = tokio::task::spawn_blocking(move || {
        events
            .iter()
            .filter_map(|event| {
                let zone = zones.get(&event.calendar_id).and_then(Option::as_deref);
                let status = statuses.get(&event.id).map(String::as_str);
                let mut value = event_response(event, zone, status, &addresses).ok()?;
                let history = histories.get(&event.id);
                if value["kind"] == "event" {
                    value["told"] = history
                        .map(|h| {
                            // Only an answer to single dates needs a look at the document.
                            let single = !h.told.is_empty() && !h.told.contains_key("");
                            let raw = event.document().ok().filter(|_| single);
                            h.public_told(
                                &raw.map(|raw| super::invitation::main_key(&raw, zone))
                                    .unwrap_or_default(),
                            )
                        })
                        .unwrap_or_default();
                    if let Some(changes) = value["item"]["changes"].as_object_mut() {
                        for (key, change) in changes {
                            if let Some(history) = history.filter(|h| h.told.contains_key(key)) {
                                change["told"] = history.public_told(key);
                            }
                        }
                    }
                }
                Some(value)
            })
            .collect()
    })
    .await?;
    let found: std::collections::HashSet<Uuid> = list
        .iter()
        .filter_map(|event| event["id"].as_str()?.parse().ok())
        .collect();
    let not_found = ids
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .filter(|id| !id.parse::<Uuid>().is_ok_and(|id| found.contains(&id)))
        .map(str::to_owned)
        .collect();
    let resp = GetResponse {
        account_id: acct,
        state,
        list,
        not_found,
    };
    let mut response = serde_json::to_value(resp)?;
    if ids.is_none() {
        response["hasMore"] = serde_json::json!(has_more);
    }
    Ok(response)
}

fn event_response(
    event: &db::calendar::CalendarEvent,
    zone: Option<&str>,
    status: Option<&str>,
    addresses: &[String],
) -> Result<serde_json::Value> {
    let mut value = serde_json::to_value(event)?;
    if let Some(data) = value["data"].as_object_mut() {
        data.remove("@type");
    }
    let raw = event.document()?;
    let mut item = event_item(&raw, zone, status, false)?;
    if item["uid"].is_null() {
        item["uid"] = serde_json::json!(event.uid);
    }
    if item["kind"] == "event" {
        super::invitation::annotate(&mut item, &raw, zone, addresses);
        value["answer"] = item["answer"].clone();
    }
    value["kind"] = item["kind"].clone();
    value["item"] = item;
    Ok(value)
}

pub(super) fn stored_event_item(
    raw: &str,
    zone: Option<&str>,
) -> Result<(serde_json::Value, bool)> {
    ical::item_model_in(raw, zone)
        .map(|item| (item, false))
        .or_else(|_| ical::invitation::stored_item(raw, zone).map(|item| (item, true)))
}

pub(super) fn event_item(
    raw: &str,
    zone: Option<&str>,
    status: Option<&str>,
    invitation: bool,
) -> Result<serde_json::Value> {
    let model = if invitation {
        ical::invitation::item(raw, zone)
    } else {
        stored_event_item(raw, zone).map(|(item, _)| item)
    };
    let mut item = model.unwrap_or_else(
        |_| serde_json::json!({"kind": ical::read_kind(raw).unwrap_or("event"), "more": true}),
    );
    if let Some(status) = status {
        item["recurrenceStatus"] = serde_json::json!(status);
    } else {
        use crate::calendar_occurrence::{ExpansionStatus, status};
        let expansion = ical::Schedule::read(raw, zone)
            .as_ref()
            .map_or(ExpansionStatus::UnsupportedRule, status);
        item["recurrenceStatus"] = serde_json::to_value(expansion)?;
    }
    Ok(item)
}

/// CalendarEvent/query
/// The reply's `total` counts matching occurrences with a time range and matching events without one.
pub async fn event_query(
    db: &Db,
    account_id: i32,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    let acct = account_id.to_string();
    let filter = args.get("filter");
    let calendar_id = filter
        .and_then(|filter| filter.get("calendarId"))
        .map(|value| {
            value
                .as_str()
                .and_then(|id| id.parse::<Uuid>().ok())
                .ok_or_else(|| JmapMethodError {
                    error_type: "invalidArguments".into(),
                    description: Some("calendarId must be a valid calendar id".into()),
                })
        })
        .transpose()?;
    let after = event_date(filter.and_then(|f| f.get("after")));
    let before = event_date(filter.and_then(|f| f.get("before")));
    let person = filter
        .and_then(|f| f.get("person"))
        .and_then(|p| p.as_str())
        .map(str::to_owned);
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(50)
        .min(crate::calendar_occurrence::MAX_OCCURRENCES as u64) as usize;
    let filter = db::calendar::Filter {
        after: after.map(|time| time.timestamp()),
        before: before.map(|time| time.timestamp()),
        person,
        calendar: calendar_id.map(|id| id.to_string()),
    };
    let cursor = args.get("cursor").filter(|value| !value.is_null());
    let position = args.get("position").and_then(|v| v.as_u64()).unwrap_or(0);
    if cursor.is_some() && position > 0 {
        return Err(JmapMethodError {
            error_type: "invalidArguments".into(),
            description: Some(
                "Use position to skip rows or cursor to continue a page. Supply only one".into(),
            ),
        }
        .into());
    }
    let cursor = cursor
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()?;
    let page = db::calendar::query_index(&db.conn, account_id, filter, cursor, position, limit)
        .await
        .map_err(|error| {
            if error.is::<db::calendar::StaleCursor>() {
                JmapMethodError {
                    error_type: "invalidArguments".into(),
                    description: Some(error.to_string()),
                }
                .into()
            } else {
                error
            }
        })?;
    Ok(serde_json::json!({
        "accountId": acct, "queryState": page.state, "canCalculateChanges": false,
        "position": position, "ids": page.ids, "total": page.total, "cursor": page.next,
        "occurrences": page.occurrences, "indexPending": page.pending,
        "recurrenceStatuses": page.recurrence_statuses, "recurrenceLimited": page.recurrence_limited,
        "occurrenceWindow": {"after": page.after, "before": page.before}
    }))
}

/// CalendarEvent/set
pub async fn event_set(
    db: &Db,
    account_id: i32,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    event_set_inner(db, None, account_id, args).await
}

pub async fn event_set_with_mail(
    db: &Db,
    store: &std::sync::Arc<crate::mailstore::SqliteMailStore>,
    aliases: &std::sync::Arc<::props::Runtime>,
    account_id: i32,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    event_set_inner(db, Some(answer::Mail { store, aliases }), account_id, args).await
}

async fn event_set_inner(
    db: &Db,
    mail: Option<answer::Mail<'_>>,
    account_id: i32,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    let acct = account_id.to_string();
    let old_state = db::changelog::current_state(&db.conn, account_id, "CalendarEvent").await?;
    // Each entry has its own transaction. Keep checking through skipped and
    // failed entries. After the first commit our own write has advanced state,
    // so comparing again could reject a partially applied call.
    let mut expected = args["ifInState"].as_str().map(str::to_owned);

    let mut created_map = std::collections::HashMap::new();
    let mut updated_map = std::collections::HashMap::new();
    let mut destroyed_list = Vec::new();
    let mut not_created = std::collections::HashMap::new();
    let mut not_updated = std::collections::HashMap::new();

    if let Some(create) = args.get("create").and_then(|v| v.as_object()) {
        for (client_id, obj) in create {
            if answer::requested(obj) {
                match answer::set(db, mail, account_id, None, obj, expected.clone()).await? {
                    Ok(created) => {
                        expected = None;
                        created_map.insert(client_id.clone(), created);
                    }
                    Err(error) => {
                        not_created.insert(client_id.clone(), error);
                    }
                }
                continue;
            }
            davproto::validate_raw_keys(obj)?;
            if let Err(error) = check_item_size(obj) {
                not_created.insert(client_id.clone(), event_set_error(&error));
                continue;
            }
            let calendar_id = obj
                .get("calendarId")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<Uuid>().ok());
            if calendar_id.is_none() {
                let kind = obj["item"]["kind"].as_str().or_else(|| {
                    ical::raw_ical(obj)
                        .ok()
                        .flatten()
                        .and_then(|raw| ical::read_kind(raw).ok())
                });
                if !obj["calendarId"].is_null() || !matches!(kind, Some("todo" | "note")) {
                    let reason = if obj["calendarId"].is_null() {
                        "calendarId is required for events"
                    } else {
                        "calendarId must be a valid calendar ID"
                    };
                    not_created.insert(
                        client_id.clone(),
                        SetError {
                            error_type: "invalidProperties".into(),
                            description: Some(reason.into()),
                            ..Default::default()
                        },
                    );
                    continue;
                }
            }

            let uid = obj
                .get("uid")
                .or_else(|| obj.get("item").and_then(|item| item.get("uid")))
                .and_then(|v| v.as_str())
                .unwrap_or(&Uuid::new_v4().to_string())
                .to_string();
            let title = obj.get("title").and_then(|v| v.as_str());
            let start_dt = event_date(obj.get("start"));
            let end_dt = event_date(obj.get("end"));

            match db::calendar::create_event(
                &db.conn,
                account_id,
                calendar_id,
                &uid,
                obj,
                db::calendar::EventMetadata {
                    title,
                    start_dt,
                    end_dt,
                },
                expected.clone(),
            )
            .await
            {
                Ok((id, calendar)) => {
                    expected = None;
                    let mut result = serde_json::json!({ "id": id.to_string(), "uid": uid });
                    if calendar_id.is_none() {
                        result["calendarId"] = calendar.into();
                    }
                    created_map.insert(client_id.clone(), result);
                }
                Err(error) if error.is::<db::calendar::EventStateMismatch>() => {
                    return Err(state_mismatch());
                }
                Err(error) => {
                    not_created.insert(client_id.clone(), event_set_error(&error));
                }
            }
        }
    }

    if let Some(update) = args.get("update").and_then(|v| v.as_object()) {
        for (id_str, patch) in update {
            if answer::requested(patch) {
                match answer::set(db, mail, account_id, Some(id_str), patch, expected.clone())
                    .await?
                {
                    Ok(answered) => {
                        expected = None;
                        updated_map.insert(
                            id_str.clone(),
                            serde_json::json!({"sent": answered["sent"]}),
                        );
                    }
                    Err(error) => {
                        not_updated.insert(id_str.clone(), error);
                    }
                }
                continue;
            }
            davproto::validate_raw_keys(patch)?;
            if let Err(error) = check_item_size(patch) {
                not_updated.insert(id_str.clone(), event_set_error(&error));
                continue;
            }
            let Ok(id) = id_str.parse::<Uuid>() else {
                #[cfg(test)]
                {
                    use super::state_write::{Point, pause};
                    pause(Point::InvalidEventId).await;
                }
                continue;
            };
            let patch = patch.clone();
            let guard = expected.clone();
            let result =
                db::calendar::update_event(&db.conn, account_id, id, guard, move |event, zone| {
                    let start = event_date(patch.get("start"));
                    let end = event_date(patch.get("end"));
                    let raw = event.document()?;
                    let patched = if let Some(item) = patch.get("item") {
                        ical::patch_item_in(&raw, item, zone)?
                    } else {
                        let mut fields = ical::legacy_text_patch(&patch);
                        if let Some(duration) = patch.get("duration") {
                            ical::validate_duration(duration)?;
                            if end.is_none() {
                                fields["duration"] = duration.clone();
                            }
                        }
                        let raw = if fields.get("duration").is_some()
                            && ical::validate_item(&raw).is_ok()
                        {
                            ical::patch_item_in(&raw, &fields, zone)?
                        } else {
                            raw.clone()
                        };
                        let raw = ical::patch_ics_in(&raw, None, start, end, zone)?;
                        ical::patch_item_in(&raw, &fields, zone)?
                    };
                    let patched = ical::stamp_item_edit(&raw, patched, datetime::Utc::now())?;
                    let parsed = ical::parse_ics_in(&patched, zone)?;
                    for key in [
                        "title",
                        "description",
                        "locations",
                        "showWithoutTime",
                        "timeZone",
                        "duration",
                    ] {
                        if let Some(value) = patch.get(key) {
                            event.data[key] = value.clone();
                        }
                    }
                    event.title = parsed.title;
                    event.start_dt = parsed.start.map(|date| date.to_rfc3339());
                    event.end_dt = parsed.end.map(|date| date.to_rfc3339());
                    event.data[ical::RAW_ICAL_KEY] = serde_json::json!(patched);
                    Ok(())
                })
                .await;
            match result {
                Ok(true) => {
                    expected = None;
                    updated_map.insert(id_str.clone(), serde_json::Value::Null);
                }
                Ok(false) => {
                    not_updated.insert(
                        id_str.clone(),
                        SetError {
                            error_type: "notFound".to_owned(),
                            description: None,
                            ..Default::default()
                        },
                    );
                }
                Err(error) if error.is::<db::calendar::EventStateMismatch>() => {
                    return Err(state_mismatch());
                }
                Err(error) => {
                    not_updated.insert(id_str.clone(), event_set_error(&error));
                }
            }
        }
    }

    if let Some(destroy) = args.get("destroy").and_then(|v| v.as_array()) {
        for id_val in destroy {
            let Some(id_str) = id_val.as_str() else {
                continue;
            };
            let Ok(id) = id_str.parse::<Uuid>() else {
                continue;
            };
            match db::calendar::delete_event(&db.conn, account_id, id, expected.clone()).await {
                Ok(true) => {
                    expected = None;
                    destroyed_list.push(id_str.to_string());
                }
                Ok(false) => {}
                Err(error) if error.is::<db::calendar::EventStateMismatch>() => {
                    return Err(state_mismatch());
                }
                Err(error) => return Err(error),
            }
        }
    }

    let new_state = db::changelog::current_state(&db.conn, account_id, "CalendarEvent").await?;
    let resp = SetResponse {
        account_id: acct,
        old_state,
        new_state,
        created: if created_map.is_empty() {
            None
        } else {
            Some(created_map)
        },
        updated: if updated_map.is_empty() {
            None
        } else {
            Some(updated_map)
        },
        destroyed: if destroyed_list.is_empty() {
            None
        } else {
            Some(destroyed_list)
        },
        not_created: (!not_created.is_empty()).then_some(not_created),
        not_updated: (!not_updated.is_empty()).then_some(not_updated),
        not_destroyed: None,
    };
    Ok(serde_json::to_value(resp)?)
}

pub(super) fn state_mismatch() -> anyhow::Error {
    JmapMethodError {
        error_type: "stateMismatch".into(),
        description: None,
    }
    .into()
}

fn check_item_size(value: &serde_json::Value) -> Result<()> {
    ical::check_item_text(value)?;
    ical::check_size(serde_json::to_vec(value)?.len())
}

fn event_set_error(error: &anyhow::Error) -> SetError {
    if error.is::<rusqlite::Error>() {
        tracing::warn!(%error, "CalendarEvent write failed");
        return SetError {
            error_type: "serverFail".into(),
            description: None,
            ..Default::default()
        };
    }
    SetError {
        error_type: if error.is::<ical::ItemLimit>() {
            "tooLarge"
        } else {
            "invalidProperties"
        }
        .into(),
        description: Some(error.to_string()),
        ..Default::default()
    }
}

/// CalendarEvent/changes
pub async fn event_changes(
    db: &Db,
    account_id: i32,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    let acct = account_id.to_string();
    let since_state = args
        .get("sinceState")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let max = args
        .get("maxChanges")
        .and_then(|v| v.as_i64())
        .unwrap_or(500);
    let result =
        db::changelog::changes_since(&db.conn, account_id, "CalendarEvent", since_state, max)
            .await?;
    let resp = ChangesResponse {
        account_id: acct,
        old_state: since_state.to_string(),
        new_state: result.new_state,
        has_more_changes: result.has_more_changes,
        created: result.created,
        updated: result.updated,
        destroyed: result.destroyed,
        updated_properties: None,
    };
    Ok(serde_json::to_value(resp)?)
}
