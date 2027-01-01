// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Outbound SMTP queue — SQLite-backed message queue.
//!
//! : queue rows now carry `blob_hash` (hex-encoded
//! `mds::BlobHash`) into the shared CAS. Pre-Task-5.4b rows
//! still carry the legacy `blob_id` UUID; the delivery worker prefers
//! `blob_hash` and falls back to `blob_id` so in-flight entries keep
//! draining across the upgrade.

use std::{
    collections::BTreeSet,
    os::unix::fs::MetadataExt,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use mds::BlobHash;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::db::Db;

#[derive(Debug)]
pub struct QueueEntry {
    pub id: i64,
    pub from_addr: String,
    pub to_addrs: Vec<String>,
    /// Legacy per-account UUID. `Some` only for pre-Task-5.4b rows
    /// that still need `db::blob::load` to fetch bytes.
    pub blob_id: Option<Uuid>,
    /// CAS hash. `Some` for all + rows; the delivery worker
    /// uses this in preference to `blob_id`.
    pub blob_hash: Option<BlobHash>,
    pub attempts: i32,
    pub next_retry: String,
    pub last_error: Option<String>,
    pub local_account_id: Option<i32>,
    pub(crate) submitter: Option<String>,
    pub(crate) submission_id: Option<String>,
}

fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<QueueEntry> {
    let to_addrs_json: String = row.get(2)?;
    let to_addrs: Vec<String> = serde_json::from_str(&to_addrs_json).unwrap_or_default();
    let blob_id_str: Option<String> = row.get(3)?;
    let blob_id = blob_id_str
        .as_deref()
        .filter(|s| !s.is_empty())
        .and_then(|s| Uuid::parse_str(s).ok());
    let blob_hash_hex: Option<String> = row.get(4)?;
    let blob_hash = blob_hash_hex
        .as_deref()
        .filter(|s| !s.is_empty())
        .and_then(mds::blob::from_hex);

    Ok(QueueEntry {
        id: row.get(0)?,
        from_addr: row.get(1)?,
        to_addrs,
        blob_id,
        blob_hash,
        attempts: row.get(5)?,
        next_retry: row.get(6)?,
        last_error: row.get(7)?,
        local_account_id: row.get(8)?,
        submitter: row.get(9)?,
        submission_id: row.get(10)?,
    })
}

// The queue can attribute a send only when its submission recorded a sign-in.
const SELECT_COLS: &str = "id, from_addr, to_addrs, blob_id, blob_hash, attempts, next_retry, last_error, local_account_id,
    CASE WHEN local_account_id IS NOT NULL THEN (
        SELECT a.email FROM smtp_delivery d
        JOIN email_submissions s ON s.id=d.submission_id
        JOIN accounts a ON a.id=s.account_id
        WHERE d.queue_id=smtp_queue.id AND d.status IN ('queued','deferred') AND s.authenticated=1
        LIMIT 1
    ) END,
    CASE WHEN local_account_id IS NOT NULL THEN (
        SELECT d.submission_id FROM smtp_delivery d
        WHERE d.queue_id=smtp_queue.id AND d.status IN ('queued','deferred')
        LIMIT 1
    ) END";

// Serialise cancellation with worker attempts. Inline attempts never take this lock.
pub(crate) static DELIVERY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// Empty string marks a valid remote literal; NULL means invalid, requiring a
// local refusal even when remote delivery is disabled.
pub(crate) fn recipient_domain(recipient: &str) -> Option<String> {
    let (_, domain) = recipient.rsplit_once('@')?;
    super::envelope::dns_domain(domain)
        .or_else(|| super::envelope::address_literal(domain).then(String::new))
}

fn identity_if_present(path: &std::path::Path) -> std::io::Result<Option<(u64, u64)>> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some((metadata.dev(), metadata.ino()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Recover crashes between the final receipt and queue retirement. Keep this
/// separate from pending-work selection, including while remote mail is held.
pub(crate) async fn retire_terminal(
    db: &crate::db::Db,
    store: &Arc<crate::mailstore::SqliteMailStore>,
) -> Result<()> {
    let _delivery = DELIVERY_LOCK.lock().await;
    let conn = db.conn.clone();
    let root = store.mds().blobs_root();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.transaction()?;
        let rows = tx.prepare("SELECT id,COALESCE(blob_hash,(SELECT hash FROM blobs WHERE id=smtp_queue.blob_id)),blob_id FROM smtp_queue WHERE NOT EXISTS(SELECT 1 FROM smtp_delivery d WHERE d.queue_id=smtp_queue.id AND d.status IN ('queued','deferred')) ORDER BY id LIMIT 50")?
            .query_map([],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id,hash,blob_id) in rows {
            if hash.as_deref().is_some_and(|h|mds::blob::from_hex(h).is_none()) {
                tracing::error!(queue_id=id,blob_hash=?hash,"Corrupt terminal payload hash; durable cleanup will report and retry");
            }
            // Persist the cleanup identity even for corrupt metadata: cleanup
            // logs it and retries, without blocking retirement or delivery.
            let path = hash.as_deref().and_then(mds::blob::from_hex)
                .map(|h|mds::blob::blob_path(&root,&h).display().to_string());
            tx.execute("INSERT INTO smtp_queue_audit(queue_id,actor,action) VALUES(?1,'delivery-worker','retire')",[id])?;
            tx.execute("INSERT INTO smtp_cancel_payload(audit_id,blob_hash,blob_id,cas_path) VALUES(?1,?2,?3,?4)",params![tx.last_insert_rowid(),hash,blob_id,path])?;
            tx.execute("DELETE FROM smtp_delivery WHERE queue_id=?1 AND submission_id IS NULL",[id])?;
            tx.execute("DELETE FROM smtp_queue WHERE id=?1",[id])?;
        }
        tx.commit()?;
        Ok(())
    }).await?
}

/// Hold remote work or a failed policy operation without spending SMTP attempts. This
/// prevents one bad domain record sorting first on every worker pass.
pub(crate) async fn defer_held(conn: &Arc<Mutex<Connection>>, id: i64, error: &str) -> Result<()> {
    let conn = conn.clone();
    let error = error.to_string();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        conn.execute("UPDATE smtp_queue SET next_retry=datetime('now','+1 minute'),last_error=?2 WHERE id=?1",params![id,error])?;
        Ok(())
    }).await?
}

