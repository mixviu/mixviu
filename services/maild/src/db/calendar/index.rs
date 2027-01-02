// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use davproto::ical::{
    ParticipationByItem, Schedule, invitation::Answer, item_addresses, zone_data_version,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::calendar_occurrence::{Expanded, ExpansionStatus, MAX_OCCURRENCES, expand_until};

pub(crate) mod alarm;
pub(crate) mod item;
pub(crate) mod pim;
mod rebuild;

pub(in crate::db) fn migrate_item_index(conn: &mut Connection, had_pim_index: bool) -> Result<()> {
    let tx = conn.transaction()?;
    let has_ends: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('calendar_item_index') WHERE name='first_end')",
        [],
        |row| row.get(0),
    )?;
    if !has_ends {
        tx.execute_batch(
            "ALTER TABLE calendar_item_index ADD COLUMN first_end INTEGER;
             ALTER TABLE calendar_item_index ADD COLUMN last_end INTEGER;
             ALTER TABLE calendar_item_index ADD COLUMN span INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE calendar_item_occurrence ADD COLUMN written_start TEXT;
             ALTER TABLE calendar_item_occurrence ADD COLUMN written_duration TEXT;",
        )?;
    }
    for (table, column, declaration) in [
        ("calendar_item_index", "retry_at", "INTEGER"),
        (
            "calendar_item_index",
            "retries",
            "INTEGER NOT NULL DEFAULT 0",
        ),
        ("calendar_item_index", "participation", "TEXT"),
        ("calendar_item_index", "answer", "TEXT"),
        (
            "calendar_item_index",
            "hidden",
            "INTEGER NOT NULL DEFAULT 0",
        ),
        ("calendar_item_occurrence", "answer", "TEXT"),
        (
            "calendar_item_occurrence",
            "open_invitation",
            "INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
            [table, column],
            |row| row.get(0),
        )?;
        if !exists {
            tx.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {declaration}"),
                [],
            )?;
        }
    }
    if !had_pim_index {
        tx.execute(
            "UPDATE calendar_item_window SET ready=0, scan_after='', generation=generation+1, max_duration=0",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}

const DAY: i64 = 86_400;
const MAX_WINDOW: i64 = davproto::ical::MAX_DURATION_SECONDS;
const INDEX_BATCH: i64 = 64;
const FOREGROUND_TIME: Duration = Duration::from_millis(20);
const BATCH_TIME: Duration = if cfg!(test) {
    Duration::from_secs(60)
} else {
    FOREGROUND_TIME
};
const RETRY_TIME: Duration = if cfg!(test) {
    BATCH_TIME
} else {
    Duration::from_secs(2)
};
const RETRY_DELAY_MS: i64 = 60_000;
const MAX_RETRIES: i64 = 3;

#[derive(Debug)]
pub struct StaleCursor;

impl std::fmt::Display for StaleCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("calendar query state changed. Start again without a cursor")
    }
}

impl std::error::Error for StaleCursor {}

struct Window {
    generation: i64,
    zone_data: String,
    after: i64,
    before: i64,
    scanned: String,
    ready: bool,
    retry_due: bool,
    retry_at: Option<i64>,
    max_duration: i64,
}

