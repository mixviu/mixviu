// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers and previous maild"]
async fn rollback() -> Result<()> {
    let old = PathBuf::from(std::env::var("MIX_TEST_NATIVE_MAIL_FIXTURE_DIR")?).join("old");
    let (mut a, mut b, _root) = pair().await?;
    // Exercise the same visible local state on both versions before
    // creating remote copies. Session tokens change across restarts.
    a.neighbours(json!([])).await?;
    b.neighbours(json!([])).await?;
    let local = a.send("a", &start("b@alpha.example.com", "local")).await?;
    let group=a.send("a",&json!({"to":["b@alpha.example.com","c@alpha.example.com"],"text":"group","lineId":Uuid::new_v4()})).await?;
    let queries = [
        ("Chat/get", json!({})),
        ("Chat/lookup", json!({"to":"b@alpha.example.com"})),
        ("Chat/lookup", json!({"to":B})),
        ("Chat/lines", json!({"chatId":local["chatId"]})),
        ("Chat/lines", json!({"chatId":group["chatId"]})),
    ];
    let mut current = Vec::new();
    for (method, args) in &queries {
        current.push(a.api("a", method, args.clone()).await?);
    }
    a.start_with(&old, "").await?;
    for ((method, args), expected) in queries.into_iter().zip(current) {
        assert_eq!(a.api("a", method, args).await?, expected, "{method}");
    }
    a.start("").await?;
    let last = a.client().call("maild", "maild.history", json!({})).await?;
    sleep(Duration::from_secs(2)).await;
    assert_eq!(
        a.client().call("maild", "maild.history", json!({})).await?,
        last
    );
    tokio::try_join!(
        a.neighbours(json!(["beta"])),
        b.neighbours(json!(["alpha"]))
    )?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    for node in [&a, &b] {
        node.db().execute(
            "UPDATE accounts SET password='!locked' WHERE email=?1",
            [if node.name == "alpha" { A } else { B }],
        )?;
    }
    for (node, address, who, to) in [(&a, A, "a", B), (&b, B, "b", A)] {
        node.db().execute(
            "UPDATE accounts SET password='unused' WHERE email=?1",
            [address],
        )?;
        let sent = node.send(who, &start(to, who)).await?;
        assert_eq!(sent["state"], "waiting");
        node.db().execute(
            "UPDATE accounts SET password='!locked' WHERE email=?1",
            [address],
        )?;
    }
    a.mail.stop();
    b.mail.stop();
    for node in [&a, &b] {
        node.db()
            .execute("UPDATE accounts SET password='unused'", [])?;
    }
    tokio::try_join!(a.start_with(&old, ""), b.start_with(&old, ""))?;
    sleep(Duration::from_millis(1200)).await;
    for (node, who) in [(&a, "a"), (&b, "b")] {
        let lines = node.lines(who, &id).await?;
        assert_eq!(lines.as_array().unwrap().len(), 2);
        assert_eq!(lines[1]["state"], "waiting");
    }
    tokio::try_join!(a.start(""), b.start(""))?;
    tokio::try_join!(a.drained(), b.drained())?;
    for (node, who) in [(&a, "a"), (&b, "b")] {
        let lines = node.lines(who, &id).await?;
        assert_eq!(lines.as_array().unwrap().len(), 3);
        assert_eq!(lines[1]["state"], "delivered");
    }
    Ok(())
}

#[derive(Default)]
struct Model {
    id: Value,
    sent: Vec<(Value, Value)>,
    copies: Vec<String>,
}

