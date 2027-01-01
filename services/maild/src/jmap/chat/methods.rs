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
    let conn = db.conn.clone();
    let (local_hidden, mut hidden) = tokio::task::spawn_blocking(move || -> Result<_> {
        let conn = conn
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))?;
        let mut local = std::collections::HashSet::new();
        let mut remote = std::collections::HashSet::new();
        let mut stmt = conn.prepare_cached(
            "SELECT email,1 FROM accounts WHERE NOT chat
             UNION ALL SELECT address,0 FROM chat_people WHERE last_answer='unavailable'",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let set = if row.get::<_, bool>(1)? {
                &mut local
            } else {
                &mut remote
            };
            set.insert(row.get::<_, String>(0)?.to_lowercase());
        }
        Ok((local, remote))
    })
    .await??;
    hidden.extend(local_hidden.iter().cloned());
    use crate::props::aliases;
    let aliases_store = aliases.store();
    for record in aliases_store.list(&aliases::namespace_name()).await?.value {
        let address = aliases::canon(&record.key.key);
        if aliases::sender_authorized(aliases, &address, &primary.email).await {
            own.insert(address.clone());
        }
        if !local_hidden.is_empty()
            && let Some(target) = aliases::chat_target(aliases_store.as_ref(), &address).await?
            && local_hidden.contains(&target.to_lowercase())
            && person(db, aliases, &address)
                .await?
                .is_some_and(|p| p.mailbox.access == ChatAccess::Off)
        {
            hidden.insert(address.to_lowercase());
        }
    }
    let store = store.clone();
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || {
        let mut people = store.people(account, &own, &hidden, limit, |key| {
            let conn = conn
                .lock()
                .map_err(|_| anyhow!("account DB lock poisoned"))?;
            if key.contains('@') {
                return Ok(remote_person(&conn, key)?);
            }
            Ok(member(&conn, "chat_key", key)?.map(|p| (p.address, p.name)))
        })?;
        let more = people.len() > limit;
        people.truncate(limit);
        Ok(json!({"accountId":account.to_string(),"people":people,"more":more}))
    })
    .await?
}

