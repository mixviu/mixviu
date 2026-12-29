// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Operator metadata only. Callers supply a closed verb and outcome, never a request body.
use crate::{Error, Result, disk};
use datetime::{SecondsFormat, Utc};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
    time::{Duration, SystemTime},
};
const SEGMENT: u64 = 1 << 20;
const KEEP: u64 = 7 * SEGMENT;
pub(crate) const MAX_LIMIT: u64 = 1000;
pub struct History {
    dir: PathBuf,
    name: String,
    line: u64,
    seq: u64,
    bytes: u64,
    day: String,
    gap: bool,
    degraded: bool,
}
impl History {
    pub fn new(dir: PathBuf) -> Self {
        let mut h = Self {
            dir,
            name: String::new(),
            line: 0,
            seq: 0,
            bytes: 0,
            day: String::new(),
            gap: false,
            degraded: false,
        };
        h.append("local", "gap", json!({"reason":"startup"}));
        h
    }
    pub fn status(&self) -> &'static str {
        if self.degraded { "degraded" } else { "ok" }
    }
    pub fn lifecycle(&mut self, verb: &'static str, outcome: &'static str) {
        self.append(
            "local",
            "operation",
            json!({"verb":verb,"outcome":outcome,"ids":[],"principal":null}),
        )
    }
    fn files(&self) -> Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "jsonl") {
                files.push(path)
            }
        }
        files.sort();
        Ok(files)
    }
    fn prune(&mut self, files: Vec<PathBuf>) -> Result<()> {
        let mut total = 0;
        for path in files.into_iter().rev() {
            let meta = match path.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                result => result?,
            };
            if !meta.is_file() {
                continue;
            }
            let age = SystemTime::now()
                .duration_since(meta.modified()?)
                .unwrap_or_default();
            if age > Duration::from_secs(30 * 86400) || total + meta.len() > KEEP {
                if let Err(e) = fs::remove_file(path) {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        continue;
                    }
                    return Err(e.into());
                }
                self.gap = true;
            } else {
                total += meta.len()
            }
        }
        Ok(())
    }
    fn rotate(&mut self, day: &str) -> Result<()> {
        self.prune(self.files()?)?;
        self.day = day.to_owned();
        self.name = format!(
            "{}-{}-{}.jsonl",
            day,
            Utc::now().timestamp_millis(),
            hex::encode(crate::crypto::random::<8>()?)
        );
        self.bytes = 0;
        self.line = 0;
        Ok(())
    }
    pub fn append(&mut self, node: &str, kind: &str, data: Value) {
        self.degraded = self.try_append(node, kind, data).is_err();
        if self.degraded {
            // Never append a recovery record to a possibly torn row.
            self.day.clear();
        }
    }
    fn try_append(&mut self, node: &str, kind: &str, data: Value) -> Result<()> {
        disk::directory(&self.dir)?;
        let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        if self.day != ts[..10] || self.bytes + data.to_string().len() as u64 + 2048 > SEGMENT {
            self.rotate(&ts[..10])?;
        }
        if self.gap {
            self.write(node, "gap", json!({"reason":"prune"}), &ts)?;
            self.gap = false;
        }
        if self.degraded {
            self.write(node, "gap", json!({"reason":"write_failure"}), &ts)?;
        }
        self.write(node, kind, data, &ts)
    }
    fn write(&mut self, node: &str, kind: &str, data: Value, ts: &str) -> Result<()> {
        let mut row = json!({"ts_utc":ts,"node":node,"source":"secret","seq":self.seq+1,
            "class":"operator","kind":kind,"ref":{"file":self.name,"line":self.line+1},"data":data})
        .to_string();
        row.push('\n');
        let mut f = disk::private(&self.dir.join(&self.name), true)?;
        use std::io::Seek;
        f.seek(std::io::SeekFrom::End(0))?;
        f.write_all(row.as_bytes())?;
        self.seq += 1;
        self.line += 1;
        self.bytes += row.len() as u64;
        Ok(())
    }
    pub fn query(&self, b: &Value) -> Result<Value> {
        disk::directory(&self.dir)?;
        let mut rows = Vec::new();
        let limit = b["limit"].as_u64().unwrap_or(100).min(MAX_LIMIT) as usize;
        let mut size = 0;
        'files: for path in self.files()?.into_iter().rev() {
            let mut text = String::new();
            disk::private(&path, false)?
                .take(SEGMENT)
                .read_to_string(&mut text)?;
            for line in text.lines().rev() {
                if rows.len() >= limit || size + line.len() > SEGMENT as usize {
                    break 'files;
                }
                let Ok(row) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let ts = row["ts_utc"].as_str().ok_or(Error::Invalid)?;
                if b["since"].as_str().is_some_and(|s| ts < s)
                    || b["until"].as_str().is_some_and(|s| ts > s)
                {
                    continue;
                }
                size += line.len();
                rows.push(row);
            }
        }
        rows.reverse();
        Ok(json!({"rows":rows}))
    }
}

#[test]
fn vanished_segment_does_not_interrupt_pruning() {
    let temp = tempfile::tempdir().unwrap();
    let mut h = History::new(temp.path().join("history"));
    let old = h.dir.join("a.jsonl");
    let gone = h.dir.join("z.jsonl");
    disk::private(&old, true)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    disk::private(&gone, true).unwrap();
    let files = h.files().unwrap();
    fs::remove_file(gone).unwrap();
    h.prune(files).unwrap();
    assert!(h.gap && !old.exists());
}
