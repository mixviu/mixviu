// SPDX-License-Identifier: MIT OR Apache-2.0

use anyhow::Result;
use mds::{Mds, SetId, SqliteCasMds};
use rusqlite::params;
use uuid::Uuid;

const SETS_PER_PASS: usize = 16;
const RECEIPTS_PER_PAGE: usize = 256;
// The ten SMTP backoffs total less than twelve days. A queue row or
// pending Sent action still pins its receipts if it survives this grace.
const GRACE_SECONDS: i64 = 14 * 24 * 3600;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS mail_scheduled_filings (
        key TEXT PRIMARY KEY, item TEXT NOT NULL, mailbox TEXT NOT NULL,
        uid INTEGER NOT NULL, validity INTEGER NOT NULL,
        filed_at INTEGER NOT NULL DEFAULT (unixepoch()),
        queue_id INTEGER, submission_id TEXT,
        CHECK ((queue_id IS NULL) <> (submission_id IS NULL))
    );
    CREATE INDEX IF NOT EXISTS mail_scheduled_filings_age ON mail_scheduled_filings(filed_at,key);
";

#[derive(Clone, Copy)]
pub(crate) struct ScheduledFiling {
    pub key: Uuid,
    pub owner: FilingOwner,
}

#[derive(Clone, Copy)]
pub(crate) enum FilingOwner {
    Queue(i64),
    Sent(Uuid),
}

impl FilingOwner {
    pub(super) fn columns(self) -> (Option<i64>, Option<String>) {
        match self {
            Self::Queue(id) => (Some(id), None),
            Self::Sent(id) => (None, Some(id.to_string())),
        }
    }
}

impl super::SqliteMailStore {
    /// Whether a queue row has filed its mail in this mailbox since `since`.
    /// An older mark is of another row: a restore can bring a number back.
    pub(crate) fn filed_from_queue(
        &self,
        account: super::AccountId,
        queue_id: i64,
        since: i64,
    ) -> Result<bool> {
        let set = super::account_id_to_setid(account);
        let found = self.mds.with_set_read(&set, |conn| {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='mail_scheduled_filings')",
                    [],
                    |row| row.get(0),
                )
                .map_err(sqlite_error)?;
            if !exists {
                return Ok(false);
            }
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM mail_scheduled_filings WHERE queue_id=?1 AND filed_at>=?2)",
                params![queue_id, since],
                |row| row.get(0),
            )
            .map_err(sqlite_error)
        });
        match found {
            Err(mds::Error::SetNotFound(_)) => Ok(false),
            other => Ok(other?),
        }
    }
}

pub(super) fn sweep_batch(
    mds: &SqliteCasMds,
    db: &crate::db::Db,
    after: Option<Uuid>,
    now: i64,
) -> Result<Option<Uuid>> {
    let mut sets = mds.list_sets()?;
    sets.sort_unstable_by_key(|set| set.0);
    let start = after.map_or(0, |id| sets.partition_point(|set| set.0 <= id));
    let end = (start + SETS_PER_PASS).min(sets.len());
    for set in &sets[start..end] {
        if let Err(error) = sweep_set(mds, db, set, now - GRACE_SECONDS) {
            tracing::warn!(set=%set.0, %error, "scheduled filing sweep skipped a mailbox set");
        }
    }
    Ok((end < sets.len()).then(|| sets[end - 1].0))
}

struct Receipt {
    key: String,
    filed_at: i64,
    queue_id: Option<i64>,
    submission_id: Option<String>,
}

fn sqlite_error(error: rusqlite::Error) -> mds::Error {
    mds::Error::Other(format!("scheduled filing receipts: {error}"))
}

