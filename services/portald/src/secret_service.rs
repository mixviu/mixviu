// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Session-bus face of the login collection.

mod interfaces;
mod lifecycle;
mod objects;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use bus::native_client::{BrokerUnit, NodedClient, VerifiedConnection};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, RwLock, watch},
    time::Instant,
};
use zbus::{Connection, message::Header, zvariant::OwnedObjectPath};
use zeroize::{Zeroize, Zeroizing};

const NAME: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
const LOGIN: &str = "/org/freedesktop/secrets/collection/login";
const DEFAULT: &str = "/org/freedesktop/secrets/aliases/default";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
const TIMEOUT: Duration = Duration::from_secs(2);

type Result<T> = std::result::Result<T, Error>;
type Paths = Vec<OwnedObjectPath>;
type Attributes = HashMap<String, String>;

#[derive(Clone, Debug)]
enum Error {
    IsLocked(String),
    NoSuchObject(String),
    NoSession(String),
    PromptUnavailable(String),
    Recoverable(String),
    Timeout,
    // The standard D-Bus errors carry only fixed diagnostics.
    Dbus(zbus::fdo::Error),
}

impl zbus::DBusError for Error {
    fn name(&self) -> zbus::names::ErrorName<'_> {
        let name = match self {
            Self::IsLocked(_) => "org.freedesktop.Secret.Error.IsLocked",
            Self::NoSuchObject(_) => "org.freedesktop.Secret.Error.NoSuchObject",
            Self::NoSession(_) => "org.freedesktop.Secret.Error.NoSession",
            Self::PromptUnavailable(_) | Self::Recoverable(_) | Self::Timeout => {
                "org.freedesktop.DBus.Error.Failed"
            }
            Self::Dbus(error) => return error.name(),
        };
        zbus::names::ErrorName::from_static_str_unchecked(name)
    }

    fn description(&self) -> Option<&str> {
        match self {
            Self::IsLocked(hint)
            | Self::NoSuchObject(hint)
            | Self::NoSession(hint)
            | Self::PromptUnavailable(hint)
            | Self::Recoverable(hint) => Some(hint),
            Self::Timeout => Some("The Secret Service call timed out."),
            Self::Dbus(error) => error.description(),
        }
    }

    fn create_reply(&self, call: &Header<'_>) -> zbus::Result<zbus::Message> {
        zbus::Message::error(call, self.name())?.build(&self.description().unwrap_or_default())
    }
}

impl Error {
    fn failed(hint: impl Into<String>) -> Self {
        Self::Dbus(zbus::fdo::Error::Failed(hint.into()))
    }

    fn unavailable() -> Self {
        Self::failed("The login collection service is unavailable.")
    }

    fn invalid() -> Self {
        Self::Dbus(zbus::fdo::Error::InvalidArgs(
            "Invalid Secret Service arguments.".into(),
        ))
    }

    fn unsupported() -> Self {
        Self::Dbus(zbus::fdo::Error::NotSupported(
            "This operation is unavailable for the login collection.".into(),
        ))
    }

    fn missing() -> Self {
        Self::NoSuchObject("The object no longer exists.".into())
    }

    fn session() -> Self {
        Self::NoSession("The caller has no such session.".into())
    }
}

fn internal(_: zbus::Error) -> Error {
    Error::failed("The Secret Service object could not be served.")
}

