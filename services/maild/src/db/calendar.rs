// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Calendar and event storage operations.

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use uuid::Uuid;

mod index;
pub(crate) mod invitation;
pub(crate) use index::alarm;
#[cfg(all(test, not(debug_assertions)))]
pub(crate) use index::item::fill_benchmark_events;
pub(crate) use index::item::{EventPage, EventRow, EventWindow, event_page, event_window};
pub(super) use index::migrate_item_index;
pub(crate) use index::pim::{PimPage, PimRow, Scope as PimScope, pim_page};
pub use index::{Cursor, Filter, Page, StaleCursor, query_index, statuses as recurrence_statuses};
pub(crate) use index::{refresh, set_index_push};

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
    anyhow::ensure!(
        !kinds.is_empty(),
        "calendar must allow at least one item kind"
    );
    kinds.iter().try_fold(0, |mask, kind| {
        let bit = ITEM_KINDS
            .iter()
            .position(|candidate| candidate == kind)
            .context("unknown calendar item kind")?;
        Ok(mask | (1 << bit))
    })
}

fn check_kind(conn: &Connection, calendar: &str, kind: &str) -> Result<()> {
    let mask: i64 = conn
        .query_row(
            "SELECT kinds FROM calendar_item_kind_set WHERE calendar_id = ?1",
            [calendar],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(1);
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
    /// The authoritative iCalendar document plus legacy client fields.
    pub data: serde_json::Value,
    pub title: Option<String>,
    #[serde(rename = "start")]
    pub start_dt: Option<String>,
    #[serde(rename = "end")]
    pub end_dt: Option<String>,
    #[serde(rename = "updated")]
    pub updated_at: Option<String>,
    #[serde(skip)]
    pub preserved_etag: Option<String>,
}

impl CalendarEvent {
    pub fn etag(&self) -> String {
        self.preserved_etag.clone().unwrap_or_else(|| {
            davproto::etag::for_event(
                &self.uid,
                self.title.as_deref(),
                self.start_dt.as_deref(),
                self.end_dt.as_deref(),
                self.updated_at.as_deref(),
                &self.data,
            )
        })
    }

    pub fn document(&self) -> Result<String> {
        davproto::ical::event_to_ics(
            &self.uid,
            self.title.as_deref(),
            self.start_dt.as_deref().and_then(parse_stored_dt),
            self.end_dt.as_deref().and_then(parse_stored_dt),
            self.updated_at.as_deref().and_then(parse_stored_dt),
            &self.data,
        )
    }
}

pub(crate) fn parse_stored_dt(value: &str) -> Option<datetime::DateTime<datetime::Utc>> {
    if let Ok(date) = datetime::DateTime::parse_from_rfc3339(value) {
        return Some(date.with_timezone(&datetime::Utc));
    }
    datetime::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|date| date.and_utc())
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
        allowed_kinds: ITEM_KINDS
            .into_iter()
            .enumerate()
            .filter_map(|(bit, kind)| (mask & (1 << bit) != 0).then_some(kind))
            .collect(),
    })
}

fn read_event_data(row: &rusqlite::Row<'_>) -> rusqlite::Result<serde_json::Value> {
    let data_json: String = row.get(4)?;
    let data: serde_json::Value = serde_json::from_str(&data_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, error.into())
    })?;

    davproto::validate_raw_keys(&data).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, error.into())
    })?;
    Ok(data)
}

fn row_to_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<CalendarEvent> {
    event_from_columns(row, read_event_data(row)?)
}

fn row_to_dav_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<CalendarEvent> {
    let data = read_event_data(row).unwrap_or_else(|_| serde_json::json!({}));
    event_from_columns(row, data)
}

fn event_from_columns(
    row: &rusqlite::Row<'_>,
    data: serde_json::Value,
) -> rusqlite::Result<CalendarEvent> {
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
        preserved_etag: row.get(9)?,
    })
}

const CAL_COLUMNS: &str =
    "id, account_id, name, color, description, is_visible, default_alerts, timezone, sort_order,
     COALESCE((SELECT kinds FROM calendar_item_kind_set WHERE calendar_id = calendars.id), 1)";
