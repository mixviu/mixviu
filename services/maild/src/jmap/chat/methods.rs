// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::{MAX_OBJECTS_PER_CALL, types::JmapMethodError};
use super::*;
use crate::mailstore::{
    EmailQueryFilter, EmailSort, ListOpts,
    chat::{ChatPatch, LineWindow, MixedMode, MixedQuery, PatchError, PeerSummary},
};
use serde_json::{Map, json};

use std::{
    collections::{BTreeSet, HashMap},
    hash::{DefaultHasher, Hash, Hasher},
};

pub(in crate::jmap) async fn people(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    aliases: &Arc<::props::Runtime>,
    account: i32,
    args: Value,
) -> Result<Value> {
    let limit = args
        .get("limit")
        .map_or(Some(20), Value::as_u64)
        .filter(|n| (1..=100).contains(n))
        .ok_or_else(|| arguments("limit must be between 1 and 100."))? as usize;
    let primary = crate::db::account::get_by_id(&db.conn, account)
        .await?
        .ok_or(Refusal::Recipient)?;
    let mut own = std::collections::HashSet::from([primary.email.to_ascii_lowercase()]);
    use crate::props::aliases;
    for record in aliases
        .store()
        .list(&aliases::namespace_name())
        .await?
        .value
    {
        let address = aliases::canon(&record.key.key);
        if aliases::sender_authorized(aliases, &address, &primary.email).await {
            own.insert(address);
        }
    }
    let store = store.clone();
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || {
        let mut people = store.people(account, &own, limit, |key| {
            let conn = conn
                .lock()
                .map_err(|_| anyhow!("account DB lock poisoned"))?;
            Ok(member(&conn, "chat_key", key)?.map(|p| (p.address, p.name)))
        })?;
        let more = people.len() > limit;
        people.truncate(limit);
        Ok(json!({"accountId":account.to_string(),"people":people,"more":more}))
    })
    .await?
}

pub(super) fn error(kind: &str, description: &str) -> anyhow::Error {
    JmapMethodError {
        error_type: kind.into(),
        description: Some(description.into()),
    }
    .into()
}

fn arguments(description: &str) -> anyhow::Error {
    error("invalidArguments", description)
}

pub(in crate::jmap) async fn call(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    account: i32,
    method: &str,
    args: Value,
) -> Result<Value> {
    match method {
        "Chat/get" => get(db, store, domains, account, args).await,
        "Chat/lines" => lines(db, store, account, args).await,
        "Chat/set" => set(db, store, domains, account, args).await,
        "Chat/lookup" => lookup(db, store, domains, account, args).await,
        _ => Err(error("unknownMethod", "Unknown Chat method.")),
    }
    .map_err(|err| {
        if err.is::<AliasUnavailable>() {
            error("serverUnavailable", &err.to_string())
        } else {
            err
        }
    })
}

