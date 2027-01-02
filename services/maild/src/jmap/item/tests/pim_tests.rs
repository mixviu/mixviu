// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;
use crate::db::{DavPrecondition, calendar::EventPutOutcome};
use crate::jmap::calendar::event_set;
use crate::mailstore::{EmailEnvelope, MailStore};

fn rows<'a>(response: &'a Value, side: &str) -> &'a [Value] {
    response[side]["rows"].as_array().unwrap()
}

fn titles<'a>(response: &'a Value, side: &str) -> Vec<&'a str> {
    rows(response, side)
        .iter()
        .map(|row| row["title"].as_str().unwrap())
        .collect()
}

fn instant(time: &str) -> i64 {
    calendar::parse_stored_dt(time).unwrap().timestamp_millis()
}

#[tokio::test]
async fn todo_sides_and_change_timer_follow_status_not_dates() {
    let (_dir, db, store, _cal) = event_fixture().await;
    let now = datetime::Utc::now();
    let date = |days| {
        (now + datetime::Duration::days(days))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string()
    };
    let created = event_set(&db, 1, json!({"create":{
        "dated":{"item":{"kind":"todo","title":"Dated","start":{"local":date(1),"zone":"UTC"},"due":{"local":date(2),"zone":"UTC"}}},
        "overdue":{"item":{"kind":"todo","title":"Overdue","due":{"local":date(-366),"zone":"UTC"}}},
        "undated":{"item":{"kind":"todo","title":"Undated"}},
        "done":{"item":{"kind":"todo","title":"Done","done":{"local":date(-2),"zone":"UTC"}}},
        "cancelled":{"item":{"kind":"todo","title":"Cancelled","status":"CANCELLED"}}
    }})).await.unwrap();
    assert_eq!(
        created["created"].as_object().unwrap().len(),
        5,
        "{created}"
    );
    let default = query(&db, &store, 1, json!({})).await.unwrap();
    assert_eq!(titles(&default, "ahead"), ["Overdue", "Dated"]);
    assert_eq!(
        default["ahead"]["rows"][0]["due"],
        json!({"local":date(-366),"zone":"UTC"})
    );
    assert!(rows(&default, "past").is_empty());
    let all = query(&db, &store, 1, json!({"show":["todo"]}))
        .await
        .unwrap();
    assert_eq!(titles(&all, "ahead"), ["Overdue", "Dated", "Undated"]);
    assert_eq!(titles(&all, "past"), ["Cancelled", "Done"]);
    assert_eq!(
        all["ahead"]["rows"][1]["at"],
        instant(&format!("{}Z", date(2)))
    );
    assert_eq!(
        all["past"]["rows"][1]["at"],
        instant(&format!("{}Z", date(-2)))
    );
    assert_eq!(all["nextChange"], Value::Null);

    let id = created["created"]["overdue"]["id"].as_str().unwrap();
    let update = event_set(
        &db,
        1,
        json!({"update":{(id):{"item":{"status":"COMPLETED"}}}}),
    )
    .await
    .unwrap();
    assert!(update["updated"].get(id).is_some(), "{update}");
    let after = query(&db, &store, 1, json!({"show":["todo"]}))
        .await
        .unwrap();
    assert_eq!(titles(&after, "ahead"), ["Dated", "Undated"]);
    assert!(titles(&after, "past").contains(&"Overdue"));
    assert_ne!(
        all["states"]["CalendarEvent"],
        after["states"]["CalendarEvent"]
    );
}

