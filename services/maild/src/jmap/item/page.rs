// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;
use crate::mailstore::chat::PastItems;
use std::io::Read;

const PREVIEW_LIMIT: usize = 1_048_576;

pub(super) struct Row {
    key: SortKey,
    pub(super) value: Value,
    blob: Option<mds::BlobHash>,
}

impl Row {
    pub(super) fn unreadable_event(id: String, at: i64) -> Self {
        Self::unreadable(Kind::Event, id, at)
    }

    pub(super) fn unreadable(kind: Kind, id: String, at: i64) -> Self {
        Self {
            key: SortKey {
                at,
                kind,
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
                .and_then(|mut bytes| {
                    if bytes.len() > PREVIEW_LIMIT {
                        self.value["attachmentsPartial"] = json!(true);
                        bytes.truncate(PREVIEW_LIMIT);
                    }
                    mail_parser::MessageParser::default()
                        .parse(&bytes)
                        .map(|message| store::MailSummary::from_message(&message))
                })
                .unwrap_or_else(store::MailSummary::unreadable);
            if summary.attachments_partial() {
                self.value["attachmentsPartial"] = json!(true);
            }
            self.value["preview"] = json!(summary.preview);
            self.value["attachments"] = json!(summary.attachments);
        }
        self.value
    }
}

fn preview_bytes(mailstore: &SqliteMailStore, hash: &mds::BlobHash) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    mds::blob::open(mailstore.mds().blobs_root().as_path(), hash)?
        .take(PREVIEW_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
#[test]
fn page_cuts_before_reading_the_preview_and_one_extra_byte() {
    use crate::mailstore::MailStore;
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteMailStore::new(
        std::sync::Arc::new(mds::SqliteCasMds::open(dir.path()).unwrap()),
        "example.org",
    );
    let hash = store.put_blob(&vec![b'x'; PREVIEW_LIMIT + 2]).unwrap();
    assert_eq!(
        preview_bytes(&store, &hash).unwrap().len(),
        PREVIEW_LIMIT + 1
    );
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

#[cfg(test)]
#[test]
fn capped_mail_preview_marks_partial_attachments() {
    use crate::mailstore::MailStore;

    let dir = tempfile::tempdir().unwrap();
    let store = SqliteMailStore::new(
        std::sync::Arc::new(mds::SqliteCasMds::open(dir.path()).unwrap()),
        "example.org",
    );
    let head = "Subject: Two files\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n\
        --x\r\nContent-Type: text/plain\r\n\r\nSee attached\r\n\
        --x\r\nContent-Type: image/jpeg\r\nContent-Disposition: attachment; filename=photo.jpg\r\n\r\n";
    let tail = "--x\r\nContent-Type: application/pdf\r\n\
        Content-Disposition: attachment; filename=second.pdf\r\n\r\nPDF\r\n--x--\r\n";
    let render = |lines| {
        let line = format!("{}\r\n", "x".repeat(76));
        let raw = [head, &line.repeat(lines), tail].concat();
        let mut row = Row::new(Kind::Mail, "mail".into(), 1, json!({}));
        row.blob = Some(store.put_blob(raw.as_bytes()).unwrap());
        row.with_preview(&store)
    };
    let long = render(40_000);
    assert_eq!(long["attachmentsPartial"], true);
    assert_eq!(long["attachments"], json!(["photo.jpg"]));
    let short = render(1);
    assert!(short.get("attachmentsPartial").is_none());
    assert_eq!(short["attachments"], json!(["photo.jpg", "second.pdf"]));
}

#[cfg(test)]
#[test]
fn attachment_count_and_unreadable_mail_mark_both_projections_partial() {
    use crate::mailstore::MailStore;

    let dir = tempfile::tempdir().unwrap();
    let store = SqliteMailStore::new(
        std::sync::Arc::new(mds::SqliteCasMds::open(dir.path()).unwrap()),
        "example.org",
    );
    let mut raw =
        String::from("Subject: Many files\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n");
    for n in 0..129 {
        raw.push_str(&format!("--x\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename={n}.bin\r\n\r\ncontent\r\n"));
    }
    raw.push_str("--x--\r\n");
    let message = mail_parser::MessageParser::default()
        .parse(raw.as_bytes())
        .unwrap();
    let summary = store::MailSummary::for_hold(&message);
    let held = super::held_value(store::HeldRow {
        id: "mail".into(),
        submission_id: "held".into(),
        at: 1,
        send_at: String::new(),
        reason: None,
        recipients: Vec::new(),
        summary,
    })
    .value;
    assert_eq!(held["attachmentsPartial"], true);
    assert_eq!(held["attachments"].as_array().unwrap().len(), 128);

    let mut row = Row::new(Kind::Mail, "mail".into(), 1, json!({}));
    row.blob = Some(store.put_blob(raw.as_bytes()).unwrap());
    let past = row.with_preview(&store);
    assert_eq!(past["attachmentsPartial"], true);
    assert_eq!(past["attachments"], held["attachments"]);

    let mut missing = Row::new(Kind::Mail, "missing".into(), 2, json!({}));
    missing.blob = Some(mds::blob::from_hex(&"0".repeat(64)).unwrap());
    let missing = missing.with_preview(&store);
    assert_eq!(missing["attachmentsPartial"], true);
    assert_eq!(missing["attachments"], json!([]));
}
