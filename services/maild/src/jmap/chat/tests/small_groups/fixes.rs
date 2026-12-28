// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::jmap::types::JmapMethodError;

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
    assert_eq!(f.refuse(f.alice, say(&id, "full")).await["type"], "overQuota");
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
                let error = f.chat_call(f.alice, "Chat/lookup", lookup).await.unwrap_err();
                assert_eq!(
                    error.downcast_ref::<JmapMethodError>().unwrap().description,
                    Some(reason.to_string())
                );
            }
        }
    }
}
