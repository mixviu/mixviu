// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::{view::*, *};
use rusqlite::named_params;

pub(in crate::mailstore) fn ensure_order_index(db: &rusqlite::Connection) -> mds::Result<()> {
    db.execute_batch("CREATE INDEX IF NOT EXISTS mail_items_by_time ON item(received_at,id)")
        .map_err(sql)
}

pub(super) fn has_order_index(db: &rusqlite::Connection) -> mds::Result<bool> {
    db.prepare_cached("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='mail_items_by_time')")
        .map_err(sql)?
        .query_row([], |row| row.get(0))
        .map_err(sql)
}

pub(crate) struct PastFilter<'a> {
    pub mail: bool,
    pub chat: bool,
    pub people: &'a [String],
    pub text: Option<&'a str>,
    pub peer_keys: &'a str,
    pub groups: &'a str,
    pub group_text_hits: &'a str,
    pub held: &'a str,
    pub cursor: Option<(i64, &'a str, &'a str)>,
    pub take: usize,
}

impl PastFilter<'_> {
    fn seek(&self, kind: &str) -> (i64, &str) {
        self.cursor.map_or((i64::MAX, "~"), |(at, key_kind, id)| {
            (
                at,
                match kind.cmp(key_kind) {
                    std::cmp::Ordering::Less => "~",
                    std::cmp::Ordering::Equal => id,
                    std::cmp::Ordering::Greater => "",
                },
            )
        })
    }
}

pub(crate) struct MailItem {
    pub id: String,
    pub at: i64,
    pub from: String,
    pub title: String,
    pub unread: bool,
    pub blob: BlobHash,
}

#[derive(Default)]
pub(crate) struct PastItems {
    pub total: i64,
    pub mails: Vec<MailItem>,
    pub chats: Vec<(i64, ChatRow)>,
    pub email_state: u64,
    pub chat_state: i64,
}

impl SqliteMailStore {
    pub(in crate::mailstore) fn remember_item_states(&self, set: SetId, email: u64, chat: i64) {
        let mut states = self.item_states.write().unwrap_or_else(|e| e.into_inner());
        let (last_email, last_chat) = states.entry(set).or_default();
        *last_email = (*last_email).max(email);
        *last_chat = (*last_chat).max(chat);
    }

    pub(crate) fn item_push_states(&self, account: AccountId) -> PastItems {
        let states = self.item_states.read().unwrap_or_else(|e| e.into_inner());
        let (email_state, chat_state) = states
            .get(&account_id_to_setid(account))
            .copied()
            .unwrap_or_default();
        PastItems {
            email_state,
            chat_state,
            ..Default::default()
        }
    }

    pub(crate) fn item_chat_state(&self, account: AccountId) -> Result<i64> {
        let set = account_id_to_setid(account);
        match self.mds.with_set_read(&set, |db| {
            if has_schema(db)? {
                chat_revision(db)
            } else {
                Ok(0)
            }
        }) {
            Err(mds::Error::SetNotFound(_)) => Ok(0),
            result => Ok(result?),
        }
    }

    pub(crate) fn item_past(
        &self,
        account: AccountId,
        filter: &PastFilter<'_>,
    ) -> Result<PastItems> {
        let set = account_id_to_setid(account);
        let page = self.mds.with_set_read(&set, |db| {
            let db = db.unchecked_transaction().map_err(sql)?;
            let (email_state, _) = Self::mail_states_at(&db, &set)?;
            let marked = has_schema(&db)?;
            let chat_state = if marked { chat_revision(&db)? } else { 0 };
            let mut page = PastItems {
                email_state,
                chat_state,
                ..Default::default()
            };
            let people = serde_json::to_string(filter.people)
                .map_err(|error| mds::Error::Other(error.to_string()))?;
            let term = filter.text.map(mds::container::fts_match_expr);
            let empty_term = term.as_deref() == Some("");
            if filter.mail && !empty_term {
                read_mail(&db, &mut page, filter, &people, term.as_deref(), marked)?;
            }
            if filter.chat && marked {
                read_chats(
                    &db,
                    &mut page,
                    filter,
                    &people,
                    term.as_deref().filter(|t| !t.is_empty()),
                )?;
            }
            Ok(page)
        });
        match page {
            Err(mds::Error::SetNotFound(_)) => Ok(PastItems::default()),
            result => {
                let page = result?;
                self.remember_item_states(set, page.email_state, page.chat_state);
                Ok(page)
            }
        }
    }
}

