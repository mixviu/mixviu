// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Session-bus face of the login collection.

mod interfaces;
mod lifecycle;
mod objects;
#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use bus::native_client::{BrokerUnit, NodedClient, VerifiedConnection};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, OwnedSemaphorePermit, RwLock, Semaphore, oneshot, watch},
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
const READ_BUDGET: Duration = Duration::from_secs(5);
const WRITE_BUDGET: Duration = Duration::from_secs(20);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const CALLS_TOTAL: usize = 64;
const CALLS_PER_SENDER: usize = 8;
const LATE_UNLOCKS: usize = 8;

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
    Stalled,
    // The standard D-Bus errors carry only fixed diagnostics.
    Dbus(zbus::fdo::Error),
}

impl zbus::DBusError for Error {
    fn name(&self) -> zbus::names::ErrorName<'_> {
        let name = match self {
            Self::IsLocked(_) => "org.freedesktop.Secret.Error.IsLocked",
            Self::NoSuchObject(_) => "org.freedesktop.Secret.Error.NoSuchObject",
            Self::NoSession(_) => "org.freedesktop.Secret.Error.NoSession",
            Self::PromptUnavailable(_) | Self::Recoverable(_) | Self::Timeout | Self::Stalled => {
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
            Self::Stalled => Some("The login collection service is unavailable."),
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

impl Json {
    fn attributes(attributes: Attributes) -> Self {
        Self(Value::Object(
            attributes
                .into_iter()
                .map(|(key, value)| (key, Value::String(value)))
                .collect(),
        ))
    }
}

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
    // Only one explicit Unlock can have an early prompt completion.
    prompt_order: Mutex<()>,
    prompt_epoch: AtomicU64,
    objects: Mutex<objects::Objects>,
    calls: Arc<Semaphore>,
    late_unlocks: Arc<Semaphore>,
    call_senders: std::sync::Mutex<HashMap<String, Weak<CallSender>>>,
    background: std::sync::Mutex<tokio::task::JoinSet<()>>,
    stopping: watch::Sender<bool>,
    #[cfg(test)]
    hooks: std::sync::Mutex<HashMap<&'static str, tests::Hook>>,
}

struct CallSender {
    slots: Arc<Semaphore>,
    gone: watch::Sender<bool>,
}

struct CallSlot {
    _total: OwnedSemaphorePermit,
    _local: OwnedSemaphorePermit,
    _sender: Arc<CallSender>,
}

enum Undo {
    None,
    Session(OwnedObjectPath),
    Prompt(OwnedObjectPath),
}

async fn bounded<T: Send + 'static>(
    face: Arc<Face>,
    conn: Connection,
    who: String,
    budget: Duration,
    call: impl Future<Output = Result<T>> + Send + 'static,
    undo: impl FnOnce(&T) -> Undo + Send + 'static,
) -> Result<T> {
    let deadline = Instant::now() + budget;
    let slot = tokio::time::timeout_at(deadline, face.call_slot(&who, &conn))
        .await
        .map_err(|_| Error::Timeout)??;
    if Instant::now() >= deadline {
        return Err(Error::Timeout);
    }
    let (send, reply) = oneshot::channel();
    let (accept, accepted) = oneshot::channel();
    tokio::spawn(async move {
        let _slot = slot;
        let result = call.await;
        let undo = result.as_ref().map_or(Undo::None, undo);
        if send.send(result).is_ok() && accepted.await.is_ok() {
            return;
        }
        match undo {
            Undo::None => {}
            Undo::Session(path) => {
                let _ = face.close_session(&conn, &who, &path).await;
            }
            Undo::Prompt(path) => {
                if let Some(id) = path
                    .as_str()
                    .strip_prefix(ROOT)
                    .and_then(|s| s.strip_prefix("/prompt/"))
                {
                    face.dismiss_where(
                        &conn,
                        |prompt, pending| prompt == id && pending.owner == who,
                        true,
                    )
                    .await;
                }
            }
        }
    });
    let result = tokio::time::timeout_at(deadline, reply)
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::unavailable())?;
    let _ = accept.send(());
    result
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
            prompt_epoch: AtomicU64::new(0),
            objects: Mutex::default(),
            calls: Arc::new(Semaphore::new(CALLS_TOTAL)),
            late_unlocks: Arc::new(Semaphore::new(LATE_UNLOCKS)),
            call_senders: std::sync::Mutex::default(),
            background: std::sync::Mutex::default(),
            stopping: watch::channel(false).0,
            #[cfg(test)]
            hooks: std::sync::Mutex::default(),
        }
    }

    fn call_sender(&self, who: &str) -> Arc<CallSender> {
        let mut senders = self.call_senders.lock().unwrap();
        senders.retain(|_, sender| sender.strong_count() != 0);
        if let Some(sender) = senders.get(who).and_then(Weak::upgrade) {
            return sender;
        }
        let sender = Arc::new(CallSender {
            slots: Arc::new(Semaphore::new(CALLS_PER_SENDER)),
            gone: watch::channel(false).0,
        });
        senders.insert(who.to_owned(), Arc::downgrade(&sender));
        sender
    }

    fn call_sender_left(&self, who: &str) {
        if let Some(sender) = self
            .call_senders
            .lock()
            .unwrap()
            .remove(who)
            .and_then(|weak| weak.upgrade())
        {
            sender.gone.send_replace(true);
        }
    }

    async fn call_slot(&self, who: &str, conn: &Connection) -> Result<CallSlot> {
        let mut stopping = self.stopping.subscribe();
        if *stopping.borrow() {
            return Err(Error::unavailable());
        }
        let sender = self.call_sender(who);
        let local = sender.slots.clone().try_acquire_owned().ok();
        let immediate = local
            .as_ref()
            .and_then(|_| self.calls.clone().try_acquire_owned().ok());
        let (local, total) = if let Some(total) = immediate {
            (local.unwrap(), total)
        } else {
            let mut gone = sender.gone.subscribe();
            let mut stalled = self.stalled.subscribe();
            if *stalled.borrow_and_update() {
                return Err(Error::Stalled);
            }
            tokio::select! {
                biased;
                _ = stopping.wait_for(|value| *value) => return Err(Error::unavailable()),
                _ = gone.wait_for(|value| *value) => return Err(Error::unavailable()),
                _ = stalled.changed() => return Err(Error::Stalled),
                slots = async {
                    // The departure may predate registration of this queue.
                    self.ready(who, conn).await?;
                    let local = match local {
                        Some(local) => local,
                        None => sender.slots.clone().acquire_owned().await.map_err(|_| Error::unavailable())?,
                    };
                    let total = self.calls.clone().acquire_owned().await.map_err(|_| Error::unavailable())?;
                    Ok::<_, Error>((local, total))
                } => slots?,
            }
        };
        Ok(CallSlot {
            _total: total,
            _local: local,
            _sender: sender,
        })
    }

    async fn drain_calls(&self) {
        let _drained = self.calls.acquire_many(CALLS_TOTAL as u32).await;
    }

    #[cfg(test)]
    async fn checkpoint(&self, at: &'static str) -> bool {
        let hook = self.hooks.lock().unwrap().remove(at);
        if let Some((entered, release)) = hook {
            let _ = entered.send(());
            return release.await.unwrap_or(false);
        }
        false
    }

    fn finish_in_background(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut background = self.background.lock().unwrap();
        while background.try_join_next().is_some() {}
        background.spawn(task);
    }

    async fn drain_background(&self) {
        let mut background = std::mem::take(&mut *self.background.lock().unwrap());
        while background.join_next().await.is_some() {}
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
        let reply = self.store_request(who, command, &bytes, false).await;
        if matches!(reply, Err(Error::Recoverable(_)))
            || command == "secret.props.get"
                && reply.as_ref().is_ok_and(|p| recoverable(&p.0["state"]))
        {
            self.recover(who, sequence).await?;
            return self.store_request(who, command, &bytes, false).await;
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
        self.store_request(who, command, &bytes, probe).await
    }

    async fn store_request(
        &self,
        who: &str,
        command: &str,
        bytes: &str,
        probe: bool,
    ) -> Result<Json> {
        let mut stalled = self.stalled.subscribe();
        let cancel = command == "secret.prompt.cancel";
        let unlock = command == "secret.unlock";
        let write = matches!(
            command,
            "secret.item.create" | "secret.item.set" | "secret.item.delete"
        );
        let may_be_in_progress = write || command == "secret.lock";
        if !probe && !cancel && *stalled.borrow_and_update() {
            return Err(Error::Stalled);
        }
        let props = command == "secret.props.get";
        if !props && self.require_store_binding && !self.store_binding.load(Ordering::Acquire) {
            return Err(Error::failed(
                "The login collection has not verified its broker unit.",
            ));
        }
        let link = self
            .bus
            .read()
            .await
            .clone()
            .ok_or_else(Error::unavailable)?;
        let client = link.client();
        let headers = BTreeMap::new();
        let limit = if write { WRITE_TIMEOUT } else { TIMEOUT };
        let result = if unlock {
            self.unlock_request(link, who, bytes).await
        } else {
            tokio::select! {
                biased;
                _ = stalled.changed(), if !probe && !cancel && !may_be_in_progress => return Err(Error::Stalled),
                result = rpc_within(client, "secret", command, &headers, bytes, limit) => result,
            }
        };
        if matches!(result, Err(Error::Timeout)) {
            self.mark_stalled();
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

    async fn unlock_request(
        &self,
        link: Arc<VerifiedConnection>,
        who: &str,
        bytes: &str,
    ) -> Result<(u8, Json)> {
        // The store scopes a prompt to this verified connection. Move only
        // the pending RPC to the late waiter, leaving call slots and locks here.
        let mut request = Box::pin({
            let link = link.clone();
            let bytes = Zeroizing::new(bytes.to_owned());
            async move {
                rpc_within(
                    link.client(),
                    "secret",
                    "secret.unlock",
                    &BTreeMap::new(),
                    &bytes,
                    Duration::from_secs(120),
                )
                .await
            }
        });
        if let Ok(reply) = tokio::time::timeout(TIMEOUT, &mut request).await {
            return reply;
        }
        if let Ok(slot) = self.late_unlocks.clone().try_acquire_owned() {
            let who = who.to_owned();
            let mut stopping = self.stopping.subscribe();
            self.finish_in_background(async move {
                let _slot = slot;
                let reply = tokio::select! {
                    _ = stopping.wait_for(|value| *value) => return,
                    reply = request => reply,
                };
                if let Ok((0, reply)) = reply
                    && let Some(id) = reply.0["prompt"].as_str().filter(|id| valid_id(id))
                {
                    let cancel = Zeroizing::new(
                        json!({"prompt":id,"on_behalf_of":{"sender":who}}).to_string(),
                    );
                    let _ = rpc(
                        link.client(),
                        "secret",
                        "secret.prompt.cancel",
                        &BTreeMap::new(),
                        &cancel,
                    )
                    .await;
                }
            });
        }
        Err(Error::Timeout)
    }

    fn mark_stalled(&self) {
        self.stalled
            .send_if_modified(|stalled| !std::mem::replace(stalled, true));
    }

    async fn recover(&self, who: &str, sequence: u64) -> Result<()> {
        // One recovery owns unlock and its optional cancellation. Other
        // callers re-use that result without holding the object registry.
        let mut recovery = self.recovery.lock().await;
        if *self.stopping.borrow() {
            return Err(Error::unavailable());
        }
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
            #[cfg(test)]
            self.checkpoint("recovery unlocked").await;
            if let Some(id) = reply.0["prompt"].as_str().filter(|id| valid_id(id)) {
                self.store_direct(who, "secret.prompt.cancel", json!({"prompt":id}), false)
                    .await?;
            }
            Ok(())
        }
        .await;
        #[cfg(test)]
        self.checkpoint("recovery result").await;
        *recovery = result
            .as_ref()
            .err()
            .filter(|error| !matches!(error, Error::Stalled | Error::Timeout))
            .map(|error: &Error| (Instant::now(), error.clone()));
        if result.is_ok() || recovery.is_some() {
            self.recovered.fetch_add(1, Ordering::Release);
        }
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

    async fn ready<'a>(&self, who: &'a str, conn: &Connection) -> Result<&'a str> {
        if !self.owned.load(Ordering::Acquire) {
            return Err(Error::unavailable());
        }
        let name = zbus::names::BusName::try_from(who).map_err(|_| Error::invalid())?;
        let uid = tokio::time::timeout(TIMEOUT, async {
            zbus::fdo::DBusProxy::new(conn)
                .await?
                .get_connection_unix_user(name)
                .await
        })
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::unavailable())?;
        // SAFETY: geteuid takes no arguments.
        if uid != unsafe { libc::geteuid() } {
            return Err(Error::Dbus(zbus::fdo::Error::AccessDenied(
                "The caller must be the desk user.".into(),
            )));
        }
        Ok(who)
    }

    async fn search(&self, who: &str, mut attributes: Json) -> Result<(Vec<String>, Vec<String>)> {
        self.health(who).await?;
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
    rpc_within(client, service, command, headers, body, TIMEOUT).await
}

async fn rpc_within(
    client: &NodedClient,
    service: &str,
    command: &str,
    headers: &BTreeMap<String, String>,
    body: &str,
    limit: Duration,
) -> Result<(u8, Json)> {
    let result = tokio::time::timeout(
        limit,
        client.call_with_headers_raw_within(service, command, headers, body, limit),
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
