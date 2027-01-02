// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;

struct SourceRow {
    id: String,
    source: Result<SourceEvent>,
    was_unsupported: bool,
    retry_data: Option<String>,
}

struct SourceEvent {
    event: super::super::CalendarEvent,
    zone: Option<String>,
    raw: String,
    participation: ParticipationByItem,
}

pub(super) struct Source {
    rows: Vec<SourceRow>,
    exhausted: bool,
    retrying: bool,
}

impl Source {
    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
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
    retry_before: i64,
    mut expired: impl FnMut() -> bool,
) -> Result<Source> {
    let retrying = range.ready;
    let condition = if retrying {
        "i.generation=?3 AND i.expansion='timedOut' AND i.retry_at<=?2"
    } else {
        "e.id>?2 AND i.generation IS NOT ?3"
    };
    let mut stmt = db.prepare_cached(&format!(
        "SELECT e.id, e.calendar_id, e.account_id, e.uid, e.data, e.title,
                e.start_dt, e.end_dt, e.updated_at, NULL, COALESCE(c.timezone,a.zone), i.expansion
         FROM calendar_events e JOIN calendars c ON c.id=e.calendar_id AND c.account_id=e.account_id
         JOIN accounts a ON a.id=e.account_id
         LEFT JOIN calendar_item_index i ON i.event_id=e.id
         WHERE e.account_id=?1 AND {condition} ORDER BY e.id LIMIT ?4",
    ))?;
    let mut records = if retrying {
        stmt.query(params![account, retry_before, range.generation, 1])?
    } else {
        stmt.query(params![
            account,
            range.scanned,
            range.generation,
            INDEX_BATCH
        ])?
    };
    let mut rows = Vec::new();
    while rows.is_empty() || !expired() {
        let Some(row) = records.next()? else {
            let exhausted = rows.len() < INDEX_BATCH as usize;
            return Ok(Source {
                rows,
                exhausted,
                retrying,
            });
        };
        let stored = (|| -> Result<_> {
            let event = super::super::row_to_event(row)?;
            let zone = row.get(10)?;
            let raw = event.document()?;
            Ok((event, zone, raw))
        })();
        let source = match stored {
            Ok((event, zone, raw)) => {
                let participation = participation(db, account, &raw)?;
                Ok(SourceEvent {
                    event,
                    zone,
                    raw,
                    participation,
                })
            }
            Err(error) => Err(error),
        };
        rows.push(SourceRow {
            id: row.get(0)?,
            was_unsupported: row.get_ref(11)?.as_str().ok() == Some("unsupportedRule"),
            retry_data: if retrying { Some(row.get(4)?) } else { None },
            source,
        });
    }
    Ok(Source {
        rows,
        exhausted: false,
        retrying,
    })
}

struct BuiltRow {
    id: String,
    rebuilt: Result<RebuildRow>,
    was_unsupported: bool,
    retry_data: Option<String>,
}

