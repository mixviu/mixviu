// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! SQLite database layer (rusqlite).

pub mod account;
pub mod blob;
pub mod calendar;
pub mod changelog;
pub mod contact;
pub(crate) mod item;
pub mod references;
pub mod token;
pub mod tombstone;
pub mod vacation;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use rusqlite::Connection;

/// One side of a conditional-request header (`If-Match` / `If-None-Match`).
#[derive(Debug, Clone)]
pub enum IfClause {
    /// `*` — matches any existing object.
    Star,
    /// A list of entity-tags (verbatim, including any `W/` weak prefix).
    Tags(Vec<String>),
}

/// A DAV write precondition parsed from `If-Match` / `If-None-Match`.
/// Evaluated **inside** the same DB lock as the write (see
/// `conditional_upsert_*` / `conditional_delete_*`) so the
/// read-check-write is atomic — no TOCTOU window between checking the
/// ETag and committing the change.
#[derive(Debug, Clone, Default)]
pub struct DavPrecondition {
    pub if_match: Option<IfClause>,
    pub if_none_match: Option<IfClause>,
}

impl DavPrecondition {
    /// May the write proceed? `current_etag` is the strong ETag of the
    /// existing row (`None` if absent). `If-Match` uses the **strong**
    /// comparator (a `W/` tag never matches, RFC 7232 §3.1); `If-None-
    /// Match` uses the **weak** comparator (§3.2).
    pub fn allows(&self, current_etag: Option<&str>, exists: bool) -> bool {
        if let Some(clause) = &self.if_none_match {
            match clause {
                IfClause::Star => {
                    if exists {
                        return false;
                    }
                }
                IfClause::Tags(tags) => {
                    if let Some(cur) = current_etag
                        && tags.iter().any(|t| weak_eq(t, cur))
                    {
                        return false;
                    }
                }
            }
        }
        if let Some(clause) = &self.if_match {
            match clause {
                IfClause::Star => {
                    if !exists {
                        return false;
                    }
                }
                IfClause::Tags(tags) => match current_etag {
                    Some(cur) if tags.iter().any(|t| strong_eq(t, cur)) => {}
                    _ => return false,
                },
            }
        }
        true
    }
}

/// Strong comparison (RFC 7232 §2.3.2): neither operand weak, octet-equal.
/// Our minted tags are always strong, so a `W/`-prefixed request tag can
/// never strong-match.
fn strong_eq(tag: &str, current: &str) -> bool {
    !tag.starts_with("W/") && tag == current
}

/// Weak comparison: ignore a `W/` prefix on either side, then octet-equal.
fn weak_eq(tag: &str, current: &str) -> bool {
    let t = tag.strip_prefix("W/").unwrap_or(tag);
    let c = current.strip_prefix("W/").unwrap_or(current);
    t == c
}

/// Outcome of a conditional upsert.
pub enum UpsertOutcome {
    Created(uuid::Uuid),
    Updated(uuid::Uuid),
    Unchanged,
    /// An `If-Match`/`If-None-Match` guard failed → 412.
    PreconditionFailed,
    /// The target collection doesn't exist for this account → 404.
    CollectionMissing,
    /// The account already has this contact UID in another address book.
    ContactUidConflict,
    /// The stored representation would exceed the resource size limit → 413.
    PayloadTooLarge,
}

/// Outcome of a conditional delete.
pub enum DeleteOutcome {
    Deleted(uuid::Uuid),
    NotFound,
    PreconditionFailed,
}

/// Application database state.
#[derive(Clone)]
pub struct Db {
    pub migration: Arc<tokio::sync::Semaphore>,
    pub conn: Arc<Mutex<Connection>>,
    pub(crate) queue_wake: Arc<tokio::sync::Notify>,
    pub(crate) inline_ids: Arc<Mutex<BTreeSet<i64>>>,
    pub(crate) scheduled_wake: Arc<tokio::sync::Notify>,
    pub(crate) scheduled_max_size: usize,
    pub(crate) from_line: crate::from_line::Policy,
    pub blob_dir: std::path::PathBuf,
    pub sieve_external_domains: Arc<Vec<String>>,
    pub sieve_vacation_external: bool,
    pub sieve_hostname: Arc<String>,
    pub(crate) aliases: Arc<std::sync::OnceLock<Arc<dyn ::props::store::PropertyStore>>>,
    pub inbound_filter: Option<String>,
}

