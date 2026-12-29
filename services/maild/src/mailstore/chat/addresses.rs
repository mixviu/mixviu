// SPDX-License-Identifier: MIT OR Apache-2.0

//! A per-set projection of mail addresses. The index order lets the two
//! queries read one address or group by address without a temporary sort.
//! Roles and flags come from the union of memberships. Alias policy is
//! deliberately evaluated at read time, so changing it needs no rebuild.

use super::*;
use std::collections::HashMap;

const FROM: u8 = 1;
const TO: u8 = 2;
const CC: u8 = 4;

const STATUS: &str = r"SELECT
    COALESCE(MAX(COALESCE(json_extract(c.attrs,'$.special_use'),'') NOT IN ('\Trash','\Junk','\Drafts')),0),
    COALESCE(MAX(json_extract(c.attrs,'$.special_use')='\Sent'),0),
    COALESCE(MAX(m.flags & {seen}),0)
    FROM membership m JOIN container c ON c.id=m.container_id WHERE m.item_id=";

fn status() -> String {
    STATUS.replace("{seen}", &Flags::SEEN.to_string())
}

pub(super) fn available(db: &rusqlite::Connection) -> mds::Result<bool> {
    if !ready(db)? {
        return Err(mds::Error::Other(
            "The people index is still being built.".into(),
        ));
    }
    installed(db)
}

fn installed(db: &rusqlite::Connection) -> mds::Result<bool> {
    db.prepare_cached("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='mail_addresses')")
        .map_err(sql)?
        .query_row([], |r| r.get(0))
        .map_err(sql)
}

pub(super) fn ready(db: &rusqlite::Connection) -> mds::Result<bool> {
    db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM schema_meta WHERE key='mail_addresses_ready')
        OR NOT EXISTS(SELECT 1 FROM mail_envelopes)",
    )
    .map_err(sql)?
    .query_row([], |r| r.get(0))
    .map_err(sql)
}

pub(in crate::mailstore) fn ensure(db: &rusqlite::Connection) -> mds::Result<()> {
    if installed(db)? {
        return Ok(());
    }
    let status = status();
    db.execute_batch(&format!(
        "
        CREATE TABLE mail_addresses (
            email TEXT NOT NULL, at INTEGER NOT NULL,
            item_id TEXT NOT NULL REFERENCES item(id) ON DELETE CASCADE,
            role INTEGER NOT NULL, name TEXT, sender TEXT,
            visible INTEGER NOT NULL, sent INTEGER NOT NULL, seen INTEGER NOT NULL,
            PRIMARY KEY(email,at DESC,item_id)
        ) WITHOUT ROWID;
        CREATE INDEX mail_addresses_item ON mail_addresses(item_id);
        CREATE TRIGGER mail_address_change AFTER INSERT ON set_change BEGIN
            UPDATE mail_addresses SET (visible,sent,seen)=({status}NEW.item_id)
            WHERE item_id=NEW.item_id;
        END;
        CREATE TRIGGER mail_address_role AFTER UPDATE OF attrs ON container
        WHEN json_extract(OLD.attrs,'$.special_use') IS NOT json_extract(NEW.attrs,'$.special_use')
        BEGIN
            UPDATE mail_addresses SET (visible,sent,seen)=({status}mail_addresses.item_id)
            WHERE item_id IN (SELECT item_id FROM membership WHERE container_id=NEW.id);
        END;
        INSERT OR IGNORE INTO schema_meta SELECT 'mail_addresses_ready','1'
            WHERE NOT EXISTS(SELECT 1 FROM mail_envelopes);
    "
    ))
    .map_err(sql)
}

