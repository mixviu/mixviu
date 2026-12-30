// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

fn proposal(a: &Node, b: &Node, id: &Value) -> Value {
    let g = group(a, id);
    json!({"v":1,"kind":"group","group":g,"request":{"group":g,"actor":who(b,B),"line":Uuid::new_v4(),"seen":snapshot(a,id)["at"],"event":{"add":[who(b,D)]},"topic":"","parent":null}})
}
fn packet(a: &Node, b: &Node, id: &Value) -> Value {
    json!({"v":1,"kind":"group","chat":id,"group":group(a,id),"at":snapshot(a,id)["at"],"to":[who(a,A)["key"]],"line":{"id":Uuid::new_v4(),"from":who(b,B),"text":"held","topic":"","time":1000}})
}
fn withdraw(v: &Value) -> Value {
    json!({"v":1,"kind":"group","chat":v["chat"],"to":v["to"][0],"from":v["line"]["from"],"line":v["line"]["id"]})
}
async fn reject(peer: &VerifiedConnection, cmd: &str, data: Value, why: &str) {
    let err = peer.client().call(ALPHA, cmd, data).await.unwrap_err();
    assert_eq!(err.to_string(), why, "{cmd}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn unknown_notices_use_the_same_fetch_limit_as_lines() -> Result<()> {
    let (mut a, b, _c, _tmp) = trio().await?;
    a.mail.stop();
    let peer = a.connect("maild").await?;
    let mut held = Vec::new();
    for index in 0..3 {
        let nonce = Uuid::new_v4();
        let chat = Uuid::new_v5(
            &Uuid::NAMESPACE_OID,
            format!("alpha.example.com:{nonce}").as_bytes(),
        );
        let point = b.root.join(format!("before-fetch-{chat}"));
        fs::write(&point, "")?;
        let at = json!({"revision":1,"tag":Uuid::new_v4()});
        let notice = json!({"v":1,"kind":"group","group":{"home":"alpha.example.com","nonce":nonce},
            "at":at,"mine":Uuid::new_v4(),"update":{"since":{"revision":0,"tag":""},
                "snapshot":{"at":at,"seats":[{"who":who(&b,B),"joined":1,"left":null}],
                    "topic":"","parent":null,"ended":false},"log":[]}});
        if index == 2 {
            let reply = peer.client().call(BETA, GROUP, notice).await;
            assert_eq!(reply.unwrap_err().to_string(), "later");
        } else {
            assert_eq!(
                peer.client().call(BETA, GROUP, notice).await?["at"]["revision"],
                0
            );
            let pause = point.with_extension("held");
            until(async || Ok(pause.exists())).await?;
            held.push(pause);
        }
    }
    for pause in held {
        fs::remove_file(pause)?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_line_for_an_ended_group_cannot_fetch_again() -> Result<()> {
    let (a, b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    b.db().execute(
        "UPDATE chat_mesh SET snapshot=json_set(snapshot,'$.ended',json('true')) WHERE chat_id=?1",
        [id.as_str().unwrap()],
    )?;
    trace(&b)?;
    c.mail.stop();
    let peer = c.connect("maild").await?;
    let session = greet(&peer, BETA).await?;
    let message = json!({"v":1,"kind":"group","chat":id,"for":session,
        "group":group(&a,&id),"at":{"revision":2,"tag":Uuid::new_v4()},"to":[who(&b,B)["key"]],
        "line":{"id":Uuid::new_v4(),"from":who(&c,C),"text":"ended group","topic":"","time":1000}});
    let answer = peer.client().call(BETA, LINE, message).await?;
    assert_eq!(answer["state"], "dropped");
    assert_eq!(answer["reason"], "ended");
    assert_eq!(calls(&b, LIST), 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_change_for_an_absent_group_leaves_no_decision() -> Result<()> {
    let (a, mut b, _c, _tmp) = trio().await?;
    b.mail.stop();
    let peer = b.connect("maild").await?;
    let sid = greet(&peer, ALPHA).await?;
    for (home, reason) in [
        ("alpha.example.com", "ended"),
        ("gamma.example.com", "actor"),
    ] {
        let group = json!({"home":home,"nonce":Uuid::new_v4()});
        let body = json!({"v":1,"kind":"group","for":sid,"group":group,"request":{"group":group,
            "actor":who(&b,B),"line":Uuid::new_v4(),"seen":{"revision":0,"tag":""},
            "event":{"add":[who(&b,D)]},"topic":"","parent":null}});
        if reason == "actor" {
            reject(&peer, CHANGE, body, reason).await;
        } else {
            assert_eq!(
                peer.client().call(ALPHA, CHANGE, body).await?["reason"],
                reason
            );
        }
    }
    assert_eq!(
        a.db()
            .query_row("SELECT count(*) FROM chat_mesh_decisions", [], |r| r
                .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_line_denied_by_policy_does_not_fetch_from_another_node() -> Result<()> {
    let (_a, b, mut c, _tmp) = trio().await?;
    let headers = [
        ("namespace".into(), "chat_neighbours".into()),
        ("merge".into(), "replace".into()),
    ]
    .into();
    b.client()
        .call_with_headers(
            "maild",
            "maild.props.set",
            &headers,
            &json!({"suffix":"example.com","chat_group":"other","neighbours":["alpha","gamma"]})
                .to_string(),
        )
        .await?;
    trace(&b)?;
    c.mail.stop();
    let peer = c.connect("maild").await?;
    let nonce = Uuid::new_v4();
    let chat = Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        format!("alpha.example.com:{nonce}").as_bytes(),
    );
    let for_session = greet(&peer, BETA).await?;
    let packet = json!({"v":1,"kind":"group","chat":chat,"for":for_session,
        "group":{"home":"alpha.example.com","nonce":nonce},
        "at":{"revision":1,"tag":Uuid::new_v4()},"to":[who(&b,B)["key"]],
        "line":{"id":Uuid::new_v4(),"from":who(&c,C),"text":"unknown group","topic":"","time":1000}});
    for (password, chat) in [("unused", true), ("unused", false), ("!unused", true)] {
        b.db().execute(
            "UPDATE accounts SET password=?1,chat=?2 WHERE email=?3",
            params![password, chat, B],
        )?;
        let answer = peer.client().call(BETA, LINE, packet.clone()).await?;
        assert_eq!(answer["state"], "later", "{answer}");
        assert_eq!(answer["reason"], "notAllowed", "{answer}");
    }
    assert_eq!(calls(&b, LIST), 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_03_bounds_and_group_refusals() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let g = group(&a, &id);
    let mut req = proposal(&a, &b, &id);
    let mut message = packet(&a, &b, &id);
    b.mail.stop();
    let peer = b.connect("maild").await?;
    req["for"] = greet(&peer, ALPHA).await?;
    req["request"]["actor"] = who(&c, C);
    reject(&peer, CHANGE, req, "actor").await;
    message["line"]["from"] = who(&c, C);
    reject(&peer, WITHDRAW, withdraw(&message), "sender").await;
    let mut v = json!({"v":1,"kind":"group","group":g,"at":snapshot(&a,&id)["at"]});
    reject(&peer, GROUP, v.clone(), "home").await;
    reject(&peer, "maild.peer.consent", v.clone(), "home").await;
    for n in [-1, 1002, 1_i64 << 53] {
        v["at"]["revision"] = json!(n);
        reject(&peer, LIST, v.clone(), "bounds").await;
    }
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 1);
    let rows = a.client().call("maild", "maild.history", json!({})).await?;
    for action in [CHANGE, WITHDRAW, GROUP, LIST, "maild.peer.consent"] {
        assert!(
            rows["rows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["action"] == action),
            "{rows}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_14_late_line_and_change_across_restart() -> Result<()> {
    let (mut a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let mut req = proposal(&a, &b, &id);
    let mut v = packet(&a, &b, &id);
    b.mail.stop();
    let peer = b.connect("maild").await?;
    fs::write(a.root.join("clock"), "3600000")?;
    for late in [false, true] {
        let sid = greet(&peer, ALPHA).await?;
        let before = Instant::now();
        req["for"] = sid.clone();
        v["for"] = sid;
        a.start("").await?;
        if late {
            sleep(Duration::from_millis(2100)).await
        }
        for (cmd, data) in [(CHANGE, &req), (LINE, &v)] {
            let r = peer.client().call(ALPHA, cmd, data.clone()).await?;
            assert_eq!(r["error"], "session", "{r}");
            assert_ne!(r["session"], data["for"]);
        }
        assert_eq!(late, before.elapsed() >= Duration::from_secs(2));
        assert_eq!(
            a.db()
                .query_row("SELECT count(*) FROM chat_mesh_decisions", [], |r| r
                    .get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            a.db()
                .query_row("SELECT count(*) FROM chat_mesh_rate", [], |r| r
                    .get::<_, i64>(0))?,
            0
        );
        count(&a, "a", &id, 1).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_16_never_and_refused_survive_delayed_questions() -> Result<()> {
    for empty in [false, true] {
        let (mut a, mut b, c, _tmp) = trio().await?;
        let before = backup(&mut a).await?;
        let id = open(&a, &b, &c).await?;
        let after = backup(&mut a).await?;
        let mut req = proposal(&a, &b, &id);
        b.mail.stop();
        let peer = b.connect("maild").await?;
        req["for"] = greet(&peer, ALPHA).await?;
        let mut never = req.clone();
        never["orNever"] = json!(true);
        for v in [&never, &req] {
            assert_eq!(
                peer.client().call(ALPHA, CHANGE, v.clone()).await?["reason"],
                "never"
            );
        }
        let mut refused = req.clone();
        refused["request"]["line"] = json!(Uuid::new_v4());
        refused["request"]["event"]["add"][0] = who(&c, C);
        assert_eq!(
            peer.client().call(ALPHA, CHANGE, refused.clone()).await?["reason"],
            "changed"
        );
        restore(&mut a, if empty { &before } else { &after }).await?;
        sleep(Duration::from_millis(500)).await;
        trace(&a)?;
        for data in [req, never, refused] {
            assert_eq!(
                peer.client().call(ALPHA, CHANGE, data).await?["error"],
                "session"
            );
        }
        assert_eq!(
            snapshot(&a, &id)["at"]["revision"],
            if empty { Value::Null } else { json!(1) }
        );
        assert_eq!(calls(&a, GROUP), 0);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_07_old_writer_and_rule_04_unknown_tag_passed_home() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let mut v = packet(&a, &b, &id);
    remove(&a, "a", &id, B).await?;
    count(&b, "b", &id, 2).await?;
    let mut join = add(&id);
    join["add"] = json!([B]);
    a.send("a", &join).await?;
    count(&b, "b", &id, 3).await?;
    until(async || Ok(snapshot(&c, &id)["at"] == snapshot(&a, &id)["at"])).await?;
    b.mail.stop();
    let peer = b.connect("maild").await?;
    v["for"] = greet(&peer, ALPHA).await?;
    assert_eq!(
        peer.client().call(ALPHA, LINE, v.clone()).await?["reason"],
        "sender"
    );
    v["at"] = snapshot(&a, &id)["at"].clone();
    assert_eq!(
        peer.client().call(ALPHA, LINE, v.clone()).await?["state"],
        "dropped"
    );
    v["for"] = greet(&peer, "maild.gamma").await?;
    v["line"]["id"] = json!(Uuid::new_v4());
    v["to"] = json!([who(&c, C)["key"]]);
    v["at"] = json!({"revision":9,"tag":Uuid::new_v4()});
    assert_eq!(
        peer.client().call("maild.gamma", LINE, v).await?["state"],
        "later"
    );
    until(async || Ok(snapshot(&a, &id)["at"]["revision"] == 10)).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_16_notes_and_withdraw_after_restart_or_restore() -> Result<()> {
    let (mut a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let before = backup(&mut a).await?;
    let mut v = packet(&a, &b, &id);
    b.mail.stop();
    let peer = b.connect("maild").await?;
    for restore_files in [false, true] {
        v["line"]["id"] = json!(Uuid::new_v4());
        v["for"] = greet(&peer, ALPHA).await?;
        assert_eq!(
            peer.client().call(ALPHA, WITHDRAW, withdraw(&v)).await?["state"],
            "noted"
        );
        assert_eq!(
            peer.client().call(ALPHA, LINE, v.clone()).await?["reason"],
            "withdrawn"
        );
        if restore_files {
            restore(&mut a, &before).await?
        } else {
            a.start("").await?
        }
        assert_eq!(
            peer.client().call(ALPHA, LINE, v.clone()).await?["error"],
            "session"
        );
        assert_eq!(
            peer.client().call(ALPHA, WITHDRAW, withdraw(&v)).await?["state"],
            "noted"
        );
        count(&a, "a", &id, 1).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_16_note_cap_changes_session() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let mut v = packet(&a, &b, &id);
    b.mail.stop();
    let peer = b.connect("maild").await?;
    v["for"] = greet(&peer, ALPHA).await?;
    let mut note = withdraw(&v);
    for i in 0..=8192 {
        // Stay below the broker work allowance while filling the real note cap.
        if i > 0 && i % 200 == 0 {
            sleep(Duration::from_secs(1)).await
        }
        if i % 500 == 0 {
            fs::write(a.root.join("clock"), ((i / 500 + 1) * 65000).to_string())?
        }
        assert_eq!(
            peer.client().call(ALPHA, WITHDRAW, note.clone()).await?["state"],
            "noted"
        );
        note["line"] = json!(Uuid::new_v4());
    }
    assert_ne!(v["for"], greet(&peer, ALPHA).await?);
    assert_eq!(
        peer.client().call(ALPHA, LINE, v).await?["error"],
        "session"
    );
    count(&a, "a", &id, 1).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn test_13_old_list_dropped_across_restart_and_restore() -> Result<()> {
    let (mut a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let before = backup(&mut a).await?;
    let mut v = packet(&a, &b, &id);
    b.mail.stop();
    let peer = b.connect("maild").await?;
    for restore_files in [false, true] {
        if restore_files {
            restore(&mut a, &before).await?;
        }
        v["for"] = greet(&peer, ALPHA).await?;
        v["at"] = snapshot(&a, &id)["at"].clone();
        v["line"]["id"] = json!(Uuid::new_v4());
        remove(&a, "a", &id, B).await?;
        assert_eq!(
            peer.client().call(ALPHA, LINE, v.clone()).await?["reason"],
            "sender"
        );
        if restore_files {
            restore(&mut a, &before).await?
        } else {
            a.start("").await?
        }
        assert_eq!(
            peer.client().call(ALPHA, LINE, v.clone()).await?["error"],
            "session"
        );
        assert!(!a.lines("a", &id).await?.to_string().contains("held"));
    }
    Ok(())
}
pub(super) async fn false_number(
    a: &Node,
    b: &mut Node,
    id: &Value,
    delta: u64,
) -> Result<VerifiedConnection> {
    let before = snapshot(a, id);
    let high =
        json!({"revision":before["at"]["revision"].as_u64().unwrap()+delta,"tag":Uuid::new_v4()});
    let mut req = proposal(a, b, id);
    let mut v = packet(a, b, id);
    b.mail.stop();
    let peer = b.connect("maild").await?;
    let sid = greet(&peer, ALPHA).await?;
    trace(a)?;
    v["for"] = sid.clone();
    v["at"] = high.clone();
    let res = peer.client().call(ALPHA, LINE, v).await?;
    assert_eq!(res["state"], "dropped", "{res}");
    assert_eq!(res["reason"], "sender");
    let body = json!({"v":1,"kind":"group","group":group(a,id),"at":before["at"],"seen":high});
    let out = peer.client().call(ALPHA, LIST, body).await?;
    assert_eq!(out["snapshot"]["at"], high);
    assert_eq!(out["snapshot"]["seats"].as_array().unwrap().len(), 1);
    assert!(out["snapshot"]["seats"][0]["left"].is_number());
    assert_eq!(out["log"], json!([]));
    req["for"] = sid;
    req["request"]["seen"] = high;
    assert_eq!(
        peer.client().call(ALPHA, CHANGE, req).await?["reason"],
        "left"
    );
    assert_eq!(snapshot(a, id), before);
    assert_eq!(calls(a, GROUP), 0);
    let res = peer
        .client()
        .call(
            ALPHA,
            LIST,
            json!({"v":1,"kind":"group","group":group(a,id),"at":{"revision":0,"tag":""}}),
        )
        .await?;
    // A chat key can end in these characters. Check complete JSON strings.
    let reply = res.to_string();
    assert!(!reply.contains(r#""d@gamma.example.com""#), "{res}");
    assert!(!reply.contains(r#""added""#), "{res}");
    assert!(
        res["log"].as_array().unwrap().iter().all(|e| e["who"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["email"] == B))
    );

    Ok(peer)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_21_removed_node_cannot_restore() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    // Gamma's original member is visible in the pre-removal log. His key
    // deliberately contains the suffix of the later member's address.
    c.db().execute(
        "UPDATE accounts SET chat_key=?1 WHERE email=?2",
        ["00000000-0000-4000-8000-00000000000d", C],
    )?;
    let id = open(&a, &b, &c).await?;
    remove(&a, "a", &id, B).await?;
    count(&b, "b", &id, 2).await?;
    let mut extra = add(&id);
    extra["add"] = json!(["d@gamma.example.com"]);
    a.send("a", &extra).await?;
    count(&c, "c", &id, 3).await?;
    until(async || {
        Ok(a.db()
            .query_row("SELECT count(*)=0 FROM chat_mesh_owed", [], |r| r.get(0))?)
    })
    .await?;
    let peer = false_number(&a, &mut b, &id, 5).await?;
    let at = snapshot(&a, &id)["at"].clone();
    let mut v = packet(&a, &b, &id);
    v["for"] = greet(&peer, "maild.gamma").await?;
    v["to"] = json!([who(&c, C)["key"]]);
    v["at"] = json!({"revision":8,"tag":Uuid::new_v4()});
    for (change, reason) in [(false, "sender"), (true, "record")] {
        v["change"] = json!(change);
        v["line"]["id"] = json!(Uuid::new_v4());
        assert_eq!(
            peer.client().call("maild.gamma", LINE, v.clone()).await?["state"],
            "later"
        );
        until(async || {
            let reply = peer.client().call("maild.gamma", LINE, v.clone()).await?;
            assert_eq!(snapshot(&a, &id)["at"], at);
            if reply["state"] == "dropped" {
                assert_eq!(reply["reason"], reason, "{reply}");
                Ok(true)
            } else {
                assert_eq!(reply["state"], "later", "{reply}");
                Ok(false)
            }
        })
        .await?;
    }
    count(&a, "a", &id, 3).await?;
    count(&c, "c", &id, 3).await?;
    Ok(())
}

async fn late_membership_line(removed: &str, text: &str) -> Result<()> {
    let (a, b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let initial = snapshot(&c, &id)["at"].clone();
    fs::write(a.root.join("capture"), "")?;
    // Keep both the home notice and the text of the add away from Gamma.
    for cmd in [GROUP, LINE] {
        fs::write(a.root.join(format!("lose-gamma-{cmd}")), "")?;
    }
    c.mail.stop();
    a.send("a", &add(&id)).await?;
    count(&b, "d", &id, 1).await?;
    let list = b.api("d", "Chat/get", json!({"ids":[id]})).await?;
    let seat = list["list"][0]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["email"] == removed)
        .unwrap()["id"]
        .clone();
    let mut request = line(&id, text);
    request["remove"] = json!([seat]);
    fs::write(b.root.join("capture"), "")?;
    let sent = b.send("d", &request).await?;
    until(async || Ok(snapshot(&a, &id)["at"]["revision"] == 3)).await?;
    let at = snapshot(&a, &id)["at"].clone();
    let fetch = format!("before-fetch-{}", id.as_str().unwrap());
    fs::write(c.root.join(&fetch), "")?;
    c.start("").await?;
    let held = c.root.join(format!("{fetch}.held"));
    until(async || Ok(held.exists())).await?;
    assert_eq!(snapshot(&c, &id)["at"], initial);
    let wire = captured(&b, "gamma", LINE).unwrap();
    assert_eq!(wire["at"], at);
    assert_eq!(wire["change"], true);
    assert_eq!(wire["line"]["id"], sent["lineId"]);
    fs::remove_file(held)?;
    until(async || {
        let lines = b.lines("d", &id).await?;
        let row = lines
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["lineId"] == sent["lineId"])
            .unwrap();
        if let Some(missing) = row["copies"]["missing"].as_array() {
            assert!(
                !missing
                    .iter()
                    .any(|copy| copy["email"] == C && copy["state"] == "dropped"),
                "{row}"
            );
        }
        Ok(row["state"] == "delivered")
    })
    .await?;
    count(&c, "c", &id, 3).await?;
    assert_eq!(c.lines("c", &id).await?[2]["text"], text);
    assert_eq!(snapshot(&a, &id)["at"], at);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_leaving_line_arrives_before_its_list() -> Result<()> {
    late_membership_line(D, "bye").await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_removing_line_arrives_before_its_list() -> Result<()> {
    late_membership_line(C, "A removed C").await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_22_restored_home_closes_rejoined_seat() -> Result<()> {
    let (mut a, b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    remove(&a, "a", &id, B).await?;
    count(&b, "b", &id, 2).await?;
    let copy = backup(&mut a).await?;
    let mut v = add(&id);
    v["add"] = json!([B]);
    a.send("a", &v).await?;
    count(&b, "b", &id, 3).await?;
    let claimed = snapshot(&b, &id)["at"].clone();
    c.mail.stop();
    a.mail.stop();
    b.send("b", &line(&id, "after")).await?;
    restore(&mut a, &copy).await?;
    until(async || {
        Ok(snapshot(&b, &id)["seats"][0]["left"] == 2
            && snapshot(&b, &id)["seats"].as_array().unwrap().len() == 1)
    })
    .await?;
    assert_eq!(snapshot(&b, &id)["at"], claimed);
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 2);
    until(async || Ok(b.lines("b", &id).await?.to_string().contains("sender"))).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_23_closed_answer_covers_other_tag() -> Result<()> {
    let (a, b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    // Beta still seats Gamma's sender when it forwards the number.
    fs::write(a.root.join("capture"), "")?;
    for cmd in [GROUP, LINE] {
        fs::write(a.root.join(format!("lose-beta-{cmd}")), "")?;
    }
    remove(&a, "a", &id, B).await?;
    assert_eq!(snapshot(&b, &id)["at"]["revision"], 1);
    let mut v = packet(&a, &b, &id);
    v["to"] = json!([who(&b, B)["key"]]);
    v["line"]["from"] = who(&c, C);
    v["at"]["tag"] = json!(Uuid::new_v4());
    c.mail.stop();
    let peer = c.connect("maild").await?;
    v["for"] = greet(&peer, BETA).await?;
    trace(&b)?;
    assert_eq!(
        peer.client().call(BETA, LINE, v.clone()).await?["state"],
        "later"
    );
    until(async || Ok(snapshot(&b, &id)["covers"][0] == v["at"])).await?;
    assert_eq!(peer.client().call(BETA, LINE, v).await?["state"], "dropped");
    assert_eq!(calls(&b, LIST), 1);
    count(&b, "b", &id, 2).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_02_ordinary_line_at_departure() -> Result<()> {
    let (a, b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    a.send("a", &add(&id)).await?;
    count(&b, "d", &id, 1).await?;
    remove(&a, "a", &id, B).await?;
    count(&b, "b", &id, 3).await?;
    let mut v = packet(&a, &b, &id);
    v["to"] = json!([who(&b, B)["key"]]);
    v["line"]["from"] = who(&c, C);
    c.mail.stop();
    let peer = c.connect("maild").await?;
    v["for"] = greet(&peer, BETA).await?;
    let r = peer.client().call(BETA, LINE, v).await?;
    assert_eq!(r["reason"], "receiver", "{r}");
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 3);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_08_removed_during_identity_gets_no_session() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let mut v = packet(&a, &b, &id);
    v["for"] = json!("stale");
    b.mail.stop();
    let peer = b.connect("maild").await?;
    fs::write(a.root.join("before-session"), "")?;
    let held = a.root.join("before-session.held");
    let change = async {
        until(async || Ok(held.exists())).await?;
        a.neighbours(json!(["gamma"])).await?;
        until(async || Ok(a.nodes().await?["node"] == "gamma")).await?;
        fs::remove_file(held)?;
        Ok::<_, anyhow::Error>(())
    };
    let (result, changed) = tokio::join!(peer.client().call(ALPHA, LINE, v), change);
    changed?;
    assert_eq!(result.unwrap_err().to_string(), "notNeighbour");
    reject(&peer, CHANGE, proposal(&a, &b, &id), "notNeighbour").await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_09_permanent_refusals_do_not_block_next_change() -> Result<()> {
    let (a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let reply = b.root.join("change-refusal");
    for (i, code) in ["actor", "home", "differentRequest", "bounds"]
        .into_iter()
        .enumerate()
    {
        fs::write(&reply, code)?;
        let msg = add(&id);
        b.send("b", &msg).await?;
        until(async || Ok(b.lines("b", &id).await?[i + 1]["state"] == "failed")).await?;
        assert_eq!(
            b.lines("b", &id).await?[i + 1]["reason"],
            json!({"code":code,"node":"alpha"})
        );
    }
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 1);
    assert_eq!(
        a.db().query_row(
            "SELECT count(*) FROM chat_mesh_decisions WHERE answer->>'$.reason'='never'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        3
    );
    fs::write(&reply, "made")?;
    b.send("b", &add(&id)).await?;
    count(&b, "d", &id, 1).await?;
    until(async || Ok(b.lines("b", &id).await?[5]["state"] == "delivered")).await?;
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 2);
    fs::remove_file(reply)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_10_refuse_topic_before_install() -> Result<()> {
    let (mut a, b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let mut s = snapshot(&a, &id);
    let g = group(&a, &id);
    c.mail.stop();
    let lookup = c.connect("maild").await?;
    let mine = greet(&lookup, ALPHA).await?;
    drop(lookup);
    a.mail.stop();
    let peer = a.connect("maild").await?;
    s["at"] = json!({"revision":2,"tag":Uuid::new_v4()});
    for topic in ["bad\r\nheader".to_string(), "x".repeat(4096)] {
        s["topic"] = json!(topic);
        let v = json!({"v":1,"kind":"group","group":g,"mine":mine,"at":s["at"],"update":{"since":{"revision":0,"tag":""},"snapshot":s,"log":[]}});
        let err = peer.client().call(BETA, GROUP, v).await.unwrap_err();
        assert_eq!(err.to_string(), "bounds");
        assert_eq!(snapshot(&b, &id)["at"]["revision"], 1);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_10_closed_list_hides_later_topic_name_and_text() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    // A permitted UUID can end in the same character as the hidden mailbox name.
    c.db().execute(
        "UPDATE accounts SET chat_key=?1 WHERE email=?2",
        ["00000000-0000-4000-8000-00000000000d", C],
    )?;
    let id = open(&a, &b, &c).await?;
    remove(&a, "a", &id, B).await?;
    count(&b, "b", &id, 2).await?;
    let later = "d@gamma.example.com";
    let mut extra = line(&id, "private text");
    extra["add"] = json!([later]);
    a.send("a", &extra).await?;
    count(&c, "c", &id, 3).await?;
    a.db().execute("UPDATE chat_mesh SET snapshot=json_set(snapshot,'$.topic','private topic','$.seats[0].who.name','private name') WHERE chat_id=?1",[id.as_str()])?;
    b.mail.stop();
    let peer = b.connect("maild").await?;
    let reply = peer
        .client()
        .call(
            ALPHA,
            LIST,
            json!({"v":1,"kind":"group","group":group(&a,&id),"at":{"revision":0,"tag":""}}),
        )
        .await?;
    assert_eq!(reply["snapshot"]["at"]["revision"], 3);
    let payload = reply.to_string();
    assert!(!payload.contains("private"), "{reply}");
    assert!(!payload.contains(&json!(later).to_string()), "{reply}");
    assert!(
        !payload.contains(&who(&c, later)["key"].to_string()),
        "{reply}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn fix_11_home_bounds_ends_waiting_line() -> Result<()> {
    let (a, b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let mut v = packet(&a, &b, &id);
    v["to"] = json!([who(&b, B)["key"]]);
    v["line"]["from"] = who(&c, C);
    v["at"]["revision"] = json!(1002);
    c.mail.stop();
    let peer = c.connect("maild").await?;
    v["for"] = greet(&peer, BETA).await?;
    trace(&b)?;
    assert_eq!(
        peer.client().call(BETA, LINE, v.clone()).await?["reason"],
        "list"
    );
    until(async || {
        Ok(b.db().query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_peer_history WHERE action=?1 AND reason='bounds')",
            [LIST],
            |r| r.get(0),
        )?)
    })
    .await?;
    for _ in 0..2 {
        let reply = peer.client().call(BETA, LINE, v.clone()).await?;
        assert_eq!(reply["state"], "dropped", "{reply}");
        assert_eq!(reply["reason"], "bounds");
    }
    assert_eq!(calls(&b, LIST), 1);
    count(&b, "b", &id, 1).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn refusals_share_budget_with_session_reserve() -> Result<()> {
    let (a, mut b, _c, _tmp) = trio().await?;
    b.mail.stop();
    let peer = b.connect("maild").await?;
    fs::write(a.root.join("clock"), "120000")?;
    let body = json!({"v":1,"kind":"group","for":Uuid::new_v4()});
    fs::write(a.root.join("small-call-budget"), "")?;
    for _ in 0..24 {
        assert_eq!(
            peer.client().call(ALPHA, CHANGE, body.clone()).await?["error"],
            "session"
        );
    }
    reject(&peer, CHANGE, body.clone(), "rate").await;
    a.neighbours(json!(["gamma"])).await?;
    until(async || Ok(a.nodes().await?["node"] == "gamma")).await?;
    reject(&peer, CHANGE, body.clone(), "rate").await;
    fs::write(a.root.join("clock"), "240000")?;
    for _ in 0..8 {
        reject(&peer, CHANGE, body.clone(), "notNeighbour").await;
    }
    reject(&peer, CHANGE, body.clone(), "rate").await;
    fs::write(a.root.join("clock"), "360000")?;
    fs::write(a.root.join("settings-unreadable"), "")?;
    a.neighbours(json!(["beta", "gamma"])).await?;
    for _ in 0..8 {
        reject(&peer, CHANGE, body.clone(), "later").await;
    }
    reject(&peer, CHANGE, body, "rate").await;
    let writes: i64 = a.db().query_row(
        "SELECT count(*) FROM chat_peer_history WHERE node='beta' AND action=?1
         AND reason IN ('session','rate','notNeighbour','later')",
        [CHANGE],
        |row| row.get(0),
    )?;
    assert_eq!(writes, 3);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn made_change_survives_a_setting_that_invalidates_the_proposal() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let mut req = proposal(&a, &b, &id);
    req["request"]["event"] = json!({"remove":[who(&c,C)]});
    b.mail.stop();
    let peer = b.connect("maild").await?;
    req["for"] = greet(&peer, ALPHA).await?;
    let made = peer.client().call(ALPHA, CHANGE, req.clone()).await?;
    assert_eq!(made["at"]["revision"], 2);
    assert!(made["reason"].is_null());
    a.client()
        .call_with_headers(
            "maild",
            "maild.props.set",
            &[
                ("namespace".into(), "chat_neighbours".into()),
                ("merge".into(), "replace".into()),
            ]
            .into(),
            &json!({"suffix":"example.net","chat_group":"mesh","neighbours":["beta","gamma"]})
                .to_string(),
        )
        .await?;
    req["orNever"] = json!(true);
    let repeated = peer.client().call(ALPHA, CHANGE, req.clone()).await?;
    assert_eq!(repeated, made);
    req["request"]["line"] = json!(Uuid::new_v4());
    reject(&peer, CHANGE, req, "actor").await;
    assert_eq!(snapshot(&a, &id)["at"]["revision"], 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_full_decision_allowance_still_replays_made() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let mut req = proposal(&a, &b, &id);
    req["request"]["event"] = json!({"remove":[who(&c, C)]});
    b.mail.stop();
    let peer = b.connect("maild").await?;
    req["for"] = greet(&peer, ALPHA).await?;
    let made = peer.client().call(ALPHA, CHANGE, req.clone()).await?;
    assert_eq!(made["at"]["revision"], 2);
    assert!(made["reason"].is_null());
    let bytes: i64 = a.db().query_row(
        "SELECT bytes FROM chat_mesh_stored WHERE node='beta' AND kind='decisions'",
        [],
        |r| r.get(0),
    )?;
    assert!(bytes > 0);
    assert_eq!(a.nodes().await?["storedBytes"]["decisions"], bytes);
    fs::write(a.root.join("storage-limit"), bytes.to_string())?;
    let mut new = req.clone();
    new["request"]["line"] = json!(Uuid::new_v4());
    new["request"]["seen"] = json!({"revision":5,"tag":Uuid::new_v4()});
    for _ in 0..2 {
        reject(&peer, CHANGE, new.clone(), "later").await;
    }
    assert_eq!(peer.client().call(ALPHA, CHANGE, req).await?, made);
    assert_eq!(snapshot(&a, &id)["at"], made["at"]);
    assert_eq!(
        a.db().query_row(
            "SELECT count(*) FROM chat_mesh_decisions WHERE actor LIKE '%@beta.example.com'",
            [],
            |r| r.get::<_, i64>(0),
        )?,
        1
    );
    assert_eq!(
        a.db().query_row(
            "SELECT count(*) FROM chat_peer_history WHERE node='beta' AND reason='full'",
            [],
            |r| r.get::<_, i64>(0),
        )?,
        1
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_rate_refused_list_keeps_its_waiting_line() -> Result<()> {
    let (a, mut b, mut c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    fs::write(a.root.join("capture"), "")?;
    for cmd in [GROUP, LINE] {
        fs::write(a.root.join(format!("lose-beta-{cmd}")), "")?;
    }
    a.send("a", &add(&id)).await?;
    count(&c, "c", &id, 2).await?;
    assert_eq!(snapshot(&b, &id)["at"]["revision"], 1);
    b.mail.stop();
    let budget = a.root.join("small-call-budget");
    fs::write(&budget, "")?;
    let beta = b.connect("maild").await?;
    let mut full = false;
    for _ in 0..9 {
        if let Err(error) = beta
            .client()
            .call(ALPHA, HELLO, json!({"v":1,"kind":"pair"}))
            .await
        {
            assert_eq!(error.to_string(), "rate");
            full = true;
            break;
        }
    }
    assert!(full);
    drop(beta);
    b.start("").await?;
    let mut packet = packet(&a, &b, &id);
    packet["line"]["from"] = who(&c, C);
    packet["to"] = json!([who(&b, B)["key"]]);
    c.mail.stop();
    let gamma = c.connect("maild").await?;
    packet["for"] = greet(&gamma, BETA).await?;
    let send = || gamma.client().call(BETA, LINE, packet.clone());
    assert_eq!(send().await?["state"], "later");
    until(async || {
        Ok(b.db().query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_peer_history
             WHERE node='alpha' AND action=?1 AND reason='rate')",
            [LIST],
            |r| r.get(0),
        )?)
    })
    .await?;
    assert_eq!(send().await?["state"], "later");
    fs::remove_file(budget)?;
    until(async || {
        let reply = send().await?;
        assert_ne!(reply["state"], "dropped", "{reply}");
        Ok(reply["state"] == "filed")
    })
    .await?;
    count(&b, "b", &id, 3).await?;
    assert_eq!(send().await?["state"], "filed");
    Ok(())
}