impl Db {
    pub async fn connect(database_path: &str, blob_dir: &str) -> Result<Self> {
        let path = database_path.to_string();
        let conn = tokio::task::spawn_blocking(move || -> Result<Connection> {
            // Ensure parent directory exists
            if let Some(parent) = std::path::Path::new(&path).parent() {
                std::fs::create_dir_all(parent)?;
            }
            let conn = Connection::open(&path)?;
            contact::register_mailbox(&conn)?;
            conn.execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;",
            )?;
            Ok(conn)
        })
        .await??;
        let blob_dir = std::path::PathBuf::from(blob_dir);
        std::fs::create_dir_all(&blob_dir)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            queue_wake: Default::default(),
            inline_ids: Default::default(),
            scheduled_wake: Default::default(),
            scheduled_max_size: 25 * 1024 * 1024,
            from_line: Default::default(),
            migration: Arc::new(tokio::sync::Semaphore::new(1)),
            blob_dir,
            sieve_external_domains: Arc::new(Vec::new()),
            sieve_vacation_external: true,
            sieve_hostname: Arc::new("localhost".into()),
            aliases: Default::default(),
            inbound_filter: None,
        })
    }

    pub async fn migrate(&self) -> Result<()> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut conn = conn
                .lock()
                .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
            let had_pim_index = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='calendar_item_pim')",
                [], |row| row.get::<_, bool>(0),
            )?;
            conn.execute_batch(SCHEMA)?;
            account::migrate_chat_keys(&mut conn)?;
            account::migrate_zone(&mut conn)?;
            calendar::migrate_item_index(&mut conn, had_pim_index)?;
            item::migrate_held_summaries(&mut conn)?;
            conn.execute_batch(crate::sieve::store::SCHEMA)?;
            // Admission reads exact aliases on this connection, including
            // before the property runtime starts.
            use ::props::sqlite::{JsonValuesMapping, SqliteTableMapping};
            JsonValuesMapping::new(crate::props::aliases::namespace_name()).bootstrap(&conn)?;
            {
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let has_authenticated: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('email_submissions') WHERE name='authenticated')",
                    [],
                    |row| row.get(0),
                )?;
                if !has_authenticated {
                    // Only signed-in JMAP clients can schedule a submission.
                    tx.execute_batch(
                        "ALTER TABLE email_submissions ADD COLUMN authenticated INTEGER NOT NULL DEFAULT 0;
                         UPDATE email_submissions SET authenticated=1
                         WHERE id IN (SELECT id FROM scheduled_submissions);",
                    )?;
                }
                let has_key: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('email_submissions') WHERE name='submission_key')",
                    [],
                    |row| row.get(0),
                )?;
                if !has_key {
                    tx.execute_batch(
                        "ALTER TABLE email_submissions ADD COLUMN submission_key TEXT;
                         ALTER TABLE email_submissions ADD COLUMN payload_hash TEXT;",
                    )?;
                }
                tx.execute_batch(
                    "CREATE UNIQUE INDEX IF NOT EXISTS idx_submission_key
                     ON email_submissions(account_id,submission_key) WHERE submission_key IS NOT NULL",
                )?;
                tx.commit()?;
            }
            // : smtp_queue.blob_hash column for CAS BlobHash
            // (hex-encoded). Pre-existing deploys have only blob_id;
            // ALTER TABLE ADD COLUMN with a duplicate-column tolerance
            // brings them current without a separate migration tool.
            // SQLite reports duplicate as `SqliteFailure(_, "duplicate
            // column name: blob_hash")` — match the message rather than
            // an error code (rusqlite surfaces a generic SqliteFailure).
            if let Err(e) = conn.execute("ALTER TABLE smtp_queue ADD COLUMN blob_hash TEXT", [])
                && !e.to_string().contains("duplicate column name")
            {
                return Err(e.into());
            }
            if let Err(e) = conn.execute("ALTER TABLE smtp_queue ADD COLUMN local_account_id INTEGER", [])
                && !e.to_string().contains("duplicate column name") {
                return Err(e.into());
            }
            // CREATE IF NOT EXISTS cannot upgrade deployed, reusable rowids.
            let queue_sql: String = conn.query_row("SELECT sql FROM sqlite_master WHERE name='smtp_queue'", [], |row| row.get(0))?;
            if !queue_sql.to_ascii_uppercase().contains("AUTOINCREMENT") {
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                tx.execute_batch(r#"
                    CREATE TABLE smtp_queue_monotonic (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        from_addr TEXT NOT NULL, to_addrs TEXT NOT NULL DEFAULT '[]',
                        blob_id TEXT REFERENCES blobs(id), blob_hash TEXT,
                        attempts INTEGER DEFAULT 0, next_retry TEXT DEFAULT (datetime('now')),
                        last_error TEXT, created_at TEXT DEFAULT (datetime('now')),
                        local_account_id INTEGER
                    );
                    INSERT INTO smtp_queue_monotonic SELECT id,from_addr,to_addrs,blob_id,blob_hash,
                        attempts,next_retry,last_error,created_at,local_account_id FROM smtp_queue;
                    DROP TABLE smtp_queue;
                    ALTER TABLE smtp_queue_monotonic RENAME TO smtp_queue;
                    CREATE INDEX idx_queue_retry ON smtp_queue(next_retry);
                "#)?;
                tx.commit()?;
            }
            let has_target = conn.prepare("PRAGMA table_info(smtp_delivery)")?
                .query_map([], |row| row.get::<_,String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?.iter().any(|name| name == "target");
            if !has_target {
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                tx.execute_batch(r#"
                    ALTER TABLE smtp_delivery RENAME TO smtp_delivery_legacy;
                    CREATE TABLE smtp_delivery (
                        queue_id INTEGER, submission_id TEXT, recipient TEXT NOT NULL,
                        target TEXT NOT NULL DEFAULT '',
                        status TEXT NOT NULL DEFAULT 'queued' CHECK(status IN ('queued','delivered','deferred','bounced')),
                        last_reply TEXT, updated_at TEXT NOT NULL DEFAULT (datetime('now')),
                        UNIQUE(queue_id,recipient,target), UNIQUE(submission_id,recipient,target)
                    );
                    INSERT INTO smtp_delivery(queue_id,submission_id,recipient,status,last_reply,updated_at)
                        SELECT queue_id,submission_id,recipient,status,last_reply,updated_at FROM smtp_delivery_legacy;
                    DROP TABLE smtp_delivery_legacy;
                    CREATE INDEX idx_delivery_submission ON smtp_delivery(submission_id);
                "#)?;
                tx.commit()?;
            }
            // Retained history may outlive every queue row, including on upgrade.
            conn.execute_batch(r#"
                INSERT INTO sqlite_sequence(name,seq) SELECT 'smtp_queue',0
                    WHERE NOT EXISTS(SELECT 1 FROM sqlite_sequence WHERE name='smtp_queue');
                UPDATE sqlite_sequence SET seq=MAX(seq,COALESCE((SELECT MAX(queue_id) FROM smtp_delivery),0))
                    WHERE name='smtp_queue';
                INSERT OR IGNORE INTO smtp_delivery(queue_id,recipient)
                    SELECT q.id,value FROM smtp_queue q,json_each(q.to_addrs) WHERE q.local_account_id IS NULL;
                DELETE FROM smtp_delivery WHERE submission_id IS NULL
                    AND NOT EXISTS(SELECT 1 FROM smtp_queue q WHERE q.id=smtp_delivery.queue_id);
                CREATE INDEX IF NOT EXISTS idx_delivery_updated ON smtp_delivery(updated_at);
                CREATE TABLE IF NOT EXISTS smtp_queue_audit (
                    id INTEGER PRIMARY KEY, queue_id INTEGER NOT NULL,
                    actor TEXT NOT NULL, action TEXT NOT NULL,
                    created_at TEXT NOT NULL DEFAULT (datetime('now'))
                );
                CREATE INDEX IF NOT EXISTS idx_smtp_queue_audit_queue ON smtp_queue_audit(queue_id);
                CREATE TABLE IF NOT EXISTS smtp_cancel_payload (
                    audit_id INTEGER PRIMARY KEY REFERENCES smtp_queue_audit(id),
                    blob_hash TEXT, blob_id TEXT, cas_path TEXT,
                    done INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_smtp_cancel_hash ON smtp_cancel_payload(blob_hash);
            "#)?;
            if let Err(e) = conn.execute("ALTER TABLE smtp_cancel_payload ADD COLUMN last_attempt INTEGER NOT NULL DEFAULT 0",[])
                && !e.to_string().contains("duplicate column name") { return Err(e.into()); }
            conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_cancel_pending_attempt ON smtp_cancel_payload(done,last_attempt,audit_id)")?;
            if let Err(e) = conn.execute("ALTER TABLE smtp_delivery ADD COLUMN recipient_domain TEXT", [])
                && !e.to_string().contains("duplicate column name") { return Err(e.into()); }
            let obsolete_cap = conn.prepare("PRAGMA table_info(smtp_delivery)")?
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?.iter().any(|name| name == "ndr_failures");
            if obsolete_cap {
                // Workspace rusqlite uses bundled SQLite, which guarantees DROP
                // COLUMN support. No index, view or trigger references this
                // obsolete draft-only ndr_failures column.
                conn.execute("ALTER TABLE smtp_delivery DROP COLUMN ndr_failures", [])?;
            }
            conn.execute_batch("CREATE TABLE IF NOT EXISTS smtp_queue_migrations (name TEXT PRIMARY KEY)")?;
            conn.execute_batch("CREATE TABLE IF NOT EXISTS smtp_ndr_intent (id INTEGER PRIMARY KEY,queue_id INTEGER NOT NULL,recipient TEXT NOT NULL,from_addr TEXT NOT NULL,error TEXT NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,done INTEGER NOT NULL DEFAULT 0,last_error TEXT,next_retry TEXT NOT NULL DEFAULT (datetime('now')),UNIQUE(queue_id,recipient)); CREATE INDEX IF NOT EXISTS idx_ndr_ready ON smtp_ndr_intent(done,next_retry)")?;
            // An upgraded empty plain-rowid queue may still have retained
            // receipts/intents. Preserve their high-water mark as well.
            let historic_max: i64 = conn.query_row(
                "SELECT MAX(COALESCE((SELECT MAX(id) FROM smtp_queue),0), \
                 COALESCE((SELECT MAX(queue_id) FROM smtp_delivery),0), \
                 COALESCE((SELECT MAX(queue_id) FROM smtp_queue_audit),0), \
                 COALESCE((SELECT MAX(queue_id) FROM smtp_ndr_intent),0))",
                [], |r| r.get(0),
            )?;
            conn.execute(
                "INSERT INTO sqlite_sequence(name,seq) SELECT 'smtp_queue',?1 \
                 WHERE NOT EXISTS(SELECT 1 FROM sqlite_sequence WHERE name='smtp_queue')",
                [historic_max],
            )?;
            conn.execute(
                "UPDATE sqlite_sequence SET seq=MAX(COALESCE(seq,0),?1) WHERE name='smtp_queue'",
                [historic_max],
            )?;
            let tx = conn.transaction()?;
            let migrated: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM smtp_queue_migrations WHERE name='pending_domains_v2')",[],|r|r.get(0))?;
            if !migrated {
                // Collect each page before updating, in the marker transaction.
                let mut after = 0i64;
                loop {
                    let recipients = tx.prepare(
                        "SELECT rowid,recipient FROM smtp_delivery WHERE rowid>?1 \
                         AND status IN ('queued','deferred') ORDER BY rowid LIMIT 256",
                    )?
                        .query_map([after], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    if recipients.is_empty() {
                        break;
                    }
                    for (id, recipient) in recipients {
                        after = id;
                        let domain = crate::smtp::queue::recipient_domain(&recipient);
                        tx.execute(
                            "UPDATE smtp_delivery SET recipient_domain=?2 WHERE rowid=?1",
                            rusqlite::params![id, domain],
                        )?;
                    }
                }
                tx.execute("INSERT INTO smtp_queue_migrations(name) VALUES('pending_domains_v2')", [])?;
            }
            tx.commit()?;
            conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_delivery_pending_domain ON smtp_delivery(queue_id,status,recipient_domain)")?;
            if let Err(error) = conn.execute("ALTER TABLE smtp_delivery ADD COLUMN rcpt_reply TEXT", [])
                && !error.to_string().contains("duplicate column name")
            {
                return Err(error.into());
            }
            // Install after the receipt table migration. A terminal outcome
            // and the owning account's change must commit together.
            // The trigger still runs if an older binary is started again.
            // Its changes response may list an ID as both created and updated.
            conn.execute_batch(
                "CREATE TRIGGER IF NOT EXISTS smtp_delivery_settled
                 AFTER UPDATE OF status ON smtp_delivery
                 WHEN OLD.status IN ('queued','deferred') AND NEW.status IN ('delivered','bounced')
                 BEGIN
                     INSERT INTO changelog (account_id,object_type,object_id,change_type)
                     SELECT s.account_id,'EmailSubmission',s.id,'updated'
                     FROM email_submissions s JOIN accounts a ON a.id=s.account_id
                     WHERE s.id=NEW.submission_id;
                 END;",
            )?;
            for column in [
                "allowed_recipients TEXT",
                "send_rate INTEGER",
                "chat INTEGER NOT NULL DEFAULT 1",
            ] {
                if let Err(e) = conn.execute(&format!("ALTER TABLE accounts ADD COLUMN {column}"), [])
                    && !e.to_string().contains("duplicate column name") { return Err(e.into()); }
            }
            let addressbook_columns = conn
                .prepare("PRAGMA table_info(addressbooks)")?
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let tx = conn.transaction()?;
            if !addressbook_columns.iter().any(|column| column == "is_default") {
                tx.execute("ALTER TABLE addressbooks ADD COLUMN is_default INTEGER NOT NULL DEFAULT 0", [])?;
            }
            if !addressbook_columns.iter().any(|column| column == "is_subscribed") {
                tx.execute("ALTER TABLE addressbooks ADD COLUMN is_subscribed INTEGER NOT NULL DEFAULT 1", [])?;
            }
            // Older binaries can write Contact history even after the columns exist.
            // Match only stale rows and use the account/type indexes. Preserve the
            // row ids so existing JMAP states and DAV sync tokens still work.
            tx.execute_batch(
                "UPDATE addressbooks AS book SET is_default = 1 WHERE id = (
                     SELECT id FROM addressbooks WHERE account_id = book.account_id
                     ORDER BY sort_order, name, id LIMIT 1
                 ) AND NOT EXISTS (
                     SELECT 1 FROM addressbooks WHERE account_id = book.account_id AND is_default = 1
                 );
                 UPDATE changelog SET object_type='ContactCard'
                 WHERE account_id IN (SELECT id FROM accounts) AND object_type='Contact';
                 UPDATE dav_tombstones SET object_type='ContactCard'
                 WHERE account_id IN (SELECT id FROM accounts) AND object_type='Contact';",
            )?;
            let single_departure_key: bool = tx.query_row(
                "SELECT pk = 0 FROM pragma_table_info('dav_contact_moves') WHERE name = 'collection_id'",
                [],
                |row| row.get(0),
            )?;
            if single_departure_key {
                tx.execute_batch(
                    "CREATE TABLE dav_contact_moves_multi (
                         change_id INTEGER NOT NULL REFERENCES changelog(id) ON DELETE CASCADE,
                         collection_id TEXT NOT NULL,
                         uid TEXT NOT NULL,
                         PRIMARY KEY (change_id, collection_id, uid)
                     );
                     INSERT INTO dav_contact_moves_multi (change_id, collection_id, uid)
                         SELECT change_id, collection_id, uid FROM dav_contact_moves;
                     DROP TABLE dav_contact_moves;
                     ALTER TABLE dav_contact_moves_multi RENAME TO dav_contact_moves;",
                )?;
            }
            contact::migrate_carddav(&tx)?;
            contact::index_emails(&tx)?;
            tx.commit()?;
            contact::recover_legacy_cards(&mut conn)?;
            // (email-2FA): per-account opt-in second-factor flag. Pre-existing
            // accounts tables lack the column, so the COALESCE(mfa_enabled, 0)
            // SELECTs in props/accounts.rs would fail without it; an additive
            // ALTER with duplicate-column tolerance (mirrors blob_hash above)
            // brings deployed DBs current. DEFAULT 0 = 2FA off (opt-in).
            if let Err(e) = conn.execute(
                "ALTER TABLE accounts ADD COLUMN mfa_enabled INTEGER DEFAULT 0",
                [],
            ) && !e.to_string().contains("duplicate column name")
            {
                return Err(e.into());
            }
            Ok(())
        })
        .await??;
        tracing::info!("Database migrations applied");
        Ok(())
    }

    /// Distinct lowercased FQDNs appearing in the `accounts.email`
    /// column. Used by the Umbrella Phase 2 startup reconciliation
    /// diagnostic (`maild.domains` rows vs. account-bearing domains).
    /// Also used for immediate submission From checks.
    ///
    /// The `instr` / `substr` split is SQLite-portable; lower() matches
    /// the substrate's lowercase-key invariant so set-difference works.
    /// Rows with no `@` are filtered with `email LIKE '%@%'`.
    pub async fn distinct_account_domains(&self) -> Result<BTreeSet<String>> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<BTreeSet<String>> {
            let conn = conn
                .lock()
                .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
            let mut stmt = conn.prepare(
                "SELECT DISTINCT lower(substr(email, instr(email, '@') + 1)) \
                 FROM accounts \
                 WHERE email LIKE '%@%' \
                 ORDER BY 1",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            let mut out = BTreeSet::new();
            for r in rows {
                out.insert(r?);
            }
            Ok(out)
        })
        .await?
    }
}

