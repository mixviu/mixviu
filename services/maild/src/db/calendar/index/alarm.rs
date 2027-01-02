// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

//! A disposable calendar index. Only the document can tell us what rings.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use datetime::Utc;
use davproto::ical::ParticipationByItem;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::calendar_alarm::{Alarms, alarms_for};
use crate::db::{Db, changelog};
use crate::jmap::StateChange;

pub(crate) const RETRY: i64 = 60_000;
/// An item that runs out of time this often in a row is tried less often, but
/// several times within the hour an alarm rings. `Alarm/get` no longer waits
/// for it.
const TRIES: i64 = 3;
const LATER: i64 = 15 * RETRY;
/// How long one batch may keep the database from everybody else.
pub(crate) const LOCK_TIME: Duration = if cfg!(test) {
    Duration::from_secs(10)
} else {
    Duration::from_millis(250)
};

pub(super) struct Times {
    first: i64,
    next: Option<i64>,
    until: Option<i64>,
    future: Option<i64>,
}

impl Times {
    fn from(found: &Alarms, now: i64) -> Option<Self> {
        if found.timed_out {
            let retry = Some(now + RETRY);
            return Some(Self {
                first: now,
                next: retry,
                until: None,
                future: retry,
            });
        }
        let first = found.ringing.last().map(|r| r.due).or(found.next)?;
        Some(Self {
            first,
            next: Some(first),
            until: found.until,
            future: found.next,
        })
    }

    pub(super) fn advance(&mut self) {
        self.next = self.future;
    }
}

pub(super) fn prepare(
    raw: &str,
    zone: Option<&str>,
    deadline: Option<Instant>,
    participation: &ParticipationByItem,
) -> Option<Times> {
    let now = Utc::now().timestamp_millis();
    let deadline = deadline.unwrap_or_else(|| Instant::now() + super::BATCH_TIME);
    match alarms_for(raw, zone, participation, now, deadline) {
        Ok(found) => Times::from(&found, now),
        Err(error) => {
            tracing::warn!(%error, "cannot read calendar alarms");
            None
        }
    }
}

pub(super) fn store(tx: &Connection, account: i32, id: &str, times: Option<Times>) -> Result<()> {
    if let Some(t) = times {
        tx.prepare_cached(
            "INSERT OR REPLACE INTO calendar_alarm(event_id,account_id,first,next,until)
             VALUES(?1,?2,?3,?4,?5)",
        )?
        .execute(params![id, account, t.first, t.next, t.until])?;
    } else {
        tx.prepare_cached("DELETE FROM calendar_alarm WHERE event_id=?1")?
            .execute([id])?;
    }
    Ok(())
}

pub(in crate::db::calendar) fn first(tx: &Connection, id: &str) -> Result<Option<i64>> {
    Ok(tx
        .prepare_cached("SELECT first FROM calendar_alarm WHERE event_id=?1")?
        .query_row([id], |row| row.get(0))
        .optional()?)
}

pub(in crate::db::calendar) fn record(tx: &Connection, account: i32, id: Uuid) -> Result<i64> {
    Ok(changelog::record_tx(tx, account, "Alarm", id, "updated")?)
}

pub(in crate::db::calendar) fn notify(
    conn: &Arc<Mutex<Connection>>,
    account: i32,
    state: Option<i64>,
) {
    if let Some(db) = super::index_push(conn) {
        if let Some(state) = state {
            let _ = db.push.send(StateChange::single(
                account,
                "Alarm".into(),
                state.to_string(),
            ));
        }
        db.wake.notify_one();
    }
}

pub(in crate::db::calendar) struct Write {
    pub state: Option<i64>,
    pub event: Option<i64>,
    wake: bool,
    refresh: bool,
}

