// SPDX-License-Identifier: MIT OR Apache-2.0

//! Local chat sidecars. A receipt remains after its message is expunged.

use super::files::ChatFile;
use super::*;
use serde::Serialize;

pub(super) mod addresses;
mod item;
mod mixed;
mod people;
mod recovery;
mod view;
pub(crate) use item::{PastFilter, PastItems};
pub(crate) use mixed::{MixedMode, MixedQuery, PeerSummary};
#[cfg(test)]
pub(crate) use mixed::{MixedPage, PEER_LOOKUPS};
pub(crate) use view::{ChatPatch, LineWindow, PatchError, utc_date};

const GROUP_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mail_chat_mesh (
    chat_id TEXT NOT NULL, seq INTEGER NOT NULL, home TEXT NOT NULL, nonce TEXT NOT NULL,
    tag TEXT NOT NULL, request TEXT, created INTEGER NOT NULL, PRIMARY KEY(chat_id,seq)
);
CREATE TABLE IF NOT EXISTS mail_chat_dividers (
    chat_id TEXT NOT NULL, tag TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY(chat_id,tag)
);
CREATE TABLE IF NOT EXISTS mail_chat_withdrawals (
    chat_id TEXT NOT NULL, seq INTEGER NOT NULL, member_key TEXT NOT NULL,
    PRIMARY KEY(chat_id,seq,member_key)
);
CREATE TABLE IF NOT EXISTS mail_chat_links (
    chat_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS mail_chat_line_info (
    chat_id TEXT NOT NULL, seq INTEGER NOT NULL, sender TEXT NOT NULL,
    sent_id TEXT NOT NULL, revision INTEGER, event TEXT, request TEXT,
    reason TEXT, copies INTEGER, PRIMARY KEY(chat_id,seq)
);
CREATE UNIQUE INDEX IF NOT EXISTS mail_group_request
    ON mail_chat_line_info(sent_id) WHERE request IS NOT NULL;
CREATE TABLE IF NOT EXISTS mail_chat_copies (
    chat_id TEXT NOT NULL, seq INTEGER NOT NULL, member_key TEXT NOT NULL,
    state TEXT NOT NULL, PRIMARY KEY(chat_id,member_key,seq)
);
-- Older versions insert four unnamed values into mail_chat_copies.
CREATE TABLE IF NOT EXISTS mail_chat_attempts (
    chat_id TEXT NOT NULL, seq INTEGER NOT NULL, member_key TEXT NOT NULL,
    flight INTEGER, tries INTEGER NOT NULL DEFAULT 0, reason TEXT,
    flight_seq INTEGER NOT NULL DEFAULT 0, refused INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(chat_id,member_key,seq)
);
CREATE TABLE IF NOT EXISTS mail_chat_peer_notifications (
    chat_id TEXT PRIMARY KEY, seq INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS mail_group_waiting
    ON mail_chat_copies(chat_id,member_key,seq) WHERE state='waiting';";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mail_chats (
    chat_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL DEFAULT 'pair',
    peer_key TEXT NOT NULL,
    topic TEXT NOT NULL DEFAULT '',
    last_seq INTEGER NOT NULL DEFAULT 0,
    muted INTEGER NOT NULL DEFAULT 0,
    archived_seq INTEGER NOT NULL DEFAULT 0,
    newest_seq INTEGER NOT NULL DEFAULT 0,
    newest_at INTEGER,
    unread INTEGER NOT NULL DEFAULT 0,
    starred INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER NOT NULL DEFAULT 0,
    my_address TEXT,
    peer_address TEXT
);
CREATE TABLE IF NOT EXISTS mail_chat_lines (
    chat_id TEXT NOT NULL REFERENCES mail_chats(chat_id),
    seq INTEGER NOT NULL,
    line_id TEXT NOT NULL,
    item_id TEXT UNIQUE REFERENCES item(id) ON DELETE SET NULL,
    mine INTEGER NOT NULL,
    state TEXT NOT NULL,
    PRIMARY KEY (chat_id, seq),
    UNIQUE (chat_id, mine, line_id)
);
CREATE TABLE IF NOT EXISTS mail_chat_box (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    container_id TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS mail_chat_stuck ON mail_chat_lines(chat_id,seq DESC)
    WHERE mine=1 AND state IN ('waiting','failed') AND item_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS mail_chat_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL
);";

// NULLs represent mailbox addresses.
const STANDING_INDEX: &str = "
CREATE UNIQUE INDEX IF NOT EXISTS mail_chats_standing
    ON mail_chats(peer_key, COALESCE(my_address,''), COALESCE(peer_address,''))
    WHERE kind = 'pair' AND topic = '';";

pub(crate) fn create_schema(db: &rusqlite::Connection) -> mds::Result<()> {
    db.execute_batch(SCHEMA).map_err(sql)?;
    ensure_newest_at(db)?;
    db.execute_batch(STANDING_INDEX).map_err(sql)?;
    db.execute_batch(recovery::INDEX).map_err(sql)?;
    db.execute_batch(GROUP_SCHEMA).map_err(sql)?;
    ensure_attempt_provenance(db)
}

fn ensure_attempt_provenance(db: &rusqlite::Connection) -> mds::Result<()> {
    if !has_attempt_provenance(db)? {
        // Carry forward the terminal receiver reasons stored by older
        // versions. The copy and dispatch count must agree with the reason.
        db.execute_batch(
            "ALTER TABLE mail_chat_attempts ADD COLUMN flight_seq INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE mail_chat_attempts ADD COLUMN refused INTEGER NOT NULL DEFAULT 0;
             UPDATE mail_chat_attempts AS a SET refused=1 WHERE tries=1
             AND reason IN ('tooLarge','gone','unavailable','chatDisabled','dividerGone',
                            'record','sender','receiver','ended','withdrawn')
             AND EXISTS (SELECT 1 FROM mail_chat_copies c
                         WHERE c.chat_id=a.chat_id AND c.seq=a.seq AND c.member_key=a.member_key
                         AND c.state IN ('dropped','gone'));",
        )
        .map_err(sql)?;
    }
    Ok(())
}

fn has_attempt_provenance(db: &rusqlite::Connection) -> mds::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('mail_chat_attempts') WHERE name='refused')",
        [],
        |row| row.get(0),
    )
    .map_err(sql)
}

