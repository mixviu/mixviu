// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Calendar and event storage operations.

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use uuid::Uuid;

mod index;
pub use index::{Cursor, Filter, Page, query_index};

#[derive(Debug, Serialize)]
pub struct Calendar {
    pub id: String,
    #[serde(skip)]
    #[allow(dead_code)]
    pub account_id: i32,
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
    #[serde(rename = "isVisible")]
    pub is_visible: bool,
    #[serde(rename = "defaultAlerts", skip_serializing_if = "Option::is_none")]
    pub default_alerts: Option<serde_json::Value>,
    pub timezone: Option<String>,
    #[serde(rename = "sortOrder")]
    pub sort_order: i32,
    #[serde(rename = "allowedKinds")]
    pub allowed_kinds: Vec<&'static str>,
}

const ITEM_KINDS: [&str; 3] = ["event", "todo", "note"];

#[derive(Debug)]
pub struct KindNotAllowed;

impl std::fmt::Display for KindNotAllowed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("this calendar does not allow that item kind")
    }
}

impl std::error::Error for KindNotAllowed {}

fn kind_mask(kinds: &[&str]) -> Result<i64> {
    anyhow::ensure!(!kinds.is_empty(), "calendar must allow at least one item kind");
    kinds.iter().try_fold(0, |mask, kind| {
        let bit = ITEM_KINDS.iter().position(|candidate| candidate == kind).context("unknown calendar item kind")?;
        Ok(mask | (1 << bit))
    })
}

fn check_kind(conn: &Connection, calendar: &str, kind: &str) -> Result<()> {
    let mask: i64 = conn.query_row(
        "SELECT kinds FROM calendar_item_kind_set WHERE calendar_id = ?1", [calendar], |row| row.get(0),
    ).optional()?.unwrap_or(1);
    if mask & kind_mask(&[kind])? == 0 {
        return Err(KindNotAllowed.into());
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct CalendarEvent {
    pub id: String,
    #[serde(rename = "calendarId")]
    pub calendar_id: String,
    #[serde(skip)]
    #[allow(dead_code)]
    pub account_id: i32,
    pub uid: String,
    /// Full JSCalendar Event object
    pub data: serde_json::Value,
    pub title: Option<String>,
    #[serde(rename = "start")]
    pub start_dt: Option<String>,
    #[serde(rename = "end")]
    pub end_dt: Option<String>,
    #[serde(rename = "updated")]
    pub updated_at: Option<String>,
}

impl CalendarEvent {
    pub fn document(&self) -> Result<String> {
        davproto::ical::event_to_ics(
            &self.uid,
            self.title.as_deref(),
            self.start_dt.as_deref().and_then(|value| value.parse().ok()),
            self.end_dt.as_deref().and_then(|value| value.parse().ok()),
            self.updated_at.as_deref().and_then(|value| value.parse().ok()),
            &self.data,
        )
    }
}

fn row_to_calendar(row: &rusqlite::Row<'_>) -> rusqlite::Result<Calendar> {
    let alerts_json: Option<String> = row.get(6)?;
    let default_alerts: Option<serde_json::Value> =
        alerts_json.and_then(|s| serde_json::from_str(&s).ok());
    let mask = row.get::<_, i64>(9)?;

    Ok(Calendar {
        id: row.get(0)?,
        account_id: row.get(1)?,
        name: row.get(2)?,
        color: row.get(3)?,
        description: row.get(4)?,
        is_visible: row.get::<_, i32>(5)? != 0,
        default_alerts,
        timezone: row.get(7)?,
        sort_order: row.get(8)?,
        allowed_kinds: ITEM_KINDS.into_iter().enumerate()
            .filter_map(|(bit, kind)| (mask & (1 << bit) != 0).then_some(kind)).collect(),
    })
}

fn row_to_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<CalendarEvent> {
    let data_json: String = row.get(4)?;
    let data: serde_json::Value = serde_json::from_str(&data_json).unwrap_or(serde_json::json!({}));

    davproto::validate_raw_keys(&data).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, error.into())
    })?;
    Ok(CalendarEvent {
        id: row.get(0)?,
        calendar_id: row.get(1)?,
        account_id: row.get(2)?,
        uid: row.get(3)?,
        data,
        title: row.get(5)?,
        start_dt: row.get(6)?,
        end_dt: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

const CAL_COLUMNS: &str =
    "id, account_id, name, color, description, is_visible, default_alerts, timezone, sort_order,
     COALESCE((SELECT kinds FROM calendar_item_kind_set WHERE calendar_id = calendars.id), 1)";
const EVENT_COLUMNS: &str =
    "id, calendar_id, account_id, uid, data, title, start_dt, end_dt, updated_at";

// -- Calendar CRUD --

pub async fn get_all(conn: &Arc<Mutex<Connection>>, account_id: i32) -> Result<Vec<Calendar>> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {CAL_COLUMNS} FROM calendars WHERE account_id = ?1 ORDER BY sort_order, name"
        ))?;
        let rows = stmt.query_map(params![account_id], row_to_calendar)?;
        let mut cals = Vec::new();
        for row in rows {
            cals.push(row?);
        }
        Ok(cals)
    })
    .await?
}

