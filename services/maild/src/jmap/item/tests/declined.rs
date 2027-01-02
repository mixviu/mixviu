// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

use super::*;
use crate::dav;
use crate::jmap::{alarm, calendar as jcal};
use axum::http::{HeaderMap, StatusCode, header};
use datetime::{DateTime, Duration, Utc};
use davproto::ical::RAW_ICAL_KEY;
use uuid::Uuid;

const HOST: &str = "ORGANIZER:mailto:host@example.org\r\n";
const BELL: &str = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\n";

fn guest(email: &str, answer: &str) -> String {
    format!("ATTENDEE;PARTSTAT={answer}:mailto:{email}\r\n")
}

fn event(uid: &str, start: DateTime<Utc>, fields: &str, dates: &str) -> String {
    let start = start.format("%Y%m%dT%H%M%SZ");
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:{start}\r\nDURATION:PT20M\r\n{fields}{BELL}END:VEVENT\r\n{dates}END:VCALENDAR\r\n"
    )
}

fn exception(uid: &str, start: DateTime<Utc>, guest: &str) -> String {
    let date = start.format("%Y%m%dT%H%M%SZ");
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nRECURRENCE-ID:{date}\r\nDTSTART:{date}\r\n{guest}{BELL}END:VEVENT\r\n"
    )
}

async fn put(db: &Db, cal: Uuid, uid: &str, raw: &str) -> (Uuid, String) {
    let saved = dav::put_event(
        db,
        1,
        &cal.to_string(),
        uid,
        &HeaderMap::new(),
        raw.as_bytes(),
    )
    .await;
    assert!(
        saved.status().is_success(),
        "DAV upload failed: {}",
        saved.status()
    );
    let tag = saved.headers()[header::ETAG].to_str().unwrap().to_owned();
    let row = calendar::get_event_by_uid(&db.conn, 1, cal, uid)
        .await
        .unwrap()
        .unwrap();
    (row.id.parse().unwrap(), tag)
}