const EVENT_COLUMNS: &str =
    "id, calendar_id, account_id, uid, data, title, start_dt, end_dt, updated_at,
     (SELECT etag FROM calendar_dav_etag WHERE event_id = calendar_events.id)";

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
            tx.execute(
                "INSERT INTO calendar_item_kind_set(calendar_id, kinds) VALUES (?1, ?2)",
                params![id_str, kinds],
            )?;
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
    let update_conn = conn.clone();
    let id_str = id.to_string();
    let patch = patch.clone();
    let (changed, reindex) = tokio::task::spawn_blocking(move || -> Result<(bool, bool)> {
        let conn = update_conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut sets = Vec::new();
        let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        values.push(Box::new(account_id));
        values.push(Box::new(id_str.clone()));

        for key in &["name", "color", "description"] {
            if let Some(v) = patch.get(key).and_then(|v| v.as_str()) {
                sets.push(format!("{key} = ?{}", values.len() + 1));
                values.push(Box::new(v.to_string()));
            }
        }
        let zone = patch
            .get("timezone")
            .filter(|value| value.is_null() || value.is_string());
        if let Some(zone) = zone {
            sets.push(format!("timezone = ?{}", values.len() + 1));
            values.push(Box::new(zone.as_str().map(str::to_owned)));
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
            return Ok((true, false));
        }

        let sql = format!(
            "UPDATE calendars SET {} WHERE account_id = ?1 AND id = ?2",
            sets.join(", ")
        );
        let refs: Vec<&dyn rusqlite::types::ToSql> = values.iter().map(|b| b.as_ref()).collect();
        let tx = conn.unchecked_transaction()?;
        let reindex = if let Some(zone) = zone {
            tx.query_row(
                "SELECT timezone FROM calendars WHERE id=?1 AND account_id=?2",
                params![id_str, account_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .is_some_and(|old| old.as_deref() != zone.as_str())
        } else {
            false
        };
        let visibility = if let Some(visible) = patch["isVisible"].as_bool() {
            tx.query_row(
                "SELECT is_visible FROM calendars WHERE account_id=?1 AND id=?2",
                params![account_id, id_str],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .is_some_and(|old| old != visible)
        } else {
            false
        };
        let changes = tx.execute(&sql, refs.as_slice())?;
        if changes > 0 {
            crate::db::changelog::record_tx(&tx, account_id, "Calendar", id, "updated")?;
        }
        if reindex {
            index::invalidate(&tx, account_id)?;
        }
        let alarm = visibility
            .then(|| alarm::record(&tx, account_id, id))
            .transpose()?;
        tx.commit()?;
        if visibility {
            alarm::notify(&update_conn, account_id, alarm);
        }
        Ok((changes > 0, reindex))
    })
    .await??;
    if reindex {
        index::refresh(conn.clone(), account_id);
    }
    Ok(changed)
}

pub async fn delete_calendar(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    id: Uuid,
) -> Result<bool> {
    let conn = conn.clone();
    let id_str = id.to_string();
    tokio::task::spawn_blocking(move || {
        let signals = conn.clone();
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.unchecked_transaction()?;
        let alarms: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM calendar_events e JOIN calendar_alarm r ON r.event_id=e.id
             WHERE e.account_id=?1 AND e.calendar_id=?2)",
            params![account_id, id_str],
            |row| row.get(0),
        )?;
        let changes = tx.execute(
            "DELETE FROM calendars WHERE account_id = ?1 AND id = ?2",
            params![account_id, id_str],
        )?;
        if changes != 0 {
            crate::db::changelog::record_tx(&tx, account_id, "Calendar", id, "destroyed")?;
        }
        let state = alarms
            .then(|| alarm::record(&tx, account_id, id))
            .transpose()?;
        tx.commit()?;
        if alarms {
            alarm::notify(&signals, account_id, state);
        }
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
        let mut rows = stmt.query_map(params![account_id, calendar_id, uid], row_to_dav_event)?;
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
        let rows = stmt.query_map(params![account_id, calendar_id, limit], row_to_dav_event)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    })
    .await?
}

/// The result of a conditional CalDAV write, including its committed ETag.
pub enum EventPutOutcome {
    Stored {
        id: Uuid,
        created: bool,
        etag: String,
    },
    CollectionMissing,
    PreconditionFailed,
}

