// SPDX-License-Identifier: MIT OR Apache-2.0
//! The authenticated edge of the pair queue.

use super::*;
use crate::props::chat_neighbours::Rule;
use ::bus::{
    native_client::{VerifiedCommand, VerifiedConnection},
    native_session::{AgentMarker, Caller, RemoteKind},
};
use std::sync::{RwLock, Weak};
use tokio::sync::OnceCell;

pub(super) mod mesh;
mod retry;
mod send;
mod status;
use send::{CallError, Lookup};

const PEER_TIMEOUT: Duration = Duration::from_secs(2);

fn now_ms() -> i64 {
    let now = datetime::Utc::now().timestamp_millis();
    #[cfg(test)]
    if let Ok(root) = std::env::var("MAILD_TEST_ROOT")
        && let Ok(offset) = std::fs::read_to_string(std::path::Path::new(&root).join("clock"))
        && let Ok(offset) = offset.parse::<i64>()
    {
        return now + offset;
    }
    now
}

pub(in crate::jmap::chat) async fn lookup(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    sender: Member,
    address: String,
) -> Result<Value> {
    let home = Home {
        db: db.conn.clone(),
        store: store.clone(),
        domains: domains.clone(),
    };
    tokio::task::spawn_blocking(move || match home.find_person(&sender, &address, Lookup::LivePair) {
        Ok(p) => {
            Ok(json!({"available":true,"chatId":home.store.standing_chat(sender.account,&p.key,&PairAddresses::default())?}))
        }
        Err(e) => match e.downcast_ref::<Refusal>() {
            Some(Refusal::Peer(code, node)) => {
                Ok(json!({"available":false,"chatId":null,"reason":{"code":code,"node":node}}))
            }
            Some(_) => Ok(json!({"available":false,"chatId":null})),
            None => Err(e),
        },
    })
    .await?
}