pub async fn get_by_ids(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    ids: &[Uuid],
) -> Result<Vec<Calendar>> {
    let conn = conn.clone();
    let ids: Vec<String> = ids.iter().map(|u| u.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders: Vec<String> = ids
            .iter()
            .enumerate()
            .map(|(i, _)| format!("?{}", i + 2))
            .collect();
        let sql = format!(
            "SELECT {CAL_COLUMNS} FROM calendars WHERE account_id = ?1 AND id IN ({})",
            placeholders.join(", ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        param_values.push(Box::new(account_id));
        for id in &ids {
            param_values.push(Box::new(id.clone()));
        }
        let refs: Vec<&dyn rusqlite::types::ToSql> =
            param_values.iter().map(|b| b.as_ref()).collect();
        let rows = stmt.query_map(refs.as_slice(), row_to_calendar)?;
        let mut cals = Vec::new();
        for row in rows {
            cals.push(row?);
        }
        Ok(cals)
    })
    .await?
}

pub async fn create_calendar(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    name: &str,
    color: Option<&str>,
    description: Option<&str>,
    timezone: Option<&str>,
    allowed_kinds: &[&str],
) -> Result<Uuid> {
    let kinds = kind_mask(allowed_kinds)?;
    let conn = conn.clone();
    let name = name.to_string();
    let color = color.map(|s| s.to_string());
    let description = description.map(|s| s.to_string());
    let timezone = timezone.map(|s| s.to_string());
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let id = Uuid::new_v4();
        let id_str = id.to_string();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO calendars (id, account_id, name, color, description, timezone) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id_str, account_id, name, color, description, timezone],
        )?;
        if kinds != 1 {
            tx.execute("INSERT INTO calendar_item_kind_set(calendar_id, kinds) VALUES (?1, ?2)", params![id_str, kinds])?;
        }
        tx.commit()?;
        Ok(id)
    })
    .await?
}

