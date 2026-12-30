// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;
use crate::mailstore::chat::PastItems;
use std::io::Read;

pub(super) struct Row {
    key: SortKey,
    pub(super) value: Value,
    blob: Option<mds::BlobHash>,
}

impl Row {
    pub(super) fn unreadable_event(id: String, at: i64) -> Self {
        Self {
            key: SortKey {
                at,
                kind: Kind::Event,
                id,
            },
            value: Value::Null,
            blob: None,
        }
    }

    pub(super) fn new(kind: Kind, id: String, at: i64, mut value: Value) -> Self {
        value["kind"] = json!(kind);
        value["id"] = json!(id);
        value["at"] = json!(at);
        Self {
            key: SortKey { at, kind, id },
            value,
            blob: None,
        }
    }
}

pub(super) fn page(
    query: &Query,
    side: Side,
    mut rows: Vec<Row>,
    total: i64,
    render: impl FnMut(Row) -> Value,
) -> Result<Value> {
    rows.sort_unstable_by(|a, b| match side {
        Side::Ahead => a.key.cmp(&b.key),
        Side::Past => b.key.cmp(&a.key),
    });
    let cursor = if query.limit == 0 {
        rows.clear();
        None
    } else if rows.len() > query.limit {
        rows.truncate(query.limit);
        let last = rows.last().context("item page is empty")?.key.clone();
        Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&Cursor {
            account: query.account,
            now: query.now,
            side,
            filter: query.filter.clone(),
            last,
        })?))
    } else {
        None
    };
    let mut page = json!({"rows":rows.into_iter().filter(|row| !row.value.is_null()).map(render).collect::<Vec<_>>(),"cursor":cursor});
    if query.last.is_none() {
        page["total"] = json!(if query.filter.text.is_some() {
            total.min(200)
        } else {
            total
        });
    }
    Ok(page)
}

pub(super) fn past_rows(
    conn: &std::sync::Mutex<rusqlite::Connection>,
    account: i32,
    items: PastItems,
) -> Result<Vec<Row>> {
    let mut rows = Vec::with_capacity(items.mails.len() + items.chats.len());
    for mail in items.mails {
        let mut row = Row::new(
            Kind::Mail,
            mail.id,
            mail.at,
            json!({
                "title": mail.title,"who":[{"email":mail.from}],"unread":mail.unread,
            }),
        );
        row.blob = Some(mail.blob);
        rows.push(row);
    }
    if !items.chats.is_empty() {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        for (at, mut chat) in items.chats {
            let id = chat.row["id"]
                .as_str()
                .context("chat row has no ID")?
                .to_owned();
            let who = super::super::chat::item::decorate(
                &conn,
                account,
                &id,
                &chat.peer_key,
                chat.addresses.theirs.as_deref(),
                chat.previous_address.as_deref(),
                &mut chat.row,
            )?;
            chat.row["title"] = if chat.row["topic"].as_str() == Some("") {
                who[0]["name"]
                    .as_str()
                    .or(who[0]["email"].as_str())
                    .unwrap_or_default()
                    .into()
            } else {
                chat.row["topic"].clone()
            };
            chat.row["who"] = who;
            chat.row["chatKind"] = chat.row["kind"].clone();
            rows.push(Row::new(Kind::Chat, id, at, chat.row));
        }
    }
    Ok(rows)
}

impl Row {
    pub(super) fn with_preview(mut self, mailstore: &SqliteMailStore) -> Value {
        if let Some(hash) = self.blob {
            let summary = preview_bytes(mailstore, &hash)
                .ok()
                .and_then(|bytes| {
                    mail_parser::MessageParser::default()
                        .parse(&bytes)
                        .map(|message| store::MailSummary::from_message(&message))
                })
                .unwrap_or_default();
            self.value["preview"] = json!(summary.preview);
            self.value["attachments"] = json!(summary.attachments);
        }
        self.value
    }
}

fn preview_bytes(mailstore: &SqliteMailStore, hash: &mds::BlobHash) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    mds::blob::open(mailstore.mds().blobs_root().as_path(), hash)?
        .take(1_048_576)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
#[test]
fn page_cuts_before_preview_and_reads_at_most_one_mib() {
    use crate::mailstore::MailStore;
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteMailStore::new(
        std::sync::Arc::new(mds::SqliteCasMds::open(dir.path()).unwrap()),
        "example.org",
    );
    let hash = store.put_blob(&vec![b'x'; 1_048_577]).unwrap();
    assert_eq!(preview_bytes(&store, &hash).unwrap().len(), 1_048_576);
    let query = Query::parse(1, json!({"sides":["past"],"limit":1}), 10).unwrap();
    let rows = (1..=2)
        .map(|at| Row::new(Kind::Mail, at.to_string(), at, json!({})))
        .collect();
    let mut reads = Vec::new();
    let result = page(&query, Side::Past, rows, 2, |row| {
        reads.push(row.key.at);
        row.value
    })
    .unwrap();
    assert_eq!(reads, [2]);
    assert!(result["cursor"].is_string());
}
