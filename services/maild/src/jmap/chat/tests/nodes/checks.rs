// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

fn key(node: &Node, address: &str) -> String {
    let db = Connection::open(node.root.join("mail.db")).unwrap();
    let id: String = db
        .query_row(
            "SELECT chat_key FROM accounts WHERE email=?1",
            [address],
            |r| r.get(0),
        )
        .unwrap();
    full_key(&id, address)
}

async fn refused_call(
    client: &VerifiedConnection,
    to: &str,
    command: &str,
    args: Value,
    code: &str,
) {
    let err = client
        .client()
        .call(to, command, args)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(err, code, "{command} {to}");
}

const LINE: &str = "maild.peer.line";
const HELLO: &str = "maild.peer.hello";
const PERSON: &str = "maild.peer.person";

async fn revoke(node: &Node) -> Result<()> {
    let rules = node
        .client()
        .call("noded", "noded.allow.list", json!({}))
        .await?;
    for rule in rules.as_array().unwrap() {
        node.client()
            .call("noded", "noded.allow.revoke", json!({"id":rule["id"]}))
            .await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn enforcement() -> Result<()> {
    let (mut a, mut b, _root) = pair().await?;
    let hello = json!({"v":1,"kind":"pair"});
    a.mail.stop();
    let sender = a.connect("maild").await?;
    let to = "maild.beta";
    revoke(&b).await?;
    refused_call(&sender, to, HELLO, hello.clone(), "remote_not_allowed").await;
    b.client().call("noded","noded.allow.grant",json!({
        "node":"alpha","account":"other","service":"maild","commands":[HELLO],"transport":"ws-d2","seconds":600
    })).await?;
    refused_call(&sender, to, HELLO, hello.clone(), "remote_not_allowed").await;
    revoke(&b).await?;
    for mode in ["observe", "enforce"] {
        b.mail.stop();
        b.broker.stop();
        let path = b.root.join("etc/node.conf.mix");
        let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
        config["noded"]["remote_policy"] = json!(mode);
        if mode == "enforce" {
            config["noded"]["remote"] = json!({"trusted":[{"node":"alpha","account":login(),"transport":"ws-d2","sensitive":true,"note":"fixture"}]});
        }
        fs::write(path, config.to_string())?;
        b.broker_with(mode, mode == "observe").await?;
        b.start("").await?;
        let until = Instant::now() + Duration::from_secs(15);
        let expected = if mode == "observe" { "policy" } else { "allow" };
        loop {
            let reply = sender
                .client()
                .call(to, HELLO, hello.clone())
                .await
                .unwrap_err()
                .to_string();
            if reply == expected {
                break;
            }
            anyhow::ensure!(Instant::now() < until, "{mode}: {reply}");
            sleep(Duration::from_millis(100)).await;
        }
        revoke(&b).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn one_sided_policy() -> Result<()> {
    let (a, b, _root) = pair().await?;
    for (sender, receiver, who, to) in [(&a, &b, "a", B), (&b, &a, "b", A)] {
        let id = sender.send(who, &start(to, "first")).await?["chatId"].clone();
        receiver.neighbours(json!([])).await?;
        let before = Instant::now();
        let line = sender.send(who, &start(to, "refused")).await?;
        assert_eq!(
            line["reason"],
            json!({"node":receiver.name,"code":"notAllowed"})
        );
        assert!(before.elapsed() < Duration::from_secs(1));
        receiver.neighbours(json!([sender.name])).await?;
        sender.send(who, &start(to, "allowed")).await?;
        sender.drained().await?;
        let lines = sender.lines(who, &id).await?;
        assert_eq!(
            lines.as_array().unwrap().last().unwrap()["state"],
            "delivered"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn peer_checks() -> Result<()> {
    let (mut a, b, _root) = pair().await?;
    let me = key(&a, A);
    let target = key(&b, B);
    let id = standing_id(&me, &target);
    let from = json!({"email":A,"key":me});
    let hello = json!({"v":1,"kind":"pair"});
    let time = datetime::Utc::now().timestamp_millis();
    let line = json!({"v":1,"kind":"pair","chat":id,"to":[target],"line":{
        "from":from,"text":"valid","topic":"","id":Uuid::new_v4(),"time":time}});
    let to = "maild.beta";
    let first = a.send("a", &start(B, "standing")).await?;
    assert_eq!(first["chatId"], id);
    assert_eq!(first["state"], "delivered");
    let files = json!({"id":id,"text":"file","lineId":Uuid::new_v4(),"files":[{}]});
    let refusal = a
        .api(
            "a",
            "Email/set",
            json!({"create":{"one":{(PROPERTY):files}}}),
        )
        .await?;
    assert_eq!(
        refusal["notCreated"]["one"]["reason"]["code"],
        "remoteFiles"
    );
    assert_eq!(
        a.lines("a", &first["chatId"])
            .await?
            .as_array()
            .unwrap()
            .len(),
        1
    );
    a.mail.stop();
    let client = a.connect("maild").await?;
    refused_call(
        b.admin.as_ref().unwrap(),
        "maild",
        HELLO,
        hello.clone(),
        "remoteOnly",
    )
    .await;
    b.client().call("noded","noded.allow.grant",json!({
        "node":"alpha","account":login(),"service":"operator","commands":[HELLO],"transport":"ws-d2","seconds":600
    })).await?;
    refused_call(
        a.admin.as_ref().unwrap(),
        to,
        HELLO,
        hello.clone(),
        "service",
    )
    .await;
    refused_call(&client, to, "maild.peer.withdraw", hello.clone(), "update").await;
    for (path, value, code) in [
        ("/v", json!(2), "update"),
        ("/kind", json!("group"), "update"),
        ("/line/from/email", json!("c@alpha.example.com"), "sender"),
        (
            "/chat",
            json!(standing_id(&me, &key(&b, "c@beta.example.com"))),
            "chat",
        ),
        ("/chat", json!(Uuid::new_v4()), "chat"),
        ("/line/text", json!("x".repeat(MAX_TEXT_BYTES + 1)), "text"),
        ("/line/text", json!(""), "text"),
        ("/line/id", json!("invalid"), "invalid"),
        ("/to", json!([target, target]), "target"),
    ] {
        let mut bad = line.clone();
        *bad.pointer_mut(path).unwrap() = value;
        refused_call(&client, to, LINE, bad, code).await;
    }
    let mut files = line.clone();
    files["line"]["files"] = json!([{}]);
    refused_call(&client, to, LINE, files, "remoteFiles").await;
    let mut other = line.clone();
    other["line"]["topic"] = json!("new conversation");
    other["chat"] = json!(Uuid::new_v4());
    for (path, value, code) in [
        ("/line/from/key", json!(target), "sender"),
        ("/to", json!([me]), "target"),
        ("/to", json!(["wrong@beta.example.com"]), "target"),
    ] {
        let mut bad = other.clone();
        *bad.pointer_mut(path).unwrap() = value;
        refused_call(&client, to, LINE, bad, code).await;
    }
    other["line"]["from"] = json!({"key":target,"email":B});
    refused_call(&client, to, LINE, other, "sender").await;
    let mut topic = line.clone();
    topic["chat"] = json!(Uuid::new_v4());
    topic["line"]["topic"] = json!("x".repeat(201));
    refused_call(&client, to, LINE, topic, "topic").await;
    let mut future = line;
    future["line"]["time"] = json!(time + 86400000);
    let answer = client.client().call(to, LINE, future.clone()).await?;
    assert_eq!(answer["to"][0]["state"], "filed");
    assert_eq!(client.client().call(to, LINE, future).await?, answer);
    let lines = b.lines("b", &first["chatId"]).await?;
    assert_eq!(lines.as_array().unwrap().len(), 2);
    assert!(
        lines[1]["at"].as_str().unwrap()
            < crate::mailstore::chat::utc_date(time + 86400000)
                .unwrap()
                .as_str()
    );
    b.neighbours(json!([])).await?;
    refused_call(&client, to, HELLO, hello.clone(), "notNeighbour").await;
    b.neighbours(json!(["gamma"])).await?;
    refused_call(&client, to, HELLO, hello.clone(), "notNeighbour").await;
    refused_call(
        &client,
        to,
        HELLO,
        json!({"v":1,"kind":"pair","node":"gamma"}),
        "notNeighbour",
    )
    .await;
    b.neighbours(json!(["alpha"])).await?;
    assert_eq!(
        client.client().call(to, HELLO, hello).await?["allowed"],
        true
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn person_denials_match() -> Result<()> {
    let (mut a, b, _root) = pair().await?;
    let me = key(&a, A);
    a.mail.stop();
    let client = a.connect("maild").await?;
    Connection::open(b.root.join("mail.db"))?
        .execute("UPDATE accounts SET password='!' WHERE email=?1", [B])?;
    let mut samples = [Vec::new(), Vec::new()];
    for i in 0..40 {
        let which = i % 2;
        let address = [B, "x@beta.example.com"][which];
        let body = json!({"v":1,"kind":"pair","from":{"key":me,"email":A},"address":address});
        let start = Instant::now();
        refused_call(&client, "maild.beta", PERSON, body, "unavailable").await;
        samples[which].push(start.elapsed().as_micros());
    }
    for set in &mut samples {
        set.sort();
        assert!(set[0] >= 20_000);
    }
    println!(
        "denied person medians (us) {} {}",
        samples[0][10], samples[1][10]
    );
    assert!(samples[0][10].abs_diff(samples[1][10]) < 5_000);
    Ok(())
}