fn has_newest_at(db: &rusqlite::Connection) -> mds::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('mail_chats') WHERE name='newest_at')",
        [],
        |row| row.get(0),
    )
    .map_err(sql)
}

fn ensure_newest_at(db: &rusqlite::Connection) -> mds::Result<()> {
    if !has_newest_at(db)? {
        db.execute_batch(&format!(
            "ALTER TABLE mail_chats ADD COLUMN newest_at INTEGER;
            UPDATE mail_chats SET newest_at=(SELECT i.received_at FROM mail_chat_lines l
                JOIN item i ON i.id=l.item_id WHERE l.chat_id=mail_chats.chat_id AND {VISIBLE}
                ORDER BY l.seq DESC LIMIT 1);"
        ))
        .map_err(sql)?;
    }
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS mail_chats_newest_at ON mail_chats(newest_at,chat_id)
        WHERE newest_at IS NOT NULL AND (archived_seq=0 OR last_seq>archived_seq)",
    )
    .map_err(sql)
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static LAST_CHAT_COMMIT: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

pub(crate) const VISIBLE: &str = "
    EXISTS(SELECT 1 FROM membership WHERE item_id=l.item_id)
    AND NOT EXISTS(
        SELECT 1 FROM membership m JOIN container c ON c.id=m.container_id
        WHERE m.item_id=l.item_id AND json_extract(c.attrs,'$.special_use')='\\Trash'
    )";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatEvent {
    pub account_id: String,
    pub chat_id: String,
    pub seq: i64,
    pub what: &'static str,
    pub notify: bool,
}

#[derive(Default)]
pub(super) struct ChatChanges {
    pub events: Vec<ChatEvent>,
    pub only_chat: bool,
    /// A line lost its message, and files went with it.
    pub released: bool,
    pub state: Option<i64>,
}

pub(crate) const CHAT_EVENT_LIMIT: i64 = 32;

