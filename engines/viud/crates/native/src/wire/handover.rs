// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Synchronous, best-effort crash evidence. Pause defers all trail I/O until
//! display and input have stopped; every other start is durable before work.
use kms::scanout::surface::output::FrameUserData;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    io::{self, Write},
    path::PathBuf,
    time::Instant,
};

const LIMIT: u64 = 1024 * 1024;
thread_local! {
    static TRAIL: RefCell<Option<Trail>> = const { RefCell::new(None) };
    static ACTIVATED: RefCell<Option<Instant>> = const { RefCell::new(None) };
}

struct Trail {
    path: PathBuf,
    socket: String,
    file: Option<File>,
    disabled: bool,
    warnings: usize,
    warned_oversize: bool,
    seq: u64,
    pending: Option<Vec<Value>>,
}
impl Trail {
    fn new(path: PathBuf, socket: String) -> Self {
        Self {
            path,
            socket,
            file: None,
            disabled: false,
            warnings: 0,
            warned_oversize: false,
            seq: 0,
            pending: None,
        }
    }
    fn write(&mut self, mut row: Value) {
        self.seq += 1;
        row["seq"] = json!(self.seq);
        row["socket"] = json!(self.socket);
        if let Some(pending) = &mut self.pending {
            pending.push(row);
            return;
        }
        self.persist(&row);
    }
    fn persist(&mut self, row: &Value) {
        if self.disabled {
            return;
        }
        if let Err(e) = self.append(row) {
            self.disabled = true;
            self.file = None;
            self.warnings += 1;
            warn!("handover trail disabled: {e}");
        }
    }
    fn append(&mut self, row: &Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(row)?;
        bytes.push(b'\n');
        if bytes.len() as u64 > LIMIT {
            if !self.warned_oversize {
                warn!("handover trail skipped an oversized row");
                self.warned_oversize = true;
            }
            return Ok(());
        }
        if self.file.is_none() {
            std::fs::create_dir_all(self.path.parent().unwrap())?;
            self.file = Some(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)?,
            );
            // Make a new directory entry durable as well as its contents.
            File::open(self.path.parent().unwrap())?.sync_all()?;
        }
        let file = self.file.as_ref().unwrap();
        let len = file.metadata()?.len();
        if len > LIMIT {
            // Keep any previous rotation instead of replacing it with an
            // over-cap file left by an earlier writer.
            file.set_len(0)?;
        } else if len + bytes.len() as u64 > LIMIT {
            self.file.take();
            std::fs::rename(&self.path, self.path.with_extension("jsonl.1"))?;
            self.file = Some(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)?,
            );
            File::open(self.path.parent().unwrap())?.sync_all()?;
        }
        let file = self.file.as_mut().unwrap();
        file.write_all(&bytes)?;
        file.sync_data()
    }
    fn flush_pause(&mut self) {
        for row in self.pending.take().unwrap_or_default() {
            self.persist(&row);
        }
    }
}

pub fn init(socket: &str) {
    // A socket basename cannot contain a slash. Encode unexpected bytes rather
    // than permitting a path component to escape the state directory.
    let name: String = socket
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02x}")
            }
        })
        .collect();
    TRAIL.with_borrow_mut(|t| {
        *t = Some(Trail::new(
            slots::persist::path::base::state_dir().join(format!("handover-{name}.jsonl")),
            socket.into(),
        ))
    });
}

fn timestamp() -> (String, u64) {
    // Both clock_gettime calls and gmtime_r write only into valid stack storage.
    unsafe {
        let mut wall: libc::timespec = std::mem::zeroed();
        let mut boot: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_REALTIME, &mut wall);
        libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut boot);
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&wall.tv_sec, &mut tm);
        (
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
                tm.tm_year + 1900,
                tm.tm_mon + 1,
                tm.tm_mday,
                tm.tm_hour,
                tm.tm_min,
                tm.tm_sec,
                wall.tv_nsec / 1_000_000
            ),
            boot.tv_sec as u64 * 1_000_000_000 + boot.tv_nsec as u64,
        )
    }
}
pub fn row(event: &str, connector: Option<u32>, crtc: Option<u32>, mode: Option<String>) -> Value {
    let (ts, boot) = timestamp();
    json!({"ts":ts,"ts_utc":ts,"boot_ns":boot,"pid":std::process::id(),"source":"comp","node":null,"kind":"handover","class":"operator","ref":null,"data":{},"event":event,"phase":"point","connector":connector,"crtc":crtc,"mode":mode})
}
pub fn pipe(event: &str, p: &crate::context::render::OutputPipe) -> Value {
    row(
        event,
        Some(p.connector.into()),
        Some(p.crtc.into()),
        Some(format!(
            "{}x{}@{:.3}",
            p.mode.size.w,
            p.mode.size.h,
            p.mode.refresh as f64 / 1000.0
        )),
    )
}
pub fn emit(row: Value) {
    TRAIL.with_borrow_mut(|t| {
        if let Some(t) = t {
            t.write(row);
        }
    });
}
pub fn point(event: &str) {
    emit(row(event, None, None, None));
}

