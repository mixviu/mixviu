// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[derive(Serialize, Deserialize)]
struct Claim {
    group: Group,
    at: At,
}
fn groups(db: &Connection) -> Result<Vec<(Group, Snapshot)>> {
    let mut q = db.prepare("SELECT home,nonce,snapshot FROM chat_mesh")?;
    q.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?
    .map(|r| {
        let (home, nonce, s) = r?;
        Ok((
            Group {
                home,
                nonce: nonce.parse()?,
            },
            serde_json::from_str(&s)?,
        ))
    })
    .collect()
}
pub(super) fn system(g: &Group) -> Person {
    Person {
        key: String::new(),
        name: None,
        email: format!("maild@{}", g.home),
    }
}
pub(super) fn heard(db: &mut Connection, g: &Group, a: &At, caller: &str) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let Some(mut s) = Snapshot::read(&tx, &g.id())? else {
        anyhow::ensure!(a.valid(0), "bounds");
        return Ok(());
    };
    anyhow::ensure!(a.valid(s.at.revision), "bounds");
    if s.includes(caller) && a.revision >= s.at.revision && *a != s.at {
        let who = s.active().cloned().collect();
        s.at.revision = a.revision;
        commit(
            &tx,
            g,
            &mut s,
            system(g),
            Uuid::new_v4().to_string(),
            None,
            who,
        )?;
    }
    tx.commit()?;
    Ok(())
}
impl Neighbour {
    fn report(&mut self, id: &str) -> bool {
        if !self.unsure && self.asked.as_deref() == Some(id) && self.known.as_deref() == Some(id) {
            return false;
        }
        self.unsure = true;
        !self.greeting
    }
}
impl Home {
    pub(in crate::jmap::chat::groups::peer) fn begin_hello(&self, n: &str) -> bool {
        let mut p = self.process();
        let state = p.peers.entry(n.into()).or_default();
        !std::mem::replace(&mut state.greeting, true)
    }
    pub(in crate::jmap::chat::groups::peer) fn sid(&self) -> String {
        self.process().id.clone()
    }
    pub(super) fn noticed(&self, n: &str, id: &str, refused: bool) {
        let back = {
            let mut p = self.process();
            let state = p.peers.entry(n.into()).or_default();
            if refused {
                state.known = Some(id.into())
            }
            state.report(id)
        };
        if back {
            self.hello(n)
        }
    }
    pub(in crate::jmap::chat::groups::peer) fn greeting(
        &self,
        n: &str,
        b: &Value,
    ) -> Result<Value> {
        if let Some(id) = b["mine"].as_str() {
            self.noticed(n, id, false)
        }
        let claims = groups(&*self.conn()?)?
            .into_iter()
            .filter(|(g, s)| g.node() == n && !s.ended)
            .map(|(group, s)| Claim { group, at: s.at })
            .collect::<Vec<_>>();
        let pages = claims.chunks(200).collect::<Vec<_>>();
        Ok(json!({"allowed":true,"session":self.sid(),"pages":pages}))
    }
    pub(in crate::jmap::chat::groups::peer) fn greeted(
        &self,
        n: &str,
        v: Option<&Value>,
    ) -> Result<()> {
        {
            let mut p = self.process();
            let state = p.peers.entry(n.into()).or_default();
            state.greeting = false;
            let Some(v) = v else { return Ok(()) };
            state.known = v["session"].as_str().map(String::from);
            state.legacy = state.known.is_none();
            state.asked = state.known.clone();
            state.unsure = false;
        }
        let local = self.local_node()?;
        let mut seen = HashMap::new();
        if let Some(pages) = v.unwrap()["pages"].as_array() {
            for page in pages {
                for Claim { group: g, at } in serde_json::from_value::<Vec<Claim>>(page.clone())? {
                    if !g.valid(&self.rule(), &local) {
                        continue;
                    }
                    if heard(&mut *self.conn()?, &g, &at, n).is_err() {
                        self.history(n, "maild.peer.hello", "bounds");
                        continue;
                    }
                    seen.insert(g.id(), (g, at));
                }
            }
        }
        let mut missing = vec![];
        {
            let db = self.conn()?;
            for (g, s) in groups(&db)? {
                if g.node() != local {
                    continue;
                }
                let id = g.id();
                let other = seen.remove(&id);
                if !s.seats.iter().any(|p| node(&p.who) == n) {
                    if let Some(x) = other {
                        missing.push(x)
                    }
                    continue;
                }
                let at = other.map(|(_, a)| a).unwrap_or_default();
                self.process()
                    .versions
                    .insert((id.clone(), n.into()), at.clone());
                if s.at != at {
                    db.execute(
                        "INSERT OR REPLACE INTO chat_mesh_owed VALUES(?1,?2,?3,?4,?5)",
                        params![
                            id,
                            n,
                            s.at.revision,
                            s.at.tag,
                            (!s.active().any(|p| node(p) == n)).then(now_ms)
                        ],
                    )?;
                }
            }
        }
        self.sync_work();
        for (g, at) in missing.into_iter().chain(seen.into_values()) {
            let mine = self.sid();
            let body = json!({"kind":"group","group":g,"mine":mine,"at":at,"update":{"since":At::default(),"snapshot":null,"log":[]}});
            if self.call_peer(n, "maild.peer.group", body).is_err() {
                self.away(n)
            }
        }
        Ok(())
    }
    pub(super) fn remove_keys(&self, g: &Group, caller: &str, keys: &[String]) -> Result<()> {
        let mut db = self.conn()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(mut s) = Snapshot::read(&tx, &g.id())? {
            let out: Vec<_> = s
                .active()
                .filter(|p| node(p) == caller && keys.contains(&p.key))
                .cloned()
                .collect();
            if !out.is_empty() {
                let who = s.active().cloned().collect();
                commit(
                    &tx,
                    g,
                    &mut s,
                    system(g),
                    Uuid::new_v4().to_string(),
                    Some(Change::Remove(out)),
                    who,
                )?;
            }
        }
        tx.commit()?;
        drop(db);
        self.sync_work();
        Ok(())
    }
    pub(super) fn ghosts(&self) -> Result<bool> {
        let pending = {
            let db = self.conn()?;
            db.execute("INSERT OR IGNORE INTO chat_mesh_removed
       SELECT chat_id,j.value->>'$.who.key' FROM chat_mesh,json_each(snapshot,'$.seats') j
       JOIN removed_chat_keys k ON j.value->>'$.who.key'=k.chat_key||'@'||k.domain
       WHERE j.value->>'$.left' IS NULL AND NOT EXISTS(
          SELECT 1 FROM chat_mesh_removed x WHERE x.chat_id=chat_mesh.chat_id AND x.member_key=j.value->>'$.who.key')",[])?;
            db.prepare(
                "SELECT home,nonce,member_key FROM chat_mesh_removed JOIN chat_mesh USING(chat_id)",
            )?
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut retry = false;
        for (home, nonce, k) in pending {
            let g = Group {
                home,
                nonce: nonce.parse()?,
            };
            let local = self.local_node()?;
            if local == g.node() {
                self.remove_keys(&g, &local, std::slice::from_ref(&k))?
            } else {
                let at = Snapshot::read(&*self.conn()?, &g.id())?
                    .unwrap_or_default()
                    .at;
                if self.park_lists(g.node()) {
                    continue;
                }
                let body = json!({"group":g,"kind":"group","at":at,"removed":[k]});
                let Ok(v) = self.call_peer(g.node(), "maild.peer.list", body) else {
                    retry |= !self.park_lists(g.node());
                    continue;
                };
                install(
                    &mut *self.conn()?,
                    &g,
                    &local,
                    serde_json::from_value(v)?,
                    &at,
                    true,
                )?;
            }
            self.conn()?.execute(
                "DELETE FROM chat_mesh_removed WHERE chat_id=?1 AND member_key=?2",
                params![g.id(), k],
            )?;
        }
        Ok(retry)
    }
}
#[test]
fn mesh_restore_bounds_and_hello() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE accounts(id INTEGER PRIMARY KEY)")?;
    crate::db::account::migrate_chat_keys(&mut db)?;
    let g = Group {
        home: "alpha.example.com".into(),
        nonce: Uuid::new_v4(),
    };
    let mut s = Snapshot::default();
    s.seats.push(SeatInfo {
        who: Person {
            key: "b@beta.example.com".into(),
            email: "b@beta.example.com".into(),
            name: None,
        },
        joined: 1,
        left: None,
    });
    s.at.revision = 1;
    s.save(&db, &g)?;
    let mut a = At {
        revision: 1002,
        tag: Uuid::new_v4().to_string(),
    };
    assert!(heard(&mut db, &g, &a, "beta").is_err());
    a.revision = 1001;
    heard(&mut db, &g, &a, "beta")?;
    heard(&mut db, &g, &a, "beta")?;
    assert_eq!(Snapshot::read(&db, &g.id())?.unwrap().at.revision, 1002);
    let mut p = Neighbour {
        known: Some("new".into()),
        ..Default::default()
    };
    assert!(p.report("new"));
    // Simulate the completed hello, including the transition to sure.
    p.asked = p.known.clone();
    p.unsure = false;
    assert!(!p.report("new"));
    assert!(p.report("old") && p.unsure);
    assert!(p.report("new"));
    assert_eq!(p.known.as_deref(), Some("new"));
    Ok(())
}
