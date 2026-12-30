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
    b.send("b", &ordinary).await?;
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
        until(async || Ok(refusals(&b)? > 0)).await?;
        let prior = refusals(&b)?;
        let clock = b.root.join("clock");
        let week = 7 * 24 * 60 * 60 * 1000_i64;
        fs::write(&clock, (3_600_000 + week - 10_000).to_string())?;
        b.start("").await?;
        until(async || Ok(refusals(&b)? > prior)).await?;
        assert_eq!(b.lines("b", &id).await?[1]["state"], "waiting");
        if recover {
            fs::remove_file(refusal)?;
            count(&b, "d", &id, 1).await?;
            until(async || Ok(b.lines("b", &id).await?[1]["state"] == "delivered")).await?;
        } else {
            fs::write(clock, (3_600_000 + week + 10_000).to_string())?;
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