/// Run time-critical pause work without any trail filesystem operations.
pub fn pause<R>(work: impl FnOnce() -> R) -> R {
    TRAIL.with_borrow_mut(|t| {
        if let Some(t) = t {
            t.pending = Some(Vec::new());
        }
    });
    point("PauseSession");
    let result = work();
    TRAIL.with_borrow_mut(|t| {
        if let Some(t) = t {
            t.flush_pause();
        }
    });
    result
}
/// All start rows are synced before the device-wide commit closure is called.
pub fn run<T>(rows: Vec<Value>, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let start = Instant::now();
    for row in &rows {
        let mut row = row.clone();
        row["phase"] = json!("start");
        emit(row);
    }
    let result = work();
    for row in rows {
        record_result(row, start, "end", result.as_ref().err().map(String::as_str));
    }
    result
}

fn restamp(row: &mut Value) {
    let (ts, boot) = timestamp();
    row["ts"] = json!(ts);
    row["ts_utc"] = row["ts"].clone();
    row["boot_ns"] = json!(boot);
}

fn record_result(mut row: Value, start: Instant, phase: &str, error: Option<&str>) {
    restamp(&mut row);
    row["phase"] = json!(phase);
    row["ok"] = json!(error.is_none());
    row["error"] = json!(error.unwrap_or_default());
    row["elapsed_ms"] = json!(start.elapsed().as_secs_f64() * 1000.0);
    emit(row);
}

/// One outstanding modeset per pipe, following its retries even if the
/// surface no longer reports commit_pending. Ordinary flips never build rows.
#[derive(Default)]
pub struct Submission(Option<Attempt>);

struct Attempt {
    row: Value,
    started: Instant,
    queued: bool,
    deferred_error: Option<String>,
    retry_count: u64,
    last_ts: Value,
}

impl Attempt {
    fn record(&self, phase: &str, error: Option<&str>) {
        record_result(self.row.clone(), self.started, phase, error);
    }

    fn finish(mut self, error: Option<&str>) {
        self.row["retry_count"] = json!(self.retry_count);
        self.row["first_ts"] = self.row["ts"].clone();
        self.row["last_ts"] = self.last_ts;
        record_result(self.row, self.started, "end", error);
    }
}

impl Submission {
    pub fn cancel(&mut self, reason: &str) {
        if let Some(attempt) = self.0.take() {
            attempt.finish(Some(reason));
        }
    }

    pub fn submit(
        &mut self,
        row: Option<Value>,
        work: impl FnOnce(Option<u64>) -> kms::scanout::flip::queue::QueueOutcome,
    ) -> kms::scanout::flip::queue::QueueOutcome {
        use kms::scanout::flip::queue::QueueOutcome;
        if self.0.as_ref().is_some_and(|a| a.queued) {
            if row.is_none() {
                return work(None);
            }
            self.cancel("superseded before flip completion");
        }
        let modeset = row.is_some();
        if let Some(attempt) = &mut self.0 {
            attempt.retry_count += 1;
            attempt.last_ts = Value::String(timestamp().0);
        } else {
            let Some(mut row) = row else {
                return work(None);
            };
            row["submission_ns"] = row["boot_ns"].clone();
            row["commit_pending"] = json!(modeset);
            row["phase"] = json!("start");
            let started = Instant::now();
            emit(row.clone());
            self.0 = Some(Attempt {
                last_ts: row["ts"].clone(),
                row,
                started,
                queued: false,
                deferred_error: None,
                retry_count: 0,
            });
        }
        let attempt = self.0.as_mut().unwrap();
        let pending_changed = attempt.row["commit_pending"] != modeset;
        if pending_changed {
            attempt.row["commit_pending"] = json!(modeset);
        }
        let outcome = work(attempt.row["submission_ns"].as_u64());
        match &outcome {
            QueueOutcome::Queued => {
                attempt.queued = true;
                attempt.record("queued", None);
            }
            QueueOutcome::DeferredToWatchdog(e) => {
                if pending_changed || attempt.deferred_error.as_deref() != Some(e.as_str()) {
                    attempt.record("deferred", Some(e));
                    attempt.deferred_error = Some(e.clone());
                }
            }
            QueueOutcome::Failed(e) => self.cancel(e),
        }
        outcome
    }

    /// Only a queued frame can complete. A stray vblank while waiting for
    /// the watchdog to retry a rejected queue is unrelated.
    pub fn complete(&mut self, result: &Result<Option<FrameUserData>, String>, rescued: bool) {
        if !self.0.as_ref().is_some_and(|a| a.queued) {
            return;
        }
        let attempt = self.0.as_mut().unwrap();
        // Smithay can submit the queued frame while returning the PREVIOUS
        // frame's user data. Its success here proves submission, not display.
        if let Ok(Some(frame)) = result
            && frame.submission_ns != attempt.row["submission_ns"].as_u64()
        {
            attempt.record("submitted", None);
            return;
        }
        let mut attempt = self.0.take().unwrap();
        attempt.row["completion"] = json!(if rescued { "idle_rescue" } else { "vblank" });
        let error = match result {
            Err(e) => Some(e.as_str()),
            Ok(None) => Some("frame_submitted returned no frame"),
            Ok(Some(_)) if rescued => Some("lost flip event, retired by idle watchdog"),
            Ok(Some(_)) => None,
        };
        attempt.finish(error);
    }
}

pub fn activated() {
    ACTIVATED.with_borrow_mut(|t| *t = Some(Instant::now()));
    point("ActivateSession");
}
pub fn first_vblank() {
    ACTIVATED.with_borrow_mut(|t| {
        if let Some(t) = t.take() {
            let mut r = row("FirstVblank", None, None, None);
            r["since_activate_ms"] = json!(t.elapsed().as_secs_f64() * 1000.0);
            emit(r);
        }
    });
}

#[cfg(test)]
mod tests;
