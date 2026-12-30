// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::{address_spellings, full_key, groups, member};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub(in crate::jmap) struct ChatScope {
    pub addresses: Vec<String>,
    pub peers: String,
    pub groups: String,
    pub group_text_hits: String,
}

pub(in crate::jmap) fn scope(
    conn: &Connection,
    account: i32,
    people: &[String],
    text: Option<&str>,
    chats: bool,
) -> Result<ChatScope> {
    let mut addresses: Vec<_> = people
        .iter()
        .flat_map(|person| address_spellings(person))
        .collect();
    addresses.sort_unstable();
    addresses.dedup();
    // Keep explicit addresses too, including addr-specs only the mail
    // projection understands.
    if addresses.is_empty() {
        addresses = people.to_vec();
    }
    let mut out = ChatScope {
        addresses,
        peers: "[]".into(),
        groups: "[]".into(),
        group_text_hits: "[]".into(),
    };
    if !chats || out.addresses.is_empty() && text.is_none() {
        return Ok(out);
    }
    let scope = serde_json::to_string(&out.addresses)?;
    let mesh_key = member(conn, "id", account)?.map(|m| full_key(&m.key, &m.address));
    if !out.addresses.is_empty() {
        out.peers = conn.query_row(
            "SELECT json_group_array(key) FROM (
                 SELECT p.chat_key AS key FROM accounts p, json_each(?2) a
                 WHERE p.email=a.value AND p.id<>?1
                 UNION SELECT p.full_key FROM chat_people p, json_each(?2) a
                 WHERE p.address=a.value AND EXISTS(SELECT 1 FROM accounts WHERE id=?1)
             )",
            params![account, scope],
            |r| r.get(0),
        )?;
        out.groups = group_matches(conn, account, mesh_key.as_deref(), &scope, None)?;
    }
    if let Some(text) = text {
        out.group_text_hits = group_matches(
            conn,
            account,
            mesh_key.as_deref(),
            &scope,
            Some(&text.to_lowercase()),
        )?;
    }
    Ok(out)
}

fn group_matches(
    conn: &Connection,
    account: i32,
    mesh_key: Option<&str>,
    people: &str,
    text: Option<&str>,
) -> Result<String> {
    Ok(conn.query_row(
        "SELECT json_group_array(chat_id) FROM (
             SELECT DISTINCT mine.chat_id FROM accounts viewer
             JOIN chat_group_members mine ON mine.member_key=viewer.chat_key AND mine.left_at IS NULL
             JOIN chat_group_members seat ON seat.chat_id=mine.chat_id AND seat.left_at IS NULL
             LEFT JOIN accounts p ON p.chat_key=seat.member_key
             WHERE viewer.id=?1
               AND ((?3 IS NULL AND seat.member_key<>viewer.chat_key AND
                     lower(COALESCE(p.email,seat.address)) IN (SELECT value FROM json_each(?2)))
                    OR (?3 IS NOT NULL AND (instr(lower(COALESCE(p.name,'')),?3)>0 OR
                        instr(lower(COALESCE(p.email,seat.address)),?3)>0)))
             UNION
             SELECT mesh.chat_id FROM chat_mesh mesh
             WHERE ?4 IS NOT NULL AND NOT json_extract(mesh.snapshot,'$.ended')
               AND EXISTS(SELECT 1 FROM json_each(mesh.snapshot,'$.seats') mine
                 WHERE mine.value ->> '$.who.key'=?4 AND mine.value ->> '$.left' IS NULL)
               AND EXISTS(SELECT 1 FROM json_each(mesh.snapshot,'$.seats') seat
                 WHERE seat.value ->> '$.left' IS NULL
                   AND ((?3 IS NULL AND seat.value ->> '$.who.key'<>?4
                         AND lower(seat.value ->> '$.who.email') IN (SELECT value FROM json_each(?2)))
                        OR (?3 IS NOT NULL AND
                            (instr(lower(COALESCE(seat.value ->> '$.who.name','')),?3)>0
                             OR instr(lower(seat.value ->> '$.who.email'),?3)>0))))
         )",
        params![account, people, text, mesh_key], |row| row.get(0),
    )?)
}

pub(in crate::jmap) fn decorate(
    conn: &Connection,
    account: i32,
    id: &str,
    key: &str,
    known: Option<&str>,
    previous: Option<&str>,
    row: &mut Value,
) -> Result<Value> {
    if row["kind"] == "group" {
        let group = groups::summary(conn, account, id)?;
        for field in ["peer", "members", "left"] {
            row[field] = group[field].clone();
        }
        if !group["home"].is_null() {
            for field in ["home", "ended", "revision", "tag"] {
                row[field] = group[field].clone();
            }
        }
        return Ok(group["members"].clone());
    }
    let peer = if let Some(address) = known {
        Some((address.to_owned(), None))
    } else if key.contains('@') {
        conn.query_row(
            "SELECT address,name FROM chat_people WHERE full_key=?1",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    } else {
        member(conn, "chat_key", key)?.map(|member| (member.address, member.name))
    };
    row["peer"] = json!({
        "email":peer.as_ref().map(|(address,_)|address.as_str()).or(previous),
        "name":peer.and_then(|(_,name)|name)
    });
    if member(conn, "id", account)?.is_some_and(|m| !m.access.is_open()) {
        row["peer"]["available"] = json!(false);
    }
    Ok(json!([row["peer"]]))
}