async fn get(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    account: i32,
    args: Value,
) -> Result<Value> {
    let ids: Option<Vec<String>> = serde_json::from_value(args["ids"].clone())
        .map_err(|_| arguments("ids must be null or a list of chat IDs."))?;
    if ids
        .as_ref()
        .is_some_and(|ids| ids.len() > MAX_OBJECTS_PER_CALL)
    {
        return Err(error("requestTooLarge", "Too many chat IDs."));
    }
    let rule = store.groups.settings.0.borrow().clone();
    let store = store.clone();
    let conn = db.conn.clone();
    let (view, viewer, peers, lists) = tokio::task::spawn_blocking(move || {
        let view = store.chat_rows(account, ids)?;
        let keys = view
            .peer_keys
            .iter()
            .chain(view.alias_pairs.iter().map(|(key, _)| key))
            .collect::<BTreeSet<_>>();
        let keys = serde_json::to_string(&keys)?;
        let conn = conn
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))?;
        let viewer = member(&conn, "id", account)?.ok_or(Refusal::Recipient)?;
        let peers = conn
            .prepare_cached(
                "SELECT id,email,chat_key,COALESCE(quota,0),allowed_recipients,name,
                    substr(password,1,1)='!' FROM accounts
             WHERE chat_key IN (SELECT value FROM json_each(?1))
             UNION ALL SELECT 0,address,full_key,0,NULL,name,last_answer IS 'gone'
             FROM chat_people WHERE full_key IN (SELECT value FROM json_each(?1))",
            )?
            .query_map([keys], member_row)?
            .map(|row| row.map(|peer| (peer.key.clone(), peer)))
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        let mut lists = HashMap::new();
        for key in &view.peer_keys {
            if let Some(id) = key.strip_prefix(':') {
                lists.insert(id.to_string(), groups::summary(&conn, account, id)?);
            }
        }
        Ok::<_, anyhow::Error>((view, viewer, peers, lists))
    })
    .await??;

    let own = domain(&viewer.address).to_ascii_lowercase();
    let mut groups = HashMap::new();
    if !peers.is_empty() {
        let names: BTreeSet<_> = peers
            .values()
            .map(|peer| domain(&peer.address).to_ascii_lowercase())
            .chain(view.alias_pairs.iter().flat_map(|(_, addresses)| {
                [&addresses.mine, &addresses.theirs]
                    .into_iter()
                    .flatten()
                    .map(|address| domain(address).to_ascii_lowercase())
            }))
            .chain([own.clone()])
            .collect();
        for name in names {
            groups.insert(name.clone(), group(domains, &name).await?);
        }
    }

    // State covers the account's peer projections even for an IDs subset.
    let mut digest = DefaultHasher::new();
    let mut available = HashMap::new();
    for key in &view.peer_keys {
        key.hash(&mut digest);
        if let Some(id) = key.strip_prefix(':') {
            lists[id].hash(&mut digest);
            continue;
        }
        let peer = peers.get(key);
        let can_chat = if key.contains('@') {
            peer.is_some_and(|p| !p.locked)
                && !rule.unreadable
                && rule
                    .node(domain(key))
                    .is_some_and(|node| rule.neighbours.contains(node))
        } else if let Some(peer) = peer {
            let peer_domain = domain(&peer.address).to_ascii_lowercase();
            admitted_for_groups(
                &viewer,
                &peer.address,
                Some(peer),
                &groups[&own],
                &groups[&peer_domain],
            )?
        } else {
            false
        };
        peer.map(|peer| (&peer.address, &peer.name, can_chat))
            .hash(&mut digest);
        available.insert(key.as_str(), can_chat);
    }
    let mut alias_available = HashMap::new();
    for (key, addresses) in &view.alias_pairs {
        let peer = peers.get(key);
        let mut can_chat = false;
        if let Some(peer) = peer {
            let to = addresses.theirs.as_deref().unwrap_or(&peer.address);
            let own_group = &groups[&own];
            let group_of = |address| &groups[&domain(address).to_ascii_lowercase()];
            can_chat = admitted_for_groups(&viewer, to, Some(peer), own_group, group_of(to))?
                && group_of(&peer.address) == own_group
                && addresses
                    .mine
                    .as_deref()
                    .is_none_or(|from| group_of(from) == own_group)
                && owns_address(db, domains, &viewer, addresses.mine.as_deref()).await?
                && owns_address(db, domains, peer, addresses.theirs.as_deref()).await?;
        }
        key.hash(&mut digest);
        addresses.hash(&mut digest);
        if addresses.theirs.is_none() {
            peer.map(|peer| (&peer.address, &peer.name))
                .hash(&mut digest);
        }
        can_chat.hash(&mut digest);
        alias_available.insert((key.as_str(), addresses), can_chat);
    }
    let state = format!("{}:{}", view.revision, digest.finish());

    let mut list = Vec::new();
    for mut row in view.rows {
        if row.row["kind"] == "group" {
            let id = row.row["id"].as_str().unwrap().to_owned();
            for field in ["members", "peer", "left"] {
                row.row[field] = lists[&id][field].clone();
            }
            list.push(row.row);
            continue;
        }
        let peer = peers.get(&row.peer_key);
        let can_chat = if row.addresses == PairAddresses::default() {
            available[&row.peer_key.as_str()]
        } else {
            alias_available[&(row.peer_key.as_str(), &row.addresses)]
        };
        row.row["myAddress"] = json!(row.addresses.mine.as_ref().unwrap_or(&viewer.address));
        row.row["peer"] = json!({
            "email":row.addresses.theirs.as_ref().or_else(|| peer.map(|peer| &peer.address)).or(row.previous_address.as_ref()),
            "name":peer.filter(|_| row.addresses.theirs.is_none()).and_then(|peer| peer.name.as_ref()),
            "available":can_chat
        });
        list.push(row.row);
    }
    Ok(
        json!({"accountId":account.to_string(), "state":state, "list":list, "notFound":view.missing}),
    )
}

