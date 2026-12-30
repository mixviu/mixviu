// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

fn capture(n: &Node) -> Result<()> {
    fs::write(n.root.join("capture"), "")?;
    Ok(())
}
fn lose(n: &Node, node: &str, cmd: &str) -> Result<()> {
    capture(n)?;
    fs::write(n.root.join(format!("lose-{node}-{cmd}")), "")?;
    Ok(())
}
async fn saved(n: &Node, node: &str, cmd: &str) -> Result<Value> {
    let path = n.root.join(format!("{node}-{cmd}"));
    until(async || Ok(path.exists())).await?;
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
// Keep the old question on the sender side of the broker. A fresh connection
// of that same service can release it after its process and files are gone.
async fn order(late_hello: bool) -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    lose(&a, "beta", GROUP)?;
    lose(&a, "beta", LINE)?;
    let empty = backup(&mut a).await?;
    let old = saved(&a, "beta", HELLO).await?;
    let id = a.send("a", &first()).await?["chatId"].clone();
    count(&c, "c", &id, 1).await?;
    let list = saved(&a, "beta", GROUP).await?;
    assert_eq!(old["mine"], list["mine"]);
    assert!(snapshot(&b, &id).is_null());
    if !late_hello {
        lose(&b, "alpha", HELLO)?
    }
    trace(&b)?;
    restore(&mut a, &empty).await?;
    until(async || {
        Ok(if late_hello {
            calls(&b, HELLO) > 0
        } else {
            b.root.join("alpha-maild.peer.hello").exists()
        })
    })
    .await?;
    let new = saved(&a, "beta", HELLO).await?;
    assert_ne!(old["mine"], new["mine"]);
    sleep(Duration::from_millis(200)).await;
    a.mail.stop();
    let peer = a.connect("maild").await?;
    if late_hello {
        peer.client().call(BETA, HELLO, old).await?;
    }
    trace(&b)?;
    let reply = peer.client().call(BETA, GROUP, list).await?;
    assert_eq!(reply["at"]["revision"], 0, "{reply}");
    until(async || Ok(calls(&b, LIST) > 0)).await?;
    assert!(snapshot(&b, &id).is_null());
    drop(peer);
    a.start("").await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_17_unsure_after_new_hello() -> Result<()> {
    order(false).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_15_answer_only_after_late_hello() -> Result<()> {
    order(true).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_18_since_before_member_restore() -> Result<()> {
    let (mut a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let before = backup(&mut b).await?;
    capture(&a)?;
    a.send("a", &add(&id)).await?;
    count(&b, "b", &id, 2).await?;
    until(async || Ok(a.lines("a", &id).await?[1]["state"] == "delivered")).await?;
    lose(&a, "beta", GROUP)?;
    lose(&a, "beta", LINE)?;
    remove(&a, "a", &id, D).await?;
    let late = saved(&a, "beta", GROUP).await?;
    assert_eq!(late["update"]["since"]["revision"], 2);
    restore(&mut b, &before).await?;
    sleep(Duration::from_millis(300)).await;
    a.mail.stop();
    let peer = a.connect("maild").await?;
    trace(&b)?;
    let r = peer.client().call(BETA, GROUP, late).await?;
    assert_eq!(r["at"]["revision"], 1);
    until(async || Ok(calls(&b, LIST) > 0)).await?;
    drop(peer);
    fs::remove_file(a.root.join("lose-beta-maild.peer.group"))?;
    a.start("").await?;
    count(&b, "b", &id, 3).await?;
    assert_eq!(b.lines("b", &id).await?[1]["event"]["add"][0]["email"], D);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_20_refusal_before_hello_still_asks() -> Result<()> {
    let (a, mut b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    let before = backup(&mut b).await?;
    a.send("a", &add(&id)).await?;
    until(async || Ok(a.lines("a", &id).await?[1]["state"] == "delivered")).await?;
    let pair = a.send("a", &start(B, "pair")).await?["chatId"].clone();
    // Leave only the new pair line to discover the restored session.
    until(async || {
        Ok(a.lines("a", &pair).await?[0]["state"] == "delivered"
            && a.db().query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM chat_mesh_owed WHERE chat_id=?1)",
                [id.as_str()],
                |r| r.get::<_, bool>(0),
            )?)
    })
    .await?;
    let session_refusals = || {
        a.db().query_row(
            "SELECT count(*) FROM chat_peer_history WHERE node='beta' AND action=?1 AND reason='session'",
            [LINE],
            |r| r.get::<_, i64>(0),
        )
    };
    let prior_refusals = session_refusals()?;
    lose(&b, "alpha", HELLO)?;
    trace(&a)?;
    restore(&mut b, &before).await?;
    assert_eq!(snapshot(&b, &id)["at"]["revision"], 1);
    a.send("a", &start(B, "next")).await?;
    count(&b, "d", &id, 1).await?;
    assert_eq!(calls(&a, HELLO), 1);
    assert_eq!(session_refusals()?, prior_refusals + 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_15_restart_between_hello_and_change() -> Result<()> {
    let (mut a, b, c, _tmp) = trio().await?;
    let id = open(&a, &b, &c).await?;
    lose(&a, "beta", HELLO)?;
    a.start("").await?;
    trace(&b)?;
    b.send("b", &add(&id)).await?;
    count(&b, "d", &id, 1).await?;
    count(&c, "c", &id, 2).await?;
    assert_eq!(calls(&b, CHANGE), 2);
    assert_eq!(
        a.db()
            .query_row("SELECT count(*) FROM chat_mesh_decisions", [], |r| r
                .get::<_, i64>(0))?,
        2
    );
    count(&b, "b", &id, 2).await?;
    let log = a.client().call("maild", "maild.history", json!({})).await?;
    assert_eq!(
        log["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["action"] == CHANGE && v["reason"] == "session")
            .count(),
        1
    );
    Ok(())
}
