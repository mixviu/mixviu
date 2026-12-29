// SPDX-License-Identifier: MIT OR Apache-2.0
//! RFC 9610 surface over the shared JSContact/CardDAV store.
use super::{MAX_OBJECTS_PER_CALL, types::JmapMethodError};
use crate::db::{self, Db, contact::MAX_CARD_BYTES};
use crate::mailstore::{BlobId, BlobRefLookup, MailStore, SqliteMailStore};
use anyhow::Result;
use base64::Engine;
use mds::Mds;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read;
use uuid::Uuid;

mod shapes;

pub(super) const MAX_MEDIA_BYTES: usize = 1024 * 1024;
const CONTACT_ROWS_SQL: &str = "SELECT id,addressbook_id,uid,
            CASE WHEN NOT json_valid(data) THEN '{}'
                 WHEN ?2 THEN json_remove(data,?4,?5,?6,?7,?8,?9)
                 ELSE json_remove(data,?4,?5,?6,?7,?8,?9,'$.media') END
     FROM contacts WHERE account_id=?1 AND (?3 IS NULL OR id IN (SELECT value FROM json_each(?3)))
     ORDER BY id";

fn contact_rows_query<'stmt>(
    statement: &'stmt mut rusqlite::Statement<'_>,
    account_id: i32,
    include_media: bool,
    ids: Option<&str>,
) -> rusqlite::Result<rusqlite::Rows<'stmt>> {
    statement.query(params![
        account_id,
        include_media,
        ids,
        format!("$.{}", davproto::vcard::RAW_VCARD_KEY),
        format!("$.{}", davproto::vcard::RETIRED_VCARD_KEY),
        format!("$.{}", davproto::vcard::LEGACY_VCARD_KEY),
        format!("$.{}", db::contact::PENDING_MEMBERS),
        format!("$.{}", davproto::etag::PREVIOUS_CONTACT_ETAG),
        format!("$.{}", davproto::vcard::COLUMN_ORDER_KEY),
    ])
}

fn error(kind: &str, field: &str) -> anyhow::Error {
    JmapMethodError {
        error_type: kind.into(),
        description: Some(field.into()),
    }
    .into()
}

pub(super) fn validate_request_size(method: &str, args: &Value) -> Result<()> {
    let count = match method {
        "AddressBook/get" | "ContactCard/get" => args["ids"].as_array().map_or(0, Vec::len),
        "AddressBook/set" | "ContactCard/set" => {
            args["create"].as_object().map_or(0, serde_json::Map::len)
                + args["update"].as_object().map_or(0, serde_json::Map::len)
                + args["destroy"].as_array().map_or(0, Vec::len)
        }
        "ContactCard/copy" => args["create"].as_object().map_or(0, serde_json::Map::len),
        _ => return Ok(()),
    };
    if count > MAX_OBJECTS_PER_CALL {
        return Err(error("requestTooLarge", "too many objects"));
    }
    Ok(())
}

const CARD: &[&str] = &[
    "id",
    "addressBookIds",
    "@type",
    "version",
    "uid",
    "created",
    "updated",
    "kind",
    "members",
    "name",
    "nicknames",
    "organizations",
    "titles",
    "emails",
    "onlineServices",
    "phones",
    "preferredLanguages",
    "calendars",
    "schedulingAddresses",
    "addresses",
    "cryptoKeys",
    "directories",
    "links",
    "media",
    "anniversaries",
    "personalInfo",
    "notes",
    "keywords",
    "speakToAs",
    "grammaticalGender",
    "localizations",
    "prodId",
    "language",
    "relatedTo",
];
const BOOK: &[&str] = &[
    "id",
    "name",
    "description",
    "sortOrder",
    "isDefault",
    "isSubscribed",
    "shareWith",
    "myRights",
];

fn state(c: &Connection, a: i32, kind: &str) -> Result<String> {
    Ok(c.query_row(
        "SELECT COALESCE(MAX(id),0) FROM changelog WHERE account_id=?1 AND object_type=?2",
        params![a, kind],
        |r| r.get::<_, i64>(0),
    )?
    .to_string())
}
fn record(c: &Connection, a: i32, kind: &str, id: &str, change: &str) -> Result<i64> {
    Ok(db::changelog::record_tx(c, a, kind, id.parse()?, change)?)
}
fn rows(c: &Connection, a: i32, books: bool, include_media: bool) -> Result<Vec<Value>> {
    selected_rows(c, a, books, include_media, None)
}

