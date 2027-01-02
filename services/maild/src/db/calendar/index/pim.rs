// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::time::Instant;

use anyhow::Result;
use davproto::ical::{Change, Schedule, WrittenTime};
use rusqlite::{Connection, named_params, params};

use super::item::EventWindow;
use crate::calendar_occurrence::{ExpansionStatus, first_open};

// The exclusive upper bound of the four-digit iCalendar date range, in ms.
pub(crate) const UNDATED: i64 = 253_402_300_800_000;

struct Entry {
    at: Option<i64>,
    original: Option<String>,
    due: Option<WrittenTime>,
}

pub(super) struct Projection {
    kind: &'static str,
    /// The date of the row ahead is the best guess, not the series' own answer.
    limited: bool,
    ahead: Option<Entry>,
    past: Option<Entry>,
}

pub(super) fn project(
    schedule: &Schedule,
    deadline: Instant,
) -> (Option<Projection>, ExpansionStatus) {
    let mut result = Projection {
        kind: schedule.kind,
        limited: false,
        ahead: None,
        past: None,
    };
    let changed = schedule.modified_at.or(schedule.stamp).map(|at| at * 1000);
    let mut status = ExpansionStatus::Complete;
    match schedule.kind {
        "note" => {
            result.past = Some(Entry {
                at: changed,
                original: None,
                due: None,
            })
        }
        "todo" if schedule.finished => {
            let whole = Entry {
                at: schedule.completed_at.map(|at| at * 1000).or(changed),
                original: None,
                due: schedule.due.clone(),
            };
            result.past = Some(match last_done(schedule, changed) {
                Some(done) if done.at > whole.at => done,
                _ => whole,
            });
        }
        "todo" => {
            let repeated = schedule.rule.is_some()
                || !schedule.added.is_empty()
                || !schedule.changes.is_empty();
            let expanded = first_open(schedule, deadline);
            status = expanded.status;
            result.limited = status != ExpansionStatus::Complete;
            result.past = last_done(schedule, changed);
            if let Some(occurrence) = expanded.occurrences.into_iter().next() {
                let change = schedule.start.as_ref().and_then(|start| {
                    schedule.changes.iter().find(|change| {
                        schedule
                            .zones
                            .original_key(&change.original, start)
                            .as_ref()
                            == Some(&occurrence.original_local_start)
                    })
                });
                let due = written_due(
                    schedule,
                    change,
                    &occurrence.start,
                    occurrence.duration.as_deref(),
                );
                let at = due
                    .as_ref()
                    .and_then(|time| schedule.zones.instant(time, false));
                result.ahead = Some(Entry {
                    at: Some(at.unwrap_or(occurrence.end) * 1000),
                    original: repeated.then_some(occurrence.original_local_start),
                    due,
                });
            } else if result.limited || result.past.is_none() {
                // Only a series read to its end with something done is over.
                // Any other open to-do stays ahead, at its own date.
                let due = schedule.start.as_ref().and_then(|start| {
                    written_due(schedule, None, start, schedule.duration.as_deref())
                });
                let at = due.as_ref().or(schedule.start.as_ref()).and_then(|time| {
                    let zones = &schedule.zones;
                    zones
                        .instant(time, false)
                        .or_else(|| zones.instant(&WrittenTime::Utc(time.local()), false))
                });
                result.ahead = Some(Entry {
                    at: Some(at.map_or(UNDATED, |at| at * 1000)),
                    original: None,
                    due,
                });
            }
        }
        _ => return (None, status),
    }
    (Some(result), status)
}

fn last_done(schedule: &Schedule, changed: Option<i64>) -> Option<Entry> {
    let start = schedule.start.as_ref()?;
    schedule
        .changes
        .iter()
        .filter(|change| change.finished)
        .filter_map(|change| {
            let original = schedule.zones.original_key(&change.original, start)?;
            let at = change
                .completed_at
                .or(change.modified_at)
                .map(|at| at * 1000)
                .or(changed);
            Some(Entry {
                at,
                original: Some(original),
                due: written_due(
                    schedule,
                    Some(change),
                    change.start.as_ref().unwrap_or(&change.original),
                    change.duration.as_deref().or(schedule.duration.as_deref()),
                ),
            })
        })
        .max_by(|a, b| (a.at, &a.original).cmp(&(b.at, &b.original)))
}

fn written_due(
    schedule: &Schedule,
    change: Option<&Change>,
    start: &WrittenTime,
    duration: Option<&str>,
) -> Option<WrittenTime> {
    let zones = &schedule.zones;
    if let Some(due) = change.and_then(|change| change.due.clone()) {
        return Some(due);
    }
    if let Some((due, anchor)) = schedule.due.as_ref().zip(schedule.start.as_ref()) {
        // Carry the written offset so DATE and local DUE keep their wall time across DST.
        let offset = due.local().duration_since(anchor.local());
        return start
            .local()
            .checked_add(offset)
            .ok()
            .map(|local| due.at(local));
    }
    zones.local_at(zones.end_after(start, duration?, false)?, start)
}

