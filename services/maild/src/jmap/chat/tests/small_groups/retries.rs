// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

#[tokio::test]
async fn former_member_gets_the_same_refusal_for_every_target() {
    let f = Fixture::new().await;
    let [a, b, c, _, _, _] = f.six();
    let id = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    let alice = f.member_id(&id, ALICE).await;
    let bob = f.member_id(&id, BOB).await;
    let carol = f.member_id(&id, C).await;
    f.send(b, change(&id, "remove", &alice)).await;
    f.send(c, change(&id, "remove", &carol)).await;
    let expected = f.refuse(a, change(&id, "remove", &bob)).await;
    assert_eq!(expected["description"], Refusal::Left.to_string());
    for (kind, target) in [
        ("remove", carol),
        ("remove", json!(Uuid::new_v4())),
        ("add", json!(D)),
        ("add", json!(G)),
    ] {
        assert_eq!(f.refuse(a, change(&id, kind, &target)).await, expected);
    }
}

#[tokio::test]
async fn pair_add_refuses_either_participant() {
    let f = Fixture::new().await;
    let [a, b, c, _, _, _] = f.six();
    let id = f.send(a, start(BOB, "private")).await["chatId"].clone();
    for add in [json!([BOB]), json!([C, BOB]), json!([ALICE])] {
        let mut args = say(&id, "");
        args["add"] = add;
        assert_eq!(
            f.refuse(a, args).await["description"],
            Refusal::InvalidGroup.to_string()
        );
    }
    assert_eq!(f.history(a, &id).await.len(), 1);
    assert_eq!(f.history(b, &id).await.len(), 1);
    assert!(f.store_items(c).is_empty());
}

#[tokio::test]
async fn discard_requires_an_authored_line_and_keeps_sibling_updates() {
    let f = Fixture::new().await;
    let [a, b, _, _, _, _] = f.six();
    let sent = f.send(a, first(&[BOB, C])).await;
    let id = sent["chatId"].as_str().unwrap();
    let received = f.history(b, &sent["chatId"]).await;
    let other = f.send(a, first(&[BOB, C])).await;
    let sibling = other["chatId"].as_str().unwrap();
    let result = f
        .chat_call(
            b,
            "Chat/set",
            json!({"update":{(id):{"discard":received[0]["lineId"]},(sibling):{"readTo":1}}}),
        )
        .await
        .unwrap();
    assert_eq!(
        result["notUpdated"][id]["description"],
        "This line cannot be discarded."
    );
    assert_eq!(result["updated"][sibling]["unread"], 0);
    assert_eq!(f.history(b, &sent["chatId"]).await, received);

    // A matching line without an author request must also fail cleanly.
    f.store
        .mds()
        .with_set_tx(&account_id_to_setid(a), |tx| {
            tx.tx()
                .execute(
                    "UPDATE mail_chat_line_info SET request=NULL WHERE chat_id=?1",
                    [id],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    let result = f
        .chat_call(
            a,
            "Chat/set",
            json!({"update":{(id):{"discard":sent["lineId"]}}}),
        )
        .await
        .unwrap();
    assert_eq!(
        result["notUpdated"][id]["description"],
        "This line cannot be discarded."
    );
}

#[tokio::test]
async fn replay_notifies_the_original_audience() {
    let f = Fixture::new().await;
    let [a, b, c, _, _, _] = f.six();
    let request = first(&[BOB, C]);
    let id = f.send(a, request.clone()).await["chatId"].clone();
    let carol = f.member_id(&id, C).await;
    f.send(b, change(&id, "remove", &carol)).await;
    f.store
        .mds()
        .with_set_tx(&account_id_to_setid(a), |tx| {
            tx.tx()
                .execute(
                    "UPDATE mail_chat_line_info SET revision=NULL,copies=NULL WHERE seq=1",
                    [],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    let subscriptions = [a, b, c].map(|n| f.push.subscribe_types(n, true).unwrap());
    f.send(a, request).await;
    for mut events in subscriptions {
        let frame = events.try_recv().unwrap();
        assert_eq!(frame.chat[0].what, "chat");
        assert_eq!(frame.chat[0].chat_id, id);
    }
}
