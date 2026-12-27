// SPDX-License-Identifier: MIT OR Apache-2.0

//! What an account knows about files in its chats: its uploads, the files of
//! its lines, and the pins it holds in blobd. The bytes are blobd's.
//!
//! These tables carry no mail state, so their writes need no push.

use super::chat;
use mds::{Result, SetId, SqliteCasMds};
use rusqlite::{Connection, OptionalExtension, params};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mail_file_uploads (
    hash TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    type TEXT NOT NULL,
    size INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS mail_files (
    chat_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    pos INTEGER NOT NULL,
    hash TEXT NOT NULL,
    name TEXT NOT NULL,
    type TEXT NOT NULL,
    size INTEGER NOT NULL,
    PRIMARY KEY (chat_id, seq, pos)
);
CREATE INDEX IF NOT EXISTS mail_files_hash ON mail_files(hash);
CREATE TABLE IF NOT EXISTS mail_file_pins (
    hash TEXT PRIMARY KEY,
    -- Kept here because the account's chat key goes with the account.
    owner TEXT NOT NULL
);
-- Each send or upload that is taking a pin. Its call to blobd may still be
-- running until then, so nobody judges the pin before that, also after a stop.
CREATE TABLE IF NOT EXISTS mail_file_holds (
    holder TEXT NOT NULL,
    hash TEXT NOT NULL,
    until INTEGER NOT NULL,
    PRIMARY KEY (holder, hash)
);";

/// One file of a line, or one upload. `hash` is 64 hex digits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatFile {
    pub hash: String,
    pub name: String,
    pub kind: String,
    pub size: u64,
}

/// The part of a message that names its files.
pub(crate) const RECORD_TYPE: &str = "application/vnd.mixviu.files+json";

pub(crate) fn record(files: &[ChatFile]) -> String {
    entries(files).to_string()
}

/// Files as clients and records name them.
pub(super) fn entries(files: &[ChatFile]) -> serde_json::Value {
    files
        .iter()
        .map(|file| {
            serde_json::json!({
                "blob": crate::files::blob_id(&file.hash), "name": file.name,
                "type": file.kind, "size": file.size,
            })
        })
        .collect()
}

/// Several times the longest record that maild writes.
const MAX_RECORD: usize = 64 * 1024;

/// The names in a message's record, for search. Anyone may have written the
/// message, so a longer record than maild's own is not read, and an entry
/// without a name says nothing about the others.
pub(super) fn recorded_names(part: &mail_parser::MessagePart<'_>) -> Vec<String> {
    use mail_parser::MimeHeaders;
    let is_record = part.content_type().is_some_and(|kind| {
        kind.subtype().is_some_and(|subtype| {
            RECORD_TYPE.eq_ignore_ascii_case(&format!("{}/{subtype}", kind.ctype()))
        })
    });
    if !is_record || part.contents().len() > MAX_RECORD {
        return Vec::new();
    }
    let entries: Vec<serde_json::Value> =
        serde_json::from_slice(part.contents()).unwrap_or_default();
    let names = entries.iter().filter_map(|entry| entry["name"].as_str());
    names.map(str::to_owned).collect()
}

fn sql(error: rusqlite::Error) -> mds::Error {
    mds::Error::Other(error.to_string())
}

pub(super) fn has_tables(db: &Connection) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='mail_file_pins')",
        [],
        |row| row.get(0),
    )
    .map_err(sql)
}

fn read<T>(
    mds: &SqliteCasMds,
    set: &SetId,
    absent: T,
    f: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    let result = mds.with_set_read(set, |db| {
        if has_tables(db)? {
            f(db).map(Some)
        } else {
            Ok(None)
        }
    });
    match result {
        Ok(Some(value)) => Ok(value),
        Ok(None) | Err(mds::Error::SetNotFound(_)) => Ok(absent),
        Err(err) => Err(err),
    }
}

/// Note the pins before asking blobd for them, so that a stop at any later
/// point leaves nothing in blobd that this account doesn't know of. `holder`
/// keeps them from being judged until it settles, or until this time.
pub(crate) fn hold(
    mds: &SqliteCasMds,
    set: &SetId,
    owner: &str,
    holder: &str,
    hashes: &[String],
    until: i64,
) -> Result<()> {
    mds.with_set_tx(set, |tx| {
        if !has_tables(tx.tx())? {
            chat::create_schema(tx.tx())?;
            tx.tx().execute_batch(SCHEMA).map_err(sql)?;
        }
        for hash in hashes {
            tx.tx()
                .execute(
                    "INSERT INTO mail_file_pins(hash,owner) VALUES(?1,?2)
                     ON CONFLICT(hash) DO NOTHING",
                    params![hash, owner],
                )
                .map_err(sql)?;
            tx.tx()
                .execute(
                    "INSERT INTO mail_file_holds(holder,hash,until) VALUES(?1,?2,?3)",
                    params![holder, hash, until],
                )
                .map_err(sql)?;
        }
        Ok(())
    })
}

