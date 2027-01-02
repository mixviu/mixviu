// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Series lookups for the combined list. These reads never expand a rule.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, named_params};

use super::{UNKNOWN_GUESTS, window};

pub(crate) struct EventWindow {
    pub from: i64,
    pub to: i64,
    pub pending: bool,
    pub retry_due: bool,
    pub limited: bool,
    pub(super) generation: i64,
}

pub(crate) fn event_window(
    conn: &Connection,
    account: i32,
    people: &str,
    events: bool,
) -> Result<EventWindow> {
    let range = window(conn, account)?;
    let limited = events && conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM calendar_item_index i JOIN calendar_events e ON e.id=i.event_id
         WHERE e.account_id=?1 AND i.generation=?2 AND i.expansion IN ('limit','timedOut','unsupportedRule','unknownZone')
         AND (?3='[]' OR EXISTS(SELECT 1 FROM calendar_item_person p
             WHERE p.account_id=?1 AND p.event_id=e.id
             AND (p.address=?4 OR p.address IN (SELECT value FROM json_each(?3))))))",
        rusqlite::params![account, range.generation, people, UNKNOWN_GUESTS],
        |row| row.get(0),
    )?;
    Ok(EventWindow {
        from: range.after * 1000,
        to: range.before * 1000,
        pending: !range.ready,
        retry_due: range.retry_due,
        limited,
        generation: range.generation,
    })
}

pub(crate) struct EventRow {
    pub id: String,
    pub at: i64,
    pub original: String,
    pub start: String,
    pub duration: Option<String>,
    pub calendar: String,
    pub zone: Option<String>,
    pub data: String,
    pub answer: Option<String>,
    pub unread: bool,
}

pub(crate) struct EventPage {
    pub rows: Vec<EventRow>,
    pub total: Option<i64>,
    pub next_end: Option<i64>,
}

const SERIES: &str = "FROM calendar_events e
    JOIN calendar_item_index i ON i.event_id=e.id AND i.generation=:generation
    WHERE e.account_id=:account AND {eligible}
      AND (:people='[]' OR e.id IN (
          SELECT p.event_id FROM calendar_item_person p
          WHERE p.account_id=:account AND p.address IN (SELECT value FROM json_each(:people))))";

const FIRST: &str = "s.instant>=:now-i.span AND s.end_at>:now ORDER BY s.instant, s.original";
const LAST: &str = "s.instant<=:now AND s.end_at<=:now ORDER BY s.instant DESC, s.original DESC";