async fn lines(db: &Db, store: &Arc<SqliteMailStore>, account: i32, args: Value) -> Result<Value> {
    let id = args["chatId"]
        .as_str()
        .ok_or_else(|| arguments("Supply chatId."))?
        .to_owned();
    let mut window = None;
    for (key, constructor) in [
        ("after", LineWindow::After as fn(i64) -> LineWindow),
        ("before", LineWindow::Before),
        ("around", LineWindow::Around),
    ] {
        if let Some(value) = args.get(key) {
            let seq = value
                .as_i64()
                .filter(|seq| *seq >= 0)
                .ok_or_else(|| arguments("Line sequence numbers must be non-negative integers."))?;
            if window.replace(constructor(seq)).is_some() {
                return Err(arguments("Supply one of after, before or around."));
            }
        }
    }
    let limit = match args.get("limit") {
        None => 50,
        Some(limit) => limit
            .as_u64()
            .filter(|limit| *limit <= 200)
            .ok_or_else(|| arguments("limit must be between 0 and 200."))?
            as usize,
    };
    let store = store.clone();
    let conn = db.conn.clone();
    let mut response = tokio::task::spawn_blocking(move || {
        let addresses = groups::addresses(&conn, account, &id)?;
        store.chat_lines(
            account,
            &id,
            window.unwrap_or(LineWindow::Newest),
            limit,
            |db, seq, row| {
                if let Some(map) = &addresses {
                    groups::decorate(db, &id, seq, row, map)?
                } else {
                    groups::peer::reason(db, &id, seq, row)?;
                }
                Ok(())
            },
        )
    })
    .await??
    .ok_or_else(|| error("notFound", "Chat not found."))?;
    response["accountId"] = json!(account.to_string());
    Ok(response)
}

async fn set(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    account: i32,
    args: Value,
) -> Result<Value> {
    if !args["create"].is_null() || !args["destroy"].is_null() {
        return Err(arguments(
            "Use Email/set to send a line or Chat/set update to archive or move lines to Trash.",
        ));
    }
    let empty = Map::new();
    let updates = match args.get("update") {
        None | Some(Value::Null) => &empty,
        Some(value) => value
            .as_object()
            .ok_or_else(|| arguments("update must be an object."))?,
    };
    if updates.len() > MAX_OBJECTS_PER_CALL {
        return Err(error("requestTooLarge", "Too many chat updates."));
    }
    let old = get(db, store, domains, account, json!({"ids":[]})).await?;
    let old_state = old["state"].as_str().expect("Chat/get state is a string");
    if args
        .get("ifInState")
        .is_some_and(|expected| expected.as_str() != Some(old_state))
    {
        return Err(error("stateMismatch", "Chat state has changed."));
    }
    let mut updated = Map::new();
    let mut not_updated = Map::new();
    for (id, value) in updates {
        let patch = match serde_json::from_value::<ChatPatch>(value.clone()) {
            Ok(patch)
                if value
                    .as_object()
                    .is_some_and(|properties| properties.values().all(|v| !v.is_null())) =>
            {
                patch
            }
            _ => {
                not_updated.insert(
                    id.clone(),
                    json!(invalid(
                        "Supply chat update properties with their documented types."
                    )),
                );
                continue;
            }
        };
        let db_conn = db.conn.clone();
        let ms = store.clone();
        let chat_id = id.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _lane = patch.discard.map(|_| send_lane(account));
            apply_patch_locked(&db_conn, &ms, account, &chat_id, &patch)
        })
        .await?;
        match result {
            Ok(Ok(outcome)) => {
                updated.insert(
                    id.clone(),
                    outcome
                        .map(|result| json!({"discard":result}))
                        .unwrap_or(Value::Null),
                );
            }
            Ok(Err(reason)) => {
                let failure = match reason {
                    PatchError::NotFound => SetError {
                        error_type: "notFound".into(),
                        description: None,
                    },
                    PatchError::OutOfRange => {
                        invalid("Sequence numbers must be between 0 and lastSeq.")
                    }
                    PatchError::CannotDiscard => invalid("This line cannot be discarded."),
                };
                not_updated.insert(id.clone(), json!(failure));
            }
            Err(err) => {
                tracing::warn!(error=%err, "chat update failed");
                not_updated.insert(
                    id.clone(),
                    json!(SetError {
                        error_type: "serverFail".into(),
                        description: None
                    }),
                );
            }
        }
    }
    let view = get(
        db,
        store,
        domains,
        account,
        json!({"ids":updated.keys().collect::<Vec<_>>()}),
    )
    .await?;
    for row in view["list"].as_array().into_iter().flatten() {
        if let Some(id) = row["id"].as_str()
            && let Some(entry) = updated.get_mut(id)
        {
            let outcome = entry.get("discard").cloned();
            *entry = row.clone();
            if let Some(outcome) = outcome {
                entry["discard"] = outcome;
            }
        }
    }
    Ok(
        json!({"accountId":account.to_string(), "oldState":old_state, "newState":view["state"],
              "updated":updated, "notUpdated":not_updated}),
    )
}