/// The outcome is known: this holder's pins can be judged from now on, unless
/// someone else holds them too.
pub(crate) fn settle(mds: &SqliteCasMds, set: &SetId, holder: &str) -> Result<()> {
    mds.with_set_tx(set, |tx| {
        tx.tx()
            .execute("DELETE FROM mail_file_holds WHERE holder=?1", [holder])
            .map_err(sql)?;
        Ok(())
    })
}

/// The same bytes again keep one row, with the later expiry, which is
/// returned.
pub(crate) fn add_upload(
    mds: &SqliteCasMds,
    set: &SetId,
    file: &ChatFile,
    expires_at: i64,
) -> Result<i64> {
    mds.with_set_tx(set, |tx| {
        tx.tx()
            .query_row(
                "INSERT INTO mail_file_uploads(hash,name,type,size,expires_at) VALUES(?1,?2,?3,?4,?5)
                 ON CONFLICT(hash) DO UPDATE SET name=excluded.name,type=excluded.type,
                     expires_at=MAX(expires_at,excluded.expires_at)
                 RETURNING expires_at",
                params![
                    file.hash,
                    file.name,
                    file.kind,
                    file.size as i64,
                    expires_at
                ],
                |row| row.get(0),
            )
            .map_err(sql)
    })
}

/// The type and size of a file that this account may send on or fetch: its own
/// unexpired upload, or a file of a line it can see.
pub(crate) fn readable(
    mds: &SqliteCasMds,
    set: &SetId,
    hash: &str,
    now: i64,
) -> Result<Option<(String, u64)>> {
    read(mds, set, None, |db| {
        db.query_row(
            &format!(
                "SELECT type,size FROM mail_file_uploads WHERE hash=?1 AND expires_at>?2
                 UNION ALL
                 SELECT f.type,f.size FROM mail_files f JOIN mail_chat_lines l USING(chat_id,seq)
                 WHERE f.hash=?1 AND l.item_id IS NOT NULL AND {}
                 LIMIT 1",
                chat::VISIBLE
            ),
            params![hash, now],
            |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as u64)),
        )
        .optional()
        .map_err(sql)
    })
}

pub(super) fn add_line_files(
    db: &Connection,
    chat_id: &str,
    seq: i64,
    files: &[ChatFile],
) -> Result<()> {
    for (pos, file) in files.iter().enumerate() {
        db.execute(
            "INSERT INTO mail_files(chat_id,seq,pos,hash,name,type,size) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                chat_id,
                seq,
                pos as i64,
                file.hash,
                file.name,
                file.kind,
                file.size as i64
            ],
        )
        .map_err(sql)?;
    }
    Ok(())
}

/// Forget the files of lines that lost their message. With `pending`, only of
/// the lines this transaction touched. Returns whether any went.
pub(super) fn drop_dead_lines(db: &Connection, pending: bool) -> Result<bool> {
    if !has_tables(db)? {
        return Ok(false);
    }
    let touched = if pending {
        "(chat_id,seq) IN (SELECT chat_id,seq FROM mail_chat_pending) AND"
    } else {
        ""
    };
    Ok(db
        .execute(
            &format!(
                "DELETE FROM mail_files WHERE {touched} NOT EXISTS(
                     SELECT 1 FROM mail_chat_lines l WHERE l.chat_id=mail_files.chat_id
                       AND l.seq=mail_files.seq AND l.item_id IS NOT NULL)"
            ),
            [],
        )
        .map_err(sql)?
        > 0)
}

#[derive(Default)]
pub(crate) struct Check {
    /// Pins that nothing needs, as hash and owner.
    pub unneeded: Vec<(String, String)>,
    /// When the next upload expires or the next held pin can be judged.
    pub next: Option<i64>,
}

/// Who holds this account's pins. That is one owner, unless the account's
/// number was given out twice. None without pins.
pub(crate) fn owners(mds: &SqliteCasMds, set: &SetId) -> Result<Vec<String>> {
    read(mds, set, Vec::new(), |db| {
        db.prepare_cached("SELECT DISTINCT owner FROM mail_file_pins")
            .map_err(sql)?
            .query_map([], |row| row.get(0))
            .map_err(sql)?
            .collect::<rusqlite::Result<_>>()
            .map_err(sql)
    })
}