impl Write {
    pub(in crate::db::calendar) fn new(
        tx: &Connection,
        account: i32,
        id: &str,
        previous: Option<i64>,
        retry: bool,
        ready: bool,
    ) -> Result<Self> {
        let current = first(tx, id)?;
        let now = Utc::now().timestamp_millis();
        // A DAV edit can silence a ringing alarm. A replacement already due
        // will instead be announced by the timer.
        let state = if previous.is_some_and(|at| at <= now) && current.is_none_or(|at| at > now) {
            Some(record(tx, account, id.parse()?)?)
        } else {
            None
        };
        let wake = previous.is_some() || current.is_some();
        Ok(Self {
            state,
            event: None,
            wake,
            refresh: retry || (wake && !ready),
        })
    }

    pub fn committed(self, conn: Arc<Mutex<Connection>>, account: i32) {
        if let (Some(event), Some(alarm)) = (self.event, self.state) {
            super::index_ready(&conn, account, (event, alarm));
        } else if self.wake || self.state.is_some() {
            notify(&conn, account, self.state);
        }
        if self.refresh {
            super::refresh(conn, account);
        }
    }
}

/// Check the version even when no client opens a calendar after an upgrade.
/// `again` works everything out anew, for a clock that was set back.
pub(crate) async fn resume(db: &Db, again: bool) -> Result<()> {
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let accounts = {
            let db = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
            db.prepare("SELECT DISTINCT account_id FROM calendar_events")?
                .query_map([], |row| row.get::<_, i32>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for account in accounts {
            let range = {
                let db = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
                if again {
                    super::invalidate(&db, account)?;
                }
                super::window(&db, account)?
            };
            if !range.ready || range.retry_at.is_some() {
                super::refresh(conn.clone(), account);
            }
        }
        Ok(())
    })
    .await?
}

pub(crate) fn ready(conn: &Connection, account: i32) -> Result<bool> {
    Ok(super::window(conn, account)?.ready)
}

pub(crate) struct Document {
    pub id: String,
    pub account: i32,
    pub data: String,
    pub zone: Option<String>,
    participation: Result<ParticipationByItem>,
}

impl Document {
    /// One at a time: a document can be a megabyte.
    pub fn read(db: &Connection, account: i32, id: &str) -> Result<Option<Self>> {
        let stored = db
            .prepare_cached(
                "SELECT e.data,COALESCE(c.timezone,a.zone),i.participation FROM calendar_events e
                 JOIN calendars c ON c.id=e.calendar_id AND c.account_id=e.account_id
                 JOIN accounts a ON a.id=e.account_id
                 LEFT JOIN calendar_item_index i ON i.event_id=e.id
                 WHERE e.id=?1 AND e.account_id=?2",
            )?
            .query_row(params![id, account], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get::<_, Option<String>>(2)?))
            })
            .optional()?;
        Ok(stored.map(|(data, zone, saved)| {
            let mut doc = Self {
                id: id.to_owned(),
                account,
                data,
                zone,
                participation: super::read_participation(saved.as_deref()),
            };
            if saved.is_none() {
                doc.participation = doc.raw().and_then(|raw| {
                    if ParticipationByItem::has_declines(&raw) {
                        super::participation(db, account, &raw)
                    } else {
                        Ok(ParticipationByItem::default())
                    }
                });
            }
            doc
        }))
    }

    pub fn alarms(&self, raw: &str, now: i64, deadline: Instant) -> Result<Alarms> {
        let participation = self
            .participation
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        alarms_for(raw, self.zone.as_deref(), participation, now, deadline)
    }

    pub fn raw(&self) -> Result<String> {
        let data = serde_json::from_str(&self.data)?;
        Ok(davproto::ical::raw_ical(&data)?
            .ok_or_else(|| anyhow::anyhow!("missing calendar document"))?
            .to_owned())
    }
}

const VISIBLE: &str = "FROM calendar_alarm r
    JOIN calendar_events e ON e.id=r.event_id AND e.account_id=r.account_id
    JOIN calendars c ON c.id=e.calendar_id AND c.account_id=r.account_id
    JOIN accounts a ON a.id=r.account_id
    JOIN calendar_item_window w ON w.account_id=r.account_id
    WHERE w.ready=1 AND c.is_visible<>0";

