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