/// The address and name that a person of another server last gave.
fn remote_person(
    conn: &rusqlite::Connection,
    key: &str,
) -> rusqlite::Result<Option<(String, Option<String>)>> {
    conn.query_row(
        "SELECT address,name FROM chat_people WHERE full_key=?1",
        [key],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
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
    let view = tokio::task::spawn_blocking(move || store.chat_rows(account, ids)).await??;
    let distinct_aliases: BTreeSet<_> = view
        .alias_pairs
        .iter()
        .flat_map(|(_, addresses)| [&addresses.mine, &addresses.theirs].into_iter().flatten())
        .collect();
    let mut targets = HashMap::new();
    for alias in distinct_aliases {
        let target = crate::props::aliases::chat_target(domains.store().as_ref(), alias)
            .await
            .ok()
            .flatten();
        targets.insert(alias.clone(), target);
    }
    let conn = db.conn.clone();
    let (view, viewer, peers, lists, alias_owners) = tokio::task::spawn_blocking(move || {
        let keys = view
            .peer_keys
            .iter()
            .chain(view.alias_pairs.iter().map(|(key, _)| key))
            .collect::<BTreeSet<_>>();
        let emails: BTreeSet<_> = targets
            .iter()
            .flat_map(|(alias, target)| std::iter::once(alias).chain(target))
            .flat_map(|address| address_spellings(address))
            .collect();
        let conn = conn
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))?;
        let accounts = conn
            .prepare_cached(&format!(
                "SELECT {MEMBER_COLUMNS} FROM accounts
                 WHERE chat_key IN (SELECT value FROM json_each(?1))
                    OR email IN (SELECT value FROM json_each(?2)) OR id=?3
                 UNION ALL SELECT 0,address,full_key,0,NULL,name,
                    last_answer IS 'gone',1
                 FROM chat_people WHERE full_key IN (SELECT value FROM json_each(?1))",
            ))?
            .query_map(
                params![
                    serde_json::to_string(&keys)?,
                    serde_json::to_string(&emails)?,
                    account
                ],
                member_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let by_email: HashMap<_, _> = accounts
            .iter()
            .filter(|member| !member.key.contains('@'))
            .map(|member| (member.address.as_str(), &member.key))
            .collect();
        let owner = |address: &str| {
            address_spellings(address)
                .iter()
                .find_map(|address| by_email.get(address.as_str()).copied())
                .cloned()
        };
        let alias_owners: HashMap<_, _> = targets
            .into_iter()
            .filter_map(|(alias, target)| {
                let key = owner(&alias).or_else(|| target.as_deref().and_then(owner))?;
                Some((alias, key))
            })
            .collect();
        let viewer = accounts
            .iter()
            .find(|member| member.account == account)
            .cloned()
            .ok_or(Refusal::Recipient)?;
        let peers = accounts
            .into_iter()
            .filter(|member| keys.contains(&member.key))
            .map(|member| (member.key.clone(), member))
            .collect::<HashMap<_, _>>();
        let mut lists = HashMap::new();
        for key in &view.peer_keys {
            if let Some(id) = key.strip_prefix(':') {
                lists.insert(id.to_string(), groups::summary(&conn, account, id)?);
            }
        }
        Ok::<_, anyhow::Error>((view, viewer, peers, lists, alias_owners))
    })
    .await??;

    let own = group_domain(domain(&viewer.address));
    let mut groups = HashMap::new();
    if !peers.is_empty() {
        let names: BTreeSet<_> = peers
            .values()
            .map(|peer| group_domain(domain(&peer.address)))
            .chain(view.alias_pairs.iter().flat_map(|(_, addresses)| {
                [&addresses.mine, &addresses.theirs]
                    .into_iter()
                    .flatten()
                    .map(|address| group_domain(domain(address)))
            }))
            .chain([own.clone()])
            .collect();
        for name in names {
            groups.insert(name.clone(), group(domains, &name).await?);
        }
    }

    let conn = db
        .conn
        .lock()
        .map_err(|_| anyhow!("account DB lock poisoned"))?;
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
            peer.is_some_and(|p| p.access.is_open())
                && !rule.unreadable
                && rule
                    .node(domain(key))
                    .is_some_and(|node| rule.neighbours.contains(node))
        } else if let Some(peer) = peer {
            let peer_domain = group_domain(domain(&peer.address));
            admitted_for_groups(
                &conn,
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
            let group_of = |address| &groups[&group_domain(domain(address))];
            can_chat =
                admitted_for_groups(&conn, &viewer, to, Some(peer), own_group, group_of(to))?
                    && group_of(&peer.address) == own_group
                    && addresses
                        .mine
                        .as_deref()
                        .is_none_or(|from| group_of(from) == own_group)
                    && addresses
                        .mine
                        .as_ref()
                        .is_none_or(|from| alias_owners.get(from) == Some(&viewer.key))
                    && addresses
                        .theirs
                        .as_ref()
                        .is_none_or(|to| alias_owners.get(to) == Some(&peer.key));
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
            if !lists[&id]["home"].is_null() {
                for field in ["home", "ended", "revision", "tag"] {
                    row.row[field] = lists[&id][field].clone()
                }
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
        let runtime = domains.clone();
        let result = tokio::task::spawn_blocking(move || {
            let result = {
                let _lane = patch.discard.map(|_| send_lane(account));
                apply_patch_locked(&db_conn, &ms, account, &chat_id, &patch)?
            };
            if matches!(result, Ok(Some("mayHaveArrived"))) {
                let h = groups::Home {
                    db: db_conn,
                    store: ms.clone(),
                    domains: runtime,
                };
                h.withdraw_pending(account, &chat_id)?;
                let discard: ChatPatch = serde_json::from_value(json!({"discard":patch.discard}))?;
                return ms.patch_chat(account, &chat_id, &discard, None, Some(&[]));
            }
            Ok(result)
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
                        ..Default::default()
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
                        description: None,
                        ..Default::default()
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
        let conn = db.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn
                .lock()
                .map_err(|_| anyhow!("account DB lock poisoned"))?;
            require_lookup_slot(&conn, account, datetime::Utc::now().timestamp_millis())
        })
        .await??;
        let store = store.clone();
        let key = person(db, domains, &address).await.map(|peer| {
            peer.filter(|peer| peer.address == peer.mailbox.address)
                .map(|peer| peer.mailbox.key)
        });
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
            let from = from.filter(|from| {
                sender.is_none_or(|sender| !address_spellings(from).contains(&sender.address))
            });
            let found = match key.and_then(|key| {
                store.chat_for_first_line(
                    account,
                    key.as_deref(),
                    &topic,
                    &line_id,
                    &address,
                    from.as_deref(),
                )
            }) {
                Err(err) if matches!(err.downcast_ref(), Some(Refusal::AmbiguousLine)) => Ok(None),
                result => result,
            };
            if !matches!(found, Ok(Some(_))) {
                let mut conn = conn
                    .lock()
                    .map_err(|_| anyhow!("account DB lock poisoned"))?;
                reserve_lookup(&mut conn, account)?;
            }
            found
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
        reserve_lookup(&mut conn, account)?;
        member(&conn, "id", account)
    })
    .await??;
    let sender = sender.ok_or(Refusal::Recipient)?;
    if remote {
        // Chat between machines takes mailbox addresses only, on both sides.
        let answer = if from
            .as_deref()
            .is_none_or(|from| address_spellings(from).contains(&sender.address))
        {
            groups::peer::lookup(db, store, domains, sender, address).await?
        } else {
            json!({"available":false,"chatId":null})
        };
        tokio::time::sleep_until(deadline).await;
        return Ok(answer);
    }
    let peer = person(db, domains, &address).await?;
    let address = peer.as_ref().map_or(address.as_str(), |peer| &peer.address);
    let from = match from_address(db, domains, &sender, from.as_deref()).await {
        Err(err) if err.is::<Refusal>() => {
            tokio::time::sleep_until(deadline).await;
            return Ok(json!({"available":false,"chatId":null}));
        }
        result => result?,
    };
    let access = address_access(
        db,
        domains,
        &sender,
        from.as_deref(),
        address,
        peer.as_ref().map(|p| &p.mailbox),
    )
    .await;
    let access = match access {
        Err(error) if error.is::<Refusal>() => None,
        other => other?,
    };
    if !access.is_some_and(ChatAccess::is_open) {
        tokio::time::sleep_until(deadline).await;
        return Ok(json!({"available":false,"chatId":null}));
    }
    let peer = peer.ok_or(Refusal::Recipient)?;
    let store = store.clone();
    let id = tokio::task::spawn_blocking(move || {
        let addresses = PairAddresses {
            mine: from,
            theirs: (peer.address != peer.mailbox.address).then_some(peer.address),
        };
        store.standing_chat(account, &peer.mailbox.key, &addresses)
    })
    .await??;
    Ok(json!({"available":true,"chatId":id}))
}

