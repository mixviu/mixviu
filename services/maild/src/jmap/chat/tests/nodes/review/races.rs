// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

async fn held(node: &Node, point: &str) -> Result<std::path::PathBuf> {
    let marker = node.root.join(format!("{point}.held"));
    until(async || Ok(marker.exists())).await?;
    Ok(marker)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn competing_first_lines_bind_one_address() -> Result<()> {
    let (mut a, b, _root) = pair().await?;
    let from = key(&a, A)?;
    let first = packet(&from, A, &key(&b, B)?);
    let other = packet(
        &from,
        &format!("other{A}"),
        &key(&b, &format!("d@{}", domain(B)))?,
    );
    let target = format!("maild.{}", a.other);
    a.mail.stop();
    let peer = a.connect("maild").await?;
    fs::write(b.root.join("filing"), "")?;
    let (one, two) = tokio::join!(peer.client().call(&target, LINE, first.clone()), async {
        let marker = held(&b, "filing").await?;
        let reply = peer.client().call(&target, LINE, other).await;
        fs::remove_file(marker)?;
        Ok::<_, anyhow::Error>(reply)
    });
    assert_eq!(two?.unwrap_err().to_string(), "sender");
    assert_eq!(one?["to"][0]["state"], "filed");
    assert_eq!(lines_at(&b, "b", &first["chat"]).await?, 1);
    assert_eq!(b.api("d", "Chat/get", json!({})).await?["list"], json!([]));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn first_lookup_cannot_rebind_a_line_being_filed() -> Result<()> {
    let (a, b, _root) = pair().await?;
    fs::write(b.root.join("filing"), "")?;
    let sent = a.send("a", &start(B, "original")).await?;
    let marker = held(&b, "filing").await?;
    let alias = format!("other{A}");
    let rename = |old: &str, new: &str| -> Result<()> {
        assert_eq!(
            a.db()
                .execute("UPDATE accounts SET email=?2 WHERE email=?1", [old, new])?,
            1
        );
        Ok(())
    };
    rename(A, &alias)?;
    let answer = b.api("b", "Chat/lookup", json!({"to":alias})).await?;
    rename(&alias, A)?;
    fs::remove_file(marker)?;
    assert_eq!(answer["available"], false);
    assert_eq!(answer["reason"]["code"], "sender");
    a.drained().await?;
    assert_eq!(lines_at(&b, "b", &sent["chatId"]).await?, 1);
    Ok(())
}

fn quota(node: &Node, bytes: i64) -> Result<()> {
    node.db().execute(
        "UPDATE accounts SET quota=?1 WHERE email=?2",
        params![bytes, B],
    )?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn receipt_wins_when_chat_is_switched_off_during_filing() -> Result<()> {
    let (mut a, b, _root) = pair().await?;
    let line = packet(&key(&a, A)?, A, &key(&b, B)?);
    a.mail.stop();
    let peer = a.connect("maild").await?;
    let client = peer.client();
    let target = format!("maild.{}", a.other);
    let set_chat = |enabled| {
        b.db().execute(
            "UPDATE accounts SET chat=?1 WHERE email=?2",
            params![enabled, B],
        )
    };
    fs::write(b.root.join("filing"), "")?;
    let (first, second) = tokio::join!(client.call(&target, LINE, line.clone()), async {
        let filing = held(&b, "filing").await?;
        assert_eq!(set_chat(false)?, 1);
        fs::write(b.root.join("size"), "")?;
        let (reply, released) = tokio::join!(client.call(&target, LINE, line.clone()), async {
            let retry = held(&b, "size").await;
            fs::remove_file(filing)?;
            fs::remove_file(retry?)?;
            Ok::<_, anyhow::Error>(())
        });
        released?;
        reply
    });
    assert_eq!(first?["to"][0]["state"], "filed");
    assert_eq!(second?["to"][0]["state"], "filed");
    assert_eq!(set_chat(true)?, 1);
    assert_eq!(lines_at(&b, "b", &line["chat"]).await?, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn known_peer_lookup_refuses_a_neighbour_removed_during_the_call() -> Result<()> {
    let (a, _b, _root) = pair().await?;
    a.send("a", &start(B, "known peer")).await?;
    fs::write(a.root.join("person-before-rule"), "")?;
    let (lookup, removed) = tokio::join!(
        a.api("a", "Chat/lookup", json!({"to":B})),
        async {
            let marker = held(&a, "person-before-rule").await?;
            let removed = a.neighbours(json!([])).await;
            fs::remove_file(marker)?;
            removed
        },
    );
    removed?;
    let lookup = lookup?;
    assert_eq!(lookup["available"], false);
    assert_eq!(lookup["reason"], json!({"code":"removed","node":"beta"}));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn receipt_wins_over_a_smaller_quota_on_retry() -> Result<()> {
    let (a, b, _root) = pair().await?;
    fs::write(b.root.join("filing"), "")?;
    let line = start(B, "first try inside the lane");
    let id = a.send("a", &line).await?["chatId"].clone();
    let original = held(&b, "filing").await?;
    quota(&b, 1)?;
    fs::write(b.root.join("size"), "")?;
    let retry = held(&b, "size").await?;
    // The retry has the new quota and saw no receipt before entering the lane.
    fs::remove_file(original)?;
    fs::remove_file(retry)?;
    a.drained().await?;
    assert_eq!(a.lines("a", &id).await?[0]["state"], "delivered");
    assert_eq!(lines_at(&b, "b", &id).await?, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn size_refusal_cannot_cancel_a_delayed_original() -> Result<()> {
    let (a, b, _root) = pair().await?;
    quota(&b, 1)?;
    fs::write(b.root.join("unopened"), "")?;
    let line = start(B, "first try still in transit");
    let id = a.send("a", &line).await?["chatId"].clone();
    let original = held(&b, "unopened").await?;
    a.drained().await?;
    assert_eq!(a.lines("a", &id).await?[0]["reason"]["code"], "tooLarge");
    let discarded = a.discard(&id, &line).await?;
    quota(&b, 0)?;
    fs::remove_file(original)?;
    until(async || Ok(b.api("b", "Chat/get", json!({})).await?["list"][0].is_object())).await?;
    assert_eq!(lines_at(&b, "b", &id).await?, 1);
    assert_eq!(discarded, "mayHaveArrived");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn removal_during_reconnect_releases_an_expired_timer() -> Result<()> {
    let (mut a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    b.mail.stop();
    fs::write(a.root.join("rearm"), "")?;
    a.send("a", &say(&id, "parked")).await?;
    // The probe has failed and cleared its timer but has not rearmed it.
    let timer = held(&a, "rearm").await?;
    fs::write(a.root.join("watch-identity"), "")?;
    a.broker().await?;
    let watch = held(&a, "watch-identity").await?;
    a.neighbours(json!([])).await?;
    fs::remove_file(timer)?;
    fs::remove_file(watch)?;
    until(async || Ok(a.lines("a", &id).await?[1]["state"] == "failed")).await?;
    assert_eq!(a.lines("a", &id).await?[1]["reason"]["code"], "removed");
    Ok(())
}