fn raw_document(components: &str) -> Value {
    json!({(davproto::ical::RAW_ICAL_KEY):format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{components}END:VCALENDAR\r\n")})
}

#[tokio::test]
async fn default_lists_reuse_compatible_names_and_skip_conflicts() {
    let (_dir, db, _store, _) = event_fixture().await;
    let todos =
        calendar::create_calendar(&db.conn, 1, "To-dos", None, None, None, &["todo", "event"])
            .await
            .unwrap();
    for name in ["Notes", "Notes 2"] {
        calendar::create_calendar(&db.conn, 1, name, None, None, None, &["event"])
            .await
            .unwrap();
    }
    let made = event_set(
        &db,
        1,
        json!({"create":{
            "todo":{"item":{"kind":"todo"}}, "note":{"item":{"kind":"note"}}
        }}),
    )
    .await
    .unwrap();
    assert_eq!(made["created"]["todo"]["calendarId"], todos.to_string());
    let list = calendar::get_all(&db.conn, 1).await.unwrap();
    let notes = list
        .iter()
        .find(|calendar| calendar.name == "Notes 3")
        .unwrap();
    assert_eq!(made["created"]["note"]["calendarId"], notes.id);
    assert_eq!(notes.allowed_kinds, ["note"]);
}

#[tokio::test]
async fn calendar_create_reports_missing_or_invalid_calendar_ids() {
    let (_dir, db, _store, _) = event_fixture().await;
    let reply = event_set(
        &db,
        1,
        json!({"create":{
            "missing":{"item":{"kind":"event"}},
            "bad":{"calendarId":"not-a-uuid","item":{"kind":"todo"}},
            "wrongType":{"calendarId":5,"item":{"kind":"note"}}
        }}),
    )
    .await
    .unwrap();
    assert!(reply["created"].is_null());
    for key in ["missing", "bad", "wrongType"] {
        assert_eq!(reply["notCreated"][key]["type"], "invalidProperties");
        assert!(
            reply["notCreated"][key]["description"]
                .as_str()
                .unwrap()
                .contains("calendarId")
        );
    }
}

#[tokio::test]
async fn plain_text_contacts_are_names_and_are_not_indexed() {
    let (_dir, db, store, _) = event_fixture().await;
    let cal = calendar::create_calendar(&db.conn, 1, "Journal", None, None, None, &["note"])
        .await
        .unwrap();
    let raw = raw_document(
        "BEGIN:VJOURNAL\r\nUID:note\r\nCONTACT:Jim Dolittle\\, +1-919-555-1234\r\nCONTACT:friend@example.org\r\nEND:VJOURNAL\r\n",
    );
    let EventPutOutcome::Stored { id, .. } = phone_put(&db, cal, "note", &raw).await.unwrap()
    else {
        panic!("note rejected")
    };
    let result = query(&db, &store, 1, json!({"person":["friend@example.org"]}))
        .await
        .unwrap();
    assert_eq!(
        result["past"]["rows"][0]["who"],
        json!([
            {"email":null,"name":"Jim Dolittle, +1-919-555-1234"}, {"email":"friend@example.org"}
        ])
    );
    let indexed: i64 = db
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM calendar_item_person WHERE event_id=?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexed, 1);
}

#[tokio::test]
async fn recurring_all_day_todo_reports_the_occurrence_due_date() {
    let (_dir, db, store, _) = event_fixture().await;
    let cal = calendar::create_calendar(&db.conn, 1, "Tasks", None, None, None, &["todo"])
        .await
        .unwrap();
    let raw = raw_document(
        "BEGIN:VTODO\r\nUID:daily\r\nDTSTART;VALUE=DATE:20240101\r\nDUE;VALUE=DATE:20240102\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEXDATE;VALUE=DATE:20240101\r\nEND:VTODO\r\n",
    );
    phone_put(&db, cal, "daily", &raw).await.unwrap();
    let page = query(&db, &store, 1, json!({"show":["todo"]}))
        .await
        .unwrap();
    assert_eq!(
        page["ahead"]["rows"][0]["due"],
        json!({"date":"2024-01-03"})
    );
    assert_eq!(
        page["ahead"]["rows"][0]["at"],
        instant("2024-01-02T14:00:00Z")
    );
}

#[tokio::test]
async fn past_calendar_kinds_include_events_without_a_person() {
    let (_dir, db, store, cal) = event_fixture().await;
    let yesterday = (datetime::Utc::now() - datetime::Duration::days(1))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    create_item_event(&db, cal, json!({"local":yesterday,"zone":"UTC"})).await;
    for (kinds, expected) in [
        (json!(["event", "todo", "note"]), 1),
        (json!(["event", "note", "mail"]), 0),
        (json!(["event", "todo", "chat"]), 0),
    ] {
        let page = query(&db, &store, 1, json!({"sides":["past"],"show":kinds}))
            .await
            .unwrap();
        assert_eq!(rows(&page, "past").len(), expected);
    }
}

async fn phone_put(db: &Db, cal: uuid::Uuid, uid: &str, data: &Value) -> Result<EventPutOutcome> {
    calendar::conditional_upsert_event_by_uid(
        &db.conn,
        1,
        cal,
        uid,
        data,
        &DavPrecondition::default(),
    )
    .await
}

#[tokio::test]
async fn phone_recurrence_completion_and_moved_series() {
    let (_dir, db, store, event_calendar) = event_fixture().await;
    let todo_calendar =
        calendar::create_calendar(&db.conn, 1, "Phone Tasks", None, None, None, &["todo"])
            .await
            .unwrap();
    let raw = raw_document(concat!(
        "BEGIN:VTODO\r\nUID:daily\r\nDTSTAMP:20240101T080000Z\r\nDTSTART:20240101T080000Z\r\nDUE:20240101T100000Z\r\nRRULE:FREQ=DAILY;COUNT=4\r\nSUMMARY:Daily\r\nEND:VTODO\r\n",
        "BEGIN:VTODO\r\nUID:daily\r\nRECURRENCE-ID:20240101T080000Z\r\nSTATUS:COMPLETED\r\nCOMPLETED:20240101T110000Z\r\nEND:VTODO\r\n",
        "BEGIN:VTODO\r\nUID:daily\r\nRECURRENCE-ID:20240102T080000Z\r\nSTATUS:COMPLETED\r\nCOMPLETED:20240102T110000Z\r\nEND:VTODO\r\n",
    ));
    let error = phone_put(&db, event_calendar, "daily", &raw)
        .await
        .err()
        .unwrap();
    assert!(error.is::<calendar::KindNotAllowed>());
    assert!(matches!(
        phone_put(&db, todo_calendar, "daily", &raw).await.unwrap(),
        EventPutOutcome::Stored { created: true, .. }
    ));

    let moved = |date| {
        raw_document(&format!(
            "BEGIN:VTODO\r\nUID:moved\r\nDTSTAMP:20240101T080000Z\r\nDTSTART:{date}T080000Z\r\nDUE:{date}T090000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:Moved\r\nEND:VTODO\r\n"
        ))
    };
    phone_put(&db, todo_calendar, "moved", &moved("20240101"))
        .await
        .unwrap();
    phone_put(&db, todo_calendar, "moved", &moved("20240104"))
        .await
        .unwrap();
    let result = query(&db, &store, 1, json!({"show":["todo"]}))
        .await
        .unwrap();
    assert_eq!(titles(&result, "ahead"), ["Daily", "Moved"]);
    assert_eq!(
        result["ahead"]["rows"][0]["at"],
        instant("2024-01-03T10:00:00Z")
    );
    assert_eq!(
        result["ahead"]["rows"][0]["occurrence"],
        "2024-01-03T08:00:00"
    );
    assert_eq!(
        result["ahead"]["rows"][1]["at"],
        instant("2024-01-04T09:00:00Z")
    );
    assert_eq!(titles(&result, "past"), ["Daily"]);
    assert_eq!(
        result["past"]["rows"][0]["at"],
        instant("2024-01-02T11:00:00Z")
    );
    assert_eq!(
        result["past"]["rows"][0]["occurrence"],
        "2024-01-02T08:00:00"
    );
}

#[tokio::test]
async fn an_open_todo_stays_ahead_when_its_dates_cannot_be_worked_out() {
    let (_dir, db, store, _) = event_fixture().await;
    let cal = calendar::create_calendar(&db.conn, 1, "Phone Tasks", None, None, None, &["todo"])
        .await
        .unwrap();
    let done = |uid: &str, original: &str| {
        format!(
            "BEGIN:VTODO\r\nUID:{uid}\r\nRECURRENCE-ID:{original}\r\nSTATUS:COMPLETED\r\nCOMPLETED:{original}\r\nEND:VTODO\r\n"
        )
    };
    for (uid, lines, finished) in [
        (
            "zone",
            "DTSTART;TZID=Nowhere/Land:20240101T080000\r\nDUE;TZID=Nowhere/Land:20240101T100000\r\n",
            vec![],
        ),
        (
            "rule",
            "DTSTART:20240102T080000Z\r\nRRULE:FREQ=SOMETIMES\r\n",
            vec!["20240102T080000Z"],
        ),
        (
            "excluded",
            "DTSTART:20240103T080000Z\r\nEXDATE:20240103T080000Z\r\n",
            vec![],
        ),
        (
            "exrule",
            "DTSTART:20240104T080000Z\r\nRRULE:FREQ=DAILY;COUNT=4\r\nEXRULE:FREQ=DAILY;INTERVAL=2;COUNT=2\r\n",
            vec!["20240104T080000Z"],
        ),
        (
            "over",
            "DTSTART:20240106T080000Z\r\nRRULE:FREQ=DAILY;COUNT=2\r\n",
            vec!["20240106T080000Z", "20240107T080000Z"],
        ),
    ] {
        let raw = raw_document(&format!(
            "BEGIN:VTODO\r\nUID:{uid}\r\nDTSTAMP:20240101T080000Z\r\nSUMMARY:{uid}\r\n{lines}END:VTODO\r\n{}",
            finished
                .iter()
                .map(|original| done(uid, original))
                .collect::<String>()
        ));
        phone_put(&db, cal, uid, &raw).await.unwrap();
    }
    let result = query(&db, &store, 1, json!({})).await.unwrap();
    assert_eq!(
        titles(&result, "ahead"),
        ["zone", "rule", "excluded", "exrule"]
    );
    for (row, (at, occurrence, limited)) in rows(&result, "ahead").iter().zip([
        ("2024-01-01T10:00:00Z", Value::Null, json!(true)),
        ("2024-01-02T08:00:00Z", Value::Null, json!(true)),
        ("2024-01-03T08:00:00Z", Value::Null, Value::Null),
        (
            "2024-01-05T08:00:00Z",
            json!("2024-01-05T08:00:00"),
            json!(true),
        ),
    ]) {
        assert_eq!(row["at"], instant(at), "{row}");
        assert_eq!(row["occurrence"], occurrence, "{row}");
        assert_eq!(row["limited"], limited, "{row}");
    }
}

#[tokio::test]
async fn finished_series_shows_what_was_done_last() {
    let (_dir, db, store, _) = event_fixture().await;
    let cal = calendar::create_calendar(&db.conn, 1, "Phone Tasks", None, None, None, &["todo"])
        .await
        .unwrap();
    for (series, at, occurrence) in [
        (
            "20240101T110000Z",
            "2024-01-02T11:00:00Z",
            json!("2024-01-02T08:00:00"),
        ),
        ("20240103T110000Z", "2024-01-03T11:00:00Z", Value::Null),
    ] {
        let raw = raw_document(&format!(
            "BEGIN:VTODO\r\nUID:series\r\nDTSTAMP:20240101T080000Z\r\nDTSTART:20240101T080000Z\r\nDUE:20240101T100000Z\r\nRRULE:FREQ=DAILY;COUNT=2\r\nSUMMARY:Series\r\nSTATUS:COMPLETED\r\nCOMPLETED:{series}\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:series\r\nRECURRENCE-ID:20240102T080000Z\r\nSTATUS:COMPLETED\r\nCOMPLETED:20240102T110000Z\r\nEND:VTODO\r\n"
        ));
        phone_put(&db, cal, "series", &raw).await.unwrap();
        let result = query(&db, &store, 1, json!({"show":["todo"]}))
            .await
            .unwrap();
        assert!(rows(&result, "ahead").is_empty());
        assert_eq!(titles(&result, "past"), ["Series"]);
        let row = &result["past"]["rows"][0];
        assert_eq!(row["at"], instant(at));
        assert_eq!(row["occurrence"], occurrence);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_first_items_share_the_phone_lists() {
    let (_dir, db, _store, _cal) = event_fixture().await;
    let request = || json!({"create":{"t":{"item":{"kind":"todo"}},"n":{"item":{"kind":"note"}}}});
    let (a, b) = tokio::join!(event_set(&db, 1, request()), event_set(&db, 1, request()));
    let (a, b) = (a.unwrap(), b.unwrap());
    let calendars = calendar::get_all(&db.conn, 1).await.unwrap();
    for (key, name, kind) in [("t", "To-dos", "todo"), ("n", "Notes", "note")] {
        let matches: Vec<_> = calendars.iter().filter(|cal| cal.name == name).collect();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].allowed_kinds, [kind]);
        assert_eq!(a["created"][key]["calendarId"], matches[0].id);
        assert_eq!(b["created"][key]["calendarId"], matches[0].id);
    }
}

#[tokio::test]
async fn contacts_and_links_survive_a_note_edit_and_follow_mail() {
    let (_dir, db, store, _cal) = event_fixture().await;
    let note_cal =
        calendar::create_calendar(&db.conn, 1, "Phone Notes", None, None, None, &["note"])
            .await
            .unwrap();
    let unknown = "x-Phone;custom=\"X,Y\":their value\r\n  preserved folding\r\n";
    let raw = raw_document(&format!(
        "BEGIN:VJOURNAL\r\nUID:note\r\nDTSTAMP:20240101T080000Z\r\nLAST-MODIFIED:20240102T080000Z\r\nCONTACT:guest@example.org\r\nLINK:mid:shared%40example.org\r\nLINK:mid:gone@example.org\r\nRELATED-TO:calendar-item\r\n{unknown}SUMMARY:Note\r\nEND:VJOURNAL\r\n"
    ));
    let EventPutOutcome::Stored { id, .. } = calendar::conditional_upsert_event_by_uid(
        &db.conn,
        1,
        note_cal,
        "note",
        &raw,
        &DavPrecondition::default(),
    )
    .await
    .unwrap() else {
        panic!("note rejected")
    };
    let mailbox = |name, special_use: Option<&str>| {
        store
            .create_mailbox(
                1,
                name,
                None,
                mds::ContainerAttrs {
                    special_use: special_use.map(str::to_owned),
                    subscribed: false,
                    extra: json!({}),
                },
            )
            .unwrap()
    };
    let inbox = mailbox("Inbox", Some("\\Inbox"));
    let other = mailbox("Other", None);
    let trash = mailbox("Trash", Some("\\Trash"));
    let junk = mailbox("Junk", Some("\\Junk"));
    let blob = store.put_blob(b"Subject: Linked\r\n\r\nBody\r\n").unwrap();
    let mail = |folders: &[mds::ContainerId], mid: &str, at| {
        store
            .create_with_memberships(
                1,
                folders,
                blob,
                EmailEnvelope {
                    from: "owner@example.org".into(),
                    to: vec![],
                    cc: vec![],
                    bcc: vec![],
                    reply_to: vec![],
                    subject: "Linked".into(),
                    date: at,
                    message_id: Some(mid.into()),
                },
                &[],
                mds::Flags(0),
                mds::Tags::default(),
                at,
                false,
                0,
            )
            .unwrap()
    };
    let (older, _) = mail(&[other], "shared@example.org", 1);
    let (visible, _) = mail(&[inbox, other], "<shared@example.org>", 2);
    mail(&[trash], "shared@example.org", 0);
    mail(&[junk], "shared@example.org", 0);
    let matching = store
        .find_items_by_message_id(1, "<shared@example.org>")
        .unwrap();
    assert_eq!(matching.len(), 4);
    assert!(matching.contains(&older) && matching.contains(&visible));
    let (gone, _) = mail(&[other], "gone@example.org", 4);
    store.delete_email(1, gone).unwrap();
    let person = json!({"person":["guest@example.org"]});
    let reply = query(&db, &store, 1, person.clone()).await.unwrap();
    assert!(rows(&reply, "ahead").is_empty());
    let note = &rows(&reply, "past")[0];
    assert_eq!(note["kind"], "note");
    assert_eq!(note["who"][0]["email"], "guest@example.org");
    assert_eq!(note["at"], instant("2024-01-02T08:00:00Z"));
    assert_eq!(note["links"][0]["emailId"], older.0.to_string());
    assert_eq!(note["links"][1]["emailId"], Value::Null);
    assert_eq!(note["relatedTo"], json!(["calendar-item"]));
    store.delete_email(1, older).unwrap();
    let updated = event_set(
        &db,
        1,
        json!({"update":{(id.to_string()):{"item":{"title":"Changed"}}}}),
    )
    .await
    .unwrap();
    assert!(
        updated["updated"].get(id.to_string()).is_some(),
        "{updated}"
    );
    let stored = calendar::get_event_by_uid(&db.conn, 1, note_cal, "note")
        .await
        .unwrap()
        .unwrap();
    assert!(stored.document().unwrap().contains(unknown));
    let reply = query(&db, &store, 1, person).await.unwrap();
    let note = &rows(&reply, "past")[0];
    assert_eq!(note["title"], "Changed");
    assert!(note["at"].as_i64().unwrap() > instant("2024-01-02T08:00:00Z"));
    assert_eq!(note["links"][0]["emailId"], visible.0.to_string());
}

#[tokio::test]
async fn equal_times_page_across_calendar_kinds() {
    let (_dir, db, store, cal) = event_fixture().await;
    let now = datetime::Utc::now() - datetime::Duration::hours(2);
    let time = now.format("%Y-%m-%dT%H:%M:%S").to_string();
    let clock = now.format("%Y%m%dT%H%M%SZ");
    let note = raw_document(&format!(
        "BEGIN:VJOURNAL\r\nUID:note\r\nDTSTAMP:{clock}\r\nLAST-MODIFIED:{clock}\r\nCONTACT:guest@example.org\r\nEND:VJOURNAL\r\n"
    ));
    let made = event_set(&db, 1, json!({"create":{
        "t":{"item":{"kind":"todo","status":"COMPLETED","done":{"local":time,"zone":"UTC"},"contacts":["guest@example.org"]}},
        "n":{(davproto::ical::RAW_ICAL_KEY):note[davproto::ical::RAW_ICAL_KEY],"uid":"note"},
        "e":{"calendarId":cal,"item":{"start":{"local":time,"zone":"UTC"},"contacts":["guest@example.org"]}}
    }})).await.unwrap();
    assert_eq!(made["created"].as_object().unwrap().len(), 3, "{made}");
    let mut args = json!({"sides":["past"],"person":["guest@example.org"],"limit":1});
    for kind in ["todo", "note", "event"] {
        let page = query(&db, &store, 1, args).await.unwrap();
        assert_eq!(rows(&page, "past").len(), 1);
        assert_eq!(page["past"]["rows"][0]["kind"], kind);
        assert_eq!(page["past"]["rows"][0]["at"], now.timestamp() * 1000);
        args = json!({"limit":1,"cursor":page["past"]["cursor"]});
    }
    assert_eq!(args["cursor"], Value::Null);
}