#[derive(Default)]
pub struct Filter {
    pub after: Option<i64>,
    pub before: Option<i64>,
    pub person: Option<String>,
    pub calendar: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cursor {
    pub state: String,
    pub instant: i64,
    pub id: String,
    pub original_local_start: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedOccurrence {
    pub id: String,
    pub original_local_start: String,
    pub instant: i64,
    pub end: i64,
}

pub struct Page {
    pub ids: Vec<String>,
    pub total: i64,
    pub occurrences: Vec<IndexedOccurrence>,
    pub next: Option<Cursor>,
    pub state: String,
    pub pending: bool,
    pub after: i64,
    pub before: i64,
    pub recurrence_statuses: HashMap<String, String>,
    pub recurrence_limited: bool,
}

fn index_version() -> String {
    format!(
        "12/{}/{}",
        zone_data_version(),
        davproto::ical::system_zone_name().unwrap_or("")
    )
}

fn standard_window() -> (i64, i64) {
    let today = datetime::Utc::now().timestamp().div_euclid(DAY) * DAY;
    (today - 180 * DAY, today + 545 * DAY)
}

fn window_ceiling() -> (i64, i64) {
    let (after, before) = standard_window();
    (after - 3 * DAY, before + 4 * DAY)
}

fn window(conn: &Connection, account: i32) -> Result<Window> {
    let (after, before) = standard_window();
    let version = index_version();
    conn.execute(
        "INSERT OR IGNORE INTO calendar_item_window(account_id, generation, zone_data, begin_at, end_at)
         VALUES (?1, 1, ?2, ?3, ?4)",
        params![account, version, after, before],
    )?;
    let range = read_window(conn, account)?;
    if range.zone_data == version {
        return Ok(range);
    }
    invalidate(conn, account)?;
    // Older versions could put the index arbitrarily far from today.
    let (floor, ceiling) = window_ceiling();
    let (after, before) = if matches!(
        range.zone_data.split_once('/'),
        Some(("3" | "4" | "5" | "6" | "7" | "8" | "9" | "10" | "11", _))
    ) || (range.after >= floor && range.before <= ceiling)
    {
        (range.after, range.before)
    } else {
        (after, before)
    };
    conn.execute(
        "UPDATE calendar_item_window SET zone_data = ?2, begin_at = ?3, end_at = ?4 WHERE account_id = ?1",
        params![account, version, after, before],
    )?;
    read_window(conn, account)
}

fn read_window(conn: &Connection, account: i32) -> Result<Window> {
    Ok(conn.query_row(
        "SELECT generation, zone_data, begin_at, end_at, scan_after, ready, max_duration,
          (SELECT MIN(i.retry_at) FROM calendar_item_index i JOIN calendar_events e ON e.id=i.event_id
           WHERE e.account_id=?1 AND i.generation=w.generation AND i.expansion='timedOut')
         FROM calendar_item_window w WHERE account_id = ?1",
        [account],
        |row| {
            let retry_at: Option<i64> = row.get(7)?;
            Ok(Window {
                generation: row.get(0)?,
                zone_data: row.get(1)?,
                after: row.get(2)?,
                before: row.get(3)?,
                scanned: row.get(4)?,
                ready: row.get(5)?,
                max_duration: row.get(6)?,
                retry_due: retry_at.is_some_and(|at| at <= datetime::Utc::now().timestamp_millis()),
                retry_at,
            })
        },
    )?)
}

pub(super) fn invalidate(conn: &Connection, account: i32) -> Result<()> {
    conn.execute(
        "UPDATE calendar_item_window SET generation = generation + 1, scan_after = '',
                ready = 0, max_duration = 0 WHERE account_id = ?1",
        [account],
    )?;
    Ok(())
}

pub(super) fn write(
    tx: &Connection,
    account: i32,
    calendar: &str,
    id: &str,
    raw: &str,
    zone: Option<&str>,
) -> Result<alarm::Write> {
    let window = window(tx, account)?;
    let previous = alarm::first(tx, id)?;
    let retry = write_window(tx, account, calendar, id, raw, zone, &window)?;
    alarm::Write::new(tx, account, id, previous, retry, window.ready)
}

fn address(value: &str) -> String {
    let value = value.trim().to_lowercase();
    value.strip_prefix("mailto:").unwrap_or(&value).to_owned()
}

fn write_window(
    tx: &Connection,
    account: i32,
    calendar: &str,
    id: &str,
    raw: &str,
    zone: Option<&str>,
    window: &Window,
) -> Result<bool> {
    let participation = participation(tx, account, raw)?;
    let built = prepare(raw, zone, window, None, participation);
    let timed_out = built.timed_out();
    write_prepared(tx, account, calendar, id, window, built)?;
    Ok(timed_out)
}

/// Stands in `calendar_item_person` for guests that could not be read.
/// `address` lower-cases, so no guest and no query can have this address.
const UNKNOWN_GUESTS: &str = "UNKNOWN";

fn participation(conn: &Connection, account: i32, raw: &str) -> Result<ParticipationByItem> {
    ParticipationByItem::read(raw, |mut addresses| {
        let email: String = conn
            .prepare_cached("SELECT email FROM accounts WHERE id=?1")?
            .query_row([account], |row| row.get(0))?;
        let primary = crate::smtp::envelope::mailbox_addresses(&email.to_lowercase());
        let mut ranks = HashMap::new();
        for (rank, email) in primary.iter().enumerate() {
            if addresses.remove(email.as_str()) {
                ranks.insert(email.clone(), rank);
            }
        }
        for alias in
            crate::props::aliases::calendar_aliases(conn, addresses.into_iter(), &primary[0])?
        {
            ranks.insert(alias.to_owned(), primary.len());
        }
        Ok(ranks)
    })
}

struct Prepared {
    alarm: Option<alarm::Times>,
    expanded: Option<(bool, Expanded)>,
    pim: Option<pim::Projection>,
    /// `None` when the item's guests could not be read.
    people: Option<Vec<String>>,
    participation: ParticipationByItem,
    answer: Option<Answer>,
    hidden: bool,
}

impl Prepared {
    fn timed_out(&self) -> bool {
        self.expanded
            .as_ref()
            .is_some_and(|(_, expanded)| expanded.status == ExpansionStatus::TimedOut)
    }
}

fn prepare(
    raw: &str,
    zone: Option<&str>,
    window: &Window,
    deadline: Option<Instant>,
    participation: ParticipationByItem,
) -> Prepared {
    let people = item_addresses(raw).ok();
    let mut pim = None;
    let mut answer = None;
    let mut hidden = false;
    let expanded = Schedule::read_for(raw, zone, &participation)
        .ok()
        .map(|schedule| {
            answer = schedule.participation.answer;
            hidden = schedule.event
                && (schedule.cancelled
                    || (schedule.detached || schedule.participation.declined)
                        && !schedule.unread_change
                        && !schedule
                            .changes
                            .iter()
                            .any(|change| !change.cancelled && !change.participation.declined));
            let deadline = deadline.unwrap_or_else(|| Instant::now() + BATCH_TIME);
            let (projection, status) = pim::project(&schedule, deadline);
            pim = projection;
            let mut expanded = expand_until(
                &schedule,
                window.after,
                window.before,
                MAX_OCCURRENCES,
                deadline,
            );
            if status == ExpansionStatus::TimedOut
                || status != ExpansionStatus::Complete
                    && expanded.status != ExpansionStatus::TimedOut
            {
                expanded.status = status;
            }
            (schedule.event, expanded)
        });
    Prepared {
        alarm: alarm::prepare(raw, zone, deadline, &participation),
        expanded,
        people,
        pim,
        participation,
        answer,
        hidden,
    }
}

fn write_prepared(
    tx: &Connection,
    account: i32,
    calendar: &str,
    id: &str,
    window: &Window,
    built: Prepared,
) -> Result<()> {
    alarm::store(tx, account, id, built.alarm)?;
    let status = built
        .expanded
        .as_ref()
        .map_or(ExpansionStatus::UnsupportedRule, |(_, found)| found.status);
    tx.execute(
        "DELETE FROM calendar_item_occurrence WHERE event_id = ?1",
        [id],
    )?;
    tx.execute("DELETE FROM calendar_item_person WHERE event_id = ?1", [id])?;
    pim::write(tx, account, id, window.generation, built.pim)?;
    let mut duration = 0;
    let mut ends: Option<(i64, i64)> = None;
    if let Some((event, expanded)) = built.expanded {
        let mut insert = tx.prepare_cached(
            "INSERT INTO calendar_item_occurrence(event_id, original, account_id, generation, calendar_id,
                 instant, end_at, written_start, written_duration, answer, open_invitation)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        for occurrence in expanded.occurrences {
            insert.execute(params![
                id,
                occurrence.original_local_start,
                account,
                window.generation,
                calendar,
                occurrence.instant,
                occurrence.end,
                event.then(|| occurrence.start.json().to_string()),
                occurrence.duration,
                occurrence.answer.and_then(Answer::label),
                occurrence.open_invitation
            ])?;
            duration = duration.max(occurrence.end.saturating_sub(occurrence.instant));
            if event {
                ends = Some(
                    ends.map_or((occurrence.end, occurrence.end), |(first, last)| {
                        (first.min(occurrence.end), last.max(occurrence.end))
                    }),
                );
            }
        }
    }
    if duration > window.max_duration {
        tx.execute(
            "UPDATE calendar_item_window SET max_duration = MAX(max_duration, ?2) WHERE account_id = ?1",
            params![account, duration],
        )?;
    }
    let mut insert = tx.prepare_cached(
        "INSERT OR IGNORE INTO calendar_item_person(event_id, address, account_id) VALUES (?1, ?2, ?3)",
    )?;
    if built.people.is_none() {
        insert.execute(params![id, UNKNOWN_GUESTS, account])?;
    }
    for person in built.people.into_iter().flatten() {
        let address = address(&person);
        if !address.is_empty() {
            insert.execute(params![id, address, account])?;
        }
    }
    tx.execute(
        "INSERT INTO calendar_item_index(event_id, generation, expansion, first_end, last_end, span,
             retry_at, participation, answer, hidden)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, CASE WHEN ?3='timedOut' THEN 0 END, ?7, ?8, ?9) ON CONFLICT(event_id) DO UPDATE SET
         generation = excluded.generation, expansion = excluded.expansion, first_end = excluded.first_end,
         last_end = excluded.last_end, span = excluded.span, retry_at = excluded.retry_at, retries = 0,
         participation = excluded.participation, answer = excluded.answer, hidden = excluded.hidden",
        params![id, window.generation, serde_json::to_value(status)?.as_str(),
            ends.map(|(first, _)| first), ends.map(|(_, last)| last), duration,
            built.participation.encode()?,
            built.answer.and_then(Answer::label), built.hidden],
    )?;
    Ok(())
}