pub(crate) fn reason(db: &Connection, id: &str, seq: i64, row: &mut Value) -> mds::Result<bool> {
    let Some(key) = db
        .query_row(
            "SELECT peer_key FROM mail_chats WHERE chat_id=?1 AND instr(peer_key,'@')>0",
            [id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(sql)?
    else {
        return Ok(false);
    };
    let code=db.query_row("SELECT CASE WHEN a.tries=0 AND a.reason IN ('queued','away') THEN coalesce((
        SELECT h.reason FROM mail_chat_attempts h JOIN mail_chat_copies q USING(chat_id,seq,member_key)
        WHERE h.chat_id=a.chat_id AND h.seq<=a.seq AND q.state='waiting' ORDER BY h.seq LIMIT 1
        ),a.reason) ELSE a.reason END FROM mail_chat_attempts a WHERE a.chat_id=?1 AND a.seq=?2",params![id,seq],|r|r.get::<_,String>(0)).optional().map_err(sql)?;
    if let Some(code) = code {
        row["reason"] = json!({"code":code,"node":domain(&key).split('.').next()});
    }
    Ok(true)
}

// A first filing and its retries hold the address until remember commits.
// Only weak references stay here, so an error or panic releases the claim.
#[derive(Default)]
struct People(std::collections::HashMap<String, Weak<str>>);

impl People {
    fn claim(&mut self, p: &Person) -> Option<Arc<str>> {
        if let Some(address) = self.0.get(&p.key).and_then(Weak::upgrade) {
            return (address.as_ref() == p.email).then_some(address);
        }
        self.0.retain(|_, address| address.strong_count() != 0);
        let address: Arc<str> = Arc::from(p.email.as_str());
        self.0.insert(p.key.clone(), Arc::downgrade(&address));
        Some(address)
    }
}

#[derive(Default)]
pub(crate) struct Peers {
    process: Arc<Mutex<mesh::Process>>,
    people: Mutex<People>,
    slots: Mutex<std::collections::HashMap<String, Weak<tokio::sync::Semaphore>>>,
    calls: Mutex<std::collections::HashMap<String, std::collections::VecDeque<i64>>>,
    stale_calls: Mutex<std::collections::HashMap<String, std::collections::VecDeque<i64>>>,
    session: RwLock<Weak<Session>>,
    clocks: Mutex<std::collections::HashMap<String, retry::Clock>>,
}

pub(crate) struct Session {
    home: Home,
    bus: Arc<VerifiedConnection>,
    identity: OnceCell<Identity>,
}

struct Identity {
    node: String,
    account: String,
    enforce: bool,
}

fn account_name() -> Option<String> {
    let mut buf = vec![0u8; 16384];
    let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut ptr = std::ptr::null_mut();
    // NSS writes to our record and buffer. Copy the name before dropping both.
    unsafe {
        if libc::getpwuid_r(
            libc::geteuid(),
            record.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut ptr,
        ) != 0
            || ptr.is_null()
        {
            return None;
        }
        Some(
            std::ffi::CStr::from_ptr((*ptr).pw_name)
                .to_str()
                .ok()?
                .to_owned(),
        )
    }
}

impl Session {
    pub(crate) fn new(
        db: &Db,
        store: &Arc<SqliteMailStore>,
        domains: &::props::Runtime,
        bus: &Arc<VerifiedConnection>,
    ) -> Arc<Self> {
        let session = Arc::new(Self {
            home: Home {
                db: db.conn.clone(),
                store: store.clone(),
                domains: domains.clone(),
            },
            bus: bus.clone(),
            identity: OnceCell::new(),
        });
        *store.groups.peers.session.write().unwrap() = Arc::downgrade(&session);
        session
    }

    async fn identity(&self) -> Option<&Identity> {
        #[cfg(test)]
        if self.identity.get().is_none()
            && std::env::var_os("MAILD_TEST_ROOT")
                .is_some_and(|root| std::path::Path::new(&root).join("identity-slow").exists())
        {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        self.identity
            .get_or_try_init(|| async {
                tokio::time::timeout(Duration::from_secs(2), async {
                    #[cfg(test)]
                    if std::env::var_os("MAILD_TEST_ROOT").is_some_and(|root| {
                        std::path::Path::new(&root)
                            .join("identity-unreadable")
                            .exists()
                    }) {
                        return None;
                    }
                    let client = self.bus.client();
                    let (ping, info, account) = tokio::join!(
                        client.call("noded", "noded.ping", Value::Null),
                        client.call("noded", "noded.info", Value::Null),
                        tokio::task::spawn_blocking(account_name)
                    );
                    let ping = ping.ok()?;
                    let policy = ping["meta"]["remote_policy"].as_str().unwrap_or("off");
                    Some(Identity {
                        node: info.ok()?["node"].as_str()?.into(),
                        account: account.ok()??,
                        enforce: policy == "enforce",
                    })
                })
                .await
                .ok()
                .flatten()
                .ok_or(())
            })
            .await
            .ok()
    }

    pub(crate) async fn watch(self: Arc<Self>) {
        let mut settings = self.home.store.groups.settings.0.subscribe();
        let mut previous = Rule::default();
        let mut checked = 0_i64;
        let mut tick = tokio::time::interval(Duration::from_secs(3));
        let mut unreadable = false;
        loop {
            let rule = settings.borrow_and_update().clone();
            if rule.unreadable {
                unreadable = true;
                if settings.changed().await.is_err() {
                    break;
                }
                continue;
            }
            if !rule.neighbours.is_empty() {
                #[cfg(test)]
                tokio::task::spawn_blocking(|| hold_once("watch-identity"))
                    .await
                    .unwrap();
                self.identity().await;
                // The setting may have changed while that was read, and been
                // unreadable in between: a node that came back then was turned
                // away. Look again, and ask each one as after a read failure.
                if settings.has_changed().unwrap_or(false) {
                    unreadable = true;
                    continue;
                }
            }
            self.home.release_removed(&rule);
            if previous.neighbours != rule.neighbours {
                self.home.sync_work();
            }
            // A node that came back while the setting could not be read was
            // turned away, so its timer still runs. Ask each one again.
            let asked = std::mem::take(&mut unreadable);
            for node in &rule.neighbours {
                if asked || !previous.neighbours.contains(node) {
                    self.home.hello(node);
                }
            }
            self.home.refresh_routes();
            previous = rule;
            loop {
                tokio::select! {
                    changed=settings.changed()=>{if changed.is_err(){return} break}
                    _=self.home.store.groups.account_removed.notified(),if !previous.neighbours.is_empty()=>{}
                    _=tick.tick(),if !previous.neighbours.is_empty()=>{}
                }
                // Other writers can delete an account without running our hook.
                // The removal log is append-only. Inspect seats only for new keys.
                let home = self.home.clone();
                if let Ok(Ok((last, needed))) = tokio::task::spawn_blocking(move || {
                    let db = home.conn()?;
                    Ok::<_, anyhow::Error>(db.query_row(
                        "SELECT COALESCE(MAX(rowid),0),EXISTS(
                         SELECT 1 FROM removed_chat_keys k CROSS JOIN chat_mesh m
                         CROSS JOIN json_each(m.snapshot,'$.seats') j
                         WHERE k.rowid>?1 AND j.value->>'$.who.key'=k.chat_key||'@'||k.domain
                         AND j.value->>'$.left' IS NULL AND NOT EXISTS(
                            SELECT 1 FROM chat_mesh_removed r WHERE r.chat_id=m.chat_id
                            AND r.member_key=j.value->>'$.who.key'))
                       FROM removed_chat_keys",
                        [checked],
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)),
                    )?)
                })
                .await
                {
                    checked = last;
                    if needed {
                        self.home.sync_work()
                    }
                }
            }
        }
    }

    pub(crate) async fn dispatch(&self, cmd: VerifiedCommand) {
        let command = &cmd.command().command;
        let deadline = tokio::time::Instant::now() + REFUSAL_FLOOR;
        let caller = cmd.caller();
        let result = if self.over_limit(&caller, false) {
            // Reserve a few replies so an in-flight call can learn the new ID.
            if matches!(command.as_str(), "maild.peer.line" | "maild.peer.change")
                && !self.over_limit(&caller, true)
            {
                match self.handle(&cmd, true).await {
                    Ok(reply) if reply["error"] == "session" => Ok(reply),
                    _ => Err("rate"),
                }
            } else {
                Err("rate")
            }
        } else if matches!(command.as_str(), "maild.nodes" | "maild.history") {
            if matches!(cmd.caller(), Caller::Local(_)) {
                let home = self.home.clone();
                let history = command == "maild.history";
                tokio::task::spawn_blocking(move || home.status(history))
                    .await
                    .map_err(|_| "store")
                    .and_then(|r| r.map_err(|_| "store"))
            } else {
                Err("localOnly")
            }
        } else {
            self.handle(&cmd, false).await
        };
        let answer = match result {
            Ok(value) => value,
            Err(reason) => json!({"error":reason}),
        };
        #[cfg(test)]
        let answer = if command == "maild.peer.line" {
            std::env::var_os("MAILD_TEST_ROOT")
                .and_then(|root| {
                    std::fs::read_to_string(std::path::Path::new(&root).join("line-reply")).ok()
                })
                .and_then(|body| serde_json::from_str(&body).ok())
                .unwrap_or(answer)
        } else {
            answer
        };
        if command == "maild.peer.person" {
            tokio::time::sleep_until(deadline).await;
        }
        let rc = if answer.get("error").is_some() && answer["error"] != "session" {
            10
        } else {
            0
        };
        let problem = mesh::failure(&answer);
        if answer["error"] != "rate"
            && (rc != 0
                || problem.is_some()
                || answer["to"][0]["state"]
                    .as_str()
                    .is_some_and(|s| s != "filed"))
        {
            let node = match cmd.caller() {
                Caller::Remote(peer) => peer.node.as_str(),
                _ => "",
            };
            let node = node.to_owned();
            let command = match command.as_str() {
                "maild.peer.person" => "maild.peer.person",
                "maild.peer.line" => "maild.peer.line",
                "maild.peer.hello" => "maild.peer.hello",
                "maild.peer.change" => "maild.peer.change",
                "maild.peer.consent" => "maild.peer.consent",
                "maild.peer.group" => "maild.peer.group",
                "maild.peer.list" => "maild.peer.list",
                "maild.peer.withdraw" => "maild.peer.withdraw",
                "maild.nodes" => "maild.nodes",
                "maild.history" => "maild.history",
                _ => "maild.peer.unknown",
            };
            let reason = answer["error"]
                .as_str()
                .or(problem)
                .or(answer["to"][0]["reason"].as_str())
                .unwrap_or("invalid")
                .to_owned();
            let home = self.home.clone();
            let _ =
                tokio::task::spawn_blocking(move || home.history(&node, command, &reason)).await;
        }
        crate::blob_lane::bounded_response(self.bus.client().respond(
            cmd.command(),
            rc,
            &answer.to_string(),
        ))
        .await;
    }

    fn over_limit(&self, caller: &Caller, reserve: bool) -> bool {
        let Caller::Remote(peer) = caller else {
            return false;
        };
        let now = now_ms();
        let peers = &self.home.store.groups.peers;
        let (calls, limit) = if reserve {
            (&peers.stale_calls, 16)
        } else {
            (&peers.calls, 600)
        };
        #[cfg(test)]
        let limit = if !reserve
            && std::env::var_os("MAILD_TEST_ROOT").is_some_and(|root| {
                std::path::Path::new(&root)
                    .join("small-call-budget")
                    .exists()
            }) {
            8
        } else {
            limit
        };
        let mut calls = calls.lock().unwrap();
        let cutoff = now - 60_000;
        calls.retain(|_, times| times.back().is_some_and(|last| *last > cutoff));
        if calls.len() >= 1024 && !calls.contains_key(&peer.node) {
            return true;
        }
        let times = calls.entry(peer.node.clone()).or_default();
        while times.front().is_some_and(|first| *first <= cutoff) {
            times.pop_front();
        }
        if times.len() >= limit {
            return true;
        }
        times.push_back(now);
        false
    }

    async fn handle(&self, cmd: &VerifiedCommand, reserve: bool) -> Result<Value, &'static str> {
        let rule = self.home.rule();
        if rule.unreadable {
            return Err("later");
        }
        // Observe mode may omit the verified remote principal entirely.
        if !rule.neighbours.is_empty() && !self.identity().await.ok_or("later")?.enforce {
            return Err("policy");
        }
        let Caller::Remote(peer) = cmd.caller() else {
            return Err("remoteOnly");
        };
        if !rule.neighbours.contains(&peer.node) {
            return Err("notNeighbour");
        }
        if peer.service.as_deref() != Some("maild") {
            return Err("service");
        }
        let local = self.identity().await.ok_or("later")?;
        if peer.node == local.node {
            return Err("remoteOnly");
        }
        if !peer.account.name_resolved || peer.account.name != local.account {
            return Err("account");
        }
        if peer.agent == AgentMarker::Agent
            || peer.allow.as_deref().is_none_or(str::is_empty)
            || peer.kind != Some(RemoteKind::Intent)
        {
            return Err("allow");
        }
        let body = crate::bus::try_resolve_args(cmd.command()).map_err(|_| "invalid");
        // A pair packet with only its kind changed has no group protocol version.
        if let Ok(b) = &body
            && cmd.command().command == "maild.peer.line"
            && b["kind"] == "group"
            && b.get("group").is_none()
            && b.get("for").is_none()
        {
            return Err("update");
        }
        #[cfg(test)]
        if matches!(
            cmd.command().command.as_str(),
            "maild.peer.change" | "maild.peer.line"
        ) {
            tokio::task::spawn_blocking(|| hold_once("before-session"))
                .await
                .unwrap();
        }
        // Identity resolution can yield while the neighbour setting changes.
        let current = self.home.rule();
        if current.unreadable {
            return Err("later");
        }
        if !current.neighbours.contains(&peer.node) {
            return Err("notNeighbour");
        }
        if let Ok(b) = &body
            && b["v"] == 1
            && let Some(reply) = self.home.stale(&cmd.command().command, b)
        {
            return Ok(reply);
        }
        if reserve {
            return Err("rate");
        }
        let node = peer.node.clone();
        let incoming = if peer.allow.as_deref().unwrap().starts_with("standing-") {
            "standing"
        } else {
            "timed"
        };
        let local = local.node.clone();
        let home = self.home.clone();
        let command = cmd.command().command.clone();
        tokio::task::spawn_blocking(move || {
            let rule = home.rule();
            if rule.unreadable {
                return Err("later");
            }
            if !rule.neighbours.contains(&node) {
                return Err("notNeighbour");
            }
            if let Ok(b) = &body
                && b["v"] == 1
                && let Some(reply) = home.stale(&command, b)
            {
                return Ok(reply);
            }
            home.contact(&node, Some(incoming), None);
            home.online(&node);
            // Whatever it asks, the node is back.
            let body = body?;
            if body["v"] == 1 && command == "maild.peer.withdraw" && body.get("line").is_some() {
                return home.withdraw(&node, &local, &body).map_err(|_| "invalid");
            }
            if body["v"] == 1
                && command == "maild.peer.person"
                && matches!(body["kind"].as_str(), Some("pair" | "group"))
            {
                return home.person(&body, &node, &local).map_err(|_| "unavailable");
            }
            if body["v"] == 1 && body["kind"] == "group" {
                return home
                    .log_storage_full(&node, home.mesh_handle(&command, body, &node, &local))
                    .map_err(|e| match e.to_string().as_str() {
                        "bounds" => "bounds",
                        "later" => "later",
                        "differentRequest" => "differentRequest",
                        "actor" => "actor",
                        _ => "invalid",
                    });
            }
            if body["v"] != 1 || body["kind"] != "pair" {
                return Err("update");
            }
            match command.as_str() {
                "maild.peer.hello" => home.greeting(&node, &body).map_err(|_| "later"),
                "maild.peer.line" => home.receive_pair(body, &node, &local).map_err(|e| {
                    tracing::warn!(%e,"peer filing failed");
                    "later"
                }),
                _ => Err("update"),
            }
        })
        .await
        .map_err(|_| "later")?
    }
}