fn read_mail(
    db: &rusqlite::Transaction<'_>,
    page: &mut PastItems,
    filter: &PastFilter<'_>,
    people: &str,
    term: Option<&str>,
    marked: bool,
) -> mds::Result<()> {
    let inbox = if filter.people.is_empty() {
        let Some(inbox) = lookup_special_use_container(db, SPECIAL_USE_INBOX)? else {
            return Ok(());
        };
        Some(inbox.0.to_string())
    } else {
        if !addresses::available(db)? {
            return Ok(());
        }
        None
    };
    let mail = if marked {
        "AND NOT EXISTS(SELECT 1 FROM mail_chat_lines l WHERE l.item_id={id})"
    } else {
        ""
    };
    let search = "AND (:term IS NULL OR {id} IN (SELECT item_id FROM mail_search WHERE mail_search MATCH :term))";
    let excludes = format!("{mail} AND {{id}} NOT IN (SELECT value FROM json_each(:held))");
    let matches = format!("{excludes} {search}");
    const INBOX_HITS: &str = "FROM mail_search f CROSS JOIN item i ON i.id=f.item_id
             WHERE mail_search MATCH :term AND EXISTS(
                SELECT 1 FROM membership m WHERE m.container_id=:inbox AND m.item_id=i.id)";
    const SMALL_INBOX: i64 = 4_096;
    let (at, id) = filter.seek("mail");
    let multi = filter.people.len() > 1;
    let scope = if inbox.is_some() {
        let small = term.is_none() && db.prepare_cached(
            "SELECT count(*) < ?2 FROM (SELECT 1 FROM membership WHERE container_id=?1 LIMIT ?2)",
        ).map_err(sql)?.query_row(params![inbox, SMALL_INBOX], |row| row.get(0)).map_err(sql)?;
        let source = if term.is_some() {
            // Selective FTS searches should touch only the matched item IDs.
            INBOX_HITS
        } else if small {
            "FROM membership m CROSS JOIN item i ON i.id=m.item_id
             WHERE m.container_id=:inbox"
        } else {
            "FROM item i WHERE EXISTS(
                SELECT 1 FROM membership m WHERE m.container_id=:inbox AND m.item_id=i.id)"
        };
        let distinct = if term.is_some() { "DISTINCT " } else { "" };
        format!(
            "SELECT {distinct}i.received_at AS at,i.id {source}
             AND :people='[]' AND (i.received_at,i.id)<(:at,:id) {}",
            if term.is_some() { &excludes } else { &matches }.replace("{id}", "i.id")
        )
    } else {
        let distinct = if multi { "DISTINCT" } else { "" };
        format!(
            "SELECT {distinct} a.at,a.item_id AS id FROM mail_addresses a
             WHERE :inbox IS NULL AND a.email IN (SELECT value FROM json_each(:people))
             AND a.visible AND (a.at,a.item_id)<(:at,:id) {}",
            matches.replace("{id}", "a.item_id"),
        )
    };
    if filter.cursor.is_none() {
        let count = if inbox.is_some() && term.is_some() {
            format!(
                "SELECT DISTINCT i.id {INBOX_HITS} AND :people='[]' {}",
                excludes.replace("{id}", "i.id")
            )
        } else if inbox.is_some() {
            format!(
                "SELECT m.item_id FROM membership m WHERE m.container_id=:inbox AND :people='[]' {}",
                matches.replace("{id}", "m.item_id"),
            )
        } else {
            let distinct = if multi { "DISTINCT" } else { "" };
            format!(
                "SELECT {distinct} a.item_id FROM mail_addresses a WHERE :inbox IS NULL AND a.visible
                 AND a.email IN (SELECT value FROM json_each(:people)) {}",
                matches.replace("{id}", "a.item_id"),
            )
        };
        let cap = if filter.text.is_some() {
            "LIMIT 200"
        } else {
            ""
        };
        page.total += db
            .prepare_cached(&format!("SELECT count(*) FROM ({count} {cap})"))
            .map_err(sql)?
            .query_row(
                named_params! {
                    ":inbox": inbox, ":people": people, ":held": filter.held, ":term": term
                },
                |row| row.get::<_, i64>(0),
            )
            .map_err(sql)?;
    }
    let page_query = |with: &str, select: &str| {
        format!(
            "WITH {with} page AS MATERIALIZED ({select} ORDER BY at DESC,id DESC LIMIT :take)
         SELECT page.id,page.at,COALESCE(e.from_addr,''),COALESCE(e.subject,''),i.blob_hash,
           NOT EXISTS(SELECT 1 FROM membership m WHERE m.item_id=page.id AND m.flags & :seen<>0)
         FROM page JOIN item i ON i.id=page.id LEFT JOIN mail_envelopes e ON e.item_id=page.id
         ORDER BY page.at DESC,page.id DESC"
        )
    };
    let bindings = named_params! {
        ":inbox": inbox, ":people": people, ":held": filter.held, ":term": term,
        ":at": at, ":id": id, ":take": filter.take as i64, ":seen": Flags::SEEN,
    };
    if let (Some(_), Some(term)) = (&inbox, term) {
        let many_hits = db.prepare_cached(
            "SELECT count(*) >= ?2 FROM (SELECT 1 FROM mail_search WHERE mail_search MATCH ?1 LIMIT ?2)",
        ).map_err(sql)?.query_row(params![term, SMALL_INBOX], |row| row.get::<_, bool>(0)).map_err(sql)?;
        if many_hits {
            // Try the newest eligible Inbox slice before joining or sorting all hits.
            // A full page proves that no earlier match is needed from beyond the slice.
            let candidates = format!(
                "candidates AS MATERIALIZED (
                     SELECT i.received_at AS at,i.id FROM item i INDEXED BY mail_items_by_time
                     WHERE :people='[]' AND (i.received_at,i.id)<(:at,:id)
                       AND EXISTS(SELECT 1 FROM membership m WHERE m.container_id=:inbox AND m.item_id=i.id)
                       {}
                     ORDER BY at DESC,id DESC LIMIT 512
                 ),",
                excludes.replace("{id}", "i.id"),
            );
            let select = "SELECT DISTINCT c.at,c.id FROM mail_search f
                          CROSS JOIN candidates c ON c.id=f.item_id
                          WHERE mail_search MATCH :term";
            let rows = mail_page(db, &page_query(&candidates, select), bindings)?;
            if rows.len() == filter.take {
                page.mails = rows;
                return Ok(());
            }
        }
    }
    page.mails = mail_page(db, &page_query("", &scope), bindings)?;
    Ok(())
}

