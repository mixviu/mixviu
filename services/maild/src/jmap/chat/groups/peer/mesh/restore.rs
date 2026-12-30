// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use std::collections::BTreeMap;

const HELLO_PAGE_SIZE: usize = 200;
const HELLO_PAGES_PER_ROUND: usize = 2;
const HELLO_CLAIMS_PER_ROUND: usize = HELLO_PAGE_SIZE * HELLO_PAGES_PER_ROUND;
const HELLO_ROUNDS: usize = 4;
const HELLO_GROUP_CALLS: usize = 2 * LIST_CALLS_PER_ROUND;
const HELLO_PAUSE: Duration = Duration::from_millis(100);

#[derive(Serialize, Deserialize)]
struct Claim {
    group: Group,
    at: At,
}
fn claims(answer: &Value) -> Result<impl Iterator<Item = Claim> + '_> {
    anyhow::ensure!(
        answer["pages"].is_null() || answer["pages"].is_array(),
        "bounds"
    );
    let pages = answer["pages"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    anyhow::ensure!(pages.len() <= HELLO_PAGES_PER_ROUND, "bounds");
    let mut count = 0;
    for page in pages {
        count += page.as_array().ok_or_else(|| anyhow!("bounds"))?.len();
        anyhow::ensure!(count <= HELLO_CLAIMS_PER_ROUND, "bounds");
    }
    Ok(pages
        .iter()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|claim| Claim::deserialize(claim).ok()))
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
    restore_number(&tx, g, &mut s, a, caller)?;
    tx.commit()?;
    Ok(())
}
pub(super) fn restore_number(
    db: &Connection,
    g: &Group,
    s: &mut Snapshot,
    a: &At,
    caller: &str,
) -> Result<()> {
    if s.includes(caller) && a.revision >= s.at.revision && *a != s.at {
        let who = s.active().cloned().collect();
        s.at.revision = a.revision;
        commit(db, g, s, system(g), Uuid::new_v4().to_string(), None, who)?;
    }
    Ok(())
}
impl Neighbour {
    fn report(&mut self, id: &str) -> bool {
        if !self.unsure && self.asked.as_deref() == Some(id) && self.known.as_deref() == Some(id) {
            return false;
        }
        self.unsure = true;
        if self.greeting {
            self.greet_again = Some(id.into());
        }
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
            std::path::Path::new(&root)
                .join(format!("legacy-for-{n}"))
                .exists()
        }) {
            return Ok(json!({"allowed":true}));
        }
        if let Some(id) = b["mine"].as_str() {
            self.noticed(n, id, false)
        }
        let home = format!("{n}.{}", self.rule().suffix);
        let after = b["after"].as_str().unwrap_or_default();
        anyhow::ensure!(after.is_empty() || Uuid::parse_str(after).is_ok(), "bounds");
        let mut claims = {
            let db = self.conn()?;
            let mut q = db.prepare(
                "SELECT chat_id,nonce,revision,tag FROM chat_mesh
                 WHERE home=?1 AND chat_id>?2 AND NOT COALESCE(snapshot->>'$.ended',0)
                 ORDER BY chat_id LIMIT ?3",
            )?;
            q.query_map(
                params![home, after, (HELLO_CLAIMS_PER_ROUND + 1) as i64],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        At {
                            revision: r.get(2)?,
                            tag: r.get(3)?,
                        },
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let next = (claims.len() > HELLO_CLAIMS_PER_ROUND)
            .then(|| claims[HELLO_CLAIMS_PER_ROUND - 1].0.clone());
        claims.truncate(HELLO_CLAIMS_PER_ROUND);
        let claims = claims
            .into_iter()
            .map(|(_, nonce, at)| {
                Ok(Claim {
                    group: Group {
                        home: home.clone(),
                        nonce: nonce.parse()?,
                    },
                    at,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let pages = claims.chunks(HELLO_PAGE_SIZE).collect::<Vec<_>>();
        Ok(json!({"allowed":true,"session":self.sid(),"pages":pages,"next":next}))
    }
    pub(in crate::jmap::chat::groups::peer) fn greeted(
        &self,
        n: &str,
        v: Option<&Value>,
    ) -> Result<()> {
        let result = v.map_or(Ok(()), |v| self.reconcile_greeting(n, v));
        let again = {
            let mut proc = self.process();
            let state = proc.peers.entry(n.into()).or_default();
            state.greeting = false;
            let reported = state.greet_again.take();
            // The completed exchange may already have reconciled this report.
            reported.is_some_and(|id| {
                v.is_none() || result.is_err() || state.known.as_deref() != Some(&id)
            }) || v.is_some() && result.is_ok() && state.unsure
        };
        if again {
            self.hello(n);
        }
        result
    }
    fn reconcile_greeting(&self, n: &str, v: &Value) -> Result<()> {
        let _ = claims(v)?;
        let (proposals, routes, mut after) = {
            let mut p = self.process();
            let state = p.peers.entry(n.into()).or_default();
            let known = v["session"].as_str().map(String::from);
            if state.known != known {
                state.hello_after = None;
            }
            state.greeting = true;
            state.retry_hello = false;
            state.known = known;
            state.legacy = state.known.is_none();
            state.asked = state.known.clone();
            state.unsure = false;
            if state.legacy {
                Default::default()
            } else {
                (
                    std::mem::take(&mut state.proposals),
                    std::mem::take(&mut state.routes),
                    state.hello_after.clone().unwrap_or_default(),
                )
            }
        };
        self.wake_proposals(proposals);
        for route in routes {
            self.signal(route, None);
        }
        let local = self.local_node()?;
        let owned = groups(&*self.conn()?)?
            .into_iter()
            .filter(|(g, _)| g.node() == local)
            .map(|(g, s)| (g.id(), s))
            .collect::<BTreeMap<_, _>>();
        let mut group_calls = 0;
        let mut invalid = false;
        let mut failed = None;
        // A resumed greeting has already used one answer to confirm the
        // peer's session before asking for its saved continuation.
        let rounds = HELLO_ROUNDS - usize::from(!after.is_empty());
        'rounds: for round in 0..rounds {
            let continuation;
            let answer = if after.is_empty() {
                v
            } else {
                if round > 0 {
                    std::thread::sleep(HELLO_PAUSE);
                }
                continuation = tokio::runtime::Handle::current()
                    .block_on(
                        self.exchange(n, "maild.peer.hello", json!({"after":after}), || Ok(true)),
                    )
                    .map_err(|error| anyhow!(error.code()))?;
                anyhow::ensure!(continuation["session"] == v["session"], "session");
                &continuation
            };
            let next = answer["next"].as_str();
            if let Some(next) = next {
                anyhow::ensure!(
                    next > after.as_str() && Uuid::parse_str(next).is_ok(),
                    "bounds"
                );
            }
            let rule = self.rule();
            let mut seen = BTreeMap::<String, (Group, At)>::new();
            for Claim { group: g, at } in claims(answer)? {
                let id = g.id();
                if !g.valid(&rule, &local)
                    || id <= after
                    || next.is_some_and(|end| id.as_str() > end)
                {
                    continue;
                }
                let base = owned.get(&id).map_or(0, |s| s.at.revision);
                if !at.valid(base) {
                    invalid = true;
                    continue;
                }
                if seen.get(&id).is_none_or(|(_, a)| a.revision < at.revision) {
                    seen.insert(id, (g, at));
                }
            }
            for (g, at) in seen.values() {
                heard(&mut *self.conn()?, g, at, n)?;
            }
            let db = self.conn()?;
            for (id, _) in owned.range::<String, _>((
                std::ops::Bound::Excluded(&after),
                std::ops::Bound::Unbounded,
            )) {
                if next.is_some_and(|end| id.as_str() > end) {
                    break;
                }
                let Some(s) = Snapshot::read(&db, id)? else {
                    continue;
                };
                if !s.seats.iter().any(|p| node(&p.who) == n) {
                    continue;
                }
                let at = seen.remove(id).map(|(_, at)| at).unwrap_or_default();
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
            drop(db);
            for (id, (g, at)) in seen {
                if group_calls == HELLO_GROUP_CALLS {
                    #[cfg(test)]
                    hold_once("hello-groups-deferred");
                    break 'rounds;
                }
                if !self.rule().neighbours.contains(n) || self.legacy(n) {
                    break 'rounds;
                }
                if group_calls == LIST_CALLS_PER_ROUND {
                    #[cfg(test)]
                    hold_once("hello-calls-round");
                    std::thread::sleep(HELLO_PAUSE);
                }
                group_calls += 1;
                let mine = self.sid();
                let body = json!({"kind":"group","group":g,"mine":mine,"at":at,"update":{"since":At::default(),"snapshot":null,"log":[]}});
                match self.call_peer(n, "maild.peer.group", body) {
                    Ok(v) if v["error"] == "session" => break 'rounds,
                    Err(code) => {
                        failed = Some(code);
                        break;
                    }
                    Ok(_) => after = id,
                }
            }
            if group_calls == HELLO_GROUP_CALLS || failed.is_some() {
                break;
            }
            after = next.unwrap_or_default().to_owned();
            if after.is_empty() {
                break;
            }
        }
        self.process()
            .peers
            .entry(n.into())
            .or_default()
            .hello_after = (!after.is_empty()).then_some(after);
        if invalid {
            self.history(n, "maild.peer.hello", "bounds");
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
          SELECT 1 FROM json_each(snapshot,'$.reportedRemovals') WHERE value=j.value->>'$.who.key')
       AND NOT EXISTS(
          SELECT 1 FROM chat_mesh_reported x WHERE x.chat_id=chat_mesh.chat_id AND x.member_key=j.value->>'$.who.key')
       AND NOT EXISTS(
          SELECT 1 FROM chat_mesh_removed x WHERE x.chat_id=chat_mesh.chat_id AND x.member_key=j.value->>'$.who.key')",[])?;
            db.prepare(
                "SELECT home,nonce,member_key FROM chat_mesh_removed JOIN chat_mesh USING(chat_id)
                 ORDER BY chat_id,member_key",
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

#[test]
fn mesh_hello_checks_incoming_page_and_claim_limits() -> Result<()> {
    let extra_page = json!({"pages":[[], [], []]});
    let extra_claim = json!({"pages":[vec![Value::Null; HELLO_CLAIMS_PER_ROUND + 1]]});
    for answer in [&extra_page, &extra_claim] {
        assert!(matches!(claims(answer), Err(e) if e.to_string() == "bounds"));
    }
    let at = At::default();
    let group = Group {
        home: "alpha.example.com".into(),
        nonce: Uuid::new_v4(),
    };
    let answer = json!({"pages":[[Value::Null, json!({"group":group,"at":at})]]});
    assert_eq!(
        claims(&answer)?.map(|c| c.group.id()).collect::<Vec<_>>(),
        [group.id()]
    );
    Ok(())
}
