// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;

mod declined;
mod invitation_tests;
mod pim_tests;

#[test]
fn repeated_mailto_prefixes_use_the_same_address_on_every_page() {
    let first = Query::parse(
        1,
        json!({"person":["mailto:MAILTO:a@example.org"],"limit":1}),
        100,
    )
    .unwrap();
    let rows = (1..=2)
        .map(|at| Row::new(Kind::Mail, at.to_string(), at, json!({})))
        .collect();
    let reply = page(&first, Side::Past, rows, 2, |row| row.value).unwrap();
    let second = Query::parse(1, json!({"cursor":reply["cursor"]}), 101).unwrap();
    assert_eq!(first.filter.person, ["a@example.org"]);
    assert_eq!(second.filter.person, first.filter.person);
}

#[test]
fn mailto_whitespace_is_refused_on_both_pages() {
    let first = Query::parse(1, json!({"limit":1}), 100).unwrap();
    let rows = (1..=2)
        .map(|at| Row::new(Kind::Mail, at.to_string(), at, json!({})))
        .collect();
    let page = page(&first, Side::Past, rows, 2, |row| row.value).unwrap();
    let mut cursor: Cursor = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(page["cursor"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    for address in [
        "mailto: a@example.org",
        "mailto:a @example.org",
        "mailto:a@example.org ",
    ] {
        cursor.filter.person = vec![address.into()];
        let next = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor).unwrap());
        for args in [
            json!({"person":[address]}),
            json!({"cursor":page["cursor"],"person":[address]}),
            json!({"cursor":next}),
        ] {
            let error = Query::parse(1, args, 101).err().unwrap();
            assert_eq!(
                error.downcast_ref::<InvalidQuery>().unwrap().json(),
                json!({"type":"invalidArguments","description":"Invalid address","hint":"Use email addresses in person"})
            );
        }
    }
}

#[test]
fn query_refuses_misspellings_and_accepts_its_longest_cursors() {
    let error = Query::parse(1, json!({"limt":1}), 1).err().unwrap();
    let response = error.downcast_ref::<InvalidQuery>().unwrap().json();
    assert_eq!(response["type"], "invalidArguments");
    assert!(response["hint"].is_string());
    let people: Vec<_> = (0..50)
        .map(|n| format!("{n:02}{}@example.org", "\"".repeat(306)))
        .collect();
    let query = Query::parse(
        1,
        json!({"person":people,"text":"\"".repeat(1024),"limit":1}),
        100,
    )
    .unwrap();
    let rows = (1..3)
        .map(|n| Row::new(Kind::Mail, n.to_string(), n, json!({})))
        .collect();
    let reply = page(&query, Side::Past, rows, 2, |row| row.value).unwrap();
    assert!(reply["cursor"].as_str().unwrap().len() > 32_768);
    let next = Query::parse(1, json!({"cursor":reply["cursor"]}), 99).unwrap();
    assert_eq!(next.now, 100);
    assert_eq!(next.filter.person, people);
}

async fn event_fixture() -> (
    tempfile::TempDir,
    Db,
    std::sync::Arc<SqliteMailStore>,
    uuid::Uuid,
) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::connect(":memory:", dir.path().to_str().unwrap())
        .await
        .unwrap();
    db.migrate().await.unwrap();
    let cal = uuid::Uuid::new_v4();
    {
        let conn = db.conn.lock().unwrap();
        conn.execute("INSERT INTO accounts(id,email,password,zone) VALUES(1,'owner@example.org','unused','Australia/Brisbane')", []).unwrap();
        conn.execute(
            "INSERT INTO calendars(id,account_id,name) VALUES(?1,1,'Test')",
            [cal.to_string()],
        )
        .unwrap();
    }
    let store = std::sync::Arc::new(SqliteMailStore::new(
        std::sync::Arc::new(mds::SqliteCasMds::open(dir.path().join("mail")).unwrap()),
        "example.org",
    ));
    (dir, db, store, cal)
}

