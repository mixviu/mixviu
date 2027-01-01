// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Contact and addressbook storage operations.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

mod emails;
pub(crate) use emails::mailbox_key;
pub(super) use emails::{index_emails, register_mailbox};

pub(crate) const MAX_CARD_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const CARD_SIZE_ERROR: &str = "ContactCard exceeds maxSizeContactCard";

#[derive(Debug)]
pub(crate) struct CardTooLarge;

impl std::fmt::Display for CardTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(CARD_SIZE_ERROR)
    }
}

impl std::error::Error for CardTooLarge {}

pub(crate) fn serialise_card(data: &Value) -> Result<String, CardTooLarge> {
    let stored = data.to_string();
    (stored.len() <= MAX_CARD_BYTES)
        .then_some(stored)
        .ok_or(CardTooLarge)
}
pub(crate) const PENDING_MEMBERS: &str = "mix:davPendingMembers";
const HAS_PENDING_MEMBERS: &str =
    "CASE WHEN json_valid(data) THEN json_type(data,'$.mix:davPendingMembers')='object' ELSE 0 END";
// Migration markers use non-positive IDs, outside the changelog range.
const LEGACY_CARD_PROJECTION: i64 = -1;
const CONTACT_METADATA_REPAIRED: i64 = -2;
pub(crate) const INTERNAL_CARD_KEYS: [&str; 6] = [
    davproto::vcard::RAW_VCARD_KEY,
    davproto::vcard::LEGACY_VCARD_KEY,
    davproto::vcard::RETIRED_VCARD_KEY,
    PENDING_MEMBERS,
    davproto::etag::PREVIOUS_CONTACT_ETAG,
    davproto::vcard::COLUMN_ORDER_KEY,
];

pub(crate) fn internal_card_key(path: &str) -> bool {
    INTERNAL_CARD_KEYS.contains(&path.split('/').next().unwrap_or(path))
}

fn clean_contact_metadata(card: &mut serde_json::Map<String, Value>, projection_done: bool) {
    use davproto::{etag, vcard};
    // Any text may be the only copy of a card, however oddly it is written.
    let valid_raw = |value: &Value| value.as_str().is_some_and(|raw| !raw.trim().is_empty());
    for key in [vcard::RAW_VCARD_KEY, vcard::LEGACY_VCARD_KEY] {
        if card.get(key).is_some_and(|value| !valid_raw(value)) {
            card.remove(key);
        }
    }
    if let Some(retired) = card.remove(vcard::RETIRED_VCARD_KEY)
        && !card.contains_key(vcard::LEGACY_VCARD_KEY)
        && valid_raw(&retired)
    {
        card.entry(vcard::RAW_VCARD_KEY).or_insert(retired);
    }
    for key in [PENDING_MEMBERS, vcard::COLUMN_ORDER_KEY] {
        if let Some(Value::Object(values)) = card.get_mut(key) {
            values.retain(|name, value| {
                if key == PENDING_MEMBERS {
                    vcard::local_member_uid(name).is_some_and(|uid| value.as_str() == Some(&uid))
                } else {
                    matches!(name.as_str(), "emails" | "organizations") && *value == true
                }
            });
        }
        if card
            .get(key)
            .is_some_and(|value| value.as_object().is_none_or(|map| map.is_empty()))
        {
            card.remove(key);
        }
    }
    if card
        .get(etag::PREVIOUS_CONTACT_ETAG)
        .is_some_and(|value| !projection_done || !etag::valid_contact_etag(value))
    {
        card.remove(etag::PREVIOUS_CONTACT_ETAG);
    }
}

/// ContactCard change IDs that leave the CardDAV resource unchanged. Row 0
/// marks the original projection upgrade and is outside the changelog range.
pub(super) fn migrate_carddav(c: &Connection) -> Result<()> {
    use davproto::{etag, vcard};
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS dav_contact_jmap_only(change_id INTEGER PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS dav_contact_legacy_hrefs(
             account_id INTEGER NOT NULL,
             book_id TEXT NOT NULL REFERENCES addressbooks(id) ON DELETE CASCADE,
             uid TEXT NOT NULL,
             decoded TEXT NOT NULL,
             PRIMARY KEY(account_id,book_id,decoded)
         )",
    )?;
    c.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS idx_contacts_pending_members ON contacts(account_id)
         WHERE {HAS_PENDING_MEMBERS}"
    ))?;
    let projection_done = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM dav_contact_jmap_only WHERE change_id=0)",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    repair_contact_metadata(c, projection_done)?;
    if projection_done {
        return Ok(());
    }
    let mut last = 0;
    let mut query = c.prepare("SELECT rowid,id,account_id,uid,full_name,email,company,data FROM contacts WHERE rowid>?1 ORDER BY rowid LIMIT 256")?;
    loop {
        let rows = query
            .query_map([last], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i32>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, String>(7)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            break;
        }
        for (rowid, id, account, uid, name, email, company, raw_data) in rows {
            last = rowid;
            let Some(card_id) = migration_card_id(rowid, &id) else {
                continue;
            };
            let Ok(mut data) = serde_json::from_str::<serde_json::Value>(&raw_data) else {
                continue;
            };
            if !data.is_object() || davproto::validate_raw_keys(&data).is_err() {
                continue;
            }
            let meta = (name.as_deref(), email.as_deref(), company.as_deref());
            if vcard::raw_vcard(&data)?.is_some()
                && uid.contains('%')
                && uid
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@%".contains(&b))
                && let Some(decoded) = vcard::decode_uri_component(&uid)
                && decoded != uid
            {
                c.execute(
                    "INSERT OR IGNORE INTO dav_contact_legacy_hrefs(account_id,book_id,uid,decoded)
                     SELECT account_id,addressbook_id,uid,?2 FROM contacts WHERE rowid=?1",
                    params![rowid, decoded],
                )?;
            }
            let old = vcard::legacy_contact_to_vcf(&uid, meta.0, meta.1, meta.2, &data)?;
            let mut enriched = data.clone();
            if vcard::raw_vcard(&data)?.is_some()
                && let Ok(mut parsed) = vcard::parse_vcf(&old)
            {
                resolve_dav_members(c, account, &mut parsed.data)?;
                for (key, value) in parsed.data.as_object().unwrap() {
                    enriched
                        .as_object_mut()
                        .unwrap()
                        .entry(key)
                        .or_insert_with(|| value.clone());
                }
                // Leave the verbatim storage spelling as it was during migration.
                if data.get(vcard::RAW_VCARD_KEY).is_none() {
                    enriched
                        .as_object_mut()
                        .unwrap()
                        .remove(vcard::RAW_VCARD_KEY);
                }
            }
            let rendered = vcard::contact_to_vcf(&uid, meta.0, meta.1, meta.2, &enriched)?;
            if vcard::convert_version(&rendered, vcard::Version::V3).as_ref() == old {
                let previous = etag::legacy_for_contact(&uid, meta.0, meta.1, meta.2, &data);
                enriched[etag::PREVIOUS_CONTACT_ETAG] = serde_json::json!({"tag":previous,"fingerprint":etag::strong(rendered.as_bytes())});
                if data != enriched {
                    data[etag::PREVIOUS_CONTACT_ETAG] =
                        enriched[etag::PREVIOUS_CONTACT_ETAG].clone();
                    if data != enriched {
                        record_card_change(c, account, card_id, "updated", false)?;
                    }
                }
            } else {
                record_card_change(c, account, card_id, "updated", true)?;
            }
            c.execute(
                "UPDATE contacts SET data=?2 WHERE id=?1",
                params![id, enriched.to_string()],
            )?;
        }
    }
    c.execute("INSERT INTO dav_contact_jmap_only(change_id) VALUES(0)", [])?;
    Ok(())
}

