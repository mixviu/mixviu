// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

#[tokio::test]
async fn upgrade_skips_mismatched_account() {
    let f = Fixture::new().await;
    f.six();
    let id = filled(&f).await;
    f.send(f.alice, say(&id, "waiting")).await;
    assert_eq!(f.store.upgrade_chats().unwrap().len(), 1);
    f.store
        .mds()
        .with_set_tx(&account_id_to_setid(f.alice), |tx| {
            tx.tx()
                .execute(
                    "UPDATE mail_chat_line_info SET sender=json_set(sender,'$.account',?1)",
                    [f.bob],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    assert!(f.store.upgrade_chats().unwrap().is_empty());
}

#[tokio::test]
async fn removal_in_force_is_never_stuck() {
    let f = Fixture::new().await;
    let [a, b, c, _, _, _] = f.six();
    let alone = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    for (account, address) in [(b, BOB), (c, C), (a, ALICE)] {
        let me = f.member_id(&alone, address).await;
        let line = f.send(account, change(&alone, "remove", &me)).await;
        assert_eq!(line["state"], "delivered", "{address}: {line}");
    }
    let row = f.group_row(a, &alone).await;
    assert!(row["stuck"].is_null(), "{row}");

    let id = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    let bob = f.member_id(&id, BOB).await;
    remove_account(&f.db.conn, b);
    remove_account(&f.db.conn, c);
    let line = f.send(a, change(&id, "remove", &bob)).await;
    assert_eq!(line["copies"]["delivered"], 0, "{line}");
    assert_eq!(line["state"], "delivered", "{line}");
    assert!(f.group_row(a, &id).await["stuck"].is_null());
}

#[tokio::test]
async fn discard_clears_an_addition_nobody_received() {
    let f = Fixture::new().await;
    let [a, b, c, d, _, _] = f.six();
    let id = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    for account in [b, c, d] {
        f.update_quota(account, 1);
    }
    let line = f.send(a, change(&id, "add", &json!(D))).await;
    assert_eq!(line["state"], "failed", "{line}");
    assert!(f.group_row(a, &id).await["stuck"].is_object());
    assert_eq!(f.discard_group(&id, &line).await, "delivered");
    assert!(f.group_row(a, &id).await["stuck"].is_null());
    assert_eq!(f.history(a, &id).await[1]["state"], "delivered");
}

#[tokio::test]
async fn only_one_lookup_takes_the_last_slot() {
    use crate::jmap::types::JmapMethodError;
    let f = Fixture::new().await;
    f.six();
    let lookup = || f.chat_call(f.alice, "Chat/lookup", json!({"to":[BOB,C]}));
    for _ in 0..29 {
        lookup().await.unwrap();
    }
    let (first, second) = tokio::join!(lookup(), lookup());
    assert_ne!(first.is_ok(), second.is_ok());
    let error = first.err().or_else(|| second.err()).unwrap();
    assert_eq!(
        error.downcast_ref::<JmapMethodError>().unwrap().error_type,
        "rateLimit"
    );
}

#[tokio::test]
async fn whole_quota_drops_only_the_oversized_copy() {
    let f = Fixture::new().await;
    let [a, b, c, _, _, _] = f.six();
    let id = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    f.update_quota(b, 1);
    let sent = f.send(a, say(&id, "too big")).await;
    assert_eq!(sent["copies"]["missing"][0]["state"], "dropped");
    assert_eq!(f.history(b, &id).await.len(), 1);
    assert_eq!(f.history(c, &id).await.len(), 2);
}

#[tokio::test]
async fn repeated_line_shares_one_policy_retry() {
    use std::sync::atomic::Ordering::Relaxed;
    let f = Fixture::new().await;
    f.six();
    let id = f.send(f.alice, first(&[BOB, C])).await["chatId"].clone();
    let q = &f.store.groups;
    let (wait, go) = q.pause_at("before_audience", f.alice);
    let outage = async {
        wait.await.unwrap();
        q.fail_policy.store(true, Relaxed);
        go.send(()).unwrap();
    };
    let add = change(&id, "add", &json!(D));
    let (line, ()) = tokio::join!(f.send(f.alice, add.clone()), outage);
    assert_eq!(line["state"], "waiting");
    for _ in 0..50 {
        assert_eq!(f.send(f.alice, add.clone()).await, line);
    }
    assert_eq!(q.timers.load(Relaxed), 1);
    q.fail_policy.store(false, Relaxed);
    tokio::time::timeout(Duration::from_secs(15), async {
        while f.history(f.bob, &id).await.len() != 2 || q.timers.load(Relaxed) != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn duplicate_add_preserves_waiting_copy() {
    let f = Fixture::new().await;
    f.six();
    let id = filled(&f).await;
    let line = say(&id, "waiting");
    assert_eq!(f.send(f.alice, line.clone()).await["state"], "waiting");
    for add in [json!([BOB]), json!([D, BOB])] {
        let mut args = say(&id, "");
        args["add"] = add;
        assert_eq!(
            f.refuse(f.alice, args).await["description"],
            Refusal::InvalidGroup.to_string()
        );
    }
    let row = f.group_row(f.alice, &id).await;
    assert_eq!(row["members"].as_array().unwrap().len(), 3);
    assert_eq!(f.history(f.bob, &id).await.len(), 1);
    f.update_quota(f.bob, 0);
    assert_eq!(f.send(f.alice, line).await["state"], "delivered");
    assert_eq!(f.history(f.bob, &id).await[1]["text"], "waiting");
}

#[tokio::test]
async fn concurrent_add_has_one_replayable_winner() {
    let f = Fixture::new().await;
    f.six();
    let id = f.send(f.alice, first(&[BOB, C])).await["chatId"].clone();
    let (wait, go) = f.store.groups.pause_at("before_audience", f.alice);
    let winner = change(&id, "add", &json!(D));
    let race = async {
        wait.await.unwrap();
        let sent = f.send(f.bob, winner.clone()).await;
        go.send(()).unwrap();
        sent
    };
    let (lost, won) = tokio::join!(f.send(f.alice, change(&id, "add", &json!(D))), race);
    assert_eq!(lost["state"], "failed");
    assert_eq!(lost["reason"], Refusal::InvalidGroup.to_string());
    assert_eq!(won["state"], "delivered");
    assert_eq!(f.send(f.bob, winner).await, won);
}

#[tokio::test]
async fn delete_before_audience_stops_add_and_remove() {
    let f = Fixture::new().await;
    f.six();
    let id = f.send(f.alice, first(&[BOB, C])).await["chatId"].clone();
    let members = f.group_row(f.alice, &id).await["members"].clone();
    let bob = f.member_id(&id, BOB).await;
    for args in [change(&id, "add", &json!(D)), change(&id, "remove", &bob)] {
        let before = f.store_items(f.alice);
        let (wait, go) = f.store.groups.pause_at("before_audience", f.alice);
        let delete = async {
            wait.await.unwrap();
            let pending = f
                .store_items(f.alice)
                .into_iter()
                .find(|item| !before.contains(item))
                .unwrap();
            f.store.delete_email(f.alice, pending).unwrap();
            go.send(()).unwrap();
        };
        let (line, ()) = tokio::join!(f.send(f.alice, args), delete);
        assert_eq!(f.group_row(f.alice, &id).await["members"], members);
        assert_eq!(line["state"], "failed");
        assert_eq!(
            line["reason"],
            "The line was deleted before the change was made."
        );
        assert_eq!(line["copies"]["of"], 0);
    }
}

#[tokio::test]
async fn delete_after_list_replays_revision_without_delivery() {
    let mut f = Fixture::new().await;
    let root = f.root.path().to_owned();
    let [a, b, c, d, _, _] = f.six();
    let id = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    let args = change(&id, "add", &json!(D));
    let before = f.store_items(a);
    let open = |name: &str| {
        Arc::new(SqliteMailStore::new(
            Arc::new(SqliteCasMds::open(root.join(name)).unwrap()),
            "example.com",
        ))
    };
    f.store = open("other");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "jmap::chat::tests::small_groups::kill_child"])
        .env("MAILD_TEST_ROOT", &root)
        .env("MAILD_TEST_STOP", "list")
        .env("MAILD_TEST_REQUEST", args.to_string())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !root.join("paused").exists() {
        if child.try_wait().unwrap().is_some() || start.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("missed list commit");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    f.store = open("mds");
    let pending = f
        .store_items(a)
        .into_iter()
        .find(|item| !before.contains(item))
        .unwrap();
    f.store.delete_email(a, pending).unwrap();
    reopen(&mut f, &root).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (waiting, replayed) = f
                .store
                .read_chat(a, |db| {
                    Ok(db
                        .query_row(
                            "SELECT state='waiting',
                             revision IS 2 AND reason IS NULL AND copies IS 3 AND
                             (SELECT count(*) FROM mail_chat_copies
                              WHERE seq=2 AND state='dropped')=3
                             FROM mail_chat_lines JOIN mail_chat_line_info USING(chat_id,seq)
                             WHERE seq=2",
                            [],
                            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?)),
                        )
                        .unwrap())
                })
                .unwrap();
            if !waiting {
                assert!(replayed);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let row = f.group_row(a, &id).await;
    assert_eq!(row["members"].as_array().unwrap().len(), 4);
    assert_eq!(f.discard_group(&id, &args).await, "delivered");
    for account in [b, c, d] {
        assert_eq!(f.store_items(account).len(), usize::from(account != d));
    }
}