async fn create_item_event(db: &Db, calendar: uuid::Uuid, start: Value) -> String {
    let response = crate::jmap::calendar::event_set(
        db,
        1,
        json!({
            "create":{"e":{"calendarId":calendar,"item":{"start":start,"title":"Meeting"}}}
        }),
    )
    .await
    .unwrap();
    response["created"]["e"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{response}"))
        .into()
}

#[tokio::test]
async fn inbox_text_search_counts_each_mail_once() {
    use crate::mailstore::{MailStore, account_id_to_setid};

    let (_dir, db, store, _cal) = event_fixture().await;
    let inbox = store
        .create_mailbox(
            1,
            "Inbox",
            None,
            mds::ContainerAttrs {
                special_use: Some("\\Inbox".into()),
                subscribed: false,
                extra: json!({}),
            },
        )
        .unwrap();
    let raw = b"Subject: needle\r\n\r\nBody\r\n";
    let hash = store.put_blob(raw).unwrap();
    store
        .mds()
        .with_set_tx(&account_id_to_setid(1), |tx| {
            tx.tx()
                .execute_batch(
                    "INSERT INTO mail_search(item_id,subject) VALUES
                     ('newer','needle'),('newer','needle'),('older','needle');",
                )
                .unwrap();
            for (id, at) in [("older", 1), ("newer", 2)] {
                tx.tx()
                    .execute(
                        "INSERT INTO item(id,blob_hash,size_bytes,received_at) VALUES(?1,?2,?3,?4)",
                        rusqlite::params![id, mds::blob::hex(&hash), raw.len() as i64, at],
                    )
                    .unwrap();
                tx.tx()
                    .execute(
                        "INSERT INTO membership(item_id,container_id,seq,change_seq,added_at)
                         VALUES(?1,?2,?3,?3,?3)",
                        rusqlite::params![id, inbox.0.to_string(), at],
                    )
                    .unwrap();
            }
            Ok(())
        })
        .unwrap();
    let result = query(
        &db,
        &store,
        1,
        json!({"sides":["past"],"show":["mail"],"text":"needle","limit":2}),
    )
    .await
    .unwrap();
    let past = &result["past"];
    assert_eq!(past["total"], 2);
    assert!(past["cursor"].is_null());
    let ids: Vec<_> = past["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["newer", "older"]);
}

#[tokio::test]
async fn person_page_reads_past_once_when_chat_revision_is_stable() {
    use crate::mailstore::{MailStore, account_id_to_setid};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let (_dir, db, store, _cal) = event_fixture().await;
    store
        .create_mailbox(
            1,
            "Chat fixture",
            None,
            mds::ContainerAttrs {
                special_use: None,
                subscribed: false,
                extra: json!({}),
            },
        )
        .unwrap();
    store
        .mds()
        .with_set_tx(&account_id_to_setid(1), |tx| {
            crate::mailstore::chat::create_schema(tx.tx())?;
            tx.tx()
                .execute_batch("INSERT OR REPLACE INTO mail_chat_state(id,revision) VALUES(1,5)")
                .unwrap();
            Ok(())
        })
        .unwrap();
    assert_eq!(store.item_chat_state(1).unwrap(), 5);
    assert_eq!(store.item_push_states(1).chat_state, 0);
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    let response = query_with_past_reader(
        &db,
        &store,
        1,
        json!({"sides":["past"],"show":["chat"],"person":["member@example.org"]}),
        move |store, account, filter| {
            counter.fetch_add(1, Ordering::Relaxed);
            store.item_past(account, filter)
        },
    )
    .await
    .unwrap();
    assert_eq!(response["states"]["Chat"], "5");
    assert_eq!(reads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn calendar_deletion_changes_the_combined_list_token() {
    let (_dir, db, store, cal) = event_fixture().await;
    let day = (datetime::Utc::now() + datetime::Duration::days(1))
        .date_naive()
        .to_string();
    let id = create_item_event(&db, cal, json!({"date":day})).await;
    let args = json!({"sides":["ahead"],"show":["event"]});
    let first = query(&db, &store, 1, args.clone()).await.unwrap();
    assert_eq!(first["ahead"]["rows"][0]["id"], id);
    let deleted = crate::jmap::calendar::set(&db, 1, json!({"destroy":[cal]}))
        .await
        .unwrap();
    let second = query(&db, &store, 1, args).await.unwrap();
    assert_eq!(second["ahead"]["total"], 0);
    assert!(first["states"]["Calendar"].is_string());
    assert_ne!(first["states"]["Calendar"], second["states"]["Calendar"]);
    assert_eq!(second["states"]["Calendar"], deleted["newState"]);
}

#[tokio::test]
async fn text_search_omits_events_from_both_sides_and_the_timer() {
    let (_dir, db, store, cal) = event_fixture().await;
    for offset in [-2, 2] {
        let day = (datetime::Utc::now() + datetime::Duration::days(offset))
            .date_naive()
            .to_string();
        create_item_event(&db, cal, json!({"date":day})).await;
    }
    let args = json!({"show":["event"]});
    let plain = query(&db, &store, 1, args.clone()).await.unwrap();
    assert_eq!(plain["ahead"]["total"], 1);
    assert_eq!(plain["past"]["total"], 1);
    assert!(plain["nextChange"].is_number());
    let mut args = args;
    args["text"] = json!("Meeting");
    let searched = query(&db, &store, 1, args).await.unwrap();
    for side in ["ahead", "past"] {
        assert_eq!(searched[side]["total"], 0);
        assert_eq!(searched[side]["rows"], json!([]));
    }
    assert!(searched["nextChange"].is_null());
}

#[tokio::test]
async fn an_unreadable_event_row_does_not_end_paging() {
    let (_dir, db, store, cal) = event_fixture().await;
    let now = datetime::Utc::now();
    let first = create_item_event(
        &db,
        cal,
        json!({
            "date":(now + datetime::Duration::days(1)).date_naive().to_string()
        }),
    )
    .await;
    let second = create_item_event(
        &db,
        cal,
        json!({
            "date":(now + datetime::Duration::days(2)).date_naive().to_string()
        }),
    )
    .await;
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE calendar_events SET data='{}' WHERE account_id=1 AND id=?1",
            [first],
        )
        .unwrap();
    let page = query(
        &db,
        &store,
        1,
        json!({"sides":["ahead"],"show":["event"],"limit":1}),
    )
    .await
    .unwrap();
    assert_eq!(page["ahead"]["rows"], json!([]));
    assert_eq!(page["recurrenceLimited"], true);
    assert!(page["ahead"]["cursor"].is_string());
    let last = query(
        &db,
        &store,
        1,
        json!({"cursor":page["ahead"]["cursor"],"limit":1}),
    )
    .await
    .unwrap();
    assert_eq!(last["ahead"]["rows"][0]["id"], second);
    assert!(last["ahead"]["cursor"].is_null());
}

#[tokio::test]
async fn ahead_keeps_overdue_sends_and_pages_events_at_the_same_now() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::connect(":memory:", dir.path().to_str().unwrap())
        .await
        .unwrap();
    db.migrate().await.unwrap();
    let store = std::sync::Arc::new(SqliteMailStore::new(
        std::sync::Arc::new(mds::SqliteCasMds::open(dir.path().join("mail")).unwrap()),
        "example.org",
    ));
    let now = datetime::Utc::now();
    let start = (now + datetime::Duration::hours(1))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    {
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO accounts(id,email,password) VALUES(1,'owner@example.org','unused');
             INSERT INTO calendars(id,account_id,name) VALUES('c',1,'Test');
             INSERT INTO email_submissions(id,account_id,email_id,envelope_from,envelope_to,send_at)
             VALUES('s',1,'draft','owner@example.org','[\"guest@example.org\"]','2026-01-01T00:00:00Z');
             INSERT INTO scheduled_submissions(id,account_id,due_ms,filing,parameters,thread_id,hold_reason)
             VALUES('s',1,1,'{}','{}','t','accountLocked');",
        ).unwrap();
        let bytes = b"From: owner@example.org\r\nTo: guest@example.org\r\nSubject: A draft\r\n\r\nPending message\r\n";
        let message = mail_parser::MessageParser::default().parse(bytes).unwrap();
        store::write_held_summary(&conn, 1, "s", &store::MailSummary::for_hold(&message)).unwrap();
    }
    // CalendarEvent/set requires a resource UUID.
    let calendar = uuid::Uuid::new_v4().to_string();
    db.conn
        .lock()
        .unwrap()
        .execute("UPDATE calendars SET id=?1 WHERE id='c'", [&calendar])
        .unwrap();
    let created = crate::jmap::calendar::event_set(&db, 1, json!({
        "create":{"e":{"calendarId":calendar,"item":{"start":{"local":start,"zone":"UTC"},"duration":"PT1H",
            "title":"Meeting","rule":"FREQ=DAILY;COUNT=3","guests":[{"address":"mailto:guest@example.org"}]}}}
    })).await.unwrap();
    let id = created["created"]["e"]["id"].as_str().unwrap();
    let first = query(
        &db,
        &store,
        1,
        json!({"sides":["ahead"],"person":["guest@example.org"],"limit":1}),
    )
    .await
    .unwrap();
    assert_eq!(first["ahead"]["total"], 2);
    assert_eq!(first["ahead"]["rows"][0]["id"], "draft");
    assert_eq!(first["ahead"]["rows"][0]["held"]["id"], "s");
    assert_eq!(first["ahead"]["rows"][0]["held"]["reason"], "accountLocked");
    assert_eq!(first["ahead"]["rows"][0]["preview"], "Pending message");
    let token = &first["ahead"]["cursor"];
    let next = query(&db, &store, 1, json!({"limit":1,"cursor":token}))
        .await
        .unwrap();
    assert_eq!(next["now"], first["now"]);
    assert!(next.get("nextChange").is_none());
    assert!(next["ahead"].get("total").is_none());
    let row = &next["ahead"]["rows"][0];
    assert_eq!(row["id"], id);
    assert_eq!(row["kind"], "event");
    assert_eq!(row["occurrence"], start);
    assert_eq!(row["start"], json!({"local":start,"zone":"UTC"}));
    assert_eq!(first["nextChange"], row["at"].as_i64().unwrap() + 3_600_000);
    let text = query(
        &db,
        &store,
        1,
        json!({"sides":["ahead"],"show":["mail"],"text":"pending message"}),
    )
    .await
    .unwrap();
    assert_eq!(text["ahead"]["total"], 1);
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE scheduled_submissions SET phase='stopped' WHERE account_id=1 AND id='s'",
            [],
        )
        .unwrap();
    let again = query(&db, &store, 1, json!({"sides":["ahead"]}))
        .await
        .unwrap();
    assert_eq!(again["ahead"]["total"], 1);
}