pub(crate) const SCHEMA: &str = r#"
-- Export bookkeeping lives in the global DB, not an MDS set. Retain rows
-- after mail/account deletion for future pin reconciliation; no delete hook.
CREATE TABLE IF NOT EXISTS attachment_refs (
    account_id INTEGER NOT NULL,
    item_id TEXT NOT NULL,
    message_hash TEXT NOT NULL,
    part TEXT NOT NULL,
    blob TEXT NOT NULL,
    size INTEGER NOT NULL CHECK(size >= 0),
    mime TEXT NOT NULL,
    name TEXT,
    origin TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(account_id, item_id, message_hash, part)
);
CREATE TABLE IF NOT EXISTS message_refs (
    account_id INTEGER NOT NULL,
    item_id TEXT NOT NULL,
    message_hash TEXT NOT NULL,
    blob TEXT NOT NULL,
    size INTEGER NOT NULL CHECK(size >= 0),
    mime TEXT NOT NULL,
    name TEXT,
    origin TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(account_id, item_id, message_hash)
);

-- accounts
CREATE TABLE IF NOT EXISTS accounts (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    email           TEXT UNIQUE NOT NULL,
    password        TEXT NOT NULL,
    name            TEXT,
    quota           INTEGER DEFAULT 0,
    spam_enabled    INTEGER DEFAULT 1,
    spam_threshold  REAL DEFAULT 0.5,
    mfa_enabled     INTEGER DEFAULT 0,
    allowed_recipients TEXT,
    send_rate INTEGER,
    chat INTEGER NOT NULL DEFAULT 1,
    chat_key TEXT,
    zone TEXT,
    created_at      TEXT DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS submission_rate (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    reserved_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_submission_rate ON submission_rate(account_id, reserved_at);

CREATE TABLE IF NOT EXISTS mail_chat_rate (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    reserved_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mail_chat_rate ON mail_chat_rate(account_id, reserved_at);

CREATE TABLE IF NOT EXISTS mail_chat_lookup_rate (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    looked_up_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mail_chat_lookup_rate ON mail_chat_lookup_rate(account_id, looked_up_at);

-- mailboxes
CREATE TABLE IF NOT EXISTS mailboxes (
    id              TEXT PRIMARY KEY,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    parent_id       TEXT REFERENCES mailboxes(id),
    role            TEXT,
    sort_order      INTEGER DEFAULT 0,
    UNIQUE(account_id, parent_id, name)
);

-- threads
CREATE TABLE IF NOT EXISTS threads (
    id              TEXT PRIMARY KEY,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE
);

-- blobs
CREATE TABLE IF NOT EXISTS blobs (
    id              TEXT PRIMARY KEY,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    size            INTEGER NOT NULL,
    hash            TEXT NOT NULL,
    created_at      TEXT DEFAULT (datetime('now'))
);

-- emails
CREATE TABLE IF NOT EXISTS emails (
    id              TEXT PRIMARY KEY,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    thread_id       TEXT NOT NULL REFERENCES threads(id),
    mailbox_ids     TEXT NOT NULL DEFAULT '[]',
    blob_id         TEXT NOT NULL REFERENCES blobs(id),
    size            INTEGER NOT NULL,
    received_at     TEXT NOT NULL DEFAULT (datetime('now')),
    message_id      TEXT,
    in_reply_to     TEXT,
    subject         TEXT,
    from_addr       TEXT,
    to_addr         TEXT,
    cc_addr         TEXT,
    date            TEXT,
    preview         TEXT,
    has_attachment   INTEGER DEFAULT 0,
    keywords        TEXT DEFAULT '{}',
    spam_score      REAL,
    spam_verdict    TEXT,
    created_at      TEXT DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_emails_account_received ON emails (account_id, received_at DESC);
CREATE INDEX IF NOT EXISTS idx_emails_thread ON emails (thread_id);
CREATE INDEX IF NOT EXISTS idx_emails_message_id ON emails (message_id);

-- changelog
CREATE TABLE IF NOT EXISTS changelog (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    object_type     TEXT NOT NULL,
    object_id       TEXT NOT NULL,
    change_type     TEXT NOT NULL,
    changed_at      TEXT DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_changelog_account_type ON changelog (account_id, object_type, id);

-- smtp_queue
-- `blob_id` (legacy): per-account UUID into the legacy `blobs` table;
-- retained for in-flight pre-Task-5.4b entries that drain through
-- `db::blob::load`. Phase 6 deletes both `blobs` and this column once
-- legacy callers are gone.
-- `blob_hash`: hex-encoded `mds::BlobHash` into the
-- shared CAS; new entries write only this. Reader (`smtp/delivery.rs`)
-- prefers `blob_hash` and falls back to `blob_id` for legacy rows.
CREATE TABLE IF NOT EXISTS smtp_queue (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    from_addr       TEXT NOT NULL,
    to_addrs        TEXT NOT NULL DEFAULT '[]',
    blob_id         TEXT REFERENCES blobs(id),
    blob_hash       TEXT,
    local_account_id INTEGER,
    attempts        INTEGER DEFAULT 0,
    next_retry      TEXT DEFAULT (datetime('now')),
    last_error      TEXT,
    created_at      TEXT DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_queue_retry ON smtp_queue (next_retry);

-- Durable recipient outcomes survive removal of the queue payload. Deliberately
-- no foreign key to smtp_queue: terminal receipts remain queryable on restart.
CREATE TABLE IF NOT EXISTS smtp_delivery (
    queue_id INTEGER,
    submission_id TEXT,
    recipient TEXT NOT NULL,
    target TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'queued'
        CHECK(status IN ('queued','delivered','deferred','bounced')),
    last_reply TEXT,
    rcpt_reply TEXT,
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE(queue_id, recipient, target),
    UNIQUE(submission_id, recipient, target)
);
CREATE INDEX IF NOT EXISTS idx_delivery_submission ON smtp_delivery(submission_id);

-- calendars
CREATE TABLE IF NOT EXISTS calendars (
    id              TEXT PRIMARY KEY,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    color           TEXT,
    description     TEXT,
    is_visible      INTEGER DEFAULT 1,
    default_alerts  TEXT,
    timezone        TEXT,
    sort_order      INTEGER DEFAULT 0,
    UNIQUE(account_id, name)
);

-- calendar_events
CREATE TABLE IF NOT EXISTS calendar_events (
    id              TEXT PRIMARY KEY,
    calendar_id     TEXT NOT NULL REFERENCES calendars(id) ON DELETE CASCADE,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    uid             TEXT NOT NULL,
    data            TEXT NOT NULL,
    title           TEXT,
    start_dt        TEXT,
    end_dt          TEXT,
    updated_at      TEXT DEFAULT (datetime('now')),
    UNIQUE(calendar_id, uid)
);

CREATE INDEX IF NOT EXISTS idx_events_account ON calendar_events (account_id);
CREATE INDEX IF NOT EXISTS idx_events_uid ON calendar_events (account_id, uid);
CREATE TABLE IF NOT EXISTS calendar_invitations (
    event_id TEXT PRIMARY KEY REFERENCES calendar_events(id) ON DELETE CASCADE,
    data TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_events_range ON calendar_events (calendar_id, start_dt, end_dt);
CREATE INDEX IF NOT EXISTS idx_calendar_event_get ON calendar_events (account_id, start_dt, id);

CREATE TABLE IF NOT EXISTS calendar_dav_etag (
    event_id TEXT PRIMARY KEY REFERENCES calendar_events(id) ON DELETE CASCADE,
    etag TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS calendar_item_kind_set (
    calendar_id TEXT PRIMARY KEY REFERENCES calendars(id) ON DELETE CASCADE,
    kinds INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS calendar_default_item_list (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    calendar_id TEXT NOT NULL REFERENCES calendars(id) ON DELETE CASCADE,
    PRIMARY KEY(account_id, kind)
) WITHOUT ROWID;

-- Rebuildable calendar indexes. The source document and DAV revision stay in calendar_events.
CREATE TABLE IF NOT EXISTS calendar_item_window (
    account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    zone_data TEXT NOT NULL,
    begin_at INTEGER NOT NULL,
    end_at INTEGER NOT NULL,
    scan_after TEXT NOT NULL DEFAULT '',
    ready INTEGER NOT NULL DEFAULT 0,
    max_duration INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS calendar_alarm (
    event_id TEXT PRIMARY KEY REFERENCES calendar_events(id) ON DELETE CASCADE,
    account_id INTEGER NOT NULL,
    first INTEGER NOT NULL,
    next INTEGER,
    until INTEGER,
    tries INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_alarm_get ON calendar_alarm(account_id, first);
CREATE INDEX IF NOT EXISTS idx_alarm_next ON calendar_alarm(next) WHERE next IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_alarm_expiry ON calendar_alarm(until) WHERE next IS NULL;
CREATE TABLE IF NOT EXISTS calendar_item_index (
    event_id TEXT PRIMARY KEY REFERENCES calendar_events(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    expansion TEXT NOT NULL,
    first_end INTEGER,
    last_end INTEGER,
    span INTEGER NOT NULL DEFAULT 0,
    retry_at INTEGER,
    retries INTEGER NOT NULL DEFAULT 0,
    participation TEXT,
    answer TEXT,
    hidden INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_calendar_item_expansion
    ON calendar_item_index(generation, expansion, event_id);
CREATE TABLE IF NOT EXISTS calendar_item_occurrence (
    event_id TEXT NOT NULL REFERENCES calendar_events(id) ON DELETE CASCADE,
    original TEXT NOT NULL,
    account_id INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    calendar_id TEXT NOT NULL,
    instant INTEGER NOT NULL,
    end_at INTEGER NOT NULL,
    written_start TEXT,
    written_duration TEXT,
    answer TEXT,
    open_invitation INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(event_id, original)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_calendar_item_instant
    ON calendar_item_occurrence(account_id, generation, instant, event_id, original, end_at, calendar_id);
CREATE INDEX IF NOT EXISTS idx_calendar_series_start
    ON calendar_item_occurrence(account_id, event_id, generation, instant, original);
CREATE INDEX IF NOT EXISTS idx_calendar_series_end
    ON calendar_item_occurrence(account_id, event_id, generation, end_at);
CREATE INDEX IF NOT EXISTS idx_calendar_item_end
    ON calendar_item_occurrence(account_id, generation, end_at, event_id);
CREATE TABLE IF NOT EXISTS calendar_item_person (
    event_id TEXT NOT NULL REFERENCES calendar_events(id) ON DELETE CASCADE,
    address TEXT NOT NULL,
    account_id INTEGER NOT NULL,
    PRIMARY KEY(event_id, address)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_calendar_item_person
    ON calendar_item_person(account_id, address, event_id);
CREATE TABLE IF NOT EXISTS calendar_item_pim (
    event_id TEXT NOT NULL REFERENCES calendar_events(id) ON DELETE CASCADE,
    account_id INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    kind TEXT NOT NULL,
    ahead INTEGER NOT NULL,
    at INTEGER NOT NULL,
    original TEXT,
    written_due TEXT,
    limited INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(event_id, ahead)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_calendar_item_pim_page
    ON calendar_item_pim(account_id, generation, ahead, at, kind, event_id);
CREATE INDEX IF NOT EXISTS idx_calendar_item_rebuild ON calendar_events(account_id, id);

-- addressbooks
CREATE TABLE IF NOT EXISTS addressbooks (
    id              TEXT PRIMARY KEY,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    description     TEXT,
    sort_order      INTEGER DEFAULT 0,
    UNIQUE(account_id, name)
);

-- contacts
CREATE TABLE IF NOT EXISTS contacts (
    id              TEXT PRIMARY KEY,
    addressbook_id  TEXT NOT NULL REFERENCES addressbooks(id) ON DELETE CASCADE,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    uid             TEXT NOT NULL,
    data            TEXT NOT NULL,
    full_name       TEXT,
    email           TEXT,
    company         TEXT,
    updated_at      TEXT DEFAULT (datetime('now')),
    UNIQUE(addressbook_id, uid)
);

CREATE INDEX IF NOT EXISTS idx_contacts_account ON contacts (account_id);
CREATE INDEX IF NOT EXISTS idx_contacts_name ON contacts (full_name);

-- DAV tombstones: when a calendar event / contact is deleted, its live
-- row (and thus its collection_id + uid) is gone, but RFC 6578
-- sync-collection must still report the removed member by href. A
-- tombstone, written in the same transaction as the delete, retains the
-- mapping object_id -> (collection_id, uid) so sync can rebuild the href.
CREATE TABLE IF NOT EXISTS dav_tombstones (
    object_id       TEXT PRIMARY KEY,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    object_type     TEXT NOT NULL,
    collection_id   TEXT NOT NULL,
    uid             TEXT NOT NULL,
    deleted_at      TEXT DEFAULT (datetime('now'))
);
CREATE INDEX IF NOT EXISTS idx_tombstones_acct ON dav_tombstones (account_id, object_type);

-- ContactCard updates can remove a DAV member without destroying the card.
-- Record each source href at the update's changelog position.
CREATE TABLE IF NOT EXISTS dav_contact_moves (
    change_id       INTEGER NOT NULL REFERENCES changelog(id) ON DELETE CASCADE,
    collection_id   TEXT NOT NULL,
    uid             TEXT NOT NULL,
    PRIMARY KEY (change_id, collection_id, uid)
);

-- FTS5 for email search
CREATE VIRTUAL TABLE IF NOT EXISTS emails_fts USING fts5(
    subject, preview, from_addr, content=emails, content_rowid=rowid
);

-- email_submissions — JMAP EmailSubmission tracking
-- Native Bus at-most-once admission. NULL receipt is deliberately uncertain:
-- restart/retry must not repeat external side effects after reservation.
CREATE TABLE IF NOT EXISTS bus_submissions (
    account TEXT NOT NULL,
    actor TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    receipt TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (account, operation_id)
);

CREATE TABLE IF NOT EXISTS email_submissions (
    id              TEXT PRIMARY KEY,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    email_id        TEXT NOT NULL,
    identity_id     TEXT,
    authenticated   INTEGER NOT NULL DEFAULT 0,
    submission_key  TEXT,
    payload_hash    TEXT,
    envelope_from   TEXT NOT NULL,
    envelope_to     TEXT NOT NULL DEFAULT '[]',
    send_at         TEXT NOT NULL DEFAULT (datetime('now')),
    undo_status     TEXT NOT NULL DEFAULT 'final',
    delivery_status TEXT NOT NULL DEFAULT '{}',
    queue_id        INTEGER,
    created_at      TEXT DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_submissions_account ON email_submissions (account_id);
CREATE INDEX IF NOT EXISTS idx_submissions_created ON email_submissions (created_at);

CREATE TABLE IF NOT EXISTS scheduled_submissions (
    id TEXT PRIMARY KEY REFERENCES email_submissions(id) ON DELETE CASCADE,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    due_ms INTEGER NOT NULL,
    snapshot BLOB,
    filing TEXT NOT NULL,
    parameters TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    phase TEXT NOT NULL DEFAULT 'held',
    hold_reason TEXT,
    filing_pending INTEGER NOT NULL DEFAULT 0,
    filing_retry_ms INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_scheduled_due ON scheduled_submissions(due_ms,id)
    WHERE phase='held' AND hold_reason IS NULL;
CREATE INDEX IF NOT EXISTS idx_scheduled_account ON scheduled_submissions(account_id,phase);
CREATE INDEX IF NOT EXISTS idx_scheduled_filing ON scheduled_submissions(filing_retry_ms,id)
    WHERE filing_pending=1;
CREATE TABLE IF NOT EXISTS scheduled_item_summary (
    submission_id TEXT PRIMARY KEY REFERENCES scheduled_submissions(id) ON DELETE CASCADE,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    summary TEXT NOT NULL,
    search_text TEXT NOT NULL
);

-- Payload lifetime follows the existing queue, including operator cancellation.
CREATE TABLE IF NOT EXISTS scheduled_queue_payloads (
    id TEXT PRIMARY KEY,
    data BLOB NOT NULL,
    owner_account_id INTEGER,
    source_queue_id INTEGER REFERENCES smtp_queue(id) ON DELETE SET NULL
);
CREATE INDEX IF NOT EXISTS idx_scheduled_redirect_source ON scheduled_queue_payloads(source_queue_id);
CREATE INDEX IF NOT EXISTS idx_scheduled_payload_owner ON scheduled_queue_payloads(owner_account_id);
CREATE TABLE IF NOT EXISTS scheduled_queue_links (
    queue_id INTEGER PRIMARY KEY REFERENCES smtp_queue(id) ON DELETE CASCADE,
    payload_id TEXT NOT NULL REFERENCES scheduled_queue_payloads(id)
);
CREATE INDEX IF NOT EXISTS idx_scheduled_queue_payload ON scheduled_queue_links(payload_id);
CREATE TRIGGER IF NOT EXISTS scheduled_queue_retired
AFTER DELETE ON scheduled_queue_links
BEGIN
    DELETE FROM scheduled_queue_payloads WHERE id=OLD.payload_id AND source_queue_id IS NULL
        AND NOT EXISTS(SELECT 1 FROM scheduled_submissions WHERE id=OLD.payload_id AND filing_pending=1)
        AND NOT EXISTS(SELECT 1 FROM scheduled_queue_links WHERE payload_id=OLD.payload_id);
END;
CREATE TRIGGER IF NOT EXISTS scheduled_filing_owner_deleted
AFTER DELETE ON scheduled_submissions
WHEN OLD.filing_pending=1
BEGIN
    DELETE FROM scheduled_queue_payloads WHERE id=OLD.id
        AND NOT EXISTS(SELECT 1 FROM scheduled_queue_links WHERE payload_id=OLD.id);
END;
CREATE TRIGGER IF NOT EXISTS scheduled_redirect_source_retired
AFTER UPDATE OF source_queue_id ON scheduled_queue_payloads
WHEN NEW.source_queue_id IS NULL
BEGIN
    DELETE FROM scheduled_queue_payloads WHERE id=NEW.id
        AND NOT EXISTS(SELECT 1 FROM scheduled_queue_links WHERE payload_id=NEW.id);
END;

CREATE TABLE IF NOT EXISTS scheduled_submission_history (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL,
    action TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    due_ms INTEGER NOT NULL,
    reason TEXT
);
CREATE INDEX IF NOT EXISTS idx_scheduled_history_age ON scheduled_submission_history(at_ms);
CREATE INDEX IF NOT EXISTS idx_scheduled_history_submission ON scheduled_submission_history(id,at_ms);

CREATE TRIGGER IF NOT EXISTS scheduled_account_deleted
BEFORE DELETE ON accounts
BEGIN
    INSERT INTO scheduled_submission_history(id,action,at_ms,due_ms,reason)
        SELECT id,'stopped',unixepoch()*1000,due_ms,'account deleted'
        FROM scheduled_submissions WHERE account_id=OLD.id AND phase='held';
END;

-- vacation_responses — JMAP VacationResponse (RFC 8621 §8)
CREATE TABLE IF NOT EXISTS vacation_responses (
    id              TEXT PRIMARY KEY DEFAULT 'singleton',
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    is_enabled      INTEGER NOT NULL DEFAULT 0,
    from_date       TEXT,
    to_date         TEXT,
    subject         TEXT,
    text_body       TEXT,
    html_body       TEXT,
    UNIQUE(account_id)
);

-- vacation_replies — per-(account, sender) auto-reply dedup (RFC 3834
-- §2: at most one response per sender per period, here 7 days). Bounds
-- the backscatter/reflection amplification a forged MAIL FROM could
-- otherwise farm out of an enabled vacation responder (2026-07 audit).
CREATE TABLE IF NOT EXISTS vacation_replies (
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    sender          TEXT NOT NULL,
    sent_at         TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (account_id, sender)
);

-- account_tokens — opaque bearer tokens for JMAP auth (SSR PIM Phase 2).
-- The plaintext token (32 random bytes, base64url-no-pad) is returned ONCE
-- at issue and never stored; only its SHA-256 (hex) lives here, so a DB
-- read cannot reconstruct a usable credential. Lookup is by `token_hash`
-- (the index key derived from the presented token). Revoke sets
-- `revoked_at` rather than deleting the row, preserving an audit trail.
-- A row authorises `/jmap` while `revoked_at IS NULL AND expires_at >
-- datetime('now')`. Multiple rows per account = multi-device.
CREATE TABLE IF NOT EXISTS account_tokens (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    token_hash      TEXT UNIQUE NOT NULL,
    label           TEXT,
    issued_at       TEXT NOT NULL DEFAULT (datetime('now')),
    expires_at      TEXT NOT NULL,
    revoked_at      TEXT
);

CREATE INDEX IF NOT EXISTS idx_account_tokens_account ON account_tokens (account_id);
"#;

#[cfg(test)]
mod queue_migration_tests {
    #[tokio::test]
    async fn older_scheduled_submissions_keep_sign_in_provenance() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = super::Db::connect(
            tmp.path().join("mail.db").to_str().unwrap(),
            tmp.path().to_str().unwrap(),
        )
        .await?;
        {
            let conn = db.conn.lock().unwrap();
            conn.execute_batch(super::SCHEMA)?;
            conn.execute_batch(
                "ALTER TABLE email_submissions DROP COLUMN authenticated;
                 INSERT INTO accounts(id,email,password) VALUES(1,'alice@example.org','hash');
                 INSERT INTO email_submissions(id,account_id,email_id,envelope_from)
                 VALUES('held',1,'m1','alice@example.org'),('plain',1,'m2','alice@example.org');
                 INSERT INTO scheduled_submissions(id,account_id,due_ms,filing,parameters,thread_id)
                 VALUES('held',1,0,'{}','{}','t1');",
            )?;
        }
        let authenticated = |id: &str| {
            db.conn.lock().unwrap().query_row(
                "SELECT authenticated FROM email_submissions WHERE id=?1",
                [id],
                |row| row.get::<_, bool>(0),
            )
        };
        db.migrate().await?;
        assert!(authenticated("held")?);
        assert!(!authenticated("plain")?);
        db.conn.lock().unwrap().execute(
            "UPDATE email_submissions SET authenticated=0 WHERE id='held'",
            [],
        )?;
        db.migrate().await?;
        assert!(!authenticated("held")?);
        Ok(())
    }

    #[tokio::test]
    async fn existing_mailboxes_default_to_chat_on() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = super::Db::connect(
            tmp.path().join("mail.db").to_str().unwrap(),
            tmp.path().to_str().unwrap(),
        )
        .await?;
        {
            let conn = db.conn.lock().unwrap();
            conn.execute_batch(super::SCHEMA)?;
            conn.execute_batch(
                "ALTER TABLE accounts DROP COLUMN chat;
                 INSERT INTO accounts(email,password) VALUES('alice@example.com','hash');",
            )?;
        }
        db.migrate().await?;
        let conn = db.conn.lock().unwrap();
        assert!(conn.query_row("SELECT chat FROM accounts", [], |r| r.get::<_, bool>(0))?);
        Ok(())
    }

    #[tokio::test]
    async fn populated_main_schema_gets_audit_and_index() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = super::Db::connect(
            tmp.path().join("mail.db").to_str().unwrap(),
            tmp.path().to_str().unwrap(),
        )
        .await?;
        {
            let conn = db.conn.lock().unwrap();
            // SCHEMA is byte-identical to main 11231135c6e8. The audit and
            // cleanup tables are additive migrations outside that base schema.
            conn.execute_batch(super::SCHEMA)?;
            conn.execute_batch("INSERT INTO smtp_queue(id,from_addr,to_addrs) VALUES(42,'sender@example.org','[\"remote@example.net\"]'); PRAGMA user_version=999;")?;
        }
        db.migrate().await?;
        db.conn.lock().unwrap().execute("INSERT INTO smtp_delivery(queue_id,recipient,target,status) VALUES(42,'pending@example.net','','queued')",[])?;
        db.conn.lock().unwrap().execute_batch("CREATE TRIGGER no_repeat_domain_backfill BEFORE UPDATE OF recipient_domain ON smtp_delivery BEGIN SELECT RAISE(ABORT,'backfill repeated'); END;")?;
        db.migrate().await?;
        let conn = db.conn.lock().unwrap();
        assert_eq!(
            conn.query_row("SELECT id FROM smtp_queue", [], |r| r.get::<_, i64>(0))?,
            42
        );
        conn.execute(
            "INSERT INTO smtp_queue_audit(queue_id,actor,action) VALUES(42,'test','cancel')",
            [],
        )?;
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_smtp_queue_audit_queue'",[],|r|r.get::<_,i64>(0))?,1);
        Ok(())
    }
}
