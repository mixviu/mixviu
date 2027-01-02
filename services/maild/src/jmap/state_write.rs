// SPDX-License-Identifier: MIT OR Apache-2.0
use super::submission::scheduled::tests::{draft, fixture};
use super::{AppState, calendar, mutation::call, types::JmapMethodError};
use crate::mailstore::MailStore;
use anyhow::Result;
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Notify;

const METHOD: &str = "CalendarEvent/set";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Point {
    BeforeWrite,
    BeforeAnswer,
    InvalidEventId,
    BeforeEmailDestroy,
}

// Scope the pause to the request under test. The intervening client's
// request and other tests can run the same code without pausing.
tokio::task_local! {
    static PAUSE: (Cell<Option<Point>>, Arc<Notify>, Arc<Notify>);
}

pub(super) async fn pause(point: Point) {
    // A write may retry from a fresh snapshot. Pause only its first attempt.
    if let Ok(Some((reached, resume))) = PAUSE.try_with(|(at, reached, resume)| {
        (at.get() == Some(point)).then(|| {
            at.set(None);
            (reached.clone(), resume.clone())
        })
    }) {
        reached.notify_one();
        resume.notified().await;
    }
}

pub(super) async fn call_with_write(
    state: &AppState,
    method: &str,
    args: Value,
    point: Point,
    write: impl Future<Output = ()>,
) -> Result<(Value, Option<(String, Value)>)> {
    let reached = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let mut ids = HashMap::new();
    let request = PAUSE.scope(
        (Cell::new(Some(point)), reached.clone(), resume.clone()),
        call(state, 1, method, args, &mut ids),
    );
    tokio::pin!(request);
    tokio::select! {
        result = &mut request => panic!("request finished before {point:?}: {result:?}"),
        _ = reached.notified() => {}
    }
    write.await;
    resume.notify_one();
    request.await
}

async fn events(state: &AppState) -> (String, String, Value) {
    let db = &state.db;
    let calendar =
        crate::db::calendar::create_calendar(&db.conn, 1, "Test", None, None, None, &["event"])
            .await
            .unwrap();
    let event = json!({"calendarId":calendar,"item":{"start":{"date":"2027-01-02"}}});
    let reply = calendar::event_set(db, 1, json!({"create":{"a":event,"b":event}}))
        .await
        .unwrap();
    let id = |key: &str| reply["created"][key]["id"].as_str().unwrap().to_owned();
    (id("a"), id("b"), reply["newState"].clone())
}

async fn read(state: &AppState, id: &str) -> Value {
    calendar::event_get(&state.db, 1, json!({"ids":[id]}))
        .await
        .unwrap()
}

async fn intervening_edit(point: Point, work: impl FnOnce(&str) -> Value) {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let (id, _, old) = events(state).await;
    let mut args = work(&id);
    args["ifInState"] = old.clone();
    let mut latest = Value::Null;
    let result = call_with_write(state, METHOD, args, point, async {
        let edit = json!({"update":{&id:{"title":"Other"}}});
        let reply = calendar::event_set(&state.db, 1, edit).await.unwrap();
        assert_eq!(reply["updated"], json!({&id:null}));
        latest = reply["newState"].clone();
    })
    .await;
    assert_ne!(latest, old);
    let error = result.unwrap_err();
    assert_eq!(
        error.downcast_ref::<JmapMethodError>().unwrap().error_type,
        "stateMismatch"
    );
    let stored = read(state, &id).await;
    assert_eq!(stored["state"], latest);
    assert_eq!(stored["list"][0]["title"], "Other");
}

#[tokio::test]
async fn single_create_rejects_intervening_write() {
    intervening_edit(
        Point::BeforeWrite,
        |_| json!({"create":{"a":{"item":{"kind":"todo","title":"Ours"}}}}),
    )
    .await;
}

#[tokio::test]
async fn update_rejects_intervening_write() {
    intervening_edit(
        Point::BeforeWrite,
        |id| json!({"update":{id:{"title":"Ours"}}}),
    )
    .await;
}

#[tokio::test]
async fn refused_first_update_keeps_state_check_for_second() {
    // The malformed key comes first in both insertion and lexical order.
    intervening_edit(
        Point::InvalidEventId,
        |id| json!({"update":{"!bad":{},id:{"title":"Ours"}}}),
    )
    .await;
}

#[tokio::test]
async fn destroy_rejects_intervening_write() {
    intervening_edit(Point::BeforeWrite, |id| json!({"destroy":[id]})).await;
}