fn selected_rows(
    c: &Connection,
    a: i32,
    books: bool,
    include_media: bool,
    ids: Option<&[String]>,
) -> Result<Vec<Value>> {
    let ids = ids.map(serde_json::to_string).transpose()?;
    if books {
        let mut s=c.prepare("SELECT id,name,description,sort_order,is_default,is_subscribed FROM addressbooks WHERE account_id=?1 AND (?2 IS NULL OR id IN (SELECT value FROM json_each(?2))) ORDER BY sort_order,name,id")?;
        Ok(s.query_map(params![a, ids], |r| Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"description":r.get::<_,Option<String>>(2)?,"sortOrder":r.get::<_,i64>(3)?,"isDefault":r.get::<_,bool>(4)?,"isSubscribed":r.get::<_,bool>(5)?,"shareWith":null,"myRights":{"mayRead":true,"mayWrite":true,"mayShare":false,"mayDelete":true}})))?.collect::<rusqlite::Result<Vec<_>>>()?)
    } else {
        let mut s = c.prepare(CONTACT_ROWS_SQL)?;
        let mut rows = contact_rows_query(&mut s, a, include_media, ids.as_deref())?;
        let mut contacts = Vec::new();
        while let Some(r) = rows.next()? {
            let raw: String = r.get(3)?;
            let mut v: serde_json::Map<String, Value> =
                serde_json::from_str(&raw).unwrap_or_default();
            v.retain(|k, _| CARD.contains(&k.as_str()) || k.contains(':'));
            // Older contacts and DAV imports can lack the mandatory JSContact metadata.
            v.entry("@type").or_insert_with(|| "Card".into());
            v.entry("version").or_insert_with(|| "1.0".into());
            v.insert("id".into(), r.get::<_, String>(0)?.into());
            v.insert("uid".into(), r.get::<_, String>(2)?.into());
            let book: String = r.get(1)?;
            v.insert("addressBookIds".into(), json!({book:true}));
            contacts.push(Value::Object(v));
        }
        Ok(contacts)
    }
}
fn string_array(v: &Value, field: &str) -> Result<Vec<String>> {
    v.as_array()
        .filter(|a| a.iter().all(Value::is_string))
        .map(|a| a.iter().map(|s| s.as_str().unwrap().to_owned()).collect())
        .ok_or_else(|| error("invalidArguments", field))
}
fn get(c: &Connection, a: i32, args: &Value, books: bool) -> Result<Value> {
    let allowed = if books { BOOK } else { CARD };
    let props = args
        .get("properties")
        .filter(|v| !v.is_null())
        .map(|v| string_array(v, "properties"))
        .transpose()?;
    if let Some(p) = &props {
        for k in p {
            if !allowed.contains(&k.as_str())
                && (books || !k.contains(':') || k == davproto::vcard::RAW_VCARD_KEY)
            {
                return Err(error("invalidArguments", &format!("properties/{k}")));
            }
        }
    }
    let ids = args
        .get("ids")
        .filter(|v| !v.is_null())
        .map(|v| string_array(v, "ids"))
        .transpose()?;
    let include_media = props
        .as_ref()
        .is_none_or(|p| p.iter().any(|k| k == "media"));
    let mut list = selected_rows(c, a, books, include_media, ids.as_deref())?;
    let not_found: Vec<_> = ids
        .as_ref()
        .map(|ids| {
            ids.iter()
                .filter(|id| !list.iter().any(|v| v["id"].as_str() == Some(id)))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if let Some(ids) = ids {
        list.sort_by_key(|v| ids.iter().position(|id| v["id"].as_str() == Some(id)));
    }
    if let Some(props) = props {
        for v in &mut list {
            v.as_object_mut()
                .unwrap()
                .retain(|k, _| k == "id" || props.contains(k));
        }
    }
    Ok(
        json!({"accountId":a.to_string(),"state":state(c,a,if books {"AddressBook"} else {"ContactCard"})?,"list":list,"notFound":not_found}),
    )
}

const FILTERS: &[&str] = &[
    "inAddressBook",
    "uid",
    "hasMember",
    "kind",
    "createdBefore",
    "createdAfter",
    "updatedBefore",
    "updatedAfter",
    "text",
    "name",
    "name/given",
    "name/surname",
    "name/surname2",
    "nickname",
    "organization",
    "email",
    "phone",
    "onlineService",
    "address",
    "note",
];
fn validate_filter(f: &Value) -> Result<()> {
    let m = f
        .as_object()
        .ok_or_else(|| error("invalidArguments", "filter"))?;
    if let Some(op) = m.get("operator") {
        if !matches!(op.as_str(), Some("AND" | "OR" | "NOT"))
            || m.keys().any(|k| k != "operator" && k != "conditions")
        {
            return Err(error("invalidArguments", "filter/operator"));
        }
        let cs = m
            .get("conditions")
            .and_then(Value::as_array)
            .ok_or_else(|| error("invalidArguments", "filter/conditions"))?;
        for f in cs {
            validate_filter(f)?;
        }
    } else {
        for (k, v) in m {
            if !FILTERS.contains(&k.as_str()) {
                return Err(error("unsupportedFilter", k));
            }
            if !v.is_string() {
                return Err(error("invalidArguments", k));
            }
            if (k.ends_with("Before") || k.ends_with("After"))
                && datetime::DateTime::parse_from_rfc3339(v.as_str().unwrap()).is_err()
            {
                return Err(error("invalidArguments", k));
            }
        }
    }
    Ok(())
}
fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => {
            for v in a {
                strings(v, out)
            }
        }
        Value::Object(m) => {
            for v in m.values() {
                strings(v, out)
            }
        }
        _ => (),
    }
}
fn component(v: &Value, kind: &str) -> String {
    v["name"]["components"]
        .as_array()
        .and_then(|a| a.iter().find(|v| v["kind"] == kind))
        .and_then(|v| v["value"].as_str())
        .unwrap_or("")
        .to_lowercase()
}
fn search_values(v: &Value, field: &str) -> Vec<String> {
    let mut out = Vec::new();
    if field == "text" {
        for field in [
            "name",
            "nickname",
            "organization",
            "email",
            "phone",
            "onlineService",
            "address",
            "note",
        ] {
            out.extend(search_values(v, field));
        }
        return out;
    }
    if field == "name" || field.starts_with("name/") {
        if field == "name" {
            strings(&v["name"]["full"], &mut out);
        }
        if let Some(parts) = v["name"]["components"].as_array() {
            for p in parts {
                if field == "name" || p["kind"].as_str() == field.strip_prefix("name/") {
                    strings(&p["value"], &mut out);
                }
            }
        }
        return out;
    }
    let (property, keys): (&str, &[&str]) = match field {
        "nickname" => ("nicknames", &["name"]),
        "organization" => ("organizations", &["name"]),
        "email" => ("emails", &["address", "label"]),
        "phone" => ("phones", &["number", "label"]),
        "onlineService" => ("onlineServices", &["service", "uri", "user", "label"]),
        "address" => ("addresses", &["full"]),
        "note" => ("notes", &["note"]),
        _ => return out,
    };
    if let Some(items) = v[property].as_object() {
        for item in items.values() {
            for key in keys {
                strings(&item[key], &mut out);
            }
            if field == "address"
                && let Some(parts) = item["components"].as_array()
            {
                for part in parts {
                    strings(&part["value"], &mut out);
                }
            }
        }
    }
    out
}
fn matches(v: &Value, f: &Value) -> bool {
    if let Some(op) = f["operator"].as_str() {
        let cs = f["conditions"].as_array().unwrap();
        return match op {
            "AND" => cs.iter().all(|f| matches(v, f)),
            "OR" => cs.iter().any(|f| matches(v, f)),
            _ => !cs.iter().any(|f| matches(v, f)),
        };
    }
    f.as_object().unwrap().iter().all(|(k, w)| {
        let w = w.as_str().unwrap();
        match k.as_str() {
            "inAddressBook" => v["addressBookIds"][w] == true,
            "uid" | "kind" => v[k] == w,
            "hasMember" => v["members"][w] == true,
            "createdBefore" | "updatedBefore" | "createdAfter" | "updatedAfter" => {
                let field = if k.starts_with("created") {
                    "created"
                } else {
                    "updated"
                };
                v[field]
                    .as_str()
                    .and_then(|s| datetime::DateTime::parse_from_rfc3339(s).ok())
                    .is_some_and(|date| {
                        let bound = datetime::DateTime::parse_from_rfc3339(w).unwrap();
                        if k.ends_with("Before") {
                            date < bound
                        } else {
                            date >= bound
                        }
                    })
            }
            _ => {
                let ss = search_values(v, k);
                let text = ss.join(" ").to_lowercase();
                w.to_lowercase()
                    .split_whitespace()
                    .all(|word| text.contains(word.trim_matches(['\'', '"'])))
            }
        }
    })
}
fn query(c: &Connection, a: i32, args: &Value) -> Result<Value> {
    let filter = args.get("filter").filter(|v| !v.is_null());
    if let Some(f) = filter {
        validate_filter(f)?;
    }
    let mut sorts = Vec::new();
    if let Some(s) = args.get("sort").filter(|v| !v.is_null()) {
        for s in s
            .as_array()
            .ok_or_else(|| error("invalidArguments", "sort"))?
        {
            let p = s["property"]
                .as_str()
                .ok_or_else(|| error("invalidArguments", "sort/property"))?;
            if ![
                "created",
                "updated",
                "name/given",
                "name/surname",
                "name/surname2",
            ]
            .contains(&p)
                || s.get("collation").is_some_and(|v| !v.is_null())
            {
                return Err(error("unsupportedSort", p));
            }
            let asc = s
                .get("isAscending")
                .map(|v| {
                    v.as_bool()
                        .ok_or_else(|| error("invalidArguments", "sort/isAscending"))
                })
                .transpose()?
                .unwrap_or(true);
            sorts.push((p, asc));
        }
    }
    let mut list = rows(c, a, false, false)?;
    if let Some(f) = filter {
        list.retain(|v| matches(v, f));
    }
    list.sort_by(|x, y| {
        for (p, asc) in &sorts {
            let key = |v: &Value| {
                if let Some(kind) = p.strip_prefix("name/") {
                    component(v, kind)
                } else {
                    v[p].as_str().unwrap_or("").to_owned()
                }
            };
            let cmp = if ["created", "updated"].contains(p) {
                let date = |v: &Value| {
                    v[p].as_str()
                        .and_then(|s| datetime::DateTime::parse_from_rfc3339(s).ok())
                };
                date(x).cmp(&date(y))
            } else {
                key(x).cmp(&key(y))
            };
            if !cmp.is_eq() {
                return if *asc { cmp } else { cmp.reverse() };
            }
        }
        x["id"].as_str().cmp(&y["id"].as_str())
    });
    let total = list.len();
    let pos = args
        .get("position")
        .map(|v| {
            v.as_i64()
                .ok_or_else(|| error("invalidArguments", "position"))
        })
        .transpose()?
        .unwrap_or(0);
    let mut pos = if pos < 0 {
        (total as i64 + pos).max(0) as usize
    } else {
        pos as usize
    };
    if let Some(anchor) = args.get("anchor").filter(|v| !v.is_null()) {
        let index = list
            .iter()
            .position(|v| v["id"] == *anchor)
            .ok_or_else(|| error("anchorNotFound", "anchor"))?;
        let offset = args
            .get("anchorOffset")
            .map(|v| {
                v.as_i64()
                    .ok_or_else(|| error("invalidArguments", "anchorOffset"))
            })
            .transpose()?
            .unwrap_or(0);
        pos = (index as i64 + offset).max(0) as usize;
    }
    let limit = args
        .get("limit")
        .filter(|v| !v.is_null())
        .map(|v| v.as_u64().ok_or_else(|| error("invalidArguments", "limit")))
        .transpose()?
        .unwrap_or(total as u64);
    let ids: Vec<_> = list
        .into_iter()
        .skip(pos)
        .take(limit as usize)
        .map(|v| v["id"].clone())
        .collect();
    Ok(
        json!({"accountId":a.to_string(),"queryState":state(c,a,"ContactCard")?,"canCalculateChanges":true,"position":pos,"ids":ids,"total":total}),
    )
}

