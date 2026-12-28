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
    let other = packet(&from, &format!("other{A}"), &key(&b, &format!("d@{}", domain(B)))?);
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
        assert_eq!(a.db().execute("UPDATE accounts SET email=?2 WHERE email=?1", [old, new])?, 1);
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