pub(super) struct Built {
    rows: Vec<BuiltRow>,
    exhausted: bool,
    retrying: bool,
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
                retrying: source.retrying,
            };
        }
        let rebuilt = row.source.and_then(
            |SourceEvent {
                 event,
                 zone,
                 raw,
                 participation,
             }| {
                let needs_document = davproto::ical::raw_ical(&event.data)?.is_none();
                let parsed = davproto::ical::parse_dav_ics(&raw, zone.as_deref())?;
                let mut built = prepare(
                    &raw,
                    zone.as_deref(),
                    range,
                    (source.retrying || !first).then_some(deadline),
                    participation,
                );
                // The ready frame covers everything already ringing in this batch.
                if let Some(times) = &mut built.alarm {
                    times.advance();
                }
                Ok(RebuildRow {
                    event,
                    parsed,
                    built,
                    needs_document,
                })
            },
        );
        if !first && expired() {
            return Built {
                rows,
                exhausted: false,
                retrying: source.retrying,
            };
        }
        rows.push(BuiltRow {
            id: row.id,
            rebuilt,
            was_unsupported: row.was_unsupported,
            retry_data: row.retry_data,
        });
    }
    Built {
        rows,
        exhausted: source.exhausted,
        retrying: source.retrying,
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
    if built.retrying {
        let Some(row) = built.rows.into_iter().next() else {
            return Ok(false);
        };
        let current: bool = tx.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM calendar_events e JOIN calendar_item_index i ON i.event_id=e.id
             WHERE e.account_id=?1 AND e.id=?2 AND i.generation=?3 AND e.data=?4 AND i.expansion='timedOut')",
        )?.query_row(params![account, row.id, range.generation, row.retry_data], |r| r.get(0))?;
        if !current {
            return Ok(false);
        }
        if row.rebuilt.as_ref().is_ok_and(|row| row.built.timed_out()) {
            // Keep the partial index and try again later, but not for ever.
            tx.execute(
                "UPDATE calendar_item_index SET retries=retries+1,
                     retry_at=CASE WHEN retries+1<?3 THEN ?2 END,
                     expansion=CASE WHEN retries+1<?3 THEN expansion ELSE 'limit' END
                 WHERE event_id=?1",
                params![
                    row.id,
                    datetime::Utc::now().timestamp_millis() + RETRY_DELAY_MS,
                    MAX_RETRIES
                ],
            )?;
            return Ok(false);
        }
        write_row(
            tx,
            account,
            range,
            &row.id,
            row.rebuilt,
            row.was_unsupported,
        )?;
        return Ok(true);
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
                    alarm: None,
                    expanded: None,
                    people: None,
                    pim: None,
                    participation: ParticipationByItem::default(),
                    answer: None,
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
    let source = read(&db, 1, &range, 0, || false).unwrap();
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
#[ignore = "measures a 10,000-event index upgrade"]
fn calendar_participation_upgrade_10k() {
    use ::props::sqlite::{JsonValuesMapping, SqliteTableMapping};
    use datetime::{DateTime, Utc};

    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("calendar.sqlite")).unwrap();
    db.execute_batch(crate::db::SCHEMA).unwrap();
    JsonValuesMapping::new(crate::props::aliases::namespace_name())
        .bootstrap(&db)
        .unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         INSERT INTO accounts(id,email,password) VALUES(1,'owner@example.org','unused');
         INSERT INTO calendars(id,account_id,name) VALUES('cal',1,'Test');
         INSERT INTO __props_values(namespace,key,value_json)
         VALUES('aliases','team@example.org','{\"targets\":[\"another@example.org\",\"owner@example.org\"]}');",
    ).unwrap();
    let range = window(&db, 1).unwrap();
    let tx = db.unchecked_transaction().unwrap();
    let (start, _) = standard_window();
    for n in 0..10_000 {
        let id = format!("event-{n:05}");
        let clock = DateTime::<Utc>::from_timestamp(start + DAY * 179 + n * 300, 0)
            .unwrap()
            .format("%Y%m%dT%H%M%SZ");
        let (address, answer) = match n % 4 {
            0 => ("owner@example.org", "ACCEPTED"),
            1 => ("team@example.org", "DECLINED"),
            2 => ("owner@example.org", "TENTATIVE"),
            _ => ("other@example.org", "DECLINED"),
        };
        let rule = if n < 1_000 {
            "RRULE:FREQ=WEEKLY;COUNT=12\r\n"
        } else {
            ""
        };
        let alarm = if n < 2_000 {
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\n"
        } else {
            ""
        };
        let raw = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{id}\r\nDTSTART:{clock}\r\nDURATION:PT1H\r\n{rule}ORGANIZER:mailto:host@example.org\r\nATTENDEE;PARTSTAT={answer}:mailto:{address}\r\n{alarm}END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let data = serde_json::json!({(davproto::ical::RAW_ICAL_KEY):raw}).to_string();
        tx.prepare_cached(
            "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data)
            VALUES(?1,'cal',1,?1,?2)",
        )
        .unwrap()
        .execute(params![id, data])
        .unwrap();
        let built = prepare(&raw, None, &range, None, ParticipationByItem::default());
        write_prepared(&tx, 1, "cal", &id, &range, built).unwrap();
    }
    tx.execute(
        "UPDATE calendar_item_window SET ready=1, zone_data='10/test/UTC'",
        [],
    )
    .unwrap();
    tx.commit().unwrap();

    let start = Instant::now();
    let mut longest = Duration::ZERO;
    let mut batches = 0;
    loop {
        let range = window(&db, 1).unwrap();
        let clock = Instant::now();
        let source = read(&db, 1, &range, 0, || clock.elapsed() >= FOREGROUND_TIME).unwrap();
        longest = longest.max(clock.elapsed());
        let deadline = Instant::now() + FOREGROUND_TIME;
        let built = build(source, &range, deadline, || Instant::now() >= deadline);
        let clock = Instant::now();
        let tx = db.unchecked_transaction().unwrap();
        let ready = apply(&tx, 1, &range, built, clock + FOREGROUND_TIME).unwrap();
        tx.commit().unwrap();
        longest = longest.max(clock.elapsed());
        batches += 1;
        if ready {
            break;
        }
    }
    println!(
        "10,000 events: {:?} elapsed, {batches} batches, longest database phase {longest:?}",
        start.elapsed()
    );
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM calendar_item_index WHERE answer='no' AND last_end IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 2_500);
}

