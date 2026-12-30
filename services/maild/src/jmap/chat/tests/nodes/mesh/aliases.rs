// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

const ALIAS: &str = "guest@beta.example.com";
const UNKNOWN: &str = "unknown@beta.example.com";
const SPELLING: &str = "D@beta.example.com";

async fn set_alias(b: &Node, targets: &[&str]) -> Result<()> {
    b.client()
        .call_with_headers(
            "maild",
            "maild.props.set",
            &[
                ("namespace".into(), "aliases".into()),
                ("key".into(), ALIAS.into()),
                ("merge".into(), "replace".into()),
            ]
            .into(),
            &json!({"address":ALIAS,"target":targets[0],"targets":targets,"enabled":true})
                .to_string(),
        )
        .await?;
    Ok(())
}

async fn delete_alias(b: &Node) -> Result<()> {
    b.client()
        .call_with_headers(
            "maild",
            "maild.props.delete",
            &[
                ("namespace".into(), "aliases".into()),
                ("key".into(), ALIAS.into()),
            ]
            .into(),
            "",
        )
        .await?;
    Ok(())
}

fn add_address(id: &Value, address: &str) -> Value {
    let mut request = add(id);
    request["add"] = json!([address]);
    request
}

async fn refusal(home: &Node, who: &str, request: &Value) -> Result<Value> {
    let result = home
        .api(
            who,
            "Email/set",
            json!({"create":{"m":{(PROPERTY):request}}}),
        )
        .await?;
    assert!(result["notCreated"]["m"].is_object(), "{result}");
    Ok(result["notCreated"]["m"].clone())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn group_admission_uses_only_mailbox_addresses() -> Result<()> {
    let (a, b, mut c, _tmp) = trio_fixture(true).await?;
    c.mail.stop();
    let peer = c.connect("maild").await?;
    let lookup = |address| json!({"v":1,"address":address,"from":who(&c,C),"kind":"group"});
    set_alias(&b, &[D]).await?;
    for address in [ALIAS, UNKNOWN] {
        let err = peer
            .client()
            .call(BETA, "maild.peer.person", lookup(address))
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "unavailable", "{address}");
    }
    assert_eq!(
        peer.client()
            .call(BETA, "maild.peer.person", lookup(SPELLING))
            .await?,
        who(&b, D)
    );
    drop(peer);
    c.start("").await?;
    for (home, actor, invitees) in [(&a, "a", [B, C]), (&b, "b", [A, C])] {
        set_alias(&b, &[D]).await?;
        let first = |address| json!({"to":[address,C],"text":"refused","lineId":Uuid::new_v4()});
        assert_eq!(
            refusal(home, actor, &first(ALIAS)).await?,
            refusal(home, actor, &first(UNKNOWN)).await?
        );
        let id = home
            .send(
                actor,
                &json!({"to":invitees,"text":"start","lineId":Uuid::new_v4()}),
            )
            .await?["chatId"]
            .clone();
        count(&c, "c", &id, 1).await?;
        let unknown = refusal(home, actor, &add_address(&id, UNKNOWN)).await?;
        assert_eq!(
            refusal(home, actor, &add_address(&id, ALIAS)).await?,
            unknown
        );
        set_alias(&b, &[D, B]).await?;
        assert_eq!(
            refusal(home, actor, &add_address(&id, ALIAS)).await?,
            unknown
        );
        assert_eq!(snapshot(home, &id)["at"]["revision"], 1);
        set_alias(&b, &[D]).await?;
        let mut duplicate = add(&id);
        duplicate["add"] = json!([SPELLING, D]);
        refusal(home, actor, &duplicate).await?;
        home.send(actor, &add_address(&id, SPELLING)).await?;
        count(&b, "d", &id, 1).await?;
        let person = who(&b, D);
        let expected = snapshot(home, &id);
        for (server, viewer) in [(&a, "a"), (&b, "b"), (&c, "c")] {
            until(async || Ok(snapshot(server, &id)["at"] == expected["at"])).await?;
            let list = snapshot(server, &id);
            assert_eq!(list["seats"], expected["seats"]);
            let accounts = server.api(viewer, "Chat/get", json!({"ids":[id]})).await?;
            let members = accounts["list"][0]["members"].as_array().unwrap();
            assert_eq!(members.iter().filter(|p| p["email"] == D).count(), 1);
            assert!(!members.iter().any(|p| p["email"] == ALIAS));
            assert_eq!(
                list["seats"].as_array().unwrap().last().unwrap()["who"],
                person
            );
        }
        refusal(home, actor, &add(&id)).await?;
        assert_eq!(snapshot(home, &id)["at"], expected["at"]);
        b.send("d", &line(&id, "before alias removal")).await?;
        count(&c, "c", &id, 3).await?;
        delete_alias(&b).await?;
        b.send("d", &line(&id, "after alias removal")).await?;
        count(&c, "c", &id, 4).await?;
        let lines = c.lines("c", &id).await?;
        assert_eq!(lines[2]["from"]["email"], D);
        assert_eq!(lines[3]["from"]["email"], D);
        let mut change = add(&id);
        change["add"] = json!(["d@gamma.example.com"]);
        b.send("d", &change).await?;
        until(async || Ok(c.lines("c", &id).await?[4]["text"] == "added")).await?;
        remove(&b, "d", &id, D).await?;
        until(async || Ok(c.lines("c", &id).await?[5]["text"] == "left")).await?;
        let s = snapshot(home, &id);
        assert!(
            s["seats"]
                .as_array()
                .unwrap()
                .iter()
                .any(|seat| seat["who"] == person && seat["left"] == 4)
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn a_group_alias_cannot_send_or_raise_the_number() -> Result<()> {
    let (a, mut b, c, _tmp) = trio_fixture(true).await?;
    let id = open(&a, &b, &c).await?;
    set_alias(&b, &[D]).await?;
    a.send("a", &add(&id)).await?;
    count(&a, "a", &id, 2).await?;
    count(&c, "c", &id, 2).await?;
    let before = snapshot(&a, &id);
    let at = before["at"].clone();
    let actor = who(&b, D);
    b.mail.stop();
    let peer = b.connect("maild").await?;
    let sid = greet(&peer, "maild.gamma").await?;
    let mut v = json!({"v":1,"kind":"group","chat":id,"group":group(&a,&id),
        "for":sid,"at":{"revision":7,"tag":Uuid::new_v4()},"to":[who(&c,C)["key"]],
        "line":{"id":Uuid::new_v4(),"from":actor,"text":"forged alias","topic":"","time":1000}});
    v["line"]["from"]["email"] = json!(ALIAS);
    assert_eq!(
        peer.client().call("maild.gamma", LINE, v.clone()).await?["state"],
        "later"
    );
    until(async || {
        let reply = peer.client().call("maild.gamma", LINE, v.clone()).await?;
        assert_eq!(snapshot(&a, &id)["at"], at);
        if reply["state"] == "dropped" {
            assert_eq!(reply["reason"], "sender");
            Ok(true)
        } else {
            assert_eq!(reply["state"], "later");
            Ok(false)
        }
    })
    .await?;
    let mut high = v.clone();
    high["for"] = greet(&peer, ALPHA).await?;
    high["to"] = json!([who(&a, A)["key"]]);
    high["at"] = json!({"revision":at["revision"].as_i64().unwrap()+1001,"tag":Uuid::new_v4()});
    high["line"]["id"] = json!(Uuid::new_v4());
    high["line"]["from"] = actor.clone();
    high["line"]["text"] = json!("number beyond the window");
    assert_eq!(
        peer.client()
            .call(ALPHA, LINE, high)
            .await
            .unwrap_err()
            .to_string(),
        "bounds"
    );
    assert_eq!(snapshot(&a, &id), before);
    assert_eq!(a.lines("a", &id).await?.as_array().unwrap().len(), 2);
    v["at"] = at;
    v["line"]["id"] = json!(Uuid::new_v4());
    v["line"]["from"] = actor;
    v["line"]["text"] = json!("real mailbox");
    assert_eq!(
        peer.client().call("maild.gamma", LINE, v).await?["state"],
        "filed"
    );
    count(&c, "c", &id, 3).await?;
    assert_eq!(c.lines("c", &id).await?[2]["text"], "real mailbox");
    Ok(())
}