fn ensure_window(tx: &Connection, account: i32, filter: &Filter) -> Result<Window> {
    let mut range = window(tx, account)?;
    let (floor, ceiling) = window_ceiling();
    let (from, to) = query_bounds(&range, filter);
    let after = range.after.min(from);
    let before = range.before.max(to);
    if range.ready
        && (after != range.after || before != range.before)
        && after >= floor
        && before <= ceiling
        && before - after <= MAX_WINDOW
    {
        invalidate(tx, account)?;
        tx.execute(
            "UPDATE calendar_item_window SET zone_data = ?2, begin_at = ?3, end_at = ?4 WHERE account_id = ?1",
            params![account, range.zone_data, after, before],
        )?;
        range = read_window(tx, account)?;
    }
    Ok(range)
}

fn query_bounds(range: &Window, filter: &Filter) -> (i64, i64) {
    let after = filter.after.unwrap_or_else(|| {
        filter
            .before
            .filter(|before| *before <= range.after)
            .map_or(range.after, |before| before.saturating_sub(MAX_WINDOW))
    });
    let before = filter.before.unwrap_or_else(|| {
        filter
            .after
            .filter(|after| *after >= range.before)
            .map_or(range.before, |after| after.saturating_add(MAX_WINDOW))
    });
    (after, before)
}

#[cfg(test)]
fn scan_batch(
    conn: &Connection,
    account: i32,
    range: &Window,
    deadline: Instant,
    mut expired: impl FnMut() -> bool,
) -> Result<()> {
    let source = rebuild::read(conn, account, range, 0, &mut expired)?;
    let built = rebuild::build(source, range, deadline, expired);
    rebuild::apply(conn, account, range, built, deadline)?;
    Ok(())
}

type RefreshKey = (usize, i32);
static REFRESHING: LazyLock<Mutex<HashSet<RefreshKey>>> = LazyLock::new(Mutex::default);
static RETRY_WAKES: LazyLock<Mutex<HashSet<RefreshKey>>> = LazyLock::new(Mutex::default);
#[derive(Clone)]
struct IndexPush {
    conn: Weak<Mutex<Connection>>,
    push: crate::jmap::StateChannels,
    wake: Arc<tokio::sync::Notify>,
}
static INDEX_PUSH: LazyLock<Mutex<Vec<IndexPush>>> = LazyLock::new(Mutex::default);

pub(crate) fn set_index_push(db: &crate::db::Db, push: crate::jmap::StateChannels) {
    if let Ok(mut connections) = INDEX_PUSH.lock() {
        let conn = Arc::downgrade(&db.conn);
        connections.retain(|old| old.conn.strong_count() > 0 && !old.conn.ptr_eq(&conn));
        connections.push(IndexPush {
            conn,
            push,
            wake: db.scheduled_wake.clone(),
        });
    }
}

fn index_push(conn: &Arc<Mutex<Connection>>) -> Option<IndexPush> {
    let conn = Arc::downgrade(conn);
    INDEX_PUSH
        .lock()
        .ok()?
        .iter()
        .find(|db| db.conn.ptr_eq(&conn))
        .cloned()
}

fn index_ready(conn: &Arc<Mutex<Connection>>, account: i32, (event, alarm): (i64, i64)) {
    if let Some(db) = index_push(conn) {
        let mut change =
            crate::jmap::StateChange::single(account, "CalendarEvent".into(), event.to_string());
        change.changed.insert("Alarm".into(), alarm.to_string());
        let _ = db.push.send(change);
        db.wake.notify_one();
    }
}

struct Refresh(Option<RefreshKey>);

impl Refresh {
    fn claim(conn: &Arc<Mutex<Connection>>, account: i32) -> Option<Self> {
        let key = (Arc::as_ptr(conn) as usize, account);
        REFRESHING.lock().ok()?.insert(key).then(|| Self(Some(key)))
    }

    fn finish(&mut self) {
        if let Some(key) = self.0.take()
            && let Ok(mut active) = REFRESHING.lock()
        {
            active.remove(&key);
        }
    }
}

impl Drop for Refresh {
    fn drop(&mut self) {
        self.finish();
    }
}

fn schedule_retry(conn: &Arc<Mutex<Connection>>, account: i32, at: Option<i64>) {
    let Some(at) = at else { return };
    let key = (Arc::as_ptr(conn) as usize, account);
    if !RETRY_WAKES.lock().is_ok_and(|mut wakes| wakes.insert(key)) {
        return;
    }
    let conn = Arc::downgrade(conn);
    let delay = at
        .saturating_sub(datetime::Utc::now().timestamp_millis())
        .max(0) as u64;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(delay)).await;
        if let Ok(mut wakes) = RETRY_WAKES.lock() {
            wakes.remove(&key);
        }
        if let Some(conn) = conn.upgrade() {
            refresh(conn, account);
        }
    });
}

pub(crate) fn refresh(conn: Arc<Mutex<Connection>>, account: i32) {
    let Some(mut refresh) = Refresh::claim(&conn, account) else {
        return;
    };
    tokio::spawn(async move {
        let worker = tokio::task::spawn_blocking(move || -> Result<()> {
            let retry_before = datetime::Utc::now().timestamp_millis();
            loop {
                let (range, source) = {
                    let db = conn
                        .lock()
                        .map_err(|error| anyhow::anyhow!("lock error: {error}"))?;
                    let deadline = Instant::now() + BATCH_TIME;
                    let range = window(&db, account)?;
                    if range.ready && !range.retry_due {
                        // Release the claim before another writer can invalidate this window.
                        refresh.finish();
                        schedule_retry(&conn, account, range.retry_at);
                        return Ok(());
                    }
                    let source = rebuild::read(&db, account, &range, retry_before, || {
                        Instant::now() >= deadline
                    })?;
                    if range.ready && source.is_empty() {
                        refresh.finish();
                        schedule_retry(&conn, account, range.retry_at);
                        return Ok(());
                    }
                    (range, source)
                };
                let deadline = Instant::now() + if range.ready { RETRY_TIME } else { BATCH_TIME };
                let built = rebuild::build(source, &range, deadline, || Instant::now() >= deadline);
                let state = {
                    let conn = conn
                        .lock()
                        .map_err(|error| anyhow::anyhow!("lock error: {error}"))?;
                    let deadline = Instant::now() + BATCH_TIME;
                    let tx = conn.unchecked_transaction()?;
                    let state = if rebuild::apply(&tx, account, &range, built, deadline)? {
                        let state = super::super::changelog::record_tx(
                            &tx,
                            account,
                            "CalendarEvent",
                            uuid::Uuid::nil(),
                            "indexReady",
                        )?;
                        let alarm = alarm::record(&tx, account, uuid::Uuid::nil())?;
                        Some((state, alarm))
                    } else {
                        None
                    };
                    tx.commit()?;
                    state
                };
                if let Some(state) = state {
                    index_ready(&conn, account, state);
                }
                std::thread::yield_now();
            }
        })
        .await;
        match worker {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(account, %error, "calendar index rebuild failed"),
            Err(error) => tracing::warn!(account, %error, "calendar index rebuild worker failed"),
        }
    });
}