async fn calendar_page(db: &Db, filter: Value) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let page = jcal::event_query(db, 1, json!({"filter":filter}))
                .await
                .unwrap();
            if page["indexPending"] == false {
                return page;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

fn window(start: DateTime<Utc>) -> Value {
    json!({
        "after":(start - Duration::minutes(1)).to_rfc3339(),
        "before":(start + Duration::hours(2)).to_rfc3339(),
    })
}

#[tokio::test]
async fn calendar_declines_follow_jmap_patches_and_dav_uploads() {
    for series in [false, true] {
        for dav in [false, true] {
            for side in ["ahead", "past"] {
                let (_dir, db, store, cal) = event_fixture().await;
                let start = Utc::now() - Duration::minutes(if side == "past" { 30 } else { 5 });
                let anchor = if series {
                    start - Duration::days(1)
                } else {
                    start
                };
                let original = start.format("%Y-%m-%dT%H:%M:%S").to_string();
                let raw = |answer| {
                    let guest = guest("owner@example.org", answer);
                    if series {
                        event(
                            "meet",
                            anchor,
                            &format!(
                                "{HOST}RRULE:FREQ=DAILY;COUNT=2\r\n{}",
                                guest.replace(answer, "ACCEPTED")
                            ),
                            &exception("meet", start, &guest),
                        )
                    } else {
                        event("meet", anchor, &format!("{HOST}{guest}"), "")
                    }
                };
                let (id, _) = put(&db, cal, "meet", &raw("ACCEPTED")).await;
                for (answer, visible) in
                    [("ACCEPTED", true), ("DECLINED", false), ("ACCEPTED", true)]
                {
                    if dav {
                        assert_eq!(put(&db, cal, "meet", &raw(answer)).await.0, id);
                    } else {
                        let patch = json!({"guests":[{"address":"mailto:owner@example.org","answer":answer}]});
                        let item = if series {
                            json!({"changes":{(&original):{"patch":patch}}})
                        } else {
                            patch
                        };
                        let saved = jcal::event_set(
                            &db,
                            1,
                            json!({"update":{(id.to_string()):{"item":item}}}),
                        )
                        .await
                        .unwrap();
                        assert!(
                            saved["updated"]
                                .as_object()
                                .is_some_and(|rows| rows.contains_key(&id.to_string())),
                            "{saved}"
                        );
                    }
                    let week = calendar_page(&db, window(start)).await;
                    assert_eq!(
                        week["total"],
                        u8::from(visible),
                        "{series} {dav} {side}: {week}"
                    );
                    let items = query(&db, &store, 1, json!({"show":["event"]}))
                        .await
                        .unwrap();
                    let rows = items[side]["rows"].as_array().unwrap();
                    if visible {
                        assert_eq!(rows[0]["id"], id.to_string());
                        assert_eq!(rows[0]["answer"], "yes");
                        if series {
                            assert_eq!(rows[0]["occurrence"], original);
                        }
                    } else if series && side == "past" {
                        assert_eq!(rows.len(), 1);
                        assert_eq!(
                            rows[0]["occurrence"],
                            anchor.format("%Y-%m-%dT%H:%M:%S").to_string()
                        );
                    } else {
                        assert!(rows.is_empty(), "{items}");
                    }
                    let alarms = alarm::get(&db, 1, json!({})).await.unwrap();
                    assert_eq!(
                        alarms["list"].as_array().unwrap().len(),
                        usize::from(visible),
                        "{alarms}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn calendar_odd_dates_neither_hide_an_event_nor_break_the_list() {
    let (_dir, db, store, cal) = event_fixture().await;
    let start = Utc::now() + Duration::hours(1);
    let later = start + Duration::days(1);
    // A declined series whose accepted date can't be expanded.
    let no = guest("owner@example.org", "DECLINED");
    for (uid, answer, total) in [("on", "ACCEPTED", 1), ("off", "DECLINED", 0)] {
        let other = guest(&format!("{uid}@example.org"), "ACCEPTED");
        let date = exception(uid, later, &guest("owner@example.org", answer))
            .replace("RECURRENCE-ID:", "RECURRENCE-ID;RANGE=THISANDFUTURE:");
        let fields = format!("{HOST}RRULE:FREQ=DAILY;COUNT=3\r\n{no}{other}");
        put(&db, cal, uid, &event(uid, start, &fields, &date)).await;
        let page = calendar_page(&db, json!({"person":format!("{uid}@example.org")})).await;
        assert_eq!(page["total"], total, "{uid}: {page}");
    }
    // Dates without a series: a part of one would be refused as an invitation.
    let yes = guest("owner@example.org", "ACCEPTED");
    let end = (later + Duration::hours(1)).format("%Y%m%dT%H%M%SZ");
    for (uid, odd) in [
        ("length", format!("DTEND:{end}\r\nDURATION:PT1H\r\n")),
        ("range", "X-ODD:1\r\n".into()),
        ("sequence", "SEQUENCE:many\r\n".into()),
    ] {
        let mut second = exception(uid, later, &format!("SUMMARY:Later\r\n{odd}{HOST}{yes}"));
        if uid == "range" {
            second = second.replace("RECURRENCE-ID:", "RECURRENCE-ID;RANGE=THISANDFUTURE:");
        }
        let raw = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}{second}END:VCALENDAR\r\n",
            exception(uid, start, &format!("SUMMARY:First\r\n{HOST}{yes}")),
        );
        let (id, _) = put(&db, cal, uid, &raw).await;
        calendar_page(&db, window(start)).await;
        let page = query(&db, &store, 1, json!({"show":["event"],"sides":["ahead"]}))
            .await
            .unwrap();
        let rows = page["ahead"]["rows"].as_array().unwrap();
        let first = rows.iter().find(|row| row["id"] == id.to_string());
        assert_eq!(first.unwrap()["title"], "First", "{uid}: {page}");
    }
}

#[tokio::test]
async fn calendar_answers_use_the_guest_for_the_selected_date() {
    let (_dir, db, store, cal) = event_fixture().await;
    let start = Utc::now() + Duration::hours(1);
    let second = start + Duration::days(1);
    let own_no = guest("owner@example.org", "DECLINED");
    let (series, _) = put(
        &db,
        cal,
        "series",
        &event(
            "series",
            start,
            &format!("{HOST}RRULE:FREQ=DAILY;COUNT=3\r\n{own_no}"),
            &exception("series", second, &guest("owner@example.org", "ACCEPTED")),
        ),
    )
    .await;
    let other_no = guest("guest@example.org", "DECLINED");
    let mut expected = std::collections::HashMap::new();
    for (uid, fields, answer) in [
        (
            "own",
            format!("ORGANIZER:mailto:owner@example.org\r\n{own_no}"),
            json!("no"),
        ),
        ("no-host", own_no.clone(), json!("no")),
        (
            "empty-host",
            format!("ORGANIZER:mailto:\r\n{own_no}"),
            json!("no"),
        ),
        ("other-guest", format!("{HOST}{other_no}"), Value::Null),
        ("no-guests", HOST.to_owned(), Value::Null),
        (
            "maybe",
            format!("{HOST}{}", guest("owner@example.org", "TENTATIVE")),
            json!("maybe"),
        ),
    ] {
        let (id, _) = put(&db, cal, uid, &event(uid, start, &fields, "")).await;
        expected.insert(id.to_string(), answer);
    }
    let page = calendar_page(
        &db,
        json!({
            "after":(start - Duration::minutes(1)).to_rfc3339(),
            "before":(start + Duration::days(3)).to_rfc3339(),
        }),
    )
    .await;
    assert_eq!(page["total"], 7);
    let rows = query(&db, &store, 1, json!({"show":["event"],"sides":["ahead"]}))
        .await
        .unwrap();
    for row in rows["ahead"]["rows"].as_array().unwrap() {
        let id = row["id"].as_str().unwrap();
        assert!(row.get("answer").is_some());
        if id == series.to_string() {
            assert_eq!(row["answer"], "yes");
            assert_eq!(
                row["occurrence"],
                second.format("%Y-%m-%dT%H:%M:%S").to_string()
            );
        } else {
            assert_eq!(row["answer"], expected.remove(id).unwrap());
        }
    }
    assert_eq!(rows["ahead"]["total"], 7);
    assert!(expected.is_empty());
}

#[tokio::test]
async fn calendar_declined_aliases_are_rebuilt_without_changing_the_document() {
    let (_dir, db, _store, cal) = event_fixture().await;
    let start = Utc::now() - Duration::minutes(5);
    let distant = start + Duration::days(800);
    let alias = "team@büro.example.org";
    let raw = event(
        "meeting",
        start,
        &format!("{HOST}{}", guest(alias, "DECLINED")),
        "",
    );
    let (id, tag) = put(&db, cal, "meeting", &raw).await;
    let distant_raw = event(
        "distant",
        distant,
        &format!("{HOST}{}", guest(alias, "DECLINED")),
        "",
    );
    put(&db, cal, "distant", &distant_raw).await;
    assert_eq!(calendar_page(&db, window(start)).await["total"], 1);
    assert_eq!(calendar_page(&db, window(distant)).await["total"], 1);
    {
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO __props_values(namespace,key,value_json) VALUES(?1,?2,?3)",
            rusqlite::params![
                crate::props::aliases::namespace_name().as_str(),
                "team@xn--bro-hoa.example.org",
                json!({"targets":["other@example.org","owner@example.org"],"enabled":true})
                    .to_string(),
            ],
        )
        .unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM calendar_alarm", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        conn.execute("UPDATE calendar_item_index SET participation=NULL", [])
            .unwrap();
    }
    // An old alarm row is already due before any list has rebuilt the index.
    assert_eq!(
        alarm::get(&db, 1, json!({})).await.unwrap()["list"],
        json!([])
    );
    {
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "ALTER TABLE calendar_item_index DROP COLUMN participation;
             ALTER TABLE calendar_item_index DROP COLUMN answer;
             ALTER TABLE calendar_item_occurrence DROP COLUMN answer;
             UPDATE calendar_item_window SET zone_data='10/test/UTC';",
        )
        .unwrap();
    }
    db.migrate().await.unwrap();
    assert_eq!(calendar_page(&db, window(distant)).await["total"], 0);
    assert_eq!(calendar_page(&db, window(start)).await["total"], 0);
    assert_eq!(
        alarm::get(&db, 1, json!({})).await.unwrap()["list"],
        json!([])
    );
    let person = calendar_page(&db, json!({"person":"host@example.org"})).await;
    assert_eq!(person["total"], 0);
    let jmap = jcal::event_get(&db, 1, json!({"ids":[id]})).await.unwrap();
    assert_eq!(jmap["list"][0]["data"][RAW_ICAL_KEY], raw);
    let dav = dav::calendar_object(&db, 1, &cal.to_string(), "meeting")
        .await
        .unwrap();
    assert_eq!(dav.status(), StatusCode::OK);
    assert_eq!(dav.headers()[header::ETAG].to_str().unwrap(), tag);
    let body = axum::body::to_bytes(dav.into_body(), davproto::ical::MAX_ITEM_BYTES)
        .await
        .unwrap();
    assert_eq!(body.as_ref(), raw.as_bytes());
    let idn = event(
        "idn",
        start,
        &format!("{HOST}{}", guest("owner@büro.example.org", "DECLINED")),
        "",
    );
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET email='owner@xn--bro-hoa.example.org' WHERE id=1",
            [],
        )
        .unwrap();
    put(&db, cal, "idn", &idn).await;
    assert_eq!(calendar_page(&db, window(start)).await["total"], 0);
}

#[tokio::test]
async fn calendar_detached_dates_use_their_own_times_answers_and_alarms() {
    for count in [1, 2] {
        let (_dir, built) = crate::jmap::submission::scheduled::tests::fixture().await;
        let state = &built.app_state;
        let db = &state.db;
        let cal = calendar::create_calendar(&db.conn, 1, "Test", None, None, None, &["event"])
            .await
            .unwrap();
        let first = Utc::now() + Duration::minutes(2);
        let later = first + Duration::minutes(2);
        let first_local = first + Duration::hours(10);
        let original = first_local.format("%Y%m%dT%H%M%S");
        let host = "ORGANIZER:mailto:bob@example.com\r\n";
        let guest = guest("alice@example.com", "NEEDS-ACTION");
        let mut raw = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:dates\r\n\
             RECURRENCE-ID;TZID=Australia/Brisbane:{original}\r\nDTSTART:{}\r\n\
             SUMMARY:First\r\nDURATION:PT20M\r\n{host}{guest}{BELL}END:VEVENT\r\n",
            first.format("%Y%m%dT%H%M%SZ")
        );
        if count == 2 {
            raw.push_str(&exception(
                "dates",
                later,
                &format!("SUMMARY:Later\r\nDURATION:PT45M\r\n{host}{guest}"),
            ));
        }
        raw.push_str("END:VCALENDAR\r\n");
        let (id, tag) = put(db, cal, "dates", &raw).await;
        let indexed = calendar_page(db, window(first)).await;
        assert_eq!(indexed["total"], count);
        let alarms = alarm::get(db, 1, json!({})).await.unwrap();
        assert_eq!(alarms["list"].as_array().unwrap().len(), count);
        assert_eq!(alarms["list"][count - 1]["title"], "First");
        if count == 2 {
            assert_eq!(alarms["list"][0]["title"], "Later");
        }
        let read_row = || {
            query(
                db,
                &state.mailstore,
                1,
                json!({"show":["event"],"sides":["ahead"]}),
            )
        };
        let before = read_row().await.unwrap();
        let row = &before["ahead"]["rows"][0];
        assert_eq!(row["title"], "First");
        assert_eq!(
            row["start"],
            json!({"local": first.format("%Y-%m-%dT%H:%M:%S").to_string(), "zone":"UTC"})
        );
        assert_eq!(row["duration"], "PT20M");
        assert_eq!(row["unread"], true);
        assert_eq!(row["answer"], Value::Null);
        assert_eq!(
            row["occurrence"],
            first_local.format("%Y-%m-%dT%H:%M:%S").to_string()
        );
        let dav = dav::calendar_object(db, 1, &cal.to_string(), "dates")
            .await
            .unwrap();
        assert_eq!(dav.headers()[header::ETAG].to_str().unwrap(), tag);
        let body = axum::body::to_bytes(dav.into_body(), davproto::ical::MAX_ITEM_BYTES)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), raw.as_bytes());
        let answer = |row: &Value, answer| {
            jcal::event_set_with_mail(
                db,
                &state.mailstore,
                &state.aliases_runtime,
                1,
                json!({"update":{(id.to_string()):{"answer":answer,"occurrence":row["occurrence"]}}}),
            )
        };
        let result = answer(row, "yes").await.unwrap();
        assert_eq!(
            result["updated"],
            json!({(id.to_string()):{"sent":true}}),
            "{result}"
        );
        let accepted = read_row().await.unwrap();
        let row = &accepted["ahead"]["rows"][0];
        assert_eq!(row["answer"], "yes");
        assert_eq!(row["unread"], false);
        let result = answer(row, "no").await.unwrap();
        assert_eq!(
            result["updated"],
            json!({(id.to_string()):{"sent":true}}),
            "{result}"
        );
        assert_eq!(calendar_page(db, window(first)).await["total"], count - 1);
        let alarms = alarm::get(db, 1, json!({})).await.unwrap();
        assert_eq!(alarms["list"].as_array().unwrap().len(), count - 1);
        let after = read_row().await.unwrap();
        if count == 2 {
            let row = &after["ahead"]["rows"][0];
            assert_eq!(row["title"], "Later");
            assert_eq!(
                row["start"],
                json!({"local": later.format("%Y-%m-%dT%H:%M:%S").to_string(), "zone":"UTC"})
            );
            assert_eq!(row["duration"], "PT45M");
            assert_eq!(row["unread"], true);
            let result = answer(row, "yes").await.unwrap();
            assert_eq!(
                result["updated"],
                json!({(id.to_string()):{"sent":true}}),
                "{result}"
            );
            let key = alarms["list"][0]["id"].as_str().unwrap();
            let marked = alarm::set(db, 1, json!({"update":{(key):{"acknowledged":true}}}))
                .await
                .unwrap();
            assert_eq!(marked["updated"], json!({(key):null}), "{marked}");
            assert_eq!(
                alarm::get(db, 1, json!({})).await.unwrap()["list"],
                json!([])
            );
        } else {
            assert_eq!(after["ahead"]["rows"], json!([]));
        }
    }
}