pub async fn update_calendar(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    id: Uuid,
    patch: &serde_json::Value,
) -> Result<bool> {
    let conn = conn.clone();
    let id_str = id.to_string();
    let patch = patch.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut sets = Vec::new();
        let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        values.push(Box::new(account_id));
        values.push(Box::new(id_str));

        for key in &["name", "color", "description", "timezone"] {
            if let Some(v) = patch.get(key).and_then(|v| v.as_str()) {
                sets.push(format!("{key} = ?{}", values.len() + 1));
                values.push(Box::new(v.to_string()));
            }
        }
        if let Some(v) = patch.get("isVisible").and_then(|v| v.as_bool()) {
            sets.push(format!("is_visible = ?{}", values.len() + 1));
            values.push(Box::new(if v { 1i32 } else { 0 }));
        }
        if let Some(v) = patch.get("sortOrder").and_then(|v| v.as_i64()) {
            sets.push(format!("sort_order = ?{}", values.len() + 1));
            values.push(Box::new(v as i32));
        }

        if sets.is_empty() {
            return Ok(true);
        }

        let sql = format!(
            "UPDATE calendars SET {} WHERE account_id = ?1 AND id = ?2",
            sets.join(", ")
        );
        let refs: Vec<&dyn rusqlite::types::ToSql> = values.iter().map(|b| b.as_ref()).collect();
        let tx = conn.unchecked_transaction()?;
        let changes = tx.execute(&sql, refs.as_slice())?;
        if changes > 0 && patch.get("timezone").and_then(|v| v.as_str()).is_some() {
            index::invalidate(&tx, account_id)?;
        }
        tx.commit()?;
        Ok(changes > 0)
    })
    .await?
}

pub async fn delete_calendar(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    id: Uuid,
) -> Result<bool> {
    let conn = conn.clone();
    let id_str = id.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let changes = conn.execute(
            "DELETE FROM calendars WHERE account_id = ?1 AND id = ?2",
            params![account_id, id_str],
        )?;
        Ok(changes > 0)
    })
    .await?
}

pub async fn query_calendar_ids(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
) -> Result<Vec<Uuid>> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn
            .prepare("SELECT id FROM calendars WHERE account_id = ?1 ORDER BY sort_order, name")?;
        let rows = stmt.query_map(params![account_id], |row| {
            let id_str: String = row.get(0)?;
            Ok(id_str)
        })?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row?.parse::<Uuid>()?);
        }
        Ok(ids)
    })
    .await?
}

// -- CalendarEvent CRUD --

/// Fetch one event by its DAV identity `(account, calendar, uid)`. The
/// `UNIQUE(calendar_id, uid)` constraint guarantees at most one row, so a
/// DAV `{uid}.ics` GET resolves deterministically.
pub async fn get_event_by_uid(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    calendar_id: Uuid,
    uid: &str,
) -> Result<Option<CalendarEvent>> {
    let conn = conn.clone();
    let calendar_id = calendar_id.to_string();
    let uid = uid.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {EVENT_COLUMNS} FROM calendar_events \
             WHERE account_id = ?1 AND calendar_id = ?2 AND uid = ?3"
        ))?;
        let mut rows = stmt.query_map(params![account_id, calendar_id, uid], row_to_event)?;
        match rows.next() {
            Some(r) => Ok(Some(r?)),
            None => Ok(None),
        }
    })
    .await?
}

/// All events in one calendar (DAV collection listing + calendar-query),
/// bounded by `limit` (a DoS backstop — the caller logs if it's hit).
pub async fn list_events_in_calendar(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    calendar_id: Uuid,
    limit: i64,
) -> Result<Vec<CalendarEvent>> {
    let conn = conn.clone();
    let calendar_id = calendar_id.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {EVENT_COLUMNS} FROM calendar_events \
             WHERE account_id = ?1 AND calendar_id = ?2 ORDER BY start_dt LIMIT ?3"
        ))?;
        let rows = stmt.query_map(params![account_id, calendar_id, limit], row_to_event)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    })
    .await?
}

