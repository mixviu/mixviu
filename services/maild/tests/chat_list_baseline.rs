// SPDX-License-Identifier: MIT OR Apache-2.0
//! The ordinary list benchmark also builds against the main branch.

use std::{sync::Arc, time::Instant};

use maild::{
    db::Db,
    jmap::email,
    mailstore::{EmailEnvelope, EmailImport, MailStore, SqliteMailStore},
};
use mds::{ContainerAttrs, Flags, SqliteCasMds, Tags};
use serde_json::json;

#[tokio::test]
async fn plain_query_mailbox_and_stream_wire_match_main() {
    use axum::{
        extract::{Query, State},
        http::HeaderMap,
        response::IntoResponse,
    };
    use base64::Engine;
    use maild::{
        config::Config,
        jmap,
        runtime::{RuntimeOpts, build_runtime},
    };
    use tokio_stream::StreamExt;

    let root = tempfile::tempdir().unwrap();
    let path = |name| root.path().join(name).to_str().unwrap().to_owned();
    let built = build_runtime(
        &Config {
            database_path: path("db"),
            blob_dir: path("blobs"),
            mds_dir: path("mds"),
            spam_db_dir: Some(path("spam")),
            rule_stats_dir: Some(path("rules")),
            smtp_inbound: None,
            ..Default::default()
        },
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let state = built.app_state;
    state
        .db
        .conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO accounts(email,password) VALUES('reader@example.com',?1)",
            [bcrypt::hash("fixture-password", 4).unwrap()],
        )
        .unwrap();
    let store = &state.mailstore;
    let inbox = store
        .create_mailbox(
            1,
            "Inbox",
            None,
            ContainerAttrs {
                special_use: Some("\\Inbox".into()),
                subscribed: false,
                extra: json!({}),
            },
        )
        .unwrap();
    let mut headers = HeaderMap::new();
    let basic =
        base64::engine::general_purpose::STANDARD.encode("reader@example.com:fixture-password");
    headers.insert("authorization", format!("Basic {basic}").parse().unwrap());
    let response = jmap::eventsource(
        State(state.clone()),
        headers,
        Query(jmap::EventSourceParams {
            types: Some("*".into()),
            close_after: Some("state".into()),
            ping: None,
        }),
    )
    .await
    .into_response();
    assert_eq!(response.status(), 200);
    let mut events = response.into_body().into_data_stream();
    let blob = store.put_blob(b"From: sender@example.com\r\nTo: reader@example.com\r\nSubject: fixture\r\n\r\ncommon word").unwrap();
    let item = store
        .append_emails(
            1,
            inbox,
            vec![EmailImport {
                blob,
                envelope: EmailEnvelope {
                    from: "sender@example.com".into(),
                    to: vec!["reader@example.com".into()],
                    cc: Vec::new(),
                    bcc: Vec::new(),
                    reply_to: Vec::new(),
                    subject: "fixture".into(),
                    date: 0,
                    message_id: None,
                },
                in_reply_to: Vec::new(),
                flags: Flags(0),
                tags: Tags::new(),
                received_at: 0,
            }],
        )
        .unwrap()[0]
        .0;
    let email_state = store.email_state(1).unwrap().to_string();
    let mailbox_state = store.mailbox_state(1).unwrap();
    let query = email::query(
        &state.db,
        store,
        1,
        json!({"filter":{"inMailbox":inbox.0.to_string()},"limit":100}),
    )
    .await
    .unwrap();
    assert_eq!(
        query,
        json!({"accountId":"1","queryState":email_state,"canCalculateChanges":false,
         "ids":[item.0.to_string()],"position":0,"total":1})
    );
    let mailboxes = jmap::mailbox::get(&state.db, store, 1, json!({"ids":[inbox.0.to_string()]}))
        .await
        .unwrap();
    assert_eq!(
        mailboxes,
        json!({
            "accountId":"1","state":mailbox_state,"notFound":[],"list":[{
                "id":inbox.0.to_string(),"name":"Inbox","parentId":null,"role":"inbox","sortOrder":0,
                "totalEmails":1,"unreadEmails":1,"totalThreads":0,"unreadThreads":0,"isSubscribed":false,
                "myRights":{"mayReadItems":true,"mayAddItems":true,"mayRemoveItems":true,"maySetSeen":true,
                 "maySetKeywords":true,"mayCreateChild":true,"mayRename":true,"mayDelete":true,"maySubmit":true}
            }]
        })
    );
    let frame = tokio::time::timeout(std::time::Duration::from_secs(3), events.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let event = std::str::from_utf8(&frame).unwrap();
    assert!(event.starts_with("event: state\nid: 1-1\n"));
    let data: serde_json::Value = serde_json::from_str(
        event
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        data,
        json!({"@type":"StateChange","changed":{"1":{
            "Email":email_state,"Mailbox":mailbox_state,"EmailDelivery":email_state
        }}})
    );
    assert!(events.next().await.is_none());
}

#[tokio::test]
#[ignore = "optimised Inbox timing fixture"]
async fn chat_plain_inbox_baseline() {
    let root = tempfile::tempdir().unwrap();
    let db = Db::connect(
        root.path().join("db").to_str().unwrap(),
        root.path().join("blobs").to_str().unwrap(),
    )
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let store = Arc::new(SqliteMailStore::new(
        Arc::new(SqliteCasMds::open(root.path().join("mds")).unwrap()),
        "example.com",
    ));
    let inbox = store
        .create_mailbox(
            1,
            "Inbox",
            None,
            ContainerAttrs {
                special_use: Some("\\Inbox".into()),
                subscribed: false,
                extra: json!({}),
            },
        )
        .unwrap();
    let blob = store.put_blob(b"From: sender@example.com\r\nTo: reader@example.com\r\nSubject: fixture\r\n\r\ncommon word").unwrap();
    let envelope = EmailEnvelope {
        from: "sender@example.com".into(),
        to: vec!["reader@example.com".into()],
        cc: Vec::new(),
        bcc: Vec::new(),
        reply_to: Vec::new(),
        subject: "fixture".into(),
        date: 0,
        message_id: None,
    };
    for start in (0..20_000).step_by(500) {
        let imports = (start..start + 500)
            .map(|at| EmailImport {
                blob,
                envelope: envelope.clone(),
                in_reply_to: Vec::new(),
                flags: Flags(0),
                tags: Tags::new(),
                received_at: at,
            })
            .collect();
        store.append_emails(1, inbox, imports).unwrap();
    }
    let args =
        json!({"filter":{"inMailbox":inbox.0.to_string()},"limit":100,"calculateTotal":true});
    let mut timings = Vec::new();
    for sample in 0..210 {
        let started = Instant::now();
        let value = email::query(&db, &store, 1, args.clone()).await.unwrap();
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(value["total"], 20_000);
        assert_eq!(value["ids"].as_array().unwrap().len(), 100);
        if sample >= 10 {
            timings.push(elapsed);
        }
    }
    timings.sort_by(f64::total_cmp);
    println!(
        "plain Inbox n={} median_ms={:.3} p95_ms={:.3}",
        timings.len(),
        (timings[99] + timings[100]) / 2.0,
        timings[189]
    );
}