// Capture line identity before a last-membership removal clears item_id.
// TEMP objects belong to the connection, and their writes roll back along
// with the mail transaction. Old binaries never run these triggers.
pub(super) fn watch_mutations(db: &rusqlite::Connection) -> mds::Result<()> {
    item::ensure_order_index(db)?;
    if !has_schema(db)? {
        return Ok(());
    }
    if db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_temp_schema WHERE name='mail_chat_pending')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .map_err(sql)?
    {
        return Ok(());
    }
    ensure_newest_at(db)?;
    db.execute_batch("
        CREATE TEMP TABLE mail_chat_pending (
            chat_id TEXT NOT NULL, seq INTEGER NOT NULL, item_id TEXT,
            kind INTEGER NOT NULL, notify INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(chat_id,seq,kind)
        );
        CREATE INDEX mail_chat_pending_item ON mail_chat_pending(item_id);
        CREATE TEMP TRIGGER chat_membership AFTER INSERT ON main.set_change BEGIN
            INSERT OR IGNORE INTO mail_chat_pending(chat_id,seq,item_id,kind)
            SELECT chat_id,seq,item_id,CASE NEW.kind WHEN 'METADATA_CHANGED' THEN 1 ELSE 2 END
            FROM mail_chat_lines WHERE item_id=NEW.item_id;
        END;
        CREATE TEMP TRIGGER chat_new AFTER INSERT ON main.mail_chat_lines BEGIN
            INSERT INTO mail_chat_pending VALUES(NEW.chat_id,NEW.seq,NEW.item_id,2,NOT NEW.mine);
        END;
        CREATE TEMP TRIGGER chat_state AFTER UPDATE OF state ON main.mail_chat_lines
        WHEN OLD.state<>NEW.state BEGIN
            INSERT OR IGNORE INTO mail_chat_pending(chat_id,seq,item_id,kind)
            VALUES(NEW.chat_id,NEW.seq,NEW.item_id,3);
        END;
        CREATE TEMP TRIGGER chat_properties AFTER UPDATE OF muted,archived_seq,starred ON main.mail_chats
        WHEN OLD.muted<>NEW.muted OR OLD.archived_seq<>NEW.archived_seq OR OLD.starred<>NEW.starred BEGIN
            INSERT OR IGNORE INTO mail_chat_pending(chat_id,seq,kind) VALUES(NEW.chat_id,0,1);
        END;
        CREATE TEMP TRIGGER chat_trash_role AFTER UPDATE OF attrs ON main.container
        WHEN COALESCE(json_extract(OLD.attrs,'$.special_use')='\\Trash',0)
          <> COALESCE(json_extract(NEW.attrs,'$.special_use')='\\Trash',0) BEGIN
            INSERT OR IGNORE INTO mail_chat_pending(chat_id,seq,item_id,kind)
            SELECT l.chat_id,l.seq,l.item_id,2 FROM membership m
            JOIN mail_chat_lines l ON l.item_id=m.item_id WHERE m.container_id=NEW.id;
        END;
    ").map_err(sql)?;
    // An older maild has no triggers, so its changes left the counts as they
    // were. Any chat that differs goes the way of an ordinary change.
    db.execute(
        &format!(
            "WITH tally AS MATERIALIZED (
                SELECT l.chat_id, MAX(l.seq) newest,
                    SUM(NOT l.mine AND NOT EXISTS(
                        SELECT 1 FROM membership m WHERE m.item_id=l.item_id AND m.flags & ?1 <> 0
                    )) unread
                FROM mail_chat_lines l WHERE {VISIBLE} GROUP BY l.chat_id
             )
             INSERT INTO mail_chat_pending(chat_id,seq,item_id,kind)
             SELECT c.chat_id,0,'',1 FROM mail_chats c LEFT JOIN tally t USING(chat_id)
             LEFT JOIN mail_chat_lines n ON n.chat_id=c.chat_id AND n.seq=t.newest
             LEFT JOIN item i ON i.id=n.item_id
             WHERE c.newest_seq<>COALESCE(t.newest,0) OR c.unread<>COALESCE(t.unread,0)
                OR c.newest_at IS NOT i.received_at"
        ),
        [Flags::SEEN],
    )
    .map_err(sql)?;
    Ok(())
}

/// Recount affected chats and take the events out of the transaction.
/// The caller publishes them after the commit succeeds.
pub(super) fn finish_mutations(
    db: &rusqlite::Connection,
    account: AccountId,
    before: Option<&(u64, String)>,
    after: Option<&(u64, String)>,
) -> mds::Result<ChatChanges> {
    if !has_schema(db)?
        || !db
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM mail_chat_pending)")
            .map_err(sql)?
            .query_row([], |row| row.get::<_, bool>(0))
            .map_err(sql)?
    {
        return Ok(ChatChanges::default());
    }
    let mut stmt = db
        .prepare_cached(
            "WITH bulk AS MATERIALIZED (
                SELECT chat_id,MAX(notify) notify FROM mail_chat_pending
                GROUP BY chat_id HAVING COUNT(*)>?1
             ), events AS (
                SELECT p.chat_id,p.seq,p.kind,p.notify
                FROM mail_chat_pending p LEFT JOIN bulk USING(chat_id)
                WHERE bulk.chat_id IS NULL AND (p.kind<>1 OR p.seq=0 OR NOT EXISTS(
                    SELECT 1 FROM mail_chat_pending other
                    WHERE other.chat_id=p.chat_id AND other.seq=p.seq AND other.kind=2
                ))
                UNION ALL SELECT chat_id,0,4,notify FROM bulk
             )
             SELECT e.chat_id,COALESCE(NULLIF(e.seq,0),c.last_seq),e.kind,e.notify AND NOT c.muted
             FROM events e JOIN mail_chats c USING(chat_id)
             ORDER BY e.chat_id,e.seq,e.kind",
        )
        .map_err(sql)?;
    let events = stmt
        .query_map([CHAT_EVENT_LIMIT], |row| {
            Ok(ChatEvent {
                account_id: account.to_string(),
                chat_id: row.get(0)?,
                seq: row.get(1)?,
                what: match row.get::<_, i64>(2)? {
                    2 => "line",
                    3 => "state",
                    // Too many to name each: read the open pane again.
                    4 => "lines",
                    _ => "chat",
                },
                notify: row.get(3)?,
            })
        })
        .map_err(sql)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql)?;
    if events.is_empty() {
        return Ok(ChatChanges::default());
    }

    db.execute(&format!(
        "WITH tally AS MATERIALIZED (
            SELECT l.chat_id, MAX(l.seq) newest,
                SUM(NOT l.mine AND NOT EXISTS(
                    SELECT 1 FROM membership m WHERE m.item_id=l.item_id AND m.flags & ?1 <> 0
                )) unread
            FROM mail_chat_lines l
            WHERE l.chat_id IN (SELECT chat_id FROM mail_chat_pending WHERE item_id IS NOT NULL AND kind IN (1,2))
              AND {VISIBLE}
            GROUP BY l.chat_id
         )
         UPDATE mail_chats SET
             newest_seq=COALESCE((SELECT newest FROM tally WHERE tally.chat_id=mail_chats.chat_id),0),
             newest_at=(SELECT i.received_at FROM tally t JOIN mail_chat_lines l ON l.chat_id=t.chat_id AND l.seq=t.newest
                         JOIN item i ON i.id=l.item_id WHERE t.chat_id=mail_chats.chat_id),
             unread=COALESCE((SELECT unread FROM tally WHERE tally.chat_id=mail_chats.chat_id),0)
         WHERE chat_id IN (SELECT chat_id FROM mail_chat_pending WHERE item_id IS NOT NULL AND kind IN (1,2))"
    ), [Flags::SEEN]).map_err(sql)?;
    let state = bump_chat_state(db)?;

    let only_chat =
        if let (Some((email_before, mailbox_before)), Some((_, mailbox_after))) = (before, after) {
            let lifecycle = |token: &str| {
                token
                    .split_once(':')
                    .and_then(|(n, _)| n.parse::<i64>().ok())
                    .unwrap_or(0)
            };
            db.query_row(
                "SELECT NOT EXISTS(
                SELECT 1 FROM set_change s WHERE s.set_change_seq>?1
                  AND NOT EXISTS(SELECT 1 FROM mail_chat_pending p WHERE p.item_id=s.item_id)
             ) AND NOT EXISTS(
                SELECT 1 FROM container_change_set s WHERE s.container_change_set_seq>?2
                  AND s.container_change_set_seq<=?3
                  AND (s.kind<>'CONTAINER_CREATED' OR (
                    NOT EXISTS(SELECT 1 FROM mail_chat_box b WHERE b.container_id=s.container_id)
                    AND NOT EXISTS(
                        SELECT 1 FROM container c WHERE c.id=s.container_id
                          AND json_extract(c.attrs,'$.special_use')='\\Trash'
                    )
                  ))
             )",
                params![
                    *email_before as i64,
                    lifecycle(mailbox_before),
                    lifecycle(mailbox_after)
                ],
                |row| row.get(0),
            )
            .map_err(sql)?
        } else {
            false
        };
    let released = files::drop_dead_lines(db, true)?;
    db.execute("DELETE FROM mail_chat_pending", [])
        .map_err(sql)?;
    Ok(ChatChanges {
        events,
        only_chat,
        released,
        state: Some(state),
    })
}

