// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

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
