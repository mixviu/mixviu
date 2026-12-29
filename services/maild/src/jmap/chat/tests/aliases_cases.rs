// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const BOB_ALIAS: &str = "hello@example.net";
const ALICE_ALIAS: &str = "alice@example.net";

async fn alias(f: &Fixture, address: &str, targets: &[&str], enabled: bool) {
    let runtime = Runtime::new(
        "maild",
        aliases::spec(Hooks::noop()),
        f.domains.store().clone(),
    );
    let key = RecordKey::collection(aliases::namespace_name(), address);
    let version = match runtime.store().get(&key).await {
        Ok(snapshot) => snapshot.value.version,
        Err(::props::store::StoreError::NotFound) => Version::zero(),
        Err(err) => panic!("{err}"),
    };
    let body = PropValue::Object(std::collections::BTreeMap::from([
        ("address".into(), PropValue::String(address.into())),
        ("target".into(), PropValue::String(targets[0].into())),
        (
            "targets".into(),
            PropValue::List(
                targets
                    .iter()
                    .map(|target| PropValue::String((*target).into()))
                    .collect(),
            ),
        ),
        ("enabled".into(), PropValue::Bool(enabled)),
    ]));
    runtime.set(key, body, opts(version)).await.unwrap();
}

async fn both_aliases(f: &Fixture) {
    f.set_group("example.com", "shared").await.unwrap();
    f.set_group("example.net", "shared").await.unwrap();
    alias(f, ALICE_ALIAS, &[ALICE], true).await;
    alias(f, BOB_ALIAS, &[BOB], true).await;
}