impl Home {
    fn rule(&self) -> Rule {
        self.store.groups.settings.0.borrow().clone()
    }

    /// Taken after a panic too: one interrupted filing must not stop every line.
    fn people(&self) -> std::sync::MutexGuard<'_, People> {
        self.store
            .groups
            .peers
            .people
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn policy(&self, local: &str, remote: &str) -> Result<bool> {
        let rule = self.rule();
        Ok(!rule.unreadable
            && !rule.chat_group.is_empty()
            && rule
                .node(domain(remote))
                .is_some_and(|n| rule.neighbours.contains(n))
            && tokio::runtime::Handle::current().block_on(group(&self.domains, domain(local)))?
                == rule.chat_group)
    }

    fn person(&self, body: &Value, node: &str, local: &str) -> Result<Value> {
        let address = body["address"].as_str().unwrap_or("");
        let rule = self.rule();
        let from: Person = serde_json::from_value(body["from"].clone())?;
        anyhow::ensure!(
            valid_sender(&from, node, &rule) && rule.node(domain(address)) == Some(local)
        );
        if !self.policy(address, &from.email)? {
            return Ok(json!({"error":"notAllowed"}));
        }
        if body["kind"] == "group" {
            let mailbox = self.group_mailbox(address)?;
            anyhow::ensure!(
                mailbox.access.is_open()
                    && rule.node(domain(&mailbox.address)) == Some(local)
                    && self.policy(&mailbox.address, &from.email)?
            );
            return Ok(
                json!({"key":full_key(&mailbox.key,&mailbox.address),"email":mailbox.address,"name":mailbox.name}),
            );
        }
        let db = self.conn()?;
        let person = member(&db, "email", address)?.ok_or(Refusal::Recipient)?;
        anyhow::ensure!(person.access.is_open());
        Ok(json!({"key":full_key(&person.key,address),"name":person.name}))
    }