fn bump_chat_state(db: &rusqlite::Connection) -> mds::Result<i64> {
    db.prepare_cached(
        "INSERT INTO mail_chat_state(id,revision) VALUES(1,1)
         ON CONFLICT(id) DO UPDATE SET revision=revision+1 RETURNING revision",
    )
    .map_err(sql)?
    .query_row([], |row| row.get(0))
    .map_err(sql)
}

#[derive(Debug)]
pub(crate) enum Refusal {
    RemoteFiles,
    Peer(String, String),
    Recipient,
    ChatDisabled,
    Discarded,
    OlderLine,
    DifferentText,
    DifferentFiles,
    Files,
    Blocked,
    TooLarge,
    OverQuota,
    Rate,
    AmbiguousLine,
    Left,
    Full,
    DifferentRequest,
    InvalidGroup,
    DeletedChange,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RemoteFiles => "remoteFiles",
            Self::Peer(code, _) => code,
            Self::Recipient => "Chat is unavailable for this recipient. Write an email instead.",
            Self::ChatDisabled => "This mailbox has chat turned off. Email still reaches it.",
            Self::Discarded => "This line was discarded.",
            Self::OlderLine => "Only your newest line can be retried.",
            Self::DifferentText => "This lineId is already used with different text.",
            Self::DifferentFiles => "This lineId is already used with different files.",
            // One answer for every fault, so that it says nothing about a
            // file that somebody else has.
            Self::Files => "Name up to 10 files that you uploaded or can see in a chat.",
            Self::Blocked => "Retry the previous line first.",
            Self::TooLarge => "Chat line is too large. Write an email instead.",
            Self::OverQuota => "Account mail quota exceeded.",
            Self::Rate => "Chat is limited to 60 lines a minute.",
            Self::Left => "You have left this group. Start a linked chat instead.",
            Self::Full => "Six people at most. Start a new group or a linked chat with parentId.",
            Self::DifferentRequest => "This lineId was used for a different request.",
            Self::DeletedChange => "The line was deleted before the change was made.",
            Self::InvalidGroup => {
                "Supply a group or one change. Use parentId to add and remove together."
            }
            Self::AmbiguousLine => "Use the chat id to retry this lineId.",
        })
    }
}

impl std::error::Error for Refusal {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LineState {
    Waiting,
    Delivered,
    Failed,
    #[serde(rename = "failed")]
    ChatDisabled,
}

impl LineState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::ChatDisabled => "chatDisabled",
        }
    }
}