pub async fn cancel(
    db: &crate::db::Db,
    store: &Arc<crate::mailstore::SqliteMailStore>,
    id: i64,
    actor: &str,
) -> Result<bool> {
    anyhow::ensure!(
        id > 0 && !actor.is_empty(),
        "positive id and actor required"
    );
    let inline = db.inline_ids.clone();
    let busy = move || {
        anyhow::ensure!(
            !first_attempts(&inline).contains(&id),
            "queue entry {id} is being delivered now, try again"
        );
        Ok::<_, anyhow::Error>(())
    };
    busy()?;
    let _delivery = DELIVERY_LOCK.lock().await;
    let conn = db.conn.clone();
    let root = store.mds().blobs_root();
    let actor = actor.to_string();
    let mailboxes = store.clone();
    let cancelled = tokio::task::spawn_blocking(move || -> Result<bool> {
        let row: Option<(Option<i32>, i64, bool)> = {
            let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
            // Enqueue may have committed while we waited for the connection.
            // A row that is here and not busy has its first attempt behind it,
            // and the delivery lock keeps the worker away from it.
            busy()?;
            conn.query_row(
                "SELECT CASE WHEN EXISTS(SELECT 1 FROM smtp_delivery WHERE queue_id=?1
                            AND target<>'' AND status IN ('queued','deferred'))
                        THEN local_account_id END,
                        COALESCE(unixepoch(created_at),0),
                        EXISTS(SELECT 1 FROM scheduled_queue_payloads WHERE source_queue_id=?1)
                 FROM smtp_queue WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        };
        let Some((local, created, redirected)) = row else { return Ok(false); };
        // A receipt can be lost after its copy was filed. Such a mail has
        // arrived; the worker recognises the copy and settles the row. With
        // the local receipt settled, what is left of the row can be cancelled.
        // Neither database lock spans access to the other store.
        let arrived = match local {
            Some(account) => redirected || mailboxes.filed_from_queue(account, id, created)?,
            None => false,
        };
        anyhow::ensure!(
            !arrived,
            "queue entry {id} has already been delivered, at least in part; the delivery worker finishes it"
        );
        let mut conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.transaction()?;
        let payload: Option<(Option<String>,Option<String>)> = tx.query_row(
            "SELECT COALESCE(blob_hash,(SELECT hash FROM blobs WHERE id=smtp_queue.blob_id)),blob_id FROM smtp_queue WHERE id=?1", [id],
            |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((hash,blob_id)) = payload else { return Ok(false); };
        if hash.as_deref().is_some_and(|h| mds::blob::from_hex(h).is_none()) {
            tracing::error!(queue_id=id,blob_hash=?hash,"Corrupt cancelled payload hash; durable cleanup pending and will retry");
        }
        let path = hash.as_deref().and_then(mds::blob::from_hex)
            .map(|parsed| mds::blob::blob_path(&root,&parsed).display().to_string());
        if tx.execute("DELETE FROM smtp_queue WHERE id=?1", [id])? == 0 {
            return Ok(false);
        }
        tx.execute("UPDATE smtp_delivery SET status='bounced',last_reply='550 5.7.1 Cancelled by operator',updated_at=datetime('now') WHERE queue_id=?1 AND status IN ('queued','deferred')", [id])?;
        tx.execute("INSERT INTO smtp_queue_audit(queue_id,actor,action) VALUES(?1,?2,'cancel')", params![id,actor])?;
        tx.execute("INSERT INTO smtp_cancel_payload(audit_id,blob_hash,blob_id,cas_path) VALUES(?1,?2,?3,?4)",params![tx.last_insert_rowid(),hash,blob_id,path])?;
        tx.commit()?;
        Ok(true)
    }).await??;
    if let Err(error) = cleanup_cancelled(db, store).await {
        tracing::error!(%error, "Cancellation durable; cleanup pending");
    }
    Ok(cancelled)
}

/// Retry committed cleanup after a crash. Keep the queue DB locked until unlink
/// completes, excluding producers between the last-reference check and deletion.
pub(crate) async fn cleanup_cancelled(
    db: &crate::db::Db,
    store: &Arc<crate::mailstore::SqliteMailStore>,
) -> Result<()> {
    let conn = db.conn.clone();
    let dir = db.blob_dir.clone();
    let mds = store.mds().clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let rows = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?.prepare("SELECT audit_id,blob_hash,blob_id FROM smtp_cancel_payload WHERE done=0 ORDER BY last_attempt,audit_id LIMIT 50")?
            .query_map([], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (audit,hash,id) in rows {
            let mut conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
            // Rotate even failed payloads behind other pending work. This
            // scheduling update commits independently of the cleanup transaction.
            if let Err(error) = conn.execute("UPDATE smtp_cancel_payload SET last_attempt=(SELECT COALESCE(MAX(last_attempt),0)+1 FROM smtp_cancel_payload WHERE done=0) WHERE audit_id=?1",[audit]) {
                tracing::error!(audit_id=audit,%error,"Cleanup scheduling failed; retry next pass");
                continue;
            }
            let tx = match conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(error) => { tracing::error!(audit_id=audit,%error,"Cleanup transaction unavailable; retry next pass"); continue; }
            };
            let result = (|| -> Result<()> {
            let mut hashes: Vec<String> = hash.into_iter().collect();
            if let Some(id) = id {
                let hash: Option<String> = tx.query_row("SELECT hash FROM blobs WHERE id=?1",[&id],|r| r.get(0)).optional()?;
                // The complete legacy FK inventory is emails.blob_id and
                // smtp_queue.blob_id. Upload aliases live in MDS, protected by
                // the collector's reference count, not this legacy table.
                tx.execute("DELETE FROM blobs WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM emails WHERE blob_id=?1) AND NOT EXISTS(SELECT 1 FROM smtp_queue WHERE blob_id=?1)",[&id])?;
                hashes.extend(hash);
            }
            for hash in hashes {
                let shared: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM smtp_queue WHERE blob_hash=?1 OR blob_id IN (SELECT id FROM blobs WHERE hash=?1)) OR EXISTS(SELECT 1 FROM blobs WHERE hash=?1)", [&hash], |r| r.get(0))?;
                let parsed = mds::blob::from_hex(&hash).ok_or_else(|| anyhow::anyhow!("invalid cleanup hash"))?;
                // A separate legacy copy is owned by legacy rows, not MDS
                // references to the CAS copy. Never unlink the CAS path here.
                let legacy_shared: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM blobs WHERE hash=?1)",[&hash],|r|r.get(0))?;
                let legacy_path = mds::blob::blob_path(&dir, &parsed);
                if !legacy_shared {
                    // Bind mounts can name one directory with different canonical
                    // paths. Protect both root aliases and hard-linked payloads;
                    // only the MDS collector may unlink its referenced content.
                    let legacy_root = identity_if_present(&dir)?;
                    let cas_root = identity_if_present(&mds.blobs_root())?;
                    let legacy_file = identity_if_present(&legacy_path)?;
                    let cas_file = identity_if_present(&mds::blob::blob_path(&mds.blobs_root(), &parsed))?;
                    if legacy_root.is_some() && legacy_root != cas_root
                        && legacy_file.is_some() && legacy_file != cas_file {
                        match std::fs::remove_file(&legacy_path) {
                            Ok(()) => {},
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                            Err(error) => return Err(error.into()),
                        }
                    }
                }
                if !shared {
                    mds.collect_unreferenced_blob(&parsed)?;
                }
            }
            tx.execute("UPDATE smtp_cancel_payload SET done=1 WHERE audit_id=?1",[audit])?;
            Ok(())
            })();
            match result {
                Ok(()) => if let Err(error) = tx.commit() { tracing::error!(audit_id=audit,%error,"Cleanup commit failed; retry next pass"); },
                Err(error) => tracing::error!(audit_id=audit, %error, "Cancelled payload cleanup pending; retry next pass"),
            }
        }
        Ok(())
    }).await?
}