fn fail(r: &mut Value, bucket: &str, id: &str, kind: &str, field: &str) {
    r[bucket][id] = json!({"type":kind,"description":field});
    if kind == "invalidProperties" {
        r[bucket][id]["properties"] = json!([field]);
    }
}
fn patch(v: &mut Value, p: &Value) -> std::result::Result<(), String> {
    let m = p.as_object().ok_or("patch")?;
    // Index raw path segments so deep paths hash each segment only once per pass.
    let mut edges = HashMap::new();
    let mut is_key = vec![false];
    for path in m.keys() {
        let mut node = 0;
        for part in path.split('/') {
            node = *edges.entry((node, part)).or_insert_with(|| {
                is_key.push(false);
                is_key.len() - 1
            });
        }
        is_key[node] = true;
    }
    for (path, value) in m {
        if let Some((parent, _)) = path.rsplit_once('/') {
            let mut node = 0;
            for part in parent.split('/') {
                node = edges[&(node, part)];
                if is_key[node] {
                    return Err(path.clone());
                }
            }
        }
        let parts: Vec<_> = path
            .split('/')
            .map(|s| s.replace("~1", "/").replace("~0", "~"))
            .collect();
        let mut at = &mut *v;
        for part in &parts[..parts.len() - 1] {
            at = at
                .as_object_mut()
                .and_then(|m| m.get_mut(part))
                .ok_or(path.clone())?;
        }
        let map = at.as_object_mut().ok_or(path.clone())?;
        let key = parts.last().unwrap();
        if value.is_null() {
            map.remove(key);
        } else {
            map.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}
fn validate(v: &Value, books: bool) -> std::result::Result<(), String> {
    let allowed = if books { BOOK } else { CARD };
    let m = v.as_object().ok_or("object")?;
    for k in m.keys() {
        if !books
            && matches!(
                k.as_str(),
                db::contact::PENDING_MEMBERS
                    | davproto::etag::PREVIOUS_CONTACT_ETAG
                    | davproto::vcard::COLUMN_ORDER_KEY
            )
        {
            return Err(k.clone());
        }
        if !allowed.contains(&k.as_str()) && !(!books && k.contains(':')) {
            return Err(k.clone());
        }
    }
    if books {
        if !v["name"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 255)
        {
            return Err("name".into());
        }
        if !v["sortOrder"].as_u64().is_some_and(|n| n < 1 << 31) {
            return Err("sortOrder".into());
        }
        if !v["isSubscribed"].is_boolean() {
            return Err("isSubscribed".into());
        }
        if !v["description"].is_null() && !v["description"].is_string() {
            return Err("description".into());
        }
    } else {
        if !v["uid"].as_str().is_some_and(|s| !s.is_empty()) {
            return Err("uid".into());
        }
        if !v["addressBookIds"]
            .as_object()
            .is_some_and(|m| m.len() == 1 && m.values().all(|v| v == true))
        {
            return Err("addressBookIds".into());
        }
        davproto::validate_raw_keys(v).map_err(|_| "vCard".to_owned())?;
    }
    Ok(())
}
fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}
fn resolve_media(
    c: &Connection,
    a: i32,
    v: &mut Value,
    previous: Option<&Value>,
    blob_dir: &std::path::Path,
    ms: &SqliteMailStore,
) -> std::result::Result<(), String> {
    let Some(media) = v.get_mut("media").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let mut inline_bytes = 0;
    for (key, m) in media {
        if previous.and_then(|old| old["media"].get(key)) == Some(&*m) {
            continue;
        }
        let field = format!("media/{key}");
        if !m.is_object() {
            return Err(field);
        }
        if let Some(id) = m.get("blobId") {
            let id = id.as_str().ok_or_else(|| field.clone())?;
            // Uploads bind both their UUID and CAS hash to the owning account.
            let native = if let Ok(uuid) = id.parse::<Uuid>() {
                match ms
                    .resolve_blob_ref(a, BlobId(uuid))
                    .map_err(|_| field.clone())?
                {
                    BlobRefLookup::Found(hash) => Some(hash),
                    BlobRefLookup::Dangling => return Err(field),
                    BlobRefLookup::NotFound => None,
                }
            } else if let Some(hash) = mds::blob::from_hex(id) {
                if ms.owns_blob_hash(a, &hash).map_err(|_| field.clone())? {
                    Some(hash)
                } else {
                    None
                }
            } else {
                None
            };
            let data = if let Some(hash) = native {
                if ms.mds().blob_size(&hash).map_err(|_| field.clone())? > MAX_MEDIA_BYTES as u64 {
                    return Err(field);
                }
                ms.mds().get_blob(&hash).map_err(|_| field.clone())?
            } else {
                let hash: String = c
                    .query_row(
                        "SELECT hash FROM blobs WHERE account_id=?1 AND (id=?2 OR hash=?2) LIMIT 1",
                        params![a, id],
                        |r| r.get(0),
                    )
                    .map_err(|_| field.clone())?;
                if mds::blob::from_hex(&hash).is_none() {
                    return Err(field);
                }
                let path = blob_dir.join(&hash[..2]).join(&hash[2..4]).join(&hash);
                let mut bytes = Vec::new();
                std::fs::File::open(path)
                    .map_err(|_| field.clone())?
                    .take(MAX_MEDIA_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| field.clone())?;
                bytes
            };
            if data.len() > MAX_MEDIA_BYTES {
                return Err(field);
            }
            let ty = image_type(&data).ok_or_else(|| field.clone())?;
            m["mediaType"] = ty.into();
            m["uri"] = format!(
                "data:{ty};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(data)
            )
            .into();
            // The upload alias expires. Persist the image in the JSContact
            // document instead of retaining a soon-to-be-dangling blobId.
            m.as_object_mut().unwrap().remove("blobId");
        } else if m["kind"] == "photo" {
            let uri = m["uri"].as_str().ok_or_else(|| field.clone())?;
            if let Some(data) = uri.strip_prefix("data:") {
                let (header, body) = data.split_once(',').ok_or_else(|| field.clone())?;
                if !header.ends_with(";base64") || body.len() > MAX_MEDIA_BYTES.div_ceil(3) * 4 {
                    return Err(field);
                }
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(body)
                    .map_err(|_| field.clone())?;
                if bytes.len() > MAX_MEDIA_BYTES {
                    return Err(field);
                }
                let ty = image_type(&bytes).ok_or_else(|| field.clone())?;
                m["mediaType"] = ty.into();
            } else if !m["mediaType"].as_str().is_some_and(|t| {
                ["image/png", "image/jpeg", "image/gif", "image/webp"].contains(&t)
            }) {
                return Err(field);
            }
        }
        if let Some(uri) = m["uri"].as_str().filter(|uri| uri.starts_with("data:")) {
            inline_bytes += uri.len();
            if inline_bytes > MAX_CARD_BYTES {
                return Err(field);
            }
        }
    }
    Ok(())
}
fn delete_card(c: &Connection, a: i32, v: &Value) -> Result<()> {
    let id = v["id"].as_str().unwrap();
    let book = v["addressBookIds"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap();
    if c.execute(
        "DELETE FROM contacts WHERE account_id=?1 AND id=?2",
        params![a, id],
    )? == 0
    {
        return Ok(());
    }
    db::tombstone::insert(
        c,
        a,
        "ContactCard",
        id.parse()?,
        book,
        v["uid"].as_str().unwrap(),
    )?;
    record(c, a, "ContactCard", id, "destroyed")?;
    Ok(())
}

fn book_ref(key: &str, response: &Value, ids: &HashMap<String, String>) -> Option<String> {
    key.strip_prefix('#')
        .and_then(|key| response["created"][key]["id"].as_str())
        .map(str::to_owned)
        .or_else(|| super::mutation::resolve_id(key, ids))
}

fn set(
    c: &Connection,
    a: i32,
    args: &Value,
    book_refs: Option<&HashMap<String, String>>,
    blob_dir: &std::path::Path,
    ms: &SqliteMailStore,
) -> Result<Value> {
    let books = book_refs.is_some();
    for op in ["create", "update"] {
        if let Some(value) = args.get(op).filter(|value| !value.is_null())
            && !value.is_object()
        {
            return Err(error("invalidArguments", op));
        }
    }
    if let Some(value) = args.get("destroy").filter(|value| !value.is_null())
        && !value
            .as_array()
            .is_some_and(|ids| ids.iter().all(Value::is_string))
    {
        return Err(error("invalidArguments", "destroy"));
    }
    let kind = if books { "AddressBook" } else { "ContactCard" };
    let old = state(c, a, kind)?;
    if args
        .get("ifInState")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some(&old))
    {
        return Err(error("stateMismatch", "ifInState"));
    }
    let mut r = json!({"accountId":a.to_string(),"oldState":old,"created":{},"updated":{},"destroyed":[],"notCreated":{},"notUpdated":{},"notDestroyed":{}});
    let ids = args["update"]
        .as_object()
        .into_iter()
        .flat_map(|entries| entries.keys().cloned())
        .chain(
            args["destroy"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        )
        .collect::<Vec<_>>();
    let mut all: HashMap<_, _> =
        selected_rows(c, a, books, true, (!books).then_some(ids.as_slice()))?
            .into_iter()
            .map(|v| (v["id"].as_str().unwrap().to_owned(), v))
            .collect();
    let mut has_default_book = books && all.values().any(|book| book["isDefault"] == true);
    for (op, bucket, errors) in [
        ("create", "created", "notCreated"),
        ("update", "updated", "notUpdated"),
    ] {
        if let Some(entries) = args[op].as_object() {
            for (requested, p) in entries {
                let resolved;
                let key = if let Some(refs) = book_refs.filter(|_| op == "update") {
                    let Some(id) = book_ref(requested, &r, refs) else {
                        fail(&mut r, errors, requested, "notFound", "id");
                        continue;
                    };
                    resolved = id;
                    &resolved
                } else {
                    requested
                };
                let Some(properties) = p.as_object() else {
                    fail(
                        &mut r,
                        errors,
                        key,
                        if op == "update" {
                            "invalidPatch"
                        } else {
                            "invalidProperties"
                        },
                        op,
                    );
                    continue;
                };
                let current = if op == "update" { all.get(key) } else { None };
                if op == "update" && current.is_none() {
                    fail(&mut r, errors, key, "notFound", "id");
                    continue;
                }
                let id = if op == "create" {
                    Uuid::new_v4().to_string()
                } else {
                    key.clone()
                };
                let mut v = if op == "create" {
                    if books {
                        json!({"name":"Untitled","sortOrder":0,"isSubscribed":true})
                    } else {
                        json!({"uid":Uuid::new_v4().to_string(),"@type":"Card","version":"1.0"})
                    }
                } else {
                    current.unwrap().clone()
                };
                let readonly = if books {
                    &["id", "isDefault", "myRights", "shareWith"][..]
                } else {
                    &["id"][..]
                };
                if let Some(k) = properties
                    .keys()
                    .find(|k| readonly.contains(&k.split('/').next().unwrap()))
                {
                    fail(
                        &mut r,
                        errors,
                        key,
                        if k.starts_with("shareWith") {
                            "forbidden"
                        } else {
                            "invalidProperties"
                        },
                        k,
                    );
                    continue;
                }
                let applied = if op == "create" {
                    if let Some(object) = v.as_object_mut() {
                        object.extend(properties.clone());
                    }
                    Ok(())
                } else {
                    patch(&mut v, p)
                };
                if let Err(f) = applied {
                    fail(&mut r, errors, key, "invalidPatch", &f);
                    continue;
                }
                if let Err(f) = validate(&v, books) {
                    fail(&mut r, errors, key, "invalidProperties", &f);
                    continue;
                }
                if !books {
                    let invalid = shapes::invalid_properties(&v, current);
                    if !invalid.is_empty() {
                        r[errors][key] = json!({"type":"invalidProperties","properties":invalid});
                        continue;
                    }
                }
                let changes_media = properties
                    .keys()
                    .any(|k| k == "media" || k.starts_with("media/"));
                if !books
                    && changes_media
                    && let Err(field) = resolve_media(c, a, &mut v, current, blob_dir, ms)
                {
                    fail(&mut r, errors, key, "invalidProperties", &field);
                    continue;
                }
                if !books {
                    let bytes = serde_json::to_string(&v)?.len();
                    if bytes > MAX_CARD_BYTES
                        && current
                            .map(serde_json::to_string)
                            .transpose()?
                            .is_none_or(|old| bytes > old.len())
                    {
                        r[errors][key] = json!({
                            "type": "invalidProperties",
                            "description": "ContactCard exceeds maxSizeContactCard"
                        });
                        continue;
                    }
                }
                let mut dav_visible = true;
                let result = if books {
                    if op == "create" {
                        let default = !has_default_book;
                        v["isDefault"] = default.into();
                        c.execute("INSERT INTO addressbooks(id,account_id,name,description,sort_order,is_subscribed,is_default) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![id,a,v["name"].as_str(),v["description"].as_str(),v["sortOrder"].as_i64(),v["isSubscribed"].as_bool(),default])
                    } else {
                        c.execute("UPDATE addressbooks SET name=?3,description=?4,sort_order=?5,is_subscribed=?6 WHERE id=?1 AND account_id=?2",params![id,a,v["name"].as_str(),v["description"].as_str(),v["sortOrder"].as_i64(),v["isSubscribed"].as_bool()])
                    }
                } else {
                    let book = v["addressBookIds"]
                        .as_object()
                        .unwrap()
                        .keys()
                        .next()
                        .unwrap();
                    let owns: bool = c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM addressbooks WHERE id=?1 AND account_id=?2)",
                        params![book, a],
                        |r| r.get(0),
                    )?;
                    if !owns {
                        fail(&mut r, errors, key, "invalidProperties", "addressBookIds");
                        continue;
                    }
                    let uid = v["uid"].as_str().unwrap();
                    // Existing collection-local copies keep their original UID
                    // and remain editable. New cards may not add another copy.
                    let invalid_uid = if let Some(current) = current.filter(|_| op == "update") {
                        current["uid"] != v["uid"]
                    } else {
                        c.query_row(
                            "SELECT EXISTS(SELECT 1 FROM contacts WHERE account_id=?1 AND uid=?2)",
                            params![a, uid],
                            |row| row.get::<_, bool>(0),
                        )?
                    };
                    if invalid_uid {
                        fail(&mut r, errors, key, "invalidProperties", "uid");
                        continue;
                    }
                    let mut data = v.clone();
                    if op == "update" {
                        if current == Some(&v) {
                            r[bucket][key] = Value::Null;
                            continue;
                        }
                        let (raw, old_name, old_email, old_company): (String, Option<String>, Option<String>, Option<String>) = c.query_row(
                            "SELECT data,full_name,email,company FROM contacts WHERE account_id=?1 AND id=?2",
                            params![a, id],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                        )?;
                        let old: Value = serde_json::from_str(&raw)?;
                        if let Some(raw) = davproto::vcard::raw_vcard(&old)? {
                            let patched = davproto::vcard::patch_card(raw, &old, &v)?;
                            data[davproto::vcard::RAW_VCARD_KEY] = patched.into();
                        }
                        if let Some(order) = old.get(davproto::vcard::COLUMN_ORDER_KEY) {
                            data[davproto::vcard::COLUMN_ORDER_KEY] = order.clone();
                        }
                        if let Some(pending) = old[db::contact::PENDING_MEMBERS].as_object() {
                            let pending: serde_json::Map<_, _> = pending
                                .iter()
                                .filter(|(uri, _)| v["members"][*uri] == true)
                                .map(|(uri, uid)| (uri.clone(), uid.clone()))
                                .collect();
                            if !pending.is_empty() {
                                data[db::contact::PENDING_MEMBERS] = pending.into();
                            }
                        }
                        use davproto::vcard;
                        let previous = vcard::contact_to_vcf(
                            uid,
                            old_name.as_deref(),
                            old_email.as_deref(),
                            old_company.as_deref(),
                            &old,
                        )?;
                        let next = vcard::contact_to_vcf(
                            uid,
                            v["name"]["full"].as_str(),
                            primary(&v, "emails", "address"),
                            primary(&v, "organizations", "name"),
                            &data,
                        )?;
                        dav_visible = previous != next
                            || current
                                .is_some_and(|old| old["addressBookIds"] != v["addressBookIds"]);
                        if previous == next
                            && let Some(tag) = old.get(davproto::etag::PREVIOUS_CONTACT_ETAG)
                        {
                            data[davproto::etag::PREVIOUS_CONTACT_ETAG] = tag.clone();
                        }
                    }
                    data.as_object_mut().unwrap().remove("id");
                    data.as_object_mut().unwrap().remove("addressBookIds");
                    c.execute("INSERT INTO contacts(id,account_id,addressbook_id,uid,data,full_name,email,company) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(id) DO UPDATE SET addressbook_id=excluded.addressbook_id,data=excluded.data,full_name=excluded.full_name,email=excluded.email,company=excluded.company,updated_at=datetime('now')",params![id,a,book,uid,data.to_string(),v["name"]["full"].as_str(),primary(&v,"emails","address"),primary(&v,"organizations","name")])
                };
                match result {
                    Ok(_) => {
                        if !books && op == "create" {
                            db::contact::resolve_arriving_member(c, a, v["uid"].as_str().unwrap())?;
                        }
                        let change = if op == "create" { "created" } else { "updated" };
                        let change_id = if books {
                            record(c, a, kind, &id, change)?
                        } else {
                            db::contact::record_card_change(c, a, id.parse()?, change, dav_visible)?
                        };
                        if !books
                            && let Some(before) =
                                current.and_then(|card| card["addressBookIds"].as_object())
                            && let Some(after) = v["addressBookIds"].as_object()
                        {
                            db::contact::record_book_departures(
                                c,
                                change_id,
                                v["uid"].as_str().expect("validated uid"),
                                before,
                                after,
                            )?;
                        }
                        v["id"] = id.clone().into();
                        r[bucket][key] = if op == "create" {
                            if books {
                                json!({"id":id,"isDefault":v["isDefault"]})
                            } else {
                                json!({"id":id,"uid":v["uid"]})
                            }
                        } else {
                            Value::Null
                        };
                        if !books && changes_media {
                            if r[bucket][key].is_null() {
                                r[bucket][key] = json!({});
                            }
                            r[bucket][key]["media"] = v["media"].clone();
                        }
                        has_default_book |= books && v["isDefault"] == true;
                        all.insert(id, v);
                    }
                    Err(e) => fail(&mut r, errors, key, "invalidProperties", &e.to_string()),
                }
            }
        }
    }
    if let Some(ids) = args["destroy"].as_array() {
        let mut seen = std::collections::HashSet::new();
        for requested in ids.iter().filter_map(Value::as_str) {
            let resolved;
            let key = if let Some(refs) = book_refs {
                let Some(id) = book_ref(requested, &r, refs) else {
                    fail(&mut r, "notDestroyed", requested, "notFound", "id");
                    continue;
                };
                resolved = id;
                resolved.as_str()
            } else {
                requested
            };
            if !seen.insert(key.to_owned()) {
                continue;
            }
            let Some(v) = all.get(key) else {
                fail(&mut r, "notDestroyed", key, "notFound", "id");
                continue;
            };
            if books {
                let cards: Vec<_> = rows(c, a, false, false)?
                    .into_iter()
                    .filter(|v| v["addressBookIds"][key] == true)
                    .collect();
                if !cards.is_empty() && args["onDestroyRemoveContents"] != true {
                    fail(
                        &mut r,
                        "notDestroyed",
                        key,
                        "addressBookHasContents",
                        "onDestroyRemoveContents",
                    );
                    continue;
                }
                for card in cards {
                    delete_card(c, a, &card)?;
                }
                c.execute(
                    "DELETE FROM addressbooks WHERE id=?1 AND account_id=?2",
                    params![key, a],
                )?;
                record(c, a, kind, key, "destroyed")?;
            } else {
                delete_card(c, a, v)?;
            }
            r["destroyed"].as_array_mut().unwrap().push(key.into());
        }
    }
    if let Some(refs) = book_refs {
        let succeeded = ["notCreated", "notUpdated", "notDestroyed"]
            .iter()
            .all(|k| r[k].as_object().is_some_and(|errors| errors.is_empty()));
        let target = args["onSuccessSetIsDefault"]
            .as_str()
            .filter(|_| succeeded)
            .and_then(|key| book_ref(key, &r, refs));
        let list = rows(c, a, true, false)?;
        let target = target
            .filter(|id| list.iter().any(|v| v["id"] == id.as_str()))
            .or_else(|| {
                if list.iter().any(|book| book["isDefault"] == true) {
                    None
                } else {
                    list.first()?.get("id")?.as_str().map(str::to_owned)
                }
            });
        if let Some(target) = target {
            for v in list {
                let id = v["id"].as_str().unwrap();
                let default = id == target;
                if v["isDefault"] != default {
                    c.execute(
                        "UPDATE addressbooks SET is_default=?1 WHERE id=?2 AND account_id=?3",
                        params![default, id, a],
                    )?;
                    record(c, a, kind, id, "updated")?;
                    if let Some((_, created)) = r["created"]
                        .as_object_mut()
                        .unwrap()
                        .iter_mut()
                        .find(|(_, v)| v["id"] == id)
                    {
                        created["isDefault"] = default.into();
                    } else {
                        r["updated"][id] = json!({"isDefault":default});
                    }
                }
            }
        }
    }
    r["newState"] = state(c, a, kind)?.into();
    Ok(r)
}

fn query_changes(c: &Connection, a: i32, args: &Value) -> Result<Value> {
    let since = args["sinceQueryState"]
        .as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| *n >= 0)
        .ok_or_else(|| error("cannotCalculateChanges", "sinceQueryState"))?;
    let valid:bool=c.query_row("SELECT ?1=0 OR EXISTS(SELECT 1 FROM changelog WHERE account_id=?2 AND object_type='ContactCard' AND id=?1)",params![since,a],|r|r.get(0))?;
    if !valid {
        return Err(error("cannotCalculateChanges", "sinceQueryState"));
    }
    let mut q = args.clone();
    for key in ["position", "anchor", "anchorOffset", "limit"] {
        q.as_object_mut().unwrap().remove(key);
    }
    let result = query(c, a, &q)?;
    let mut stmt=c.prepare("SELECT object_id,change_type FROM changelog WHERE account_id=?1 AND object_type='ContactCard' AND id>?2 ORDER BY id")?;
    let events = stmt.query_map(params![a, since], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut changed = std::collections::BTreeMap::new();
    for event in events {
        let (id, kind) = event?;
        changed.entry(id).or_insert(kind == "created");
    }
    // RFC 8620 §5.6 permits conservative removal for mutable filters and
    // sorts. Reinsert every changed live match at its current absolute index.
    let removed: Vec<_> = changed
        .iter()
        .filter(|(_, created)| !**created)
        .map(|(id, _)| id.clone())
        .collect();
    let added: Vec<_> = result["ids"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, id)| changed.contains_key(id.as_str().unwrap()))
        .map(|(index, id)| json!({"id":id,"index":index}))
        .collect();
    if let Some(max) = args.get("maxChanges").filter(|v| !v.is_null()) {
        let max = max
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| error("invalidArguments", "maxChanges"))?;
        if (removed.len() + added.len()) as u64 > max {
            return Err(error("tooManyChanges", "maxChanges"));
        }
    }
    let mut r = json!({"accountId":a.to_string(),"oldQueryState":args["sinceQueryState"],"newQueryState":result["queryState"],"removed":removed,"added":added});
    if args["calculateTotal"] == true {
        r["total"] = result["total"].clone();
    }
    Ok(r)
}
fn primary<'a>(v: &'a Value, field: &str, key: &str) -> Option<&'a str> {
    davproto::vcard::preferred(v, field, key)
}

