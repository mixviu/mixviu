// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use serde_json::json;

async fn query_ready(db: &Db, query: serde_json::Value) -> serde_json::Value {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let page = event_query(db, 1, query.clone()).await.unwrap();
            if page["indexPending"] == false {
                break page;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

async fn setup() -> (tempfile::TempDir, Db, Uuid) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::connect(
        dir.path().join("mail.sqlite").to_str().unwrap(),
        dir.path().join("blobs").to_str().unwrap(),
    )
    .await
    .unwrap();
    db.migrate().await.unwrap();
    db.conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO accounts(id,email,password) VALUES(1,'user@example.org','unused')",
            [],
        )
        .unwrap();
    let calendar = db::calendar::create_calendar(&db.conn, 1, "Test", None, None, None, &["event"])
        .await
        .unwrap();
    (dir, db, calendar)
}

#[tokio::test]
async fn account_zone_indexes_dav_and_jmap_all_day_events() {
    let (_dir, db, calendar) = setup().await;
    let set_zone =
        |zone| super::super::account_settings::call(&db, 1, "Account/set", json!({"zone":zone}));
    assert!(set_zone("Mars/Olympus").await.is_err());
    set_zone("UTC").await.unwrap();
    let raw = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:dav-day\r\nDTSTART;VALUE=DATE:20270102\r\nDTEND;VALUE=DATE:20270103\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let put = db::calendar::conditional_upsert_event_by_uid(
        &db.conn,
        1,
        calendar,
        "dav-day",
        &json!({(ical::RAW_ICAL_KEY):raw}),
        &Default::default(),
    )
    .await
    .unwrap();
    let db::calendar::EventPutOutcome::Stored { id: dav, .. } = put else {
        panic!("expected stored event")
    };
    let created = event_set(
        &db,
        1,
        json!({"create":{"jmap":{"calendarId":calendar,"item":{
            "start":{"date":"2027-01-02"}
        }}}}),
    )
    .await
    .unwrap();
    let id = &created["created"]["jmap"]["id"];
    assert!(id.is_string());
    set_zone("Australia/Brisbane").await.unwrap();
    let prefs = super::super::account_settings::call(&db, 1, "Account/get", json!({}))
        .await
        .unwrap();
    assert_eq!(prefs["zone"], "Australia/Brisbane");
    let page = query_ready(
        &db,
        json!({"filter":{"after":"2027-01-01T14:00:00Z","before":"2027-01-02T14:00:00Z"}}),
    )
    .await;
    assert_eq!(page["total"], 2);
    for row in page["occurrences"].as_array().unwrap() {
        let at = |time: &str| {
            time.parse::<datetime::DateTime<datetime::Utc>>()
                .unwrap()
                .timestamp()
        };
        assert_eq!(row["instant"], at("2027-01-01T14:00:00Z"));
        assert_eq!(row["end"], at("2027-01-02T14:00:00Z"));
    }
    let read = event_get(&db, 1, json!({"ids":[dav,id]})).await.unwrap();
    let list = read["list"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert!(
        list.iter()
            .all(|row| row["start"] == "2027-01-01T14:00:00+00:00"
                && row["end"] == "2027-01-02T14:00:00+00:00")
    );
    assert_eq!(
        list.iter()
            .find(|row| row["id"] == dav.to_string())
            .unwrap()["data"][ical::RAW_ICAL_KEY],
        raw
    );
}

#[tokio::test]
async fn calendar_query_total_paginates_every_matching_occurrence() {
    for days_ahead in [0, 800] {
        let (_dir, db, calendar) = setup().await;
        let start = datetime::Utc::now()
            + datetime::Duration::days(days_ahead)
            + datetime::Duration::hours(1);
        let later = start + datetime::Duration::days(4);
        let local =
            |time: datetime::DateTime<datetime::Utc>| time.format("%Y-%m-%dT%H:%M:%S").to_string();
        let created = event_set(&db, 1, json!({"create":{
            "repeat":{"calendarId":calendar,"item":{"start":{"local":local(start),"zone":"UTC"},"rule":"FREQ=DAILY;COUNT=3"}},
            "later":{"calendarId":calendar,"item":{"start":{"local":local(later),"zone":"UTC"}}},
        }})).await.unwrap();
        let repeat_id = created["created"]["repeat"]["id"].as_str().unwrap();
        let later_id = created["created"]["later"]["id"].as_str().unwrap();
        let plain = query_ready(&db, json!({})).await;
        assert_eq!(plain["total"], 2);

        let mut args = json!({"limit":1,"position":0,"filter":{
            "after":(start - datetime::Duration::minutes(1)).to_rfc3339(),
            "before":(later + datetime::Duration::minutes(1)).to_rfc3339(),
        }});
        let first = query_ready(&db, args.clone()).await;
        let total = first["total"].as_u64().unwrap();
        let mut seen = Vec::new();
        for position in 0..total {
            args["position"] = json!(position);
            let page = query_ready(&db, args.clone()).await;
            assert_eq!(page["recurrenceLimited"], false);
            assert_eq!(page["total"], json!(total));
            let rows = page["occurrences"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            seen.push((
                rows[0]["id"].as_str().unwrap().to_owned(),
                rows[0]["instant"].as_i64().unwrap(),
            ));
        }
        assert_eq!(
            seen,
            [
                (repeat_id.to_owned(), start.timestamp()),
                (
                    repeat_id.to_owned(),
                    (start + datetime::Duration::days(1)).timestamp()
                ),
                (
                    repeat_id.to_owned(),
                    (start + datetime::Duration::days(2)).timestamp()
                ),
                (later_id.to_owned(), later.timestamp()),
            ],
            "{days_ahead} days ahead"
        );
    }
}

#[tokio::test]
async fn calendar_query_applies_position_to_list_person_and_window() {
    let (_dir, db, calendar) = setup().await;
    let near = datetime::Utc::now() + datetime::Duration::hours(1);
    let far = near + datetime::Duration::days(800);
    let mut last = Uuid::nil();
    for minute in 0..51 {
        let uid = format!("page-{minute}");
        let shift = datetime::Duration::minutes(minute);
        let start = (near + shift).format("%Y%m%dT%H%M%SZ");
        let added = (far + shift).format("%Y%m%dT%H%M%SZ");
        let raw = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:{start}\r\nRDATE:{added}\r\nATTENDEE:mailto:guest@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let db::calendar::EventPutOutcome::Stored { id, .. } =
            db::calendar::conditional_upsert_event_by_uid(
                &db.conn,
                1,
                calendar,
                &uid,
                &json!({(ical::RAW_ICAL_KEY): raw}),
                &Default::default(),
            )
            .await
            .unwrap()
        else {
            panic!("expected stored event")
        };
        last = id;
    }
    let range = |start: datetime::DateTime<datetime::Utc>| {
        json!({
            "after":(start - datetime::Duration::minutes(1)).to_rfc3339(),
            "before":(start + datetime::Duration::hours(1)).to_rfc3339(),
        })
    };
    for filter in [
        json!({}),
        json!({"calendarId":calendar}),
        json!({"person":"guest@example.org"}),
        range(near),
        range(far),
    ] {
        let mut args = json!({"position":50,"limit":50,"filter":filter});
        let page = query_ready(&db, args.clone()).await;
        assert_eq!(page["position"], 50, "{args}");
        assert_eq!(page["ids"], json!([last]), "{args}");
        assert_eq!(page["total"], 51, "{args}");

        args["position"] = json!(100);
        let page = query_ready(&db, args.clone()).await;
        assert_eq!(page["position"], 100, "{args}");
        assert_eq!(page["ids"], json!([]), "{args}");
        assert_eq!(page["total"], 51, "{args}");
    }
    let first = query_ready(&db, json!({"limit":50})).await;
    for position in [serde_json::Value::Null, json!(0)] {
        let page = query_ready(
            &db,
            json!({"position":position,"cursor":first["cursor"],"limit":50}),
        )
        .await;
        assert_eq!(page["ids"], json!([last]));
        assert_eq!(page["total"], 51);
        assert_eq!(page["position"], 0);
    }
    let error = event_query(&db, 1, json!({"position":1,"cursor":first["cursor"]}))
        .await
        .unwrap_err();
    let error = error.downcast_ref::<JmapMethodError>().unwrap();
    assert_eq!(error.error_type, "invalidArguments");
    assert!(error.description.as_deref().unwrap().contains("only one"));
}

#[tokio::test]
async fn calendar_main_etags_survive_rebuild_and_zone_change_until_a_phone_writes() {
    let (_dir, db, calendar) = setup().await;
    let mut expected = Vec::new();
    for (uid, fields, start, end) in [
        (
            "zoned",
            "DTSTART;TZID=Australia/Sydney:20270101T100000\r\nDTEND;TZID=Australia/Sydney:20270101T110000\r\n",
            "2027-01-01T10:00:00+00:00",
            Some("2027-01-01T11:00:00+00:00"),
        ),
        (
            "floating",
            "DTSTART:20270101T100000\r\nDTEND:20270101T110000\r\n",
            "2027-01-01T10:00:00+00:00",
            Some("2027-01-01T11:00:00+00:00"),
        ),
        (
            "day",
            "DTSTART;VALUE=DATE:20270101\r\nDTEND;VALUE=DATE:20270102\r\n",
            "2027-01-01T00:00:00+00:00",
            Some("2027-01-02T00:00:00+00:00"),
        ),
        (
            "duration",
            "DTSTART:20270101T100000Z\r\nDURATION:PT1H\r\n",
            "2027-01-01T10:00:00+00:00",
            None,
        ),
        ("legacy", "", "2027-01-01T10:00:00+00:00", None),
    ] {
        let mut data = json!({"@type":"Event","uid":uid,"title":"Original"});
        if !fields.is_empty() {
            data[ical::RAW_ICAL_KEY] = json!(format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:Original\r\n{fields}END:VEVENT\r\nEND:VCALENDAR\r\n"
            ));
        }
        let stamp = "2026-12-29 01:02:03";
        let tag =
            davproto::etag::for_event(uid, Some("Original"), Some(start), end, Some(stamp), &data);
        db.conn.lock().unwrap().execute(
            "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data,title,start_dt,end_dt,updated_at)
             VALUES(?1,?2,1,?3,?4,'Original',?5,?6,?7)",
            rusqlite::params![Uuid::new_v4().to_string(),calendar.to_string(),uid,data.to_string(),start,end,stamp],
        ).unwrap();
        let event = db::calendar::get_event_by_uid(&db.conn, 1, calendar, uid)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.etag(), tag);
        expected.push((uid, tag, event.document().unwrap()));
    }
    let search = json!({"filter":{"after":datetime::Utc::now().to_rfc3339()}});
    query_ready(&db, search.clone()).await;
    for zone in [None, Some("Asia/Tokyo")] {
        if let Some(zone) = zone {
            db::calendar::update_calendar(&db.conn, 1, calendar, &json!({"timezone":zone}))
                .await
                .unwrap();
            query_ready(&db, search.clone()).await;
        }
        let rows = db::calendar::list_events_in_calendar(&db.conn, 1, calendar, 10)
            .await
            .unwrap();
        for (uid, tag, document) in &expected {
            let row = rows.iter().find(|row| row.uid == *uid).unwrap();
            assert_eq!(row.etag(), *tag, "{uid} at {zone:?}");
            assert_eq!(row.document().unwrap(), *document);
        }
    }
    for (uid, tag, document) in expected {
        let edited = document.replace("SUMMARY:Original", "SUMMARY:Phone edit");
        let precondition = db::DavPrecondition {
            if_match: Some(db::IfClause::Tags(vec![tag.clone()])),
            ..Default::default()
        };
        let data = json!({(ical::RAW_ICAL_KEY):edited});
        let db::calendar::EventPutOutcome::Stored {
            etag,
            created: false,
            ..
        } = db::calendar::conditional_upsert_event_by_uid(
            &db.conn,
            1,
            calendar,
            uid,
            &data,
            &precondition,
        )
        .await
        .unwrap()
        else {
            panic!("the phone's If-Match was refused for {uid}");
        };
        let row = db::calendar::get_event_by_uid(&db.conn, 1, calendar, uid)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(etag, tag);
        assert_eq!(row.etag(), etag);
        assert_eq!(row.document().unwrap(), edited);
    }
}