#[cfg(test)]
#[test]
fn timed_out_series_retry_without_blocking_other_rows() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(crate::db::SCHEMA).unwrap();
    db.execute_batch(
        "INSERT INTO accounts(id,email,password) VALUES(1,'owner@example.org','unused');
         INSERT INTO calendars(id,account_id,name) VALUES('cal',1,'Test');
         INSERT INTO calendar_item_window(account_id,generation,zone_data,begin_at,end_at,ready)
         VALUES (1,1,'test',1704067200,1706745600,1);",
    )
    .unwrap();
    let range = read_window(&db, 1).unwrap();
    for (kind, id) in [("VEVENT", "event"), ("VTODO", "todo")] {
        let raw = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:{kind}\r\nUID:{id}\r\nDTSTART:20240101T080000Z\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEND:{kind}\r\nEND:VCALENDAR\r\n"
        );
        let data = serde_json::json!({(davproto::ical::RAW_ICAL_KEY):raw});
        db.execute("INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES(?1,'cal',1,?1,?2)",
            params![id,data.to_string()]).unwrap();
        let expired = prepare(
            &raw,
            None,
            &range,
            Some(Instant::now()),
            ParticipationByItem::default(),
        );
        assert!(expired.timed_out());
        write_prepared(&db, 1, "cal", id, &range, expired).unwrap();
    }
    assert!(read_window(&db, 1).unwrap().retry_due);
    let guessed = || -> bool {
        db.query_row(
            "SELECT limited FROM calendar_item_pim WHERE event_id='todo' AND ahead",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert!(guessed());
    let apply_retry = |deadline| {
        let source = read(&db, 1, &range, 0, || false).unwrap();
        assert_eq!(source.rows.len(), 1);
        apply(
            &db,
            1,
            &range,
            build(source, &range, deadline, || false),
            deadline,
        )
        .unwrap()
    };
    assert!(!apply_retry(Instant::now()));
    assert!(apply_retry(Instant::now() + BATCH_TIME));
    assert!(!guessed());
    assert!(!read_window(&db, 1).unwrap().retry_due);
    db.execute(
        "UPDATE calendar_item_index SET retry_at=0 WHERE event_id='event'",
        [],
    )
    .unwrap();
    assert!(apply_retry(Instant::now() + BATCH_TIME));
    let dates: i64 = db
        .query_row(
            "SELECT count(*) FROM calendar_item_occurrence WHERE event_id='event'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(dates, 3);

    db.execute(
        "UPDATE calendar_item_index SET expansion='timedOut' WHERE event_id='event'",
        [],
    )
    .unwrap();
    for tries in 1..=MAX_RETRIES {
        db.execute(
            "UPDATE calendar_item_index SET retry_at=0 WHERE event_id='event'",
            [],
        )
        .unwrap();
        assert!(!apply_retry(Instant::now()));
        let (expansion, again): (String, bool) = db
            .query_row(
                "SELECT expansion,retry_at IS NOT NULL FROM calendar_item_index WHERE event_id='event'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let last = tries == MAX_RETRIES;
        assert_eq!(expansion, if last { "limit" } else { "timedOut" });
        assert_eq!(again, !last);
    }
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
    let source = read(&db, 1, &range, 0, || false).unwrap();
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
    let source = read(&db, 1, &range, 0, || false).unwrap();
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
