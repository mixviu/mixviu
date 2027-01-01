// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use std::sync::atomic::Ordering::Relaxed;

#[tokio::test]
async fn chat_off_group_member_keeps_history_and_waiting_copies_stop() {
    let f = Fixture::new().await;
    let [a, b, _, _, _, _] = f.six();
    let id = f.send(a, first(&[BOB, C])).await["chatId"].clone();
    let before = f.history(b, &id).await;
    f.db.conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET password='!' WHERE id=?1", [b])
        .unwrap();
    assert_eq!(f.send(a, say(&id, "waiting")).await["state"], "waiting");
    f.set_chat(b, false);
    f.db.conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET password='unused' WHERE id=?1", [b])
        .unwrap();
    let members = f.group_row(a, &id).await["members"].clone();
    let bob = members
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["email"] == BOB)
        .unwrap();
    assert_eq!(bob["available"], false);
    assert_eq!(
        f.refuse(b, say(&id, "can't answer")).await["type"],
        "forbiddenToSend"
    );
    let stopped = f.send(a, say(&id, "off")).await;
    let expected = json!([{"email":BOB,"state":"dropped","reason":chat_disabled_reason()}]);
    assert_eq!(stopped["copies"]["missing"], expected);
    assert_eq!(f.history(a, &id).await[1]["copies"]["missing"], expected);
    assert_eq!(f.history(b, &id).await, before);
    f.set_chat(b, true);
    f.send(a, say(&id, "back on")).await;
    let after = f.history(b, &id).await;
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], before[0]);
    assert_eq!(after[1]["text"], "back on");
}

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

async fn until(f: &Fixture, ready: impl Fn() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "passes {} timers {} tasks {}",
            f.store.groups.passes.load(Relaxed),
            f.store.groups.timers.load(Relaxed),
            tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks()
        );
        tokio::task::yield_now().await;
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

async fn backlog() -> (Fixture, Vec<Value>) {
    let f = Fixture::new().await;
    create_account(&f.db, C);
    let parent = filled(&f).await;
    tokio::time::pause();
    let mut chats = Vec::new();
    for n in 0..200 {
        if n % 25 == 0 {
            f.clear_rate();
        }
        let mut first = first(&[BOB]);
        first["parentId"] = parent.clone();
        let line = f.send(f.alice, first).await;
        assert_eq!(line["state"], "waiting");
        let id = &line["chatId"];
        let second = f.send(f.alice, say(id, "second")).await;
        assert_eq!(second["state"], "waiting");
        chats.push(id.clone());
    }
    (f, chats)
}

async fn drain_backlog(f: &Fixture, chats: &[Value]) {
    let q = &f.store.groups;
    let metrics = tokio::runtime::Handle::current().metrics();
    assert_eq!(q.timers.load(Relaxed), 1);
    assert_eq!(metrics.num_alive_tasks(), 1);
    f.update_quota(f.bob, 0);
    tokio::time::sleep(Duration::from_secs(300)).await;
    until(f, || metrics.num_alive_tasks() == 0).await;
    assert_eq!(q.timers.load(Relaxed), 0);
    let reads = q.passes.load(Relaxed);
    tokio::time::advance(Duration::from_secs(600)).await;
    assert_eq!(q.passes.load(Relaxed), reads);
    for id in chats {
        let lines = f.history(f.bob, id).await;
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["text"], "first");
        assert_eq!(lines[1]["text"], "second");
    }
}

#[tokio::test]
async fn two_hundred_routes_share_one_timer() {
    let (f, chats) = backlog().await;
    let q = &f.store.groups;
    let metrics = tokio::runtime::Handle::current().metrics();
    let ten_minutes = tokio::time::Instant::now() + Duration::from_secs(600);
    assert_eq!(q.timers.load(Relaxed), 200);
    for delay in [1, 2, 4, 8, 16, 32, 64, 128, 256] {
        let reads = q.passes.load(Relaxed);
        tokio::time::sleep(Duration::from_secs(delay)).await;
        until(&f, || {
            let timers = q.timers.load(Relaxed);
            q.passes.load(Relaxed) == reads + 200
                && (timers == 200 || (delay == 256 && timers == 1))
                && metrics.num_alive_tasks() == timers
        })
        .await;
    }
    tokio::time::sleep_until(ten_minutes).await;
    drain_backlog(&f, &chats).await;
}

#[test]
fn two_hundred_routes_restart_in_one_sweep() {
    let (mut f, chats) = runtime().block_on(backlog());
    runtime().block_on(async {
        tokio::time::pause();
        let root = f.root.path().to_owned();
        reopen(&mut f, &root).await;
        let q = &f.store.groups;
        for pass in 1..=3 {
            if pass > 1 {
                tokio::time::sleep(Duration::from_secs(300)).await;
            }
            until(&f, || {
                q.passes.load(Relaxed) == pass * 200 && q.timers.load(Relaxed) > 0
            })
            .await;
            assert_eq!(q.timers.load(Relaxed), 1);
        }
        drain_backlog(&f, &chats).await;
    });
}