#[tokio::test]
async fn chat_alias_store_fault_is_retriable_and_files_nothing() {
    let mut f = Fixture::new().await;
    f.domains = Arc::new(Runtime::new(
        "maild",
        domains::spec(Hooks::noop()),
        Arc::new(
            ::props::sqlite::SqliteStore::new("maild", Connection::open_in_memory().unwrap())
                .unwrap(),
        ),
    ));
    for args in [
        json!({"to":BOB_ALIAS}),
        json!({"to":BOB_ALIAS,"topic":"Topic","lineId":Uuid::new_v4()}),
    ] {
        let err = f.chat_call(f.alice, "Chat/lookup", args).await.unwrap_err();
        let method = err.downcast::<crate::jmap::types::JmapMethodError>().unwrap();
        assert_eq!(method.error_type, "serverUnavailable");
    }
    assert_eq!(
        f.refuse(f.alice, start(BOB_ALIAS, "hello")).await["type"],
        "serverUnavailable"
    );
    assert!(f.copies(f.alice).is_empty());
    assert!(f.copies(f.bob).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_aliases_can_both_start_the_same_standing_chat() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    let mut from_alice = start(BOB_ALIAS, "hello from Alice");
    from_alice["from"] = json!("ALICE@EXAMPLE.NET");
    let mut from_bob = start(ALICE_ALIAS, "hello from Bob");
    from_bob["from"] = json!(BOB_ALIAS);
    let (alice, bob) = tokio::join!(
        f.send(f.alice, from_alice.clone()),
        f.send(f.bob, from_bob)
    );
    assert_eq!(alice["state"], "delivered");
    assert_eq!(bob["state"], "delivered");
    assert_eq!(alice["chatId"], bob["chatId"]);
    let id = alice["chatId"].as_str().unwrap();
    for (account, from, to) in [
        (f.alice, ALICE_ALIAS, BOB_ALIAS),
        (f.bob, BOB_ALIAS, ALICE_ALIAS),
    ] {
        assert_eq!(f.copies(account).len(), 2);
        let chat = f.store.chat(account, id).unwrap().unwrap();
        assert_eq!(chat.addresses.mine.as_deref(), Some(from));
        assert_eq!(chat.addresses.theirs.as_deref(), Some(to));
        let found = f
            .chat_call(account, "Chat/lookup", json!({"to":to, "from":from}))
            .await
            .unwrap();
        assert_eq!(found, json!({"available":true,"chatId":id}));
    }
    assert_eq!(f.send(f.alice, from_alice).await, alice);
    let own = f.refuse(f.alice, start(ALICE_ALIAS, "self")).await;
    assert_eq!(own["type"], "forbiddenToSend");
    let mut borrowed = start(ALICE, "borrowed");
    borrowed["from"] = json!(BOB_ALIAS);
    assert_eq!(f.refuse(f.alice, borrowed).await, own);
}

#[tokio::test]
async fn chat_alias_removal_and_retargeting_refuse_both_sides_and_the_same_failed_line() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    let carol = create_account(&f.db, "carol@example.com");
    let mut first = start(BOB_ALIAS, "please retry");
    first["topic"] = json!("Topic");
    first["from"] = json!(ALICE_ALIAS);
    f.update_quota(f.bob, 1);
    let failed = f.send(f.alice, first.clone()).await;
    assert_eq!(failed["state"], "failed");
    let id = failed["chatId"].as_str().unwrap();
    let again = json!({"id":id,"lineId":first["lineId"],"text":first["text"]});
    let lookup = json!({"to":BOB_ALIAS,"from":ALICE_ALIAS,"topic":first["topic"],"lineId":first["lineId"]});
    let key = RecordKey::collection(aliases::namespace_name(), BOB_ALIAS);
    let runtime = Runtime::new("maild", aliases::spec(Hooks::noop()), f.domains.store().clone());
    let version = runtime.store().get(&key).await.unwrap().value.version;
    runtime
        .delete(
            key,
            ::props::DeleteOpts {
                expected_version: Some(version),
                actor: Actor::service("chat-tests").unwrap(),
                cause: None,
                ts_ms: 0,
            },
        )
        .await
        .unwrap();
    f.update_quota(f.bob, 0);
    let refused = f.refuse(f.alice, again.clone()).await;
    assert_eq!(refused["type"], "forbiddenToSend");
    assert_eq!(f.refuse(f.alice, first.clone()).await, refused);
    alias(&f, BOB_ALIAS, &["carol@example.com"], true).await;
    assert_eq!(f.refuse(f.alice, again.clone()).await, refused);
    assert_eq!(f.refuse(f.alice, first.clone()).await, refused);
    assert_eq!(
        f.chat_call(f.alice, "Chat/lookup", lookup).await.unwrap(),
        json!({"chatId":id})
    );
    assert!(f.copies(f.bob).is_empty());
    assert!(f.copies(carol).is_empty());

    alias(&f, BOB_ALIAS, &[BOB], true).await;
    let delivered = f.send(f.alice, first).await;
    assert_eq!(delivered["id"], failed["id"]);
    assert_eq!(delivered["seq"], failed["seq"]);
    assert_eq!(delivered["state"], "delivered");
    assert_eq!(f.send(f.alice, again).await, delivered);
    let alice_next = json!({"id":id,"lineId":Uuid::new_v4(),"text":"new line"});
    let bob_next = json!({"id":id,"lineId":Uuid::new_v4(),"text":"reply"});
    for (target, enabled) in [(BOB, false), ("carol@example.com", true)] {
        alias(&f, BOB_ALIAS, &[target], enabled).await;
        assert_eq!(f.refuse(f.alice, alice_next.clone()).await, refused);
        assert_eq!(f.refuse(f.bob, bob_next.clone()).await, refused);
        assert!(f.copies(carol).is_empty());
    }
    alias(&f, BOB_ALIAS, &[BOB], true).await;
    assert_eq!(f.send(f.bob, bob_next).await["state"], "delivered");
    assert_eq!(f.send(f.alice, alice_next).await["state"], "delivered");
}

#[tokio::test]
async fn chat_alias_checks_the_visible_allowlist_and_both_domains() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    let allows = |address: &str| {
        f.db.conn.lock().unwrap().execute(
            "UPDATE accounts SET allowed_recipients=?2 WHERE id=?1",
            params![f.alice, json!([address]).to_string()],
        ).unwrap();
    };
    allows(BOB);
    let denied = f.refuse(f.alice, start(BOB_ALIAS, "not allowed")).await;
    assert_eq!(denied["type"], "forbiddenToSend");
    allows(BOB_ALIAS);
    assert_eq!(f.refuse(f.alice, start(BOB, "not allowed")).await, denied);
    let first = f.send(f.alice, start(BOB_ALIAS, "allowed")).await;
    assert_eq!(first["state"], "delivered");
    let other = create_account(&f.db, "other@example.org");
    alias(&f, BOB_ALIAS, &["other@example.org"], true).await;
    f.set_group("example.org", "").await.unwrap();
    assert_eq!(
        f.chat_call(f.alice, "Chat/lookup", json!({"to":BOB_ALIAS}))
            .await
            .unwrap(),
        json!({"available":false,"chatId":null})
    );
    let mut fresh = start(BOB_ALIAS, "behind a closed domain");
    fresh["topic"] = json!("Fresh topic");
    assert_eq!(f.refuse(f.alice, fresh).await, denied);
    assert!(f.copies(other).is_empty());
}
#[tokio::test]
async fn chat_alias_standing_id_is_shared_and_keeps_the_legacy_id() {
    let f = Fixture::new().await;
    let alice = f.account(f.alice);
    let bob = f.account(f.bob);
    let legacy = standing_pair_id(&alice, &bob, &PairAddresses::default());
    let forward = PairAddresses {
        mine: Some(ALICE_ALIAS.into()),
        theirs: Some(BOB_ALIAS.into()),
    };
    let reverse = PairAddresses {
        mine: forward.theirs.clone(),
        theirs: forward.mine.clone(),
    };
    assert_eq!(legacy, standing_id(&alice.key, &bob.key));
    let id = standing_pair_id(&alice, &bob, &forward);
    assert_eq!(id, standing_pair_id(&bob, &alice, &reverse));
    assert_ne!(id, legacy);
}