/// Atomically (under one DB lock) verify the collection, evaluate the DAV
/// precondition against the current row's ETag, and insert-or-update the
/// event by its DAV identity `(account, calendar, uid)`. Folding the
/// read-check-write into a single lock closes the TOCTOU window two
/// concurrent conditional PUTs would otherwise have. Indexed columns come
/// from `meta` (derived from the same parse as `data`).
pub async fn conditional_upsert_event_by_uid(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    calendar_id: Uuid,
    uid: &str,
    data: &serde_json::Value,
    meta: EventMetadata<'_>,
    precond: &crate::db::DavPrecondition,
) -> Result<crate::db::UpsertOutcome> {
    use crate::db::UpsertOutcome;
    let title = meta.title;
    let conn = conn.clone();
    let cal = calendar_id.to_string();
    let uid = uid.to_string();
    davproto::validate_raw_keys(data)?;
    let data_json = serde_json::to_string(data)?;
    let title = title.map(|s| s.to_string());
    let raw = davproto::ical::raw_ical(data)?.context("missing iCalendar document")?.to_owned();
    let now = datetime::Utc::now().to_rfc3339();
    let precond = precond.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;

        // 1. Collection must exist for THIS account (the FK alone is not
        //    account-scoped — a foreign calendar id would otherwise bind).
        let Some(zone) = collection_zone(&conn, account_id, &cal)? else {
            return Ok(UpsertOutcome::CollectionMissing);
        };

        // 2. Read the existing row (if any) and compute its strong ETag —
        //    the same tuple GET hashes, so the precondition compares like
        //    for like.
        let existing = read_event_etag_row(&conn, account_id, &cal, &uid)?;
        let current_etag = existing.as_ref().map(|(_, e)| e.clone());

        // 3. Precondition (inside the lock).
        if !precond.allows(current_etag.as_deref(), existing.is_some()) {
            return Ok(UpsertOutcome::PreconditionFailed);
        }
        let parsed = davproto::ical::parse_ics_in(&raw, zone.as_deref())?;
        check_kind(&conn, &cal, parsed.kind)?;
        let start = parsed.start.map(|d| d.to_rfc3339());
        let end = parsed.end.map(|d| d.to_rfc3339());

        // 4. Write + changelog in ONE transaction so a committed write is
        //    never sync-invisible.
        let tx = conn.unchecked_transaction()?;
        let outcome = match existing {
            Some((id_str, _)) => {
                let id = id_str.parse::<Uuid>()?;
                tx.execute(
                    "UPDATE calendar_events SET data = ?4, title = ?5, start_dt = ?6, \
                     end_dt = ?7, updated_at = ?8 \
                     WHERE account_id = ?1 AND calendar_id = ?2 AND uid = ?3",
                    params![account_id, cal, uid, data_json, title, start, end, now],
                )?;
                crate::db::changelog::record_tx(&tx, account_id, "CalendarEvent", id, "updated")?;
                (id, UpsertOutcome::Updated(id))
            }
            None => {
                let id = Uuid::new_v4();
                tx.execute(
                    "INSERT INTO calendar_events \
                     (id, account_id, calendar_id, uid, data, title, start_dt, end_dt) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        id.to_string(),
                        account_id,
                        cal,
                        uid,
                        data_json,
                        title,
                        start,
                        end
                    ],
                )?;
                crate::db::changelog::record_tx(&tx, account_id, "CalendarEvent", id, "created")?;
                (id, UpsertOutcome::Created(id))
            }
        };
        index::write(&tx, account_id, &cal, &outcome.0.to_string(), &raw, zone.as_deref())?;
        tx.commit()?;
        Ok(outcome.1)
    })
    .await?
}

/// Atomically evaluate the precondition and delete an event by DAV
/// identity, returning the outcome (with the deleted id for the changelog).
pub async fn conditional_delete_event_by_uid(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    calendar_id: Uuid,
    uid: &str,
    precond: &crate::db::DavPrecondition,
) -> Result<crate::db::DeleteOutcome> {
    use crate::db::DeleteOutcome;
    let conn = conn.clone();
    let cal = calendar_id.to_string();
    let uid = uid.to_string();
    let precond = precond.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let existing = read_event_etag_row(&conn, account_id, &cal, &uid)?;
        let Some((id_str, current_etag)) = existing else {
            // Absent: an If-Match guard still applies (RFC 7232 → 412, not
            // 404), so evaluate it against the empty state first.
            return Ok(if precond.allows(None, false) {
                DeleteOutcome::NotFound
            } else {
                DeleteOutcome::PreconditionFailed
            });
        };
        if !precond.allows(Some(&current_etag), true) {
            return Ok(DeleteOutcome::PreconditionFailed);
        }
        let id = id_str.parse::<Uuid>()?;
        // Delete + tombstone in ONE transaction so a crash can't leave the
        // row gone without a tombstone (which would make sync-collection
        // silently miss the removal).
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM calendar_events WHERE account_id = ?1 AND calendar_id = ?2 AND uid = ?3",
            params![account_id, cal, uid],
        )?;
        crate::db::tombstone::insert(&tx, account_id, "CalendarEvent", id, &cal, &uid)?;
        crate::db::changelog::record_tx(&tx, account_id, "CalendarEvent", id, "destroyed")?;
        tx.commit()?;
        Ok(DeleteOutcome::Deleted(id))
    })
    .await?
}

