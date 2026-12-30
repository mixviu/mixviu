// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

pub(super) const INDEX: &str = "
CREATE INDEX IF NOT EXISTS mail_chat_first_line ON mail_chat_lines(line_id) WHERE mine=1;";

const FIRST_LINE: &str =
    "SELECT c.chat_id FROM mail_chat_lines l CROSS JOIN mail_chats c ON c.chat_id=l.chat_id
     WHERE l.mine=1 AND l.line_id=?3 AND c.kind='pair' AND c.topic=?2
       AND (c.my_address IN (SELECT value FROM json_each(?5)) OR (c.my_address IS NULL AND (
           ?5 IS NULL OR EXISTS(
               SELECT 1 FROM mail_envelopes e WHERE e.item_id=l.item_id
                 AND lower(e.from_addr) IN (SELECT value FROM json_each(?5))
           )
       )))
       AND (c.peer_address IN (SELECT value FROM json_each(?4)) OR (c.peer_address IS NULL AND (
           c.peer_key IN (?1,'alias:'||?1) OR EXISTS(
           SELECT 1 FROM mail_envelopes e WHERE e.item_id=l.item_id
             AND lower(json_extract(e.to_addrs,'$[0]')) IN (SELECT value FROM json_each(?4))
       )))) LIMIT 2";

pub(super) fn indexed(db: &rusqlite::Connection) -> mds::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='mail_chat_first_line')",
        [],
        |r| r.get(0),
    )
    .map_err(sql)
}

impl SqliteMailStore {
    // A repeated first send recovers its chat even after a lost response.
    // Separate lines may start separate chats with the same topic.
    pub(crate) fn chat_for_first_line(
        &self,
        account: AccountId,
        peer_key: Option<&str>,
        topic: &str,
        line_id: &str,
        sent_to: &str,
        sent_from: Option<&str>,
    ) -> Result<Option<String>> {
        let spellings = crate::smtp::envelope::mailbox_addresses;
        let sent_to = serde_json::to_string(&spellings(sent_to))?;
        let sent_from = sent_from
            .map(|from| serde_json::to_string(&spellings(from)))
            .transpose()?;
        let ids = self.read_chat(account, |db| {
            let mut stmt = db.prepare_cached(FIRST_LINE).map_err(sql)?;
            stmt.query_map(
                params![peer_key, topic, line_id, sent_to, sent_from],
                |row| row.get::<_, String>(0),
            )
            .map_err(sql)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sql)
        })?;
        match ids.as_slice() {
            [] => Ok(None),
            [id] => Ok(Some(id.clone())),
            _ => Err(Refusal::AmbiguousLine.into()),
        }
    }
}

#[cfg(test)]
#[test]
fn chat_first_line_query_starts_with_an_indexed_line_id() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE item(id TEXT PRIMARY KEY);
         CREATE TABLE mail_envelopes(item_id TEXT PRIMARY KEY,from_addr TEXT,to_addrs TEXT);",
    )
    .unwrap();
    create_schema(&db).unwrap();
    let plan = db
        .prepare(&format!("EXPLAIN QUERY PLAN {FIRST_LINE}"))
        .unwrap()
        .query_map([None::<&str>; 5], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        plan[0].contains("USING INDEX mail_chat_first_line (line_id=?)"),
        "{plan:?}"
    );
}
