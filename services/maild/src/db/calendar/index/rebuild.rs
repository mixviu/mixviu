// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;

struct SourceRow {
    id: String,
    source: Result<(super::super::CalendarEvent, Option<String>)>,
    was_unsupported: bool,
}

pub(super) struct Source {
    rows: Vec<SourceRow>,
    exhausted: bool,
}

struct RebuildRow {
    event: super::super::CalendarEvent,
    parsed: davproto::ical::ParsedEvent,
    built: Prepared,
    needs_document: bool,
}

pub(super) fn read(
    db: &Connection,
    account: i32,
    range: &Window,
    mut expired: impl FnMut() -> bool,
) -> Result<Source> {
    let mut stmt = db.prepare_cached(
        "SELECT e.id, e.calendar_id, e.account_id, e.uid, e.data, e.title,
                e.start_dt, e.end_dt, e.updated_at, NULL, COALESCE(c.timezone,a.zone), i.expansion
         FROM calendar_events e JOIN calendars c ON c.id=e.calendar_id AND c.account_id=e.account_id
         JOIN accounts a ON a.id=e.account_id
         LEFT JOIN calendar_item_index i ON i.event_id=e.id
         WHERE e.account_id=?1 AND e.id>?2 AND i.generation IS NOT ?3 ORDER BY e.id LIMIT ?4",
    )?;
    let mut records = stmt.query(params![
        account,
        range.scanned,
        range.generation,
        INDEX_BATCH
    ])?;
    let mut rows = Vec::new();
    while rows.is_empty() || !expired() {
        let Some(row) = records.next()? else {
            let exhausted = rows.len() < INDEX_BATCH as usize;
            return Ok(Source { rows, exhausted });
        };
        rows.push(SourceRow {
            id: row.get(0)?,
            was_unsupported: row.get_ref(11)?.as_str().ok() == Some("unsupportedRule"),
            source: super::super::row_to_event(row)
                .and_then(|event| Ok((event, row.get(10)?)))
                .map_err(Into::into),
        });
    }
    Ok(Source {
        rows,
        exhausted: false,
    })
}

struct BuiltRow {
    id: String,
    rebuilt: Result<RebuildRow>,
    was_unsupported: bool,
}

pub(super) struct Built {
    rows: Vec<BuiltRow>,
    exhausted: bool,
}

pub(super) fn build(
    source: Source,
    range: &Window,
    deadline: Instant,
    mut expired: impl FnMut() -> bool,
) -> Built {
    let mut rows = Vec::with_capacity(source.rows.len());
    for row in source.rows {
        let first = rows.is_empty();
        if !first && expired() {
            return Built {
                rows,
                exhausted: false,
            };
        }
        let rebuilt = row.source.and_then(|(event, zone)| {
            let needs_document = davproto::ical::raw_ical(&event.data)?.is_none();
            let raw = event.document()?;
            let parsed = davproto::ical::parse_dav_ics(&raw, zone.as_deref())?;
            let built = prepare(&raw, zone.as_deref(), range, (!first).then_some(deadline));
            Ok(RebuildRow {
                event,
                parsed,
                built,
                needs_document,
            })
        });
        if !first && expired() {
            return Built {
                rows,
                exhausted: false,
            };
        }
        rows.push(BuiltRow {
            id: row.id,
            rebuilt,
            was_unsupported: row.was_unsupported,
        });
    }
    Built {
        rows,
        exhausted: source.exhausted,
    }
}

/// If a writer replaced a row while it was being expanded, that write has
/// already indexed its own version. A zone change invalidates the whole batch.
pub(super) fn apply(
    tx: &Connection,
    account: i32,
    range: &Window,
    built: Built,
    deadline: Instant,
) -> Result<bool> {
    if read_window(tx, account)?.generation != range.generation {
        return Ok(false);
    }
    let mut last = range.scanned.clone();
    let mut exhausted = built.exhausted;
    for row in built.rows {
        if last != range.scanned && Instant::now() >= deadline {
            exhausted = false;
            break;
        }
        let current = tx.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM calendar_events e LEFT JOIN calendar_item_index i ON i.event_id=e.id
             WHERE e.account_id=?1 AND e.id=?2 AND i.generation IS NOT ?3)",
        )?.query_row(params![account, row.id, range.generation], |r| r.get(0))?;
        if current {
            write_row(
                tx,
                account,
                range,
                &row.id,
                row.rebuilt,
                row.was_unsupported,
            )?;
        }
        last = row.id;
    }
    tx.execute(
        "UPDATE calendar_item_window SET scan_after=?2, ready=?3 WHERE account_id=?1",
        params![account, last, exhausted],
    )?;
    Ok(exhausted)
}

