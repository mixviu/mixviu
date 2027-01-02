// SPDX-License-Identifier: MIT OR Apache-2.0
//! Versioned scripts in mail.db. Every mutation is account-scoped and atomic.
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use unicode_normalization::UnicodeNormalization;

use super::{MAX_SCRIPT_BYTES, MAX_SCRIPTS, compile};
use crate::db::Db;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sieve_scripts (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    version INTEGER NOT NULL,
    source TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(account_id, name)
);
CREATE UNIQUE INDEX IF NOT EXISTS sieve_one_active ON sieve_scripts(account_id) WHERE active=1;
CREATE TABLE IF NOT EXISTS sieve_versions (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    version INTEGER NOT NULL,
    source TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY(account_id, name, version)
);
CREATE TABLE IF NOT EXISTS sieve_replies (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    sender TEXT NOT NULL,
    handle TEXT NOT NULL,
    sent_at INTEGER NOT NULL,
    PRIMARY KEY(account_id, sender, handle)
);
"#;

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub name: String,
    pub version: i64,
    pub active: bool,
    pub size: i64,
}
#[derive(Debug, Clone, Serialize)]
pub struct StoredScript {
    pub name: String,
    pub version: i64,
    pub source: String,
    pub active: bool,
}

pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.chars().count() <= 128
            && name.nfc().eq(name.chars())
            && !name.chars().any(|c| c.is_control()
                || matches!(c, '\u{2028}' | '\u{2029}')
                || (0xfdd0..=0xfdef).contains(&(c as u32))
                || c as u32 & 0xffff >= 0xfffe),
        "invalid script name (1..128 Unicode characters, NFC, no controls or separators)"
    );
    Ok(())
}

async fn access<T: Send + 'static>(
    db: &Db,
    f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
) -> Result<T> {
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || {
        let mut guard = conn
            .lock()
            .map_err(|_| anyhow::anyhow!("sieve database lock poisoned"))?;
        f(&mut guard)
    })
    .await?
}

fn read(conn: &Connection, account: i32, name: &str) -> Result<Option<StoredScript>> {
    Ok(conn
        .query_row(
            "SELECT name,version,source,active FROM sieve_scripts WHERE account_id=?1 AND name=?2",
            params![account, name],
            |r| {
                Ok(StoredScript {
                    name: r.get(0)?,
                    version: r.get(1)?,
                    source: r.get(2)?,
                    active: r.get(3)?,
                })
            },
        )
        .optional()?)
}
pub async fn list(db: &Db, account: i32) -> Result<Vec<Entry>> {
    access(db, move |conn| {
        let mut q = conn.prepare("SELECT name,version,active,length(CAST(source AS BLOB)) FROM sieve_scripts WHERE account_id=?1 ORDER BY name")?;
        Ok(q.query_map([account], |r| Ok(Entry { name:r.get(0)?,version:r.get(1)?,active:r.get(2)?,size:r.get(3)? }))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).await
}
pub async fn get(db: &Db, account: i32, name: &str) -> Result<StoredScript> {
    let name = name.to_string();
    access(db, move |conn| {
        read(conn, account, &name)?.ok_or_else(|| anyhow::anyhow!("NONEXISTENT: script not found"))
    })
    .await
}
pub async fn active(db: &Db, account: i32) -> Result<Option<StoredScript>> {
    access(db, move |conn| {
        let name: Option<String> = conn
            .query_row(
                "SELECT name FROM sieve_scripts WHERE account_id=?1 AND active=1",
                [account],
                |r| r.get(0),
            )
            .optional()?;
        name.map(|n| read(conn, account, &n))
            .transpose()
            .map(Option::flatten)
    })
    .await
}
pub async fn have_space(db: &Db, account: i32, name: &str, size: usize) -> Result<()> {
    validate_name(name)?;
    ensure!(size <= MAX_SCRIPT_BYTES, "QUOTA/MAXSIZE: script too large");
    let name = name.to_string();
    access(db, move |conn| quota(conn, account, &name)).await
}
fn quota(conn: &Connection, account: i32, name: &str) -> Result<()> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM sieve_scripts WHERE account_id=?1 AND name<>?2",
        params![account, name],
        |r| r.get(0),
    )?;
    ensure!(
        count < MAX_SCRIPTS as i64,
        "QUOTA/MAXSCRIPTS: too many scripts"
    );
    Ok(())
}
/// The optional version is an optimistic concurrency guard for Bus editors.
/// ManageSieve specifies last-writer-wins and passes None.
pub async fn put(
    db: &Db,
    account: i32,
    name: &str,
    source: &str,
    expected_version: Option<i64>,
) -> Result<i64> {
    ensure!(
        source.len() <= MAX_SCRIPT_BYTES,
        "QUOTA/MAXSIZE: script exceeds size limit"
    );
    validate_name(name)?;
    let name = name.to_string();
    let source = source.to_string();
    access(db, move |conn| {
        compile(&source)?;
        let tx = conn.transaction()?;
        quota(&tx,account,&name)?;
        let old = read(&tx,account,&name)?;
        let current = old.as_ref().map(|s| s.version).unwrap_or(0);
        ensure!(expected_version.is_none_or(|v| v == current), "version conflict");
        // Account-wide sequence remains monotonic when old names are pruned.
        let highest: i64 = tx.query_row("SELECT COALESCE(max(version),0) FROM sieve_versions WHERE account_id=?1", [account], |r| r.get(0))?;
        let version = highest + 1;
        tx.execute("INSERT INTO sieve_scripts(account_id,name,version,source) VALUES(?1,?2,?3,?4) ON CONFLICT(account_id,name) DO UPDATE SET version=excluded.version,source=excluded.source", params![account,name,version,source])?;
        tx.execute("INSERT INTO sieve_versions(account_id,name,version,source) VALUES(?1,?2,?3,?4)",params![account,name,version,source])?;
        prune(&tx,account,&name)?;
        tx.commit()?; Ok(version)
    }).await
}
fn prune(conn: &Connection, account: i32, name: &str) -> Result<()> {
    conn.execute("DELETE FROM sieve_versions WHERE account_id=?1 AND name=?2 AND version NOT IN (SELECT version FROM sieve_versions WHERE account_id=?1 AND name=?2 ORDER BY version DESC LIMIT 16)",params![account,name])?;
    // Churning deleted/renamed names cannot escape the storage quota.
    conn.execute("DELETE FROM sieve_versions WHERE account_id=?1 AND version NOT IN (SELECT version FROM sieve_versions WHERE account_id=?1 ORDER BY version DESC LIMIT 512)",[account])?;
    Ok(())
}