pub async fn query_index(
    conn: &Arc<Mutex<Connection>>,
    account: i32,
    filter: Filter,
    cursor: Option<Cursor>,
    position: u64,
    limit: usize,
) -> Result<Page> {
    if let (Some(after), Some(before)) = (filter.after, filter.before) {
        ensure!(
            after < before && before.saturating_sub(after) <= MAX_WINDOW,
            "calendar window must be within 732 days"
        );
    }
    let worker_conn = Arc::clone(conn);
    let (page, rebuild) = tokio::task::spawn_blocking(move || {
        let conn = worker_conn
            .lock()
            .map_err(|error| anyhow::anyhow!("lock error: {error}"))?;
        let deadline = Instant::now() + BATCH_TIME;
        let tx = conn.unchecked_transaction()?;
        let range = ensure_window(&tx, account, &filter)?;
        let page = read_page(
            &tx,
            account,
            &range,
            &filter,
            cursor.as_ref(),
            (position, limit),
            deadline,
        )?;
        let rebuild = range.retry_due
            || !range.ready
                && (page.pending || page.after < range.after || page.before > range.before);
        tx.commit()?;
        Ok::<_, anyhow::Error>((page, rebuild))
    })
    .await??;
    if rebuild {
        refresh(Arc::clone(conn), account);
    }
    Ok(page)
}

