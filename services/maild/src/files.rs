// SPDX-License-Identifier: MIT OR Apache-2.0

//! Files in chats. blobd keeps the bytes; maild decides who may have them.
//!
//! maild and blobd cannot commit together, so every pin is taken in the same
//! order: note it here as held, pin it in blobd, then file what needs it. It
//! is given back the other way round. A stop at any point leaves at most a
//! held pin that nothing needs, and [`Files::release`] finds those.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use mds::{Mds, SetId, SqliteCasMds};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock, mpsc};

use crate::bus::subscribe_granter::SharedBrokerHandle;
use crate::mailstore::files as table;

pub(crate) mod http;
mod open;
mod send;
mod upload;
pub(crate) use send::Named;

/// The most files that one line can have.
pub(crate) const MAX: usize = 10;

/// Only this node's callers may name an owner with this prefix, and blobd
/// gives no other node a file that such an owner pins.
const OWNER_PREFIX: &str = "file:";
const CALL_WAIT: Duration = Duration::from_secs(10);
/// The session asks too, and must not wait long for a blobd that is away.
const OFFER_WAIT: Duration = Duration::from_secs(3);
const GC_WAIT: Duration = Duration::from_secs(300);
/// Added to a call's wait before its pin is judged, for a blobd that is
/// still working on a call nobody waits for any more.
const LATE_CALL: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_secs(60);
const BUSY_RETRY: Duration = Duration::from_secs(2);
/// How many looks are taken in before the accounts that are due get theirs.
const LOOKS: usize = 256;
/// blobd keeps an unpinned blob for a minute after it was last put.
const GC_GRACE: Duration = Duration::from_secs(61);

pub(crate) fn owner(chat_key: &str) -> String {
    format!("{OWNER_PREFIX}{chat_key}")
}

pub(crate) fn blob_id(hash: &str) -> String {
    format!("b3:{hash}")
}

fn millis(duration: Duration) -> i64 {
    duration.as_millis() as i64
}

#[derive(Debug)]
pub(crate) enum CallError {
    /// blobd answered no, in words meant for an operator.
    Refused(String),
    /// No answer. The call may still take effect.
    Failed(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Refused(text) | Self::Failed(text)) = self;
        f.write_str(text)
    }
}

pub(crate) type Answer<'a> = Pin<Box<dyn Future<Output = Result<Value, CallError>> + Send + 'a>>;

/// This node's blobd. The Bus in service, a stand-in in tests.
pub(crate) trait Blobd: Send + Sync {
    fn call<'a>(&'a self, command: &'a str, args: Value, wait: Duration) -> Answer<'a>;
}

impl Blobd for SharedBrokerHandle {
    fn call<'a>(&'a self, command: &'a str, args: Value, wait: Duration) -> Answer<'a> {
        Box::pin(async move {
            let connection = self
                .load_full()
                .ok_or_else(|| CallError::Failed("the Bus is not connected".into()))?;
            let (rc, body, error) = connection
                .client()
                .call_with_headers_raw_within(
                    "blobd",
                    command,
                    &BTreeMap::new(),
                    &args.to_string(),
                    wait,
                )
                .await
                .map_err(|err| CallError::Failed(format!("{command}: {err}")))?;
            let answer = serde_json::from_str::<Value>(&body);
            match answer {
                Ok(value) if rc == 0 => Ok(value),
                // blobd's own refusals have a JSON body. The Bus answers
                // for a blobd that isn't there with a header alone.
                Ok(value) if value["error"].is_string() => {
                    Err(CallError::Refused(value["error"].as_str().unwrap().into()))
                }
                _ => Err(CallError::Failed(format!(
                    "{command}: rc {rc} {}",
                    error.unwrap_or_default()
                ))),
            }
        })
    }
}