fn mail_page(
    db: &rusqlite::Connection,
    query: &str,
    bindings: &[(&str, &dyn rusqlite::ToSql)],
) -> mds::Result<Vec<MailItem>> {
    let mut stmt = db.prepare_cached(query).map_err(sql)?;
    #[cfg(all(test, not(debug_assertions)))]
    crate::jmap::item_query_page_plan(db, "mail past", query, bindings);
    let rows = stmt
        .query_map(bindings, |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get::<_, String>(4)?,
                r.get(5)?,
            ))
        })
        .map_err(sql)?;
    rows.map(|row| {
        let (id, at, from, title, hash, unread) = row.map_err(sql)?;
        let blob = mds::blob::from_hex(&hash)
            .ok_or_else(|| mds::Error::Other("invalid mail blob hash".into()))?;
        Ok(MailItem {
            id,
            at,
            from,
            title,
            unread,
            blob,
        })
    })
    .collect()
}

const CHAT_SCOPE: &str =
    "FROM mail_chats c
     LEFT JOIN hits h ON h.chat_id=c.chat_id
     WHERE c.newest_at IS NOT NULL AND (c.archived_seq=0 OR c.last_seq>c.archived_seq)
       AND (:search=0 OR h.seq IS NOT NULL OR c.chat_id IN (SELECT value FROM json_each(:group_hits)))
       AND (:people='[]' OR (
           c.kind='group' AND c.chat_id IN (SELECT value FROM json_each(:groups))) OR (
           c.kind<>'group' AND (
                lower(c.peer_address) IN (SELECT value FROM json_each(:people)) OR
                c.peer_address IS NULL AND (
                    c.peer_key IN (SELECT value FROM json_each(:peers)) OR
                    (SELECT lower(CASE WHEN l.mine THEN json_extract(e.to_addrs,'$[0]') ELSE e.from_addr END)
                     FROM mail_chat_lines l JOIN mail_envelopes e ON e.item_id=l.item_id
                     WHERE l.chat_id=c.chat_id AND l.seq=c.newest_seq) IN (SELECT value FROM json_each(:people))
                )
           )))";