#[tokio::test]
async fn calendar_unreadable_rows_do_not_block_rebuild_query_or_get() {
    let (_dir, db, calendar) = setup().await;
    let retired = "00000000-0000-4000-8000-000000000001";
    let bad_type = "00000000-0000-4000-8000-000000000002";
    let valid = "00000000-0000-4000-8000-000000000003";
    let start = datetime::Utc::now() + datetime::Duration::days(750);
    {
        let conn = db.conn.lock().unwrap();
        let sql = "INSERT INTO calendar_events(id, calendar_id, account_id, uid, data, start_dt)
                   VALUES (?1, ?2, 1, ?1, ?3, ?4)";
        conn.execute(
            sql,
            rusqlite::params![
                retired,
                calendar.to_string(),
                json!({(ical::RETIRED_ICAL_KEY): "retired"}).to_string(),
                start.to_rfc3339()
            ],
        )
        .unwrap();
        conn.execute(
            sql,
            rusqlite::params![
                bad_type,
                calendar.to_string(),
                [0xff_u8].as_slice(),
                start.to_rfc3339()
            ],
        )
        .unwrap();
        conn.execute(
            sql,
            rusqlite::params![valid, calendar.to_string(), "{}", start.to_rfc3339()],
        )
        .unwrap();
    }
    let indexed = query_ready(
        &db,
        json!({"filter":{"after":datetime::Utc::now().to_rfc3339()}}),
    )
    .await;
    assert_eq!(indexed["ids"], json!([]));
    let indexed = event_query(&db, 1, json!({})).await.unwrap();
    assert_eq!(indexed["recurrenceStatuses"][retired], "unsupportedRule");
    assert_eq!(indexed["recurrenceStatuses"][bad_type], "unsupportedRule");
    assert_eq!(indexed["recurrenceStatuses"][valid], "complete");

    let outside = event_query(
        &db,
        1,
        json!({"filter":{
            "after": (start - datetime::Duration::hours(1)).to_rfc3339(),
            "before": (start + datetime::Duration::hours(1)).to_rfc3339(),
        }}),
    )
    .await
    .unwrap();
    assert_eq!(outside["ids"], json!([valid]));
    assert_eq!(outside["recurrenceLimited"], true);

    let found = event_get(&db, 1, json!({"ids":[retired,bad_type,valid]}))
        .await
        .unwrap();
    assert_eq!(found["list"].as_array().unwrap().len(), 1);
    assert_eq!(found["list"][0]["id"], valid);
    assert_eq!(found["notFound"], json!([retired, bad_type]));
    let found = event_get(&db, 1, json!({})).await.unwrap();
    assert_eq!(found["list"].as_array().unwrap().len(), 1);
    assert_eq!(found["list"][0]["id"], valid);
}