fn migration_card_id(rowid: i64, id: &str) -> Option<Uuid> {
    match id.parse() {
        Ok(id) => Some(id),
        Err(_) => {
            tracing::warn!(rowid, "Skipping contact with invalid ID during migration");
            None
        }
    }
}

fn repair_contact_metadata(c: &Connection, projection_done: bool) -> Result<()> {
    // Before row 0, clients could have supplied a correctly shaped tag.
    if projection_done
        && c.query_row(
            "SELECT EXISTS(SELECT 1 FROM dav_contact_jmap_only WHERE change_id=?1)",
            [CONTACT_METADATA_REPAIRED],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(());
    }
    let mut last = None;
    let mut query = c.prepare(
        "SELECT rowid,id,account_id,uid,full_name,email,company,data FROM contacts
         WHERE rowid >= COALESCE(?1+1, -9223372036854775808)
         ORDER BY rowid LIMIT 256",
    )?;
    loop {
        let rows = query
            .query_map([last], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i32>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            break;
        }
        for (rowid, id, account, uid, name, email, company, raw) in rows {
            last = Some(rowid);
            let Some(card_id) = migration_card_id(rowid, &id) else {
                continue;
            };
            let Ok(mut data) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Some(card) = data.as_object_mut() else {
                continue;
            };
            if !INTERNAL_CARD_KEYS.iter().any(|key| card.contains_key(*key)) {
                continue;
            }
            let before = card.clone();
            clean_contact_metadata(card, projection_done);
            if *card != before {
                let render = |data: &Value| {
                    davproto::vcard::contact_to_vcf(
                        &uid,
                        name.as_deref(),
                        email.as_deref(),
                        company.as_deref(),
                        data,
                    )
                };
                if render(&Value::Object(before)).ok() != render(&data).ok() {
                    record_card_change(c, account, card_id, "updated", true)?;
                }
                c.execute(
                    "UPDATE contacts SET data=?2 WHERE id=?1",
                    params![id, data.to_string()],
                )?;
            }
        }
    }
    c.execute(
        "INSERT OR IGNORE INTO dav_contact_jmap_only(change_id) VALUES(?1)",
        [CONTACT_METADATA_REPAIRED],
    )?;
    Ok(())
}

