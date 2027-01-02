// SPDX-License-Identifier: MIT OR Apache-2.0

//! Private scheduling state. DAV can replace the document but never this history.

use super::*;
use davproto::ical::{self, invitation as itip};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Told {
    pub answer: String,
    pub sequence: u32,
    pub n: u64,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Version {
    pub sequence: u32,
    pub stamp: Option<i64>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct History {
    pub me: Option<String>,
    pub sender: Option<String>,
    pub mail: Option<String>,
    pub added: bool,
    pub n: u64,
    // Must survive a phone clearing even the last told entry.
    pub last_stamp: Option<i64>,
    pub told: BTreeMap<String, Told>,
    pub versions: BTreeMap<String, Version>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

impl History {
    pub fn public_told(&self, key: &str) -> Value {
        self.told
            .get(key)
            .map_or(Value::Null, |t| json!({"answer":t.answer,"at":t.at}))
    }

    fn save(&self, tx: &Connection, id: &str) -> Result<()> {
        tx.execute(
            "INSERT INTO calendar_invitations(event_id,data) VALUES(?1,?2)
             ON CONFLICT(event_id) DO UPDATE SET data=excluded.data",
            params![id, serde_json::to_string(self)?],
        )?;
        Ok(())
    }
}

pub(super) fn reconcile(tx: &Connection, id: &str, raw: &str, zone: Option<&str>) -> Result<()> {
    let Some(data) = tx
        .query_row(
            "SELECT data FROM calendar_invitations WHERE event_id=?1",
            [id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(());
    };
    let mut history: History = serde_json::from_str(&data)?;
    let prior: String =
        tx.query_row("SELECT data FROM calendar_events WHERE id=?1", [id], |r| {
            r.get(0)
        })?;
    let old = serde_json::from_str::<Value>(&prior)
        .ok()
        .and_then(|v| itip::stored(ical::raw_ical(&v).ok()??, zone).ok());
    let new = itip::stored(raw, zone).ok();
    let organiser = |event: &itip::Event| event.organiser.as_ref().map(|p| p.address.clone());
    let same = old.as_ref().zip(new.as_ref()).filter(|(a, b)| {
        organiser(&a.main) == organiser(&b.main)
            && b.dates
                .values()
                .all(|date| date.organiser.is_none() || organiser(date) == organiser(&b.main))
    });
    if let Some((old, new)) = same {
        let response = |doc: &itip::Stored, key: &str| {
            let event = if key.is_empty() {
                &doc.main
            } else {
                doc.dates.get(key)?
            };
            let guest = event.guest(&[history.me.as_deref()?])?;
            Some(guest.answer.unwrap_or(itip::Answer::Unanswered))
        };
        history
            .told
            .retain(|k, _| response(old, k) == response(new, k));
        if history.me.is_some() && response(new, "") != Some(itip::Answer::Unanswered) {
            history.added = false;
        }
    } else {
        history.sender = None;
        history.mail = None;
        history.told.clear();
        history.versions.clear();
        history.added = false;
    }
    history.save(tx, id)
}

pub(crate) fn histories(
    conn: &Connection,
    events: &[CalendarEvent],
) -> Result<BTreeMap<String, History>> {
    let mut result = BTreeMap::new();
    let mut stmt =
        conn.prepare_cached("SELECT data FROM calendar_invitations WHERE event_id=?1")?;
    for event in events {
        if let Some(raw) = stmt
            .query_row([&event.id], |r| r.get::<_, String>(0))
            .optional()?
        {
            result.insert(event.id.clone(), serde_json::from_str(&raw)?);
        }
    }
    Ok(result)
}

pub(crate) fn destination(
    conn: &Connection,
    account: i32,
    calendar: &str,
) -> Result<Option<Option<String>>> {
    let zone = collection_zone(conn, account, calendar)?;
    if zone.is_some() && check_kind(conn, calendar, "event").is_err() {
        return Ok(None);
    }
    Ok(zone)
}

pub(crate) struct Change {
    pub id: Uuid,
    pub calendar: String,
    pub uid: String,
    pub zone: Option<String>,
    pub new: bool,
    pub document: Option<ical::ParsedEvent>,
    pub history: Option<History>,
}

pub(crate) struct Effects(Option<alarm::Write>);

impl Effects {
    pub fn committed(self, db: &crate::db::Db, account: i32) {
        if let Some(write) = self.0 {
            write.committed(db.conn.clone(), account);
        }
    }
}

impl Change {
    pub fn write(self, tx: &rusqlite::Transaction<'_>, account: i32) -> Result<Effects> {
        let id = self.id.to_string();
        let mut write = None;
        let changed = self.document.is_some() || self.history.is_some();
        if let Some(doc) = self.document {
            let data = serde_json::to_string(&doc.data)?;
            let start = doc.start.map(|d| d.to_rfc3339());
            let end = doc.end.map(|d| d.to_rfc3339());
            if self.new {
                tx.execute(
                    "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data,title,start_dt,end_dt)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![id,self.calendar,account,self.uid,data,doc.title,start,end],
                )?;
            } else {
                clear_preserved_etag(tx, &id)?;
                tx.execute(
                    "UPDATE calendar_events SET data=?3,title=?4,start_dt=?5,end_dt=?6,updated_at=?7
                     WHERE account_id=?1 AND id=?2",
                    params![account,id,data,doc.title,start,end,datetime::Utc::now().to_rfc3339()],
                )?;
            }
            let raw = ical::raw_ical(&doc.data)?.context("missing calendar document")?;
            write = Some(index::write(
                tx,
                account,
                &self.calendar,
                &id,
                raw,
                self.zone.as_deref(),
            )?);
        }
        if let Some(history) = self.history {
            history.save(tx, &id)?;
        }
        if changed {
            let action = if self.new { "created" } else { "updated" };
            crate::db::changelog::record_tx(tx, account, "CalendarEvent", self.id, action)?;
        }
        Ok(Effects(write))
    }
}
