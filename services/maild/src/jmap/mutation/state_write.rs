// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::jmap::{calendar, submission::scheduled::tests::fixture};

const METHOD: &str = "CalendarEvent/set";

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

async fn intervening_edit(work: impl FnOnce(&str) -> Value) {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let (id, _, old) = events(state).await;
    let mut args = work(&id);
    args["ifInState"] = old.clone();
    let mut latest = Value::Null;
    let result = call_inner(state, 1, METHOD, args, &mut HashMap::new(), async {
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
    intervening_edit(|_| json!({"create":{"a":{"item":{"kind":"todo","title":"Ours"}}}})).await;
}

#[tokio::test]
async fn update_rejects_intervening_write() {
    intervening_edit(|id| json!({"update":{id:{"title":"Ours"}}})).await;
}

#[tokio::test]
async fn destroy_rejects_intervening_write() {
    intervening_edit(|id| json!({"destroy":[id]})).await;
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
