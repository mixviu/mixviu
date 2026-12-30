// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_LINE_RESPONSE: usize = 1024 * 1024;
const WAITING_MS: i64 = 10_000;

pub(crate) struct ChatRow {
    pub peer_key: String,
    pub previous_address: Option<String>,
    pub addresses: PairAddresses,
    pub row: Value,
}

pub(crate) struct ChatRows {
    pub revision: i64,
    pub rows: Vec<ChatRow>,
    pub missing: Vec<String>,
    pub peer_keys: Vec<String>,
    pub alias_pairs: Vec<(String, PairAddresses)>,
}

#[derive(Clone, Copy)]
pub(crate) enum LineWindow {
    After(i64),
    Before(i64),
    Around(i64),
    Newest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ChatPatch {
    pub muted: Option<bool>,
    pub starred: Option<bool>,
    pub read_to: Option<i64>,
    pub archived_to: Option<i64>,
    pub trash_to: Option<i64>,
    pub discard: Option<Uuid>,
}

pub(crate) enum PatchError {
    NotFound,
    OutOfRange,
    CannotDiscard,
}

pub(super) fn chat_revision(db: &rusqlite::Connection) -> mds::Result<i64> {
    db.query_row("SELECT revision FROM mail_chat_state WHERE id=1", [], |r| {
        r.get(0)
    })
    .optional()
    .map(|n| n.unwrap_or(0))
    .map_err(sql)
}

pub(super) fn newest_visible(
    db: &rusqlite::Connection,
    id: &str,
    newest: i64,
) -> mds::Result<Option<(String, i64, i64)>> {
    let mut stmt = db
        .prepare_cached(&format!(
            "SELECT i.id,l.seq,i.received_at FROM mail_chat_lines l JOIN item i ON i.id=l.item_id
         WHERE l.chat_id=?1 AND l.seq=?2 AND {VISIBLE}"
        ))
        .map_err(sql)?;
    let map = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
    if let Some(row) = stmt
        .query_row(params![id, newest], map)
        .optional()
        .map_err(sql)?
    {
        return Ok(Some(row));
    }
    db.prepare_cached(&format!(
        "SELECT i.id,l.seq,i.received_at FROM mail_chat_lines l JOIN item i ON i.id=l.item_id
         WHERE l.chat_id=?1 AND {VISIBLE} ORDER BY l.seq DESC LIMIT 1"
    ))
    .map_err(sql)?
    .query_row([id], map)
    .optional()
    .map_err(sql)
}

pub(super) fn historical_address(
    db: &rusqlite::Connection,
    item: &str,
) -> mds::Result<Option<String>> {
    db.prepare_cached(
        "SELECT CASE WHEN l.mine THEN json_extract(e.to_addrs,'$[0]') ELSE e.from_addr END
         FROM mail_chat_lines l JOIN mail_envelopes e ON e.item_id=l.item_id WHERE l.item_id=?1",
    )
    .map_err(sql)?
    .query_row([item], |r| r.get(0))
    .optional()
    .map(Option::flatten)
    .map_err(sql)
}

pub(super) fn visible_tally(db: &rusqlite::Connection, id: &str) -> mds::Result<(i64, i64)> {
    db.prepare_cached(&format!(
        "SELECT COUNT(*),COALESCE(SUM(NOT l.mine AND NOT EXISTS(
            SELECT 1 FROM membership m WHERE m.item_id=l.item_id AND m.flags & ?2 <> 0
         )),0) FROM mail_chat_lines l WHERE l.chat_id=?1 AND {VISIBLE}"
    ))
    .map_err(sql)?
    .query_row(params![id, Flags::SEEN], |r| Ok((r.get(0)?, r.get(1)?)))
    .map_err(sql)
}