/// Fill the JSContact projection of pre-existing DAV and imported cards.
/// Each batch commits its data and JMAP history together. Restarting can
/// rescan earlier batches because a recovered projection needs no further write.
pub(super) fn recover_legacy_cards(c: &mut Connection) -> Result<()> {
    use davproto::vcard;
    if c.query_row(
        "SELECT EXISTS(SELECT 1 FROM dav_contact_jmap_only WHERE change_id=?1)",
        [LEGACY_CARD_PROJECTION],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(());
    }

    let mut last = None;
    loop {
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let rows = {
            let mut query = tx.prepare(
                "SELECT rowid,id,account_id,full_name,email,company,data FROM contacts
                 WHERE rowid >= COALESCE(?1+1, -9223372036854775808) ORDER BY rowid LIMIT 256",
            )?;
            query
                .query_map([last], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i32>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, String>(6)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if rows.is_empty() {
            tx.execute(
                "INSERT OR IGNORE INTO dav_contact_jmap_only(change_id) VALUES(?1)",
                [LEGACY_CARD_PROJECTION],
            )?;
            tx.commit()?;
            return Ok(());
        }
        for (rowid, id, account, name, email, company, stored) in rows {
            last = Some(rowid);
            let Some(card_id) = migration_card_id(rowid, &id) else {
                continue;
            };
            let Ok(before) = serde_json::from_str::<Value>(&stored) else {
                continue;
            };
            if !before.is_object() || davproto::validate_raw_keys(&before).is_err() {
                continue;
            }
            let mut recovered = before.clone();
            if let Some(raw) = vcard::raw_vcard(&before)? {
                let mut parsed = vcard::inspect_vcf(raw).data;
                vcard::recover_legacy_properties(&mut recovered, &parsed);
                if recovered["kind"] == "group"
                    && recovered["members"].is_null()
                    && parsed["kind"] == "group"
                {
                    resolve_dav_members(&tx, account, &mut parsed)?;
                    recovered["members"] = parsed["members"].clone();
                    if let Some(pending) = parsed.get(PENDING_MEMBERS) {
                        recovered[PENDING_MEMBERS] = pending.clone();
                    }
                }
            } else {
                recover_from_columns(
                    &mut recovered,
                    name.as_deref(),
                    email.as_deref(),
                    company.as_deref(),
                );
            }
            if before != recovered {
                tx.execute(
                    "UPDATE contacts SET data=?2 WHERE id=?1",
                    params![id, recovered.to_string()],
                )?;
                record_card_change(&tx, account, card_id, "updated", false)?;
            }
        }
        tx.commit()?;
    }
}

fn recover_from_columns(
    data: &mut Value,
    name: Option<&str>,
    email: Option<&str>,
    company: Option<&str>,
) {
    if let Some(name) = name
        && data["name"]["full"].is_null()
    {
        if data["name"].is_null() {
            data["name"] = json!({"full":name});
        } else if let Some(name_data) = data["name"].as_object_mut() {
            name_data.insert("full".into(), name.into());
        }
    }
    for (map, field, column) in [
        ("emails", "address", email),
        ("organizations", "name", company),
    ] {
        if let Some(value) = column
            && data[map].is_null()
        {
            data[map] = json!({"default":{field:value}});
            if !data[davproto::vcard::COLUMN_ORDER_KEY].is_object() {
                data[davproto::vcard::COLUMN_ORDER_KEY] = json!({});
            }
            data[davproto::vcard::COLUMN_ORDER_KEY][map] = true.into();
        }
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn metadata_repair_keeps_valid_rows_and_only_runs_once() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(
            "CREATE TABLE contacts(id TEXT, account_id INTEGER, uid TEXT, full_name TEXT,
                                   email TEXT, company TEXT, data TEXT);
             CREATE TABLE changelog(id INTEGER PRIMARY KEY, account_id INTEGER, object_type TEXT,
                                    object_id TEXT, change_type TEXT);
             CREATE TABLE dav_contact_jmap_only(change_id INTEGER PRIMARY KEY);",
        )?;
        let raw = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Example\r\nEND:VCARD\r\n";
        let broken = json!({
            "mix:rawVCard":{}, "cosmix:rawVCard":false, "mixos:rawVCard":raw,
            "mix:davColumnOrder":"old", "mix:davPendingMembers":{"urn:uuid:a":"a","bad":0},
            "mix:davPreviousETag":{"tag":"old", "fingerprint":"old"}
        });
        let id = Uuid::new_v4().to_string();
        c.execute(
            "INSERT INTO contacts(id,account_id,uid,data) VALUES(?1,1,'a',?2)",
            params![id, broken.to_string()],
        )?;
        c.execute(
            "INSERT INTO contacts(id,account_id,uid,data) VALUES(?1,1,'b',?2)",
            params![
                Uuid::new_v4().to_string(),
                json!({"mix:davPendingMembers":"old"}).to_string()
            ],
        )?;
        let changes = || c.query_row("SELECT count(*) FROM changelog", [], |r| r.get::<_, i64>(0));
        repair_contact_metadata(&c, true)?;
        let saved = || {
            c.query_row("SELECT data FROM contacts WHERE uid='a'", [], |r| {
                r.get::<_, String>(0)
            })
        };
        assert_eq!(
            serde_json::from_str::<Value>(&saved()?)?,
            json!({"mixos:rawVCard":raw,"mix:davPendingMembers":{"urn:uuid:a":"a"}})
        );
        assert_eq!(changes()?, 1);
        c.execute(
            "UPDATE contacts SET data=?1 WHERE uid='a'",
            [broken.to_string()],
        )?;
        repair_contact_metadata(&c, true)?;
        assert_eq!(saved()?, broken.to_string());
        assert_eq!(changes()?, 1);
        Ok(())
    }

    #[test]
    fn metadata_repair_keeps_oddly_written_cards() {
        for raw in [
            "\u{feff}BEGIN:VCARD \r\nVERSION:3.0\r\nFN:Example\r\nEND:VCARD \r\n \r\n",
            "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Example\r\nEND:VC\r\n ARD\r\n",
        ] {
            for key in ["mix:rawVCard", "mixos:rawVCard"] {
                let card = json!({ key: raw });
                for projection_done in [false, true] {
                    let mut cleaned = card.as_object().unwrap().clone();
                    clean_contact_metadata(&mut cleaned, projection_done);
                    assert_eq!(Value::Object(cleaned), card);
                }
            }
        }
    }

    #[test]
    fn column_recovery_replaces_non_object_metadata() {
        for value in [json!(3), json!("old"), json!([]), json!(false), Value::Null] {
            let mut data = json!({ "mix:davColumnOrder": value });
            recover_from_columns(&mut data, None, Some("old@example.com"), Some("Example"));
            assert_eq!(
                data["mix:davColumnOrder"],
                json!({"emails":true,"organizations":true})
            );
            assert_eq!(data["emails"]["default"]["address"], "old@example.com");
        }
    }

    #[test]
    fn recovers_remaining_batches_after_interruption() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        c.execute_batch(
            "CREATE TABLE contacts(id TEXT, account_id INTEGER, full_name TEXT, email TEXT, company TEXT, data TEXT);
             CREATE TABLE changelog(id INTEGER PRIMARY KEY, account_id INTEGER, object_type TEXT, object_id TEXT, change_type TEXT);
             CREATE TABLE dav_contact_jmap_only(change_id INTEGER PRIMARY KEY);
             INSERT INTO contacts(rowid,id,account_id,email,data) VALUES
                 (1,'00000000-0000-0000-0000-000000000001',1,'first@example.com','{}');
             WITH RECURSIVE seq(n) AS (VALUES(2) UNION ALL SELECT n+1 FROM seq WHERE n<256)
             INSERT INTO contacts(rowid,id,account_id,data) SELECT n, 'empty-'||n, 1, '{}' FROM seq;
             INSERT INTO contacts(rowid,id,account_id,email,data) VALUES
                 (257,'00000000-0000-0000-0000-000000000101',1,'last@example.com','{}');
             CREATE TRIGGER stop_recovery BEFORE UPDATE ON contacts WHEN old.rowid=257
             BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )?;
        assert!(recover_legacy_cards(&mut c).is_err());
        let count_changes = |c: &Connection| {
            c.query_row("SELECT COUNT(*) FROM changelog", [], |r| r.get::<_, i64>(0))
        };
        assert_eq!(count_changes(&c)?, 1);
        c.execute("DROP TRIGGER stop_recovery", [])?;
        recover_legacy_cards(&mut c)?;
        recover_legacy_cards(&mut c)?;
        assert_eq!(count_changes(&c)?, 2);
        Ok(())
    }
}

pub(crate) fn record_card_change(
    c: &Connection,
    account: i32,
    id: Uuid,
    kind: &str,
    dav_visible: bool,
) -> Result<i64> {
    let change_id = crate::db::changelog::record_tx(c, account, "ContactCard", id, kind)?;
    if !dav_visible {
        c.execute(
            "INSERT INTO dav_contact_jmap_only(change_id) VALUES(?1)",
            [change_id],
        )?;
    }
    Ok(change_id)
}

