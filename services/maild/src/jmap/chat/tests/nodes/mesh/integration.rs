// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

async fn switch_chat(n: &Node, address: &str, enabled: bool) -> Result<()> {
    n.client()
        .call_with_headers(
            "maild",
            "maild.props.set",
            &[
                ("namespace".into(), "accounts".into()),
                ("key".into(), address.into()),
                ("merge".into(), "patch".into()),
            ]
            .into(),
            &json!({"chat":enabled}).to_string(),
        )
        .await?;
    Ok(())
}

fn fixture_chat(n: &Node, address: &str, enabled: bool) -> Result<()> {
    assert_eq!(
        n.db().execute(
            "UPDATE accounts SET chat=?1 WHERE email=?2",
            params![enabled, address]
        )?,
        1
    );
    Ok(())
}

fn mail_set(n: &Node, address: &str) -> Result<Connection> {
    let account = n
        .db()
        .query_row("SELECT id FROM accounts WHERE email=?1", [address], |r| {
            r.get(0)
        })?;
    let set = crate::mailstore::account_id_to_setid(account);
    Ok(Connection::open_with_flags(
        n.root
            .join("mds/containers")
            .join(set.0.to_string())
            .join("data.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

fn first_refusal(db: &Connection, id: &Value) -> Result<Option<i64>> {
    Ok(db.query_row(
        "SELECT min(request->>'$.firstNotAllowed') FROM mail_chat_mesh WHERE chat_id=?1",
        [id.as_str()],
        |r| r.get(0),
    )?)
}

async fn discard_as_beta(b: &Node, id: &Value, sent: &Value) -> Result<Value> {
    let id = id.as_str().unwrap();
    Ok(b.api(
        "b",
        "Chat/set",
        json!({"update":{(id):{"discard":sent["lineId"]}}}),
    )
    .await?["updated"][id]["discard"]
        .clone())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn an_unenforced_local_broker_does_not_make_a_try_or_start_the_week() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let group = open(&a, &b, &c).await?;
    let pair = b.send("b", &start(A, "pair start")).await?["chatId"].clone();
    count(&a, "a", &pair, 1).await?;
    until(async || Ok(b.lines("b", &pair).await?[0]["state"] == "delivered")).await?;

    b.start("mesh-authored").await?;
    let change = add(&group);
    tokio::select! {
        ready = pause(&b, "mesh-authored") => ready?,
        result = b.send("b", &change) => anyhow::bail!("change did not pause: {result:?}"),
    }
    b.mail.stop();
    let path = b.root.join("etc/node.conf.mix");
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["noded"]["remote_policy"] = json!("observe");
    fs::write(&path, config.to_string())?;
    trace(&b)?;
    b.broker_with("observe", false).await?;
    b.start("").await?;

    let pair_discard = line(&pair, "discard this pair copy");
    let group_discard = line(&group, "discard these group copies");
    b.send("b", &pair_discard).await?;
    b.send("b", &group_discard).await?;
    let db = mail_set(&b, B)?;
    let settled = |sent: &Value| -> Result<(i64, i64, i64)> {
        Ok(db.query_row(
            "SELECT count(*),COALESCE(sum(a.tries),0),COALESCE(min(a.flight_seq),0)
             FROM mail_chat_attempts a JOIN mail_chat_line_info i USING(chat_id,seq)
             WHERE i.sent_id=?1 AND a.reason='later' AND a.flight IS NULL",
            [sent["lineId"].as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    };
    until(async || Ok(settled(&pair_discard)?.0 == 1 && settled(&group_discard)?.0 == 2)).await?;
    assert_eq!(settled(&pair_discard)?.1, 0);
    assert_eq!(settled(&group_discard)?.1, 0);
    assert_eq!(first_refusal(&db, &group)?, None);
    assert_eq!(calls(&b, LINE), 0);
    assert_eq!(calls(&b, CHANGE), 0);
    assert_eq!(
        discard_as_beta(&b, &pair, &pair_discard).await?,
        "discarded"
    );
    assert_eq!(
        discard_as_beta(&b, &group, &group_discard).await?,
        "discarded"
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM mail_chat_withdrawals", [], |r| r
            .get::<_, i32>(0))?,
        0
    );
    assert_eq!(calls(&b, WITHDRAW), 0);

    let pair_waiting = line(&pair, "pair after enforce");
    let group_waiting = line(&group, "group after enforce");
    b.send("b", &pair_waiting).await?;
    b.send("b", &group_waiting).await?;
    until(async || Ok(settled(&pair_waiting)?.2 >= 2 && settled(&group_waiting)?.2 >= 2)).await?;
    assert_eq!(settled(&pair_waiting)?.1, 0);
    assert_eq!(settled(&group_waiting)?.1, 0);
    assert_eq!(first_refusal(&db, &group)?, None);
    assert_eq!(snapshot(&a, &group)["at"]["revision"], 1);

    b.mail.stop();
    config["noded"]["remote_policy"] = json!("enforce");
    fs::write(&path, config.to_string())?;
    b.broker_with("enforce", false).await?;
    b.start("").await?;
    count(&a, "a", &pair, 2).await?;
    count(&a, "a", &group, 3).await?;
    count(&c, "c", &group, 3).await?;
    count(&b, "d", &group, 1).await?;
    assert_eq!(snapshot(&a, &group)["at"]["revision"], 2);
    assert_eq!(a.lines("a", &pair).await?[1]["text"], pair_waiting["text"]);
    let rows = a.lines("a", &group).await?;
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|r| r["text"] == group_waiting["text"])
    );
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|r| r["text"] == change["text"])
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_local_session_failure_does_not_decide_consent() -> Result<()> {
    let (a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let missing = a.root.join("no-session-gamma-maild.peer.consent");
    fs::write(a.root.join("capture"), "")?;
    fs::write(&missing, "")?;
    let change = add(&id);
    let sent = a.send("a", &change).await?;
    let db = a.db();
    let decision = || -> Result<bool> {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_mesh_decisions WHERE chat_id=?1 AND line_id=?2)",
            [id.as_str(), change["lineId"].as_str()],
            |r| r.get(0),
        )?)
    };
    assert_eq!(sent["state"], "waiting");
    assert!(!decision()?);
    assert!(captured(&a, "gamma", "maild.peer.consent").is_none());
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 1);

    fs::remove_file(missing)?;
    count(&b, "d", &id, 1).await?;
    assert!(decision()?);
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_home_without_members_refuses_for_a_removed_neighbour() -> Result<()> {
    use rusqlite::OptionalExtension;
    let (a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    remove(&a, "a", &id, A).await?;
    until(async || Ok(snapshot(&b, &id)["at"]["revision"] == 2)).await?;
    a.neighbours(json!(["beta"])).await?;
    let change = add(&id);
    b.send("b", &change).await?;
    let db = a.db();
    until(async || {
        let verdict: Option<String> = db
            .query_row(
                "SELECT answer FROM chat_mesh_decisions WHERE chat_id=?1 AND line_id=?2",
                [id.as_str(), change["lineId"].as_str()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(verdict) = verdict else {
            return Ok(false);
        };
        let verdict: Value = serde_json::from_str(&verdict)?;
        assert_eq!(verdict["reason"], "consent");
        assert_eq!(verdict["node"], "gamma");
        Ok(true)
    })
    .await?;
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_late_change_ends_after_the_off_recipient_skipped_its_divider() -> Result<()> {
    let (a, mut b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    fixture_chat(&c, C, false)?;
    b.start("mesh-authored").await?;
    let change = add(&id);
    tokio::select! {
        ready = pause(&b, "mesh-authored") => ready?,
        result = b.send("b", &change) => anyhow::bail!("change did not pause: {result:?}"),
    }
    b.mail.stop();
    fixture_chat(&b, B, false)?;
    fs::write(b.root.join("capture"), "")?;
    fs::write(b.root.join(format!("lose-gamma-{HELLO}")), "")?;
    b.start("").await?;
    let key = who(&c, C);
    until(async || {
        let at = snapshot(&c, &id)["at"].clone();
        if at["revision"] != 2 {
            return Ok(false);
        }
        Ok(c.db().query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM chat_mesh_dividers
             JOIN chat_mesh_log USING(position) WHERE chat_id=?1 AND tag=?2 AND member_key=?3)",
            [id.as_str(), at["tag"].as_str(), key["key"].as_str()],
            |r| r.get(0),
        )?)
    })
    .await?;
    c.mail.stop();
    fixture_chat(&c, C, true)?;
    fs::write(c.root.join("capture"), "")?;
    fs::write(c.root.join(format!("lose-beta-{HELLO}")), "")?;
    fs::write(c.root.join("before-session"), "")?;
    c.start("").await?;
    let mut session = Value::Null;
    until(async || {
        session = captured(&c, "beta", HELLO).unwrap_or_default()["mine"].clone();
        Ok(session.is_string())
    })
    .await?;
    fixture_chat(&b, B, true)?;
    let held = c.root.join("before-session.held");
    until(async || Ok(held.exists())).await?;
    let first = captured(&b, "gamma", LINE).expect("the first line request");
    assert_eq!(first["line"]["id"], change["lineId"]);
    assert_ne!(first["for"], session);
    fs::remove_file(held)?;
    until(async || {
        Ok(b.lines("b", &id).await?[1]["copies"]["missing"]
            == json!([{"email":C,"state":"dropped","reason":{"code":"dividerGone","node":"gamma"}}]))
    }).await?;
    let retry = captured(&b, "gamma", LINE).expect("the line retried in Gamma's session");
    assert_eq!(retry["line"]["id"], change["lineId"]);
    assert_eq!(retry["for"], session);
    assert!(b.db().query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM chat_people WHERE address=?1 AND last_answer='unavailable')",
        [C],
        |r| r.get::<_, bool>(0)
    )?);
    let db = mail_set(&b, B)?;
    assert_eq!(
        db.query_row(
            "SELECT a.tries FROM mail_chat_attempts a JOIN mail_chat_line_info i USING(chat_id,seq)
         WHERE i.sent_id=?1 AND a.member_key=?2",
            [change["lineId"].as_str(), key["key"].as_str()],
            |r| r.get::<_, i64>(0),
        )?,
        1
    );
    trace(&b)?;
    assert_eq!(discard_as_beta(&b, &id, &change).await?, "delivered");
    assert_eq!(calls(&b, WITHDRAW), 0);
    assert_eq!(
        db.query_row("SELECT count(*) FROM mail_chat_withdrawals", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    b.send("b", &line(&id, "after switching on")).await?;
    count(&c, "c", &id, 2).await?;
    let lines = c.lines("c", &id).await?;
    assert_eq!(lines[0]["text"], "start");
    assert_eq!(lines[1]["text"], "after switching on");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_locked_seat_can_stay_but_a_locked_mailbox_cannot_join() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    b.db()
        .execute("UPDATE accounts SET password='!unused' WHERE email=?1", [B])?;
    a.send("a", &add(&id)).await?;
    count(&b, "d", &id, 1).await?;
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 2);
    let people = json!([who(&a, A), who(&b, B)]);
    let group = group(&a, &id);
    a.mail.stop();
    let peer = a.connect("maild").await?;
    let refused = peer.client().call(BETA, "maild.peer.consent",
        json!({"v":1,"kind":"group","group":group,"people":people,"joining":[people[1]["key"]]})).await?;
    assert_eq!(refused, json!({"yes":false}));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_local_off_seat_explains_the_dropped_copy_only_to_the_author() -> Result<()> {
    let (a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let local = "d@alpha.example.com";
    let mut change = add(&id);
    change["add"] = json!([local]);
    a.send("a", &change).await?;
    count(&a, "d", &id, 1).await?;
    fixture_chat(&a, local, false)?;
    let sent = line(&id, "local copy off");
    a.send("a", &sent).await?;
    until(async || {
        Ok(a.lines("a", &id).await?[2]["copies"]["missing"]
            == json!([{"email":local,"state":"dropped","reason":chat_disabled_reason()}]))
    })
    .await?;
    count(&b, "b", &id, 3).await?;
    let remote = b.lines("b", &id).await?;
    assert_eq!(remote[2]["text"], "local copy off");
    assert!(remote[2]["copies"].is_null());
    // The refusal is final: this copy did not arrive, so nothing is withdrawn.
    assert_eq!(a.discard(&id, &sent).await?, "delivered");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn discarding_an_off_authors_copy_counts_only_real_attempts() -> Result<()> {
    let (mut a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let removed = remove(&a, "a", &id, C).await?;
    until(async || {
        Ok(a.lines("a", &id)
            .await?
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["lineId"] == removed["lineId"] && row["state"] == "delivered"))
    })
    .await?;

    a.start("mesh-authored").await?;
    let unsent = line(&id, "never attempted");
    tokio::select! {
        ready = pause(&a, "mesh-authored") => ready?,
        result = a.send("a", &unsent) => anyhow::bail!("line did not pause: {result:?}"),
    }
    a.mail.stop();
    fixture_chat(&a, A, false)?;
    trace(&a)?;
    let settled = a.root.join("mesh-forward-settled");
    fs::write(&settled, "")?;
    a.start("").await?;
    let held = settled.with_extension("held");
    until(async || Ok(held.exists())).await?;
    let mail_set = mail_set(&a, A)?;
    let attempt = mail_set.query_row(
        "SELECT a.tries,a.reason FROM mail_chat_attempts a JOIN mail_chat_line_info i USING(chat_id,seq)
         WHERE i.sent_id=?1", [unsent["lineId"].as_str()], |r| Ok((r.get::<_,i32>(0)?,r.get::<_,String>(1)?)),
    )?;
    assert_eq!(attempt, (0, "locked".into()));
    assert_eq!(calls(&a, LINE), 0);
    fixture_chat(&a, A, true)?;
    assert_eq!(a.discard(&id, &unsent).await?, "discarded");
    assert_eq!(
        mail_set.query_row("SELECT count(*) FROM mail_chat_withdrawals", [], |r| r
            .get::<_, i32>(0))?,
        0
    );
    fs::remove_file(&held)?;
    count(&b, "b", &id, 2).await?;

    b.start("mesh-before-file").await?;
    let attempted = line(&id, "attempted once");
    fs::write(settled, "")?;
    a.send("a", &attempted).await?;
    pause(&b, "mesh-before-file").await?;
    fixture_chat(&a, A, false)?;
    b.mail.stop();
    until(async || Ok(held.exists())).await?;
    assert_eq!(
        mail_set.query_row(
            "SELECT a.tries FROM mail_chat_attempts a JOIN mail_chat_line_info i USING(chat_id,seq)
         WHERE i.sent_id=?1",
            [attempted["lineId"].as_str()],
            |r| r.get::<_, i32>(0),
        )?,
        1
    );
    a.neighbours(json!(["gamma"])).await?;
    fs::remove_file(held)?;
    until(async || {
        Ok(mail_set.query_row(
            "SELECT a.tries=1 AND a.reason='removed' AND c.state='dropped'
             FROM mail_chat_attempts a JOIN mail_chat_line_info i USING(chat_id,seq)
             JOIN mail_chat_copies c USING(chat_id,seq,member_key) WHERE i.sent_id=?1",
            [attempted["lineId"].as_str()],
            |r| r.get::<_, bool>(0),
        )?)
    })
    .await?;
    fixture_chat(&a, A, true)?;
    assert_eq!(a.discard(&id, &attempted).await?, "mayHaveArrived");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn an_off_member_keeps_the_list_without_replaying_lines() -> Result<()> {
    let (a, b, _c, _tmp) = trio_fixture(true).await?;
    let id = a
        .send(
            "a",
            &json!({"to":[B,D],"text":"start","lineId":Uuid::new_v4()}),
        )
        .await?["chatId"]
        .clone();
    count(&b, "b", &id, 1).await?;
    count(&b, "d", &id, 1).await?;
    until(async || Ok(a.lines("a", &id).await?[0]["state"] == "delivered")).await?;
    switch_chat(&b, B, false).await?;
    a.send("a", &line(&id, "while off")).await?;
    count(&b, "d", &id, 2).await?;
    until(async || {
        Ok(a.lines("a", &id).await?[1]["copies"]["missing"]
            == json!([{"email":B,"state":"dropped","reason":{"code":"unavailable","node":"beta"}}]))
    })
    .await?;
    assert!(a.db().query_row(
        "SELECT last_answer='unavailable' FROM chat_people WHERE address=?1",
        [B],
        |r| r.get::<_, bool>(0)
    )?);
    let new_seat = "d@alpha.example.com";
    let mut change = add(&id);
    change["add"] = json!([new_seat]);
    a.send("a", &change).await?;
    count(&a, "d", &id, 1).await?;
    until(async || Ok(snapshot(&b, &id)["at"] == snapshot(&a, &id)["at"])).await?;
    switch_chat(&b, B, true).await?;
    let list = b.api("b", "Chat/get", json!({"ids":[id]})).await?;
    assert_eq!(list["list"][0]["revision"], 2);
    assert!(
        list["list"][0]["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["email"] == new_seat)
    );
    a.send("a", &line(&id, "after switching on")).await?;
    count(&b, "b", &id, 2).await?;
    let lines = b.lines("b", &id).await?;
    assert_eq!(lines[0]["text"], "start");
    assert_eq!(lines[1]["text"], "after switching on");
    until(async || {
        Ok(a.db().query_row(
            "SELECT last_answer IS NULL FROM chat_people WHERE address=?1",
            [B],
            |r| r.get::<_, bool>(0),
        )?)
    })
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn an_off_author_waits_to_send_but_the_home_settles_the_change() -> Result<()> {
    let (a, b, c, _tmp) = trio_fixture(true).await?;
    let id = open(&a, &b, &c).await?;
    fs::write(b.root.join("fast-clock"), "")?;
    fs::write(b.root.join("capture"), "")?;
    let line_loss = b.root.join(format!("lose-alpha-{LINE}"));
    let change_loss = b.root.join(format!("lose-alpha-{CHANGE}"));
    fs::write(&line_loss, "")?;
    fs::write(&change_loss, "")?;
    let ordinary = line(&id, "from the author");
    let change = add(&id);
    b.send("b", &ordinary).await?;
    b.send("b", &change).await?;
    until(async || {
        Ok(captured(&b, "alpha", LINE).is_some() && captured(&b, "alpha", CHANGE).is_some())
    })
    .await?;
    switch_chat(&b, B, false).await?;
    trace(&b)?;
    fs::remove_file(line_loss)?;
    fs::remove_file(change_loss)?;
    until(async || {
        Ok(snapshot(&a, &id)["at"]["revision"] == 2
            && b.nodes().await?["reasons"]["locked"].as_i64().unwrap_or(0) > 0)
    })
    .await?;
    assert_eq!(calls(&b, LINE), 0);
    let held = a.lines("a", &id).await?;
    assert!(
        !held
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["text"] == "from the author")
    );
    until(async || Ok(snapshot(&c, &id)["at"]["revision"] == 2)).await?;
    switch_chat(&b, B, true).await?;
    until(async || {
        let lines = a.lines("a", &id).await?;
        Ok(["from the author", "added"]
            .iter()
            .all(|text| lines.as_array().unwrap().iter().any(|r| r["text"] == *text)))
    })
    .await?;
    let lines = a.lines("a", &id).await?;
    for text in ["from the author", "added"] {
        assert_eq!(
            lines
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["text"] == text)
                .count(),
            1
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn item_query_orders_mesh_chats_once_and_marks_an_off_mailbox() -> Result<()> {
    let (a, b, c, _tmp) = trio_fixture(true).await?;
    let older = open(&a, &b, &c).await?;
    let newer = open(&a, &b, &c).await?;
    let args = json!({"sides":["past"],"show":["chat"],"person":[A]});
    let on = b.api("b", "Item/query", args.clone()).await?;
    let rows = on["past"]["rows"].as_array().unwrap();
    assert_eq!(on["past"]["total"], 2);
    assert_eq!(
        rows.iter().map(|r| &r["id"]).collect::<Vec<_>>(),
        [&newer, &older]
    );
    assert!(rows[0]["at"].as_i64().unwrap() > rows[1]["at"].as_i64().unwrap());
    let latest = b.lines("b", &newer).await?[0]["at"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        rows[0]["at"],
        datetime::DateTime::parse_from_rfc3339(&latest)?.timestamp_millis()
    );
    assert_eq!(rows[0]["peer"]["available"], true);
    switch_chat(&b, B, false).await?;
    let off = b.api("b", "Item/query", args).await?;
    assert_ne!(off["states"]["Chat"], on["states"]["Chat"]);
    assert_eq!(off["past"]["total"], 2);
    for (row, old) in off["past"]["rows"].as_array().unwrap().iter().zip(rows) {
        assert_eq!(row["id"], old["id"]);
        assert_eq!(row["at"], old["at"]);
        assert_eq!(row["peer"]["available"], false);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_home_refusal_ends_at_a_week_but_an_in_time_decision_counts() -> Result<()> {
    for recover in [false, true] {
        let (mut a, mut b, c, _tmp) = trio().await?;
        let id = open(&a, &b, &c).await?;
        a.start("mesh-decided").await?;
        let sent = b.send("b", &add(&id)).await?;
        pause(&a, "mesh-decided").await?;
        a.mail.stop();
        let refusal = b.root.join("change-refusal");
        fs::write(&refusal, "notAllowed")?;
        a.start("").await?;
        let refusals = |node: &Node| -> Result<i64> {
            Ok(node.db().query_row(
                "SELECT count(*) FROM chat_peer_history WHERE action=?1 AND reason='notAllowed'",
                [CHANGE],
                |r| r.get(0),
            )?)
        };
        let db = mail_set(&b, B)?;
        until(async || Ok(first_refusal(&db, &id)?.is_some())).await?;
        let prior = refusals(&b)?;
        let clock = b.root.join("clock");
        let week = 7 * 24 * 60 * 60 * 1000_i64;
        fs::write(&clock, (3_600_000 + week - 60_000).to_string())?;
        b.start("").await?;
        until(async || Ok(refusals(&b)? > prior)).await?;
        assert_eq!(b.lines("b", &id).await?[1]["state"], "waiting");
        if recover {
            fs::remove_file(refusal)?;
            count(&b, "d", &id, 1).await?;
            until(async || Ok(b.lines("b", &id).await?[1]["state"] == "delivered")).await?;
        } else {
            fs::write(clock, (3_600_000 + week + 60_000).to_string())?;
            until(async || {
                Ok(b.lines("b", &id).await?[1]["reason"]["code"] == "homeRefusedMayHaveChanged")
            })
            .await?;
            let row = b.lines("b", &id).await?[1].clone();
            assert_eq!(row["lineId"], sent["lineId"]);
            assert!(
                row["reason"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("may already have made")
            );
        }
        assert_eq!(snapshot(&a, &id)["at"]["revision"], 2);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn the_first_real_home_refusal_starts_the_week_after_an_outage() -> Result<()> {
    let (mut a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    a.start("mesh-decided").await?;
    b.send("b", &add(&id)).await?;
    pause(&a, "mesh-decided").await?;
    a.mail.stop();
    until(async || Ok(b.nodes().await?["awaySince"].is_number())).await?;
    let grants = a
        .client()
        .call("noded", "noded.allow.list", json!({}))
        .await?;
    let beta = grants
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["node"] == "beta")
        .unwrap();
    a.client()
        .call("noded", "noded.allow.revoke", json!({"id":beta["id"]}))
        .await?;
    a.start("").await?;

    let clock = b.root.join("clock");
    let day = 24 * 60 * 60 * 1000_i64;
    let after_outage = 3_600_000 + 8 * day;
    fs::write(&clock, after_outage.to_string())?;
    b.start("").await?;
    let answered = |n: &Node, reason: &str| -> Result<bool> {
        Ok(n.db().query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_peer_history WHERE action=?1 AND reason=?2)",
            [CHANGE, reason],
            |r| r.get(0),
        )?)
    };
    until(async || Ok(answered(&b, "notAllowed")?)).await?;
    assert_eq!(b.lines("b", &id).await?[1]["state"], "waiting");
    let db = mail_set(&b, B)?;
    until(async || Ok(first_refusal(&db, &id)?.is_some())).await?;
    let original = first_refusal(&db, &id)?;

    let refusal = b.root.join("change-refusal");
    fs::write(&refusal, "later")?;
    fs::write(&clock, (after_outage + 7 * day - 60_000).to_string())?;
    b.start("").await?;
    until(async || Ok(answered(&b, "later")?)).await?;
    assert_eq!(b.lines("b", &id).await?[1]["state"], "waiting");
    assert_eq!(first_refusal(&db, &id)?, original);
    fs::remove_file(refusal)?;
    fs::write(clock, (after_outage + 7 * day + 60_000).to_string())?;
    until(
        async || Ok(b.lines("b", &id).await?[1]["reason"]["code"] == "homeRefusedMayHaveChanged"),
    )
    .await?;
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 2);
    Ok(())
}