impl rusqlite::types::FromSql for LineState {
    fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        match value.as_str()? {
            "waiting" => Ok(Self::Waiting),
            "delivered" => Ok(Self::Delivered),
            "failed" => Ok(Self::Failed),
            "chatDisabled" => Ok(Self::ChatDisabled),
            _ => Err(rusqlite::types::FromSqlError::Other(
                "invalid chat line state".into(),
            )),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Chat {
    pub id: String,
    pub peer_key: String,
    pub topic: String,
    pub addresses: PairAddresses,
}

impl Chat {
    fn stored_peer_key(&self) -> std::borrow::Cow<'_, str> {
        stored_peer_key(&self.peer_key, &self.addresses)
    }

    pub(crate) fn for_peer(&self, sender_key: &str) -> Self {
        Self {
            id: self.id.clone(),
            peer_key: sender_key.into(),
            topic: self.topic.clone(),
            addresses: PairAddresses {
                mine: self.addresses.theirs.clone(),
                theirs: self.addresses.mine.clone(),
            },
        }
    }
}

fn stored_peer_key<'a>(key: &'a str, addresses: &PairAddresses) -> std::borrow::Cow<'a, str> {
    if addresses == &PairAddresses::default() {
        key.into()
    } else {
        format!("alias:{key}").into()
    }
}

fn mailbox_key(mut stored: String) -> String {
    if stored.starts_with("alias:") {
        return stored.split_off("alias:".len());
    }
    stored
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) struct PairAddresses {
    pub mine: Option<String>,
    pub theirs: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Line {
    pub id: String,
    pub chat_id: String,
    pub seq: i64,
    pub line_id: String,
    pub state: LineState,
}

pub(crate) struct StoredLine {
    pub line: Line,
    pub blob: BlobHash,
    pub files: Vec<ChatFile>,
}

fn sql(error: rusqlite::Error) -> mds::Error {
    mds::Error::Other(error.to_string())
}

fn has_schema(db: &rusqlite::Connection) -> mds::Result<bool> {
    db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='mail_chats')",
    )
    .map_err(sql)?
    .query_row([], |row| row.get(0))
    .map_err(sql)
}

fn has_start_date(db: &rusqlite::Connection) -> mds::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('mail_chats') WHERE name='started_at')",
        [],
        |row| row.get(0),
    )
    .map_err(sql)
}

fn has_pair_addresses(db: &rusqlite::Connection) -> mds::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('mail_chats') WHERE name='my_address')",
        [],
        |r| r.get(0),
    )
    .map_err(sql)
}

fn mailbox(tx: &mut mds::SqliteSetTx<'_>) -> mds::Result<ContainerId> {
    let id: Option<String> = tx
        .tx()
        .query_row(
            "SELECT c.id FROM mail_chat_box b JOIN container c ON c.id=b.container_id WHERE b.id=1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    if let Some(id) = id {
        return parse_container_id(&id);
    }

    let named: Option<String> = tx
        .tx()
        .query_row(
            "SELECT id FROM container WHERE parent_id IS NULL AND name='Chat'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    let id = match named {
        Some(id) => parse_container_id(&id)?,
        None => {
            let attrs = ContainerAttrs {
                special_use: None,
                subscribed: false,
                extra: serde_json::json!({}),
            };
            let id = tx.create_container_named(None, "Chat", &attrs)?;
            imap_allocate_uidvalidity(tx.tx(), &id)?;
            id
        }
    };
    tx.tx()
        .execute(
            "INSERT INTO mail_chat_box(id,container_id) VALUES (1,?1)
         ON CONFLICT(id) DO UPDATE SET container_id=excluded.container_id",
            [id.0.to_string()],
        )
        .map_err(sql)?;
    Ok(id)
}

fn parse_container_id(id: &str) -> mds::Result<ContainerId> {
    Uuid::parse_str(id)
        .map(ContainerId)
        .map_err(|err| mds::Error::Other(err.to_string()))
}

fn blocked(db: &rusqlite::Connection, chat_id: &str) -> mds::Result<bool> {
    db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM mail_chat_lines l
            WHERE l.chat_id=?1 AND l.mine=1 AND l.state IN ('waiting','failed')
              AND EXISTS(SELECT 1 FROM membership m WHERE m.item_id=l.item_id)
              AND NOT EXISTS(
                SELECT 1 FROM membership m JOIN container c ON c.id=m.container_id
                WHERE m.item_id=l.item_id AND json_extract(c.attrs, '$.special_use')=?2
              )
         )",
        params![chat_id, SPECIAL_USE_TRASH],
        |row| row.get(0),
    )
    .map_err(sql)
}

impl SqliteMailStore {
    pub(crate) fn group_changed(&self, account: i32, id: &str) {
        self.chat_view_changed(account, Some(id));
    }