fn reserve_lookup(conn: &mut Connection, account: i32) -> Result<()> {
    let tx = conn.transaction()?;
    let now = datetime::Utc::now().timestamp_millis();
    tx.execute(
        "DELETE FROM mail_chat_lookup_rate WHERE account_id=?1 AND looked_up_at<=?2",
        params![account, now - 60_000],
    )?;
    require_lookup_slot(&tx, account, now)?;
    tx.execute(
        "INSERT INTO mail_chat_lookup_rate(account_id,looked_up_at) VALUES (?1,?2)",
        params![account, now],
    )?;
    tx.commit()?;
    Ok(())
}

fn require_lookup_slot(conn: &Connection, account: i32, now: i64) -> Result<()> {
    let used = conn.query_row(
        "SELECT COUNT(*) FROM mail_chat_lookup_rate WHERE account_id=?1 AND looked_up_at>?2",
        params![account, now - 60_000],
        |r| r.get::<_, i64>(0),
    )?;
    if used >= 30 {
        return Err(error(
            "rateLimit",
            "Chat lookup is limited to 30 requests a minute.",
        ));
    }
    Ok(())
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
        .collect::<Result<Vec<_>>>()
        .map(|addresses| {
            addresses
                .iter()
                .flat_map(|address| address_spellings(address))
                .collect()
        })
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
                        if let Some((email, name)) = remote_person(&conn, key)
                            .map_err(|e| mds::Error::Other(e.to_string()))?
                        {
                            peers.insert(
                                key.clone(),
                                PeerSummary {
                                    email,
                                    name,
                                    group: None,
                                },
                            );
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
