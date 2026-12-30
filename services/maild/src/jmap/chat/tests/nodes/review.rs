// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const LINE: &str = "maild.peer.line";
const PERSON: &str = "maild.peer.person";
const HELLO: &str = "maild.peer.hello";
const WITHDRAW: &str = "maild.peer.withdraw";

mod races;

fn say(id: &Value, text: &str) -> Value {
    json!({"id":id,"lineId":Uuid::new_v4(),"text":text})
}

fn key(node: &Node, email: &str) -> Result<String> {
    let key: String = node.db().query_row(
        "SELECT chat_key FROM accounts WHERE email=?1",
        [email],
        |r| r.get(0),
    )?;
    Ok(full_key(&key, email))
}

fn answer(node: &Node, email: &str) -> Result<Option<String>> {
    Ok(node.db().query_row(
        "SELECT last_answer FROM chat_people WHERE address=?1 ORDER BY answered_at DESC LIMIT 1",
        [email],
        |r| r.get(0),
    )?)
}

fn packet(from: &str, email: &str, to: &str) -> Value {
    json!({
        "v":1,"kind":"pair","chat":standing_id(from,to),"to":[to],
        "line":{"id":Uuid::new_v4(),"from":{"key":from,"email":email},"text":"hello",
            "time":0,"topic":""}
    })
}

async fn rule(node: &Node, group: &str) -> Result<()> {
    set_rule(
        node,
        json!({"suffix":"example.com","chat_group":group,"neighbours":[node.other]}),
    )
    .await
}

async fn set_rule(node: &Node, fields: Value) -> Result<()> {
    let headers = [
        ("namespace".into(), "chat_neighbours".into()),
        ("merge".into(), "replace".into()),
    ]
    .into();
    node.client()
        .call_with_headers("maild", "maild.props.set", &headers, &fields.to_string())
        .await?;
    Ok(())
}