fn read_page(
    conn: &Connection,
    account: i32,
    range: &Window,
    filter: &Filter,
    cursor: Option<&Cursor>,
    (position, limit): (u64, usize),
    deadline: Instant,
) -> Result<Page> {
    let (after, before) = query_bounds(range, filter);
    let events_state = super::super::changelog::current_state_conn(conn, account, "CalendarEvent")?;
    let cal_state = super::super::changelog::current_state_conn(conn, account, "Calendar")?;
    let state = format!("{events_state}/{cal_state}/{}", range.generation);
    ensure!(
        cursor.is_none_or(|cursor| cursor.state == state),
        StaleCursor
    );
    let indexed = filter.after.is_some() || filter.before.is_some() || filter.person.is_some();
    let mut page = Page {
        ids: Vec::new(),
        total: 0,
        occurrences: Vec::new(),
        next: None,
        state,
        pending: !range.ready && (indexed || range.generation > 1),
        after,
        before,
        recurrence_statuses: HashMap::new(),
        recurrence_limited: false,
    };
    let limit = limit.min(MAX_OCCURRENCES);
    if after < range.after || before > range.before {
        page.pending = false;
        return read_outside_window(
            conn,
            account,
            filter,
            cursor,
            (position, limit),
            deadline,
            page,
        );
    }
    if page.pending && indexed {
        return Ok(page);
    }
    let sql_limit = limit as i64 + 1;
    let offset = i64::try_from(position).unwrap_or(i64::MAX);
    let calendar = filter.calendar.as_deref();
    let person = filter.person.as_deref().map(address);
    page.recurrence_limited = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM calendar_item_index i JOIN calendar_events e ON e.id = i.event_id
         WHERE i.generation = ?1 AND i.expansion IN ('limit', 'timedOut', 'unsupportedRule', 'unknownZone') AND e.account_id = ?2
         AND (?3 IS NULL OR e.calendar_id = ?3)
         AND (?4 IS NULL OR EXISTS (SELECT 1 FROM calendar_item_person p
              WHERE p.event_id = e.id AND p.account_id = e.account_id AND p.address IN (?4, ?5))))",
        params![range.generation, account, calendar, person, UNKNOWN_GUESTS], |row| row.get(0),
    )?;
    if filter.after.is_none() && filter.before.is_none() {
        let source = if person.is_some() {
            "calendar_item_person p JOIN calendar_events e ON e.id = p.event_id
             LEFT JOIN calendar_item_index i ON i.event_id=e.id
             WHERE p.account_id = ?1 AND e.account_id = ?1 AND p.address = ?3
               AND COALESCE(i.hidden,0)=0 AND (?2 IS NULL OR e.calendar_id = ?2)"
        } else {
            "calendar_events e WHERE e.account_id = ?1 AND (?2 IS NULL OR e.calendar_id = ?2) AND ?3 IS NULL"
        };
        page.total = conn.query_row(
            &format!("SELECT COUNT(*) FROM {source}"),
            params![account, calendar, person],
            |row| row.get(0),
        )?;
        let mut statement = conn.prepare_cached(&format!(
            "SELECT e.id, COALESCE(unixepoch(e.start_dt), -9223372036854775808) AS instant FROM {source}
             AND (COALESCE(unixepoch(e.start_dt), -9223372036854775808), e.id) > (?4, ?5)
             ORDER BY instant, e.id LIMIT ?6 OFFSET ?7",
        ))?;
        let rows = statement
            .query_map(
                params![
                    account,
                    calendar,
                    person,
                    cursor.map_or(i64::MIN, |c| c.instant),
                    cursor.map_or("", |c| c.id.as_str()),
                    sql_limit,
                    offset,
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.len() > limit {
            if let Some((id, instant)) = rows.iter().take(limit).last() {
                page.next = Some(Cursor {
                    instant: *instant,
                    id: id.clone(),
                    original_local_start: String::new(),
                    state: page.state.clone(),
                });
            }
        }
        page.ids = rows.into_iter().take(limit).map(|(id, _)| id).collect();
        page.recurrence_statuses =
            read_statuses(conn, account, page.ids.iter().map(String::as_str))?;
        return Ok(page);
    }
    ensure!(after < before, "calendar query start must precede end");
    let earliest = after.saturating_sub(range.max_duration);
    let filter_sql = "o.account_id = ?1 AND o.generation = ?2 AND o.instant >= ?3 AND o.instant < ?4
        AND (o.instant >= ?5 OR o.end_at > ?5) AND (?6 IS NULL OR o.calendar_id = ?6)
        AND (?7 IS NULL OR EXISTS (SELECT 1 FROM calendar_item_person p WHERE p.event_id = o.event_id AND p.account_id = o.account_id AND p.address = ?7))";
    page.total = conn.query_row(
        &format!("SELECT COUNT(*) FROM calendar_item_occurrence o WHERE {filter_sql}"),
        params![
            account,
            range.generation,
            earliest,
            before,
            after,
            calendar,
            person
        ],
        |row| row.get(0),
    )?;
    let mut statement = conn.prepare_cached(&format!(
        "SELECT o.event_id, o.original, o.instant, o.end_at FROM calendar_item_occurrence o WHERE {filter_sql}
         AND (o.instant, o.event_id, o.original) > (?8, ?9, ?10)
         ORDER BY o.instant, o.event_id, o.original LIMIT ?11 OFFSET ?12",
    ))?;
    page.occurrences = statement
        .query_map(
            params![
                account,
                range.generation,
                earliest,
                before,
                after,
                calendar,
                person,
                cursor.map_or(i64::MIN, |c| c.instant),
                cursor.map_or("", |c| c.id.as_str()),
                cursor.map_or("", |c| c.original_local_start.as_str()),
                sql_limit,
                offset,
            ],
            |row| {
                Ok(IndexedOccurrence {
                    id: row.get(0)?,
                    original_local_start: row.get(1)?,
                    instant: row.get(2)?,
                    end: row.get(3)?,
                })
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    if page.occurrences.len() > limit {
        page.occurrences.truncate(limit);
        if let Some(last) = page.occurrences.last() {
            page.next = Some(Cursor {
                instant: last.instant,
                id: last.id.clone(),
                original_local_start: last.original_local_start.clone(),
                state: page.state.clone(),
            });
        }
    }
    let mut seen = HashSet::new();
    page.ids = page
        .occurrences
        .iter()
        .filter_map(|o| seen.insert(&o.id).then(|| o.id.clone()))
        .collect();
    page.recurrence_statuses = read_statuses(conn, account, page.ids.iter().map(String::as_str))?;
    Ok(page)
}

fn read_outside_row(
    row: &rusqlite::Row<'_>,
    person: Option<&str>,
) -> Result<Option<(String, Option<Schedule>)>> {
    let event = super::row_to_event(row)?;
    let zone: Option<String> = row.get(10)?;
    let raw = event.document()?;
    if let Some(person) = person
        && !item_addresses(&raw)?
            .iter()
            .any(|value| address(value) == person)
    {
        return Ok(None);
    }
    let saved: Option<String> = row.get(11)?;
    // A pre-upgrade row may need alias resolution before it can be expanded.
    if saved.is_none() && ParticipationByItem::has_declines(&raw) {
        return Ok(Some((event.id, None)));
    }
    let participation = read_participation(saved.as_deref())?;
    Ok(Some((
        event.id,
        Some(Schedule::read_for(&raw, zone.as_deref(), &participation)?),
    )))
}

fn read_participation(value: Option<&str>) -> Result<ParticipationByItem> {
    Ok(value
        .map(ParticipationByItem::decode)
        .transpose()?
        .unwrap_or_default())
}

fn read_outside_window(
    conn: &Connection,
    account: i32,
    filter: &Filter,
    cursor: Option<&Cursor>,
    (position, limit): (u64, usize),
    deadline: Instant,
    mut page: Page,
) -> Result<Page> {
    let mut stmt = conn.prepare_cached(
        "SELECT e.id, e.calendar_id, e.account_id, e.uid, e.data, e.title,
                e.start_dt, e.end_dt, e.updated_at, NULL, COALESCE(c.timezone,a.zone), i.participation
         FROM calendar_events e JOIN calendars c ON c.id = e.calendar_id AND c.account_id = e.account_id
         JOIN accounts a ON a.id=e.account_id
         LEFT JOIN calendar_item_index i ON i.event_id=e.id
         WHERE e.account_id = ?1 AND (?2 IS NULL OR e.calendar_id = ?2)",
    )?;
    let mut rows = stmt.query(params![account, filter.calendar])?;
    let person = filter.person.as_deref().map(address);
    let mut occurrences = BTreeMap::new();
    let position = usize::try_from(position).unwrap_or(usize::MAX);
    let page_end = position.saturating_add(limit);
    let mut limited = false;
    let anchor = cursor.map(|cursor| {
        (
            cursor.instant,
            cursor.id.as_str(),
            cursor.original_local_start.as_str(),
        )
    });
    loop {
        if Instant::now() >= deadline {
            limited = true;
            break;
        }
        let Some(row) = rows.next()? else { break };
        let (id, schedule) = match read_outside_row(row, person.as_deref()) {
            Ok(Some((id, Some(schedule)))) => (id, schedule),
            Ok(Some((_, None))) => {
                page.pending = true;
                page.total = 0;
                return Ok(page);
            }
            Ok(None) => continue,
            Err(_) => {
                limited = true;
                continue;
            }
        };
        let found = expand_until(
            &schedule,
            page.after,
            page.before,
            MAX_OCCURRENCES,
            deadline,
        );
        limited |= matches!(
            found.status,
            ExpansionStatus::Limit | ExpansionStatus::TimedOut | ExpansionStatus::UnknownZone
        );
        page.total += found.occurrences.len() as i64;
        for occurrence in found.occurrences {
            let original = occurrence.original_local_start;
            let key = (occurrence.instant, id.as_str(), original.as_str());
            if anchor.is_some_and(|anchor| key <= anchor) {
                continue;
            }
            occurrences.insert(
                (occurrence.instant, id.clone(), original.clone()),
                (
                    IndexedOccurrence {
                        id: id.clone(),
                        original_local_start: original,
                        instant: occurrence.instant,
                        end: occurrence.end,
                    },
                    found.status,
                ),
            );
            if occurrences.len() > page_end.saturating_add(1) {
                occurrences.pop_last();
            }
        }
    }
    let more = occurrences.len() > page_end;
    for (occurrence, status) in occurrences.into_values().skip(position).take(limit) {
        if !page.recurrence_statuses.contains_key(&occurrence.id) {
            page.ids.push(occurrence.id.clone());
            if let serde_json::Value::String(status) = serde_json::to_value(status)? {
                page.recurrence_statuses
                    .insert(occurrence.id.clone(), status);
            }
        }
        page.occurrences.push(occurrence);
    }
    page.recurrence_limited = limited;
    if more
        && !limited
        && let Some(last) = page.occurrences.last()
    {
        page.next = Some(Cursor {
            state: page.state.clone(),
            instant: last.instant,
            id: last.id.clone(),
            original_local_start: last.original_local_start.clone(),
        });
    }
    Ok(page)
}

fn read_statuses<'a>(
    conn: &Connection,
    account: i32,
    ids: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, String>> {
    let mut result = HashMap::new();
    let mut stmt = conn.prepare_cached(
        "SELECT i.expansion FROM calendar_item_index i JOIN calendar_item_window w ON w.account_id = ?1
         JOIN calendar_events e ON e.id = i.event_id AND e.account_id = w.account_id
         WHERE i.event_id = ?2 AND i.generation = w.generation AND w.zone_data = ?3",
    )?;
    let version = index_version();
    for id in ids {
        if let Some(status) = stmt
            .query_row(params![account, id, version], |row| row.get::<_, String>(0))
            .optional()?
        {
            result.insert(id.to_owned(), status);
        }
    }
    Ok(result)
}

pub async fn statuses(
    conn: &Arc<Mutex<Connection>>,
    account: i32,
    ids: Vec<String>,
) -> Result<HashMap<String, String>> {
    let conn = Arc::clone(conn);
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|error| anyhow::anyhow!("lock error: {error}"))?;
        read_statuses(&conn, account, ids.iter().map(String::as_str))
    })
    .await?
}