/// Read `(id, strong_etag)` for one event under the lock, computing the
/// ETag from the same field tuple GET hashes so preconditions compare
/// like for like. `None` if the row is absent.
fn read_event_etag_row(
    conn: &Connection,
    account_id: i32,
    calendar_id: &str,
    uid: &str,
) -> Result<Option<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT id, title, start_dt, end_dt, updated_at, data FROM calendar_events \
         WHERE account_id = ?1 AND calendar_id = ?2 AND uid = ?3",
    )?;
    let mut rows = stmt.query_map(params![account_id, calendar_id, uid], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;
    match rows.next() {
        Some(row) => {
            let (id, title, start, end, updated, data_json) = row?;
            let data: serde_json::Value =
                serde_json::from_str(&data_json).unwrap_or(serde_json::json!({}));
            davproto::validate_raw_keys(&data)?;
            let etag = davproto::etag::for_event(
                uid,
                title.as_deref(),
                start.as_deref(),
                end.as_deref(),
                updated.as_deref(),
                &data,
            );
            Ok(Some((id, etag)))
        }
        None => Ok(None),
    }
}

pub async fn get_events_by_ids(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    ids: &[Uuid],
) -> Result<Vec<CalendarEvent>> {
    let conn = conn.clone();
    let ids: Vec<String> = ids.iter().map(|u| u.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders: Vec<String> = ids
            .iter()
            .enumerate()
            .map(|(i, _)| format!("?{}", i + 2))
            .collect();
        let sql = format!(
            "SELECT {EVENT_COLUMNS} FROM calendar_events WHERE account_id = ?1 AND id IN ({})",
            placeholders.join(", ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        param_values.push(Box::new(account_id));
        for id in &ids {
            param_values.push(Box::new(id.clone()));
        }
        let refs: Vec<&dyn rusqlite::types::ToSql> =
            param_values.iter().map(|b| b.as_ref()).collect();
        let rows = stmt.query_map(refs.as_slice(), row_to_event)?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row?);
        }
        Ok(events)
    })
    .await?
}

pub async fn get_all_events(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    limit: i64,
) -> Result<Vec<CalendarEvent>> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {EVENT_COLUMNS} FROM calendar_events WHERE account_id = ?1 ORDER BY start_dt LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![account_id, limit], row_to_event)?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row?);
        }
        Ok(events)
    }).await?
}

