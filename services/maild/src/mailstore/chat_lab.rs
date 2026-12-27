// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use base64::Engine;
use serde::Serialize;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mail_chats (
    chat_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL DEFAULT 'pair',
    peer_key TEXT NOT NULL,
    topic TEXT NOT NULL DEFAULT '',
    last_seq INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS mail_chats_standing
    ON mail_chats(peer_key) WHERE kind = 'pair' AND topic = '';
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
);";

fn sql(error: rusqlite::Error) -> mds::Error {
    mds::Error::Other(error.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChatLine {
    pub seq: i64,
    pub line_id: String,
    pub id: Option<String>,
    pub mine: bool,
    pub state: String,
    pub text: String,
}

struct Row {
    line: ChatLine,
    hash: Option<String>,
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        line: ChatLine {
            seq: r.get(0)?,
            line_id: r.get(1)?,
            id: r.get(2)?,
            mine: r.get(3)?,
            state: r.get(4)?,
            text: String::new(),
        },
        hash: r.get(5)?,
    })
}

const SELECT: &str = "SELECT l.seq,l.line_id,l.item_id,l.mine,l.state,i.blob_hash
    FROM mail_chat_lines l LEFT JOIN item i ON i.id=l.item_id WHERE l.chat_id=?1";

fn has_schema(db: &rusqlite::Connection) -> mds::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='mail_chat_lines')",
        [],
        |r| r.get(0),
    )
    .map_err(sql)
}

fn mailbox(tx: &mut mds::SqliteSetTx<'_>) -> mds::Result<ContainerId> {
    let id: Option<String> = tx.tx().query_row(
        "SELECT c.id FROM mail_chat_box b JOIN container c ON c.id=b.container_id
         UNION ALL SELECT id FROM container WHERE parent_id IS NULL AND name='Chat'
         LIMIT 1",
        [],
        |r| r.get(0),
    ).optional().map_err(sql)?;
    let id = match id {
        Some(id) => ContainerId(Uuid::parse_str(&id).map_err(|e| mds::Error::Other(e.to_string()))?),
        None => {
            let attrs = ContainerAttrs {special_use:None, subscribed:false, extra:serde_json::json!({})};
            let id = tx.create_container_named(None, "Chat", &attrs)?;
            imap_allocate_uidvalidity(tx.tx(), &id)?;
            id
        }
    };
    tx.tx().execute(
        "INSERT OR REPLACE INTO mail_chat_box VALUES (1,?1)",
        [id.0.to_string()],
    ).map_err(sql)?;
    Ok(id)
}

impl SqliteMailStore {
    fn chat_text(&self, hash: &str) -> mds::Result<String> {
        let invalid = || mds::Error::Other("invalid chat body".into());
        let raw = self.mds.get_blob(&blob::from_hex(hash).ok_or_else(invalid)?)?;
        let mime = mail_parser::MessageParser::default().parse(&raw).ok_or_else(invalid)?;
        Ok(mime.body_text(0).ok_or_else(invalid)?.into_owned())
    }

    pub(crate) fn is_chat_item(&self, account: AccountId, item: ItemId) -> Result<bool> {
        Ok(self.mds.with_set_read(&account_id_to_setid(account), |db| {
            if !has_schema(db)? {
                return Ok(false);
            }
            db.query_row("SELECT EXISTS(SELECT 1 FROM mail_chat_lines WHERE item_id=?1)",
                [item.0.to_string()], |r| r.get(0)).map_err(sql)
        }).or_else(|error| match error {
            mds::Error::SetNotFound(_) => Ok(false),
            other => Err(other),
        })?)
    }

    pub(crate) fn chat_lines(
        &self, account: AccountId, chat: &str, after: Option<i64>, before: Option<i64>, limit: i64,
    ) -> Result<Vec<ChatLine>> {
        let mut rows = self.mds.with_set_read(&account_id_to_setid(account), |db| {
            if !has_schema(db)? {
                return Ok(Vec::new());
            }
            let (order, condition, cursor) = match after {
                Some(seq) => ("ASC", ">", seq),
                None => ("DESC", "<", before.unwrap_or(i64::MAX)),
            };
            let mut query = db.prepare(&format!(
                "{SELECT} AND l.seq {condition} ?2 AND l.item_id IS NOT NULL ORDER BY l.seq {order} LIMIT ?3"
            )).map_err(sql)?;
            query.query_map(params![chat, cursor, limit], row).map_err(sql)?
                .collect::<rusqlite::Result<Vec<_>>>().map_err(sql)
        }).or_else(|error| match error {
            mds::Error::SetNotFound(_) => Ok(Vec::new()),
            other => Err(other),
        })?;
        if after.is_none() {
            rows.reverse();
        }
        rows.into_iter().map(|mut r| {
            if let Some(hash) = r.hash {
                r.line.text = self.chat_text(&hash)?;
            }
            Ok(r.line)
        }).collect()
    }

