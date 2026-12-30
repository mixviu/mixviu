// SPDX-License-Identifier: MIT OR Apache-2.0

use super::review::until;
use super::*;

impl Node {
    pub(super) fn db(&self) -> Connection {
        Connection::open(self.root.join("mail.db")).unwrap()
    }

    async fn paused(&mut self, point: &str) -> Result<()> {
        let until = Instant::now() + Duration::from_secs(10);
        while fs::read_to_string(self.root.join("paused")).as_deref().ok() != Some(point) {
            self.mail.check();
            anyhow::ensure!(Instant::now() < until, "missed {point}");
            sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    }

    pub(super) async fn drained(&self) -> Result<()> {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let row = self.nodes().await?;
            if row["waiting"] == 0 {
                return Ok(());
            }
            anyhow::ensure!(Instant::now() < until, "still waiting {row}");
            sleep(Duration::from_millis(50)).await;
        }
    }

    pub(super) async fn discard(&self, id: &Value, line: &Value) -> Result<Value> {
        let id = id.as_str().unwrap();
        Ok(self
            .api(
                "a",
                "Chat/set",
                json!({"update":{(id):{"discard":line["lineId"]}}}),
            )
            .await?["updated"][id]["discard"]
            .clone())
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn kill_each_commit_and_lose_answers() -> Result<()> {
    let (mut a, mut b, _root) = pair().await?;
    for (index, point) in [
        "checked",
        "filed",
        "flight",
        "peer-before-file",
        "peer-filed",
        "receipt",
        "settled",
    ]
    .into_iter()
    .enumerate()
    {
        let receive = point.starts_with("peer-");
        if receive {
            b.start(point).await?;
        } else {
            a.start(point).await?;
        }
        let line = start(B, point);
        let pending = a.send("a", &line);
        let paused = async {
            if receive {
                b.paused(point).await?;
                b.mail.stop();
            } else {
                let until = Instant::now() + Duration::from_secs(12);
                while !a.root.join("paused").exists() {
                    anyhow::ensure!(Instant::now() < until, "missed {point}");
                    sleep(Duration::from_millis(25)).await;
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            result=paused=>result?,
            result=pending=>{
                if receive {b.paused(point).await?;b.mail.stop();}
                else {a.paused(point).await.map_err(|e|anyhow!("{e}, returned {result:?}"))?;}
            }
        }
        if receive {
            b.start("").await?;
        } else {
            a.start("").await?;
        }
        let retry = a.send("a", &line).await?;
        a.drained().await?;
        let id = &retry["chatId"];
        for (node, who) in [(&a, "a"), (&b, "b")] {
            let lines = node.lines(who, id).await?;
            assert_eq!(
                lines.as_array().unwrap().len(),
                index + 1,
                "{point} {lines}"
            );
            assert_eq!(lines[index]["text"], point);
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn switching_the_sender_off_preserves_waiting_peer_lines() -> Result<()> {
    let (mut a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    b.start("peer-filed").await?;
    let lost = start(B, "receipt lost");
    let (result, paused) = tokio::join!(a.send("a", &lost), b.paused("peer-filed"));
    paused?;
    assert_eq!(result?["state"], "waiting");
    until(async || Ok(a.nodes().await?["reasons"]["away"] == 1)).await?;

    set_sender_chat(&a, false)?;
    until(async || Ok(a.nodes().await?["reasons"]["locked"] == 1)).await?;
    assert_eq!(a.nodes().await?["waiting"], 1);
    b.start("").await?;
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 2);
    set_sender_chat(&a, true)?;
    a.send("a", &lost).await?;
    a.drained().await?;
    assert_eq!(a.lines("a", &id).await?[1]["state"], "delivered");
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 2);

    // Commit the next line and stop the sender before it starts the route.
    a.start("filed").await?;
    let unsent = start(B, "still here");
    tokio::select! {
        seen = until(async || Ok(a.root.join("paused").exists())) => seen?,
        result = a.send("a", &unsent) => anyhow::bail!("line did not pause: {result:?}"),
    }
    a.mail.stop();
    set_sender_chat(&a, false)?;
    a.start("").await?;
    until(async || Ok(a.nodes().await?["reasons"]["locked"] == 1)).await?;
    assert_eq!(a.nodes().await?["waiting"], 1);
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 2);
    set_sender_chat(&a, true)?;
    a.send("a", &unsent).await?;
    a.drained().await?;
    assert_eq!(a.lines("a", &id).await?[2]["state"], "delivered");
    let lines = b.lines("b", &id).await?;
    assert_eq!(lines.as_array().unwrap().len(), 3);
    assert_eq!(lines[1]["text"], "receipt lost");
    assert_eq!(lines[2]["text"], "still here");
    Ok(())
}

fn set_sender_chat(node: &Node, enabled: bool) -> Result<()> {
    assert_eq!(
        node.db().execute(
            "UPDATE accounts SET chat=?1 WHERE email=?2",
            params![enabled, A],
        )?,
        1
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn discard_before_during_and_after() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    b.start("peer-filed").await?;
    let line = start(B, "in flight");
    let (result, paused) = tokio::join!(a.send("a", &line), b.paused("peer-filed"));
    paused?;
    assert_eq!(result?["state"], "waiting");
    assert_eq!(a.discard(&id, &line).await?, "mayHaveArrived");
    b.start("peer-before-file").await?;
    let lost = start(B, "answer lost");
    let (result, paused) = tokio::join!(a.send("a", &lost), b.paused("peer-before-file"));
    paused?;
    assert_eq!(result?["state"], "waiting");
    b.mail.stop();
    let until = Instant::now() + Duration::from_secs(10);
    while a.nodes().await?["reasons"]["away"] != 1 {
        anyhow::ensure!(Instant::now() < until, "lost call was not marked away");
        sleep(Duration::from_millis(30)).await;
    }
    let queued = start(B, "never sent");
    a.send("a", &queued).await?;
    assert_eq!(a.discard(&id, &queued).await?, "discarded");
    assert_eq!(a.discard(&id, &lost).await?, "mayHaveArrived");
    b.start("").await?;
    a.drained().await?;
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 2);
    let until = Instant::now() + Duration::from_secs(10);
    while a.lines("a", &id).await?.as_array().unwrap().len() != 2 {
        anyhow::ensure!(Instant::now() < until, "withdraw not settled");
        sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn address_reuse_after_full_mailbox() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    let first = a.send("a", &start(B, &"x".repeat(12000))).await?;
    let db = b.db();
    db.execute("UPDATE accounts SET quota=1 WHERE email=?1", [B])?;
    let line = start(B, "old owner");
    let old = a.send("a", &line).await?;
    assert_eq!(old["state"], "failed");
    db.execute("UPDATE accounts SET quota=8192 WHERE email=?1", [B])?;
    let waiting = start(B, "old owner waiting");
    let later = a.send("a", &waiting).await?;
    assert_eq!(later["state"], "waiting");
    assert_eq!(later["reason"]["code"], "mailboxFull");
    assert_eq!(
        a.send("a", &start("c@beta.example.com", "independent"))
            .await?["state"],
        "delivered"
    );
    b.mail.stop();
    db.execute_batch("PRAGMA foreign_keys=ON;")?;
    db.execute(
        "DELETE FROM account_tokens WHERE account_id IN (SELECT id FROM accounts WHERE email=?1)",
        [B],
    )?;
    db.execute("DELETE FROM accounts WHERE email=?1", [B])?;
    let domain: String = db.query_row("SELECT domain FROM removed_chat_keys", [], |r| r.get(0))?;
    assert_eq!(domain, "beta.example.com");
    b.start("").await?;
    a.send("a", &waiting).await?;
    a.drained().await?;
    assert_eq!(a.send("a", &waiting).await?["reason"]["code"], "gone");
    assert_eq!(b.api("b", "Chat/get", json!({})).await?["list"], json!([]));
    let new = a.send("a", &start(B, "new owner")).await?;
    assert_ne!(new["chatId"], first["chatId"]);
    assert_eq!(b.lines("b", &new["chatId"]).await?[0]["text"], "new owner");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn removed_while_away() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    let first = a.send("a", &start(B, "first")).await?;
    b.mail.stop();
    b.broker.stop();
    let line = start(B, "queued");
    assert_eq!(a.send("a", &line).await?["state"], "waiting");
    let lookup = a.api("a", "Chat/lookup", json!({"to":B})).await?;
    assert_eq!(lookup["chatId"], first["chatId"]);
    assert_eq!(lookup["available"], true);
    let unknown = a
        .api("a", "Chat/lookup", json!({"to":"d@beta.example.com"}))
        .await?;
    assert_eq!(unknown["reason"]["code"], "away");
    a.neighbours(json!([])).await?;
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let lines = a.lines("a", &first["chatId"]).await?;
        if lines[1]["state"] == "failed" {
            assert_eq!(lines[1]["reason"]["code"], "removed");
            break;
        }
        anyhow::ensure!(Instant::now() < until, "removal lost {lines}");
        sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn idle_minute() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let first = (a.nodes().await?, b.nodes().await?);
    sleep(Duration::from_secs(60)).await;
    assert_eq!(first, (a.nodes().await?, b.nodes().await?));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn a_filing_on_hold_blocks_no_other_line() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    b.start("peer-filed").await?;
    let held = start(B, "held");
    let (result, paused) = tokio::join!(a.send("a", &held), b.paused("peer-filed"));
    paused?;
    assert_eq!(result?["state"], "waiting");
    // Another person's line is filed while the first is held after its filing.
    let d = "d@beta.example.com";
    let other = a.send("c", &start(d, "meanwhile")).await?;
    let chat = other["chatId"].clone();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let chats = b.api("d", "Chat/get", json!({})).await?;
        if chats["list"].as_array().unwrap().len() == 1 {
            break;
        }
        anyhow::ensure!(
            Instant::now() < until,
            "the other line waited for the held one"
        );
        sleep(Duration::from_millis(50)).await;
    }
    b.start("").await?;
    a.drained().await?;
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 2);
    assert_eq!(b.lines("d", &chat).await?[0]["text"], "meanwhile");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn an_answer_that_arrived_is_recorded_while_the_setting_is_unreadable() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    // A line is under way at beta when the setting can't be read.
    b.start("peer-before-file").await?;
    let held = json!({"id":id,"lineId":Uuid::new_v4(),"text":"under way"});
    let (result, paused) = tokio::join!(a.send("a", &held), b.paused("peer-before-file"));
    paused?;
    assert_eq!(result?["state"], "waiting");
    let fault = a.root.join("settings-unreadable");
    fs::write(&fault, "")?;
    a.neighbours(json!(["beta"])).await?;
    // Beta goes before the line is filed, so the call really failed.
    b.start("").await?;
    let end = Instant::now() + Duration::from_secs(10);
    let status = loop {
        let status = a.nodes().await?;
        if status["awaySince"].is_number() {
            break status;
        }
        anyhow::ensure!(
            Instant::now() < end,
            "the failed call was not recorded: {status}"
        );
        sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(status["reason"], "away");
    fs::remove_file(fault)?;
    a.neighbours(json!(["beta"])).await?;
    a.drained().await?;
    assert_eq!(b.lines("b", &id).await?.as_array().unwrap().len(), 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn a_panic_in_one_filing_stops_no_later_line() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let id = a.send("a", &start(B, "first")).await?["chatId"].clone();
    // Before the epoch, the filing of a line panics.
    fs::write(b.root.join("clock"), "-99999999999999")?;
    let lost = json!({"id":id,"lineId":Uuid::new_v4(),"text":"interrupted"});
    assert_eq!(a.send("a", &lost).await?["state"], "waiting");
    fs::write(b.root.join("clock"), "0")?;
    a.drained().await?;
    let lines = b.lines("b", &id).await?;
    assert_eq!(lines.as_array().unwrap().len(), 2);
    assert_eq!(lines[1]["text"], "interrupted");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn a_poisoned_people_lock_stops_no_line_and_no_first_lookup() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let id = b.send("b", &start(A, "first")).await?["chatId"].clone();
    // A line from beta panics while alpha's people lock is held: poisoned.
    fs::write(a.root.join("panic-people"), "")?;
    let lost = json!({"id":id,"lineId":Uuid::new_v4(),"text":"interrupted"});
    assert_eq!(b.send("b", &lost).await?["state"], "waiting");
    fs::remove_file(a.root.join("panic-people"))?;
    b.drained().await?;
    assert_eq!(a.lines("a", &id).await?.as_array().unwrap().len(), 2);
    // A first lookup on alpha takes the same lock.
    let lookup = a
        .api("a", "Chat/lookup", json!({"to":"c@beta.example.com"}))
        .await?;
    assert_eq!(lookup["available"], true);
    let first = a
        .send("a", &start("c@beta.example.com", "looked up"))
        .await?;
    assert_eq!(first["state"], "delivered");
    Ok(())
}