fn write_row(
    tx: &Connection,
    account: i32,
    range: &Window,
    id: &str,
    row: Result<RebuildRow>,
    was_unsupported: bool,
) -> Result<()> {
    let RebuildRow {
        mut event,
        parsed,
        built,
        needs_document,
    } = match row {
        Ok(row) => row,
        Err(error) => {
            if !was_unsupported {
                tracing::warn!(account, event_id = %id, %error, "unreadable calendar item");
            }
            return write_prepared(
                tx,
                account,
                "",
                id,
                range,
                Prepared {
                    expanded: None,
                    people: None,
                    pim: None,
                },
            );
        }
    };
    let start = parsed.start.map(|time| time.to_rfc3339());
    let end = parsed.end.map(|time| time.to_rfc3339());
    if needs_document || start != event.start_dt || end != event.end_dt {
        tx.execute(
            "INSERT OR IGNORE INTO calendar_dav_etag(event_id, etag) VALUES (?1, ?2)",
            params![id, event.etag()],
        )?;
    }
    if needs_document {
        if !event.data.is_object() {
            event.data = serde_json::json!({});
        }
        let key = davproto::ical::RAW_ICAL_KEY;
        event.data[key] = parsed.data[key].clone();
        tx.execute(
            "UPDATE calendar_events SET data=?3 WHERE account_id=?1 AND id=?2",
            params![account, id, serde_json::to_string(&event.data)?],
        )?;
    }
    tx.execute(
        "UPDATE calendar_events SET start_dt=?3, end_dt=?4 WHERE account_id=?1 AND id=?2",
        params![account, id, start, end],
    )?;
    write_prepared(tx, account, &event.calendar_id, id, range, built)
}

#[cfg(test)]
#[test]
fn rebuild_includes_a_calendar_event_without_an_index_row() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(crate::db::SCHEMA).unwrap();
    db.execute_batch(
        "INSERT INTO accounts(id,email,password) VALUES(1,'owner@example.org','unused');
         INSERT INTO calendars(id,account_id,name) VALUES('cal',1,'Test');
         INSERT INTO calendar_events(id,calendar_id,account_id,uid,data)
             VALUES('e','cal',1,'e','{}');",
    )
    .unwrap();
    let range = window(&db, 1).unwrap();
    let source = read(&db, 1, &range, || false).unwrap();
    assert_eq!(source.rows.len(), 1);
    let deadline = Instant::now() + Duration::from_secs(2);
    let built = build(source, &range, deadline, || false);
    assert!(apply(&db, 1, &range, built, deadline).unwrap());
    let indexed: i64 = db
        .query_row(
            "SELECT generation FROM calendar_item_index WHERE event_id='e'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexed, range.generation);
}

#[cfg(test)]
#[test]
fn old_rebuild_work_cannot_overwrite_an_edit_or_a_new_zone() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(crate::db::SCHEMA).unwrap();
    db.execute_batch(
        "INSERT INTO accounts(id,email,password) VALUES(1,'owner@example.org','unused');
         INSERT INTO calendars(id,account_id,name) VALUES('cal',1,'Test');
         INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES('e','cal',1,'e','{}');",
    ).unwrap();
    let range = window(&db, 1).unwrap();
    let source = read(&db, 1, &range, || false).unwrap();
    let edited = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:e\r\nDTSTART:20261231T100000Z\r\nSUMMARY:Edited\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let expected = serde_json::json!({(davproto::ical::RAW_ICAL_KEY):edited}).to_string();
    db.execute(
        "UPDATE calendar_events SET data=?1 WHERE id='e' AND account_id=1",
        [&expected],
    )
    .unwrap();
    super::write(&db, 1, "cal", "e", edited, None).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let built = build(source, &range, deadline, || false);
    assert!(apply(&db, 1, &range, built, deadline).unwrap());
    let actual: String = db
        .query_row(
            "SELECT data FROM calendar_events WHERE id='e' AND account_id=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(actual, expected);
    let source = read(&db, 1, &range, || false).unwrap();
    super::invalidate(&db, 1).unwrap();
    assert!(
        !apply(
            &db,
            1,
            &range,
            build(source, &range, deadline, || false),
            deadline
        )
        .unwrap()
    );
    assert!(!read_window(&db, 1).unwrap().ready);
}