/// Check the DAV precondition and write the event under one accounts DB lock.
pub async fn conditional_upsert_event_by_uid(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    calendar_id: Uuid,
    uid: &str,
    data: &serde_json::Value,
    precond: &crate::db::DavPrecondition,
) -> Result<EventPutOutcome> {
    let conn = conn.clone();
    let cal = calendar_id.to_string();
    let uid = uid.to_string();
    davproto::validate_raw_keys(data)?;
    let data_json = serde_json::to_string(data)?;
    let raw = davproto::ical::raw_ical(data)?
        .context("missing iCalendar document")?
        .to_owned();
    let now = datetime::Utc::now().to_rfc3339();
    let precond = precond.clone();
    tokio::task::spawn_blocking(move || {
        let refresh_conn = conn.clone();
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;

        // 1. Collection must exist for THIS account (the FK alone is not
        //    account-scoped — a foreign calendar id would otherwise bind).
        let Some(zone) = collection_zone(&conn, account_id, &cal)? else {
            return Ok(EventPutOutcome::CollectionMissing);
        };

        // 2. Read the existing row (if any) and compute its strong ETag —
        //    the same tuple GET hashes, so the precondition compares like
        //    for like.
        let existing = read_event_etag_row(&conn, account_id, &cal, &uid)?;
        let current_etag = existing.as_ref().map(|(_, etag, _)| etag.as_str());

        // 3. Precondition (inside the lock).
        if !precond.allows(current_etag, existing.is_some()) {
            return Ok(EventPutOutcome::PreconditionFailed);
        }
        let parsed = davproto::ical::parse_dav_ics(&raw, zone.as_deref())?;
        check_kind(&conn, &cal, parsed.kind)?;
        if existing
            .as_ref()
            .is_some_and(|(_, _, kind)| *kind != parsed.kind)
        {
            return Err(KindNotAllowed.into());
        }
        let title = parsed.title;
        let start = parsed.start.map(|d| d.to_rfc3339());
        let end = parsed.end.map(|d| d.to_rfc3339());

        // 4. Write + changelog in ONE transaction so a committed write is
        //    never sync-invisible.
        let tx = conn.unchecked_transaction()?;
        let (id, created) = match existing {
            Some((id_str, _, _)) => {
                let id = id_str.parse::<Uuid>()?;
                invitation::reconcile(&tx, &id_str, &raw, zone.as_deref())?;
                clear_preserved_etag(&tx, &id_str)?;
                tx.execute(
                    "UPDATE calendar_events SET data = ?4, title = ?5, start_dt = ?6, \
                     end_dt = ?7, updated_at = ?8 \
                     WHERE account_id = ?1 AND calendar_id = ?2 AND uid = ?3",
                    params![account_id, cal, uid, data_json, title, start, end, now],
                )?;
                crate::db::changelog::record_tx(&tx, account_id, "CalendarEvent", id, "updated")?;
                (id, false)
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
                (id, true)
            }
        };
        let write = index::write(
            &tx,
            account_id,
            &cal,
            &id.to_string(),
            &raw,
            zone.as_deref(),
        )?;
        let (_, etag, _) = read_event_etag_row(&tx, account_id, &cal, &uid)?
            .context("stored calendar resource is missing")?;
        tx.commit()?;
        write.committed(refresh_conn, account_id);
        Ok(EventPutOutcome::Stored { id, created, etag })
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
        let signals = conn.clone();
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let existing = read_event_etag_row(&conn, account_id, &cal, &uid)?;
        let Some((id_str, current_etag, _)) = existing else {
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
        let previous = alarm::first(&tx, &id_str)?;
        tx.execute(
            "DELETE FROM calendar_events WHERE account_id = ?1 AND calendar_id = ?2 AND uid = ?3",
            params![account_id, cal, uid],
        )?;
        crate::db::tombstone::insert(&tx, account_id, "CalendarEvent", id, &cal, &uid)?;
        crate::db::changelog::record_tx(&tx, account_id, "CalendarEvent", id, "destroyed")?;
        let write = alarm::Write::new(&tx, account_id, &id_str, previous, false, true)?;
        tx.commit()?;
        write.committed(signals, account_id);
        Ok(DeleteOutcome::Deleted(id))
    })
    .await?
}

/// Read `(id, strong_etag, kind)` for one event under the lock, computing the
/// ETag from the same field tuple GET hashes so preconditions compare
/// like for like. `None` if the row is absent.
fn read_event_etag_row(
    conn: &Connection,
    account_id: i32,
    calendar_id: &str,
    uid: &str,
) -> Result<Option<(String, String, &'static str)>> {
    let event = conn
        .query_row(
            &format!(
                "SELECT {EVENT_COLUMNS} FROM calendar_events
         WHERE account_id = ?1 AND calendar_id = ?2 AND uid = ?3"
            ),
            params![account_id, calendar_id, uid],
            row_to_dav_event,
        )
        .optional()?;
    event
        .map(|event| {
            let kind = davproto::ical::raw_ical(&event.data)?
                .and_then(|raw| davproto::ical::read_kind(raw).ok())
                .unwrap_or("event");
            let etag = event.etag();
            Ok((event.id, etag, kind))
        })
        .transpose()
}

fn clear_preserved_etag(tx: &Connection, id: &str) -> Result<()> {
    tx.execute("DELETE FROM calendar_dav_etag WHERE event_id = ?1", [id])?;
    Ok(())
}

pub async fn get_events_by_ids(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    ids: &[Uuid],
) -> Result<Vec<CalendarEvent>> {
    Ok(read_events(conn, account_id, Some(ids), false).await?.0)
}

type Histories = std::collections::HashMap<String, invitation::History>;

pub(crate) async fn get_readable_events(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    ids: Option<&[Uuid]>,
) -> Result<(Vec<CalendarEvent>, bool, Histories)> {
    read_events(conn, account_id, ids, true).await
}

async fn read_events(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    ids: Option<&[Uuid]>,
    skip_unreadable: bool,
) -> Result<(Vec<CalendarEvent>, bool, Histories)> {
    const GET_LIMIT: usize = 100;
    const SCAN_LIMIT: i64 = 1000;
    let conn = conn.clone();
    let ids = ids.map(|ids| ids.iter().map(Uuid::to_string).collect::<Vec<_>>());
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut parameters: Vec<&dyn rusqlite::types::ToSql> = vec![&account_id];
        let filter = if let Some(ids) = &ids {
            if ids.is_empty() {
                return Ok((Vec::new(), false, Histories::new()));
            }
            parameters.extend(ids.iter().map(|id| id as &dyn rusqlite::types::ToSql));
            format!("AND id IN ({})", vec!["?"; ids.len()].join(", "))
        } else {
            parameters.push(&SCAN_LIMIT);
            "ORDER BY start_dt, id LIMIT ?2".to_owned()
        };
        let extra = if skip_unreadable {
            ", (SELECT data FROM calendar_invitations WHERE event_id = calendar_events.id)"
        } else {
            ""
        };
        let mut histories = Histories::new();
        let sql =
            format!("SELECT {EVENT_COLUMNS}{extra} FROM calendar_events WHERE account_id = ?1 {filter}");
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(parameters.as_slice())?;
        let mut events = Vec::new();
        let mut examined = 0;
        let read_row = if skip_unreadable {
            row_to_event
        } else {
            row_to_dav_event
        };
        while let Some(row) = rows.next()? {
            examined += 1;
            match read_row(row) {
                Ok(event) => {
                    if skip_unreadable && let Some(data) = row.get::<_, Option<String>>(10)? {
                        // A write to this event still fails, so nothing is sent twice.
                        match serde_json::from_str(&data) {
                            Ok(history) => {
                                histories.insert(event.id.clone(), history);
                            }
                            Err(error) => {
                                tracing::warn!(event = %event.id, %error, "invitation history is unreadable");
                            }
                        }
                    }
                    events.push(event);
                    if ids.is_none() && events.len() == GET_LIMIT {
                        break;
                    }
                }
                Err(_) if skip_unreadable => {}
                Err(error) => return Err(error.into()),
            }
        }
        // Check for remaining candidates using the account index, without reading their data.
        let has_more = ids.is_none()
            && (examined == SCAN_LIMIT || events.len() == GET_LIMIT)
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM calendar_events WHERE account_id = ?1 LIMIT 1 OFFSET ?2)",
                params![account_id, examined],
                |row| row.get::<_, bool>(0),
            )?;
        Ok((events, has_more, histories))
    })
    .await?
}

