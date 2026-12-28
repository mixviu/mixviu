// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

use futures_util::StreamExt;
use secret_service::{EncryptionType, SecretService};
use serde_json::{Value as Json, json};
use tempfile::TempDir;
use zbus::{
    Connection, Proxy,
    fdo::DBusProxy,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};
use zeroize::Zeroizing;

const NAME: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
const LOGIN: &str = "/org/freedesktop/secrets/collection/login";
const DEFAULT: &str = "/org/freedesktop/secrets/aliases/default";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
const SESSION: &str = "org.freedesktop.Secret.Session";
const FAILED: &str = "org.freedesktop.DBus.Error.Failed";
const LOCKED: &str = "org.freedesktop.Secret.Error.IsLocked";
const NO_SESSION: &str = "org.freedesktop.Secret.Error.NoSession";
const NOT_SUPPORTED: &str = "org.freedesktop.DBus.Error.NotSupported";

const LABEL: &str = "synthetic-label-secret-service-34";
const ACCOUNT: &str = "synthetic-account-secret-service-35";
const VALUE: &[u8] = b"synthetic-value-secret-service-36";
const TYPE: &str = "application/octet-stream";

type Paths = Vec<OwnedObjectPath>;
type Dictionary = HashMap<String, OwnedValue>;
type Wire = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

#[test]
fn secret_service_child() {
    if std::env::var_os("PORTALD_SECRET_SERVICE_CHILD").is_some() {
        let status = secret::main();
        std::process::exit(i32::from(status != std::process::ExitCode::SUCCESS));
    }
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Process {
    fn stop(&mut self) {
        // SAFETY: the unreaped Child still owns this process ID.
        let rc = unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM) };
        assert_eq!(rc, 0);
        assert!(self.0.wait().unwrap().success());
    }
}

struct Fixture {
    face: Option<Process>,
    store: Option<Process>,
    _dbus: Process,
    broker: test_broker::Broker,
    dir: TempDir,
    address: String,
    account: String,
}

impl Fixture {
    fn new() -> Option<Self> {
        let mut dbus = match Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => Process(child),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("private Secret Service integration skipped: dbus-daemon is unavailable");
                return None;
            }
            Err(error) => panic!("could not start private D-Bus: {error}"),
        };
        let mut address = String::new();
        BufReader::new(dbus.0.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        assert!(!address.trim().is_empty());
        let account = Command::new("id").arg("-un").output().unwrap();
        assert!(account.status.success());
        let dir = tempfile::tempdir().unwrap();
        for name in ["etc", "var", "run"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        Some(Self {
            face: None,
            store: None,
            _dbus: dbus,
            broker: test_broker::Broker::bounce_stable(),
            dir,
            address: address.trim().to_owned(),
            account: String::from_utf8(account.stdout).unwrap().trim().to_owned(),
        })
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(program.as_ref());
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("DBUS_SESSION_BUS_ADDRESS", &self.address)
            .env("MIX_BUS_SOCKET", &self.broker.endpoint)
            .env("MIX_NODED_URL", &self.broker.url)
            .env("MIX_BROKER_ACCOUNT", &self.account)
            .env("MIX_ETC", self.dir.path().join("etc"))
            .env("MIX_VAR", self.dir.path().join("var"))
            .env("MIX_RUN", self.dir.path().join("run"))
            .env("RUST_LOG", "trace");
        cmd
    }

    fn launch_face(&self, bypass: bool) -> Command {
        let mut cmd = self.command(env!("CARGO_BIN_EXE_portald"));
        cmd.arg("secrets");
        if bypass {
            cmd.arg("--allow-unbound-test-broker");
        }
        cmd
    }

    fn start_face(&mut self) {
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.path().join("face.log"))
            .unwrap();
        self.face = Some(Process(
            self.launch_face(true).stderr(stderr).spawn().unwrap(),
        ));
    }

    fn start_store(&mut self) {
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.path().join("store.log"))
            .unwrap();
        self.store = Some(Process(
            self.command(std::env::current_exe().unwrap())
                .args(["--exact", "secret_service_child", "--nocapture"])
                .env("PORTALD_SECRET_SERVICE_CHILD", "1")
                .stdout(Stdio::null())
                .stderr(stderr)
                .spawn()
                .unwrap(),
        ));
    }

    async fn connect(&self) -> Connection {
        zbus::connection::Builder::address(self.address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap()
    }

    async fn native(&self) -> bus::SupervisedClient {
        bus::SupervisedClient::connect_options("portald-contract-test", &self.broker.url)
            .verified_unix(self.broker.options())
            .connect()
            .await
            .unwrap()
    }

    async fn use_passphrase(&mut self) {
        self.store.take().unwrap().stop();
        let mut store = secret::Store::load(
            self.dir.path().join("var/secret"),
            self.dir.path().join("etc/secret-key"),
        )
        .unwrap();
        store
            .change_protection(Some(Zeroizing::new(b"synthetic-passphrase".to_vec())))
            .await
            .unwrap();
        drop(store);
        self.start_store();
    }
}

