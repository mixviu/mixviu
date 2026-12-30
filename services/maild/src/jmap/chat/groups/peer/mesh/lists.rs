// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::jmap::chat::groups::send::message;
use std::time::Instant;

const LIST_ENTRIES: usize = 128;
const LIST_BYTES: usize = 3 * 1024 * 1024;
const STAGED_LIST_BYTES: usize = 32 * 1024 * 1024;
// Serve the most recent 2,048 records of a long history. Even with all
// seats and names at their limits this takes fewer than 64 pages.
const LIST_HISTORY: usize = 2048;
const RETAINED_HISTORY: i64 = 4096;
const NEW_GROUPS_PER_MINUTE: usize = 120;
const LIVE_GROUPS_PER_HOME: i64 = 5_000;
const LIST_PAGES: usize = 64;
const PAGE_PAUSE: Duration = Duration::from_millis(150);
const LIST_WORK_BUDGET: Duration = Duration::from_secs(3);
const FETCH_OPEN_PER_CALLER: usize = 8;
const FETCH_OPEN: usize = 32;
const UNKNOWN_FETCH_OPEN: usize = 2;
const UNKNOWN_FETCH_PER_MINUTE: usize = 16;
const UNKNOWN_FETCH_WINDOW: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
pub(super) struct Update {
    since: At,
    snapshot: Option<Snapshot>,
    log: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next: Option<String>,
}

pub(super) fn known(db: &Connection, id: &str, a: &At) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_mesh_log WHERE chat_id=?1 AND tag=?2 AND revision=?3)",
        params![id, a.tag, a.revision],
        |r| r.get(0),
    )?)
}
pub(super) fn prune_history(db: &Connection, id: &str) -> Result<()> {
    let cut = |keep| -> Result<Option<i64>> {
        Ok(db
            .query_row(
                "SELECT position FROM chat_mesh_log WHERE chat_id=?1
             ORDER BY position DESC LIMIT 1 OFFSET ?2",
                params![id, keep],
                |r| r.get(0),
            )
            .optional()?)
    };
    if let Some(soft) = cut(LIST_HISTORY as i64)? {
        let hard = cut(RETAINED_HISTORY)?;
        delete_history(db, id, soft, hard)?;
    }
    Ok(())
}

fn delete_history(db: &Connection, id: &str, soft: i64, hard: Option<i64>) -> Result<()> {
    let deleted = db.prepare(
        "DELETE FROM chat_mesh_log AS l WHERE chat_id=?1 AND position<=?2 AND (
             position<=?3 OR NOT EXISTS(SELECT 1 FROM chat_mesh_dividers d WHERE d.position=l.position)
         ) RETURNING position,length(CAST(record AS BLOB))",
    )?.query_map(params![id, soft, hard], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !deleted.is_empty() {
        let home: String =
            db.query_row("SELECT home FROM chat_mesh WHERE chat_id=?1", [id], |r| {
                r.get(0)
            })?;
        let mut drop_divider =
            db.prepare_cached("DELETE FROM chat_mesh_dividers WHERE position=?1")?;
        let mut bytes = 0;
        for (pos, len) in deleted {
            drop_divider.execute([pos])?;
            bytes += len;
        }
        adjust_storage(
            db,
            home.split('.').next().unwrap_or_default(),
            "lists",
            -bytes,
        )?;
    }
    Ok(())
}

fn has_local_seat(db: &Connection, snapshot: Option<&Snapshot>, local: &str) -> Result<bool> {
    let Some(snapshot) = snapshot else {
        return Ok(false);
    };
    let mut email = db.prepare_cached("SELECT email FROM accounts WHERE chat_key=?1")?;
    for seat in snapshot
        .seats
        .iter()
        .filter(|seat| node(&seat.who) == local)
    {
        let key = bare(&seat.who.key);
        let address = email
            .query_row([key], |r| r.get::<_, String>(0))
            .optional()?;
        if address.is_some_and(|address| full_key(key, &address) == seat.who.key) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn admit_group(db: &Connection, g: &Group, id: &str, now: i64) -> Result<()> {
    db.execute(
        "DELETE FROM chat_mesh_admissions WHERE admitted_at<=?1",
        [now - 60_000],
    )?;
    let admitted = db.execute(
        "INSERT OR IGNORE INTO chat_mesh_admissions
         SELECT ?1,?2,?3 WHERE (SELECT count(*) FROM chat_mesh_admissions WHERE home=?2) < ?4",
        params![id, g.node(), now, NEW_GROUPS_PER_MINUTE as i64],
    )?;
    anyhow::ensure!(
        admitted != 0
            || db.query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_mesh_admissions WHERE chat_id=?1)",
                [id],
                |r| r.get::<_, bool>(0)
            )?,
        "later"
    );
    Ok(())
}

fn live_group_slot(db: &Connection, g: &Group) -> Result<()> {
    let full: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_mesh WHERE home=?1
         AND NOT COALESCE(snapshot->>'$.ended',0) LIMIT 1 OFFSET ?2)",
        params![g.home, LIVE_GROUPS_PER_HOME - 1],
        |r| r.get(0),
    )?;
    anyhow::ensure!(!full, "later");
    Ok(())
}

fn update(
    db: &Connection,
    g: &Group,
    n: &str,
    mut since: At,
    seen: &At,
    after: Option<&str>,
) -> Result<Update> {
    let id = g.id();
    let mut snapshot =
        Snapshot::read(db, &id)?.filter(|s| s.seats.iter().any(|m| node(&m.who) == n));
    let mut closed = false;
    if let Some(s) = &mut snapshot {
        let claim = if seen.revision > since.revision {
            seen.clone()
        } else {
            since.clone()
        };
        if !known(db, &id, &since)? {
            since = At::default()
        }
        closed = !s.includes(n);
        if closed {
            if claim.revision >= s.at.revision {
                s.at = claim;
            }
            s.topic.clear();
            s.seats.retain(|m| node(&m.who) == n);
        }
    }
    let mut result = Update {
        since,
        snapshot,
        log: vec![],
        next: None,
    };
    if result.snapshot.is_none() {
        return Ok(result);
    }
    let position = match after {
        Some(tag) => db
            .query_row(
                "SELECT position FROM chat_mesh_log WHERE chat_id=?1 AND tag=?2",
                params![id, tag],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .ok_or_else(|| anyhow!("later"))?,
        None => db.query_row(
            "SELECT COALESCE((SELECT position FROM chat_mesh_log WHERE chat_id=?1
             ORDER BY position DESC LIMIT 1 OFFSET ?2),0)",
            params![id, LIST_HISTORY as i64],
            |r| r.get(0),
        )?,
    };
    // Leave space for the continuation tag and JSON punctuation.
    let mut bytes = serde_json::to_vec(&result)?.len() + 64;
    let mut q = db.prepare(
        "SELECT record FROM chat_mesh_log l
         WHERE chat_id=?1 AND revision>?2 AND position>?3 AND
           (?4 IS NULL OR EXISTS(SELECT 1 FROM json_each(l.record,'$.who') w
             WHERE instr(substr(w.value->>'$.key', instr(w.value->>'$.key','@')+1), ?4||'.')=1))
         ORDER BY position LIMIT ?5",
    )?;
    let mut rows = q.query(params![
        id,
        result.since.revision,
        position,
        closed.then_some(n),
        (LIST_ENTRIES + 1) as i64
    ])?;
    while let Some(row) = rows.next()? {
        let record: String = row.get(0)?;
        bytes += record.len() + 1;
        if result.log.len() == LIST_ENTRIES || bytes > LIST_BYTES {
            let last: &Entry = result.log.last().ok_or_else(|| anyhow!("bounds"))?;
            result.next = Some(last.at.tag.clone());
            break;
        }
        result.log.push(serde_json::from_str(&record)?);
    }
    Ok(result)
}

fn list_bounds(home: &str) -> anyhow::Error {
    Refusal::Peer("bounds".into(), home.into()).into()
}

impl Update {
    fn parse(value: Value, home: &str) -> Result<Self> {
        anyhow::ensure!(
            value.is_object() && serde_json::to_vec(&value)?.len() <= LIST_BYTES,
            list_bounds(home)
        );
        serde_json::from_value(value).map_err(|_| list_bounds(home))
    }

    fn validate(&self, g: &Group, local: &str) -> Result<()> {
        self.validate_content(g, local)
            .map_err(|_| list_bounds(g.node()))
    }

