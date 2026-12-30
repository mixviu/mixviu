// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

#[tokio::test]
async fn combined_past_seeks_mail_groups_and_events_for_a_person() {
    let f = Fixture::new().await;
    let [a, b, _, _, _, _] = f.six();
    let inbox = f.mailbox(a, "Inbox", Some("\\Inbox"));
    let raw = compose(
        &f.account(b),
        &f.account(a),
        "Mail from Bob",
        "separate mail",
        &[],
    )
    .unwrap();
    let blob = f.store.put_blob(&raw).unwrap();
    let ordinary = f
        .store
        .append_emails(a, inbox, vec![import(blob, &parse(&raw).unwrap(), 1)])
        .unwrap()[0]
        .0
        .0
        .to_string();
    let group = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    let start = (datetime::Utc::now() - datetime::Duration::days(2))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    let cal = uuid::Uuid::new_v4().to_string();
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO calendars(id,account_id,name) VALUES(?1,?2,'Test')",
            params![cal, a],
        )
        .unwrap();
    let event = crate::jmap::calendar::event_set(&f.db, a, json!({
        "create":{"e":{"calendarId":cal,"item":{"start":{"local":start,"zone":"UTC"},
            "duration":"PT1H","title":"Earlier meeting","guests":[{"address":format!("mailto:{BOB}")}]}}}
    })).await.unwrap()["created"]["e"]["id"].clone();
    assert!(event.is_string());
    let query = |args| crate::jmap::item::query(&f.db, &f.store, a, args);
    let inbox = query(json!({"sides":["past"]})).await.unwrap();
    assert_eq!(inbox["past"]["total"], 2);
    let first = query(json!({"sides":["past"],"person":[BOB],"limit":1}))
        .await
        .unwrap();
    assert_eq!(first["past"]["total"], 3);
    assert_eq!(first["past"]["rows"][0]["id"], group);
    assert_eq!(first["past"]["rows"][0]["kind"], "chat");
    let second = query(json!({"cursor":first["past"]["cursor"],"limit":1}))
        .await
        .unwrap();
    assert_eq!(second["past"]["rows"][0]["id"], event);
    let third = query(json!({"cursor":second["past"]["cursor"],"limit":1}))
        .await
        .unwrap();
    assert_eq!(third["past"]["rows"][0]["id"], ordinary);
    assert_eq!(third["past"]["rows"][0]["preview"], "separate mail");
    assert!(third["past"]["cursor"].is_null());
    let text = query(json!({"sides":["past"],"text":"separate mail","show":["mail"]}))
        .await
        .unwrap();
    assert_eq!(text["past"]["total"], 1);
    assert_eq!(text["past"]["rows"][0]["id"], ordinary);
    let events = query(json!({"sides":["past"],"show":["event"]}))
        .await
        .unwrap();
    assert_eq!(events["past"]["rows"][0]["id"], event);
}

