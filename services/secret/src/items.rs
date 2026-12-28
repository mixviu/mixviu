// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Stage each mutation against a private copy and publish only after commit.
use crate::{
    Error::{Invalid, Missing},
    Result, Store,
    codec::{self, Attributes, Item, Table},
    crypto,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use zeroize::Zeroizing;

pub fn string<'a>(b: &'a Value, key: &str) -> Result<&'a str> {
    b[key].as_str().ok_or(Invalid)
}
pub fn attributes(b: &Value) -> Result<Attributes> {
    let a = serde_json::from_value(b["attributes"].clone()).map_err(|_| Invalid)?;
    if !codec::valid_attrs(&a) {
        return Err(Invalid);
    }
    Ok(a)
}
fn secret(b: &Value) -> Result<Zeroizing<Vec<u8>>> {
    let s = string(b, "secret")?;
    if s.len() > codec::BODY * 2 {
        return Err(Invalid);
    }
    let mut out = Zeroizing::new(Vec::with_capacity(s.len()));
    STANDARD.decode_vec(s, &mut out).map_err(|_| Invalid)?;
    Ok(out)
}
pub fn ids(b: &Value) -> Result<Vec<String>> {
    let list = b["ids"].as_array().ok_or(Invalid)?;
    if list.len() > codec::COUNT {
        return Err(Invalid);
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut ids = Vec::new();
    for id in list {
        let id = id.as_str().filter(|s| codec::valid_id(s)).ok_or(Invalid)?;
        if seen.insert(id) {
            ids.push(id.to_owned());
        }
    }
    Ok(ids)
}
pub fn search(store: &Store, b: &Value) -> Result<Value> {
    let attrs = attributes(b)?;
    let matches: Vec<_> = store
        .table()?
        .into_iter()
        .flatten()
        .filter(|(_, a)| attrs.iter().all(|(k, v)| a.get(k) == Some(v)))
        .map(|(id, _)| id)
        .collect();
    Ok(if store.open.is_some() {
        json!({"unlocked":matches,"locked":[]})
    } else {
        json!({"unlocked":[],"locked":matches})
    })
}
pub fn info(store: &Store, b: &Value, agent: bool) -> Result<Value> {
    let id = string(b, "id")?;
    let attrs = store.table()?.and_then(|t| t.get(id)).ok_or(Missing)?;
    let item = store.open.as_ref().and_then(|o| o.1.get(id));
    Ok(
        json!({"attributes":attrs,"label":item.filter(|_| !agent).map_or("",|i|i.label.as_str()),"locked":item.is_none(),
        "created":item.map_or(0,|i|i.created),"modified":item.map_or(0,|i|i.modified)}),
    )
}
pub fn get(store: &Store, b: &Value) -> Result<Value> {
    let items = store.items()?;
    let requested = ids(b)?;
    if requested.iter().any(|id| !items.contains_key(id)) {
        return Err(Missing);
    }
    let mut result = Vec::new();
    for id in requested {
        let item = &items[&id];
        result.push(json!({"id":id,"secret":STANDARD.encode(&*item.secret),"content_type":item.content_type.as_str()}));
    }
    Ok(json!({"items":result}))
}
fn replacement(table: &Table, a: &Attributes, b: &Value) -> Result<Option<String>> {
    if b.get("replace")
        .map(Value::as_bool)
        .unwrap_or(Some(false))
        .ok_or(Invalid)?
    {
        return Ok(table.iter().find(|(_, v)| *v == a).map(|(k, _)| k.clone()));
    }
    Ok(None)
}

pub fn mutate(store: &mut Store, verb: &str, b: &Value) -> Result<(Value, Option<Value>)> {
    let (mut table, mut items) = if verb == "secret.item.create" && store.state() == "absent" {
        Default::default()
    } else {
        let items = store.items()?;
        (store.table()?.ok_or(Missing)?.clone(), items.clone())
    };
    let now = datetime::Utc::now().timestamp() as u64;
    let (reply, kind, changed) = match verb {
        "secret.item.create" => {
            let attrs = attributes(b)?;
            let existing = replacement(&table, &attrs, b)?;
            let kind = if existing.is_some() {
                "changed"
            } else {
                "created"
            };
            let id = match existing {
                Some(id) => id,
                None => {
                    let id = hex::encode(crypto::random::<16>()?);
                    if table.contains_key(&id) {
                        return Err(Invalid);
                    }
                    id
                }
            };
            let prev = items.get(&id);
            let mut item = Item {
                label: Zeroizing::new(string(b, "label")?.into()),
                content_type: Zeroizing::new(string(b, "content_type")?.into()),
                secret: secret(b)?,
                created: prev.map_or(now, |i| i.created),
                modified: prev.map_or(now, |i| i.modified),
            };
            let reply = json!({"id":id});
            if prev == Some(&item) {
                return Ok((reply, None));
            }
            item.modified = now;
            table.insert(id.clone(), attrs);
            items.insert(id.clone(), item);
            (reply, kind, vec![id])
        }
        "secret.item.set" => {
            let id = string(b, "id")?;
            let item = items.get_mut(id).ok_or(Missing)?;
            if b.get("label").is_some() {
                item.label = Zeroizing::new(string(b, "label")?.into())
            }
            if b.get("secret").is_some() {
                item.secret = secret(b)?
            }
            if b.get("content_type").is_some() {
                item.content_type = Zeroizing::new(string(b, "content_type")?.into())
            }
            if b.get("attributes").is_some() {
                table.insert(id.into(), attributes(b)?);
            }
            if Some(&*item) == store.items()?.get(id) && store.table()? == Some(&table) {
                return Ok((json!({}), None));
            }
            item.modified = now;
            (json!({}), "changed", vec![id.to_owned()])
        }
        "secret.item.delete" => {
            let ids = ids(b)?;
            if ids.is_empty() {
                return Ok((json!({}), None));
            }
            for id in &ids {
                items.remove(id).ok_or(Missing)?;
                table.remove(id);
            }
            (json!({}), "deleted", ids)
        }
        _ => return Err(Invalid),
    };
    store.commit(table, items)?;
    Ok((reply, Some(json!({"kind":kind,"ids":changed}))))
}