    fn validate_content(&self, g: &Group, local: &str) -> Result<()> {
        anyhow::ensure!(
            self.since.well_formed()
                && self.log.len() <= LIST_ENTRIES
                && serde_json::to_vec(self)?.len() <= LIST_BYTES,
            "bounds"
        );
        let Some(s) = &self.snapshot else {
            anyhow::ensure!(self.log.is_empty() && self.next.is_none(), "bounds");
            return Ok(());
        };
        let (_, suffix) = g.home.split_once('.').ok_or_else(|| anyhow!("bounds"))?;
        let rule = Rule {
            suffix: suffix.into(),
            ..Default::default()
        };
        let person_ok = |p: &Person| valid_sender(p, node(p), &rule);
        let mut seats = HashMap::new();
        anyhow::ensure!(valid_topic(&s.topic));
        anyhow::ensure!(
            s.parent.as_ref().is_none_or(|p| Uuid::parse_str(p).is_ok())
                && s.at.well_formed()
                && s.at.revision > 0
                && !s.ended
                && s.covers.len() <= 64
                && s.covers.iter().all(At::well_formed)
                && s.seats.len() <= LIST_SEATS
                && s.active().count() <= LIMIT
                && s.seats.iter().any(|m| node(&m.who) == local)
                && s.seats.iter().all(|m| {
                    person_ok(&m.who)
                        && (1..=s.at.revision).contains(&m.joined)
                        && m.left
                            .is_none_or(|r| (m.joined..=s.at.revision).contains(&r))
                        && seats.insert(&m.who.key, m).is_none()
                }),
            "bounds"
        );
        let seat = |p: &Person| seats.get(&p.key).filter(|m| m.who.email == p.email);
        let mut tags = HashSet::new();
        for e in &self.log {
            let event = match &e.event {
                Some(Change::Start(ps) | Change::Add(ps) | Change::Remove(ps)) => ps.as_slice(),
                None => &[],
            };
            anyhow::ensure!(
                e.at.well_formed()
                    && (self.since.revision + 1..=s.at.revision).contains(&e.at.revision)
                    && tags.insert(&e.at.tag)
                    && Uuid::parse_str(&e.line).is_ok()
                    && (person_ok(&e.actor)
                        || matches!(&e.event, None | Some(Change::Remove(_)))
                            && e.actor.key.is_empty()
                            && e.actor.email == format!("maild@{}", g.home)
                            && e.actor.name.is_none())
                    && event.len() <= LIMIT
                    && event.iter().all(person_ok)
                    && !e.who.is_empty()
                    && e.who.len() <= LIMIT
                    && e.who.iter().any(|p| seat(p).is_some())
                    && e.who.iter().all(|p| {
                        person_ok(p) && (node(p) != local || seat(p).is_some_and(|m| {
                            m.left.is_none_or(|left| e.at.revision < left
                                || e.at.revision == left
                                    && matches!(&e.event, Some(Change::Remove(people)) if people.iter().any(|out|out.key==p.key && out.email==p.email)))
                        }))
                    })
                    && e.who.iter().map(|p| &p.key).collect::<HashSet<_>>().len() == e.who.len(),
                "bounds"
            );
        }
        anyhow::ensure!(
            self.next
                .as_ref()
                .is_none_or(|tag| self.log.last().is_some_and(|e| &e.at.tag == tag)),
            "bounds"
        );
        Ok(())
    }
}
fn install(
    db: &mut Connection,
    g: &Group,
    local: &str,
    u: Update,
    seen: &At,
    requested: Option<&At>,
    staging: Option<&str>,
) -> Result<At> {
    u.validate(g, local)?;
    let id = g.id();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let before = stored_bytes(&tx, g.node(), "lists")?;
    let old = Snapshot::read(&tx, &id)?;
    if old.is_none() {
        if !has_local_seat(&tx, u.snapshot.as_ref(), local)? {
            return Ok(seen.clone());
        }
        admit_group(&tx, g, &id, now_ms())?;
    }
    if old.as_ref().is_none_or(|s| s.ended)
        && u.snapshot.as_ref().is_some_and(|s| {
            old.as_ref()
                .is_none_or(|old| s.at.revision > old.at.revision)
        })
    {
        live_group_slot(&tx, g)?;
    }
    let mut old = old.unwrap_or_default();
    let answer = requested.is_some();
    let closed = u.snapshot.as_ref().is_none_or(|s| !s.includes(local));
    if closed && answer && !old.covers.contains(seen) {
        if old.covers.len() >= 64 {
            old.covers.remove(0);
        }
        old.covers.push(seen.clone());
    }
    let mut s = match u.snapshot {
        Some(s)
            if s.at.revision < old.at.revision
                || s.at.revision == old.at.revision
                    && !(staging.is_some() && s.at == old.at
                        || answer && closed && old.includes(local)) =>
        {
            if answer && closed && !old.includes(local) {
                old.save(&tx, g)?;
                check_storage(&tx, g.node(), "lists", before)?;
                tx.commit()?;
            }
            return Ok(old.at);
        }
        Some(s) => {
            if u.since.revision != 0 && old.at != u.since && !known(&tx, &id, &u.since)? {
                if requested == Some(&u.since) {
                    anyhow::bail!("later");
                }
                return Err(list_bounds(g.node()));
            }
            if let Some(fetch) = staging {
                let count = tx.query_row(
                    "SELECT count(*) FROM chat_mesh_list_entries WHERE fetch_id=?1",
                    [fetch],
                    |r| r.get::<_, i64>(0),
                )?;
                if count + u.log.len() as i64 > LIST_HISTORY as i64 {
                    return Err(Refusal::Peer("bounds".into(), g.node().into()).into());
                }
            }
            if u.next.is_some() {
                let fetch = staging.ok_or_else(|| list_bounds(g.node()))?;
                for e in u.log {
                    tx.execute(
                        "INSERT INTO chat_mesh_list_entries(fetch_id,record) VALUES(?1,?2)",
                        params![fetch, serde_json::to_string(&e)?],
                    )?;
                }
                tx.commit()?;
                return Ok(old.at);
            }
            if let Some(fetch) = staging {
                let mut stmt = tx.prepare(
                    "SELECT record FROM chat_mesh_list_entries WHERE fetch_id=?1 ORDER BY position",
                )?;
                let mut entries = stmt.query([fetch])?;
                while let Some(row) = entries.next()? {
                    let entry: Entry = serde_json::from_str(&row.get::<_, String>(0)?)?;
                    entry.write(&tx, g, local)?;
                }
                tx.execute(
                    "DELETE FROM chat_mesh_list_entries WHERE fetch_id=?1",
                    [fetch],
                )?;
            }
            for e in u.log {
                e.write(&tx, g, local)?;
            }
            prune_history(&tx, &id)?;
            if s.at == old.at && !(answer && closed && old.includes(local)) {
                check_storage(&tx, g.node(), "lists", before)?;
                tx.commit()?;
                return Ok(old.at);
            }
            s
        }
        None => {
            if old.at.revision > seen.revision.max(requested.map_or(0, |a| a.revision)) {
                return Ok(old.at);
            }
            Snapshot {
                at: if seen.revision > old.at.revision {
                    seen.clone()
                } else {
                    old.at.clone()
                },
                ended: true,
                ..Default::default()
            }
        }
    };
    if closed {
        s.topic = old.topic;
        s.covers = old.covers;
    } else {
        s.covers.clear();
    }
    if s.ended {
        s.seats.clear();
        delete_history(&tx, &id, i64::MAX, Some(i64::MAX))?;
    }
    tx.execute("DELETE FROM chat_mesh_reported WHERE chat_id=?1", [&id])?;
    s.save(&tx, g)?;
    check_storage(&tx, g.node(), "lists", before)?;
    tx.commit()?;
    Ok(s.at)
}
enum ListWork {
    Notice(Group, At),
    Removal(Group, String),
}
impl ListWork {
    fn key(&self) -> (String, String) {
        match self {
            Self::Notice(g, _) => (g.id(), String::new()),
            Self::Removal(g, key) => (g.id(), key.clone()),
        }
    }
}

#[derive(Debug, Default)]
struct ListPass {
    retry: bool,
    progress: bool,
    deferred: bool,
}

struct ListTurn {
    deadline: Instant,
    calls: usize,
}
impl ListTurn {
    fn call(&mut self, now: Instant) -> bool {
        // Leave time for one full call and work on its answer.
        if self.calls == LIST_CALLS_PER_ROUND || now + PEER_TIMEOUT + PAGE_PAUSE > self.deadline {
            return false;
        }
        self.calls += 1;
        true
    }
}

#[derive(Default)]
pub(super) struct FetchCounts {
    open: usize,
    unknown_open: usize,
    starts: VecDeque<Instant>,
}

struct FetchSlot {
    process: Arc<Mutex<Process>>,
    caller: String,
    unknown: bool,
}
impl FetchSlot {
    fn start(
        process: &Arc<Mutex<Process>>,
        caller: &str,
        unknown: bool,
        now: Instant,
    ) -> Option<Self> {
        let mut p = process.lock().unwrap_or_else(PoisonError::into_inner);
        if p.fetches_open >= FETCH_OPEN {
            return None;
        }
        p.fetches.retain(|_, fetches| {
            while fetches
                .starts
                .front()
                .is_some_and(|t| now.duration_since(*t) >= UNKNOWN_FETCH_WINDOW)
            {
                fetches.starts.pop_front();
            }
            fetches.open > 0 || !fetches.starts.is_empty()
        });
        let fetches = p.fetches.entry(caller.into()).or_default();
        if fetches.open >= FETCH_OPEN_PER_CALLER
            || unknown
                && (fetches.unknown_open >= UNKNOWN_FETCH_OPEN
                    || fetches.starts.len() >= UNKNOWN_FETCH_PER_MINUTE)
        {
            return None;
        }
        fetches.open += 1;
        if unknown {
            fetches.unknown_open += 1;
            fetches.starts.push_back(now);
        }
        p.fetches_open += 1;
        Some(Self {
            process: process.clone(),
            caller: caller.into(),
            unknown,
        })
    }
}
impl Drop for FetchSlot {
    fn drop(&mut self) {
        let mut p = self.process.lock().unwrap_or_else(PoisonError::into_inner);
        let fetches = p.fetches.get_mut(&self.caller).expect("open fetch");
        fetches.open -= 1;
        fetches.unknown_open -= usize::from(self.unknown);
        p.fetches_open -= 1;
    }
}