pub(super) fn chat_row(
    db: &rusqlite::Connection,
    id: &str,
    newest: Option<(i64, i64)>,
    match_seq: Option<i64>,
    count: bool,
) -> mds::Result<Option<ChatRow>> {
    let Some((
        kind,
        peer_key,
        topic,
        last,
        stored_newest,
        unread,
        muted,
        archived,
        starred,
        started,
        addresses,
    )) = db
        .prepare_cached(
            "SELECT kind,peer_key,topic,last_seq,newest_seq,unread,muted,archived_seq,starred,started_at,
                    my_address,peer_address
             FROM mail_chats WHERE chat_id=?1",
        )
        .map_err(sql)?
        .query_row([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                mailbox_key(r.get(1)?),
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, bool>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, bool>(8)?,
                r.get::<_, i64>(9)?,
                PairAddresses {
                    mine: r.get(10)?,
                    theirs: r.get(11)?,
                },
            ))
        })
        .optional()
        .map_err(sql)?
    else {
        return Ok(None);
    };
    let (newest, previous_address) = if count {
        match newest_visible(db, id, stored_newest)? {
            Some((item, seq, at)) => (Some((seq, at)), historical_address(db, &item)?),
            None => (None, None),
        }
    } else {
        (newest, None)
    };
    let newest_seq = newest.map_or(0, |(seq, _)| seq);
    let counts = if count || newest_seq != stored_newest {
        Some(visible_tally(db, id)?)
    } else {
        None
    };
    let stuck = db.prepare_cached(&format!(
        "SELECT l.line_id,l.seq,l.state FROM mail_chat_lines l JOIN item i ON i.id=l.item_id
         WHERE l.chat_id=?1 AND l.mine=1 AND l.state IN ('waiting','failed') AND l.item_id IS NOT NULL
           AND (l.state='failed' OR i.received_at<?2 OR ?3) AND {VISIBLE}
         ORDER BY l.seq DESC LIMIT 1"
    )).map_err(sql)?.query_row(
        params![id,datetime::Utc::now().timestamp_millis()-if kind=="group"{600_000}else{WAITING_MS},peer_key.contains('@')],
        |r| Ok(json!({"lineId":r.get::<_, String>(0)?, "seq":r.get::<_, i64>(1)?, "state":r.get::<_, LineState>(2)?})),
    ).optional().map_err(sql)?;
    let mut row = json!({
        "id": id, "kind": kind, "topic": topic, "lastSeq": last,
        "newestSeq": newest_seq,
        "newestAt": newest.map(|(_,at)| utc_date(at)),
        "startedAt": utc_date(started),
        "unread": counts.map_or(unread, |(_,unread)| unread), "muted": muted,
        "archived": archived > 0 && archived >= last,
        "starred": starred, "stuck": stuck, "matchSeq": match_seq
    });
    if peer_key.contains('@')
        && let Some(seq) = row["stuck"]["seq"].as_i64()
    {
        crate::jmap::chat::peer::reason(db, id, seq, &mut row["stuck"])?;
    }
    if kind == "group" {
        row["parentId"] = json!(
            db.prepare_cached("SELECT parent_id FROM mail_chat_links WHERE chat_id=?1")
                .map_err(sql)?
                .query_row([id], |r| r.get::<_, String>(0))
                .optional()
                .map_err(sql)?
        );
    }
    if count && let Some((total, _)) = counts {
        row["lines"] = json!(total);
    }
    Ok(Some(ChatRow {
        peer_key,
        previous_address,
        addresses,
        row,
    }))
}