/// Indexed event metadata (extracted from JSCalendar payload).
pub struct EventMetadata<'a> {
    pub title: Option<&'a str>,
    pub start_dt: Option<datetime::DateTime<datetime::Utc>>,
    pub end_dt: Option<datetime::DateTime<datetime::Utc>>,
}

fn collection_zone(
    conn: &Connection,
    account_id: i32,
    calendar_id: &str,
) -> Result<Option<Option<String>>> {
    Ok(conn
        .query_row(
            "SELECT COALESCE(c.timezone, a.zone) FROM calendars c JOIN accounts a ON a.id=c.account_id
             WHERE c.id=?1 AND c.account_id=?2",
            params![calendar_id, account_id],
            |row| row.get(0),
        )
        .optional()?)
}

#[derive(Debug)]
pub struct EventStateMismatch;

impl std::fmt::Display for EventStateMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CalendarEvent state changed")
    }
}

impl std::error::Error for EventStateMismatch {}

pub(crate) fn check_event_state(
    tx: &Connection,
    account_id: i32,
    expected: Option<String>,
) -> Result<()> {
    if let Some(expected) = expected
        && super::changelog::current_state_conn(tx, account_id, "CalendarEvent")? != expected
    {
        return Err(EventStateMismatch.into());
    }
    Ok(())
}