#[derive(Debug)]
pub(crate) enum FileError {
    /// Files are off, or blobd doesn't answer.
    Unavailable,
    /// The account's own share is used up.
    Share,
    /// The server has too little room.
    Space,
    /// Fewer or more bytes came than the upload said.
    Incomplete,
    /// The bytes took longer than an upload of this length may.
    Slow,
    /// The account has as many uploads in progress as it may.
    Busy,
    /// blobd says that it doesn't have the bytes.
    Gone,
    Other(anyhow::Error),
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => f.write_str("Files are unavailable just now. Try again later."),
            Self::Share => f.write_str("There isn't enough room left in your share for files."),
            Self::Space => f.write_str("The server doesn't have enough free space for this file."),
            Self::Incomplete => f.write_str("The upload did not arrive whole. Send it again."),
            Self::Slow => {
                f.write_str("The upload took too long. Send it again over a faster connection.")
            }
            Self::Busy => write!(
                f,
                "You already have {} uploads in progress. Wait until one of them has finished.",
                upload::MAX_AT_ONCE
            ),
            Self::Gone => f.write_str("This file is no longer available."),
            Self::Other(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for FileError {}

impl From<anyhow::Error> for FileError {
    fn from(err: anyhow::Error) -> Self {
        Self::Other(err)
    }
}

enum Look {
    One(SetId),
    All,
}

/// What the accounts database says about the owner of some pins.
enum Standing {
    Here,
    /// Recorded when the account was deleted.
    Removed,
    /// Neither, so this may be a new, old or wrong database.
    Missing,
}

pub(crate) struct Files {
    /// While off, pins from before are still given back.
    on: AtomicBool,
    mds: Arc<SqliteCasMds>,
    db: Arc<Mutex<Connection>>,
    blobd: Arc<dyn Blobd>,
    /// Each account's lane, for as long as someone has it. It is shared while
    /// pins are being taken, and alone while they are given back.
    lanes: Mutex<HashMap<SetId, Weak<RwLock<()>>>>,
    /// The downloads in progress, by account and hash.
    readers: Mutex<HashMap<(SetId, String), open::Readers>>,
    looks: mpsc::UnboundedSender<Look>,
    /// Where uploads land first, on blobd's file system.
    stage: PathBuf,
    arriving: Mutex<upload::Arriving>,
    #[cfg(test)]
    pub(crate) testing: tests::Testing,
}

/// Runs the release checks. It waits for a commit that removed a line, or
/// for the next expiry, and never polls.
pub(crate) struct Worker {
    files: Arc<Files>,
    looks: mpsc::UnboundedReceiver<Look>,
}

/// Pins being taken for one account. Dropping it lets the release check run,
/// which gives back whatever ended up unneeded.
pub(crate) struct Taken {
    files: Arc<Files>,
    set: SetId,
    owner: String,
    /// The name of its rows in the account's table of holds.
    holder: String,
    /// A call to blobd got no answer, and may still take effect.
    unknown: bool,
    lane: Option<OwnedRwLockReadGuard<()>>,
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.lane.take();
        self.files.look(self.set);
    }
}

impl Files {
    pub(crate) fn new(
        mds: Arc<SqliteCasMds>,
        db: Arc<Mutex<Connection>>,
        blobd: Arc<dyn Blobd>,
        stage: PathBuf,
    ) -> (Arc<Self>, Worker) {
        let (sender, looks) = mpsc::unbounded_channel();
        let files = Arc::new(Self {
            on: AtomicBool::new(true),
            mds,
            db,
            blobd,
            lanes: Mutex::default(),
            readers: Mutex::default(),
            looks: sender,
            stage,
            arriving: Mutex::default(),
            #[cfg(test)]
            testing: Default::default(),
        });
        let worker = Worker {
            files: files.clone(),
            looks,
        };
        (files, worker)
    }

    pub(crate) fn switch_off(&self) {
        self.on.store(false, Ordering::Relaxed);
    }

    pub(crate) fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    async fn sets(self: &Arc<Self>) -> anyhow::Result<Vec<SetId>> {
        self.blocking(|files| {
            files.slow("list_sets");
            Ok(files.mds.list_sets()?)
        })
        .await
    }

    /// Whether any account still has a pin, from before files were turned off.
    pub(crate) async fn any_pins(self: &Arc<Self>) -> bool {
        let found = self.blocking(|files| {
            for set in files.mds.list_sets()? {
                match table::owners(&files.mds, &set) {
                    Ok(owners) if owners.is_empty() => {}
                    Ok(_) => return Ok(true),
                    Err(err) => tracing::error!(%err, set = %set.0, "file pins could not be read"),
                }
            }
            Ok(false)
        });
        found.await.unwrap_or_else(|err| {
            tracing::error!(%err, "file pins could not be listed");
            false
        })
    }

    pub(crate) fn now(&self) -> i64 {
        let now = datetime::Utc::now().timestamp_millis();
        #[cfg(test)]
        let now = now + self.testing.later();
        now
    }

    /// Tests stop here, as a crash would.
    fn point(&self, _name: &str) {
        #[cfg(test)]
        self.testing.point(_name);
    }

    /// Something that may wait for a disk or a lock. Tests note its thread.
    fn slow(&self, _name: &'static str) {
        #[cfg(test)]
        self.testing.slow(_name);
    }

    /// Check one account's pins soon.
    pub(crate) fn look(&self, set: SetId) {
        let _ = self.looks.send(Look::One(set));
    }

    pub(crate) fn look_everywhere(&self) {
        let _ = self.looks.send(Look::All);
    }

    fn lane(&self, set: &SetId) -> Arc<RwLock<()>> {
        let mut lanes = self.lanes.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(lane) = lanes.get(set).and_then(Weak::upgrade) {
            return lane;
        }
        lanes.retain(|_, lane| lane.strong_count() > 0);
        let lane = Arc::default();
        lanes.insert(*set, Arc::downgrade(&lane));
        lane
    }