async fn wait(mut check: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !check().await {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("test fixture did not settle");
}

async fn proxy<'a>(conn: &Connection, path: &'a str, interface: &'a str) -> Proxy<'a> {
    zbus::proxy::Builder::new(conn)
        .destination(NAME)
        .unwrap()
        .path(path)
        .unwrap()
        .interface(interface)
        .unwrap()
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .unwrap()
}

async fn wait_name(conn: &Connection, owned: bool) {
    let dbus = DBusProxy::new(conn).await.unwrap();
    wait(async || dbus.name_has_owner(NAME.try_into().unwrap()).await.unwrap() == owned).await;
}

fn path(s: &str) -> OwnedObjectPath {
    s.try_into().unwrap()
}

fn expect_error<T>(result: zbus::Result<T>, name: &str) {
    match result {
        Err(zbus::Error::MethodError(actual, text, _)) => {
            assert_eq!(actual.as_str(), name);
            confidential(text.as_deref().unwrap_or("").as_bytes());
        }
        _ => panic!("expected D-Bus error {name}"),
    }
}

fn confidential(bytes: &[u8]) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let encoded = STANDARD.encode(VALUE);
    for sentinel in [
        LABEL.as_bytes(),
        ACCOUNT.as_bytes(),
        VALUE,
        encoded.as_bytes(),
    ] {
        assert!(
            !bytes.windows(sentinel.len()).any(|w| w == sentinel),
            "synthetic sentinel escaped"
        );
    }
}

async fn plain(service: &Proxy<'_>) -> OwnedObjectPath {
    let (_, session): (OwnedValue, OwnedObjectPath) = service
        .call("OpenSession", &("plain", Value::new("")))
        .await
        .unwrap();
    session
}

fn item_properties() -> Dictionary {
    HashMap::from([
        (
            "org.freedesktop.Secret.Item.Label".into(),
            OwnedValue::try_from(Value::new(LABEL)).unwrap(),
        ),
        (
            "org.freedesktop.Secret.Item.Attributes".into(),
            OwnedValue::try_from(Value::new(HashMap::from([("account", ACCOUNT)]))).unwrap(),
        ),
    ])
}

fn wire(session: &OwnedObjectPath, data: &[u8]) -> Wire {
    (session.clone(), Vec::new(), data.to_vec(), TYPE.to_owned())
}