#[tokio::test]
async fn calendar_indexed_window_reports_unreadable_items() {
    let (_dir, db, calendar) = setup().await;
    let now = datetime::Utc::now();
    let start = (now + datetime::Duration::hours(1)).to_rfc3339();
    let id = Uuid::new_v4();
    let broken = json!({(ical::RAW_ICAL_KEY):"BEGIN:VCALENDAR\r\nBROKEN\r\nEND:VCALENDAR\r\n"});
    db.conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data,start_dt)
         VALUES(?1,?2,1,'broken',?3,?4)",
            rusqlite::params![
                id.to_string(),
                calendar.to_string(),
                broken.to_string(),
                start
            ],
        )
        .unwrap();
    let created = event_set(
        &db,
        1,
        json!({"create":{"good":{"calendarId":calendar,"start":start}}}),
    )
    .await
    .unwrap();
    let good = &created["created"]["good"]["id"];
    let query = json!({"filter":{"after":now.to_rfc3339(),"before":(now + datetime::Duration::days(1)).to_rfc3339()}});
    let page = query_ready(&db, query.clone()).await;
    assert_eq!(page["recurrenceLimited"], true);
    assert_eq!(page["ids"], json!([good]));
    let mut person = query;
    person["filter"]["person"] = json!("guest@example.org");
    let page = query_ready(&db, person).await;
    assert_eq!(page["recurrenceLimited"], true);
}

#[tokio::test]
async fn calendar_person_query_tells_unknown_guests_from_none() {
    let (_dir, db, calendar) = setup().await;
    let now = datetime::Utc::now();
    let store = |uid: &str, raw: String| {
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES(?1,?2,1,?3,?4)",
                rusqlite::params![
                    Uuid::new_v4().to_string(),
                    calendar.to_string(),
                    uid,
                    json!({(ical::RAW_ICAL_KEY):raw}).to_string(),
                ],
            )
            .unwrap();
    };
    let start = (now + datetime::Duration::hours(1)).format("%Y%m%dT%H%M%SZ");
    store(
        "no-guests",
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:no-guests\r\nDTSTART:{start}\r\nRRULE:FREQ=DAILY\r\nEXRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ),
    );
    let all = query_ready(&db, json!({"filter":{"after":now.to_rfc3339()}})).await;
    assert_eq!(all["recurrenceLimited"], true);
    let filters = [
        json!({"person":"guest@example.org"}),
        json!({"person":"guest@example.org","after":now.to_rfc3339()}),
    ];
    for filter in &filters {
        let page = query_ready(&db, json!({"filter":filter})).await;
        assert_eq!(page["recurrenceLimited"], false);
    }
    // The guests of an item that cannot be read are unknown, and it is never in the list itself.
    store(
        "broken",
        "BEGIN:VCALENDAR\r\nBROKEN\r\nEND:VCALENDAR\r\n".into(),
    );
    db.conn
        .lock()
        .unwrap()
        .execute("DELETE FROM calendar_item_window", [])
        .unwrap();
    for filter in &filters {
        let page = query_ready(&db, json!({"filter":filter})).await;
        assert_eq!(page["recurrenceLimited"], true);
        assert_eq!(page["ids"], json!([]));
    }
    for person in ["", "UNKNOWN", "unknown"] {
        let page = query_ready(&db, json!({"filter":{"person":person}})).await;
        assert_eq!(page["ids"], json!([]));
        assert_eq!(page["total"], 0);
    }
}

