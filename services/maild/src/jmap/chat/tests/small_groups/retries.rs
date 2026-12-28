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