pub async fn query_event_ids(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    calendar_id: Option<Uuid>,
    after: Option<datetime::DateTime<datetime::Utc>>,
    before: Option<datetime::DateTime<datetime::Utc>>,
    position: i64,
    limit: i64,
) -> Result<(Vec<Uuid>, i64)> {
    let conn = conn.clone();
    let calendar_id = calendar_id.map(|u| u.to_string());
    let after = after.map(|d| d.to_rfc3339());
    let before = before.map(|d| d.to_rfc3339());
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;

        let mut where_parts = vec!["account_id = ?1".to_string()];
        let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        param_values.push(Box::new(account_id));

        if let Some(ref cal_id) = calendar_id {
            where_parts.push(format!("calendar_id = ?{}", param_values.len() + 1));
            param_values.push(Box::new(cal_id.clone()));
        }
        if let Some(ref a) = after {
            where_parts.push(format!("end_dt >= ?{}", param_values.len() + 1));
            param_values.push(Box::new(a.clone()));
        }
        if let Some(ref b) = before {
            where_parts.push(format!("start_dt < ?{}", param_values.len() + 1));
            param_values.push(Box::new(b.clone()));
        }

        let where_clause = where_parts.join(" AND ");

        // Count query first (uses same base params)
        let count_sql = format!(
            "SELECT COUNT(*) FROM calendar_events WHERE {where_clause}"
        );
        let count_refs: Vec<&dyn rusqlite::types::ToSql> = param_values.iter().map(|b| &**b as &dyn rusqlite::types::ToSql).collect();
        let total: i64 = conn.query_row(&count_sql, count_refs.as_slice(), |row| row.get(0))?;

        // Select query with limit/offset. SQLite syntax requires LIMIT before
        // OFFSET (`LIMIT x OFFSET y`); the reverse is a syntax error — matches
        // query_contact_ids. The placeholder indices stay bound to their pushed
        // params (offset=position, limit), so only the clause order changes.
        let offset_idx = param_values.len() + 1;
        let limit_idx = param_values.len() + 2;
        let select_sql = format!(
            "SELECT id FROM calendar_events WHERE {where_clause} ORDER BY start_dt LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );
        param_values.push(Box::new(position));
        param_values.push(Box::new(limit));
        let select_refs: Vec<&dyn rusqlite::types::ToSql> = param_values.iter().map(|b| &**b as &dyn rusqlite::types::ToSql).collect();

        let mut stmt = conn.prepare(&select_sql)?;
        let rows = stmt.query_map(select_refs.as_slice(), |row| {
            let id_str: String = row.get(0)?;
            Ok(id_str)
        })?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row?.parse::<Uuid>()?);
        }

        Ok((ids, total))
    }).await?
}

/// Indexed event metadata (extracted from JSCalendar payload).
pub struct EventMetadata<'a> {
    pub title: Option<&'a str>,
    pub start_dt: Option<datetime::DateTime<datetime::Utc>>,
    pub end_dt: Option<datetime::DateTime<datetime::Utc>>,
}

fn collection_zone(conn: &Connection, account_id: i32, calendar_id: &str) -> Result<Option<Option<String>>> {
    Ok(conn.query_row(
        "SELECT timezone FROM calendars WHERE id = ?1 AND account_id = ?2",
        params![calendar_id, account_id],
        |row| row.get(0),
    ).optional()?)
}

pub async fn create_event(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    calendar_id: Uuid,
    uid: &str,
    data: &serde_json::Value,
    meta: EventMetadata<'_>,
) -> Result<Uuid> {
    let EventMetadata {
        title,
        start_dt,
        end_dt,
    } = meta;
    let conn = conn.clone();
    let calendar_id_str = calendar_id.to_string();
    let uid = uid.to_string();
    let now = datetime::Utc::now();
    let legacy = data.get("item").is_none() && davproto::ical::raw_ical(data)?.is_none();
    let raw = if let Some(item) = data.get("item") {
        davproto::ical::create_item(&uid, item, now)?
    } else {
        davproto::ical::event_to_ics(&uid, title, start_dt, end_dt, Some(now), data)?
    };
    let mut data = data.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        // The FK only checks the calendar id exists globally, not that it
        // belongs to this account — verify ownership so a caller can't
        // attach an event to another account's calendar.
        let Some(zone) = collection_zone(&conn, account_id, &calendar_id_str)? else {
            return Err(anyhow::anyhow!(
                "calendar {calendar_id_str} does not belong to account {account_id}"
            ));
        };
        let raw = if legacy {
            davproto::ical::new_legacy_document(&raw, &data, zone.as_deref())?
        } else { raw };
        let parsed = davproto::ical::parse_ics_in(&raw, zone.as_deref())?;
        anyhow::ensure!(parsed.uid.as_deref() == Some(uid.as_str()), "calendar item UID differs from the supplied UID");
        check_kind(&conn, &calendar_id_str, parsed.kind)?;
        let object = data.as_object_mut().context("expected calendar object")?;
        object.remove("item");
        object.remove("@type");
        object.insert(davproto::ical::RAW_ICAL_KEY.to_owned(), serde_json::json!(raw));
        let data_json = serde_json::to_string(&data)?;
        let title = parsed.title;
        let start_str = parsed.start.map(|d| d.to_rfc3339());
        let end_str = parsed.end.map(|d| d.to_rfc3339());
        let id = Uuid::new_v4();
        let id_str = id.to_string();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO calendar_events (id, account_id, calendar_id, uid, data, title, start_dt, end_dt, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id_str, account_id, calendar_id_str, uid, data_json, title, start_str, end_str, now.to_rfc3339()],
        )?;
        index::write(&tx, account_id, &calendar_id_str, &id_str, &raw, zone.as_deref())?;
        crate::db::changelog::record_tx(&tx, account_id, "CalendarEvent", id, "created")?;
        tx.commit()?;
        Ok(id)
    }).await?
}