/// Enqueue a message for outbound delivery, addressed by CAS hash.
pub async fn enqueue(
    db: &Db,
    from_addr: &str,
    to_addrs: &[String],
    blob_hash: BlobHash,
) -> Result<i64> {
    enqueue_message(db, from_addr, to_addrs, blob_hash, None).await
}

pub async fn enqueue_submission(
    db: &Db,
    from_addr: &str,
    to_addrs: &[String],
    blob_hash: BlobHash,
    submission: Uuid,
) -> Result<i64> {
    enqueue_message(db, from_addr, to_addrs, blob_hash, Some(submission)).await
}

/// Taken after a panic too: every change is one insert or remove, and a guard
/// that is dropped while unwinding must not stop the process.
fn first_attempts(ids: &Mutex<BTreeSet<i64>>) -> std::sync::MutexGuard<'_, BTreeSet<i64>> {
    ids.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Created inside the enqueue transaction and carried with the work across
/// commit. Dropping an unfinished attempt hands its row back to the worker.
pub(crate) struct FirstAttempt {
    pub id: i64,
    inline: Arc<Mutex<BTreeSet<i64>>>,
    wake: Option<Arc<tokio::sync::Notify>>,
}

impl FirstAttempt {
    pub fn begin(db: &Db, id: i64) -> Self {
        first_attempts(&db.inline_ids).insert(id);
        Self {
            id,
            inline: db.inline_ids.clone(),
            wake: Some(db.queue_wake.clone()),
        }
    }

    pub fn delivered(&mut self) {
        self.wake = None;
    }
}

impl Drop for FirstAttempt {
    fn drop(&mut self) {
        first_attempts(&self.inline).remove(&self.id);
        if let Some(wake) = &self.wake {
            wake.notify_one();
        }
    }
}

pub(crate) async fn ready_after_inline(db: &Db, entry: &QueueEntry) -> Result<bool> {
    if entry.local_account_id.is_none() || entry.attempts != 0 {
        return Ok(true);
    }
    let id = entry.id;
    let conn = db.conn.clone();
    let inline = db.inline_ids.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        if first_attempts(&inline).contains(&id) {
            return Ok(false);
        }
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM smtp_queue
             WHERE id=?1 AND attempts=0 AND next_retry<=datetime('now'))",
            [id],
            |row| row.get(0),
        )?)
    })
    .await?
}

pub(crate) async fn finish_inline(db: &Db, id: i64, reply: Option<&'static str>) -> Result<()> {
    enqueue_transaction(db, move |tx| {
        let (status, reply) = match reply {
            Some(reply) => ("delivered", reply),
            None => ("deferred", LOCAL_DEFERRED_REPLY),
        };
        tx.execute(
            "UPDATE smtp_delivery SET status=?2,last_reply=?3,updated_at=datetime('now')
             WHERE queue_id=?1 AND status='queued'",
            params![id, status, reply],
        )?;
        if status == "delivered" {
            tx.execute("DELETE FROM smtp_queue WHERE id=?1", [id])?;
        } else {
            tx.execute(
                "UPDATE smtp_queue SET attempts=1,next_retry=datetime('now'),last_error=?2
                 WHERE id=?1",
                params![id, reply],
            )?;
        }
        Ok(((), false))
    })
    .await
}

async fn enqueue_message(
    db: &Db,
    from_addr: &str,
    to_addrs: &[String],
    blob_hash: BlobHash,
    submission: Option<Uuid>,
) -> Result<i64> {
    let from_addr = from_addr.to_string();
    let to_addrs = to_addrs.to_vec();
    let (id, from_addr) = enqueue_transaction(db, move |tx| {
        let id = enqueue_entry(tx, &from_addr, &to_addrs, blob_hash, submission, None)?;
        Ok(((id, from_addr), true))
    })
    .await?;
    // Key values inline: the journald sink emits structured fields
    // as journal FIELDS, invisible in default journalctl output.
    tracing::info!(
        queue_id = id,
        from = from_addr.as_str(),
        "Message queued for delivery: queue_id={id} from=<{}>",
        crate::maillog::sanitize(&from_addr),
    );
    Ok(id)
}

/// Publish queue rows and their owning records together. The closure returns
/// whether it inserted work so submissions that filed locally need no wake.
pub(crate) async fn enqueue_transaction<T: Send + 'static>(
    db: &Db,
    insert: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<(T, bool)> + Send + 'static,
) -> Result<T> {
    let conn = db.conn.clone();
    let wake = db.queue_wake.clone();
    tokio::task::spawn_blocking(move || {
        let mut conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (result, queued) = insert(&tx)?;
        tx.commit()?;
        if queued {
            wake.notify_one();
        }
        Ok(result)
    })
    .await?
}

pub(crate) fn enqueue_entry(
    tx: &rusqlite::Transaction<'_>,
    from_addr: &str,
    to_addrs: &[String],
    blob_hash: BlobHash,
    submission: Option<Uuid>,
    local: Option<(i32, &str)>,
) -> Result<i64> {
    let blob_hash_hex = mds::blob::hex(&blob_hash);
    let retired_path: Option<String> = tx.query_row(
            "SELECT cas_path FROM smtp_cancel_payload WHERE blob_hash=?1 AND cas_path IS NOT NULL ORDER BY audit_id DESC LIMIT 1",
            [&blob_hash_hex], |r| r.get(0)).optional()?;
    anyhow::ensure!(
        retired_path.is_none_or(|p| std::path::Path::new(&p).is_file()),
        "payload cancelled before enqueue; store it again"
    );
    insert_entry(
        tx,
        from_addr,
        to_addrs,
        Some(&blob_hash_hex),
        submission,
        local,
    )
}

pub(crate) fn enqueue_scheduled(
    tx: &rusqlite::Transaction<'_>,
    from: &str,
    recipients: &[String],
    submission: Uuid,
    local: Option<(i32, &str)>,
) -> Result<i64> {
    let id = insert_entry(tx, from, recipients, None, Some(submission), local)?;
    tx.execute(
        "INSERT INTO scheduled_queue_links(queue_id,payload_id) VALUES(?1,?2)",
        params![id, submission.to_string()],
    )?;
    Ok(id)
}

