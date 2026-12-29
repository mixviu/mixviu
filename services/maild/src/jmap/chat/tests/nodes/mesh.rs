// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

mod calls;
mod changes;
mod load;
mod orders;
mod quiet;
const LINE: &str = "maild.peer.line";
const CHANGE: &str = "maild.peer.change";
const HELLO: &str = "maild.peer.hello";
const LIST: &str = "maild.peer.list";
const GROUP: &str = "maild.peer.group";
const WITHDRAW: &str = "maild.peer.withdraw";
const ALPHA: &str = "maild.alpha";
const BETA: &str = "maild.beta";
fn who(n: &Node, email: &str) -> Value {
    let key = n
        .db()
        .query_row(
            "SELECT chat_key FROM accounts WHERE email=?1",
            [email],
            |r| r.get::<_, String>(0),
        )
        .unwrap();
    json!({"key":full_key(&key,email),"email":email,"name":null})
}
fn snapshot(n: &Node, id: &Value) -> Value {
    let data = n.db().query_row(
        "SELECT snapshot FROM chat_mesh WHERE chat_id=?1",
        [id.as_str().unwrap()],
        |r| r.get::<_, String>(0),
    );
    data.ok()
        .map(|d| serde_json::from_str(&d).unwrap())
        .unwrap_or_default()
}
fn group(n: &Node, id: &Value) -> Value {
    n.db()
        .query_row(
            "SELECT home,nonce FROM chat_mesh WHERE chat_id=?1",
            [id.as_str().unwrap()],
            |r| Ok(json!({"home":r.get::<_,String>(0)?,"nonce":r.get::<_,String>(1)?})),
        )
        .unwrap()
}
async fn greet(peer: &VerifiedConnection, target: &str) -> Result<Value> {
    Ok(peer
        .client()
        .call(target, HELLO, json!({"v":1,"kind":"pair"}))
        .await?["session"]
        .clone())
}
async fn open(a: &Node, b: &Node, c: &Node) -> Result<Value> {
    let id = a.send("a", &first()).await?["chatId"].clone();
    for (n, w) in [(b, "b"), (c, "c")] {
        until(async || {
            Ok(n.lines(w, &id)
                .await
                .ok()
                .is_some_and(|v| v[0]["text"] == "start"))
        })
        .await?;
    }
    until(async || Ok(a.lines("a", &id).await?[0]["state"] == "delivered")).await?;
    Ok(id)
}
fn add(id: &Value) -> Value {
    let mut v = line(id, "added");
    v["add"] = json!([D]);
    v
}
async fn remove(n: &Node, actor: &str, id: &Value, email: &str) -> Result<Value> {
    let list = n.api(actor, "Chat/get", json!({"ids":[id]})).await?;
    let person = list["list"][0]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["email"] == email)
        .unwrap();
    let mut v = line(id, "left");
    v["remove"] = json!([person["id"]]);
    n.send(actor, &v).await
}
fn trace(n: &Node) -> Result<()> {
    fs::write(n.root.join("trace-calls"), "")?;
    fs::write(n.root.join("calls"), "")?;
    Ok(())
}
fn calls(n: &Node, cmd: &str) -> usize {
    fs::read_to_string(n.root.join("calls"))
        .unwrap_or_default()
        .lines()
        .filter(|s| cmd.is_empty() || *s == cmd)
        .count()
}
async fn pause(n: &Node, point: &str) -> Result<()> {
    until(async || Ok(fs::read_to_string(n.root.join("paused")).ok().as_deref() == Some(point)))
        .await
        .map_err(|_| anyhow!("missed {point}"))
}
async fn backup(n: &mut Node) -> Result<tempfile::TempDir> {
    n.mail.stop();
    let dir = tempfile::tempdir()?;
    for name in ["mail.db", "mail.db-wal", "mds", "blobs"] {
        let path = n.root.join(name);
        if path.exists() {
            anyhow::ensure!(
                Command::new("cp")
                    .arg("-a")
                    .arg(path)
                    .arg(dir.path())
                    .status()?
                    .success()
            )
        }
    }
    n.start("").await?;
    // The broker can briefly still list the service that was killed.
    // A backup returns a live service ready for the next consent request.
    until(async || Ok(n.nodes().await.is_ok())).await?;
    Ok(dir)
}
async fn restore(n: &mut Node, dir: &tempfile::TempDir) -> Result<()> {
    n.mail.stop();
    for name in ["mail.db", "mail.db-wal", "mail.db-shm", "mds", "blobs"] {
        let path = n.root.join(name);
        if path.is_dir() {
            fs::remove_dir_all(path)?
        } else if path.exists() {
            fs::remove_file(path)?
        }
        let path = dir.path().join(name);
        if path.exists() {
            anyhow::ensure!(
                Command::new("cp")
                    .arg("-a")
                    .arg(path)
                    .arg(&n.root)
                    .status()?
                    .success()
            )
        }
    }
    n.start("").await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two brokers and the pair-only server"]
async fn older_pair_lines_both_ways() -> Result<()> {
    let (mut a, mut b, _tmp) = pair().await?;
    let old = PathBuf::from(std::env::var("MIX_TEST_NATIVE_MAIL_FIXTURE_DIR")?).join("old");
    for which in 0..2 {
        if which == 0 {
            b.start_with(&old, "").await?
        } else {
            b.start("").await?;
            a.start_with(&old, "").await?
        }
        let id = a.send("a", &start(B, "out")).await?["chatId"].clone();
        count(&b, "b", &id, 2 * which + 1).await?;
        b.send("b", &line(&id, "back")).await?;
        count(&a, "a", &id, 2 * which + 2).await?;
        assert_eq!(a.lines("a", &id).await?[which * 2 + 1]["text"], "back");
        assert_eq!(b.lines("b", &id).await?[which * 2]["text"], "out");
    }
    Ok(())
}

const C: &str = "c@gamma.example.com";
const D: &str = "d@beta.example.com";
async fn trio() -> Result<(Node, Node, Node, tempfile::TempDir)> {
    let (mut ns, tmp) = fixture(true).await?;
    let mut c = ns.pop().unwrap();
    let mut b = ns.pop().unwrap();
    let mut a = ns.pop().unwrap();
    tokio::try_join!(
        a.broker_with("enforce", false),
        b.broker_with("enforce", false),
        c.broker_with("enforce", false)
    )?;
    for n in [&a, &b, &c] {
        for peer in ["alpha", "beta", "gamma"] {
            if peer == n.name {
                continue;
            }
            n.client().call("noded","noded.allow.grant",json!({"node":peer,"account":login(),"service":"maild","transport":"ws-d2","agent":"deny",
    "commands":["maild.peer.line","maild.peer.hello","maild.peer.person","maild.peer.withdraw","maild.peer.change","maild.peer.consent","maild.peer.group","maild.peer.list"],"seconds":3600})).await?;
        }
    }
    // Exercise every schedule with independent clocks, including restarts.
    fs::write(b.root.join("clock"), "3600000")?;
    tokio::try_join!(a.start(""), b.start(""), c.start(""))?;
    tokio::try_join!(
        a.neighbours(json!(["beta", "gamma"])),
        b.neighbours(json!(["alpha", "gamma"])),
        c.neighbours(json!(["alpha", "beta"]))
    )?;
    for n in [&a, &b, &c] {
        until(async || {
            Ok(n.db().query_row(
                "SELECT count(*)=2 FROM chat_nodes WHERE outgoing AND incoming='timed'",
                [],
                |r| r.get::<_, bool>(0),
            )?)
        })
        .await?
    }
    Ok((a, b, c, tmp))
}
async fn until(mut test: impl AsyncFnMut() -> Result<bool>) -> Result<()> {
    let end = Instant::now() + Duration::from_secs(20);
    while !test().await? {
        anyhow::ensure!(Instant::now() < end, "condition timed out");
        sleep(Duration::from_millis(40)).await;
    }
    Ok(())
}
fn line(id: &Value, text: &str) -> Value {
    json!({"id":id,"text":text,"lineId":Uuid::new_v4()})
}
fn first() -> Value {
    json!({"to":[B,C],"text":"start","lineId":Uuid::new_v4()})
}
async fn count(n: &Node, who: &str, id: &Value, len: usize) -> Result<()> {
    until(async || {
        Ok(n.lines(who, id)
            .await
            .ok()
            .and_then(|v| v.as_array().map(Vec::len))
            == Some(len))
    })
    .await
}
#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn rule_14_session_refused_before_counting() -> Result<()> {
    let (mut a, b, _c, _tmp) = trio().await?;
    a.mail.stop();
    let peer = a.connect("maild").await?;
    let before = b
        .db()
        .query_row("SELECT count(*) FROM chat_mesh_rate", [], |r| {
            r.get::<_, i64>(0)
        })?;
    for cmd in ["maild.peer.line", "maild.peer.change"] {
        let v = peer
            .client()
            .call(
                "maild.beta",
                cmd,
                json!({"kind":"group","v":1,"for":Uuid::new_v4()}),
            )
            .await?;
        assert_eq!(v["error"], "session");
        let log = b.client().call("maild", "maild.history", json!({})).await?;
        assert!(
            log["rows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["action"] == cmd && r["reason"] == "session" && r["node"] == "alpha")
        );
    }
    assert_eq!(
        before,
        b.db()
            .query_row("SELECT count(*) FROM chat_mesh_rate", [], |r| r
                .get::<_, i64>(0))?
    );
    assert_eq!(b.nodes().await?["listsWaiting"], 0);
    Ok(())
}
#[tokio::test(flavor = "multi_thread")]
#[ignore = "three loopback brokers"]
async fn group_lines_and_change() -> Result<()> {
    let (a, b, c, _tmp) = trio().await?;
    assert_eq!(
        a.api("a", "Chat/lookup", json!({"to":[B,C]})).await?["available"],
        true
    );
    let sent = a.send("a", &first()).await?;
    println!("start {sent}");
    let id = &sent["chatId"];
    count(&b, "b", id, 1).await?;
    count(&c, "c", id, 1).await?;
    let mut change = line(id, "add");
    change["add"] = json!([D]);
    let made = b.send("b", &change).await?;
    println!("change {made}");
    count(&b, "d", id, 1).await?;
    let say = c.send("c", &line(id, "hello")).await?;
    println!("line {say}");
    count(&a, "a", id, 3).await?;
    count(&b, "b", id, 3).await?;
    count(&b, "d", id, 2).await?;
    assert_eq!(b.lines("d", id).await?[1]["text"], "hello");
    let get = b.api("d", "Chat/get", json!({"ids":[id]})).await?;
    let group = &get["list"][0];
    assert_eq!(group["home"], "alpha", "{get}");
    assert_eq!(group["members"].as_array().unwrap().len(), 4);
    assert_eq!(group["revision"], 2);
    until(async || Ok(b.lines("d", id).await?[0]["text"] == "add")).await?;
    assert_eq!(a.lines("a", id).await?[1]["from"]["email"], B);
    Ok(())
}
