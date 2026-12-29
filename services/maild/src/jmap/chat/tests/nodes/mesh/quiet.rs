// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn test_11_rule_10_quiet_after_lost_answer_and_deleted_line() -> Result<()> {
    let (mut a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    b.start("mesh-answer").await?;
    let msg = add(&id);
    tokio::select! {
     status=pause(&b,"mesh-answer")=>status?,
     answer=b.send("b",&msg)=>{println!("{answer:?}");pause(&b,"mesh-answer").await?;}
    }
    a.mail.stop();
    let line = b.lines("b", &id).await?[1].clone();
    assert_eq!(line["lineId"], msg["lineId"]);
    let r = b
        .api("b", "Email/set", json!({"destroy":[line["id"]]}))
        .await?;
    assert_eq!(r["destroyed"][0], line["id"], "{r}");
    trace(&b)?;
    fs::write(b.root.join("capture"), "")?;
    b.start("").await?;
    a.start("").await?;
    until(async || {
        Ok(fs::read(b.root.join("alpha-maild.peer.change"))
            .ok()
            .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
            .is_some_and(|v| v["orNever"] == true))
    })
    .await?;
    count(&b, "d", &id, 1).await?;
    count(&c, "c", &id, 2).await?;
    assert_ne!(c.lines("c", &id).await?[1]["text"], "added");
    assert_eq!(calls(&b, LINE), 0);
    remove(&a, "a", &id, C).await?;
    count(&c, "c", &id, 3).await?;
    let mut join = add(&id);
    join["add"] = json!([C]);
    a.send("a", &join).await?;
    count(&c, "c", &id, 4).await?;
    until(async || Ok(a.lines("a", &id).await?[3]["state"] == "delivered")).await?;
    let old = who(&b, D);
    b.mail.stop();
    b.db().execute_batch("PRAGMA foreign_keys=ON; DELETE FROM account_tokens WHERE account_id IN (SELECT id FROM accounts WHERE email='d@beta.example.com'); DELETE FROM accounts WHERE email='d@beta.example.com'")?;
    b.start("").await?;
    assert_ne!(old, who(&b, D));
    count(&a, "a", &id, 5).await?;
    count(&c, "c", &id, 5).await?;
    count(&b, "b", &id, 4).await?;
    assert_eq!(b.api("d", "Chat/get", json!({})).await?["list"], json!([]));
    for n in [&b, &c] {
        assert_eq!(snapshot(&a, &id), snapshot(n, &id))
    }
    assert_eq!(
        a.db()
            .query_row("SELECT count(*) FROM chat_mesh_log", [], |r| r
                .get::<_, i64>(0))?,
        5
    );
    until(async || {
        Ok(a.db()
            .query_row("SELECT count(*)=0 FROM chat_mesh_owed", [], |r| {
                r.get::<_, bool>(0)
            })?)
    })
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_05_quiet_start_with_one_or_three_hundred_groups() -> Result<()> {
    let (mut a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    for total in [1, 300] {
        if total == 300 {
            for _ in 1..300 {
                let nonce = Uuid::new_v4().to_string();
                let chat = Uuid::new_v5(
                    &Uuid::NAMESPACE_OID,
                    format!("alpha.example.com:{nonce}").as_bytes(),
                )
                .to_string();
                for n in [&a, &b, &c] {
                    n.db().execute("INSERT INTO chat_mesh SELECT ?1,home,?2,revision,tag,snapshot FROM chat_mesh WHERE chat_id=?3",rusqlite::params![chat,nonce,id.as_str()])?;
                }
            }
        }
        for n in [&a, &b, &c] {
            trace(n)?
        }
        a.start("").await?;
        until(async || Ok(calls(&a, HELLO) >= 2 && calls(&b, HELLO) > 0 && calls(&c, HELLO) > 0))
            .await?;
        sleep(Duration::from_millis(1250)).await;
        for (n, expected) in [(&a, 2), (&b, 1), (&c, 1)] {
            assert_eq!(calls(n, HELLO), expected, "{} {total}", n.name);
            assert_eq!(calls(n, ""), expected, "{} {total}", n.name);
        }
    }
    tokio::try_join!(a.start(""), b.start(""))?;
    sleep(Duration::from_secs(2)).await;
    for n in [&a, &b, &c] {
        trace(n)?
    }
    sleep(Duration::from_secs(4)).await;
    for n in [&a, &b, &c] {
        assert_eq!(calls(n, ""), 0)
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_hello_defers_excess_group_calls_until_the_next_greeting() -> Result<()> {
    let (mut a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    for _ in 0..65 {
        let nonce = Uuid::new_v4().to_string();
        let chat = Uuid::new_v5(
            &Uuid::NAMESPACE_OID,
            format!("alpha.example.com:{nonce}").as_bytes(),
        )
        .to_string();
        b.db().execute(
            "INSERT INTO chat_mesh SELECT ?1,home,?2,revision,tag,snapshot
             FROM chat_mesh WHERE chat_id=?3",
            rusqlite::params![chat, nonce, id.as_str()],
        )?;
    }
    trace(&a)?;
    fs::write(a.root.join("hello-calls-round"), "")?;
    fs::write(a.root.join("hello-groups-deferred"), "")?;
    a.start("").await?;
    let held = a.root.join("hello-calls-round.held");
    until(async || Ok(held.exists())).await?;
    assert_eq!(calls(&a, GROUP), 32);
    fs::remove_file(held)?;
    let deferred = a.root.join("hello-groups-deferred.held");
    until(async || Ok(deferred.exists())).await?;
    assert_eq!(calls(&a, GROUP), 64);
    fs::remove_file(deferred)?;
    b.start("").await?;
    until(async || {
        Ok(b.db().query_row(
            "SELECT count(*)=65 FROM chat_mesh WHERE snapshot->>'$.ended'",
            [],
            |r| r.get(0),
        )?)
    })
    .await?;
    assert_eq!(calls(&a, GROUP), 65);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_hello_keeps_claims_from_the_page_after_four_hundred() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let mut copies: Vec<_> = (0..401)
        .map(|_| {
            let nonce = Uuid::new_v4().to_string();
            let chat = Uuid::new_v5(
                &Uuid::NAMESPACE_OID,
                format!("alpha.example.com:{nonce}").as_bytes(),
            )
            .to_string();
            (chat, nonce)
        })
        .collect();
    copies.sort();
    let missing = &copies.last().unwrap().0;
    for (chat, nonce) in &copies {
        for n in [&a, &b, &c] {
            if chat == missing && n.name != "beta" {
                continue;
            }
            n.db().execute(
                "INSERT INTO chat_mesh SELECT ?1,home,?2,revision,tag,snapshot
                 FROM chat_mesh WHERE chat_id=?3",
                rusqlite::params![chat, nonce, id.as_str()],
            )?;
        }
    }
    trace(&a)?;
    fs::write(a.root.join("capture"), "")?;
    a.start("").await?;
    until(async || Ok(snapshot(&b, &json!(missing))["ended"] == true)).await?;
    assert_eq!(calls(&a, GROUP), 1);
    let continued: Value =
        serde_json::from_slice(&fs::read(a.root.join("beta-maild.peer.hello"))?)?;
    let mut ids: Vec<_> = copies.iter().map(|(chat, _)| chat.as_str()).collect();
    ids.push(id.as_str().unwrap());
    ids.sort_unstable();
    assert_eq!(continued["after"], ids[399]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn test_14_while_away_and_rule_13_only_exact_ack_stops_notice() -> Result<()> {
    let (mut a, b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    a.mail.stop();
    let v = b
        .api(
            "b",
            "Email/set",
            json!({"create":{"m":{(PROPERTY):add(&id)}}}),
        )
        .await?;
    assert!(v.to_string().contains("homeAway"), "{v}");
    count(&b, "b", &id, 1).await?;
    a.start("").await?;
    c.mail.stop();
    a.send("a", &add(&id)).await?;
    count(&b, "d", &id, 1).await?;
    let owed = || {
        a.db().query_row(
            "SELECT count(*) FROM chat_mesh_owed WHERE node='gamma'",
            [],
            |r| r.get::<_, i64>(0),
        )
    };
    assert_eq!(owed()?, 1);
    c.start("").await?;
    until(async || Ok(owed()? == 0)).await?;
    assert_eq!(snapshot(&c, &id)["at"], snapshot(&a, &id)["at"]);
    fs::write(a.root.join("delay-line"), "")?;
    let msg = line(&id, "stop");
    trace(&a)?;
    tokio::select! {
     result=a.send("a",&msg)=>{result?;},
     r=until(async|| Ok(calls(&a,LINE)>0))=>r?,
    }
    let answer = a.discard(&id, &msg).await?;
    assert_eq!(answer, "discarded");
    sleep(Duration::from_secs(1)).await;
    let arrived = [
        b.lines("b", &id).await?,
        b.lines("d", &id).await?,
        c.lines("c", &id).await?,
    ]
    .iter()
    .any(|v| v.to_string().contains("stop"));
    assert_eq!(answer == "delivered", arrived);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_03_acknowledge_snapshot_after_home_moves_on() -> Result<()> {
    let (a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    remove(&a, "a", &id, B).await?;
    count(&b, "b", &id, 2).await?;
    let closed = snapshot(&b, &id)["at"].clone();
    let mut extra = add(&id);
    extra["add"] = json!(["d@gamma.example.com"]);
    a.send("a", &extra).await?;
    count(&c, "c", &id, 3).await?;
    let empty = || {
        a.db()
            .query_row("SELECT count(*)=0 FROM chat_mesh_owed", [], |r| {
                r.get::<_, bool>(0)
            })
    };
    until(async || Ok(empty()?)).await?;
    // Restore the pending notice as if its answer had been lost.
    let owe = || {
        a.db().execute(
            "INSERT OR REPLACE INTO chat_mesh_owed VALUES(?1,'beta',?2,?3,NULL)",
            rusqlite::params![
                id.as_str(),
                closed["revision"].as_i64(),
                closed["tag"].as_str()
            ],
        )
    };
    owe()?;
    a.send("a", &line(&id, "wake")).await?;
    until(async || Ok(snapshot(&b, &id)["at"]["revision"] == 3)).await?;
    until(async || Ok(empty()?)).await?;
    owe()?;
    a.neighbours(json!(["gamma"])).await?;
    until(async || Ok(empty()?)).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_04_park_withdrawals_until_neighbour_answers() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    b.mail.stop();
    let msg = line(&id, "pending");
    trace(&a)?;
    a.send("a", &msg).await?;
    until(async || Ok(a.lines("a", &id).await?.to_string().contains("away"))).await?;
    for _ in 0..4 {
        assert_eq!(a.discard(&id, &msg).await?, "mayHaveArrived");
    }
    sleep(Duration::from_secs(3)).await;
    assert_eq!(calls(&a, WITHDRAW), 0);
    b.start("").await?;
    until(async || {
        Ok(!a
            .lines("a", &id)
            .await?
            .to_string()
            .contains("mayHaveArrived"))
    })
    .await?;
    assert_eq!(calls(&a, WITHDRAW), 1);
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_05_ten_minutes_idle_only_node_clock() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    a.db().execute(
        "INSERT INTO removed_chat_keys VALUES('gone','alpha.example.com')",
        [],
    )?;
    b.mail.stop();
    let msg = line(&id, "waiting");
    a.send("a", &msg).await?;
    until(async || Ok(a.lines("a", &id).await?.to_string().contains("away"))).await?;
    count(&c, "c", &id, 2).await?;
    assert_eq!(a.discard(&id, &msg).await?, "mayHaveArrived");
    // The list arrived but its acknowledgement did not.
    a.db().execute("INSERT OR REPLACE INTO chat_mesh_owed SELECT chat_id,'beta',revision,tag,NULL FROM chat_mesh WHERE chat_id=?1",[id.as_str()])?;
    // A settings change triggers a pass without a second waiting line.
    a.neighbours(json!(["beta"])).await?;
    until(async || Ok(a.nodes().await?.to_string().contains("beta"))).await?;
    trace(&a)?;
    fs::write(a.root.join("fast-clock"), "")?;
    sleep(Duration::from_secs(12)).await;
    let total = calls(&a, "");
    let probes = calls(&a, HELLO);
    println!(
        "ten test minutes: {probes} hello, {} other calls",
        total - probes
    );
    assert!(probes > 0 && probes <= 10);
    assert_eq!(total, probes);
    assert!(a.db().query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_mesh_owed WHERE node='beta')",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    assert!(
        a.lines("a", &id)
            .await?
            .to_string()
            .contains("mayHaveArrived")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_06_hello_cannot_raise_its_own_bound() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    a.mail.stop();
    for rev in [5, 9, 1006] {
        b.db().execute("INSERT INTO chat_mesh SELECT ?1,home,nonce,?2,tag,json_set(snapshot,'$.at.revision',?2) FROM chat_mesh WHERE chat_id=?3",rusqlite::params![Uuid::new_v4().to_string(),rev,id.as_str()])?;
    }
    a.start("").await?;
    until(async || Ok(snapshot(&a, &id)["at"]["revision"].as_i64().unwrap() > 1)).await?;
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 10);
    assert_eq!(
        a.db()
            .query_row("SELECT count(*) FROM chat_mesh_log", [], |r| r
                .get::<_, i64>(0))?,
        2
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_06_retry_hello_after_first_unanswered_group() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    a.mail.stop();
    for _ in 0..5 {
        b.db().execute("INSERT INTO chat_mesh SELECT ?1,home,?2,revision,tag,snapshot FROM chat_mesh WHERE chat_id=?3",rusqlite::params![Uuid::new_v4().to_string(),Uuid::new_v4().to_string(),id.as_str()])?;
    }
    trace(&a)?;
    fs::write(a.root.join("capture"), "")?;
    let loss = a.root.join("lose-beta-maild.peer.group");
    fs::write(&loss, "")?;
    a.start("").await?;
    until(async || Ok(a.root.join("beta-maild.peer.group").exists())).await?;
    sleep(Duration::from_millis(200)).await;
    fs::remove_file(loss)?;
    until(async || Ok(calls(&a, HELLO) >= 3)).await?;
    until(async || Ok(calls(&a, GROUP) == 5)).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_07_slow_neighbour_does_not_block_another() -> Result<()> {
    let (a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    until(async || {
        Ok(a.db()
            .query_row("SELECT count(*)=0 FROM chat_mesh_owed", [], |r| r.get(0))?)
    })
    .await?;
    let stall = a.root.join("stall-beta-maild.peer.group");
    fs::write(&stall, "")?;
    for _ in 0..12 {
        let nonce = Uuid::new_v4();
        let chat = Uuid::new_v5(
            &Uuid::NAMESPACE_OID,
            format!("alpha.example.com:{nonce}").as_bytes(),
        )
        .to_string();
        a.db().execute("INSERT INTO chat_mesh SELECT ?1,home,?2,revision,tag,snapshot FROM chat_mesh WHERE chat_id=?3",rusqlite::params![chat,nonce.to_string(),id.as_str()])?;
        a.db().execute("INSERT INTO chat_mesh_owed SELECT chat_id,'beta',revision,tag,NULL FROM chat_mesh WHERE chat_id=?1",[chat])?;
    }
    a.db().execute("INSERT INTO chat_mesh_owed SELECT chat_id,'gamma',revision,tag,NULL FROM chat_mesh WHERE chat_id=?1",[id.as_str()])?;
    trace(&a)?;
    fs::write(a.root.join("capture"), "")?;
    // Trigger one pass without queuing any more notices.
    let mut b = b;
    b.mail.stop();
    let peer = b.connect("maild").await?;
    peer.client()
        .call(
            ALPHA,
            LIST,
            json!({"v":1,"kind":"group","group":group(&a,&id),"at":snapshot(&a,&id)["at"]}),
        )
        .await?;
    until(async || Ok(a.root.join("beta-maild.peer.group").exists())).await?;
    sleep(Duration::from_millis(800)).await;
    assert_eq!(calls(&a, GROUP), 2);
    assert!(a.db().query_row(
        "SELECT count(*)=0 FROM chat_mesh_owed WHERE node='gamma'",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    sleep(Duration::from_millis(1500)).await;
    assert_eq!(calls(&a, GROUP), 2);
    fs::remove_file(stall)?;
    Ok(())
}
