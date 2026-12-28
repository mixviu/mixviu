// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! The remote citizen's native extension. Bus authority, site records and
//! tickets belong to its Mix script. Native handles stay in this generation.

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};

use mix::{
    error::MixError,
    evaluator::{Evaluator, sync_ext},
    value::Value,
};
use remote::{
    AuthSelection, BytePath, CertificateCheck, CertificateIdentity, ConnectOutcome, ConnectRequest,
    CredentialHandle, CredentialKind, CredentialSource, DeleteOutcome, Endpoint, ErrorCode,
    Listing, MkdirOutcome, PageBudget, PendingConnect, ProviderError, Registry, RenameMode,
    RenameOutcome, ReviewRequest, Session, SessionRole, Step, TrustBinding, TrustChallenge,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::bus::{json_to_value, value_to_json};

#[cfg(unix)]
#[path = "remote_transfer.rs"]
mod transfer;

const PAGE_BYTES: usize = 256 * 1024;
const PAGE_OVERHEAD: usize = 512;
const SNAPSHOT_IDLE: Duration = Duration::from_secs(60);
const CHALLENGE_LIFETIME: Duration = Duration::from_secs(120);
const HANDLE_LIMIT: usize = 128;
const CLEANUP_WAIT: Duration = Duration::from_secs(5);

type Result<T> = std::result::Result<T, ErrorCode>;

#[cfg(test)]
#[derive(Default)]
struct FixtureControls {
    hold_session_result: AtomicBool,
    disconnect_next: AtomicBool,
    omit_acceptability: AtomicBool,
}

#[cfg(test)]
#[derive(Clone, Default)]
struct FixtureCredentials {
    forgotten: Arc<Mutex<std::collections::HashSet<String>>>,
}

#[cfg(test)]
impl CredentialSource for FixtureCredentials {
    fn password(
        &self,
        handle: &CredentialHandle,
        step: &Step<'_>,
    ) -> remote::Result<remote::Secret> {
        if self.forgotten.lock().unwrap().contains(&handle.0) {
            return Err(ProviderError::SecretUnavailable);
        }
        #[cfg(target_os = "linux")]
        if std::env::var_os("REMOTED_PROOF_REAL_FTPS").is_some() {
            step.check()?;
            return Ok(remote::Secret::new(bus_test::proftpd::PASSWORD.to_vec()));
        }
        remote::fake::FakeCredentialSource::default().password(handle, step)
    }
}
struct SessionSlot {
    closed: AtomicBool,
    browse: Mutex<Browse>,
    _permit: HandlePermit,
}

#[cfg(not(test))]
struct Unavailable;

#[cfg(not(test))]
impl CredentialSource for Unavailable {
    fn password(&self, _: &CredentialHandle, _: &Step<'_>) -> remote::Result<remote::Secret> {
        Err(ProviderError::SecretUnavailable)
    }
}

pub(super) fn install(service: &str, evaluator: &mut Evaluator) {
    if service != "remote" {
        return;
    }
    let Some(registrar) = evaluator.worker_registrar() else {
        return;
    };
    let registry = Registry::default();
    #[cfg(test)]
    let (registry, credentials) = {
        use remote::fake::{FakePeer, FakeProvider, FakeSsh};
        let mut registry = registry;
        let mut provider = FakeProvider::new("r1");
        if let Some(root) = std::env::var_os("REMOTED_PROOF_FAKE_ROOT") {
            provider
                .attach_state(std::path::Path::new(&root))
                .expect("fixture state");
        }
        if std::env::var_os("REMOTED_PROOF_PLAIN").is_some() {
            provider.plain_rename_only = true;
            provider.refuse_plain_replacement = true;
        }
        if std::env::var_os("REMOTED_PROOF_LOSE_RENAME").is_some() {
            provider.mutation_reply = remote::fake::FakeReply::Lost;
        }
        if std::env::var_os("REMOTED_PROOF_NEW_PEER").is_some() {
            let mut check = FakeProvider::certificate();
            check.identity.fingerprint_sha256 = [3; 32];
            provider.set_peer(remote::fake::FakePeer::Ftps(check));
        }
        registry
            .register(Box::new(provider))
            .expect("fixture scheme");
        let ssh = FakeProvider::new("r2");
        let mut peer = FakeSsh::default();
        let mut wrong_key = peer.host_key.clone();
        wrong_key.fingerprint_sha256 = [4; 32];
        peer.known_hosts = Some(remote::KnownHostsRef {
            options: peer.options.clone(),
            accepted_key: wrong_key,
        });
        ssh.set_peer(FakePeer::Sftp(peer));
        registry.register(Box::new(ssh)).expect("fixture scheme");
        if std::env::var_os("REMOTED_PROOF_REAL_FTPS").is_some() {
            registry
                .register(Box::new(remote::ftps::FtpsProvider::default()))
                .expect("fixture FTPS scheme");
        }
        if let Some(config) = std::env::var_os("REMOTED_PROOF_REAL_SFTP") {
            let provider = remote::sftp::SftpProvider::new(
                "/usr/bin/ssh".into(),
                std::env::current_exe().unwrap(),
                Some(config.into()),
                None,
            )
            .expect("fixture SFTP provider");
            registry
                .register(Box::new(provider))
                .expect("fixture SFTP scheme");
        }
        (registry, FixtureCredentials::default())
    };
    #[cfg(not(test))]
    let credentials = Unavailable;
    let providers = registry.providers().map(|provider| json!({
        "scheme": provider.scheme, "label": provider.label, "default_port": provider.default_port,
        "credential_kinds": provider.credential_kinds, "host_suggestions": [],
    })).collect::<Vec<_>>();
    #[cfg(test)]
    let fixture_credentials = credentials.clone();
    // A retiring generation can still be destroying handles after reload.
    static LIMITS: OnceLock<HandleLimits> = OnceLock::new();
    let native = Arc::new(Native::new(
        registry,
        Box::new(credentials),
        LIMITS.get_or_init(HandleLimits::default).clone(),
    ));
    let reaper = Arc::clone(&native);
    evaluator.register(
        "remote_reap",
        sync_ext(move |_| Ok(json_to_value(&json!(reaper.reap())))),
    );
    for (name, action) in [
        (
            "remote_drop_session",
            Native::drop_session as fn(&Native, &str) -> bool,
        ),
        ("remote_drop_challenge", Native::drop_challenge),
        ("remote_session_live", Native::session_live),
    ] {
        let native = Arc::clone(&native);
        evaluator.register(
            name,
            sync_ext(move |args| {
                let [Value::String(id)] = args.as_slice() else {
                    return Err(MixError::structured("ARGUMENT", "Expected one handle."));
                };
                Ok(Value::Bool(action(&native, id)))
            }),
        );
    }
    #[cfg(test)]
    {
        let forgotten = Arc::clone(&fixture_credentials.forgotten);
        evaluator.register(
            "remote_forget",
            sync_ext(move |args| {
                let [Value::String(site)] = args.as_slice() else {
                    return Err(MixError::structured("ARGUMENT", "Expected a site ID."));
                };
                forgotten.lock().unwrap().insert(site.clone());
                Ok(Value::Bool(true))
            }),
        );
        #[cfg(target_os = "linux")]
        bus_test::install_fixture(
            evaluator,
            Arc::clone(&native),
            registrar.clone(),
            fixture_credentials,
        );
    }
    #[cfg(not(test))]
    evaluator.register("remote_forget", sync_ext(|_| Ok(Value::Bool(false))));
    evaluator.register(
        "remote_event_stream",
        sync_ext(|_| {
            #[cfg(test)]
            if std::env::var_os("REMOTED_PROOF_EVENTS").is_some() {
                return Ok(Value::Bool(true));
            }
            Ok(Value::Bool(false))
        }),
    );
    register_history(evaluator);
    #[cfg(unix)]
    transfer::install(evaluator, registrar.clone(), Arc::clone(&native));
    evaluator.register(
        "remote_private_storage",
        sync_ext(|args| {
            let [Value::String(path), Value::Bool(prepare)] = args.as_slice() else {
                return Err(MixError::structured("ARGUMENT", "Invalid storage request."));
            };
            let path = std::path::Path::new(path);
            let result = if *prepare {
                history::prepare_sqlite(path)
            } else {
                history::check_sqlite(path)
            };
            result.map_err(|_| {
                MixError::structured("STORAGE_UNSAFE", "Remote storage is not private.")
            })?;
            Ok(Value::Nil)
        }),
    );
    evaluator.register(
        "remote_providers",
        sync_ext(move |args| {
            if !args.is_empty() {
                return Err(MixError::structured("ARGUMENT", "Expected no arguments."));
            }
            Ok(json_to_value(&json!({"providers": providers})))
        }),
    );
    evaluator.register(
        "remote_path",
        sync_ext(|args| {
            let [arg] = args.as_slice() else {
                return Err(MixError::structured("ARGUMENT", "Expected one path."));
            };
            let path: BytePath = serde_json::from_value(value_to_json(arg))
                .map_err(|_| MixError::structured("ARGUMENT", "Invalid absolute byte path."))?;
            Ok(json_to_value(&json!(path)))
        }),
    );
    evaluator.register(
        "remote_submit",
        sync_ext(move |args| {
            let [arg] = args.as_slice() else {
                return Err(MixError::structured(
                    "ARGUMENT",
                    "Expected one native operation.",
                ));
            };
            let request: Request = serde_json::from_value(value_to_json(arg)).map_err(|_| {
                MixError::structured("ARGUMENT", "Invalid native remote operation.")
            })?;
            let sender = registrar.register()?;
            let handle = sender.id();
            let native = Arc::clone(&native);
            std::thread::Builder::new()
                .name("remote-io".into())
                .spawn(move || {
                    let step = Step {
                        deadline: Instant::now() + Duration::from_secs(15),
                        cancelled: &|| sender.is_cancelled(),
                    };
                    let record = match native.run(request, &step) {
                        Ok(body) => json!({"result": body}),
                        Err(code) => json!({"code": code}),
                    };
                    let session = record["result"]["session_id"].as_str().map(str::to_owned);
                    let challenge = record["result"]["challenge_id"].as_str().map(str::to_owned);
                    #[cfg(test)]
                    while session.is_some()
                        && native.fixture.hold_session_result.load(Relaxed)
                        && step.check().is_ok()
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    if !sender.finish(record) {
                        if let Some(id) = session {
                            native.drop_session(&id);
                        }
                        if let Some(id) = challenge {
                            native.drop_challenge(&id);
                        }
                    }
                })
                .map_err(|_| MixError::structured("WORKER_DIED", "Could not start remote I/O."))?;
            Ok(Value::String(handle))
        }),
    );
}

fn register_history(evaluator: &mut Evaluator) {
    use history::{History, Query};
    let store = RefCell::new(None);
    evaluator.register(
        "remote_history_store",
        sync_ext(move |args| {
            let [Value::String(path), Value::String(command), argument] = args.as_slice() else {
                return Err(MixError::structured("ARGUMENT", "Invalid history request."));
            };
            let argument = value_to_json(argument);
            let mut store = store.borrow_mut();
            let history: &mut History =
                store.get_or_insert_with(|| History::new(path.into(), "remote".into()));
            let degraded = |_| {
                MixError::structured("HISTORY_DEGRADED", "Remote history storage is unavailable.")
            };
            let invalid = || MixError::structured("ARGUMENT", "Invalid history filters.");
            match command.as_str() {
                "append" => {
                    let seq = history
                        .append(
                            argument["node"].as_str().ok_or_else(invalid)?,
                            argument["kind"].as_str().ok_or_else(invalid)?,
                            argument["ref"].clone(),
                            argument["data"].clone(),
                        )
                        .map_err(degraded)?;
                    Ok(Value::String(seq.to_string()))
                }
                "query" => {
                    let utc = |value: &Json| {
                        if value.is_null() {
                            return Ok(None);
                        }
                        let value = value
                            .as_str()
                            .filter(|s| s.ends_with('Z'))
                            .ok_or_else(invalid)?;
                        datetime::DateTime::parse_from_rfc3339(value)
                            .map(|time| Some(time.with_timezone(&datetime::Utc)))
                            .map_err(|_| invalid())
                    };
                    let query = Query {
                        after_seq: argument["after_seq"].as_u64().unwrap_or_default(),
                        since_utc: utc(&argument["since_utc"])?,
                        until_utc: utc(&argument["until_utc"])?,
                        limit: argument["limit"].as_u64().map(|limit| limit as usize),
                    };
                    let page = history.query(query).map_err(|error| {
                        if error.kind() == std::io::ErrorKind::InvalidInput {
                            invalid()
                        } else {
                            degraded(error)
                        }
                    })?;
                    Ok(json_to_value(&json!(page)))
                }
                _ => Err(invalid()),
            }
        }),
    );
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Connect {
        site: Box<Site>,
        session: String,
        challenge: String,
    },
    Answer {
        challenge: String,
        accept: bool,
    },
    List {
        session: String,
        path: BytePath,
        cursor: Option<String>,
        next: String,
        limit: usize,
        pane_generation: Option<u64>,
    },
    Stat {
        session: String,
        path: BytePath,
    },
    Mkdir {
        session: String,
        path: BytePath,
    },
    Delete {
        session: String,
        path: BytePath,
    },
    Rename {
        session: String,
        from: BytePath,
        to: BytePath,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Site {
    id: String,
    scheme: String,
    host: String,
    port: u16,
    user: String,
    kind: String,
    profile_ref: Option<String>,
    pin: Option<CertificateRecord>,
    review: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CertificateRecord {
    fingerprint_sha256: [u8; 32],
    subject: String,
    names: Vec<String>,
    valid_from_utc: String,
    valid_until_utc: String,
}

impl From<&CertificateIdentity> for CertificateRecord {
    fn from(identity: &CertificateIdentity) -> Self {
        Self {
            fingerprint_sha256: identity.fingerprint_sha256,
            subject: identity.subject.clone(),
            names: identity.names.clone(),
            valid_from_utc: identity.valid_from_utc.as_str().to_owned(),
            valid_until_utc: identity.valid_until_utc.as_str().to_owned(),
        }
    }
}

impl TryFrom<CertificateRecord> for CertificateIdentity {
    type Error = ProviderError;

    fn try_from(record: CertificateRecord) -> remote::Result<Self> {
        Ok(Self {
            fingerprint_sha256: record.fingerprint_sha256,
            subject: record.subject,
            names: record.names,
            valid_from_utc: record.valid_from_utc.parse()?,
            valid_until_utc: record.valid_until_utc.parse()?,
        })
    }
}

struct Native {
    registry: Registry,
    credentials: Box<dyn CredentialSource>,
    sessions: Mutex<HashMap<String, Arc<SessionSlot>>>,
    pending: Mutex<HashMap<String, Pending>>,
    limits: HandleLimits,
    // All sessions together share the 16 snapshot slots.
    snapshots: Arc<std::sync::atomic::AtomicUsize>,
    cleanup: Cleanup,
    #[cfg(test)]
    fixture: FixtureControls,
}

struct Browse {
    // Drop unfinished listings before their control session.
    listings: HashMap<String, Snapshot>,
    session: Box<dyn Session>,
    #[cfg(test)]
    _drop_probe: Option<DropProbe>,
}

#[cfg(test)]
struct DropProbe(Option<Box<dyn FnOnce() + Send>>);

#[cfg(test)]
impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.take().unwrap()();
    }
}

#[derive(Clone, Default)]
struct HandleLimits {
    sessions: Arc<AtomicUsize>,
    questions: Arc<AtomicUsize>,
}

// The permit follows the provider handle through retirement and destruction.
struct HandlePermit(Arc<AtomicUsize>);

impl HandlePermit {
    fn reserve(count: &Arc<AtomicUsize>) -> Result<Self> {
        count
            .try_update(Relaxed, Relaxed, |n| (n < HANDLE_LIMIT).then_some(n + 1))
            .map_err(|_| ErrorCode::Busy)?;
        Ok(Self(Arc::clone(count)))
    }
}

impl Drop for HandlePermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

struct Snapshot {
    path: BytePath,
    pane_generation: Option<u64>,
    touched: Instant,
    listing: Box<dyn Listing>,
    slots: Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        self.slots
            .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

struct Pending {
    expires: Instant,
    acceptable: bool,
    session_id: String,
    cancelled: Arc<AtomicBool>,
    continuation: Option<Continuation>,
}

struct Continuation {
    handle: Box<dyn PendingConnect>,
    #[cfg(test)]
    _drop_probe: Option<DropProbe>,
    _permit: HandlePermit,
}

enum Retired {
    Session(Arc<SessionSlot>),
    Pending(Continuation),
}

// Provider drops can reap children. Keep that work off the event loop,
// including when all native worker slots are in use.
struct Cleanup {
    sender: Option<mpsc::Sender<Retired>>,
    finished: Mutex<mpsc::Receiver<()>>,
}

impl Cleanup {
    fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        std::thread::Builder::new()
            .name("remote-cleanup".into())
            .spawn(move || {
                for retired in receiver {
                    match retired {
                        Retired::Session(slot) => drop(slot),
                        Retired::Pending(pending) => drop(pending),
                    }
                }
                let _ = done.send(());
            })
            .expect("start remote cleanup");
        Self {
            sender: Some(sender),
            finished: Mutex::new(finished),
        }
    }

    fn retire(&self, handle: Retired) {
        let _ = self.sender.as_ref().unwrap().send(handle);
    }

    fn cancel(&self, pending: Pending) {
        pending.cancelled.store(true, Relaxed);
        if let Some(continuation) = pending.continuation {
            self.retire(Retired::Pending(continuation));
        }
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        drop(self.sender.take());
        let _ = self.finished.get_mut().unwrap().recv_timeout(CLEANUP_WAIT);
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        for (_, slot) in self.sessions.get_mut().unwrap().drain() {
            slot.closed.store(true, Relaxed);
            self.cleanup.retire(Retired::Session(slot));
        }
        for (_, pending) in self.pending.get_mut().unwrap().drain() {
            self.cleanup.cancel(pending);
        }
    }
}

fn code(error: ProviderError) -> ErrorCode {
    ErrorCode::Provider(error)
}

impl Native {
    fn new(
        registry: Registry,
        credentials: Box<dyn CredentialSource>,
        limits: HandleLimits,
    ) -> Self {
        Self {
            registry,
            credentials,
            sessions: Mutex::default(),
            pending: Mutex::default(),
            limits,
            snapshots: Arc::default(),
            cleanup: Cleanup::new(),
            #[cfg(test)]
            fixture: FixtureControls::default(),
        }
    }

    fn run(&self, request: Request, step: &Step<'_>) -> Result<Json> {
        step.check()?;
        match request {
            Request::Connect {
                site,
                session,
                challenge,
            } => self.connect(*site, session, challenge, step),
            Request::Answer { challenge, accept } => self.answer(&challenge, accept, step),
            Request::List {
                session,
                path,
                cursor,
                next,
                limit,
                pane_generation,
            } => self.with_browse(&session, step, true, |browse, step| {
                self.list(browse, path, cursor, next, limit, pane_generation, step)
            }),
            Request::Stat { session, path } => self.with_session(&session, step, |browse, step| {
                Ok(json!({"meta": browse.stat(&path, step)?}))
            }),
            Request::Mkdir { session, path } => {
                self.with_session(&session, step, |browse, step| {
                    if !browse.capabilities_at(&path, step)?.mkdir {
                        return Err(ProviderError::Unsupported.into());
                    }
                    match browse.mkdir(&path, step)? {
                        MkdirOutcome::Created => Ok(json!({"created": true})),
                        MkdirOutcome::Unknown => Err(ErrorCode::OutcomeUnknown),
                    }
                })
            }
            Request::Rename { session, from, to } => {
                self.with_session(&session, step, |browse, step| {
                    if !browse.capabilities_at(&to, step)?.no_clobber_rename {
                        return Err(ProviderError::Unsupported.into());
                    }
                    match browse.rename(&from, &to, RenameMode::NoClobber, step)? {
                        RenameOutcome::Renamed => Ok(json!({"renamed": true})),
                        RenameOutcome::TargetExists => Err(ProviderError::Exists.into()),
                        RenameOutcome::Unsupported => Err(ProviderError::Unsupported.into()),
                        RenameOutcome::Refused => Err(ProviderError::RemoteRefused.into()),
                        RenameOutcome::NotFound => Err(ProviderError::NotFound.into()),
                        RenameOutcome::PermissionDenied => Err(ProviderError::Permission.into()),
                        RenameOutcome::Unknown => Err(ErrorCode::OutcomeUnknown),
                    }
                })
            }
            Request::Delete { session, path } => {
                self.with_session(&session, step, |browse, step| {
                    if !browse.capabilities_at(&path, step)?.delete {
                        return Err(ProviderError::Unsupported.into());
                    }
                    match browse.delete(&path, step)? {
                        DeleteOutcome::Deleted => Ok(json!({"deleted": true})),
                        DeleteOutcome::NotFound => Err(ProviderError::NotFound.into()),
                        DeleteOutcome::NotEmpty => Err(ProviderError::NotEmpty.into()),
                        DeleteOutcome::PermissionDenied => Err(ProviderError::Permission.into()),
                        DeleteOutcome::Refused => Err(ProviderError::RemoteRefused.into()),
                        DeleteOutcome::Unsupported => Err(ProviderError::Unsupported.into()),
                        DeleteOutcome::Unknown => Err(ErrorCode::OutcomeUnknown),
                    }
                })
            }
        }
    }

    fn reap(&self) -> Vec<String> {
        let mut sessions = self.sessions.lock().unwrap();
        let expired: Vec<_> = sessions
            .iter()
            .filter(|(_, slot)| {
                slot.browse.try_lock().is_ok_and(|browse| {
                    if !Self::expired_listing(&browse) {
                        return false;
                    }
                    slot.closed.store(true, Relaxed);
                    true
                })
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &expired {
            self.cleanup
                .retire(Retired::Session(sessions.remove(id).unwrap()));
        }
        expired
    }

    fn expired_listing(browse: &Browse) -> bool {
        browse
            .listings
            .values()
            .any(|page| page.touched.elapsed() >= SNAPSHOT_IDLE)
    }

    fn drop_session(&self, id: &str) -> bool {
        let mut sessions = self.sessions.lock().unwrap();
        let Some(slot) = sessions.remove(id) else {
            return false;
        };
        slot.closed.store(true, Relaxed);
        self.cleanup.retire(Retired::Session(slot));
        true
    }

    fn drop_challenge(&self, id: &str) -> bool {
        let mut waiting = self.pending.lock().unwrap();
        let Some(pending) = waiting.remove(id) else {
            return false;
        };
        self.cleanup.cancel(pending);
        true
    }

    fn session_live(&self, id: &str) -> bool {
        self.sessions
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|slot| !slot.closed.load(Relaxed))
    }

    fn slot(&self, session: &str) -> Result<Arc<SessionSlot>> {
        self.sessions
            .lock()
            .unwrap()
            .get(session)
            .cloned()
            .ok_or_else(|| ProviderError::Disconnected.into())
    }

    fn with_session(
        &self,
        id: &str,
        step: &Step<'_>,
        action: impl FnOnce(&mut dyn Session, &Step<'_>) -> Result<Json>,
    ) -> Result<Json> {
        self.with_browse(id, step, false, |browse, step| {
            action(browse.session.as_mut(), step)
        })
    }

    fn with_browse(
        &self,
        id: &str,
        step: &Step<'_>,
        listing: bool,
        action: impl FnOnce(&mut Browse, &Step<'_>) -> Result<Json>,
    ) -> Result<Json> {
        let slot = self.slot(id)?;
        let step = Step {
            deadline: step.deadline,
            cancelled: &|| slot.closed.load(Relaxed) || (step.cancelled)(),
        };
        let mut browse = slot.browse.try_lock().map_err(|_| ErrorCode::Busy)?;
        let expired = Self::expired_listing(&browse);
        #[cfg(test)]
        let expired = expired || self.fixture.disconnect_next.swap(false, Relaxed);
        let result = if expired || slot.closed.load(Relaxed) {
            Err(ProviderError::Disconnected.into())
        } else {
            step.check()
                .map_err(code)
                .and_then(|()| action(&mut browse, &step))
        };
        let dead = matches!(
            result,
            Err(ErrorCode::Provider(ProviderError::Disconnected))
        ) || (listing && result.is_err() && !matches!(result, Err(ErrorCode::Busy)));
        if dead {
            slot.closed.store(true, Relaxed);
            drop(browse);
            self.drop_session(id);
        }
        result
    }

    fn connected(&self, id: String, session: Box<dyn Session>) -> Result<Json> {
        let caps = session.capabilities();
        let binding = (session.identity().role == SessionRole::Transfer).then(|| {
            let identity = session.identity();
            json!({
                "scheme": identity.scheme, "host": identity.endpoint.host,
                "port": identity.endpoint.port, "user": identity.endpoint.user
            })
        });
        let mut sessions = self.sessions.lock().unwrap();
        if sessions.contains_key(&id) {
            return Err(ErrorCode::Busy);
        }
        let permit = HandlePermit::reserve(&self.limits.sessions)?;
        sessions.insert(
            id.clone(),
            Arc::new(SessionSlot {
                closed: AtomicBool::new(false),
                browse: Mutex::new(Browse {
                    session,
                    listings: HashMap::new(),
                    #[cfg(test)]
                    _drop_probe: None,
                }),
                _permit: permit,
            }),
        );
        let mut result = json!({"session_id": id, "effective_caps": caps});
        if let Some(binding) = binding {
            result["bound_endpoint"] = binding;
        }
        Ok(result)
    }

    fn connect(
        &self,
        site: Site,
        session: String,
        challenge_id: String,
        step: &Step<'_>,
    ) -> Result<Json> {
        self.connect_role(site, session, challenge_id, SessionRole::Browse, step)
    }

    fn connect_role(
        &self,
        site: Site,
        session: String,
        challenge_id: String,
        role: SessionRole,
        step: &Step<'_>,
    ) -> Result<Json> {
        let provider = self.registry.get(&site.scheme)?;
        let pin = site.pin.map(CertificateIdentity::try_from).transpose()?;
        if site.review {
            let pin = pin.ok_or(ErrorCode::Stale)?;
            let next = provider.review(
                &ReviewRequest {
                    host: &site.host,
                    port: site.port,
                    pin: &pin,
                },
                step,
            )?;
            let old_valid_until =
                datetime::DateTime::parse_from_rfc3339(pin.valid_until_utc.as_str())
                    .map_err(|_| code(ProviderError::Protocol))?;
            let old_expired_or_near =
                old_valid_until.timestamp() <= datetime::Utc::now().timestamp() + 30 * 86_400;
            return Ok(json!({
                "challenge_id": challenge_id, "kind": "trust_replace",
                "details": {
                    "identity_kind": "certificate_pin", "host": site.host, "port": site.port,
                    "old": cert_view(&pin), "new": cert_view(&next.identity),
                    "signature_ok": next.signature_ok, "dates_ok": next.dates_ok,
                    "names_match_old": pin.names.iter().all(|name| next.identity.names.contains(name))
                        && next.identity.names.iter().all(|name| pin.names.contains(name)),
                    "names_match_host": next.names_match_host, "old_expired_or_near": old_expired_or_near,
                    "publicly_trusted": next.trusted_without_pin(), "acceptable": next.acceptable(),
                },
                "pin": persisted_pin(&next),
            }));
        }
        let kind = match site.kind.as_str() {
            "password" => CredentialKind::Password,
            "agent_key" => CredentialKind::AgentKey,
            "key_file" => CredentialKind::KeyFile,
            _ => return Err(ProviderError::Argument.into()),
        };
        let endpoint = Endpoint {
            host: site.host,
            port: site.port,
            user: site.user,
        };
        let outcome = provider.connect(
            &ConnectRequest {
                endpoint: &endpoint,
                role,
                auth: &AuthSelection {
                    kind,
                    profile_ref: site.profile_ref,
                },
                credential: (kind == CredentialKind::Password)
                    .then_some(CredentialHandle(site.id))
                    .as_ref(),
                trust: pin.map(TrustBinding::CertificatePin).as_ref(),
            },
            self.credentials.as_ref(),
            step,
        )?;
        match outcome {
            ConnectOutcome::Connected(connected) => self.connected(session, connected),
            ConnectOutcome::Waiting { challenge, pending } => {
                let (details, pin, acceptable) = match challenge {
                    TrustChallenge::CertificatePin(certificate) => {
                        let mut details = cert_view(&certificate.identity);
                        details["identity_kind"] = json!("certificate_pin");
                        details["names_match_host"] = json!(certificate.names_match_host);
                        details["signature_ok"] = json!(certificate.signature_ok);
                        details["dates_ok"] = json!(certificate.dates_ok);
                        #[cfg(test)]
                        let omit = self.fixture.omit_acceptability.load(Relaxed);
                        #[cfg(not(test))]
                        let omit = false;
                        if !omit {
                            details["acceptable"] = json!(certificate.acceptable());
                        }
                        (
                            details,
                            persisted_pin(&certificate),
                            certificate.acceptable(),
                        )
                    }
                    TrustChallenge::HostKey(identity) => (
                        json!({"identity_kind": "host_key", "fingerprint": fingerprint(identity.fingerprint_sha256), "fields": [], "acceptable": true,
                            "names_match_host": null, "signature_ok": null, "dates_ok": null}),
                        None,
                        true,
                    ),
                };
                let mut details = details;
                details["host"] = json!(endpoint.host);
                details["port"] = json!(endpoint.port);
                let mut waiting = self.pending.lock().unwrap();
                if waiting.contains_key(&challenge_id) {
                    return Err(ErrorCode::Busy);
                }
                let permit = HandlePermit::reserve(&self.limits.questions)?;
                waiting.insert(
                    challenge_id.clone(),
                    Pending {
                        expires: Instant::now() + CHALLENGE_LIFETIME,
                        acceptable,
                        session_id: session,
                        cancelled: Arc::default(),
                        continuation: Some(Continuation {
                            handle: pending,
                            #[cfg(test)]
                            _drop_probe: None,
                            _permit: permit,
                        }),
                    },
                );
                Ok(
                    json!({"challenge_id": challenge_id, "kind": "trust", "details": details, "pin": pin}),
                )
            }
        }
    }

    fn answer(&self, id: &str, accept: bool, step: &Step<'_>) -> Result<Json> {
        let mut waiting = self.pending.lock().unwrap();
        let pending = waiting.get_mut(id).ok_or(ErrorCode::ChallengeExpired)?;
        if pending.expires <= Instant::now() {
            drop(waiting);
            self.drop_challenge(id);
            return Err(ErrorCode::ChallengeExpired);
        }
        if accept && !pending.acceptable {
            return Err(ProviderError::TrustInvalid.into());
        }
        let continuation = pending
            .continuation
            .take()
            .ok_or(ErrorCode::ChallengeExpired)?;
        let session_id = pending.session_id.clone();
        let cancelled = Arc::clone(&pending.cancelled);
        drop(waiting);
        let step = Step {
            deadline: step.deadline,
            cancelled: &|| cancelled.load(Relaxed) || (step.cancelled)(),
        };
        let result = if accept {
            continuation
                .handle
                .accept(self.credentials.as_ref(), &step)
                .and_then(|session| {
                    step.check()?;
                    Ok(session)
                })
                .map(Some)
        } else {
            drop(continuation);
            Ok(None)
        };
        self.pending.lock().unwrap().remove(id);
        match result? {
            Some(session) => self.connected(session_id, session),
            None => Ok(json!({"declined": true})),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn list(
        &self,
        browse: &mut Browse,
        path: BytePath,
        cursor: Option<String>,
        next: String,
        limit: usize,
        pane_generation: Option<u64>,
        step: &Step<'_>,
    ) -> Result<Json> {
        use std::sync::atomic::Ordering::Relaxed;
        if !(1..=200).contains(&limit) {
            return Err(ProviderError::Argument.into());
        }
        let mut snapshot = if let Some(cursor) = cursor {
            let snapshot = browse
                .listings
                .get(&cursor)
                .ok_or(ErrorCode::CursorExpired)?;
            if snapshot.path != path
                || snapshot.pane_generation != pane_generation
                || snapshot.touched.elapsed() >= SNAPSHOT_IDLE
            {
                return Err(ErrorCode::CursorExpired);
            }
            browse.listings.remove(&cursor).unwrap()
        } else {
            if browse.listings.len() >= 4 {
                return Err(ErrorCode::Busy);
            }
            self.snapshots
                .try_update(Relaxed, Relaxed, |count| (count < 16).then_some(count + 1))
                .map_err(|_| ErrorCode::Busy)?;
            let listing = match browse.session.list(&path, step) {
                Ok(listing) => listing,
                Err(error) => {
                    self.snapshots.fetch_sub(1, Relaxed);
                    return Err(error.into());
                }
            };
            Snapshot {
                path,
                pane_generation,
                touched: Instant::now(),
                listing,
                slots: Arc::clone(&self.snapshots),
            }
        };
        #[cfg(test)]
        if std::env::var_os("REMOTED_PROOF_SLOW_LIST").is_some() {
            for _ in 0..20 {
                std::thread::sleep(step.network_wait()?.min(Duration::from_millis(20)));
            }
        }
        let page = snapshot.listing.next_page(
            PageBudget {
                entries: limit,
                encoded_bytes: PAGE_BYTES - PAGE_OVERHEAD,
            },
            step,
        )?;
        let cursor = page.more().then_some(next);
        let result = json!({"entries": page.into_entries(), "next": cursor});
        if let Some(cursor) = cursor {
            snapshot.touched = Instant::now();
            browse.listings.insert(cursor, snapshot);
        }
        Ok(result)
    }
}

fn fingerprint(bytes: [u8; 32]) -> String {
    use std::fmt::Write;
    let mut text = String::from("sha256:");
    for byte in bytes {
        write!(text, "{byte:02x}").expect("formatting into a string");
    }
    text
}

fn cert_view(identity: &CertificateIdentity) -> Json {
    json!({
        "fingerprint": fingerprint(identity.fingerprint_sha256),
        "fields": [
            {"label": "Subject", "value": identity.subject},
            {"label": "SAN", "value": identity.names.join(", ")},
            {"label": "Valid from", "value": identity.valid_from_utc.as_str()},
            {"label": "Valid until", "value": identity.valid_until_utc.as_str()},
        ],
    })
}

fn persisted_pin(certificate: &CertificateCheck) -> Option<CertificateRecord> {
    (certificate.acceptable() && !certificate.trusted_without_pin())
        .then(|| CertificateRecord::from(&certificate.identity))
}

#[cfg(all(test, target_os = "linux"))]
#[path = "remote_service_bus_test.rs"]
mod bus_test;

#[cfg(test)]
mod tests {
    use super::*;
    use remote::fake::{FakeCredentialSource, FakeProvider};
    use std::sync::atomic::Ordering::Relaxed;

    #[derive(Clone, Default)]
    struct Credentials(Arc<FakeCredentialSource>);

    impl CredentialSource for Credentials {
        fn password(
            &self,
            handle: &CredentialHandle,
            step: &Step<'_>,
        ) -> remote::Result<remote::Secret> {
            self.0.password(handle, step)
        }
    }

    fn fixture() -> (Native, Arc<std::sync::atomic::AtomicUsize>, Credentials) {
        let mut registry = Registry::default();
        let provider = FakeProvider::new("r1");
        let logins = Arc::clone(&provider.login_attempts);
        registry.register(Box::new(provider)).unwrap();
        let credentials = Credentials::default();
        (
            Native::new(
                registry,
                Box::new(credentials.clone()),
                HandleLimits::default(),
            ),
            logins,
            credentials,
        )
    }

    fn dispatch(native: &Native, request: Json) -> Result<Json> {
        native.run(
            serde_json::from_value(request).unwrap(),
            &Step {
                deadline: Instant::now() + Duration::from_secs(5),
                cancelled: &|| false,
            },
        )
    }

    #[test]
    fn remote_extensions_are_named() {
        let mut eval = Evaluator::new();
        eval.set_serve_runtime(std::rc::Rc::new(
            crate::serve_runtime::MixServeRuntime::new("example"),
        ));
        install("example", &mut eval);
        assert!(eval.extension_names().is_empty());
        install("remote", &mut eval);
        for name in ["remote_providers", "remote_path", "remote_submit"] {
            assert!(
                eval.extension_names()
                    .iter()
                    .any(|extension| extension == name)
            );
        }
    }

    #[test]
    fn queued_and_active_drops_hold_the_session_and_question_limits() {
        let (native, _, _) = fixture();
        let pin = json!(CertificateRecord::from(
            &FakeProvider::certificate().identity
        ));
        let connect = |index: usize, pin: &Json| {
            dispatch(
                &native,
                json!({
                    "op": "connect", "challenge": format!("question-{index}"), "session": format!("session-{index}"),
                    "site": {"id": "site", "scheme": "r1", "host": "files.example.org",
                        "port": 21, "user": "viewer", "kind": "password",
                        "profile_ref": null, "pin": pin, "review": false}
                }),
            )
        };
        for index in 0..HANDLE_LIMIT {
            connect(index, &pin).unwrap();
            connect(index, &Json::Null).unwrap();
        }
        let (started, dropping) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        native
            .slot("session-0")
            .unwrap()
            .browse
            .lock()
            .unwrap()
            ._drop_probe = Some(DropProbe(Some(Box::new(move || {
            started.send(()).unwrap();
            let _ = blocked.recv_timeout(Duration::from_secs(10));
        }))));
        assert!(native.drop_session("session-0"));
        dropping.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(native.drop_session("session-1"));
        assert!(native.drop_challenge("question-0"));
        assert_eq!(connect(HANDLE_LIMIT, &pin), Err(ErrorCode::Busy));
        assert_eq!(connect(HANDLE_LIMIT, &Json::Null), Err(ErrorCode::Busy));
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while native.limits.questions.load(Relaxed) == HANDLE_LIMIT {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        connect(HANDLE_LIMIT, &pin).unwrap();
        connect(HANDLE_LIMIT, &Json::Null).unwrap();

        let (retired, done) = mpsc::channel();
        let cancelled = {
            let mut pending = native.pending.lock().unwrap();
            let question = pending.get_mut("question-1").unwrap();
            question.continuation.as_mut().unwrap()._drop_probe =
                Some(DropProbe(Some(Box::new(move || {
                    retired
                        .send(std::thread::current().name().unwrap().to_owned())
                        .unwrap();
                }))));
            Arc::clone(&question.cancelled)
        };
        let slot = native.slot("session-2").unwrap();
        drop(native);
        assert!(slot.closed.load(Relaxed));
        assert!(cancelled.load(Relaxed));
        assert_eq!(done.try_recv().unwrap(), "remote-cleanup");
    }

    #[test]
    fn browse_pages_bind_pane_and_preserve_non_utf8() {
        let (native, _, _) = fixture();
        let waiting = dispatch(
            &native,
            json!({
                "op": "connect", "challenge": "challenge", "session": "session",
                "site": {"id": "site", "scheme": "r1", "host": "files.example.org",
                    "port": 21, "user": "viewer", "kind": "password",
                    "profile_ref": null, "pin": null, "review": false}
            }),
        )
        .unwrap();
        assert_eq!(waiting["kind"], "trust");
        assert_eq!(waiting["details"]["identity_kind"], "certificate_pin");
        let connected = dispatch(
            &native,
            json!({"op": "answer", "challenge": "challenge", "accept": true}),
        )
        .unwrap();
        assert_eq!(connected["effective_caps"]["no_clobber_rename"], true);
        dispatch(
            &native,
            json!({"op": "mkdir", "session": "session", "path": {"utf8": "/video/a"}}),
        )
        .unwrap();
        let mut request = json!({
            "op": "list", "session": "session", "path": {"utf8": "/video"},
            "cursor": null, "next": "cursor", "limit": 1, "pane_generation": 1,
        });
        let first = dispatch(&native, request.clone()).unwrap();
        assert_eq!(first["next"], "cursor");
        request["cursor"] = first["next"].clone();
        let second = dispatch(&native, request).unwrap();
        assert_eq!(second["entries"][0]["name"], json!({"b64": "/w=="}));
        assert!(second["next"].is_null());
        assert!(
            native
                .slot("session")
                .unwrap()
                .browse
                .lock()
                .unwrap()
                .listings
                .is_empty()
        );
        let path = json!({"b64": "L3ZpZGVvL/8="});
        let stat = dispatch(
            &native,
            json!({"op": "stat", "session": "session", "path": path}),
        )
        .unwrap();
        assert_eq!(stat["meta"], second["entries"][0]["meta"]);
        assert!(!stat.to_string().contains("fixture file payload"));
        let target = json!({"b64": "L3ZpZGVvL/4="});
        dispatch(
            &native,
            json!({"op": "rename", "session": "session", "from": path, "to": target}),
        )
        .unwrap();
        assert_eq!(
            dispatch(
                &native,
                json!({"op": "stat", "session": "session", "path": target})
            )
            .unwrap(),
            stat,
        );
        assert!(native.drop_session("session"));
        assert!(matches!(
            dispatch(
                &native,
                json!({"op": "stat", "session": "session", "path": target})
            ),
            Err(ErrorCode::Provider(ProviderError::Disconnected))
        ));
    }

    #[test]
    fn failed_browse_page_reports_the_error_and_disconnects_later_pulls() {
        struct FailingListing;

        impl Listing for FailingListing {
            fn next_page(
                &mut self,
                _: PageBudget,
                _: &Step<'_>,
            ) -> remote::Result<remote::ListingPage> {
                Err(ProviderError::Protocol)
            }
        }

        let (native, _, _) = fixture();
        dispatch(
            &native,
            json!({
                "op": "connect", "challenge": "question", "session": "session",
                "site": {"id": "site", "scheme": "r1", "host": "files.example.org",
                    "port": 21, "user": "viewer", "kind": "password", "profile_ref": null,
                    "pin": CertificateRecord::from(&FakeProvider::certificate().identity), "review": false}
            }),
        )
        .unwrap();
        dispatch(
            &native,
            json!({"op":"mkdir","session":"session","path":{"utf8":"/video/extra"}}),
        )
        .unwrap();
        let mut request = json!({
            "op": "list", "session": "session", "path": {"utf8": "/video"}, "limit": 1,
            "cursor": null, "next": "cursor", "pane_generation": 1,
        });
        request["cursor"] = dispatch(&native, request.clone()).unwrap()["next"].clone();
        assert_eq!(request["cursor"], "cursor");
        native
            .slot("session")
            .unwrap()
            .browse
            .lock()
            .unwrap()
            .listings
            .get_mut("cursor")
            .unwrap()
            .listing = Box::new(FailingListing);
        assert_eq!(
            dispatch(&native, request.clone()),
            Err(ProviderError::Protocol.into())
        );
        assert_eq!(
            dispatch(&native, request),
            Err(ProviderError::Disconnected.into())
        );
    }

    #[test]
    fn review_returns_peer_evidence_without_a_session_or_login() {
        let (native, logins, credentials) = fixture();
        let mut old = FakeProvider::certificate().identity;
        old.fingerprint_sha256 = [7; 32];
        let record = dispatch(
            &native,
            json!({
                "op": "connect", "challenge": "review", "session": "never-opened",
                "site": {"id": "site", "scheme": "r1", "host": "files.example.org",
                    "port": 21, "user": "viewer", "kind": "password",
                    "profile_ref": null, "pin": CertificateRecord::from(&old), "review": true}
            }),
        )
        .unwrap();
        assert_eq!(record["kind"], "trust_replace");
        assert_ne!(
            record["details"]["old"]["fingerprint"],
            record["details"]["new"]["fingerprint"]
        );
        assert_eq!(record["details"]["acceptable"], true);
        assert_eq!(logins.load(Relaxed), 0);
        assert_eq!(credentials.0.reads.load(Relaxed), 0);
        assert!(native.sessions.lock().unwrap().is_empty());
    }

    #[test]
    fn measures_first_and_full_pages_of_ten_thousand_entries() {
        let (native, _, _) = fixture();
        dispatch(
            &native,
            json!({
                "op": "connect", "challenge": "challenge", "session": "session",
                "site": {"id": "site", "scheme": "r1", "host": "files.example.org",
                    "port": 21, "user": "viewer", "kind": "password",
                    "profile_ref": null, "pin": null, "review": false}
            }),
        )
        .unwrap();
        dispatch(
            &native,
            json!({"op": "answer", "challenge": "challenge", "accept": true}),
        )
        .unwrap();
        let step = Step {
            deadline: Instant::now() + Duration::from_secs(10),
            cancelled: &|| false,
        };
        native
            .with_session("session", &step, |session, step| {
                let root = BytePath::new(b"/sample".to_vec())?;
                session.mkdir(&root, step)?;
                for i in 0..10_000 {
                    let path = BytePath::new(format!("/sample/entry-{i:05}").into_bytes())?;
                    session.mkdir(&path, step)?;
                }
                Ok(Json::Null)
            })
            .unwrap();
        let start = Instant::now();
        let mut cursor = Json::Null;
        let mut count = 0;
        let mut first = Duration::ZERO;
        for page in 0..50 {
            let result = dispatch(
                &native,
                json!({
                    "op": "list", "session": "session", "path": {"utf8": "/sample"},
                    "cursor": cursor, "next": page.to_string(), "limit": 200, "pane_generation": 1,
                }),
            )
            .unwrap();
            if page == 0 {
                first = start.elapsed();
            }
            count += result["entries"].as_array().unwrap().len();
            cursor = result["next"].clone();
        }
        assert_eq!(count, 10_000);
        assert!(cursor.is_null());
        eprintln!(
            "10,000 metadata entries: first page {first:?}, full listing {:?}",
            start.elapsed()
        );
    }
}