#[tokio::test]
async fn chat_person_requires_a_single_enabled_exact_local_target() {
    let f = Fixture::new().await;
    alias(&f, BOB_ALIAS, &[BOB], true).await;
    alias(&f, "@example.net", &[BOB], true).await;
    alias(&f, "list@example.net", &[BOB, ALICE], true).await;
    alias(&f, "disabled@example.net", &[BOB], false).await;
    alias(&f, "gone@example.net", &["gone@example.com"], true).await;
    alias(&f, BOB, &[ALICE], true).await;
    for (asked, address) in [(BOB, BOB), ("HELLO@EXAMPLE.NET", BOB_ALIAS)] {
        let found = person(&f.db, &f.domains, asked).await.unwrap().unwrap();
        assert_eq!(found.address, address);
        assert_eq!(found.mailbox.account, f.bob);
    }
    for address in [
        "missing@example.net",
        "@example.net",
        "list@example.net",
        "disabled@example.net",
        "gone@example.net",
    ] {
        assert!(person(&f.db, &f.domains, address).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn chat_alias_storage_keeps_the_previous_schema_usable() {
    const PREVIOUS: &str = include_str!("aliases_previous.sql");
    let f = Fixture::new().await;
    let first = f.send(f.alice, start(BOB, "before migration")).await;
    let id = first["chatId"].as_str().unwrap();
    let set = account_id_to_setid(f.alice);
    let mds = f.store.mds();
    let sql = |err: rusqlite::Error| mds::Error::Other(err.to_string());
    mds.with_set_tx(&set, |tx| {
        tx.tx()
            .execute_batch(
                "DROP INDEX mail_chats_standing;
                 ALTER TABLE mail_chats DROP COLUMN my_address;
                 ALTER TABLE mail_chats DROP COLUMN peer_address;",
            )
            .map_err(sql)?;
        tx.tx().execute_batch(PREVIOUS).map_err(sql)
    })
    .unwrap();
    f.store.upgrade_chats().unwrap();
    assert_eq!(f.store.chat(f.alice, id).unwrap().unwrap().id, id);
    let peer = f.account(f.bob);
    mds.with_set_tx(&set, |tx| {
        let db = tx.tx();
        db.execute(
            "INSERT INTO mail_chats(chat_id,peer_key,peer_address,started_at) VALUES (?1,?2,?3,1)",
            params![Uuid::new_v4().to_string(), peer.key, BOB_ALIAS],
        )
        .map_err(sql)?;
        assert!(
            db.execute(
                "INSERT INTO mail_chats(chat_id,peer_key,peer_address,started_at) VALUES (?1,?2,?3,1)",
                params![Uuid::new_v4().to_string(), peer.key, BOB_ALIAS],
            )
            .is_err()
        );
        db.execute_batch(PREVIOUS).map_err(sql)?;
        // The previous standing lookup must still find the mailbox chat.
        let old: String = db
            .query_row(
                "SELECT chat_id FROM mail_chats WHERE kind='pair' AND topic='' AND peer_key=?1",
                [&peer.key],
                |row| row.get(0),
            )
            .map_err(sql)?;
        assert_eq!(old, id);
        // The previous writer's explicit column list still works.
        db.execute(
            "INSERT INTO mail_chats(chat_id,peer_key,topic,started_at,kind)
             VALUES (?1,?2,'Old topic',1,'pair')",
            params![Uuid::new_v4().to_string(), peer.key],
        )
        .map_err(sql)?;
        Ok(())
    })
    .unwrap();
    let reply = f
        .send(
            f.bob,
            json!({"id":id,"lineId":Uuid::new_v4(),"text":"after migration"}),
        )
        .await;
    assert_eq!(reply["chatId"], id);
    assert_eq!(reply["state"], "delivered");
    assert_eq!(f.copies(f.alice).len(), 2);
}
