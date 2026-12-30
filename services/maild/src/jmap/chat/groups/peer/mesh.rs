// SPDX-License-Identifier: MIT OR Apache-2.0
//! A home owns the snapshot. Only committed records can make dividers.
use super::super::queue::Route;
use super::*;
mod author;
mod delivery;
mod lists;
mod withdraw;
pub(super) use delivery::budget;
mod restore;
use lists::*;
use restore::heard;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

const LIST_CALLS_PER_ROUND: usize = 32;
const LIST_SEATS: usize = 1024;
const STORED_BYTES: i64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct StorageFull;
impl std::fmt::Display for StorageFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("later")
    }
}
impl std::error::Error for StorageFull {}

pub(super) fn stored_bytes(db: &Connection, node: &str, kind: &str) -> Result<i64> {
    Ok(db
        .query_row(
            "SELECT bytes FROM chat_mesh_stored WHERE node=?1 AND kind=?2",
            params![node, kind],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

fn adjust_storage(db: &Connection, node: &str, kind: &str, delta: i64) -> Result<()> {
    if delta != 0 {
        db.execute(
            "INSERT INTO chat_mesh_stored VALUES(?1,?2,?3)
             ON CONFLICT(node,kind) DO UPDATE SET bytes=bytes+excluded.bytes",
            params![node, kind, delta],
        )?;
    }
    Ok(())
}

fn storage_limit() -> i64 {
    #[cfg(test)]
    {
        if let Some(limit) = TEST_STORAGE_LIMIT.get() {
            return limit;
        }
        if let Some(limit) = std::env::var_os("MAILD_TEST_ROOT")
            .and_then(|root| {
                std::fs::read_to_string(std::path::Path::new(&root).join("storage-limit")).ok()
            })
            .and_then(|limit| limit.trim().parse().ok())
        {
            return limit;
        }
    }
    STORED_BYTES
}

#[cfg(test)]
thread_local! {
    static TEST_STORAGE_LIMIT: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

fn check_storage(db: &Connection, node: &str, kind: &str, before: i64) -> Result<()> {
    anyhow::ensure!(
        stored_bytes(db, node, kind)? <= before.max(storage_limit()),
        StorageFull
    );
    Ok(())
}

pub(super) fn failure(v: &Value) -> Option<&'static str> {
    if v["error"] == "session" {
        return Some("session");
    }
    if v["yes"] == false {
        return Some("consent");
    }
    [
        "never",
        "consent",
        "ended",
        "changed",
        "left",
        "full",
        "rate",
        "unknown",
        "later",
        "divider",
        "dividerGone",
        "locked",
        "list",
        "sender",
        "receiver",
        "record",
        "tooLarge",
        "bounds",
        "withdrawn",
        "notAllowed",
        "mailboxFull",
    ]
    .into_iter()
    .find(|s| v["reason"] == *s)
}
#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct At {
    revision: i64,
    tag: String,
}
impl At {
    fn valid(&self, base: i64) -> bool {
        self.well_formed() && self.revision <= base + 1000
    }
    fn well_formed(&self) -> bool {
        (0..(1_i64 << 53)).contains(&self.revision)
            && if self.revision == 0 {
                self.tag.is_empty()
            } else {
                Uuid::parse_str(&self.tag).is_ok()
            }
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Group {
    home: String,
    nonce: Uuid,
}
impl Group {
    fn id(&self) -> String {
        public_id(&self.home, &self.nonce.to_string())
    }
    fn node(&self) -> &str {
        self.home.split('.').next().unwrap_or_default()
    }
    fn valid(&self, rule: &Rule, source: &str) -> bool {
        self.nonce.get_version_num() == 4 && rule.node(&self.home) == Some(source)
    }
}
fn node(p: &Person) -> &str {
    domain(&p.key).split('.').next().unwrap_or_default()
}
fn bare(key: &str) -> &str {
    key.split('@').next().unwrap_or_default()
}
fn person(m: &Member) -> Person {
    let mut p = Person::from(m);
    p.key = full_key(&m.key, &m.address);
    p
}
#[derive(Clone, Serialize, Deserialize)]
struct SeatInfo {
    who: Person,
    joined: i64,
    left: Option<i64>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
struct Snapshot {
    at: At,
    seats: Vec<SeatInfo>,
    topic: String,
    parent: Option<String>,
    ended: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    covers: Vec<At>,
}
pub(in crate::jmap::chat::groups) fn summary(
    db: &Connection,
    id: &str,
    viewer: &Member,
) -> Result<Option<Value>> {
    let Some(s) = Snapshot::read(db, id)? else {
        return Ok(None);
    };
    let me = person(viewer);
    let left = s.ended || !s.has(&me.key);
    let mut members = vec![];
    if !left {
        for p in s.active() {
            let available = if node(p) == node(&me) {
                member(db, "chat_key", bare(&p.key))?.is_some_and(|m| m.access.is_open())
            } else {
                true
            };
            members.push(json!({"id":public_id(id,&p.key),"name":p.name,"email":p.email,"me":p.key==me.key,"available":available}));
        }
    }
    let home = author::lookup_group(db, id)?.unwrap().node().to_owned();
    Ok(Some(
        json!({"members":members,"revision":s.at.revision,"tag":s.at.tag,"left":left,"ended":s.ended,"home":home,
 "peer":{"email":null,"name":null,"available":viewer.access.is_open() && members.len()>1}}),
    ))
}
pub(in crate::jmap::chat::groups) fn addresses(
    db: &Connection,
    id: &str,
) -> Result<Option<HashMap<String, String>>> {
    Ok(Snapshot::read(db, id)?.map(|s| {
        s.seats
            .into_iter()
            .map(|m| (m.who.key, m.who.email))
            .collect()
    }))
}
impl Home {
    pub(in crate::jmap::chat::groups) fn check_remote(
        &self,
        account: i32,
        to: &[String],
    ) -> Result<bool> {
        let rule = self.rule();
        if !to.iter().any(|a| {
            rule.node(domain(&a.to_ascii_lowercase()))
                .is_some_and(|n| rule.neighbours.contains(n))
        }) {
            return Ok(false);
        }
        let m = member(&*self.conn()?, "id", account)?.ok_or(Refusal::Recipient)?;
        let actor = person(&m);
        let b = Proposal {
            group: Group {
                home: domain(&m.address).into(),
                nonce: Uuid::new_v4(),
            },
            actor,
            line: Uuid::new_v4().to_string(),
            seen: At::default(),
            event: Change::Start(self.candidates(&m, to)?),
            topic: String::new(),
            parent: None,
        };
        let ps = b
            .proposed(&Snapshot::default())
            .map_err(|_| Refusal::Recipient)?;
        if let Some(n) = self.gather(&b, &ps)? {
            return Err(Refusal::Peer("consent".into(), n).into());
        }
        Ok(true)
    }
}
impl Snapshot {
    fn read(db: &Connection, id: &str) -> Result<Option<Self>> {
        db.query_row(
            "SELECT snapshot FROM chat_mesh WHERE chat_id=?1",
            [id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|s| serde_json::from_str(&s).map_err(Into::into))
        .transpose()
    }
    fn active(&self) -> impl Iterator<Item = &Person> {
        self.seats
            .iter()
            .filter(|s| s.left.is_none())
            .map(|s| &s.who)
    }
    fn includes(&self, n: &str) -> bool {
        self.active().any(|p| node(p) == n)
    }
    fn has(&self, key: &str) -> bool {
        self.active().any(|p| p.key == key)
    }
    fn seats_sender(&self, from: &Person, revision: i64) -> bool {
        self.seats.iter().any(|s| {
            s.who.key == from.key
                && s.who.email == from.email
                && s.left.is_none()
                && s.joined <= revision
        })
    }
    fn save(&self, db: &Connection, g: &Group) -> Result<()> {
        let id = g.id();
        let snapshot = serde_json::to_string(self)?;
        let old = db
            .query_row(
                "SELECT length(CAST(snapshot AS BLOB)) FROM chat_mesh WHERE chat_id=?1",
                [&id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0);
        adjust_storage(db, g.node(), "lists", snapshot.len() as i64 - old)?;
        db.execute(
            "INSERT OR REPLACE INTO chat_mesh VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                id,
                g.home,
                g.nonce.to_string(),
                self.at.revision,
                self.at.tag,
                snapshot
            ],
        )?;
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    at: At,
    actor: Person,
    line: String,
    event: Option<Change>,
    who: Vec<Person>,
}
impl Entry {
    fn write(&self, db: &Connection, g: &Group, local: &str) -> Result<()> {
        let record = serde_json::to_string(self)?;
        if db.execute(
            "INSERT OR IGNORE INTO chat_mesh_log(chat_id,tag,revision,record) VALUES(?1,?2,?3,?4)",
            params![g.id(), self.at.tag, self.at.revision, record],
        )? == 0
        {
            return Ok(());
        }
        let pos = db.last_insert_rowid();
        adjust_storage(db, g.node(), "lists", record.len() as i64)?;
        for p in self.who.iter().filter(|p| node(p) == local) {
            db.execute(
                "INSERT INTO chat_mesh_dividers VALUES(?1,?2)",
                params![pos, p.key],
            )?;
        }
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Proposal {
    group: Group,
    actor: Person,
    line: String,
    seen: At,
    event: Change,
    topic: String,
    parent: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Verdict {
    at: At,
    to: Vec<Person>,
    reason: Option<String>,
    node: String,
}
fn valid_topic(topic: &str) -> bool {
    topic.chars().count() <= MAX_TOPIC_CHARS && email::header_value(topic).is_ok()
}
impl Proposal {
    fn valid(&self, rule: &Rule, caller: &str, local: &str) -> bool {
        let ps = match &self.event {
            Change::Start(ps) | Change::Add(ps) | Change::Remove(ps) => ps,
        };
        self.group.valid(rule, local)
            && valid_sender(&self.actor, caller, rule)
            && Uuid::parse_str(&self.line).is_ok()
            && !ps.is_empty()
            && ps.len() <= LIMIT
            && valid_topic(&self.topic)
            && ps.iter().all(|p| valid_sender(p, node(p), rule))
            && (!matches!(self.event, Change::Start(_))
                || caller == local && domain(&self.actor.key) == self.group.home)
    }
    fn proposed(&self, s: &Snapshot) -> std::result::Result<Vec<Person>, &'static str> {
        let mut set: Vec<_> = s.active().cloned().collect();
        if matches!(self.event, Change::Start(_)) {
            if s.at.revision != 0 {
                return Err("changed");
            }
            set.push(self.actor.clone());
        } else if s.ended || s.at.revision == 0 {
            return Err("ended");
        } else if !s.seats.iter().any(|m| {
            m.who.key == self.actor.key
                && m.who.email == self.actor.email
                && m.left.is_none()
                && m.joined <= self.seen.revision
        }) {
            return Err("left");
        }
        let mut keys: HashSet<_> = set.iter().map(|p| p.key.clone()).collect();
        match &self.event {
            Change::Start(add) | Change::Add(add) => {
                for p in add {
                    if !keys.insert(p.key.clone()) {
                        return Err("changed");
                    }
                    set.push(p.clone());
                }
                if set.len() > LIMIT {
                    return Err("full");
                }
                let new = add
                    .iter()
                    .filter(|p| !s.seats.iter().any(|m| m.who.key == p.key))
                    .count();
                if new > 0 && s.seats.len() + new > LIST_SEATS {
                    return Err("full");
                }
            }
            Change::Remove(out) => {
                for p in out {
                    if !keys.remove(&p.key)
                        || !set.iter().any(|q| q.key == p.key && q.email == p.email)
                    {
                        return Err("changed");
                    }
                }
            }
        }
        Ok(set)
    }
}
fn decision(db: &Connection, b: &Proposal, digest: &str) -> Result<Option<Verdict>> {
    let row=db.query_row("SELECT digest,answer FROM chat_mesh_decisions WHERE chat_id=?1 AND actor=?2 AND line_id=?3",params![b.group.id(),b.actor.key,b.line],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
    if let Some((old, v)) = row {
        anyhow::ensure!(old == digest, "differentRequest");
        return Ok(Some(serde_json::from_str(&v)?));
    }
    Ok(None)
}
fn commit(
    db: &Connection,
    g: &Group,
    s: &mut Snapshot,
    actor: Person,
    line: String,
    event: Option<Change>,
    who: Vec<Person>,
) -> Result<()> {
    s.at = At {
        revision: s.at.revision + 1,
        tag: Uuid::new_v4().to_string(),
    };
    let rev = s.at.revision;
    match &event {
        Some(Change::Start(_) | Change::Add(_)) => {
            for p in &who {
                if !s.has(&p.key) {
                    s.seats.retain(|m| m.who.key != p.key);
                    s.seats.push(SeatInfo {
                        who: p.clone(),
                        joined: rev,
                        left: None,
                    });
                }
            }
        }
        Some(Change::Remove(out)) => {
            for m in &mut s.seats {
                if out.iter().any(|p| p.key == m.who.key) {
                    m.left = Some(rev)
                }
            }
        }
        None => {}
    }
    s.save(db, g)?;
    for n in who.iter().map(node).collect::<BTreeSet<_>>() {
        if n != g.node() {
            let closed = (!s.active().any(|p| node(p) == n)).then(now_ms);
            db.execute(
                "INSERT OR REPLACE INTO chat_mesh_owed VALUES(?1,?2,?3,?4,?5)",
                params![g.id(), n, rev, s.at.tag, closed],
            )?;
        }
    }
    Entry {
        at: s.at.clone(),
        actor,
        line,
        event,
        who,
    }
    .write(db, g, g.node())?;
    prune_history(db, &g.id())
}
impl Home {
    fn consent(&self, local: &str, people: &[Person], joining: Option<&[&str]>) -> Result<bool> {
        let rule = self.rule();
        if rule.unreadable
            || rule.chat_group.is_empty()
            || people.len() > LIMIT
            || !people.iter().any(|p| node(p) == local)
        {
            return Ok(false);
        }
        for p in people {
            if !valid_sender(p, node(p), &rule)
                || (node(p) != local && !rule.neighbours.contains(node(p)))
            {
                return Ok(false);
            }
            if node(p) != local {
                continue;
            }
            let mailbox =
                member(&*self.conn()?, "chat_key", bare(&p.key))?.filter(|m| m.access.is_open());
            let Some(m) = mailbox else {
                // The home can change a list containing an existing seat even
                // when that seat's mailbox is currently unavailable.
                if joining.is_some_and(|keys| !keys.contains(&p.key.as_str())) {
                    continue;
                }
                return Ok(false);
            };
            if m.address != p.email
                || tokio::runtime::Handle::current()
                    .block_on(group(&self.domains, domain(&p.email)))?
                    != rule.chat_group
            {
                return Ok(false);
            }
            for q in people.iter().filter(|q| q.key != p.key) {
                if !crate::submission_guard::recipients_allowed(
                    m.allowed.as_deref(),
                    std::slice::from_ref(&q.email),
                )? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    fn gather(&self, b: &Proposal, people: &[Person]) -> Result<Option<String>> {
        let required = match &b.event {
            Change::Start(ps) | Change::Add(ps) => ps,
            Change::Remove(_) => return Ok(None),
        };
        // An existing seat does not lose membership when its mailbox turns chat off.
        let joining: Vec<_> = people
            .iter()
            .filter(|p| {
                matches!(b.event, Change::Start(_)) || required.iter().any(|q| q.key == p.key)
            })
            .map(|p| p.key.as_str())
            .collect();
        let local = b.group.node();
        if people.iter().any(|p| node(p) == local)
            && !self.consent(local, people, Some(&joining))?
        {
            return Ok(Some(local.into()));
        }
        let handle = tokio::runtime::Handle::current();
        std::thread::scope(|scope| {
            let mut tasks = vec![];
            for n in people.iter().map(node).collect::<BTreeSet<_>>() {
                if n == local {
                    continue;
                }
                let rt = handle.clone();
                let joining = &joining;
                tasks.push(scope.spawn(move || {
                    let _guard = rt.enter();
                    let answer = self.call_peer_after(
                        n,
                        "maild.peer.consent",
                        json!({"kind":"group","group":b.group,"people":people,"joining":joining}),
                        || Ok(true),
                    );
                    let yes = match answer {
                        Ok(v) => v["yes"] == true,
                        // A removed neighbour is an answer: it stays refused, as in `consent`.
                        Err(CallError::Local(code)) if code != "removed" => {
                            anyhow::bail!("later")
                        }
                        Err(CallError::NoAnswer("away") | CallError::Refused("away")) => {
                            !required.iter().any(|p| node(p) == n)
                        }
                        _ => false,
                    };
                    Ok((!yes).then(|| n.to_owned()))
                }));
            }
            let mut denied = None;
            for t in tasks {
                if let Some(node) = t.join().expect("consent worker")? {
                    denied.get_or_insert(node);
                }
            }
            Ok(denied)
        })
    }
    fn decide(&self, b: &Proposal, never: bool, caller: Option<&str>) -> Result<Verdict> {
        let id = b.group.id();
        let digest = blake3::hash(&serde_json::to_vec(b)?).to_hex().to_string();
        loop {
            let mut s = {
                let db = self.conn()?;
                if let Some(v) = decision(&db, b, &digest)? {
                    return Ok(v);
                }
                if let Some(caller) = caller {
                    anyhow::ensure!(b.valid(&self.rule(), caller, b.group.node()), "actor");
                }
                let stored = Snapshot::read(&db, &id)?;
                if caller.is_some() && stored.is_none() {
                    return Ok(Verdict {
                        at: At::default(),
                        to: vec![],
                        reason: Some(if never { "never" } else { "ended" }.into()),
                        node: b.group.node().into(),
                    });
                }
                let s = stored.unwrap_or_default();
                if !never && !matches!(b.proposed(&s), Err("left")) {
                    anyhow::ensure!(b.seen.valid(s.at.revision), "bounds");
                }
                s
            };
            let proposed = b.proposed(&s);
            let mut n = b.group.node().to_owned();
            let reason = if never {
                Some("never")
            } else {
                match &proposed {
                    Err(code) => Some(*code),
                    Ok(set) => self.gather(b, set)?.map(|denied| {
                        n = denied;
                        "consent"
                    }),
                }
            };
            checkpoint("mesh-consented");
            let mut db = self.conn()?;
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if let Some(v) = decision(&tx, b, &digest)? {
                return Ok(v);
            }
            let stored = Snapshot::read(&tx, &id)?;
            if stored.as_ref().map(|s| &s.at).unwrap_or(&At::default()) != &s.at {
                continue;
            }
            if !never && !matches!(&proposed, Err("left")) {
                restore::restore_number(&tx, &b.group, &mut s, &b.seen, node(&b.actor))?;
            }
            let mut to = Vec::new();
            if reason.is_none() {
                if matches!(b.event, Change::Start(_)) {
                    s.topic = b.topic.clone();
                    s.parent = b.parent.clone();
                }
                let who = proposed.map_err(|e| anyhow!(e))?;
                to = who
                    .iter()
                    .filter(|p| p.key != b.actor.key)
                    .cloned()
                    .collect();
                commit(
                    &tx,
                    &b.group,
                    &mut s,
                    b.actor.clone(),
                    b.line.clone(),
                    Some(b.event.clone()),
                    who,
                )?;
            }
            let v = Verdict {
                at: s.at,
                to,
                reason: reason.map(String::from),
                node: n,
            };
            if stored.is_some() || v.reason.is_none() {
                let answer = serde_json::to_string(&v)?;
                let actor = node(&b.actor);
                let bytes =
                    id.len() + b.actor.key.len() + b.line.len() + digest.len() + answer.len();
                if actor != b.group.node() {
                    let before = stored_bytes(&tx, actor, "decisions")?;
                    anyhow::ensure!(before + bytes as i64 <= storage_limit(), StorageFull);
                }
                adjust_storage(&tx, actor, "decisions", bytes as i64)?;
                tx.execute(
                    "INSERT INTO chat_mesh_decisions VALUES(?1,?2,?3,?4,?5)",
                    params![id, b.actor.key, b.line, digest, answer],
                )?;
            }
            tx.commit()?;
            drop(db);
            checkpoint("mesh-decided");
            self.sync_work();
            return Ok(v);
        }
    }
}
#[derive(Default)]
struct Neighbour {
    legacy: bool,
    known: Option<String>,
    asked: Option<String>,
    unsure: bool,
    greeting: bool,
    greet_again: Option<String>,
    hello_after: Option<String>,
    retry_hello: bool,
    proposals: HashSet<(i32, String)>,
    routes: HashSet<Route>,
}
pub(super) struct Process {
    id: String,
    peers: HashMap<String, Neighbour>,
    notes: HashMap<(String, String, String, String), String>,
    busy: HashSet<String>,
    sync_ready: Arc<tokio::sync::Notify>,
    versions: HashMap<(String, String), At>,
    list_positions: HashMap<String, (String, String)>,
    fetches: HashMap<String, FetchCounts>,
    fetches_open: usize,
}
impl Default for Process {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            peers: HashMap::new(),
            notes: HashMap::new(),
            busy: HashSet::new(),
            sync_ready: Default::default(),
            versions: HashMap::new(),
            list_positions: HashMap::new(),
            fetches: HashMap::new(),
            fetches_open: 0,
        }
    }
}
struct Reservation {
    process: Arc<Mutex<Process>>,
    key: Option<String>,
    again: Option<String>,
}
impl Reservation {
    fn acquire(process: &Arc<Mutex<Process>>, key: String, replay: bool) -> Option<Self> {
        let mut p = process.lock().unwrap_or_else(PoisonError::into_inner);
        let again = replay.then(|| format!("again:{key}"));
        if !p.busy.insert(key.clone()) {
            p.busy.extend(again);
            return None;
        }
        Some(Self {
            process: process.clone(),
            key: Some(key),
            again,
        })
    }

    // Check for work that arrived during the pass and release the reservation
    // under the same lock used to record an arrival.
    fn settled(&mut self) -> bool {
        let mut p = self.process.lock().unwrap_or_else(PoisonError::into_inner);
        if self.again.as_ref().is_some_and(|key| p.busy.remove(key)) {
            return false;
        }
        if let Some(key) = self.key.take() {
            p.busy.remove(&key);
        }
        true
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let mut p = self.process.lock().unwrap_or_else(PoisonError::into_inner);
            p.busy.remove(&key);
            if let Some(again) = &self.again {
                p.busy.remove(again);
            }
        }
    }
}

#[test]
fn mesh_reservations_are_released_on_unwind() {
    let process = Arc::new(Mutex::new(Process::default()));
    for (key, replay) in [
        ("fetch:group", false),
        ("ask:mailbox:group", true),
        ("withdraw:mailbox:group", true),
    ] {
        assert!(
            std::panic::catch_unwind(|| {
                let _reservation = Reservation::acquire(&process, key.into(), replay).unwrap();
                assert!(Reservation::acquire(&process, key.into(), replay).is_none());
                std::panic::resume_unwind(Box::new("worker stopped"));
            })
            .is_err()
        );
        assert!(process.lock().unwrap().busy.is_empty());
        let mut reservation = Reservation::acquire(&process, key.into(), replay).unwrap();
        assert!(reservation.settled());
    }
}

impl Home {
    fn reserve_work(&self, key: String, replay: bool) -> Option<Reservation> {
        Reservation::acquire(&self.store.groups.peers.process, key, replay)
    }
    pub(super) fn legacy(&self, n: &str) -> bool {
        self.process().peers.get(n).is_some_and(|peer| peer.legacy)
    }
    pub(super) fn wake_proposals(&self, proposals: impl IntoIterator<Item = (i32, String)>) {
        for (account, id) in proposals {
            let home = self.clone();
            tokio::task::spawn_blocking(move || {
                home.finish_proposals(account, &id);
                home.wake(account, &id);
            });
        }
    }
    pub(in crate::jmap::chat::groups) fn park_legacy_route(&self, route: &Route) -> bool {
        let mut proc = self.process();
        let rule = self.rule();
        let Some(n) = rule
            .node(domain(&route.2))
            .filter(|n| rule.neighbours.contains(*n))
        else {
            return false;
        };
        let Some(peer) = proc.peers.get_mut(n).filter(|peer| peer.legacy) else {
            return false;
        };
        peer.routes.insert(route.clone());
        true
    }
    pub(super) fn release_legacy(&self, rule: &Rule) {
        let mut proposals = Vec::new();
        let mut routes = Vec::new();
        {
            let mut proc = self.process();
            for (n, peer) in &mut proc.peers {
                if !rule.neighbours.contains(n) {
                    proposals.extend(peer.proposals.drain());
                    routes.extend(peer.routes.drain());
                }
            }
        }
        self.wake_proposals(proposals);
        for route in routes {
            self.signal(route, None);
        }
    }
    fn process(&self) -> std::sync::MutexGuard<'_, Process> {
        self.store
            .groups
            .peers
            .process
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
    pub(super) fn stale(&self, cmd: &str, b: &Value) -> Option<Value> {
        if cmd != "maild.peer.change"
            && (cmd != "maild.peer.line" || b["kind"] == "pair" && b.get("for").is_none())
        {
            return None;
        }
        let proc = self.process();
        (b["for"] != proc.id).then(|| json!({"error":"session","session":proc.id}))
    }
    pub(super) fn log_storage_full<T>(&self, node: &str, result: Result<T>) -> Result<T> {
        if result.as_ref().is_err_and(|e| e.is::<StorageFull>()) {
            self.history(node, "storage", "full");
        }
        result
    }

    pub(super) fn mesh_handle(
        &self,
        cmd: &str,
        b: Value,
        caller: &str,
        local: &str,
    ) -> Result<Value> {
        let g: Group = serde_json::from_value(b["group"].clone())?;
        match cmd {
            "maild.peer.line" => self.receive_group(&g, b, caller, local),
            "maild.peer.change" => {
                let p: Proposal = serde_json::from_value(b["request"].clone())?;
                // Only the original actor's node can replay a saved decision.
                if g.id() != p.group.id() || g.node() != local || node(&p.actor) != caller {
                    return Ok(json!({"error":"actor"}));
                }
                Ok(json!(self.decide(
                    &p,
                    b["orNever"] == true,
                    Some(caller)
                )?))
            }
            "maild.peer.consent" => {
                if !g.valid(&self.rule(), caller) {
                    return Ok(json!({"error":"home"}));
                }
                let ps: Vec<Person> = serde_json::from_value(b["people"].clone())?;
                let joining = b.get("joining").map(Vec::<&str>::deserialize).transpose()?;
                Ok(json!({"yes":self.consent(local,&ps,joining.as_deref())?}))
            }
            "maild.peer.group" | "maild.peer.list" => self.list_call(cmd, b, &g, caller, local),
            _ => Ok(json!({"error":"update"})),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mesh_home_replays_exact_decisions() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE accounts(id INTEGER PRIMARY KEY)")?;
        crate::db::account::migrate_chat_keys(&mut db)?;
        let g = Group {
            home: "alpha.example.com".into(),
            nonce: Uuid::new_v4(),
        };
        let make = |n: &str| Person {
            key: format!("{}@{n}.example.com", Uuid::new_v4()),
            email: format!("a@{n}.example.com"),
            name: None,
        };
        let actor = make("alpha");
        let p = Proposal {
            group: g.clone(),
            actor: actor.clone(),
            line: Uuid::new_v4().to_string(),
            seen: At::default(),
            event: Change::Start(vec![make("beta")]),
            topic: String::new(),
            parent: None,
        };
        let tx = db.transaction()?;
        let mut s = Snapshot::default();
        let who = p.proposed(&s).unwrap();
        commit(
            &tx,
            &g,
            &mut s,
            actor,
            p.line.clone(),
            Some(p.event.clone()),
            who,
        )?;
        let v = Verdict {
            at: s.at.clone(),
            to: vec![],
            reason: None,
            node: "alpha".into(),
        };
        tx.execute(
            "INSERT INTO chat_mesh_decisions VALUES(?1,?2,?3,'digest',?4)",
            params![g.id(), p.actor.key, p.line, serde_json::to_string(&v)?],
        )?;
        tx.commit()?;
        assert_eq!(decision(&db, &p, "digest")?.unwrap().at, s.at);
        assert!(decision(&db, &p, "other").is_err());
        assert_eq!(
            db.query_row("SELECT node FROM chat_mesh_owed", [], |r| r
                .get::<_, String>(0))?,
            "beta"
        );
        Ok(())
    }
}