#[tokio::test]
async fn calendar_open_rows_follow_guest_lines_and_quiet_adds() {
    let (_dir, db, store, cal) = event_fixture().await;
    let start = Utc::now() + Duration::hours(1);
    let open = "ATTENDEE:mailto:owner@example.org\r\n";
    let declined = guest("owner@example.org", "DECLINED");
    let later = start + Duration::days(1);
    let own = "ORGANIZER:mailto:owner@example.org\r\n";
    let asks = guest("owner@example.org", "NEEDS-ACTION");
    let mut expected = std::collections::HashMap::new();
    for (uid, at, fields, dates, unread) in [
        (
            "missing",
            start,
            format!("{HOST}{open}"),
            String::new(),
            Some(true),
        ),
        (
            "explicit",
            start,
            format!("{HOST}{asks}"),
            String::new(),
            Some(true),
        ),
        (
            "quiet",
            start,
            format!("{HOST}{open}"),
            String::new(),
            Some(false),
        ),
        (
            "mine",
            start,
            format!("{own}{open}"),
            String::new(),
            Some(false),
        ),
        (
            "no-host",
            start,
            open.to_owned(),
            String::new(),
            Some(false),
        ),
        (
            "no-guest",
            start,
            HOST.to_owned(),
            String::new(),
            Some(false),
        ),
        (
            "ended",
            start - Duration::days(1),
            format!("{HOST}{open}"),
            String::new(),
            Some(false),
        ),
        (
            "cancelled",
            start,
            format!("{HOST}{open}STATUS:CANCELLED\r\n"),
            String::new(),
            None,
        ),
        (
            "changed",
            start,
            format!("{HOST}{declined}RRULE:FREQ=DAILY;COUNT=2\r\n"),
            exception("changed", later, open),
            Some(true),
        ),
        (
            "inherited",
            start,
            format!("{HOST}{declined}RRULE:FREQ=DAILY;COUNT=2\r\n"),
            exception("inherited", later, ""),
            None,
        ),
    ] {
        let (id, _) = put(&db, cal, uid, &event(uid, at, &fields, &dates)).await;
        if let Some(unread) = unread {
            expected.insert(id.to_string(), unread);
        }
        if uid == "quiet" {
            db.conn
                .lock()
                .unwrap()
                .execute(
                    "INSERT INTO calendar_invitations(event_id,data) VALUES(?1,'{\"added\":true}')",
                    [id.to_string()],
                )
                .unwrap();
        }
    }
    calendar_page(&db, window(start)).await;
    let args = json!({"show":["event"]});
    let rows = query(&db, &store, 1, args.clone()).await.unwrap();
    for side in ["ahead", "past"] {
        for row in rows[side]["rows"].as_array().unwrap() {
            assert_eq!(
                row["unread"],
                expected.remove(row["id"].as_str().unwrap()).unwrap()
            );
            assert_eq!(row["answer"], Value::Null);
        }
    }
    assert!(expected.is_empty(), "{rows}");
    let accepted = event(
        "missing",
        start,
        &format!("{HOST}{}", guest("owner@example.org", "ACCEPTED")),
        "",
    );
    let (id, _) = put(&db, cal, "missing", &accepted).await;
    let rows = query(&db, &store, 1, args).await.unwrap();
    let row = rows["ahead"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id.to_string())
        .unwrap();
    assert_eq!(row["answer"], "yes");
    assert_eq!(row["unread"], false);
}

#[tokio::test]
async fn calendar_unreadable_alias_does_not_stop_rebuild_or_other_alarms() {
    let (_dir, db, _store, cal) = event_fixture().await;
    let start = Utc::now();
    for (uid, email) in [
        ("broken", "broken@example.org"),
        ("mine", "owner@example.org"),
    ] {
        put(
            &db,
            cal,
            uid,
            &event(
                uid,
                start,
                &format!("{HOST}{}", guest(email, "ACCEPTED")),
                "",
            ),
        )
        .await;
    }
    {
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO __props_values(namespace,key,value_json) VALUES('aliases','broken@example.org','not json');
             UPDATE calendar_item_window SET zone_data='old';"
        ).unwrap();
    }
    assert_eq!(calendar_page(&db, window(start)).await["total"], 2);
    let alarms = alarm::get(&db, 1, json!({})).await.unwrap();
    assert_eq!(alarms["list"].as_array().unwrap().len(), 2);
}