pub(crate) async fn dav_state(conn: &Arc<Mutex<Connection>>, account: i32) -> Result<String> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|error| anyhow::anyhow!("{error}"))?;
        let state: i64 = conn.query_row(
            "SELECT COALESCE(MAX(id),0) FROM changelog WHERE account_id=?1 AND object_type='ContactCard'
             AND NOT EXISTS(SELECT 1 FROM dav_contact_jmap_only WHERE change_id=changelog.id)",
            [account], |r| r.get(0),
        )?;
        Ok(state.to_string())
    }).await?
}

fn resolve_dav_members(c: &Connection, account: i32, data: &mut serde_json::Value) -> Result<()> {
    let Some(members) = data
        .get_mut("members")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Ok(());
    };
    let wrapped: std::collections::HashMap<_, _> = members
        .keys()
        .filter_map(|uri| davproto::vcard::local_member_uid(uri).map(|local| (uri.clone(), local)))
        .collect();
    if wrapped.is_empty() {
        return Ok(());
    }
    let candidates: HashSet<_> = wrapped
        .iter()
        .flat_map(|(uri, local)| [uri, local])
        .collect();
    let mut query = c.prepare_cached(
        "SELECT uid FROM contacts WHERE account_id=?1 AND uid IN (SELECT value FROM json_each(?2))",
    )?;
    let found = query
        .query_map(
            params![account, serde_json::to_string(&candidates)?],
            |row| row.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let mut pending = serde_json::Map::new();
    for (uri, value) in std::mem::take(members) {
        if let Some(local) = wrapped.get(&uri) {
            if found.contains(local) {
                members.insert(local.clone(), value);
                continue;
            }
            pending.insert(uri.clone(), local.clone().into());
        }
        members.insert(uri, value);
    }
    if !pending.is_empty() {
        data[PENDING_MEMBERS] = pending.into();
    }
    Ok(())
}

/// Resolve references saved before their contacts. Keep the wire `MEMBER`
/// intact and persist the resolved key so it survives subsequent deletions.
pub(crate) fn resolve_arriving_member(c: &Connection, account: i32, uid: &str) -> Result<()> {
    let path = format!("$.{PENDING_MEMBERS}");
    // The partial index contains only cards with pending-member maps.
    let mut query = c.prepare_cached(&format!(
        "SELECT id, data FROM contacts INDEXED BY idx_contacts_pending_members
         WHERE account_id=?1 AND {HAS_PENDING_MEMBERS}
         AND EXISTS(SELECT 1 FROM json_each(data,?2) WHERE value=?3)"
    ))?;
    let mut rows = query.query(params![account, path, uid])?;
    let mut updates = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let raw: String = row.get(1)?;
        let mut data: serde_json::Value = serde_json::from_str(&raw)?;
        let Some(Value::Object(mut pending)) = data
            .as_object_mut()
            .and_then(|card| card.remove(PENDING_MEMBERS))
        else {
            continue;
        };
        if let Some(members) = data.get_mut("members").and_then(Value::as_object_mut) {
            pending.retain(|uri, local| {
                if *local == uid {
                    if let Some(value) = members.remove(uri) {
                        members.insert(uid.into(), value);
                    }
                    false
                } else {
                    true
                }
            });
        }
        if !pending.is_empty() {
            data[PENDING_MEMBERS] = serde_json::json!(pending);
        }
        updates.push((id, data.to_string()));
    }
    for (id, data) in updates {
        c.execute("UPDATE contacts SET data=?2 WHERE id=?1", params![id, data])?;
        record_card_change(c, account, id.parse()?, "updated", false)?;
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct AddressBook {
    pub id: String,
    #[serde(skip)]
    #[allow(dead_code)]
    pub account_id: i32,
    pub name: String,
    pub description: Option<String>,
    #[serde(rename = "sortOrder")]
    pub sort_order: i32,
}

#[derive(Debug, Serialize)]
pub struct Contact {
    pub id: String,
    #[serde(rename = "addressBookId")]
    pub addressbook_id: String,
    #[serde(skip)]
    #[allow(dead_code)]
    pub account_id: i32,
    pub uid: String,
    /// Full JSContact Card object
    pub data: serde_json::Value,
    #[serde(rename = "fullName")]
    pub full_name: Option<String>,
    pub email: Option<String>,
    pub company: Option<String>,
    /// Primary phone, derived from `data` (JSContact phones / vCard TEL) —
    /// not a stored column; computed in `row_to_contact`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(rename = "updated")]
    pub updated_at: Option<String>,
}

fn row_to_book(row: &rusqlite::Row<'_>) -> rusqlite::Result<AddressBook> {
    Ok(AddressBook {
        id: row.get(0)?,
        account_id: row.get(1)?,
        name: row.get(2)?,
        description: row.get(3)?,
        sort_order: row.get(4)?,
    })
}

fn row_to_contact(row: &rusqlite::Row<'_>) -> rusqlite::Result<Contact> {
    let data_json: String = row.get(4)?;
    let data: serde_json::Value = serde_json::from_str(&data_json).unwrap_or(serde_json::json!({}));
    let phone = davproto::vcard::primary_phone(&data).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, error.into())
    })?;

    Ok(Contact {
        id: row.get(0)?,
        addressbook_id: row.get(1)?,
        account_id: row.get(2)?,
        uid: row.get(3)?,
        data,
        full_name: row.get(5)?,
        email: row.get(6)?,
        company: row.get(7)?,
        phone,
        updated_at: row.get(8)?,
    })
}

// -- AddressBook CRUD --

pub async fn get_all_books(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
) -> Result<Vec<AddressBook>> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare(
            "SELECT id, account_id, name, description, sort_order \
             FROM addressbooks WHERE account_id = ?1 ORDER BY sort_order, name",
        )?;
        let rows = stmt.query_map(params![account_id], row_to_book)?;
        let mut books = Vec::new();
        for row in rows {
            books.push(row?);
        }
        Ok(books)
    })
    .await?
}