fn path(p: impl TryInto<OwnedObjectPath, Error = zbus::zvariant::Error>) -> OwnedObjectPath {
    p.try_into().expect("internally generated object path")
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn item_path(id: &str) -> OwnedObjectPath {
    path(format!("{LOGIN}/{id}"))
}

fn item_id(p: &OwnedObjectPath) -> Option<&str> {
    p.as_str()
        .strip_prefix(LOGIN)?
        .strip_prefix('/')
        .filter(|id| valid_id(id))
}

fn sender<'a>(header: &'a Header<'_>) -> Result<&'a str> {
    header
        .sender()
        .map(|name| name.as_str())
        .ok_or_else(Error::invalid)
}

// Own and clear the parsed values, including labels and attribute map keys.
struct Json(Value);

impl Drop for Json {
    fn drop(&mut self) {
        fn wipe(value: &mut Value) {
            match value {
                Value::Object(map) => {
                    for (mut key, mut value) in std::mem::take(map) {
                        key.zeroize();
                        wipe(&mut value);
                    }
                }
                Value::Array(values) => values.iter_mut().for_each(wipe),
                Value::String(value) => value.zeroize(),
                _ => {}
            }
        }
        wipe(&mut self.0);
    }
}

struct Face {
    // Publish the exact socket that passed noded.info. An in-flight call
    // retains that socket even if a new one connects before it sends.
    bus: RwLock<Option<Arc<VerifiedConnection>>>,
    owned: AtomicBool,
    require_store_binding: bool,
    store_binding: AtomicBool,
    stalled: watch::Sender<bool>,
    recovered: AtomicU64,
    recovery: Mutex<Option<(Instant, Error)>>,
    // A completion can arrive before Unlock returns its prompt ID. Only
    // prompt-producing Unlocks and prompt event settlement share this lock.
    prompt_order: Mutex<()>,
    objects: Mutex<objects::Objects>,
}

async fn bounded<T>(call: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .map_err(|_| Error::Timeout)?
}

fn recoverable(code: &Value) -> bool {
    matches!(
        code.as_str(),
        Some("changed" | "io" | "key_missing" | "unsafe_permissions")
    )
}

impl Face {
    fn new(require_store_binding: bool) -> Self {
        Self {
            bus: RwLock::default(),
            owned: AtomicBool::new(false),
            require_store_binding,
            store_binding: AtomicBool::new(false),
            stalled: watch::channel(false).0,
            recovered: AtomicU64::new(0),
            recovery: Mutex::default(),
            prompt_order: Mutex::default(),
            objects: Mutex::default(),
        }
    }

    fn check_store_binding(&self, props: &Value) -> Result<()> {
        let binding = props["broker_unit_binding"].as_bool() == Some(true);
        self.store_binding.store(binding, Ordering::Release);
        if self.require_store_binding && !binding {
            return Err(Error::failed(
                "The login collection has not verified its broker unit.",
            ));
        }
        Ok(())
    }

    async fn broker(&self, service: &str, command: &str, body: &str) -> Result<(u8, Json)> {
        let link = self
            .bus
            .read()
            .await
            .clone()
            .ok_or_else(Error::unavailable)?;
        rpc(link.client(), service, command, &BTreeMap::new(), body).await
    }

    async fn store(&self, who: &str, command: &str, body: Value) -> Result<Json> {
        let sequence = self.recovered.load(Ordering::Acquire);
        let mut body = Json(body);
        body.0["on_behalf_of"] = json!({"sender": who});
        let bytes = Zeroizing::new(body.0.to_string());
        drop(body);
        let reply = self.store_request(command, &bytes, false).await;
        if matches!(reply, Err(Error::Recoverable(_)))
            || command == "secret.props.get"
                && reply.as_ref().is_ok_and(|p| recoverable(&p.0["state"]))
        {
            self.recover(who, sequence).await?;
            return self.store_request(command, &bytes, false).await;
        }
        reply
    }

    async fn store_direct(
        &self,
        who: &str,
        command: &str,
        body: Value,
        probe: bool,
    ) -> Result<Json> {
        let mut body = Json(body);
        body.0["on_behalf_of"] = json!({"sender": who});
        let bytes = Zeroizing::new(body.0.to_string());
        drop(body);
        self.store_request(command, &bytes, probe).await
    }

    async fn store_request(&self, command: &str, bytes: &str, probe: bool) -> Result<Json> {
        let mut stalled = self.stalled.subscribe();
        if !probe && *stalled.borrow_and_update() {
            return Err(Error::unavailable());
        }
        let props = command == "secret.props.get";
        if !props && self.require_store_binding && !self.store_binding.load(Ordering::Acquire) {
            return Err(Error::failed(
                "The login collection has not verified its broker unit.",
            ));
        }
        let result = tokio::select! {
            biased;
            _ = stalled.changed(), if !probe => return Err(Error::unavailable()),
            result = self.broker("secret", command, bytes) => result,
        };
        if matches!(result, Err(Error::Timeout)) {
            self.stalled.send_if_modified(|stalled| {
                let was_stalled = std::mem::replace(stalled, true);
                !was_stalled
            });
        }
        let (rc, reply) = result?;
        if rc == 0 {
            if props {
                self.check_store_binding(&reply.0)?;
            }
            if probe && props {
                self.stalled
                    .send_if_modified(|stalled| std::mem::replace(stalled, false));
            }
            return Ok(reply);
        }
        let hint = reply.0["hint"]
            .as_str()
            .unwrap_or("The login collection service is unavailable.");
        Err(match reply.0["error"].as_str() {
            Some("locked") => Error::IsLocked(hint.into()),
            Some("not_found") => Error::missing(),
            Some("prompt_unavailable") => Error::PromptUnavailable(hint.into()),
            _ if recoverable(&reply.0["error"]) => Error::Recoverable(hint.into()),
            _ => Error::failed(hint),
        })
    }

    async fn recover(&self, who: &str, sequence: u64) -> Result<()> {
        // One recovery owns unlock and its optional cancellation. Other
        // callers re-use that result without holding the object registry.
        let mut recovery = self.recovery.lock().await;
        if let Some((failed, error)) = recovery.as_ref()
            && failed.elapsed() < Duration::from_secs(3)
        {
            return Err(error.clone());
        }
        if sequence != self.recovered.load(Ordering::Acquire) && recovery.is_none() {
            return Ok(());
        }
        let result = async {
            let reply = self
                .store_direct(who, "secret.unlock", json!({}), false)
                .await?;
            if let Some(id) = reply.0["prompt"].as_str().filter(|id| valid_id(id)) {
                self.store_direct(who, "secret.prompt.cancel", json!({"prompt":id}), false)
                    .await?;
            }
            Ok(())
        }
        .await;
        *recovery = result
            .as_ref()
            .err()
            .map(|error: &Error| (Instant::now(), error.clone()));
        self.recovered.fetch_add(1, Ordering::Release);
        result
    }

    async fn health(&self, who: &str) -> Result<Json> {
        let props = self.store(who, "secret.props.get", json!({})).await?;
        match props.0["state"].as_str() {
            Some("absent" | "unlocked" | "locked") => Ok(props),
            _ => {
                // Even key_missing can return a readable table. An empty value
                // read obtains the store's own fault hint without reading an item.
                self.store_direct(who, "secret.item.get", json!({"ids":[]}), false)
                    .await?;
                Err(Error::unavailable())
            }
        }
    }

    async fn ready<'a>(&self, header: &'a Header<'_>, conn: &Connection) -> Result<&'a str> {
        if !self.owned.load(Ordering::Acquire) {
            return Err(Error::unavailable());
        }
        let name = header.sender().ok_or_else(Error::invalid)?;
        let dbus = zbus::fdo::DBusProxy::new(conn)
            .await
            .map_err(|_| Error::unavailable())?;
        let uid = dbus
            .get_connection_unix_user(name.clone().into())
            .await
            .map_err(|_| Error::unavailable())?;
        // SAFETY: geteuid takes no arguments.
        if uid != unsafe { libc::geteuid() } {
            return Err(Error::Dbus(zbus::fdo::Error::AccessDenied(
                "The caller must be the desk user.".into(),
            )));
        }
        sender(header)
    }

    async fn search(&self, who: &str, attributes: Value) -> Result<(Vec<String>, Vec<String>)> {
        let attributes = Json(attributes);
        self.health(who).await?;
        let mut attributes = attributes;
        let reply = self
            .store(
                who,
                "secret.search",
                json!({"attributes":attributes.0.take()}),
            )
            .await?;
        Ok((ids(&reply.0["unlocked"])?, ids(&reply.0["locked"])?))
    }
}

#[test]
fn production_requires_an_explicit_checked_store() {
    let face = Face::new(true);
    for props in [json!({}), json!({"broker_unit_binding":false})] {
        assert!(face.check_store_binding(&props).is_err());
        assert!(!face.store_binding.load(Ordering::Acquire));
    }
    assert!(
        face.check_store_binding(&json!({"broker_unit_binding":true}))
            .is_ok()
    );
    assert!(face.store_binding.load(Ordering::Acquire));
    assert!(Face::new(false).check_store_binding(&json!({})).is_ok());
}

async fn rpc(
    client: &NodedClient,
    service: &str,
    command: &str,
    headers: &BTreeMap<String, String>,
    body: &str,
) -> Result<(u8, Json)> {
    let result = tokio::time::timeout(
        TIMEOUT,
        client.call_with_headers_raw_within(service, command, headers, body, TIMEOUT),
    )
    .await
    .map_err(|_| Error::Timeout)?;
    let (rc, bytes, _) = result.map_err(|error| {
        if matches!(
            error.downcast_ref::<bus::ClientError>(),
            Some(bus::ClientError::Timeout { .. })
        ) {
            Error::Timeout
        } else {
            Error::unavailable()
        }
    })?;
    let bytes = Zeroizing::new(bytes);
    let value = serde_json::from_str(&bytes).map_err(|_| Error::unavailable())?;
    Ok((rc, Json(value)))
}

fn ids(value: &Value) -> Result<Vec<String>> {
    value
        .as_array()
        .ok_or_else(Error::unavailable)?
        .iter()
        .map(|id| {
            id.as_str()
                .filter(|id| valid_id(id))
                .map(str::to_owned)
                .ok_or_else(Error::unavailable)
        })
        .collect()
}

pub fn run(require_broker_unit: bool, allow_unbound_test_broker: bool) -> anyhow::Result<()> {
    use anyhow::Context;
    anyhow::ensure!(
        require_broker_unit != allow_unbound_test_broker,
        "select exactly one broker binding mode"
    );
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: setrlimit borrows a live rlimit and PR_SET_DUMPABLE takes an integer.
    let protected = unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) == 0
            && libc::setrlimit(libc::RLIMIT_CORE, &limit) == 0
    };
    anyhow::ensure!(protected, "could not make portald secrets non-dumpable");
    let unit = if require_broker_unit {
        Some(BrokerUnit::for_current_instance()
            .context("--require-broker-unit cannot read the caller's cgroup v2 membership")?
            .context("--require-broker-unit needs an instanced system service in the caller's cgroup v2 path")?)
    } else {
        None
    };
    if allow_unbound_test_broker {
        eprintln!("portald-secrets: unbound test broker override enabled");
    }
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(lifecycle::run(unit))
}
