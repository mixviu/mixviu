// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Logger module — metadata-only Bus history. See ../BUS-HISTORY.md.
//!
//! Two separate broker connections by design:
//!
//! 1. **Service connection** registers as `log` and serves the `log.props.*`
//!    surface. Low-volume request/response — must deliver.
//! 2. **Observer connection** registers under a process-scoped identity,
//!    subscribes to metadata-only `noded.observe`, and receives the bounded,
//!    drop-accounted broker stream, available to every Bus caller.
//!
//! Splitting the connections gives each its own bounded outbound mpsc, so a
//! slow observer consumer (disk contention, log file rotation) can never starve
//! the props surface or trigger the symmetric route_local + broadcast_tap
//! drop pattern that crashed the box on 2026-04-28.
//!
//! Each node has its own exclusively locked history directory.

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use anyhow::Result;
use datetime::{DateTime, Utc};

use crate::log_props::{LogPropsSnapshot, LogStats};
use crate::noded::control::{self, Surface};

fn discovery_reply(command: &str, observer: bool) -> (u8, String) {
    match command {
        "HELP" | "app.describe" if observer => (0, "[]".into()),
        "HELP" | "app.describe" => (0, control::describe(Surface::Log)),
        _ => (10, control::unknown("logger", command)),
    }
}

/// Events and topic deliveries get no answer, even when they carry an ID.
fn expects_reply(cmd: &bus::native_client::IncomingCommand) -> bool {
    cmd.header("type") != Some("event") && !cmd.is_topic_delivery()
}

#[derive(serde::Deserialize)]
struct ObserveEvent {
    #[serde(default)]
    operator_fields: Option<serde_json::Value>,
    #[serde(default)]
    registration_refusal: Option<crate::noded::RegistrationRefusal>,
    #[serde(default)]
    class: Option<String>,
    #[serde(default, deserialize_with = "projection_reason")]
    reason: Option<String>,
    #[serde(default)]
    name_len: Option<usize>,
    #[serde(default)]
    to_sub_len: Option<usize>,
    seq: u64,
    ts: String,
    direction: String,
    outcome: String,
    message_type: String,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    command: Option<String>,
    size: usize,
    correlation_id: Option<String>,
    peer: Option<String>,
    rc: Option<i64>,
    dropped_count: u64,
}

fn projection_reason<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let reason = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
    if reason
        .as_deref()
        .is_some_and(|value| !crate::noded::history_projection::REASONS.contains(&value))
    {
        return Err(serde::de::Error::custom(
            "unknown history projection reason",
        ));
    }
    Ok(reason)
}

pub(crate) async fn run(
    noded_url: &str,
    node: String,
    limits: HistoryConfig,
    shutdown: tokio::sync::oneshot::Receiver<()>,
    token: crate::noded::task_identity::Token,
) -> Result<()> {
    anyhow::ensure!(
        !node.is_empty() && node != "." && node != ".." && !node.contains('/'),
        "invalid history node directory"
    );
    let dir = match history_root(std::env::var_os(paths::env::LOGS_DIRECTORY)) {
        Ok(root) => root.join(&node),
        Err(error) => {
            tracing::warn!(%error, "History disabled: invalid log directory");
            return Ok(());
        }
    };
    run_in(noded_url, node, limits, shutdown, &dir, token).await
}

fn history_root(directory: Option<std::ffi::OsString>) -> Result<std::path::PathBuf> {
    match directory.filter(|value| !value.is_empty()) {
        Some(value) => {
            let path = std::path::PathBuf::from(value);
            // Redundant separators and '.' components are normalised away,
            // so /, // and /. are root-only.
            // systemd separates multiple LOGS_DIRECTORY roots with ':'.
            anyhow::ensure!(
                path.is_absolute()
                    && path.components().count() > 1
                    && !path
                        .components()
                        .any(|component| component == std::path::Component::ParentDir)
                    && !path.as_os_str().as_encoded_bytes().contains(&b':'),
                "LOGS_DIRECTORY must be one absolute directory (no ':', no '..', not '/')"
            );
            Ok(path)
        }
        None => Ok(logging::default_log_dir("noded")),
    }
}

pub(crate) fn verify_private_history(node: &str) -> Result<()> {
    anyhow::ensure!(
        bus::wire::is_valid_label(node),
        "invalid history node directory"
    );
    let path = history_root(std::env::var_os(paths::env::LOGS_DIRECTORY))?.join(node);
    let dir = HistoryDir::open(&path)?;
    // Uses the secure open/create path and refuses an existing loose inode.
    dir.file("bus.jsonl", true)?;
    Ok(())
}

async fn run_in(
    noded_url: &str,
    node: String,
    limits: HistoryConfig,
    mut shutdown: tokio::sync::oneshot::Receiver<()>,
    log_dir: &Path,
    token: crate::noded::task_identity::Token,
) -> Result<()> {
    let started_instant = Instant::now();
    let started_at_iso = datetime::Utc::now().to_rfc3339_opts(datetime::SecondsFormat::Secs, true);

    let dir = log_dir.to_owned();
    let history =
        match tokio::task::spawn_blocking(move || History::open(&dir, node, limits, Utc::now()))
            .await?
        {
            Ok(history) => Arc::new(std::sync::Mutex::new(history)),
            Err(error) => {
                tracing::warn!(%error, "History disabled: cannot open or lock node directory");
                return Ok(());
            }
        };
    let bus_log_path = log_dir.join("bus.jsonl");
    let log_path_str = bus_log_path.to_string_lossy().to_string();

    let stats = LogStats::new();

    // Connection 1 — registered service for log.props.* request/response.
    let svc_client = Arc::new(token.connect("log", noded_url).await?);
    tracing::info!("Logger props connection registered as 'log'");

    // Connection 2 — registered observer only. Isolating it onto its own
    // bounded outbound channel means a saturated observation queue cannot
    // block log.props.* delivery on the service connection.
    let observer_name = format!("log-observe-{}", std::process::id());
    let observer_client = Arc::new(token.connect(&observer_name, noded_url).await?);
    observer_client
        .call(
            "noded",
            "noded.observe.start",
            serde_json::json!({
                "filter": {
                    "directions": ["local", "mesh_in", "mesh_out"],
                },
                "body": "none",
                "capacity": 1024,
            }),
        )
        .await?;
    stats.tap_subscribed.store(true, Ordering::Relaxed);
    tracing::info!("Logger observer connection subscribed to Bus traffic");

    // Spawn the props-surface task on the service connection.
    let svc_stats = stats.clone();
    let svc_log_path = log_path_str.clone();
    let svc_started_at = started_at_iso.clone();
    let svc_task = tokio::spawn(async move {
        let Some(mut rx) = svc_client.incoming_async().await else {
            tracing::error!("Logger service connection has no incoming stream");
            return;
        };
        while let Some(cmd) = rx.recv().await {
            if !expects_reply(&cmd) {
                continue;
            }
            if !control::VERBS
                .iter()
                .any(|verb| verb.surface == Surface::Log && verb.name == cmd.command)
            {
                let (rc, body) = discovery_reply(&cmd.command, false);
                if let Err(error) = svc_client.respond(&cmd, rc, &body).await {
                    tracing::warn!(%error, "Logger reply failed");
                }
                continue;
            }
            let suffix = &cmd.command["log.props.".len()..];
            let snapshot = LogPropsSnapshot {
                log_path: svc_log_path.clone(),
                started_at: svc_started_at.clone(),
                uptime_s: started_instant.elapsed().as_secs(),
                tap_subscribed: svc_stats.tap_subscribed.load(Ordering::Relaxed),
                events_seen: svc_stats.events_seen.load(Ordering::Relaxed),
                bytes_logged: svc_stats.bytes_logged.load(Ordering::Relaxed),
            };
            let args_json = crate::log_props::parse_args(cmd.header("args"))
                .or_else(|| serde_json::from_str(&cmd.body).ok());
            let resp_inner = props::bus::dispatch_props(
                &snapshot,
                suffix,
                args_json.as_ref(),
                /* redact = */ true,
            );
            let rc_u8: u8 = resp_inner.rc.clamp(0, 255) as u8;
            if let Err(e) = svc_client.respond(&cmd, rc_u8, &resp_inner.body).await {
                tracing::warn!("log.props.{suffix} respond failed: {e}");
            }
        }
        tracing::info!("Logger service connection closed");
    });

    let _svc_guard = AbortOnDrop(svc_task);
    // Never await a socket write in the observation loop. Queue only the
    // correlation fields, not caller bodies or copies of observed traffic.
    let (replies, mut requests) = tokio::sync::mpsc::channel::<(String, String, String)>(64);
    let writer = observer_client.clone();
    let _reply_guard = AbortOnDrop(tokio::spawn(async move {
        while let Some((from, command, id)) = requests.recv().await {
            let (rc, body) = discovery_reply(&command, true);
            if let Err(error) = writer
                .respond_parts(&from, &command, Some(&id), rc, &body)
                .await
            {
                tracing::warn!(%error, "Observer reply failed");
            }
        }
    }));
    let result = async {
        let mut rx = observer_client
            .incoming_async()
            .await
            .ok_or_else(|| anyhow::anyhow!("Logger observer has no incoming stream"))?;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        let mut last_warning = None;
        let mut last_full: Option<Instant> = None;
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = tick.tick() => {
                    let result = disk(&history, |h| h.tick(Utc::now())).await;
                    warn_retry(result, &mut last_warning);
                }
                cmd = rx.recv() => {
                    let Some(cmd) = cmd else { break };
                    // Only the broker's direct events have this canonical
                    // source. A routed lookalike must not inject raw rows.
                    // mesh_incoming_loop removes mesh `from` before both
                    // observation and local delivery; only broker-built
                    // events can arrive with the bare source `noded`.
                    if cmd.command != "noded.observe.event" || cmd.from != "noded" {
                        if expects_reply(&cmd)
                            && let Some(id) = cmd.id.filter(|id| !id.is_empty())
                            && replies.try_send((cmd.from, cmd.command, id)).is_err()
                            && last_full.is_none_or(|t| t.elapsed().as_secs() >= 60)
                        {
                            tracing::warn!(
                                "Observer reply queue full (warnings limited to once per minute)"
                            );
                            last_full = Some(Instant::now());
                        }
                        continue;
                    }
                    let Some(event) = parse_event(&cmd.body, &mut last_warning) else {
                        continue;
                    };
                    match disk(&history, move |h| h.event(event, Utc::now())).await {
                        Ok(bytes) => stats.record(bytes),
                        Err(error) => warn_retry(Err(error), &mut last_warning),
                    }
                }
            }
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    stats.tap_subscribed.store(false, Ordering::Relaxed);
    let closed = disk(&history, |h| {
        h.row(
            serde_json::json!({"kind": "gap", "reason": "observer_closed"}),
            Utc::now(),
        )?;
        h.flush()
    })
    .await;
    result?;
    closed?;
    Ok(())
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn disk<T: Send + 'static>(
    history: &Arc<std::sync::Mutex<History>>,
    operation: impl FnOnce(&mut History) -> Result<T> + Send + 'static,
) -> Result<T> {
    let history = history.clone();
    tokio::task::spawn_blocking(move || operation(&mut history.lock().unwrap())).await?
}

