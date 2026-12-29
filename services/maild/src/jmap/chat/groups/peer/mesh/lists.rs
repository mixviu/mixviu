// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::jmap::chat::groups::send::message;
#[derive(Serialize, Deserialize)]
pub(super) struct Update {
    since: At,
    snapshot: Option<Snapshot>,
    log: Vec<Entry>,
}

fn changes(db: &Connection, id: &str, after: i64) -> Result<Vec<Entry>> {
    let mut q = db.prepare(
        "SELECT record FROM chat_mesh_log WHERE chat_id=?1 AND revision>?2 ORDER BY position",
    )?;
    q.query_map(params![id, after], |r| r.get::<_, String>(0))?
        .map(|row| Ok(serde_json::from_str(&row?)?))
        .collect()
}
pub(super) fn known(db: &Connection, id: &str, a: &At) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_mesh_log WHERE chat_id=?1 AND tag=?2 AND revision=?3)",
        params![id, a.tag, a.revision],
        |r| r.get(0),
    )?)
}
fn update(db: &Connection, g: &Group, n: &str, mut since: At, seen: &At) -> Result<Update> {
    let id = g.id();
    let mut snapshot =
        Snapshot::read(db, &id)?.filter(|s| s.seats.iter().any(|m| node(&m.who) == n));
    let mut log = vec![];
    if let Some(s) = &mut snapshot {
        let claim = if seen.revision > since.revision {
            seen.clone()
        } else {
            since.clone()
        };
        if !known(db, &id, &since)? {
            since = At::default()
        }
        log = changes(db, &id, since.revision)?;
        if !s.active().any(|p| node(p) == n) {
            if claim.revision >= s.at.revision {
                s.at = claim;
            }
            s.topic.clear();
            s.seats.retain(|m| node(&m.who) == n);
            log.retain(|e| e.who.iter().any(|p| node(p) == n));
        }
    }
    Ok(Update {
        since,
        snapshot,
        log,
    })
}
pub(super) fn install(
    db: &mut Connection,
    g: &Group,
    local: &str,
    u: Update,
    seen: &At,
    requested: Option<&At>,
) -> Result<At> {
    let id = g.id();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut old = Snapshot::read(&tx, &id)?.unwrap_or_default();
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
                    && !(answer && closed && old.includes(local)) =>
        {
            if answer && closed && !old.includes(local) {
                old.save(&tx, g)?;
                tx.commit()?;
            }
            return Ok(old.at);
        }
        Some(s) => {
            anyhow::ensure!(
                valid_topic(&s.topic)
                    && s.active().count() <= LIMIT
                    && s.seats.iter().any(|m| node(&m.who) == local)
                    && s.at.well_formed()
                    && !s.ended
            );
            anyhow::ensure!(u.since.revision == 0 || known(&tx, &id, &u.since)?);
            for e in u.log {
                anyhow::ensure!(
                    e.at.revision <= s.at.revision
                        && e.at.valid(s.at.revision)
                        && e.who.len() <= LIMIT
                );
                e.write(&tx, g, local)?;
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
        s.seats.clear()
    }
    s.save(&tx, g)?;
    tx.commit()?;
    Ok(s.at)
}
enum ListWork {
    Notice(Group, At),
    Removal(Group, String),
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
            {
                let mut db = self.conn()?;
                let base = Snapshot::read(&db, &g.id())?
                    .unwrap_or_default()
                    .at
                    .revision;
                anyhow::ensure!(a.valid(base) && seen.valid(base), "bounds");
                heard(&mut db, g, &a, caller)?;
                heard(&mut db, g, &seen, caller)?;
            }
            if let Some(v) = b.get("removed") {
                self.remove_keys(
                    g,
                    caller,
                    &serde_json::from_value::<Vec<String>>(v.clone())?,
                )?
            }
            self.sync_work();
            return Ok(json!(update(&*self.conn()?, g, caller, a, &seen)?));
        }
        if !g.valid(&self.rule(), caller) {
            return Ok(json!({"error":"home"}));
        }
        let u: Update = serde_json::from_value(b["update"].clone())?;
        let current = Snapshot::read(&*self.conn()?, &g.id())?.unwrap_or_default();
        let mine = &current.at;
        let confirm = current.includes(local)
            && u.snapshot
                .as_ref()
                .is_some_and(|s| s.at.revision == mine.revision && !s.includes(local));
        let sure = self.process().peers.get(caller).is_some_and(|n| {
            !n.unsure && n.known.as_deref() == b["mine"].as_str() && n.known.is_some()
        });
        if confirm || !sure || u.since.revision > mine.revision {
            self.want(g, &a, caller);
            return Ok(json!({"at":mine}));
        }
        let at = install(&mut *self.conn()?, g, local, u, &a, None)?;
        checkpoint("mesh-installed");
        self.sync_work();
        Ok(json!({"at":at}))
    }
    pub(super) fn want(&self, g: &Group, seen: &At, caller: &str) {
        self.request_list(g, seen, caller, None)
    }
    pub(super) fn request_list(
        &self,
        g: &Group,
        seen: &At,
        caller: &str,
        waiting: Option<(i32, delivery::Note, Value)>,
    ) {
        let name = format!("fetch:{}", g.id());
        if !self.process().busy.insert(name.clone()) {
            return;
        }
        let (home, g, seen, caller) = (self.clone(), g.clone(), seen.clone(), caller.to_owned());
        tokio::task::spawn_blocking(move || {
            let fetched = home.fetch(&g, &seen);
            if let Some((account, key, sid)) = waiting
                && matches!(fetched.as_ref().err().and_then(|e|e.downcast_ref::<Refusal>()),Some(Refusal::Peer(code,_)) if code=="bounds")
            {
                let _lane = home.store.groups.lane(account);
                home.note_in_session(key, "bounds", Some(&sid));
            }
            let ok = fetched.is_ok();
            home.process().busy.remove(&name);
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
        let at = Snapshot::read(&*self.conn()?, &g.id())?
            .unwrap_or_default()
            .at;
        let reply = self
            .call_peer(
                g.node(),
                "maild.peer.list",
                json!({"kind":"group","group":g,"at":at,"seen":seen}),
            )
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
        install(
            &mut *self.conn()?,
            g,
            &local,
            serde_json::from_value(reply)?,
            seen,
            Some(&at),
        )?;
        self.sync_work();
        Snapshot::read(&*self.conn()?, &g.id())?.ok_or_else(|| anyhow!("list"))
    }
    fn divider(&self, id: &str, key: &str, e: &Entry) -> Result<()> {
        let (s, m) = {
            let db = self.conn()?;
            let Some(m) = member(&db, "chat_key", bare(key))? else {
                anyhow::ensure!(removed(&db, bare(key))?);
                return Ok(());
            };
            (
                Snapshot::read(&db, id)?.ok_or_else(|| anyhow!("missing group"))?,
                m,
            )
        };
        anyhow::ensure!(person(&m).key == key);
        let account = m.account;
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
        checkpoint("mesh-divider");
        self.store.group_changed(account, id);
        Ok(())
    }
    fn sync_pass(&self) -> Result<bool> {
        let (tasks, owed) = {
            let db = self.conn()?;
            let tasks=db.prepare("SELECT position,member_key,chat_id,record FROM chat_mesh_dividers JOIN chat_mesh_log USING(position) ORDER BY position")?.query_map([],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            db.execute(
                "DELETE FROM chat_mesh_owed WHERE closed_at<?1",
                [now_ms() - 604800000],
            )?;
            let owed=db.prepare("SELECT home,nonce,node,o.revision,o.tag FROM chat_mesh_owed o JOIN chat_mesh USING(chat_id)")?.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,At{revision:r.get(3)?,tag:r.get(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            (tasks, owed)
        };
        let mut retry = false;
        let mut blocked = HashSet::new();
        for (pos, k, id, data) in tasks {
            if blocked.contains(&k)
                || self
                    .divider(&id, &k, &serde_json::from_str(&data)?)
                    .is_err()
            {
                blocked.insert(k);
                retry = true;
                continue;
            }
            self.conn()?.execute(
                "DELETE FROM chat_mesh_dividers WHERE position=?1 AND member_key=?2",
                params![pos, k],
            )?;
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
                retry |= worker.join().expect("list worker")?;
            }
            Ok(())
        })?;
        Ok(retry)
    }
    fn sync_node(&self, n: String, rows: Vec<ListWork>) -> Result<bool> {
        let mut retry = false;
        let mut calls = 0;
        for row in rows {
            let (g, at) = match row {
                ListWork::Removal(g, key) => {
                    let local = self.local_node()?;
                    if n != local {
                        let rule = self.rule();
                        if (!rule.unreadable && !rule.neighbours.contains(&n)) || self.legacy(&n) {
                            continue;
                        }
                        if self.park_lists(&n) {
                            break;
                        }
                        if calls == LIST_CALLS_PER_ROUND {
                            return Ok(true);
                        }
                        calls += 1;
                    }
                    if !self.report_removal(&g, key, &local)? {
                        retry |= !self.park_lists(&n);
                        break;
                    }
                    continue;
                }
                ListWork::Notice(g, at) => (g, at),
            };
            let rule = self.rule();
            if !rule.unreadable && !rule.neighbours.contains(&n) {
                self.conn()?.execute("DELETE FROM chat_mesh_owed WHERE chat_id=?1 AND node=?2 AND revision=?3 AND tag=?4",params![g.id(),n,at.revision,at.tag])?;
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
                self.hello(&n);
                retry = true;
                continue;
            };
            let mine = self.sid();
            let u = update(&*self.conn()?, &g, &n, since.clone(), &since)?;
            let sent = u.snapshot.as_ref().map(|s| &s.at).unwrap_or(&at);
            if calls == LIST_CALLS_PER_ROUND {
                return Ok(true);
            }
            calls += 1;
            let reply = self.call_peer(
                &n,
                "maild.peer.group",
                json!({"kind":"group","group":g,"at":sent,"mine":mine,"update":u}),
            );
            if reply.is_err() {
                retry |= !self.park_lists(&n);
                break;
            }
            if let Ok(v) = &reply
                && let Ok(answer) = serde_json::from_value::<At>(v["at"].clone())
            {
                if heard(&mut *self.conn()?, &g, &answer, &n).is_err() {
                    self.history(&n, "maild.peer.group", "bounds");
                    retry = true;
                    continue;
                }
                self.process().versions.insert((g.id(), n.clone()), answer);
            }
            if reply.is_ok_and(|v| v["at"] == json!(sent)) {
                self.conn()?.execute("DELETE FROM chat_mesh_owed WHERE chat_id=?1 AND node=?2 AND revision<=?3 AND (revision<=?4 OR (revision=?3 AND tag=?5))",params![g.id(),n,sent.revision,at.revision,sent.tag])?;
            } else {
                retry = true
            }
        }
        Ok(retry)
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
                let retry = match tokio::task::spawn_blocking(move || task.sync_pass()).await {
                    Ok(Ok(retry)) => retry,
                    error => {
                        tracing::warn!(?error, "group lists will be retried");
                        true
                    }
                };
                {
                    let mut proc = home.process();
                    if proc.busy.remove("again") {
                        delay = 1;
                        continue;
                    }
                    if !retry {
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
#[test]
fn mesh_install_once_by_tag() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE accounts(id INTEGER PRIMARY KEY)")?;
    crate::db::account::migrate_chat_keys(&mut db)?;
    let g = Group {
        home: "alpha.example.com".into(),
        nonce: Uuid::new_v4(),
    };
    let p = Person {
        key: "a@beta.example.com".into(),
        email: "a@beta.example.com".into(),
        name: None,
    };
    let at = At {
        revision: 1,
        tag: Uuid::new_v4().to_string(),
    };
    let e = Entry {
        at: at.clone(),
        actor: p.clone(),
        line: "one".into(),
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
            },
            &at,
            Some(&at),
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
