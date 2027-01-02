// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

mod review;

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
async fn chat_off_hides_mailbox_and_alias_and_refuses_lines_and_groups() {
    let mut f = Fixture::new().await;
    f.aliases = Arc::new(Runtime::new(
        "maild",
        aliases::spec(Hooks::noop()),
        f.domains.store().clone(),
    ));
    both_aliases(&f).await;
    for address in [BOB, BOB_ALIAS] {
        f.send(f.alice, start(address, "before")).await;
    }
    let people = || super::super::people(&f.db, &f.store, &f.aliases, f.alice, json!({}));
    assert_eq!(
        people().await.unwrap()["people"].as_array().unwrap().len(),
        2
    );
    let carol = "carol@example.com";
    create_account(&f.db, carol);
    f.set_chat(f.bob, false);
    assert_eq!(people().await.unwrap()["people"], json!([]));
    for address in [BOB, BOB_ALIAS] {
        assert_eq!(
            f.chat_call(f.alice, "Chat/lookup", json!({"to":address}))
                .await
                .unwrap()["available"],
            false
        );
        assert_eq!(
            f.refuse(f.alice, start(address, "off")).await["type"],
            "forbiddenToSend"
        );
    }
    assert_eq!(
        f.refuse(f.bob, start(ALICE, "off")).await["type"],
        "forbiddenToSend"
    );
    assert_eq!(
        f.refuse(
            f.alice,
            json!({"to":[BOB,carol],"lineId":Uuid::new_v4(),"text":"group"})
        )
        .await["type"],
        "forbiddenToSend"
    );
    assert_eq!(f.copies(f.bob).len(), 2);
}

#[tokio::test]
async fn chat_off_explains_the_refusal_only_within_the_local_chat_group() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    f.set_chat(f.bob, false);
    for address in [BOB, BOB_ALIAS] {
        let refusal = f.refuse(f.alice, start(address, "off")).await;
        assert_eq!(refusal["type"], "forbiddenToSend");
        assert_eq!(
            refusal["reason"],
            json!({
                "code":"chatDisabled", "hint":"Use email to reach this mailbox."
            })
        );
    }
    f.set_group("example.net", "separate").await.unwrap();
    let unavailable = f.refuse(f.alice, start("unknown@example.net", "off")).await;
    assert_eq!(
        f.refuse(f.alice, start(BOB_ALIAS, "off")).await,
        unavailable
    );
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
        let method = err
            .downcast::<crate::jmap::types::JmapMethodError>()
            .unwrap();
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
    let (alice, bob) = tokio::join!(f.send(f.alice, from_alice.clone()), f.send(f.bob, from_bob));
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
    let mut borrowed = start(BOB, "borrowed");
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
    let lookup =
        json!({"to":BOB_ALIAS,"from":ALICE_ALIAS,"topic":first["topic"],"lineId":first["lineId"]});
    let key = RecordKey::collection(aliases::namespace_name(), BOB_ALIAS);
    let runtime = Runtime::new(
        "maild",
        aliases::spec(Hooks::noop()),
        f.domains.store().clone(),
    );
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
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET allowed_recipients=?2 WHERE id=?1",
            params![f.alice, crate::submission_guard::CONTACTS],
        )
        .unwrap();
    let missing = f.refuse(f.alice, start(BOB_ALIAS, "unknown")).await;
    assert_eq!(missing["missingContacts"], json!([BOB_ALIAS]));
    let allows = |address: &str| {
        f.db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE accounts SET allowed_recipients=?2 WHERE id=?1",
                params![f.alice, json!([address]).to_string()],
            )
            .unwrap();
    };
    allows(BOB);
    let denied = f.refuse(f.alice, start(BOB_ALIAS, "not allowed")).await;
    assert_eq!(denied["type"], "forbiddenToSend");
    assert!(denied.get("missingContacts").is_none());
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
async fn chat_aliases_stay_out_of_groups_and_remote_delivery() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    let carol = "carol@example.com";
    create_account(&f.db, carol);
    let first = f.send(f.alice, start(BOB_ALIAS, "pair")).await;
    let known = json!({"available":false,"chatId":null});
    let lookup = f
        .chat_call(f.alice, "Chat/lookup", json!({"to":[BOB_ALIAS,carol]}))
        .await
        .unwrap();
    assert_eq!(lookup, known);
    let denied = f
        .refuse(
            f.alice,
            json!({"to":[BOB_ALIAS,carol],"lineId":Uuid::new_v4(),"text":"group"}),
        )
        .await;
    assert_eq!(denied["type"], "forbiddenToSend");
    assert_eq!(
        f.refuse(
            f.alice,
            json!({"id":first["chatId"],"add":[carol],"lineId":Uuid::new_v4(),"text":"group"}),
        )
        .await,
        denied
    );
    alias(&f, "remote@example.net", &["mailbox@example.org"], true).await;
    assert_eq!(
        f.refuse(f.alice, start("remote@example.net", "remote"))
            .await,
        denied
    );
    assert_eq!(f.copies(f.alice).len(), 1);
    assert_eq!(f.copies(f.bob).len(), 1);
}