fn warn_retry(result: Result<()>, last: &mut Option<Instant>) {
    if let Err(error) = result
        && last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(60))
    {
        tracing::warn!(%error, "History operation failed; will retry (warnings limited to once per minute)");
        *last = Some(Instant::now());
    }
}

fn parse_event(body: &str, last: &mut Option<Instant>) -> Option<ObserveEvent> {
    match serde_json::from_str(body) {
        Ok(event) => Some(event),
        Err(error) => {
            warn_retry(
                Err(anyhow::anyhow!("malformed noded.observe.event: {error}")),
                last,
            );
            None
        }
    }
}

use std::ffi::{CStr, CString};
use std::fs::File;
#[cfg(test)]
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, BufWriter, Seek, SeekFrom};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Limits in the `history` map of noded/config.conf.mix (or --mesh-config).
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HistoryConfig {
    pub retention_days: u32,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            retention_days: 30,
            max_file_bytes: 64 * 1024 * 1024,
            max_total_bytes: 1024 * 1024 * 1024,
        }
    }
}

impl HistoryConfig {
    pub fn load(explicit: Option<&str>) -> Option<Self> {
        #[derive(Default, serde::Deserialize)]
        struct Config {
            #[serde(default)]
            history: HistoryConfig,
        }
        let path = explicit
            .map(PathBuf::from)
            .unwrap_or_else(|| config::path(config::Dir::Etc).join("noded/config.conf.mix"));
        let source = match std::fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) if explicit.is_none() && error.kind() == std::io::ErrorKind::NotFound => {
                return Some(Self::default());
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "History disabled: config cannot be read");
                return None;
            }
        };
        let parsed = config::from_conf_mix_str::<Config>(&source)
            .map_err(anyhow::Error::from)
            .and_then(|c| {
                anyhow::ensure!(
                    c.history.retention_days > 0
                        && c.history.max_file_bytes > 0
                        && c.history.max_total_bytes > 0,
                    "history limits must be positive"
                );
                Ok(c.history)
            });
        Some(match parsed {
            Ok(limits) => limits,
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "Invalid history config: using history defaults");
                Self::default()
            }
        })
    }
}

struct History {
    node: String,
    limits: HistoryConfig,
    writer: BufWriter<Box<dyn Write + Send>>,
    bytes: u64,
    total: u64,
    day: String,
    dropped: u64,
    write_failed: u64,
    // Retain the archive name across unlink failures; after unlink, only reopen.
    rotation: Option<String>,
    active_removed: bool,
    #[cfg(test)]
    fail_rotation: Option<&'static str>,
    // Fields drop in declaration order: keep the lock until the writer drops.
    dir: HistoryDir,
}

fn timestamp(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(datetime::SecondsFormat::Millis, true)
}

struct HistoryDir(File);

fn checked_file(file: File, uid: u32) -> Result<File> {
    let file = owned_file(file, uid)?;
    anyhow::ensure!(
        file.metadata()?.mode() & 0o077 == 0,
        "history file mode is loose"
    );
    Ok(file)
}

fn owned_file(file: File, uid: u32) -> Result<File> {
    // File::metadata is fstat, never a second pathname lookup.
    let meta = file.metadata()?;
    anyhow::ensure!(
        meta.is_file() && meta.uid() == uid,
        "history file must be regular and owned by effective UID"
    );
    Ok(file)
}

fn syscall(rc: libc::c_int) -> std::io::Result<libc::c_int> {
    if rc < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

impl HistoryDir {
    fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: NUL-terminated path; successful fd is owned exactly once.
        let fd = syscall(unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        })?;
        let file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata()?;
        anyhow::ensure!(
            meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o022 == 0,
            "history directory must be owned by effective UID and not group/world writable"
        );
        file.set_permissions(std::fs::Permissions::from_mode(0o700))?;
        Ok(Self(file))
    }

    fn file(&self, name: &str, create: bool) -> Result<File> {
        let file = self.open_file(name, create, false)?;
        if create {
            checked_file(file, unsafe { libc::geteuid() })
        } else {
            Ok(file)
        }
    }

    fn open_file(&self, name: &str, create: bool, exclusive: bool) -> Result<File> {
        let name = CString::new(name)?;
        let flags = if create {
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_APPEND
        } else {
            libc::O_RDONLY
        };
        // SAFETY: valid directory fd and NUL-terminated single-component name.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                0o600,
            )
        };
        let fd = if fd < 0
            && create
            && !exclusive
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::AlreadyExists
        {
            // Open an existing inode without creating or changing its mode.
            syscall(unsafe {
                libc::openat(
                    self.0.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDWR
                        | libc::O_APPEND
                        | libc::O_NOFOLLOW
                        | libc::O_NONBLOCK
                        | libc::O_CLOEXEC,
                )
            })?
        } else {
            syscall(fd)?
        };
        owned_file(unsafe { File::from_raw_fd(fd) }, unsafe { libc::geteuid() })
    }

    fn replace_loose(&self, name: &str, now: DateTime<Utc>) -> Result<bool> {
        let file = self.open_file(name, true, false)?;
        if file.metadata()?.mode() & 0o077 == 0 {
            return Ok(false);
        }
        if name == "bus.jsonl" {
            let day = now.format("%Y-%m-%d").to_string();
            let mut index = 0;
            for entry in self.names()? {
                if let Some((date, n)) = archive_key(&entry)
                    && date.to_string() == day
                {
                    index = index.max(n + 1);
                }
            }
            loop {
                anyhow::ensure!(index <= 99_999_999, "history archive index exhausted");
                let archive = if index == 0 {
                    format!("bus-{day}.jsonl")
                } else {
                    format!("bus-{day}-{index:08}.jsonl")
                };
                let from = CString::new(name)?;
                let to = CString::new(archive)?;
                // SAFETY: both names are relative to the pinned directory.
                // NOREPLACE keeps existing archives intact, even on collision.
                match syscall(unsafe {
                    libc::renameat2(
                        self.0.as_raw_fd(),
                        from.as_ptr(),
                        self.0.as_raw_fd(),
                        to.as_ptr(),
                        libc::RENAME_NOREPLACE,
                    )
                }) {
                    Ok(_) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => index += 1,
                    Err(e) => return Err(e.into()),
                }
            }
            // Tighten only after the rename has archived it: if the scan or the
            // rename fails, `bus.jsonl` must stay loose so the next start still
            // refuses to reuse it. The fd still names the archived inode. A
            // failure here leaves the archive inside the 0700 directory.
            if let Err(e) = file.set_permissions(std::fs::Permissions::from_mode(0o600)) {
                tracing::warn!("History archive of a loose active file kept its mode: {e}");
            }
        } else {
            self.unlink(name)?;
        }
        // Use a fresh inode: old descriptors must receive no new rows.
        checked_file(self.open_file(name, true, true)?, unsafe {
            libc::geteuid()
        })?;
        Ok(true)
    }

    fn unlink(&self, name: &str) -> std::io::Result<()> {
        let name = CString::new(name)?;
        // SAFETY: valid directory fd and NUL-terminated name; never follows links.
        syscall(unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) })?;
        Ok(())
    }

    fn link(&self, from: &str, to: &str) -> std::io::Result<()> {
        let from = CString::new(from)?;
        let to = CString::new(to)?;
        // SAFETY: both names are relative to the pinned directory. Flags zero
        // deliberately does not follow a source symlink.
        syscall(unsafe {
            libc::linkat(
                self.0.as_raw_fd(),
                from.as_ptr(),
                self.0.as_raw_fd(),
                to.as_ptr(),
                0,
            )
        })?;
        Ok(())
    }

    fn names(&self) -> Result<Vec<String>> {
        // Independent open description: dup would share the directory offset.
        // SAFETY: constant terminated name and valid pinned directory fd.
        let fd = syscall(unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        })?;
        // SAFETY: fdopendir takes ownership on success only.
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            let error = std::io::Error::last_os_error();
            drop(unsafe { File::from_raw_fd(fd) });
            return Err(error.into());
        }
        struct Entries(*mut libc::DIR);
        impl Drop for Entries {
            fn drop(&mut self) {
                // SAFETY: unique successful fdopendir handle.
                unsafe {
                    libc::closedir(self.0);
                }
            }
        }
        let stream = Entries(stream);
        let mut names = Vec::new();
        loop {
            // SAFETY: Linux thread-local errno and exclusively held DIR.
            unsafe {
                *libc::__errno_location() = 0;
            }
            let entry = unsafe { libc::readdir(stream.0) };
            if entry.is_null() {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(0) {
                    return Err(error.into());
                }
                break;
            }
            // SAFETY: readdir's name is terminated and valid until the next call.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_string_lossy();
            if name != "." && name != ".." {
                names.push(name.into_owned());
            }
        }
        Ok(names)
    }
}