fn sweep_set(mds: &SqliteCasMds, db: &crate::db::Db, set: &SetId, cutoff: i64) -> Result<()> {
    let exists = mds.with_set_read(set, |conn| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='mail_scheduled_filings')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(sqlite_error)
    })?;
    if !exists {
        return Ok(());
    }
    let mut filed_at = i64::MIN;
    let mut key = String::new();
    loop {
        let receipts = mds.with_set_read(set, |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT key,filed_at,queue_id,submission_id FROM mail_scheduled_filings
                 WHERE filed_at<?1 AND (filed_at,key)>(?2,?3)
                 ORDER BY filed_at,key LIMIT ?4",
                )
                .map_err(sqlite_error)?;
            let rows = stmt
                .query_map(
                    params![cutoff, filed_at, key, RECEIPTS_PER_PAGE as i64],
                    |row| {
                        Ok(Receipt {
                            key: row.get(0)?,
                            filed_at: row.get(1)?,
                            queue_id: row.get(2)?,
                            submission_id: row.get(3)?,
                        })
                    },
                )
                .map_err(sqlite_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sqlite_error)
        })?;
        let Some(last) = receipts.last() else {
            return Ok(());
        };
        filed_at = last.filed_at;
        key.clone_from(&last.key);
        let retired = {
            // Neither database lock spans access to the other store.
            let conn = db.conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
            let mut active = conn.prepare(
                "SELECT EXISTS(SELECT 1 FROM smtp_queue WHERE id=?1)
                     OR EXISTS(SELECT 1 FROM scheduled_submissions WHERE id=?2 AND filing_pending=1)",
            )?;
            let mut retired = Vec::new();
            for receipt in &receipts {
                if !active.query_row(params![receipt.queue_id, receipt.submission_id], |row| {
                    row.get::<_, bool>(0)
                })? {
                    retired.push(&receipt.key);
                }
            }
            retired
        };
        if !retired.is_empty() {
            // A retired queue ID or completed Sent filing cannot become active again.
            let keys = serde_json::to_string(&retired)?;
            mds.with_set_tx(set, |tx| {
                tx.tx()
                    .execute(
                        "DELETE FROM mail_scheduled_filings
                     WHERE key IN (SELECT value FROM json_each(?1)) AND filed_at<?2",
                        params![keys, cutoff],
                    )
                    .map_err(sqlite_error)?;
                Ok(())
            })?;
        }
        if receipts.len() < RECEIPTS_PER_PAGE {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scheduled_filing_sweep_preserves_live_and_recent_receipts_in_bounded_batches()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = crate::db::Db::connect(":memory:", dir.path().to_str().unwrap()).await?;
        db.migrate().await?;
        let mds = SqliteCasMds::open(dir.path().join("mds"))?;
        let first = SetId(Uuid::from_u128(1));
        let last = SetId(Uuid::from_u128((SETS_PER_PASS + 1) as u128));
        for n in 1..=SETS_PER_PASS + 1 {
            mds.create_set(&SetId(Uuid::from_u128(n as u128)))?;
        }
        db.conn.lock().unwrap().execute_batch(
            "INSERT INTO accounts(id,email,password) VALUES(1,'alice@example.com','x');
             INSERT INTO smtp_queue(id,from_addr) VALUES(1,'alice@example.com');
             INSERT INTO email_submissions(id,account_id,email_id,envelope_from)
                 VALUES('active-sent',1,'draft','alice@example.com');
             INSERT INTO scheduled_submissions(id,account_id,due_ms,filing,parameters,thread_id,filing_pending)
                 VALUES('active-sent',1,0,'','{}','',1);",
        )?;
        for set in [first, last] {
            mds.with_set_tx(&set, |tx| {
                tx.tx().execute_batch(SCHEMA).map_err(sqlite_error)?;
                tx.tx().execute_batch(
                    "INSERT INTO mail_scheduled_filings(key,item,mailbox,uid,validity,filed_at,queue_id,submission_id)
                     VALUES ('queue','','',1,1,0,1,NULL),('sent','','',1,1,0,NULL,'active-sent'),
                            ('retired','','',1,1,0,2,NULL),('recent','','',1,1,1,2,NULL);",
                ).map_err(sqlite_error)?;
                Ok(())
            })?;
        }
        let keys = |set: &SetId| {
            mds.with_set_read(set, |conn| {
                let mut stmt = conn
                    .prepare("SELECT key FROM mail_scheduled_filings ORDER BY key")
                    .map_err(sqlite_error)?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(sqlite_error)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(sqlite_error)
            })
        };
        let now = GRACE_SECONDS + 1;
        let cursor = sweep_batch(&mds, &db, None, now)?;
        assert_eq!(cursor, Some(Uuid::from_u128(SETS_PER_PASS as u128)));
        assert_eq!(keys(&first)?, ["queue", "recent", "sent"]);
        assert_eq!(keys(&last)?, ["queue", "recent", "retired", "sent"]);
        assert_eq!(sweep_batch(&mds, &db, cursor, now)?, None);
        assert_eq!(keys(&last)?, ["queue", "recent", "sent"]);

        db.conn.lock().unwrap().execute_batch(
            "DELETE FROM smtp_queue WHERE id=1;
             UPDATE scheduled_submissions SET filing_pending=0 WHERE id='active-sent';",
        )?;
        sweep_batch(&mds, &db, None, now)?;
        assert_eq!(keys(&first)?, ["recent"]);
        Ok(())
    }
}
