// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use davproto::ical::{Schedule, item_addresses, zone_data_version};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::calendar_occurrence::{ExpansionStatus, MAX_OCCURRENCES, expand};

const DAY: i64 = 86_400;
const MAX_WINDOW: i64 = 732 * DAY;
const INDEX_BATCH: i64 = 64;

struct Window {
    generation: i64,
    zone_data: String,
    after: i64,
    before: i64,
    scanned: String,
    ready: bool,
    max_duration: i64,
}

#[derive(Default)]
pub struct Filter {
    pub after: Option<i64>,
    pub before: Option<i64>,
    pub person: Option<String>,
    pub calendar: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cursor {
    pub state: String,
    pub instant: i64,
    pub id: String,
    pub original_local_start: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedOccurrence {
    pub id: String,
    pub original_local_start: String,
    pub instant: i64,
    pub end: i64,
}

pub struct Page {
    pub ids: Vec<String>,
    pub total: i64,
    pub occurrences: Vec<IndexedOccurrence>,
    pub next: Option<Cursor>,
    pub state: String,
    pub pending: bool,
    pub after: i64,
    pub before: i64,
}

fn standard_window() -> (i64, i64) {
    let today = datetime::Utc::now().timestamp().div_euclid(DAY) * DAY;
    (today - 180 * DAY, today + 545 * DAY)
}

fn window(conn: &Connection, account: i32) -> Result<Window> {
    let (after, before) = standard_window();
    conn.execute(
        "INSERT OR IGNORE INTO calendar_item_window(account_id, generation, zone_data, begin_at, end_at)
         VALUES (?1, 1, ?2, ?3, ?4)",
        params![account, zone_data_version(), after, before],
    )?;
    let range = read_window(conn, account)?;
    if range.zone_data == zone_data_version() {
        return Ok(range);
    }
    invalidate(conn, account)?;
    conn.execute("UPDATE calendar_item_window SET zone_data = ?2 WHERE account_id = ?1",
        params![account, zone_data_version()])?;
    read_window(conn, account)
}

fn read_window(conn: &Connection, account: i32) -> Result<Window> {
    Ok(conn.query_row(
        "SELECT generation, zone_data, begin_at, end_at, scan_after, ready, max_duration
         FROM calendar_item_window WHERE account_id = ?1",
        [account],
        |row| Ok(Window {
            generation: row.get(0)?, zone_data: row.get(1)?, after: row.get(2)?, before: row.get(3)?,
            scanned: row.get(4)?, ready: row.get(5)?, max_duration: row.get(6)?,
        }),
    )?)
}

pub(super) fn invalidate(conn: &Connection, account: i32) -> Result<()> {
    conn.execute(
        "UPDATE calendar_item_window SET generation = generation + 1, scan_after = '',
                ready = 0, max_duration = 0 WHERE account_id = ?1",
        [account],
    )?;
    Ok(())
}

pub(super) fn write(
    tx: &Connection, account: i32, calendar: &str, id: &str, raw: &str, zone: Option<&str>,
) -> Result<()> {
    let window = window(tx, account)?;
    write_window(tx, account, calendar, id, raw, zone, &window)
}

fn address(value: &str) -> String {
    let value = value.trim().to_lowercase();
    value.strip_prefix("mailto:").unwrap_or(&value).to_owned()
}

fn write_window(
    tx: &Connection, account: i32, calendar: &str, id: &str, raw: &str, zone: Option<&str>, window: &Window,
) -> Result<()> {
    let expanded = Schedule::read(raw, zone).ok()
        .map(|schedule| expand(&schedule, window.after, window.before, MAX_OCCURRENCES));
    let status = expanded.as_ref().map_or(ExpansionStatus::UnsupportedRule, |found| found.status);
    tx.execute("DELETE FROM calendar_item_occurrence WHERE event_id = ?1", [id])?;
    tx.execute("DELETE FROM calendar_item_person WHERE event_id = ?1", [id])?;
    let mut duration = 0;
    if let Some(expanded) = expanded {
        let mut insert = tx.prepare_cached(
            "INSERT INTO calendar_item_occurrence(event_id, original, account_id, generation, calendar_id, instant, end_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for occurrence in expanded.occurrences {
            insert.execute(params![id, occurrence.original_local_start, account, window.generation, calendar, occurrence.instant, occurrence.end])?;
            duration = duration.max(occurrence.end.saturating_sub(occurrence.instant));
        }
    }
    if duration > window.max_duration {
        tx.execute(
            "UPDATE calendar_item_window SET max_duration = MAX(max_duration, ?2) WHERE account_id = ?1",
            params![account, duration],
        )?;
    }
    let mut insert = tx.prepare_cached(
        "INSERT OR IGNORE INTO calendar_item_person(event_id, address, account_id) VALUES (?1, ?2, ?3)",
    )?;
    for person in item_addresses(raw).unwrap_or_default() {
        let address = address(&person);
        if !address.is_empty() {
            insert.execute(params![id, address, account])?;
        }
    }
    tx.execute(
        "INSERT INTO calendar_item_index(event_id, generation, expansion) VALUES (?1, ?2, ?3)
         ON CONFLICT(event_id) DO UPDATE SET generation = excluded.generation, expansion = excluded.expansion",
        params![id, window.generation, serde_json::to_value(status)?.as_str()],
    )?;
    Ok(())
}

fn ensure_window(tx: &Connection, account: i32, filter: &Filter) -> Result<Window> {
    let mut range = window(tx, account)?;
    let (default_after, default_before) = standard_window();
    let out_of_range = filter.after.is_some_and(|after| after < range.after || after >= range.before)
        || filter.before.is_some_and(|before| before <= range.after || before > range.before);
    if out_of_range {
        let (after, before) = if filter.after.is_none_or(|after| (default_after..default_before).contains(&after))
            && filter.before.is_none_or(|before| before > default_after && before <= default_before)
        {
            (default_after, default_before)
        } else {
            match (filter.after, filter.before) {
                (Some(after), Some(before)) => (after, before),
                (Some(after), None) => (after, after.saturating_add(545 * DAY)),
                (None, Some(before)) => (before.saturating_sub(545 * DAY), before),
                (None, None) => (default_after, default_before),
            }
        };
        ensure!(after < before && before.saturating_sub(after) <= MAX_WINDOW, "calendar window must be within 732 days");
        invalidate(tx, account)?;
        tx.execute(
            "UPDATE calendar_item_window SET zone_data = ?2, begin_at = ?3, end_at = ?4 WHERE account_id = ?1",
            params![account, zone_data_version(), after, before],
        )?;
        range = read_window(tx, account)?;
    }
    Ok(range)
}

fn scan_batch(tx: &Connection, account: i32, range: &Window) -> Result<()> {
    let rows = {
        let mut stmt = tx.prepare_cached(
            "SELECT e.id, e.calendar_id, c.timezone, i.generation, e.uid, e.title,
                    e.start_dt, e.end_dt, e.updated_at, e.data
             FROM calendar_events e JOIN calendars c ON c.id = e.calendar_id
             LEFT JOIN calendar_item_index i ON i.event_id = e.id
             WHERE e.account_id = ?1 AND e.id > ?2 ORDER BY e.id LIMIT ?3",
        )?;
        stmt.query_map(params![account, range.scanned, INDEX_BATCH], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<i64>>(3)?, row.get::<_, String>(4)?, row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?, row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?, row.get::<_, String>(9)?))
        })?.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (id, calendar, zone, generation, uid, title, start, end, updated, data) in &rows {
        if *generation == Some(range.generation) {
            continue;
        }
        let data = serde_json::from_str(data).unwrap_or_default();
        let parse_date = |value: &Option<String>| value.as_deref().and_then(super::parse_stored_dt);
        let raw = davproto::ical::event_to_ics(uid, title.as_deref(), parse_date(start), parse_date(end), parse_date(updated), &data)
            .unwrap_or_default();
        write_window(tx, account, calendar, id, &raw, zone.as_deref(), range)?;
    }
    let last = rows.last().map_or(range.scanned.as_str(), |row| row.0.as_str());
    tx.execute(
        "UPDATE calendar_item_window SET scan_after = ?2, ready = ?3 WHERE account_id = ?1",
        params![account, last, (rows.len() as i64) < INDEX_BATCH],
    )?;
    Ok(())
}