async fn refuse(node: &Node, who: &str, line: &Value) -> Result<Value> {
    Ok(node
        .api(who, "Email/set", json!({"create":{"m":{(PROPERTY):line}}}))
        .await?["notCreated"]["m"]
        .clone())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn policy_repairs_without_new_lines() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    for (index, node) in [&a, &b].into_iter().enumerate() {
        rule(node, "different").await?;
        let sent = a.send("a", &say(&id, "waiting for repair")).await?;
        assert_eq!(sent["state"], "waiting");
        assert_eq!(sent["reason"]["code"], "notAllowed");
        assert_eq!(
            answer(&a, B)?.as_deref(),
            if index == 0 { None } else { Some("notAllowed") }
        );
        rule(node, "mesh").await?;
        a.drained().await?;
        assert_eq!(answer(&a, B)?, None);
        assert_eq!(
            b.lines("b", &id).await?[index + 1]["text"],
            "waiting for repair"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn known_peer_lookup_survives_a_nonfinal_reply() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    rule(&b, "different").await?;
    let lookup = a.api("a", "Chat/lookup", json!({"to":B})).await?;
    assert_eq!(lookup, json!({"available":true,"chatId":id}));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn chat_off_is_unavailable_to_a_peer_without_the_local_hint() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    let set_chat = |enabled| {
        b.db().execute(
            "UPDATE accounts SET chat=?1 WHERE email=?2",
            params![enabled, B],
        )
    };
    assert_eq!(set_chat(false)?, 1);
    let lookup = a.api("a", "Chat/lookup", json!({"to":B})).await?;
    let unknown = a
        .api("a", "Chat/lookup", json!({"to":"nobody@beta.example.com"}))
        .await?;
    assert_eq!(lookup, unknown);
    assert_eq!(lookup["available"], false);
    assert_eq!(
        a.api("a", "Chat/people", json!({})).await?["people"],
        json!([])
    );
    let chat = a.api("a", "Chat/get", json!({"ids":[id]})).await?;
    assert_eq!(chat["list"][0]["peer"]["available"], true);
    let refused = say(&id, "off");
    let stopped = a.send("a", &refused).await?;
    assert_eq!(stopped["state"], "failed");
    assert_eq!(stopped["reason"]["code"], "unavailable");
    assert!(stopped["reason"]["hint"].is_null());
    assert_eq!(set_chat(true)?, 1);
    a.send("a", &say(&id, "back on")).await?;
    assert_eq!(answer(&a, B)?, None);
    let lines = b.lines("b", &id).await?;
    assert_eq!(lines.as_array().unwrap().len(), 2);
    assert_eq!(lines[1]["text"], "back on");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn locked_sender_does_not_block_another_sender() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    a.db()
        .execute("UPDATE accounts SET password='!' WHERE email=?1", [A])?;
    let sent = a.send("a", &say(&id, "from locked sender")).await?;
    assert_eq!(sent["state"], "waiting");
    assert_eq!(sent["reason"]["code"], "locked");
    assert_eq!(answer(&a, B)?, None);
    let other = a.send("c", &start(B, "from another sender")).await?;
    assert_eq!(other["state"], "delivered");
    a.db()
        .execute("UPDATE accounts SET password='unused' WHERE email=?1", [A])?;
    a.drained().await?;
    assert_eq!(b.lines("b", &id).await?[1]["text"], "from locked sender");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn gone_chat_id_refusal() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    let line = say(&id, "second");
    b.db().execute("DELETE FROM accounts WHERE email=?1", [B])?;
    let sent = a.send("a", &line).await?;
    assert_eq!(sent["reason"]["code"], "gone");
    let refused = refuse(&a, "a", &say(&id, "third")).await?;
    assert_eq!(refused["reason"], json!({"code":"gone","node":"beta"}));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn first_chat_policy_reason() -> Result<()> {
    let (a, b, _root) = pair().await?;
    for node in [&a, &b] {
        rule(node, "different").await?;
        let lookup = a.api("a", "Chat/lookup", json!({"to":B})).await?;
        let refused = refuse(&a, "a", &start(B, "first")).await?;
        for reply in [lookup, refused] {
            assert_eq!(reply["reason"], json!({"code":"notAllowed","node":"beta"}));
        }
        rule(node, "mesh").await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn neighbour_availability_without_waits() -> Result<()> {
    let (a, _b, _root) = pair().await?;
    a.send("a", &start(B, "first")).await?;
    for (neighbours, available) in [(json!([]), false), (json!(["beta"]), true)] {
        a.neighbours(neighbours).await?;
        let get = a.api("a", "Chat/get", json!({})).await?;
        let lookup = a.api("a", "Chat/lookup", json!({"to":B})).await?;
        assert_eq!(get["list"][0]["peer"]["available"], available);
        assert_eq!(lookup["available"], available);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn bounded_people_and_binding() -> Result<()> {
    let (mut a, b, _root) = pair().await?;
    let addr = "c@alpha.example.com";
    let from = key(&a, addr)?;
    let to = key(&b, B)?;
    a.mail.stop();
    let peer = a.connect("maild").await?;
    let remote = peer.client();
    remote
        .call(
            "maild.beta",
            PERSON,
            json!({
                "v":1,"kind":"pair","address":B,"from":{"key":from,"email":addr}
            }),
        )
        .await?;
    let db = b.db();
    let count = || {
        db.query_row("SELECT count(*) FROM chat_people", [], |r| {
            r.get::<_, i64>(0)
        })
    };
    assert_eq!(count()?, 0);
    db.execute("UPDATE accounts SET quota=1 WHERE email=?1", [B])?;
    let send = packet(&from, addr, &to);
    let dropped = remote.call("maild.beta", LINE, send.clone()).await?;
    assert_eq!(dropped["to"][0]["reason"], "tooLarge");
    assert_eq!(count()?, 0);
    db.execute("UPDATE accounts SET quota=0 WHERE email=?1", [B])?;
    remote.call("maild.beta", LINE, send.clone()).await?;
    assert_eq!(count()?, 1);
    let rebound = packet(&from, A, &to);
    assert_eq!(
        remote
            .call("maild.beta", LINE, rebound)
            .await
            .unwrap_err()
            .to_string(),
        "sender"
    );
    let tx = db.unchecked_transaction()?;
    {
        let mut insert = tx.prepare(
            "INSERT INTO chat_people(full_key,domain,address) VALUES(?1,'alpha.example.com',?2)",
        )?;
        for i in 1..5000 {
            insert.execute(params![format!("{i}@alpha.example.com"), addr])?;
        }
    }
    tx.commit()?;
    let capped = remote
        .call("maild.beta", LINE, packet(&key(&a, A)?, A, &to))
        .await?;
    assert_eq!(capped["to"][0]["reason"], "rate");
    assert_eq!(count()?, 5000);
    let known = remote.call("maild.beta", LINE, send.clone()).await?;
    assert_eq!(known["to"][0]["state"], "filed");
    // Killed between filing the line and storing its sender, and full since.
    db.execute(
        "UPDATE chat_people SET full_key='5000@alpha.example.com' WHERE full_key=?1",
        [&from],
    )?;
    let repeated = remote.call("maild.beta", LINE, send).await?;
    assert_eq!(repeated["to"][0]["state"], "filed");
    // Any other line gets one answer, whoever it is for.
    let removed = key(&b, "d@beta.example.com")?;
    let unknown = full_key(&Uuid::new_v4().to_string(), B);
    db.execute("DELETE FROM accounts WHERE email='d@beta.example.com'", [])?;
    for target in [&to, &removed, &unknown] {
        let next = remote
            .call("maild.beta", LINE, packet(&from, addr, target))
            .await?;
        assert_eq!(
            next["to"][0],
            json!({"key":target,"state":"later","reason":"rate"})
        );
    }
    assert_eq!(count()?, 5000);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn sender_budget_counts_locked_and_missing_targets() -> Result<()> {
    let (mut a, b, _root) = pair().await?;
    let from = key(&a, A)?;
    let unknown = full_key(&Uuid::new_v4().to_string(), B);
    let to = key(&b, B)?;
    b.db()
        .execute("UPDATE accounts SET password='!' WHERE email=?1", [B])?;
    a.mail.stop();
    let peer = a.connect("maild").await?;
    for i in 0..61 {
        let target = if i % 2 == 0 { &unknown } else { &to };
        let answer = peer
            .client()
            .call("maild.beta", LINE, packet(&from, A, target))
            .await?;
        assert_eq!(
            answer["to"][0]["reason"],
            if i == 60 {
                "rate"
            } else if i % 2 == 0 {
                "unknown"
            } else {
                "locked"
            }
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn node_budget_counts_every_call() -> Result<()> {
    let (mut a, b, _root) = pair().await?;
    let me = key(&a, A)?;
    a.mail.stop();
    let peer = a.connect("maild").await?;
    let empty = json!({"v":1,"kind":"pair"});
    let unknown = json!({"v":1,"kind":"pair","address":"missing@beta.example.com",
        "from":{"key":me,"email":A}});
    // The two servers greeted each other: leave that out of the minute.
    fs::write(b.root.join("clock"), "120000")?;
    for i in 0..600 {
        if i == 1 {
            fs::write(b.root.join("clock"), "170000")?;
        }
        let (command, body, expected) = match i % 10 {
            0 => (PERSON, unknown.clone(), "unavailable"),
            1..=3 => (HELLO, empty.clone(), ""),
            4..=6 => (WITHDRAW, empty.clone(), "update"),
            _ => (LINE, empty.clone(), "invalid"),
        };
        let answer = peer.client().call("maild.beta", command, body).await;
        assert_eq!(
            answer.err().map(|e| e.to_string()).unwrap_or_default(),
            expected
        );
        sleep(Duration::from_millis(5)).await;
    }
    for (offset, command, expected) in [
        (170000, PERSON, "rate"),
        (170000, LINE, "rate"),
        (170000, HELLO, "rate"),
        (170000, WITHDRAW, "rate"),
        (181000, PERSON, "unavailable"),
        (181000, PERSON, "rate"),
    ] {
        fs::write(b.root.join("clock"), offset.to_string())?;
        let refusal = peer
            .client()
            .call("maild.beta", command, unknown.clone())
            .await
            .unwrap_err();
        assert_eq!(refusal.to_string(), expected);
    }
    let writes: i64 = b.db().query_row(
        "SELECT count(*) FROM chat_peer_history WHERE reason='rate'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(writes, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn denied_target_states_are_indistinguishable() -> Result<()> {
    let (mut a, b, _root) = pair().await?;
    let from = key(&a, A)?;
    let to = key(&b, B)?;
    let removed = key(&b, "d@beta.example.com")?;
    let unknown = full_key(&Uuid::new_v4().to_string(), B);
    b.db()
        .execute("DELETE FROM accounts WHERE email='d@beta.example.com'", [])?;
    a.mail.stop();
    let peer = a.connect("maild").await?;
    let filed = packet(&from, A, &to);
    assert_eq!(
        peer.client()
            .call("maild.beta", LINE, filed.clone())
            .await?["to"][0]["state"],
        "filed"
    );
    rule(&b, "different").await?;
    for target in [&to, &removed, &unknown] {
        let denied = peer
            .client()
            .call("maild.beta", LINE, packet(&from, A, target))
            .await?;
        assert_eq!(
            denied["to"][0],
            json!({"key":target,"state":"later","reason":"notAllowed"})
        );
    }
    // Even a line that is already here says nothing until chat is allowed.
    assert_eq!(
        peer.client()
            .call("maild.beta", LINE, filed.clone())
            .await?["to"][0]["reason"],
        "notAllowed"
    );
    rule(&b, "mesh").await?;
    assert_eq!(
        peer.client().call("maild.beta", LINE, filed).await?["to"][0]["state"],
        "filed"
    );
    Ok(())
}

pub(super) async fn until(mut condition: impl AsyncFnMut() -> Result<bool>) -> Result<()> {
    let end = Instant::now() + Duration::from_secs(15);
    while !condition().await? {
        anyhow::ensure!(Instant::now() < end, "condition timed out");
        sleep(Duration::from_millis(30)).await;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn settings_read_recovers_without_an_edit() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    b.mail.stop();
    b.broker.stop();
    let line = say(&id, "held while settings are unreadable");
    a.send("a", &line).await?;
    let fault = a.root.join("settings-unreadable");
    fs::write(&fault, "")?;
    rule(&a, "mesh").await?;
    b.broker().await?;
    b.start("").await?;
    let refused = refuse(&b, "d", &start(A, "no admission while unreadable")).await?;
    assert_eq!(refused["reason"]["code"], "later");
    assert_eq!(a.lines("a", &id).await?[1]["state"], "waiting");
    fs::remove_file(fault)?;
    a.drained().await?;
    assert_eq!(b.lines("b", &id).await?[1]["text"], line["text"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn identity_retries_on_the_same_connection() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    let fault = b.root.join("identity-unreadable");
    fs::write(&fault, "")?;
    b.start("").await?;
    let lookup = a.api("a", "Chat/lookup", json!({"to":B})).await?;
    assert_eq!(lookup["available"], false);
    assert_eq!(lookup["reason"], json!({"code":"later","node":"beta"}));
    fs::remove_file(fault)?;
    let lookup = a.api("a", "Chat/lookup", json!({"to":B})).await?;
    assert_eq!(lookup["available"], true);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn malformed_answers_stay_waiting_with_fixed_codes() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    let to = key(&b, B)?;
    let path = b.root.join("line-reply");
    for (key, rev, state, reason) in [
        (to.as_str(), 0, "gone", "later"),
        (to.as_str(), 0, "filed", "foreign text"),
        (to.as_str(), 0, "later", "foreign text"),
        ("other", 0, "filed", "ok"),
        (to.as_str(), 1, "filed", "ok"),
    ] {
        fs::write(
            &path,
            json!({"revision":rev,"to":[{"key":key,"state":state,"reason":reason}]}).to_string(),
        )?;
        let line = say(&id, "retry after update");
        let sent = a.send("a", &line).await?;
        assert_eq!(sent["state"], "waiting");
        assert_eq!(sent["reason"]["code"], "update");
        let history = a.client().call("maild", "maild.history", json!({})).await?;
        assert!(!history.to_string().contains("foreign text"));
        fs::remove_file(&path)?;
        a.drained().await?;
    }
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 6);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn receiver_keeps_the_first_unread_notification() -> Result<()> {
    let (mut a, mut b, _root) = pair().await?;
    fs::write(b.root.join("trace-events"), "")?;
    b.start("").await?;
    let me = key(&a, A)?;
    let to = key(&b, B)?;
    a.mail.stop();
    let peer = a.connect("maild").await?;
    let id = standing_id(&me, &to);
    for _ in 0..2 {
        let mut line = packet(&me, A, &to);
        line["line"]["quiet"] = json!(true);
        assert_eq!(
            peer.client().call("maild.beta", LINE, line).await?["to"][0]["state"],
            "filed"
        );
    }
    let events = || -> Vec<Value> {
        fs::read_to_string(b.root.join("events"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|e| e["chatId"] == id && e["what"] == "line")
            .collect()
    };
    until(async || Ok(events().len() >= 2)).await?;
    assert_eq!(
        events()
            .iter()
            .map(|e| e["notify"].as_bool().unwrap())
            .collect::<Vec<_>>(),
        vec![true, false]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn away_timer_probes_before_queued_lines() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    fs::write(a.root.join("trace-calls"), "")?;
    b.mail.stop();
    b.broker.stop();
    a.send("a", &say(&id, "waiting")).await?;
    until(async || Ok(a.nodes().await?["awaySince"].is_number())).await?;
    let path = a.root.join("calls");
    until(async || Ok(fs::read_to_string(&path)?.lines().count() >= 2)).await?;
    let log = fs::read_to_string(&path)?;
    assert_eq!(
        log.lines().take(2).collect::<Vec<_>>(),
        vec![LINE, "maild.peer.hello"]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn at_most_eight_calls_leave_for_a_neighbour() -> Result<()> {
    let (a, _b, _root) = pair().await?;
    let mut chats = Vec::new();
    for writer in 0..12 {
        let who = format!("writer{writer}");
        chats.push((
            who.clone(),
            a.send(&who, &start(B, "first")).await?["chatId"].clone(),
        ));
    }
    fs::write(a.root.join("trace-calls"), "")?;
    fs::write(a.root.join("delay-line"), "")?;
    let results = async {
        let mut work = tokio::task::JoinSet::new();
        for (who, id) in chats {
            let http = a.http.clone();
            let access = a.access.clone();
            work.spawn(async move {
                let body = json!({"using":["urn:ietf:params:jmap:core","urn:ietf:params:jmap:mail",PROPERTY],
                    "methodCalls":[["Email/set",{
                        "accountId":access[&who]["id"],"create":{"m":{(PROPERTY):say(&id,"burst")}}
                    },"id"]]});
                http.post(access["url"].as_str().unwrap()).bearer_auth(access[&who]["token"].as_str().unwrap())
                    .json(&body).send().await?.error_for_status()?;
                Ok::<_, anyhow::Error>(())
            });
        }
        while let Some(result) = work.join_next().await {
            result??;
        }
        Ok::<_, anyhow::Error>(())
    };
    let observe = async {
        let path = a.root.join("calls");
        until(async || {
            Ok(fs::read_to_string(&path)
                .unwrap_or_default()
                .lines()
                .count()
                >= 8)
        })
        .await?;
        sleep(Duration::from_millis(150)).await;
        assert_eq!(fs::read_to_string(path)?.lines().count(), 8);
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(results, observe)?;
    a.drained().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn long_outage_backoff_survives_sender_restart() -> Result<()> {
    let (mut a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    b.mail.stop();
    b.broker.stop();
    a.send("a", &say(&id, "waiting")).await?;
    until(async || Ok(a.nodes().await?["awaySince"].is_number())).await?;
    a.mail.stop();
    a.db().execute(
        "UPDATE chat_nodes SET away_since=away_since-86401000 WHERE node='beta'",
        [],
    )?;
    fs::write(a.root.join("trace-calls"), "")?;
    a.start("").await?;
    until(async || {
        Ok(fs::read_to_string(a.root.join("calls"))
            .unwrap_or_default()
            .contains("maild.peer.hello"))
    })
    .await?;
    let path = a.root.join("calls");
    sleep(Duration::from_secs(6)).await;
    let log = fs::read_to_string(path)?;
    assert_eq!(
        log.lines().filter(|s| *s == "maild.peer.hello").count(),
        1,
        "{log}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn inbound_status_unchanged_within_minute() -> Result<()> {
    let (mut a, b, _root) = pair().await?;
    a.mail.stop();
    let peer = a.connect("maild").await?;
    let hello = json!({"v":1,"kind":"pair"});
    fs::write(b.root.join("clock"), "60000")?;
    peer.client()
        .call("maild.beta", "maild.peer.hello", hello.clone())
        .await?;
    let before = b.nodes().await?["lastAnswer"].clone();
    sleep(Duration::from_millis(100)).await;
    peer.client()
        .call("maild.beta", "maild.peer.hello", hello)
        .await?;
    assert_eq!(b.nodes().await?["lastAnswer"], before);
    Ok(())
}

/// Leaves a line of `a` parked behind a timer that is an hour from now.
async fn parked_for_an_hour() -> Result<(Node, Node, tempfile::TempDir, Value)> {
    let (mut a, mut b, root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    b.mail.stop();
    b.broker.stop();
    a.send("a", &say(&id, "waiting")).await?;
    until(async || Ok(a.nodes().await?["awaySince"].is_number())).await?;
    a.mail.stop();
    a.db().execute(
        "UPDATE chat_nodes SET away_since=away_since-86401000 WHERE node='beta'",
        [],
    )?;
    fs::write(a.root.join("trace-calls"), "")?;
    a.start("").await?;
    let calls = a.root.join("calls");
    until(async || {
        Ok(fs::read_to_string(&calls)
            .unwrap_or_default()
            .contains("maild.peer.hello"))
    })
    .await?;
    // The first question and the line itself have both gone unanswered.
    sleep(Duration::from_secs(5)).await;
    fs::remove_file(&calls)?;
    Ok((a, b, root, id))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn return_during_an_unreadable_setting_is_noticed() -> Result<()> {
    let (a, mut b, _root, id) = parked_for_an_hour().await?;
    let fault = a.root.join("settings-unreadable");
    fs::write(&fault, "")?;
    rule(&a, "mesh").await?;
    b.broker().await?;
    b.start("").await?;
    let refused = refuse(&b, "d", &start(A, "not now")).await?;
    assert_eq!(refused["reason"]["code"], "later");
    fs::remove_file(fault)?;
    a.drained().await?;
    assert_eq!(b.lines("b", &id).await?[1]["text"], "waiting");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn a_call_of_another_version_shows_the_node_is_back() -> Result<()> {
    let (a, mut b, _root, _id) = parked_for_an_hour().await?;
    b.broker().await?;
    let peer = b.connect("maild").await?;
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let reply = peer
            .client()
            .call("maild.alpha", LINE, json!({"v":2,"kind":"pair"}))
            .await
            .unwrap_err()
            .to_string();
        if reply == "update" {
            break;
        }
        anyhow::ensure!(Instant::now() < end, "{reply}");
        sleep(Duration::from_millis(100)).await;
    }
    let calls = a.root.join("calls");
    until(async || {
        Ok(fs::read_to_string(&calls)
            .unwrap_or_default()
            .contains(LINE))
    })
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn discard_after_a_final_answer_removes_the_line() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    let to = key(&b, B)?;
    let path = b.root.join("line-reply");
    for (state, reason) in [
        ("dropped", "tooLarge"),
        ("dropped", "unavailable"),
        ("gone", "gone"),
    ] {
        fs::write(
            &path,
            json!({"revision":0,"to":[{"key":to,"state":state,"reason":reason}]}).to_string(),
        )?;
        let line = say(&id, reason);
        let sent = a.send("a", &line).await?;
        assert_eq!(sent["state"], "failed");
        assert_eq!(sent["reason"]["code"], reason);
        assert_eq!(a.discard(&id, &line).await?, "discarded");
        assert_eq!(a.lines("a", &id).await?.as_array().unwrap().len(), 1);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn another_mail_suffix_ends_no_wait() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    b.mail.stop();
    a.send("a", &say(&id, "kept")).await?;
    assert!(set_rule(&a, json!({"neighbours":["beta"]})).await.is_err());
    set_rule(
        &a,
        json!({"suffix":"example.org","chat_group":"mesh","neighbours":["beta"]}),
    )
    .await?;
    b.start("").await?;
    until(async || Ok(a.lines("a", &id).await?[1]["reason"]["code"] != "away")).await?;
    let line = a.lines("a", &id).await?[1].clone();
    assert_eq!(line["state"], "waiting", "{line}");
    assert_eq!(line["reason"]["code"], "later");
    rule(&a, "mesh").await?;
    a.drained().await?;
    assert_eq!(b.lines("b", &id).await?[1]["text"], "kept");
    // With the whole setting cleared, nobody is a neighbour any more.
    b.mail.stop();
    a.send("a", &say(&id, "ended")).await?;
    set_rule(&a, json!({})).await?;
    until(async || Ok(a.lines("a", &id).await?[2]["state"] == "failed")).await?;
    let line = a.lines("a", &id).await?[2].clone();
    assert_eq!(line["reason"]["code"], "removed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn a_refusal_is_noted_once_a_minute() -> Result<()> {
    let (mut a, b, _root) = pair().await?;
    let noted = |action: &str| -> Result<i64> {
        Ok(b.db().query_row(
            "SELECT count(*) FROM chat_peer_history WHERE node='alpha' AND action=?1",
            [action],
            |r| r.get(0),
        )?)
    };
    let reachability = noted("reachability")?;
    a.mail.stop();
    let peer = a.connect("maild").await?;
    let withdraw = json!({"v":1,"kind":"pair"});
    for _ in 0..50 {
        let refusal = peer
            .client()
            .call("maild.beta", WITHDRAW, withdraw.clone())
            .await
            .unwrap_err();
        assert_eq!(refusal.to_string(), "update");
    }
    assert_eq!(noted(WITHDRAW)?, 1);
    assert_eq!(noted("reachability")?, reachability);
    // The next minute notes the same refusal once more.
    fs::write(b.root.join("clock"), "60000")?;
    assert!(
        peer.client()
            .call("maild.beta", WITHDRAW, withdraw)
            .await
            .is_err()
    );
    assert_eq!(noted(WITHDRAW)?, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn two_first_lines_of_one_person_make_one_chat() -> Result<()> {
    let (mut a, b, _root) = pair().await?;
    let addr = "c@alpha.example.com";
    let from = key(&a, addr)?;
    let to = key(&b, B)?;
    let id = json!(standing_id(&from, &to));
    a.mail.stop();
    let peer = a.connect("maild").await?;
    let (one, two) = tokio::join!(
        peer.client()
            .call("maild.beta", LINE, packet(&from, addr, &to)),
        peer.client()
            .call("maild.beta", LINE, packet(&from, addr, &to)),
    );
    for answer in [one, two] {
        assert_eq!(answer?["to"][0]["state"], "filed");
    }
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 2);
    let people: i64 = b.db().query_row(
        "SELECT count(*) FROM chat_people WHERE full_key=?1",
        [&from],
        |r| r.get(0),
    )?;
    assert_eq!(people, 1);
    let chats = b.api("b", "Chat/get", json!({})).await?;
    assert_eq!(chats["list"].as_array().unwrap().len(), 1);
    Ok(())
}

async fn lines_at(node: &Node, who: &str, id: &Value) -> Result<usize> {
    Ok(node.lines(who, id).await?.as_array().unwrap().len())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn an_arrived_line_ends_the_doubled_wait() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    fs::write(a.root.join("trace-calls"), "")?;
    b.mail.stop();
    for i in 1..=121 {
        fs::write(a.root.join("clock"), (i * 2000).to_string())?;
        let sent = a.send("a", &say(&id, &i.to_string())).await?;
        assert_eq!(sent["state"], "waiting");
    }
    let calls = a.root.join("calls");
    let tries = || -> Result<usize> {
        let log = fs::read_to_string(&calls).unwrap_or_default();
        Ok(log.lines().filter(|l| *l == LINE).count())
    };
    b.start("").await?;
    // Sixty lines arrive, and the receiver's minute is full.
    until(async || Ok(lines_at(&b, "b", &id).await? >= 60)).await?;
    // A few more tries are refused while the wait doubles.
    until(async || Ok(tries()? >= 64)).await?;
    fs::write(b.root.join("clock"), "61000")?;
    until(async || Ok(lines_at(&b, "b", &id).await? >= 118)).await?;
    // The minute is free again: the lines that arrived end the doubled wait.
    fs::write(b.root.join("clock"), "122000")?;
    let begin = Instant::now();
    let last = until(async || Ok(lines_at(&b, "b", &id).await? == 122)).await;
    anyhow::ensure!(
        last.is_ok(),
        "the last line waited {:?}, calls {}",
        begin.elapsed(),
        tries()?
    );
    assert!(
        begin.elapsed() < Duration::from_secs(5),
        "{:?}",
        begin.elapsed()
    );
    a.drained().await?;
    let lines = b.lines("b", &id).await?;
    let texts: Vec<_> = lines
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["text"].as_str().unwrap().to_owned())
        .collect();
    let mut expected = vec!["first".to_owned()];
    expected.extend((1..=121).map(|i| i.to_string()));
    assert_eq!(texts, expected);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn an_unreadable_setting_is_no_answer_for_an_away_node() -> Result<()> {
    let (mut a, mut b, _root, id) = parked_for_an_hour().await?;
    let before = a.nodes().await?;
    // The setting can't be read as the hour ends, and the timer runs.
    let fault = a.root.join("settings-unreadable");
    fs::write(&fault, "")?;
    rule(&a, "mesh").await?;
    fs::write(a.root.join("clock"), "3600000")?;
    assert_eq!(a.send("a", &say(&id, "due")).await?["state"], "waiting");
    sleep(Duration::from_secs(2)).await;
    let after = a.nodes().await?;
    for field in ["awaySince", "reason", "lastAnswer"] {
        assert_eq!(after[field], before[field], "{after}");
    }
    // After a restart the timer still starts at an hour, not at seconds.
    fs::remove_file(fault)?;
    rule(&a, "mesh").await?;
    let calls = a.root.join("calls");
    let hellos = || {
        fs::read_to_string(&calls)
            .unwrap_or_default()
            .contains(HELLO)
    };
    until(async || Ok(hellos())).await?;
    fs::remove_file(&calls)?;
    a.start("").await?;
    until(async || Ok(hellos())).await?;
    sleep(Duration::from_secs(5)).await;
    let log = fs::read_to_string(&calls)?;
    assert_eq!(log.lines().filter(|l| *l == HELLO).count(), 1, "{log}");
    b.broker().await?;
    b.start("").await?;
    a.drained().await?;
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 3);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn a_change_during_the_identity_read_is_not_missed() -> Result<()> {
    let (mut a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    b.mail.stop();
    a.send("a", &say(&id, "waiting")).await?;
    until(async || Ok(a.nodes().await?["awaySince"].is_number())).await?;
    a.mail.stop();
    a.db().execute(
        "UPDATE chat_nodes SET away_since=away_since-86401000 WHERE node='beta'",
        [],
    )?;
    // With no identity to read, the watch has already asked beta.
    fs::write(a.root.join("identity-unreadable"), "")?;
    a.start("").await?;
    rule(&a, "other").await?;
    fs::remove_file(a.root.join("identity-unreadable"))?;
    fs::write(a.root.join("identity-slow"), "")?;
    // This change makes the watch wait on the identity.
    rule(&a, "mesh").await?;
    sleep(Duration::from_millis(300)).await;
    let fault = a.root.join("settings-unreadable");
    fs::write(&fault, "")?;
    rule(&a, "mesh").await?;
    // Beta comes back while the setting can't be read, and is turned away.
    b.start("").await?;
    until(async || Ok(b.nodes().await?["reason"] == "later")).await?;
    fs::remove_file(fault)?;
    rule(&a, "mesh").await?;
    a.drained().await?;
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn every_change_of_reachability_gets_its_row() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    let last = || -> Result<String> {
        Ok(a.db().query_row(
            "SELECT reason FROM chat_peer_history WHERE action='reachability'
             ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?)
    };
    // Away, back and away again within a minute.
    b.mail.stop();
    a.send("a", &say(&id, "away")).await?;
    until(async || Ok(last()? == "away")).await?;
    b.start("").await?;
    until(async || Ok(last()? == "online")).await?;
    b.mail.stop();
    a.send("a", &say(&id, "away again")).await?;
    let again = until(async || Ok(last()? == "away")).await;
    anyhow::ensure!(again.is_ok(), "the last row says {}", last()?);
    b.start("").await?;
    a.drained().await?;
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 3);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn a_policy_that_is_not_enforced_is_recorded_as_not_allowed() -> Result<()> {
    let (mut a, _b, _root) = pair().await?;
    let path = a.root.join("etc/node.conf.mix");
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["noded"]["remote_policy"] = json!("observe");
    fs::write(&path, config.to_string())?;
    a.broker_with("observe", false).await?;
    a.start("").await?;
    let noted = || -> Result<i64> {
        Ok(a.db().query_row(
            "SELECT count(*) FROM chat_peer_history
             WHERE action='maild.peer.hello' AND reason='notAllowed'",
            [],
            |r| r.get(0),
        )?)
    };
    // The state is stored first, then its row.
    let said = until(async || Ok(a.nodes().await?["reason"] == "notAllowed" && noted()? > 0)).await;
    anyhow::ensure!(said.is_ok(), "maild.nodes says {}", a.nodes().await?);
    assert_eq!(a.nodes().await?["outgoing"], false);
    assert_eq!(noted()?, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn a_call_cut_by_an_unreadable_setting_is_later_and_records_nothing() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    let rows = || -> Result<i64> {
        Ok(a.db()
            .query_row("SELECT count(*) FROM chat_peer_history", [], |r| r.get(0))?)
    };
    let before = (a.nodes().await?, rows()?);
    // The call is noted, then waits before its second look at the setting.
    let fault = a.root.join("settings-unreadable");
    fs::write(a.root.join("delay-line"), "")?;
    fs::write(a.root.join("trace-calls"), "")?;
    let line = say(&id, "cut by the setting");
    let (sent, set) = tokio::join!(a.send("a", &line), async {
        until(async || {
            Ok(fs::read_to_string(a.root.join("calls"))
                .is_ok_and(|calls| calls.contains("maild.peer.line")))
        })
        .await?;
        fs::write(&fault, "")?;
        rule(&a, "mesh").await?;
        Ok::<(), anyhow::Error>(())
    });
    set?;
    assert_eq!(sent?["state"], "waiting");
    fs::remove_file(a.root.join("delay-line"))?;
    let heard = until(async || Ok(a.lines("a", &id).await?[1]["reason"]["code"] == "later")).await;
    anyhow::ensure!(
        heard.is_ok(),
        "the line says {}",
        a.lines("a", &id).await?[1]
    );
    let after = a.nodes().await?;
    for field in ["awaySince", "reason", "lastAnswer", "incoming", "outgoing"] {
        assert_eq!(after[field], before.0[field], "{after}");
    }
    assert_eq!(rows()?, before.1);
    fs::remove_file(fault)?;
    rule(&a, "mesh").await?;
    a.drained().await?;
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 2);
    Ok(())
}
