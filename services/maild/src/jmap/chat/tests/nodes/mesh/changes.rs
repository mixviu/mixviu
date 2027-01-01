// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_full_group_mailbox_delays_only_its_copy() -> Result<()> {
    let (a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let mut join = add(&id);
    join["add"] = json!(["d@gamma.example.com"]);
    a.send("a", &join).await?;
    count(&c, "d", &id, 1).await?;
    a.send("a", &line(&id, &"x".repeat(12000))).await?;
    count(&c, "c", &id, 3).await?;
    fs::write(a.root.join("fast-clock"), "")?;
    fs::write(c.root.join("fast-clock"), "")?;
    for (source, who, text, total) in [(&a, "a", "wait remote", 4), (&c, "d", "wait local", 5)] {
        c.db()
            .execute("UPDATE accounts SET quota=8192 WHERE email=?1", [C])?;
        let request = line(&id, text);
        source.send(who, &request).await?;
        until(async || {
            Ok(source
                .lines(who, &id)
                .await?
                .as_array()
                .unwrap()
                .iter()
                .any(|row| {
                    row["text"] == text
                        && row["copies"]["missing"].as_array().is_some_and(|copies| {
                            copies.iter().any(|copy| {
                                copy["email"] == C
                                    && copy["state"] == "waiting"
                                    && copy["reason"]["code"] == "mailboxFull"
                            })
                        })
                }))
        })
        .await?;
        assert_eq!(
            c.lines("c", &id).await?.as_array().unwrap().len(),
            total - 1
        );
        c.db()
            .execute("UPDATE accounts SET quota=0 WHERE email=?1", [C])?;
        count(&c, "c", &id, total).await?;
        until(async || {
            Ok(source
                .lines(who, &id)
                .await?
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["text"] == text && row["state"] == "delivered"))
        })
        .await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn deleting_a_mailbox_settles_its_waiting_group_copy_and_seat() -> Result<()> {
    let (a, b, c, _tmp) = trio_fixture(true).await?;
    let id = open(&a, &b, &c).await?;
    let person = who(&b, B);
    c.send("c", &line(&id, &"x".repeat(12000))).await?;
    count(&b, "b", &id, 2).await?;
    b.db()
        .execute("UPDATE accounts SET quota=8192 WHERE email=?1", [B])?;
    let sent = c.send("c", &line(&id, "waiting for Beta")).await?;
    let copy = || async {
        let lines = c.lines("c", &id).await?;
        Ok::<_, anyhow::Error>(
            lines
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["lineId"] == sent["lineId"])
                .and_then(|row| row["copies"]["missing"].as_array())
                .and_then(|copies| copies.iter().find(|copy| copy["email"] == B))
                .cloned()
                .unwrap_or_default(),
        )
    };
    until(async || {
        let copy = copy().await?;
        Ok(copy["state"] == "waiting" && copy["reason"]["code"] == "mailboxFull")
    })
    .await?;
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 2);
    let items = json!({"sides":["past"],"show":["chat"]});
    let before = c.api("c", "Item/query", items.clone()).await?;
    assert_eq!(before["past"]["rows"][0]["id"], id);
    assert!(
        before["past"]["rows"][0]["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|seat| seat["email"] == B)
    );
    fs::write(c.root.join("fast-clock"), "")?;
    b.client()
        .call_with_headers(
            "maild",
            "maild.props.delete",
            &[
                ("namespace".into(), "accounts".into()),
                ("key".into(), B.into()),
            ]
            .into(),
            "",
        )
        .await?;
    until(async || {
        let seat_left = |node| {
            snapshot(node, &id)["seats"]
                .as_array()
                .is_some_and(|seats| {
                    seats
                        .iter()
                        .any(|seat| seat["who"] == person && seat["left"] == 2)
                })
        };
        Ok(seat_left(&a)
            && seat_left(&c)
            && matches!(copy().await?["state"].as_str(), Some("dropped" | "gone")))
    })
    .await?;
    let after = c.api("c", "Item/query", items).await?;
    assert_ne!(after["states"]["Chat"], before["states"]["Chat"]);
    assert_eq!(after["past"]["total"], 1);
    assert_eq!(after["past"]["rows"][0]["id"], id);
    assert!(
        !after["past"]["rows"][0]["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|seat| seat["email"] == B)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_08_leaving_text_and_rule_12_last_node_hears_each_change() -> Result<()> {
    let (a, b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    c.mail.stop();
    a.send("a", &add(&id)).await?;
    count(&b, "d", &id, 1).await?;
    remove(&b, "b", &id, C).await?;
    count(&a, "a", &id, 3).await?;
    c.start("").await?;
    count(&c, "c", &id, 3).await?;
    until(async || Ok(c.lines("c", &id).await?[2]["text"] == "left")).await?;
    assert_eq!(c.lines("c", &id).await?[1]["event"]["add"][0]["email"], D);
    remove(&b, "d", &id, D).await?;
    until(async || Ok(a.lines("a", &id).await?[3]["text"] == "left")).await?;
    assert_eq!(snapshot(&c, &id)["at"]["revision"], 3);
    assert_eq!(
        c.api("c", "Chat/get", json!({})).await?["list"][0]["left"],
        true
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_11_removed_key_reported_again_after_home_restore() -> Result<()> {
    let (mut a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let before = backup(&mut a).await?;
    let key = who(&b, B);
    b.mail.stop();
    b.db().execute_batch("PRAGMA foreign_keys=ON; DELETE FROM account_tokens WHERE account_id IN (SELECT id FROM accounts WHERE email='b@beta.example.com'); DELETE FROM accounts WHERE email='b@beta.example.com'")?;
    b.start("").await?;
    assert_ne!(key, who(&b, B));
    count(&c, "c", &id, 2).await?;
    restore(&mut a, &before).await?;
    until(async || {
        Ok(snapshot(&a, &id)["seats"].as_array().is_some_and(|ps| {
            ps.iter()
                .any(|m| m["who"]["key"] == key["key"] && m["left"].is_number())
        }))
    })
    .await?;
    assert_eq!(b.api("b", "Chat/get", json!({})).await?["list"], json!([]));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn removal_report_waits_for_neighbour_to_be_added_back() -> Result<()> {
    let (a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let key = who(&b, B);
    b.neighbours(json!(["gamma"])).await?;
    until(async || Ok(b.nodes().await?["node"] == "gamma")).await?;
    b.db().execute_batch("PRAGMA foreign_keys=ON; DELETE FROM account_tokens WHERE account_id IN (SELECT id FROM accounts WHERE email='b@beta.example.com'); DELETE FROM accounts WHERE email='b@beta.example.com'")?;
    let pending = || -> Result<bool> {
        Ok(b.db().query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_mesh_removed WHERE chat_id=?1 AND member_key=?2)",
            [id.as_str().unwrap(), key["key"].as_str().unwrap()],
            |r| r.get(0),
        )?)
    };
    until(async || pending()).await?;
    sleep(Duration::from_millis(1200)).await;
    assert!(pending()?);
    let refused: i64 = b.db().query_row(
        "SELECT count(*) FROM chat_peer_history WHERE node='alpha' AND action=?1 AND reason='removed'",
        [LIST],
        |r| r.get(0),
    )?;
    assert_eq!(refused, 0);
    b.neighbours(json!(["alpha", "gamma"])).await?;
    until(async || Ok(!pending()?)).await?;
    assert!(
        snapshot(&a, &id)["seats"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["who"]["key"] == key["key"] && m["left"].is_number())
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_02_step_past_and_rule_06_end_after_home_restore() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let empty = backup(&mut a).await?;
    let id = open(&a, &b, &c).await?;
    let some = backup(&mut a).await?;
    b.send("b", &add(&id)).await?;
    count(&c, "c", &id, 2).await?;
    restore(&mut a, &some).await?;
    count(&c, "c", &id, 3).await?;
    assert_eq!(snapshot(&c, &id)["at"]["revision"], 3);
    assert_eq!(snapshot(&c, &id)["seats"].as_array().unwrap().len(), 3);
    restore(&mut a, &empty).await?;
    until(async || Ok(snapshot(&b, &id)["ended"] == true && snapshot(&c, &id)["ended"] == true))
        .await?;
    assert!(snapshot(&a, &id).is_null());
    let response = b
        .api(
            "b",
            "Email/set",
            json!({"create":{"m":{(PROPERTY):line(&id,"after")}}}),
        )
        .await?;
    assert!(response.to_string().contains("ended"), "{response}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_20_back_after_member_restore_quiet() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let before = backup(&mut b).await?;
    a.send("a", &add(&id)).await?;
    until(async || Ok(b.lines("b", &id).await?[1]["text"] == "added")).await?;
    until(async || Ok(a.lines("a", &id).await?[1]["state"] == "delivered")).await?;
    restore(&mut b, &before).await?;
    count(&b, "b", &id, 2).await?;
    count(&b, "d", &id, 1).await?;
    assert_eq!(snapshot(&a, &id)["at"], snapshot(&b, &id)["at"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_09_ordinary_passes_undecided_change() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    a.start("mesh-consented").await?;
    let proposal = add(&id);
    let _ = b.send("b", &proposal).await?;
    pause(&a, "mesh-consented").await?;
    b.send("b", &line(&id, "before")).await?;
    until(async || Ok(c.lines("c", &id).await?[1]["text"] == "before")).await?;
    a.start("").await?;
    count(&c, "c", &id, 3).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn pending_change_waits_for_home_clock_and_ends_uncertain_on_removal() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    a.mail.stop();
    for n in [&a, &b] {
        fs::write(n.root.join("capture"), "")?;
    }
    a.start("mesh-decided").await?;
    // Count the attempt that loses its answer after the home commits.
    // A request carrying the previous process ID can first get a session reply.
    let mut session = Value::Null;
    until(async || {
        let Some(hello) = captured(&a, "beta", HELLO) else {
            return Ok(false);
        };
        session = hello["mine"].clone();
        Ok(session.is_string()
            && captured(&b, "alpha", &format!("{HELLO}.answer"))
                .is_some_and(|answer| answer["session"] == session))
    })
    .await?;
    trace(&b)?;
    fs::write(b.root.join("stall-alpha-maild.peer.hello"), "")?;
    let sent = b.send("b", &add(&id)).await?;
    pause(&a, "mesh-decided").await?;
    a.mail.stop();
    until(async || Ok(b.nodes().await?["awaySince"].is_number())).await?;
    sleep(Duration::from_millis(1400)).await;
    let calls = fs::read_to_string(b.root.join("calls"))?;
    assert_eq!(calls.lines().filter(|cmd| *cmd == CHANGE).count(), 1);
    assert_eq!(captured(&b, "alpha", CHANGE).unwrap()["for"], session);
    b.neighbours(json!(["gamma"])).await?;
    until(
        async || Ok(b.lines("b", &id).await?[1]["reason"]["code"] == "homeRemovedMayHaveChanged"),
    )
    .await?;
    let rows = b.lines("b", &id).await?;
    assert_eq!(rows[1]["lineId"], sent["lineId"]);
    assert_eq!(rows[1]["reason"]["node"], "alpha");
    assert_eq!(
        rows[1]["reason"]["message"],
        "The neighbour connection with alpha was removed. That server may already have made the change."
    );
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_notice_refused_by_the_neighbour_is_owed_again_after_a_greeting() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let ids = [open(&a, &b, &c).await?, open(&a, &b, &c).await?];
    a.mail.stop();
    fs::write(a.root.join("capture"), "")?;
    a.start("").await?;
    let answer = format!("{HELLO}.answer");
    until(async || Ok(captured(&a, "beta", &answer).is_some_and(|v| v["session"].is_string())))
        .await?;
    let session = captured(&a, "beta", &answer).unwrap()["session"].clone();
    fs::remove_file(a.root.join(format!("beta-{answer}")))?;
    // Only the greeting can restore the owed notice. A retry of the
    // membership line could otherwise fetch the list itself.
    fs::write(a.root.join(format!("lose-beta-{LINE}")), "")?;
    until(async || {
        Ok(a.db().query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM chat_mesh_owed WHERE node='beta')",
            [],
            |r| r.get(0),
        )?)
    })
    .await?;
    b.neighbours(json!(["gamma"])).await?;
    fs::write(a.root.join("before-group-notice-beta"), "")?;
    remove(&a, "a", &ids[0], C).await?;
    let held = a.root.join("before-group-notice-beta.held");
    until(async || Ok(held.exists())).await?;
    remove(&a, "a", &ids[1], C).await?;
    assert_eq!(
        a.db().query_row(
            "SELECT count(*) FROM chat_mesh_owed WHERE node='beta'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    fs::remove_file(held)?;
    let refused = || -> Result<bool> {
        Ok(a.db().query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_peer_history WHERE node='beta' AND action=?1
             AND reason='notNeighbour') AND NOT EXISTS(SELECT 1 FROM chat_mesh_owed
             WHERE node='beta')",
            [GROUP],
            |r| r.get(0),
        )?)
    };
    until(async || refused()).await?;
    for id in &ids {
        assert_eq!(snapshot(&b, id)["at"]["revision"], 1);
    }
    // Hold Alpha's next greeting until it times out. Beta's real return
    // arrives while that greeting owns the reservation.
    let stall = a.root.join(format!("stall-beta-{HELLO}"));
    fs::write(&stall, "")?;
    fs::write(b.root.join("capture"), "")?;
    fs::remove_file(a.root.join(format!("beta-{HELLO}")))?;
    a.neighbours(json!(["gamma"])).await?;
    until(async || Ok(a.nodes().await?["node"] == "gamma")).await?;
    a.neighbours(json!(["beta", "gamma"])).await?;
    until(async || Ok(captured(&a, "beta", HELLO).is_some())).await?;
    b.neighbours(json!(["alpha", "gamma"])).await?;
    until(async || Ok(captured(&b, "alpha", &answer).is_some())).await?;
    // The away timer can also ask Beta. Hold its reply so only the greeting
    // requested by the pending report can put the owed notices back.
    fs::write(a.root.join("rearm"), "")?;
    fs::remove_file(stall)?;
    until(async || Ok(captured(&a, "beta", &answer).is_some())).await?;
    assert!(a.db().query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_peer_history
         WHERE node='beta' AND action=?1 AND reason='away')",
        [HELLO],
        |r| r.get::<_, bool>(0),
    )?);
    assert_eq!(captured(&a, "beta", &answer).unwrap()["session"], session);
    for id in &ids {
        until(async || Ok(snapshot(&b, id)["at"] == snapshot(&a, id)["at"])).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_change_refused_by_the_home_ends_with_its_decision_unknown() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    a.start("mesh-decided").await?;
    let proposal = add(&id);
    let (reply, ()) = tokio::try_join!(b.send("b", &proposal), async {
        pause(&a, "mesh-decided").await?;
        assert_eq!(snapshot(&a, &id)["at"]["revision"], 2);
        a.neighbours(json!(["gamma"])).await
    })?;
    until(async || {
        let rows = b.lines("b", &id).await?;
        Ok(rows.as_array().unwrap().iter().any(|row| {
            row["lineId"] == reply["lineId"] && row["reason"]["code"] == "homeRemovedMayHaveChanged"
        }))
    })
    .await?;
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn legacy_neighbours_only_get_pair_calls_until_they_upgrade() -> Result<()> {
    let (mut a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let a_legacy = a.root.join("legacy-for-beta");
    let b_legacy = b.root.join("legacy-for-alpha");
    a.mail.stop();
    b.mail.stop();
    fs::write(&a_legacy, "")?;
    fs::write(&b_legacy, "")?;
    for server in [&a, &b] {
        fs::write(server.root.join("capture"), "")?;
    }
    tokio::try_join!(a.start(""), b.start(""))?;
    for (server, peer) in [(&a, "beta"), (&b, "alpha")] {
        until(async || {
            Ok(captured(server, peer, &format!("{HELLO}.answer"))
                .is_some_and(|answer| answer == json!({"allowed":true})))
        })
        .await?;
    }
    let pair = a.send("a", &start(B, "pair during rollback")).await?;
    count(&b, "b", &pair["chatId"], 1).await?;
    fs::remove_file(a.root.join(format!("beta-{LINE}")))?;
    let text = "group during rollback";
    a.send("a", &line(&id, text)).await?;
    until(async || {
        Ok(a.lines("a", &id).await?[1]["copies"]["missing"][0]["reason"]["code"] == "update")
    })
    .await?;
    b.send("b", &add(&id)).await?;
    remove(&a, "a", &id, C).await?;
    for (server, peer, commands) in [
        (&a, "beta", &[GROUP, LINE][..]),
        (&b, "alpha", &[CHANGE, LIST][..]),
    ] {
        for command in commands {
            assert!(
                !server.root.join(format!("{peer}-{command}")).exists(),
                "{peer} received {command}"
            );
        }
    }
    fs::remove_file(a_legacy)?;
    fs::remove_file(b_legacy)?;
    b.start("").await?;
    count(&b, "d", &id, 1).await?;
    until(async || {
        Ok(b.lines("b", &id)
            .await?
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["text"] == text))
    })
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn owed_notice_asks_again_after_a_failed_initial_hello() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    a.mail.stop();
    let id = id.as_str().unwrap();
    a.db().execute(
        "INSERT OR REPLACE INTO chat_mesh_owed SELECT chat_id,'beta',revision,tag,NULL
         FROM chat_mesh WHERE chat_id=?1",
        [id],
    )?;
    fs::write(a.root.join("capture"), "")?;
    let loss = a.root.join(format!("lose-beta-{HELLO}"));
    fs::write(&loss, "")?;
    a.start("").await?;
    until(async || {
        Ok(a.db().query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_peer_history WHERE node='beta' AND action=?1 AND reason='later')",
            [HELLO],
            |r| r.get(0),
        )?)
    })
    .await?;
    fs::remove_file(loss)?;
    until(async || {
        Ok(a.db().query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM chat_mesh_owed WHERE chat_id=?1 AND node='beta')",
            [id],
            |r| r.get(0),
        )?)
    })
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn test_12_kill_between_group_transactions() -> Result<()> {
    for point in [
        "mesh-authored",
        "mesh-consented",
        "mesh-decided",
        "mesh-answer",
        "mesh-routed",
        "mesh-installed",
        "mesh-divider",
        "mesh-before-file",
        "mesh-filed",
    ] {
        println!("kill at {point}");
        let (mut a, mut b, mut c, _tmp) = trio().await?;
        let id = open(&a, &b, &c).await?;
        let home = matches!(point, "mesh-consented" | "mesh-decided");
        let actor = matches!(point, "mesh-authored" | "mesh-answer" | "mesh-routed");
        let ordinary = matches!(point, "mesh-before-file" | "mesh-filed");
        let msg = if ordinary {
            line(&id, "ordinary")
        } else {
            add(&id)
        };
        if actor {
            b.start(point).await?
        } else if home {
            a.start(point).await?
        } else {
            c.start(point).await?
        }
        let target = if actor {
            &b
        } else if home {
            &a
        } else {
            &c
        };
        tokio::select! {
          status=pause(target,point)=>status?,
          answer=b.send("b",&msg)=>{println!("{answer:?}");pause(target,point).await?;}
        }
        if actor {
            b.start("").await?
        } else if home {
            a.start("").await?
        } else {
            c.start("").await?
        }
        for (n, w) in [(&a, "a"), (&b, "b"), (&c, "c")] {
            until(async || Ok(n.lines(w, &id).await?[1]["text"] == msg["text"])).await?;
            assert_eq!(
                n.lines(w, &id).await?.as_array().unwrap().len(),
                2,
                "{point}"
            );
        }
        assert_eq!(
            snapshot(&a, &id)["at"]["revision"],
            if ordinary { 1 } else { 2 }
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_01_new_tag_and_rule_19_both_histories_at_one_number() -> Result<()> {
    let (mut a, mut b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let before = backup(&mut a).await?;
    a.send("a", &add(&id)).await?;
    until(async || Ok(a.lines("a", &id).await?[1]["state"] == "delivered")).await?;
    let lost = snapshot(&b, &id)["at"].clone();
    b.mail.stop();
    c.mail.stop();
    restore(&mut a, &before).await?;
    remove(&a, "a", &id, C).await?;
    let reused = snapshot(&a, &id)["at"].clone();
    assert_eq!(lost["revision"], reused["revision"]);
    assert_ne!(lost["tag"], reused["tag"]);
    b.start("").await?;
    count(&b, "b", &id, 4).await?;
    let lines = b.lines("b", &id).await?;
    assert_eq!(lines[1]["event"]["add"][0]["email"], D);
    assert_eq!(lines[2]["event"]["remove"][0]["email"], C);
    assert_eq!(lines[3]["text"], "restored");
    assert_eq!(snapshot(&b, &id)["at"]["revision"], 3);
    b.start("").await?;
    count(&b, "b", &id, 4).await?;
    Ok(())
}
