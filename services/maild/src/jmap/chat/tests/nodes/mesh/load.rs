// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_divider_with_no_recipient_is_finished() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    b.mail.stop();
    let key = format!("{}@beta.example.com", Uuid::new_v4());
    b.db().execute(
        "INSERT INTO chat_mesh_dividers SELECT position,?2 FROM chat_mesh_log WHERE chat_id=?1",
        [id.as_str().unwrap(), &key],
    )?;
    b.start("").await?;
    until(async || {
        Ok(b.db().query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM chat_mesh_dividers WHERE member_key=?1)",
            [&key],
            |r| r.get(0),
        )?)
    })
    .await?;
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 1);
    Ok(())
}

fn seed_long_history(a: &Node, id: &Value) -> Result<Value> {
    let chat = id.as_str().unwrap();
    let mut db = a.db();
    let tx = db.transaction()?;
    let original: String = tx.query_row(
        "SELECT record FROM chat_mesh_log WHERE chat_id=?1",
        [chat],
        |r| r.get(0),
    )?;
    let mut record: Value = serde_json::from_str(&original)?;
    record["actor"] = json!({"key":"","email":"maild@alpha.example.com","name":null});
    record["event"] = Value::Null;
    for rev in 2..=135 {
        let tag = Uuid::new_v4().to_string();
        record["at"] = json!({"revision":rev,"tag":tag});
        record["line"] = json!(Uuid::new_v4());
        tx.execute(
            "INSERT INTO chat_mesh_log(chat_id,tag,revision,record) VALUES(?1,?2,?3,?4)",
            rusqlite::params![chat, tag, rev, record.to_string()],
        )?;
    }
    tx.execute(
        "UPDATE chat_mesh SET revision=135,tag=?2,snapshot=json_set(snapshot,'$.at',json(?3))
         WHERE chat_id=?1",
        rusqlite::params![chat, record["at"]["tag"].as_str(), record["at"].to_string()],
    )?;
    tx.commit()?;
    Ok(record["at"].clone())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn long_group_history_is_installed_across_list_pages() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    a.mail.stop();
    let at = seed_long_history(&a, &id)?;
    trace(&b)?;
    a.start("").await?;
    count(&b, "b", &id, 135).await?;
    assert_eq!(snapshot(&b, &id)["at"], at);
    assert_eq!(calls(&b, LIST), 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_removal_report_ends_before_its_list_fetch() -> Result<()> {
    let (a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let chat = id.as_str().unwrap();
    let person = who(&b, B);
    let key = person["key"].as_str().unwrap();
    seed_long_history(&a, &id)?;
    fs::write(b.root.join("capture"), "")?;
    let point = b.root.join(format!("before-fetch-{chat}"));
    fs::write(&point, "")?;
    b.db().execute_batch("PRAGMA foreign_keys=ON; DELETE FROM account_tokens WHERE account_id IN (SELECT id FROM accounts WHERE email='b@beta.example.com'); DELETE FROM accounts WHERE email='b@beta.example.com'")?;
    let held = point.with_extension("held");
    until(async || Ok(held.exists())).await?;
    let report: Value = serde_json::from_slice(&fs::read(b.root.join(format!("alpha-{LIST}")))?)?;
    assert_eq!(report["removed"], json!([key]));
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 136);
    assert_eq!(snapshot(&b, &id)["at"]["revision"], 1);
    assert!(b.db().query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM chat_mesh_removed WHERE chat_id=?1) AND EXISTS(
         SELECT 1 FROM chat_mesh,json_each(snapshot,'$.reportedRemovals')
         WHERE chat_id=?1 AND value=?2)",
        [chat, key],
        |r| r.get::<_, bool>(0)
    )?);
    fs::remove_file(held)?;
    until(async || Ok(snapshot(&b, &id)["at"]["revision"] == 136)).await?;
    let pull: Value = serde_json::from_slice(&fs::read(b.root.join(format!("alpha-{LIST}")))?)?;
    assert!(pull.get("removed").is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn paged_notice_acknowledges_a_list_installed_while_it_waited() -> Result<()> {
    let (mut a, b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    c.mail.stop();
    let greeting = c.connect("maild").await?;
    let sid = greet(&greeting, ALPHA).await?;
    drop(greeting);

    let group = group(&a, &id);
    let chat = id.as_str().unwrap();
    let record: String = a.db().query_row(
        "SELECT record FROM chat_mesh_log WHERE chat_id=?1",
        [chat],
        |r| r.get(0),
    )?;
    let mut record: Value = serde_json::from_str(&record)?;
    let cursor = record["at"]["tag"].clone();
    let tag = Uuid::new_v4().to_string();
    let at = json!({"revision":2,"tag":tag});
    let mut next = snapshot(&a, &id);
    next["at"] = at.clone();

    a.mail.stop();
    let peer = a.connect("maild").await?;
    fs::write(b.root.join("before-paged-fetch"), "")?;
    let held = b.root.join("before-paged-fetch.held");
    let notice = json!({"v":1,"kind":"group","group":group,"mine":sid,"at":at,
        "update":{"since":{"revision":0,"tag":""},"snapshot":next,"log":[record],"next":cursor}});
    let (reply, installed) = tokio::join!(peer.client().call(BETA, GROUP, notice), async {
        until(async || Ok(held.exists())).await?;
        // Publish the other fetch's final page while the notice holds its
        // earlier snapshot and has yet to reserve a fetch.
        {
            let mut db = b.db();
            let tx = db.transaction()?;
            record["at"] = at.clone();
            record["event"] = Value::Null;
            record["line"] = json!(Uuid::new_v4());
            tx.execute(
                "INSERT INTO chat_mesh_log(chat_id,tag,revision,record) VALUES(?1,?2,2,?3)",
                rusqlite::params![chat, tag, record.to_string()],
            )?;
            tx.execute(
                "UPDATE chat_mesh SET revision=2,tag=?2,snapshot=?3 WHERE chat_id=?1",
                rusqlite::params![chat, tag, next.to_string()],
            )?;
            tx.commit()?;
        }
        fs::remove_file(held)?;
        Ok::<_, anyhow::Error>(())
    });
    installed?;
    assert_eq!(reply?["at"], at);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn six_people_sixty_line_ids_and_cost_of_one_hundred() -> Result<()> {
    let (a, b, c, _tmp) = trio().await?;
    let mut v = first();
    v["to"] = json!([B, C, D, "c@beta.example.com", "d@gamma.example.com"]);
    let id = a.send("a", &v).await?["chatId"].clone();
    let readers = [
        (&a, "a"),
        (&b, "b"),
        (&b, "d"),
        (&b, "c"),
        (&c, "c"),
        (&c, "d"),
    ];
    for (n, w) in readers {
        count(n, w, &id, 1).await?
    }
    until(async || Ok(a.lines("a", &id).await?[0]["state"] == "delivered")).await?;
    for n in [&a, &b, &c] {
        trace(n)?
    }
    let started = Instant::now();
    let mut times = vec![];
    for i in 1..=100 {
        let (n, w) = if i <= 60 { (&b, "b") } else { (&c, "c") };
        let begin = Instant::now();
        let sent = n.send(w, &line(&id, &format!("message {i}"))).await?;
        if sent["state"] == "waiting" {
            until(async || Ok(n.lines(w, &id).await?[i]["state"] == "delivered")).await?
        } else {
            assert_eq!(sent["state"], "delivered", "{sent}")
        }
        times.push(begin.elapsed().as_micros());
        if i == 60 {
            assert!(started.elapsed() < Duration::from_secs(60))
        }
    }
    times.sort();
    println!(
        "five copies over three nodes, 100 lines, median {} us, p95 {} us",
        times[49], times[94]
    );
    for (n, w) in readers {
        let lines = n.lines(w, &id).await?;
        assert_eq!(lines.as_array().unwrap().len(), 101, "{w} {}", n.name);
        for i in 1..=100 {
            assert_eq!(lines[i]["text"], format!("message {i}"))
        }
    }
    for (n, expected) in [(&a, 0), (&b, 180), (&c, 160)] {
        assert_eq!(calls(n, LINE), expected, "{}", n.name);
        assert_eq!(calls(n, ""), expected, "{}", n.name);
    }
    let started = Instant::now();
    remove(&a, "a", &id, D).await?;
    while snapshot(&b, &id)["at"]["revision"] != 2 || snapshot(&c, &id)["at"]["revision"] != 2 {
        anyhow::ensure!(started.elapsed() < Duration::from_secs(10));
        sleep(Duration::from_millis(1)).await;
    }
    println!(
        "membership change visible on three nodes {} us",
        started.elapsed().as_micros()
    );
    until(async || Ok(a.lines("a", &id).await?[101]["state"] == "delivered")).await?;
    assert_eq!(calls(&a, GROUP), 2);
    for n in [&a, &b, &c] {
        assert!(
            !n.client()
                .call("maild", "maild.history", json!({}))
                .await?
                .to_string()
                .contains("session")
        );
        assert_eq!(calls(n, HELLO), 0);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn random_three_nodes_and_restores() -> Result<()> {
    let (mut a, mut b, mut c, _tmp) = trio().await?;
    let mut seed = std::env::var("CHAT_SEED")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or_else(|| Uuid::new_v4().as_u128() as u64);
    println!("CHAT_SEED={seed}");
    let id = open(&a, &b, &c).await?;
    let (aa, bb, cc) = tokio::try_join!(backup(&mut a), backup(&mut b), backup(&mut c))?;
    // Save the home push and questions at the first revision. Their answers
    // are deliberately unobserved by the processes that originally asked.
    let g = group(&a, &id);
    let old = snapshot(&a, &id);
    let record = a.db().query_row(
        "SELECT record FROM chat_mesh_log WHERE chat_id=?1",
        [id.as_str()],
        |r| r.get::<_, String>(0),
    )?;
    let record: Value = serde_json::from_str(&record)?;
    let (from, to) = (who(&b, B), who(&a, A));
    b.mail.stop();
    let peer = b.connect("maild").await?;
    let sid = greet(&peer, ALPHA).await?;
    drop(peer);
    b.start("").await?;
    let mut questions = vec![
        (true, HELLO, json!({"v":1,"kind":"pair","mine":sid})),
        (
            true,
            GROUP,
            json!({"v":1,"kind":"group","group":g,"mine":sid,"at":old["at"],"update":{"since":{"revision":0,"tag":""},"snapshot":old,"log":[record]}}),
        ),
        (
            false,
            LIST,
            json!({"v":1,"kind":"group","group":g,"at":old["at"]}),
        ),
        (
            false,
            WITHDRAW,
            json!({"v":1,"kind":"group","from":from,"to":to["key"],"chat":id,"line":Uuid::new_v4()}),
        ),
    ];
    let mut sent = vec![];
    for i in 0..24 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let pick = match i {
            6 => 0,
            10 => 1,
            14 => 2,
            _ => (seed >> 32) % 12,
        };
        println!("step {i} action {pick}");
        let (n, w, files) = match pick % 3 {
            0 => (&mut a, "a", &aa),
            1 => (&mut b, "b", &bb),
            _ => (&mut c, "c", &cc),
        };
        if pick < 3 {
            restore(n, files).await?;
            sent.retain(|(_, node)| *node != n.name);
        } else if pick < 6 {
            n.start("").await?
        } else {
            let text = format!("step {i}");
            let msg = line(&id, &text);
            n.send(w, &msg).await?;
            n.send(w, &msg).await?;
            sent.push((text, n.name));
        }
        if i == 4 {
            // An ordinary line can queue before the broker reconnects. An
            // add requires the new member's node to answer for that member.
            until(async || {
                let reply = a.api("a", "Chat/lookup", json!({"to":[B,C,D]})).await?;
                Ok(reply["available"] == true)
            })
            .await?;
            a.send("a", &add(&id)).await?;
            count(&b, "d", &id, 1).await?
        }
        if matches!(i, 7 | 11 | 15 | 19) {
            let (home, cmd, body) = questions.swap_remove((seed as usize) % questions.len());
            let (source, target) = if home {
                (&mut a, BETA)
            } else {
                (&mut b, ALPHA)
            };
            source.mail.stop();
            let peer = source.connect("maild").await?;
            peer.client().call(target, cmd, body).await?;
            drop(peer);
            source.start("").await?;
        }
    }
    for (n, w) in [(&a, "a"), (&b, "b"), (&c, "c")] {
        n.send(w, &line(&id, n.name)).await?;
    }
    for (n, w) in [(&a, "a"), (&b, "b"), (&c, "c")] {
        until(async || {
            let rows = n.lines(w, &id).await?;
            Ok(["alpha", "beta", "gamma"]
                .iter()
                .all(|name| rows.as_array().unwrap().iter().any(|v| v["text"] == *name)))
        })
        .await?;
        until(async || Ok(snapshot(&a, &id) == snapshot(n, &id))).await?;
        let rows = n.lines(w, &id).await?;
        let expected = n.db().query_row(
            "SELECT count(DISTINCT tag) FROM chat_mesh_log WHERE chat_id=?1",
            [id.as_str()],
            |r| r.get::<_, i64>(0),
        )? as usize;
        assert_eq!(
            rows.as_array()
                .unwrap()
                .iter()
                .filter(|v| !v["event"].is_null())
                .count(),
            expected,
            "{} {rows}",
            n.name
        );
        let mut ids = std::collections::HashSet::new();
        for row in rows.as_array().unwrap() {
            assert!(ids.insert(row["lineId"].clone()));
            assert_ne!(row["state"], "failed")
        }
        for (text, node) in &sent {
            if *node == n.name {
                assert_eq!(
                    rows.as_array()
                        .unwrap()
                        .iter()
                        .filter(|r| r["text"] == *text)
                        .count(),
                    1
                )
            }
        }
    }
    remove(&a, "a", &id, B).await?;
    until(async || {
        Ok(a.db()
            .query_row("SELECT count(*)=0 FROM chat_mesh_owed", [], |r| r.get(0))?)
    })
    .await?;
    calls::false_number(&a, &mut b, &id, 1 + seed % 999).await?;
    Ok(())
}
