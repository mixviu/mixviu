// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

async fn remove_alias(f: &Fixture, address: &str) {
    f.domains
        .store()
        .commit_delete(::props::store::DeleteCommit {
            key: RecordKey::collection(aliases::namespace_name(), address),
            expected_version: None,
            actor: Actor::service("chat-tests").unwrap(),
            cause: None,
            ts_ms: 0,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn chat_first_line_replays_after_alias_moves_or_disappears() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    let carol_address = "carol@example.com";
    let carol = create_account(&f.db, carol_address);
    let mut request = start(BOB_ALIAS, "first line");
    request["from"] = json!(ALICE_ALIAS);
    let original = f.send(f.alice, request.clone()).await;
    f.send(
        f.alice,
        json!({"id":original["chatId"],"lineId":Uuid::new_v4(),"text":"later line"}),
    )
    .await;
    let mut pending = start(BOB_ALIAS, "pending");
    pending["topic"] = json!("Pending");
    f.update_quota(f.bob, 1);
    assert_eq!(f.send(f.alice, pending.clone()).await["state"], "failed");
    f.update_quota(f.bob, 0);

    alias(&f, BOB_ALIAS, &[carol_address], true).await;
    assert_eq!(f.send(f.alice, request.clone()).await, original);
    assert_eq!(
        f.refuse(f.alice, pending.clone()).await["type"],
        "forbiddenToSend"
    );
    remove_alias(&f, ALICE_ALIAS).await;
    remove_alias(&f, BOB_ALIAS).await;
    assert_eq!(f.send(f.alice, request.clone()).await, original);
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET email=?2 WHERE id=?1",
            params![f.alice, ALICE_ALIAS],
        )
        .unwrap();
    assert_eq!(f.send(f.alice, request.clone()).await, original);
    assert_eq!(f.refuse(f.alice, pending).await["type"], "forbiddenToSend");
    request["text"] = json!("different");
    assert_eq!(
        f.refuse(f.alice, request).await["description"],
        Refusal::DifferentText.to_string()
    );
    assert_eq!(f.copies(f.alice).len(), 3);
    assert_eq!(f.copies(f.bob).len(), 2);
    assert!(f.copies(carol).is_empty());
}

#[tokio::test]
async fn chat_first_line_replays_a_receipt_before_the_sender_state_commits() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    let sender = f.account(f.alice);
    let peer = f.account(f.bob);
    let addresses = PairAddresses {
        mine: None,
        theirs: Some(BOB_ALIAS.into()),
    };
    let chat = Chat {
        id: standing_pair_id(&sender, &peer, &addresses),
        peer_key: peer.key.clone(),
        topic: String::new(),
        addresses,
    };
    let request = start(BOB_ALIAS, "received");
    let line_id = request["lineId"].as_str().unwrap();
    let (mut line, message) = store_sender(
        &f.db.conn,
        &f.store,
        &sender,
        &peer,
        &chat,
        line_id,
        "received",
        &[],
    )
    .unwrap();
    f.store
        .file_chat_copy(
            f.bob,
            0,
            &chat.for_peer(&sender.key),
            line_id,
            &message.unwrap(),
            &[],
            false,
        )
        .unwrap()
        .unwrap();
    remove_alias(&f, BOB_ALIAS).await;
    assert_ne!(line.state, LineState::Delivered);
    line.state = LineState::Delivered;
    assert_eq!(f.send(f.alice, request.clone()).await, json!(line));
    let stored = f.store.chat_replay(f.alice, &chat, line_id).unwrap();
    assert_eq!(stored.unwrap().line.state, LineState::Delivered);
    assert_eq!(f.copies(f.bob).len(), 1);
}

#[tokio::test]
async fn chat_used_line_id_does_not_show_the_mailbox_behind_an_alias() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    let carol_alias = "carol@example.net";
    create_account(&f.db, "carol@example.com");
    alias(&f, carol_alias, &["carol@example.com"], true).await;
    for topic in ["", "Topic"] {
        let mut request = start(BOB, "to the mailbox");
        request["topic"] = json!(topic);
        let original = f.send(f.alice, request.clone()).await;
        // Bob's own alias answers as an alias of anybody else does.
        for address in [BOB_ALIAS, carol_alias] {
            request["to"] = json!(address);
            let line = f.send(f.alice, request.clone()).await;
            assert_eq!(line["state"], "delivered");
            assert_ne!(line["chatId"], original["chatId"]);
            assert_eq!(f.send(f.alice, request.clone()).await, line);
        }
        request["to"] = json!(BOB);
        assert_eq!(f.send(f.alice, request).await, original);
    }
}

#[tokio::test]
async fn chat_get_checks_mailboxes_before_stored_alias_targets() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    let first = f.send(f.alice, start(BOB_ALIAS, "alias")).await;
    remove_alias(&f, BOB_ALIAS).await;
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET email=?2 WHERE id=?1",
            params![f.bob, BOB_ALIAS],
        )
        .unwrap();
    let id = &first["chatId"];
    for account in [f.alice, f.bob] {
        let get = f
            .chat_call(account, "Chat/get", json!({"ids":[id]}))
            .await
            .unwrap();
        assert_eq!(get["list"][0]["peer"]["available"], true);
    }
    let next = json!({"id":id,"lineId":Uuid::new_v4(),"text":"same mailbox"});
    assert_eq!(f.send(f.alice, next).await["state"], "delivered");
}

#[tokio::test]
async fn chat_domain_writer_requires_an_ascii_key_for_a_closed_group() {
    let f = Fixture::new().await;
    let unicode = "bücher.example.net";
    let ascii = "xn--bcher-kva.example.net";
    assert!(f.set_group(unicode, "").await.is_err());
    let key = RecordKey::collection(domains::namespace_name(), unicode);
    assert!(matches!(
        f.domains.store().get(&key).await,
        Err(::props::store::StoreError::NotFound)
    ));
    f.set_group(ascii, "").await.unwrap();
    assert!(
        !may_send(&f.domains, "peer@bücher.example.net")
            .await
            .unwrap()
    );
}
