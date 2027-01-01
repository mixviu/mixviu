// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::collections::BTreeSet;

use super::*;

pub(super) fn rows(page: calendar::PimPage, limited: &mut bool) -> Vec<Row> {
    page.rows
        .into_iter()
        .map(|row| {
            let kind = if row.kind == "todo" {
                Kind::Todo
            } else {
                Kind::Note
            };
            match value(&row, kind) {
                Ok(value) => value,
                Err(error) => {
                    tracing::warn!(%error, "unreadable indexed calendar item");
                    *limited = true;
                    Row::unreadable(kind, row.id, row.at)
                }
            }
        })
        .collect()
}

fn value(row: &calendar::PimRow, kind: Kind) -> Result<Row> {
    let data = serde_json::from_str(&row.data)?;
    let raw = davproto::ical::raw_ical(&data)?.context("indexed item has no document")?;
    let item = davproto::ical::item_model_in(raw, row.zone.as_deref())?;
    let patch = row
        .original
        .as_deref()
        .map(|original| &item["changes"][original]["patch"]);
    let field = |name: &str| {
        patch
            .and_then(|patch| patch.get(name))
            .unwrap_or(&item[name])
    };
    let mut value = json!({
        "title": field("title").as_str().unwrap_or_default(), "who": people(field),
        "unread": false, "calendarId": row.calendar,
    });
    if matches!(kind, Kind::Todo) {
        value["status"] = field("status").clone();
        if let Some(written) = &row.due {
            value["due"] = serde_json::from_str(written)?;
            use_calendar_zone(&mut value["due"], row.zone.as_deref());
        } else {
            value["due"] = Value::Null;
        }
        if row.limited {
            value["limited"] = json!(true);
        }
    }
    if let Some(original) = &row.original {
        value["occurrence"] = json!(original);
    }
    links(&mut value, field);
    Ok(Row::new(kind, row.id.clone(), row.at, value))
}

pub(super) fn links<'a>(value: &mut Value, field: impl Fn(&str) -> &'a Value) {
    if let Some(links) = field("links").as_array() {
        value["links"] = json!(
            links
                .iter()
                .filter_map(Value::as_str)
                .map(|uri| json!({"uri":uri}))
                .collect::<Vec<_>>()
        );
    }
    if !field("relatedTo").is_null() {
        value["relatedTo"] = field("relatedTo").clone();
    }
}

fn message_id(uri: &str) -> Option<String> {
    let (scheme, path) = uri.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("mid") {
        return None;
    }
    let mid = path.split('/').next()?;
    let mut decoded = Vec::with_capacity(mid.len());
    let mut bytes = mid.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let mut value = [0];
            hex::decode_to_slice([bytes.next()?, bytes.next()?], &mut value).ok()?;
            decoded.push(value[0]);
        } else {
            decoded.push(byte);
        }
    }
    let decoded = String::from_utf8(decoded).ok()?;
    let bare = crate::mailstore::bare_message_id(&decoded);
    (!bare.is_empty()).then(|| bare.to_owned())
}

pub(super) fn wanted_mail(response: &Value) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for side in ["ahead", "past"] {
        for row in response[side]["rows"].as_array().into_iter().flatten() {
            for link in row["links"].as_array().into_iter().flatten() {
                if let Some(id) = link["uri"].as_str().and_then(message_id) {
                    ids.insert(id);
                }
            }
        }
    }
    ids
}

pub(super) fn resolve(store: &SqliteMailStore, account: i32, response: &mut Value) -> Result<()> {
    let mail = store.linked_mail(account, &wanted_mail(response))?;
    for side in ["ahead", "past"] {
        if let Some(rows) = response
            .get_mut(side)
            .and_then(|side| side["rows"].as_array_mut())
        {
            for row in rows {
                if let Some(links) = row.get_mut("links").and_then(Value::as_array_mut) {
                    for link in links {
                        if let Some(id) = link["uri"].as_str().and_then(message_id) {
                            link["emailId"] = json!(mail.get(&id));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