pub(super) fn write(
    tx: &Connection,
    account: i32,
    id: &str,
    generation: i64,
    projection: Option<Projection>,
) -> Result<()> {
    tx.execute("DELETE FROM calendar_item_pim WHERE event_id=?1", [id])?;
    let Some(projection) = projection else {
        return Ok(());
    };
    for (ahead, entry) in [(true, projection.ahead), (false, projection.past)] {
        let Some(entry) = entry else { continue };
        let at = match entry.at {
            Some(at) => at,
            None => {
                let updated: Option<String> = tx.query_row(
                    "SELECT updated_at FROM calendar_events WHERE account_id=?1 AND id=?2",
                    params![account, id],
                    |row| row.get(0),
                )?;
                updated
                    .as_deref()
                    .and_then(super::super::parse_stored_dt)
                    .map(|time| time.timestamp_millis())
                    .unwrap_or(0)
            }
        };
        tx.prepare_cached(
            "INSERT INTO calendar_item_pim(event_id,account_id,generation,kind,ahead,at,original,written_due,limited)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )?
        .execute(params![
            id,
            account,
            generation,
            projection.kind,
            ahead,
            at,
            entry.original,
            entry.due.map(|time| time.json().to_string()),
            ahead && projection.limited
        ])?;
    }
    Ok(())
}

pub(crate) struct PimRow {
    pub id: String,
    pub kind: String,
    pub at: i64,
    pub original: Option<String>,
    pub calendar: String,
    pub zone: Option<String>,
    pub data: String,
    pub due: Option<String>,
    pub limited: bool,
}

#[derive(Default)]
pub(crate) struct PimPage {
    pub rows: Vec<PimRow>,
    pub total: i64,
}

pub(crate) struct Scope<'a> {
    pub people: &'a str,
    pub ahead: bool,
    pub todos: bool,
    pub notes: bool,
    pub undated: bool,
    pub cursor: Option<(i64, &'a str, &'a str)>,
    pub take: usize,
}

pub(crate) fn pim_page(
    conn: &Connection,
    account: i32,
    window: &EventWindow,
    scope: Scope<'_>,
) -> Result<PimPage> {
    if !scope.todos && !scope.notes {
        return Ok(PimPage::default());
    }
    let filter = "FROM calendar_item_pim p
        WHERE p.account_id=:account AND p.generation=:generation AND p.ahead=:ahead
          AND ((p.kind='todo' AND :todos) OR (p.kind='note' AND :notes))
          AND (:undated OR p.at<>:undated_at)
          AND (:people='[]' OR p.event_id IN (SELECT event_id FROM calendar_item_person
              WHERE account_id=:account AND address IN (SELECT value FROM json_each(:people))))";
    let bindings = named_params! {
        ":account": account, ":generation": window.generation, ":ahead": scope.ahead,
        ":todos": scope.todos, ":notes": scope.notes, ":undated": scope.undated,
        ":undated_at": UNDATED, ":people": scope.people,
    };
    let total = if scope.cursor.is_none() {
        conn.prepare_cached(&format!("SELECT count(*) {filter}"))?
            .query_row(bindings, |row| row.get(0))?
    } else {
        0
    };
    let (comparison, order, bound) = if scope.ahead {
        (">", "ASC", i64::MIN)
    } else {
        ("<", "DESC", i64::MAX)
    };
    let (at, kind, id) = scope.cursor.unwrap_or((bound, "", ""));
    let sql = format!("WITH page AS MATERIALIZED (
        SELECT p.event_id,p.kind,p.at,p.original,p.written_due,p.limited {filter}
        AND (p.at,p.kind,p.event_id) {comparison} (:at,:kind,:id)
        ORDER BY p.at {order},p.kind {order},p.event_id {order} LIMIT :take
     ) SELECT page.event_id,page.kind,page.at,page.original,e.calendar_id,COALESCE(c.timezone,a.zone),e.data,page.written_due,page.limited
       FROM page JOIN calendar_events e ON e.id=page.event_id AND e.account_id=:account
       JOIN calendars c ON c.id=e.calendar_id AND c.account_id=:account
       JOIN accounts a ON a.id=:account");
    let mut page_bindings = bindings.to_vec();
    let take = scope.take as i64;
    page_bindings.extend(named_params! {":at": at, ":kind": kind, ":id": id, ":take": take});
    let rows = conn
        .prepare_cached(&sql)?
        .query_map(page_bindings.as_slice(), |row| {
            Ok(PimRow {
                id: row.get(0)?,
                kind: row.get(1)?,
                at: row.get(2)?,
                original: row.get(3)?,
                calendar: row.get(4)?,
                zone: row.get(5)?,
                data: row.get(6)?,
                due: row.get(7)?,
                limited: row.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(PimPage { rows, total })
}