async fn failed_add(f: &Fixture, id: &Value, address: &str) -> Value {
    let q = &f.store.groups;
    let (reached, resume) = q.pause_at("before_audience", f.alice);
    let request = change(id, "add", &json!(address));
    let (line, ()) = tokio::join!(f.send(f.alice, request.clone()), async {
        reached.await.unwrap();
        q.fail_policy.store(true, Relaxed);
        resume.send(()).unwrap();
    });
    assert_eq!(line["state"], "waiting");
    assert_eq!(q.timers.load(Relaxed), 1);
    request
}

#[tokio::test]
async fn successful_wake_resets_the_next_retry_to_one_second() {
    let f = Fixture::new().await;
    f.six();
    let id = f.send(f.alice, first(&[BOB, C])).await["chatId"].clone();
    tokio::time::pause();
    let q = &f.store.groups;
    let first = failed_add(&f, &id, D).await;
    let (reached, resume) = q.pause_at("before_audience", f.alice);
    tokio::time::sleep(Duration::from_secs(1)).await;
    reached.await.unwrap();
    resume.send(()).unwrap();
    assert_eq!(f.send(f.alice, first.clone()).await["state"], "waiting");
    q.fail_policy.store(false, Relaxed);
    assert_eq!(f.send(f.alice, first).await["state"], "delivered");
    assert_eq!(q.timers.load(Relaxed), 0);
    failed_add(&f, &id, E).await;
    q.fail_policy.store(false, Relaxed);
    let reads = q.passes.load(Relaxed);
    tokio::time::advance(Duration::from_millis(999)).await;
    assert_eq!(q.passes.load(Relaxed), reads);
    tokio::time::sleep(Duration::from_millis(1)).await;
    let metrics = tokio::runtime::Handle::current().metrics();
    until(&f, || metrics.num_alive_tasks() == 0).await;
    assert_eq!(q.timers.load(Relaxed), 0);
    assert_eq!(f.history(f.bob, &id).await.len(), 3);
}

async fn both_have(f: &Fixture, id: &Value, lines: usize) {
    let started = Instant::now();
    for account in [f.bob, f.carol()] {
        while f.history(account, id).await.len() != lines {
            assert!(started.elapsed() < Duration::from_secs(5), "{account}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[tokio::test]
async fn sweep_nudges_a_route_that_is_about_to_end() {
    let f = Fixture::new().await;
    f.six();
    let id = f.send(f.alice, first(&[BOB, C])).await["chatId"].clone();
    let q = &f.store.groups;
    // One of the two routes has seen its queue empty, but is still active.
    let (reached, end) = q.pause_at("drained", f.alice);
    f.send(f.alice, say(&id, "one")).await;
    reached.await.unwrap();
    failed_add(&f, &id, D).await;
    q.fail_policy.store(false, Relaxed);
    // The sweep makes the change before its own retry does.
    let pending = vec![(f.alice, id.as_str().unwrap().to_owned())];
    resume(&f.db, &f.store, &f.domains, pending);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(q.timers.load(Relaxed), 0);
    end.send(()).unwrap();
    both_have(&f, &id, 3).await;
}

#[tokio::test]
async fn refused_send_still_carries_an_earlier_change() {
    let f = Fixture::new().await;
    f.six();
    let id = f.send(f.alice, first(&[BOB, C])).await["chatId"].clone();
    failed_add(&f, &id, D).await;
    let q = &f.store.groups;
    q.fail_policy.store(false, Relaxed);
    let refused = f.refuse(f.alice, change(&id, "add", &json!(BOB))).await;
    assert_eq!(refused["description"], Refusal::InvalidGroup.to_string());
    assert_eq!(q.timers.load(Relaxed), 0);
    both_have(&f, &id, 2).await;
}

#[tokio::test]
async fn refused_send_keeps_a_waiting_routes_delay() {
    let f = Fixture::new().await;
    create_account(&f.db, C);
    let mut start = first(&[BOB]);
    start["parentId"] = filled(&f).await;
    tokio::time::pause();
    let q = &f.store.groups;
    let id = f.send(f.alice, start).await["chatId"].clone();
    let reads = q.passes.load(Relaxed);
    let tried = |times| {
        let q = &f.store.groups;
        until(&f, move || {
            q.passes.load(Relaxed) == reads + times && q.timers.load(Relaxed) == 1
        })
    };
    for (times, delay) in [(1, 1), (2, 2)] {
        tokio::time::sleep(Duration::from_secs(delay)).await;
        tried(times).await;
    }
    f.update_quota(f.alice, 1);
    let refused = f.refuse(f.alice, say(&id, "full")).await;
    assert_eq!(refused["type"], "overQuota");
    tried(3).await;
    tokio::time::sleep(Duration::from_millis(3999)).await;
    tried(3).await;
    tokio::time::sleep(Duration::from_millis(1)).await;
    tried(4).await;
}