#[tokio::test]
async fn v2_answer_keeps_the_written_date_and_the_submission_id() {
    let (_dir, db, store, cal) = event_fixture().await;
    let day = (datetime::Utc::now() + datetime::Duration::days(2))
        .date_naive()
        .to_string();
    create_item_event(&db, cal, json!({"date":day})).await;
    {
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO email_submissions(id,account_id,email_id,envelope_from,envelope_to,send_at)
             VALUES('submission-1',1,'email-1','owner@example.org','[\"guest@example.org\"]','2026-01-01T00:00:00Z');
             INSERT INTO scheduled_submissions(id,account_id,due_ms,filing,parameters,thread_id)
             VALUES('submission-1',1,1,'{}','{}','t');",
        ).unwrap();
        let raw = b"Subject: Held hello\r\n\r\nSee you soon.\r\n";
        let message = mail_parser::MessageParser::default().parse(raw).unwrap();
        store::write_held_summary(
            &conn,
            1,
            "submission-1",
            &store::MailSummary::for_hold(&message),
        )
        .unwrap();
    }
    let first = query(&db, &store, 1, json!({"sides":["ahead"]}))
        .await
        .unwrap();
    assert_eq!(first["ahead"]["rows"][0]["id"], "email-1");
    assert_eq!(first["ahead"]["rows"][0]["held"]["id"], "submission-1");
    assert_eq!(first["ahead"]["rows"][1]["start"], json!({"date":day}));
    assert!(first["nextChange"].is_number());
    let past = query(&db, &store, 1, json!({"sides":["past"]}))
        .await
        .unwrap();
    assert!(past.get("nextChange").is_none());
    println!("ITEM_V2_EXAMPLE {first}");
}