pub async fn call(
    db: &Db,
    ms: &std::sync::Arc<SqliteMailStore>,
    a: i32,
    method: &str,
    args: Value,
    book_refs: Option<HashMap<String, String>>,
) -> Result<Value> {
    if !args.is_object() {
        return Err(error("invalidArguments", "arguments"));
    }
    validate_request_size(method, &args)?;
    if method.ends_with("/copy") {
        for key in ["fromAccountId", "accountId"] {
            if !args[key].is_string() {
                return Err(error("invalidArguments", key));
            }
        }
        for key in ["ifInState", "ifFromInState", "destroyFromIfInState"] {
            if !args[key].is_null() && !args[key].is_string() {
                return Err(error("invalidArguments", key));
            }
        }
        if args
            .get("onSuccessDestroyOriginal")
            .is_some_and(|value| !value.is_boolean())
        {
            return Err(error("invalidArguments", "onSuccessDestroyOriginal"));
        }
        if let Some(entries) = args.get("create").filter(|v| !v.is_null())
            && !entries
                .as_object()
                .is_some_and(|m| m.values().all(Value::is_object))
        {
            return Err(error("invalidArguments", "create"));
        }
    }
    let conn = db.conn.clone();
    let ms = ms.clone();
    let blob_dir = db.blob_dir.clone();
    let method = method.to_owned();
    tokio::task::spawn_blocking(move || {
        let c = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        let tx = c.unchecked_transaction()?;
        let books = method.starts_with("AddressBook/");
        let result = match method.split('/').nth(1).unwrap_or("") {
            "get" => get(&tx, a, &args, books),
            "query" => query(&tx, a, &args),
            "set" => set(&tx, a, &args, book_refs.as_ref(), &blob_dir, &ms),
            "queryChanges" => query_changes(&tx, a, &args),
            "copy" => copy(&tx, a, &args, &blob_dir, &ms),
            _ => Err(error("unknownMethod", &method)),
        }?;
        tx.commit()?;
        Ok(result)
    })
    .await?
}