pub async fn get_books_by_ids(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    ids: &[Uuid],
) -> Result<Vec<AddressBook>> {
    let conn = conn.clone();
    let ids: Vec<String> = ids.iter().map(|u| u.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders: Vec<String> = ids
            .iter()
            .enumerate()
            .map(|(i, _)| format!("?{}", i + 2))
            .collect();
        let sql = format!(
            "SELECT id, account_id, name, description, sort_order \
             FROM addressbooks WHERE account_id = ?1 AND id IN ({})",
            placeholders.join(", ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        param_values.push(Box::new(account_id));
        for id in &ids {
            param_values.push(Box::new(id.clone()));
        }
        let refs: Vec<&dyn rusqlite::types::ToSql> =
            param_values.iter().map(|b| b.as_ref()).collect();
        let rows = stmt.query_map(refs.as_slice(), row_to_book)?;
        let mut books = Vec::new();
        for row in rows {
            books.push(row?);
        }
        Ok(books)
    })
    .await?
}

pub async fn create_book(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    name: &str,
    description: Option<&str>,
) -> Result<Uuid> {
    let conn = conn.clone();
    let name = name.to_string();
    let description = description.map(|s| s.to_string());
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let id = Uuid::new_v4();
        let id_str = id.to_string();
        conn.execute(
            "INSERT INTO addressbooks (id, account_id, name, description, is_default)
             VALUES (?1, ?2, ?3, ?4, NOT EXISTS(
                 SELECT 1 FROM addressbooks WHERE account_id = ?2 AND is_default = 1
             ))",
            params![id_str, account_id, name, description],
        )?;
        Ok(id)
    })
    .await?
}

pub async fn update_book(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    id: Uuid,
    name: Option<&str>,
    description: Option<&str>,
) -> Result<bool> {
    let conn = conn.clone();
    let id_str = id.to_string();
    let name = name.map(|s| s.to_string());
    let description = description.map(|s| s.to_string());
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        if name.is_none() && description.is_none() {
            return Ok(true);
        }
        let changes = if let Some(n) = &name {
            if let Some(d) = &description {
                conn.execute(
                    "UPDATE addressbooks SET name = ?3, description = ?4 WHERE account_id = ?1 AND id = ?2",
                    params![account_id, id_str, n, d],
                )?
            } else {
                conn.execute(
                    "UPDATE addressbooks SET name = ?3 WHERE account_id = ?1 AND id = ?2",
                    params![account_id, id_str, n],
                )?
            }
        } else {
            conn.execute(
                "UPDATE addressbooks SET description = ?3 WHERE account_id = ?1 AND id = ?2",
                params![account_id, id_str, description],
            )?
        };
        Ok(changes > 0)
    }).await?
}

pub async fn delete_book(conn: &Arc<Mutex<Connection>>, account_id: i32, id: Uuid) -> Result<bool> {
    let conn = conn.clone();
    let id_str = id.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let changes = conn.execute(
            "DELETE FROM addressbooks WHERE account_id = ?1 AND id = ?2",
            params![account_id, id_str],
        )?;
        Ok(changes > 0)
    })
    .await?
}

pub async fn query_book_ids(conn: &Arc<Mutex<Connection>>, account_id: i32) -> Result<Vec<Uuid>> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare(
            "SELECT id FROM addressbooks WHERE account_id = ?1 ORDER BY sort_order, name",
        )?;
        let rows = stmt.query_map(params![account_id], |row| {
            let id_str: String = row.get(0)?;
            Ok(id_str)
        })?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row?.parse::<Uuid>()?);
        }
        Ok(ids)
    })
    .await?
}

// -- Contact CRUD --

pub async fn get_contacts_by_ids(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    ids: &[Uuid],
) -> Result<Vec<Contact>> {
    let conn = conn.clone();
    let ids: Vec<String> = ids.iter().map(|u| u.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders: Vec<String> = ids.iter().enumerate().map(|(i, _)| format!("?{}", i + 2)).collect();
        let sql = format!(
            "SELECT id, addressbook_id, account_id, uid, data, full_name, email, company, updated_at \
             FROM contacts WHERE account_id = ?1 AND id IN ({})",
            placeholders.join(", ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        param_values.push(Box::new(account_id));
        for id in &ids {
            param_values.push(Box::new(id.clone()));
        }
        let refs: Vec<&dyn rusqlite::types::ToSql> = param_values.iter().map(|b| b.as_ref()).collect();
        let rows = stmt.query_map(refs.as_slice(), row_to_contact)?;
        let mut contacts = Vec::new();
        for row in rows {
            contacts.push(row?);
        }
        Ok(contacts)
    }).await?
}

pub async fn get_all_contacts(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    limit: i64,
) -> Result<Vec<Contact>> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare(
            "SELECT id, addressbook_id, account_id, uid, data, full_name, email, company, updated_at \
             FROM contacts WHERE account_id = ?1 ORDER BY full_name LIMIT ?2"
        )?;
        let rows = stmt.query_map(params![account_id, limit], row_to_contact)?;
        let mut contacts = Vec::new();
        for row in rows {
            contacts.push(row?);
        }
        Ok(contacts)
    }).await?
}

/// Fetch one contact by its DAV identity `(account, addressbook, uid)`.
/// The `UNIQUE(addressbook_id, uid)` constraint guarantees at most one row.
pub async fn get_contact_by_uid(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    addressbook_id: Uuid,
    uid: &str,
) -> Result<Option<Contact>> {
    let conn = conn.clone();
    let addressbook_id = addressbook_id.to_string();
    let uid = uid.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT id, addressbook_id, account_id, uid, data, full_name, email, company, updated_at
             FROM contacts WHERE {DAV_CONTACT_UID_MATCH}"
        ))?;
        let mut rows = stmt.query_map(params![account_id, addressbook_id, uid], row_to_contact)?;
        match rows.next() {
            Some(r) => Ok(Some(r?)),
            None => Ok(None),
        }
    })
    .await?
}

// Prefer the decoded UID on a collision. The saved href stays usable when
// the decoded form does not name a different live card in this collection.
const DAV_CONTACT_UID_MATCH: &str =
    "account_id=?1 AND addressbook_id=?2
     AND uid IN (?3, (SELECT uid FROM dav_contact_legacy_hrefs WHERE account_id=?1 AND book_id=?2 AND decoded=?3))
     ORDER BY (uid=?3) DESC LIMIT 1";

pub(crate) async fn legacy_dav_uids(
    conn: &Arc<Mutex<Connection>>,
    account: i32,
    book: &str,
) -> Result<HashSet<String>> {
    let conn = conn.clone();
    let book = book.to_owned();
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut query = conn.prepare_cached(
            "SELECT alias.uid FROM dav_contact_legacy_hrefs alias WHERE alias.account_id=?1 AND alias.book_id=?2
             AND NOT EXISTS(SELECT 1 FROM contacts c WHERE c.account_id=?1 AND c.addressbook_id=?2 AND c.uid=alias.decoded)",
        )?;
        Ok(query.query_map(params![account, book], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?)
    }).await?
}

