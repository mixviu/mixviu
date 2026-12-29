// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

const HELLO_PAGE_SIZE: usize = 200;
const HELLO_PAGES_PER_ROUND: usize = 2;
const HELLO_CLAIMS_PER_ROUND: usize = HELLO_PAGE_SIZE * HELLO_PAGES_PER_ROUND;
const HELLO_PAUSE: Duration = Duration::from_millis(100);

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
        #[cfg(test)]
        if std::env::var_os("MAILD_TEST_ROOT").is_some_and(|root| {
            std::path::Path::new(&root).join(format!("legacy-for-{n}")).exists()
        }) {
            return Ok(json!({"allowed":true}));
        }
        if let Some(id) = b["mine"].as_str() {
            self.noticed(n, id, false)
        }
        let claims = groups(&*self.conn()?)?
            .into_iter()
            .filter(|(g, s)| g.node() == n && !s.ended)
            .map(|(group, s)| Claim { group, at: s.at })
            .collect::<Vec<_>>();
        let pages = claims.chunks(HELLO_PAGE_SIZE).collect::<Vec<_>>();
        Ok(json!({"allowed":true,"session":self.sid(),"pages":pages}))
    }
    pub(in crate::jmap::chat::groups::peer) fn greeted(
        &self,
        n: &str,
        v: Option<&Value>,
    ) -> Result<()> {
        let proposals = {
            let mut p = self.process();
            let state = p.peers.entry(n.into()).or_default();
            state.greeting = false;
            let Some(v) = v else { return Ok(()) };
            state.retry_hello = false;
            state.known = v["session"].as_str().map(String::from);
            state.legacy = state.known.is_none();
            state.asked = state.known.clone();
            state.unsure = false;
            if state.legacy {
                Default::default()
            } else {
                std::mem::take(&mut state.proposals)
            }
        };
        self.wake_proposals(proposals);
        let local = self.local_node()?;
        let mut seen = HashMap::<String, (Group, At)>::new();
        let mut invalid = false;
        if let Some(pages) = v.unwrap()["pages"].as_array() {
            let rule = self.rule();
            let mut db = self.conn()?;
            let mut bases = HashMap::new();
            let mut page_count = 0;
            let mut claim_count = 0;
            for page in pages {
                if page_count == HELLO_PAGES_PER_ROUND {
                    std::thread::sleep(HELLO_PAUSE);
                    page_count = 0;
                    claim_count = 0;
                }
                page_count += 1;
                let claims = page.as_array().ok_or_else(|| anyhow!("invalid hello page"))?;
                for claim in claims {
                    if claim_count == HELLO_CLAIMS_PER_ROUND {
                        std::thread::sleep(HELLO_PAUSE);
                        page_count = 1;
                        claim_count = 0;
                    }
                    claim_count += 1;
                    let Claim { group: g, at } = Claim::deserialize(claim)?;
                    if !g.valid(&rule, &local) {
                        continue;
                    }
                    let id = g.id();
                    let base = match bases.entry(id.clone()) {
                        std::collections::hash_map::Entry::Occupied(v) => *v.get(),
                        std::collections::hash_map::Entry::Vacant(v) => {
                            *v.insert(Snapshot::read(&db, &id)?.unwrap_or_default().at.revision)
                        }
                    };
                    if !at.valid(base) {
                        invalid = true;
                        continue;
                    }
                    if seen.get(&id).is_none_or(|(_, a)| a.revision < at.revision) {
                        seen.insert(id, (g, at));
                    }
                }
            }
            // No claim in this answer can raise the bound for another.
            for (index, (g, at)) in seen.values().enumerate() {
                if index > 0 && index % HELLO_CLAIMS_PER_ROUND == 0 {
                    std::thread::sleep(HELLO_PAUSE);
                }
                heard(&mut db, g, at, n)?;
            }
        }
        if invalid {
            self.history(n, "maild.peer.hello", "bounds");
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
        let mut failed = None;
        for (index, (g, at)) in missing.into_iter().chain(seen.into_values()).enumerate() {
            if index > 0 && index % LIST_CALLS_PER_ROUND == 0 {
                #[cfg(test)]
                hold_once("hello-calls-round");
                std::thread::sleep(HELLO_PAUSE);
            }
            if !self.rule().neighbours.contains(n) || self.legacy(n) {
                break;
            }
            let mine = self.sid();
            let body = json!({"kind":"group","group":g,"mine":mine,"at":at,"update":{"since":At::default(),"snapshot":null,"log":[]}});
            if let Err(code) = self.call_peer(n, "maild.peer.group", body) {
                failed = Some(code);
                if self.park_lists(n) {
                    break;
                }
            }
        }
        self.sync_work();
        if let Some(code) = failed {
            anyhow::bail!(code);
        }
        Ok(())
    }
    pub(in crate::jmap::chat::groups::peer) fn greeting_pending(&self, n: &str) -> bool {
        self.process().peers.get(n).is_some_and(|p| p.retry_hello)
    }
    pub(in crate::jmap::chat::groups::peer) fn retry_greeting(&self, n: &str) {
        {
            let mut p = self.process();
            let peer = p.peers.entry(n.into()).or_default();
            peer.retry_hello = true;
            peer.asked = None;
            peer.unsure = true;
        }
        self.away(n);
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
    pub(super) fn ghosts(&self) -> Result<Vec<(Group, String)>> {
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
        pending
            .into_iter()
            .map(|(home, nonce, k)| {
                Ok((
                    Group {
                        home,
                        nonce: nonce.parse()?,
                    },
                    k,
                ))
            })
            .collect()
    }
    pub(super) fn report_removal(&self, g: &Group, k: String, local: &str) -> Result<bool> {
        if local == g.node() {
            self.remove_keys(g, local, std::slice::from_ref(&k))?
        } else {
            let at = Snapshot::read(&*self.conn()?, &g.id())?
                .unwrap_or_default()
                .at;
            let body = json!({"group":g,"kind":"group","at":at,"removed":[k]});
            let Ok(v) = self.call_peer(g.node(), "maild.peer.list", body) else {
                return Ok(false);
            };
            install(
                &mut *self.conn()?,
                g,
                local,
                serde_json::from_value(v)?,
                &at,
                Some(&at),
            )?;
        }
        self.conn()?.execute(
            "DELETE FROM chat_mesh_removed WHERE chat_id=?1 AND member_key=?2",
            params![g.id(), k],
        )?;
        Ok(true)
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