#[tokio::test]
async fn draft_destroy_checks_state_after_handler_read() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let store = &state.mailstore;
    let id = draft(state);
    let old = store.email_state(1).unwrap();
    let args = json!({"ifInState":old.to_string(),"destroy":[id.0]});
    let seen = mds::Flags(mds::Flags::SEEN);
    let mut latest = old;
    let result = call_with_write(state, "Email/set", args, Point::BeforeEmailDestroy, async {
        store.set_keywords(1, id, seen, mds::Tags::new()).unwrap();
        latest = store.email_state(1).unwrap();
    })
    .await;
    assert_ne!(old, latest);
    let error = result.unwrap_err();
    assert_eq!(
        error.downcast_ref::<JmapMethodError>().unwrap().error_type,
        "stateMismatch"
    );
    assert_eq!(store.email_state(1).unwrap(), latest);
    assert_eq!(store.get_email(1, id).unwrap().keywords, seen);

    let other = draft(state);
    let old = store.email_state(1).unwrap().to_string();
    let args = json!({"ifInState":old,"destroy":[id.0,other.0]});
    let (reply, _) = call(state, 1, "Email/set", args, &mut HashMap::new())
        .await
        .unwrap();
    assert_eq!(reply["oldState"], old);
    assert_eq!(reply["newState"], store.email_state(1).unwrap().to_string());
    assert_eq!(reply["destroyed"], json!([id.0, other.0]));
}

async fn matching(state: &AppState, old: Value, mut args: Value) -> Value {
    args["ifInState"] = old.clone();
    let (reply, extra) = call(state, 1, METHOD, args, &mut HashMap::new())
        .await
        .unwrap();
    assert!(extra.is_none());
    assert_eq!(reply["oldState"], old);
    assert_ne!(reply["newState"], old);
    let current = crate::db::changelog::current_state(&state.db.conn, 1, "CalendarEvent")
        .await
        .unwrap();
    assert_eq!(reply["newState"], current);
    reply
}

#[tokio::test]
async fn update_then_destroy_with_matching_states() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let (id, _, old) = events(state).await;
    let reply = matching(state, old, json!({"update":{&id:{"title":"Edited"}}})).await;
    assert_eq!(reply["updated"], json!({&id:null}));
    assert_eq!(read(state, &id).await["list"][0]["title"], "Edited");
    let reply = matching(state, reply["newState"].clone(), json!({"destroy":[id]})).await;
    assert_eq!(reply["destroyed"], json!([id]));
    assert_eq!(read(state, &id).await["list"], json!([]));
}

#[tokio::test]
async fn update_and_destroy_share_initial_state() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let (a, b, old) = events(state).await;
    let args = json!({"update":{&a:{"title":"Edited"}},"destroy":[b]});
    let reply = matching(state, old, args).await;
    assert_eq!(reply["updated"], json!({&a:null}));
    assert_eq!(reply["destroyed"], json!([b]));
    assert_eq!(read(state, &a).await["list"][0]["title"], "Edited");
    assert_eq!(read(state, &b).await["list"], json!([]));
}

#[tokio::test]
async fn two_updates_share_initial_state() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let (a, b, old) = events(state).await;
    let args = json!({"update":{&a:{"title":"First"},&b:{"title":"Second"}}});
    let reply = matching(state, old, args).await;
    assert_eq!(reply["updated"], json!({&a:null,&b:null}));
    assert_eq!(read(state, &a).await["list"][0]["title"], "First");
    assert_eq!(read(state, &b).await["list"][0]["title"], "Second");
}

#[tokio::test]
async fn answer_retries_after_dav_upload() -> Result<()> {
    use crate::db::calendar::{conditional_upsert_event_by_uid, create_calendar};
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let conn = &state.db.conn;
    let cal = create_calendar(conn, 1, "Visits", None, None, None, &["event"]).await?;
    let doc = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:one\r\nDTSTART:20990101T120000Z\r\nORGANIZER:mailto:bob@example.com\r\nATTENDEE:mailto:alice@example.com\r\nSUMMARY:Before\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let data = davproto::ical::parse_dav_ics(doc, None)?.data;
    conditional_upsert_event_by_uid(conn, 1, cal, "one", &data, &Default::default()).await?;
    let id: String = conn
        .lock()
        .unwrap()
        .query_row("SELECT id FROM calendar_events", [], |r| r.get(0))?;
    let request = json!({"update":{(id.as_str()):{"answer":"yes"}}});
    let upload = async {
        let data = davproto::ical::parse_dav_ics(&doc.replace("Before", "After"), None)
            .unwrap()
            .data;
        conditional_upsert_event_by_uid(conn, 1, cal, "one", &data, &Default::default())
            .await
            .unwrap();
    };
    let (result, _) = call_with_write(state, METHOD, request, Point::BeforeAnswer, upload).await?;
    assert!(result["updated"].get(&id).is_some(), "{result}");
    let saved = &read(state, &id).await["list"][0];
    assert_eq!(saved["answer"], "yes", "{saved}");
    assert_eq!(saved["title"], "After");
    assert_eq!(crate::smtp::queue::list(conn, 10).await?.len(), 1);
    Ok(())
}