pub async fn activate(db: &Db, account: i32, name: &str) -> Result<()> {
    let name = name.to_string();
    access(db, move |conn| {
        let tx = conn.transaction()?;
        if !name.is_empty() {
            let stored = read(&tx, account, &name)?
                .ok_or_else(|| anyhow::anyhow!("NONEXISTENT: script not found"))?;
            compile(&stored.source)?;
        }
        tx.execute(
            "UPDATE sieve_scripts SET active=0 WHERE account_id=?1",
            [account],
        )?;
        if !name.is_empty() {
            tx.execute(
                "UPDATE sieve_scripts SET active=1 WHERE account_id=?1 AND name=?2",
                params![account, name],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
    .await
}
pub async fn delete(db: &Db, account: i32, name: &str) -> Result<()> {
    let name = name.to_string();
    access(db, move |conn| {
        let tx = conn.transaction()?;
        let stored = read(&tx, account, &name)?
            .ok_or_else(|| anyhow::anyhow!("NONEXISTENT: script not found"))?;
        ensure!(!stored.active, "ACTIVE: deactivate before deleting");
        tx.execute(
            "DELETE FROM sieve_scripts WHERE account_id=?1 AND name=?2",
            params![account, name],
        )?;
        tx.commit()?;
        Ok(())
    })
    .await
}
pub async fn rename(db: &Db, account: i32, old: &str, new: &str) -> Result<()> {
    validate_name(new)?;
    let old = old.to_string();
    let new = new.to_string();
    access(db, move |conn| {
        let tx = conn.transaction()?;
        ensure!(
            read(&tx, account, &new)?.is_none(),
            "ALREADYEXISTS: destination exists"
        );
        let stored = read(&tx, account, &old)?
            .ok_or_else(|| anyhow::anyhow!("NONEXISTENT: script not found"))?;
        let version: i64 = tx.query_row(
            "SELECT COALESCE(max(version),0)+1 FROM sieve_versions WHERE account_id=?1",
            [account],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE sieve_scripts SET name=?3,version=?4 WHERE account_id=?1 AND name=?2",
            params![account, old, new, version],
        )?;
        tx.execute(
            "INSERT INTO sieve_versions(account_id,name,version,source) VALUES(?1,?2,?3,?4)",
            params![account, new, version, stored.source],
        )?;
        prune(&tx, account, &new)?;
        tx.commit()?;
        Ok(())
    })
    .await
}

pub async fn reply_due(
    db: &Db,
    account: i32,
    sender: &str,
    handle: &str,
    days: u32,
) -> Result<bool> {
    let sender = sender.to_ascii_lowercase();
    let handle = blake3::hash(handle.as_bytes()).to_hex().to_string();
    access(db, move |conn| {
        // Advisory optimisation only; reserve_automatic_reply repeats this
        // atomically with proof and quota before callers build any reply bytes.
        Ok(conn.query_row("SELECT NOT EXISTS(SELECT 1 FROM sieve_replies WHERE account_id=?1 AND sender=?2 AND handle=?3 AND sent_at>unixepoch()-?4) AND (EXISTS(SELECT 1 FROM sieve_replies WHERE account_id=?1 AND sender=?2 AND handle=?3) OR (SELECT count(*) FROM sieve_replies WHERE account_id=?1 AND sent_at>unixepoch()-31*86400)<?5)",params![account,sender,handle,i64::from(days.clamp(1,31))*86400,MAX_REPLY_STAMPS as i64],|r| r.get(0))?)
    }).await
}

pub const MAX_REPLY_STAMPS: usize = 10_000;

/// Deprecated compatibility API for an existing blob, not generated replies.
/// Guarded accounts fail closed. New callers must reserve before building bytes.
pub async fn queue_reply(
    db: &Db,
    account: i32,
    sender: &str,
    handle: &str,
    days: u32,
    hash: mds::BlobHash,
) -> Result<bool> {
    let Some(reservation) = reserve_automatic_reply(
        db,
        AutomaticReply {
            account,
            sender: sender.into(),
            handle: handle.into(),
            days,
            verified_sender: false,
            guarded_only_suppression: false,
        },
    )
    .await?
    else {
        return Ok(false);
    };
    reservation.enqueue(db, hash).await?;
    Ok(true)
}

pub(crate) struct AutomaticReply {
    pub account: i32,
    pub sender: String,
    pub handle: String,
    pub days: u32,
    pub verified_sender: bool,
    pub guarded_only_suppression: bool,
}

/// Successful admission must precede generating or storing any reply bytes.
/// Proof, suppression stamp and quota commit together. Suppression creates no
/// blob/stamp/slot. Subsequent build, blob or enqueue failures never refund the
/// reservation or stamp (including a crash between admission and enqueue).
pub(crate) struct ReservedReply {
    account: i32,
    recipient: String,
}

impl ReservedReply {
    pub(crate) async fn enqueue(self, db: &Db, hash: mds::BlobHash) -> Result<()> {
        let queue_id = crate::smtp::queue::enqueue(db, "", &[self.recipient], hash).await?;
        tracing::info!(queue_id, account = self.account, "Automatic reply queued");
        Ok(())
    }
}

pub(crate) async fn reserve_automatic_reply(
    db: &Db,
    reply: AutomaticReply,
) -> Result<Option<ReservedReply>> {
    let AutomaticReply {
        account,
        sender,
        handle,
        days,
        verified_sender,
        guarded_only_suppression,
    } = reply;
    let recipient = sender.clone();
    let sender = sender.to_ascii_lowercase();
    let handle = blake3::hash(handle.as_bytes()).to_hex().to_string();
    access(db, move |conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let guarded = crate::submission_guard::guarded_on(&tx, account)?;
        if guarded && !verified_sender {
            tracing::warn!(account, "Automatic reply suppressed: unverified envelope sender");
            return Ok(None);
        }
        if guarded || !guarded_only_suppression {
            tx.execute("DELETE FROM sieve_replies WHERE account_id=?1 AND sent_at<=unixepoch()-31*86400",[account])?;
            let known: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sieve_replies WHERE account_id=?1 AND sender=?2 AND handle=?3)",params![account,sender,handle],|r|r.get(0))?;
            let count: i64 = tx.query_row("SELECT count(*) FROM sieve_replies WHERE account_id=?1",[account],|r|r.get(0))?;
            if !known && count >= MAX_REPLY_STAMPS as i64 { return Ok(None); }
            let due = tx.execute("INSERT INTO sieve_replies(account_id,sender,handle,sent_at) VALUES(?1,?2,?3,unixepoch()) ON CONFLICT(account_id,sender,handle) DO UPDATE SET sent_at=unixepoch() WHERE sent_at<=unixepoch()-?4",params![account,sender,handle,i64::from(days.clamp(1,31))*86400])? > 0;
            if !due { return Ok(None); }
        }
        // SQLite unixepoch() and submission_guard's SystemTime both read the
        // host's UTC wall clock; backwards jumps retain future reservations.
        let now: i64 = tx.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        if let Err(error) = crate::submission_guard::reserve_on(&tx, account, std::slice::from_ref(&recipient), now, 1) {
            if error.is::<crate::submission_guard::ContactsUnavailable>() {
                return Err(error);
            }
            tracing::warn!(account, %error, "Automatic reply suppressed by submission guard");
            return Ok(None);
        }
        tx.commit()?;
        Ok(Some(ReservedReply { account, recipient }))
    }).await
}

#[cfg(test)]
mod automatic_reply_tests {
    use super::*;
    #[tokio::test]
    async fn contacts_only_unreadable_reply_rolls_back_suppression() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = Db::connect(":memory:", tmp.path().to_str().unwrap()).await?;
        db.migrate().await?;
        db.conn.lock().unwrap().execute_batch(
            r#"INSERT INTO accounts(id,email,password,allowed_recipients)
               VALUES(1,'cast@example.com','x','"contacts"');
               INSERT INTO addressbooks(id,account_id,name) VALUES('a',1,'Work');
               INSERT INTO contacts(id,account_id,addressbook_id,uid,data)
               VALUES('b',1,'a','b','unreadable');"#,
        )?;
        let reply = || AutomaticReply {
            account: 1,
            sender: "sender@example.org".into(),
            handle: "vacation".into(),
            days: 1,
            verified_sender: true,
            guarded_only_suppression: false,
        };
        assert!(matches!(
            reserve_automatic_reply(&db, reply()).await,
            Err(error) if error.is::<crate::submission_guard::ContactsUnavailable>()
        ));
        db.conn.lock().unwrap().execute_batch(
            r#"UPDATE contacts SET data='{"emails":{"work":{"address":"sender@example.org"}}}';"#,
        )?;
        assert!(reserve_automatic_reply(&db, reply()).await?.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn guarded_proof_and_concurrent_suppression_precede_quota() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = Db::connect(
            tmp.path().join("mail.db").to_str().unwrap(),
            tmp.path().join("blobs").to_str().unwrap(),
        )
        .await?;
        db.migrate().await?;
        db.conn.lock().unwrap().execute("INSERT INTO accounts(id,email,password,allowed_recipients,send_rate) VALUES(1,'cast@example.com','x','[\"mc@example.com\"]',10)", [])?;
        let mds = mds::SqliteCasMds::open(tmp.path().join("mds"))?;
        let hash = mds::Mds::put_blob(&mds, b"reply")?;
        let reply = |verified_sender| AutomaticReply {
            account: 1,
            sender: "mc@example.com".into(),
            handle: "guarded-reject".into(),
            days: 1,
            verified_sender,
            guarded_only_suppression: true,
        };
        assert!(reserve_automatic_reply(&db, reply(false)).await?.is_none());
        {
            let conn = db.conn.lock().unwrap();
            assert_eq!(
                conn.query_row("SELECT count(*) FROM submission_rate", [], |r| r
                    .get::<_, i64>(0))?,
                0
            );
            assert_eq!(
                conn.query_row("SELECT count(*) FROM sieve_replies", [], |r| r
                    .get::<_, i64>(0))?,
                0
            );
        }
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let db = db.clone();
            let reply = reply(true);
            tasks.push(tokio::spawn(async move {
                let Some(reservation) = reserve_automatic_reply(&db, reply).await? else {
                    return Ok::<bool, anyhow::Error>(false);
                };
                reservation.enqueue(&db, hash).await?;
                Ok(true)
            }));
        }
        let mut queued = 0;
        for task in tasks {
            queued += usize::from(task.await??);
        }
        assert_eq!(queued, 1);
        // An admitted reply can fail while building/storing bytes, or enqueue
        // can fail. Neither failure refunds its durable stamp or rate slot.
        let mut abandoned = reply(true);
        abandoned.handle = "failed-build".into();
        {
            let _abandoned = reserve_automatic_reply(&db, abandoned).await?.unwrap();
        }
        let mut failed = reply(true);
        failed.handle = "failed-enqueue".into();
        let reservation = reserve_automatic_reply(&db, failed).await?.unwrap();
        db.conn.lock().unwrap().execute_batch("CREATE TRIGGER reject_reply BEFORE INSERT ON smtp_queue BEGIN SELECT RAISE(ABORT,'test enqueue failure'); END;")?;
        assert!(reservation.enqueue(&db, hash).await.is_err());
        let conn = db.conn.lock().unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM submission_rate", [], |r| r
                .get::<_, i64>(0))?,
            3
        );
        assert_eq!(
            conn.query_row("SELECT count(*) FROM sieve_replies", [], |r| r
                .get::<_, i64>(0))?,
            3
        );
        assert_eq!(
            conn.query_row("SELECT count(*) FROM smtp_queue", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        Ok(())
    }
}