pub async fn query_index(
    conn: &Arc<Mutex<Connection>>, account: i32, filter: Filter, cursor: Option<Cursor>, limit: usize,
) -> Result<Page> {
    if let (Some(after), Some(before)) = (filter.after, filter.before) {
        ensure!(after < before && before.saturating_sub(after) <= MAX_WINDOW, "calendar window must be within 732 days");
    }
    let conn = Arc::clone(conn);
    let needs_index = filter.after.is_some() || filter.before.is_some() || filter.person.is_some();
    tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            {
                let conn = conn.lock().map_err(|error| anyhow::anyhow!("lock error: {error}"))?;
                let tx = conn.unchecked_transaction()?;
                let range = ensure_window(&tx, account, &filter)?;
                if !needs_index || range.ready || Instant::now() >= deadline {
                    let page = read_page(&tx, account, &range, &filter, cursor.as_ref(), limit)?;
                    tx.commit()?;
                    return Ok(page);
                }
                scan_batch(&tx, account, &range)?;
                tx.commit()?;
            }
            std::thread::yield_now();
        }
    }).await?
}

fn read_page(
    conn: &Connection, account: i32, range: &Window, filter: &Filter, cursor: Option<&Cursor>, limit: usize,
) -> Result<Page> {
    let after = filter.after.unwrap_or(range.after);
    let before = filter.before.unwrap_or(range.before);
    let events_state = super::super::changelog::current_state_conn(conn, account, "CalendarEvent")?;
    let cal_state = super::super::changelog::current_state_conn(conn, account, "Calendar")?;
    let state = format!("{events_state}/{cal_state}/{}", range.generation);
    let indexed = filter.after.is_some() || filter.before.is_some() || filter.person.is_some();
    let mut page = Page {
        ids: Vec::new(), total: 0, occurrences: Vec::new(), next: None, state, pending: indexed && !range.ready, after, before,
    };
    if page.pending {
        return Ok(page);
    }
    let cursor = cursor.filter(|cursor| cursor.state == page.state);
    let limit = limit.min(MAX_OCCURRENCES);
    let sql_limit = limit as i64 + 1;
    let calendar = filter.calendar.as_deref();
    let person = filter.person.as_deref().map(address);
    if filter.after.is_none() && filter.before.is_none() {
        let source = if person.is_some() {
            "calendar_item_person p JOIN calendar_events e ON e.id = p.event_id
             WHERE p.account_id = ?1 AND p.address = ?3 AND (?2 IS NULL OR e.calendar_id = ?2)"
        } else {
            "calendar_events e WHERE e.account_id = ?1 AND (?2 IS NULL OR e.calendar_id = ?2) AND ?3 IS NULL"
        };
        page.total = conn.query_row(
            &format!("SELECT COUNT(*) FROM {source}"),
            params![account, calendar, person], |row| row.get(0),
        )?;
        let mut statement = conn.prepare_cached(&format!(
            "SELECT e.id, COALESCE(unixepoch(e.start_dt), -9223372036854775808) AS instant FROM {source}
             AND (COALESCE(unixepoch(e.start_dt), -9223372036854775808), e.id) > (?4, ?5)
             ORDER BY instant, e.id LIMIT ?6",
        ))?;
        let rows = statement.query_map(params![account, calendar, person,
            cursor.map_or(i64::MIN, |c| c.instant), cursor.map_or("", |c| c.id.as_str()), sql_limit],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.len() > limit {
            if let Some((id, instant)) = rows.iter().take(limit).last() {
                page.next = Some(Cursor { instant: *instant, id: id.clone(), original_local_start: String::new(), state: page.state.clone() });
            }
        }
        page.ids = rows.into_iter().take(limit).map(|(id, _)| id).collect();
        return Ok(page);
    }
    ensure!(after < before, "calendar query start must precede end");
    let earliest = after.saturating_sub(range.max_duration);
    let filter_sql = "o.account_id = ?1 AND o.generation = ?2 AND o.instant >= ?3 AND o.instant < ?4
        AND (o.instant >= ?5 OR o.end_at > ?5) AND (?6 IS NULL OR o.calendar_id = ?6)
        AND (?7 IS NULL OR EXISTS (SELECT 1 FROM calendar_item_person p WHERE p.event_id = o.event_id AND p.address = ?7))";
    page.total = conn.query_row(
        &format!("SELECT COUNT(DISTINCT o.event_id) FROM calendar_item_occurrence o WHERE {filter_sql}"),
        params![account, range.generation, earliest, before, after, calendar, person],
        |row| row.get(0),
    )?;
    let mut statement = conn.prepare_cached(&format!(
        "SELECT o.event_id, o.original, o.instant, o.end_at FROM calendar_item_occurrence o WHERE {filter_sql}
         AND (o.instant, o.event_id, o.original) > (?8, ?9, ?10)
         ORDER BY o.instant, o.event_id, o.original LIMIT ?11",
    ))?;
    page.occurrences = statement.query_map(params![
        account, range.generation, earliest, before, after, calendar, person,
        cursor.map_or(i64::MIN, |c| c.instant), cursor.map_or("", |c| c.id.as_str()),
        cursor.map_or("", |c| c.original_local_start.as_str()), sql_limit,
    ], |row| Ok(IndexedOccurrence {
        id: row.get(0)?, original_local_start: row.get(1)?, instant: row.get(2)?, end: row.get(3)?,
    }))?.collect::<rusqlite::Result<_>>()?;
    if page.occurrences.len() > limit {
        page.occurrences.truncate(limit);
        if let Some(last) = page.occurrences.last() {
            page.next = Some(Cursor {
                instant: last.instant, id: last.id.clone(), original_local_start: last.original_local_start.clone(), state: page.state.clone(),
            });
        }
    }
    let mut seen = HashSet::new();
    page.ids = page.occurrences.iter().filter_map(|o| seen.insert(&o.id).then(|| o.id.clone())).collect();
    Ok(page)
}

#[cfg(all(test, not(debug_assertions)))]
#[tokio::test]
async fn calendar_index_ten_thousand_repeating_events_under_20_ms() {
    let dir = tempfile::tempdir().unwrap();
    let conn = Connection::open(dir.path().join("accounts.sqlite")).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;").unwrap();
    conn.execute_batch(super::super::SCHEMA).unwrap();
    conn.execute("INSERT INTO accounts(id,email,password) VALUES(1,'a@example.org','unused')", []).unwrap();
    conn.execute("INSERT INTO calendars(id,account_id,name) VALUES('test',1,'Test')", []).unwrap();
    let start = "20261224T180000Z";
    let raw = format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:repeat\r\nDTSTART:{start}\r\nDURATION:PT15M\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
    let seconds = "2026-12-31T18:00:00Z".parse::<datetime::DateTime<datetime::Utc>>().unwrap().timestamp();
    let filter = || Filter { after: Some(seconds), before: Some(seconds + 3600), ..Filter::default() };
    let tx = conn.unchecked_transaction().unwrap();
    let range = ensure_window(&tx, 1, &filter()).unwrap();
    for n in 0..10_000 {
        let id = format!("item-{n:05}");
        tx.execute(
            "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES(?1,'test',1,?1,?2)",
            params![id, serde_json::json!({davproto::ical::RAW_ICAL_KEY: raw}).to_string()],
        ).unwrap();
        write_window(&tx, 1, "test", &id, &raw, None, &range).unwrap();
    }
    tx.execute("UPDATE calendar_item_window SET ready = 1 WHERE account_id = 1", []).unwrap();
    tx.commit().unwrap();
    let conn = Arc::new(Mutex::new(conn));
    let started = Instant::now();
    let page = query_index(&conn, 1, filter(), None, 50).await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(page.total, 10_000);
    assert_eq!(page.occurrences.len(), 50);
    println!("10,000 repeating events: {elapsed:?}");
    assert!(elapsed < Duration::from_millis(20), "window took {elapsed:?}");
}
