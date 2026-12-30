// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;

#[tokio::test]
async fn ahead_keeps_overdue_sends_and_pages_events_at_the_same_now() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::connect(":memory:", dir.path().to_str().unwrap()).await.unwrap();
    db.migrate().await.unwrap();
    let store = std::sync::Arc::new(SqliteMailStore::new(
        std::sync::Arc::new(mds::SqliteCasMds::open(dir.path().join("mail")).unwrap()),
        "example.org",
    ));
    let now = datetime::Utc::now();
    let start = (now + datetime::Duration::hours(1)).format("%Y-%m-%dT%H:%M:%S").to_string();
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
        store::write_held_summary(&conn, 1, "s", &store::MailSummary::from_message(&message)).unwrap();
    }
    // CalendarEvent/set requires a resource UUID.
    let calendar = uuid::Uuid::new_v4().to_string();
    db.conn.lock().unwrap().execute("UPDATE calendars SET id=?1 WHERE id='c'", [&calendar]).unwrap();
    let created = crate::jmap::calendar::event_set(&db, 1, json!({
        "create":{"e":{"calendarId":calendar,"start":{"local":start,"zone":"UTC"},"duration":"PT1H",
            "title":"Meeting","rule":"FREQ=DAILY;COUNT=3","guests":[{"address":"mailto:guest@example.org"}]}}
    })).await.unwrap();
    let id = created["created"]["e"]["id"].as_str().unwrap();
    let first = query(&db, &store, 1, json!({"sides":["ahead"],"person":["guest@example.org"],"limit":1})).await.unwrap();
    assert_eq!(first["ahead"]["total"], 2);
    assert_eq!(first["ahead"]["rows"][0]["id"], "draft");
    assert_eq!(first["ahead"]["rows"][0]["held"]["reason"], "accountLocked");
    assert_eq!(first["ahead"]["rows"][0]["preview"], "Pending message");
    let token = &first["ahead"]["cursor"];
    let next = query(&db, &store, 1, json!({"limit":1,"cursor":token})).await.unwrap();
    assert_eq!(next["now"], first["now"]);
    assert!(next["ahead"].get("total").is_none());
    let row = &next["ahead"]["rows"][0];
    assert_eq!(row["id"], id);
    assert_eq!(row["kind"], "event");
    assert_eq!(row["occurrence"], start);
    assert_eq!(row["start"], json!({"local":start,"zone":"UTC"}));
    assert_eq!(first["nextChange"], row["at"].as_i64().unwrap() + 3_600_000);
}