pub(crate) fn utc_date(millis: i64) -> Option<String> {
    datetime::DateTime::<datetime::Utc>::from_timestamp_millis(millis)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

fn last_seq(db: &rusqlite::Connection, id: &str) -> mds::Result<Option<i64>> {
    db.prepare_cached("SELECT last_seq FROM mail_chats WHERE chat_id=?1")
        .map_err(sql)?
        .query_row([id], |r| r.get(0))
        .optional()
        .map_err(sql)
}

fn trash_mailbox(tx: &mut mds::SqliteSetTx<'_>) -> mds::Result<ContainerId> {
    if let Some(id) = lookup_special_use_container(tx.tx(), SPECIAL_USE_TRASH)? {
        return Ok(id);
    }
    let attrs = jmap_attrs_for_create(Some(MailboxRole::Trash), 0, false);
    let id = match tx.create_container_named(None, "Trash", &attrs) {
        Err(mds::Error::ContainerAlreadyExists { .. }) => {
            tx.create_container_named(None, &format!("Trash {}", Uuid::new_v4()), &attrs)?
        }
        result => result?,
    };
    imap_allocate_uidvalidity(tx.tx(), &id)?;
    Ok(id)
}

impl SqliteMailStore {
    pub(crate) fn chat_rows(
        &self,
        account: AccountId,
        ids: Option<Vec<String>>,
    ) -> Result<ChatRows> {
        let (revision, rows, missing, peer_keys, alias_pairs) = self.read_chat(account, |db| {
            let ids = match &ids {
                Some(ids) => ids.clone(),
                None => db
                    .prepare("SELECT chat_id FROM mail_chats ORDER BY chat_id")
                    .map_err(sql)?
                    .query_map([], |r| r.get(0))
                    .map_err(sql)?
                    .collect::<rusqlite::Result<Vec<String>>>()
                    .map_err(sql)?,
            };
            let mut rows = Vec::new();
            let mut missing = Vec::new();
            for id in ids {
                match chat_row(db, &id, None, None, true)? {
                    Some(row) => rows.push(row),
                    None => missing.push(id),
                }
            }
            let peer_keys = db
                .prepare_cached(
                    "SELECT DISTINCT CASE WHEN kind='group' THEN ':'||chat_id ELSE peer_key END AS k
                     FROM mail_chats WHERE my_address IS NULL AND peer_address IS NULL ORDER BY k",
                )
                .map_err(sql)?
                .query_map([], |r| r.get(0))
                .map_err(sql)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sql)?;
            let alias_pairs = db
                .prepare_cached(
                    "SELECT DISTINCT peer_key,my_address,peer_address FROM mail_chats
                     WHERE my_address IS NOT NULL OR peer_address IS NOT NULL
                     ORDER BY peer_key,my_address,peer_address",
                )
                .map_err(sql)?
                .query_map([], |r| {
                    Ok((
                        mailbox_key(r.get(0)?),
                        PairAddresses {
                            mine: r.get(1)?,
                            theirs: r.get(2)?,
                        },
                    ))
                })
                .map_err(sql)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sql)?;
            Ok((
                Some(chat_revision(db)?),
                rows,
                missing,
                peer_keys,
                alias_pairs,
            ))
        })?;
        let missing = if revision.is_none() {
            ids.unwrap_or_default()
        } else {
            missing
        };
        Ok(ChatRows {
            revision: revision.unwrap_or(0),
            rows,
            missing,
            peer_keys,
            alias_pairs,
        })
    }

    pub(crate) fn standing_chat(
        &self,
        account: AccountId,
        peer_key: &str,
        addresses: &PairAddresses,
    ) -> Result<Option<String>> {
        Ok(self.read_chat(account, |db| {
            db.prepare_cached(
                "SELECT chat_id FROM mail_chats WHERE kind='pair' AND topic='' AND peer_key=?1
                 AND COALESCE(my_address,'')=?2 AND COALESCE(peer_address,'')=?3",
            )
            .map_err(sql)?
            .query_row(
                params![
                    stored_peer_key(peer_key, addresses).as_ref(),
                    addresses.mine.as_deref().unwrap_or_default(),
                    addresses.theirs.as_deref().unwrap_or_default()
                ],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)
        })?)
    }

    pub(crate) fn chat_lines(
        &self,
        account: AccountId,
        id: &str,
        window: LineWindow,
        limit: usize,
        decorate: impl Fn(&rusqlite::Connection, i64, &mut Value) -> mds::Result<()>,
    ) -> Result<Option<Value>> {
        Ok(self.read_chat(account, |db| {
            let Some((last, addresses)) = db
                .prepare_cached(
                    "SELECT last_seq,my_address,peer_address FROM mail_chats WHERE chat_id=?1",
                )
                .map_err(sql)?
                .query_row([id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        PairAddresses {
                            mine: r.get(1)?,
                            theirs: r.get(2)?,
                        },
                    ))
                })
                .optional()
                .map_err(sql)?
            else {
                return Ok(None);
            };
            let (range, order, boundary) = match window {
                LineWindow::After(seq) => ("l.seq>?2", "l.seq ASC", seq),
                LineWindow::Before(seq) => ("l.seq<?2", "l.seq DESC", seq),
                LineWindow::Around(seq) => ("1", "ABS(l.seq-?2),l.seq", seq),
                LineWindow::Newest => ("l.seq<=?2", "l.seq DESC", last),
            };
            let mut stmt = db
                .prepare_cached(&format!(
                    "SELECT l.seq,l.line_id,i.id,l.mine,l.state,i.received_at,i.blob_hash
                 FROM mail_chat_lines l JOIN item i ON i.id=l.item_id
                 WHERE l.chat_id=?1 AND {range} AND {VISIBLE} ORDER BY {order} LIMIT ?3"
                ))
                .map_err(sql)?;
            let mut rows = stmt
                .query(params![id, boundary, limit as i64 + 1])
                .map_err(sql)?;
            let mut lines = Vec::new();
            let mut bytes = 0;
            let mut more = false;
            while let Some(row) = rows.next().map_err(sql)? {
                if lines.len() == limit {
                    more = true;
                    break;
                }
                let hex: String = row.get(6).map_err(sql)?;
                let blob = blob::from_hex(&hex)
                    .ok_or_else(|| mds::Error::Other("invalid chat blob hash".into()))?;
                let raw = self.mds.get_blob(&blob)?;
                let message = mail_parser::MessageParser::default()
                    .parse(&raw)
                    .ok_or_else(|| mds::Error::Other("invalid chat message".into()))?;
                let body = message
                    .body_text(0)
                    .ok_or_else(|| mds::Error::Other("missing chat text".into()))?;
                let seq: i64 = row.get(0).map_err(sql)?;
                let mine: bool = row.get(3).map_err(sql)?;
                let state: LineState = row.get(4).map_err(sql)?;
                let mut line = json!({
                    "seq": seq, "lineId": row.get::<_, String>(1).map_err(sql)?,
                    "id": row.get::<_, String>(2).map_err(sql)?,
                    "mine": mine,
                    "state": state,
                    "at": utc_date(row.get(5).map_err(sql)?), "text": body,
                });
                if state == LineState::ChatDisabled {
                    line["reason"] = crate::jmap::chat::chat_disabled_reason();
                }
                if addresses != PairAddresses::default() {
                    let (from, to) = if mine {
                        (&addresses.mine, &addresses.theirs)
                    } else {
                        (&addresses.theirs, &addresses.mine)
                    };
                    let envelope = crate::jmap::email::build_envelope(&message);
                    line["from"] =
                        json!({"email":from.as_ref().unwrap_or(&envelope.from),"name":null});
                    line["to"] = json!({"email":to.as_ref().or(envelope.to.first()),"name":null});
                }
                let files = files::of_line(db, id, seq)?;
                if !files.is_empty() {
                    line["files"] = files::entries(&files);
                }
                decorate(db, seq, &mut line)?;
                bytes += serde_json::to_vec(&line)
                    .map_err(|err| mds::Error::Other(err.to_string()))?
                    .len()
                    + 1;
                // Reserve space for the response metadata and IDs.
                if bytes + 128 > MAX_LINE_RESPONSE {
                    more = true;
                    break;
                }
                lines.push((seq, line));
            }
            lines.sort_unstable_by_key(|(seq, _)| *seq);
            Ok(Some(json!({
                "chatId":id, "lastSeq":last, "more":more,
                "lines":lines.into_iter().map(|(_,line)| line).collect::<Vec<_>>()
            })))
        })?)
    }

    pub(crate) fn chat_receipt(
        &self,
        account: AccountId,
        chat: &Chat,
        line_id: &str,
    ) -> Result<bool> {
        Ok(self.read_chat(account, |db| {
            let owner = db.query_row(
                "SELECT peer_key=?2 AND topic=?3 AND kind='pair' AND my_address IS ?4 AND peer_address IS ?5
                 FROM mail_chats WHERE chat_id=?1",
                params![chat.id,chat.stored_peer_key().as_ref(),chat.topic,chat.addresses.mine,chat.addresses.theirs],
                |row| row.get::<_, bool>(0),
            ).optional().map_err(sql)?;
            match owner {
                None => Ok(false),
                Some(false) => Err(mds::Error::Other("chat peer identity mismatch".into())),
                Some(true) => db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM mail_chat_lines WHERE chat_id=?1 AND mine=0 AND line_id=?2)",
                    params![chat.id,line_id], |r| r.get(0),
                ).map_err(sql),
            }
        })?)
    }

    pub(crate) fn patch_chat(
        &self,
        account: AccountId,
        id: &str,
        patch: &ChatPatch,
        receipt: Option<bool>,
        group: Option<&[String]>,
    ) -> Result<std::result::Result<Option<&'static str>, PatchError>> {
        let result = self.with_mail_tx(account, false, &account_id_to_setid(account), |tx| {
            let Some(last) = (if has_schema(tx.tx())? { last_seq(tx.tx(),id)? } else { None })
                else { return Ok(Err(PatchError::NotFound)) };
            if [patch.read_to,patch.archived_to,patch.trash_to].into_iter().flatten().any(|n| !(0..=last).contains(&n)) {
                return Ok(Err(PatchError::OutOfRange));
            }

            let discarded = if let Some(line_id) = patch.discard {
                let row = tx.tx().query_row(
                    &format!("SELECT l.item_id,l.state,i.received_at,{VISIBLE}
                     FROM mail_chat_lines l LEFT JOIN item i ON i.id=l.item_id
                     WHERE l.chat_id=?1 AND l.mine=1 AND l.line_id=?2"),
                    params![id,line_id.to_string()],
                    |r| Ok((r.get::<_, Option<String>>(0)?,r.get::<_, LineState>(1)?,
                            r.get::<_, Option<i64>>(2)?,r.get::<_, bool>(3)?)),
                ).optional().map_err(sql)?;
                let Some((item,state,at,visible)) = row else { return Ok(Err(PatchError::CannotDiscard)) };
                if let Some(received)=group {
                    let Some((seq,changed,ready,copies))=tx.tx().query_row(
                        "SELECT seq,event IS NOT NULL AND revision IS NOT NULL,revision IS NOT NULL OR reason IS NOT NULL,copies
                        FROM mail_chat_line_info WHERE chat_id=?1 AND sent_id=?2 AND request IS NOT NULL",
                        params![id,line_id.to_string()],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,bool>(1)?,r.get::<_,bool>(2)?,r.get::<_,Option<i64>>(3)?)))
                        .optional().map_err(sql)? else { return Ok(Err(PatchError::CannotDiscard)) };
                    if !ready{return Ok(Err(PatchError::CannotDiscard))}
                    for key in received {
                        tx.tx().execute("DELETE FROM mail_chat_copies WHERE chat_id=?1 AND seq=?2 AND member_key=?3",
                            params![id,seq,key]).map_err(sql)?;
                    }
                    let missing=tx.tx().query_row("SELECT count(*) FROM mail_chat_copies WHERE chat_id=?1 AND seq=?2",
                        params![id,seq],|r|r.get::<_,i64>(0)).map_err(sql)?;
                    let delivered=copies.unwrap_or(0)>missing;
                    tx.tx().execute("UPDATE mail_chat_copies SET state='dropped' WHERE chat_id=?1 AND seq=?2 AND state='waiting'",
                        params![id,seq]).map_err(sql)?;
                    tx.tx().execute("UPDATE mail_chat_lines SET state=?3 WHERE chat_id=?1 AND seq=?2",
                        params![id,seq,if delivered||changed{"delivered"}else{"failed"}]).map_err(sql)?;
                    tx.tx().execute("UPDATE mail_chat_attempts SET flight=NULL WHERE chat_id=?1 AND seq=?2",
                        params![id,seq]).map_err(sql)?;
                    let newly_uncertain=tx.tx().execute(
                        "UPDATE mail_chat_attempts SET reason='mayHaveArrived'
                         WHERE chat_id=?1 AND seq=?2 AND tries>0 AND reason IS NOT 'mayHaveArrived'
                         -- An earlier try can still arrive after a final refusal.
                         AND NOT (tries=1 AND refused)",params![id,seq]).map_err(sql)?!=0;
                    if newly_uncertain {tx.tx().execute("INSERT OR IGNORE INTO mail_chat_withdrawals SELECT chat_id,seq,member_key FROM mail_chat_attempts WHERE chat_id=?1 AND seq=?2 AND reason='mayHaveArrived'",params![id,seq]).map_err(sql)?;}
                    let uncertain=tx.tx().query_row("SELECT EXISTS(SELECT 1 FROM mail_chat_attempts WHERE chat_id=?1 AND seq=?2 AND reason='mayHaveArrived')",params![id,seq],|r|r.get::<_,bool>(0)).map_err(sql)?;
                    if uncertain {Some("mayHaveArrived")}else if delivered || changed {Some("delivered")}else{
                        if let Some(item)=item {
                            let item=item_id(&item)?;
                            for (mailbox,_,_) in tx.item_memberships(&item)?{tx.remove_membership(&item,&mailbox)?;}
                            reap_mail_search_if_item_gone(tx.tx(),&item)?;
                        }
                        Some("discarded")
                    }
                }else{match receipt {
                    Some(true) => {
                        tx.tx().execute(
                            "UPDATE mail_chat_lines SET state='delivered' WHERE chat_id=?1 AND mine=1 AND line_id=?2",
                            params![id,line_id.to_string()],
                        ).map_err(sql)?;
                        Some("delivered")
                    }
                    Some(false) if visible && (matches!(state, LineState::Failed | LineState::ChatDisabled) || (state == LineState::Waiting &&
                        at.is_some_and(|at| at < datetime::Utc::now().timestamp_millis()-WAITING_MS))) => {
                        let item = item_id(item.as_deref().unwrap_or_default())?;
                        for (mailbox, _, _) in tx.item_memberships(&item)? {
                            tx.remove_membership(&item,&mailbox)?;
                        }
                        reap_mail_search_if_item_gone(tx.tx(), &item)?;
                        Some("discarded")
                    }
                    _ => return Ok(Err(PatchError::CannotDiscard)),
                }}
            } else { None };
            if let Some(upper) = patch.read_to {
                for item in marked_items(tx.tx(), id, upper, true)? {
                    for (mailbox, flags, _) in tx.item_memberships(&item)? {
                        if flags.0 & Flags::SEEN == 0 {
                            tx.store_flags(&item,&mailbox,Flags(flags.0 | Flags::SEEN))?;
                        }
                    }
                }
            }
            if let Some(upper) = patch.trash_to {
                let items = marked_items(tx.tx(), id, upper, false)?;
                if !items.is_empty() {
                    let trash = trash_mailbox(tx)?;
                    for item in items {
                        let memberships = tx.item_memberships(&item)?;
                        if !memberships.iter().any(|(mb,_,_)| *mb == trash)
                            && let Some((source,_,_)) = memberships.first()
                        {
                            tx.add_membership_from(&item,source,&trash)?;
                        }
                        for (mailbox,_,_) in memberships {
                            if mailbox != trash { tx.remove_membership(&item,&mailbox)?; }
                        }
                    }
                }
            }
            tx.tx().execute(
                "UPDATE mail_chats SET muted=COALESCE(?2,muted),starred=COALESCE(?3,starred),
                 archived_seq=COALESCE(?4,archived_seq) WHERE chat_id=?1",
                params![id,patch.muted,patch.starred,patch.archived_to],
            ).map_err(sql)?;
            Ok(Ok(discarded))
        });
        match result {
            Err(mds::Error::SetNotFound(_)) => Ok(Err(PatchError::NotFound)),
            result => Ok(result?),
        }
    }
}

fn item_id(id: &str) -> mds::Result<ItemId> {
    Ok(ItemId(
        Uuid::parse_str(id).map_err(|e| mds::Error::Other(e.to_string()))?,
    ))
}

fn marked_items(
    db: &rusqlite::Connection,
    id: &str,
    upper: i64,
    incoming_only: bool,
) -> mds::Result<Vec<ItemId>> {
    db.prepare_cached(
        "SELECT item_id FROM mail_chat_lines WHERE chat_id=?1 AND seq<=?2
            AND item_id IS NOT NULL AND (NOT ?3 OR NOT mine)",
    )
    .map_err(sql)?
    .query_map(params![id, upper, incoming_only], |r| r.get::<_, String>(0))
    .map_err(sql)?
    .map(|r| item_id(&r.map_err(sql)?))
    .collect()
}