fn archive_key(name: &str) -> Option<(datetime::NaiveDate, u64)> {
    let stem = name.strip_prefix("bus-")?.strip_suffix(".jsonl")?;
    let date = datetime::NaiveDate::parse_from_str(stem.get(..10)?, "%Y-%m-%d").ok()?;
    if date.to_string() != stem[..10] {
        return None;
    }
    let suffix = &stem[10..];
    let index = if suffix.is_empty() {
        0
    } else {
        let digits = suffix.strip_prefix('-')?;
        if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) || digits == "00000000"
        {
            return None;
        }
        digits.parse().ok()?
    };
    Some((date, index))
}

impl History {
    fn open(dir: &Path, node: String, limits: HistoryConfig, now: DateTime<Utc>) -> Result<Self> {
        let dir = HistoryDir::open(dir)?;
        // SAFETY: flock borrows a valid fd and does not retain a Rust pointer.
        // Lock the pinned directory itself; a legacy bus.lock is never touched.
        if unsafe { libc::flock(dir.0.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let loose_active = dir.replace_loose("bus.jsonl", now)?;
        let mut file = dir.file("bus.jsonl", true)?;
        let archived = file.metadata()?.nlink() > 1;
        // Stream one row at a time: the last row may exceed a fixed tail window.
        file.seek(SeekFrom::Start(0))?;
        let mut reader = BufReader::new(&file);
        let mut line = Vec::new();
        let mut complete = 0;
        let mut last = None;
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 || line.last() != Some(&b'\n') {
                break;
            }
            complete += n as u64;
            if let Ok(row) = serde_json::from_slice::<serde_json::Value>(&line) {
                last = row["ts_utc"].as_str().map(str::to_owned).or(last);
            }
        }
        drop(reader);
        if archived {
            // Preserve the archive timestamp and bytes, including any crash tail.
            dir.unlink("bus.jsonl")?;
            file = dir.file("bus.jsonl", true)?;
            complete = 0;
        }
        // Modification time is the recording clock, not a possibly old event ts.
        let modified = file
            .metadata()?
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?;
        let day = DateTime::from_timestamp(modified.as_secs() as i64, 0)
            .unwrap_or(now)
            .format("%Y-%m-%d")
            .to_string();
        file.set_len(complete)?;
        let bytes = file.metadata()?.len();
        let mut history = Self {
            dir,
            node,
            limits,
            writer: BufWriter::new(Box::new(file)),
            bytes,
            total: bytes,
            day,
            dropped: 0,
            write_failed: 0,
            rotation: None,
            active_removed: false,
            #[cfg(test)]
            fail_rotation: None,
        };
        history.retain(now, 0)?;
        if loose_active {
            history.row(
                serde_json::json!({"kind":"gap", "reason":"active_file_mode_loose"}),
                now,
            )?;
        }
        history.row(
            serde_json::json!({"kind": "gap", "reason": "logger_start", "since_last": last}),
            now,
        )?;
        history.flush()?;
        Ok(history)
    }

    fn flush(&mut self) -> Result<()> {
        self.writer.flush()?;
        Ok(())
    }

    fn tick(&mut self, now: DateTime<Utc>) -> Result<()> {
        let maintained = self.maintain(now);
        let flushed = self.flush();
        maintained.and(flushed)
    }

    fn rotate(&mut self, now: DateTime<Utc>) -> Result<()> {
        self.flush()?;
        if self.bytes > 0 && self.rotation.is_none() && !self.active_removed {
            let base = format!("bus-{}", self.day);
            // Retention can remove the base and low indices. Never fill those
            // holes: the newest archive must sort after every surviving one.
            let mut suffix = 0u64;
            for name in self.dir.names()? {
                if let Some((date, index)) = archive_key(&name)
                    && date.to_string() == self.day
                {
                    suffix = suffix.max(
                        index
                            .checked_add(1)
                            .ok_or_else(|| anyhow::anyhow!("history archive index exhausted"))?,
                    );
                }
            }
            loop {
                anyhow::ensure!(suffix <= 99_999_999, "history archive index exhausted");
                let name = if suffix == 0 {
                    format!("{base}.jsonl")
                } else {
                    format!("{base}-{suffix:08}.jsonl")
                };
                // link is atomic and refuses collisions; never overwrite an archive.
                self.rotation_step("link")?;
                match self.dir.link("bus.jsonl", &name) {
                    Ok(()) => {
                        self.rotation = Some(name);
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        self.active_removed = true;
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        suffix = suffix
                            .checked_add(1)
                            .ok_or_else(|| anyhow::anyhow!("history archive index exhausted"))?;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
        if self.rotation.is_some() && !self.active_removed {
            self.rotation_step("unlink")?;
            match self.dir.unlink("bus.jsonl") {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
            self.active_removed = true;
        }
        self.rotation_step("open")?;
        self.writer = BufWriter::new(Box::new(self.dir.file("bus.jsonl", true)?));
        self.bytes = 0;
        self.day = now.format("%Y-%m-%d").to_string();
        self.rotation = None;
        self.active_removed = false;
        self.retain(now, 0)?;
        Ok(())
    }

    fn rotation_step(&mut self, _step: &str) -> Result<()> {
        #[cfg(test)]
        if self.fail_rotation == Some(_step) {
            self.fail_rotation = None;
            anyhow::bail!("injected rotation failure at {_step}");
        }
        Ok(())
    }

    fn maintain(&mut self, now: DateTime<Utc>) -> Result<()> {
        if self.rotation.is_some()
            || self.active_removed
            || self.day != now.format("%Y-%m-%d").to_string()
        {
            self.rotate(now)?;
        }
        self.retain(now, 0)
    }

    fn retain(&mut self, now: DateTime<Utc>, incoming: u64) -> Result<()> {
        let mut files = Vec::new();
        let mut total = self.bytes.saturating_add(incoming);
        for name in self.dir.names()? {
            let Some((date, index)) = archive_key(&name) else {
                continue;
            };
            let file = match self.dir.file(&name, false) {
                Ok(file) => file,
                Err(_) => continue, // Never follow or take over untrusted archives.
            };
            let size = file.metadata()?.len();
            total = total.saturating_add(size);
            files.push((date, index, name, size));
        }
        files.sort_by_key(|(date, index, _, _)| (*date, *index));
        for (date, _, path, size) in files {
            if (now.date_naive() - date).num_days() >= i64::from(self.limits.retention_days)
                || total > self.limits.max_total_bytes
            {
                self.dir.unlink(&path)?;
                total = total.saturating_sub(size);
            }
        }
        self.total = total.saturating_sub(incoming);
        Ok(())
    }

    fn row(&mut self, row: serde_json::Value, now: DateTime<Utc>) -> Result<u64> {
        let mut bytes = 0;
        if self.write_failed > 0 {
            bytes = self.row_inner(serde_json::json!({"kind":"dropped", "reason":"write_failed", "count":self.write_failed}), now)?;
            if bytes == 0 {
                anyhow::bail!("write failure marker exceeds history limits");
            }
            self.write_failed = 0;
        }
        Ok(bytes + self.row_inner(row, now)?)
    }

    fn row_inner(&mut self, mut row: serde_json::Value, now: DateTime<Utc>) -> Result<u64> {
        row["v"] = 1.into();
        row["node"] = self.node.clone().into();
        if row.get("ts_utc").is_none() {
            row["ts_utc"] = timestamp(now).into();
        }
        let mut line = serde_json::to_vec(&row)?;
        line.push(b'\n');
        let size = line.len() as u64;
        if size > self.limits.max_file_bytes || size > self.limits.max_total_bytes {
            if row["reason"] == "row_too_large" || row["reason"] == "write_failed" {
                // Even the marker cannot fit an operator's tiny positive cap.
                return Ok(0);
            }
            return self.row_inner(
                serde_json::json!({"kind":"dropped", "reason":"row_too_large", "count":1}),
                now,
            );
        }
        if self.rotation.is_some()
            || self.active_removed
            || self.day != now.format("%Y-%m-%d").to_string()
            || self.bytes + size > self.limits.max_file_bytes
            || self.bytes + size > self.limits.max_total_bytes
        {
            self.rotate(now)?;
        }
        if self.total.saturating_add(size) > self.limits.max_total_bytes {
            self.retain(now, size)?;
        }
        self.writer.write_all(&line)?;
        self.bytes += size;
        self.total += size;
        Ok(size)
    }

    fn event(&mut self, event: ObserveEvent, now: DateTime<Utc>) -> Result<u64> {
        let result = self.event_inner(event, now);
        if result.is_err() {
            self.write_failed = self.write_failed.saturating_add(1);
        }
        result
    }

    fn event_inner(&mut self, event: ObserveEvent, now: DateTime<Utc>) -> Result<u64> {
        let ts = DateTime::parse_from_rfc3339(&event.ts)
            .map(|t| t.with_timezone(&Utc))
            .unwrap_or(now);
        let mut bytes = 0;
        if event.dropped_count > self.dropped {
            bytes += self.row(
                serde_json::json!({"kind": "dropped", "count": event.dropped_count - self.dropped}),
                now,
            )?;
        } else if event.dropped_count < self.dropped {
            bytes += self.row(
                serde_json::json!({"kind": "gap", "reason": "dropped_counter_reset"}),
                now,
            )?;
        }
        self.dropped = event.dropped_count;
        let mut row = serde_json::json!({
            "kind": "message", "ts_utc": timestamp(ts), "seq": event.seq,
            "direction": event.direction, "outcome": event.outcome, "message_type": event.message_type,
            "from": event.from, "to": event.to, "command": event.command, "size": event.size,
            "correlation_id": event.correlation_id, "rc": event.rc, "dropped_count": event.dropped_count
        });
        if let Some(peer) = event.peer {
            row["peer"] = peer.into();
        }
        if let Some(refusal) = event.registration_refusal {
            row["registration_refusal"] = serde_json::to_value(refusal)?;
        }
        if let Some(class) = event.class {
            row["class"] = class.into();
        }
        if let Some(reason) = event.reason {
            row["reason"] = reason.into();
        }
        if let Some(len) = event.name_len {
            row["name_len"] = len.into();
        }
        if let Some(len) = event.to_sub_len {
            row["to_sub_len"] = len.into();
        }
        if let Some(fields) = event.operator_fields {
            row["privacy"] = "operator".into();
            if let Some(caller) = fields.get("caller") {
                row["caller"] = caller.clone();
            }
            if let Some(change) = fields.get("allow_change") {
                row["kind"] = "allow_change".into();
                row["allow_change"] = change.clone();
            }
        }
        bytes += self.row(row, now)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::sync::atomic::AtomicU64;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "noded-history-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }
    fn rows(dir: &Path) -> Vec<Value> {
        std::fs::read_to_string(dir.join("bus.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn sample(ts: &str, dropped: u64) -> ObserveEvent {
        // Same metadata shape as observe::EventBody; unexpected body fields are never persisted.
        serde_json::from_value(json!({"seq": 42, "ts": ts, "direction": "mesh_in",
            "outcome": "delivered", "message_type": "request", "from": "ced.alpha.bus",
            "to": "dopus.beta.bus", "command": "dopus.open", "size": 123,
            "correlation_id": "example-id", "peer": "alpha", "rc": 0,
            "dropped_count": dropped, "payload": {"body": "never stored"}, "payload_omitted": null})).unwrap()
    }

    #[test]
    fn secret_payload_never_enters_logger_history() {
        let tmp = Temp::new();
        let now = at("2026-11-29T00:00:00Z");
        let mut history =
            History::open(&tmp.0, "example".into(), HistoryConfig::default(), now).unwrap();
        let event = serde_json::from_value(json!({
            "seq": 1, "ts": "2026-11-29T00:00:00Z", "direction": "local",
            "outcome": "delivered", "message_type": "request", "from": "example",
            "to": "secret", "command": "secret.item.create", "size": 123, "dropped_count": 0,
            "payload": {"body":{"label":"sentinel-a","attributes":{"x":"sentinel-b"},"secret":"sentinel-c"}}
        })).unwrap();
        history.event(event, now).unwrap();
        let response = serde_json::from_value(json!({
            "seq": 2, "ts": "2026-11-29T00:00:00Z", "direction": "local",
            "outcome": "delivered", "message_type": "response", "from": "secret",
            "to": "example", "command": "secret.item.get", "size": 123, "dropped_count": 0,
            "payload": {"body":{"items":[{"secret":"sentinel-response"}]}}
        }))
        .unwrap();
        history.event(response, now).unwrap();
        history.flush().unwrap();
        let output = std::fs::read_to_string(tmp.0.join("bus.jsonl")).unwrap();
        assert!(output.contains("secret.item.create"));
        assert!(output.contains("secret.item.get"));
        assert!(output.contains("response"));
        assert!(!output.contains("sentinel-"));
    }

    #[test]
    fn registration_refusal_persists_only_owner_metadata() {
        let tmp = Temp::new();
        let now = at("2026-11-29T00:00:00Z");
        let mut history =
            History::open(&tmp.0, "example".into(), HistoryConfig::default(), now).unwrap();
        let mut event = sample("2026-11-29T00:00:00Z", 0);
        let fields = json!({"name":"maild", "uid":1235, "pid":77, "transport":"unix"});
        event.registration_refusal = Some(serde_json::from_value(fields.clone()).unwrap());
        history.event(event, now).unwrap();
        history.flush().unwrap();
        let rows = std::fs::read_to_string(tmp.0.join("bus.jsonl")).unwrap();
        assert!(!rows.contains("never stored"));
        let row: serde_json::Value = serde_json::from_str(rows.lines().last().unwrap()).unwrap();
        assert_eq!(row["registration_refusal"], fields);
    }

    #[test]
    fn projection_fields_survive_history_without_gaps_or_lost_sequence() {
        let tmp = Temp::new();
        let now = at("2026-11-29T00:00:00Z");
        let mut history =
            History::open(&tmp.0, "example".into(), HistoryConfig::default(), now).unwrap();
        for seq in 1..=4 {
            let mut event = sample("", 0);
            event.seq = seq;
            event.command = Some("unknown".into());
            event.to = Some("unknown-target".into());
            event.class = Some("unrecognised".into());
            event.reason = Some("no-such-service".into());
            event.name_len = Some(4);
            event.to_sub_len = Some(7);
            history.event(event, now).unwrap();
        }
        history.flush().unwrap();
        let rows = rows(&tmp.0);
        let messages: Vec<_> = rows.iter().filter(|row| row["kind"] == "message").collect();
        assert_eq!(messages.len(), 4);
        for (index, row) in messages.iter().enumerate() {
            assert_eq!(row["seq"], index + 1);
            assert_eq!(row["class"], "unrecognised");
            assert_eq!(row["reason"], "no-such-service");
            assert_eq!(row["name_len"], 4);
            assert_eq!(row["to_sub_len"], 7);
            assert_eq!(row["command"], "unknown");
        }
    }

    #[test]
    fn loose_active_is_archived_and_held_descriptor_sees_no_new_rows() {
        use std::io::Read;
        let tmp = Temp::new();
        let path = tmp.0.join("bus.jsonl");
        let old = b"{\"kind\":\"message\",\"old\":true}\n";
        std::fs::write(&path, old).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mut held = File::open(&path).unwrap();
        let now = at("2026-11-25T00:00:00Z");
        // Recovery uses the next archive, leaving earlier archives untouched.
        std::fs::write(tmp.0.join("bus-2026-11-25.jsonl"), b"earlier\n").unwrap();
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        h.event(sample("", 0), now).unwrap();
        h.flush().unwrap();
        let mut seen = Vec::new();
        held.read_to_end(&mut seen).unwrap();
        assert_eq!(seen, old);
        let archive = tmp.0.join("bus-2026-11-25-00000001.jsonl");
        assert_eq!(std::fs::read(&archive).unwrap(), old);
        assert_eq!(std::fs::metadata(&archive).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            held.metadata().unwrap().ino(),
            std::fs::metadata(archive).unwrap().ino()
        );
        assert_ne!(
            held.metadata().unwrap().ino(),
            std::fs::metadata(&path).unwrap().ino()
        );
        assert_eq!(std::fs::metadata(path).unwrap().mode() & 0o777, 0o600);
        assert!(
            rows(&tmp.0)
                .iter()
                .any(|r| r["reason"] == "active_file_mode_loose")
        );
        assert!(rows(&tmp.0).iter().any(|r| r["kind"] == "message"));
    }

    #[test]
    fn failed_loose_archive_leaves_active_file_loose() {
        let tmp = Temp::new();
        let now = Utc::now();
        let path = tmp.0.join("bus.jsonl");
        std::fs::write(&path, b"").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        // The highest index already exists, so the archive step fails before any rename.
        let full = tmp
            .0
            .join(format!("bus-{}-99999999.jsonl", now.format("%Y-%m-%d")));
        std::fs::write(&full, b"").unwrap();
        std::fs::set_permissions(&full, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).is_err());
        // Still loose, so the next start refuses to reuse it.
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
    }

    #[test]
    fn directory_lock_excludes_second_logger_and_ignores_legacy_lock() {
        let tmp = Temp::new();
        let path = tmp.0.join("bus.lock");
        std::fs::write(&path, b"old lock").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let held = File::open(&path).unwrap();
        assert_eq!(
            unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        let mut h =
            History::open(&tmp.0, "beta".into(), HistoryConfig::default(), Utc::now()).unwrap();
        h.event(sample("", 0), Utc::now()).unwrap();
        h.flush().unwrap();
        let unchanged = std::fs::metadata(&path).unwrap();
        assert_eq!(held.metadata().unwrap().ino(), unchanged.ino());
        assert_eq!(unchanged.mode() & 0o777, 0o644);
        assert_eq!(std::fs::read(path).unwrap(), b"old lock");
        assert_eq!(held.metadata().unwrap().len(), 8);
        assert!(
            History::open(&tmp.0, "beta".into(), HistoryConfig::default(), Utc::now()).is_err()
        );
        h.event(sample("", 0), Utc::now()).unwrap();
        h.flush().unwrap();
        assert_eq!(
            rows(&tmp.0)
                .iter()
                .filter(|r| r["kind"] == "message")
                .count(),
            2
        );
        drop(h);
        assert!(History::open(&tmp.0, "beta".into(), HistoryConfig::default(), Utc::now()).is_ok());
    }

    #[test]
    fn concurrent_starts_have_exactly_one_directory_lock_winner() {
        use std::sync::{Arc, Barrier};
        const N: usize = 16;
        let tmp = Temp::new();
        let node = tmp.0.join("node");
        let start = Arc::new(Barrier::new(N));
        let opened = Arc::new(Barrier::new(N));
        let threads: Vec<_> = (0..N)
            .map(|_| {
                let node = node.clone();
                let start = start.clone();
                let opened = opened.clone();
                std::thread::spawn(move || {
                    start.wait();
                    let result =
                        History::open(&node, "beta".into(), HistoryConfig::default(), Utc::now());
                    // Keep the winning History alive until every contender has tried.
                    opened.wait();
                    result
                })
            })
            .collect();
        let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        let mut winner = results.into_iter().find_map(Result::ok).unwrap();
        winner.event(sample("", 0), Utc::now()).unwrap();
        winner.flush().unwrap();
        assert_eq!(
            rows(&node)
                .iter()
                .filter(|r| r["kind"] == "message")
                .count(),
            1
        );
        assert!(!node.join("bus.lock").exists());
    }

    #[test]
    fn parent_creation_is_private_and_existing_parent_is_unchanged() {
        let tmp = Temp::new();
        let parent = tmp.0.join("noded");
        drop(HistoryDir::open(&parent.join("beta")).unwrap());
        assert_eq!(std::fs::metadata(&parent).unwrap().mode() & 0o777, 0o700);
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        drop(HistoryDir::open(&parent.join("gamma")).unwrap());
        assert_eq!(std::fs::metadata(parent).unwrap().mode() & 0o777, 0o755);
    }

    #[test]
    fn retention_ignores_noncanonical_archive_names() {
        let tmp = Temp::new();
        let now = at("2026-11-25T00:00:00Z");
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        for name in [
            "bus-2026-11-25-1.jsonl",
            "bus-2026-11-25-+1.jsonl",
            "bus-2026-11-25-123456789.jsonl",
            "bus-2026-11-25-00000000.jsonl",
            "bus-2026-1-25.jsonl",
        ] {
            assert!(archive_key(name).is_none());
            std::fs::write(tmp.0.join(name), b"keep").unwrap();
        }
        h.limits.max_total_bytes = 1;
        h.retain(now + datetime::Duration::days(31), 0).unwrap();
        for name in [
            "bus-2026-11-25-1.jsonl",
            "bus-2026-11-25-+1.jsonl",
            "bus-2026-11-25-00000000.jsonl",
        ] {
            assert_eq!(std::fs::read(tmp.0.join(name)).unwrap(), b"keep");
        }
        assert!(archive_key("bus-2026-11-25-00000001.jsonl").is_some());
    }

    struct FailingWriter;
    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("injected write failure"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn failed_event_writes_are_counted_until_marker_succeeds() {
        let tmp = Temp::new();
        let now = Utc::now();
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        let writer = std::mem::replace(
            &mut h.writer,
            BufWriter::with_capacity(1, Box::new(FailingWriter)),
        );
        assert!(h.event(sample("", 0), now).is_err());
        assert!(h.event(sample("", 0), now).is_err());
        assert_eq!(h.write_failed, 2);
        h.writer = writer;
        h.event(sample("", 0), now).unwrap();
        h.event(sample("", 0), now).unwrap();
        h.flush().unwrap();
        let r = rows(&tmp.0);
        assert_eq!(r[1]["kind"], "dropped");
        assert_eq!(r[1]["reason"], "write_failed");
        assert_eq!(r[1]["count"], 2);
        assert_eq!(r[2]["kind"], "message");
        assert_eq!(
            r.iter().filter(|r| r["reason"] == "write_failed").count(),
            1
        );
        assert_eq!(h.write_failed, 0);
    }

    #[test]
    fn format_gaps_drops_and_utc_clock() {
        let tmp = Temp::new();
        let now = at("2026-11-25T01:02:03.456Z");
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        h.event(sample("2026-11-25T11:02:03.456+10:00", 2), now)
            .unwrap();
        h.event(sample("", 2), now).unwrap();
        h.event(sample("", 5), now).unwrap();
        h.flush().unwrap();
        let r = rows(&tmp.0);
        assert_eq!(
            r[0],
            json!({"v":1,"ts_utc":"2026-11-25T01:02:03.456Z","node":"beta","kind":"gap","reason":"logger_start","since_last":null})
        );
        assert_eq!(r[1]["kind"], "dropped");
        assert_eq!(r[1]["count"], 2);
        assert_eq!(
            r[2],
            json!({"v":1,"ts_utc":"2026-11-25T01:02:03.456Z","node":"beta","seq":42,"kind":"message",
            "direction":"mesh_in","outcome":"delivered","message_type":"request","from":"ced.alpha.bus",
            "to":"dopus.beta.bus","command":"dopus.open","size":123,"correlation_id":"example-id","peer":"alpha","rc":0,"dropped_count":2})
        );
        assert_eq!(r[3]["ts_utc"], "2026-11-25T01:02:03.456Z");
        assert_eq!(r[4]["count"], 3);
        assert_eq!(r.len(), 6);
        assert_eq!(
            std::fs::metadata(tmp.0.join("bus.jsonl"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        drop(h);
        let _h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        assert_eq!(
            rows(&tmp.0).last().unwrap()["since_last"],
            "2026-11-25T01:02:03.456Z"
        );
    }

    #[test]
    fn size_and_idle_utc_day_rotation_preserve_rows() {
        let tmp = Temp::new();
        let now = at("2026-11-25T23:59:59Z");
        let mut h = History::open(
            &tmp.0,
            "beta".into(),
            HistoryConfig {
                max_file_bytes: 400,
                ..HistoryConfig::default()
            },
            now,
        )
        .unwrap();
        h.event(sample("", 0), now).unwrap();
        h.event(sample("", 0), now).unwrap();
        h.flush().unwrap();
        assert!(tmp.0.join("bus-2026-11-25.jsonl").exists());
        assert!(tmp.0.join("bus-2026-11-25-00000001.jsonl").exists());
        let tomorrow = at("2026-11-26T00:00:00Z");
        h.maintain(tomorrow).unwrap();
        assert!(rows(&tmp.0).is_empty());
        assert!(tmp.0.join("bus-2026-11-25-00000002.jsonl").exists());
        for entry in std::fs::read_dir(&tmp.0).unwrap() {
            let meta = entry.unwrap().metadata().unwrap();
            assert!(meta.len() <= 400);
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn retention_by_calendar_age_and_total_bytes_oldest_first() {
        let tmp = Temp::new();
        let now = at("2026-11-25T00:00:00Z");
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        for name in [
            "bus-2026-10-26.jsonl",
            "bus-2026-11-24.jsonl",
            "bus-2026-11-24-00000001.jsonl",
            "bus-2026-11-25.jsonl",
        ] {
            std::fs::write(tmp.0.join(name), [b'x'; 100]).unwrap();
        }
        std::fs::write(tmp.0.join("unrelated.jsonl"), [b'x'; 100]).unwrap();
        h.retain(now, 0).unwrap();
        assert!(!tmp.0.join("bus-2026-10-26.jsonl").exists());
        assert!(tmp.0.join("bus-2026-11-24.jsonl").exists());
        h.limits.max_total_bytes = h.bytes + 150;
        h.retain(now, 0).unwrap();
        assert!(!tmp.0.join("bus-2026-11-24.jsonl").exists());
        assert!(!tmp.0.join("bus-2026-11-24-00000001.jsonl").exists());
        assert!(tmp.0.join("bus-2026-11-25.jsonl").exists());
        assert!(tmp.0.join("unrelated.jsonl").exists());
    }

    #[test]
    fn units_enable_history_and_keep_monitor_disabled() {
        for unit in [
            include_str!("../units/noded.service"),
            include_str!("../units/noded@.service"),
        ] {
            assert!(!unit.contains("--no-log"));
            assert!(unit.contains("--no-monitor"));
        }
    }

    #[test]
    fn session_history_root_uses_rendered_var_not_profile_mix_var() {
        let root = history_root(Some("/srv/example/var/session/3/log/noded".into())).unwrap();
        assert_eq!(
            root.join("beta"),
            Path::new("/srv/example/var/session/3/log/noded/beta")
        );
        assert_eq!(
            history_root(None).unwrap(),
            logging::default_log_dir("noded")
        );
        assert_eq!(
            history_root(Some("".into())).unwrap(),
            history_root(None).unwrap()
        );
        assert_eq!(
            history_root(Some("/x/y/".into())).unwrap(),
            Path::new("/x/y")
        );
        assert_eq!(
            history_root(Some("/x/./y".into())).unwrap(),
            Path::new("/x/y")
        );
        for bad in [
            "/",
            "//",
            "/.",
            "/./",
            "/..",
            "/srv/../x",
            "/x/..",
            "/a:b",
            "relative",
            "/var/log/one:/var/log/two",
        ] {
            assert!(history_root(Some(bad.into())).is_err());
        }
        let unit = include_str!("../units/noded@.service");
        assert!(unit.contains("Environment=LOGS_DIRECTORY=@{var}/session/%i/log/noded\n"));
        assert!(!unit.contains("LogsDirectory="));
    }

    #[test]
    fn config_defaults_and_overrides() {
        #[derive(serde::Deserialize)]
        struct Config {
            history: HistoryConfig,
        }
        let c: Config = config::from_conf_mix_str(
            "history: { retention_days: 7, max_file_bytes: 1024, max_total_bytes: 4096 }",
        )
        .unwrap();
        assert_eq!(c.history.retention_days, 7);
        assert_eq!(c.history.max_file_bytes, 1024);
        assert_eq!(c.history.max_total_bytes, 4096);
        assert_eq!(HistoryConfig::default().retention_days, 30);
    }

    #[test]
    fn directory_lock_refuses_second_writer_without_touching_first() {
        let tmp = Temp::new();
        let now = Utc::now();
        let mut first =
            History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        assert!(History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).is_err());
        first.event(sample("", 0), now).unwrap();
        first.flush().unwrap();
        assert_eq!(rows(&tmp.0).len(), 2);
        drop(first);
        assert!(History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).is_ok());
    }

    #[test]
    fn oversized_row_is_marked_and_next_message_is_recorded() {
        let tmp = Temp::new();
        let now = Utc::now();
        let mut h = History::open(
            &tmp.0,
            "beta".into(),
            HistoryConfig {
                max_file_bytes: 2048,
                ..HistoryConfig::default()
            },
            now,
        )
        .unwrap();
        let mut event = sample("", 0);
        event.command = Some("x".repeat(4096));
        h.event(event, now).unwrap();
        h.event(sample("", 0), now).unwrap();
        h.flush().unwrap();
        let r = rows(&tmp.0);
        assert_eq!(r[1]["kind"], "dropped");
        assert_eq!(r[1]["reason"], "row_too_large");
        assert_eq!(r[1]["count"], 1);
        assert_eq!(r[2]["command"], "dopus.open");
    }

    #[test]
    fn ordinary_rows_do_not_scan_retention_and_maintenance_recovers() {
        let tmp = Temp::new();
        let now = Utc::now();
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        let old = tmp.0.join("bus-2000-01-01.jsonl");
        std::fs::write(&old, "old\n").unwrap();
        h.event(sample("", 0), now).unwrap();
        assert!(old.exists(), "ordinary rows must not scan archives");
        let saved = tmp.0.with_extension("saved");
        std::fs::rename(&tmp.0, &saved).unwrap();
        h.tick(now).unwrap(); // The directory handle survives a parent rename.
        std::fs::rename(saved, &tmp.0).unwrap();
        h.tick(now).unwrap();
        assert!(!old.exists());
        h.event(sample("", 0), now).unwrap();
        h.flush().unwrap();
        assert_eq!(rows(&tmp.0).len(), 3);
    }

    #[test]
    fn transient_flush_is_retried() {
        struct FailOnce(bool);
        impl Write for FailOnce {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                if std::mem::take(&mut self.0) {
                    return Err(std::io::Error::other("injected flush failure"));
                }
                Ok(())
            }
        }
        let tmp = Temp::new();
        let now = Utc::now();
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        h.writer = BufWriter::new(Box::new(FailOnce(true)));
        let mut last = None;
        warn_retry(h.tick(now), &mut last);
        let warned = last.unwrap();
        warn_retry(Err(anyhow::anyhow!("second error")), &mut last);
        assert_eq!(last.unwrap(), warned);
        h.tick(now).unwrap();
        h.event(sample("", 0), now).unwrap();
        h.flush().unwrap();
    }

    #[test]
    fn restart_after_link_preserves_completed_archive() {
        let tmp = Temp::new();
        let now = Utc::now();
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        h.event(sample("", 0), now).unwrap();
        h.flush().unwrap();
        drop(h);
        let active = tmp.0.join("bus.jsonl");
        let archive = tmp.0.join(format!("bus-{}.jsonl", now.format("%Y-%m-%d")));
        std::fs::hard_link(&active, &archive).unwrap();
        let original = std::fs::read(&archive).unwrap();
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        h.event(sample("", 0), now).unwrap();
        h.flush().unwrap();
        assert_eq!(std::fs::read(&archive).unwrap(), original);
        assert_ne!(
            std::fs::metadata(active).unwrap().ino(),
            std::fs::metadata(archive).unwrap().ino()
        );
        assert_eq!(rows(&tmp.0).len(), 2);
        assert_eq!(rows(&tmp.0)[0]["since_last"], timestamp(now));
    }

    #[test]
    fn private_directory_and_untrusted_paths() {
        use std::os::unix::fs::symlink;
        let tmp = Temp::new();
        let node = tmp.0.join("node");
        let dir = HistoryDir::open(&node).unwrap();
        assert_eq!(dir.0.metadata().unwrap().mode() & 0o777, 0o700);
        drop(dir);
        // Owned read-only-to-others directories are safely tightened.
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            HistoryDir::open(&node)
                .unwrap()
                .0
                .metadata()
                .unwrap()
                .mode()
                & 0o777,
            0o700
        );
        for mode in [0o770, 0o707] {
            std::fs::set_permissions(&node, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(
                History::open(&node, "beta".into(), HistoryConfig::default(), Utc::now()).is_err()
            );
            assert!(!node.join("bus.lock").exists());
            assert_eq!(std::fs::metadata(&node).unwrap().mode() & 0o777, mode);
        }
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o700)).unwrap();
        let alias = tmp.0.join("alias");
        symlink(&node, &alias).unwrap();
        assert!(HistoryDir::open(&alias).is_err());
        let target = tmp.0.join("target");
        std::fs::write(&target, "untouched").unwrap();
        for name in ["bus.lock", "bus.jsonl"] {
            symlink(&target, node.join(name)).unwrap();
            let result = History::open(&node, "beta".into(), HistoryConfig::default(), Utc::now());
            assert_eq!(result.is_err(), name == "bus.jsonl");
            drop(result);
            if name == "bus.lock" {
                std::fs::remove_file(node.join("bus.jsonl")).unwrap();
            }
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");
            std::fs::remove_file(node.join(name)).unwrap();
        }
        // Simulate a foreign owner in the same fstat check used by openat.
        // No chown privilege is needed and no write/chmod follows refusal.
        std::fs::write(node.join("bus.jsonl"), "private sentinel").unwrap();
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(node.join("bus.jsonl"))
            .unwrap();
        let uid = file.metadata().unwrap().uid();
        let mode = file.metadata().unwrap().mode();
        assert!(checked_file(file, uid.wrapping_add(1)).is_err());
        assert_eq!(
            std::fs::read_to_string(node.join("bus.jsonl")).unwrap(),
            "private sentinel"
        );
        assert_eq!(
            std::fs::metadata(node.join("bus.jsonl")).unwrap().mode(),
            mode
        );
    }

    #[test]
    fn rotate_resumes_each_failed_step_without_duplicate_archives() {
        for step in ["link", "unlink", "open"] {
            let tmp = Temp::new();
            let now = at("2026-11-25T12:00:00Z");
            let tomorrow = at("2026-11-26T00:00:00Z");
            let mut h =
                History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
            h.flush().unwrap();
            let original = std::fs::read(tmp.0.join("bus.jsonl")).unwrap();
            h.fail_rotation = Some(step);
            assert!(h.rotate(tomorrow).is_err());
            if step == "open" {
                assert!(!tmp.0.join("bus.jsonl").exists());
            }
            if step == "unlink" {
                assert!(tmp.0.join("bus.jsonl").exists());
                // Repeated failures must keep the same single archive link.
                h.fail_rotation = Some(step);
                assert!(h.rotate(tomorrow).is_err());
            }
            h.tick(tomorrow).unwrap();
            assert_eq!(h.bytes, 0);
            assert_eq!(h.day, "2026-11-26");
            h.event(sample("", 0), tomorrow).unwrap();
            h.flush().unwrap();
            let names = h.dir.names().unwrap();
            assert_eq!(names.iter().filter(|n| archive_key(n).is_some()).count(), 1);
            assert_eq!(
                std::fs::read(tmp.0.join("bus-2026-11-25.jsonl")).unwrap(),
                original
            );
            assert_eq!(rows(&tmp.0).len(), 1);
        }
    }

    #[test]
    fn missing_active_name_reopens_and_rebases() {
        let tmp = Temp::new();
        let now = at("2026-11-25T12:00:00Z");
        let tomorrow = at("2026-11-26T00:00:00Z");
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        h.dir.unlink("bus.jsonl").unwrap();
        h.rotate(tomorrow).unwrap();
        assert_eq!(h.bytes, 0);
        assert_eq!(h.day, "2026-11-26");
        h.event(sample("", 0), tomorrow).unwrap();
        h.flush().unwrap();
        assert_eq!(rows(&tmp.0).len(), 1);
    }

    #[test]
    fn malformed_events_share_retry_throttle() {
        let mut last = None;
        assert!(parse_event("{", &mut last).is_none());
        let first = last.unwrap();
        assert!(parse_event("wrong", &mut last).is_none());
        assert_eq!(last.unwrap(), first);
        last = Some(Instant::now() - std::time::Duration::from_secs(61));
        assert!(parse_event("{", &mut last).is_none());
        assert!(last.unwrap() > first);
    }

    #[test]
    fn logger_accepts_only_fixed_projection_reasons_without_echoing_bad_values() {
        let base = json!({"seq":1,"ts":"2026-11-29T00:00:00Z","direction":"local",
            "outcome":"rejected","message_type":"request","size":42,"dropped_count":0});
        for reason in crate::noded::history_projection::REASONS {
            let mut event = base.clone();
            event["reason"] = (*reason).into();
            assert!(
                parse_event(&event.to_string(), &mut None).is_some(),
                "{reason}"
            );
        }
        assert!(parse_event(&base.to_string(), &mut None).is_some());
        let mut invalid = base;
        invalid["reason"] = "user@example.com".into();
        assert!(parse_event(&invalid.to_string(), &mut None).is_none());
        let error = serde_json::from_value::<ObserveEvent>(invalid)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("unknown history projection reason"));
        assert!(!error.contains("user@example.com"));
    }

    #[test]
    fn dropped_counter_reset_marks_gap_and_rebases() {
        let tmp = Temp::new();
        let now = Utc::now();
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        for n in [5, 1, 3] {
            h.event(sample("", n), now).unwrap();
        }
        h.flush().unwrap();
        let r = rows(&tmp.0);
        assert_eq!(r[3]["kind"], "gap");
        assert_eq!(r[3]["reason"], "dropped_counter_reset");
        assert_eq!(r[5]["kind"], "dropped");
        assert_eq!(r[5]["count"], 2);
    }

    struct BlockingWriter {
        entered: Option<tokio::sync::oneshot::Sender<()>>,
        release: std::sync::mpsc::Receiver<()>,
    }
    impl Write for BlockingWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            if let Some(entered) = self.entered.take() {
                let _ = entered.send(());
                self.release.recv().unwrap();
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn shutdown_is_bounded_with_blocking_writer() {
        let tmp = Temp::new();
        let mut h =
            History::open(&tmp.0, "beta".into(), HistoryConfig::default(), Utc::now()).unwrap();
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        h.writer = BufWriter::new(Box::new(BlockingWriter {
            entered: Some(entered),
            release: blocked,
        }));
        let h = Arc::new(std::sync::Mutex::new(h));
        let task = tokio::spawn(async move {
            let _ = disk(&h, History::flush).await;
        });
        waiting.await.unwrap();
        let abort = task.abort_handle();
        let started = Instant::now();
        crate::stop_logger(task).await;
        let elapsed = started.elapsed();
        // Release even on failure, so the test runtime cannot hang in Drop.
        release.send(()).unwrap();
        assert!(elapsed >= std::time::Duration::from_secs(2));
        assert!(elapsed < std::time::Duration::from_secs(3));
        tokio::task::yield_now().await;
        assert!(abort.is_finished());
    }

    #[tokio::test]
    async fn bad_history_config_warns_and_broker_starts() {
        use tracing_subscriber::prelude::*;
        #[derive(Clone)]
        struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Capture {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let output = Capture(Arc::new(std::sync::Mutex::new(Vec::new())));
        let capture = output.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || capture.clone())
            .finish();
        let _guard = subscriber.set_default();
        let tmp = Temp::new();
        let path = tmp.0.join("config.conf.mix");
        for (case, block, broker_starts) in [
            // An unclosed map invalidates the whole mesh file, so main's
            // broker loader rejects it even though history uses defaults.
            ("invalid mesh syntax", Some("history: {"), false),
            ("invalid history shape", Some("history: wrong"), true),
            ("zero limit", Some("history: { max_file_bytes: 0 }"), true),
            (
                "negative limit",
                Some("history: { retention_days: -1 }"),
                true,
            ),
            ("unknown key", Some("history: { unknown: 1 }"), true),
            (
                "wrong type",
                Some("history: { max_file_bytes: wrong }"),
                true,
            ),
            (
                "fractional limit",
                Some("history: { retention_days: 1.5 }"),
                true,
            ),
            // Missing and unreadable explicit files retain main's fatal
            // mesh-config behaviour; only history disables itself.
            ("missing explicit config", None, false),
            ("unreadable explicit config", None, false),
        ] {
            output.0.lock().unwrap().clear();
            if let Some(block) = block {
                std::fs::write(&path, format!("node_name: beta\n{block}\n")).unwrap();
                assert_eq!(
                    HistoryConfig::load(path.to_str()).unwrap().max_file_bytes,
                    HistoryConfig::default().max_file_bytes
                );
            } else {
                if case == "unreadable explicit config" {
                    std::fs::create_dir(&path).unwrap();
                } else {
                    std::fs::remove_file(&path).unwrap();
                }
                assert!(HistoryConfig::load(path.to_str()).is_none());
            }
            let warnings = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
            let expected = if block.is_some() {
                "Invalid history config: using history defaults"
            } else {
                "History disabled: config cannot be read"
            };
            assert!(warnings.contains(expected), "{case}: {warnings}");
            if case == "zero limit" {
                assert!(
                    warnings.contains("history limits must be positive"),
                    "{warnings}"
                );
            }
            let mesh_error = mesh::MeshConfig::load(path.to_str().unwrap()).err();
            assert_eq!(mesh_error.is_none(), broker_starts, "{case}");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let listen = listener.local_addr().unwrap().to_string();
            let (ready, waiting) = tokio::sync::oneshot::channel();
            let cfg = crate::noded::RunConfig {
                network: None,
                session_probe: None,
                unix_socket: None,
                pending_grants_per_parent: 32,
                listen: listen.clone(),
                node: "beta".into(),
                mesh_addr: "127.0.0.1".into(),
                mesh_config_path: Some(path.to_string_lossy().into_owned()),
                spec_dir: None,
                admission_mode: config::node::AdmissionMode::Off,
                frame_policy: config::node::AdmissionMode::Observe,
            };
            let broker = tokio::spawn(crate::noded::run_on(cfg, listener, ready));
            if !broker_starts {
                let error = tokio::time::timeout(std::time::Duration::from_secs(5), broker)
                    .await
                    .unwrap()
                    .unwrap()
                    .expect_err(
                        "main's broker policy rejects an unavailable or invalid mesh config",
                    );
                assert_eq!(error.to_string(), mesh_error.unwrap().to_string(), "{case}");
                assert!(waiting.await.is_err(), "broker must not signal readiness");
                continue;
            }
            tokio::time::timeout(std::time::Duration::from_secs(5), waiting)
                .await
                .unwrap()
                .unwrap();
            let client =
                bus::native_client::NodedClient::connect("probe", &format!("ws://{listen}/ws"))
                    .await
                    .unwrap();
            assert!(
                client
                    .call("noded", "noded.ping", json!({}))
                    .await
                    .unwrap()
                    .get("pong")
                    .is_some()
            );
            broker.abort();
        }
    }

    #[tokio::test]
    async fn native_observation_flushes_on_timer_and_shutdown() {
        let tmp = Temp::new();
        let token = crate::noded::task_identity::Token::new();
        let url =
            crate::noded::tests::spawn_task_broker(crate::noded::task_identity::TaskIdentities {
                logger: Some(token.clone()),
                monitor: None,
            })
            .await
            .unwrap();
        let (stop, shutdown) = tokio::sync::oneshot::channel();
        let logger_url = url.clone();
        let logger_token = token.clone();
        let dir = tmp.0.clone();
        let logger = tokio::spawn(async move {
            run_in(
                &logger_url,
                "beta".into(),
                HistoryConfig::default(),
                shutdown,
                &dir,
                logger_token,
            )
            .await
        });
        let client = bus::native_client::NodedClient::connect("example-probe", &url)
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                client.call("noded", "noded.ping", json!({})).await.unwrap();
                if tmp.0.join("bus.jsonl").exists()
                    && rows(&tmp.0).iter().any(|r| r["command"] == "noded.ping")
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        let observer = format!("log-observe-{}", std::process::id());
        for service in ["log", &observer] {
            let mut help = None;
            for command in [
                "HELP",
                "app.describe",
                "example.unknown",
                "log.props.unknown",
            ] {
                let (rc, body, _) = client
                    .call_with_headers_raw_within(
                        service,
                        command,
                        &Default::default(),
                        "{}",
                        std::time::Duration::from_secs(2),
                    )
                    .await
                    .unwrap();
                let value: Value = serde_json::from_str(&body).unwrap();
                if matches!(command, "HELP" | "app.describe") {
                    assert_eq!(rc, 0);
                    let rows: Vec<bus::CommandDescriptor> = serde_json::from_value(value).unwrap();
                    if service == "log" {
                        assert_eq!(
                            rows.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(),
                            [
                                "HELP",
                                "app.describe",
                                "log.props.get",
                                "log.props.list",
                                "log.props.describe"
                            ]
                        );
                        assert!(rows.iter().all(|row| row.read_only));
                    } else {
                        assert!(rows.is_empty());
                    }
                    assert_eq!(help.get_or_insert_with(|| rows.clone()), &rows);
                } else {
                    assert_eq!(rc, 10);
                    assert_eq!(value["error_code"], "UNKNOWN_COMMAND");
                    assert!(value["message"].as_str().unwrap().contains(command));
                    assert!(value["hint"].as_str().unwrap().contains("HELP"));
                }
            }
            let long = "x".repeat(bus::MAX_MANIFEST_NAME_BYTES + 1);
            let (rc, body, _) = client
                .call_with_headers_raw(service, &long, &Default::default(), "{}")
                .await
                .unwrap();
            assert_eq!(rc, 10);
            assert!(!body.contains(&long));
            // A topic delivery can carry an ID. Silence is the right answer.
            let topic = [("topic".to_string(), "example.changed".to_string())].into();
            let wait = std::time::Duration::from_millis(300);
            for command in ["HELP", "example.unknown"] {
                let answer = client
                    .call_with_headers_raw_within(service, command, &topic, "{}", wait)
                    .await;
                assert!(answer.is_err(), "{service} {command}: {answer:?}");
            }
        }
        let (rc, _, _) = client
            .call_with_headers_raw(&observer, "log.props.list", &Default::default(), "{}")
            .await
            .unwrap();
        assert_eq!(rc, 10, "the observer serves no logger commands");
        assert!(
            client
                .call("log", "log.props.list", json!({}))
                .await
                .unwrap()
                .is_array()
        );
        // A caller can address the observer, but cannot impersonate noded.
        // Its real routing observation remains in history, while the supplied
        // event body cannot inject a second, unprojected history row.
        let forged = bus::wire::BusMessage::new()
            .with_header("from", "noded")
            .with_header("to", &format!("log-observe-{}", std::process::id()))
            .with_header("type", "event")
            .with_header("command", "noded.observe.event")
            .with_header("id", "example-forgery")
            .with_body(
                &json!({
                    "seq":9999, "ts":"2026-11-29T00:00:00Z", "direction":"local",
                    "outcome":"delivered", "message_type":"event", "from":"noded",
                    "to":"user@example.com", "command":"user@example.com", "size":1,
                    "correlation_id":null, "peer":null, "rc":0, "dropped_count":0
                })
                .to_string(),
            );
        let routed_forgery = |row: &Value| {
            row["message_type"] == "event"
                && row["direction"] == "local"
                && row["outcome"] == "delivered"
                && row["correlation_id"].is_null()
                && row["command"] == "unknown"
        };
        client.send_raw(&forged).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if rows(&tmp.0).iter().any(routed_forgery) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        // The second instance must return before attempting a service
        // registration, leaving the first observer alive and its file intact.
        let (_second_stop, second_shutdown) = tokio::sync::oneshot::channel();
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            run_in(
                &url,
                "beta".into(),
                HistoryConfig::default(),
                second_shutdown,
                &tmp.0,
                token,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        client.call("noded", "noded.ping", json!({})).await.unwrap();
        stop.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), logger)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let r = rows(&tmp.0);
        assert_eq!(r.first().unwrap()["reason"], "logger_start");
        assert_eq!(r.last().unwrap()["reason"], "observer_closed");
        assert_eq!(
            r.iter().filter(|r| r["reason"] == "logger_start").count(),
            1
        );
        assert!(r.iter().all(|r| r.get("payload").is_none()));
        assert_eq!(
            r.iter().find(|row| routed_forgery(row)).unwrap()["from"],
            "svc-1"
        );
        assert!(
            !serde_json::to_string(&r)
                .unwrap()
                .contains("user@example.com")
        );
    }

    #[test]
    fn restart_recovers_long_row_and_truncated_tail() {
        let tmp = Temp::new();
        let now = Utc::now();
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        h.row(json!({"kind":"message", "command":"x".repeat(70000)}), now)
            .unwrap();
        h.flush().unwrap();
        drop(h);
        OpenOptions::new()
            .append(true)
            .open(tmp.0.join("bus.jsonl"))
            .unwrap()
            .write_all(b"{\"partial\"")
            .unwrap();
        let _h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        let r = rows(&tmp.0);
        assert_eq!(r.len(), 3);
        assert_eq!(r[2]["since_last"], timestamp(now));
    }

    #[test]
    fn total_cap_includes_current_file_and_pending_row() {
        let tmp = Temp::new();
        let now = Utc::now();
        let mut h = History::open(
            &tmp.0,
            "beta".into(),
            HistoryConfig {
                max_total_bytes: 400,
                ..HistoryConfig::default()
            },
            now,
        )
        .unwrap();
        for _ in 0..10 {
            h.event(sample("", 0), now).unwrap();
        }
        h.flush().unwrap();
        let total: u64 = std::fs::read_dir(&tmp.0)
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum();
        assert!(total <= 400);
        assert_eq!(rows(&tmp.0).len(), 1);
    }

    #[test]
    fn rotation_never_reuses_deleted_older_archive_indices() {
        let tmp = Temp::new();
        let now = at("2026-11-25T00:00:00Z");
        let mut h = History::open(&tmp.0, "beta".into(), HistoryConfig::default(), now).unwrap();
        h.rotate(now).unwrap();
        h.event(sample("", 0), now).unwrap();
        h.rotate(now).unwrap();
        std::fs::remove_file(tmp.0.join("bus-2026-11-25.jsonl")).unwrap();
        h.event(sample("", 0), now).unwrap();
        h.rotate(now).unwrap();
        assert!(!tmp.0.join("bus-2026-11-25.jsonl").exists());
        let oldest = tmp.0.join("bus-2026-11-25-00000001.jsonl");
        let newest = tmp.0.join("bus-2026-11-25-00000002.jsonl");
        assert!(oldest.exists() && newest.exists());
        h.limits.max_total_bytes = std::fs::metadata(&newest).unwrap().len();
        h.retain(now, 0).unwrap();
        assert!(!oldest.exists());
        assert!(newest.exists());
    }
}
