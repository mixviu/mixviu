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