pub async fn update_event(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    id: Uuid,
    edit: impl FnOnce(&mut CalendarEvent, Option<&str>) -> Result<()> + Send + 'static,
) -> Result<bool> {
    let conn = conn.clone();
    let id_str = id.to_string();
    let now = datetime::Utc::now().to_rfc3339();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.unchecked_transaction()?;
        let current = tx.query_row(
            &format!("SELECT {EVENT_COLUMNS} FROM calendar_events WHERE account_id = ?1 AND id = ?2"),
            params![account_id, id_str],
            row_to_event,
        ).optional()?;
        let Some(mut event) = current else { return Ok(false) };
        let zone = collection_zone(&tx, account_id, &event.calendar_id)?.flatten();
        edit(&mut event, zone.as_deref())?;
        tx.execute(
            "UPDATE calendar_events SET data = ?3, title = ?4, start_dt = ?5, end_dt = ?6, \
             updated_at = ?7 WHERE account_id = ?1 AND id = ?2",
            params![
                account_id, id_str, serde_json::to_string(&event.data)?, event.title,
                event.start_dt, event.end_dt, now
            ],
        )?;
        index::write(&tx, account_id, &event.calendar_id, &id_str, &event.document()?, zone.as_deref())?;
        crate::db::changelog::record_tx(&tx, account_id, "CalendarEvent", id, "updated")?;
        tx.commit()?;
        Ok(true)
    })
    .await?
}

pub async fn delete_event(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    id: Uuid,
) -> Result<bool> {
    let conn = conn.clone();
    let id_str = id.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        // Capture (calendar_id, uid) before deleting so a tombstone can
        // be written in the same transaction — DAV sync-collection needs
        // it to report this removal even when the delete came via JMAP.
        let ids: Option<(String, String)> = {
            let mut stmt = conn.prepare(
                "SELECT calendar_id, uid FROM calendar_events WHERE account_id = ?1 AND id = ?2",
            )?;
            let mut rows = stmt.query_map(params![account_id, id_str], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            match rows.next() {
                Some(r) => Some(r?),
                None => None,
            }
        };
        let tx = conn.unchecked_transaction()?;
        let changes = tx.execute(
            "DELETE FROM calendar_events WHERE account_id = ?1 AND id = ?2",
            params![account_id, id_str],
        )?;
        if changes > 0
            && let Some((calendar_id, uid)) = ids
        {
            crate::db::tombstone::insert(&tx, account_id, "CalendarEvent", id, &calendar_id, &uid)?;
            crate::db::changelog::record_tx(&tx, account_id, "CalendarEvent", id, "destroyed")?;
        }
        tx.commit()?;
        Ok(changes > 0)
    })
    .await?
}
