// SPDX-License-Identifier: MIT OR Apache-2.0

//! The EMAIL projection belongs to the card. All writers, including DAV and
//! legacy Contact/set, update it in the same statement as the card itself.

use crate::smtp::envelope::dns_domain;
use anyhow::Result;
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::Value;
use std::collections::BTreeSet;

pub(crate) fn mailbox_key(address: &str) -> Option<String> {
    let (local, domain) = address.trim().rsplit_once('@')?;
    if local.is_empty() {
        return None;
    }
    let domain = dns_domain(domain).or_else(|| {
        (domain.starts_with('[') && domain.ends_with(']')).then(|| domain.to_ascii_lowercase())
    })?;
    Some(format!("{}@{domain}", local.to_ascii_lowercase()))
}

pub(crate) fn register_mailbox(c: &Connection) -> Result<()> {
    c.create_scalar_function(
        "card_emails",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let data = ctx.get_raw(0).as_str().unwrap_or_default();
            let Ok(Value::Object(card)) = serde_json::from_str(data) else {
                // An unreadable card must not look like an empty address book.
                return Ok(r#"[""]"#.to_owned());
            };
            let mut addresses = BTreeSet::new();
            if let Some(emails) = card.get("emails").and_then(Value::as_object) {
                for item in emails.values() {
                    if let Some(key) = item["address"].as_str().and_then(mailbox_key) {
                        addresses.insert(key);
                    }
                }
            } else if let Some(key) = ctx.get_raw(1).as_str().ok().and_then(mailbox_key) {
                // Legacy Contact/set also accepts a flat email property.
                addresses.insert(key);
            }
            Ok(serde_json::json!(addresses).to_string())
        },
    )?;
    Ok(())
}

pub(crate) fn index_emails(c: &Connection) -> Result<()> {
    if c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='contact_emails')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    c.execute_batch(
        "CREATE TABLE contact_emails(
            account_id INTEGER NOT NULL, address TEXT NOT NULL, card TEXT NOT NULL,
            PRIMARY KEY(account_id,address,card)
         ) WITHOUT ROWID;
         CREATE INDEX contact_emails_card ON contact_emails(card);
         CREATE VIEW card_addresses AS
            SELECT c.account_id, e.value AS address, c.id AS card
            FROM contacts c, json_each(card_emails(c.data,c.email)) e;
         INSERT INTO contact_emails SELECT * FROM card_addresses;
         CREATE TRIGGER contact_emails_insert AFTER INSERT ON contacts BEGIN
            DELETE FROM contact_emails WHERE card=new.id;
            INSERT INTO contact_emails SELECT * FROM card_addresses WHERE card=new.id;
         END;
         CREATE TRIGGER contact_emails_update AFTER UPDATE OF data,email,id,account_id ON contacts BEGIN
            DELETE FROM contact_emails WHERE card=old.id;
            INSERT INTO contact_emails SELECT * FROM card_addresses WHERE card=new.id;
         END;
         CREATE TRIGGER contact_emails_delete AFTER DELETE ON contacts BEGIN
            DELETE FROM contact_emails WHERE card=old.id;
         END;",
    )?;
    Ok(())
}
