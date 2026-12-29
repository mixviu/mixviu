// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{view::*, *};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};

#[derive(Serialize)]
pub(crate) struct PeerSummary {
    pub email: String,
    pub name: Option<String>,
    pub group: Option<Value>,
}

/// Most peer lookups for one page. A lookup is only repeated when a chat with a
/// new peer came in during the last one, so the first is nearly always enough.
pub(crate) const PEER_LOOKUPS: usize = 8;

pub(crate) struct MixedQuery {
    pub person: Option<BTreeSet<String>>,
    pub inbox: Option<ContainerId>,
    pub text: Option<String>,
    pub sort: EmailSort,
    pub opts: ListOpts,
    pub mode: MixedMode,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MixedMode {
    All,
    Chats,
    Mail,
}

pub(crate) struct MixedPage {
    pub ids: Vec<String>,
    pub chats: Map<String, Value>,
    pub total: u64,
    pub state: String,
}

#[derive(Default)]
pub(crate) struct MailboxMarks {
    pub chat_box: Option<String>,
    pub unread_chats: u64,
    pub unread_lines: HashMap<String, u64>,
}

#[derive(Serialize)]
struct Candidate {
    id: String,
    chat_id: String,
    peer_key: String,
    subject: String,
    sender: String,
    seq: i64,
    at: i64,
    match_seq: Option<i64>,
    previous_address: Option<String>,
}

fn chat_hits(db: &rusqlite::Connection, term: &str) -> mds::Result<HashMap<String, i64>> {
    if term.is_empty() {
        return Ok(HashMap::new());
    }
    db.prepare_cached(&format!(
        "SELECT l.chat_id,MAX(l.seq) FROM mail_search
         JOIN mail_chat_lines l ON l.item_id=mail_search.item_id
         WHERE mail_search MATCH ?1 AND {VISIBLE} GROUP BY l.chat_id"
    ))
    .map_err(sql)?
    .query_map([term], |r| Ok((r.get(0)?, r.get(1)?)))
    .map_err(sql)?
    .collect::<rusqlite::Result<HashMap<_, _>>>()
    .map_err(sql)
}

const CONTACT_MAIL: &str =
    "SELECT DISTINCT item_id FROM mail_addresses
     WHERE visible AND email IN (SELECT value FROM json_each(?1))";

#[derive(Default)]
struct ContactHits {
    mail: HashSet<String>,
    chats: HashMap<String, i64>,
}

fn contact_hits(
    db: &rusqlite::Connection,
    scope: &str,
    term: &str,
    marked: bool,
    mode: MixedMode,
) -> mds::Result<ContactHits> {
    if term.is_empty() {
        return Ok(ContactHits::default());
    }
    let mut sources = Vec::new();
    if mode != MixedMode::Chats {
        let exclude = if marked {
            "WHERE NOT EXISTS(SELECT 1 FROM mail_chat_lines l WHERE l.item_id=m.item_id)"
        } else {
            ""
        };
        sources.push(format!(
            "SELECT item_id,NULL,NULL FROM ({CONTACT_MAIL}) m {exclude}"
        ));
    }
    if marked && mode != MixedMode::Mail {
        sources.push(format!(
            "SELECT l.item_id,l.chat_id,l.seq FROM mail_chat_lines l WHERE {VISIBLE}"
        ));
    }
    if sources.is_empty() {
        return Ok(ContactHits::default());
    }

    // Search once and retain only hits that can appear on the page.
    let eligible = sources.join(" UNION ALL ");
    let mut stmt = db
        .prepare_cached(&format!(
            "WITH eligible(item_id,chat_id,seq) AS MATERIALIZED ({eligible})
             SELECT e.item_id,e.chat_id,e.seq FROM mail_search
             JOIN eligible e USING(item_id) WHERE mail_search MATCH ?2"
        ))
        .map_err(sql)?;
    let mut rows = stmt.query(params![scope, term]).map_err(sql)?;
    let mut hits = ContactHits::default();
    while let Some(row) = rows.next().map_err(sql)? {
        if let Some(chat_id) = row.get::<_, Option<String>>(1).map_err(sql)? {
            let seq = row.get(2).map_err(sql)?;
            let latest = hits.chats.entry(chat_id).or_insert(seq);
            *latest = (*latest).max(seq);
        } else {
            hits.mail.insert(row.get(0).map_err(sql)?);
        }
    }
    Ok(hits)
}

impl SqliteMailStore {
    pub(crate) fn mixed_page(
        &self,
        account: AccountId,
        query: MixedQuery,
        peers: impl Fn(&HashSet<String>) -> mds::Result<HashMap<String, PeerSummary>>,
    ) -> Result<MixedPage> {
        let set = account_id_to_setid(account);
        let mut asked = HashSet::new();
        let mut known = HashMap::new();
        let mut lookups = 0;
        loop {
            match self.mixed_page_at(&set, &query, &asked, &known) {
                Err(mds::Error::SetNotFound(_)) if query.inbox.is_none() => {
                    return Ok(MixedPage {
                        ids: Vec::new(),
                        chats: Map::new(),
                        total: 0,
                        state: "0:0:0:0".into(),
                    });
                }
                Err(mds::Error::SetNotFound(_)) => {
                    return Err(anyhow!(
                        "Mixed Email/query accepts only the Inbox in inMailbox."
                    ));
                }
                page => match page? {
                    Ok(page) => return Ok(page),
                    // The accounts DB is read with the mail set free: contact
                    // media holds the accounts DB while it opens the set.
                    Err(mut keys) => {
                        if lookups == PEER_LOOKUPS {
                            return Err(anyhow!(
                                "New chats keep arriving while the list is read. Try again."
                            ));
                        }
                        lookups += 1;
                        keys.retain(|key| !asked.contains(key));
                        known.extend(peers(&keys)?);
                        asked.extend(keys);
                    }
                },
            }
        }
    }

