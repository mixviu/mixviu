// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::jmap::chat::groups::send::{Args, message};

const HOME_REFUSAL_LIMIT_MS: i64 = 7 * 24 * 60 * 60 * 1000;

pub(super) fn lookup_group(db: &Connection, id: &str) -> Result<Option<Group>> {
    db.query_row(
        "SELECT home,nonce FROM chat_mesh WHERE chat_id=?1",
        [id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )
    .optional()?
    .map(|(home, nonce)| {
        Ok(Group {
            home,
            nonce: nonce.parse()?,
        })
    })
    .transpose()
}
fn route(db: &Connection, id: &str, seq: i64, to: &Audience) -> mds::Result<()> {
    enqueue(db, id, seq, to)?;
    // Keep the decision's addresses with the line. A later list can omit them.
    let destinations = to
        .people
        .iter()
        .map(|p| (&p.key, &p.email))
        .collect::<std::collections::BTreeMap<_, _>>();
    db.execute("UPDATE mail_chat_line_info SET sender=json_set(sender,'$.destinations',json(?3)) WHERE chat_id=?1 AND seq=?2",params![id,seq,json!(destinations).to_string()]).map_err(sql)?;
    db.execute("INSERT OR IGNORE INTO mail_chat_attempts(chat_id,seq,member_key,reason)
 SELECT chat_id,seq,member_key,CASE state WHEN 'waiting' THEN 'queued' ELSE 'queueFull' END FROM mail_chat_copies WHERE chat_id=?1 AND seq=?2",params![id,seq]).map_err(sql)?;
    Ok(())
}
impl Home {
    pub(in crate::jmap::chat::groups) fn candidates(
        &self,
        sender: &Member,
        addresses: &[String],
    ) -> Result<Vec<Person>> {
        addresses
            .iter()
            .map(|a| {
                let a = a.to_ascii_lowercase();
                if self
                    .rule()
                    .node(domain(&a))
                    .is_some_and(|n| self.rule().neighbours.contains(n))
                {
                    self.find_person(sender, &a, Lookup::Group)
                } else {
                    let mailbox = self.group_mailbox(&a)?;
                    anyhow::ensure!(mailbox.access.is_open(), Refusal::Recipient);
                    Ok(person(&mailbox))
                }
            })
            .collect()
    }
    pub(in crate::jmap::chat::groups) fn mesh_submit(
        &self,
        account: i32,
        value: &Value,
        hash: &str,
    ) -> Result<Option<String>> {
        let rule = self.rule();
        let old = if let Some(id) = value["id"].as_str() {
            lookup_group(&*self.conn()?, id)?
        } else {
            None
        };
        let remote = ["to", "add"]
            .iter()
            .filter_map(|k| value[*k].as_array())
            .flatten()
            .filter_map(Value::as_str)
            .any(|a| {
                rule.node(domain(&a.to_ascii_lowercase()))
                    .is_some_and(|n| rule.neighbours.contains(n))
            });
        let pair = if value.get("add").is_some()
            && let Some(id) = value["id"].as_str()
        {
            self.store.chat(account, id)?
        } else {
            None
        };
        if old.is_none() && !remote && !pair.as_ref().is_some_and(|p| p.peer_key.contains('@')) {
            return Ok(None);
        }
        if !value["files"].is_null() && value["files"] != json!([]) {
            return Err(Refusal::RemoteFiles.into());
        }
        let args: Args =
            serde_json::from_value(value.clone()).map_err(|_| Refusal::InvalidGroup)?;
        let sender = member(&*self.conn()?, "id", account)?.ok_or(Refusal::Recipient)?;
        let actor = person(&sender);
        // The mailbox and the installed seat identify the writer even while
        // this process is still connecting to the broker after a restore.
        let local = if old.is_some() {
            node(&actor).to_owned()
        } else {
            self.local_node()
                .map_err(|_| Refusal::Peer("homeAway".into(), node(&actor).into()))?
        };
        let line = args.line_id.to_string();
        let changing = args.add.is_some() || args.remove.is_some();
        if args.add.is_some() && args.remove.is_some()
            || args.text.is_empty() && !changing
            || !sender.access.is_open()
            || !valid_sender(&actor, &local, &rule)
        {
            return Err(Refusal::InvalidGroup.into());
        }
        let (g, s, event) = if let Some(g) = old {
            if args.to.is_some() || args.topic.is_some() || args.parent_id.is_some() {
                return Err(Refusal::InvalidGroup.into());
            }
            let s = if changing && g.node() != local && !self.legacy(g.node()) {
                self.fetch(&g, &At::default())?
            } else {
                Snapshot::read(&*self.conn()?, &g.id())?.ok_or(Refusal::Recipient)?
            };
            if s.ended {
                return Err(Refusal::Peer("ended".into(), g.node().into()).into());
            }
            if !s.has(&actor.key) {
                return Err(Refusal::Left.into());
            }
            let event = if let Some(add) = args.add {
                Some(Change::Add(self.candidates(&sender, &add)?))
            } else if let Some(out) = args.remove {
                let ps = out
                    .iter()
                    .map(|k| {
                        s.active()
                            .find(|p| public_id(&g.id(), &p.key) == k.to_string())
                            .cloned()
                            .ok_or(Refusal::Recipient)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Some(Change::Remove(ps))
            } else {
                None
            };
            (g, s, event)
        } else {
            let g = Group {
                home: domain(&actor.email).into(),
                nonce: Uuid::new_v4(),
            };
            let mut s = Snapshot {
                topic: args.topic.unwrap_or_default(),
                parent: args.parent_id.map(|p| p.to_string()),
                ..Default::default()
            };
            let people = if let Some(pair) = pair {
                if args.to.is_some()
                    || args.remove.is_some()
                    || s.parent.is_some()
                    || pair.addresses != PairAddresses::default()
                {
                    return Err(Refusal::InvalidGroup.into());
                }
                s.parent = Some(pair.id);
                s.topic = pair.topic;
                let mut ps = self.candidates(&sender, &args.add.ok_or(Refusal::InvalidGroup)?)?;
                let db = self.conn()?;
                let peer = if pair.peer_key.contains('@') {
                    db.query_row(
                        "SELECT address,name FROM chat_people WHERE full_key=?1",
                        [&pair.peer_key],
                        |r| {
                            Ok(Person {
                                key: pair.peer_key.clone(),
                                email: r.get(0)?,
                                name: r.get(1)?,
                            })
                        },
                    )?
                } else {
                    person(&member(&db, "chat_key", pair.peer_key)?.ok_or(Refusal::Recipient)?)
                };
                ps.push(peer);
                ps
            } else {
                if args.id.is_some() || changing {
                    return Err(Refusal::InvalidGroup.into());
                }
                let to = args.to.ok_or(Refusal::InvalidGroup)?;
                if to.len() < if s.parent.is_some() { 1 } else { 2 } {
                    return Err(Refusal::InvalidGroup.into());
                }
                if let Some(p) = &s.parent
                    && !self.store.read_chat(account, |db| {
                        db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM mail_chats WHERE chat_id=?1)",
                            [p],
                            |r| r.get::<_, bool>(0),
                        )
                        .map_err(sql)
                    })?
                {
                    return Err(Refusal::Recipient.into());
                }
                self.candidates(&sender, &to)?
            };
            (g, s, Some(Change::Start(people)))
        };
        if args.text.len() > MAX_TEXT_BYTES || s.topic.chars().count() > MAX_TOPIC_CHARS {
            return Err(Refusal::TooLarge.into());
        }
        email::header_value(&s.topic).map_err(|_| Refusal::InvalidGroup)?;
        let id = g.id();
        let proposal = event.as_ref().map(|e| Proposal {
            group: g.clone(),
            actor: actor.clone(),
            line: line.clone(),
            seen: s.at.clone(),
            event: e.clone(),
            topic: s.topic.clone(),
            parent: s.parent.clone(),
        });
        let mut people = if let Some(b) = &proposal {
            if !b.valid(&rule, &local, g.node()) {
                return Err(Refusal::InvalidGroup.into());
            }
            b.proposed(&s).map_err(|why| {
                if why == "full" {
                    Refusal::Full
                } else {
                    Refusal::InvalidGroup
                }
            })?
        } else {
            s.active().cloned().collect()
        };
        people.retain(|p| p.key != actor.key);
        if people.is_empty() && event.is_none() {
            return Err(Refusal::Recipient.into());
        }
        if rule.unreadable
            || (rule.chat_group.is_empty()
                || tokio::runtime::Handle::current()
                    .block_on(group(&self.domains, domain(&actor.email)))?
                    != rule.chat_group)
        {
            return Err(Refusal::Recipient.into());
        }
        if !crate::submission_guard::recipients_allowed(
            sender.allowed.as_deref(),
            &people.iter().map(|p| p.email.clone()).collect::<Vec<_>>(),
        )? {
            return Err(Refusal::Recipient.into());
        }
        let chat = Chat {
            id: id.clone(),
            peer_key: String::new(),
            topic: s.topic,
            addresses: Default::default(),
        };
        let stamp = Stamp {
            sender: &actor,
            sent_id: &line,
            parent: s.parent.as_deref(),
            change: event.as_ref(),
            request: Some(hash),
            revision: event.is_none().then_some(s.at.revision),
        };
        let raw = message(&chat, &stamp, &args.text, &people, None, &[])?;
        let now = now_ms();
        let mut msg = import(self.store.put_blob(&raw)?, &parse(&raw)?, now);
        msg.flags = Flags(Flags::SEEN);
        {
            let _lane = self.store.groups.lane(account);
            if let Some((id, h)) = self.prior(account, &line)? {
                if hash != h {
                    return Err(Refusal::DifferentRequest.into());
                }
                return Ok(Some(id));
            }
            reserve(&self.db, account, now)?;
            self.store.file_line(
                account,
                sender.quota,
                &chat,
                &line,
                &msg,
                &[],
                true,
                |db, seq| {
                    stamp.write(db, &id, seq, account)?;
                    db.execute(
                        "INSERT INTO mail_chat_mesh VALUES(?1,?2,?3,?4,?5,?6,?7)",
                        params![
                            id,
                            seq,
                            g.home,
                            g.nonce.to_string(),
                            s.at.tag,
                            proposal.as_ref().map(|b| json!(b).to_string()),
                            now
                        ],
                    )
                    .map_err(sql)?;
                    if event.is_none() {
                        route(
                            db,
                            &id,
                            seq,
                            &Audience {
                                revision: s.at.revision,
                                people,
                            },
                        )?
                    }
                    Ok(())
                },
            )?;
        }
        checkpoint("mesh-authored");
        if proposal.is_some() {
            self.finish_proposals(account, &id)
        }
        Ok(Some(id))
    }
    pub(in crate::jmap::chat::groups) fn finish_proposals(&self, account: i32, id: &str) {
        let Some(reservation) = self.reserve_work(format!("ask:{account}:{id}"), true) else {
            return;
        };
        let Some(mut reservation) = self.finish_pass(account, id, reservation) else {
            return;
        };
        let home = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let mut delay = 1;
            loop {
                tokio::time::sleep(Duration::from_secs(delay)).await;
                let (h, i) = (home.clone(), id.clone());
                match tokio::task::spawn_blocking(move || h.finish_pass(account, &i, reservation))
                    .await
                {
                    Ok(Some(next)) => reservation = next,
                    _ => break,
                }
                delay = (delay * 2).min(60)
            }
            tokio::task::spawn_blocking(move || home.wake(account, &id));
        });
    }
    // An arrival while the mailbox was read must get a pass of its own.
    fn finish_pass(
        &self,
        account: i32,
        id: &str,
        mut reservation: Reservation,
    ) -> Option<Reservation> {
        loop {
            if let Err(error) = self.ask_pending(account, id) {
                tracing::debug!(%error,"group decision will be retried");
                return Some(reservation);
            }
            if reservation.settled() {
                return None;
            }
        }
    }
    fn ask_pending(&self, account: i32, id: &str) -> Result<()> {
        let rows=self.store.read_chat(account,|db|db.prepare("SELECT seq,m.request,m.created FROM mail_chat_mesh m JOIN mail_chat_line_info i USING(chat_id,seq) WHERE chat_id=?1 AND m.request IS NOT NULL AND i.reason IS NULL AND i.revision IS NULL ORDER BY seq").map_err(sql)?.query_map([id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?))).map_err(sql)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sql))?;
        for (seq, data, created) in rows {
            let b: Proposal = serde_json::from_str(&data)?;
            let n = b.group.node();
            let never = !self.has_item(account, id, seq)? || now_ms() - created >= 600000;
            let v = if n == self.local_node()? {
                self.decide(&b, never, None)?
            } else {
                let saved: Value = serde_json::from_str(&data)?;
                let mut first_refusal = saved["firstNotAllowed"].as_i64();
                let mut stopped = saved["stopped"].as_str().map(str::to_owned);
                loop {
                    {
                        let mut proc = self.process();
                        if self.rule().neighbours.contains(n)
                            && let Some(peer) = proc.peers.get_mut(n).filter(|p| p.legacy)
                        {
                            peer.proposals.insert((account, id.into()));
                            return Ok(());
                        }
                    }
                    if self.park_proposal(n, account, id) {
                        return Ok(());
                    }
                    let cancel = never || stopped.is_some();
                    let body = json!({"kind":"group","group":b.group,"request":b,"orNever":cancel});
                    let result=self.bound(n,"maild.peer.change",body,|_|Ok((cancel||self.has_item(account,id,seq)?)&&self.store.read_chat(account,|db|db.query_row("SELECT EXISTS(SELECT 1 FROM mail_chat_line_info WHERE chat_id=?1 AND seq=?2 AND revision IS NULL AND reason IS NULL)",params![id,seq],|r|r.get(0)).map_err(sql))?));
                    match result {
                        Ok(answer) => {
                            let mut verdict: Verdict = serde_json::from_value(answer)?;
                            if verdict.reason.as_deref() == Some("never") && stopped.is_some() {
                                verdict.reason = stopped;
                            }
                            break verdict;
                        }
                        Err(error) => {
                            let code = error.code();
                            let end = match error {
                                CallError::Local("removed")
                                | CallError::Refused("notNeighbour") => {
                                    Some("homeRemovedMayHaveChanged")
                                }
                                CallError::Refused("notAllowed") => {
                                    let now = now_ms();
                                    if first_refusal.is_none() {
                                        self.store.with_mail_tx(account,false,&account_id_to_setid(account),|tx|{
                                            tx.tx().execute("UPDATE mail_chat_mesh SET request=json_set(request,'$.firstNotAllowed',?3) WHERE chat_id=?1 AND seq=?2",params![id,seq,now]).map_err(sql)?;
                                            Ok(())
                                        })?;
                                        first_refusal = Some(now);
                                    }
                                    first_refusal
                                        .filter(|first| {
                                            now.saturating_sub(*first) >= HOME_REFUSAL_LIMIT_MS
                                        })
                                        .map(|_| "homeRefusedMayHaveChanged")
                                }
                                _ => None,
                            };
                            if let Some(reason) = end {
                                break Verdict {
                                    at: At::default(),
                                    to: vec![],
                                    reason: Some(reason.into()),
                                    node: n.into(),
                                };
                            }
                            if error.retry_clock() && self.park_proposal(n, account, id) {
                                return Ok(());
                            }
                            if !matches!(
                                error,
                                CallError::Refused(
                                    "actor" | "bounds" | "home" | "differentRequest"
                                )
                            ) {
                                return Err(anyhow!(code));
                            }
                            // A different digest cannot have made this request. Otherwise
                            // settle older unanswered attempts before reporting a refusal.
                            if code == "differentRequest" || cancel {
                                break Verdict {
                                    at: At::default(),
                                    to: vec![],
                                    reason: Some(stopped.unwrap_or_else(|| code.into())),
                                    node: n.into(),
                                };
                            }
                            self.store.with_mail_tx(account,false,&account_id_to_setid(account),|tx|{
                                tx.tx().execute("UPDATE mail_chat_mesh SET request=json_set(request,'$.stopped',?3) WHERE chat_id=?1 AND seq=?2",params![id,seq,code]).map_err(sql)?;
                                Ok(())
                            })?;
                            stopped = Some(code.into());
                        }
                    }
                }
            };
            checkpoint("mesh-answer");
            let deleted = !self.has_item(account, id, seq)?;
            self.store.with_mail_tx(account,false,&account_id_to_setid(account),|tx|{
       let db=tx.tx();
       if let Some(code)=v.reason{
         let mut reason = json!({"code":code,"node":v.node});
         if code == "homeRemovedMayHaveChanged" {
             reason["message"] = json!(format!("The neighbour connection with {} was removed. That server may already have made the change.", v.node));
         } else if code == "homeRefusedMayHaveChanged" {
             reason["message"] = json!(format!("{} still refuses the request after a week. That server may already have made the change.", v.node));
         }
         db.execute("UPDATE mail_chat_line_info SET reason=?3,copies=0 WHERE chat_id=?1 AND seq=?2",params![id,seq,reason.to_string()]).map_err(sql)?;
         progress(db,id,seq)
       }else{
         db.execute("UPDATE mail_chat_mesh SET tag=?3 WHERE chat_id=?1 AND seq=?2",params![id,seq,v.at.tag]).map_err(sql)?;
         route(db,id,seq,&Audience{revision:v.at.revision,people:if deleted{vec![]}else{v.to}})
       }
     })?;
            checkpoint("mesh-routed");
        }
        Ok(())
    }
}