async fn received(signals: &mut zbus::proxy::SignalStream<'_>) -> zbus::Message {
    tokio::time::timeout(Duration::from_secs(8), signals.next())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn real_clients_and_interface_contract() {
    let Some(mut f) = Fixture::new() else { return };
    f.start_store();
    let conn = f.connect().await;
    let native = f.native().await;
    let mut refused = Process(f.launch_face(false).stderr(Stdio::piped()).spawn().unwrap());
    wait(async || refused.0.try_wait().unwrap().is_some()).await;
    assert!(!refused.0.wait().unwrap().success());
    wait_name(&conn, false).await;

    let blocker = f.connect().await;
    blocker.request_name(NAME).await.unwrap();
    f.start_face();
    wait(async || {
        native
            .call("portald-secrets", "portald-secrets.status", Json::Null)
            .await
            .is_ok_and(|s| s["name_conflict"] == true && s["allow_unbound_test_broker"] == true)
    })
    .await;
    blocker.release_name(NAME).await.unwrap();
    wait_name(&conn, true).await;
    let service = proxy(&conn, ROOT, SERVICE).await;
    let collection = proxy(&conn, DEFAULT, COLLECTION).await;
    let props = proxy(&conn, DEFAULT, PROPERTIES).await;
    let service_props = proxy(&conn, ROOT, PROPERTIES).await;
    let collections: OwnedValue = service_props
        .call("Get", &(SERVICE, "Collections"))
        .await
        .unwrap();
    assert_eq!(Paths::try_from(collections).unwrap(), vec![path(LOGIN)]);
    let login: OwnedObjectPath = service.call("ReadAlias", &("default",)).await.unwrap();
    assert_eq!(login.as_str(), LOGIN);
    assert_eq!(
        service
            .call::<_, _, OwnedObjectPath>("ReadAlias", &("session",))
            .await
            .unwrap()
            .as_str(),
        "/"
    );
    service
        .call::<_, _, ()>("SetAlias", &("default", path(LOGIN)))
        .await
        .unwrap();
    expect_error(
        service
            .call::<_, _, ()>("SetAlias", &("other", path(LOGIN)))
            .await,
        NOT_SUPPORTED,
    );
    let (created, prompt): (OwnedObjectPath, OwnedObjectPath) = service
        .call("CreateCollection", &(Dictionary::new(), "other"))
        .await
        .unwrap();
    assert_eq!((created.as_str(), prompt.as_str()), (LOGIN, "/"));
    expect_error(
        service
            .call::<_, _, (OwnedObjectPath, OwnedObjectPath)>(
                "CreateCollection",
                &(Dictionary::new(), "session"),
            )
            .await,
        NOT_SUPPORTED,
    );
    expect_error(
        collection
            .call::<_, _, OwnedObjectPath>("Delete", &())
            .await,
        NOT_SUPPORTED,
    );
    let collection_properties: Dictionary = props.call("GetAll", &(COLLECTION,)).await.unwrap();
    assert_eq!(
        u64::try_from(collection_properties["Created"].try_clone().unwrap()).unwrap(),
        0
    );
    assert_eq!(
        u64::try_from(collection_properties["Modified"].try_clone().unwrap()).unwrap(),
        0
    );
    expect_error(
        service
            .call::<_, _, (OwnedValue, OwnedObjectPath)>(
                "OpenSession",
                &("unknown", Value::new("")),
            )
            .await,
        NOT_SUPPORTED,
    );

    let attrs = HashMap::from([("account", ACCOUNT)]);
    let dh = SecretService::connect_with_existing(EncryptionType::Dh, conn.clone())
        .await
        .unwrap();
    let login = dh.get_default_collection().await.unwrap();
    let mut created = collection.receive_signal("ItemCreated").await.unwrap();
    let mut changed = collection.receive_signal("ItemChanged").await.unwrap();
    let mut deleted = collection.receive_signal("ItemDeleted").await.unwrap();
    let mut collection_changed = service.receive_signal("CollectionChanged").await.unwrap();
    let mut properties_changed = props.receive_signal("PropertiesChanged").await.unwrap();
    let first = login
        .create_item(LABEL, attrs.clone(), VALUE, true, TYPE)
        .await
        .unwrap();
    assert!(first.get_secret().await.unwrap() == VALUE);
    let msg = received(&mut created).await;
    let created_path: OwnedObjectPath = msg.body().deserialize().unwrap();
    assert_eq!(created_path, first.item_path);
    let item_props = proxy(&conn, created_path.as_str(), PROPERTIES).await;
    let _: Dictionary = item_props.call("GetAll", &(ITEM,)).await.unwrap();
    let _: OwnedObjectPath = received(&mut collection_changed)
        .await
        .body()
        .deserialize()
        .unwrap();
    let _: (String, Dictionary, Vec<String>) = received(&mut properties_changed)
        .await
        .body()
        .deserialize()
        .unwrap();
    first.delete().await.unwrap();
    let deleted_path: OwnedObjectPath = received(&mut deleted).await.body().deserialize().unwrap();
    assert_eq!(deleted_path, first.item_path);
    let next = login
        .create_item(LABEL, attrs.clone(), VALUE, true, TYPE)
        .await
        .unwrap();
    let same = login
        .create_item("replacement", attrs.clone(), VALUE, true, TYPE)
        .await
        .unwrap();
    assert_eq!(next.item_path, same.item_path);
    let changed_path: OwnedObjectPath = received(&mut changed).await.body().deserialize().unwrap();
    assert_eq!(changed_path, same.item_path);
    same.set_label(LABEL).await.unwrap();
    assert!(same.get_label().await.unwrap() == LABEL);
    same.set_attributes(HashMap::from([("account", ACCOUNT), ("kind", "fixture")]))
        .await
        .unwrap();
    assert_eq!(same.get_attributes().await.unwrap().len(), 2);
    same.set_secret(VALUE, "text/plain").await.unwrap();
    assert!(same.get_secret().await.unwrap() == VALUE);
    assert_eq!(same.get_secret_content_type().await.unwrap(), "text/plain");
    assert!(same.get_created().await.unwrap() > 0);
    assert!(same.get_modified().await.unwrap() > 0);

    let query = HashMap::from([("account", ACCOUNT)]);
    let paths: Paths = collection.call("SearchItems", &(&query,)).await.unwrap();
    assert_eq!(paths.len(), 1);
    let item_path = paths[0].clone();
    let item = proxy(&conn, item_path.as_str(), ITEM).await;
    let session = plain(&service).await;
    let missing = path(&format!("{LOGIN}/00000000000000000000000000000000"));
    let batch: HashMap<OwnedObjectPath, Wire> = service
        .call(
            "GetSecrets",
            &(
                vec![item_path.clone(), missing, item_path.clone()],
                session.clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(batch.len(), 1);
    assert!(batch[&item_path].2 == VALUE);
    let other = f.connect().await;
    let other_service = proxy(&other, ROOT, SERVICE).await;
    expect_error(
        other_service
            .call::<_, _, HashMap<OwnedObjectPath, Wire>>(
                "GetSecrets",
                &(vec![item_path.clone()], session.clone()),
            )
            .await,
        NO_SESSION,
    );
    let other_session = proxy(&other, session.as_str(), SESSION).await;
    expect_error(
        other_session.call::<_, _, ()>("Close", &()).await,
        NO_SESSION,
    );

    let (locked, _): (Paths, OwnedObjectPath) =
        service.call("Lock", &(vec![path(DEFAULT)],)).await.unwrap();
    assert_eq!(locked, vec![path(DEFAULT)]);
    let hits = dh.search_items(query.clone()).await.unwrap();
    assert!(hits.unlocked.is_empty());
    assert_eq!(hits.locked.len(), 1);
    let disk = f.dir.path().join("var/secret/login.mx");
    let before = std::fs::read(&disk).unwrap();
    expect_error(
        collection
            .call::<_, _, (OwnedObjectPath, OwnedObjectPath)>(
                "CreateItem",
                &(
                    item_properties(),
                    wire(&session, b"replacement prohibited"),
                    true,
                ),
            )
            .await,
        LOCKED,
    );
    assert!(std::fs::read(&disk).unwrap() == before);
    expect_error(
        item.call::<_, _, Wire>("GetSecret", &(session.clone(),))
            .await,
        LOCKED,
    );
    let (unlocked, prompt): (Paths, OwnedObjectPath) = service
        .call("Unlock", &(vec![item_path.clone()],))
        .await
        .unwrap();
    assert_eq!(prompt.as_str(), "/");
    assert_eq!(unlocked, vec![item_path.clone()]);
    let session_proxy = proxy(&conn, session.as_str(), SESSION).await;
    session_proxy.call::<_, _, ()>("Close", &()).await.unwrap();
    expect_error(
        item.call::<_, _, Wire>("GetSecret", &(session.clone(),))
            .await,
        NO_SESSION,
    );

    test_secret_tool(&f);
    f.store.take().unwrap().stop();
    expect_error(
        service
            .call::<_, _, (Paths, Paths)>("SearchItems", &(&query,))
            .await,
        FAILED,
    );
    expect_error(
        props
            .call::<_, _, Dictionary>("GetAll", &(COLLECTION,))
            .await,
        FAILED,
    );
    f.start_store();
    wait(async || {
        service
            .call::<_, _, (Paths, Paths)>("SearchItems", &(&query,))
            .await
            .is_ok()
    })
    .await;
    assert!(same.get_secret().await.unwrap() == VALUE);
    f.broker.bounce();
    wait(async || {
        service
            .call::<_, _, (Paths, Paths)>("SearchItems", &(&query,))
            .await
            .is_ok()
    })
    .await;
    assert!(same.get_secret().await.unwrap() == VALUE);
    f.face.take().unwrap().stop();
    wait_name(&conn, false).await;
    f.start_face();
    wait_name(&conn, true).await;
    let reopened = SecretService::connect_with_existing(EncryptionType::Dh, conn)
        .await
        .unwrap();
    let hits = reopened.search_items(query).await.unwrap();
    assert_eq!(hits.unlocked.len(), 1);
    assert!(hits.unlocked[0].get_secret().await.unwrap() == VALUE);
    let history = native
        .call("secret", "secret.history", json!({"limit":1000}))
        .await
        .unwrap();
    confidential(history.to_string().as_bytes());
    let status = native
        .call("portald-secrets", "portald-secrets.status", Json::Null)
        .await
        .unwrap();
    confidential(status.to_string().as_bytes());
    for log in ["face.log", "store.log"] {
        confidential(&std::fs::read(f.dir.path().join(log)).unwrap());
    }
}

async fn unlock_prompt(conn: &Connection) -> OwnedObjectPath {
    let service = proxy(conn, ROOT, SERVICE).await;
    let (unlocked, prompt): (Paths, OwnedObjectPath) =
        service.call("Unlock", &(vec![path(LOGIN)],)).await.unwrap();
    assert!(unlocked.is_empty());
    assert!(
        prompt
            .as_str()
            .starts_with("/org/freedesktop/secrets/prompt/")
    );
    prompt
}

async fn completed(signals: &mut zbus::proxy::SignalStream<'_>, timeout: Duration) {
    let msg = tokio::time::timeout(timeout, signals.next())
        .await
        .unwrap()
        .unwrap();
    let (dismissed, unlocked): (bool, OwnedValue) = msg.body().deserialize().unwrap();
    assert!(dismissed);
    assert!(Paths::try_from(unlocked).unwrap().is_empty());
    // The method reply and the store's asynchronous completion can race.
    assert!(!matches!(
        tokio::time::timeout(Duration::from_millis(80), signals.next()).await,
        Ok(Some(_))
    ));
}

#[tokio::test]
async fn prompt_lifecycle_and_fault_states() {
    let Some(mut f) = Fixture::new() else { return };
    f.start_store();
    f.start_face();
    let conn = f.connect().await;
    wait_name(&conn, true).await;
    let dh = SecretService::connect_with_existing(EncryptionType::Dh, conn.clone())
        .await
        .unwrap();
    dh.get_default_collection()
        .await
        .unwrap()
        .create_item(
            LABEL,
            HashMap::from([("account", ACCOUNT)]),
            VALUE,
            true,
            TYPE,
        )
        .await
        .unwrap();

    // A damaged file and an unreadable key both fail, including Properties.GetAll.
    f.store.take().unwrap().stop();
    let db = f.dir.path().join("var/secret/login.mx");
    let saved = std::fs::read(&db).unwrap();
    std::fs::write(&db, b"invalid synthetic keyring").unwrap();
    f.start_store();
    let native = f.native().await;
    wait(async || {
        native
            .call("secret", "secret.props.get", json!({}))
            .await
            .is_ok_and(|p| p["state"] == "damaged")
    })
    .await;
    let service = proxy(&conn, ROOT, SERVICE).await;
    let props = proxy(&conn, DEFAULT, PROPERTIES).await;
    expect_error(
        service
            .call::<_, _, (Paths, Paths)>("SearchItems", &(HashMap::<String, String>::new(),))
            .await,
        FAILED,
    );
    expect_error(
        props
            .call::<_, _, Dictionary>("GetAll", &(COLLECTION,))
            .await,
        FAILED,
    );
    f.store.take().unwrap().stop();
    std::fs::write(&db, saved).unwrap();
    let key = f.dir.path().join("etc/secret-key/login.key");
    let saved_key = f.dir.path().join("etc/secret-key/fixture.key");
    std::fs::rename(&key, &saved_key).unwrap();
    f.start_store();
    wait(async || {
        native
            .call("secret", "secret.props.get", json!({}))
            .await
            .is_ok_and(|p| p["state"] == "key_missing")
    })
    .await;
    expect_error(
        service
            .call::<_, _, (Paths, Paths)>("SearchItems", &(HashMap::<String, String>::new(),))
            .await,
        FAILED,
    );
    std::fs::rename(&saved_key, &key).unwrap();
    let (_, no_prompt): (Paths, OwnedObjectPath) =
        service.call("Unlock", &(vec![path(LOGIN)],)).await.unwrap();
    assert_eq!(no_prompt.as_str(), "/");
    f.use_passphrase().await;
    wait(async || {
        native
            .call("secret", "secret.props.get", json!({}))
            .await
            .is_ok_and(|p| p["state"] == "locked" && p["protection"] == "passphrase")
    })
    .await;

    for method in ["Prompt", "Dismiss"] {
        let p = unlock_prompt(&conn).await;
        let prompt = proxy(&conn, p.as_str(), PROMPT).await;
        let mut signals = prompt.receive_signal("Completed").await.unwrap();
        if method == "Prompt" {
            prompt.call::<_, _, ()>(method, &("",)).await.unwrap();
        } else {
            prompt.call::<_, _, ()>(method, &()).await.unwrap();
        }
        completed(&mut signals, Duration::from_secs(5)).await;
    }

    let owner = f.connect().await;
    let p = unlock_prompt(&owner).await;
    let topic = bus::SupervisedClient::connect_options("portald-prompt-observer", &f.broker.url)
        .verified_unix(f.broker.options())
        .bounded_incoming_rpc(8)
        .connect()
        .await
        .unwrap();
    let mut events = topic.deliveries_bounded().unwrap();
    topic.subscribe_topic("secret.prompt.done").await.unwrap();
    owner.close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(bus::BoundedDeliveryEvent::Command(delivery)) = events.recv().await {
            let cmd = delivery.into_command();
            let event: Json = serde_json::from_str(&cmd.body).unwrap();
            if event["prompt"] == p.as_str().rsplit('/').next().unwrap() {
                assert_eq!(event["dismissed"], true);
                return;
            }
        }
        panic!("client departure did not cancel its prompt");
    })
    .await
    .unwrap();
    topic.close().await;

    // The process can vanish without publishing its completion.
    let p = unlock_prompt(&conn).await;
    let prompt = proxy(&conn, p.as_str(), PROMPT).await;
    let mut signals = prompt.receive_signal("Completed").await.unwrap();
    f.store.take().unwrap().0.kill().unwrap();
    completed(&mut signals, Duration::from_secs(12)).await;
    f.start_store();
    wait(async || {
        native
            .call("secret", "secret.props.get", json!({}))
            .await
            .is_ok()
    })
    .await;

    let p = unlock_prompt(&conn).await;
    let prompt = proxy(&conn, p.as_str(), PROMPT).await;
    let mut signals = prompt.receive_signal("Completed").await.unwrap();
    f.broker.bounce();
    completed(&mut signals, Duration::from_secs(12)).await;
    wait(async || {
        service
            .call::<_, _, (Paths, Paths)>("SearchItems", &(HashMap::<String, String>::new(),))
            .await
            .is_ok()
    })
    .await;

    let p = unlock_prompt(&conn).await;
    let prompt = proxy(&conn, p.as_str(), PROMPT).await;
    let mut signals = prompt.receive_signal("Completed").await.unwrap();
    completed(&mut signals, Duration::from_secs(130)).await;
    let p = unlock_prompt(&conn).await;
    let prompt = proxy(&conn, p.as_str(), PROMPT).await;
    let mut signals = prompt.receive_signal("Completed").await.unwrap();
    f.face.take().unwrap().stop();
    completed(&mut signals, Duration::from_secs(5)).await;
}

#[tokio::test]
async fn answered_prompt_exports_items_before_completion() {
    // 1a deliberately cannot answer a passphrase prompt. Use the real broker
    // and inject the documented future success event from its registered owner.
    let Some(mut f) = Fixture::new() else { return };
    let store = bus::SupervisedClient::connect_options("secret", &f.broker.url)
        .verified_unix(f.broker.options())
        .bounded_incoming_rpc(16)
        .connect()
        .await
        .unwrap();
    let mut commands = store.deliveries_bounded().unwrap();
    let responder = tokio::spawn(async move {
        let token = "12345678901234567890123456789012";
        let id = "98765432109876543210987654321098";
        while let Some(bus::BoundedDeliveryEvent::Command(delivery)) = commands.recv().await {
            let cmd = delivery.into_command();
            let reply = match cmd.command.as_str() {
                "secret.props.get" => json!({"state":"locked","generation":1}),
                "secret.search" => json!({"unlocked":[],"locked":[]}),
                "secret.unlock" => json!({"prompt":token}),
                "secret.prompt.show" | "secret.prompt.cancel" => json!({}),
                "secret.item.info" => {
                    json!({"label":LABEL,"attributes":{},"locked":false,"created":1,"modified":1})
                }
                _ => panic!("unexpected synthetic prompt fixture command"),
            };
            store.respond(&cmd, 0, &reply.to_string()).await.unwrap();
            if cmd.command == "secret.prompt.show" {
                // Repeated deliveries still result in one Completed.
                for _ in 0..2 {
                    let topic = "secret.prompt.done";
                    let body = json!({"prompt":token,"dismissed":false,"unlocked":[id]});
                    let event = bus::wire::BusMessage::new()
                        .with_header("command", topic)
                        .with_body(&body.to_string());
                    let headers = std::collections::BTreeMap::from([("name".into(), topic.into())]);
                    store
                        .call_with_headers("noded", "topic.publish", &headers, &event.to_wire())
                        .await
                        .unwrap();
                }
            }
        }
    });
    f.start_face();
    let conn = f.connect().await;
    wait_name(&conn, true).await;
    let p = unlock_prompt(&conn).await;
    let prompt = proxy(&conn, p.as_str(), PROMPT).await;
    let mut signals = prompt.receive_signal("Completed").await.unwrap();
    prompt.call::<_, _, ()>("Prompt", &("",)).await.unwrap();
    let message = received(&mut signals).await;
    let (dismissed, unlocked): (bool, OwnedValue) = message.body().deserialize().unwrap();
    assert!(!dismissed);
    let unlocked = Paths::try_from(unlocked).unwrap();
    assert_eq!(unlocked.len(), 1);
    let object = proxy(&conn, unlocked[0].as_str(), PROPERTIES).await;
    let _: Dictionary = object.call("GetAll", &(ITEM,)).await.unwrap();
    assert!(!matches!(
        tokio::time::timeout(Duration::from_millis(150), signals.next()).await,
        Ok(Some(_))
    ));
    responder.abort();
}

fn test_secret_tool(f: &Fixture) {
    let mut child = match f
        .command("secret-tool")
        .args([
            "store",
            "--label=Synthetic libsecret",
            "contract",
            "secret-tool",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => Process(child),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!(
                "secret-tool is unavailable; Rust clients exercised its create/search/read/delete calls"
            );
            return;
        }
        Err(error) => panic!("could not start secret-tool: {error}"),
    };
    child
        .0
        .stdin
        .take()
        .unwrap()
        .write_all(b"synthetic libsecret value")
        .unwrap();
    assert!(child.0.wait().unwrap().success());
    let result = f
        .command("secret-tool")
        .args(["lookup", "contract", "secret-tool"])
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).trim_end() == "synthetic libsecret value");
    assert!(
        f.command("secret-tool")
            .args(["clear", "contract", "secret-tool"])
            .status()
            .unwrap()
            .success()
    );
}
