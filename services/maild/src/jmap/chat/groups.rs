// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use serde::Serialize;
use serde_json::json;

pub(crate) const LIMIT: usize = 6;

// Bound the raw arrays before cloning, deserialising or resolving them.
fn validate_lists(args: &Value) -> std::result::Result<(), Refusal> {
    for field in ["to", "add", "remove"] {
        let Some(values) = args[field].as_array() else {
            continue;
        };
        let removing = field == "remove";
        if values.len() > if removing { LIMIT } else { LIMIT - 1 } {
            return Err(Refusal::Full);
        }
        let mut seen = std::collections::HashSet::new();
        for value in values {
            let s = value.as_str().ok_or(Refusal::InvalidGroup)?;
            let key = if removing {
                Uuid::parse_str(s)
                    .map_err(|_| Refusal::InvalidGroup)?
                    .to_string()
            } else {
                if s.len() > 254 {
                    return Err(Refusal::InvalidGroup);
                }
                s.to_ascii_lowercase()
            };
            if !seen.insert(key) {
                return Err(Refusal::InvalidGroup);
            }
        }
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct Home {
    pub(super) db: Arc<Mutex<Connection>>,
    pub(super) store: Arc<SqliteMailStore>,
    pub(super) domains: ::props::Runtime,
}

#[derive(Clone, Serialize, Deserialize)]
struct Person {
    key: String,
    email: String,
    name: Option<String>,
}

impl From<&Member> for Person {
    fn from(m: &Member) -> Self {
        Self {
            key: m.key.clone(),
            email: m.address.clone(),
            name: m.name.clone(),
        }
    }
}

fn public_id(chat: &str, key: &str) -> String {
    Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{chat}:{key}").as_bytes()).to_string()
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Change {
    Start(Vec<Person>),
    Add(Vec<Person>),
    Remove(Vec<Person>),
}

struct Seat {
    key: String,
    address: String,
    joined: i64,
    left: Option<i64>,
}

struct List {
    revision: i64,
    seats: Vec<Seat>,
}

impl List {
    fn read(db: &Connection, id: &str) -> Result<Option<Self>> {
        let Some(revision) = db
            .query_row(
                "SELECT revision FROM chat_groups WHERE chat_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let seats = db
            .prepare_cached(
                "SELECT member_key,address,joined,left_at FROM chat_group_members
            WHERE chat_id=?1 ORDER BY joined,rowid",
            )?
            .query_map([id], |r| {
                Ok(Seat {
                    key: r.get(0)?,
                    address: r.get(1)?,
                    joined: r.get(2)?,
                    left: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(Self { revision, seats }))
    }

    fn active(&self) -> impl Iterator<Item = &Seat> {
        self.seats.iter().filter(|s| s.left.is_none())
    }

    fn require_active(&self, key: &str) -> Result<()> {
        match self.seats.iter().find(|s| s.key == key) {
            Some(s) if s.left.is_none() => Ok(()),
            Some(_) => Err(Refusal::Left.into()),
            None => Err(Refusal::Recipient.into()),
        }
    }
}

fn removed(db: &Connection, key: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM removed_chat_keys WHERE chat_key=?1)",
        [key],
        |r| r.get(0),
    )?)
}

fn resolve(db: &Connection, addresses: &[String]) -> Result<Vec<Person>> {
    addresses
        .iter()
        .map(|address| {
            let m = member(db, "email", address.to_ascii_lowercase())?.ok_or(Refusal::Recipient)?;
            Ok(Person::from(&m))
        })
        .collect()
}

#[derive(Default)]
struct Policy(std::collections::HashMap<String, String>);

impl Policy {
    fn load(&mut self, home: &Home, address: &str) -> Result<()> {
        let d = domain(address);
        if !self.0.contains_key(d) {
            #[cfg(test)]
            if home
                .store
                .groups
                .fail_policy
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                return Err(anyhow!("policy unavailable"));
            }
            let answer = tokio::runtime::Handle::current().block_on(group(&home.domains, d))?;
            #[cfg(test)]
            home.store.groups.checkpoint("policy", 0);
            self.0.insert(d.to_owned(), answer);
        }
        Ok(())
    }

    fn get(&self, address: &str) -> Result<&str> {
        self.0
            .get(domain(address))
            .map(String::as_str)
            .ok_or_else(|| Refusal::Recipient.into())
    }
}

fn check_set(
    policy: &Policy,
    db: &Connection,
    people: &[Person],
    requester: Option<&str>,
) -> Result<()> {
    if people.len() > LIMIT {
        return Err(Refusal::Full.into());
    }
    let mut members = Vec::new();
    for p in people {
        let m = member(db, "chat_key", &p.key)?
            .filter(|m| m.address == p.email)
            .ok_or(Refusal::Recipient)?;
        members.push(m);
    }
    for (i, a) in members.iter().enumerate() {
        let others = members
            .iter()
            .filter(|b| b.key != a.key)
            .map(|b| b.address.clone())
            .collect::<Vec<_>>();
        if let Err(error) = a.check(db, &others) {
            if requester != Some(a.key.as_str()) && error.is::<Refusal>() {
                return Err(Refusal::Recipient.into());
            }
            return Err(error);
        }
        for (j, b) in members.iter().enumerate() {
            if i != j {
                let access =
                    pair_access(a, Some(b), policy.get(&a.address)?, policy.get(&b.address)?);
                if access == Some(ChatAccess::Off) && requester != Some(a.key.as_str()) {
                    return Err(Refusal::Recipient.into());
                }
                require_recipient(access)?;
            }
        }
    }
    Ok(())
}

struct Audience {
    revision: i64,
    people: Vec<Person>,
}

fn changed_accounts(db: &Connection, sender: i32, people: &[Person]) -> Result<Vec<i32>> {
    let mut accounts = vec![sender];
    for p in people {
        if let Some(m) = member(db, "chat_key", &p.key)? {
            accounts.push(m.account);
        }
    }
    Ok(accounts)
}

// The sole writer of the home list. A preview also retires removed keys,
// but never applies a user's change. A replay returns its exact audience.
impl Home {
    fn conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.db
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))
    }

    // The sender lane serialises replay. A committed audience needs no
    // fresh policy answer, even after a crash or a later list change.
    fn committed(&self, id: &str, actor: &Person, line: &str) -> Result<Option<Audience>> {
        let row = self
            .conn()?
            .query_row(
                "SELECT revision,recipients FROM chat_group_changes
                 WHERE chat_id=?1 AND actor=?2 AND line_id=?3",
                params![id, actor.key, line],
                |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        row.map(|(revision, people)| {
            Ok(Audience {
                revision,
                people: serde_json::from_str(&people)?,
            })
        })
        .transpose()
    }

    // The line survives permanent deletion. Its item still exists in Trash.
    fn has_item(&self, account: i32, id: &str, seq: i64) -> mds::Result<bool> {
        self.store.read_chat(account, |db| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM mail_chat_lines l JOIN item b ON b.id=l.item_id
                 WHERE l.chat_id=?1 AND l.seq=?2)",
                params![id, seq],
                |r| r.get(0),
            )
            .map_err(sql)
        })
    }

    fn audience(
        &self,
        id: &str,
        actor: &Person,
        line: &str,
        change: Option<&Change>,
        apply: Option<i64>,
    ) -> Result<Audience> {
        let start = matches!(change, Some(Change::Start(_)));
        let mut policy = Policy::default();
        policy.load(self, &actor.email)?;
        if let Some(Change::Start(add) | Change::Add(add)) = change {
            for p in add {
                policy.load(self, &p.email)?;
            }
        }
        let (gate, mut conn) = loop {
            // A concurrent add can introduce another domain while props is
            // answering. Retry discovery without holding either lock.
            let adding = matches!(change, Some(Change::Add(_)));
            let snapshot = if adding {
                List::read(&*self.conn()?, id)?
            } else {
                None
            };
            if let Some(list) = &snapshot {
                for seat in list.active() {
                    policy.load(self, &seat.address)?;
                }
            }
            let gate = apply.map(|_| {
                self.store
                    .groups
                    .membership(id)
                    .write()
                    .unwrap_or_else(PoisonError::into_inner)
            });
            let conn = self.conn()?;
            if adding {
                let revision: Option<i64> = conn
                    .query_row(
                        "SELECT revision FROM chat_groups WHERE chat_id=?1",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if revision != snapshot.map(|list| list.revision) {
                    continue;
                }
            }
            break (gate, conn);
        };
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut list = match (List::read(&tx, id)?, start) {
            (None, true) => List {
                revision: 0,
                seats: vec![],
            },
            (Some(list), false) => list,
            _ => return Err(Refusal::Recipient.into()),
        };
        if !start {
            list.require_active(&actor.key)?;
        }
        if let Some(Change::Add(add)) = change
            && list.active().any(|s| add.iter().any(|p| p.key == s.key))
        {
            return Err(Refusal::InvalidGroup.into());
        }
        let before = list.revision;
        let mut people = Vec::new();
        for s in &mut list.seats {
            if s.left.is_some() {
                continue;
            }
            // A requested removal is itself the change, even if that
            // mailbox has gone. Other departed accounts leave automatically.
            let explicit = matches!(change, Some(Change::Remove(out))
                if out.iter().any(|p| p.key == s.key));
            if !explicit && removed(&tx, &s.key)? {
                list.revision += 1;
                s.left = Some(list.revision);
                tx.execute(
                    "UPDATE chat_group_members SET left_at=?3 WHERE chat_id=?1 AND member_key=?2",
                    params![id, s.key, list.revision],
                )?;
                tx.execute("INSERT INTO chat_group_changes(chat_id,revision,actor,line_id) VALUES(?1,?2,'',?3)",params![id,list.revision,s.key])?;
                tx.execute(
                    "UPDATE chat_groups SET revision=?2 WHERE chat_id=?1",
                    params![id, list.revision],
                )?;
            } else {
                people.push(Person {
                    key: s.key.clone(),
                    email: s.address.clone(),
                    name: None,
                });
            }
        }
        let sender = member(&tx, "chat_key", &actor.key)?
            .filter(|m| m.access.is_open())
            .ok_or(Refusal::Recipient)?;
        if start {
            people.push(Person::from(&sender))
        }
        match change {
            Some(Change::Start(add) | Change::Add(add)) => {
                people.extend_from_slice(add);
                check_set(&policy, &tx, &people, Some(&actor.key))?;
            }
            other => {
                if sender.allowed.as_deref() == Some(crate::submission_guard::CONTACTS) {
                    sender.check(
                        &tx,
                        &people
                            .iter()
                            .filter(|p| p.key != actor.key)
                            .map(|p| p.email.clone())
                            .collect::<Vec<_>>(),
                    )?;
                }
                if policy.get(&sender.address)?.is_empty() {
                    return Err(Refusal::Recipient.into());
                }
                if let Some(Change::Remove(out)) = other {
                    for (i, p) in out.iter().enumerate() {
                        if !people.iter().any(|m| m.key == p.key)
                            || out[..i].iter().any(|m| m.key == p.key)
                        {
                            return Err(Refusal::Recipient.into());
                        }
                    }
                }
            }
        }
        people.retain(|p| p.key != actor.key);
        if people.is_empty() && change.is_none() {
            return Err(Refusal::Recipient.into());
        }
        let mut revision = list.revision;
        if apply.is_some()
            && let Some(event) = change
        {
            revision += 1;
            tx.execute("INSERT INTO chat_groups VALUES(?1,?2) ON CONFLICT(chat_id) DO UPDATE SET revision=excluded.revision",params![id,revision])?;
            tx.execute(
                "INSERT INTO chat_group_changes VALUES(?1,?2,?3,?4,?5)",
                params![
                    id,
                    revision,
                    actor.key,
                    line,
                    serde_json::to_string(&people)?
                ],
            )?;
            match event {
                Change::Start(add) | Change::Add(add) => {
                    for p in start.then_some(actor).into_iter().chain(add) {
                        tx.execute("INSERT INTO chat_group_members VALUES(?1,?2,?3,?4,NULL)
                            ON CONFLICT(chat_id,member_key) DO UPDATE SET joined=excluded.joined,left_at=NULL,address=excluded.address",
                            params![id,p.key,p.email,revision])?;
                    }
                }
                Change::Remove(out) => {
                    for p in out {
                        tx.execute("UPDATE chat_group_members SET left_at=?3 WHERE chat_id=?1 AND member_key=?2",params![id,p.key,revision])?;
                    }
                }
            }
        }
        let changed = revision != before;
        let notify = if changed {
            changed_accounts(&tx, sender.account, &people)?
        } else {
            Vec::new()
        };
        // Policy may have waited while the sender deleted the item.
        // Returning here rolls back the list under the membership gate.
        if let Some(seq) = apply
            && !self.has_item(sender.account, id, seq)?
        {
            return Err(Refusal::DeletedChange.into());
        }
        tx.commit()?;
        drop(conn);
        drop(gate);
        for account in notify {
            self.store.group_changed(account, id);
        }
        Ok(Audience { revision, people })
    }
}

