// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::time::Instant;

use anyhow::Result;
use davproto::ical::Schedule;
use rusqlite::{Connection, named_params, params};

use super::item::EventWindow;
use crate::calendar_occurrence::{ExpansionStatus, Occurrence, first_open};

// The exclusive upper bound of the four-digit iCalendar date range, in ms.
pub(crate) const UNDATED: i64 = 253_402_300_800_000;

struct Entry {
    at: Option<i64>,
    original: Option<String>,
}

pub(super) struct Projection {
    kind: &'static str,
    ahead: Option<Entry>,
    past: Option<Entry>,
    stamp: Option<i64>,
}

pub(super) fn project(
    schedule: &Schedule,
    deadline: Instant,
) -> (Option<Projection>, ExpansionStatus) {
    let mut result = Projection {
        kind: schedule.kind,
        ahead: None,
        past: None,
        stamp: schedule.stamp.map(|at| at * 1000),
    };
    let changed = schedule.modified_at.or(schedule.stamp).map(|at| at * 1000);
    let mut status = ExpansionStatus::Complete;
    match schedule.kind {
        "note" => {
            result.past = Some(Entry {
                at: changed,
                original: None,
            })
        }
        "todo" if schedule.finished => {
            result.past = Some(Entry {
                at: schedule.completed_at.map(|at| at * 1000).or(changed),
                original: None,
            });
        }
        "todo" => {
            let repeated = schedule.rule.is_some()
                || !schedule.added.is_empty()
                || !schedule.changes.is_empty();
            let expanded = first_open(schedule, deadline);
            status = expanded.status;
            if let Some(occurrence) = expanded.occurrences.into_iter().next() {
                result.ahead = Some(Entry {
                    at: Some(due_at(schedule, &occurrence) * 1000),
                    original: repeated.then_some(occurrence.original_local_start),
                });
            } else if schedule.start.is_none() {
                result.ahead = Some(Entry {
                    at: Some(UNDATED),
                    original: None,
                });
            }
            if let Some(start) = &schedule.start {
                result.past = schedule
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
                        })
                    })
                    .max_by(|a, b| (a.at, &a.original).cmp(&(b.at, &b.original)));
            }
        }
        _ => return (None, status),
    }
    (Some(result), status)
}

fn due_at(schedule: &Schedule, occurrence: &Occurrence) -> i64 {
    let zones = &schedule.zones;
    if let Some(due) = schedule
        .changes
        .iter()
        .find(|change| {
            schedule
                .start
                .as_ref()
                .and_then(|start| zones.original_key(&change.original, start))
                .as_ref()
                == Some(&occurrence.original_local_start)
        })
        .and_then(|change| change.due.as_ref())
    {
        return zones.instant(due, false).unwrap_or(occurrence.instant);
    }
    if let Some((due, anchor)) = schedule.due.as_ref().zip(schedule.start.as_ref()) {
        // Carry the written offset so DATE and local DUE keep their wall time across DST.
        let offset = due.local().duration_since(anchor.local());
        if let Ok(local) = occurrence.start.local().checked_add(offset)
            && let Some(at) = zones.instant(&due.at(local), false)
        {
            return at;
        }
    }
    occurrence.end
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
                    .or(projection.stamp)
                    .unwrap_or(0)
            }
        };
        tx.prepare_cached(
            "INSERT INTO calendar_item_pim(event_id,account_id,generation,kind,ahead,at,original)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
        )?
        .execute(params![
            id,
            account,
            generation,
            projection.kind,
            ahead,
            at,
            entry.original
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
        SELECT p.event_id,p.kind,p.at,p.original {filter}
        AND (p.at,p.kind,p.event_id) {comparison} (:at,:kind,:id)
        ORDER BY p.at {order},p.kind {order},p.event_id {order} LIMIT :take
     ) SELECT page.event_id,page.kind,page.at,page.original,e.calendar_id,COALESCE(c.timezone,a.zone),e.data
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
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(PimPage { rows, total })
}
