// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

mod round_three;

#[tokio::test]
async fn chat_alias_reassignment_opens_a_new_standing_chat() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    let carol_address = "carol@example.com";
    let carol = create_account(&f.db, carol_address);
    let original = f.send(f.alice, start(BOB_ALIAS, "old conversation")).await;
    let old_id = original["chatId"].as_str().unwrap();
    let lookup = || f.chat_call(f.alice, "Chat/lookup", json!({"to":BOB_ALIAS}));
    alias(&f, BOB_ALIAS, &[carol_address], true).await;
    assert_eq!(
        lookup().await.unwrap(),
        json!({"available":true,"chatId":null})
    );
    let mut from_carol = start(ALICE, "new conversation");
    from_carol["from"] = json!(BOB_ALIAS);
    let carol_line = f.send(carol, from_carol).await;
    let new_id = carol_line["chatId"].as_str().unwrap();
    assert_ne!(old_id, new_id);
    assert_eq!(
        f.send(f.alice, start(BOB_ALIAS, "reply")).await["chatId"],
        new_id
    );
    assert_eq!(lookup().await.unwrap()["chatId"], new_id);
    assert_eq!(f.copies(carol).len(), 2);
    let get = f
        .chat_call(f.alice, "Chat/get", json!({"ids":[old_id,new_id]}))
        .await
        .unwrap();
    assert_eq!(get["list"][0]["peer"]["available"], false);
    assert_eq!(get["list"][1]["peer"]["available"], true);
    assert_eq!(
        f.refuse(
            f.alice,
            json!({"id":old_id,"lineId":Uuid::new_v4(),"text":"closed"}),
        )
        .await["type"],
        "forbiddenToSend"
    );
    let page = email::query(
        &f.db,
        &f.store,
        f.alice,
        json!({(PROPERTY):{"show":"chats","person":BOB_ALIAS}}),
    )
    .await
    .unwrap();
    assert_eq!(page["total"], 2);
    let row = &page[PROPERTY]["chats"][page["ids"][0].as_str().unwrap()];
    assert_eq!(row["id"], new_id);
    let people = super::super::super::people(&f.db, &f.store, &f.aliases, f.alice, json!({}))
        .await
        .unwrap();
    assert_eq!(people["people"].as_array().unwrap().len(), 1);
    assert_eq!(people["people"][0]["email"], BOB_ALIAS);
    alias(&f, BOB_ALIAS, &[BOB], true).await;
    assert_eq!(lookup().await.unwrap()["chatId"], old_id);
    assert_eq!(
        f.send(f.alice, start(BOB_ALIAS, "resumed")).await["chatId"],
        old_id
    );
}

#[tokio::test]
async fn chat_alias_standing_keeps_an_id_already_filed_on_one_side() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    let bob = f.account(f.bob);
    let alice = f.account(f.alice);
    let chat = Chat {
        id: Uuid::new_v4().to_string(),
        peer_key: alice.key.clone(),
        topic: String::new(),
        addresses: PairAddresses {
            mine: Some(BOB_ALIAS.into()),
            theirs: None,
        },
    };
    store_sender(
        &f.db.conn,
        &f.store,
        &bob,
        &alice,
        &chat,
        &Uuid::new_v4().to_string(),
        "earlier line",
        &[],
    )
    .unwrap();
    assert_eq!(
        f.send(f.alice, start(BOB_ALIAS, "reply")).await["chatId"],
        chat.id
    );
}