#[tokio::test]
async fn index_ready_push_has_the_item_query_token_without_changed_events() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::connect(":memory:", dir.path().to_str().unwrap())
        .await
        .unwrap();
    db.migrate().await.unwrap();
    db.conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO accounts(id,email,password) VALUES(1,'owner@example.org','unused')",
            [],
        )
        .unwrap();
    let store = std::sync::Arc::new(SqliteMailStore::new(
        std::sync::Arc::new(mds::SqliteCasMds::open(dir.path().join("mail")).unwrap()),
        "example.org",
    ));
    let push = crate::jmap::StateChannels::default();
    calendar::set_index_push(&db, push.clone());
    let mut changes = push.subscribe(1).unwrap();
    let first = query(&db, &store, 1, json!({"sides":["ahead"]}))
        .await
        .unwrap();
    assert_eq!(first["indexPending"], true);
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), changes.recv())
        .await
        .unwrap()
        .unwrap();
    let ready = query(&db, &store, 1, json!({"sides":["ahead"]}))
        .await
        .unwrap();
    assert_eq!(ready["indexPending"], false);
    assert_eq!(
        ready["states"]["CalendarEvent"],
        frame.changed["CalendarEvent"]
    );
    assert_ne!(
        first["states"]["CalendarEvent"],
        ready["states"]["CalendarEvent"]
    );
    let changes = crate::jmap::calendar::event_changes(
        &db,
        1,
        json!({
            "sinceState":first["states"]["CalendarEvent"]
        }),
    )
    .await
    .unwrap();
    assert_eq!(changes["created"], json!([]));
    assert_eq!(changes["updated"], json!([]));
    assert_eq!(changes["destroyed"], json!([]));
}