    pub(crate) fn chat_view_changed(&self, account: i32, id: Option<&str>) {
        let state = self.mds.with_set_tx(&account_id_to_setid(account), |tx| {
            if has_schema(tx.tx())? {
                return bump_chat_state(tx.tx()).map(Some);
            }
            Ok(None)
        });
        let state = match state {
            Ok(state) => state,
            Err(mds::Error::SetNotFound(_)) => None,
            Err(error) => {
                tracing::warn!(account, %error, "could not advance group chat state");
                None
            }
        };
        self.push_states(
            account,
            (0, String::new()),
            (0, String::new()),
            false,
            ChatChanges {
                events: id
                    .map(|id| ChatEvent {
                        account_id: account.to_string(),
                        chat_id: id.into(),
                        seq: 0,
                        what: "chat",
                        notify: false,
                    })
                    .into_iter()
                    .collect(),
                only_chat: true,
                released: false,
                state,
            },
        );
    }

    /// Run once before serving. A store filed by a maild without
    /// `started_at` gets the column, and each chat without a date gets that
    /// of its first line. A store that fails is left for its own account to
    /// meet; everyone else's mail goes on.
    pub(crate) fn upgrade_chats(&self) -> Result<Vec<(i32, String)>> {
        let mut pending = Vec::new();
        for set in self.mds.list_sets()? {
            if let Err(err) = self.upgrade_chats_of(&set).and_then(|()| {
                self.mds.with_set_read(&set, |db| {
                    let (email, _) = Self::mail_states_at(db, &set)?;
                    if !has_schema(db)? {
                        self.remember_item_states(set, email, 0);
                        return Ok(());
                    }
                    self.remember_item_states(set, email, view::chat_revision(db)?);
                    let mut stmt = db
                        .prepare(
                            "SELECT DISTINCT json_extract(i.sender,'$.account'),i.chat_id
                    FROM mail_chat_line_info i JOIN mail_chat_lines l USING(chat_id,seq)
                    WHERE l.mine=1 AND (l.state='waiting' OR EXISTS(SELECT 1 FROM mail_chat_withdrawals w WHERE w.chat_id=i.chat_id AND w.seq=i.seq))",
                        )
                        .map_err(sql)?;
                    for row in stmt
                        .query_map([], |r| Ok((r.get::<_, i32>(0)?, r.get::<_, String>(1)?)))
                        .map_err(sql)?
                    {
                        let pair = row.map_err(sql)?;
                        if account_id_to_setid(pair.0) == set {
                            pending.push(pair)
                        } else {
                            tracing::warn!("skipping group chat with a mismatched account");
                        }
                    }
                    Ok(())
                })
            }) {
                tracing::error!(%err, set = %set.0, "the chats of a mail store were not upgraded");
            }
        }
        Ok(pending)
    }

