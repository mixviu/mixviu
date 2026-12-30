// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Operator history, adapted from services/secret/src/history.rs at 420ec75a9.
//! Each caller projects its own operator metadata before passing it here.

use datetime::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const SEGMENT: u64 = 1 << 20;
const KEEP: u64 = 7 * SEGMENT;
pub const MAX_LIMIT: usize = 1000;

#[derive(Debug, Deserialize, Serialize)]
pub struct Row {
    pub ts_utc: String,
    pub node: String,
    pub source: String,
    pub seq: u64,
    pub kind: String,
    pub class: String,
    #[serde(rename = "ref")]
    pub reference: Value,
    pub data: Value,
}

#[derive(Default)]
pub struct Query {
    pub after_seq: u64,
    pub since_utc: Option<DateTime<Utc>>,
    pub until_utc: Option<DateTime<Utc>>,
    pub limit: Option<usize>,
}

#[derive(Serialize)]
pub struct Page {
    pub rows: Vec<Row>,
    pub next_after_seq: Option<u64>,
    pub history: &'static str,
}

pub struct History {
    dir: PathBuf,
    source: String,
    guard: Option<File>,
    segment: PathBuf,
    seq: u64,
    bytes: u64,
    day: String,
    startup: bool,
    torn: bool,
    dropped: u64,
    prune_pending: bool,
    covered_prunes: HashSet<PathBuf>,
    #[cfg(test)]
    blocked_unlink: Option<PathBuf>,
    #[cfg(test)]
    fail_first_write: bool,
}

impl History {
    /// Files are opened lazily so an unavailable disk can recover in place.
    pub fn new(dir: PathBuf, source: String) -> Self {
        Self {
            dir,
            source,
            guard: None,
            segment: PathBuf::new(),
            seq: 0,
            bytes: 0,
            day: String::new(),
            startup: true,
            torn: false,
            dropped: 0,
            prune_pending: false,
            covered_prunes: HashSet::new(),
            #[cfg(test)]
            blocked_unlink: None,
            #[cfg(test)]
            fail_first_write: false,
        }
    }

    fn recover(&mut self) -> io::Result<()> {
        directory(&self.dir, 0o700)?;
        if self.guard.is_none() {
            let guard = private(&self.dir.join(".lock"), true)?;
            guard.try_lock().map_err(io::Error::from)?;
            self.scan_tail()?;
            self.guard = Some(guard);
        }
        Ok(())
    }

    fn scan_tail(&mut self) -> io::Result<()> {
        let mut torn = false;
        for file in self.files()? {
            if self.covered_prunes.contains(&file) {
                continue;
            }
            let (rows, damaged) = self.read(&file)?;
            if rows
                .iter()
                .any(|row| row.kind == "gap" && row.data["reason"] == "torn_row")
            {
                torn = false;
            }
            torn |= damaged;
            self.seq = self
                .seq
                .max(rows.iter().map(|row| row.seq).max().unwrap_or(0));
        }
        self.torn = torn;
        Ok(())
    }