/// All contacts in one addressbook (DAV listing + addressbook-query),
/// bounded by `limit` (a DoS backstop — the caller logs if it's hit).
pub async fn list_contacts_in_book(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    addressbook_id: Uuid,
    limit: i64,
) -> Result<Vec<Contact>> {
    let conn = conn.clone();
    let addressbook_id = addressbook_id.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare(
            "SELECT id, addressbook_id, account_id, uid, data, full_name, email, company, updated_at \
             FROM contacts WHERE account_id = ?1 AND addressbook_id = ?2 ORDER BY full_name LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![account_id, addressbook_id, limit], row_to_contact)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    })
    .await?
}

/// `sort_col` MUST be a caller-whitelisted column literal (`full_name` / `email`
/// / `company`) — it is interpolated into the SQL, so it must never carry client
/// input directly. `sort_asc` picks the direction; a stable `id` tiebreaker
/// keeps pagination deterministic when the sort key ties (e.g. many blank names).
// A flat query-parameter list; bundling into a struct buys nothing for
// the single jmap call site.
#[allow(clippy::too_many_arguments)]
pub async fn query_contact_ids(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    addressbook_id: Option<Uuid>,
    text: Option<&str>,
    sort_col: &str,
    sort_asc: bool,
    position: i64,
    limit: i64,
) -> Result<(Vec<Uuid>, i64)> {
    let conn = conn.clone();
    let addressbook_id = addressbook_id.map(|u| u.to_string());
    let text = text.map(|s| format!("%{s}%"));
    let order_col = sort_col.to_string();
    let dir = if sort_asc { "ASC" } else { "DESC" };
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;

        let mut where_parts = vec!["account_id = ?1".to_string()];
        let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        param_values.push(Box::new(account_id));

        if let Some(ref ab_id) = addressbook_id {
            where_parts.push(format!("addressbook_id = ?{}", param_values.len() + 1));
            param_values.push(Box::new(ab_id.clone()));
        }
        if let Some(ref t) = text {
            let idx = param_values.len() + 1;
            where_parts.push(format!(
                "(full_name LIKE ?{idx} OR email LIKE ?{idx} OR company LIKE ?{idx})"
            ));
            param_values.push(Box::new(t.clone()));
        }

        let where_clause = where_parts.join(" AND ");

        // Count query first
        let count_sql = format!("SELECT COUNT(*) FROM contacts WHERE {where_clause}");
        let count_refs: Vec<&dyn rusqlite::types::ToSql> = param_values
            .iter()
            .map(|b| &**b as &dyn rusqlite::types::ToSql)
            .collect();
        let total: i64 = conn.query_row(&count_sql, count_refs.as_slice(), |row| row.get(0))?;

        // Select query with sort + limit/offset. `order_col`/`dir` are
        // whitelisted literals (set by the caller, not client input); the page
        // bounds are bound parameters. SQLite requires LIMIT before OFFSET.
        let limit_idx = param_values.len() + 1;
        let offset_idx = param_values.len() + 2;
        let select_sql = format!(
            "SELECT id FROM contacts WHERE {where_clause} \
             ORDER BY {order_col} {dir}, id ASC LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );
        param_values.push(Box::new(limit));
        param_values.push(Box::new(position));
        let select_refs: Vec<&dyn rusqlite::types::ToSql> = param_values
            .iter()
            .map(|b| &**b as &dyn rusqlite::types::ToSql)
            .collect();

        let mut stmt = conn.prepare(&select_sql)?;
        let rows = stmt.query_map(select_refs.as_slice(), |row| {
            let id_str: String = row.get(0)?;
            Ok(id_str)
        })?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row?.parse::<Uuid>()?);
        }

        Ok((ids, total))
    })
    .await?
}