    fn upgrade_chats_of(&self, set: &SetId) -> mds::Result<()> {
        let current = self.mds.with_set_read(set, |db| {
            if !item::has_order_index(db)? {
                return Ok(None);
            }
            if !has_schema(db)? {
                return Ok(Some(true));
            }
            if !has_start_date(db)?
                || !has_pair_addresses(db)?
                || !has_attempt_provenance(db)?
                || !recovery::indexed(db)?
                || !db
                    .query_row(
                        "SELECT count(*)=8 FROM sqlite_schema WHERE type='table' AND name IN
                 ('mail_chat_mesh','mail_chat_dividers','mail_chat_withdrawals',
                  'mail_chat_links','mail_chat_line_info','mail_chat_copies','mail_chat_attempts','mail_chat_peer_notifications')",
                        [],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(sql)?
            {
                return Ok(None);
            }
            if !has_newest_at(db)? { return Ok(None); }
            db.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM mail_chats WHERE started_at=0)",
                [],
                |row| row.get(0),
            )
            .map(Some)
            .map_err(sql)
        })?;
        if current == Some(true) {
            return Ok(());
        }
        self.mds.with_set_tx(set, |tx| {
            item::ensure_order_index(tx.tx())?;
            if !has_schema(tx.tx())? {
                return Ok(());
            }
            ensure_newest_at(tx.tx())?;
            tx.tx().execute_batch(GROUP_SCHEMA).map_err(sql)?;
            ensure_attempt_provenance(tx.tx())?;
            tx.tx().execute_batch(recovery::INDEX).map_err(sql)?;
            if !has_pair_addresses(tx.tx())? {
                tx.tx()
                    .execute_batch(
                        "ALTER TABLE mail_chats ADD COLUMN my_address TEXT;
                         ALTER TABLE mail_chats ADD COLUMN peer_address TEXT;
                         DROP INDEX IF EXISTS mail_chats_standing;",
                    )
                    .map_err(sql)?;
                tx.tx().execute_batch(STANDING_INDEX).map_err(sql)?;
            }
            if !has_start_date(tx.tx())? {
                tx.tx()
                    .execute(
                        "ALTER TABLE mail_chats ADD COLUMN started_at INTEGER NOT NULL DEFAULT 0",
                        [],
                    )
                    .map_err(sql)?;
            }
            tx.tx()
                .execute(
                    "UPDATE mail_chats SET started_at=COALESCE((
                         SELECT i.received_at FROM mail_chat_lines l JOIN item i ON i.id=l.item_id
                         WHERE l.chat_id=mail_chats.chat_id ORDER BY l.seq LIMIT 1
                     ),?1) WHERE started_at=0",
                    [datetime::Utc::now().timestamp_millis()],
                )
                .map_err(sql)?;
            Ok(())
        })
    }

    /// The account's set, also when another request makes it just now.
    pub(crate) fn account_set(&self, account: AccountId) -> Result<SetId> {
        self.ensure_account_set(account)
            .or_else(|err| match err.downcast_ref::<mds::Error>() {
                Some(mds::Error::SetAlreadyExists { set }) => Ok(*set),
                _ => Err(err),
            })
    }

    pub(crate) fn read_chat<T: Default>(
        &self,
        account: AccountId,
        read: impl FnOnce(&rusqlite::Connection) -> mds::Result<T>,
    ) -> mds::Result<T> {
        match self.mds.with_set_read(&account_id_to_setid(account), |db| {
            if has_schema(db)? {
                let snapshot = db.unchecked_transaction().map_err(sql)?;
                let result = read(&snapshot)?;
                snapshot.commit().map_err(sql)?;
                Ok(result)
            } else {
                Ok(T::default())
            }
        }) {
            Err(mds::Error::SetNotFound(_)) => Ok(T::default()),
            result => result,
        }
    }

    pub(crate) fn chat(&self, account: AccountId, id: &str) -> Result<Option<Chat>> {
        Ok(self.read_chat(account, |db| {
            db.query_row(
                "SELECT peer_key,topic,my_address,peer_address
                 FROM mail_chats WHERE chat_id=?1 AND kind='pair'",
                [id],
                |row| {
                    Ok(Chat {
                        id: id.into(),
                        peer_key: mailbox_key(row.get(0)?),
                        topic: row.get(1)?,
                        addresses: PairAddresses {
                            mine: row.get(2)?,
                            theirs: row.get(3)?,
                        },
                    })
                },
            )
            .optional()
            .map_err(sql)
        })?)
    }

    pub(crate) fn chat_retry(
        &self,
        account: AccountId,
        chat: &Chat,
        line_id: &str,
    ) -> Result<Option<StoredLine>> {
        self.stored_line(account, chat, line_id, true)
    }

    pub(crate) fn chat_replay(
        &self,
        account: AccountId,
        chat: &Chat,
        line_id: &str,
    ) -> Result<Option<StoredLine>> {
        self.stored_line(account, chat, line_id, false)
    }

    fn stored_line(
        &self,
        account: AccountId,
        chat: &Chat,
        line_id: &str,
        retry: bool,
    ) -> Result<Option<StoredLine>> {
        let row = self.read_chat(account, |db| {
            db.query_row(
                "SELECT l.seq, l.item_id, l.state, i.blob_hash, NOT EXISTS (
                    SELECT 1 FROM mail_chat_lines newer
                    WHERE newer.chat_id=l.chat_id AND newer.mine=1 AND newer.seq>l.seq
                 )
                 FROM mail_chat_lines l JOIN mail_chats c ON c.chat_id=l.chat_id
                 LEFT JOIN item i ON i.id=l.item_id
                 WHERE l.chat_id=?1 AND l.mine=1 AND l.line_id=?2
                   AND c.kind='pair' AND c.peer_key=?3 AND c.topic=?4
                   AND c.my_address IS ?5 AND c.peer_address IS ?6",
                params![
                    chat.id,
                    line_id,
                    chat.stored_peer_key().as_ref(),
                    chat.topic,
                    chat.addresses.mine,
                    chat.addresses.theirs
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, LineState>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, bool>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(sql)?
            .map(|row| Ok((files::of_line(db, &chat.id, row.0)?, row)))
            .transpose()
        })?;
        let Some((files, (seq, id, state, hash, newest))) = row else {
            return Ok(None);
        };
        let id = match id {
            Some(id) => id,
            None if retry => return Err(Refusal::Discarded.into()),
            None => return Ok(None),
        };
        if retry && !newest {
            return Err(Refusal::OlderLine.into());
        }
        let blob = hash
            .as_deref()
            .and_then(blob::from_hex)
            .ok_or_else(|| anyhow!("chat line has an invalid blob hash"))?;
        Ok(Some(StoredLine {
            line: Line {
                id,
                chat_id: chat.id.clone(),
                seq,
                line_id: line_id.into(),
                state,
            },
            blob,
            files,
        }))
    }

    /// Check before writing a new blob. Filing repeats both checks under
    /// the write transaction because email can be moved or appended meanwhile.
    pub(crate) fn chat_sender_space(
        &self,
        account: AccountId,
        chat: &Chat,
        quota: u64,
        size: u64,
    ) -> Result<()> {
        if self.read_chat(account, |db| blocked(db, &chat.id))? {
            return Err(Refusal::Blocked.into());
        }
        if quota > 0 {
            let has_space = match self.mds.with_set_read(&account_id_to_setid(account), |db| {
                has_mail_quota(db, quota, size)
            }) {
                Err(mds::Error::SetNotFound(_)) => size <= quota,
                result => result?,
            };
            if !has_space {
                return Err(Refusal::OverQuota.into());
            }
        }
        Ok(())
    }

    pub(crate) fn is_chat_item(&self, account: AccountId, item: ItemId) -> Result<bool> {
        Ok(self.read_chat(account, |db| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM mail_chat_lines WHERE item_id=?1)",
                [item.0.to_string()],
                |row| row.get(0),
            )
            .map_err(sql)
        })?)
    }

    /// File one copy. For a peer receipt, a tombstone is sufficient proof
    /// of delivery and deliberately carries no item id.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn file_chat_copy(
        &self,
        account: AccountId,
        quota: u64,
        chat: &Chat,
        line_id: &str,
        message: &EmailImport,
        files: &[ChatFile],
        mine: bool,
    ) -> Result<Option<Line>> {
        self.file_line(
            account,
            quota,
            chat,
            line_id,
            message,
            files,
            mine,
            |_, _| Ok(()),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn file_line(
        &self,
        account: AccountId,
        quota: u64,
        chat: &Chat,
        line_id: &str,
        message: &EmailImport,
        files: &[ChatFile],
        mine: bool,
        annotate: impl FnOnce(&rusqlite::Connection, i64) -> mds::Result<()>,
    ) -> Result<Option<Line>> {
        let group = chat.peer_key.is_empty();
        let kind = if group { "group" } else { "pair" };
        let peer_key = chat.stored_peer_key();
        let set = self.account_set(account)?;
        let result = self.with_mail_tx(account, !mine, &set, |tx| {
            if !has_schema(tx.tx())? {
                create_schema(tx.tx())?;
                watch_mutations(tx.tx())?;
            }
            let owner: Option<bool> = tx.tx().query_row(
                "SELECT peer_key=?2 AND kind=?4 AND topic=?3 AND my_address IS ?5 AND peer_address IS ?6
                 FROM mail_chats WHERE chat_id=?1",
                params![chat.id, peer_key.as_ref(), chat.topic, kind, chat.addresses.mine, chat.addresses.theirs],
                |row| row.get(0),
            ).optional().map_err(sql)?;
            if owner == Some(false) {
                return Ok(Err(Refusal::Recipient));
            }
            if !mine && tx.tx().query_row(
                "SELECT EXISTS(SELECT 1 FROM mail_chat_lines WHERE chat_id=?1 AND mine=0 AND line_id=?2)",
                params![chat.id, line_id],
                |row| row.get::<_, bool>(0),
            ).map_err(sql)? {
                return Ok(Ok(None));
            }
            if mine && !group && !chat.peer_key.contains('@') && blocked(tx.tx(), &chat.id)? {
                return Ok(Err(Refusal::Blocked));
            }
            let size = self.mds.blob_size(&message.blob)?;
            if size > self.max_message_size as u64 {
                return Ok(Err(Refusal::TooLarge));
            }
            if !has_mail_quota(tx.tx(), quota, size)? {
                return Ok(Err(Refusal::OverQuota));
            }
            if owner.is_none() {
                tx.tx().execute(
                    "INSERT INTO mail_chats(chat_id,peer_key,topic,started_at,kind,my_address,peer_address)
                     VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![chat.id, peer_key.as_ref(), chat.topic, message.received_at, kind,
                            chat.addresses.mine, chat.addresses.theirs],
                ).map_err(sql)?;
            }
            let mailbox = mailbox(tx)?;
            let (item, _) = self.append_in_tx(tx, account, mailbox, message, false, None)?;
            let seq = tx.tx().query_row(
                "UPDATE mail_chats SET last_seq=last_seq+1 WHERE chat_id=?1 RETURNING last_seq",
                [&chat.id],
                |row| row.get(0),
            ).map_err(sql)?;
            let state = if mine { LineState::Waiting } else { LineState::Delivered };
            let id = item.0.to_string();
            tx.tx().execute(
                "INSERT INTO mail_chat_lines(chat_id,seq,line_id,item_id,mine,state) VALUES (?1,?2,?3,?4,?5,?6)",
                params![chat.id, seq, line_id, id, mine, state.as_str()],
            ).map_err(sql)?;
            files::add_line_files(tx.tx(), &chat.id, seq, files)?;
            annotate(tx.tx(),seq)?;
            Ok(Ok(Some(Line { id, chat_id: chat.id.clone(), seq, line_id: line_id.into(), state })))
        })?;
        Ok(result?)
    }

    pub(crate) fn finish_chat_line(
        &self,
        account: AccountId,
        line: &mut Line,
        state: LineState,
    ) -> Result<()> {
        line.state = self.with_mail_tx(account, false, &account_id_to_setid(account), |tx| {
            tx.tx().query_row(
                "UPDATE mail_chat_lines SET state=CASE WHEN state IN ('delivered','chatDisabled') THEN state ELSE ?3 END
                 WHERE chat_id=?1 AND seq=?2 AND mine=1 RETURNING state",
                params![line.chat_id, line.seq, state.as_str()],
                |row| row.get(0),
            ).map_err(sql)
        })?;
        Ok(())
    }
}