#[cfg(test)]
#[test]
fn calendar_rebuild_stops_and_resumes_at_finished_rows_preserving_legacy_bytes() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(super::super::SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO accounts(id,email,password) VALUES(1,'a@example.org','unused')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO calendars(id,account_id,name) VALUES('test',1,'Test')",
        [],
    )
    .unwrap();
    for id in ["a", "b"] {
        conn.execute(
            "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data,start_dt,updated_at)
             VALUES(?1,'test',1,?1,'{}','2026-12-24 18:00:00','2026-12-01 12:00:00')",
            [id],
        )
        .unwrap();
    }
    let read = |id| {
        conn.query_row(
            "SELECT data FROM calendar_events WHERE id = ?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
    };
    let doc = |id| {
        davproto::ical::event_to_ics(
            id,
            None,
            super::parse_stored_dt("2026-12-24 18:00:00"),
            None,
            super::parse_stored_dt("2026-12-01 12:00:00"),
            &serde_json::json!({}),
        )
        .unwrap()
    };
    let mut ticks = 0;
    let deadline = Instant::now() + Duration::from_secs(1);
    let range = window(&conn, 1).unwrap();
    scan_batch(&conn, 1, &range, deadline, || {
        ticks += 1;
        ticks > 2
    })
    .unwrap();
    let range = read_window(&conn, 1).unwrap();
    assert!(!range.ready);
    assert_eq!(range.scanned, "a");
    let data = serde_json::from_str(&read("a")).unwrap();
    assert_eq!(davproto::ical::raw_ical(&data).unwrap().unwrap(), doc("a"));
    assert_eq!(read("b"), "{}");
    scan_batch(&conn, 1, &range, deadline, || false).unwrap();
    assert!(read_window(&conn, 1).unwrap().ready);
    let data = serde_json::from_str(&read("b")).unwrap();
    assert_eq!(davproto::ical::raw_ical(&data).unwrap().unwrap(), doc("b"));
}

#[cfg(test)]
#[test]
fn calendar_document_support_change_invalidates_existing_index() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(super::super::SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO accounts(id,email,password) VALUES(1,'a@example.org','unused')",
        [],
    )
    .unwrap();
    let (after, before) = standard_window();
    conn.execute(
        "INSERT INTO calendar_item_window(account_id,generation,zone_data,begin_at,end_at,scan_after,ready)
         VALUES(1,5,?1,?2,?3,'last',1)",
        params![format!("3/{}", zone_data_version()), after, before],
    ).unwrap();
    let updated = window(&conn, 1).unwrap();
    assert_eq!(updated.generation, 6);
    assert!(!updated.ready);
    assert!(updated.scanned.is_empty());
    assert_eq!((updated.after, updated.before), (after, before));
}

#[cfg(test)]
#[test]
fn calendar_expired_batch_still_finishes_one_series_with_its_own_budget() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(super::super::SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO accounts(id,email,password) VALUES(1,'a@example.org','unused')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO calendars(id,account_id,name) VALUES('test',1,'Test')",
        [],
    )
    .unwrap();
    let range = window(&conn, 1).unwrap();
    let start = datetime::DateTime::<datetime::Utc>::from_timestamp(range.after, 0).unwrap();
    let raw = format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART:{}\r\nRRULE:FREQ=DAILY;COUNT=2\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        start.format("%Y%m%dT%H%M%SZ")
    );
    conn.execute("INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES('a','test',1,'a',?1)",
        [serde_json::json!({davproto::ical::RAW_ICAL_KEY: raw}).to_string()]).unwrap();
    scan_batch(&conn, 1, &range, Instant::now(), || true).unwrap();
    let range = read_window(&conn, 1).unwrap();
    assert_eq!(range.scanned, "a");
    assert!(!range.ready);
    let count: i64 = conn
        .query_row("SELECT count(*) FROM calendar_item_occurrence", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(count, 2);
    assert_eq!(
        read_statuses(&conn, 1, ["a"].into_iter()).unwrap()["a"],
        "complete"
    );
}

#[cfg(test)]
#[tokio::test]
async fn calendar_zone_write_returns_while_the_account_rebuild_is_pending() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(super::super::SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO accounts(id,email,password) VALUES(1,'a@example.org','unused')",
        [],
    )
    .unwrap();
    let id = uuid::Uuid::new_v4();
    conn.execute(
        "INSERT INTO calendars(id,account_id,name) VALUES(?1,1,'Test')",
        [id.to_string()],
    )
    .unwrap();
    let range = window(&conn, 1).unwrap();
    let conn = Arc::new(Mutex::new(conn));
    let active = Refresh::claim(&conn, 1).unwrap();
    assert!(
        super::update_calendar(&conn, 1, id, &serde_json::json!({"timezone":"Asia/Tokyo"}))
            .await
            .unwrap()
    );
    let filter = Filter {
        after: Some(range.after),
        before: Some(range.after + DAY),
        ..Filter::default()
    };
    assert!(
        query_index(&conn, 1, filter, None, 0, 10)
            .await
            .unwrap()
            .pending
    );
    assert!(Refresh::claim(&conn, 1).is_none());
    drop(active);
    assert!(Refresh::claim(&conn, 1).is_some());
}