/// Atomically (under one DB lock) verify the addressbook, evaluate the DAV
/// precondition, and insert-or-update a contact by DAV identity. Closes
/// the read-check-write TOCTOU window for conditional PUTs.
pub async fn conditional_upsert_contact_by_uid(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    addressbook_id: Uuid,
    uid: &str,
    data: &serde_json::Value,
    meta: ContactMetadata<'_>,
    precond: &crate::db::DavPrecondition,
) -> Result<crate::db::UpsertOutcome> {
    use crate::db::UpsertOutcome;
    let ContactMetadata {
        full_name,
        email,
        company,
    } = meta;
    let conn = conn.clone();
    let ab = addressbook_id.to_string();
    let uid = uid.to_string();
    davproto::validate_raw_keys(data)?;
    let mut data = data.clone();
    let full_name = full_name.map(|s| s.to_string());
    let email = email.map(|s| s.to_string());
    let company = company.map(|s| s.to_string());
    let now = datetime::Utc::now().to_rfc3339();
    let precond = precond.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;

        let owns = conn
            .prepare("SELECT 1 FROM addressbooks WHERE id = ?1 AND account_id = ?2")?
            .query_map(params![ab, account_id], |_| Ok(()))?
            .next()
            .is_some();
        if !owns {
            return Ok(UpsertOutcome::CollectionMissing);
        }

        let existing = read_contact_etag_row(&conn, account_id, &ab, &uid)?;
        let current_etag = existing.as_ref().map(|(_, _, tag)| tag.as_str());
        if !precond.allows(current_etag, existing.is_some()) {
            return Ok(UpsertOutcome::PreconditionFailed);
        }
        let exact_match = matches!(&precond.if_match, Some(crate::db::IfClause::Tags(tags))
            if current_etag.is_some_and(|tag| tags.iter().any(|candidate| candidate == tag)));
        if existing.is_none() {
            let elsewhere: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM contacts WHERE account_id=?1 AND uid=?2)",
                params![account_id, uid],
                |r| r.get(0),
            )?;
            if elsewhere {
                return Ok(UpsertOutcome::ContactUidConflict);
            }
        }

        if serialise_card(&data).is_err() {
            return Ok(UpsertOutcome::PayloadTooLarge);
        }
        let tx = conn.unchecked_transaction()?;
        resolve_dav_members(&tx, account_id, &mut data)?;
        let outcome = match existing {
            Some((id_str, uid, _)) => {
                let id = id_str.parse::<Uuid>()?;
                let (old, old_name, old_email, old_company): (String, Option<String>, Option<String>, Option<String>) = tx
                    .query_row(
                        "SELECT data,full_name,email,company FROM contacts WHERE id=?1 AND account_id=?2",
                        params![id_str, account_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )?;
                let prior = serde_json::from_str::<Value>(&old).ok().filter(Value::is_object);
                let mut stored = prior.clone().unwrap_or_else(|| json!({}));
                let previous = davproto::vcard::contact_to_vcf(
                    &uid, old_name.as_deref(), old_email.as_deref(), old_company.as_deref(), &stored,
                )?;
                use davproto::vcard::{self, Version};
                let incoming = vcard::raw_vcard(&data)?.unwrap_or_default().to_owned();
                let version = Version::of(&incoming).unwrap_or_default();
                let previous_view = vcard::convert_version(&previous, version);
                if prior.is_some() && incoming == previous_view {
                    return Ok(UpsertOutcome::Unchanged);
                }
                if let Some(Value::Object(mut pending)) = data.as_object_mut().and_then(|card| card.remove(PENDING_MEMBERS)) {
                    pending.retain(|uri, local| {
                        if let Some(local) = local.as_str()
                            && stored["members"][local] == true
                            && let Some(members) = data.get_mut("members").and_then(Value::as_object_mut)
                        {
                            if let Some(value) = members.remove(uri) { members.insert(local.into(), value); }
                            false
                        } else { true }
                    });
                    if !pending.is_empty() {
                        data[PENDING_MEMBERS] = pending.into();
                    }
                }
                // A first blind replacement of a generated card, or a PUT of
                // a downgraded view, may omit properties the client never used.
                let converted = previous_view.as_ref() != previous;
                let complete = data["uid"].is_string()
                    && (exact_match || (!converted && vcard::raw_vcard(&stored)?.is_some()));
                if let Some(prior) = prior {
                    vcard::merge_dav_edit(&mut stored, &previous_view, &data, complete)?;
                    if !complete || converted {
                        stored.as_object_mut().unwrap().remove(vcard::RAW_VCARD_KEY);
                        stored.as_object_mut().unwrap().remove(vcard::LEGACY_VCARD_KEY);
                        stored[vcard::RAW_VCARD_KEY] = vcard::patch_dav_card(&previous, &prior, &stored, &incoming, complete)?.into();
                    }
                } else {
                    stored = data.clone();
                }
                if let Some(pending) = data.get(PENDING_MEMBERS) {
                    stored[PENDING_MEMBERS] = pending.clone();
                } else {
                    stored.as_object_mut().unwrap().remove(PENDING_MEMBERS);
                }
                let rendered = vcard::contact_to_vcf(&uid, full_name.as_deref(), email.as_deref(), company.as_deref(), &stored)?;
                if rendered != previous {
                    stored.as_object_mut().unwrap().remove(davproto::etag::PREVIOUS_CONTACT_ETAG);
                }
                let Ok(stored) = serialise_card(&stored) else {
                    return Ok(UpsertOutcome::PayloadTooLarge);
                };
                tx.execute(
                    "UPDATE contacts SET data = ?4, full_name = ?5, email = ?6, company = ?7, \
                     updated_at = ?8 WHERE account_id = ?1 AND addressbook_id = ?2 AND uid = ?3",
                    params![account_id, ab, uid, stored, full_name, email, company, now],
                )?;
                if old == stored { return Ok(UpsertOutcome::Unchanged); }
                record_card_change(&tx, account_id, id, "updated", rendered != previous)?;
                UpsertOutcome::Updated(id)
            }
            None => {
                let Ok(stored) = serialise_card(&data) else {
                    return Ok(UpsertOutcome::PayloadTooLarge);
                };
                let id = Uuid::new_v4();
                tx.execute(
                    "INSERT INTO contacts \
                     (id, account_id, addressbook_id, uid, data, full_name, email, company) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        id.to_string(),
                        account_id,
                        ab,
                        uid,
                        stored,
                        full_name,
                        email,
                        company
                    ],
                )?;
                crate::db::changelog::record_tx(&tx, account_id, "ContactCard", id, "created")?;
                resolve_arriving_member(&tx, account_id, &uid)?;
                UpsertOutcome::Created(id)
            }
        };
        tx.commit()?;
        Ok(outcome)
    })
    .await?
}

/// Record the DAV hrefs lost during a ContactCard update. Use the same
/// transaction as the membership update and its changelog row.
pub fn record_book_departures(
    conn: &Connection,
    change_id: i64,
    uid: &str,
    before: &serde_json::Map<String, serde_json::Value>,
    after: &serde_json::Map<String, serde_json::Value>,
) -> rusqlite::Result<()> {
    for (book, member) in before {
        if member == true && after.get(book).and_then(serde_json::Value::as_bool) != Some(true) {
            conn.execute(
                "INSERT INTO dav_contact_moves (change_id, collection_id, uid) VALUES (?1, ?2, ?3)",
                params![change_id, book, uid],
            )?;
        }
    }
    Ok(())
}

pub async fn moved_contact_uids(
    conn: &Arc<Mutex<Connection>>,
    account: i32,
    collection: &str,
    since: i64,
    until: i64,
) -> Result<Vec<String>> {
    let conn = conn.clone();
    let collection = collection.to_owned();
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|error| anyhow::anyhow!("{error}"))?;
        let mut query = conn.prepare(
            "SELECT DISTINCT moves.uid FROM changelog AS change
             JOIN dav_contact_moves AS moves ON moves.change_id = change.id
             WHERE change.account_id = ?1 AND change.object_type = 'ContactCard'
             AND moves.collection_id = ?2 AND change.id > ?3 AND change.id <= ?4",
        )?;
        Ok(query
            .query_map(params![account, collection, since, until], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .await?
}

/// Atomically evaluate the precondition and delete a contact by DAV
/// identity, returning the outcome (with the deleted id for the changelog).
pub async fn conditional_delete_contact_by_uid(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    addressbook_id: Uuid,
    uid: &str,
    precond: &crate::db::DavPrecondition,
) -> Result<crate::db::DeleteOutcome> {
    use crate::db::DeleteOutcome;
    let conn = conn.clone();
    let ab = addressbook_id.to_string();
    let uid = uid.to_string();
    let precond = precond.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let existing = read_contact_etag_row(&conn, account_id, &ab, &uid)?;
        let Some((id_str, uid, current_etag)) = existing else {
            // Absent: an If-Match guard still applies (RFC 7232 → 412, not
            // 404), so evaluate it against the empty state first.
            return Ok(if precond.allows(None, false) {
                DeleteOutcome::NotFound
            } else {
                DeleteOutcome::PreconditionFailed
            });
        };
        if !precond.allows(Some(&current_etag), true) {
            return Ok(DeleteOutcome::PreconditionFailed);
        }
        let id = id_str.parse::<Uuid>()?;
        // Delete + tombstone atomically (see the calendar twin).
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM contacts WHERE account_id = ?1 AND addressbook_id = ?2 AND uid = ?3",
            params![account_id, ab, uid],
        )?;
        crate::db::tombstone::insert(&tx, account_id, "ContactCard", id, &ab, &uid)?;
        crate::db::changelog::record_tx(&tx, account_id, "ContactCard", id, "destroyed")?;
        tx.commit()?;
        Ok(DeleteOutcome::Deleted(id))
    })
    .await?
}

