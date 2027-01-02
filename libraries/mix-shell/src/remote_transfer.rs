// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::atomic::AtomicU64,
    thread,
};

use mix::native_workers::{WorkerRegistrar, WorkerSender};
use remote::{
    ByteName, ReadExtent,
    local::{Entry, Stamp, io_code},
};

use super::*;

const STALL: Duration = Duration::from_secs(15);
const OVERLAP: u64 = 64 * 1024;

fn checkpoint_interval() -> u64 {
    paths::env::setting(paths::env::REMOTE_CHECKPOINT_BYTES)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&bytes| bytes > 0)
        .unwrap_or(256 * 1024 * 1024)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Operand {
    scheme: String,
    #[serde(rename = "site_id")]
    _site_id: Option<String>,
    path: BytePath,
}

impl Operand {
    fn local(&self) -> bool {
        self.scheme == "file"
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Paths {
    source: Operand,
    destination: Operand,
}

struct Handles {
    local: Entry,
    source_file: Option<File>,
}

#[derive(Default)]
struct Runtime {
    jobs: Mutex<HashMap<String, Arc<Signal>>>,
    files: Mutex<HashMap<String, Arc<Handles>>>,
}

#[derive(Default)]
struct Signal {
    cancel: AtomicBool,
    checkpoint: AtomicU64,
    acknowledged: AtomicU64,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Connect {
        site: Box<Site>,
        session: String,
        challenge: String,
    },
    Answer {
        challenge: String,
        accept: bool,
    },
    Probe {
        session: String,
        item: String,
        paths: Box<Paths>,
        nonce: String,
        unbound_partial: Option<BytePath>,
    },
    Copy {
        session: String,
        item: String,
        paths: Box<Paths>,
        temporary: BytePath,
        source: Json,
        resume: Option<Resume>,
    },
    Inspect {
        session: Option<String>,
        item: String,
        location: Operand,
        sibling: Option<BytePath>,
    },
    Names {
        session: Option<String>,
        item: String,
        destination: Operand,
        temporary: BytePath,
    },
    Scan {
        session: String,
        paths: Box<Paths>,
    },
    Mkdir {
        session: Option<String>,
        location: Operand,
    },
    Rename {
        session: Option<String>,
        item: String,
        destination: Operand,
        temporary: BytePath,
        mode: Mode,
        source: Option<SourceCheck>,
        expected_target: Json,
        expected_temporary: Json,
    },
    Delete {
        session: Option<String>,
        item: String,
        location: Operand,
        expected: Option<Json>,
        sibling: Option<SiblingCheck>,
        source: bool,
        directory: bool,
    },
    Sync {
        item: String,
        location: Operand,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resume {
    offset: String,
    device: String,
    inode: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceCheck {
    location: Operand,
    expected: Json,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SiblingCheck {
    path: BytePath,
    expected: Json,
}

#[derive(Deserialize)]
enum Mode {
    NoClobber,
    AtomicReplace,
    Plain,
}

impl From<Mode> for RenameMode {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::NoClobber => Self::NoClobber,
            Mode::AtomicReplace => Self::AtomicReplace,
            Mode::Plain => Self::Plain,
        }
    }
}

pub(super) fn install(evaluator: &mut Evaluator, registrar: WorkerRegistrar, native: Arc<Native>) {
    let runtime = Arc::new(Runtime::default());
    let submit = Arc::clone(&runtime);
    evaluator.register(
        "remote_queue_submit",
        sync_ext(move |args| {
            let [arg] = args.as_slice() else {
                return Err(argument());
            };
            let operation: Operation =
                serde_json::from_value(value_to_json(arg)).map_err(|_| argument())?;
            let sender = registrar.register()?;
            let id = sender.id();
            let signal = Arc::new(Signal::default());
            submit
                .jobs
                .lock()
                .unwrap()
                .insert(id.clone(), Arc::clone(&signal));
            let worker_runtime = Arc::clone(&submit);
            let native = Arc::clone(&native);
            let worker_id = id.clone();
            if thread::Builder::new()
                .name("remote-transfer".into())
                .spawn(move || {
                    let worker = Worker {
                        started: Instant::now(),
                        activity: AtomicU64::default(),
                        progress_at: AtomicU64::default(),
                        sender: &sender,
                        signal: &signal,
                    };
                    #[cfg(test)]
                    let fault = match &operation {
                        Operation::Rename { .. } => Some("rename_sent"),
                        Operation::Delete {
                            sibling: Some(_), ..
                        } => Some("replacement_deleted"),
                        Operation::Delete { source: true, .. } => Some("source_delete_sent"),
                        _ => None,
                    };
                    #[cfg(test)]
                    let target_absent = matches!(&operation, Operation::Rename { expected_target, .. }
                        if expected_target["present"] == false);
                    #[cfg(test)]
                    if matches!(operation, Operation::Rename { .. }) {
                        fixture_fault("before_rename");
                    }
                    let mut record = match worker_runtime.run(&native, operation, &worker) {
                        Ok(body) => json!({"result": body}),
                        Err(code) => json!({"code": code}),
                    };
                    #[cfg(test)]
                    if record["result"]["verified"].is_object() {
                        fixture_fault("verified_copy");
                    }
                    #[cfg(test)]
                    if let Some(point) = fault {
                        if target_absent && record["result"]["outcome"] == "Refused" {
                            fixture_fault("replacement_refused");
                        }
                        if point == "rename_sent"
                            && (record["result"]["outcome"] == "Unknown"
                                || (std::env::var_os("REMOTED_PROOF_REAL_FTPS").is_some()
                                    && record["result"]["outcome"] == "Renamed"))
                        {
                            fixture_fault("reply_lost");
                        }
                        if matches!(
                            record["result"]["outcome"].as_str(),
                            Some("Renamed" | "Deleted" | "Unknown")
                        ) {
                            fixture_fault(point);
                        }
                    }
                    record["stop"] = json!(sender.is_cancelled());
                    worker_runtime.jobs.lock().unwrap().remove(&worker_id);
                    let session = record["result"]["session_id"].as_str().map(str::to_owned);
                    let challenge = record["result"]["challenge_id"].as_str().map(str::to_owned);
                    if !sender.finish(record) {
                        if let Some(session) = session {
                            native.drop_session(&session);
                        }
                        if let Some(challenge) = challenge {
                            native.drop_challenge(&challenge);
                        }
                    }
                })
                .is_err()
            {
                submit.jobs.lock().unwrap().remove(&id);
                return Err(MixError::structured(
                    "WORKER_DIED",
                    "Could not start remote transfer I/O.",
                ));
            }
            Ok(Value::String(id))
        }),
    );
    let cancel = Arc::clone(&runtime);
    evaluator.register(
        "remote_queue_cancel",
        sync_ext(move |args| {
            let [Value::String(id)] = args.as_slice() else {
                return Err(argument());
            };
            if let Some(signal) = cancel.jobs.lock().unwrap().get(id) {
                signal.cancel.store(true, Relaxed);
            }
            Ok(Value::Nil)
        }),
    );
    let checkpoint = Arc::clone(&runtime);
    evaluator.register(
        "remote_queue_checkpoint",
        sync_ext(move |args| {
            let [Value::String(id), Value::String(token)] = args.as_slice() else {
                return Err(argument());
            };
            let token = token.parse().map_err(|_| argument())?;
            if let Some(signal) = checkpoint.jobs.lock().unwrap().get(id)
                && signal.checkpoint.load(Relaxed) == token
            {
                signal.acknowledged.store(token, Relaxed);
            }
            Ok(Value::Nil)
        }),
    );
    evaluator.register(
        "remote_queue_release",
        sync_ext(move |args| {
            let [Value::String(item)] = args.as_slice() else {
                return Err(argument());
            };
            runtime.files.lock().unwrap().remove(item);
            Ok(Value::Nil)
        }),
    );
}

fn argument() -> MixError {
    MixError::structured("ARGUMENT", "Invalid native transfer operation.")
}

#[cfg(test)]
fn fixture_enabled(point: &str) -> bool {
    std::env::var("REMOTED_PROOF_FAULT")
        .is_ok_and(|points| points.split(',').any(|choice| choice == point))
}

#[cfg(test)]
pub(super) fn fixture_fault(point: &str) {
    if !fixture_enabled(point) {
        return;
    }
    let root = std::env::var_os("XDG_STATE_HOME").unwrap();
    let root = std::path::Path::new(&root);
    std::fs::write(root.join("fault"), point).unwrap();
    let mut hits = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("fault-hits"))
        .unwrap();
    writeln!(hits, "{point}").unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if root.join("fault-release").is_file() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("fixture did not kill service at {point}");
}

struct Worker<'a> {
    started: Instant,
    activity: AtomicU64,
    progress_at: AtomicU64,
    sender: &'a WorkerSender,
    signal: &'a Signal,
}

impl Worker<'_> {
    fn elapsed(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn touched(&self) {
        self.activity.store(self.elapsed(), Relaxed);
    }

    fn cancelled(&self) -> bool {
        self.sender.is_cancelled() || self.signal.cancel.load(Relaxed)
    }

    fn stalled(&self) -> bool {
        self.elapsed().saturating_sub(self.activity.load(Relaxed)) >= STALL.as_millis() as u64
    }

    fn progress(&self, offset: u64) {
        let now = self.elapsed();
        if now.saturating_sub(self.progress_at.load(Relaxed)) >= 250 {
            self.progress_at.store(now, Relaxed);
            self.sender.progress(json!({"bytes":offset.to_string()}));
        }
    }

    fn checkpoint(&self, file: &File, offset: u64) -> remote::Result<()> {
        file.sync_all().map_err(io_code)?;
        let token = self.signal.checkpoint.fetch_add(1, Relaxed) + 1;
        let stamp = Stamp::file(file)?;
        if !self.sender.progress(json!({
            "token": token.to_string(), "offset": offset.to_string(),
            "device": stamp.device, "inode": stamp.inode
        })) {
            return Err(ProviderError::Cancelled);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.signal.acknowledged.load(Relaxed) != token {
            if self.cancelled() {
                return Err(ProviderError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(ProviderError::Timeout);
            }
            thread::sleep(Duration::from_millis(5));
        }
        self.touched();
        Ok(())
    }
}

impl Runtime {
    fn local(&self, item: &str) -> Result<Arc<Handles>> {
        self.files
            .lock()
            .unwrap()
            .get(item)
            .cloned()
            .ok_or(ErrorCode::Stale)
    }

    fn run(&self, native: &Native, op: Operation, worker: &Worker<'_>) -> Result<Json> {
        let budget = match op {
            Operation::Connect { .. } | Operation::Answer { .. } => Duration::from_secs(10),
            Operation::Copy { .. } | Operation::Scan { .. } => Duration::from_secs(24 * 3600),
            _ => STALL,
        };
        let step = Step {
            deadline: Instant::now() + budget,
            cancelled: &|| worker.cancelled() || worker.stalled(),
        };
        let result = self.perform(native, op, worker, &step);
        if worker.stalled()
            && !worker.cancelled()
            && matches!(result, Err(ErrorCode::Provider(ProviderError::Cancelled)))
        {
            return Err(ProviderError::Timeout.into());
        }
        result
    }

    fn perform(
        &self,
        native: &Native,
        op: Operation,
        worker: &Worker<'_>,
        step: &Step<'_>,
    ) -> Result<Json> {
        match op {
            Operation::Connect {
                site,
                session,
                challenge,
            } => native.connect_role(*site, session, challenge, SessionRole::Transfer, step),
            Operation::Answer { challenge, accept } => native.answer(&challenge, accept, step),
            Operation::Probe {
                session,
                item,
                paths,
                nonce,
                unbound_partial,
            } => native.with_session(&session, step, |peer, step| {
                self.probe(&item, &paths, &nonce, unbound_partial.as_ref(), peer, step)
            }),
            Operation::Copy {
                session,
                item,
                paths,
                temporary,
                source,
                resume,
            } => {
                let handles = self.local(&item)?;
                native.with_session(&session, step, |peer, step| {
                    if paths.source.local() {
                        upload(&handles, peer, &temporary, &source, worker, step)
                    } else {
                        let part = handles.local.sibling(&temporary)?;
                        download(
                            &part,
                            peer,
                            &paths.source.path,
                            &source,
                            resume,
                            checkpoint_interval(),
                            worker,
                            step,
                        )
                    }
                })
            }
            Operation::Inspect {
                session,
                item,
                location,
                sibling,
            } => self.inspect(
                native,
                session.as_deref(),
                &item,
                &location,
                sibling.as_ref(),
                step,
            ),
            Operation::Names {
                session,
                item,
                destination,
                temporary,
            } => {
                if destination.local() {
                    let target = self.entry(&item, &destination.path, None)?;
                    let part = target.sibling(&temporary)?;
                    Ok(json!({"temporary":local_stat(&part),"target":local_stat(&target)}))
                } else {
                    native.with_session(
                        session.as_deref().ok_or(ErrorCode::Stale)?,
                        step,
                        |peer, step| {
                            let part = remote_stat(peer, &temporary, step);
                            let final_name = remote_stat(peer, &destination.path, step);
                            Ok(json!({"temporary":part,"target":final_name}))
                        },
                    )
                }
            }
            Operation::Mkdir { session, location } => {
                if location.local() {
                    Entry::open(&location.path)?.mkdir()?;
                    Ok(json!({}))
                } else {
                    native.with_session(
                        session.as_deref().ok_or(ErrorCode::Stale)?,
                        step,
                        |peer, step| {
                            match peer.stat(&location.path, step) {
                                Ok(meta) if meta.kind == Some(remote::EntryType::Directory) => {
                                    return Ok(json!({}));
                                }
                                Ok(_) => return Err(ProviderError::Exists.into()),
                                Err(ProviderError::NotFound) => {}
                                Err(error) => return Err(error.into()),
                            }
                            match peer.mkdir(&location.path, step)? {
                                MkdirOutcome::Created => Ok(json!({})),
                                MkdirOutcome::Unknown => Err(ErrorCode::OutcomeUnknown),
                            }
                        },
                    )
                }
            }
            Operation::Scan { session, paths } => {
                native.with_session(&session, step, |peer, step| {
                    scan(peer, &paths, worker, step)
                })
            }
            Operation::Rename {
                session,
                item,
                destination,
                temporary,
                mode,
                source,
                expected_target,
                expected_temporary,
            } => self.rename(
                native,
                session.as_deref(),
                &item,
                &destination,
                &temporary,
                mode.into(),
                source,
                &expected_target,
                &expected_temporary,
                step,
            ),
            Operation::Delete {
                session,
                item,
                location,
                expected,
                sibling,
                source,
                directory,
            } => self.delete(
                native,
                session.as_deref(),
                &item,
                &location,
                expected,
                sibling,
                source,
                directory,
                step,
            ),
            Operation::Sync { item, location } => {
                self.entry(&item, &location.path, None)?.sync_parent()?;
                Ok(json!({}))
            }
        }
    }

    fn entry(&self, item: &str, path: &BytePath, sibling: Option<&BytePath>) -> Result<Entry> {
        if let Ok(handles) = self.local(item) {
            return Ok(handles.local.sibling(sibling.unwrap_or(path))?);
        }
        Ok(Entry::open(sibling.unwrap_or(path))?)
    }

    fn inspect(
        &self,
        native: &Native,
        session: Option<&str>,
        item: &str,
        location: &Operand,
        sibling: Option<&BytePath>,
        step: &Step<'_>,
    ) -> Result<Json> {
        if location.local() {
            let entry = self.entry(item, &location.path, sibling)?;
            return Ok(local_stat(&entry));
        }
        native.with_session(session.ok_or(ErrorCode::Stale)?, step, |peer, step| {
            Ok(remote_stat(peer, sibling.unwrap_or(&location.path), step))
        })
    }

    fn probe(
        &self,
        item: &str,
        paths: &Paths,
        nonce: &str,
        unbound_partial: Option<&BytePath>,
        peer: &mut dyn Session,
        step: &Step<'_>,
    ) -> Result<Json> {
        let upload = paths.source.local();
        let local = if upload {
            &paths.source.path
        } else {
            &paths.destination.path
        };
        let remote = if upload {
            &paths.destination.path
        } else {
            &paths.source.path
        };
        let entry = Entry::open(local)?;
        let local_meta = local_stat(&entry);
        let remote_meta = remote_stat(peer, remote, step);
        let (source, target) = if upload {
            (local_meta, remote_meta)
        } else {
            (remote_meta, local_meta)
        };
        if source["present"] != true || target["present"].is_null() {
            return Ok(json!({"source": source, "target": target}));
        }
        let source_file = if upload && source["type"] == "file" {
            let file = entry.read()?;
            if observe(Stamp::file(&file)) != source {
                return Err(ProviderError::SourceChanged.into());
            }
            Some(file)
        } else {
            None
        };
        let partial = unbound_partial
            .map(|path| -> remote::Result<Json> {
                if upload {
                    Ok(remote_stat(peer, path, step))
                } else {
                    Ok(local_stat(&entry.sibling(path)?))
                }
            })
            .transpose()?;
        self.files.lock().unwrap().insert(
            item.into(),
            Arc::new(Handles {
                local: entry,
                source_file,
            }),
        );
        let capabilities = peer.capabilities_at(remote, step)?;
        let temporary = if source["type"] == "file" {
            Some(temporary_name(&paths.destination.path, nonce)?)
        } else {
            None
        };
        Ok(
            json!({"source": source, "target": target, "temporary": temporary, "caps": capabilities,
                "unbound_partial": partial}),
        )
    }
}

fn observe<T: Serialize>(value: remote::Result<T>) -> Json {
    match value {
        Ok(value) => {
            let mut view = json!(value);
            view["present"] = json!(true);
            view
        }
        Err(ProviderError::NotFound) => json!({"present": false, "code": "NOT_FOUND"}),
        Err(error) => json!({"present": null, "code": error}),
    }
}

fn local_stat(entry: &Entry) -> Json {
    observe(entry.stat())
}

fn remote_stat(session: &mut dyn Session, path: &BytePath, step: &Step<'_>) -> Json {
    observe(session.stat(path, step))
}

fn temporary_name(path: &BytePath, nonce: &str) -> remote::Result<BytePath> {
    if nonce.len() != 8 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ProviderError::Argument);
    }
    let bytes = path.as_bytes();
    let split = bytes
        .iter()
        .rposition(|&byte| byte == b'/')
        .ok_or(ProviderError::Argument)?
        + 1;
    let suffix = format!(".{nonce}.part");
    let available = 4096usize
        .checked_sub(split + suffix.len())
        .ok_or(ProviderError::PathUnrepresentable)?;
    let base = (bytes.len() - split).min(255 - suffix.len()).min(available);
    let mut temporary = bytes[..split + base].to_vec();
    temporary.extend_from_slice(suffix.as_bytes());
    BytePath::new(temporary)
}

fn same_file_id(seen: &Json, expected: &Json) -> bool {
    // Remote observations have neither field.
    seen["device"] == expected["device"] && seen["inode"] == expected["inode"]
}

fn agrees(seen: &Json, expected: &Json) -> bool {
    seen["present"] == expected["present"]
        && (seen["present"] == false
            || (seen["present"] == true
                && seen["size"] == expected["size"]
                && seen["mtime_utc"] == expected["mtime_utc"]
                && seen["changed"] == expected["changed"]
                && seen["type"] == expected["type"]
                && same_file_id(seen, expected)))
}

fn verified(seen: &Json, expected: &Json) -> bool {
    seen["present"] == true
        && expected["size"].is_string()
        && seen["size"] == expected["size"]
        && (expected["mtime_utc"].is_null() || seen["mtime_utc"] == expected["mtime_utc"])
        && (expected["changed"].is_null() || seen["changed"] == expected["changed"])
        && (seen["type"] == "file" || (seen["type"].is_null() && expected["type"].is_null()))
        && same_file_id(seen, expected)
}

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    fn rename(
        &self,
        native: &Native,
        session: Option<&str>,
        item: &str,
        target: &Operand,
        temporary: &BytePath,
        mode: RenameMode,
        source: Option<SourceCheck>,
        expected_target: &Json,
        expected_temporary: &Json,
        step: &Step<'_>,
    ) -> Result<Json> {
        if let Some(source) = source {
            let actual = self.inspect(native, session, item, &source.location, None, step)?;
            if actual != source.expected {
                return Err(ProviderError::SourceChanged.into());
            }
        }
        let outcome = if target.local() {
            let entry = self.entry(item, &target.path, None)?;
            let part = entry.sibling(temporary)?;
            let temp = local_stat(&part);
            if !verified(&temp, expected_temporary) {
                return Ok(json!({"guard":"temporary","temporary":temp}));
            }
            let seen = local_stat(&entry);
            if !agrees(&seen, expected_target) && seen["present"] != false {
                return Ok(json!({"guard":"target","target":seen}));
            }
            let mode = if seen["present"] == false {
                RenameMode::NoClobber
            } else {
                mode
            };
            step.check()?;
            part.publish(&entry, mode)?
        } else {
            return native.with_session(session.ok_or(ErrorCode::Stale)?, step, |peer, step| {
                let temp = remote_stat(peer, temporary, step);
                if !verified(&temp, expected_temporary) {
                    return Ok(json!({"guard":"temporary","temporary":temp}));
                }
                let seen = remote_stat(peer, &target.path, step);
                if !agrees(&seen, expected_target) && seen["present"] != false {
                    return Ok(json!({"guard":"target","target":seen}));
                }
                let mode = if seen["present"] == false && peer.capabilities().no_clobber_rename {
                    RenameMode::NoClobber
                } else {
                    mode
                };
                Ok(json!({"outcome":format!("{:?}", peer.rename(temporary, &target.path, mode, step)?)}))
            });
        };
        Ok(json!({"outcome":format!("{outcome:?}")}))
    }

    #[allow(clippy::too_many_arguments)]
    fn delete(
        &self,
        native: &Native,
        session: Option<&str>,
        item: &str,
        location: &Operand,
        expected: Option<Json>,
        sibling: Option<SiblingCheck>,
        source: bool,
        directory: bool,
        step: &Step<'_>,
    ) -> Result<Json> {
        if location.local() {
            let entry = self.entry(item, &location.path, None)?;
            if let Some(expected) = expected {
                let seen = local_stat(&entry);
                if !source && seen["present"] == false {
                    return Ok(json!({"outcome":"NotFound"}));
                }
                let same = if source {
                    seen == expected
                } else if expected.get("size").is_none() {
                    // Maintenance records only the partial's identity.
                    seen["present"] == true
                        && seen["type"] == expected["type"]
                        && same_file_id(&seen, &expected)
                } else {
                    agrees(&seen, &expected)
                };
                if !same {
                    return Ok(json!({"guard":"target","target":seen}));
                }
                if source && !directory {
                    let handle = self.local(item)?;
                    let file = handle.source_file.as_ref().ok_or(ErrorCode::Stale)?;
                    if observe(Stamp::file(file)) != expected {
                        return Ok(json!({"guard":"target","target":seen}));
                    }
                }
            }
            if let Some(sibling) = sibling {
                let seen = local_stat(&entry.sibling(&sibling.path)?);
                if !verified(&seen, &sibling.expected) {
                    return Ok(json!({"guard":"temporary","temporary":seen}));
                }
            }
            step.check()?;
            return Ok(json!({"outcome":format!("{:?}", entry.delete(directory)?)}));
        }
        native.with_session(session.ok_or(ErrorCode::Stale)?, step, |peer, step| {
            if let Some(sibling) = sibling {
                let seen = remote_stat(peer, &sibling.path, step);
                if !verified(&seen, &sibling.expected) {
                    return Ok(json!({"guard":"temporary","temporary":seen}));
                }
            }
            if let Some(expected) = expected {
                let seen = remote_stat(peer, &location.path, step);
                if !agrees(&seen, &expected) {
                    return Ok(json!({"guard":"target","target":seen}));
                }
            } else if directory {
                let seen = remote_stat(peer, &location.path, step);
                if seen["present"] == false {
                    return Ok(json!({"outcome":"NotFound"}));
                }
                if seen["type"] != "directory" {
                    return Ok(json!({"guard":"target","target":seen}));
                }
            }
            Ok(json!({"outcome":format!("{:?}", peer.delete(&location.path, step)?)}))
        })
    }
}

fn child_path(parent: &BytePath, name: &[u8]) -> remote::Result<BytePath> {
    let mut path = parent.as_bytes().to_vec();
    if path != b"/" {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    BytePath::new(path)
}

fn scan(
    peer: &mut dyn Session,
    paths: &Paths,
    worker: &Worker<'_>,
    step: &Step<'_>,
) -> Result<Json> {
    let limit = 100_000;
    #[cfg(test)]
    let limit = if fixture_enabled("small_scan_limit") {
        2
    } else {
        limit
    };
    let mut pending = vec![(
        paths.source.path.clone(),
        paths.destination.path.clone(),
        Vec::new(),
    )];
    let mut entries = Vec::new();
    while let Some((source, destination, relative)) = pending.pop() {
        step.check()?;
        let mut remaining = limit - entries.len();
        let mut child = |name: &[u8], kind: Option<remote::EntryType>| {
            step.check()?;
            worker.touched();
            if entries.len() == limit {
                return Err(ProviderError::Unsupported);
            }
            let from = child_path(&source, name)?;
            let directory = match kind {
                Some(kind) => kind == remote::EntryType::Directory,
                None => Entry::open(&from)?.stat()?.kind == "directory",
            };
            let to = child_path(&destination, name)?;
            let mut key: Vec<ByteName> = relative.clone();
            key.push(ByteName::new(name.to_vec())?);
            entries.push(json!({"from": from, "to": to, "key": key, "directory": directory}));
            #[cfg(test)]
            fixture_fault("scan_child");
            if directory {
                pending.push((from, to, key));
            }
            Ok(())
        };
        if paths.source.local() {
            Entry::open(&source)?.visit_names(|name| child(name, None))?;
        } else {
            // SFTP and FTPS lend the connection to the listing until EOF.
            // Count unresolved names against the cap while deferring their stats.
            let mut unknown = Vec::new();
            let mut listing = peer.list(&source, step)?;
            loop {
                let page = listing.next_page(
                    PageBudget {
                        entries: 200,
                        encoded_bytes: PAGE_BYTES,
                    },
                    step,
                )?;
                let more = page.more();
                for entry in page.into_entries() {
                    step.check()?;
                    if remaining == 0 {
                        return Err(ProviderError::Unsupported.into());
                    }
                    remaining -= 1;
                    if entry.meta.kind.is_some() {
                        child(entry.name.as_bytes(), entry.meta.kind)?;
                    } else {
                        unknown.push(entry.name);
                    }
                }
                if !more {
                    break;
                }
                worker.touched();
            }
            drop(listing);
            for name in unknown {
                step.check()?;
                let path = child_path(&source, name.as_bytes())?;
                let kind = peer
                    .stat(&path, step)?
                    .kind
                    .ok_or(ProviderError::Unsupported)?;
                child(name.as_bytes(), Some(kind))?;
            }
        }
        worker.touched();
    }
    Ok(json!({"entries": entries}))
}

struct Upload<'a> {
    file: &'a File,
    worker: &'a Worker<'a>,
    offset: u64,
}

impl Read for Upload<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let count = self.file.read(output)?;
        if count > 0 {
            self.offset += count as u64;
            self.worker.touched();
            self.worker.progress(self.offset);
        }
        Ok(count)
    }
}

