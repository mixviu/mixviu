// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

use super::*;
use crate::db::DavPrecondition;
use crate::jmap::{StateChange, StateChannels};

struct Fixture {
    _dir: tempfile::TempDir,
    db: Db,
    cal: Uuid,
    changes: tokio::sync::broadcast::Receiver<StateChange>,
}

const TODO: &str = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Call\r\nTRIGGER;VALUE=DATE-TIME:20010101T000000Z\r\nEND:VALARM\r\n";

#[tokio::test]
async fn a_rescheduled_alarm_cannot_be_acknowledged_early() {
    let f = Fixture::new().await;
    let body = TODO.replace("ACTION:", "UID:stable\r\nACTION:");
    f.put("VTODO", "task", &body).await;
    let page = f.page().await;
    let key = page["list"][0]["id"].as_str().unwrap();
    f.put("VTODO", "task", &body.replace("2001", "2150")).await;
    let due = alarm::next(&f.db).await.unwrap().unwrap();
    let args = json!({"update":{(key):{"acknowledged":true}}});
    let result = set(&f.db, 1, args).await.unwrap();
    assert_eq!(result["notUpdated"][key]["type"], "invalidProperties");
    assert_eq!(alarm::next(&f.db).await.unwrap(), Some(due));
}

#[tokio::test]
async fn timeout_keeps_a_retry_and_never_publishes_partial_results() {
    let f = Fixture::new().await;
    let start = Utc::now() - datetime::Duration::minutes(5);
    let body = format!(
        "DTSTART:{}\r\nDURATION:PT1H\r\nRRULE:FREQ=DAILY\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\n",
        start.format("%Y%m%dT%H%M%SZ")
    );
    f.put("VEVENT", "daily", &body).await;
    let now = Utc::now().timestamp_millis();
    let batch = alarm::batch_with_budget(&f.db, now, Duration::ZERO, alarm::LOCK_TIME)
        .await
        .unwrap();
    assert!(batch.states.is_empty());
    assert_eq!(alarm::next(&f.db).await.unwrap(), Some(now + 60_000));
    let retry = alarm::batch(&f.db, now + 60_000).await.unwrap();
    assert!(retry.states.contains_key(&1));
    assert!(alarm::next(&f.db).await.unwrap().unwrap() > now + 60_000);
}