#[tokio::test]
async fn calendar_window_reports_events_with_unknown_zones() {
    let (_dir, db, calendar) = setup().await;
    let created = event_set(
        &db,
        1,
        json!({"create":{"unknown":{"calendarId":calendar,"item":{
            "start":{"local":"2027-01-02T10:00:00","zone":"Unknown/Zone"},"duration":"PT1H"
        }}}}),
    )
    .await
    .unwrap();
    let id = created["created"]["unknown"]["id"].as_str().unwrap();
    let now = datetime::Utc::now();
    for date in [now, now + datetime::Duration::days(800)] {
        let page = query_ready(&db, json!({"filter":{
            "after":date.to_rfc3339(),"before":(date + datetime::Duration::days(1)).to_rfc3339(),
        }})).await;
        assert_eq!(page["ids"], json!([]));
        assert_eq!(page["recurrenceLimited"], true);
    }
    // Its guests can be read, so a query for one person is incomplete only when that person is a guest.
    let with_guest = event_set(
        &db,
        1,
        json!({"create":{"guest":{"calendarId":calendar,"item":{
            "start":{"local":"2027-01-02T10:00:00","zone":"Unknown/Zone"},"duration":"PT1H",
            "guests":[{"address":"mailto:guest@example.org"}]
        }}}}),
    )
    .await
    .unwrap();
    assert!(with_guest["created"]["guest"]["id"].is_string());
    for (person, limited) in [("guest@example.org", true), ("other@example.org", false)] {
        for filter in [
            json!({"person":person}),
            json!({"person":person,"after":now.to_rfc3339()}),
        ] {
            let page = query_ready(&db, json!({"filter":filter})).await;
            assert_eq!(page["recurrenceLimited"], limited, "{person}");
        }
    }
    let found = event_get(&db, 1, json!({"ids":[id]})).await.unwrap();
    assert_eq!(found["list"][0]["item"]["recurrenceStatus"], "unknownZone");
}

#[tokio::test]
async fn calendar_get_limits_readable_items_and_matches_canonical_uuids() {
    let (_dir, db, calendar) = setup().await;
    {
        let conn = db.conn.lock().unwrap();
        for number in 1..=202 {
            let (start, data) = if number <= 101 {
                ("2027-01-01T10:00:00+00:00", "{unreadable")
            } else {
                ("2027-01-02T10:00:00+00:00", "{}")
            };
            conn.execute(
                "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data,start_dt)
                 VALUES(?1,?2,1,?1,?3,?4)",
                rusqlite::params![
                    Uuid::from_u128(number).to_string(),
                    calendar.to_string(),
                    data,
                    start
                ],
            )
            .unwrap();
        }
    }
    let all = event_get(&db, 1, json!({})).await.unwrap();
    assert_eq!(all["list"].as_array().unwrap().len(), 100);
    assert_eq!(all["hasMore"], true);

    let id = Uuid::from_u128(102);
    let missing = Uuid::from_u128(2).simple().to_string();
    let get = event_get(&db, 1, json!({"ids":[id.simple().to_string(), missing]}))
        .await
        .unwrap();
    assert_eq!(get["list"].as_array().unwrap().len(), 1);
    assert_eq!(get["list"][0]["id"], id.to_string());
    assert_eq!(get["notFound"], json!([missing]));
}

#[tokio::test]
async fn calendar_get_stops_after_examining_one_thousand_rows() {
    let (_dir, db, calendar) = setup().await;
    let id = Uuid::new_v4();
    {
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "WITH RECURSIVE counter(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM counter WHERE n<1000)
             INSERT INTO calendar_events(id,calendar_id,account_id,uid,data,start_dt)
             SELECT 'damaged-'||n,?1,1,'damaged-'||n,'{unreadable','2027-01-01T10:00:00Z' FROM counter",
            [calendar.to_string()],
        ).unwrap();
        conn.execute(
            "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data,start_dt)
             VALUES(?1,?2,1,'good','{}','2027-01-02T10:00:00Z')",
            rusqlite::params![id.to_string(), calendar.to_string()],
        )
        .unwrap();
    }
    let capped = event_get(&db, 1, json!({})).await.unwrap();
    assert_eq!(capped["list"], json!([]));
    assert_eq!(capped["hasMore"], true);
    let explicit = event_get(&db, 1, json!({"ids":[id]})).await.unwrap();
    assert_eq!(explicit["list"][0]["id"], id.to_string());
    assert!(explicit.get("hasMore").is_none());
    db.conn
        .lock()
        .unwrap()
        .execute("DELETE FROM calendar_events WHERE id='damaged-1'", [])
        .unwrap();
    let finished = event_get(&db, 1, json!({})).await.unwrap();
    assert_eq!(finished["list"][0]["id"], id.to_string());
    assert_eq!(finished["hasMore"], false);
}