pub(super) fn apply_patch_locked(
    db: &Mutex<Connection>,
    store: &SqliteMailStore,
    account: i32,
    id: &str,
    patch: &ChatPatch,
) -> Result<std::result::Result<Option<&'static str>, PatchError>> {
    let mut receipt = None;
    if let Some(line_id) = patch.discard {
        let Some(chat) = store.chat(account, id)? else {
            let _delivery = store
                .groups
                .handover(account)
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            return groups::discard(db, store, account, id, patch, &line_id.to_string());
        };
        if chat.peer_key.contains('@') {
            return store.patch_chat(account, id, patch, None, Some(&[]));
        }
        let (sender, peer) = {
            let conn = db.lock().map_err(|_| anyhow!("account DB lock poisoned"))?;
            (
                member(&conn, "id", account)?,
                member(&conn, "chat_key", &chat.peer_key)?,
            )
        };
        if let (Some(sender), Some(peer)) = (sender, peer) {
            let delivered = store.chat_receipt(
                peer.account,
                &chat.for_peer(&sender.key),
                &line_id.to_string(),
            )?;
            if delivered || peer_exists(db, &peer)? {
                receipt = Some(delivered);
            }
        }
    }
    store.patch_chat(account, id, patch, receipt, None)
}

async fn lookup(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    account: i32,
    args: Value,
) -> Result<Value> {
    if args["to"].is_array() {
        // Group lookup accepts mailbox addresses only.
        return groups::lookup(db, store, domains, account, args).await;
    }
    let address = crate::props::aliases::canon(
        args["to"]
            .as_str()
            .ok_or_else(|| arguments("Supply the recipient in to."))?,
    );
    let from = match args.get("from") {
        None | Some(Value::Null) => None,
        Some(value) => {
            Some(crate::props::aliases::canon(value.as_str().ok_or_else(
                || arguments("from must be an email address."),
            )?))
        }
    };
    let deadline = tokio::time::Instant::now() + REFUSAL_FLOOR;
    if args.get("topic").is_some() || args.get("lineId").is_some() {
        let topic = args["topic"]
            .as_str()
            .ok_or_else(|| arguments("Supply a topic and lineId together."))?
            .to_owned();
        let line_id = args["lineId"]
            .as_str()
            .and_then(|id| id.parse::<Uuid>().ok())
            .ok_or_else(|| arguments("Supply a topic and UUID lineId together."))?
            .to_string();
        let store = store.clone();
        let peer = person(db, domains, &address).await?;
        let key = peer
            .filter(|peer| peer.address == peer.mailbox.address)
            .map(|peer| peer.mailbox.key);
        let conn = db.conn.clone();
        let id = tokio::task::spawn_blocking(move || {
            // An outstanding send can be between its two account commits.
            let _lane = send_lane(account);
            let sender = if from.is_some() {
                let conn = conn
                    .lock()
                    .map_err(|_| anyhow!("account DB lock poisoned"))?;
                member(&conn, "id", account)?
            } else {
                None
            };
            let from = from.filter(|from| sender.is_none_or(|sender| sender.address != *from));
            match store.chat_for_first_line(
                account,
                key.as_deref(),
                &topic,
                &line_id,
                &address,
                from.as_deref(),
            ) {
                Err(err) if matches!(err.downcast_ref(), Some(Refusal::AmbiguousLine)) => Ok(None),
                result => result,
            }
        })
        .await??;
        if id.is_none() {
            tokio::time::sleep_until(deadline).await;
        }
        return Ok(json!({"chatId":id}));
    }
    let conn = db.conn.clone();
    let remote = {
        let rule = store.groups.settings.0.borrow();
        rule.node(domain(&address))
            .is_some_and(|n| rule.neighbours.contains(n))
    };
    let sender = tokio::task::spawn_blocking(move || {
        let mut conn = conn
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))?;
        let tx = conn.transaction()?;
        let now = datetime::Utc::now().timestamp_millis();
        tx.execute(
            "DELETE FROM mail_chat_lookup_rate WHERE account_id=?1 AND looked_up_at<=?2",
            params![account, now - 60_000],
        )?;
        let used = tx.query_row(
            "SELECT COUNT(*) FROM mail_chat_lookup_rate WHERE account_id=?1",
            [account],
            |r| r.get::<_, i64>(0),
        )?;
        if used >= 30 {
            return Err(error(
                "rateLimit",
                "Chat lookup is limited to 30 requests a minute.",
            ));
        }
        tx.execute(
            "INSERT INTO mail_chat_lookup_rate(account_id,looked_up_at) VALUES (?1,?2)",
            params![account, now],
        )?;
        let sender = member(&tx, "id", account)?;
        tx.commit()?;
        Ok::<_, anyhow::Error>(sender)
    })
    .await??;
    let sender = sender.ok_or(Refusal::Recipient)?;
    let from = from.filter(|from| from != &sender.address);
    if remote {
        // Chat between machines takes mailbox addresses only, on both sides.
        let answer = if from.is_none() {
            groups::peer::lookup(db, store, domains, sender, address).await?
        } else {
            json!({"available":false,"chatId":null})
        };
        tokio::time::sleep_until(deadline).await;
        return Ok(answer);
    }
    let peer = person(db, domains, &address).await?;
    if !admitted_addresses(
        domains,
        &sender,
        from.as_deref(),
        &address,
        peer.as_ref().map(|p| &p.mailbox),
    )
    .await?
        || !owns_address(db, domains, &sender, from.as_deref()).await?
    {
        tokio::time::sleep_until(deadline).await;
        return Ok(json!({"available":false,"chatId":null}));
    }
    let peer = peer.ok_or(Refusal::Recipient)?;
    let store = store.clone();
    let result = tokio::task::spawn_blocking(move || {
        let addresses = PairAddresses {
            mine: from,
            theirs: (peer.address != peer.mailbox.address).then_some(peer.address),
        };
        if addresses == PairAddresses::default() {
            return Ok((true, store.standing_chat(account, &peer.mailbox.key)?));
        }
        let chat = Chat {
            id: standing_pair_id(&sender, &peer.mailbox, &addresses),
            peer_key: peer.mailbox.key.clone(),
            topic: String::new(),
            addresses,
        };
        match check_binding(&store, &sender, &peer.mailbox, &chat) {
            Ok(()) => Ok((true, store.chat(account, &chat.id)?.map(|chat| chat.id))),
            Err(err) if err.is::<Refusal>() => Ok((false, None)),
            Err(err) => Err(err),
        }
    })
    .await??;
    if !result.0 {
        tokio::time::sleep_until(deadline).await;
    }
    Ok(json!({"available":result.0,"chatId":result.1}))
}