pub(crate) async fn scheduled_payload(
    db: &Db,
    queue_id: i64,
    authserv_id: &str,
) -> Result<Option<Vec<u8>>> {
    let conn = db.conn.clone();
    let authserv_id = authserv_id.to_owned();
    tokio::task::spawn_blocking(move || -> Result<_> {
        let payload = {
            let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
            conn.query_row(
                "SELECT p.data,p.owner_account_id IS NOT NULL
                 FROM scheduled_queue_links l JOIN scheduled_queue_payloads p ON p.id=l.payload_id
                 WHERE l.queue_id=?1",
                [queue_id],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?
        };
        Ok(payload.map(|(bytes, original)| {
            if original {
                // Sent and delivery share one snapshot. Strip delivery-only
                // headers on this copy, after releasing the database lock.
                let (clean, _) = super::headers::strip_own_results(&bytes, &authserv_id);
                crate::sieve::delivery::strip_headers(&clean, |name| {
                    name.eq_ignore_ascii_case("Bcc") || name.eq_ignore_ascii_case("Resent-Bcc")
                })
            } else {
                bytes
            }
        }))
    })
    .await?
}

pub(crate) async fn enqueue_scheduled_redirect(
    db: &Db,
    source: i64,
    key: Uuid,
    from: &str,
    to: &str,
    bytes: Vec<u8>,
) -> Result<()> {
    let from = from.to_owned();
    let to = [to.to_owned()];
    enqueue_transaction(db, move |tx| {
        // Keep this deduplication key while the source can retry, even if
        // the redirected queue entry was already retired or canceled.
        if tx.execute(
            "INSERT INTO scheduled_queue_payloads(id,data,source_queue_id) VALUES(?1,?2,?3)
             ON CONFLICT(id) DO NOTHING",
            params![key.to_string(), bytes, source],
        )? == 0
        {
            return Ok(((), false));
        }
        let id = insert_entry(tx, &from, &to, None, None, None)?;
        tx.execute(
            "INSERT INTO scheduled_queue_links(queue_id,payload_id) VALUES(?1,?2)",
            params![id, key.to_string()],
        )?;
        Ok(((), true))
    })
    .await
}

fn insert_entry(
    tx: &rusqlite::Transaction<'_>,
    from_addr: &str,
    to_addrs: &[String],
    blob_hash_hex: Option<&str>,
    submission: Option<Uuid>,
    local: Option<(i32, &str)>,
) -> Result<i64> {
    let to_addrs_json = serde_json::to_string(to_addrs)?;
    tx.execute(
        "INSERT INTO smtp_queue(from_addr,to_addrs,blob_hash,local_account_id)
         VALUES(?1,?2,?3,?4)",
        params![from_addr, to_addrs_json, blob_hash_hex, local.map(|l| l.0)],
    )?;
    let id = tx.last_insert_rowid();
    for recipient in to_addrs {
        tx.execute(
            "INSERT INTO smtp_delivery(queue_id,submission_id,recipient,target,recipient_domain)
             VALUES(?1,?2,?3,?4,?5) ON CONFLICT(queue_id,recipient,target) DO NOTHING",
            params![
                id,
                submission.map(|s| s.to_string()),
                recipient,
                local.map(|l| l.1).unwrap_or(""),
                recipient_domain(recipient)
            ],
        )?;
    }
    Ok(id)
}

/// Recipients still owed this message. Terminal results are never retried.
pub async fn pending(conn: &Arc<Mutex<Connection>>, id: i64) -> Result<Vec<String>> {
    pending_for(conn, id, false).await
}
pub(crate) async fn pending_local(conn: &Arc<Mutex<Connection>>, id: i64) -> Result<Vec<String>> {
    pending_for(conn, id, true).await
}
async fn pending_for(conn: &Arc<Mutex<Connection>>, id: i64, local: bool) -> Result<Vec<String>> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare("SELECT DISTINCT recipient FROM smtp_delivery WHERE queue_id=?1 AND status IN ('queued','deferred') AND (?2=0 OR target<>'') ORDER BY rowid")?;
        Ok(stmt.query_map(params![id,local], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).await?
}

pub async fn recipient_result(
    conn: &Arc<Mutex<Connection>>,
    id: i64,
    recipient: &str,
    status: &str,
    reply: &str,
) -> Result<()> {
    set_recipient_result(conn, id, recipient, status, reply, None).await
}

pub(crate) async fn recipient_accepted(
    conn: &Arc<Mutex<Connection>>,
    id: i64,
    recipient: &str,
    data_reply: &str,
    rcpt_reply: &str,
) -> Result<()> {
    set_recipient_result(
        conn,
        id,
        recipient,
        "delivered",
        data_reply,
        Some(rcpt_reply),
    )
    .await
}

async fn set_recipient_result(
    conn: &Arc<Mutex<Connection>>,
    id: i64,
    recipient: &str,
    status: &str,
    reply: &str,
    rcpt_reply: Option<&str>,
) -> Result<()> {
    let conn = conn.clone();
    let recipient = recipient.to_string();
    let status = status.to_string();
    let reply = reply.to_string();
    let rcpt_reply = rcpt_reply.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        conn.execute("UPDATE smtp_delivery SET status=?3,last_reply=?4,rcpt_reply=?5,updated_at=datetime('now') WHERE queue_id=?1 AND recipient=?2 AND status IN ('queued','deferred')", params![id, recipient, status, reply, rcpt_reply])?;
        Ok(())
    }).await?
}

/// Fetch messages ready for delivery (next_retry <= now, attempts < 10).
pub async fn fetch_ready(conn: &Arc<Mutex<Connection>>, limit: i64) -> Result<Vec<QueueEntry>> {
    fetch_ready_for_delivery(conn, limit, None).await
}

pub async fn fetch_ready_for_delivery(
    conn: &Arc<Mutex<Connection>>,
    limit: i64,
    local_domains: Option<Vec<String>>,
) -> Result<Vec<QueueEntry>> {
    fetch_batch(conn, limit, local_domains, None).await
}

pub(crate) async fn fetch_batch(
    conn: &Arc<Mutex<Connection>>,
    limit: i64,
    local_domains: Option<Vec<String>>,
    inline: Option<Arc<Mutex<BTreeSet<i64>>>>,
) -> Result<Vec<QueueEntry>> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let sql = format!(
            "SELECT {SELECT_COLS} FROM smtp_queue \
             WHERE next_retry <= datetime('now') AND {DELIVERY_ELIGIBLE} \
             ORDER BY next_retry LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql)?;
        let domains = local_domains
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        // Snapshot under the connection lock so a new row cannot appear
        // between reading the set and applying the exclusion before LIMIT.
        let busy = inline
            .map(|ids| serde_json::to_string(&*first_attempts(&ids)))
            .transpose()?;
        let rows = stmt.query_map(params![domains, busy, limit], row_to_entry)?;
        let entries = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(entries)
    })
    .await?
}

// Both scans must agree on which rows are actionable while remote mail is held.
const DELIVERY_ELIGIBLE: &str = "attempts < 10 \
    AND id NOT IN (SELECT value FROM json_each(?2)) \
    AND (?1 IS NULL OR EXISTS (SELECT 1 FROM smtp_delivery d \
        WHERE d.queue_id=smtp_queue.id AND d.status IN ('queued','deferred') \
        AND ((smtp_queue.local_account_id IS NOT NULL AND d.target<>'') \
             OR d.recipient_domain IS NULL \
             OR d.recipient_domain IN (SELECT value FROM json_each(?1)))))";