#[tokio::test]
async fn calendar_refuses_writes_without_start_or_with_invalid_fields() {
    let (_dir, db, calendar) = setup().await;
    for (item, reason) in [
        (json!({"title":"No start"}), "DTSTART"),
        (
            json!({"start":{"date":"2026-06-01"},"due":{"date":"2026-06-02"}}),
            "only valid on a to-do",
        ),
        (
            json!({"start":{"date":"2026-06-01"},"done":{"date":"2026-06-02"}}),
            "only valid on a to-do",
        ),
        (
            json!({"start":{"date":"2026-06-01"},"duration":"P1M"}),
            "years or months",
        ),
        (
            json!({"start":{"date":"2026-06-01"},"duration":"P1Y"}),
            "years or months",
        ),
    ] {
        let response = event_set(
            &db,
            1,
            json!({"create":{"c":{"calendarId":calendar,"item":item}}}),
        )
        .await
        .unwrap();
        assert_eq!(response["notCreated"]["c"]["type"], "invalidProperties");
        assert!(
            response["notCreated"]["c"]["description"]
                .as_str()
                .unwrap()
                .contains(reason)
        );
    }
    let response = event_set(
        &db,
        1,
        json!({"create":{"c":{"calendarId":calendar,"start":"2026-06-01T10:00:00Z","end":""}}}),
    )
    .await
    .unwrap();
    assert!(response["created"]["c"]["id"].is_string());
}

#[tokio::test]
async fn calendar_legacy_all_day_create_writes_at_least_one_whole_day() {
    let (_dir, db, calendar) = setup().await;
    db.conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET zone='UTC' WHERE id=1", [])
        .unwrap();
    let created = event_set(&db, 1, json!({"create":{
        "duration":{"calendarId":calendar,"start":"2026-06-01T10:00:00Z","showWithoutTime":true,"duration":"PT1H"},
        "end":{"calendarId":calendar,"start":"2026-06-01T10:00:00Z","showWithoutTime":true,"end":"2026-06-01T11:00:00Z"}
    }})).await.unwrap();
    let ids = json!([
        created["created"]["duration"]["id"],
        created["created"]["end"]["id"]
    ]);
    assert!(
        ids.as_array()
            .unwrap()
            .iter()
            .all(serde_json::Value::is_string),
        "{created}"
    );
    let found = event_get(&db, 1, json!({"ids":ids})).await.unwrap();
    let events = found["list"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    for event in events {
        assert_eq!(event["item"]["start"], json!({"date":"2026-06-01"}));
        assert_eq!(event["item"]["duration"], "P1D");
        assert_eq!(event["end"], "2026-06-02T00:00:00+00:00");
    }
}

#[tokio::test]
async fn calendar_series_start_form_change_refuses_incompatible_recurrence_dates() {
    let (_dir, db, calendar) = setup().await;
    for (start, day_two, new_start) in [
        (
            ":20260601T100000Z",
            ":20260602T100000Z",
            json!({"date":"2026-06-01"}),
        ),
        (
            ";VALUE=DATE:20260601",
            ";VALUE=DATE:20260602",
            json!({"local":"2026-06-01T10:00:00","zone":"UTC"}),
        ),
    ] {
        let (_, until) = day_two.split_once(':').unwrap();
        for (rule, extra, exception) in [
            (format!("FREQ=DAILY;UNTIL={until}"), String::new(), false),
            ("FREQ=DAILY".into(), format!("RDATE{day_two}\r\n"), false),
            ("FREQ=DAILY".into(), format!("EXDATE{day_two}\r\n"), false),
            ("FREQ=DAILY".into(), String::new(), true),
            ("FREQ=DAILY;COUNT=3".into(), String::new(), false),
        ] {
            let uid = Uuid::new_v4().to_string();
            let override_block = if exception {
                format!(
                    "BEGIN:VEVENT\r\nUID:{uid}\r\nRECURRENCE-ID{day_two}\r\nDTSTART{day_two}\r\nEND:VEVENT\r\n"
                )
            } else {
                String::new()
            };
            let raw = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART{start}\r\nRRULE:{rule}\r\n{extra}END:VEVENT\r\n{override_block}END:VCALENDAR\r\n"
            );
            let created = event_set(
                &db,
                1,
                json!({"create":{"e":{
                    "calendarId":calendar,"uid":uid,(ical::RAW_ICAL_KEY):raw,
                }}}),
            )
            .await
            .unwrap();
            let id = created["created"]["e"]["id"].as_str().unwrap();
            let edited = event_set(
                &db,
                1,
                json!({"update":{(id):{"item":{"start":new_start}}}}),
            )
            .await
            .unwrap();
            if rule.ends_with("COUNT=3") {
                assert!(edited["updated"].get(id).is_some(), "{edited}");
                let found = event_get(&db, 1, json!({"ids":[id]})).await.unwrap();
                assert_eq!(found["list"][0]["item"]["start"], new_start);
            } else {
                let error = &edited["notUpdated"][id];
                assert_eq!(error["type"], "invalidProperties", "{edited}");
                assert!(
                    error["description"]
                        .as_str()
                        .unwrap()
                        .contains("End the series and make a new one")
                );
                let found = event_get(&db, 1, json!({"ids":[id]})).await.unwrap();
                assert_eq!(found["list"][0]["data"][ical::RAW_ICAL_KEY], raw);
                // The same change is fine when it clears those dates itself.
                let cleared = json!({
                    "start":new_start,"rule":"FREQ=DAILY;COUNT=3","added":[],"excluded":[]
                });
                let edited = event_set(&db, 1, json!({"update":{(id):{"item":cleared}}}))
                    .await
                    .unwrap();
                assert_eq!(edited["updated"].get(id).is_some(), !exception, "{edited}");
            }
        }
    }
}

