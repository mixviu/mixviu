// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! The held mail projection lives with the submission and its snapshot.

use anyhow::Result;
use mail_parser::MimeHeaders;
use rusqlite::{Connection, OptionalExtension, named_params, params};
use serde::{Deserialize, Serialize};

const ATTACHMENT_LIMIT: usize = 128;

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct MailSummary {
    pub title: String,
    pub preview: String,
    pub attachments: Vec<String>,
    #[serde(default)]
    unreadable: bool,
    #[serde(skip)]
    search_text: String,
}

impl MailSummary {
    pub(crate) fn unreadable() -> Self {
        Self {
            unreadable: true,
            ..Self::default()
        }
    }

    pub(crate) fn attachments_partial(&self) -> bool {
        self.unreadable || self.attachments.len() >= ATTACHMENT_LIMIT
    }

    pub(crate) fn from_message(message: &mail_parser::Message<'_>) -> Self {
        Self::project(message, false)
    }

    pub(crate) fn for_hold(message: &mail_parser::Message<'_>) -> Self {
        Self::project(message, true)
    }

    fn project(message: &mail_parser::Message<'_>, searchable: bool) -> Self {
        let title: String = message
            .subject()
            .unwrap_or_default()
            .chars()
            .take(1024)
            .collect();
        let body = message.body_text(0).unwrap_or_default();
        let mut words = body.split_whitespace();
        let preview = words
            .next()
            .unwrap_or_default()
            .chars()
            .chain(words.flat_map(|word| std::iter::once(' ').chain(word.chars())))
            .take(256)
            .collect();
        let attachments = message
            .attachments()
            .take(ATTACHMENT_LIMIT)
            .map(|part| {
                part.attachment_name()
                    .unwrap_or("")
                    .chars()
                    .take(255)
                    .collect()
            })
            .collect();
        let search_text = if searchable {
            title
                .chars()
                .chain(std::iter::once(' '))
                .chain(body.chars().take(16_384))
                .flat_map(char::to_lowercase)
                .collect()
        } else {
            String::new()
        };
        Self {
            title,
            preview,
            attachments,
            unreadable: false,
            search_text,
        }
    }
}

pub(super) fn migrate_held_summaries(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "DROP TRIGGER IF EXISTS scheduled_item_summary_release;
         CREATE TRIGGER IF NOT EXISTS scheduled_item_summary_end
         AFTER UPDATE OF snapshot ON scheduled_submissions WHEN NEW.snapshot IS NULL
         BEGIN
             DELETE FROM scheduled_item_summary WHERE submission_id=NEW.id AND account_id=NEW.account_id;
         END;",
    )?;
    let missing = tx
        .prepare(
            "SELECT h.account_id,h.id FROM scheduled_submissions h
         WHERE h.phase='held' AND NOT EXISTS(SELECT 1 FROM scheduled_item_summary s
             WHERE s.submission_id=h.id AND s.account_id=h.account_id)",
        )?
        .query_map([], |row| {
            Ok((row.get::<_, i32>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (account, id) in missing {
        let bytes: Option<Vec<u8>> = tx.query_row(
            "SELECT snapshot FROM scheduled_submissions WHERE account_id=?1 AND id=?2",
            params![account, id],
            |row| row.get(0),
        )?;
        let summary = bytes
            .as_deref()
            .and_then(|bytes| mail_parser::MessageParser::default().parse(bytes))
            .map(|message| MailSummary::for_hold(&message))
            .unwrap_or_else(MailSummary::unreadable);
        write_held_summary(&tx, account, &id, &summary)?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn write_held_summary(
    tx: &Connection,
    account: i32,
    id: &str,
    summary: &MailSummary,
) -> Result<()> {
    tx.execute(
        "INSERT INTO scheduled_item_summary(submission_id,account_id,summary,search_text)
         VALUES (?1,?2,?3,?4)",
        params![
            id,
            account,
            serde_json::to_string(summary)?,
            summary.search_text
        ],
    )?;
    Ok(())
}

pub(crate) struct HeldRow {
    pub id: String,
    pub submission_id: String,
    pub at: i64,
    pub send_at: String,
    pub reason: Option<String>,
    pub recipients: Vec<String>,
    pub summary: MailSummary,
}

const HELD: &str = "WITH held AS (
         SELECT e.email_id,h.due_ms,e.send_at,h.hold_reason,e.envelope_to,s.summary,h.id AS submission_id,
                row_number() OVER(PARTITION BY e.email_id ORDER BY h.due_ms,h.id) AS n
         FROM scheduled_submissions h
         JOIN email_submissions e ON e.id=h.id AND e.account_id=:account
         LEFT JOIN scheduled_item_summary s ON s.submission_id=h.id AND s.account_id=:account
         WHERE h.account_id=:account AND h.phase='held'
           AND (:people='[]' OR EXISTS(SELECT 1 FROM json_each(:people) p
               WHERE p.value=lower(e.envelope_from) OR
               p.value IN (SELECT lower(r.value) FROM json_each(e.envelope_to) r)))
           AND (:text IS NULL OR instr(COALESCE(s.search_text,'') || ' ' ||
               lower(e.envelope_from) || ' ' || lower(e.envelope_to), :text)>0)
     )";

pub(crate) fn held_page(
    db: &Connection,
    account: i32,
    people: &str,
    text: Option<&str>,
    cursor: Option<(i64, &str, &str)>,
    take: usize,
) -> Result<(Vec<HeldRow>, Option<i64>)> {
    let total = if cursor.is_none() {
        Some(db.query_row(
            &format!("{HELD} SELECT count(*) FROM held WHERE n=1"),
            named_params! {":account": account, ":people": people, ":text": text},
            |row| row.get(0),
        )?)
    } else {
        None
    };
    let (at, kind, id) = cursor.unwrap_or((i64::MIN, "", ""));
    let query = format!(
        "{HELD} SELECT email_id,due_ms,send_at,hold_reason,envelope_to,summary,submission_id FROM held
         WHERE n=1 AND (due_ms,'mail',email_id)>(:at,:kind,:id)
         ORDER BY due_ms,email_id LIMIT :take"
    );
    let mut stmt = db.prepare_cached(&query)?;
    let bindings = named_params! {
        ":account": account, ":people": people, ":text": text,
        ":at": at, ":kind": kind, ":id": id, ":take": take as i64,
    };
    #[cfg(all(test, not(debug_assertions)))]
    crate::jmap::item_query_page_plan(db, "held ahead", &query, bindings);
    let rows = stmt
        .query_map(bindings, |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
            ))
        })?
        .map(|row| {
            let (id, at, send_at, reason, recipients, summary, submission_id) = row?;
            Ok(HeldRow {
                id,
                submission_id,
                at,
                send_at,
                reason,
                recipients: serde_json::from_str(&recipients)?,
                summary: summary
                    .map(|summary| serde_json::from_str(&summary))
                    .transpose()?
                    .unwrap_or_else(MailSummary::unreadable),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((rows, total))
}

pub(crate) fn held_ids(db: &Connection, account: i32) -> Result<String> {
    let ids = db
        .query_row(
            "SELECT json_group_array(e.email_id) FROM scheduled_submissions h
         JOIN email_submissions e ON e.id=h.id AND e.account_id=?1
         WHERE h.account_id=?1 AND h.phase='held'",
            [account],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(ids.unwrap_or_else(|| "[]".into()))
}