/// Forget expired uploads and dead lines, then name the pins nothing needs.
/// A removed account needs none. The account has pins, and so these tables.
pub(crate) fn check(mds: &SqliteCasMds, set: &SetId, now: i64, removed: bool) -> Result<Check> {
    mds.with_set_tx(set, |tx| {
        let db = tx.tx();
        if removed {
            db.execute_batch("DELETE FROM mail_file_uploads; DELETE FROM mail_files;")
                .map_err(sql)?;
        }
        db.execute("DELETE FROM mail_file_uploads WHERE expires_at<=?1", [now])
            .map_err(sql)?;
        db.execute("DELETE FROM mail_file_holds WHERE until<=?1", [now])
            .map_err(sql)?;
        drop_dead_lines(db, false)?;
        let unneeded = db
            .prepare_cached(
                "SELECT hash,owner FROM mail_file_pins p
                 WHERE NOT EXISTS(SELECT 1 FROM mail_file_holds h WHERE h.hash=p.hash)
                   AND NOT EXISTS(SELECT 1 FROM mail_file_uploads u WHERE u.hash=p.hash)
                   AND NOT EXISTS(SELECT 1 FROM mail_files f WHERE f.hash=p.hash)",
            )
            .map_err(sql)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(sql)?
            .collect::<rusqlite::Result<_>>()
            .map_err(sql)?;
        let next = db
            .query_row(
                "SELECT MIN(at) FROM (SELECT MIN(expires_at) at FROM mail_file_uploads
                 UNION ALL SELECT MIN(until) FROM mail_file_holds)",
                [],
                |row| row.get(0),
            )
            .map_err(sql)?;
        Ok(Check { unneeded, next })
    })
}

/// blobd no longer holds this pin.
pub(crate) fn forget_pin(mds: &SqliteCasMds, set: &SetId, hash: &str) -> Result<()> {
    mds.with_set_tx(set, |tx| {
        tx.tx()
            .execute("DELETE FROM mail_file_pins WHERE hash=?1", [hash])
            .map_err(sql)?;
        Ok(())
    })
}

/// The files of one line, in the order they were sent.
pub(super) fn of_line(db: &Connection, chat_id: &str, seq: i64) -> Result<Vec<ChatFile>> {
    if !has_tables(db)? {
        return Ok(Vec::new());
    }
    db.prepare_cached(
        "SELECT hash,name,type,size FROM mail_files WHERE chat_id=?1 AND seq=?2 ORDER BY pos",
    )
    .map_err(sql)?
    .query_map(params![chat_id, seq], |row| {
        Ok(ChatFile {
            hash: row.get(0)?,
            name: row.get(1)?,
            kind: row.get(2)?,
            size: row.get::<_, i64>(3)? as u64,
        })
    })
    .map_err(sql)?
    .collect::<rusqlite::Result<_>>()
    .map_err(sql)
}

/// Every pin this account expects to hold, for the tests' comparison with blobd.
#[cfg(test)]
pub(crate) fn needed(mds: &SqliteCasMds, set: &SetId, now: i64) -> Result<Vec<String>> {
    read(mds, set, Vec::new(), |db| {
        db.prepare(
            "SELECT hash FROM mail_file_uploads WHERE expires_at>?1
             UNION SELECT f.hash FROM mail_files f JOIN mail_chat_lines l USING(chat_id,seq)
             WHERE l.item_id IS NOT NULL ORDER BY 1",
        )
        .map_err(sql)?
        .query_map([now], |row| row.get(0))
        .map_err(sql)?
        .collect::<rusqlite::Result<_>>()
        .map_err(sql)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(record: &str) -> Vec<String> {
        let message = format!("Content-Type: {RECORD_TYPE}\r\n\r\n{record}");
        let message = mail_parser::MessageParser::default().parse(message.as_bytes());
        recorded_names(&message.unwrap().parts[0])
    }

    #[test]
    fn a_record_is_read_up_to_its_limit() {
        // The most and longest that maild writes: a quote takes two bytes.
        let files: Vec<_> = (0..crate::files::MAX)
            .map(|n| ChatFile {
                hash: "0".repeat(64),
                name: format!("{n}{}", "\"".repeat(254)),
                kind: "\"".repeat(255),
                size: u64::MAX,
            })
            .collect();
        let longest = record(&files);
        let expected: Vec<_> = files.into_iter().map(|file| file.name).collect();
        assert_eq!(names(&longest), expected);

        // A stranger's may be any length.
        let padded = |length: usize| {
            let end = longest.strip_suffix(']').unwrap();
            format!("{end}{}]", " ".repeat(length - longest.len()))
        };
        assert_eq!(names(&padded(64 * 1024)), expected);
        assert!(names(&padded(64 * 1024 + 1)).is_empty());

        let newer = r#"[{"name":"a","more":{"name":[1]}},{"other":2},{"name":"b"}]"#;
        assert_eq!(names(newer), ["a", "b"]);
        assert!(names("no list").is_empty());
    }

    #[test]
    fn a_bad_entry_in_a_record_does_not_hide_the_others() {
        let mixed = r#"[{"name":"a"},{"name":5},null,"b",[{"name":"c"}],{"name":"d"}]"#;
        assert_eq!(names(mixed), ["a", "d"]);
    }
}