async fn check(node: &Node, who: &str, id: &Value, expected: &[String]) -> Result<()> {
    let actual = node.lines(who, id).await?;
    let ids = actual
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["lineId"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(ids, expected);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn random_four_people() -> Result<()> {
    let mut seed = std::env::var("CHAT_SEED")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(rand::random);
    println!("CHAT_SEED={seed}");
    let (mut a, mut b, _root) = pair().await?;
    let mut models = [Model::default(), Model::default()];
    for i in 0..300 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let idx = (seed % 2) as usize;
        let m = &mut models[idx];
        let (source, dest, who, reader, address) = if idx == 0 {
            (&mut a, &mut b, "a", "b", B)
        } else {
            (&mut b, &mut a, "d", "c", "c@alpha.example.com")
        };
        for node in [&*source, &*dest] {
            fs::write(node.root.join("clock"), (i * 2000).to_string())?;
        }
        let input = if m.id.is_null() {
            start(address, &"x".repeat(12000))
        } else {
            start(address, &i.to_string())
        };
        let action = if m.sent.is_empty() {
            0
        } else {
            (seed >> 8) % 64
        };
        match action {
            1..=8 => {
                let (old, prior) = &m.sent[(seed as usize >> 16) % m.sent.len()];
                let repeat = source.send(who, old).await?;
                assert_eq!(repeat["seq"], prior["seq"]);
            }
            9..=13 => {
                let (_, item) = m.sent.remove((seed as usize >> 16) % m.sent.len());
                let destroyed = source
                    .api(who, "Email/set", json!({"destroy":[item["id"]]}))
                    .await?;
                assert_eq!(destroyed["destroyed"], json!([item["id"]]));
            }
            14 => {
                source.start("").await?;
            }
            15 => {
                dest.broker().await?;
                dest.start("").await?;
            }
            16 => {
                dest.mail.stop();
                dest.broker.stop();
                let sent = source.send(who, &input).await?;
                assert_eq!(sent["state"], "waiting");
                dest.broker().await?;
                dest.start("").await?;
                source.drained().await?;
                m.copies.push(input["lineId"].as_str().unwrap().into());
                m.sent.push((input, sent));
            }
            17..=20 => {
                dest.db()
                    .execute("UPDATE accounts SET password='!' WHERE email=?1", [address])?;
                let sent = source.send(who, &input).await?;
                assert_eq!(sent["state"], "waiting");
                let until = Instant::now() + Duration::from_secs(10);
                let tried = loop {
                    let retry = source.send(who, &input).await?;
                    if retry["reason"]["code"] == "locked" {
                        break retry;
                    }
                    anyhow::ensure!(Instant::now() < until, "copy has not been tried: {retry}");
                    sleep(Duration::from_millis(50)).await;
                };
                assert_eq!(tried["seq"], sent["seq"]);
                let reply = source
                    .api(
                        who,
                        "Chat/set",
                        json!({"update":{(m.id.as_str().unwrap()):{"discard":input["lineId"]}}}),
                    )
                    .await?;
                assert_eq!(
                    reply["updated"][m.id.as_str().unwrap()]["discard"],
                    "mayHaveArrived"
                );
                dest.db().execute(
                    "UPDATE accounts SET password='unused' WHERE email=?1",
                    [address],
                )?;
                m.sent.push((input, sent));
            }
            21 => {
                check(dest, reader, &m.id, &m.copies).await?;
                dest.mail.stop();
                let db = dest.db();
                db.execute("DELETE FROM account_tokens WHERE account_id=(SELECT id FROM accounts WHERE email=?1)",[address])?;
                db.execute("DELETE FROM accounts WHERE email=?1", [address])?;
                dest.start("").await?;
                let sent = source.send(who, &input).await?;
                source.drained().await?;
                assert_eq!(source.send(who, &input).await?["reason"]["code"], "gone");
                m.sent.push((input, sent));
                let expected = m
                    .sent
                    .iter()
                    .map(|(v, _)| v["lineId"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>();
                check(source, who, &m.id, &expected).await?;
                assert_eq!(
                    dest.api(reader, "Chat/get", json!({})).await?["list"],
                    json!([])
                );
                *m = Model::default();
            }
            22..=24 => {
                dest.db()
                    .execute("UPDATE accounts SET quota=8192 WHERE email=?1", [address])?;
                let sent = source.send(who, &input).await?;
                assert_eq!(sent["reason"]["code"], "mailboxFull");
                dest.db()
                    .execute("UPDATE accounts SET quota=0 WHERE email=?1", [address])?;
                source.send(who, &input).await?;
                source.drained().await?;
                m.copies.push(input["lineId"].as_str().unwrap().into());
                m.sent.push((input, sent));
            }
            _ => {
                let sent = source.send(who, &input).await?;
                source.drained().await?;
                if m.id.is_null() {
                    m.id = sent["chatId"].clone();
                }
                assert_eq!(sent["chatId"], m.id);
                m.copies.push(input["lineId"].as_str().unwrap().into());
                m.sent.push((input, sent));
            }
        }
    }
    for (source, dest, who, reader, m) in [
        (&a, &b, "a", "b", &models[0]),
        (&b, &a, "d", "c", &models[1]),
    ] {
        if m.id.is_null() {
            continue;
        }
        check(dest, reader, &m.id, &m.copies).await?;
        let expected = m
            .sent
            .iter()
            .map(|(v, _)| v["lineId"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        check(source, who, &m.id, &expected).await?;
    }
    Ok(())
}