fn upload(
    handles: &Handles,
    peer: &mut dyn Session,
    temporary: &BytePath,
    source: &Json,
    worker: &Worker<'_>,
    step: &Step<'_>,
) -> Result<Json> {
    let mut file = handles.source_file.as_ref().ok_or(ErrorCode::Stale)?;
    file.seek(SeekFrom::Start(0)).map_err(io_code)?;
    let written = peer.write_temporary(
        temporary,
        &mut Upload {
            file,
            worker,
            offset: 0,
        },
        step,
    )?;
    #[cfg(test)]
    let written = if fixture_enabled("short_completion") {
        remote::WriteCompletion {
            confirmed_size: written.bytes.saturating_sub(1),
            ..written
        }
    } else {
        written
    };
    if observe(Stamp::file(file)) != *source || local_stat(&handles.local) != *source {
        return Err(ProviderError::SourceChanged.into());
    }
    let expected = source["size"]
        .as_str()
        .and_then(|size| size.parse::<u64>().ok());
    if expected != Some(written.bytes) || written.confirmed_size != written.bytes {
        return Err(ProviderError::Integrity.into());
    }
    Ok(
        json!({"verified": {"present":true,"size":written.confirmed_size.to_string(),"mtime_utc":written.mtime_utc},
        "bytes":written.bytes.to_string(),"created_temporary":true}),
    )
}

