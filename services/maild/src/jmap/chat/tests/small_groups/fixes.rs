// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::jmap::types::JmapMethodError;

#[tokio::test]
async fn replay_lookup_matches_the_address_set() {
    let f = Fixture::new().await;
    f.six();
    let start = first(&[D, BOB, C]);
    let id = f.send(f.alice, start.clone()).await["chatId"].clone();
    let lookup = |to: Value| {
        f.chat_call(
            f.alice,
            "Chat/lookup",
            json!({"to":to,"lineId":start["lineId"]}),
        )
    };
    assert_eq!(
        lookup(json!([C, BOB.to_uppercase(), D])).await.unwrap()["chatId"],
        id
    );
    assert!(lookup(json!([C, BOB, E])).await.unwrap()["chatId"].is_null());
}

#[tokio::test]
async fn recovery_keeps_existing_copy() {
    let f = Fixture::new().await;
    f.six();
    let id = f.send(f.alice, first(&[BOB, C])).await["chatId"].clone();
    let (wait, go) = f.store.groups.pause_at("pending", f.alice);
    let inject = async {
        wait.await.unwrap();
        let key = f.account(f.bob).key;
        f.store
            .mds()
            .with_set_tx(&account_id_to_setid(f.alice), |tx| {
                tx.tx()
                    .execute(
                        "INSERT INTO mail_chat_copies VALUES(?1,2,?2,'dropped')",
                        params![id.as_str(), key],
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
        go.send(()).unwrap();
    };
    let (line, ()) = tokio::join!(f.send(f.alice, change(&id, "add", &json!(D))), inject);
    assert_eq!(line["copies"]["delivered"], 2);
    assert_eq!(line["copies"]["missing"][0]["state"], "dropped");
    assert_eq!(f.history(f.bob, &id).await.len(), 1);
    assert_eq!(
        f.send(f.alice, say(&id, "next")).await["state"],
        "delivered"
    );
}

#[tokio::test]
async fn discard_skips_unknown_key() {
    let f = Fixture::new().await;
    create_account(&f.db, C);
    let id = filled(&f).await;
    let line = f.send(f.alice, say(&id, "waiting")).await;
    f.store
        .mds()
        .with_set_tx(&account_id_to_setid(f.alice), |tx| {
            let n = tx
                .tx()
                .execute(
                    "UPDATE mail_chat_copies SET member_key=?1 WHERE state='waiting'",
                    [Uuid::new_v4().to_string()],
                )
                .unwrap();
            assert_eq!(n, 1);
            Ok(())
        })
        .unwrap();
    assert_eq!(f.discard_group(&id, &line).await, "delivered");
    assert_eq!(
        f.history(f.alice, &id).await[1]["copies"]["missing"][0]["state"],
        "dropped"
    );
}

#[tokio::test]
async fn pending_change_needs_an_item_even_in_trash() {
    for delete in [true, false] {
        let f = Fixture::new().await;
        f.six();
        let id = f.send(f.alice, first(&[BOB, C])).await["chatId"].clone();
        let before = f.store_items(f.alice);
        let (wait, go) = f.store.groups.pause_at("pending", f.alice);
        let edit = async {
            wait.await.unwrap();
            let pending = f
                .store_items(f.alice)
                .into_iter()
                .find(|item| !before.contains(item))
                .unwrap();
            if delete {
                f.store.delete_email(f.alice, pending).unwrap();
            } else {
                let key = id.as_str().unwrap();
                let result = f
                    .chat_call(f.alice, "Chat/set", json!({"update":{(key):{"trashTo":2}}}))
                    .await
                    .unwrap();
                assert!(result["updated"].get(key).is_some());
            }
            go.send(()).unwrap();
        };
        let (line, ()) = tokio::join!(f.send(f.alice, change(&id, "add", &json!(D))), edit);
        let row = f.group_row(f.bob, &id).await;
        if delete {
            assert_eq!(line["state"], "failed");
            assert!(line["reason"].is_string());
            assert_eq!(line["copies"]["of"], 0);
            assert_eq!(row["members"].as_array().unwrap().len(), 3);
            assert_eq!(f.history(f.bob, &id).await.len(), 1);
        } else {
            assert_eq!(line["state"], "delivered");
            assert_eq!(row["members"].as_array().unwrap().len(), 4);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_policy_leaves_accounts_free() {
    let f = Fixture::new().await;
    create_account(&f.db, C);
    for send in [false, true] {
        let (wait, go) = f.store.groups.pause_at("policy", 0);
        let held = async {
            if send {
                f.send(f.alice, first(&[BOB, C])).await;
            } else {
                f.chat_call(f.alice, "Chat/lookup", json!({"to":[BOB,C]}))
                    .await
                    .unwrap();
            }
        };
        let other = async {
            wait.await.unwrap();
            let answer = f.chat_call(f.bob, "Chat/lookup", json!({"to":[ALICE,C]}));
            let result = tokio::time::timeout(Duration::from_secs(2), answer).await;
            go.send(()).unwrap();
            assert_eq!(result.unwrap().unwrap()["available"], true);
        };
        tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(held, other);
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn refused_sends_and_both_lookups_spend_the_budget() {
    let f = Fixture::new().await;
    create_account(&f.db, C);
    let start = first(&[BOB, C]);
    let id = f.send(f.alice, start.clone()).await["chatId"].clone();
    f.update_quota(f.alice, 1);
    assert_eq!(
        f.refuse(f.alice, say(&id, "full")).await["type"],
        "overQuota"
    );
    f.update_quota(f.alice, 0);
    for _ in 0..59 {
        assert_eq!(
            f.refuse(f.alice, first(&[BOB, D])).await["description"],
            Refusal::Recipient.to_string()
        );
    }
    assert_eq!(f.send(f.alice, start.clone()).await["chatId"], id);
    assert_eq!(
        f.refuse(f.alice, say(&id, "limited")).await["description"],
        Refusal::Rate.to_string()
    );
    let lookup = |args| f.chat_call(f.alice, "Chat/lookup", args);
    let check = json!({"to":[BOB,C]});
    for _ in 0..15 {
        assert_eq!(lookup(check.clone()).await.unwrap()["available"], true);
        assert_eq!(lookup(start.clone()).await.unwrap()["chatId"], id);
    }
    for args in [start, check] {
        let error = lookup(args).await.unwrap_err();
        assert_eq!(
            error.downcast_ref::<JmapMethodError>().unwrap().error_type,
            "rateLimit"
        );
    }
}

#[tokio::test]
async fn bounds_before_lookup() {
    let f = Fixture::new().await;
    let target = Uuid::new_v4().to_string();
    for (field, values, reason) in [
        ("to", json!([BOB, C, D, E, F, G]), Refusal::Full),
        ("add", json!([BOB, C, D, E, F, G]), Refusal::Full),
        ("remove", json!(vec![&target; 7]), Refusal::Full),
        ("to", json!([C, C.to_uppercase()]), Refusal::InvalidGroup),
        ("add", json!([C, C.to_uppercase()]), Refusal::InvalidGroup),
        ("to", json!([BOB, "é".repeat(128)]), Refusal::InvalidGroup),
        ("add", json!(["x".repeat(255)]), Refusal::InvalidGroup),
        (
            "remove",
            json!([target, target.to_uppercase()]),
            Refusal::InvalidGroup,
        ),
    ] {
        let mut args = json!({(field):values,"lineId":Uuid::new_v4(),"text":"test"});
        if field != "to" {
            args["id"] = json!(Uuid::new_v4());
        }
        assert_eq!(
            f.refuse(f.alice, args).await["description"],
            reason.to_string()
        );
        if field == "to" {
            for lookup in [json!({"to":values}), json!({"to":values,"lineId":"bad"})] {
                let error = f
                    .chat_call(f.alice, "Chat/lookup", lookup)
                    .await
                    .unwrap_err();
                assert_eq!(
                    error.downcast_ref::<JmapMethodError>().unwrap().description,
                    Some(reason.to_string())
                );
            }
        }
    }
}
