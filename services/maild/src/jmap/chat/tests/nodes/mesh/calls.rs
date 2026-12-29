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