/// Read `(id, strong_etag)` for one contact under the lock — same ETag
/// tuple GET hashes. `None` if absent.
fn read_contact_etag_row(
    conn: &Connection,
    account_id: i32,
    addressbook_id: &str,
    uid: &str,
) -> Result<Option<(String, String, String)>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id, full_name, email, company, data, uid FROM contacts WHERE {DAV_CONTACT_UID_MATCH}"
    ))?;
    let mut rows = stmt.query_map(params![account_id, addressbook_id, uid], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;
    match rows.next() {
        Some(row) => {
            let (id, full_name, email, company, data_json, uid) = row?;
            let data: serde_json::Value =
                serde_json::from_str(&data_json).unwrap_or(serde_json::json!({}));
            davproto::validate_raw_keys(&data)?;
            let etag = davproto::etag::for_contact(
                &uid,
                full_name.as_deref(),
                email.as_deref(),
                company.as_deref(),
                &data,
            );
            Ok(Some((id, uid, etag)))
        }
        None => Ok(None),
    }
}

/// Indexed contact metadata (extracted from JSContact payload).
pub struct ContactMetadata<'a> {
    pub full_name: Option<&'a str>,
    pub email: Option<&'a str>,
    pub company: Option<&'a str>,
}

pub async fn create_contact(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    addressbook_id: Uuid,
    uid: &str,
    data: &serde_json::Value,
    meta: ContactMetadata<'_>,
) -> Result<Option<Uuid>> {
    let ContactMetadata {
        full_name,
        email,
        company,
    } = meta;
    let conn = conn.clone();
    let ab_id_str = addressbook_id.to_string();
    let uid = uid.to_string();
    davproto::validate_raw_keys(data)?;
    let mut data = data.clone();
    if data.is_object() && davproto::vcard::raw_vcard(&data)?.is_none() {
        recover_from_columns(&mut data, full_name, email, company);
    }
    let data_json = serialise_card(&data)?;
    let full_name = full_name.map(|s| s.to_string());
    let email = email.map(|s| s.to_string());
    let company = company.map(|s| s.to_string());
    tokio::task::spawn_blocking(move || {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        // Verify the addressbook belongs to this account (the FK is not
        // account-scoped) — no cross-account contact attachment.
        let owns = conn
            .prepare("SELECT 1 FROM addressbooks WHERE id = ?1 AND account_id = ?2")?
            .query_map(params![ab_id_str, account_id], |_| Ok(()))?
            .next()
            .is_some();
        if !owns {
            return Err(anyhow::anyhow!(
                "addressbook {ab_id_str} does not belong to account {account_id}"
            ));
        }
        let id = Uuid::new_v4();
        let id_str = id.to_string();
        let duplicate: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM contacts WHERE account_id=?1 AND uid=?2)",
            params![account_id, uid], |r| r.get(0),
        )?;
        if duplicate { return Ok(None); }
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO contacts (id, account_id, addressbook_id, uid, data, full_name, email, company) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![id_str, account_id, ab_id_str, uid, data_json, full_name, email, company],
        )?;
        resolve_arriving_member(&tx, account_id, &uid)?;
        tx.commit()?;
        Ok(Some(id))
    }).await?
}

pub async fn update_contact(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    id: Uuid,
    data: &serde_json::Value,
    full_name: Option<&str>,
    email: Option<&str>,
    company: Option<&str>,
) -> Result<bool> {
    let conn = conn.clone();
    let id_str = id.to_string();
    davproto::validate_raw_keys(data)?;
    let data_json = serialise_card(data)?;
    let full_name = full_name.map(|s| s.to_string());
    let email = email.map(|s| s.to_string());
    let company = company.map(|s| s.to_string());
    let now = datetime::Utc::now().to_rfc3339();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let changes = conn.execute(
            "UPDATE contacts SET data = ?3, full_name = ?4, email = ?5, company = ?6, \
             updated_at = ?7 WHERE account_id = ?1 AND id = ?2",
            params![
                account_id, id_str, data_json, full_name, email, company, now
            ],
        )?;
        Ok(changes > 0)
    })
    .await?
}

pub async fn delete_contact(
    conn: &Arc<Mutex<Connection>>,
    account_id: i32,
    id: Uuid,
) -> Result<bool> {
    let conn = conn.clone();
    let id_str = id.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        // Capture (addressbook_id, uid) before deleting for the tombstone
        // (DAV sync needs it even for a JMAP-originated delete).
        let ids: Option<(String, String)> = {
            let mut stmt = conn.prepare(
                "SELECT addressbook_id, uid FROM contacts WHERE account_id = ?1 AND id = ?2",
            )?;
            let mut rows = stmt.query_map(params![account_id, id_str], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            match rows.next() {
                Some(r) => Some(r?),
                None => None,
            }
        };
        let tx = conn.unchecked_transaction()?;
        let changes = tx.execute(
            "DELETE FROM contacts WHERE account_id = ?1 AND id = ?2",
            params![account_id, id_str],
        )?;
        if changes > 0
            && let Some((addressbook_id, uid)) = ids
        {
            crate::db::tombstone::insert(
                &tx,
                account_id,
                "ContactCard",
                id,
                &addressbook_id,
                &uid,
            )?;
        }
        tx.commit()?;
        Ok(changes > 0)
    })
    .await?
}