fn copy(
    c: &Connection,
    a: i32,
    args: &Value,
    blob_dir: &std::path::Path,
    ms: &SqliteMailStore,
) -> Result<Value> {
    // Only the authenticated account is visible; never use fromAccountId as authority.
    if args["fromAccountId"].as_str() != Some(&a.to_string()) {
        return Err(error("fromAccountNotFound", "fromAccountId"));
    }
    let old = state(c, a, "ContactCard")?;
    if args
        .get("ifFromInState")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some(&old))
    {
        return Err(error("stateMismatch", "ifFromInState"));
    }
    let mut creates = json!({});
    let mut errors = json!({});
    if let Some(entries) = args["create"].as_object() {
        let ids = entries
            .values()
            .filter_map(|entry| entry["id"].as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        let all = selected_rows(c, a, false, true, Some(&ids))?;
        for (key, p) in entries {
            if let Some(v) = all.iter().find(|v| v["id"] == p["id"]) {
                if p.get("uid").is_none() || p["uid"] == v["uid"] {
                    errors[key] = json!({"type":"alreadyExists","existingId":v["id"]});
                    continue;
                }
                let mut v = v.clone();
                v.as_object_mut().unwrap().remove("id");
                let mut p = p.clone();
                p.as_object_mut().unwrap().remove("id");
                if let Err(field) = patch(&mut v, &p) {
                    errors[key] = json!({"type":"invalidProperties","properties":[field]});
                } else {
                    creates[key] = v;
                }
            } else {
                errors[key] = json!({"type":"notFound"});
            }
        }
    }
    let r = set(
        c,
        a,
        &json!({"create":creates,"ifInState":args["ifInState"]}),
        None,
        blob_dir,
        ms,
    )?;
    errors
        .as_object_mut()
        .unwrap()
        .extend(r["notCreated"].as_object().unwrap().clone());
    Ok(
        json!({"fromAccountId":a.to_string(),"accountId":a.to_string(),"oldState":r["oldState"],"newState":r["newState"],"created":r["created"],"notCreated":errors}),
    )
}