type Divider = (i64, String, String, String);

// The account connection owns this temporary history until the final page.
// An interrupted fetch cannot publish or leave behind any of its entries.
struct StagedList {
    db: Arc<Mutex<Connection>>,
    id: String,
}
impl Drop for StagedList {
    fn drop(&mut self) {
        let db = self.db.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = db.execute(
            "DELETE FROM chat_mesh_list_entries WHERE fetch_id=?1",
            [&self.id],
        ) {
            tracing::warn!(%error, "could not discard partial group list");
        }
    }
}

struct ListFetch {
    at: At,
    body: Value,
    pages: usize,
    cursors: HashSet<String>,
    snapshot: Option<(At, blake3::Hash)>,
    staged_bytes: usize,
}

impl ListFetch {
    fn new(at: At, mut body: Value) -> Self {
        body["at"] = json!(at);
        body["paged"] = json!(true);
        Self {
            at,
            body,
            pages: 0,
            cursors: HashSet::new(),
            snapshot: None,
            staged_bytes: 0,
        }
    }

    fn accept(&mut self, page: &Update, home: &str) -> Result<bool> {
        let tip = json!(page.snapshot.as_ref().map(|s| &s.at));
        anyhow::ensure!(self.pages == 0 || tip == self.body["tip"], "later");
        let snapshot = blake3::hash(&serde_json::to_vec(&page.snapshot)?);
        if let Some((since, prior)) = &self.snapshot {
            // A divider may have released the old since record for pruning
            // while the home was serving this list.
            anyhow::ensure!(since == &page.since, "later");
            if prior != &snapshot {
                return Err(list_bounds(home));
            }
        }
        self.snapshot = Some((page.since.clone(), snapshot));
        self.pages += 1;
        let Some(next) = &page.next else {
            return Ok(true);
        };
        if self.pages >= LIST_PAGES || !self.cursors.insert(next.clone()) {
            return Err(list_bounds(home));
        }
        self.staged_bytes += serde_json::to_vec(&page.log)?.len();
        anyhow::ensure!(self.staged_bytes <= STAGED_LIST_BYTES, list_bounds(home));
        self.body["tip"] = tip;
        self.body["after"] = json!(next);
        Ok(false)
    }
}

fn ready_dividers(db: &Connection) -> Result<Vec<Divider>> {
    let mut q = db.prepare(
        "SELECT position,member_key,l.chat_id,record FROM chat_mesh_dividers
         JOIN chat_mesh_log l USING(position) JOIN chat_mesh s ON s.chat_id=l.chat_id
         WHERE l.revision<=s.revision ORDER BY position",
    )?;
    Ok(
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?,
    )
}

fn clear_divider(db: &Connection, pos: i64, key: &str, id: &str, tag: &str) -> Result<()> {
    db.execute(
        "DELETE FROM chat_mesh_dividers WHERE position=?1 AND member_key=?2 AND EXISTS(
             SELECT 1 FROM chat_mesh_log WHERE position=?1 AND chat_id=?3 AND tag=?4
         )",
        params![pos, key, id, tag],
    )?;
    Ok(())
}