pub(crate) async fn next_retry_delay(
    db: &Db,
    local_domains: Option<Vec<String>>,
) -> Result<Option<Duration>> {
    let conn = db.conn.clone();
    let inline = db.inline_ids.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let domains = local_domains
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let sql = format!(
            "SELECT unixepoch(MIN(next_retry)) - unixepoch('now','subsec') \
             FROM smtp_queue WHERE next_retry IS NOT NULL AND {DELIVERY_ELIGIBLE}"
        );
        let busy = serde_json::to_string(&*first_attempts(&inline))?;
        let seconds: Option<f64> =
            conn.query_row(&sql, params![domains, busy], |row| row.get(0))?;
        Ok(seconds.map(|seconds| Duration::from_secs_f64(seconds.max(0.0))))
    })
    .await?
}

/// Mark a queue entry as successfully delivered (delete it).
pub async fn mark_delivered(conn: &Arc<Mutex<Connection>>, id: i64) -> Result<()> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.unchecked_transaction()?;
        // A stale worker snapshot may outlive cancellation. Preserve every
        // terminal receipt when cancellation already removed the queue row.
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM smtp_queue WHERE id=?1)",
            [id],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(());
        }
        tx.execute(
            "DELETE FROM smtp_delivery WHERE queue_id=?1 AND submission_id IS NULL",
            [id],
        )?;
        tx.execute("DELETE FROM smtp_queue WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    })
    .await?
}

/// Mark a queue entry as failed — increment attempts, set next retry with backoff.
pub async fn mark_failed(conn: &Arc<Mutex<Connection>>, id: i64, error: &str) -> Result<()> {
    retry(conn, id, Some(error)).await
}

/// Schedule another pass without overwriting the individual SMTP replies.
pub async fn retry_pending(conn: &Arc<Mutex<Connection>>, id: i64) -> Result<()> {
    retry(conn, id, None).await
}

async fn retry(conn: &Arc<Mutex<Connection>>, id: i64, error: Option<&str>) -> Result<()> {
    let conn = conn.clone();
    let error = error.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        // Exponential backoff: multiply by power of 3
        if let Some(error) = &error {
            conn.execute("UPDATE smtp_delivery SET status='deferred',last_reply=?2,updated_at=datetime('now') WHERE queue_id=?1 AND status IN ('queued','deferred')", params![id,error])?;
        }
        // SQLite doesn't have POWER, so we compute the interval in Rust
        let attempts: i32 = conn
            .query_row(
                "SELECT attempts FROM smtp_queue WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap_or(0);
        let backoff_minutes = 3i64.pow(attempts.min(8) as u32);
        conn.execute(
            "UPDATE smtp_queue SET \
             attempts = attempts + 1, \
             last_error = ?2, \
             next_retry = datetime('now', '+' || ?3 || ' minutes') \
             WHERE id = ?1",
            params![id, error.unwrap_or_else(|| "one or more recipients deferred".into()), backoff_minutes],
        )?;
        Ok(())
    })
    .await?
}

/// Mark a permanently failed entry (attempts >= 10) — remove from queue.
pub async fn mark_permanent_failure(
    conn: &Arc<Mutex<Connection>>,
    id: i64,
    error: &str,
) -> Result<()> {
    tracing::error!(
        queue_id = id,
        error = error,
        "Permanent delivery failure — removing from queue"
    );
    let conn = conn.clone();
    let error = error.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.unchecked_transaction()?;
        tx.execute("UPDATE smtp_delivery SET status='bounced',last_reply=?2,updated_at=datetime('now') WHERE queue_id=?1 AND status IN ('queued','deferred')", params![id,error])?;
        tx.execute("DELETE FROM smtp_delivery WHERE queue_id=?1 AND submission_id IS NULL", [id])?;
        tx.execute("DELETE FROM smtp_queue WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    })
    .await?
}

/// List queue entries for admin inspection.
pub async fn list(conn: &Arc<Mutex<Connection>>, limit: i64) -> Result<Vec<QueueEntry>> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let sql = format!("SELECT {SELECT_COLS} FROM smtp_queue ORDER BY id LIMIT ?1");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![limit], row_to_entry)?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }
        Ok(entries)
    })
    .await?
}

/// Flush (retry now) all queued messages.
pub async fn flush(db: &Db) -> Result<u64> {
    let conn = db.conn.clone();
    let wake = db.queue_wake.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let changes = conn.execute(
            "UPDATE smtp_queue SET next_retry = datetime('now') WHERE attempts < 10",
            [],
        )?;
        if changes > 0 {
            wake.notify_one();
        }
        Ok(changes as u64)
    })
    .await?
}

pub(crate) fn record_local(
    tx: &rusqlite::Transaction<'_>,
    submission: Uuid,
    recipient: &str,
    target: &str,
    queue_id: Option<i64>,
    status: &str,
    reply: &str,
) -> Result<()> {
    tx.execute("INSERT INTO smtp_delivery(queue_id,submission_id,recipient,target,status,last_reply) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(submission_id,recipient,target) DO NOTHING",
            params![queue_id,submission.to_string(),recipient,target,status,reply])?;
    Ok(())
}

/// One reply for every completed local delivery: the sender must not learn
/// whether the recipient's filter filed, moved or discarded the message.
const LOCAL_DELIVERED_REPLY: &str = "250 2.0.0 Local delivery completed";
/// The cause of a local failure goes to the log, never to the sender.
pub(crate) const LOCAL_DEFERRED_REPLY: &str = "451 4.3.0 Local delivery deferred";
pub(crate) const LOCAL_FAILED_REPLY: &str = "554 5.3.0 Local delivery failed";
pub(crate) const IO_REPLY: &str = "451 4.3.0 The message could not be read from the store";
pub(crate) const IO_FAILED_REPLY: &str = "554 5.3.0 The message could not be read from the store";

/// The same local delivery operation serves initial submission and queue retries.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn deliver_local(
    db: &crate::db::Db,
    store: &Arc<crate::mailstore::SqliteMailStore>,
    account_id: i32,
    blob_hash: BlobHash,
    from: &str,
    to: &str,
    attempt: crate::sieve::delivery::ScheduledAttempt,
    submitter: Option<super::inbound::LocalSubmitter<'_>>,
) -> Result<&'static str> {
    use mds::Mds;
    let account = crate::db::account::get_by_id(&db.conn, account_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("recipient {account_id} no longer exists"))?;
    let ms = store.clone();
    let data = tokio::task::spawn_blocking(move || ms.mds().get_blob(&blob_hash)).await??;
    deliver_local_bytes(
        db,
        store,
        &account,
        &data,
        from,
        to,
        Some(attempt),
        submitter,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn deliver_local_bytes(
    db: &Db,
    store: &Arc<crate::mailstore::SqliteMailStore>,
    account: &crate::db::account::Account,
    data: &[u8],
    from: &str,
    to: &str,
    attempt: Option<crate::sieve::delivery::ScheduledAttempt>,
    submitter: Option<super::inbound::LocalSubmitter<'_>>,
) -> Result<&'static str> {
    use mds::Tags;
    let data = crate::sieve::delivery::stamp_spam(data, "UNKNOWN", 0.0);
    let target =
        super::inbound::local_filter_target(db, store, account.id, from, to, &data).await?;
    crate::sieve::delivery::deliver_with_key(
        db,
        store,
        crate::sieve::delivery::Delivery {
            account,
            from,
            to,
            data: &data,
            default_mailbox: target,
            default_tags: Tags::new(),
            external_domains: &db.sieve_external_domains,
            sender_verified: true,
            spam: false,
            smtp_reject: false,
            routing: None,
        },
        attempt,
        submitter,
    )
    .await?;
    Ok(LOCAL_DELIVERED_REPLY)
}