pub async fn changes(db: &Db, a: i32, kind: &str, args: Value) -> Result<Value> {
    let since = args["sinceState"]
        .as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(|| error("cannotCalculateChanges", "sinceState"))?;
    if !db::changelog::is_valid_state(&db.conn, a, kind, since).await? {
        return Err(error("cannotCalculateChanges", "sinceState"));
    }
    let max = args
        .get("maxChanges")
        .filter(|v| !v.is_null())
        .map(|v| {
            v.as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| error("invalidArguments", "maxChanges"))
        })
        .transpose()?
        .unwrap_or(500);
    let conn = db.conn.clone();
    let kind = kind.to_owned();
    tokio::task::spawn_blocking(move || {
        let c=conn.lock().map_err(|e|anyhow::anyhow!("{e}"))?;
        let mut stmt=c.prepare("SELECT id,object_id,change_type FROM changelog WHERE account_id=?1 AND object_type=?2 AND id>?3 ORDER BY id LIMIT ?4")?;
        let mut rows=stmt.query_map(params![a,kind,since,max.min(i64::MAX-1)+1],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let more=rows.len() as i64>max;rows.truncate(max as usize);
        let new=rows.last().map(|r|r.0).unwrap_or(since);
        let mut changes=std::collections::BTreeMap::<String,(bool,String)>::new();
        for (_,id,change) in rows {
            let e=changes.entry(id).or_insert((change=="created",change.clone()));e.1=change;
        }
        let mut created=Vec::new();let mut updated=Vec::new();let mut destroyed=Vec::new();
        for (id,(is_new,last)) in changes {match (is_new,last.as_str()) {(true,"destroyed")=>(),(true,_)=>created.push(id),(false,"destroyed")=>destroyed.push(id),_=>updated.push(id)}}
        Ok(json!({"accountId":a.to_string(),"oldState":since.to_string(),"newState":new.to_string(),"hasMoreChanges":more,"created":created,"updated":updated,"destroyed":destroyed}))
    }).await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_patch_rejects_only_slash_prefix_conflicts() {
        let mut card = json!({"nested": {}});
        let mut changes = serde_json::Map::new();
        for n in 0..10_000 {
            changes.insert(format!("top{n}"), json!(n));
            changes.insert(format!("nested/key{n}"), json!(n));
        }
        changes.insert("nested/key~1name".into(), json!("escaped"));
        let mut changes = Value::Object(changes);
        patch(&mut card, &changes).unwrap();
        assert_eq!(card.as_object().unwrap().len(), 10_001);
        assert_eq!(card["nested"].as_object().unwrap().len(), 10_001);
        assert_eq!(card["top9999"], 9_999);
        assert_eq!(card["nested"]["key9999"], 9_999);
        assert_eq!(card["nested"]["key/name"], "escaped");

        changes["nested/key~1name/detail"] = json!(true);
        assert_eq!(
            patch(&mut card, &changes),
            Err("nested/key~1name/detail".into())
        );
    }

    #[test]
    fn contact_projection_supplies_missing_jscontact_metadata() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"CREATE TABLE contacts(id TEXT, addressbook_id TEXT, account_id INT, uid TEXT, data TEXT);
               INSERT INTO contacts VALUES
                 ('dav', 'book', 1, 'dav-uid', '{"@type":"Card","name":{"full":"DAV contact"}}'),
                 ('legacy', 'book', 1, 'legacy-uid', '{}');"#,
        )
        .unwrap();
        let contacts = selected_rows(&conn, 1, false, false, None).unwrap();
        assert_eq!(contacts.len(), 2);
        for contact in contacts {
            assert_eq!(contact["@type"], "Card");
            assert_eq!(contact["version"], "1.0");
        }
    }

    #[test]
    fn contact_projection_removes_raw_vcards_before_decoding() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE contacts(id TEXT, addressbook_id TEXT, account_id INT, uid TEXT, data TEXT);",
        ).unwrap();
        let data = json!({
            (davproto::vcard::RAW_VCARD_KEY): "verbatim",
            (davproto::vcard::RETIRED_VCARD_KEY): "legacy",
            "media": {"p": {"uri": "https://example.com/photo.png"}},
            "name": {"full": "Example Contact"}
        });
        conn.execute(
            "INSERT INTO contacts VALUES ('card', 'book', 1, 'uid', ?1)",
            [data.to_string()],
        )
        .unwrap();
        for include_media in [false, true] {
            let mut stmt = conn.prepare(CONTACT_ROWS_SQL).unwrap();
            let mut rows = contact_rows_query(&mut stmt, 1, include_media, None).unwrap();
            let raw: String = rows.next().unwrap().unwrap().get(3).unwrap();
            let card: Value = serde_json::from_str(&raw).unwrap();
            assert!(card.get(davproto::vcard::RAW_VCARD_KEY).is_none());
            assert!(card.get(davproto::vcard::RETIRED_VCARD_KEY).is_none());
            assert_eq!(card.get("media").is_some(), include_media);
            assert_eq!(card["name"], data["name"]);
        }
    }

    #[test]
    fn rfc_filter_fields_match_values_not_metadata() {
        let card = json!({"name":{"full":"Joe Bloggs","components":[{"kind":"given","value":"Joe"},{"kind":"given","value":"Joseph"},{"kind":"surname","value":"Bloggs"},{"kind":"surname2","value":"Smith"}]},"nicknames":{"n":{"name":"Jo"}},"organizations":{"o":{"name":"Example"}},"emails":{"e":{"@type":"EmailAddress","address":"joe@example.com","label":"Work"}},"phones":{"p":{"number":"123456","label":"Mobile"}},"onlineServices":{"s":{"service":"Chat","uri":"https://example.com/joe","user":"joeb","label":"Personal"}},"addresses":{"a":{"full":"Main Street","components":[{"kind":"locality","value":"Brisbane"}]}},"notes":{"n":{"note":"School friend"}},"created":"2024-01-01T00:00:00.500Z","updated":"2024-01-02T00:00:00Z"});
        for (key, value) in [
            ("name", "Joe Bloggs"),
            ("name/given", "Joseph"),
            ("name/surname", "Bloggs"),
            ("name/surname2", "Smith"),
            ("nickname", "Jo"),
            ("organization", "Example"),
            ("email", "work"),
            ("phone", "123"),
            ("onlineService", "joeb"),
            ("address", "Brisbane"),
            ("note", "school friend"),
            ("createdAfter", "2024-01-01T00:00:00Z"),
            ("updatedBefore", "2024-01-03T00:00:00Z"),
        ] {
            let f = json!({key:value});
            validate_filter(&f).unwrap();
            assert!(matches(&card, &f), "{f}");
        }
        assert!(!matches(&card, &json!({"email":"EmailAddress"})));
        assert!(!matches(&card, &json!({"name":"given"})));
        assert!(!matches(
            &card,
            &json!({"createdBefore":"2024-01-01T00:00:00Z"})
        ));
    }
}