#[tokio::test]
async fn item_query_api_returns_the_foreign_account_hint_and_account_set_accepts_zone() {
    use crate::jmap::{
        api,
        push_tests::{push_test_runtime, stream_account},
        types::*,
    };
    use axum::{Json, extract::State, http::HeaderMap, response::IntoResponse};

    let (_dir, built) = push_test_runtime().await;
    let state = built.app_state;
    let account = stream_account(&state, "owner@example.org");
    let other = stream_account(&state, "other@example.org");
    let token = "item-query-test-token";
    crate::db::token::insert(
        &state.db.conn,
        account,
        &crate::auth::tokens::hash_token(token),
        None,
        120,
    )
    .await
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    let response = api(
        State(state),
        headers,
        Json(JmapRequest {
            using: vec![CAPABILITY_CORE.into(), CAPABILITY_PIM.into()],
            created_ids: None,
            method_calls: vec![
                MethodCall(
                    "Item/query".into(),
                    json!({"accountId":other.to_string()}),
                    "foreign".into(),
                ),
                MethodCall(
                    "Account/set".into(),
                    json!({"zone":"Australia/Brisbane"}),
                    "zone".into(),
                ),
                MethodCall("Account/get".into(), json!({}), "read".into()),
                MethodCall(
                    "Item/query".into(),
                    json!({"sides":["ahead"],"limit":0}),
                    "own".into(),
                ),
            ],
        }),
    )
    .await
    .into_response();
    let bytes = axum::body::to_bytes(response.into_body(), 16_384)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    let calls = &value["methodResponses"];
    assert_eq!(calls[0][0], "error");
    assert_eq!(calls[0][1]["type"], "invalidArguments");
    assert!(calls[0][1]["hint"].is_string());
    for call in [1, 2] {
        assert_eq!(calls[call][1]["zone"], "Australia/Brisbane");
    }
    assert_eq!(calls[3][0], "Item/query");
    assert_eq!(calls[3][1]["accountId"], account.to_string());
}