#[tokio::test]
async fn combined_query_keeps_accounts_separate_and_uses_the_chat_push_token() {
    let f = Fixture::new().await;
    let [a, b, _, _, _, _] = f.six();
    let mut push = f.push.subscribe_types(b, true).unwrap();
    let shared = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    let alice_only = f.send(a, first(&[D, E])).await["chatId"].clone();
    let inbox = f.mailbox(b, "Inbox", Some("\\Inbox"));
    let raw = compose(
        &f.account(a),
        &f.account(b),
        "An update",
        "See you tomorrow.",
        &[],
    )
    .unwrap();
    let blob = f.store.put_blob(&raw).unwrap();
    let mail = f
        .store
        .append_emails(b, inbox, vec![import(blob, &parse(&raw).unwrap(), 1)])
        .unwrap()[0]
        .0
        .0
        .to_string();
    let start = (datetime::Utc::now() + datetime::Duration::hours(1))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    let mut event_ids = Vec::new();
    for owner in [a, b] {
        let cal = uuid::Uuid::new_v4().to_string();
        f.db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO calendars(id,account_id,name) VALUES(?1,?2,'Test')",
                params![cal, owner],
            )
            .unwrap();
        let event = crate::jmap::calendar::event_set(
            &f.db,
            owner,
            json!({
                "create":{"e":{"calendarId":cal,"uid":"shared-uid","item":{
                    "start":{"local":start,"zone":"UTC"},"duration":"PT1H","title":"Meeting"
                }}}
            }),
        )
        .await
        .unwrap()["created"]["e"]["id"]
            .clone();
        assert!(event.is_string());
        event_ids.push(event);
    }
    let query = |owner, args| crate::jmap::item::query(&f.db, &f.store, owner, args);
    let refused = query(b, json!({"accountId":a.to_string()}))
        .await
        .unwrap_err();
    assert!(
        refused
            .downcast_ref::<crate::jmap::item::InvalidQuery>()
            .unwrap()
            .json()["hint"]
            .is_string()
    );
    let alice = query(a, json!({})).await.unwrap();
    let bob = query(b, json!({})).await.unwrap();
    assert_ne!(event_ids[0], event_ids[1]);
    assert_eq!(alice["ahead"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(bob["ahead"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(alice["ahead"]["rows"][0]["id"], event_ids[0]);
    assert_eq!(bob["ahead"]["rows"][0]["id"], event_ids[1]);
    assert!(
        alice["past"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == alice_only)
    );
    assert_eq!(bob["past"]["rows"].as_array().unwrap().len(), 2);
    assert_eq!(bob["past"]["rows"][0]["id"], shared);
    assert_eq!(bob["past"]["rows"][1]["id"], mail);
    let mut last = None;
    while let Ok(frame) = push.try_recv() {
        if let Some(chat) = frame.changed.get("Chat") {
            last = Some(chat.clone());
        }
    }
    assert_eq!(bob["states"]["Chat"], last.unwrap());
    println!("ITEM_EXAMPLE {bob}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn combined_ahead_reads_no_mail_set_even_for_its_push_tokens() {
    let f = Fixture::new().await;
    let [a, _, _, _, _, _] = f.six();
    let inbox = f.mailbox(a, "Inbox", Some("\\Inbox"));
    let raw = compose(&f.account(a), &f.account(a), "An update", "Body", &[]).unwrap();
    let blob = f.store.put_blob(&raw).unwrap();
    f.store
        .append_emails(a, inbox, vec![import(blob, &parse(&raw).unwrap(), 1)])
        .unwrap();
    let email = f.store.email_state(a).unwrap().to_string();
    let store = f.store.clone();
    let (locked, started) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let held = tokio::task::spawn_blocking(move || {
        store
            .mds()
            .with_set_read(&account_id_to_setid(a), |_| {
                locked.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(())
            })
            .unwrap();
    });
    started.await.unwrap();
    let reply = tokio::time::timeout(
        Duration::from_secs(1),
        crate::jmap::item::query(&f.db, &f.store, a, json!({"sides":["ahead"]})),
    )
    .await;
    release.send(()).unwrap();
    held.await.unwrap();
    assert_eq!(reply.unwrap().unwrap()["states"]["Email"], email);
}

#[tokio::test]
async fn all_directions_and_one_lookup_answer() {
    let f = Fixture::new().await;
    let [a, b, _, _, _, _] = f.six();
    let to = json!({"to":[BOB,C]});
    let lookup = |args| f.chat_call(a, "Chat/lookup", args);
    assert_eq!(lookup(to.clone()).await.unwrap()["available"], true);
    let id = f.send(a, first(&[BOB, D])).await["chatId"].clone();
    // Alice can reach both people, but Bob cannot reach Carol.
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET allowed_recipients=?2 WHERE id=?1",
            params![b, json!([ALICE, D]).to_string()],
        )
        .unwrap();
    let no = lookup(to).await.unwrap();
    assert_eq!(no, json!({"available":false,"chatId":null}));
    assert_eq!(
        no,
        lookup(json!({"to":[BOB,"missing@example.com"]}))
            .await
            .unwrap()
    );
    let denied = f.refuse(a, first(&[BOB, C])).await;
    assert_eq!(denied, f.refuse(a, change(&id, "add", &json!(C))).await);
    assert_eq!(
        denied,
        f.refuse(a, first(&[BOB, "missing@example.com"])).await
    );
    assert_eq!(
        f.refuse(a, first(&[BOB, BOB])).await["description"],
        Refusal::InvalidGroup.to_string()
    );
    assert_eq!(
        f.group_row(a, &id).await["members"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn pair_add_links_only_for_holders() {
    let f = Fixture::new().await;
    let [a, b, c, _, _, _] = f.six();
    let parent = f.send(a, start(BOB, "private")).await["chatId"].clone();
    let child = f.send(a, change(&parent, "add", &json!(C))).await["chatId"].clone();
    assert_ne!(parent, child);
    for owner in [a, b] {
        let row = f.group_row(owner, &parent).await;
        assert_eq!(row["kind"], "pair");
        for field in ["members", "left", "parentId"] {
            assert!(row.get(field).is_none())
        }
        assert_eq!(f.group_row(owner, &child).await["parentId"], parent);
        assert_eq!(f.history(owner, &parent).await.len(), 1);
    }
    assert!(f.group_row(c, &child).await["parentId"].is_null());
    assert!(f.group_row(c, &parent).await.is_null());
    assert_eq!(f.history(c, &child).await.len(), 1);
}

#[tokio::test]
async fn group_events_sort_search_and_state() {
    let f = Fixture::new().await;
    let [a, b, c, d, _, _] = f.six();
    let mut events = f.push.subscribe_types(a, true).unwrap();
    let mut bob = f.push.subscribe_types(b, true).unwrap();
    let id = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    let mut progress = 0;
    while let Ok(frame) = events.try_recv() {
        progress += frame
            .chat
            .iter()
            .filter(|event| event.what == "state")
            .count();
    }
    assert!(progress >= 2);
    assert_eq!(bob.try_recv().unwrap().chat[0].what, "chat");
    assert_eq!(bob.try_recv().unwrap().chat[0].what, "line");
    f.db.conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET name='Zebra' WHERE id=?1", [b])
        .unwrap();
    let earlier = f.send(a, first(&[D, E])).await;
    let query = |term: Option<&str>| {
        let mut args =
            json!({(PROPERTY):{"show":"chats"},"sort":[{"property":"from","isAscending":true}]});
        if let Some(text) = term {
            args["filter"] = json!({"text":text})
        }
        email::query(&f.db, &f.store, a, args)
    };
    let page = query(None).await.unwrap();
    assert_eq!(page["ids"][0], earlier["id"]);
    let search = query(Some("zebra")).await.unwrap();
    assert_eq!(search["total"], 1);
    assert_eq!(search["queryState"], page["queryState"]);
    let mut before = f.push.subscribe_types(d, true).unwrap();
    f.send(c, change(&id, "add", &json!(D))).await;
    assert_eq!(before.try_recv().unwrap().chat[0].what, "chat");
    let after = query(None).await.unwrap();
    assert_ne!(after["queryState"], page["queryState"]);
    assert_eq!(f.history(a, &id).await[1]["from"]["email"], C);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_store_does_not_hold_up_others() {
    let f = Fixture::new().await;
    let [a, b, c, d, _, _] = f.six();
    let id = f.send(a, first(&[BOB, C, D])).await["chatId"].clone();
    let store = f.store.clone();
    let (locked, started) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let slow = tokio::task::spawn_blocking(move || {
        store
            .mds()
            .with_set_read(&account_id_to_setid(b), |_| {
                locked.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(())
            })
            .unwrap();
    });
    started.await.unwrap();
    let line = f.send(a, say(&id, "now")).await;
    for reader in [c, d] {
        assert_eq!(f.history(reader, &id).await[1]["text"], "now");
    }
    release.send(()).unwrap();
    slow.await.unwrap();
    f.send(a, say(&id, "next")).await;
    assert_eq!(f.history(b, &id).await[1]["text"], "now");
    assert_eq!(line["state"], "waiting");
}

#[tokio::test]
async fn upgrade_preserves_pair_and_creates_sidecars() {
    let f = Fixture::new().await;
    create_account(&f.db, C);
    let pair = f.send(f.alice, start(BOB, "before")).await;
    let original = f.group_row(f.alice, &pair["chatId"]).await;
    f.store.mds().with_set_tx(&account_id_to_setid(f.alice),|tx|{
        tx.tx().execute_batch("DROP TABLE mail_chat_line_info; DROP TABLE mail_chat_copies; DROP TABLE mail_chat_links;").unwrap();
        Ok(())
    }).unwrap();
    assert!(f.store.upgrade_chats().unwrap().is_empty());
    assert_eq!(original, f.group_row(f.alice, &pair["chatId"]).await);
    assert_eq!(
        f.send(f.alice, first(&[BOB, C])).await["state"],
        "delivered"
    );
}

#[tokio::test]
async fn restore_and_disabled_domain_wait_then_resume() {
    let f = Fixture::new().await;
    create_account(&f.db, C);
    let id = filled(&f).await;
    let args = say(&id, "after restore");
    f.send(f.alice, args.clone()).await;
    let set_revision = |rev: i64| {
        f.db.conn
            .lock()
            .unwrap()
            .execute("UPDATE chat_groups SET revision=?1", [rev])
            .unwrap();
    };
    set_revision(0);
    f.update_quota(f.bob, 0);
    assert_eq!(f.send(f.alice, args.clone()).await["state"], "waiting");
    f.set_group("example.com", "").await.unwrap();
    set_revision(1);
    assert_eq!(f.send(f.alice, args.clone()).await["state"], "waiting");
    f.set_group("example.com", "shared").await.unwrap();
    assert_eq!(f.send(f.alice, args).await["state"], "delivered");
    assert_eq!(f.history(f.bob, &id).await.len(), 2);
}

#[tokio::test]
async fn automatic_retry_without_a_send() {
    let f = Fixture::new().await;
    let c = create_account(&f.db, C);
    let id = filled(&f).await;
    let line = f.send(f.alice, say(&id, "later")).await;
    assert_eq!(line["state"], "waiting");
    assert_eq!(f.history(c, &id).await.len(), 2);
    f.update_quota(f.bob, 0);
    tokio::time::timeout(Duration::from_secs(10), async {
        while f.group_row(f.bob, &id).await["lastSeq"] != 2 {
            tokio::time::sleep(Duration::from_millis(50)).await
        }
    })
    .await
    .unwrap();
    assert_eq!(f.history(f.bob, &id).await[1]["text"], "later");
}

#[tokio::test]
async fn explicit_removal_of_a_deleted_mailbox() {
    let f = Fixture::new().await;
    let [a, b, _, _, _, _] = f.six();
    let id = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    let old = f.member_id(&id, BOB).await;
    f.db.conn
        .lock()
        .unwrap()
        .execute("DELETE FROM accounts WHERE id=?1", [b])
        .unwrap();
    let replacement = create_account(&f.db, BOB);
    let reply = f.send(a, change(&id, "remove", &old)).await;
    assert_eq!(reply["event"]["remove"][0]["id"], old);
    assert_eq!(reply["copies"]["missing"][0]["state"], "gone");
    assert_eq!(reply["copies"]["delivered"], 1);
    assert!(f.group_row(replacement, &id).await.is_null());
}