#[tokio::test]
async fn chat_uses_the_server_spelling_for_mailboxes_aliases_and_domains() {
    let f = Fixture::new().await;
    let mailbox = "peer@xn--bcher-kva.example.net";
    let unicode_mailbox = "peer@bücher.example.net";
    let alias_to = "contact@xn--bcher-kva.example.net";
    let alias_from = "reply@bücher.example.net";
    let contact = create_account(&f.db, mailbox);
    f.set_group("example.com", "shared").await.unwrap();
    f.set_group("xn--bcher-kva.example.net", "shared")
        .await
        .unwrap();
    alias(&f, unicode_mailbox, &[BOB], true).await;
    alias(&f, alias_to, &[mailbox], true).await;
    alias(&f, alias_from, &[ALICE], true).await;
    let direct = f
        .send(f.alice, start(unicode_mailbox, "mailbox wins"))
        .await;
    assert_eq!(f.copies(contact).len(), 1);
    assert!(f.copies(f.bob).is_empty());

    let unicode_to = "contact@bücher.example.net";
    let ascii_from = "reply@xn--bcher-kva.example.net";
    let mut first = start(unicode_to, "alias");
    first["from"] = json!(ascii_from);
    let line = f.send(f.alice, first.clone()).await;
    let id = line["chatId"].as_str().unwrap();
    let mail = f.store.get_email(f.alice, item(&line["id"])).unwrap();
    assert_eq!(mail.envelope.from, alias_from);
    assert_eq!(mail.envelope.to, [alias_to]);
    for (from, to) in [(ascii_from, unicode_to), (alias_from, alias_to)] {
        let lookup = f
            .chat_call(f.alice, "Chat/lookup", json!({"from":from,"to":to}))
            .await
            .unwrap();
        assert_eq!(lookup["chatId"], id);
        let recovered = f
            .chat_call(
                f.alice,
                "Chat/lookup",
                json!({"from":from,"to":to,"topic":"","lineId":first["lineId"]}),
            )
            .await
            .unwrap();
        assert_eq!(recovered["chatId"], id);
    }
    let get = f
        .chat_call(f.alice, "Chat/get", json!({"ids":[id]}))
        .await
        .unwrap();
    assert_eq!(get["list"][0]["peer"]["available"], true);
    assert_eq!(get["list"][0]["myAddress"], alias_from);
    let page = email::query(
        &f.db,
        &f.store,
        f.alice,
        json!({(PROPERTY):{"show":"chats","person":[unicode_to, unicode_mailbox]}}),
    )
    .await
    .unwrap();
    assert_eq!(page["total"], 2);
    for row in [line, direct] {
        assert!(page["ids"].as_array().unwrap().contains(&row["id"]));
    }
}

#[tokio::test]
async fn chat_malformed_aliases_take_the_unknown_address_path() {
    let f = Fixture::new().await;
    f.set_group("example.com", "shared").await.unwrap();
    f.set_group("example.net", "shared").await.unwrap();
    let absent = f.refuse(f.alice, start(BOB_ALIAS, "unknown")).await;
    assert_eq!(absent["type"], "forbiddenToSend");
    let cases = [
        ("missing-target@example.net", vec![]),
        (
            "wrong-target@example.net",
            vec![("target".into(), PropValue::Bool(false))],
        ),
        (
            "too-many@example.net",
            vec![
                ("target".into(), PropValue::String(BOB.into())),
                (
                    "targets".into(),
                    PropValue::List(vec![PropValue::String(BOB.into()); 33]),
                ),
            ],
        ),
    ];
    for (address, values) in cases {
        f.domains
            .store()
            .commit_set(::props::store::SetCommit {
                key: RecordKey::collection(aliases::namespace_name(), address),
                new_value: PropValue::Object(values.into_iter().collect()),
                expected_version: Some(Version::zero()),
                merge: MergeMode::Replace,
                lifecycle: None,
                actor: Actor::service("chat-tests").unwrap(),
                cause: None,
                ts_ms: 0,
            })
            .await
            .unwrap();
        let started = tokio::time::Instant::now();
        assert_eq!(f.refuse(f.alice, start(address, "unknown")).await, absent);
        assert!(started.elapsed() >= REFUSAL_FLOOR);
        assert_eq!(
            f.chat_call(f.alice, "Chat/lookup", json!({"to":address}))
                .await
                .unwrap(),
            json!({"available":false,"chatId":null})
        );
    }
    assert!(f.copies(f.bob).is_empty());
}