/// The items of which something rings, or has come due since the last pass.
pub(crate) fn candidates(
    db: &Connection,
    account: i32,
    now: i64,
    items: Option<&str>,
) -> Result<Vec<String>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT r.event_id {VISIBLE}
         AND r.account_id=?1 AND r.first<=?2 AND (r.until IS NULL OR r.until>?2 OR r.next<=?2)
         AND r.tries<?4
         AND (?3 IS NULL OR r.event_id IN (SELECT value FROM json_each(?3)))"
    ))?;
    Ok(stmt
        .query_map(params![account, now, items, TRIES], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) async fn next(db: &Db) -> Result<Option<i64>> {
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || -> Result<_> {
        let db = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        let mut stmt = db.prepare_cached(&format!(
            "SELECT MIN(at) FROM (
               SELECT MIN(r.next) AS at {VISIBLE} AND r.next IS NOT NULL
               UNION ALL SELECT MIN(until) FROM calendar_alarm WHERE next IS NULL)"
        ))?;
        Ok(stmt.query_row([], |row| row.get(0))?)
    })
    .await?
}

#[derive(Default)]
pub(crate) struct Batch {
    pub states: std::collections::BTreeMap<i32, i64>,
    pub full: bool,
}

pub(crate) async fn batch(db: &Db, now: i64) -> Result<Batch> {
    batch_with_budget(db, now, Duration::from_millis(100), LOCK_TIME).await
}

pub(crate) async fn batch_with_budget(
    db: &Db,
    now: i64,
    budget: Duration,
    total: Duration,
) -> Result<Batch> {
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || -> Result<Batch> {
        let db = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        let tx = db.unchecked_transaction()?;
        let mut result = Batch::default();
        let expired = tx.execute(
            "DELETE FROM calendar_alarm WHERE event_id IN
             (SELECT event_id FROM calendar_alarm WHERE next IS NULL AND until<=?1 LIMIT 64)",
            [now],
        )?;
        let due = tx
            .prepare_cached(&format!(
                "SELECT r.account_id,r.event_id {VISIBLE}
                 AND r.next<=?1 ORDER BY r.next LIMIT ?2"
            ))?
            .query_map(params![now, 64 - expired as i64], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<Vec<(i32, String)>>>()?;
        result.full = expired + due.len() == 64;
        let clock = Instant::now();
        for (n, (account, id)) in due.into_iter().enumerate() {
            if n > 0 && clock.elapsed() >= total {
                result.full = true;
                break;
            }
            let found = (id.parse::<Uuid>(), Document::read(&tx, account, &id)?);
            let (Ok(item), Some(doc)) = found else {
                store(&tx, account, &id, None)?;
                continue;
            };
            let deadline = Instant::now() + budget;
            let found = doc.raw().and_then(|raw| doc.alarms(&raw, now, deadline));
            let found = match found {
                Ok(found) => found,
                // As when it is written: no row, and the others still ring.
                Err(error) => {
                    tracing::warn!(%error, item = %doc.id, "cannot read calendar alarms");
                    store(&tx, doc.account, &doc.id, None)?;
                    continue;
                }
            };
            if found.timed_out {
                let tries: i64 = tx
                    .prepare_cached(
                        "UPDATE calendar_alarm SET until=NULL,tries=tries+1,
                                next=CASE WHEN tries+1<?4 THEN ?2 ELSE ?3 END
                         WHERE event_id=?1 RETURNING tries",
                    )?
                    .query_row(params![doc.id, now + RETRY, now + LATER, TRIES], |row| {
                        row.get(0)
                    })?;
                if tries == TRIES {
                    tracing::warn!(item = %doc.id, "calendar alarms take too long, tried less");
                }
                continue;
            }
            if !found.ringing.is_empty() {
                let state = record(&tx, doc.account, item)?;
                result.states.insert(doc.account, state);
            }
            let mut times = Times::from(&found, now);
            if let Some(times) = &mut times {
                times.advance();
            }
            store(&tx, doc.account, &doc.id, times)?;
        }
        tx.commit()?;
        Ok(result)
    })
    .await?
}