pub(crate) async fn local_result(
    conn: &Arc<Mutex<Connection>>,
    id: i64,
    status: &str,
    reply: &str,
) -> Result<()> {
    let conn = conn.clone();
    let (status, reply) = (status.to_string(), reply.to_string());
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        conn.execute("UPDATE smtp_delivery SET status=?2,last_reply=?3,updated_at=datetime('now') WHERE queue_id=?1 AND target<>'' AND status IN ('queued','deferred')",params![id,status,reply])?;
        Ok(())
    }).await?
}

/// Keep complete active receipts; expire terminal submissions as a whole.
/// Zero disables age-based retention. Unlinked SMTP outcomes are ephemeral.
pub async fn sweep_receipts(conn: &Arc<Mutex<Connection>>, days: u32) -> Result<usize> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.unchecked_transaction()?;
        let mut removed = tx.execute("DELETE FROM smtp_delivery WHERE submission_id IS NULL AND NOT EXISTS(SELECT 1 FROM smtp_queue q WHERE q.id=smtp_delivery.queue_id)",[])?;
        if days > 0 {
            let cutoff = format!("-{days} days");
            removed += tx.execute("DELETE FROM smtp_delivery WHERE status IN ('delivered','bounced') AND updated_at < datetime('now',?1) AND NOT EXISTS(SELECT 1 FROM smtp_queue q WHERE q.id=smtp_delivery.queue_id) AND NOT EXISTS(SELECT 1 FROM smtp_delivery sibling WHERE sibling.submission_id=smtp_delivery.submission_id AND (sibling.status IN ('queued','deferred') OR sibling.updated_at >= datetime('now',?1)))",[&cutoff])?;
            removed += tx.execute(
                "DELETE FROM scheduled_submission_history WHERE at_ms < unixepoch('now',?1)*1000
                 AND NOT EXISTS(SELECT 1 FROM scheduled_submissions h
                     WHERE h.id=scheduled_submission_history.id AND h.phase='held')",
                [&cutoff],
            )?;
            let expired = tx.prepare(
                "SELECT s.id,s.account_id FROM email_submissions s
                 LEFT JOIN scheduled_submissions h USING(id)
                 WHERE s.created_at < datetime('now',?1)
                   AND (s.undo_status='final' OR (s.undo_status='canceled' AND h.phase='stopped'))
                   AND COALESCE(h.filing_pending,0)=0
                   AND NOT EXISTS(SELECT 1 FROM smtp_delivery d WHERE d.submission_id=s.id)
                   AND NOT EXISTS(SELECT 1 FROM smtp_queue q WHERE q.id=s.queue_id)
                   AND NOT EXISTS(SELECT 1 FROM scheduled_submission_history a WHERE a.id=s.id)",
            )?
                .query_map([&cutoff], |row| Ok((row.get::<_,String>(0)?,row.get::<_,i32>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (id,account) in expired {
                crate::db::changelog::record_tx(&tx,account,"EmailSubmission",Uuid::parse_str(&id)?,"destroyed")?;
                removed += tx.execute("DELETE FROM email_submissions WHERE id=?1",[id])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }).await?
}

#[cfg(test)]
mod cleanup_regressions {
    use super::*;

    #[tokio::test]
    async fn receipt_sweep_expires_scheduled_history_and_terminal_stops() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::connect(":memory:", dir.path().to_str().unwrap()).await?;
        db.migrate().await?;
        let stopped = "00000000-0000-0000-0000-000000000001";
        let filing = "00000000-0000-0000-0000-000000000002";
        let recent = "00000000-0000-0000-0000-000000000003";
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO accounts(id,email,password) VALUES(1,'alice@example.com','x')",
                [],
            )?;
            for (id, status, phase, pending) in [
                (stopped, "canceled", "stopped", 0),
                (filing, "final", "released", 1),
                (recent, "canceled", "stopped", 0),
            ] {
                conn.execute(
                    "INSERT INTO email_submissions(id,account_id,email_id,envelope_from,undo_status,created_at)
                     VALUES(?1,1,'draft','alice@example.com',?2,'2000-01-01')",
                    params![id,status],
                )?;
                conn.execute(
                    "INSERT INTO scheduled_submissions(id,account_id,due_ms,filing,parameters,thread_id,phase,filing_pending)
                     VALUES(?1,1,1,'','{}','',?2,?3)",
                    params![id,phase,pending],
                )?;
            }
            conn.execute(
                "INSERT INTO scheduled_submission_history(id,action,at_ms,due_ms)
                 VALUES(?1,'stopped',0,1),('orphan','stopped',0,1),(?2,'stopped',unixepoch()*1000,1)",
                params![stopped,recent],
            )?;
        }
        assert_eq!(sweep_receipts(&db.conn, 0).await?, 0);
        assert_eq!(sweep_receipts(&db.conn, 7).await?, 3);
        let conn = db.conn.lock().unwrap();
        let ids = conn
            .prepare("SELECT id FROM email_submissions ORDER BY id")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(ids, [filing, recent]);
        assert_eq!(
            conn.query_row("SELECT id FROM scheduled_submission_history", [], |r| {
                r.get::<_, String>(0)
            })?,
            recent
        );
        Ok(())
    }

    #[tokio::test]
    async fn scheduled_redirect_payload_retires_after_both_queue_entries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::connect(":memory:", dir.path().to_str().unwrap()).await?;
        db.migrate().await?;

        for source_first in [false, true] {
            let recipients = ["local@example.net".to_owned()];
            let source = enqueue(&db, "", &recipients, BlobHash([1; 32])).await?;
            let key = Uuid::new_v4();
            let enqueue_redirect = || {
                enqueue_scheduled_redirect(
                    &db,
                    source,
                    key,
                    "",
                    "remote@example.net",
                    b"body".to_vec(),
                )
            };
            enqueue_redirect().await?;
            let child: i64 = db.conn.lock().unwrap().query_row(
                "SELECT queue_id FROM scheduled_queue_links WHERE payload_id=?1",
                [key.to_string()],
                |row| row.get(0),
            )?;
            if source_first {
                mark_delivered(&db.conn, source).await?;
                assert!(
                    scheduled_payload(&db, child, "example.net")
                        .await?
                        .is_some()
                );
                mark_delivered(&db.conn, child).await?;
            } else {
                mark_delivered(&db.conn, child).await?;
                assert_eq!(
                    db.conn.lock().unwrap().query_row(
                        "SELECT source_queue_id FROM scheduled_queue_payloads WHERE id=?1",
                        [key.to_string()],
                        |row| row.get::<_, i64>(0),
                    )?,
                    source
                );
                enqueue_redirect().await?;
                assert_eq!(list(&db.conn, 10).await?.len(), 1, "redirect replayed");
                mark_delivered(&db.conn, source).await?;
            }
            assert_eq!(
                db.conn.lock().unwrap().query_row(
                    "SELECT count(*) FROM scheduled_queue_payloads WHERE id=?1",
                    [key.to_string()],
                    |row| row.get::<_, i64>(0),
                )?,
                0
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn cleanup_batches_rotate_past_poison_backlog() -> Result<()> {
        use mds::Mds;
        let dir = tempfile::tempdir()?;
        let db = crate::db::Db::connect(
            dir.path().join("mail.db").to_str().unwrap(),
            dir.path().to_str().unwrap(),
        )
        .await?;
        db.migrate().await?;
        let store = Arc::new(crate::mailstore::SqliteMailStore::new(
            Arc::new(mds::SqliteCasMds::open(dir.path().join("mds"))?),
            "mail.example.org",
        ));
        for id in 1..=60 {
            let conn = db.conn.lock().unwrap();
            conn.execute("INSERT INTO smtp_queue_audit(id,queue_id,actor,action) VALUES(?1,?1,'test','cancel')",[id])?;
            conn.execute(
                "INSERT INTO smtp_cancel_payload(audit_id,blob_hash) VALUES(?1,'poison')",
                [id],
            )?;
        }
        let hash = store.mds().put_blob(b"after poison backlog")?;
        let id = enqueue(&db, "", &["remote@example.net".into()], hash).await?;
        assert!(cancel(&db, &store, id, "test").await?);
        assert_eq!(
            db.conn.lock().unwrap().query_row(
                "SELECT COUNT(*) FROM smtp_cancel_payload WHERE last_attempt>0",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            50,
            "cleanup must bound each pass"
        );
        assert!(store.mds().get_blob(&hash).is_ok());
        cleanup_cancelled(&db, &store).await?;
        assert!(
            store.mds().get_blob(&hash).is_err(),
            "failed intents must rotate behind unattempted cleanup"
        );
        Ok(())
    }
    #[tokio::test]
    async fn poison_cleanup_does_not_block_other_cleanup_or_local_work() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = crate::db::Db::connect(
            dir.path().join("mail.db").to_str().unwrap(),
            dir.path().to_str().unwrap(),
        )
        .await?;
        db.migrate().await?;
        let store = Arc::new(crate::mailstore::SqliteMailStore::new(
            Arc::new(mds::SqliteCasMds::open(dir.path().join("mds"))?),
            "mail.example.org",
        ));
        db.conn.lock().unwrap().execute_batch("INSERT INTO smtp_queue_audit(id,queue_id,actor,action) VALUES(1,999,'test','cancel'); INSERT INTO smtp_cancel_payload(audit_id,blob_hash) VALUES(1,'poison');")?;
        let hash = store.mds().put_blob(b"good cleanup")?;
        let id = enqueue(&db, "", &["remote@example.net".into()], hash).await?;
        assert!(
            cancel(&db, &store, id, "test").await?,
            "cleanup failure must not fail durable cancellation"
        );
        use mds::Mds;
        assert!(
            store.mds().get_blob(&hash).is_err(),
            "poison must not prevent other cleanup"
        );
        assert_eq!(
            db.conn.lock().unwrap().query_row(
                "SELECT done FROM smtp_cancel_payload WHERE audit_id=1",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        store.mds().put_blob(b"good cleanup")?;
        db.conn.lock().unwrap().execute("INSERT INTO accounts(id,email,password,spam_enabled) VALUES(1,'fresh@example.org','unused',0)",[])?;
        for _ in 0..60 {
            let id = enqueue_submission(
                &db,
                "",
                &["remote@example.net".into(), "fresh@example.org".into()],
                hash,
                Uuid::new_v4(),
            )
            .await?;
            db.conn
                .lock()
                .unwrap()
                .execute("UPDATE smtp_queue SET local_account_id=1 WHERE id=?1", [id])?;
            db.conn.lock().unwrap().execute("UPDATE smtp_delivery SET target='fresh@example.org' WHERE queue_id=?1 AND recipient='fresh@example.org'",[id])?;
            recipient_result(&db.conn, id, "fresh@example.org", "delivered", "250 local").await?;
        }
        use crate::mailstore::{ListOpts, MailStore};
        let inbox = store.create_mailbox(
            1,
            "INBOX",
            None,
            mds::ContainerAttrs {
                special_use: Some("\\Inbox".into()),
                subscribed: true,
                extra: serde_json::json!({}),
            },
        )?;
        let fresh_hash = store
            .mds()
            .put_blob(b"From: alice@example.net\r\nSubject: local\r\n\r\nbody")?;
        let fresh = enqueue_submission(
            &db,
            "",
            &["fresh@example.org".into()],
            fresh_hash,
            Uuid::new_v4(),
        )
        .await?;
        db.conn.lock().unwrap().execute(
            "UPDATE smtp_queue SET local_account_id=1 WHERE id=?1",
            [fresh],
        )?;
        db.conn.lock().unwrap().execute(
            "UPDATE smtp_delivery SET target='fresh@example.org' WHERE queue_id=?1",
            [fresh],
        )?;
        let ready =
            fetch_ready_for_delivery(&db.conn, 50, Some(vec!["example.org".into()])).await?;
        assert_eq!(
            ready.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![fresh],
            "terminal local recipients must not starve fresh local work"
        );
        deliver_local(
            &db,
            &store,
            1,
            fresh_hash,
            "",
            "fresh@example.org",
            crate::sieve::delivery::ScheduledAttempt::of_submission(
                fresh,
                ready[0].submission_id.as_deref().unwrap(),
            ),
            None,
        )
        .await?;
        recipient_result(
            &db.conn,
            fresh,
            "fresh@example.org",
            "delivered",
            "250 local",
        )
        .await?;
        mark_delivered(&db.conn, fresh).await?;
        assert_eq!(
            store
                .list_emails_in_mailbox(1, inbox, ListOpts::default())?
                .len(),
            1
        );
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct NdrIntent {
    pub id: i64,
    pub from: String,
    pub recipient: String,
    pub error: String,
}

impl NdrIntent {
    pub(crate) fn recipients(&self) -> &[String] {
        // An empty recipient identifies a refusal of the whole submission.
        if self.recipient.is_empty() {
            &[]
        } else {
            std::slice::from_ref(&self.recipient)
        }
    }
}

/// Terminal result and notification ownership commit together, before any NDR
/// work. No foreign key to the queue: retirement cannot erase notification work.
pub(crate) async fn fail_with_ndr(
    conn: &Arc<Mutex<Connection>>,
    id: i64,
    from: &str,
    to: &[String],
    error: &str,
) -> Result<()> {
    let (conn, from, to, error) = (
        conn.clone(),
        from.to_string(),
        to.to_vec(),
        error.to_string(),
    );
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        let tx = conn.transaction()?;
        for recipient in to {
            let changed = tx.execute(
                "UPDATE smtp_delivery SET status='bounced',last_reply=?3,updated_at=datetime('now') \
                 WHERE queue_id=?1 AND recipient=?2 AND status IN ('queued','deferred')",
                params![id, recipient, error],
            )?;
            if changed > 0 && !from.is_empty() {
                tx.execute(
                    "INSERT OR IGNORE INTO smtp_ndr_intent(queue_id,recipient,from_addr,error) \
                     VALUES(?1,?2,?3,?4)",
                    params![id, recipient, from, error],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    })
    .await?
}

pub(crate) async fn retry_ndrs<F, Fut>(conn: &Arc<Mutex<Connection>>, mut send: F) -> Result<()>
where
    F: FnMut(NdrIntent) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let rows = {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        conn.prepare(
            "SELECT id,from_addr,recipient,error FROM smtp_ndr_intent \
             WHERE done=0 AND next_retry<=datetime('now') ORDER BY id LIMIT 50",
        )?
        .query_map([], |r| {
            Ok(NdrIntent {
                id: r.get(0)?,
                from: r.get(1)?,
                recipient: r.get(2)?,
                error: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for row in rows {
        let id = row.id;
        let failure = send(row).await.err().map(|e| e.to_string());
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        conn.execute(
            "UPDATE smtp_ndr_intent SET attempts=attempts+1,done=(?2 IS NULL OR attempts+1>=3), \
             last_error=?2,next_retry=datetime('now','+1 minute') WHERE id=?1",
            params![id, failure],
        )?;
        if let Some(error) = failure {
            tracing::error!(ndr_id=id,%error,"NDR intent delivery failed; inspect attempts and done for exhaustion");
        }
    }
    Ok(())
}

#[cfg(test)]
mod ndr_intent_tests {
    use super::*;
    #[tokio::test]
    async fn permanent_failure_separates_ndr_from_original() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = crate::db::Db::connect(
            tmp.path().join("mail.db").to_str().unwrap(),
            tmp.path().to_str().unwrap(),
        )
        .await?;
        db.migrate().await?;
        let to = vec!["remote@example.net".to_string()];
        let id = enqueue_submission(
            &db,
            "sender@example.org",
            &to,
            BlobHash([1; 32]),
            Uuid::new_v4(),
        )
        .await?;
        // The permanent SMTP result creates the intent before notification.
        fail_with_ndr(
            &db.conn,
            id,
            "sender@example.org",
            &to,
            "550 permanent remote failure",
        )
        .await?;
        assert!(
            pending(&db.conn, id).await?.is_empty(),
            "permanent original must never be retried for a failed NDR"
        );
        mark_delivered(&db.conn, id).await?;
        let mut calls = 0;
        for _ in 0..5 {
            db.conn
                .lock()
                .unwrap()
                .execute("UPDATE smtp_ndr_intent SET next_retry='2000-01-01'", [])?;
            retry_ndrs(&db.conn, |_| {
                calls += 1;
                async { anyhow::bail!("permanent generate_bounce failure") }
            })
            .await?;
        }
        assert_eq!(
            calls, 3,
            "NDR retries must stop at the cap independently of original delivery"
        );
        let row: (i64, i64, String) = db.conn.lock().unwrap().query_row(
            "SELECT attempts,done,last_error FROM smtp_ndr_intent",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!((row.0, row.1), (3, 1));
        assert!(row.2.contains("generate_bounce failure"));
        Ok(())
    }
}

#[cfg(test)]
mod round7_tests {
    use super::*;
    #[tokio::test]
    async fn retired_ids_never_attach_old_receipts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = crate::db::Db::connect(
            tmp.path().join("mail.db").to_str().unwrap(),
            tmp.path().join("blobs").to_str().unwrap(),
        )
        .await?;
        db.migrate().await?;
        let store = Arc::new(crate::mailstore::SqliteMailStore::new(
            Arc::new(mds::SqliteCasMds::open(tmp.path().join("mds"))?),
            "mail.example.org",
        ));
        let to = vec!["same@example.net".into()];
        let old = enqueue_submission(&db, "", &to, BlobHash([1; 32]), Uuid::new_v4()).await?;
        recipient_result(&db.conn, old, &to[0], "delivered", "250 old").await?;
        retire_terminal(&db, &store).await?;
        // Simulate the historical plain-rowid queue being empty on upgrade,
        // while its terminal receipts and retirement audit remain populated.
        db.conn.lock().unwrap().execute_batch("DROP TABLE smtp_queue; CREATE TABLE smtp_queue (id INTEGER PRIMARY KEY,from_addr TEXT NOT NULL,to_addrs TEXT NOT NULL DEFAULT '[]',blob_id TEXT,blob_hash TEXT,local_account_id INTEGER,attempts INTEGER DEFAULT 0,next_retry TEXT DEFAULT (datetime('now')),last_error TEXT,created_at TEXT DEFAULT (datetime('now')));")?;
        db.migrate().await?;

        let new = enqueue_submission(&db, "", &to, BlobHash([2; 32]), Uuid::new_v4()).await?;
        assert!(new > old, "retired queue ids must never be reused");
        assert_eq!(
            pending(&db.conn, new).await?,
            to,
            "new message must retain pending work"
        );
        let conn = db.conn.lock().unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM smtp_delivery WHERE queue_id=?1",
                [new],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        assert_eq!(
            conn.query_row(
                "SELECT status FROM smtp_delivery WHERE queue_id=?1",
                [old],
                |r| r.get::<_, String>(0)
            )?,
            "delivered"
        );
        Ok(())
    }
    #[tokio::test]
    async fn obsolete_cap_drop_preserves_populated_receipts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = crate::db::Db::connect(
            tmp.path().join("mail.db").to_str().unwrap(),
            tmp.path().to_str().unwrap(),
        )
        .await?;
        db.migrate().await?;
        let id = enqueue_submission(
            &db,
            "",
            &["one@example.net".into()],
            BlobHash([1; 32]),
            Uuid::new_v4(),
        )
        .await?;
        db.conn.lock().unwrap().execute_batch("ALTER TABLE smtp_delivery ADD COLUMN ndr_failures INTEGER NOT NULL DEFAULT 0; UPDATE smtp_delivery SET ndr_failures=2;")?;
        db.migrate().await?;
        db.migrate().await?;
        let conn = db.conn.lock().unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('smtp_delivery') WHERE name='ndr_failures'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        assert_eq!(
            conn.query_row(
                "SELECT status FROM smtp_delivery WHERE queue_id=?1",
                [id],
                |r| r.get::<_, String>(0)
            )?,
            "queued"
        );
        Ok(())
    }
}