impl Home {
    pub(super) fn list_call(
        &self,
        cmd: &str,
        b: Value,
        g: &Group,
        caller: &str,
        local: &str,
    ) -> Result<Value> {
        let a: At = serde_json::from_value(b["at"].clone())?;
        if cmd == "maild.peer.list" {
            if !g.valid(&self.rule(), local) {
                return Ok(json!({"error":"home"}));
            }
            let seen: At = b
                .get("seen")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default();
            let after = b["after"].as_str();
            {
                let mut db = self.conn()?;
                let base = Snapshot::read(&db, &g.id())?
                    .unwrap_or_default()
                    .at
                    .revision;
                anyhow::ensure!(a.valid(base) && seen.valid(base), "bounds");
                if after.is_none() {
                    heard(&mut db, g, &a, caller)?;
                    heard(&mut db, g, &seen, caller)?;
                }
            }
            if after.is_none()
                && let Some(v) = b.get("removed")
            {
                self.remove_keys(
                    g,
                    caller,
                    &serde_json::from_value::<Vec<String>>(v.clone())?,
                )?
            }
            self.sync_work();
            let page = update(&*self.conn()?, g, caller, a, &seen, after)?;
            if after.is_some() {
                anyhow::ensure!(
                    page.snapshot
                        .as_ref()
                        .is_some_and(|s| json!(s.at) == b["tip"]),
                    "later"
                );
            }
            anyhow::ensure!(page.next.is_none() || b["paged"] == true, "bounds");
            return Ok(json!(page));
        }
        if !g.valid(&self.rule(), caller) {
            return Ok(json!({"error":"home"}));
        }
        let u = Update::parse(b["update"].clone(), caller)?;
        let current = {
            let db = self.conn()?;
            let current = Snapshot::read(&db, &g.id())?;
            if current.is_none() {
                u.validate(g, local)?;
                if !has_local_seat(&db, u.snapshot.as_ref(), local)? {
                    return Ok(json!({"at":a}));
                }
                live_group_slot(&db, g)?;
            }
            current.unwrap_or_default()
        };
        let mine = &current.at;
        let confirm = current.includes(local)
            && u.snapshot
                .as_ref()
                .is_some_and(|s| s.at.revision == mine.revision && !s.includes(local));
        let sure = self.process().peers.get(caller).is_some_and(|n| {
            !n.unsure && n.known.as_deref() == b["mine"].as_str() && n.known.is_some()
        });
        let missing_base =
            u.since.revision != 0 && &u.since != mine && !known(&*self.conn()?, &g.id(), &u.since)?;
        if confirm || !sure || u.since.revision > mine.revision || missing_base {
            u.validate(g, local)?;
            self.queue_list(g, &a, caller, None, false)
                .map_err(|_| anyhow!("later"))?;
            return Ok(json!({"at":mine}));
        }
        if u.next.is_some() {
            u.validate(g, local)?;
            if &a != mine {
                #[cfg(test)]
                hold_once("before-paged-fetch");
                if let Some(installed) = self
                    .queue_list(g, &a, caller, None, true)
                    .map_err(|_| anyhow!("later"))?
                {
                    return Ok(json!({"at":installed}));
                }
            }
            return Ok(json!({"at":mine}));
        }
        let at = install(&mut *self.conn()?, g, local, u, &a, None, None)?;
        checkpoint("mesh-installed");
        self.sync_work();
        Ok(json!({"at":at}))
    }
    pub(super) fn want(&self, g: &Group, seen: &At, caller: &str) {
        let _ = self.queue_list(g, seen, caller, None, false);
    }
    pub(super) fn request_list(
        &self,
        g: &Group,
        seen: &At,
        caller: &str,
        waiting: delivery::WaitingLine,
    ) -> Result<(), &'static str> {
        self.queue_list(g, seen, caller, Some(waiting), false)?;
        Ok(())
    }
    fn queue_list(
        &self,
        g: &Group,
        seen: &At,
        caller: &str,
        waiting: Option<delivery::WaitingLine>,
        check_tip: bool,
    ) -> Result<Option<At>, &'static str> {
        let Some(reservation) = self.reserve_work(format!("fetch:{}", g.id()), false) else {
            return Ok(None);
        };
        // Check the installed list after taking the reservation. Another
        // fetch can have finished since the caller last read it.
        let current = self
            .conn()
            .and_then(|db| Snapshot::read(&db, &g.id()))
            .map_err(|_| "later")?;
        if let Some(snapshot) = &current
            && (check_tip && &snapshot.at == seen || waiting.is_some() && snapshot.ended)
        {
            return Ok(Some(snapshot.at.clone()));
        }
        let slot = self.fetch_slot(caller, current.is_none()).ok_or("rate")?;
        self.spawn_list(g, seen, caller, waiting, (reservation, slot));
        Ok(None)
    }
    fn spawn_list(
        &self,
        g: &Group,
        seen: &At,
        caller: &str,
        waiting: Option<delivery::WaitingLine>,
        work: (Reservation, FetchSlot),
    ) {
        let (home, g, seen, caller) = (self.clone(), g.clone(), seen.clone(), caller.to_owned());
        tokio::task::spawn_blocking(move || {
            let (reservation, _slot) = work;
            #[cfg(test)]
            hold_once(&format!("before-fetch-{}", g.id()));
            let fetched = home
                .local_node()
                .and_then(|local| home.fetch_list(&g, &seen, &local));
            if let Some(line) = waiting {
                let refusal = match &fetched {
                    Ok(_) if line.change => home
                        .conn()
                        .and_then(|db| known(&db, &line.key.0, &line.at))
                        .is_ok_and(|present| !present)
                        .then_some("record"),
                    Ok(s)
                        if line
                            .unchecked_sender
                            .as_ref()
                            .is_some_and(|sender| !s.seats_sender(sender, s.at.revision)) =>
                    {
                        Some("sender")
                    }
                    Err(e) => match e.downcast_ref::<Refusal>() {
                        Some(Refusal::Peer(code, _))
                            if matches!(code.as_str(), "bounds" | "ended") =>
                        {
                            Some(code.as_str())
                        }
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(code) = refusal {
                    let _lane = home.store.groups.lane(line.account);
                    home.note_in_session(line.key, code, Some(&line.session));
                }
            }
            let ok = fetched.is_ok();
            drop(reservation);
            if ok && caller != g.node() {
                home.hello(&caller)
            }
        });
    }
    pub(super) fn local_node(&self) -> Result<String> {
        let session = self
            .store
            .groups
            .peers
            .session
            .read()
            .unwrap()
            .upgrade()
            .ok_or_else(|| anyhow!("away"))?;
        Ok(tokio::runtime::Handle::current()
            .block_on(session.identity())
            .ok_or_else(|| anyhow!("away"))?
            .node
            .clone())
    }
    pub(super) fn fetch(&self, g: &Group, seen: &At) -> Result<Snapshot> {
        let local = self
            .local_node()
            .map_err(|_| Refusal::Peer("homeAway".into(), g.node().into()))?;
        let _slot = self
            .fetch_slot(&local, false)
            .ok_or_else(|| Refusal::Peer("rate".into(), g.node().into()))?;
        self.fetch_list(g, seen, &local)
    }
    fn fetch_slot(&self, caller: &str, unknown: bool) -> Option<FetchSlot> {
        FetchSlot::start(
            &self.store.groups.peers.process,
            caller,
            unknown,
            Instant::now(),
        )
    }
    fn fetch_list(&self, g: &Group, seen: &At, local: &str) -> Result<Snapshot> {
        let body = json!({"kind":"group","group":g,"seen":seen});
        let mut fetch = self.start_fetch(g, body)?;
        let mut staging = None;
        loop {
            let page = self.read_page(g, &fetch)?;
            let done = match fetch.accept(&page, g.node()) {
                Ok(done) => done,
                Err(error) => {
                    page.validate(g, local)?;
                    return Err(error);
                }
            };
            if !done && staging.is_none() {
                staging = Some(StagedList {
                    db: self.db.clone(),
                    id: Uuid::new_v4().to_string(),
                });
            }
            let installed = install(
                &mut *self.conn()?,
                g,
                local,
                page,
                seen,
                Some(&fetch.at),
                staging.as_ref().map(|rows| rows.id.as_str()),
            );
            self.log_storage_full(g.node(), installed)?;
            if done {
                break;
            }
            std::thread::sleep(PAGE_PAUSE);
        }
        self.sync_work();
        Snapshot::read(&*self.conn()?, &g.id())?
            .ok_or_else(|| Refusal::Peer("ended".into(), g.node().into()).into())
    }
    fn start_fetch(&self, g: &Group, body: Value) -> Result<ListFetch> {
        let at = Snapshot::read(&*self.conn()?, &g.id())?
            .unwrap_or_default()
            .at;
        Ok(ListFetch::new(at, body))
    }
    fn read_page(&self, g: &Group, fetch: &ListFetch) -> Result<Update> {
        let reply = self
            .call_peer(g.node(), "maild.peer.list", fetch.body.clone())
            .map_err(|code| {
                Refusal::Peer(
                    if code == "bounds" {
                        "bounds"
                    } else {
                        "homeAway"
                    }
                    .into(),
                    g.node().into(),
                )
            })?;
        if reply["error"] == "session" {
            anyhow::bail!("later");
        }
        let page = Update::parse(reply, g.node())?;
        anyhow::ensure!(
            page.since == At::default() || page.since == fetch.at,
            list_bounds(g.node())
        );
        Ok(page)
    }
    fn divider(&self, id: &str, key: &str, e: &Entry) -> Result<()> {
        let (s, m) = {
            let db = self.conn()?;
            let Some(m) = member(&db, "chat_key", bare(key))?.filter(|m| person(m).key == key)
            else {
                return Ok(());
            };
            (
                Snapshot::read(&db, id)?.ok_or_else(|| anyhow!("missing group"))?,
                m,
            )
        };
        if s.ended {
            return Ok(());
        }
        let account = m.account;
        let _lane = self.store.groups.lane(account);
        if member(&*self.conn()?, "id", account)?
            .is_none_or(|current| current.key != m.key || current.access == ChatAccess::Off)
        {
            self.store.group_changed(account, id);
            return Ok(());
        }
        if self.store.read_chat(account, |db| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM mail_chat_dividers WHERE chat_id=?1 AND tag=?2)",
                params![id, e.at.tag],
                |r| r.get::<_, bool>(0),
            )
            .map_err(sql)
        })? {
            self.store.group_changed(account, id);
            return Ok(());
        }
        if e.actor.key == key && self.prior(account, &e.line)?.is_some() {
            self.store.group_changed(account, id);
            return Ok(());
        }
        let chat = Chat {
            id: id.into(),
            peer_key: String::new(),
            topic: s.topic,
            addresses: Default::default(),
        };
        let stamp = Stamp {
            sender: &e.actor,
            sent_id: &e.line,
            parent: s.parent.as_deref(),
            change: e.event.as_ref(),
            request: None,
            revision: Some(e.at.revision),
        };
        let text = if e.event.is_none() { "restored" } else { "" };
        let raw = message(&chat, &stamp, text, &[person(&m)], None, &[])?;
        let msg = import(self.store.put_blob(&raw)?, &parse(&raw)?, now_ms());
        self.store.file_line(account,m.quota,&chat,&public_id(id,&e.at.tag),&msg,&[],false,|db,seq|{
     stamp.write(db,id,seq,account)?;
     if e.event.is_none(){
       let members=e.who.iter().map(|p|json!({"id":public_id(id,&p.key),"name":p.name,"email":p.email})).collect::<Vec<_>>();
       db.execute("UPDATE mail_chat_line_info SET sender=json_set(sender,'$.restored',json(?3)) WHERE chat_id=?1 AND seq=?2",params![id,seq,json!(members).to_string()]).map_err(sql)?;
     }
     db.execute("INSERT INTO mail_chat_dividers VALUES(?1,?2,?3)",params![id,e.at.tag,seq]).map_err(sql)?;
     Ok(())
   })?;
        drop(_lane);
        checkpoint("mesh-divider");
        self.store.group_changed(account, id);
        Ok(())
    }
    fn sync_pass(&self) -> Result<ListPass> {
        let (tasks, owed) = {
            let db = self.conn()?;
            let tasks = ready_dividers(&db)?;
            db.execute(
                "DELETE FROM chat_mesh_owed WHERE closed_at<?1",
                [now_ms() - 604800000],
            )?;
            let owed=db.prepare("SELECT home,nonce,node,o.revision,o.tag FROM chat_mesh_owed o JOIN chat_mesh USING(chat_id) ORDER BY node,chat_id")?.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,At{revision:r.get(3)?,tag:r.get(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            (tasks, owed)
        };
        let mut pass = ListPass::default();
        let mut blocked = HashSet::new();
        let mut filed = Vec::new();
        for (pos, k, id, data) in tasks {
            if blocked.contains(&k) {
                continue;
            }
            let entry: Entry = serde_json::from_str(&data)?;
            if self.divider(&id, &k, &entry).is_err() {
                blocked.insert(k);
                pass.retry = true;
                continue;
            }
            filed.push((pos, k, id, entry.at.tag));
        }
        if !filed.is_empty() {
            let mut db = self.conn()?;
            let tx = db.transaction()?;
            let mut groups = HashSet::new();
            for (pos, key, id, tag) in filed {
                clear_divider(&tx, pos, &key, &id, &tag)?;
                groups.insert(id);
            }
            for id in groups {
                prune_history(&tx, &id)?;
            }
            tx.commit()?;
        }
        let mut lanes = HashMap::<String, Vec<ListWork>>::new();
        for (home, nonce, n, at) in owed {
            let g = Group {
                home,
                nonce: nonce.parse()?,
            };
            lanes.entry(n).or_default().push(ListWork::Notice(g, at));
        }
        for (g, key) in self.ghosts()? {
            lanes
                .entry(g.node().into())
                .or_default()
                .push(ListWork::Removal(g, key));
        }
        let rt = tokio::runtime::Handle::current();
        std::thread::scope(|scope| -> Result<()> {
            let mut workers = Vec::new();
            for (n, rows) in lanes {
                let handle = rt.clone();
                workers.push(scope.spawn(move || {
                    let _guard = handle.enter();
                    self.sync_node(n, rows)
                }));
            }
            for worker in workers {
                let turn = worker.join().expect("list worker")?;
                pass.retry |= turn.retry;
                pass.progress |= turn.progress;
                pass.deferred |= turn.deferred;
            }
            Ok(())
        })?;
        Ok(pass)
    }
    fn sync_node(&self, n: String, mut rows: Vec<ListWork>) -> Result<ListPass> {
        let position = self.process().list_positions.remove(&n);
        if let Some(index) = position.and_then(|key| rows.iter().position(|row| row.key() == key)) {
            rows.rotate_left(index);
        }
        let mut pass = ListPass::default();
        let mut turn = ListTurn {
            deadline: Instant::now() + LIST_WORK_BUDGET,
            calls: 0,
        };
        let mut asked = false;
        for row in rows {
            let key = row.key();
            if Instant::now() >= turn.deadline {
                self.process().list_positions.insert(n.clone(), key);
                pass.deferred = true;
                break;
            }
            let (g, at) = match row {
                ListWork::Removal(g, member_key) => {
                    let local = self.local_node()?;
                    if n != local {
                        if !self.rule().neighbours.contains(&n) || self.legacy(&n) {
                            continue;
                        }
                        if self.park_lists(&n) {
                            break;
                        }
                        if !turn.call(Instant::now()) {
                            self.process().list_positions.insert(n.clone(), key);
                            pass.deferred = true;
                            break;
                        }
                    }
                    if !self.report_removal(&g, member_key, &local)? {
                        pass.retry |= !self.park_lists(&n);
                        break;
                    }
                    pass.progress = true;
                    continue;
                }
                ListWork::Notice(g, at) => (g, at),
            };
            let rule = self.rule();
            if !rule.unreadable && !rule.neighbours.contains(&n) {
                pass.progress |= Self::clear_owed(&*self.conn()?, &g, &n, &at)?;
                continue;
            }
            if self.legacy(&n) || self.park_lists(&n) {
                continue;
            }
            let since = {
                let proc = self.process();
                if proc
                    .peers
                    .get(&n)
                    .is_none_or(|v| v.asked.is_none() || v.unsure)
                {
                    None
                } else {
                    Some(
                        proc.versions
                            .get(&(g.id(), n.clone()))
                            .cloned()
                            .unwrap_or_default(),
                    )
                }
            };
            let Some(since) = since else {
                if !asked {
                    self.hello(&n);
                    asked = true;
                }
                pass.retry = true;
                continue;
            };
            let mine = self.sid();
            let u = update(&*self.conn()?, &g, &n, since.clone(), &since, None)?;
            let sent = u.snapshot.as_ref().map(|s| &s.at).unwrap_or(&at);
            if !turn.call(Instant::now()) {
                self.process().list_positions.insert(n.clone(), key);
                pass.deferred = true;
                break;
            }
            #[cfg(test)]
            hold_once(&format!("before-group-notice-{n}"));
            let reply = self.call_peer(
                &n,
                "maild.peer.group",
                json!({"kind":"group","group":g,"at":sent,"mine":mine,"update":u}),
            );
            if reply == Err("notNeighbour") {
                let db = self.conn()?;
                {
                    let mut proc = self.process();
                    let peer = proc.peers.entry(n.clone()).or_default();
                    peer.known = None;
                    peer.asked = None;
                    peer.hello_after = None;
                    peer.unsure = true;
                }
                pass.progress |= db.execute("DELETE FROM chat_mesh_owed WHERE node=?1", [&n])? > 0;
                break;
            }
            if reply.is_err() {
                pass.retry |= !self.park_lists(&n);
                break;
            }
            if let Ok(v) = &reply
                && let Ok(answer) = serde_json::from_value::<At>(v["at"].clone())
            {
                if heard(&mut *self.conn()?, &g, &answer, &n).is_err() {
                    self.history(&n, "maild.peer.group", "bounds");
                    pass.retry = true;
                    continue;
                }
                self.process().versions.insert((g.id(), n.clone()), answer);
            }
            if reply.is_ok_and(|v| v["at"] == json!(sent)) {
                pass.progress |= self.conn()?.execute("DELETE FROM chat_mesh_owed WHERE chat_id=?1 AND node=?2 AND revision<=?3 AND (revision<=?4 OR (revision=?3 AND tag=?5))",params![g.id(),n,sent.revision,at.revision,sent.tag])? > 0;
            } else {
                pass.retry = true
            }
        }
        Ok(pass)
    }
    fn clear_owed(db: &Connection, g: &Group, node: &str, at: &At) -> Result<bool> {
        Ok(db.execute(
            "DELETE FROM chat_mesh_owed WHERE chat_id=?1 AND node=?2 AND revision=?3 AND tag=?4",
            params![g.id(), node, at.revision, at.tag],
        )? > 0)
    }
    fn report_removal(&self, g: &Group, key: String, local: &str) -> Result<bool> {
        let id = g.id();
        let mut reported = None;
        let more = if local == g.node() {
            self.remove_keys(g, local, std::slice::from_ref(&key))?;
            None
        } else {
            let Some(reservation) = self.reserve_work(format!("fetch:{id}"), false) else {
                return Ok(false);
            };
            let Some(slot) = self.fetch_slot(local, false) else {
                return Ok(false);
            };
            let list = self.start_fetch(g, json!({"group":g,"kind":"group","removed":[key]}))?;
            let Ok(page) = self.read_page(g, &list) else {
                return Ok(false);
            };
            if page.validate(g, local).is_err() {
                return Ok(false);
            }
            let received = page.snapshot.as_ref().map(|snapshot| snapshot.at.clone());
            let installed = if page.next.is_none() {
                let installed = install(
                    &mut *self.conn()?,
                    g,
                    local,
                    page,
                    &list.at,
                    Some(&list.at),
                    None,
                );
                self.log_storage_full(g.node(), installed).ok()
            } else {
                None
            };
            if let Some(installed) = installed {
                reported = received.filter(|at| at == &installed);
                self.sync_work();
                None
            } else {
                reported = Some(list.at.clone());
                Some((list.at, (reservation, slot)))
            }
        };
        let mut db = self.conn()?;
        let tx = db.transaction()?;
        if let Some(previous) = reported {
            // Until the ordinary fetch installs a new list, discovery still
            // sees the removed seat in this one.
            tx.execute(
                "INSERT OR IGNORE INTO chat_mesh_reported
                 SELECT chat_id,?4 FROM chat_mesh WHERE chat_id=?1 AND revision=?2 AND tag=?3
                     AND EXISTS(SELECT 1 FROM json_each(snapshot,'$.seats')
                         WHERE value->>'$.who.key'=?4 AND value->>'$.left' IS NULL)",
                params![id, previous.revision, previous.tag, key],
            )?;
        }
        tx.execute(
            "DELETE FROM chat_mesh_removed WHERE chat_id=?1 AND member_key=?2",
            params![id, key],
        )?;
        tx.commit()?;
        drop(db);
        if let Some((previous, work)) = more {
            self.spawn_list(g, &previous, g.node(), None, work);
        }
        Ok(true)
    }
    pub(in crate::jmap::chat::groups) fn sync_work(&self) {
        let ready = {
            let mut proc = self.process();
            if !proc.busy.insert("sync".into()) {
                proc.busy.insert("again".into());
                proc.sync_ready.notify_one();
                return;
            }
            proc.sync_ready.clone()
        };
        let home = self.clone();
        tokio::spawn(async move {
            let mut delay = 1;
            loop {
                let task = home.clone();
                let pass = match tokio::task::spawn_blocking(move || task.sync_pass()).await {
                    Ok(Ok(pass)) => pass,
                    error => {
                        tracing::warn!(?error, "group lists will be retried");
                        ListPass {
                            retry: true,
                            ..Default::default()
                        }
                    }
                };
                {
                    let mut proc = home.process();
                    if proc.busy.remove("again") {
                        delay = 1;
                        continue;
                    }
                    if pass.deferred && pass.progress {
                        continue;
                    }
                    if !pass.retry && !pass.deferred {
                        proc.busy.remove("sync");
                        break;
                    }
                }
                tokio::select! {
                  ()=ready.notified()=>{delay=1;continue}
                  ()=tokio::time::sleep(Duration::from_secs(delay))=>{}
                }
                delay = (delay * 2).min(300);
            }
        });
    }
}
#[cfg(test)]
fn list_test_db() -> Result<Connection> {
    let mut db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE accounts(id INTEGER PRIMARY KEY, email TEXT)")?;
    crate::db::account::migrate_chat_keys(&mut db)?;
    Ok(db)
}

#[cfg(test)]
fn list_test_mailbox(db: &Connection, p: &Person) -> Result<()> {
    db.execute(
        "INSERT INTO accounts(email,chat_key) VALUES(?1,?2)",
        params![p.email, bare(&p.key)],
    )?;
    Ok(())
}

#[tokio::test]
async fn mesh_finishing_a_divider_preserves_a_reused_position() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = crate::db::Db::connect(
        root.path().join("mail.db").to_str().unwrap(),
        root.path().join("blobs").to_str().unwrap(),
    )
    .await?;
    db.migrate().await?;
    let home = Home {
        db: db.conn,
        store: Arc::new(SqliteMailStore::new(
            Arc::new(mds::SqliteCasMds::open(root.path().join("mds"))?),
            "beta.example.com",
        )),
        domains: ::props::Runtime::new(
            "maild",
            domains::spec(::props::hooks::Hooks::noop()),
            Arc::new(::props::memory::MemoryStore::new("maild")),
        ),
    };
    let member = Person {
        key: format!("{}@beta.example.com", Uuid::new_v4()),
        email: "b@beta.example.com".into(),
        name: None,
    };
    let account = home.conn()?.query_row(
        "INSERT INTO accounts(email,password,chat_key) VALUES(?1,'unused',?2) RETURNING id",
        params![member.email, bare(&member.key)],
        |r| r.get::<_, i32>(0),
    )?;
    let group = || Group {
        home: "alpha.example.com".into(),
        nonce: Uuid::new_v4(),
    };
    let first = group();
    let second = group();
    let add = |db: &mut Connection, group: &Group| -> Result<At> {
        let at = At {
            revision: 1,
            tag: Uuid::new_v4().to_string(),
        };
        let s = Snapshot {
            at: at.clone(),
            seats: vec![SeatInfo {
                who: member.clone(),
                joined: 1,
                left: None,
            }],
            ..Default::default()
        };
        let mut page = input_page(&s);
        page.log.push(Entry {
            at: at.clone(),
            actor: restore::system(group),
            line: Uuid::new_v4().to_string(),
            event: None,
            who: vec![member.clone()],
        });
        install(db, group, "beta", page, &at, None, None)
    };
    let (task, at) = {
        let mut db = home.conn()?;
        let at = add(&mut db, &first)?;
        let old = ready_dividers(&db)?.pop().unwrap();
        let ended = Update {
            since: At::default(),
            snapshot: None,
            log: vec![],
            next: None,
        };
        install(&mut db, &first, "beta", ended, &at, Some(&at), None)?;
        let at = add(&mut db, &second)?;
        let new = ready_dividers(&db)?.pop().unwrap();
        assert_eq!((old.0, &old.1), (new.0, &new.1));
        assert_eq!(new.2, second.id());
        (old, at)
    };
    let (pos, key, id, record) = task;
    let entry: Entry = serde_json::from_str(&record)?;
    home.divider(&id, &key, &entry)?;
    clear_divider(&*home.conn()?, pos, &key, &id, &entry.at.tag)?;
    let ready = ready_dividers(&*home.conn()?)?;
    assert_eq!(ready.len(), 1);
    let (pos, key, id, record) = &ready[0];
    let entry: Entry = serde_json::from_str(record)?;
    assert_eq!(entry.at, at);
    home.divider(id, key, &entry)?;
    assert!(home.store.read_chat(account, |db| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM mail_chat_dividers WHERE chat_id=?1 AND tag=?2)",
            params![id, at.tag],
            |r| r.get::<_, bool>(0),
        )
        .map_err(sql)
    })?);
    clear_divider(&*home.conn()?, *pos, key, id, &at.tag)?;
    assert!(ready_dividers(&*home.conn()?)?.is_empty());
    Ok(())
}

