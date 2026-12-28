// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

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