pub(crate) fn event_page(
    conn: &Connection,
    account: i32,
    window: &EventWindow,
    people: &str,
    now_ms: i64,
    ahead: bool,
    (cursor, take): (Option<(i64, &str, &str)>, usize),
) -> Result<EventPage> {
    if now_ms < window.from || now_ms >= window.to {
        return Ok(EventPage {
            rows: Vec::new(),
            total: cursor.is_none().then_some(0),
            next_end: None,
        });
    }
    // End instants are integral seconds. An event ending this second has ended.
    let now = now_ms.div_euclid(1000);
    let (eligible, pick, comparison, order) = if ahead {
        ("i.last_end>:now", FIRST, ">", "ASC")
    } else {
        ("i.first_end<=:now", LAST, "<", "DESC")
    };
    let series = SERIES.replace("{eligible}", eligible);
    let scope = named_params! {
        ":account": account, ":generation": window.generation, ":people": people, ":now": now,
    };
    let total = if cursor.is_none() {
        Some(
            conn.query_row(&format!("SELECT COUNT(*) {series}"), scope, |row| {
                row.get(0)
            })?,
        )
    } else {
        None
    };
    let next_end = if ahead && cursor.is_none() && people == "[]" {
        conn.query_row(
            "SELECT o.end_at FROM calendar_item_occurrence o INDEXED BY idx_calendar_item_end
             JOIN calendar_item_index i ON i.event_id=o.event_id AND i.generation=o.generation
             WHERE o.account_id=?1 AND o.generation=?2 AND o.end_at>?3 AND i.last_end IS NOT NULL
             ORDER BY o.end_at LIMIT 1",
            rusqlite::params![account, window.generation, now],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .map(|end| end * 1000)
    } else if ahead && cursor.is_none() {
        conn.query_row(
            &format!(
                "SELECT MIN((SELECT s.end_at FROM calendar_item_occurrence s INDEXED BY idx_calendar_series_end
                    WHERE s.account_id=:account AND s.event_id=e.id AND s.generation=:generation
                    AND s.end_at>:now ORDER BY s.end_at LIMIT 1)) {series}"
            ),
            scope,
            |row| row.get::<_, Option<i64>>(0),
        )?
        .map(|end| end * 1000)
    } else {
        None
    };
    let sql = page_sql(&series, pick, comparison, order);
    let (key_at, key_kind, key_id) =
        cursor.unwrap_or((if ahead { i64::MIN } else { i64::MAX }, "", ""));
    let mut statement = conn.prepare_cached(&sql)?;
    let bindings = named_params! {
        ":account": account, ":generation": window.generation, ":people": people,
        ":now": now, ":key_at": key_at, ":key_kind": key_kind, ":key_id": key_id, ":take": take as i64,
    };
    #[cfg(all(test, not(debug_assertions)))]
    crate::jmap::item_query_page_plan(
        conn,
        if ahead {
            "calendar ahead"
        } else {
            "calendar past"
        },
        &sql,
        bindings,
    );
    let rows = statement
        .query_map(bindings, |row| {
            Ok(EventRow {
                id: row.get(0)?,
                at: row.get(1)?,
                original: row.get(2)?,
                start: row.get(3)?,
                duration: row.get(4)?,
                calendar: row.get(5)?,
                zone: row.get(6)?,
                data: row.get(7)?,
                answer: row.get(8)?,
                unread: row.get(9)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(EventPage {
        rows,
        total,
        next_end,
    })
}

#[cfg(all(test, not(debug_assertions)))]
pub(crate) fn fill_benchmark_events(conn: &Connection, now: i64, person: &str) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    let window = window(&tx, 1)?;
    for n in 0..10_000 {
        let id = uuid::Uuid::from_u128(n as u128 + 1).to_string();
        let alarm = if n < 2_000 {
            // One full page ringing and another 1,800 waiting.
            let at = if n < 200 { now - 60 } else { now + 86_400 };
            let trigger = datetime::DateTime::<datetime::Utc>::from_timestamp(at, 0)
                .unwrap()
                .format("%Y%m%dT%H%M%SZ");
            format!(
                "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:{trigger}\r\nDESCRIPTION:Reminder\r\nEND:VALARM\r\n"
            )
        } else {
            String::new()
        };
        let (relative, rule) = match n {
            0..100 => (-120 * super::DAY, "RRULE:FREQ=DAILY;COUNT=725\r\n"),
            100..3334 => (-75 * super::DAY, "RRULE:FREQ=WEEKLY;COUNT=60\r\n"),
            _ => (((n % 194) - 97) * super::DAY, ""),
        };
        let clock = datetime::DateTime::<datetime::Utc>::from_timestamp(now + relative + n * 47, 0)
            .unwrap()
            .format("%Y%m%dT%H%M%SZ");
        let address = if n % 3 == 0 {
            person
        } else {
            "other@example.org"
        };
        let raw = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{id}\r\nDTSTART:{clock}\r\nDURATION:PT1H\r\n{rule}SUMMARY:Event {n}\r\nATTENDEE:mailto:{address}\r\n{alarm}END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let data = serde_json::json!({(davproto::ical::RAW_ICAL_KEY):raw}).to_string();
        tx.prepare_cached(
            "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES(?1,'cal',1,?1,?2)",
        )?.execute(rusqlite::params![id,data])?;
        let built = super::prepare(&raw, None, &window, None, Default::default());
        super::write_prepared(&tx, 1, "cal", &id, &window, built)?;
    }
    for (kind, component) in [("todo", "VTODO"), ("note", "VJOURNAL")] {
        let mask = if kind == "todo" { 2 } else { 4 };
        tx.execute(
            "INSERT INTO calendars(id,account_id,name) VALUES(?1,1,?1)",
            [kind],
        )?;
        tx.execute(
            "INSERT INTO calendar_item_kind_set(calendar_id,kinds) VALUES(?1,?2)",
            rusqlite::params![kind, mask],
        )?;
        for n in 0..3_000 {
            let id = format!("{kind}-{n:05}");
            let clock = datetime::DateTime::<datetime::Utc>::from_timestamp(now - (n + 1) * 173, 0)
                .unwrap()
                .format("%Y%m%dT%H%M%SZ");
            let address = if n % 3 == 0 {
                person
            } else {
                "other@example.org"
            };
            let properties = match (kind, n % 5) {
                ("todo", 0) => format!("STATUS:COMPLETED\r\nCOMPLETED:{clock}\r\n"),
                ("todo", 1) => String::new(),
                ("todo", _) => format!("DUE:{clock}\r\n"),
                _ => format!("LAST-MODIFIED:{clock}\r\n"),
            };
            let link = if n % 3 == 0 {
                let target = if n % 2 == 0 { n + 1 } else { 200_000 + n };
                format!("LINK;VALUE=URI:mid:proof-{target}@example.org\r\n")
            } else {
                String::new()
            };
            let raw = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:{component}\r\nUID:{id}\r\nDTSTAMP:{clock}\r\n{properties}SUMMARY:{id}\r\nCONTACT:{address}\r\n{link}END:{component}\r\nEND:VCALENDAR\r\n"
            );
            let data = serde_json::json!({(davproto::ical::RAW_ICAL_KEY):raw}).to_string();
            tx.prepare_cached(
                "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES(?1,?2,1,?1,?3)",
            )?.execute(rusqlite::params![id,kind,data])?;
            let built = super::prepare(&raw, None, &window, None, Default::default());
            super::write_prepared(&tx, 1, kind, &id, &window, built)?;
        }
    }
    tx.execute(
        "UPDATE calendar_item_window SET ready=1 WHERE account_id=1",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

fn page_sql(series: &str, pick: &str, comparison: &str, order: &str) -> String {
    format!(
        "WITH chosen AS MATERIALIZED (
             SELECT e.id, (SELECT s.original
                    FROM calendar_item_occurrence s INDEXED BY idx_calendar_series_start
                    WHERE s.account_id=:account AND s.event_id=e.id AND s.generation=:generation
                      AND {pick} LIMIT 1) AS original {series}
         ), page AS MATERIALIZED (
             SELECT o.event_id, o.original, o.instant FROM chosen
             JOIN calendar_item_occurrence o ON o.event_id=chosen.id AND o.original=chosen.original
             WHERE o.account_id=:account AND o.generation=:generation
               AND (o.instant*1000, 'event', o.event_id) {comparison} (:key_at, :key_kind, :key_id)
             ORDER BY o.instant {order}, o.event_id {order} LIMIT :take
         )
         SELECT e.id, page.instant*1000, page.original, o.written_start, o.written_duration,
                e.calendar_id, COALESCE(c.timezone,a.zone), e.data, o.answer,
                o.open_invitation AND o.end_at>:now AND COALESCE(json_extract(h.data,'$.added'),0)=0
         FROM page
         JOIN calendar_events e ON e.id=page.event_id AND e.account_id=:account
         JOIN calendar_item_occurrence o ON o.event_id=page.event_id AND o.original=page.original
              AND o.account_id=:account AND o.generation=:generation
         JOIN calendars c ON c.id=e.calendar_id AND c.account_id=:account
         JOIN accounts a ON a.id=:account
         LEFT JOIN calendar_invitations h ON h.event_id=e.id AND o.open_invitation AND o.end_at>:now
         ORDER BY page.instant {order}, e.id {order}"
    )
}

#[cfg(test)]
#[test]
fn combined_list_seeks_each_side_of_a_long_series() {
    use datetime::{DateTime, Utc};

    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(crate::db::SCHEMA).unwrap();
    conn.execute_batch(
        "INSERT INTO accounts(id,email,password) VALUES(1,'a@example.org','unused');
         INSERT INTO calendars(id,account_id,name) VALUES('cal',1,'Test');
         INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES('series','cal',1,'series','{}');",
    )
    .unwrap();
    let range = window(&conn, 1).unwrap();
    let start = DateTime::<Utc>::from_timestamp(range.after, 0)
        .unwrap()
        .format("%Y%m%dT%H%M%SZ");
    let raw = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:series\r\nDTSTART:{start}\r\nDURATION:PT1H\r\nRRULE:FREQ=DAILY;COUNT=725\r\nATTENDEE:mailto:guest@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let built = super::prepare(
        &raw,
        None,
        &range,
        Some(std::time::Instant::now() + std::time::Duration::from_secs(2)),
        Default::default(),
    );
    super::write_prepared(&conn, 1, "cal", "series", &range, built).unwrap();
    let scope = event_window(&conn, 1, "[]", true).unwrap();
    let same_day = range.before - 24 * 3600;
    let now = (same_day + 1800) * 1000 + 500;
    let ahead = event_page(&conn, 1, &scope, "[]", now, true, (None, 2)).unwrap();
    assert_eq!(ahead.total, Some(1));
    assert_eq!(ahead.next_end, Some((same_day + 3600) * 1000));
    assert_eq!(ahead.rows[0].at, same_day * 1000);
    let past = event_page(
        &conn,
        1,
        &scope,
        "[\"guest@example.org\"]",
        now,
        false,
        (None, 2),
    )
    .unwrap();
    assert_eq!(past.total, Some(1));
    assert_eq!(past.rows[0].at, (same_day - 86400) * 1000);
    let after = event_page(
        &conn,
        1,
        &scope,
        "[]",
        now,
        true,
        (Some((same_day * 1000, "event", "series")), 2),
    )
    .unwrap();
    assert!(after.rows.is_empty());
    assert_eq!(after.total, None);
    let sql = page_sql(
        &SERIES.replace("{eligible}", "i.last_end>:now"),
        FIRST,
        ">",
        "ASC",
    );
    let mut plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let steps = plan
        .query_map(
            named_params! {
                ":account": 1, ":generation": 1, ":people": "[]", ":now": now / 1000,
                ":key_at": 0, ":key_kind": "", ":key_id": "", ":take": 2,
            },
            |row| row.get::<_, String>(3),
        )
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        steps
            .iter()
            .any(|step| step.contains("idx_calendar_series_start") && step.contains("instant>")),
        "{steps:?}"
    );
}
