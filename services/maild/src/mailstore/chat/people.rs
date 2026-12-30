// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{view::*, *};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
struct Contact {
    newest: Option<i64>,
    name: Option<(i64, String)>,
    unread: i64,
    included: bool,
}

fn mail_contacts(
    db: &rusqlite::Connection,
    own: &HashSet<String>,
) -> mds::Result<HashMap<String, Contact>> {
    if !addresses::available(db)? {
        return Ok(HashMap::new());
    }
    let slots = (1..=own.len())
        .map(|n| format!("?{n}"))
        .collect::<Vec<_>>()
        .join(",");
    let mut stmt = db
        .prepare_cached(&format!(
            "SELECT email,MAX(at),
        SUM((role & 1) AND NOT seen),
        MAX(CASE WHEN role & 2 THEN sent OR sender IN ({slots}) OR
          (sender IS NULL AND EXISTS(SELECT 1 FROM mail_addresses f
              WHERE f.item_id=a.item_id AND f.role & 1 AND f.email IN ({slots})))
          ELSE 0 END)
        FROM mail_addresses a WHERE visible AND email NOT IN ({slots}) GROUP BY email"
        ))
        .map_err(sql)?;
    let mut name = db
        .prepare_cached(
            "SELECT at,name FROM mail_addresses
        WHERE email=?1 AND visible AND name IS NOT NULL ORDER BY at DESC,item_id LIMIT 1",
        )
        .map_err(sql)?;
    let mut contacts = HashMap::new();
    let mut rows = stmt.query(rusqlite::params_from_iter(own)).map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        let email: String = row.get(0).map_err(sql)?;
        let latest = name
            .query_row([&email], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(sql)?;
        contacts.insert(
            email,
            Contact {
                newest: row.get(1).map_err(sql)?,
                unread: row.get(2).map_err(sql)?,
                included: row.get::<_, Option<bool>>(3).map_err(sql)?.unwrap_or(false),
                name: latest,
            },
        );
    }
    Ok(contacts)
}

impl SqliteMailStore {
    pub(crate) fn people(
        &self,
        account: AccountId,
        own: &HashSet<String>,
        hidden: &HashSet<String>,
        limit: usize,
        lookup: impl Fn(&str) -> Result<Option<(String, Option<String>)>>,
    ) -> Result<Vec<Value>> {
        let mut pairs = Vec::new();
        let set = account_id_to_setid(account);
        let result = self.mds.with_set_read(&set, |db| {
            let db = db.unchecked_transaction().map_err(sql)?;
            let contacts = mail_contacts(&db, own)?;
            if !has_schema(&db)? {
                return Ok(contacts);
            }
            let mut stmt = db
                .prepare_cached(
                    "SELECT chat_id,peer_key,newest_seq,muted,unread,peer_address
                     FROM mail_chats WHERE kind='pair' ORDER BY chat_id",
                )
                .map_err(sql)?;
            let mut rows = stmt.query([]).map_err(sql)?;
            while let Some(r) = rows.next().map_err(sql)? {
                let id: String = r.get(0).map_err(sql)?;
                let newest = r.get(2).map_err(sql)?;
                let Some((item, seq, at)) = newest_visible(&db, &id, newest)? else {
                    continue;
                };
                let unread = if seq == newest {
                    r.get::<_, i64>(4).map_err(sql)?
                } else {
                    visible_tally(&db, &id)?.1
                };
                pairs.push((
                    mailbox_key(r.get(1).map_err(sql)?),
                    historical_address(&db, &item)?,
                    r.get::<_, Option<String>>(5).map_err(sql)?,
                    at,
                    unread > 0 && !r.get::<_, bool>(3).map_err(sql)?,
                ));
            }
            Ok(contacts)
        });
        let mut contacts = match result {
            Err(mds::Error::SetNotFound(_)) => return Ok(Vec::new()),
            result => result?,
        };
        // Release the set before reading peer accounts, as for the mixed page.
        for (key, previous, alias, at, unread) in pairs {
            let historical_alias = alias.is_some();
            let projection = match alias {
                Some(alias) => Some((alias, None)),
                None => lookup(&key)?.or_else(|| previous.map(|email| (email, None))),
            };
            if let Some((email, name)) = projection {
                let email = email.to_lowercase();
                if !historical_alias && own.contains(&email) {
                    continue;
                }
                let c = contacts.entry(email).or_default();
                c.newest = c.newest.max(Some(at));
                c.included = true;
                c.unread += i64::from(unread);
                if let Some(name) = name.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    && c.name.as_ref().is_none_or(|(old, _)| at > *old)
                {
                    c.name = Some((at, name.chars().take(200).collect()));
                }
            }
        }
        let mut list = contacts
            .into_iter()
            .filter(|(email, c)| c.included && !hidden.contains(email))
            .collect::<Vec<_>>();
        list.sort_unstable_by(|(a, x), (b, y)| y.newest.cmp(&x.newest).then_with(|| a.cmp(b)));
        Ok(list
            .into_iter()
            .take(limit + 1)
            .map(|(email, c)| {
                json!({
                    "email": email, "name": c.name.map(|(_, n)| n),
                    "newestAt": c.newest.and_then(utc_date), "unread": c.unread
                })
            })
            .collect())
    }
}
