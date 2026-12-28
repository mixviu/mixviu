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
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bus::native_client::{NodedClient, VerifiedConnection};
use serde_json::{Value, json};
use tokio::sync::{Mutex, RwLock};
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

#[derive(Debug)]
enum Error {
    IsLocked(String),
    NoSuchObject(String),
    NoSession(String),
    PromptUnavailable(String),
    // The standard D-Bus errors carry only fixed diagnostics.
    Dbus(zbus::fdo::Error),
}

impl zbus::DBusError for Error {
    fn name(&self) -> zbus::names::ErrorName<'_> {
        let name = match self {
            Self::IsLocked(_) => "org.freedesktop.Secret.Error.IsLocked",
            Self::NoSuchObject(_) => "org.freedesktop.Secret.Error.NoSuchObject",
            Self::NoSession(_) => "org.freedesktop.Secret.Error.NoSession",
            Self::PromptUnavailable(_) => "org.freedesktop.DBus.Error.Failed",
            Self::Dbus(error) => return error.name(),
        };
        zbus::names::ErrorName::from_static_str_unchecked(name)
    }

    fn description(&self) -> Option<&str> {
        match self {
            Self::IsLocked(hint)
            | Self::NoSuchObject(hint)
            | Self::NoSession(hint)
            | Self::PromptUnavailable(hint) => Some(hint),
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
    objects: Mutex<objects::Objects>,
}

impl Face {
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
        let mut body = Json(body);
        body.0["on_behalf_of"] = json!({"sender": who});
        let bytes = Zeroizing::new(body.0.to_string());
        drop(body);
        let (rc, reply) = self.broker("secret", command, &bytes).await?;
        if rc == 0 {
            return Ok(reply);
        }
        let hint = reply.0["hint"]
            .as_str()
            .unwrap_or("The login collection service is unavailable.");
        Err(match reply.0["error"].as_str() {
            Some("locked") => Error::IsLocked(hint.into()),
            Some("not_found") => Error::missing(),
            Some("prompt_unavailable") => Error::PromptUnavailable(hint.into()),
            _ => Error::failed(hint),
        })
    }

    async fn health(&self, who: &str) -> Result<Json> {
        let props = self.store(who, "secret.props.get", json!({})).await?;
        match props.0["state"].as_str() {
            Some("absent" | "unlocked" | "locked") => Ok(props),
            _ => {
                // Even key_missing can return a readable table. An empty value
                // read obtains the store's own fault hint without reading an item.
                self.store(who, "secret.item.get", json!({"ids":[]}))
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
    .map_err(|_| Error::unavailable())?;
    let (rc, bytes, _) = result.map_err(|_| Error::unavailable())?;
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

pub fn run(allow_unbound_test_broker: bool) -> anyhow::Result<()> {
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
    if allow_unbound_test_broker {
        eprintln!("portald-secrets: unbound test broker override enabled");
    }
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(lifecycle::run(allow_unbound_test_broker))
}