    /// The page, or the peer keys to look up first when `asked` lacks one.
    fn mixed_page_at(
        &self,
        set: &SetId,
        query: &MixedQuery,
        asked: &HashSet<String>,
        peer_map: &HashMap<String, PeerSummary>,
    ) -> mds::Result<std::result::Result<MixedPage, HashSet<String>>> {
        let requested = query.inbox.map(|id| id.0.to_string());
        self.mds.with_set_read(set, |db| {
            let db = db.unchecked_transaction().map_err(sql)?;
            let inbox = lookup_special_use_container(&db,SPECIAL_USE_INBOX)?.map(|id| id.0.to_string());
            if requested.as_ref().is_some_and(|id| Some(id) != inbox.as_ref()) {
                return Err(mds::Error::Other("Mixed Email/query accepts only the Inbox in inMailbox.".into()));
            }
            let marked = has_schema(&db)?;
            let term = query.text.as_deref().map(mds::container::fts_match_expr);
            let mut candidates = Vec::new();
            let mut peer_state = std::collections::hash_map::DefaultHasher::new();
            let headers = if marked {
                let mut stmt = db.prepare_cached(
                    "SELECT chat_id,CASE WHEN kind='group' THEN ':'||chat_id ELSE peer_key END,
                            topic,newest_seq,peer_address FROM mail_chats
                     WHERE archived_seq=0 OR last_seq>archived_seq ORDER BY chat_id",
                ).map_err(sql)?;
                let headers = stmt.query_map([], |r| Ok((
                    r.get::<_,String>(0)?,mailbox_key(r.get(1)?),r.get::<_,String>(2)?,r.get::<_,i64>(3)?,
                    r.get::<_,Option<String>>(4)?,
                ))).map_err(sql)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sql)?;
                headers
            } else {
                Vec::new()
            };
            if headers.iter().any(|(_,key,_,_,alias)| alias.is_none() && !asked.contains(key)) {
                return Ok(Err(headers.into_iter().filter_map(|(_,key,_,_,alias)| alias.is_none().then_some(key)).collect()));
            }
            let multiple = query.person.as_ref().is_some_and(|p| p.len() > 1);
            let (scope,mail_source,mail_where) = match &query.person {
                Some(person) => {
                    let available = addresses::available(&db)?;
                    if multiple {
                        let scope = if available {
                            Some(serde_json::to_string(person).map_err(|err| mds::Error::Other(err.to_string()))?)
                        } else {
                            None
                        };
                        (scope,format!("({CONTACT_MAIL}) m"),String::from("1"))
                    } else {
                        (person.first().filter(|_| available).cloned(),
                         "mail_addresses m".into(), String::from("m.email=?1 AND m.visible"))
                    }
                }
                None => (inbox,"membership m".into(),String::from("m.container_id=?1")),
            };
            let scoped_hits = match (multiple,scope.as_deref(),term.as_deref()) {
                (true,Some(scope),Some(term)) => Some(contact_hits(&db,scope,term,marked,query.mode)?),
                _ => None,
            };
            let (mail_hits,mut matches) = match scoped_hits {
                Some(hits) => (Some(hits.mail),(query.mode != MixedMode::Mail).then_some(hits.chats)),
                None if marked && query.mode != MixedMode::Mail =>
                    (None,term.as_deref().map(|term| chat_hits(&db,term)).transpose()?),
                None => (None,None),
            };
            if marked {
                for (chat_id,peer_key,topic,newest,alias) in headers {
                    let peer = if alias.is_none() { peer_map.get(&peer_key) } else { None };
                    // A folder-wide action compares the state across views.
                    peer_key.hash(&mut peer_state);
                    alias.as_ref().or_else(|| peer.map(|p| &p.email)).hash(&mut peer_state);
                    if let Some(group)=peer.and_then(|p|p.group.as_ref()){
                        group.hash(&mut peer_state);
                        if let (Some(text),Some(hits))=(&query.text,&mut matches) {
                            let term=text.trim().to_lowercase();
                            if !term.is_empty() && group["members"].as_array().is_some_and(|members|members.iter().any(|p|
                                ["name","email"].iter().any(|k|p[k].as_str().is_some_and(|s|s.to_lowercase().contains(&term)))
                            )) {hits.insert(chat_id.clone(),newest);}
                        }
                    }
                    if query.mode == MixedMode::Mail { continue; }
                    let match_seq = matches.as_ref().and_then(|hits| hits.get(&chat_id)).copied();
                    if matches.is_some() && match_seq.is_none() { continue; }
                    if let Some((id,seq,at)) = newest_visible(&db,&chat_id,newest)? {
                        let previous_address = match alias {
                            Some(alias) => Some(alias),
                            None if peer.is_none() => historical_address(&db,&id)?,
                            None => None,
                        };
                        let sender = peer.map(|p| p.email.as_str()).or(previous_address.as_deref())
                            .unwrap_or_default().to_ascii_lowercase();
                        if let Some(person) = &query.person {
                            let included = match peer.and_then(|p| p.group.as_ref()) {
                                Some(group) => group["left"] == false &&
                                    group["members"].as_array().is_some_and(|members| members.iter().any(|m|
                                        m["me"] == false && m["email"].as_str().is_some_and(|s| person.contains(&s.to_lowercase())))),
                                None => person.contains(&sender.to_lowercase()),
                            };
                            if !included { continue; }
                        }
                        let subject = if topic.is_empty() { sender.clone() } else { topic.to_ascii_lowercase() };
                        candidates.push(Candidate { id,chat_id,peer_key,subject,sender,seq,at,match_seq,previous_address });
                    }
                }
            }
            let (scope,mail_source,mut mail_where,mail_term) = if let Some(hits) = mail_hits {
                let scope = serde_json::to_string(&hits).map_err(|err| mds::Error::Other(err.to_string()))?;
                (Some(scope),"(SELECT value item_id FROM json_each(?1)) m".into(),String::from("1"),None)
            } else {
                (scope,mail_source,mail_where,term.as_deref())
            };
            if marked { mail_where.push_str(" AND NOT EXISTS(SELECT 1 FROM mail_chat_lines l WHERE l.item_id=m.item_id)"); }
            match mail_term {
                Some("") => mail_where.push_str(" AND 0"),
                Some(_) => mail_where.push_str(" AND m.item_id IN (SELECT item_id FROM mail_search WHERE mail_search MATCH ?2)"),
                None => {}
            }
            let mail_total: i64 = if query.mode == MixedMode::Chats || scope.is_none() { 0 } else {
                db.prepare_cached(&format!("SELECT COUNT(*) FROM {mail_source} WHERE {mail_where}"))
                    .map_err(sql)?.query_row(
                        rusqlite::params_from_iter([scope.as_deref(),mail_term].into_iter().take(if mail_term.is_some_and(|t| !t.is_empty()) {2} else {1})),
                        |r| r.get(0),
                    ).map_err(sql)?
            };
            let total = mail_total as u64 + candidates.len() as u64;
            let (order, envelope, key) = match query.sort {
                EmailSort::ReceivedAtAsc => ("at ASC,id ASC", "", "''"),
                EmailSort::ReceivedAtDesc => ("at DESC,id DESC", "", "''"),
                EmailSort::SubjectAsc => ("sort_key ASC,at DESC,id ASC", "LEFT JOIN mail_envelopes e ON e.item_id=i.id", "COALESCE(e.normalized_subject,'')"),
                EmailSort::SubjectDesc => ("sort_key DESC,at ASC,id DESC", "LEFT JOIN mail_envelopes e ON e.item_id=i.id", "COALESCE(e.normalized_subject,'')"),
                EmailSort::FromAsc => ("sort_key ASC,at DESC,id ASC", "LEFT JOIN mail_envelopes e ON e.item_id=i.id", "lower(COALESCE(e.from_addr,''))"),
                EmailSort::FromDesc => ("sort_key DESC,at ASC,id DESC", "LEFT JOIN mail_envelopes e ON e.item_id=i.id", "lower(COALESCE(e.from_addr,''))"),
            };
            let chat_key = match query.sort {
                EmailSort::SubjectAsc | EmailSort::SubjectDesc => "value->>'subject'",
                EmailSort::FromAsc | EmailSort::FromDesc => "value->>'sender'",
                _ => "''",
            };
            let mail_sql = if mail_total == 0 { String::new() } else {
                format!("UNION ALL SELECT i.id,i.received_at,{key},NULL FROM {mail_source}
                    JOIN item i ON i.id=m.item_id {envelope} WHERE {mail_where}")
            };
            let values = serde_json::to_string(&candidates).map_err(|err| mds::Error::Other(err.to_string()))?;
            let mut stmt = db.prepare_cached(&format!(
                "SELECT id,ordinal FROM (
                   SELECT value->>'id' id,value->>'at' at,{chat_key} sort_key,key ordinal FROM json_each(?3)
                   {mail_sql}
                 ) ORDER BY {order} LIMIT ?4 OFFSET ?5"
            )).map_err(sql)?;
            let page = stmt.query_map(params![scope,term,values,query.opts.limit,query.opts.offset], |r| {
                Ok((r.get::<_,String>(0)?,r.get::<_,Option<i64>>(1)?))
            }).map_err(sql)?;
            let mut ids = Vec::new();
            let mut chats = Map::new();
            for row in page {
                let (id,ordinal) = row.map_err(sql)?;
                if let Some(n) = ordinal {
                    let c = &candidates[n as usize];
                    if let Some(mut row) = chat_row(&db,&c.chat_id,Some((c.seq,c.at)),c.match_seq,false)? {
                        let peer = if row.addresses.theirs.is_none() { peer_map.get(&c.peer_key) } else { None };
                        row.row["peer"] = json!({
                            "email":peer.map(|p| &p.email).or(c.previous_address.as_ref()),
                            "name":peer.and_then(|p| p.name.as_ref())
                        });
                        if let Some(group)=peer.and_then(|p|p.group.as_ref()){
                            for field in ["peer","members","left"]{row.row[field]=group[field].clone();}
                        }
                        chats.insert(id.clone(),row.row);
                    }
                }
                ids.push(id);
            }
            let (email,mailbox) = db.query_row(
                "SELECT COALESCE(MAX(set_change_seq),0),
                        MAX(COALESCE((SELECT MAX(container_change_set_seq) FROM container_change_set),0),
                            COALESCE(MAX(container_change_set_floor),0)) FROM set_state",
                [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?)),
            ).map_err(sql)?;
            let revision = if marked { chat_revision(&db)? } else { 0 };
            let state = format!("{email}:{mailbox}:{revision}:{}",peer_state.finish());
            Ok(Ok(MixedPage { ids,chats,total,state }))
        })
    }

    pub(crate) fn mailbox_snapshot(
        &self,
        account: AccountId,
        chat: bool,
    ) -> Result<(Vec<MailboxRecord>, Option<MailboxMarks>, String)> {
        let set = account_id_to_setid(account);
        match self.mds.with_set_read(&set, |db| {
            let snapshot = db.unchecked_transaction().map_err(sql)?;
            let mailboxes = Self::mailboxes_at(&snapshot)?;
            let marks = if chat && has_schema(&snapshot)? {
                Some(Self::chat_mailbox_marks_at(&snapshot)?)
            } else {
                chat.then(MailboxMarks::default)
            };
            let (_, state) = Self::mail_states_at(&snapshot, &set)?;
            Ok((mailboxes, marks, state))
        }) {
            Err(mds::Error::SetNotFound(_)) => {
                Ok((Vec::new(), chat.then(MailboxMarks::default), "0:0".into()))
            }
            result => Ok(result?),
        }
    }

    fn chat_mailbox_marks_at(db: &rusqlite::Connection) -> mds::Result<MailboxMarks> {
        let chat_box = db
            .query_row(
                "SELECT container_id FROM mail_chat_box WHERE id=1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        let mut stmt = db
            .prepare_cached(
                "SELECT chat_id,newest_seq,unread FROM mail_chats c
                 WHERE c.muted=0 AND (c.archived_seq=0 OR c.last_seq>c.archived_seq)",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(sql)?;
        let mut unread_chats = 0;
        for row in rows {
            let (id, stored_seq, stored_unread) = row.map_err(sql)?;
            let newest = newest_visible(db, &id, stored_seq)?.map_or(0, |(_, seq, _)| seq);
            let unread = if newest == stored_seq {
                stored_unread
            } else {
                visible_tally(db, &id)?.1
            };
            if unread > 0 && newest > 0 {
                unread_chats += 1;
            }
        }
        let mut stmt = db
            .prepare_cached(
                "SELECT c.id,COUNT(*) FROM container c
                 CROSS JOIN membership m ON m.container_id=c.id
                 JOIN mail_chat_lines l ON l.item_id=m.item_id
                 WHERE c.id<>COALESCE(?1,'') AND m.flags & ?2=0 GROUP BY c.id",
            )
            .map_err(sql)?;
        let counts = stmt
            .query_map(params![chat_box, Flags::SEEN], |r| {
                Ok((r.get(0)?, r.get::<_, i64>(1)? as u64))
            })
            .map_err(sql)?
            .collect::<rusqlite::Result<HashMap<_, _>>>()
            .map_err(sql)?;
        Ok(MailboxMarks {
            chat_box,
            unread_chats,
            unread_lines: counts,
        })
    }
}