#[cfg(test)]
#[tokio::test]
async fn calendar_outside_window_reads_documents_while_zone_rebuild_is_pending() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(super::super::SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO accounts(id,email,password) VALUES(1,'a@example.org','unused')",
        [],
    )
    .unwrap();
    let calendar = uuid::Uuid::new_v4();
    conn.execute(
        "INSERT INTO calendars(id,account_id,name) VALUES(?1,1,'Test')",
        [calendar.to_string()],
    )
    .unwrap();
    let range = window(&conn, 1).unwrap();
    let day = range.before + 30 * DAY;
    let local = datetime::DateTime::<datetime::Utc>::from_timestamp(day, 0).unwrap();
    let raw = format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART:{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        local.format("%Y%m%dT%H%M%S")
    );
    conn.execute(
        "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES('a',?1,1,'a',?2)",
        params![
            calendar.to_string(),
            serde_json::json!({davproto::ical::RAW_ICAL_KEY: raw}).to_string()
        ],
    )
    .unwrap();
    let conn = Arc::new(Mutex::new(conn));
    let _active = Refresh::claim(&conn, 1).unwrap();
    super::update_calendar(
        &conn,
        1,
        calendar,
        &serde_json::json!({"timezone":"Asia/Tokyo"}),
    )
    .await
    .unwrap();

    let filter = Filter {
        after: Some(day - DAY),
        before: Some(day + DAY),
        ..Filter::default()
    };
    let page = query_index(&conn, 1, filter, None, 0, 10).await.unwrap();
    assert!(!page.pending);
    assert_eq!(page.ids, ["a"]);
    assert_eq!(page.occurrences[0].instant, day - 9 * 3600);

    let filter = Filter {
        after: Some(range.after),
        before: Some(range.after + DAY),
        ..Filter::default()
    };
    let page = query_index(&conn, 1, filter, None, 0, 10).await.unwrap();
    assert!(page.pending);
    assert!(page.ids.is_empty());
}

#[cfg(test)]
#[test]
fn calendar_query_joins_are_scoped_to_the_account() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(super::super::SCHEMA).unwrap();
    conn.execute_batch(
        "INSERT INTO accounts(id,email,password) VALUES
             (1,'a@example.org','unused'), (2,'b@example.org','unused');
         INSERT INTO calendars(id,account_id,name) VALUES ('ours',1,'Ours'), ('theirs',2,'Theirs');",
    ).unwrap();
    let mut range = window(&conn, 1).unwrap();
    range.ready = true;
    let day = range.before + 30 * DAY;
    let start = datetime::DateTime::<datetime::Utc>::from_timestamp(day, 0).unwrap();
    for (id, account, calendar) in [
        ("mine", 1, "ours"),
        ("other", 2, "theirs"),
        ("wrong-calendar", 1, "theirs"),
    ] {
        let raw = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{id}\r\nDTSTART:{}\r\nATTENDEE:mailto:a@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            start.format("%Y%m%dT%H%M%SZ")
        );
        conn.execute(
            "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES(?1,?2,?3,?1,?4)",
            params![id, calendar, account, serde_json::json!({davproto::ical::RAW_ICAL_KEY: raw}).to_string()],
        ).unwrap();
    }
    conn.execute_batch(
        "INSERT INTO calendar_item_person(event_id,address,account_id) VALUES
             ('mine','a@example.org',1), ('other','a@example.org',1);",
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    let person = Filter {
        person: Some("a@example.org".into()),
        ..Filter::default()
    };
    let page = read_page(&conn, 1, &range, &person, None, (0, 10), deadline).unwrap();
    assert_eq!(page.ids, ["mine"]);
    assert_eq!(page.total, 1);

    let outside = Filter {
        after: Some(day),
        before: Some(day + DAY),
        ..person
    };
    let page = read_page(&conn, 1, &range, &outside, None, (0, 10), deadline).unwrap();
    assert_eq!(page.ids, ["mine"]);
    assert_eq!(page.total, 1);
}

#[cfg(all(test, not(debug_assertions)))]
#[test]
fn calendar_outside_window_measures_one_item_at_all_document_limits() {
    use davproto::ical::{
        MAX_ALARMS, MAX_COMPONENTS, MAX_GUESTS, MAX_ITEM_BYTES, MAX_RECURRENCE_DATES,
    };
    use std::fmt::Write;

    let dir = tempfile::tempdir().unwrap();
    let conn = Connection::open(dir.path().join("accounts.sqlite")).unwrap();
    conn.execute_batch(super::super::SCHEMA).unwrap();
    conn.execute_batch(
        "INSERT INTO accounts(id,email,password) VALUES(1,'a@example.org','unused');
         INSERT INTO calendars(id,account_id,name) VALUES('test',1,'Test');",
    )
    .unwrap();
    let range = window(&conn, 1).unwrap();
    let first = range.before + 30 * DAY;
    let stamp = |instant| {
        datetime::DateTime::<datetime::Utc>::from_timestamp(instant, 0)
            .unwrap()
            .format("%Y%m%dT%H%M%S")
            .to_string()
    };
    let mut raw = String::from(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Tests//Events//EN\r\nBEGIN:VTIMEZONE\r\nTZID:Test/Custom\r\n",
    );
    let zone_parts = 96;
    let zone_dates = MAX_RECURRENCE_DATES / 2;
    for part in 0..zone_parts {
        writeln!(raw, "BEGIN:STANDARD\r\nDTSTART:{}\r\nTZOFFSETFROM:+0000\r\nTZOFFSETTO:+0000\r\nRRULE:FREQ=YEARLY\r", stamp(946_684_800 + part as i64 * 3600)).unwrap();
        for date in (part..zone_dates).step_by(zone_parts) {
            writeln!(
                raw,
                "RDATE:{}\r",
                stamp(946_684_800 + (date + zone_parts) as i64 * 3600)
            )
            .unwrap();
        }
        raw.push_str("END:STANDARD\r\n");
    }
    writeln!(raw, "END:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:max\r\nDTSTAMP:20000101T000000Z\r\nDTSTART;TZID=Test/Custom:{}\r\nDURATION:PT1H\r", stamp(first)).unwrap();
    for date in 0..MAX_RECURRENCE_DATES - zone_dates {
        writeln!(
            raw,
            "RDATE;TZID=Test/Custom:{}\r",
            stamp(first + 10 * DAY + date as i64 * 3600)
        )
        .unwrap();
    }
    for guest in 0..MAX_GUESTS {
        writeln!(
            raw,
            "ATTENDEE;CN=Guest {guest}:mailto:person{guest}@example.org\r"
        )
        .unwrap();
    }
    for _ in 0..MAX_ALARMS {
        raw.push_str("BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nDESCRIPTION:Reminder\r\nEND:VALARM\r\n");
    }
    // Pad with bounded content lines inside the master. Three components are
    // the VCALENDAR, VTIMEZONE and master VEVENT.
    let mut tail = String::from("END:VEVENT\r\n");
    for occurrence in 1..=MAX_COMPONENTS - 3 - zone_parts - MAX_ALARMS {
        let start = first + occurrence as i64 * 3600;
        writeln!(tail, "BEGIN:VEVENT\r\nUID:max\r\nDTSTAMP:20000101T000000Z\r\nRECURRENCE-ID;TZID=Test/Custom:{}\r\nDTSTART;TZID=Test/Custom:{}\r\nDTEND;TZID=Test/Custom:{}\r", stamp(start), stamp(start), stamp(start + 3600)).unwrap();
        let guests = if occurrence < 70 { MAX_GUESTS } else { 1 };
        for guest in 0..guests {
            let name = format!("Guest {guest} for occurrence {occurrence} (optional attendee)");
            writeln!(
                tail,
                "ATTENDEE;CN={name}:mailto:person{guest}@example.org\r"
            )
            .unwrap();
        }
        tail.push_str("END:VEVENT\r\n");
    }
    tail.push_str("END:VCALENDAR\r\n");
    let padding = MAX_ITEM_BYTES - raw.len() - tail.len();
    let lines = padding / 77;
    for index in 0..lines {
        let length = 68 + if index == 0 { padding % 77 } else { 0 };
        writeln!(raw, "X-TEXT:{}\r", "x".repeat(length)).unwrap();
    }
    raw.push_str(&tail);
    assert_eq!(raw.len(), MAX_ITEM_BYTES);
    assert_eq!(raw.matches("BEGIN:").count(), MAX_COMPONENTS);
    assert_eq!(raw.matches("\nRDATE").count(), MAX_RECURRENCE_DATES);
    davproto::ical::validate_item(&raw).unwrap();
    conn.execute(
        "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES('max','test',1,'max',?1)",
        [serde_json::json!({davproto::ical::RAW_ICAL_KEY: raw}).to_string()],
    ).unwrap();
    let filter = Filter {
        after: Some(first),
        before: Some(first + 32 * DAY),
        person: Some("person0@example.org".into()),
        ..Filter::default()
    };
    let conn = Mutex::new(conn);
    let conn = conn.lock().unwrap();
    let started = Instant::now();
    let page = read_page(
        &conn,
        1,
        &range,
        &filter,
        None,
        (0, 10),
        started + FOREGROUND_TIME,
    )
    .unwrap();
    eprintln!(
        "maximum item under the accounts lock: {:?}, recurrenceLimited={}",
        started.elapsed(),
        page.recurrence_limited
    );
    assert!(!page.pending);
    assert!(page.recurrence_limited || page.ids == ["max"]);
}