pub async fn create_event(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    calendar_id: Option<Uuid>,
    uid: &str,
    data: &serde_json::Value,
    meta: EventMetadata<'_>,
    expected: Option<String>,
) -> Result<(Uuid, String)> {
    let EventMetadata {
        title,
        start_dt,
        end_dt,
    } = meta;
    let conn = conn.clone();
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
        let refresh_conn = conn.clone();
        let mut conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        check_event_state(&tx, account_id, expected)?;
        let calendar_id_str = match calendar_id {
            Some(id) => id.to_string(),
            None => default_item_list(&tx, account_id, davproto::ical::read_kind(&raw)?)?,
        };
        // The FK only checks the calendar id exists globally, not that it
        // belongs to this account — verify ownership so a caller can't
        // attach an event to another account's calendar.
        let Some(zone) = collection_zone(&tx, account_id, &calendar_id_str)? else {
            return Err(anyhow::anyhow!(
                "calendar {calendar_id_str} does not belong to account {account_id}"
            ));
        };
        let raw = if legacy {
            davproto::ical::new_legacy_document(&raw, &data, zone.as_deref())?
        } else { raw };
        davproto::ical::validate_item(&raw)?;
        let parsed = davproto::ical::parse_ics_in(&raw, zone.as_deref())?;
        anyhow::ensure!(parsed.uid.as_deref() == Some(uid.as_str()), "calendar item UID differs from the supplied UID");
        check_kind(&tx, &calendar_id_str, parsed.kind)?;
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
        tx.execute(
            "INSERT INTO calendar_events (id, account_id, calendar_id, uid, data, title, start_dt, end_dt, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id_str, account_id, calendar_id_str, uid, data_json, title, start_str, end_str, now.to_rfc3339()],
        )?;
        let write = index::write(&tx, account_id, &calendar_id_str, &id_str, &raw, zone.as_deref())?;
        crate::db::changelog::record_tx(&tx, account_id, "CalendarEvent", id, "created")?;
        tx.commit()?;
        write.committed(refresh_conn, account_id);
        Ok((id, calendar_id_str))
    }).await?
}