pub(crate) mod peer;
mod queue;
pub(crate) use queue::{Queues, resume};
#[inline]
fn checkpoint(_name: &str) {
    #[cfg(test)]
    if std::env::var("MAILD_TEST_STOP").as_deref() == Ok(_name) {
        let path = std::env::var("MAILD_TEST_ROOT").unwrap();
        std::fs::write(std::path::Path::new(&path).join("paused"), _name).unwrap();
        loop {
            std::thread::park();
        }
    }
}

// Pause just the first arrival. A second call can pass the same point.
#[cfg(test)]
fn hold_once(point: &str) {
    let Some(root) = std::env::var_os("MAILD_TEST_ROOT") else {
        return;
    };
    let root = std::path::Path::new(&root);
    let held = root.join(format!("{point}.held"));
    if std::fs::rename(root.join(point), &held).is_ok() {
        let end = std::time::Instant::now() + Duration::from_secs(30);
        while held.exists() {
            assert!(std::time::Instant::now() < end, "stuck at {point}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

mod read;
pub(super) use read::{addresses, decorate, lookup, summary};
mod send;
pub(super) use send::create;

fn sql(e: impl std::fmt::Display) -> mds::Error {
    mds::Error::Other(e.to_string())
}

impl Change {
    fn public(&self, id: &str) -> Value {
        let (kind, people) = match self {
            Self::Start(add) | Self::Add(add) => ("add", add),
            Self::Remove(out) => ("remove", out),
        };
        json!({(kind):people.iter().map(|p|json!({"id":public_id(id,&p.key),"email":p.email,"name":p.name})).collect::<Vec<_>>()})
    }
}

// Taking somebody out is done once it is on the list, even with nobody
// left to tell.
fn progress(db: &Connection, id: &str, seq: i64) -> mds::Result<()> {
    db.execute("UPDATE mail_chat_lines SET state=CASE
        WHEN EXISTS(SELECT 1 FROM mail_chat_copies WHERE chat_id=?1 AND seq=?2 AND state='waiting') THEN 'waiting'
        WHEN (SELECT copies FROM mail_chat_line_info WHERE chat_id=?1 AND seq=?2)>
             (SELECT count(*) FROM mail_chat_copies WHERE chat_id=?1 AND seq=?2) THEN 'delivered'
        WHEN EXISTS(SELECT 1 FROM mail_chat_line_info WHERE chat_id=?1 AND seq=?2 AND revision IS NOT NULL
             AND json_type(event,'$.remove')='array') THEN 'delivered'
        ELSE 'failed' END WHERE chat_id=?1 AND seq=?2",params![id,seq]).map_err(sql)?;
    db.execute(
        "INSERT OR IGNORE INTO mail_chat_pending(chat_id,seq,kind) VALUES(?1,?2,3)",
        params![id, seq],
    )
    .map_err(sql)?;
    Ok(())
}

fn enqueue(db: &Connection, id: &str, seq: i64, to: &Audience) -> mds::Result<()> {
    let mut seen = std::collections::HashSet::new();
    for person in &to.people {
        if !seen.insert(&person.key) {
            continue;
        }
        db.execute(
            "INSERT INTO mail_chat_copies SELECT ?1,?2,?3,
            CASE WHEN count(*)>=500 THEN 'dropped' ELSE 'waiting' END FROM mail_chat_copies
            WHERE chat_id=?1 AND member_key=?3 AND state='waiting'
            ON CONFLICT(chat_id,member_key,seq) DO NOTHING",
            params![id, seq, person.key],
        )
        .map_err(sql)?;
    }
    db.execute(
        "UPDATE mail_chat_line_info SET revision=?3,copies=?4 WHERE chat_id=?1 AND seq=?2",
        params![id, seq, to.revision, seen.len() as i64],
    )
    .map_err(sql)?;
    progress(db, id, seq)
}

struct Stamp<'a> {
    sender: &'a Person,
    sent_id: &'a str,
    parent: Option<&'a str>,
    change: Option<&'a Change>,
    request: Option<&'a str>,
    revision: Option<i64>,
}

impl Stamp<'_> {
    fn write(&self, db: &Connection, id: &str, seq: i64, account: i32) -> mds::Result<()> {
        let mut sender = json!(self.sender);
        if self.request.is_some() {
            sender["account"] = json!(account)
        }
        db.execute(
            "INSERT INTO mail_chat_line_info(chat_id,seq,sender,sent_id,revision,event,request)
            VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                id,
                seq,
                sender.to_string(),
                self.sent_id,
                self.revision,
                self.change
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(sql)?,
                self.request
            ],
        )
        .map_err(sql)?;
        if let Some(parent) = self.parent {
            db.execute("INSERT OR IGNORE INTO mail_chat_links SELECT ?1,chat_id FROM mail_chats WHERE chat_id=?2",params![id,parent]).map_err(sql)?;
        }
        Ok(())
    }
}

impl Home {
    // The send lane covers both the search for an unmade change and its
    // completion. No accounts lookup runs inside the store transaction.
    fn complete(&self, account: i32, id: &str) -> Result<()> {
        let pending=self.store.read_chat(account,|db|{
            db.prepare_cached("SELECT seq,sender,sent_id,event FROM mail_chat_line_info JOIN mail_chats USING(chat_id)
                WHERE kind='group' AND chat_id=?1 AND request IS NOT NULL AND revision IS NULL AND reason IS NULL
                AND NOT EXISTS(SELECT 1 FROM mail_chat_mesh x WHERE x.chat_id=?1 AND x.seq=mail_chat_line_info.seq) ORDER BY seq")
                .map_err(sql)?.query_map([id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)))
                .map_err(sql)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sql)
        })?;
        for (seq, sender, line, event) in pending {
            #[cfg(test)]
            self.store.groups.checkpoint("pending", account);
            let actor = serde_json::from_str(&sender)?;
            let outcome = if let Some(to) = self.committed(id, &actor, &line)? {
                let notify = changed_accounts(&*self.conn()?, account, &to.people)?;
                for recipient in notify {
                    self.store.group_changed(recipient, id);
                }
                // Even a deleted line keeps its revision. Missing items
                // drop at delivery, after the receipt check.
                Ok(to)
            } else if self.has_item(account, id, seq)? {
                #[cfg(test)]
                self.store.groups.checkpoint("before_audience", account);
                let change = serde_json::from_str(&event)?;
                match self.audience(id, &actor, &line, Some(&change), Some(seq)) {
                    Ok(to) => Ok(to),
                    Err(e) if e.is::<Refusal>() => Err(e.to_string()),
                    Err(e) => return Err(e),
                }
            } else {
                Err(Refusal::DeletedChange.to_string())
            };
            checkpoint("list");
            self.store.with_mail_tx(account,false,&account_id_to_setid(account),|tx|{
                match &outcome {
                    Ok(to)=>enqueue(tx.tx(),id,seq,to),
                    Err(reason)=>{
                        tx.tx().execute("UPDATE mail_chat_line_info SET reason=?3,copies=0 WHERE chat_id=?1 AND seq=?2",
                            params![id,seq,reason]).map_err(sql)?;
                        progress(tx.tx(),id,seq)
                    }
                }
            })?;
            checkpoint("copies");
        }
        Ok(())
    }
}

pub(super) fn discard(
    conn: &Mutex<Connection>,
    store: &SqliteMailStore,
    account: i32,
    id: &str,
    patch: &crate::mailstore::chat::ChatPatch,
    line: &str,
) -> Result<std::result::Result<Option<&'static str>, crate::mailstore::chat::PatchError>> {
    use crate::mailstore::chat::PatchError;
    let Some(keys)=store.read_chat(account,|db|{
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM mail_chats WHERE chat_id=?1 AND kind='group')",[id],|r|r.get::<_,bool>(0)).map_err(sql)?{return Ok(None)}
        let keys=db.prepare_cached("SELECT member_key FROM mail_chat_copies JOIN mail_chat_line_info USING(chat_id,seq)
             WHERE chat_id=?1 AND sent_id=?2 AND state='waiting' AND request IS NOT NULL").map_err(sql)?
            .query_map(params![id,line],|r|r.get::<_,String>(0)).map_err(sql)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sql)?;
        Ok(Some(keys))
    })? else{return Ok(Err(PatchError::NotFound))};
    if keys.is_empty() || keys.iter().any(|k| k.contains('@')) {
        return store.patch_chat(account, id, patch, None, Some(&[]));
    }
    let receipt = {
        let db = conn
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))?;
        let sender = member(&db, "id", account)?.ok_or(Refusal::Recipient)?;
        public_id(&sender.key, line)
    };
    let mut received = Vec::new();
    for key in keys {
        let peer = {
            let db = conn
                .lock()
                .map_err(|_| anyhow!("account DB lock poisoned"))?;
            let Some(peer) = member(&db, "chat_key", &key)? else {
                if !removed(&db, &key)? {
                    tracing::warn!("unknown group recipient key, check accounts database");
                }
                continue;
            };
            peer
        };
        if store.read_chat(peer.account,|db|db.query_row("SELECT EXISTS(SELECT 1 FROM mail_chat_lines WHERE chat_id=?1 AND mine=0 AND line_id=?2)",
            params![id,receipt],|r|r.get::<_,bool>(0)).map_err(sql))?{received.push(key)}
    }
    store.patch_chat(account, id, patch, None, Some(&received))
}
