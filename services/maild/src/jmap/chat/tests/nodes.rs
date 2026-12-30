// SPDX-License-Identifier: MIT OR Apache-2.0
//! Run with a built noded via the nodes/prove.mix worker recipe.
use super::*;
use crate::{
    config::Config,
    runtime::{RuntimeOpts, build_runtime},
};
use ::bus::native_client::{
    BrokerAccount, NodedClient, UnixConnectOptions, UnixConnectOutcome, VerifiedConnection,
};
use std::{
    fs,
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Instant,
};
use tokio::time::sleep;

const A: &str = "a@alpha.example.com";
const B: &str = "b@beta.example.com";
const CHILD: &str = "jmap::chat::tests::nodes::server";

mod checks;
mod failures;
mod mesh;
mod random;
mod review;
mod timing;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "child process of the node tests"]
async fn server() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let node = std::env::var("CHAT_FIXTURE")?;
    let base = std::env::current_dir()?;
    let path = |name: &str| base.join(name).display().to_string();
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        base_url: "http://127.0.0.1".into(),
        hostname: format!("{node}.example.com"),
        database_path: path("mail.db"),
        blob_dir: path("blobs"),
        mds_dir: path("mds"),
        spam_db_dir: Some(path("spam")),
        rule_stats_dir: Some(path("rules")),
        smtp_inbound: None,
        smtp_smtps: None,
        imap_imaps: None,
        spam_enabled: Some(false),
        ..Config::default()
    };
    let mail = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: true,
            disable_outbound_delivery: true,
            ..RuntimeOpts::default()
        },
    )
    .await?;
    let db = &mail.app_state.db;
    let runtime = &mail.app_state.domains_runtime;
    let key = RecordKey::collection(domains::namespace_name(), cfg.hostname.clone());
    if runtime.store().get(&key).await.is_err() {
        let mut rule = domains::defaults_value(&cfg.hostname);
        if let PropValue::Object(map) = &mut rule {
            map.insert("chat_group".into(), PropValue::String("mesh".into()));
        }
        runtime.set(key, rule, opts(Version::zero())).await?;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut access = json!({"url":format!("http://{}/jmap",listener.local_addr()?)});
    let props_accounts = base.join("props-accounts").exists();
    for name in ["a", "b", "c", "d"]
        .into_iter()
        .map(String::from)
        .chain((0..20).map(|i| format!("writer{i}")))
    {
        let address = format!("{name}@{}", cfg.hostname);
        let existing = member(&db.conn.lock().unwrap(), "email", &address)?;
        let account = if let Some(m) = existing {
            m.account
        } else if props_accounts && matches!(name.as_str(), "b" | "d") {
            // Alias administration requires a live accounts namespace record.
            let fields = PropValue::Object(
                [
                    ("email".into(), PropValue::String(address.clone())),
                    ("password".into(), PropValue::String("unused".into())),
                ]
                .into(),
            );
            mail.accounts_runtime()
                .set(
                    RecordKey::collection(crate::props::accounts::namespace_name(), &address),
                    fields,
                    opts(Version::zero()),
                )
                .await?;
            member(&db.conn.lock().unwrap(), "email", &address)?
                .ok_or_else(|| anyhow!("fixture account was not created"))?
                .account
        } else {
            create_account(db, &address)
        };
        let token = Uuid::new_v4().to_string();
        crate::db::token::insert(
            &db.conn,
            account,
            &crate::auth::tokens::hash_token(&token),
            None,
            3600,
        )
        .await?;
        if name == "b" && base.join("trace-events").exists() {
            let mut events = mail
                .app_state
                .state_tx
                .subscribe_types(account, true)
                .unwrap();
            let path = base.join("events");
            tokio::spawn(async move {
                use std::io::Write;
                while let Ok(event) = events.recv().await {
                    if let Ok(mut log) =
                        fs::OpenOptions::new().create(true).append(true).open(&path)
                    {
                        for chat in event.chat {
                            let _ = writeln!(log, "{}", serde_json::to_string(&chat).unwrap());
                        }
                    }
                }
            });
        }
        access[name] = json!({"id":account.to_string(),"token":token});
    }
    fs::write("starting", access.to_string())?;
    fs::rename("starting", "ready")?;
    axum::serve(listener, mail.router.clone()).await?;
    Ok(())
}

