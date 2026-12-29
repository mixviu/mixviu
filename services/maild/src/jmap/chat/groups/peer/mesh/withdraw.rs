// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::mailstore::chat::ChatPatch;
impl Home {
    pub(in crate::jmap::chat::groups::peer) fn withdraw(
        &self,
        caller: &str,
        local: &str,
        b: &Value,
    ) -> Result<Value> {
        let from: Person = serde_json::from_value(b["from"].clone())?;
        let to = b["to"].as_str().unwrap_or_default();
        if !valid_sender(&from, caller, &self.rule()) || self.rule().node(domain(to)) != Some(local)
        {
            return Ok(json!({"error":"sender"}));
        }
        let id = serde_json::from_value::<Uuid>(b["chat"].clone())?.to_string();
        let line = serde_json::from_value::<Uuid>(b["line"].clone())?.to_string();
        let Some(m) = member(&*self.conn()?, "chat_key", bare(to))? else {
            return Ok(json!({"state":"noted"}));
        };
        anyhow::ensure!(person(&m).key == to);
        let _lane = self.store.groups.lane(m.account);
        let receipt = if b["kind"] == "group" {
            public_id(&from.key, &line)
        } else {
            if let Some(c) = self.store.chat(m.account, &id)?
                && c.peer_key != from.key
            {
                return Ok(json!({"error":"sender"}));
            }
            line.clone()
        };
        if self.store.read_chat(m.account,|db|db.query_row("SELECT EXISTS(SELECT 1 FROM mail_chat_lines WHERE chat_id=?1 AND line_id=?2 AND mine=0)",params![id,receipt],|r|r.get::<_,bool>(0)).map_err(sql))?{return Ok(json!({"state":"filed"}))}
        self.note((id, from.key, line, to.into()), "withdrawn");
        Ok(json!({"state":"noted"}))
    }
    pub(in crate::jmap::chat) fn withdraw_pending(&self, account: i32, id: &str) -> Result<()> {
        let token = format!("withdraw:{account}:{id}");
        {
            let mut p = self.process();
            if !p.busy.insert(token.clone()) {
                p.busy.insert(format!("again:{token}"));
                return Ok(());
            }
        }
        if self.withdraw_pass(account, id, &token) {
            return Ok(());
        }
        let (h, i) = (self.clone(), id.to_owned());
        tokio::spawn(async move {
            let mut delay = 1;
            loop {
                tokio::time::sleep(Duration::from_secs(delay)).await;
                let (h, i, token) = (h.clone(), i.clone(), token.clone());
                if tokio::task::spawn_blocking(move || h.withdraw_pass(account, &i, &token))
                    .await
                    .unwrap_or(false)
                {
                    break;
                }
                delay = (delay * 2).min(60);
            }
        });
        Ok(())
    }
    fn withdraw_pass(&self, account: i32, id: &str, token: &str) -> bool {
        loop {
            match self.try_withdrawals(account, id) {
                Ok(false) => {}
                Ok(true) => return false,
                Err(error) => {
                    tracing::debug!(%error,"withdrawal will be retried");
                    return false;
                }
            }
            let mut p = self.process();
            if p.busy.remove(&format!("again:{token}")) {
                continue;
            }
            p.busy.remove(token);
            return true;
        }
    }
    fn try_withdrawals(&self, account: i32, id: &str) -> Result<bool> {
        let rows=self.store.read_chat(account,|db|db.prepare("SELECT w.seq,w.member_key,i.sent_id,i.sender,c.kind FROM mail_chat_withdrawals w JOIN mail_chat_line_info i USING(chat_id,seq) JOIN mail_chats c USING(chat_id) WHERE w.chat_id=?1").map_err(sql)?.query_map([id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).map_err(sql)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sql))?;
        let mut again = false;
        for (seq, key, line, sender, kind) in rows {
            let n = domain(&key).split('.').next().unwrap_or_default();
            let from: Person = serde_json::from_str(&sender)?;
            let b = json!({"kind":kind,"chat":id,"from":from,"line":line,"to":key});
            let local = self.local_node()? == n;
            let rule = self.rule();
            if !local && rule.unreadable {
                again = true;
                continue;
            }
            let peer = self
                .process()
                .peers
                .get(n)
                .map(|p| (p.legacy && !p.unsure, p.known.is_some()));
            if !local && (!rule.neighbours.contains(n) || matches!(peer, Some((true, _)))) {
                self.clear_withdrawal(account, id, seq, &key)?;
                continue;
            }
            if !local {
                if self.park_withdrawal(n, account, id) {
                    continue;
                }
                if !matches!(peer, Some((_, true))) {
                    self.hello(n);
                    again = true;
                    continue;
                }
            }
            let answer = if local {
                self.withdraw(n, n, &b).ok()
            } else {
                self.call_peer(n, "maild.peer.withdraw", b).ok()
            };
            let Some(v) = answer.filter(|v| matches!(v["state"].as_str(), Some("filed" | "noted")))
            else {
                again |= !self.park_withdrawal(n, account, id);
                continue;
            };
            self.store.with_mail_tx(account,false,&account_id_to_setid(account),|tx|{
      let db=tx.tx();
      db.execute("DELETE FROM mail_chat_attempts WHERE chat_id=?1 AND seq=?2 AND member_key=?3",params![id,seq,key]).map_err(sql)?;
      if v["state"]=="filed"{db.execute("DELETE FROM mail_chat_copies WHERE chat_id=?1 AND seq=?2 AND member_key=?3",params![id,seq,key]).map_err(sql)?;}
      Ok(())
     })?;
            let patch: ChatPatch = serde_json::from_value(json!({"discard":line}))?;
            let _ = self
                .store
                .patch_chat(account, id, &patch, None, Some(&[]))?;
            self.clear_withdrawal(account, id, seq, &key)?;
        }
        Ok(again)
    }
    fn clear_withdrawal(&self, account: i32, id: &str, seq: i64, key: &str) -> Result<()> {
        self.store.with_mail_tx(account,false,&account_id_to_setid(account),|tx|{
            tx.tx().execute("DELETE FROM mail_chat_withdrawals WHERE chat_id=?1 AND seq=?2 AND member_key=?3",params![id,seq,key]).map_err(sql)?;
            Ok(())
        })?;
        Ok(())
    }
}