pub(in crate::mailstore) fn index(
    db: &rusqlite::Connection,
    id: &str,
    at: i64,
    raw: &[u8],
    from: &str,
    to: &[String],
    cc: &[String],
) -> mds::Result<()> {
    let mut out = HashMap::new();
    let mut add = |address: &str, role: u8, name: Option<&str>| {
        if !address.contains('@') {
            return;
        }
        let row = out.entry(address.to_lowercase()).or_insert((0, None));
        row.0 |= role;
        if row.1.is_none() {
            row.1 = name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(200).collect::<String>());
        }
    };
    // The envelope preserves only the first From and no display names.
    if let Some(msg) = mail_parser::MessageParser::default().parse_headers(raw) {
        for (role, field) in [(FROM, "From"), (TO, "To"), (CC, "Cc")] {
            for header in msg.header_values(field).filter_map(|h| h.as_address()) {
                for addr in header.iter() {
                    if let Some(email) = addr.address() {
                        add(email, role, addr.name());
                    }
                }
            }
        }
    }
    add(from, FROM, None);
    for (role, list) in [(TO, to), (CC, cc)] {
        for email in list {
            add(email, role, None);
        }
    }
    let mut senders = out
        .iter()
        .filter(|(_, (role, _))| role & FROM != 0)
        .map(|(email, _)| email);
    // For multiple authors the query checks this item's From rows instead.
    let sender = senders.next().filter(|_| senders.next().is_none());
    let (visible, sent, seen) = db
        .prepare_cached(&(status() + "?1"))
        .map_err(sql)?
        .query_row([id], |r| {
            Ok((
                r.get::<_, bool>(0)?,
                r.get::<_, bool>(1)?,
                r.get::<_, bool>(2)?,
            ))
        })
        .map_err(sql)?;
    let mut insert = db
        .prepare_cached(
            "INSERT OR IGNORE INTO mail_addresses
        (email,at,item_id,role,name,sender,visible,sent,seen) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )
        .map_err(sql)?;
    for (email, (role, name)) in &out {
        insert
            .execute(params![
                email, at, id, role, name, sender, visible, sent, seen
            ])
            .map_err(sql)?;
    }
    Ok(())
}

impl SqliteMailStore {
    pub(crate) fn people_ready(&self, account: AccountId) -> bool {
        match self.mds.with_set_read(&account_id_to_setid(account), ready) {
            Ok(value) => value,
            Err(mds::Error::SetNotFound(_)) => true,
            Err(err) => {
                warn!(%err,"checking mail addresses");
                false
            }
        }
    }

    pub(crate) fn start_address_index(self: &Arc<Self>) {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let sets = match store.mds.list_sets() {
                Ok(sets) => sets,
                Err(err) => {
                    warn!(%err,"listing sets for mail addresses");
                    return;
                }
            };
            for set in sets {
                if let Err(err) = store.backfill_addresses(&set) {
                    warn!(%err,set=%set.0,"could not index mail addresses");
                }
            }
        });
    }

    // Short transactions let deliveries proceed. The new writer indexes
    // every arrival even behind the cursor. Replaying a batch is harmless.
    pub(crate) fn backfill_addresses(&self, set: &SetId) -> mds::Result<()> {
        if self.mds.with_set_read(set, ready)? {
            return Ok(());
        }
        let mut after = String::new();
        loop {
            let done = self.mds.with_set_tx(set, |tx| {
                let db = tx.tx();
                ensure(db)?;
                let exclude = if has_schema(db)? {
                    "AND NOT EXISTS(SELECT 1 FROM mail_chat_lines l WHERE l.item_id=e.item_id)"
                } else {
                    ""
                };
                let mut stmt = db
                    .prepare_cached(&format!(
                        "SELECT e.item_id,i.received_at,i.blob_hash,e.from_addr,e.to_addrs,e.cc_addrs
                         FROM mail_envelopes e JOIN item i ON i.id=e.item_id
                         WHERE e.item_id>?1 {exclude} ORDER BY e.item_id LIMIT 128"
                    ))
                    .map_err(sql)?;
                let mut rows = stmt.query([&after]).map_err(sql)?;
                let mut n = 0;
                while let Some(r) = rows.next().map_err(sql)? {
                    after = r.get(0).map_err(sql)?;
                    let raw = blob::from_hex(&r.get::<_, String>(2).map_err(sql)?)
                        .and_then(|hash| self.mds.get_blob(&hash).ok())
                        .unwrap_or_default();
                    let list = |col: usize| -> mds::Result<Vec<String>> {
                        serde_json::from_str(&r.get::<_, String>(col).map_err(sql)?)
                            .map_err(|e| mds::Error::Other(e.to_string()))
                    };
                    index(
                        db,
                        &after,
                        r.get(1).map_err(sql)?,
                        &raw,
                        &r.get::<_, String>(3).map_err(sql)?,
                        &list(4)?,
                        &list(5)?,
                    )?;
                    n += 1;
                }
                if n < 128 {
                    db.execute(
                        "INSERT OR IGNORE INTO schema_meta VALUES ('mail_addresses_ready','1')",
                        [],
                    )
                    .map_err(sql)?;
                }
                Ok(n < 128)
            })?;
            if done {
                return Ok(());
            }
        }
    }
}