#[tokio::test]
async fn calendar_update_tolerates_unparseable_stored_dates() {
    let (_dir, db, calendar) = setup().await;
    let response = event_set(
        &db,
        1,
        json!({"create":{"c":{"calendarId":calendar,"title":"Old","start":"2026-06-01T10:00:00Z"}}}),
    )
    .await
    .unwrap();
    let id: Uuid = response["created"]["c"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    db.conn.lock().unwrap().execute("UPDATE calendar_events SET start_dt='not a date', end_dt='2026-06-01T10:00:00' WHERE id=?1", [id.to_string()]).unwrap();
    let response = event_set(
        &db,
        1,
        json!({"update":{id.to_string():{"title":"New","start":"","end":""}}}),
    )
    .await
    .unwrap();
    assert!(response["updated"].get(id.to_string()).is_some());
    let events = db::calendar::get_events_by_ids(&db.conn, 1, &[id])
        .await
        .unwrap();
    assert_eq!(events[0].title.as_deref(), Some("New"));
    assert_eq!(
        events[0].start_dt.as_deref(),
        Some("2026-06-01T10:00:00+00:00")
    );
    assert!(events[0].end_dt.is_none());
}

#[tokio::test]
async fn calendar_first_legacy_write_retains_the_dav_stamp() {
    let (_dir, db, calendar) = setup().await;
    let id = Uuid::new_v4();
    db.conn.lock().unwrap().execute(
        "INSERT INTO calendar_events(id, calendar_id, account_id, uid, data, title, start_dt, updated_at)
         VALUES(?1, ?2, 1, 'legacy', '{}', 'Old', '2026-06-01 09:00:00', '2026-06-01 10:00:00')",
        [id.to_string(), calendar.to_string()],
    ).unwrap();
    let result = event_set(&db, 1, json!({"update":{id.to_string():{"title":"New"}}}))
        .await
        .unwrap();
    assert!(result["updated"].get(id.to_string()).is_some());
    let row = db::calendar::get_event_by_uid(&db.conn, 1, calendar, "legacy")
        .await
        .unwrap()
        .unwrap();
    let raw = ical::raw_ical(&row.data).unwrap().unwrap();
    assert!(raw.contains("DTSTAMP:20260601T100000Z\r\n"));
    assert!(raw.contains("LAST-MODIFIED:20260601T100000Z\r\n"));
}

#[tokio::test]
async fn calendar_legacy_row_without_start_accepts_a_title_edit() {
    let (_dir, db, calendar) = setup().await;
    let id = Uuid::new_v4();
    db.conn.lock().unwrap().execute(
        "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data,title) VALUES(?1,?2,1,'legacy','{}','Old')",
        [id.to_string(), calendar.to_string()],
    ).unwrap();
    let result = event_set(&db, 1, json!({"update":{id.to_string():{"title":"New"}}}))
        .await
        .unwrap();
    assert!(result["updated"].get(id.to_string()).is_some());
    let row = db::calendar::get_event_by_uid(&db.conn, 1, calendar, "legacy")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.title.as_deref(), Some("New"));
    assert!(row.start_dt.is_none());
    assert!(row.document().unwrap().contains("SUMMARY:New"));
}

#[tokio::test]
async fn calendar_query_ignores_unparseable_date_filters() {
    let (_dir, db, calendar) = setup().await;
    event_set(
        &db,
        1,
        json!({"create":{"c":{"calendarId":calendar,"title":"Title","start":"2026-06-01T10:00:00Z"}}}),
    )
    .await
    .unwrap();
    for value in [
        json!(""),
        json!("not a date"),
        json!("2026-06-01T10:00:00"),
        json!(42),
        json!(null),
    ] {
        let response = event_query(&db, 1, json!({"filter":{"after":value,"before":value}}))
            .await
            .unwrap();
        assert_eq!(response["total"], 1);
    }
}

#[tokio::test]
async fn calendar_jmap_title_edit_preserves_dav_document() {
    let (_dir, db, calendar) = setup().await;
    let raw = concat!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n",
        "BEGIN:VEVENT\r\nUID:test\r\nRECURRENCE-ID;VALUE=DATE:20260608\r\n",
        "SUMMARY:Exception\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:test\r\nDTSTART;VALUE=DATE:20260601\r\n",
        "RRULE:FREQ=WEEKLY\r\nSUMMARY:Old\r\nX-MORE:some\r\n text\r\n",
        "BEGIN:VALARM\r\nDESCRIPTION:Alarm\r\nEND:VALARM\r\n",
        "END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let parsed = ical::parse_ics(raw).unwrap();
    let outcome = db::calendar::conditional_upsert_event_by_uid(
        &db.conn,
        1,
        calendar,
        "test",
        &parsed.data,
        &Default::default(),
    )
    .await
    .unwrap();
    let db::calendar::EventPutOutcome::Stored {
        id, created: true, ..
    } = outcome
    else {
        panic!("expected created event")
    };
    let response = event_set(&db, 1, json!({"update":{id.to_string():{"title":"New"}}}))
        .await
        .unwrap();
    assert!(response["updated"].get(id.to_string()).is_some());
    let event = db::calendar::get_event_by_uid(&db.conn, 1, calendar, "test")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event.document().unwrap(),
        raw.replace("SUMMARY:Old", "SUMMARY:New")
    );
}

#[tokio::test]
async fn calendar_jmap_item_model_round_trips() {
    let (_dir, db, calendar) = setup().await;
    let start = json!({"local":"2026-12-30T09:00:00","zone":"Australia/Brisbane"});
    let create = json!({
        "calendarId": calendar,
        "item": {
            "kind": "event", "uid":"model", "sequence":2, "title":"Title",
            "text":"Notes", "place":"Room", "status":"CONFIRMED", "start":start,
            "duration":"PT1H", "rule":"FREQ=WEEKLY;COUNT=3",
            "excluded":[{"local":"2027-01-06T09:00:00","zone":"Australia/Brisbane"}],
            "added":[{"local":"2027-01-07T09:00:00","zone":"Australia/Brisbane"}],
            "changes":{"2027-01-13T09:00:00":{"cancelled":true}},
            "organiser":{"address":"mailto:organiser@example.org"},
            "guests":[{"address":"mailto:guest@example.org","role":"REQ-PARTICIPANT","answer":"TENTATIVE"}],
            "alarms":[{"action":"DISPLAY","trigger":"-PT10M","description":"Reminder"}]
        }
    });
    let result = event_set(&db, 1, json!({"create":{"item":create}}))
        .await
        .unwrap();
    let id = &result["created"]["item"]["id"];
    let result = event_get(&db, 1, json!({"ids":[id]})).await.unwrap();
    let mut item = result["list"][0]["item"].clone();
    let me = item["organiser"].as_object_mut().unwrap().remove("me");
    assert_eq!(me, Some(json!(false)));
    for (key, expected) in create["item"].as_object().unwrap() {
        assert_eq!(&item[key], expected, "{key}");
    }
    assert!(result["list"][0]["data"].get("@type").is_none());
}

