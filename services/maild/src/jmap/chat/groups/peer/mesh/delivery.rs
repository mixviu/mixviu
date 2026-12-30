// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::jmap::chat::groups::send::message;

pub(super) type Note = (String, String, String, String);
pub(super) struct WaitingLine {
    pub account: i32,
    pub key: Note,
    pub session: Value,
    pub unchecked_sender: Option<Person>,
    pub at: At,
    pub change: bool,
}
pub(in crate::jmap::chat::groups::peer) fn budget(
    db: &Connection,
    wire: &WireLine,
    now: i64,
) -> Result<bool> {
    db.execute(
        "DELETE FROM chat_mesh_rate WHERE received<=?1",
        [now - 60000],
    )?;
    let id = wire.id.to_string();
    if db.query_row("SELECT count(*)>=60 AND count(*) FILTER(WHERE line_id=?2)=0 FROM chat_mesh_rate WHERE sender=?1",params![wire.from.key,id],|r|r.get::<_,bool>(0))?{return Ok(false)}
    db.execute(
        "INSERT OR IGNORE INTO chat_mesh_rate VALUES(?1,?2,?3)",
        params![wire.from.key, id, now],
    )?;
    Ok(true)
}
fn excluded(
    s: &Snapshot,
    at: &At,
    from: &Person,
    to: &str,
    record: Option<&Entry>,
    line: &str,
    change: bool,
) -> Option<&'static str> {
    if s.ended {
        return Some("ended");
    }
    if !s.seats.iter().any(|m| {
        m.who.key == to
            && m.joined <= at.revision
            && m.left.is_none_or(|v| change && v == at.revision)
    }) {
        return Some("receiver");
    }
    if change {
        return (!record.is_some_and(|e| {
            e.at == *at
                && e.actor.key == from.key
                && e.actor.email == from.email
                && e.line == line
                && e.who.iter().any(|p| p.key == to)
        }))
        .then_some("record");
    }
    (!s.seats_sender(from, at.revision)).then_some("sender")
}
impl Home {
    pub(in crate::jmap::chat::groups::peer) fn bound(
        &self,
        n: &str,
        cmd: &str,
        mut body: Value,
        waiting: impl Fn() -> Result<bool>,
    ) -> Result<Value> {
        for turn in 0..2 {
            if turn == 1 && !waiting()? {
                break;
            }
            if body["kind"] == "group" && self.rule().neighbours.contains(n) && self.legacy(n) {
                anyhow::bail!("update");
            }
            let (legacy, sid) = {
                let proc = self.process();
                let state = proc.peers.get(n);
                (
                    state.is_some_and(|p| p.legacy && !p.unsure),
                    state.and_then(|p| p.known.clone()),
                )
            };
            if !legacy || body["kind"] == "group" {
                body["for"] = json!(sid)
            }
            let v = self
                .call_peer(n, cmd, body.clone())
                .map_err(|e| anyhow!(e))?;
            if v["error"] != "session" {
                return Ok(v);
            }
            self.noticed(
                n,
                v["session"].as_str().ok_or_else(|| anyhow!("update"))?,
                true,
            );
        }
        anyhow::bail!("later")
    }
    pub(in crate::jmap::chat::groups::peer) fn note(&self, key: Note, code: &str) {
        self.note_in_session(key, code, None)
    }
    pub(super) fn note_in_session(&self, key: Note, code: &str, sid: Option<&Value>) {
        let mut p = self.process();
        if sid.is_some_and(|s| s.as_str() != Some(p.id.as_str()) || p.notes.contains_key(&key)) {
            return;
        }
        if p.notes.len() >= 8192 {
            p.id = Uuid::new_v4().to_string();
            p.notes.clear();
        }
        p.notes.insert(key, code.into());
    }
    // Called with the recipient lane held. Read both under one guard, so a
    // rotation on another lane cannot erase the note between these checks.
    pub(in crate::jmap::chat::groups::peer) fn noted(
        &self,
        k: &Note,
        b: &Value,
    ) -> std::result::Result<Option<String>, Value> {
        let p = self.process();
        if b["for"] != p.id {
            return Err(json!({"error":"session","session":p.id}));
        }
        Ok(p.notes.get(k).cloned())
    }
    pub(super) fn receive_group(
        &self,
        g: &Group,
        b: Value,
        caller: &str,
        local: &str,
    ) -> Result<Value> {
        let rule = self.rule();
        if b.get("files").is_some() || b["line"].get("files").is_some() {
            return Ok(json!({"error":"remoteFiles"}));
        }
        let wire: WireLine = serde_json::from_value(b["line"].clone())?;
        let id = g.id();
        let at: At = serde_json::from_value(b["at"].clone())?;
        let changed = b["change"] == true;
        if !valid_sender(&wire.from, caller, &rule)
            || id != b["chat"]
            || !g.valid(&rule, g.node())
            || wire.text.len() > MAX_TEXT_BYTES
            || (wire.text.is_empty() && !changed)
        {
            return Ok(json!({"error":"sender"}));
        }
        let to = b["to"][0].as_str().unwrap_or_default();
        if !b["to"].as_array().is_some_and(|a| a.len() == 1) || rule.node(domain(to)) != Some(local)
        {
            return Ok(json!({"error":"target"}));
        }
        let line = wire.id.to_string();
        let key = (
            id.clone(),
            wire.from.key.clone(),
            line.clone(),
            to.to_string(),
        );
        let receipt = public_id(&wire.from.key, &line);
        let (target, old) = {
            let db = self.conn()?;
            let s = Snapshot::read(&db, &id)?.unwrap_or_default();
            if !at.well_formed()
                || at.revision == 0
                || local == g.node() && !at.valid(s.at.revision)
            {
                return Ok(json!({"error":"bounds"}));
            }
            if !budget(&db, &wire, now_ms())? {
                return Ok(json!({"state":"later","reason":"rate","at":s.at}));
            }
            let Some(m) = member(&db, "chat_key", bare(to))? else {
                return Ok(if removed(&db, bare(to))? {
                    json!({"state":"gone","reason":"gone","at":s.at})
                } else {
                    json!({"state":"later","reason":"unknown","at":s.at})
                });
            };
            (m, s.at)
        };
        if person(&target).key != to {
            return Ok(json!({"error":"target"}));
        }
        let account = target.account;
        let _lane = self.store.groups.lane(account);
        let note = match self.noted(&key, &b) {
            Ok(v) => v,
            Err(reply) => return Ok(reply),
        };
        let present=self.store.read_chat(account,|db|db.query_row("SELECT EXISTS(SELECT 1 FROM mail_chat_lines WHERE chat_id=?1 AND line_id=?2 AND mine=0)",params![id,receipt],|r|r.get::<_,bool>(0)).map_err(sql))?;
        let answer =
            |state: &str, reason: &str, a: &At| json!({"state":state,"reason":reason,"at":a});
        if present {
            return Ok(answer("filed", "ok", &old));
        }
        if caller != local && !self.policy(&target.address, &wire.from.email)? {
            return Ok(answer("later", "notAllowed", &old));
        }
        if let Some(code) = note {
            return Ok(answer("dropped", &code, &old));
        }
        match member(&*self.conn()?, "id", account)?.filter(|m| m.key == target.key) {
            Some(m) if m.access == ChatAccess::Off => {
                self.note(key, "unavailable");
                return Ok(answer("dropped", "unavailable", &old));
            }
            Some(m) if m.access == ChatAccess::Locked => {
                return Ok(answer("later", "locked", &old));
            }
            Some(m) if m == target => {}
            _ => return Ok(answer("later", "changed", &old)),
        }
        if local == g.node() {
            heard(&mut *self.conn()?, g, &at, caller)?;
            self.sync_work()
        }
        let s = Snapshot::read(&*self.conn()?, &id)?.unwrap_or_default();
        if local == g.node()
            && s.at.revision > 0
            && !s.includes(caller)
            && !known(&*self.conn()?, &id, &at)?
        {
            self.note(key, "sender");
            return Ok(answer("dropped", "sender", &s.at));
        }
        if local != g.node()
            && !s.ended
            && !s.covers.contains(&at)
            && (s.at.revision < at.revision || s.at.revision == at.revision && s.at.tag != at.tag)
        {
            let seated = s.seats_sender(&wire.from, s.at.revision);
            let reason = self
                .request_list(
                    g,
                    if seated { &at } else { &s.at },
                    caller,
                    WaitingLine {
                        account,
                        key,
                        session: b["for"].clone(),
                        unchecked_sender: (!seated).then_some(wire.from),
                        at: at.clone(),
                        change: changed,
                    },
                )
                .err()
                .unwrap_or("list");
            return Ok(answer("later", reason, &s.at));
        }
        let record = if changed {
            self.conn()?
                .query_row(
                    "SELECT record FROM chat_mesh_log WHERE chat_id=?1 AND tag=?2",
                    params![id, at.tag],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .map(|v| serde_json::from_str::<Entry>(&v))
                .transpose()?
        } else {
            None
        };
        let reason = if s.at.revision == 0 {
            Some("ended")
        } else {
            excluded(&s, &at, &wire.from, to, record.as_ref(), &line, changed)
        };
        if let Some(reason) = reason {
            self.note(key, reason);
            return Ok(answer("dropped", reason, &s.at));
        }
        if changed {
            // The task is published with its log record and cleared only after
            // the divider is handled. Read it before checking the mail set.
            let owed = self.conn()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_mesh_dividers
                 JOIN chat_mesh_log USING(position) WHERE chat_id=?1 AND tag=?2 AND member_key=?3)",
                params![id, at.tag, to],
                |r| r.get::<_, bool>(0),
            )?;
            // The divider already owns the sequence. Attach its text and the
            // receipt together, without recreating an item the reader deleted.
            let filed=self.store.with_mail_tx(account,false,&account_id_to_setid(account),|tx|{
        let db=tx.tx();
        let Some(seq)=db.query_row("SELECT seq FROM mail_chat_dividers WHERE chat_id=?1 AND tag=?2",params![id,at.tag],|r|r.get::<_,i64>(0)).optional().map_err(sql)? else{return Ok(false)};
        db.execute("UPDATE mail_chat_lines SET line_id=?3 WHERE chat_id=?1 AND seq=?2",params![id,seq,receipt]).map_err(sql)?;
        db.execute("UPDATE mail_chat_line_info SET sender=json_set(sender,'$.text',?3) WHERE chat_id=?1 AND seq=?2",params![id,seq,wire.text]).map_err(sql)?;
        db.execute("INSERT OR IGNORE INTO mail_chat_pending(chat_id,seq,kind) VALUES(?1,?2,3)",params![id,seq]).map_err(sql)?;
        Ok(true)
     })?;
            return Ok(if filed {
                answer("filed", "ok", &s.at)
            } else if owed {
                answer("later", "divider", &s.at)
            } else {
                self.note(key, "dividerGone");
                answer("dropped", "dividerGone", &s.at)
            });
        }
        let chat = Chat {
            id: id.clone(),
            peer_key: String::new(),
            topic: s.topic,
            addresses: Default::default(),
        };
        let stamp = Stamp {
            sender: &wire.from,
            sent_id: &line,
            parent: s.parent.as_deref(),
            change: None,
            request: None,
            revision: Some(at.revision),
        };
        let raw = message(&chat, &stamp, &wire.text, &[person(&target)], None, &[])?;
        if raw.len() > self.store.max_message_size
            || target.quota > 0 && raw.len() as u64 > target.quota
        {
            self.note(key, "tooLarge");
            return Ok(answer("dropped", "tooLarge", &s.at));
        }
        let msg = import(
            self.store.put_blob(&raw)?,
            &parse(&raw)?,
            wire.time.clamp(0, now_ms()),
        );
        checkpoint("mesh-before-file");
        let filed = self.store.file_line(
            account,
            target.quota,
            &chat,
            &receipt,
            &msg,
            &[],
            false,
            |db, seq| stamp.write(db, &id, seq, account),
        );
        if filed
            .as_ref()
            .is_err_and(|e| matches!(e.downcast_ref(), Some(Refusal::OverQuota)))
        {
            return Ok(answer("later", "mailboxFull", &s.at));
        }
        filed?;
        checkpoint("mesh-filed");
        Ok(answer("filed", "ok", &s.at))
    }
    #[allow(clippy::too_many_arguments)]
    pub(in crate::jmap::chat::groups) fn forward_group(
        &self,
        account: i32,
        key: &str,
        id: &str,
        seq: i64,
        actor: &Person,
        line: &str,
        hash: Option<&str>,
        rev: i64,
        changed: bool,
    ) -> Result<(bool, bool)> {
        let (home,nonce,tag,address)=self.store.read_chat(account,|db|db.query_row("SELECT home,nonce,tag,(sender->'destinations')->>?3 FROM mail_chat_mesh JOIN mail_chat_line_info USING(chat_id,seq) WHERE chat_id=?1 AND seq=?2",params![id,seq,key],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))).map_err(sql))?;
        let g = Group {
            home,
            nonce: nonce.parse()?,
        };
        let local = self.local_node()?;
        let n = domain(key).split('.').next().unwrap_or_default();
        let sender = member(&*self.conn()?, "id", account)?
            .filter(|m| person(m).key == actor.key && m.address == actor.email);
        let set = account_id_to_setid(account);
        let rule = self.rule();
        let legacy = n != local && self.legacy(n);
        let blocked = if let Some(m) = sender.as_ref().filter(|_| hash.is_some()) {
            if !m.access.is_open() {
                Some(("later", "locked"))
            } else if rule.unreadable {
                Some(("later", "later"))
            } else if n != local && !rule.neighbours.contains(n) {
                Some(("dropped", "removed"))
            } else if legacy {
                Some(("later", "update"))
            } else if !crate::submission_guard::recipients_allowed(
                m.allowed.as_deref(),
                &[address],
            )? || n != local && !self.policy(&m.address, key)?
            {
                Some(("later", "notAllowed"))
            } else {
                None
            }
        } else {
            Some(("dropped", "deleted"))
        };
        let body = if let Some(hash) = hash.filter(|_| blocked.is_none()) {
            let raw = self
                .store
                .mds()
                .get_blob(&mds::blob::from_hex(hash).ok_or_else(|| anyhow!("hash"))?)?;
            let parsed = parse(&raw)?;
            let text = parsed.body_text(0).unwrap_or_default();
            let time = self.store.read_chat(account, |db| {
                db.query_row(
                    "SELECT created FROM mail_chat_mesh WHERE chat_id=?1 AND seq=?2",
                    params![id, seq],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(sql)
            })?;
            json!({"kind":"group","chat":id,"group":g,"to":[key],"line":{"from":actor,"id":line,"text":text,"topic":"","time":time},"at":{"revision":rev,"tag":tag},"change":changed})
        } else {
            Value::Null
        };
        let flight=self.store.with_mail_tx(account,false,&set,|tx|tx.tx().query_row("UPDATE mail_chat_attempts SET flight=tries+1,tries=tries+?4 WHERE chat_id=?1 AND seq=?2 AND member_key=?3 AND EXISTS(SELECT 1 FROM mail_chat_copies WHERE chat_id=?1 AND seq=?2 AND member_key=?3 AND state='waiting') RETURNING flight",params![id,seq,key,blocked.is_none()],|r|r.get::<_,i64>(0)).optional().map_err(sql))?;
        let Some(flight) = flight else {
            return Ok((false, false));
        };
        let waiting = || -> Result<bool> {
            Ok(self.store.read_chat(account,|db|db.query_row("SELECT EXISTS(SELECT 1 FROM mail_chat_attempts WHERE chat_id=?1 AND seq=?2 AND member_key=?3 AND flight=?4)",params![id,seq,key,flight],|r|r.get(0)).map_err(sql))?)
        };
        let result = if let Some((state, reason)) = blocked {
            json!({"state":state,"reason":reason})
        } else if n == local {
            let mut body = body;
            body["for"] = json!(self.sid());
            self.receive_group(&g, body, &local, &local)?
        } else {
            self.bound(n, "maild.peer.line", body, waiting)
                .unwrap_or_else(|e| json!({"state":"later","reason":e.to_string()}))
        };
        if let Ok(a) = serde_json::from_value::<At>(result["at"].clone()) {
            if local == g.node() {
                heard(&mut *self.conn()?, &g, &a, n)?;
                self.sync_work()
            } else {
                let snapshot = Snapshot::read(&*self.conn()?, id)?;
                if snapshot.is_some_and(|s| {
                    wants_list(&s, &a, n == g.node() && result["reason"] == "sender")
                }) {
                    self.want(&g, &a, g.node())
                }
            }
        }
        let state = result["state"].as_str().unwrap_or("later");
        let code = match result["reason"].as_str() {
            Some("unavailable") if n == local => "chatDisabled",
            code => code.unwrap_or("later"),
        };
        if n != local && result["at"].is_object() {
            self.record_person_answer(key, state, code)?;
        }
        self.store.with_mail_tx(account,false,&set,|tx|{
     let db=tx.tx();
     if db.execute("UPDATE mail_chat_attempts SET reason=?5,flight=NULL WHERE chat_id=?1 AND seq=?2 AND member_key=?3 AND flight=?4",params![id,seq,key,flight,code]).map_err(sql)?==0{return Ok(())}
     if state=="filed"{
       for table in ["mail_chat_copies","mail_chat_attempts"]{db.execute(&format!("DELETE FROM {table} WHERE chat_id=?1 AND seq=?2 AND member_key=?3"),params![id,seq,key]).map_err(sql)?;}
     }else if matches!(state,"dropped"|"gone"){db.execute("UPDATE mail_chat_copies SET state=?4 WHERE chat_id=?1 AND seq=?2 AND member_key=?3",params![id,seq,key,state]).map_err(sql)?;}
     progress(db,id,seq)
   })?;
        #[cfg(test)]
        hold_once("mesh-forward-settled");
        Ok((
            !matches!(state, "filed" | "dropped" | "gone"),
            state == "filed",
        ))
    }
}

fn wants_list(s: &Snapshot, at: &At, home_refused_sender: bool) -> bool {
    !s.ended
        && !s.covers.contains(at)
        && (home_refused_sender
            || at.revision > s.at.revision
            || at.revision == s.at.revision && at.tag != s.at.tag)
}

#[test]
fn mesh_ended_group_does_not_fetch_after_forwarding() {
    let mut s = Snapshot {
        ended: true,
        ..Default::default()
    };
    let next = At {
        revision: 2,
        tag: Uuid::new_v4().to_string(),
    };
    assert!(!wants_list(&s, &next, false));
    assert!(!wants_list(&s, &s.at, true));
    s.ended = false;
    assert!(wants_list(&s, &next, false));
    assert!(wants_list(&s, &s.at, true));
}