fn default_item_list(tx: &Connection, account: i32, kind: &str) -> Result<String> {
    let name = match kind {
        "todo" => "To-dos",
        "note" => "Notes",
        _ => anyhow::bail!("calendarId is required for events"),
    };
    let existing = tx
        .query_row(
            "SELECT calendar_id FROM calendar_default_item_list WHERE account_id=?1 AND kind=?2",
            params![account, kind],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return Ok(id);
    }
    let mask = kind_mask(&[kind])?;
    let calendar = tx
        .query_row(
            "SELECT c.id FROM calendars c LEFT JOIN calendar_item_kind_set k ON k.calendar_id=c.id
         WHERE c.account_id=?1 AND c.name=?2 AND (COALESCE(k.kinds,1) & ?3)<>0",
            params![account, name, mask],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let calendar = if let Some(calendar) = calendar {
        calendar
    } else {
        let id = Uuid::new_v4();
        let calendar = id.to_string();
        for number in 1.. {
            let candidate = if number == 1 {
                name.to_owned()
            } else {
                format!("{name} {number}")
            };
            if tx.execute(
                "INSERT INTO calendars(id,account_id,name) VALUES (?1,?2,?3)
                 ON CONFLICT(account_id,name) DO NOTHING",
                params![calendar, account, candidate],
            )? != 0
            {
                break;
            }
        }
        tx.execute(
            "INSERT INTO calendar_item_kind_set(calendar_id,kinds) VALUES (?1,?2)",
            params![calendar, mask],
        )?;
        crate::db::changelog::record_tx(tx, account, "Calendar", id, "created")?;
        calendar
    };
    tx.execute(
        "INSERT INTO calendar_default_item_list(account_id,kind,calendar_id) VALUES (?1,?2,?3)",
        params![account, kind, calendar],
    )?;
    Ok(calendar)
}

pub async fn update_event(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    id: Uuid,
    expected: Option<String>,
    edit: impl FnOnce(&mut CalendarEvent, Option<&str>) -> Result<()> + Send + 'static,
) -> Result<bool> {
    Ok(edit_event(
        conn,
        account_id,
        id,
        expected,
        move |event, zone| {
            edit(event, zone)?;
            Ok(((), true))
        },
        false,
    )
    .await?
    .is_some())
}

/// Read, edit and reindex under the same lock. An idempotent acknowledgement
/// can return its per-id results without changing the DAV revision.
pub(crate) async fn edit_event<T: Send + 'static>(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    id: Uuid,
    expected: Option<String>,
    edit: impl FnOnce(&mut CalendarEvent, Option<&str>) -> Result<(T, bool)> + Send + 'static,
    acknowledge: bool,
) -> Result<Option<T>> {
    let conn = conn.clone();
    let id_str = id.to_string();
    let now = datetime::Utc::now().to_rfc3339();
    tokio::task::spawn_blocking(move || {
        let refresh_conn = conn.clone();
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.unchecked_transaction()?;
        check_event_state(&tx, account_id, expected)?;
        let current = tx
            .query_row(
                &format!(
                    "SELECT {EVENT_COLUMNS} FROM calendar_events WHERE account_id = ?1 AND id = ?2"
                ),
                params![account_id, id_str],
                row_to_event,
            )
            .optional()?;
        let Some(mut event) = current else {
            return Ok(None);
        };
        let zone = collection_zone(&tx, account_id, &event.calendar_id)?.flatten();
        let (result, changed) = edit(&mut event, zone.as_deref())?;
        if !changed {
            return Ok(Some(result));
        }
        let raw = event.document()?;
        invitation::reconcile(&tx, &id_str, &raw, zone.as_deref())?;
        clear_preserved_etag(&tx, &id_str)?;
        tx.execute(
            "UPDATE calendar_events SET data = ?3, title = ?4, start_dt = ?5, end_dt = ?6, \
             updated_at = ?7 WHERE account_id = ?1 AND id = ?2",
            params![
                account_id,
                id_str,
                serde_json::to_string(&event.data)?,
                event.title,
                event.start_dt,
                event.end_dt,
                now
            ],
        )?;
        let mut write = index::write(
            &tx,
            account_id,
            &event.calendar_id,
            &id_str,
            &raw,
            zone.as_deref(),
        )?;
        let event_state =
            crate::db::changelog::record_tx(&tx, account_id, "CalendarEvent", id, "updated")?;
        if acknowledge {
            write.event = Some(event_state);
            if write.state.is_none() {
                write.state = Some(alarm::record(&tx, account_id, id)?);
            }
        }
        tx.commit()?;
        write.committed(refresh_conn, account_id);
        Ok(Some(result))
    })
    .await?
}

pub async fn delete_event(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    id: Uuid,
    expected: Option<String>,
) -> Result<bool> {
    let conn = conn.clone();
    let id_str = id.to_string();
    tokio::task::spawn_blocking(move || {
        let signals = conn.clone();
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.unchecked_transaction()?;
        check_event_state(&tx, account_id, expected)?;
        // Capture (calendar_id, uid) before deleting so a tombstone can
        // be written in the same transaction — DAV sync-collection needs
        // it to report this removal even when the delete came via JMAP.
        let ids: Option<(String, String)> = {
            let mut stmt = tx.prepare(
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
        let previous = alarm::first(&tx, &id_str)?;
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
        let write = alarm::Write::new(&tx, account_id, &id_str, previous, false, true)?;
        tx.commit()?;
        write.committed(signals, account_id);
        Ok(changes > 0)
    })
    .await?
}