struct Download<'a> {
    file: File,
    worker: &'a Worker<'a>,
    offset: u64,
    next_checkpoint: u64,
    interval: u64,
    overlap: Vec<u8>,
    checked: usize,
    checkpoint_error: Option<ProviderError>,
    mismatch: bool,
}

impl Write for Download<'_> {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        let compare = input.len().min(self.overlap.len() - self.checked);
        if input[..compare] != self.overlap[self.checked..self.checked + compare] {
            self.mismatch = true;
            return Err(io::Error::other("download overlap differs"));
        }
        self.checked += compare;
        let mut pending = &input[compare..];
        while !pending.is_empty() {
            let count = pending
                .len()
                .min(self.next_checkpoint.saturating_sub(self.offset) as usize);
            let written = self.file.write(&pending[..count])?;
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            self.offset += written as u64;
            pending = &pending[written..];
            self.worker.touched();
            self.worker.progress(self.offset);
            #[cfg(test)]
            if self.offset == written as u64 {
                fixture_fault("first_byte");
            }
            if self.offset >= self.next_checkpoint {
                if let Err(error) = self.worker.checkpoint(&self.file, self.offset) {
                    self.checkpoint_error = Some(error);
                    return Err(io::Error::other("could not checkpoint download"));
                }
                self.next_checkpoint = self.offset.saturating_add(self.interval);
            }
        }
        self.worker.touched();
        Ok(input.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn checkpoint_failure(error: ProviderError) -> Result<Json> {
    if error == ProviderError::Timeout {
        return Ok(json!({"code":error,"checkpoint_timeout":true}));
    }
    Err(error.into())
}

#[allow(clippy::too_many_arguments)]
fn download(
    part: &Entry,
    peer: &mut dyn Session,
    path: &BytePath,
    source: &Json,
    resume: Option<Resume>,
    checkpoint_bytes: u64,
    worker: &Worker<'_>,
    step: &Step<'_>,
) -> Result<Json> {
    let created_temporary = resume.is_none();
    let (mut file, offset) = if let Some(resume) = resume {
        let file = part.open_partial()?;
        let known = Stamp::file(&file)?;
        if known.device != resume.device || known.inode != resume.inode {
            return Err(ProviderError::Conflict.into());
        }
        let offset: u64 = resume.offset.parse().map_err(|_| ProviderError::Argument)?;
        let offset = offset.min(file.metadata().map_err(io_code)?.len());
        file.set_len(offset).map_err(io_code)?;
        (file, offset)
    } else {
        let file = part.create_partial()?;
        #[cfg(test)]
        fixture_fault("partial_created");
        part.sync_parent()?;
        (file, 0)
    };
    let start = offset.saturating_sub(OVERLAP);
    file.seek(SeekFrom::Start(start)).map_err(io_code)?;
    let mut overlap = vec![0; (offset - start) as usize];
    file.read_exact(&mut overlap).map_err(io_code)?;
    if let Err(error) = worker.checkpoint(&file, offset) {
        return checkpoint_failure(error);
    }
    let interval = checkpoint_bytes.max(1);
    let mut sink = Download {
        file,
        worker,
        offset,
        next_checkpoint: offset.saturating_add(interval),
        interval,
        overlap,
        checked: 0,
        checkpoint_error: None,
        mismatch: false,
    };
    let extent = if start == 0 {
        ReadExtent::Full
    } else {
        ReadExtent::OffsetToEof(start)
    };
    let read = peer.read(path, extent, &mut sink, step);
    if let Some(error) = sink.checkpoint_error {
        return checkpoint_failure(error);
    }
    if sink.mismatch {
        return Ok(json!({"code":"INTEGRITY","restart":true,"offset":"0"}));
    }
    sink.file.sync_all().map_err(io_code)?;
    #[cfg(test)]
    fixture_fault("sync");
    let file = Stamp::file(&sink.file)?;
    let bytes = sink.offset.to_string();
    if let Err(error) = &read {
        let error = if worker.stalled() && !worker.cancelled() {
            ProviderError::Timeout
        } else {
            *error
        };
        return Ok(json!({"code":error,"offset":bytes,"device":file.device,"inode":file.inode}));
    }
    if sink.checked != sink.overlap.len()
        || start + read?.bytes != sink.offset
        || source["size"].as_str().is_some_and(|size| size != bytes)
    {
        return Err(ProviderError::Integrity.into());
    }
    let seen = remote_stat(peer, path, step);
    if seen != *source {
        return Err(ProviderError::SourceChanged.into());
    }
    Ok(json!({"verified":observe(Ok(file)),"bytes":bytes,"created_temporary":created_temporary}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn local_agreement_checks_each_recorded_identity_field() {
        let expected = json!({"present":true,"type":"file","device":"1","inode":"2",
            "size":"3","mtime_utc":"time","changed":"4.0"});
        assert!(agrees(&expected, &expected));
        for key in ["inode", "device", "changed", "type"] {
            let mut seen = expected.clone();
            seen[key] = json!("different");
            assert!(!agrees(&seen, &expected), "{key}");
        }
        let mut seen = expected.clone();
        seen["type"] = json!("directory");
        assert!(!verified(&seen, &expected));
    }

    #[test]
    fn local_replacement_delete_rejects_in_place_rewrites() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        let location = Operand {
            scheme: "file".into(),
            _site_id: None,
            path: BytePath::new(target.as_os_str().as_bytes().to_vec()).unwrap(),
        };
        let native = Native::new(
            Registry::default(),
            Box::new(FixtureCredentials::default()),
            HandleLimits::default(),
        );
        let step = Step {
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled: &|| false,
        };
        let runtime = Runtime::default();
        let stamp = || local_stat(&Entry::open(&location.path).unwrap());
        for bytes in [b"new".as_slice(), b"longer"] {
            std::fs::write(&target, b"old").unwrap();
            let file = File::open(&target).unwrap();
            file.set_modified(std::time::UNIX_EPOCH).unwrap();
            let expected = stamp();
            std::fs::write(&target, bytes).unwrap();
            if bytes.len() != 3 {
                file.set_modified(std::time::UNIX_EPOCH).unwrap();
            }
            assert_eq!(stamp()["inode"], expected["inode"]);
            let result = runtime
                .delete(
                    &native,
                    None,
                    "fixture",
                    &location,
                    Some(expected),
                    None,
                    false,
                    false,
                    &step,
                )
                .unwrap();
            assert_eq!(result["guard"], "target");
            assert_eq!(std::fs::read(&target).unwrap(), bytes);
        }
    }

    #[test]
    fn local_replacement_delete_requires_the_recorded_temporary_file() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        let temporary = root.path().join("target.part");
        std::fs::write(&target, b"agreed target").unwrap();
        std::fs::write(&temporary, b"new content").unwrap();
        let byte_path =
            |path: &std::path::Path| BytePath::new(path.as_os_str().as_bytes().to_vec()).unwrap();
        let location = Operand {
            scheme: "file".into(),
            _site_id: None,
            path: byte_path(&target),
        };
        let path = byte_path(&temporary);
        let expected = local_stat(&Entry::open(&location.path).unwrap());
        let temporary_stamp = local_stat(&Entry::open(&path).unwrap());
        let native = Native::new(
            Registry::default(),
            Box::new(FixtureCredentials::default()),
            HandleLimits::default(),
        );
        let step = Step {
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled: &|| false,
        };
        let runtime = Runtime::default();
        let modified = temporary.metadata().unwrap().modified().unwrap();
        thread::sleep(Duration::from_millis(10));
        for bytes in [Some(b"bad content".as_slice()), Some(b"short"), None] {
            if let Some(bytes) = bytes {
                std::fs::write(&temporary, bytes).unwrap();
                File::open(&temporary)
                    .unwrap()
                    .set_modified(modified)
                    .unwrap();
                let stamp = local_stat(&Entry::open(&path).unwrap());
                assert_ne!(stamp["changed"], temporary_stamp["changed"]);
                assert_eq!(stamp["mtime_utc"], temporary_stamp["mtime_utc"]);
            } else {
                std::fs::remove_file(&temporary).unwrap();
            }
            let result = runtime
                .delete(
                    &native,
                    None,
                    "fixture",
                    &location,
                    Some(expected.clone()),
                    Some(SiblingCheck {
                        path: path.clone(),
                        expected: temporary_stamp.clone(),
                    }),
                    false,
                    false,
                    &step,
                )
                .unwrap();
            assert_eq!(result["guard"], "temporary");
            assert_eq!(std::fs::read(&target).unwrap(), b"agreed target");
        }
    }
}