#[tokio::test]
async fn chat_get_reads_each_alias_once_and_contains_a_record_failure() {
    use ::props::sqlite::{JsonValuesMapping, SqliteStore};

    let mut f = Fixture::new().await;
    let path = f.root.path().join("chat-props.db");
    let store = Arc::new(SqliteStore::new("maild", Connection::open(&path).unwrap()).unwrap());
    let domains_spec = domains::spec(Hooks::new(domains::DomainsHooks::new()));
    store
        .register_namespace(
            &domains_spec,
            Arc::new(JsonValuesMapping::new(domains::namespace_name())),
        )
        .unwrap();
    store
        .register_namespace(
            &aliases::spec(Hooks::noop()),
            Arc::new(JsonValuesMapping::new(aliases::namespace_name())),
        )
        .unwrap();
    f.domains = Arc::new(Runtime::new("maild", domains_spec, store));
    both_aliases(&f).await;
    let second_alias = "second@example.net";
    alias(&f, second_alias, &[BOB], true).await;
    let ordinary = f.send(f.alice, start(BOB, "ordinary")).await;
    let mut first = start(BOB_ALIAS, "first pair");
    first["from"] = json!(ALICE_ALIAS);
    let first = f.send(f.alice, first).await;
    let mut second = start(second_alias, "second pair");
    second["from"] = json!(ALICE_ALIAS);
    let second = f.send(f.alice, second).await;
    let get = |ids| f.chat_call(f.alice, "Chat/get", json!({"ids":ids}));
    let ids = json!([first["chatId"], second["chatId"], ordinary["chatId"]]);
    aliases::CHAT_TARGET_READS.with(|reads| reads.set(0));
    let before = get(ids.clone()).await.unwrap();
    aliases::CHAT_TARGET_READS.with(|reads| assert_eq!(reads.get(), 3));
    assert_eq!(before["list"][0]["peer"]["available"], true);

    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE __props_values SET value_json='broken json' WHERE namespace=?1 AND key=?2",
        params![aliases::NAMESPACE, BOB_ALIAS],
    )
    .unwrap();
    aliases::CHAT_TARGET_READS.with(|reads| reads.set(0));
    let after = get(ids).await.unwrap();
    aliases::CHAT_TARGET_READS.with(|reads| assert_eq!(reads.get(), 3));
    assert_eq!(after["list"][0]["peer"]["available"], false);
    assert_eq!(after["list"][1]["peer"]["available"], true);
    assert_eq!(after["list"][2]["peer"]["available"], true);

    aliases::CHAT_TARGET_READS.with(|reads| reads.set(0));
    let subset = get(json!([second["chatId"]])).await.unwrap();
    aliases::CHAT_TARGET_READS.with(|reads| assert_eq!(reads.get(), 3));
    assert_eq!(subset["state"], after["state"]);
    assert_eq!(subset["list"][0], after["list"][1]);
}

#[tokio::test]
async fn chat_lookup_recovery_misses_share_the_normal_lookup_limit() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    let mut args = start(BOB_ALIAS, "first");
    args["topic"] = json!("Topic");
    let saved = f.send(f.alice, args.clone()).await;
    {
        let conn = f.db.conn.lock().unwrap();
        let now = datetime::Utc::now().timestamp_millis();
        for _ in 0..29 {
            conn.execute(
                "INSERT INTO mail_chat_lookup_rate VALUES (?1,?2)",
                params![f.alice, now],
            )
            .unwrap();
        }
    }
    let lookup = |args| f.chat_call(f.alice, "Chat/lookup", args);
    let missing = json!({"to":BOB_ALIAS,"topic":"Topic","lineId":Uuid::new_v4()});
    let found = json!({"to":BOB_ALIAS,"topic":"Topic","lineId":args["lineId"]});
    assert_eq!(
        lookup(found.clone()).await.unwrap()["chatId"],
        saved["chatId"]
    );
    assert_eq!(
        lookup(missing.clone()).await.unwrap(),
        json!({"chatId":null})
    );
    aliases::CHAT_TARGET_READS.with(|reads| reads.set(0));
    for args in [missing, found, json!({"to":BOB_ALIAS})] {
        let error = lookup(args).await.unwrap_err();
        assert_eq!(
            error
                .downcast::<crate::jmap::types::JmapMethodError>()
                .unwrap()
                .error_type,
            "rateLimit"
        );
    }
    aliases::CHAT_TARGET_READS.with(|reads| assert_eq!(reads.get(), 0));
}