#[tokio::test]
async fn an_item_that_never_gets_done_is_tried_less_and_comes_back() {
    let f = Fixture::new().await;
    let start = (Utc::now() - datetime::Duration::minutes(5)).format("%Y%m%dT%H%M%SZ");
    let body = format!(
        "DTSTART:{start}\r\nDURATION:PT1H\r\nRRULE:FREQ=DAILY\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\n"
    );
    f.put("VEVENT", "daily", &body).await;
    let mut now = Utc::now().timestamp_millis();
    for minutes in [1, 1, 15, 15] {
        alarm::batch_with_budget(&f.db, now, Duration::ZERO, alarm::LOCK_TIME)
            .await
            .unwrap();
        now += minutes * alarm::RETRY;
        assert_eq!(alarm::next(&f.db).await.unwrap(), Some(now));
    }
    // Nobody waits for it meanwhile.
    let page = f.page().await;
    assert_eq!(
        (&page["list"], &page["pending"]),
        (&json!([]), &json!(false))
    );
    f.put("VEVENT", "daily", &body).await;
    assert_eq!(f.page().await["list"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_broken_item_does_not_silence_the_others() {
    let f = Fixture::new().await;
    f.put("VTODO", "broken", &TODO.replace("2001", "2000"))
        .await;
    let (good, _) = f.put("VTODO", "good", TODO).await;
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE calendar_events SET data='bad' WHERE uid='broken'",
            [],
        )
        .unwrap();
    let page = f.page().await;
    assert_eq!(page["list"].as_array().unwrap().len(), 1);
    assert_eq!(page["list"][0]["itemId"], good.to_string());
    let now = Utc::now().timestamp_millis();
    let batch = alarm::batch(&f.db, now).await.unwrap();
    assert!(batch.states.contains_key(&1));
    assert_eq!(f.count("SELECT COUNT(*) FROM calendar_alarm"), 1);
    assert_eq!(alarm::next(&f.db).await.unwrap(), None);
}

#[tokio::test]
async fn a_slow_batch_gives_the_database_back_and_goes_on() {
    let f = Fixture::new().await;
    for uid in ["a", "b", "c"] {
        f.put("VTODO", uid, TODO).await;
    }
    let now = Utc::now().timestamp_millis();
    let each = Duration::from_secs(5);
    for left in [2, 1, 0] {
        let batch = alarm::batch_with_budget(&f.db, now, each, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(batch.full, left > 0);
        let waiting = f.count("SELECT COUNT(*) FROM calendar_alarm WHERE next IS NOT NULL");
        assert_eq!(waiting, left);
    }
}

#[tokio::test]
async fn an_event_gives_its_moment_in_utc_and_a_day_gives_none() {
    let f = Fixture::new().await;
    let bell = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:20010101T000000Z\r\nEND:VALARM\r\n";
    for (uid, start) in [
        (
            "hour",
            "DTSTART;TZID=Australia/Brisbane:21500105T090000\r\n",
        ),
        ("day", "DTSTART;VALUE=DATE:21500105\r\n"),
    ] {
        f.put("VEVENT", uid, &format!("{start}{bell}")).await;
    }
    let page = f.page().await;
    let list = page["list"].as_array().unwrap();
    let hour = list.iter().find(|row| row["start"]["local"].is_string());
    assert_eq!(hour.unwrap()["at"], "2150-01-04T23:00:00Z");
    let day = list.iter().find(|row| row["start"]["date"].is_string());
    assert_eq!(day.unwrap()["at"], Value::Null);
}

#[tokio::test]
async fn an_alarm_just_due_rings_before_the_timer_has_seen_it() {
    let f = Fixture::new().await;
    f.put("VTODO", "task", TODO).await;
    // As after an earlier alarm of the same item has stopped by itself.
    f.db.conn
        .lock()
        .unwrap()
        .execute("UPDATE calendar_alarm SET until=1,next=2", [])
        .unwrap();
    assert_eq!(f.page().await["list"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn many_marks_in_one_item_are_one_edit() {
    let f = Fixture::new().await;
    let body: String = (0..32)
        .map(|n| TODO.replace("ACTION:", &format!("UID:bell-{n}\r\nACTION:")))
        .collect();
    f.put("VTODO", "task", &body).await;
    let page = f.page().await;
    let list = page["list"].as_array().unwrap();
    assert_eq!(list.len(), 32);
    let update: Map<_, _> = list
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap().to_owned(),
                json!({"acknowledged":true}),
            )
        })
        .collect();
    let result = set(&f.db, 1, json!({"update":update})).await.unwrap();
    assert_eq!(result["updated"].as_object().unwrap().len(), 32);
    assert_eq!(f.page().await["list"], json!([]));
    assert_eq!(f.count("SELECT COUNT(*) FROM changelog WHERE object_type='CalendarEvent' AND change_type='updated'"), 1);
    let many: Vec<_> = (0..501).map(|n| n.to_string()).collect();
    assert!(set(&f.db, 1, json!({"destroy":many})).await.is_err());
}

#[tokio::test]
async fn an_alarm_not_looked_at_is_not_called_missing() {
    let f = Fixture::new().await;
    f.put("VTODO", "task", TODO).await;
    let key = f.page().await["list"][0]["id"].clone();
    let page = get_within(&f.db, 1, json!({"ids":[key]}), Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(page["pending"], true);
    assert_eq!(page["notFound"], json!([]));
}

#[tokio::test]
async fn guessed_dates_are_marked_and_unrelated_documents_are_never_read() {
    let f = Fixture::new().await;
    assert_eq!(crate::jmap::push_filter(Some("Alarm")).unwrap(), ["Alarm"]);
    let body = "DUE;TZID=Nowhere/Lost:20010105T000000\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-P1D\r\nEND:VALARM\r\n";
    f.put("VTODO", "lost", body).await;
    f.put("VTODO", "future", &TODO.replace("2001", "2150"))
        .await;
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE calendar_events SET data='bad' WHERE uid='future'",
            [],
        )
        .unwrap();
    let page = f.page().await;
    assert_eq!(page["list"].as_array().unwrap().len(), 1);
    assert_eq!(page["list"][0]["limited"], true);
    assert_eq!(page["list"][0]["due"], "2001-01-04T00:00:00Z");
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::connect(":memory:", dir.path().to_str().unwrap())
            .await
            .unwrap();
        db.migrate().await.unwrap();
        db.conn.lock().unwrap().execute_batch(
            "INSERT INTO accounts(id,email,password) VALUES(1,'a@example.org','x'),(2,'b@example.org','x')"
        ).unwrap();
        let cal =
            calendar::create_calendar(&db.conn, 1, "Home", None, None, None, &["event", "todo"])
                .await
                .unwrap();
        let push = StateChannels::default();
        let changes = push.subscribe(1).unwrap();
        calendar::set_index_push(&db, push);
        let mut f = Self {
            _dir: dir,
            db,
            cal,
            changes,
        };
        assert_eq!(f.page().await["pending"], true);
        f.frame().await;
        f.wake().await;
        f
    }

    async fn put(&self, kind: &str, uid: &str, body: &str) -> (Uuid, String) {
        let raw = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:{kind}\r\nUID:{uid}\r\nSUMMARY:Work\r\n{body}END:{kind}\r\nEND:VCALENDAR\r\n"
        );
        let data = json!({(ical::RAW_ICAL_KEY):raw});
        let calendar::EventPutOutcome::Stored { id, etag, .. } =
            calendar::conditional_upsert_event_by_uid(
                &self.db.conn,
                1,
                self.cal,
                uid,
                &data,
                &DavPrecondition::default(),
            )
            .await
            .unwrap()
        else {
            panic!("DAV write failed")
        };
        (id, etag)
    }

    async fn page(&self) -> Value {
        get(&self.db, 1, json!({"ids":null})).await.unwrap()
    }

    async fn wake(&self) {
        tokio::time::timeout(Duration::from_secs(2), self.db.scheduled_wake.notified())
            .await
            .unwrap();
    }

    async fn frame(&mut self) -> StateChange {
        let frame = tokio::time::timeout(Duration::from_secs(5), self.changes.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(frame.changed.contains_key("Alarm"));
        frame
    }

    fn count(&self, sql: &str) -> i64 {
        self.db
            .conn
            .lock()
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }
}

#[tokio::test]
async fn dav_acknowledgement_and_completion_stop_an_undated_todo() {
    let mut f = Fixture::new().await;
    let (item, _) = f.put("VTODO", "task", TODO).await;
    f.wake().await;
    let now = Utc::now().timestamp_millis();
    let batch = alarm::batch(&f.db, now).await.unwrap();
    assert!(batch.states.contains_key(&1));
    assert_eq!(alarm::next(&f.db).await.unwrap(), None);
    assert!(
        alarm::batch(&f.db, now + 86_400_000)
            .await
            .unwrap()
            .states
            .is_empty()
    );
    let page = f.page().await;
    let row = &page["list"][0];
    assert_eq!(row["itemId"], item.to_string());
    assert_eq!(row["kind"], "todo");
    assert_eq!(row["title"], "Work");
    assert_eq!(row["text"], "Call");
    assert_eq!(row["due"], "2001-01-01T00:00:00Z");
    assert!(row["start"].is_null() && row["end"].is_null());
    let seen = TODO.replace("END:VALARM", "ACKNOWLEDGED:20010101T010000Z\r\nEND:VALARM");
    f.put("VTODO", "task", &seen).await;
    let frame = f.frame().await;
    assert_ne!(frame.changed["Alarm"], page["state"]);
    assert_eq!(f.page().await["list"], json!([]));
    f.put("VTODO", "task", TODO).await;
    assert_eq!(f.page().await["list"].as_array().unwrap().len(), 1);
    f.put("VTODO", "task", &format!("STATUS:COMPLETED\r\n{TODO}"))
        .await;
    f.frame().await;
    assert_eq!(f.count("SELECT COUNT(*) FROM calendar_alarm"), 0);
}

#[tokio::test]
async fn visibility_and_rebuild_each_signal_once_and_preserve_the_document() {
    let mut f = Fixture::new().await;
    f.put("VTODO", "task", TODO).await;
    f.wake().await;
    let before = f.page().await;
    for visible in [false, true] {
        for _ in 0..2 {
            calendar::update_calendar(&f.db.conn, 1, f.cal, &json!({"isVisible":visible}))
                .await
                .unwrap();
        }
        f.frame().await;
        f.wake().await;
        assert!(f.changes.try_recv().is_err());
        assert_eq!(alarm::next(&f.db).await.unwrap().is_some(), visible);
        assert_eq!(
            f.page().await["list"].as_array().unwrap().len(),
            usize::from(visible)
        );
    }
    f.db.conn
        .lock()
        .unwrap()
        .execute_batch(
            "DELETE FROM calendar_alarm;
         UPDATE calendar_item_window SET zone_data='old' WHERE account_id=1",
        )
        .unwrap();
    assert_eq!(f.page().await["pending"], true);
    let frame = f.frame().await;
    f.wake().await;
    assert!(frame.changed.contains_key("CalendarEvent"));
    let after = f.page().await;
    assert_eq!(before["list"], after["list"]);
    assert_eq!(after["state"], frame.changed["Alarm"]);
    assert_eq!(alarm::next(&f.db).await.unwrap(), None);
    assert!(f.changes.try_recv().is_err());
}

#[tokio::test]
async fn two_occurrences_one_acknowledgement_and_one_dav_revision() {
    let mut f = Fixture::new().await;
    let start = (Utc::now() - datetime::Duration::hours(25)).format("%Y%m%dT%H%M%SZ");
    let body = format!(
        "DTSTART:{start}\r\nDURATION:P2D\r\nRRULE:FREQ=DAILY;COUNT=2\r\nLOCATION:Office\r\nATTENDEE;PARTSTAT=DECLINED:mailto:a@example.org\r\nBEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:PT0S\r\nEND:VALARM\r\n"
    );
    let (_, etag) = f.put("VEVENT", "series", &body).await;
    let page = f.page().await;
    let list = page["list"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{page}");
    assert!(list[0]["due"].as_str() > list[1]["due"].as_str());
    assert_eq!(list[0]["start"]["local"], list[0]["occurrence"]);
    assert_eq!(list[0]["end"]["zone"], "UTC");
    assert_eq!(list[0]["at"], list[0]["due"]);
    assert_eq!(list[0]["place"], "Office");
    let one = list[0]["id"].as_str().unwrap();
    let two = list[1]["id"].as_str().unwrap();
    assert_ne!(one, two);
    let selected = get(&f.db, 1, json!({"ids":[one,"bad"]})).await.unwrap();
    assert_eq!(selected["list"], json!([list[0]]));
    assert_eq!(selected["notFound"], json!(["bad"]));
    let args = json!({"update":{(one):{"acknowledged":true},(two):{"acknowledged":true}}});
    let foreign = set(&f.db, 2, args.clone()).await.unwrap();
    assert_eq!(foreign["notUpdated"][one]["type"], "notFound");
    let first = set(&f.db, 1, args.clone()).await.unwrap();
    assert_eq!(first["updated"], json!({(one):null,(two):null}));
    let frame = f.frame().await;
    assert_eq!(first["newState"], frame.changed["Alarm"]);
    assert_ne!(first["oldState"], first["newState"]);
    assert!(frame.changed.contains_key("CalendarEvent"));
    assert_eq!(f.page().await["list"], json!([]));
    let again = set(&f.db, 1, args).await.unwrap();
    assert_eq!(again["updated"], first["updated"]);
    assert_eq!(again["newState"], first["newState"]);
    assert!(f.changes.try_recv().is_err());
    let dav = calendar::get_event_by_uid(&f.db.conn, 1, f.cal, "series")
        .await
        .unwrap()
        .unwrap();
    assert_ne!(etag, dav.etag());
    assert_eq!(dav.document().unwrap().matches("ACKNOWLEDGED:").count(), 1);
    assert_eq!(f.count("SELECT COUNT(*) FROM changelog WHERE object_type='CalendarEvent' AND change_type='updated'"), 1);
}

#[tokio::test]
async fn bounded_get_is_fresh_and_set_rejects_untrusted_fields() {
    let f = Fixture::new().await;
    for n in 0..201 {
        f.put("VTODO", &n.to_string(), TODO).await;
    }
    let page = f.page().await;
    assert_eq!(page["list"].as_array().unwrap().len(), 200);
    assert_eq!(page["more"], true);
    let key = page["list"][0]["id"].as_str().unwrap();
    let args = json!({"create":{"c":{}},"destroy":[key],
        "update":{(key):{"acknowledged":true,"due":"2100-01-01T00:00:00Z"},
        "invalid":{"acknowledged":true}}});
    let result = set(&f.db, 1, args).await.unwrap();
    assert_eq!(result["notUpdated"]["invalid"]["type"], "notFound");
    assert_eq!(result["notUpdated"][key]["type"], "invalidProperties");
    for hint in [&result["notCreated"]["c"], &result["notDestroyed"][key]] {
        assert!(
            hint["description"]
                .as_str()
                .unwrap()
                .contains("CalendarEvent/set")
        );
    }
    assert!(decode(&"A".repeat(65)).is_none());
    assert_eq!(result["oldState"], result["newState"]);
}

#[tokio::test]
async fn outside_the_window_a_clock_step_rings_once_and_expiry_is_silent() {
    let f = Fixture::new().await;
    let start = Utc::now() + datetime::Duration::days(1_000);
    let body = format!(
        "DTSTART:{}\r\nDURATION:PT1H\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\n",
        start.format("%Y%m%dT%H%M%SZ")
    );
    f.put("VEVENT", "later", &body).await;
    assert_eq!(f.count("SELECT COUNT(*) FROM calendar_item_occurrence"), 0);
    let due = (start.timestamp() - 600) * 1000;
    assert_eq!(alarm::next(&f.db).await.unwrap(), Some(due));
    assert_eq!(f.page().await["list"], json!([]));
    let batch = alarm::batch(&f.db, due + 60_000).await.unwrap();
    assert_eq!(batch.states.len(), 1);
    let end = (start.timestamp() + 7200) * 1000;
    assert_eq!(alarm::next(&f.db).await.unwrap(), Some(end));
    assert!(alarm::batch(&f.db, end).await.unwrap().states.is_empty());
    assert_eq!(f.count("SELECT COUNT(*) FROM calendar_alarm"), 0);
    assert_eq!(
        changelog::current_state(&f.db.conn, 1, "Alarm")
            .await
            .unwrap(),
        batch.states[&1].to_string()
    );
    f.put("VEVENT", "missed", &body).await;
    assert!(
        alarm::batch(&f.db, end + 1)
            .await
            .unwrap()
            .states
            .is_empty()
    );
    assert_eq!(f.count("SELECT COUNT(*) FROM calendar_alarm"), 0);
}