#[tokio::test]
async fn chat_alias_reads_keep_only_the_visible_address_after_removal() {
    let f = Fixture::new().await;
    both_aliases(&f).await;
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET name='Private Account Name' WHERE id=?1",
            [f.bob],
        )
        .unwrap();
    let mut pushed = f.push.subscribe_types(f.alice, true).unwrap();
    let mut args = start(ALICE_ALIAS, "Planning");
    args["from"] = json!(BOB_ALIAS);
    let first = f.send(f.bob, args).await;
    let id = first["chatId"].as_str().unwrap();
    let get = || f.chat_call(f.alice, "Chat/get", json!({"ids":[id]}));
    let before = get().await.unwrap();
    assert_eq!(before["list"][0]["myAddress"], ALICE_ALIAS);
    assert_eq!(
        before["list"][0]["peer"],
        json!({"email":BOB_ALIAS,"name":null,"available":true})
    );
    let event = pushed.try_recv().unwrap().chat.remove(0);
    assert_eq!(event.chat_id, id);
    assert!(!serde_json::to_string(&event).unwrap().contains(BOB));

    alias(&f, BOB_ALIAS, &[BOB], false).await;
    let after = get().await.unwrap();
    assert_ne!(after["state"], before["state"]);
    assert_eq!(
        after["list"][0]["peer"],
        json!({"email":BOB_ALIAS,"name":null,"available":false})
    );
    assert_eq!(after["list"][0]["unread"], 1);
    let lines = f
        .chat_call(f.alice, "Chat/lines", json!({"chatId":id}))
        .await
        .unwrap();
    assert_eq!(lines["lines"][0]["from"]["email"], BOB_ALIAS);
    assert_eq!(lines["lines"][0]["to"]["email"], ALICE_ALIAS);
    let mail = f
        .store
        .get_email(f.alice, item(&lines["lines"][0]["id"]))
        .unwrap();
    assert_eq!(mail.envelope.from, BOB_ALIAS);
    assert_eq!(mail.envelope.to, [ALICE_ALIAS]);
    let updated = f
        .chat_call(f.alice, "Chat/set", json!({"update":{(id):{"readTo":1}}}))
        .await
        .unwrap();
    assert_eq!(updated["updated"][id]["unread"], 0);

    let mixed = |args| email::query(&f.db, &f.store, f.alice, args);
    let ordinary = f.send(f.alice, start(BOB, "Standing")).await;
    let ordinary_id = ordinary["chatId"].as_str().unwrap();
    assert_ne!(id, ordinary_id);
    let page = mixed(json!({
        "sort":[{"property":"from","isAscending":true}], (PROPERTY):{"show":"all","person":[BOB,BOB_ALIAS]}
    })).await.unwrap();
    assert_eq!(page["total"], 2);
    let ids = page["ids"].as_array().unwrap();
    let rows = &page[PROPERTY]["chats"];
    assert_eq!(rows[ids[0].as_str().unwrap()]["id"], ordinary_id);
    assert_eq!(rows[ids[1].as_str().unwrap()]["id"], id);
    assert_eq!(
        rows[ids[1].as_str().unwrap()]["peer"],
        json!({"email":BOB_ALIAS,"name":null})
    );
    for (term, total) in [(BOB_ALIAS, 1), (BOB, 0), ("Private Account Name", 0)] {
        let result = mixed(json!({
            "filter":{"text":term}, (PROPERTY):{"show":"all","person":BOB_ALIAS}
        }))
        .await
        .unwrap();
        assert_eq!(result["total"], total, "{result}");
    }
    // A historic peer still appears if their address is assigned to us.
    alias(&f, BOB_ALIAS, &[ALICE], true).await;
    let aliases = Arc::new(Runtime::new(
        "maild",
        aliases::spec(Hooks::noop()),
        f.domains.store().clone(),
    ));
    let people = super::super::people(&f.db, &f.store, &aliases, f.alice, json!({}))
        .await
        .unwrap();
    let alias_entry = people["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["email"] == BOB_ALIAS)
        .unwrap();
    assert!(alias_entry["name"].is_null());
    assert_eq!(alias_entry["unread"], 0);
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
async fn chat_alias_targets_accept_the_mailbox_domain_spelling() {
    let f = Fixture::new().await;
    let account = create_account(&f.db, "person@xn--bcher-kva.example.net");
    alias(&f, BOB_ALIAS, &["person@bücher.example.net"], true).await;
    let found = person(&f.db, &f.domains, BOB_ALIAS).await.unwrap().unwrap();
    assert_eq!(found.address, BOB_ALIAS);
    assert_eq!(found.mailbox.account, account);
}

#[tokio::test]
async fn chat_alias_storage_upgrades_existing_stores() {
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
                 ALTER TABLE mail_chats DROP COLUMN peer_address;
                 CREATE UNIQUE INDEX mail_chats_standing ON mail_chats(peer_key)
                     WHERE kind='pair' AND topic='';
                 DROP INDEX mail_chat_first_line;",
            )
            .map_err(sql)
    })
    .unwrap();
    let bob_set = account_id_to_setid(f.bob);
    mds.with_set_tx(&bob_set, |tx| {
        tx.tx()
            .execute_batch("DROP INDEX mail_chat_first_line")
            .map_err(sql)
    })
    .unwrap();
    for _ in 0..2 {
        f.store.upgrade_chats().unwrap();
    }
    for set in [set, bob_set] {
        mds.with_set_read(&set, |db| {
            let indexed: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='mail_chat_first_line')",
                    [],
                    |row| row.get(0),
                )
                .map_err(sql)?;
            assert!(indexed);
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(f.store.chat(f.alice, id).unwrap().unwrap().id, id);
    both_aliases(&f).await;
    let alias = f.send(f.alice, start(BOB_ALIAS, "after migration")).await;
    assert_ne!(alias["chatId"], id);
    assert_eq!(alias["state"], "delivered");
    let reply = f
        .send(
            f.bob,
            json!({"id":id,"lineId":Uuid::new_v4(),"text":"after migration"}),
        )
        .await;
    assert_eq!(reply["chatId"], id);
    assert_eq!(reply["state"], "delivered");
    assert_eq!(f.copies(f.alice).len(), 3);
}