    pub(crate) fn file_chat_line(
        &self, account: AccountId, peer_key: &str, chat: &str, line_id: &str,
        from: &str, to: &str, text: &str, mine: bool,
    ) -> Result<(ChatLine, bool)> {
        // Encode the exact UTF-8 bytes, including leading/trailing newlines.
        // Message-ID is ordinary mail metadata. The sidecar is the chat mark.
        let body = base64::engine::general_purpose::STANDARD.encode(text);
        let date = datetime::Utc::now();
        let folded = body.as_bytes().chunks(76)
            .map(|part| std::str::from_utf8(part).unwrap())
            .collect::<Vec<_>>().join("\r\n");
        let raw = format!(
            "From: {from}\r\nTo: {to}\r\nDate: {}\r\nSubject: Chat\r\nMessage-ID: <{}@example.test>\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{folded}\r\n",
            date.to_rfc2822(), Uuid::new_v4()
        );
        let mime = mail_parser::MessageParser::default().parse(raw.as_bytes())
            .ok_or_else(|| anyhow!("invalid fixture message"))?;
        let message = EmailImport {
            blob: self.put_blob(raw.as_bytes())?,
            envelope: crate::jmap::email::build_envelope(&mime),
            in_reply_to: Vec::new(),
            flags: Flags(if mine { Flags::SEEN } else { 0 }),
            tags: Tags::new(),
            received_at: date.timestamp_millis(),
        };
        let set = self.ensure_account_set(account)?;
        Ok(self.with_mail_tx(account, !mine, &set, |tx| {
            tx.tx().execute_batch(SCHEMA).map_err(sql)?;
            tx.tx().execute(
                "INSERT INTO mail_chats(chat_id,peer_key) VALUES (?1,?2)
                 ON CONFLICT(chat_id) DO NOTHING", params![chat, peer_key],
            ).map_err(sql)?;
            let owner: String = tx.tx().query_row(
                "SELECT peer_key FROM mail_chats WHERE chat_id=?1", [chat], |r| r.get(0),
            ).map_err(sql)?;
            if owner != peer_key {
                return Err(mds::Error::Other("chat refused".into()));
            }
            let existing = tx.tx().query_row(
                &format!("{SELECT} AND l.mine=?2 AND l.line_id=?3"),
                params![chat, mine, line_id], row,
            ).optional().map_err(sql)?;
            if let Some(mut old) = existing {
                if mine {
                    let hash = old.hash.ok_or_else(|| mds::Error::Other("line discarded".into()))?;
                    old.line.text = self.chat_text(&hash)?;
                    if old.line.text != text {
                        return Err(mds::Error::Other("lineId already has different text".into()));
                    }
                }
                return Ok((old.line, false));
            }
            if mine && tx.tx().query_row(
                "SELECT EXISTS(SELECT 1 FROM mail_chat_lines
                   WHERE chat_id=?1 AND mine=1 AND state!='delivered' AND item_id IS NOT NULL)",
                [chat], |r| r.get::<_, bool>(0),
            ).map_err(sql)? {
                return Err(mds::Error::Other("retry the previous line first".into()));
            }
            let mailbox = mailbox(tx)?;
            let (id, _) = self.append_in_tx(tx, account, mailbox, &message, false)?;
            let seq: i64 = tx.tx().query_row(
                "UPDATE mail_chats SET last_seq=last_seq+1 WHERE chat_id=?1 RETURNING last_seq",
                [chat], |r| r.get(0),
            ).map_err(sql)?;
            let state = if mine { "waiting" } else { "delivered" };
            let id = id.0.to_string();
            tx.tx().execute(
                "INSERT INTO mail_chat_lines(chat_id,seq,line_id,item_id,mine,state) VALUES (?1,?2,?3,?4,?5,?6)",
                params![chat, seq, line_id, id, mine, state],
            ).map_err(sql)?;
            Ok((ChatLine {seq,line_id:line_id.into(),id:Some(id),mine,state:state.into(),text:text.into()}, true))
        })?)
    }

    pub(crate) fn set_chat_state(&self, account: AccountId, chat: &str, seq: i64, state: &str) -> Result<String> {
        Ok(self.mds.with_set_tx(&account_id_to_setid(account), |tx| {
            tx.tx().query_row(
                "UPDATE mail_chat_lines SET state=CASE WHEN state='delivered' THEN state ELSE ?3 END
                 WHERE chat_id=?1 AND seq=?2 RETURNING state",
                params![chat, seq, state], |r| r.get(0),
            ).map_err(sql)
        })?)
    }
}