    fn files(&self) -> io::Result<Vec<PathBuf>> {
        let mut result = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                result.push(path);
            }
        }
        result.sort();
        Ok(result)
    }

    fn read(&self, path: &Path) -> io::Result<(Vec<Row>, bool)> {
        let mut reader = BufReader::new(private(path, false)?.take(SEGMENT + 1));
        let mut line = Vec::new();
        let mut rows = Vec::new();
        let mut torn = false;
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                return Ok((rows, torn));
            }
            if !line.ends_with(b"\n") {
                return Ok((rows, true));
            }
            match serde_json::from_slice::<Row>(&line) {
                Ok(row) if row.source == self.source => rows.push(row),
                _ => torn = true,
            }
        }
    }

    fn prune_plan(&self, files: Vec<PathBuf>, now: SystemTime) -> io::Result<(Vec<PathBuf>, u64)> {
        let mut total = 0;
        let mut keep_newest = true;
        let mut newest_file = true;
        let mut paths = Vec::new();
        let mut dropped = 0;
        for path in files.into_iter().rev() {
            let metadata = match path.symlink_metadata() {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                result => result?,
            };
            if !metadata.is_file() {
                continue;
            }
            let newest = std::mem::take(&mut newest_file);
            if self.covered_prunes.contains(&path) {
                continue;
            }
            if metadata.len() == 0 {
                if !newest {
                    paths.push(path);
                }
                continue;
            }
            let age = now.duration_since(metadata.modified()?).unwrap_or_default();
            // Keep one sequence anchor until the new segment is durable.
            if !keep_newest
                && (age > Duration::from_secs(30 * 86_400) || total + metadata.len() > KEEP)
            {
                let (rows, _) = self.read(&path)?;
                dropped += rows.len() as u64;
                paths.push(path);
            } else {
                total += metadata.len();
                if keep_newest {
                    // An earlier failed first write can leave a segment with no valid row.
                    keep_newest = self.read(&path)?.0.is_empty();
                }
            }
        }
        Ok((paths, dropped))
    }

    fn retry_prunes(&mut self) {
        let before = self.covered_prunes.len();
        self.covered_prunes.retain(|path| {
            #[cfg(test)]
            if self.blocked_unlink.as_ref() == Some(path) {
                return true;
            }
            fs::remove_file(path).is_err_and(|error| error.kind() != io::ErrorKind::NotFound)
        });
        if self.covered_prunes.len() < before {
            // The gap is already durable. A crash before directory sync can
            // bring an unlinked name back, and the next run may count it again.
            let _ = sync_parent(&self.segment);
        }
    }

    fn rotate(&mut self, day: &str) {
        self.segment = self.dir.join(format!(
            "{:020}-{}-{}.jsonl",
            self.seq + 1,
            day,
            uuid::Uuid::new_v4()
        ));
        self.day = day.into();
        self.bytes = 0;
    }

    pub fn append(
        &mut self,
        node: &str,
        kind: &str,
        reference: Value,
        data: Value,
    ) -> io::Result<u64> {
        self.append_at(node, kind, reference, data, SystemTime::now())
    }

    fn append_at(
        &mut self,
        node: &str,
        kind: &str,
        reference: Value,
        data: Value,
        now: SystemTime,
    ) -> io::Result<u64> {
        let result = self.try_append(node, kind, reference, data, now);
        if result.is_err() {
            self.dropped = self.dropped.saturating_add(1);
            // Never append to a potentially torn segment.
            self.day.clear();
        }
        result
    }

    fn try_append(
        &mut self,
        node: &str,
        kind: &str,
        reference: Value,
        data: Value,
        now: SystemTime,
    ) -> io::Result<u64> {
        self.recover()?;
        self.retry_prunes();
        let ts = DateTime::<Utc>::from(now).to_rfc3339_opts(SecondsFormat::Millis, true);
        let day = &ts[..10];
        let mut prune = None;
        if self.day != day || self.bytes + data.to_string().len() as u64 + 2048 > SEGMENT {
            self.scan_tail()?;
            let plan = self.prune_plan(self.files()?, now)?;
            self.prune_pending = !plan.0.is_empty();
            prune = Some(plan);
            self.rotate(day);
        }
        if self.torn {
            self.gap(node, "torn_row", None, &ts)?;
            self.torn = false;
        }
        if let Some((paths, dropped)) = prune
            && !paths.is_empty()
        {
            self.gap(node, "prune", Some(dropped), &ts)?;
            self.prune_pending = false;
            self.covered_prunes.extend(paths);
            self.retry_prunes();
        }
        if self.dropped != 0 {
            self.gap(node, "write_failure", Some(self.dropped), &ts)?;
            self.dropped = 0;
        }
        if self.startup {
            self.gap(node, "startup", None, &ts)?;
            self.startup = false;
        }
        self.write(node, kind, reference, data, &ts)
    }

    fn gap(&mut self, node: &str, reason: &str, dropped: Option<u64>, ts: &str) -> io::Result<u64> {
        self.write(
            node,
            "gap",
            Value::Null,
            json!({
                "site_id": null, "op_id": null, "bytes": null, "code": "HISTORY_DEGRADED",
                "reason": reason, "dropped": dropped,
            }),
            ts,
        )
    }

    fn write(
        &mut self,
        node: &str,
        kind: &str,
        reference: Value,
        data: Value,
        ts: &str,
    ) -> io::Result<u64> {
        let seq = self.seq + 1;
        let mut line = serde_json::to_vec(&json!({
            "ts_utc":ts,"node":node,"source":self.source,"seq":seq,"class":"operator",
            "kind":kind,"ref":reference,"data":data,
        }))?;
        line.push(b'\n');
        if self.bytes + line.len() as u64 > SEGMENT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "operator row exceeds segment budget",
            ));
        }
        let first = self.bytes == 0;
        let mut file = if first {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&self.segment)?
        } else {
            let mut file = private(&self.segment, true)?;
            io::Seek::seek(&mut file, io::SeekFrom::End(0))?;
            file
        };
        let result: io::Result<()> = (|| {
            #[cfg(test)]
            if first && self.fail_first_write {
                return Err(io::Error::from_raw_os_error(libc::ENOSPC));
            }
            file.write_all(&line)?;
            file.sync_data()?;
            if first {
                sync_parent(&self.segment)?;
            }
            Ok(())
        })();
        if result.is_err() && first {
            drop(file);
            fs::remove_file(&self.segment)?;
        }
        result?;
        self.seq = seq;
        self.bytes += line.len() as u64;
        Ok(seq)
    }

    pub fn query(&mut self, query: Query) -> io::Result<Page> {
        self.recover()?;
        self.scan_tail()?;
        let limit = query.limit.unwrap_or(100);
        if !(1..=MAX_LIMIT).contains(&limit)
            || matches!((query.since_utc, query.until_utc), (Some(a), Some(b)) if a > b)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut rows = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        'segments: for path in self.files()? {
            if self.covered_prunes.contains(&path) {
                continue;
            }
            for row in self.read(&path)?.0 {
                let ts = DateTime::parse_from_rfc3339(&row.ts_utc)
                    .map_err(|_| io::ErrorKind::InvalidData)?
                    .with_timezone(&Utc);
                if row.seq <= query.after_seq
                    || query.since_utc.is_some_and(|since| ts < since)
                    || query.until_utc.is_some_and(|until| ts > until)
                {
                    continue;
                }
                bytes += serde_json::to_vec(&row)?.len() as u64;
                if rows.len() >= limit || (!rows.is_empty() && bytes > SEGMENT) {
                    more = true;
                    break 'segments;
                }
                rows.push(row);
            }
        }
        let next_after_seq = more.then(|| rows.last().map(|row| row.seq)).flatten();
        rows.sort_by(|a, b| (&a.ts_utc, &a.node, a.seq).cmp(&(&b.ts_utc, &b.node, b.seq)));
        Ok(Page {
            rows,
            next_after_seq,
            history: if self.dropped != 0 || self.torn || self.prune_pending {
                "degraded"
            } else {
                "ok"
            },
        })
    }
}