    fn group_mailbox(&self, address: &str) -> Result<Member> {
        crate::jmap::chat::person::mailbox_at(&*self.conn()?, address_spellings(address))?
            .ok_or_else(|| Refusal::Recipient.into())
    }
}

fn valid_sender(from: &Person, node: &str, rule: &Rule) -> bool {
    let Some((key, _)) = from.key.split_once('@') else {
        return false;
    };
    let Some((user, host)) = from.email.split_once('@') else {
        return false;
    };
    rule.node(host) == Some(node)
        && !user.is_empty()
        && from.email.len() <= 254
        && user
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
        && from.key == full_key(key, &from.email)
        && Uuid::parse_str(key).is_ok_and(|id| id.get_version_num() == 4 && id.to_string() == key)
        && from
            .name
            .as_ref()
            .is_none_or(|n| n.len() <= 512 && !n.chars().any(char::is_control))
}

fn check_person(db: &Connection, p: &Person) -> Result<Result<(), &'static str>> {
    let address = db
        .query_row(
            "SELECT address FROM chat_people WHERE full_key=?1",
            [&p.key],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if let Some(address) = address {
        return Ok(if address == p.email {
            Ok(())
        } else {
            Err("sender")
        });
    }
    let count = db.query_row(
        "SELECT count(*) FROM chat_people WHERE domain=?1",
        [domain(&p.email)],
        |r| r.get::<_, i64>(0),
    )?;
    Ok(if count < 5000 { Ok(()) } else { Err("rate") })
}