#[derive(Default)]
struct Process(Option<Child>);
impl Process {
    fn stop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    fn check(&mut self) {
        assert!(
            self.0.as_mut().unwrap().try_wait().unwrap().is_none(),
            "fixture process exited"
        );
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Node {
    name: &'static str,
    other: &'static str,
    root: PathBuf,
    url: String,
    broker: Process,
    mail: Process,
    admin: Option<VerifiedConnection>,
    http: reqwest::Client,
    access: Value,
}

impl Node {
    fn command(&self, bin: &Path) -> Command {
        let mut c = Command::new(bin);
        c.env_clear()
            .current_dir(&self.root)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.root.join("home"))
            .env("MIX_ETC", self.root.join("etc"))
            .env("MIX_VAR", self.root.join("var"))
            .env("MIX_RUN", self.root.join("run"))
            .env("MIX_BUS_SOCKET", self.root.join("run/bus.sock"))
            .env("MIX_NODE_CONFIG", self.root.join("etc/node.conf.mix"))
            .env("LOGS_DIRECTORY", self.root.join("log"))
            .env("MIX_BROKER_ACCOUNT", login());
        c
    }

    async fn connect(&mut self, name: &str) -> Result<VerifiedConnection> {
        let mut opts = UnixConnectOptions::new(BrokerAccount {
            // The two test brokers are children of this process.
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
        });
        opts.endpoint = Some(self.root.join("run/bus.sock"));
        let until = Instant::now() + Duration::from_secs(12);
        loop {
            self.broker.check();
            match NodedClient::connect_unix(name, &self.url, &opts, None).await {
                Ok(UnixConnectOutcome::VerifiedUnix(c)) => return Ok(c),
                e if Instant::now() > until => anyhow::bail!("broker unavailable {:?}", e.err()),
                _ => sleep(Duration::from_millis(50)).await,
            }
        }
    }

    fn client(&self) -> &NodedClient {
        self.admin.as_ref().unwrap().client()
    }

    async fn broker(&mut self) -> Result<()> {
        self.broker_with("enforce", true).await
    }

    async fn broker_with(&mut self, mode: &str, allow: bool) -> Result<()> {
        self.broker.stop();
        let bin = PathBuf::from(std::env::var("MIX_TEST_NATIVE_MAIL_NODED")?);
        self.broker.0 = Some(
            self.command(&bin)
                .args(["serve", "--no-monitor", "--no-log"])
                .spawn()?,
        );
        self.admin = Some(self.connect("operator").await?);
        let status = self
            .client()
            .call("noded", "noded.remote.status", json!({}))
            .await?;
        assert_eq!(status["admission"], "enforce");
        assert_eq!(status["remote_policy"], mode);
        if allow && status["runtime_allows"].as_array().unwrap().is_empty() {
            self.client().call("noded","noded.allow.grant",json!({
                "node":self.other,"account":login(),"service":"maild","transport":"ws-d2","agent":"deny",
                "commands":["maild.peer.line","maild.peer.hello","maild.peer.person","maild.peer.withdraw"],"seconds":3600
            })).await?;
        }
        Ok(())
    }

    async fn start(&mut self, point: &str) -> Result<()> {
        self.mail.stop();
        for name in ["ready", "paused"] {
            let _ = fs::remove_file(self.root.join(name));
        }
        self.mail.0 = Some(
            self.command(&std::env::current_exe()?)
                .args(["--ignored", "--exact", CHILD, "--nocapture"])
                .env("CHAT_FIXTURE", self.name)
                .env("MAILD_TEST_ROOT", &self.root)
                .env("MAILD_TEST_STOP", point)
                .spawn()?,
        );
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            self.mail.check();
            // A killed service can still be listed. Wait for a real answer.
            if self.root.join("ready").exists()
                && tokio::time::timeout(
                    Duration::from_millis(500),
                    self.client()
                        .call("maild", "maild.retention.status", json!({})),
                )
                .await
                .is_ok_and(|reply| reply.is_ok())
            {
                break;
            }
            anyhow::ensure!(Instant::now() < until, "maild timeout {}", self.name);
            sleep(Duration::from_millis(40)).await;
        }
        self.access = serde_json::from_slice(&fs::read(self.root.join("ready"))?)?;
        Ok(())
    }

