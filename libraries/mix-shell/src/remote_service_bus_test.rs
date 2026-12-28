// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use ::bus::native_client::{NodedClient, UnixConnectOutcome, VerifiedConnection};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(3);

#[test]
fn child() {
    if std::env::var_os("REMOTED_PROOF_CHILD").is_some() {
        std::process::exit(crate::run_serve("remoted.mix", "remote", true));
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    broker: test_broker::Broker,
    process: Option<Child>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let broker = test_broker::Broker::start();
        let root = dir.path();
        fs::write(
            root.join("node.conf.mix"),
            format!("noded: {{ unix_socket: {:?} }}\n", broker.endpoint),
        )
        .unwrap();
        let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../services/remoted/scripts");
        for file in [
            "remoted.mix",
            "actions.mix",
            "policy.mix",
            "state.mix",
            "execute.mix",
        ] {
            fs::copy(scripts.join(file), root.join(file)).unwrap();
        }
        Self {
            dir,
            broker,
            process: None,
        }
    }

    async fn client(&self, name: &str) -> VerifiedConnection {
        let UnixConnectOutcome::VerifiedUnix(connection) =
            NodedClient::connect_unix(name, &self.broker.url, &self.broker.options(), None)
                .await
                .unwrap()
        else {
            panic!("expected verified Unix");
        };
        connection
    }

    async fn start(&mut self, caller: &NodedClient, changed: bool, events: bool) {
        let root = self.dir.path();
        let stderr = fs::File::create(root.join("stderr")).unwrap();
        let account = Command::new("id").arg("-un").output().unwrap();
        assert!(account.status.success());
        let account = String::from_utf8(account.stdout).unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "remote_service::bus_test::child", "--nocapture"])
            .current_dir(root)
            .env("REMOTED_PROOF_CHILD", "1")
            .env("REMOTED_PROOF_SLOW_LIST", "1")
            .env("MIX_NODE_CONFIG", root.join("node.conf.mix"))
            .env("MIX_BROKER_ACCOUNT", account.trim())
            .env("MIX_ETC", root)
            .env("MIX_STATS", "off")
            // The test harness normally gives the child a smaller stack
            // than the process main thread used by mixd.
            .env("RUST_MIN_STACK", (8 * 1024 * 1024).to_string())
            .env("XDG_STATE_HOME", root)
            .env_remove("MIX_SESSION_FD")
            .env_remove("MIX_NODED_URL")
            .env_remove("MIX_BUS_SOCKET")
            .env_remove("REMOTED_PROOF_EVENTS")
            .env_remove("REMOTED_PROOF_NEW_PEER")
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr));
        if changed {
            cmd.env("REMOTED_PROOF_NEW_PEER", "1");
        }
        if events {
            cmd.env("REMOTED_PROOF_EVENTS", "1");
        }
        self.process = Some(cmd.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let ready = raw(caller, "remote.actions", json!({})).await;
            if matches!(ready, Some((0, _))) {
                return;
            }
            assert!(
                Instant::now() < deadline
                    && self.process.as_mut().unwrap().try_wait().unwrap().is_none(),
                "ready: {ready:?}\n{}",
                fs::read_to_string(root.join("stderr")).unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn restart(&mut self, caller: &NodedClient) {
        self.stop();
        let deadline = Instant::now() + WAIT;
        while caller
            .list_services()
            .await
            .unwrap()
            .iter()
            .any(|s| s == "remote")
        {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.start(caller, true, false).await;
    }

    fn stop(&mut self) {
        if let Some(mut process) = self.process.take() {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop();
        if std::thread::panicking() {
            eprintln!(
                "remoted stderr:\n{}",
                fs::read_to_string(self.dir.path().join("stderr")).unwrap_or_default()
            );
        }
    }
}

async fn raw(client: &NodedClient, command: &str, args: Value) -> Option<(u8, Value)> {
    let (rc, body, _) = client
        .call_with_headers_raw_within("remote", command, &BTreeMap::new(), &args.to_string(), WAIT)
        .await
        .ok()?;
    Some((
        rc,
        serde_json::from_str(&body).unwrap_or_else(|_| json!(body)),
    ))
}

async fn call(client: &NodedClient, id: &str, params: Value) -> (u8, Value) {
    raw(
        client,
        "remote.execute",
        json!({"id": id, "params": params}),
    )
    .await
    .unwrap_or_else(|| panic!("no reply to {id}"))
}

async fn execute(client: &NodedClient, id: &str, params: Value) -> Value {
    let (rc, body) = call(client, id, params).await;
    assert_eq!(rc, 0, "{id}: {body}");
    body
}

async fn wait_op(client: &NodedClient, ticket: &Value, waiting: bool) -> Value {
    let until = Instant::now() + WAIT;
    loop {
        let status = execute(client, "op.get", json!({"op_id": ticket["op_id"]})).await;
        if ["done", "failed", "cancelled"].contains(&status["state"].as_str().unwrap())
            || (waiting && status["state"] == "waiting")
        {
            return status;
        }
        assert!(Instant::now() < until, "{status}");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn req() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "00000000-0000-4000-8000-{:012x}",
        NEXT.fetch_add(1, Relaxed)
    )
}

fn location(site: &Value, path: Value) -> Value {
    json!({"site_id": site["site_id"], "scheme": "r1", "path": path})
}

#[tokio::test]
async fn fake_provider_bus_round_trip() {
    let mut fixture = Fixture::new();
    let desktop = fixture.client("dopus").await;
    let other = fixture.client("example-client").await;
    let agent = fixture.client("mcp-example").await;
    let client = desktop.client();
    let legacy = NodedClient::connect("example-legacy", &fixture.broker.url)
        .await
        .unwrap();
    let mut legacy_events = legacy.incoming_async().await.unwrap();
    legacy
        .call_with_headers(
            "noded",
            "topic.subscribe",
            &BTreeMap::from([("name".into(), "remote.op".into())]),
            "",
        )
        .await
        .unwrap();
    fixture.start(client, false, true).await;
    let actions = raw(client, "remote.actions", json!({})).await.unwrap().1;
    assert_eq!(actions["actions"].as_array().unwrap().len(), 27);
    let providers = execute(agent.client(), "providers", json!({})).await;
    assert_eq!(providers["providers"][0]["scheme"], "r1");
    assert_eq!(
        call(
            agent.client(),
            "sites.list",
            json!({"cursor":null,"limit":1})
        )
        .await
        .1["hint"],
        "Drive Dopus."
    );
    assert_eq!(
        call(&legacy, "providers", json!({})).await.1["error_code"],
        "FORBIDDEN"
    );
    assert_eq!(
        call(client, "queue.list", json!({"cursor":null,"limit":1}))
            .await
            .1["error_code"],
        "UNSUPPORTED"
    );

    let mut params = json!({
        "request_id":req(),"label":"Fixture site","scheme":"r1","host":"files.example.org",
        "port":21,"user":"viewer","start":{"utf8":"/video"},
        "auth":{"kind":"password","profile_ref":null}
    });
    let site = execute(client, "sites.add", params.clone()).await;
    params["start"] = json!({"b64":"L3ZpZGVv"});
    assert_eq!(execute(client, "sites.add", params.clone()).await, site);
    params["label"] = json!("Conflicting label");
    assert_eq!(
        call(client, "sites.add", params).await.1["error_code"],
        "CONFLICT"
    );
    let event = tokio::time::timeout(WAIT, async {
        while let Some(event) = legacy_events.recv().await {
            if event.command == "remote.op" {
                return event;
            }
        }
        panic!("event stream closed");
    })
    .await
    .unwrap();
    assert_eq!(event.command, "remote.op");
    let data: Value = serde_json::from_str(&event.body).unwrap();
    assert_eq!(data["site_id"], site["site_id"]);
    assert!(!data.as_object().unwrap().contains_key("result"));
    assert!(!event.body.contains("files.example.org"));

    let open = execute(
        client,
        "connect",
        json!({
            "request_id":req(),"site_id":site["site_id"],"if_rev":1,"pane_generation":7
        }),
    )
    .await;
    assert_eq!(wait_op(client, &open, true).await["state"], "waiting");
    assert_eq!(
        call(
            other.client(),
            "challenge.get",
            json!({"op_id":open["op_id"]})
        )
        .await
        .1["error_code"],
        "FORBIDDEN"
    );
    let question = execute(client, "challenge.get", json!({"op_id":open["op_id"]})).await;
    assert_eq!(question["details"]["identity_kind"], "certificate_pin");
    let approve =
        json!({"request_id":req(),"challenge_id":question["challenge_id"],"decision":"accept"});
    assert_eq!(
        call(other.client(), "trust.answer", approve.clone())
            .await
            .1["error_code"],
        "FORBIDDEN"
    );
    let answer = execute(client, "trust.answer", approve.clone()).await;
    assert_eq!(execute(client, "trust.answer", approve).await, answer);
    let ready = wait_op(client, &open, false).await;
    assert_eq!(ready["result"]["effective_caps"]["no_clobber_rename"], true);
    assert_eq!(
        call(
            client,
            "trust.answer",
            json!({
                "request_id":req(),"challenge_id":question["challenge_id"],"decision":"accept"
            })
        )
        .await
        .1["error_code"],
        "CHALLENGE_EXPIRED"
    );
    let session = &ready["result"]["session_id"];
    let mkdir = execute(
        client,
        "mkdir",
        json!({"request_id":req(),"session_id":session,
        "location":location(&site,json!({"utf8":"/video/aaa"})),"pane_generation":7}),
    )
    .await;
    assert_eq!(
        wait_op(client, &mkdir, false).await["result"]["created"],
        true
    );
    let mut page = json!({
        "session_id":session,"location":location(&site,json!({"utf8":"/video"})),
        "cursor":null,"limit":1,"pane_generation":7
    });
    let start = Instant::now();
    let first = execute(client, "list", page.clone()).await;
    let running = execute(other.client(), "op.get", json!({"op_id":first["op_id"]})).await;
    assert_eq!(running["state"], "running");
    assert!(start.elapsed() < Duration::from_millis(350));
    page["cursor"] = wait_op(client, &first, false).await["result"]["next"].clone();
    assert!(page["cursor"].is_string());
    let second = execute(client, "list", page).await;
    assert_eq!(
        wait_op(client, &second, false).await["result"]["entries"][0]["name"],
        json!({"b64":"/w=="})
    );

    let path = location(&site, json!({"b64":"L3ZpZGVvL/8="}));
    let stat = execute(
        client,
        "stat",
        json!({"session_id":session,"location":path,"pane_generation":7}),
    )
    .await;
    let status = wait_op(client, &stat, false).await;
    assert_eq!(status["result"]["meta"]["type"], "file");
    assert_eq!(
        execute(client, "op.get", json!({"op_id":stat["op_id"]})).await,
        status
    );
    let refused = execute(
        client,
        "stat",
        json!({"session_id":session,
        "location":location(&site,json!({"utf8":"/refused"})),"pane_generation":7}),
    )
    .await;
    assert_eq!(
        wait_op(client, &refused, false).await["error_code"],
        "REMOTE_REFUSED"
    );
    let dest = location(&site, json!({"b64":"L3ZpZGVvL/4="}));
    let rename = execute(
        client,
        "rename",
        json!({"request_id":req(),"session_id":session,
        "from":path,"to":dest,"pane_generation":7}),
    )
    .await;
    assert_eq!(
        wait_op(client, &rename, false).await["result"]["renamed"],
        true
    );
    let stat_dest = execute(
        client,
        "stat",
        json!({"session_id":session,
        "location":dest,"pane_generation":7}),
    )
    .await;
    assert_eq!(
        wait_op(client, &stat_dest, false).await["result"],
        status["result"]
    );
    let deleted = execute(
        client,
        "delete",
        json!({"request_id":req(),"session_id":session,
        "location":dest,"pane_generation":7}),
    )
    .await;
    assert_eq!(
        wait_op(client, &deleted, false).await["result"]["deleted"],
        true
    );

    let history = raw(client, "remote.history", json!({"limit": 1000}))
        .await
        .unwrap();
    assert_eq!(history.0, 0, "{}", history.1);
    assert!(
        history.1["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["ref"] == rename["op_id"])
    );
    for marker in [
        "/video",
        "L3ZpZGVvL/8=",
        "L3ZpZGVvL/4=",
        "files.example.org",
        "Fixture site",
        "fixture file payload",
    ] {
        assert!(!history.1.to_string().contains(marker), "{marker}");
    }
    assert!(!status.to_string().contains("fixture file payload"));
    let root = fixture.dir.path().join("mix/remoted");
    fs::rename(root.join("history"), root.join("saved-history")).unwrap();
    fs::write(root.join("history"), "").unwrap();
    let edit = json!({"request_id":req(),"site_id":site["site_id"],"if_rev":1,"changes":{"label":"Updated"}});
    assert_eq!(
        call(client, "sites.edit", edit.clone()).await.1["error_code"],
        "HISTORY_DEGRADED"
    );
    assert_eq!(
        execute(client, "sites.list", json!({"cursor":null,"limit":1})).await["sites"][0]["label"],
        "Fixture site"
    );
    let interrupted = execute(
        client,
        "list",
        json!({"session_id":session,"location":location(&site,json!({"utf8":"/video"})),
            "cursor":null,"limit":10,"pane_generation":7}),
    )
    .await;
    let disconnect = execute(
        client,
        "disconnect",
        json!({"request_id":req(),"session_id":session}),
    )
    .await;
    assert_eq!(
        wait_op(client, &disconnect, false).await["result"]["disconnected"],
        true
    );
    assert_eq!(
        wait_op(client, &interrupted, false).await["state"],
        "cancelled"
    );
    fs::remove_file(root.join("history")).unwrap();
    fs::rename(root.join("saved-history"), root.join("history")).unwrap();
    assert_eq!(execute(client, "sites.edit", edit).await["rev"], 2);

    fixture.restart(client).await;
    assert_eq!(
        call(client, "op.get", json!({"op_id":stat["op_id"]}))
            .await
            .1["error_code"],
        "NOT_FOUND"
    );
    assert_eq!(
        execute(client, "sites.list", json!({"cursor":null,"limit":1})).await["sites"][0]["label"],
        "Updated"
    );
    let request =
        || json!({"request_id":req(),"site_id":site["site_id"],"if_rev":2,"pane_generation":8});
    let changed = execute(client, "connect", request()).await;
    assert_ne!(changed["run"], open["run"]);
    assert_eq!(
        wait_op(client, &changed, false).await["error_code"],
        "TRUST_CHANGED"
    );
    let review = execute(client, "connect", request()).await;
    assert_eq!(wait_op(client, &review, true).await["state"], "waiting");
    let question = execute(client, "challenge.get", json!({"op_id":review["op_id"]})).await;
    assert_eq!(question["kind"], "trust_replace");
    execute(
        client,
        "trust.replace",
        json!({"request_id":req(),"site_id":site["site_id"],
        "if_rev":2,"challenge_id":question["challenge_id"],"decision":"accept"}),
    )
    .await;
    let done = wait_op(client, &review, false).await;
    assert_eq!(
        done["result"],
        json!({"session_id":null,"review":{
            "challenge_id":question["challenge_id"],"decision":"accepted","site_rev":3
        }})
    );
    let replay = raw(client, "remote.history", json!({"limit": 1000}))
        .await
        .unwrap()
        .1;
    assert!(
        replay["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["ref"] == rename["op_id"])
    );
    let outside = NodedClient::connect("example-outside", &fixture.broker.url)
        .await
        .unwrap();
    let mut events = outside.incoming_async().await.unwrap();
    outside
        .call_with_headers(
            "noded",
            "topic.subscribe",
            &BTreeMap::from([("name".into(), "remote.op".into())]),
            "",
        )
        .await
        .unwrap();
    let current = execute(
        client,
        "connect",
        json!({
            "request_id":req(),"site_id":site["site_id"],"if_rev":3,"pane_generation":9
        }),
    )
    .await;
    assert_eq!(wait_op(client, &current, false).await["state"], "done");
    assert!(
        tokio::time::timeout(Duration::from_millis(150), async {
            while let Some(record) = events.recv().await {
                if record.command == "remote.op" {
                    return;
                }
            }
        })
        .await
        .is_err()
    );
}