// The private-file subset of services/secret/src/disk.rs. The caller owns the
// parent directory. Mode, owner and link checks apply to every opened file.
fn uid() -> u32 {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    unsafe { libc::geteuid() }
}

fn create_directory(path: &Path, mode: u32) -> io::Result<()> {
    match fs::DirBuilder::new().mode(mode).create(path) {
        Ok(()) => {
            // The caller owns this directory's parent.
            fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
            sync_parent(path)?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

fn directory(path: &Path, mode: u32) -> io::Result<()> {
    create_directory(path, mode)?;
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir() || metadata.uid() != uid() || metadata.mode() & 0o7777 != mode {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn create_parents(path: &Path) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(io::ErrorKind::NotADirectory.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            create_parents(parent)?;
            create_directory(path, 0o755)
        }
        Err(error) => Err(error),
    }
}

fn private(path: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != uid()
        || metadata.mode() & 0o7777 != 0o600
        || metadata.nlink() != 1
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

/// Check SQLite's database and any existing journal files under a private
/// directory owned by the caller. Create the database exclusively if needed.
pub fn prepare_sqlite(path: &Path) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let base = parent.parent().ok_or(io::ErrorKind::InvalidInput)?;
    create_parents(base.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    directory(base, 0o755)?;
    directory(parent, 0o700)?;
    sqlite_journals(path)?;
    match private(path, false) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            sync_parent(path)
        }
        Err(error) => Err(error),
    }
}

/// Check the open's result, including sidecars first created by SQLite.
pub fn check_sqlite(path: &Path) -> io::Result<()> {
    directory(path.parent().ok_or(io::ErrorKind::InvalidInput)?, 0o700)?;
    private(path, false)?;
    sqlite_journals(path)
}

fn sqlite_journals(path: &Path) -> io::Result<()> {
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match private(Path::new(&name), false) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn sync_parent(path: &Path) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    File::open(parent)?.sync_all()
}

#[cfg(test)]
mod tests;