    async fn neighbours(&self, nodes: Value) -> Result<()> {
        let headers = [
            ("namespace".into(), "chat_neighbours".into()),
            ("merge".into(), "replace".into()),
        ]
        .into();
        self.client()
            .call_with_headers(
                "maild",
                "maild.props.set",
                &headers,
                &json!({"suffix":"example.com","chat_group":"mesh","neighbours":nodes}).to_string(),
            )
            .await?;
        Ok(())
    }

    async fn api(&self, who: &str, method: &str, mut args: Value) -> Result<Value> {
        args["accountId"] = self.access[who]["id"].clone();
        let body = json!({"using":["urn:ietf:params:jmap:core","urn:ietf:params:jmap:mail",PROPERTY],"methodCalls":[[method,args,"id"]]});
        let response: Value = self
            .http
            .post(self.access["url"].as_str().unwrap())
            .bearer_auth(self.access[who]["token"].as_str().unwrap())
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        anyhow::ensure!(response["methodResponses"][0][0] == method, "{response}");
        Ok(response["methodResponses"][0][1].clone())
    }

    async fn send(&self, who: &str, line: &Value) -> Result<Value> {
        let response = self
            .api(who, "Email/set", json!({"create":{"m":{(PROPERTY):line}}}))
            .await?;
        anyhow::ensure!(response["created"]["m"].is_object(), "{response}");
        Ok(response["created"]["m"].clone())
    }

    async fn lines(&self, who: &str, id: &Value) -> Result<Value> {
        Ok(self
            .api(who, "Chat/lines", json!({"chatId":id,"limit":200}))
            .await?["lines"]
            .clone())
    }

    async fn nodes(&self) -> Result<Value> {
        Ok(self
            .client()
            .call("maild", "maild.nodes", json!({}))
            .await?["nodes"][0]
            .clone())
    }
}

fn login() -> String {
    String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout)
        .unwrap()
        .trim()
        .into()
}

async fn fixture(three: bool) -> Result<(Vec<Node>, tempfile::TempDir)> {
    let root = tempfile::tempdir_in("/tmp")?;
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o711))?;
    let mut signer = Command::new("mix");
    signer
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/jmap/chat/tests/fixtures/inventory.mix"
        ))
        .arg(root.path());
    let mut nodes = Vec::new();
    let mut hosts = vec![
        ("alpha", "beta", "127.0.0.2"),
        ("beta", "alpha", "127.0.0.3"),
    ];
    if three {
        hosts.push(("gamma", "alpha", "127.0.0.4"))
    }
    for (name, other, ip) in hosts {
        let port = TcpListener::bind((ip, 0))?.local_addr()?.port();
        signer.arg(port.to_string());
        nodes.push(Node {
            name,
            other,
            root: root.path().join(name),
            url: format!("ws://{ip}:{port}/ws"),
            broker: Process::default(),
            mail: Process::default(),
            admin: None,
            http: reqwest::Client::new(),
            access: Value::Null,
        });
    }
    anyhow::ensure!(signer.status()?.success(), "fixture signing failed");
    Ok((nodes, root))
}
async fn pair() -> Result<(Node, Node, tempfile::TempDir)> {
    let (mut nodes, root) = fixture(false).await?;
    let mut b = nodes.pop().unwrap();
    let mut a = nodes.pop().unwrap();
    tokio::try_join!(a.broker(), b.broker())?;
    tokio::try_join!(a.start(""), b.start(""))?;
    tokio::try_join!(
        a.neighbours(json!(["beta"])),
        b.neighbours(json!(["alpha"]))
    )?;
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let (one, two) = tokio::try_join!(a.nodes(), b.nodes())?;
        if one["outgoing"] == true
            && two["outgoing"] == true
            && one["incoming"] == "timed"
            && two["incoming"] == "timed"
        {
            break;
        }
        anyhow::ensure!(Instant::now() < until, "hello: {one} {two}");
        sleep(Duration::from_millis(100)).await;
    }
    Ok((a, b, root))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn simultaneous_standing() -> Result<()> {
    let (a, b, _root) = pair().await?;
    let one = start(B, "alpha");
    let two = start(A, "beta");
    let (first, second) = tokio::try_join!(a.send("a", &one), b.send("b", &two))?;
    assert_eq!(first["chatId"], second["chatId"]);
    assert_eq!(a.send("a", &one).await?["state"], "delivered");
    for (node, reader) in [(&a, "a"), (&b, "b")] {
        let lines = node.lines(reader, &first["chatId"]).await?;
        assert_eq!(lines.as_array().unwrap().len(), 2, "{lines}");
    }
    Ok(())
}