    async fn blocking<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&Self) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let files = self.clone();
        tokio::task::spawn_blocking(move || work(&files)).await?
    }

    /// Note that `owner` is about to pin these. `lane` is this account's, and
    /// `wait` is the longest that the calls to blobd will take.
    async fn hold(
        self: &Arc<Self>,
        lane: OwnedRwLockReadGuard<()>,
        set: SetId,
        owner: String,
        hashes: Vec<String>,
        wait: Duration,
    ) -> Result<Taken, FileError> {
        let taken = Taken {
            files: self.clone(),
            set,
            owner,
            holder: uuid::Uuid::new_v4().to_string(),
            unknown: false,
            lane: Some(lane),
        };
        let (owner, holder) = (taken.owner.clone(), taken.holder.clone());
        self.blocking(move |files| {
            let until = files.now() + millis(wait + LATE_CALL);
            Ok(table::hold(
                &files.mds, &set, &owner, &holder, &hashes, until,
            )?)
        })
        .await?;
        self.point("held");
        Ok(taken)
    }

    /// Whether `size` more bytes fit in the owner's share and in the store.
    async fn room(&self, owner: &str, size: u64) -> Result<(), FileError> {
        let answer = self
            .blobd
            .call("blob.quota", json!({"owner": owner}), CALL_WAIT)
            .await
            .map_err(|err| {
                tracing::warn!(%err, "blobd gave no quota");
                FileError::Unavailable
            })?;
        let left = |row: &Value| {
            let field = |name: &str| row[name].as_u64().ok_or(FileError::Unavailable);
            Ok::<_, FileError>(
                field("limit")?
                    .saturating_sub(field("used")?)
                    .saturating_sub(field("reserved")?),
            )
        };
        if size > left(&answer["owners"][owner])? {
            return Err(FileError::Share);
        }
        if size > left(&answer["total"])? {
            return Err(FileError::Space);
        }
        Ok(())
    }

    /// Whether blobd has the bytes and `owner` pins them.
    async fn pinned(&self, owner: &str, hash: &str) -> bool {
        self.blobd
            .call("blob.stat", json!({"blob": blob_id(hash)}), CALL_WAIT)
            .await
            .is_ok_and(|stat| {
                stat["present"] == true
                    && stat["pins"]
                        .as_array()
                        .is_some_and(|pins| pins.iter().any(|pin| pin == owner))
            })
    }

    /// Give back the pins that nothing in this account needs. Returns
    /// whether any row went, and when to look again.
    pub(crate) async fn release(self: &Arc<Self>, set: SetId) -> (bool, Option<i64>) {
        let Ok(lane) = self.lane(&set).try_write_owned() else {
            return (false, Some(self.now() + millis(BUSY_RETRY)));
        };
        self.give_back(set, lane).await
    }

    async fn give_back(
        self: &Arc<Self>,
        set: SetId,
        _lane: OwnedRwLockWriteGuard<()>,
    ) -> (bool, Option<i64>) {
        let later = |wait| Some(self.now() + millis(wait));
        let check = self.blocking(move |files| files.check(set)).await;
        let check = match check {
            Ok(check) => check,
            Err(err) => {
                tracing::warn!(%err, "file pins could not be checked");
                return (false, later(RETRY));
            }
        };
        let mut next = check.next;
        let mut forgot = false;
        for (hash, owner) in check.unneeded {
            // The last of its downloads has this account looked at again.
            if self.is_read(set, &hash) {
                continue;
            }
            let args = json!({"blob": blob_id(&hash), "owner": owner});
            let result = match self.blobd.call("blob.unpin", args, CALL_WAIT).await {
                // blobd may have dropped the pin before now, when its answer
                // was lost or maild stopped. The bytes still wait for a sweep.
                Ok(_) => {
                    self.point("unpinned");
                    let forget =
                        self.blocking(move |files| Ok(table::forget_pin(&files.mds, &set, &hash)?));
                    forget.await.map(|()| forgot = true)
                }
                Err(err) => Err(anyhow::anyhow!("{err}")),
            };
            if let Err(err) = result {
                tracing::warn!(%err, "a file pin could not be given back; trying again later");
                next = next.into_iter().chain(later(RETRY)).min();
                break;
            }
        }
        (forgot, next)
    }

    /// What this account's pins are still for. Everything stays as it is when
    /// the accounts database doesn't know one of their owners.
    fn check(&self, set: SetId) -> anyhow::Result<table::Check> {
        let owners = table::owners(&self.mds, &set)?;
        if owners.is_empty() {
            return Ok(table::Check::default());
        }
        let mut removed = true;
        for owner in owners {
            match self.standing(&owner)? {
                Standing::Here => removed = false,
                Standing::Removed => {}
                Standing::Missing => {
                    tracing::warn!(
                        set = %set.0,
                        "an account with files is not in the accounts database, and was not \
                         removed from it; its files stay. Is this the right database?"
                    );
                    return Ok(table::Check::default());
                }
            }
        }
        Ok(table::check(&self.mds, &set, self.now(), removed)?)
    }

    fn standing(&self, owner: &str) -> anyhow::Result<Standing> {
        let key = owner.strip_prefix(OWNER_PREFIX).unwrap_or(owner);
        let db = self.db.lock();
        let db = db.map_err(|_| anyhow::anyhow!("the account database lock is poisoned"))?;
        let (here, removed) = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM accounts WHERE chat_key=?1),
                    EXISTS(SELECT 1 FROM removed_chat_keys WHERE chat_key=?1)",
            [key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(match (here, removed) {
            (true, _) => Standing::Here,
            (false, true) => Standing::Removed,
            (false, false) => Standing::Missing,
        })
    }

    /// Have blobd delete what nobody pins. Returns whether it is worth
    /// asking again once its grace time is over.
    async fn sweep(&self) -> Result<bool, CallError> {
        let answer = self.blobd.call("blob.gc", json!({}), GC_WAIT).await?;
        Ok(answer["skipped"]["young"].as_u64().unwrap_or(0) > 0)
    }
}