/// The other end of the document limits: as many lines as there may be, each
/// a guest with an address of their own, so the write has the most rows.
#[cfg(all(test, not(debug_assertions)))]
#[test]
fn calendar_write_measures_the_most_different_guests() {
    use ::props::sqlite::{JsonValuesMapping, SqliteTableMapping};
    use davproto::ical::{MAX_GUESTS, MAX_ITEM_BYTES};
    use std::fmt::Write;

    let dir = tempfile::tempdir().unwrap();
    let conn = Connection::open(dir.path().join("accounts.sqlite")).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
        .unwrap();
    conn.execute_batch(super::super::SCHEMA).unwrap();
    JsonValuesMapping::new(crate::props::aliases::namespace_name())
        .bootstrap(&conn)
        .unwrap();
    conn.execute_batch(
        "INSERT INTO accounts(id,email,password) VALUES(1,'a@example.org','unused');
         INSERT INTO calendars(id,account_id,name) VALUES('test',1,'Test');",
    )
    .unwrap();
    let range = window(&conn, 1).unwrap();
    let first = datetime::Utc::now().timestamp();
    let stamp = |instant| {
        datetime::DateTime::<datetime::Utc>::from_timestamp(instant, 0)
            .unwrap()
            .format("%Y%m%dT%H%M%SZ")
            .to_string()
    };
    let mut raw = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:guests\r\nDTSTART:{}\r\nRRULE:FREQ=DAILY;COUNT=200\r\nEND:VEVENT\r\n",
        stamp(first)
    );
    let mut people = 0;
    for occurrence in 1..=122 {
        let start = stamp(first + occurrence * DAY);
        write!(
            raw,
            "BEGIN:VEVENT\r\nUID:guests\r\nRECURRENCE-ID:{start}\r\nDTSTART:{start}\r\n"
        )
        .unwrap();
        for _ in 0..MAX_GUESTS {
            write!(
                raw,
                "ATTENDEE:mailto:guest-with-a-longer-name-{people:05}@example.org\r\n"
            )
            .unwrap();
            people += 1;
        }
        raw.push_str("END:VEVENT\r\n");
    }
    raw.push_str("END:VCALENDAR\r\n");
    assert!(raw.len() < MAX_ITEM_BYTES);
    davproto::ical::validate_item(&raw).unwrap();
    conn.execute(
        "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES('guests','test',1,'guests',?1)",
        [serde_json::json!({davproto::ical::RAW_ICAL_KEY: raw}).to_string()],
    ).unwrap();
    for pass in ["first write", "write again"] {
        let started = Instant::now();
        let tx = conn.unchecked_transaction().unwrap();
        write_window(&tx, 1, "test", "guests", &raw, None, &range).unwrap();
        tx.commit().unwrap();
        println!("{people} different guests, {pass}: {:?}", started.elapsed());
    }
    let stored: i64 = conn
        .query_row("SELECT count(*) FROM calendar_item_person", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(stored, people);
}

#[cfg(all(test, not(debug_assertions)))]
#[tokio::test]
async fn calendar_index_ten_thousand_repeating_events_under_20_ms() {
    let dir = tempfile::tempdir().unwrap();
    let conn = Connection::open(dir.path().join("accounts.sqlite")).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
        .unwrap();
    conn.execute_batch(super::super::SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO accounts(id,email,password) VALUES(1,'a@example.org','unused')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO calendars(id,account_id,name) VALUES('test',1,'Test')",
        [],
    )
    .unwrap();
    let start = datetime::Utc::now();
    let seconds = start.timestamp() + 7 * DAY;
    let start = start.format("%Y%m%dT%H%M%SZ");
    let raw = format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:repeat\r\nDTSTART:{start}\r\nDURATION:PT15M\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let filter = || Filter {
        after: Some(seconds),
        before: Some(seconds + 3600),
        ..Filter::default()
    };
    let tx = conn.unchecked_transaction().unwrap();
    let range = ensure_window(&tx, 1, &filter()).unwrap();
    for n in 0..10_000 {
        let id = format!("item-{n:05}");
        tx.execute(
            "INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES(?1,'test',1,?1,?2)",
            params![id, serde_json::json!({davproto::ical::RAW_ICAL_KEY: raw}).to_string()],
        ).unwrap();
        write_window(&tx, 1, "test", &id, &raw, None, &range).unwrap();
    }
    tx.execute(
        "UPDATE calendar_item_window SET ready = 1 WHERE account_id = 1",
        [],
    )
    .unwrap();
    tx.commit().unwrap();
    let conn = Arc::new(Mutex::new(conn));
    let started = Instant::now();
    let page = query_index(&conn, 1, filter(), None, 0, 50).await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(page.total, 10_000);
    assert_eq!(page.occurrences.len(), 50);
    println!("10,000 repeating events: {elapsed:?}");
    assert!(
        elapsed < Duration::from_millis(20),
        "window took {elapsed:?}"
    );
}