#[tokio::test]
async fn calendar_index_finds_people_occurrences_and_rebuilds_without_dav_changes() {
    let (_dir, db, calendar) = setup().await;
    let start = json!({"local":"2026-12-30T09:00:00","zone":"Australia/Brisbane"});
    let result = event_set(
        &db,
        1,
        json!({"create":{"item":{
            "calendarId":calendar, "uid":"indexed",
            "item":{
                "title":"Index", "start":start, "duration":"PT1H", "rule":"FREQ=WEEKLY;COUNT=3",
                "organiser":{"address":"mailto:organiser@Example.Org"},
                "guests":[{"address":"mailto:Guest@example.org"}]
            }
        }}}),
    )
    .await
    .unwrap();
    let id = result["created"]["item"]["id"].as_str().unwrap();
    let uuid = id.parse().unwrap();
    let before = db::calendar::get_events_by_ids(&db.conn, 1, &[uuid])
        .await
        .unwrap()[0]
        .etag();
    let query = json!({"filter":{"person":"GUEST@EXAMPLE.ORG","after":"2027-01-05T22:00:00Z","before":"2027-01-06T01:00:00Z"}});
    let page = query_ready(&db, query.clone()).await;
    assert_eq!(page["ids"], json!([id]));
    assert_eq!(
        page["occurrences"][0]["originalLocalStart"],
        "2027-01-06T09:00:00"
    );
    let mut paged = json!({"limit":1,"filter":{
        "after":"2026-12-29T00:00:00Z","before":"2027-01-16T00:00:00Z"
    }});
    let first = event_query(&db, 1, paged.clone()).await.unwrap();
    assert_eq!(
        first["occurrences"][0]["originalLocalStart"],
        "2026-12-30T09:00:00"
    );
    assert_eq!(first["total"], 3);
    paged["cursor"] = first["cursor"].clone();
    let second = event_query(&db, 1, paged.clone()).await.unwrap();
    assert_eq!(
        second["occurrences"][0]["originalLocalStart"],
        "2027-01-06T09:00:00"
    );
    assert_eq!(second["queryState"], first["queryState"]);
    let by_organiser = event_query(&db, 1, json!({"filter":{"person":"ORGANISER@example.org"}}))
        .await
        .unwrap();
    assert_eq!(by_organiser["ids"], json!([id]));
    assert_eq!(by_organiser["total"], 1);
    {
        let conn = db.conn.lock().unwrap();
        conn.execute("UPDATE calendar_item_window SET zone_data = 'old'", [])
            .unwrap();
        conn.execute("DELETE FROM calendar_item_occurrence", [])
            .unwrap();
    }
    let page = query_ready(&db, query).await;
    assert_eq!(page["ids"], json!([id]));
    let stale = event_query(&db, 1, paged).await.unwrap_err();
    let stale = stale.downcast_ref::<JmapMethodError>().unwrap();
    assert_eq!(stale.error_type, "invalidArguments");
    assert!(
        stale
            .description
            .as_deref()
            .unwrap()
            .contains("Start again")
    );
    let after = db::calendar::get_events_by_ids(&db.conn, 1, &[uuid])
        .await
        .unwrap()[0]
        .etag();
    assert_eq!(before, after);
    let changes = event_changes(&db, 1, json!({"sinceState":result["newState"]}))
        .await
        .unwrap();
    for field in ["created", "updated", "destroyed"] {
        assert_eq!(changes[field], json!([]));
    }
    event_set(&db, 1, json!({"destroy":[id]})).await.unwrap();
    let page = event_query(&db, 1, json!({"filter":{"person":"Guest@example.org"}}))
        .await
        .unwrap();
    assert_eq!(page["total"], 0);
}

#[tokio::test]
async fn calendar_timezone_updates_and_removal_rebuild_legacy_instants() {
    let (_dir, db, calendar) = setup().await;
    db.conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET zone='UTC' WHERE id=1", [])
        .unwrap();
    let response = event_set(
        &db,
        1,
        json!({"create":{"c":{
            "calendarId":calendar,"uid":"floating",
            "item":{"start":{"local":"2027-01-01T10:00:00"},"duration":"PT90M"}
        }}}),
    )
    .await
    .unwrap();
    let id = response["created"]["c"]["id"].as_str().unwrap();
    let check = |start: &'static str, end: &'static str| {
        let db = &db;
        async move {
            let result = event_get(db, 1, json!({"ids":[id]})).await.unwrap();
            for (field, expected) in [("start", start), ("end", end)] {
                let value = result["list"][0][field]
                    .as_str()
                    .unwrap()
                    .parse::<datetime::DateTime<datetime::Utc>>()
                    .unwrap();
                assert_eq!(
                    value,
                    expected
                        .parse::<datetime::DateTime<datetime::Utc>>()
                        .unwrap()
                );
            }
        }
    };
    check("2027-01-01T10:00:00Z", "2027-01-01T11:30:00Z").await;
    let bad = set(
        &db,
        1,
        json!({"update":{calendar.to_string():{"timezone":"Unknown/Zone"}}}),
    )
    .await
    .unwrap();
    assert_eq!(
        bad["notUpdated"][calendar.to_string()]["type"],
        "invalidProperties"
    );
    set(
        &db,
        1,
        json!({"update":{calendar.to_string():{"timezone":"Asia/Tokyo"}}}),
    )
    .await
    .unwrap();
    let page = query_ready(
        &db,
        json!({"filter":{"after":"2027-01-01T01:15:00Z","before":"2027-01-01T01:45:00Z"}}),
    )
    .await;
    check("2027-01-01T01:00:00Z", "2027-01-01T02:30:00Z").await;
    assert_eq!(page["ids"], json!([id]));
    set(
        &db,
        1,
        json!({"update":{calendar.to_string():{"timezone":null}}}),
    )
    .await
    .unwrap();
    let page = query_ready(
        &db,
        json!({"filter":{"after":"2027-01-01T01:15:00Z","before":"2027-01-01T01:45:00Z"}}),
    )
    .await;
    check("2027-01-01T10:00:00Z", "2027-01-01T11:30:00Z").await;
    assert_eq!(page["total"], 0);
}