#[test]
fn mesh_install_once_by_tag() -> Result<()> {
    let mut db = list_test_db()?;
    let g = Group {
        home: "alpha.example.com".into(),
        nonce: Uuid::new_v4(),
    };
    let p = Person {
        key: format!("{}@beta.example.com", Uuid::new_v4()),
        email: "a@beta.example.com".into(),
        name: None,
    };
    list_test_mailbox(&db, &p)?;
    let at = At {
        revision: 1,
        tag: Uuid::new_v4().to_string(),
    };
    let e = Entry {
        at: at.clone(),
        actor: p.clone(),
        line: Uuid::new_v4().to_string(),
        event: None,
        who: vec![p.clone()],
    };
    let mut s = Snapshot {
        at: at.clone(),
        seats: vec![SeatInfo {
            who: p,
            joined: 1,
            left: None,
        }],
        ..Default::default()
    };
    for rev in [1, 2, 1] {
        s.at.revision = rev;
        if rev == 2 {
            s.at.tag = Uuid::new_v4().to_string()
        }
        install(
            &mut db,
            &g,
            "beta",
            Update {
                snapshot: Some(s.clone()),
                since: At::default(),
                log: vec![e.clone()],
                next: None,
            },
            &at,
            Some(&at),
            None,
        )?;
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM chat_mesh_dividers", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    assert_eq!(Snapshot::read(&db, &g.id())?.unwrap().at.revision, 2);
    Ok(())
}

#[test]
fn mesh_list_checks_every_entry_and_seat_before_writing() -> Result<()> {
    let mut db = list_test_db()?;
    let g = Group {
        home: "alpha.example.com".into(),
        nonce: Uuid::new_v4(),
    };
    let p = Person {
        key: format!("{}@beta.example.com", Uuid::new_v4()),
        email: "beta@beta.example.com".into(),
        name: None,
    };
    let s = Snapshot {
        at: At {
            revision: 2,
            tag: Uuid::new_v4().to_string(),
        },
        seats: vec![SeatInfo {
            who: p.clone(),
            joined: 1,
            left: None,
        }],
        ..Default::default()
    };
    let e = Entry {
        at: At {
            revision: 1,
            tag: Uuid::new_v4().to_string(),
        },
        actor: p.clone(),
        line: Uuid::new_v4().to_string(),
        event: Some(Change::Start(vec![p.clone()])),
        who: vec![p],
    };
    let input = json!({"since":At::default(),"snapshot":s,"log":[e,e]});
    for (field, invalid) in [
        ("/log/1/at/revision", json!(3)),
        (
            "/log/1/who/0/key",
            json!(format!("{}@beta.example.com", Uuid::new_v4())),
        ),
        ("/log/1/who/0/name", json!("x".repeat(513))),
        ("/log/1/event/start", json!(vec![&e.actor; LIMIT + 1])),
        ("/log/1/line", json!("x".repeat(128))),
        ("/snapshot/seats", json!(vec![&s.seats[0]; LIST_SEATS + 1])),
        ("/log", json!(vec![&e; LIST_ENTRIES + 1])),
    ] {
        let mut bad = input.clone();
        bad["log"][1]["at"] = json!(s.at);
        *bad.pointer_mut(field).unwrap() = invalid;
        let error = install(
            &mut db,
            &g,
            "beta",
            Update::parse(bad, "alpha")?,
            &s.at,
            Some(&At::default()),
            None,
        )
        .unwrap_err();
        assert!(
            matches!(error.downcast_ref::<Refusal>(), Some(Refusal::Peer(code, home)) if code=="bounds" && home=="alpha"),
            "{field}"
        );
        assert!(Snapshot::read(&db, &g.id())?.is_none());
        assert_eq!(
            db.query_row("SELECT count(*) FROM chat_mesh_log", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
    }
    let mut oversized = input;
    oversized["extra"] = json!("x".repeat(LIST_BYTES));
    for reply in [oversized, json!({"log":"unreadable"}), json!([])] {
        let error = Update::parse(reply, "alpha").err().unwrap();
        assert!(
            matches!(error.downcast_ref::<Refusal>(), Some(Refusal::Peer(code, home)) if code=="bounds" && home=="alpha")
        );
    }
    list_test_mailbox(&db, &e.actor)?;
    let mut page = input_page(&s);
    page.since = e.at;
    let error = install(&mut db, &g, "beta", page, &s.at, Some(&At::default()), None).unwrap_err();
    assert!(
        matches!(error.downcast_ref::<Refusal>(), Some(Refusal::Peer(code, _)) if code=="bounds")
    );
    db.execute_batch("DROP TABLE chat_mesh")?;
    let error = install(&mut db, &g, "beta", input_page(&s), &s.at, None, None).unwrap_err();
    assert!(error.downcast_ref::<rusqlite::Error>().is_some());
    Ok(())
}

#[cfg(test)]
fn input_page(snapshot: &Snapshot) -> Update {
    Update {
        snapshot: Some(snapshot.clone()),
        since: At::default(),
        log: vec![],
        next: None,
    }
}

#[test]
fn mesh_stored_lists_are_bounded_per_home_and_refunded_when_ended() -> Result<()> {
    let mut db = list_test_db()?;
    let member = Person {
        key: format!("{}@beta.example.com", Uuid::new_v4()),
        email: "b@beta.example.com".into(),
        name: Some("Zoë".into()),
    };
    list_test_mailbox(&db, &member)?;
    let group = |node| Group {
        home: format!("{node}.example.com"),
        nonce: Uuid::new_v4(),
    };
    let alpha = group("alpha");
    let other = group("gamma");
    let snapshot = |revision| Snapshot {
        at: At {
            revision,
            tag: Uuid::new_v4().to_string(),
        },
        seats: vec![SeatInfo {
            who: member.clone(),
            joined: 1,
            left: None,
        }],
        ..Default::default()
    };
    let entry = |g: &Group, s: &Snapshot| Entry {
        at: s.at.clone(),
        actor: restore::system(g),
        line: Uuid::new_v4().to_string(),
        event: None,
        who: vec![member.clone()],
    };
    let first = snapshot(1);
    let tip = snapshot(2);
    let mut page = input_page(&tip);
    page.log.push(entry(&alpha, &first));
    page.next = Some(first.at.tag.clone());
    let final_entry = entry(&alpha, &tip);
    let group_bytes = serde_json::to_vec(&tip)?.len()
        + serde_json::to_vec(&page.log[0])?.len()
        + serde_json::to_vec(&final_entry)?.len();
    TEST_STORAGE_LIMIT.set(Some(group_bytes as i64));
    install(
        &mut db,
        &alpha,
        "beta",
        page,
        &tip.at,
        Some(&At::default()),
        Some("first"),
    )?;
    assert_eq!(stored_bytes(&db, "alpha", "lists")?, 0);
    let mut last = input_page(&tip);
    last.log.push(final_entry);
    install(
        &mut db,
        &alpha,
        "beta",
        last,
        &tip.at,
        Some(&At::default()),
        Some("first"),
    )?;
    assert_eq!(stored_bytes(&db, "alpha", "lists")?, group_bytes as i64);
    let newer = snapshot(3);
    let mut page = input_page(&newer);
    page.log.push(entry(&alpha, &newer));
    let before = |db: &Connection| -> Result<(i64, i64, i64)> {
        Ok(db.query_row(
            "SELECT (SELECT count(*) FROM chat_mesh), (SELECT count(*) FROM chat_mesh_log),
                    (SELECT count(*) FROM chat_mesh_dividers)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    };
    assert!(
        install(&mut db, &alpha, "beta", page, &newer.at, None, None)
            .unwrap_err()
            .is::<StorageFull>()
    );
    assert_eq!(before(&db)?, (1, 2, 2));
    assert_eq!(Snapshot::read(&db, &alpha.id())?.unwrap().at, tip.at);
    assert_eq!(stored_bytes(&db, "alpha", "lists")?, group_bytes as i64);
    install(
        &mut db,
        &other,
        "beta",
        input_page(&first),
        &first.at,
        None,
        None,
    )?;
    let ended = Update {
        since: At::default(),
        snapshot: None,
        log: vec![],
        next: None,
    };
    install(&mut db, &alpha, "beta", ended, &tip.at, Some(&tip.at), None)?;
    assert_eq!(before(&db)?, (2, 0, 0));
    let ended = Snapshot::read(&db, &alpha.id())?.unwrap();
    assert!(ended.ended);
    assert_eq!(
        stored_bytes(&db, "alpha", "lists")?,
        serde_json::to_vec(&ended)?.len() as i64
    );
    crate::db::account::migrate_chat_keys(&mut db)?;
    assert_eq!(
        stored_bytes(&db, "alpha", "lists")?,
        serde_json::to_vec(&ended)?.len() as i64
    );
    TEST_STORAGE_LIMIT.set(None);
    Ok(())
}

#[test]
fn mesh_blocked_dividers_cannot_retain_more_than_4096_records() -> Result<()> {
    let db = list_test_db()?;
    let g = Group {
        home: "alpha.example.com".into(),
        nonce: Uuid::new_v4(),
    };
    let who = Person {
        key: format!("{}@beta.example.com", Uuid::new_v4()),
        email: "b@beta.example.com".into(),
        name: None,
    };
    let tx = db.unchecked_transaction()?;
    Snapshot::default().save(&tx, &g)?;
    // Leave every divider pending, as when the member's mailbox is full.
    for revision in 1..=5000 {
        Entry {
            at: At {
                revision,
                tag: Uuid::new_v4().to_string(),
            },
            actor: restore::system(&g),
            line: Uuid::new_v4().to_string(),
            event: None,
            who: vec![who.clone()],
        }
        .write(&tx, &g, "beta")?;
    }
    prune_history(&tx, &g.id())?;
    let (first, rows, dividers, bytes) = tx.query_row(
        "SELECT min(revision),count(*),(SELECT count(*) FROM chat_mesh_dividers),
                sum(length(CAST(record AS BLOB)))+(SELECT length(snapshot) FROM chat_mesh)
         FROM chat_mesh_log",
        [],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        },
    )?;
    assert_eq!((first, rows, dividers), (905, 4096, 4096));
    assert_eq!(stored_bytes(&tx, "alpha", "lists")?, bytes);
    tx.commit()?;
    Ok(())
}

#[test]
fn mesh_list_pages_a_long_history_without_advancing_the_snapshot_early() -> Result<()> {
    let home = list_test_db()?;
    let mut peer = list_test_db()?;
    let g = Group {
        home: "alpha.example.com".into(),
        nonce: Uuid::new_v4(),
    };
    let p = Person {
        key: format!("{}@beta.example.com", Uuid::new_v4()),
        email: "beta@beta.example.com".into(),
        name: Some("B".repeat(512)),
    };
    list_test_mailbox(&peer, &p)?;
    let mut s = Snapshot {
        seats: vec![SeatInfo {
            who: p.clone(),
            joined: 1,
            left: None,
        }],
        ..Default::default()
    };
    let count = LIST_HISTORY as i64 + 5;
    for revision in 1..=count {
        s.at = At {
            revision,
            tag: Uuid::new_v4().to_string(),
        };
        Entry {
            at: s.at.clone(),
            actor: restore::system(&g),
            line: Uuid::new_v4().to_string(),
            event: None,
            who: vec![p.clone()],
        }
        .write(&home, &g, "alpha")?;
    }
    s.save(&home, &g)?;
    let stale: At = home.query_row(
        "SELECT revision,tag FROM chat_mesh_log WHERE revision=1",
        [],
        |r| {
            Ok(At {
                revision: r.get(0)?,
                tag: r.get(1)?,
            })
        },
    )?;
    let protected: i64 = home.query_row(
        "SELECT position FROM chat_mesh_log WHERE revision=2",
        [],
        |r| r.get(0),
    )?;
    home.execute(
        "INSERT INTO chat_mesh_dividers VALUES(?1,?2)",
        params![protected, p.key],
    )?;
    {
        let tx = home.unchecked_transaction()?;
        prune_history(&tx, &g.id())?;
        tx.commit()?;
    }
    assert!(!known(&home, &g.id(), &stale)?);
    assert_eq!(
        home.query_row(
            "SELECT min(revision),count(*) FROM chat_mesh_log",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        )?,
        (2, LIST_HISTORY as i64 + 1)
    );
    let since = stale;
    let mut after = None;
    for _ in 0..LIST_HISTORY / LIST_ENTRIES {
        let page = update(&home, &g, "beta", since.clone(), &since, after.as_deref())?;
        assert_eq!(page.log.len(), LIST_ENTRIES);
        assert_eq!(page.since, At::default());
        after = page.next.clone();
        let at = install(
            &mut peer,
            &g,
            "beta",
            page,
            &since,
            Some(&since),
            Some("history"),
        )?;
        assert_eq!(
            ready_dividers(&peer)?.len(),
            if after.is_some() { 0 } else { LIST_HISTORY }
        );
        assert_eq!(
            at,
            if after.is_some() {
                At::default()
            } else {
                s.at.clone()
            }
        );
    }
    assert!(after.is_none());
    assert_eq!(
        peer.query_row(
            "SELECT count(*),min(revision) FROM chat_mesh_log",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        )?,
        (LIST_HISTORY as i64, 6)
    );
    Ok(())
}

#[test]
fn mesh_new_lists_need_a_local_mailbox_and_a_home_allowance() -> Result<()> {
    let mut db = list_test_db()?;
    let p = Person {
        key: format!("{}@beta.example.com", Uuid::new_v4()),
        email: "b@beta.example.com".into(),
        name: None,
    };
    let at = At {
        revision: 1,
        tag: Uuid::new_v4().to_string(),
    };
    let update = || Update {
        since: At::default(),
        snapshot: Some(Snapshot {
            at: at.clone(),
            seats: vec![SeatInfo {
                who: p.clone(),
                joined: 1,
                left: None,
            }],
            ..Default::default()
        }),
        log: vec![Entry {
            at: at.clone(),
            actor: p.clone(),
            line: Uuid::new_v4().to_string(),
            event: None,
            who: vec![p.clone()],
        }],
        next: None,
    };
    let group = |home: &str| Group {
        home: home.into(),
        nonce: Uuid::new_v4(),
    };
    let missing = group("alpha.example.com");
    for requested in [None, Some(&At::default())] {
        assert_eq!(
            install(&mut db, &missing, "beta", update(), &at, requested, None)?,
            at
        );
    }
    assert!(Snapshot::read(&db, &missing.id())?.is_none());
    assert_eq!(
        db.query_row("SELECT count(*) FROM chat_mesh_log", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    list_test_mailbox(&db, &p)?;
    for _ in 0..NEW_GROUPS_PER_MINUTE {
        install(
            &mut db,
            &group("alpha.example.com"),
            "beta",
            update(),
            &at,
            None,
            None,
        )?;
    }
    assert!(
        matches!(install(&mut db, &missing, "beta", update(), &at, None, None), Err(e) if e.to_string()=="later")
    );
    assert!(Snapshot::read(&db, &missing.id())?.is_none());
    install(
        &mut db,
        &group("gamma.example.com"),
        "beta",
        update(),
        &at,
        None,
        None,
    )?;
    db.execute(
        "UPDATE chat_mesh_admissions SET admitted_at=admitted_at-60000",
        [],
    )?;
    assert_eq!(
        install(&mut db, &missing, "beta", update(), &at, None, None)?,
        at
    );
    Ok(())
}

#[test]
fn mesh_restored_history_dividers_wait_for_their_own_fetch() -> Result<()> {
    let mut db = list_test_db()?;
    let group = Group {
        home: "alpha.example.com".into(),
        nonce: Uuid::new_v4(),
    };
    let person = Person {
        key: format!("{}@beta.example.com", Uuid::new_v4()),
        email: "b@beta.example.com".into(),
        name: None,
    };
    let stamp = |revision| At {
        revision,
        tag: Uuid::new_v4().to_string(),
    };
    let mut snapshot = Snapshot {
        at: stamp(30),
        seats: vec![SeatInfo {
            who: person.clone(),
            joined: 1,
            left: None,
        }],
        ..Default::default()
    };
    snapshot.save(&db, &group)?;
    let requested = snapshot.at.clone();
    snapshot.at = stamp(31);
    let entry = |at: At| Entry {
        at,
        actor: restore::system(&group),
        line: Uuid::new_v4().to_string(),
        event: None,
        who: vec![person.clone()],
    };
    let prior = entry(stamp(2));
    let different = entry(stamp(3));
    let last = entry(snapshot.at.clone());
    for (stage, first) in [("abandoned", &different), ("finishing", &prior)] {
        let page = Update {
            since: At::default(),
            snapshot: Some(snapshot.clone()),
            log: vec![first.clone()],
            next: Some(first.at.tag.clone()),
        };
        assert_eq!(
            install(
                &mut db,
                &group,
                "beta",
                page,
                &snapshot.at,
                Some(&requested),
                Some(stage)
            )?,
            requested
        );
        assert!(ready_dividers(&db)?.is_empty());
        assert!(!known(&db, &group.id(), &first.at)?);
    }
    let page = Update {
        since: At::default(),
        snapshot: Some(snapshot.clone()),
        log: vec![last.clone()],
        next: None,
    };
    assert_eq!(
        install(
            &mut db,
            &group,
            "beta",
            page,
            &snapshot.at,
            Some(&requested),
            Some("finishing")
        )?,
        snapshot.at
    );
    let dividers = ready_dividers(&db)?
        .into_iter()
        .map(|(_, _, _, record)| Ok(serde_json::from_str::<Entry>(&record)?.at))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(dividers, [prior.at, last.at]);
    assert!(!known(&db, &group.id(), &different.at)?);
    Ok(())
}

#[test]
fn mesh_live_group_limit_is_per_home_and_leaves_existing_groups_usable() -> Result<()> {
    let mut db = list_test_db()?;
    let g = Group {
        home: "alpha.example.com".into(),
        nonce: Uuid::new_v4(),
    };
    let p = Person {
        key: format!("{}@beta.example.com", Uuid::new_v4()),
        email: "b@beta.example.com".into(),
        name: None,
    };
    list_test_mailbox(&db, &p)?;
    let mut snapshot = Snapshot {
        at: At {
            revision: 1,
            tag: Uuid::new_v4().to_string(),
        },
        seats: vec![SeatInfo {
            who: p,
            joined: 1,
            left: None,
        }],
        ..Default::default()
    };
    db.execute(
        "INSERT INTO chat_mesh
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?3)
         SELECT 'existing-'||i, ?1, '', 1, '', ?2 FROM n",
        params![
            g.home,
            serde_json::to_string(&snapshot)?,
            LIVE_GROUPS_PER_HOME
        ],
    )?;
    let error = install(
        &mut db,
        &g,
        "beta",
        input_page(&snapshot),
        &snapshot.at,
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "later");
    assert!(Snapshot::read(&db, &g.id())?.is_none());
    assert_eq!(
        db.query_row("SELECT count(*) FROM chat_mesh_admissions", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    let other = Group {
        home: "gamma.example.com".into(),
        nonce: g.nonce,
    };
    install(
        &mut db,
        &other,
        "beta",
        input_page(&snapshot),
        &snapshot.at,
        None,
        None,
    )?;
    db.execute(
        "UPDATE chat_mesh SET chat_id=?1,home=?2 WHERE chat_id='existing-1'",
        params![g.id(), g.home],
    )?;
    snapshot.at.revision += 1;
    assert_eq!(
        install(
            &mut db,
            &g,
            "beta",
            input_page(&snapshot),
            &snapshot.at,
            None,
            None
        )?,
        snapshot.at
    );
    db.execute(
        "UPDATE chat_mesh SET snapshot=json_set(snapshot,'$.ended',1) WHERE chat_id='existing-2'",
        [],
    )?;
    let next = Group {
        home: g.home,
        nonce: Uuid::new_v4(),
    };
    install(
        &mut db,
        &next,
        "beta",
        input_page(&snapshot),
        &snapshot.at,
        None,
        None,
    )?;
    assert!(Snapshot::read(&db, &next.id())?.is_some());
    Ok(())
}

#[test]
fn mesh_local_dividers_respect_the_seats_departure() -> Result<()> {
    let g = Group {
        home: "alpha.example.com".into(),
        nonce: Uuid::new_v4(),
    };
    let p = Person {
        key: format!("{}@beta.example.com", Uuid::new_v4()),
        email: "b@beta.example.com".into(),
        name: None,
    };
    let stamp = |revision| At {
        revision,
        tag: Uuid::new_v4().to_string(),
    };
    let mut page = input_page(&Snapshot {
        at: stamp(3),
        seats: vec![SeatInfo {
            who: p.clone(),
            joined: 1,
            left: Some(2),
        }],
        ..Default::default()
    });
    page.log.push(Entry {
        at: stamp(1),
        actor: restore::system(&g),
        line: Uuid::new_v4().to_string(),
        event: None,
        who: vec![p.clone()],
    });
    page.validate(&g, "beta")?;
    page.log[0].at = stamp(2);
    assert!(page.validate(&g, "beta").is_err());
    page.log[0].event = Some(Change::Remove(vec![p]));
    page.validate(&g, "beta")?;
    page.log[0].at = stamp(3);
    assert!(page.validate(&g, "beta").is_err());
    Ok(())
}

#[test]
fn mesh_staged_list_byte_limit_is_terminal() -> Result<()> {
    let mut fetch = ListFetch::new(At::default(), json!({}));
    fetch.staged_bytes = STAGED_LIST_BYTES - 1;
    let mut page = input_page(&Snapshot::default());
    page.next = Some(Uuid::new_v4().to_string());
    let error = fetch.accept(&page, "alpha").unwrap_err();
    assert!(
        matches!(error.downcast_ref::<Refusal>(), Some(Refusal::Peer(code, home)) if code=="bounds" && home=="alpha")
    );
    Ok(())
}

#[test]
fn mesh_list_fetch_refuses_an_endless_continuation() -> Result<()> {
    let mut fetch = ListFetch::new(At::default(), json!({}));
    let mut page = Update {
        since: At::default(),
        snapshot: Some(Snapshot::default()),
        log: vec![],
        next: None,
    };
    for _ in 1..LIST_PAGES {
        page.next = Some(Uuid::new_v4().to_string());
        assert!(!fetch.accept(&page, "alpha")?);
    }
    page.next = Some(Uuid::new_v4().to_string());
    let is_bounds = |e: anyhow::Error| matches!(e.downcast_ref::<Refusal>(), Some(Refusal::Peer(code, home)) if code=="bounds" && home=="alpha");
    assert!(is_bounds(fetch.accept(&page, "alpha").unwrap_err()));
    let mut fetch = ListFetch::new(At::default(), json!({}));
    assert!(!fetch.accept(&page, "alpha")?);
    assert!(is_bounds(fetch.accept(&page, "alpha").unwrap_err()));
    page.snapshot.as_mut().unwrap().at.revision = 2;
    let error = fetch.accept(&page, "alpha").unwrap_err();
    assert_eq!(error.to_string(), "later");
    assert!(!is_bounds(error));
    Ok(())
}

#[test]
fn mesh_list_turn_leaves_time_for_an_unanswered_call() {
    let start = Instant::now();
    let mut turn = ListTurn {
        deadline: start + LIST_WORK_BUDGET,
        calls: 0,
    };
    assert!(turn.call(start));
    assert!(turn.call(start + Duration::from_millis(800)));
    assert!(!turn.call(start + Duration::from_millis(851)));
    assert!(!turn.call(start + PEER_TIMEOUT));
}

#[test]
fn mesh_unknown_fetch_limits_are_per_caller() {
    let process = Arc::new(Mutex::new(Process::default()));
    let now = Instant::now();
    let open: Vec<_> = (0..UNKNOWN_FETCH_OPEN)
        .map(|_| FetchSlot::start(&process, "alpha", true, now).unwrap())
        .collect();
    assert!(FetchSlot::start(&process, "alpha", true, now).is_none());
    assert!(FetchSlot::start(&process, "beta", true, now).is_some());
    drop(open);
    for _ in UNKNOWN_FETCH_OPEN..UNKNOWN_FETCH_PER_MINUTE {
        assert!(FetchSlot::start(&process, "alpha", true, now).is_some());
    }
    assert!(FetchSlot::start(&process, "alpha", true, now).is_none());
    assert!(FetchSlot::start(&process, "beta", true, now).is_some());
    assert!(FetchSlot::start(&process, "alpha", true, now + UNKNOWN_FETCH_WINDOW).is_some());
}

#[test]
fn mesh_all_fetches_share_the_open_limits() {
    let process = Arc::new(Mutex::new(Process::default()));
    let now = Instant::now();
    let mut open = Vec::new();
    for caller in ["alpha", "beta", "gamma", "delta"] {
        for i in 0..FETCH_OPEN_PER_CALLER {
            open.push(FetchSlot::start(&process, caller, i == 0, now).unwrap());
        }
        assert!(FetchSlot::start(&process, caller, false, now).is_none());
    }
    assert_eq!(open.len(), FETCH_OPEN);
    assert!(FetchSlot::start(&process, "epsilon", false, now).is_none());
    open.pop();
    assert!(FetchSlot::start(&process, "epsilon", false, now).is_some());
}
