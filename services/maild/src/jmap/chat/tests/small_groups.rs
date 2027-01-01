// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use std::time::Instant;

const C: &str = "carol@example.com";
const D: &str = "dan@example.com";
const E: &str = "eva@example.com";
const F: &str = "fred@example.com";
const G: &str = "gus@example.com";

#[tokio::test]
async fn contacts_only_rechecks_pairs_and_the_whole_group_on_each_line() {
    let f = Fixture::new().await;
    create_account(&f.db, C);
    create_account(&f.db, D);
    let sql = |query: &str| f.db.conn.lock().unwrap().execute_batch(query).unwrap();
    sql(
        r#"UPDATE accounts SET allowed_recipients='"contacts"' WHERE email='alice@example.com';
        INSERT INTO addressbooks(id,account_id,name) SELECT 'a',id,'Work' FROM accounts WHERE email='alice@example.com';"#,
    );
    assert_eq!(
        f.refuse(f.alice, start(BOB, "no")).await["type"],
        "forbiddenToSend"
    );
    sql(
        r#"INSERT INTO contacts(id,account_id,addressbook_id,uid,data)
        SELECT 'b',account_id,id,'b','{"emails":{"a":{"address":"BOB@example.com"}}}' FROM addressbooks WHERE id='a';"#,
    );
    let pair = f.send(f.alice, start(BOB, "hello")).await["chatId"].clone();
    for address in [D, C] {
        assert_eq!(
            f.refuse(f.alice, start(address, "no")).await,
            json!({
                "type":"forbiddenToSend",
                "description":format!("Chat is unavailable for this recipient. Write an email instead. Ask a person to add {address} in Contacts."),
                "missingContacts":[address]
            })
        );
    }
    assert_eq!(
        f.refuse(f.alice, first(&[D, BOB, C])).await,
        json!({
            "type":"forbiddenToSend",
            "description":"Chat is unavailable for this recipient. Write an email instead. Ask a person to add dan@example.com, carol@example.com in Contacts.",
            "missingContacts":[D,C]
        })
    );
    sql(
        r#"INSERT INTO contacts(id,account_id,addressbook_id,uid,data)
        SELECT 'c',account_id,id,'c','{"emails":{"a":{"address":"carol@example.com"}}}' FROM addressbooks WHERE id='a';"#,
    );
    let group = f.send(f.alice, first(&[BOB, C])).await["chatId"].clone();
    f.send(f.alice, say(&group, "again")).await;
    // Another member's contacts must never appear in the sender's refusal.
    sql(r#"UPDATE accounts SET allowed_recipients='"contacts"' WHERE email='bob@example.com'"#);
    let denied = f.refuse(f.alice, first(&[BOB, C])).await;
    assert_eq!(denied["type"], "forbiddenToSend");
    assert!(denied.get("missingContacts").is_none());
    sql("UPDATE accounts SET allowed_recipients=NULL WHERE email='bob@example.com'");
    sql("DELETE FROM contacts WHERE id='b'");
    for id in [&pair, &group] {
        let error = f.refuse(f.alice, say(id, "removed")).await;
        assert_eq!(error["type"], "forbiddenToSend");
        assert_eq!(error["missingContacts"], json!([BOB]));
        assert!(error["description"].as_str().unwrap().contains("Contacts"));
    }
    assert_eq!(f.history(f.carol(), &group).await.len(), 2);
    sql("DROP TABLE contact_emails");
    for id in [&pair, &group] {
        assert_eq!(
            f.refuse(f.alice, say(id, "broken")).await["type"],
            "serverFail"
        );
    }
    let listed = f
        .chat_call(f.alice, "Chat/get", json!({"ids":[pair]}))
        .await
        .unwrap();
    assert_eq!(listed["list"][0]["peer"]["available"], false, "{listed}");
}

fn first(to: &[&str]) -> Value {
    json!({"to":to,"lineId":Uuid::new_v4(),"text":"first"})
}
fn say(id: &Value, text: &str) -> Value {
    json!({"id":id,"lineId":Uuid::new_v4(),"text":text})
}
fn change(id: &Value, kind: &str, target: &Value) -> Value {
    json!({"id":id,"lineId":Uuid::new_v4(),"text":"",(kind):[target]})
}

impl Fixture {
    fn six(&self) -> [i32; 6] {
        [
            self.alice,
            self.bob,
            create_account(&self.db, C),
            create_account(&self.db, D),
            create_account(&self.db, E),
            create_account(&self.db, F),
        ]
    }
    fn carol(&self) -> i32 {
        let db = self.db.conn.lock().unwrap();
        db.query_row("SELECT id FROM accounts WHERE email=?1", [C], |r| r.get(0))
            .unwrap()
    }
    async fn group_row(&self, a: i32, id: &Value) -> Value {
        self.chat_call(a, "Chat/get", json!({"ids":[id]}))
            .await
            .unwrap()["list"][0]
            .clone()
    }
    async fn history(&self, a: i32, id: &Value) -> Vec<Value> {
        let mut all = vec![];
        let mut after = 0;
        loop {
            let page = self
                .chat_call(
                    a,
                    "Chat/lines",
                    json!({"chatId":id,"after":after,"limit":200}),
                )
                .await
                .unwrap();
            for line in page["lines"].as_array().unwrap() {
                after = line["seq"].as_i64().unwrap();
                all.push(line.clone())
            }
            if page["more"] != true {
                return all;
            }
        }
    }
    async fn member_id(&self, id: &Value, address: &str) -> Value {
        self.group_row(self.alice, id).await["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["email"] == address)
            .unwrap()["id"]
            .clone()
    }
    fn clear_rate(&self) {
        self.db
            .conn
            .lock()
            .unwrap()
            .execute("DELETE FROM mail_chat_rate", [])
            .unwrap();
    }
    async fn discard_group(&self, id: &Value, line: &Value) -> Value {
        let key = id.as_str().unwrap();
        self.chat_call(
            self.alice,
            "Chat/set",
            json!({"update":{(key):{"discard":line["lineId"]}}}),
        )
        .await
        .unwrap()["updated"][key]["discard"]
            .clone()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_refusal_hints_only_when_the_requester_is_in_the_failing_pair() {
    let f = Fixture::new().await;
    let [a, b, c, _, _, _] = f.six();
    let id = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    f.set_chat(c, false);
    let other = f.refuse(b, change(&id, "add", &json!(D))).await;
    assert_eq!(other["type"], "forbiddenToSend");
    assert!(other["reason"].is_null());
    let own = f.refuse(a, change(&id, "add", &json!(D))).await;
    assert_eq!(own["reason"]["code"], "chatDisabled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn six_writers_in_order() {
    let f = Arc::new(Fixture::new().await);
    let accounts = f.six();
    let id = f.send(f.alice, first(&[BOB, C, D, E, F])).await["chatId"].clone();
    let mut writers = tokio::task::JoinSet::new();
    for a in accounts {
        let (f, id) = (f.clone(), id.clone());
        writers.spawn(async move {
            for n in 0..50 {
                f.send(a, say(&id, &format!("{a}/{n}"))).await;
            }
        });
    }
    while let Some(done) = writers.join_next().await {
        done.unwrap()
    }
    for a in accounts {
        let lines = f.history(a, &id).await;
        assert_eq!(lines.len(), 301);
        for b in accounts {
            let prefix = format!("{b}/");
            let found: Vec<_> = lines
                .iter()
                .filter_map(|l| l["text"].as_str().unwrap().strip_prefix(&prefix))
                .collect();
            assert_eq!(found, (0..50).map(|n| n.to_string()).collect::<Vec<_>>());
        }
    }
}

#[tokio::test]
async fn four_forms_retry_after_leave_and_delete() {
    let f = Fixture::new().await;
    f.six();
    let start = first(&[BOB, C]);
    let sent = f.send(f.alice, start.clone()).await;
    let id = &sent["chatId"];
    let mut linked = first(&[BOB]);
    linked["parentId"] = id.clone();
    let child = f.send(f.alice, linked.clone()).await;
    assert_eq!(f.group_row(f.bob, &child["chatId"]).await["parentId"], *id);
    let add = change(id, "add", &json!(D));
    f.send(f.alice, add.clone()).await;
    let leave = change(id, "remove", &f.member_id(id, ALICE).await);
    f.send(f.alice, leave.clone()).await;
    assert_eq!(f.group_row(f.alice, id).await["left"], true);
    f.store.delete_email(f.alice, item(&sent["id"])).unwrap();
    for mut args in [start, linked, add, leave] {
        let again = f.send(f.alice, args.clone()).await;
        assert_eq!(again["lineId"], args["lineId"]);
        args["text"] = json!("changed");
        assert_eq!(f.refuse(f.alice, args).await["type"], "invalidProperties");
    }
    assert_eq!(f.history(f.bob, id).await.len(), 3);
}

#[tokio::test]
async fn outsider_and_colliding_ids() {
    let f = Fixture::new().await;
    let [a, b, c, d, _, _] = f.six();
    let start = first(&[BOB, C]);
    let id = f.send(a, start.clone()).await["chatId"].clone();
    let mut other = say(&id, "other");
    other["lineId"] = start["lineId"].clone();
    f.send(b, other).await;
    let lines = f.history(c, &id).await;
    assert_ne!(lines[0]["lineId"], lines[1]["lineId"]);
    let unknown = json!(Uuid::new_v4());
    let mut failures = Vec::new();
    for key in [&id, &unknown] {
        assert!(f.group_row(d, key).await.is_null());
        assert!(
            f.chat_call(d, "Chat/lines", json!({"chatId":key}))
                .await
                .is_err()
        );
        let set = f
            .chat_call(
                d,
                "Chat/set",
                json!({"update":{(key.as_str().unwrap()):{"muted":true}}}),
            )
            .await
            .unwrap();
        assert_eq!(set["notUpdated"][key.as_str().unwrap()]["type"], "notFound");
        failures.push(f.refuse(d, say(key, "outside")).await);
        failures.push(f.refuse(d, change(key, "add", &json!(D))).await);
        let mut linked = first(&[BOB]);
        linked["parentId"] = key.clone();
        failures.push(f.refuse(d, linked).await);
    }
    assert_eq!(failures[..3], failures[3..]);
    let lookup = json!({"lineId":start["lineId"],"to":[BOB,C],"topic":""});
    assert!(f.chat_call(d, "Chat/lookup", lookup.clone()).await.unwrap()["chatId"].is_null());
    assert_eq!(
        f.chat_call(a, "Chat/lookup", lookup).await.unwrap()["chatId"],
        id
    );
    assert_eq!(
        email::query(&f.db, &f.store, d, json!({(PROPERTY):{"show":"chats"}}))
            .await
            .unwrap()["total"],
        0
    );
    f.send(a, change(&id, "remove", &f.member_id(&id, BOB).await))
        .await;
    assert!(
        f.refuse(b, say(&id, "outside")).await["description"]
            .as_str()
            .unwrap()
            .contains("left")
    );
}

#[tokio::test]
async fn last_seat_and_mutual_removal() {
    async fn won(f: &Fixture, account: i32, response: &Value) -> bool {
        let sent = &response["created"]["line"];
        if sent.is_null() {
            assert!(response["notCreated"]["line"].is_object(), "{response}");
            return false;
        }
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let history = f.history(account, &sent["chatId"]).await;
                let line = history.iter().find(|l| l["seq"] == sent["seq"]).unwrap();
                match line["state"].as_str() {
                    Some("delivered") => return true,
                    Some("failed") => return false,
                    Some("waiting") => tokio::time::sleep(Duration::from_millis(10)).await,
                    _ => panic!("{line}"),
                }
            }
        })
        .await
        .unwrap()
    }

    let f = Fixture::new().await;
    f.six();
    create_account(&f.db, G);
    let id = f.send(f.alice, first(&[BOB, C, D, E])).await["chatId"].clone();
    let race = |account, args| f.request(account, json!({(PROPERTY):args}));
    let (x, y) = tokio::join!(
        race(f.alice, change(&id, "add", &json!(F))),
        race(f.bob, change(&id, "add", &json!(G)))
    );
    let (left, right) = tokio::join!(won(&f, f.alice, &x), won(&f, f.bob, &y));
    assert_ne!(left, right, "{x} {y}");
    let a = f.member_id(&id, ALICE).await;
    let b = f.member_id(&id, BOB).await;
    let (x, y) = tokio::join!(
        race(f.alice, change(&id, "remove", &b)),
        race(f.bob, change(&id, "remove", &a))
    );
    let (left, right) = tokio::join!(won(&f, f.alice, &x), won(&f, f.bob, &y));
    assert_ne!(left, right, "{x} {y}");
    assert_eq!(
        f.group_row(3, &id).await["members"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
}

#[tokio::test]
async fn removed_address_has_no_seat() {
    let f = Fixture::new().await;
    f.six();
    let id = f.send(f.alice, first(&[BOB, C, D, E, F])).await["chatId"].clone();
    let old = f.member_id(&id, BOB).await;
    f.db.conn
        .lock()
        .unwrap()
        .execute("DELETE FROM accounts WHERE id=?1", [f.bob])
        .unwrap();
    let new = create_account(&f.db, BOB);
    f.refuse(new, say(&id, "no")).await;
    f.send(f.alice, change(&id, "add", &json!(BOB))).await;
    assert_ne!(old, f.member_id(&id, BOB).await);
    assert_eq!(f.history(new, &id).await.len(), 1);
}

#[tokio::test]
async fn rejoin_drops_old_and_intervening_lines() {
    let f = Fixture::new().await;
    let [a, b, _, d, _, _] = f.six();
    let id = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    f.update_quota(b, 1500);
    let pending = say(&id, &"x".repeat(600));
    f.send(a, pending.clone()).await;
    f.send(a, change(&id, "remove", &f.member_id(&id, BOB).await))
        .await;
    f.send(a, say(&id, "between")).await;
    f.send(a, change(&id, "add", &json!(D))).await;
    f.send(a, change(&id, "add", &json!(BOB))).await;
    f.update_quota(b, 0);
    f.send(a, pending).await;
    for account in [b, d] {
        let history = f.history(account, &id).await;
        assert!(
            history
                .iter()
                .all(|l| l["text"] != "between" && l["text"].as_str().unwrap().len() < 100)
        );
        assert_eq!(history.last().unwrap()["event"]["add"][0]["email"], BOB);
    }
}

async fn reopen(f: &mut Fixture, root: &std::path::Path) {
    f.db = Db::connect(
        root.join("mail.db").to_str().unwrap(),
        root.join("blobs").to_str().unwrap(),
    )
    .await
    .unwrap();
    f.db.migrate().await.unwrap();
    f.store = Arc::new(SqliteMailStore::new(
        Arc::new(SqliteCasMds::open(root.join("mds")).unwrap()),
        "example.com",
    ));
    f.store.set_push_sender(f.push.clone());
    let pending = f.store.upgrade_chats().unwrap();
    resume(&f.db, &f.store, &f.domains, pending);
}

#[tokio::test]
async fn kill_child() {
    let Ok(path) = std::env::var("MAILD_TEST_ROOT") else {
        return;
    };
    let mut f = Fixture::new().await;
    reopen(&mut f, std::path::Path::new(&path)).await;
    let args = serde_json::from_str(&std::env::var("MAILD_TEST_REQUEST").unwrap()).unwrap();
    f.send(f.alice, args).await;
    tokio::time::sleep(Duration::from_secs(30)).await;
    panic!("checkpoint not reached")
}

#[tokio::test]
async fn kill_at_every_commit() {
    for form in ["start", "linked", "add", "remove"] {
        for point in ["checked", "filed", "list", "copies", "receipt", "settled"] {
            let mut f = Fixture::new().await;
            let root = f.root.path().to_owned();
            let [a, b, c, d, _, _] = f.six();
            let mut before = [0usize; 4];
            let mut receives = [1, 1, 1, 0];
            let mut args = first(&[BOB, C]);
            if form != "start" {
                let id = f.send(a, args.clone()).await["chatId"].clone();
                before = [1, 1, 1, 0];
                args = match form {
                    "add" => {
                        receives[3] = 1;
                        change(&id, "add", &json!(D))
                    }
                    "remove" => change(&id, "remove", &f.member_id(&id, BOB).await),
                    _ => {
                        receives[2] = 0;
                        let mut child = first(&[BOB]);
                        child["parentId"] = id;
                        child
                    }
                };
            }
            f.store = Arc::new(SqliteMailStore::new(
                Arc::new(SqliteCasMds::open(root.join("other")).unwrap()),
                "example.com",
            ));
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "jmap::chat::tests::small_groups::kill_child",
                    "--nocapture",
                ])
                .env("MAILD_TEST_ROOT", &root)
                .env("MAILD_TEST_STOP", point)
                .env("MAILD_TEST_REQUEST", args.to_string())
                .spawn()
                .unwrap();
            let start = Instant::now();
            while !root.join("paused").exists() {
                if child.try_wait().unwrap().is_some() || start.elapsed() > Duration::from_secs(15)
                {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("missed {point}")
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            child.kill().unwrap();
            assert!(!child.wait().unwrap().success());
            reopen(&mut f, &root).await;
            if point == "checked" {
                assert_eq!(f.store_items(f.alice).len(), before[0]);
            } else {
                tokio::time::timeout(Duration::from_secs(10),async{
                loop{
                    let ready=f.store.read_chat(f.alice,|db|Ok(db.query_row(
                        "SELECT count(*) FROM mail_chat_lines WHERE state='delivered'",[],|r|r.get::<_,i32>(0)).unwrap())).unwrap();
                    if ready==before[0] as i32+1{break}
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
                for (i, user) in [a, b, c, d].into_iter().enumerate() {
                    assert_eq!(
                        f.store_items(user).len(),
                        before[i] + receives[i],
                        "{form} {point}"
                    )
                }
            }
            f.send(f.alice, args.clone()).await;
            let mut changed = args;
            changed["text"] = json!("changed");
            f.refuse(f.alice, changed).await;
            assert_eq!(
                f.db.conn
                    .lock()
                    .unwrap()
                    .query_row("SELECT count(*) FROM chat_group_changes", [], |r| r
                        .get::<_, i32>(0))
                    .unwrap(),
                before[0] as i32 + 1
            );
            for (i, user) in [a, b, c, d].into_iter().enumerate() {
                assert_eq!(
                    f.store_items(user).len(),
                    before[i] + receives[i],
                    "{form} {point}"
                )
            }
        }
    }
}

#[tokio::test]
async fn idle_has_no_timer_or_reads() {
    use std::sync::atomic::Ordering::Relaxed;
    let f = Fixture::new().await;
    create_account(&f.db, C);
    let sent = f.send(f.alice, first(&[BOB, C])).await;
    assert_eq!(sent["state"], "delivered");
    let q = &f.store.groups;
    let reads = q.passes.load(Relaxed);
    assert!(reads >= 2);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(q.passes.load(Relaxed), reads);
    assert_eq!(q.timers.load(Relaxed), 0);
}

async fn filled(f: &Fixture) -> Value {
    let mut args = first(&[BOB, C]);
    args["text"] = json!("z".repeat(12000));
    let id = f.send(f.alice, args).await["chatId"].clone();
    f.update_quota(f.bob, 12000);
    id
}

#[tokio::test]
async fn full_member_drains_in_order_and_caps_waiters() {
    let f = Fixture::new().await;
    let c = create_account(&f.db, C);
    let id = filled(&f).await;
    let large = say(&id, &"L".repeat(5000));
    assert_eq!(f.send(f.alice, large.clone()).await["state"], "waiting");
    for n in 1..=500 {
        if n % 50 == 0 {
            f.clear_rate()
        }
        f.send(f.alice, say(&id, &n.to_string())).await;
    }
    let history = f.history(f.alice, &id).await;
    assert_eq!(history[501]["copies"]["missing"][0]["state"], "dropped");
    assert_eq!(history[500]["copies"]["missing"][0]["state"], "waiting");
    assert_eq!(f.history(c, &id).await.len(), 502);
    assert_eq!(f.history(f.bob, &id).await.len(), 1);
    f.update_quota(f.bob, 0);
    f.send(f.alice, large).await;
    tokio::time::timeout(Duration::from_secs(90), async {
        while f.group_row(f.bob, &id).await["lastSeq"] != 501 {
            tokio::time::sleep(Duration::from_millis(100)).await
        }
    })
    .await
    .unwrap();
    let history = f.history(f.bob, &id).await;
    assert_eq!(history[1]["text"], "L".repeat(5000));
    for n in 1..500 {
        assert_eq!(history[n + 1]["text"], n.to_string())
    }
}

#[tokio::test]
async fn trash_delete_discard_and_progress() {
    let f = Fixture::new().await;
    let c = create_account(&f.db, C);
    let id = filled(&f).await;
    let send = |text: &str| f.send(f.alice, say(&id, text));
    let trash = send("trash").await;
    let key = id.as_str().unwrap();
    f.chat_call(f.alice, "Chat/set", json!({"update":{(key):{"trashTo":2}}}))
        .await
        .unwrap();
    let gone = send("gone").await;
    f.store.delete_email(f.alice, item(&gone["id"])).unwrap();
    let partial = send("partial").await;
    assert_eq!(f.discard_group(&id, &partial).await, "delivered");
    f.update_quota(c, 12000);
    let none = send("none").await;
    assert_eq!(f.discard_group(&id, &none).await, "discarded");
    for a in [f.bob, c] {
        f.update_quota(a, 0)
    }
    send("end").await;
    let history = f.history(f.bob, &id).await;
    assert_eq!(history.len(), 3);
    assert_eq!(history[1]["text"], "trash");
    assert_eq!(trash["state"], "waiting");
}

mod fixes;
mod recovery;
mod retries;
mod timing;
mod views;

#[tokio::test]
async fn random_six_mailboxes() {
    let mut f = Fixture::new().await;
    let mut ids = f.six();
    let emails = [ALICE, BOB, C, D, E, F];
    let mut active = [true; 6];
    let mut seed = rand::random::<u64>();
    println!("group seed={seed}");
    let mut draw = |limit: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) as usize % limit
    };
    let mut start = first(&emails[1..]);
    let initial = "x".repeat(8000);
    start["text"] = json!(initial);
    let id = f.send(ids[0], start).await["chatId"].clone();
    let mut expected = vec![vec![initial.clone()]; 6];
    for n in 1..=320 {
        if n % 30 == 0 {
            f.clear_rate()
        }
        let text = format!("step {n}");
        let target = 1 + draw(5);
        let writers: Vec<_> = (0..6).filter(|&i| active[i]).collect();
        let sender = writers[draw(writers.len())];
        let mut recipients = active;
        let mut args = match draw(12) {
            0 if active[target] && writers.len() > 2 => {
                let key = f.member_id(&id, emails[target]).await;
                active[target] = false;
                change(&id, "remove", &key)
            }
            1 if !active[target] => {
                active[target] = true;
                recipients[target] = true;
                change(&id, "add", &json!(emails[target]))
            }
            2 if active[target] && writers.len() > 2 => {
                let key = f.member_id(&id, emails[target]).await;
                let mut args = change(&id, "remove", &key);
                args["text"] = json!(text);
                f.send(ids[target], args).await;
                for i in 0..6 {
                    if active[i] {
                        expected[i].push(text.clone())
                    }
                }
                active[target] = false;
                continue;
            }
            3 if expected[target].len() > 1 => {
                let history = f.history(ids[target], &id).await;
                let index = 1 + draw(history.len() - 1);
                f.store
                    .delete_email(ids[target], item(&history[index]["id"]))
                    .unwrap();
                expected[target].remove(index);
                continue;
            }
            4 if active[target]
                && sender != target
                && expected[target].first() == Some(&initial) =>
            {
                f.update_quota(ids[target], 5000);
                let line = f.send(ids[sender], say(&id, &text)).await;
                assert_eq!(line["state"], "waiting");
                if sender == 0 && writers.len() > 2 {
                    assert_eq!(f.discard_group(&id, &line).await, "delivered");
                    recipients[target] = false;
                } else {
                    f.update_quota(ids[target], 0);
                    f.send(
                        ids[sender],
                        json!({"id":id,"lineId":line["lineId"],"text":text}),
                    )
                    .await;
                }
                f.update_quota(ids[target], 0);
                for i in 0..6 {
                    if recipients[i] {
                        expected[i].push(text.clone())
                    }
                }
                continue;
            }
            5 if n % 3 == 0 => {
                let root = f.root.path().to_owned();
                reopen(&mut f, &root).await;
                continue;
            }
            6 if writers.len() > 2 && target == 5 => {
                f.db.conn
                    .lock()
                    .unwrap()
                    .execute("DELETE FROM accounts WHERE id=?1", [ids[target]])
                    .unwrap();
                ids[target] = create_account(&f.db, emails[target]);
                active[target] = false;
                expected[target].clear();
                recipients[target] = false;
                f.send(ids[0], say(&id, &text)).await;
                for i in 0..6 {
                    if recipients[i] {
                        expected[i].push(text.clone())
                    }
                }
                continue;
            }
            _ => say(&id, &text),
        };
        args["text"] = json!(text);
        f.send(ids[sender], args).await;
        for i in 0..6 {
            if recipients[i] {
                expected[i].push(text.clone())
            }
        }
    }
    for i in 0..6 {
        let row = f.group_row(ids[i], &id).await;
        if expected[i].is_empty() {
            assert!(row.is_null());
            continue;
        }
        assert_eq!(row["left"], !active[i]);
        if active[i] {
            let members = row["members"].as_array().unwrap();
            for j in 0..6 {
                assert_eq!(members.iter().any(|p| p["email"] == emails[j]), active[j])
            }
        }
        let actual = f.history(ids[i], &id).await;
        assert_eq!(
            actual
                .iter()
                .map(|l| l["text"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected[i],
            "account {i}"
        );
    }
}