fn read_chats(
    db: &rusqlite::Connection,
    page: &mut PastItems,
    filter: &PastFilter<'_>,
    people: &str,
    term: Option<&str>,
) -> mds::Result<()> {
    let cte = format!(
        "WITH hits AS MATERIALIZED (
             SELECT l.chat_id,MAX(l.seq) AS seq FROM mail_search
             JOIN mail_chat_lines l ON l.item_id=mail_search.item_id
             WHERE :term IS NOT NULL AND mail_search MATCH :term AND {VISIBLE} GROUP BY l.chat_id
         )"
    );
    let common = named_params! {
        ":people": people, ":groups": filter.groups, ":peers": filter.peer_keys,
        ":group_hits": filter.group_text_hits, ":term": term, ":search": filter.text.is_some(),
    };
    if filter.cursor.is_none() {
        let cap = if filter.text.is_some() {
            "LIMIT 200"
        } else {
            ""
        };
        page.total += db
            .prepare_cached(&format!(
                "{cte} SELECT count(*) FROM (SELECT 1 {CHAT_SCOPE} {cap})"
            ))
            .map_err(sql)?
            .query_row(common, |r| r.get::<_, i64>(0))
            .map_err(sql)?;
    }
    let (at, id) = filter.seek("chat");
    let query = format!(
        "{cte} SELECT c.chat_id,c.newest_seq,c.newest_at,CASE
             WHEN c.chat_id IN (SELECT value FROM json_each(:group_hits)) THEN c.newest_seq ELSE h.seq END
         {CHAT_SCOPE} AND (c.newest_at,c.chat_id)<(:at,:id)
         ORDER BY c.newest_at DESC,c.chat_id DESC LIMIT :take"
    );
    let mut stmt = db.prepare_cached(&query).map_err(sql)?;
    let bindings = named_params! {
        ":people": people, ":groups": filter.groups, ":peers": filter.peer_keys,
        ":group_hits": filter.group_text_hits, ":term": term, ":search": filter.text.is_some(),
        ":at": at, ":id": id, ":take": filter.take as i64,
    };
    #[cfg(all(test, not(debug_assertions)))]
    crate::jmap::item_query_page_plan(db, "chat past", &query, bindings);
    let rows = stmt
        .query_map(bindings, |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })
        .map_err(sql)?;
    for row in rows {
        let (id, seq, at, match_seq) = row.map_err(sql)?;
        if let Some(mut row) = chat_row(db, &id, Some((seq, at)), match_seq, false)? {
            if row.addresses.theirs.is_none() && row.row["kind"] != "group" {
                let item = db
                    .prepare_cached(
                        "SELECT item_id FROM mail_chat_lines WHERE chat_id=?1 AND seq=?2",
                    )
                    .map_err(sql)?
                    .query_row(params![id, seq], |r| r.get::<_, Option<String>>(0))
                    .optional()
                    .map_err(sql)?
                    .flatten();
                if let Some(item) = item {
                    row.previous_address = historical_address(db, &item)?;
                }
            }
            page.chats.push((at, row));
        }
    }
    Ok(())
}