fn person_addresses(value: &Value) -> Result<BTreeSet<String>> {
    let values = match value {
        Value::String(_) => std::slice::from_ref(value),
        Value::Array(values) if (1..=10).contains(&values.len()) => values.as_slice(),
        _ => {
            return Err(arguments(
                "person must be an email address or a list of 1 to 10.",
            ));
        }
    };
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|s| crate::smtp::envelope::valid_address(s, false))
                .map(str::to_lowercase)
                .ok_or_else(|| arguments("Each person address must be a valid email address."))
        })
        .collect()
}

pub(in crate::jmap) async fn mixed_query(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    account: i32,
    args: &Value,
    filter: EmailQueryFilter,
    sort: EmailSort,
    opts: ListOpts,
) -> Result<Value> {
    let selection = args[PROPERTY]
        .as_object()
        .filter(|arg| arg.keys().all(|k| matches!(k.as_str(), "show" | "person")))
        .and_then(|arg| arg.get("show"))
        .and_then(Value::as_str);
    let mode = match selection {
        Some("chats") => MixedMode::Chats,
        Some("all") => MixedMode::All,
        Some("mail") => MixedMode::Mail,
        _ => {
            return Err(arguments(
                "Set the chat argument's show to all, chats or mail.",
            ));
        }
    };
    let store = store.clone();
    let conn = db.conn.clone();
    let person = args[PROPERTY]
        .get("person")
        .map(person_addresses)
        .transpose()?;
    let position = opts.offset;
    let page = tokio::task::spawn_blocking(move || {
        store.mixed_page(
            account,
            MixedQuery {
                inbox: filter.in_mailbox,
                person,
                text: filter.text,
                sort,
                opts,
                mode,
            },
            |keys| {
                let conn = conn
                    .lock()
                    .map_err(|_| mds::Error::Other("account DB lock poisoned".into()))?;
                let mut peers = std::collections::HashMap::new();
                for key in keys {
                    if let Some(id) = key.strip_prefix(':') {
                        let group = groups::summary(&conn, account, id)
                            .map_err(|e| mds::Error::Other(e.to_string()))?;
                        let names = group["members"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|p| {
                                p["name"]
                                    .as_str()
                                    .filter(|s| !s.is_empty())
                                    .or(p["email"].as_str())
                                    .unwrap_or_default()
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        peers.insert(
                            key.clone(),
                            PeerSummary {
                                email: names,
                                name: None,
                                group: Some(group),
                            },
                        );
                        continue;
                    }
                    if key.contains('@') {
                        if let Some(peer) = conn
                            .query_row(
                                "SELECT address,name FROM chat_people WHERE full_key=?1",
                                [key],
                                |r| {
                                    Ok(PeerSummary {
                                        email: r.get(0)?,
                                        name: r.get(1)?,
                                        group: None,
                                    })
                                },
                            )
                            .optional()
                            .map_err(|e| mds::Error::Other(e.to_string()))?
                        {
                            peers.insert(key.clone(), peer);
                        }
                        continue;
                    }
                    if let Some(peer) = member(&conn, "chat_key", key)
                        .map_err(|err| mds::Error::Other(err.to_string()))?
                    {
                        peers.insert(
                            key.clone(),
                            PeerSummary {
                                email: peer.address,
                                name: peer.name,
                                group: None,
                            },
                        );
                    }
                }
                Ok(peers)
            },
        )
    })
    .await?
    .map_err(|err| {
        if err.to_string().contains("accepts only the Inbox") {
            arguments("Mixed Email/query accepts only the Inbox in inMailbox.")
        } else {
            err
        }
    })?;
    let mut response = json!({
        "accountId":account.to_string(), "queryState":page.state,
        "canCalculateChanges":false, "position":u64::from(position).min(page.total),
        "ids":page.ids,"total":page.total
    });
    if mode != MixedMode::Mail {
        response[PROPERTY] = json!({"chats":page.chats});
    }
    Ok(response)
}