#[tokio::test]
async fn calendar_request_limit_counts_the_object_around_small_raw_data() {
    let (_dir, db, calendar) = setup().await;
    let response = event_set(&db, 1, json!({"create":{"c":{
        "calendarId":calendar,"uid":"small",
        ical::RAW_ICAL_KEY:"BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:small\r\nDTSTART:20270101T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        "padding":"x".repeat(ical::MAX_ITEM_BYTES)
    }}})).await.unwrap();
    assert_eq!(response["notCreated"]["c"]["type"], "tooLarge");
}

#[tokio::test]
async fn calendar_expansion_limit_is_read_from_the_index() {
    let (_dir, db, calendar) = setup().await;
    let response = event_set(
        &db,
        1,
        json!({"create":{"c":{
            "calendarId":calendar,"item":{
                "start":{"date":"1000-01-01"},"rule":"FREQ=DAILY;COUNT=1000000"
            }
        }}}),
    )
    .await
    .unwrap();
    let id = response["created"]["c"]["id"].as_str().unwrap();
    let page = query_ready(
        &db,
        json!({"filter":{
            "after":"2027-01-01T00:00:00Z","before":"2027-02-01T00:00:00Z"
        }}),
    )
    .await;
    assert_eq!(page["recurrenceLimited"], true);
    let result = event_get(&db, 1, json!({"ids":[id]})).await.unwrap();
    assert_eq!(result["list"][0]["item"]["recurrenceStatus"], "limit");
}

#[tokio::test]
async fn calendar_distant_queries_leave_the_account_index_intact() {
    let (_dir, db, calendar) = setup().await;
    let created = event_set(
        &db,
        1,
        json!({"create":{
            "near":{"calendarId":calendar,"item":{"start":{"date":"2027-01-01"}}},
            "far":{"calendarId":calendar,"item":{"start":{"date":"2030-01-01"}}}
        }}),
    )
    .await
    .unwrap();
    let near = json!({"filter":{"after":"2027-01-01T00:00:00Z","before":"2027-01-02T00:00:00Z"}});
    let far = json!({"filter":{"after":"2030-01-01T00:00:00Z","before":"2030-01-02T00:00:00Z"}});
    let initial = query_ready(&db, near.clone()).await;
    assert_eq!(initial["ids"], json!([created["created"]["near"]["id"]]));
    for _ in 0..2 {
        let distant = query_ready(&db, far.clone()).await;
        assert_eq!(distant["ids"], json!([created["created"]["far"]["id"]]));
        assert_eq!(distant["queryState"], initial["queryState"]);
        let current = event_query(&db, 1, near.clone()).await.unwrap();
        assert_eq!(current, initial);
    }
}

#[tokio::test]
async fn calendar_rejects_malformed_calendar_filter_and_excess_ids() {
    let (_dir, db, _) = setup().await;
    for id in [json!("typo"), json!(42), json!(null)] {
        let error = event_query(&db, 1, json!({"filter":{"calendarId":id}}))
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<JmapMethodError>().unwrap().error_type,
            "invalidArguments"
        );
    }
    let ids = vec![Uuid::nil().to_string(); super::super::MAX_OBJECTS_PER_CALL + 1];
    let error = event_get(&db, 1, json!({"ids":ids})).await.unwrap_err();
    assert_eq!(
        error.downcast_ref::<JmapMethodError>().unwrap().error_type,
        "requestTooLarge"
    );
}

#[tokio::test]
async fn calendar_put_receipt_keeps_the_etag_of_its_own_write() {
    let (_dir, db, calendar) = setup().await;
    let data = |title: &str| {
        ical::parse_ics(&format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART:20270101T100000Z\r\nSUMMARY:{title}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"))
            .unwrap().data
    };
    let first = db::calendar::conditional_upsert_event_by_uid(
        &db.conn,
        1,
        calendar,
        "a",
        &data("First"),
        &Default::default(),
    )
    .await
    .unwrap();
    let row = db::calendar::get_event_by_uid(&db.conn, 1, calendar, "a")
        .await
        .unwrap()
        .unwrap();
    let expected = davproto::etag::for_event(
        "a",
        row.title.as_deref(),
        row.start_dt.as_deref(),
        row.end_dt.as_deref(),
        row.updated_at.as_deref(),
        &row.data,
    );
    let second = db::calendar::conditional_upsert_event_by_uid(
        &db.conn,
        1,
        calendar,
        "a",
        &data("Second"),
        &Default::default(),
    )
    .await
    .unwrap();
    let db::calendar::EventPutOutcome::Stored {
        etag: first,
        created: true,
        ..
    } = first
    else {
        panic!("expected a created resource receipt");
    };
    let db::calendar::EventPutOutcome::Stored {
        etag: second,
        created: false,
        ..
    } = second
    else {
        panic!("expected an updated resource receipt");
    };
    assert_eq!(first, expected);
    assert_ne!(first, second);
}