impl Taken {
    /// Pin one of the held files. The bytes are already in blobd.
    pub(crate) async fn pin(&mut self, hash: &str, size: u64) -> Result<(), FileError> {
        let args = json!({"blob": blob_id(hash), "owner": self.owner});
        match self.files.blobd.call("blob.pin", args, CALL_WAIT).await {
            Ok(_) => Ok(()),
            Err(CallError::Refused(text)) => {
                self.files.room(&self.owner, size).await?;
                tracing::warn!(error = text, "blobd refused a file pin");
                Err(FileError::Unavailable)
            }
            Err(CallError::Failed(text)) => {
                if self.files.pinned(&self.owner, hash).await {
                    return Ok(());
                }
                tracing::warn!(error = text, "no answer to a file pin");
                self.unknown = true;
                Err(FileError::Unavailable)
            }
        }
    }

    /// What needs the pins is filed, or won't be. Without this call, or after
    /// a call to blobd with an unknown outcome, the pins are judged later.
    pub(crate) async fn finish(self) {
        if self.unknown {
            return;
        }
        let (set, holder) = (self.set, self.holder.clone());
        if let Err(err) = self
            .files
            .blocking(move |files| Ok(table::settle(&files.mds, &set, &holder)?))
            .await
        {
            tracing::warn!(%err, "file pins stay held for now");
        }
    }
}

impl Worker {
    pub(crate) fn spawn(self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(self.run())
    }

    async fn run(mut self) {
        let mut due = HashMap::<SetId, i64>::new();
        // When to sweep next, and whether a sweep may ask for one more. Other
        // services' young blobs must not keep it going.
        // The first is for a stop between a give-back and its sweep.
        let mut sweep = Some((self.files.now(), true));
        self.files.look_everywhere();
        let mut looks = Vec::new();
        loop {
            let next = due.values().copied().chain(sweep.map(|(at, _)| at)).min();
            let wait = next.map(|at| (at - self.files.now()).max(0) as u64);
            tokio::select! {
                biased;
                got = self.looks.recv_many(&mut looks, LOOKS) => if got == 0 {
                    return;
                },
                () = tokio::time::sleep(Duration::from_millis(wait.unwrap_or(0))), if wait.is_some() => {}
            }
            #[cfg(test)]
            self.files.testing.looked(looks.len());
            for look in looks.drain(..) {
                let now = self.files.now();
                match look {
                    Look::One(set) => {
                        due.insert(set, now);
                    }
                    Look::All => match self.files.sets().await {
                        Ok(sets) => due.extend(sets.into_iter().map(|set| (set, now))),
                        Err(err) => tracing::warn!(%err, "file pins could not be listed"),
                    },
                }
            }
            let now = self.files.now();
            let ready: Vec<_> = due
                .iter()
                .filter(|(_, at)| **at <= now)
                .map(|(set, _)| *set)
                .collect();
            for set in ready {
                due.remove(&set);
                let (forgot, next) = self.files.release(set).await;
                due.extend(next.map(|at| (set, at)));
                if forgot {
                    sweep = Some((now, true));
                }
            }
            if let Some((at, again)) = sweep
                && at <= now
            {
                sweep = match self.files.sweep().await {
                    Ok(young) => (young && again).then(|| (now + millis(GC_GRACE), false)),
                    Err(err) => {
                        tracing::warn!(%err, "blobd did not sweep; trying again later");
                        Some((now + millis(RETRY), again))
                    }
                };
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