fn remember(db: &Connection, p: &Person) -> Result<()> {
    let changed = db.execute(
        "INSERT INTO chat_people(full_key,domain,address,name,answered_at) VALUES(?1,?2,?3,?4,?5)
         ON CONFLICT(full_key) DO UPDATE SET name=excluded.name,answered_at=excluded.answered_at,
            last_answer=CASE WHEN last_answer='gone' THEN last_answer END
         WHERE address=excluded.address",
        params![
            p.key,
            domain(&p.email),
            p.email,
            p.name,
            datetime::Utc::now().timestamp_millis()
        ],
    )?;
    anyhow::ensure!(changed == 1, "senderMismatch");
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireLine {
    id: Uuid,
    from: Person,
    text: String,
    topic: String,
    time: i64,
    #[serde(default)]
    quiet: bool,
}

fn remote_member(p: &Person) -> Member {
    Member {
        account: 0,
        address: p.email.clone(),
        key: p.key.clone(),
        quota: 0,
        name: p.name.clone(),
        allowed: None,
        access: ChatAccess::Open,
    }
}

impl Home {
    fn receive_pair(&self, body: Value, node: &str, local: &str) -> Result<Value> {
        let reject = |code: &str| json!({"error":code});
        if body.get("files").is_some() || body["line"].get("files").is_some() {
            return Ok(reject("remoteFiles"));
        }
        let Ok(wire) = serde_json::from_value::<WireLine>(body["line"].clone()) else {
            return Ok(reject("invalid"));
        };
        let Some(to) = body["to"]
            .as_array()
            .filter(|v| v.len() == 1)
            .and_then(|v| v[0].as_str())
        else {
            return Ok(reject("target"));
        };
        let rule = self.rule();
        if !valid_sender(&wire.from, node, &rule) {
            return Ok(reject("sender"));
        }
        let Some((key, host)) = to.split_once('@') else {
            return Ok(reject("target"));
        };
        if rule.node(host) != Some(local)
            || !Uuid::parse_str(key)
                .is_ok_and(|id| id.get_version_num() == 4 && id.to_string() == key)
        {
            return Ok(reject("target"));
        }
        let Some(id) = body["chat"].as_str().and_then(|s| Uuid::parse_str(s).ok()) else {
            return Ok(reject("chat"));
        };
        if if wire.topic.is_empty() {
            standing_id(&wire.from.key, to) != id.to_string()
        } else {
            id.get_version_num() != 4
        } {
            return Ok(reject("chat"));
        }
        if wire.text.is_empty() || wire.text.len() > MAX_TEXT_BYTES {
            return Ok(reject("text"));
        }
        if wire.topic.chars().count() > MAX_TOPIC_CHARS || email::header_value(&wire.topic).is_err()
        {
            return Ok(reject("topic"));
        }
        let result = |state: &str, reason: &str| json!({"revision":0,"to":[{"key":to,"state":state,"reason":reason}]});
        let too_many = || result("later", "rate");
        let allowed = self.policy(&format!("@{host}"), &wire.from.email)?;
        #[cfg(test)]
        hold_once("unopened");
        let now = now_ms();
        // Held around the checks and around each storing after a filing, never
        // over the filing itself: a line of another neighbour must not wait
        // for it. Taken before the connection, as the storing takes it.
        let mut people = self.people();
        #[cfg(test)]
        if std::env::var_os("MAILD_TEST_ROOT")
            .is_some_and(|root| std::path::Path::new(&root).join("panic-people").exists())
        {
            panic!("fixture: a panic while the people lock is held");
        }
        let (target, full, _claim) = {
            let db = self.conn()?;
            if !mesh::budget(&db, &wire, now)? {
                return Ok(too_many());
            }
            // Before the target is looked at, so the time taken tells nothing.
            if !allowed {
                return Ok(result("later", "notAllowed"));
            }
            // Too many people from there: a line that is here already is
            // confirmed, and any other gets one answer, whoever it is for.
            let full = match check_person(&db, &wire.from)? {
                Ok(()) => false,
                Err("rate") => true,
                Err(code) => return Ok(reject(code)),
            };
            let Some(claim) = people.claim(&wire.from) else {
                return Ok(reject("sender"));
            };
            let Some(m) = member(&db, "chat_key", key)? else {
                if full {
                    return Ok(too_many());
                }
                let gone=db.query_row("SELECT EXISTS(SELECT 1 FROM removed_chat_keys WHERE chat_key=?1 AND domain=?2)",
                    params![key,domain(to)],|r|r.get::<_,bool>(0))?;
                return Ok(if gone {
                    result("gone", "gone")
                } else {
                    result("later", "unknown")
                });
            };
            (m, full, claim)
        };
        drop(people);
        if full_key(key, &target.address) != to {
            return Ok(if full { too_many() } else { reject("target") });
        }
        let chat = Chat {
            id: id.to_string(),
            topic: wire.topic,
            peer_key: wire.from.key.clone(),
            addresses: Default::default(),
        };
        let line = wire.id.to_string();
        let filed = result("filed", "ok");
        if self.store.chat_receipt(target.account, &chat, &line)? {
            if !full {
                let _people = self.people();
                remember(&*self.conn()?, &wire.from)?;
            }
            return Ok(filed);
        }
        if full {
            return Ok(too_many());
        }
        if let Some(existing) = self.store.chat(target.account, &chat.id)?
            && (existing.peer_key != chat.peer_key || existing.topic != chat.topic)
        {
            return Ok(reject("chat"));
        }
        if target.access == ChatAccess::Locked {
            return Ok(result("later", "locked"));
        }
        let sender = remote_member(&wire.from);
        let raw = compose(&sender, &target, &chat.topic, &wire.text, &[])?;
        #[cfg(test)]
        hold_once("size");
        let _lane = self.store.groups.lane(target.account);
        let binding = body.get("for").is_some();
        let note = (
            chat.id.clone(),
            chat.peer_key.clone(),
            line.clone(),
            to.to_string(),
        );
        if binding {
            match self.noted(&note, &body) {
                Err(reply) => return Ok(reply),
                Ok(Some(code)) => return Ok(result("dropped", &code)),
                Ok(None) => {}
            }
        }
        if self.store.chat_receipt(target.account, &chat, &line)? {
            let _people = self.people();
            remember(&*self.conn()?, &wire.from)?;
            return Ok(filed);
        }
        if !self.policy(&target.address, &wire.from.email)? {
            return Ok(result("later", "notAllowed"));
        }
        let current = member(&*self.conn()?, "id", target.account)?;
        // An earlier attempt can still file the line while this one waits for the lane.
        if current
            .as_ref()
            .is_some_and(|m| m.access == ChatAccess::Off)
        {
            return Ok(result("dropped", "unavailable"));
        }
        if current.as_ref() != Some(&target) {
            return Ok(result("later", "changed"));
        }
        // A retry with a smaller quota must first see an earlier filing.
        if raw.len() > self.store.max_message_size
            || (target.quota > 0 && raw.len() as u64 > target.quota)
        {
            if binding {
                self.note(note, "tooLarge")
            }
            return Ok(result("dropped", "tooLarge"));
        }
        checkpoint("peer-before-file");
        #[cfg(test)]
        hold_once("filing");
        let received = (|| {
            let blob = self.store.put_blob(&raw)?;
            let message = import(blob, &parse(&raw)?, wire.time.clamp(0, now));
            self.store.file_line(
                target.account,
                target.quota,
                &chat,
                &line,
                &message,
                &[],
                false,
                |db, seq| {
                    let unread_notified = wire.quiet
                        && db
                            .query_row(
                                &format!(
                                    "SELECT EXISTS(SELECT 1 FROM mail_chat_peer_notifications n
                        JOIN mail_chat_lines l USING(chat_id,seq)
                        WHERE n.chat_id=?1 AND {visible} AND NOT EXISTS(
                            SELECT 1 FROM membership m WHERE m.item_id=l.item_id AND m.flags & ?2<>0
                        ))",
                                    visible = crate::mailstore::chat::VISIBLE
                                ),
                                params![chat.id, Flags::SEEN],
                                |r| r.get::<_, bool>(0),
                            )
                            .map_err(sql)?;
                    if unread_notified {
                        db.execute(
                            "UPDATE mail_chat_pending SET notify=0 WHERE chat_id=?1 AND seq=?2",
                            params![chat.id, seq],
                        )
                        .map_err(sql)?;
                    } else {
                        db.execute(
                            "INSERT INTO mail_chat_peer_notifications
                            SELECT chat_id,?2 FROM mail_chats WHERE chat_id=?1 AND NOT muted
                            ON CONFLICT(chat_id) DO UPDATE SET seq=excluded.seq",
                            params![chat.id, seq],
                        )
                        .map_err(sql)?;
                    }
                    Ok(())
                },
            )
        })();
        match received {
            Ok(_) => {
                {
                    let _people = self.people();
                    remember(&*self.conn()?, &wire.from)?;
                }
                checkpoint("peer-filed");
                Ok(filed)
            }
            Err(e) if matches!(e.downcast_ref(), Some(Refusal::OverQuota)) => {
                Ok(result("later", "mailboxFull"))
            }
            Err(e) => Err(e),
        }
    }
}
