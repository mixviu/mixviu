// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

pub(in crate::jmap::chat::groups) enum Lookup {
    Pair,
    LivePair,
    Group,
}

fn line_answer(reply: &Value, key: &str) -> Option<(&'static str, &'static str)> {
    let copies = reply["to"].as_array()?;
    if reply["revision"] != 0 || copies.len() != 1 || copies[0]["key"] != key {
        return None;
    }
    match (copies[0]["state"].as_str()?, copies[0]["reason"].as_str()?) {
        ("filed", "ok") => Some(("filed", "ok")),
        ("gone", "gone") => Some(("gone", "gone")),
        ("dropped", "tooLarge") => Some(("dropped", "tooLarge")),
        ("dropped", "unavailable") => Some(("dropped", "unavailable")),
        ("later", reason) => [
            "later",
            "notAllowed",
            "locked",
            "unknown",
            "changed",
            "mailboxFull",
            "rate",
        ]
        .into_iter()
        .find(|code| *code == reason)
        .map(|code| ("later", code)),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum CallError {
    Local(&'static str),
    NoAnswer(&'static str),
    Refused(&'static str),
}

impl CallError {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Local("away" | "unreadable" | "notAllowed") => "later",
            Self::Local("legacy") => "update",
            Self::Local(code) | Self::NoAnswer(code) | Self::Refused(code) => code,
        }
    }

    pub(super) fn retry_clock(self) -> bool {
        matches!(
            self,
            Self::Local("away" | "unreadable") | Self::NoAnswer("away") | Self::Refused("away")
        )
    }
}

fn refusal(command: &str, message: &str) -> &'static str {
    match message {
        "unavailable" if command == "maild.peer.person" => "unavailable",
        "actor" if command == "maild.peer.change" => "actor",
        "notNeighbour" if matches!(command, "maild.peer.change" | "maild.peer.group") => {
            "notNeighbour"
        }
        "bounds" if matches!(command, "maild.peer.change" | "maild.peer.list") => "bounds",
        "home" if command == "maild.peer.change" => "home",
        "differentRequest" if command == "maild.peer.change" => "differentRequest",
        "rate" => "rate",
        "Service 'maild' not found" | "Service 'maild' disconnected" => "away",
        "later" | "remote_work_limit" => "later",
        "notAllowed" | "service" | "account" | "policy" | "allow" | "notNeighbour"
        | "remoteOnly" | "remote_not_allowed" => "notAllowed",
        _ => "update",
    }
}

fn mark_dispatch(
    sent: &mut bool,
    before_call: &mut impl FnMut() -> Result<bool>,
) -> Result<(), CallError> {
    match before_call() {
        Ok(true) => {
            *sent = true;
            Ok(())
        }
        Ok(false) => Err(CallError::Local("later")),
        Err(error) => {
            tracing::warn!(%error, "could not record a chat copy attempt");
            Err(CallError::Local("later"))
        }
    }
}

pub(super) struct CopyFlight<'a> {
    home: &'a Home,
    account: i32,
    id: &'a str,
    seq: i64,
    key: &'a str,
    serial: i64,
}

impl CopyFlight<'_> {
    pub(super) fn before_call(&self, retry: bool) -> Result<bool> {
        if retry {
            return Ok(self.home.store.read_chat(self.account, |db| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM mail_chat_attempts
                     WHERE chat_id=?1 AND seq=?2 AND member_key=?3 AND flight=?4)",
                    params![self.id, self.seq, self.key, self.serial],
                    |r| r.get(0),
                )
                .map_err(sql)
            })?);
        }
        self.count_call()
    }

    pub(super) fn count_call(&self) -> Result<bool> {
        Ok(self.home.store.with_mail_tx(
            self.account,
            false,
            &account_id_to_setid(self.account),
            |tx| {
                Ok(tx
                    .tx()
                    .execute(
                        "UPDATE mail_chat_attempts SET tries=tries+1
                     WHERE chat_id=?1 AND seq=?2 AND member_key=?3 AND flight=?4",
                        params![self.id, self.seq, self.key, self.serial],
                    )
                    .map_err(sql)?
                    != 0)
            },
        )?)
    }

    pub(super) fn settle(&self, state: &str, reason: &str, answered: bool) -> Result<()> {
        let CopyFlight {
            home,
            account,
            id,
            seq,
            key,
            serial,
        } = *self;
        let dropped = matches!(state, "dropped" | "gone");
        home.store.with_mail_tx(account, false, &account_id_to_setid(account), |tx| {
            let db = tx.tx();
            if db.execute(
                "UPDATE mail_chat_attempts SET flight=NULL,reason=?5,refused=?6
                 WHERE chat_id=?1 AND seq=?2 AND member_key=?3 AND flight=?4",
                params![id, seq, key, serial, reason, answered && dropped],
            ).map_err(sql)? == 0 {
                return Ok(());
            }
            if state == "filed" {
                for table in ["mail_chat_copies", "mail_chat_attempts"] {
                    db.execute(
                        &format!("DELETE FROM {table} WHERE chat_id=?1 AND seq=?2 AND member_key=?3"),
                        params![id, seq, key],
                    ).map_err(sql)?;
                }
            } else if dropped {
                db.execute(
                    "UPDATE mail_chat_copies SET state=?4 WHERE chat_id=?1 AND seq=?2 AND member_key=?3",
                    params![id, seq, key, state],
                ).map_err(sql)?;
            }
            progress(db, id, seq)
        })?;
        Ok(())
    }
}

impl Home {
    pub(super) fn begin_copy<'a>(
        &'a self,
        account: i32,
        id: &'a str,
        seq: i64,
        key: &'a str,
    ) -> Result<Option<CopyFlight<'a>>> {
        // A blocked attempt still supersedes the previous flight. Include
        // the old counters for stores created before flight_seq existed.
        let serial =
            self.store
                .with_mail_tx(account, false, &account_id_to_setid(account), |tx| {
                    tx.tx()
                        .query_row(
                            "UPDATE mail_chat_attempts
                 SET flight_seq=max(flight_seq,tries,coalesce(flight,0))+1,
                     flight=max(flight_seq,tries,coalesce(flight,0))+1
                 WHERE chat_id=?1 AND seq=?2 AND member_key=?3 AND EXISTS(
                     SELECT 1 FROM mail_chat_copies WHERE chat_id=?1 AND seq=?2
                     AND member_key=?3 AND state='waiting')
                 RETURNING flight",
                            params![id, seq, key],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(sql)
                })?;
        Ok(serial.map(|serial| CopyFlight {
            home: self,
            account,
            id,
            seq,
            key,
            serial,
        }))
    }

    pub(super) fn call_peer(
        &self,
        node: &str,
        command: &str,
        body: Value,
    ) -> Result<Value, &'static str> {
        self.call_peer_after(node, command, body, || Ok(true))
            .map_err(CallError::code)
    }

    pub(super) fn call_peer_after(
        &self,
        node: &str,
        command: &str,
        body: Value,
        before_call: impl FnMut() -> Result<bool>,
    ) -> Result<Value, CallError> {
        let mesh = body["kind"] == "group";
        let key = body["to"][0].as_str().unwrap_or_default().to_owned();
        let person_address = body["address"].as_str().unwrap_or_default().to_owned();
        let answer = tokio::runtime::Handle::current()
            .block_on(self.exchange(node, command, body, before_call))
            .and_then(|value| {
                let valid = value["error"] == "session"
                    || match command {
                        "maild.peer.withdraw" => {
                            matches!(value["state"].as_str(), Some("filed" | "noted"))
                        }
                        "maild.peer.line" if mesh => value["state"].is_string(),
                        "maild.peer.line" => line_answer(&value, &key).is_some(),
                        "maild.peer.person" => serde_json::from_value::<Person>(json!({
                            "key":value["key"], "email":if mesh { value["email"].clone() } else { json!(person_address) }, "name":value["name"]
                        }))
                        .is_ok_and(|person| valid_sender(&person, node, &self.rule())),
                        "maild.peer.hello" => value["allowed"] == true,
                        "maild.peer.consent" => value["yes"].is_boolean(),
                        "maild.peer.change" | "maild.peer.group" => value.is_object(),
                        "maild.peer.list" => true,
                        _ => false,
                    };
                if valid { Ok(value) } else { Err(CallError::Refused("update")) }
            });
        self.record_answer(node, command, &answer);
        answer
    }

    // Local failures do not describe the remote node. A clock can still
    // wait for our transport or settings to recover.
    pub(super) fn record_answer(
        &self,
        node: &str,
        command: &str,
        answer: &Result<Value, CallError>,
    ) {
        if matches!(answer, Err(CallError::Local("legacy"))) {
            return;
        }
        if command == "maild.peer.hello"
            && let Err(e) = self.greeted(node, answer.as_ref().ok())
        {
            tracing::warn!(%e,"chat greeting failed");
            if e.to_string() == "bounds" {
                self.history(node, command, "bounds");
            } else {
                self.retry_greeting(node);
            }
            return;
        }
        #[cfg(test)]
        if command == "maild.peer.hello"
            && let Ok(reply) = answer
            && let Some(root) = std::env::var_os("MAILD_TEST_ROOT")
        {
            let root = std::path::Path::new(&root);
            if root.join("capture").exists() {
                let _ = std::fs::write(
                    root.join(format!("{node}-{command}.answer")),
                    reply.to_string(),
                );
            }
        }
        // Keep reporting the broker's local policy in maild.nodes on discovery.
        let reported = match answer {
            Err(CallError::Local("notAllowed")) if command == "maild.peer.hello" => {
                Some(Some("notAllowed"))
            }
            Err(CallError::Local(_)) => None,
            Err(error) => Some(Some(error.code())),
            Ok(_) => Some(None),
        };
        if let Some(reason) = reported {
            self.contact(node, None, reason);
            if let Some(code) = reason {
                self.history(node, command, code);
            }
            if let Ok(value) = answer
                && let Some(code) = mesh::failure(value)
            {
                self.history(node, command, code)
            }
            if let Ok(value) = &answer
                && command == "maild.peer.line"
                && let Some((state, reason)) =
                    line_answer(value, value["to"][0]["key"].as_str().unwrap_or_default())
                && state != "filed"
            {
                self.history(node, command, reason);
            }
        }
        if answer.as_ref().is_err_and(|error| error.retry_clock()) {
            self.away(node);
        } else if reported.is_some() {
            self.online(node);
        }
    }

    /// Record the dispatch boundary before handing the request to the broker.
    pub(super) async fn exchange(
        &self,
        node: &str,
        command: &str,
        mut body: Value,
        mut before_call: impl FnMut() -> Result<bool>,
    ) -> Result<Value, CallError> {
        let rule = self.rule();
        if rule.unreadable {
            return Err(CallError::Local("unreadable"));
        }
        if !rule.neighbours.contains(node) {
            return Err(CallError::Local("removed"));
        }
        let step_two = matches!(
            command,
            "maild.peer.change" | "maild.peer.group" | "maild.peer.list"
        ) || matches!(command, "maild.peer.line" | "maild.peer.person")
            && body["kind"] == "group";
        if step_two && self.legacy(node) {
            return Err(CallError::Local("legacy"));
        }
        #[cfg(test)]
        if std::env::var_os("MAILD_TEST_ROOT").is_some_and(|root| {
            std::path::Path::new(&root)
                .join(format!("no-session-{node}-{command}"))
                .exists()
        }) {
            return Err(CallError::Local("away"));
        }
        let session = self
            .store
            .groups
            .peers
            .session
            .read()
            .unwrap()
            .upgrade()
            .ok_or(CallError::Local("away"))?;
        if command == "maild.peer.hello" {
            body["mine"] = json!(self.sid());
        }
        body["v"] = json!(1);
        if body.get("kind").is_none() {
            body["kind"] = json!("pair");
        }
        let mut sent = false;
        let result = tokio::time::timeout(PEER_TIMEOUT, async {
            let _permit = if command == "maild.peer.person" {
                Some(self.peer_slot(node).await)
            } else {
                None
            };
            let local = session.identity().await.ok_or(CallError::Local("away"))?;
            if !local.enforce || local.node == node {
                return Err(CallError::Local("notAllowed"));
            }
            #[cfg(test)]
            if let Some(root) = std::env::var_os("MAILD_TEST_ROOT") {
                let root = std::path::Path::new(&root);
                if command == "maild.peer.change"
                    && let Ok(code) = std::fs::read_to_string(root.join("change-refusal"))
                {
                    if code == "bounds" {
                        body["request"]["seen"]["revision"] = json!(1005);
                    } else if matches!(code.as_str(), "notAllowed" | "later")
                        || code != "made" && body["orNever"] != true
                    {
                        return Err(CallError::Refused(refusal(command, &code)));
                    }
                }
                if root.join("capture").exists() {
                    let name = format!("{node}-{command}");
                    let _ = std::fs::write(root.join(&name), body.to_string());
                    if root.join(format!("lose-{name}")).exists() {
                        mark_dispatch(&mut sent, &mut before_call)?;
                        return Err(CallError::NoAnswer("later"));
                    }
                }
                if root.join("trace-calls").exists() {
                    use std::io::Write;
                    if let Ok(mut log) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(root.join("calls"))
                    {
                        let _ = writeln!(log, "{command}");
                    }
                }
                if root.join(format!("stall-{node}-{command}")).exists() {
                    mark_dispatch(&mut sent, &mut before_call)?;
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    return Err(CallError::NoAnswer("away"));
                }
                if command == "maild.peer.line" && root.join("delay-line").exists() {
                    tokio::time::sleep(Duration::from_millis(800)).await;
                }
                if command == "maild.peer.person" {
                    hold_once("person-before-rule");
                }
            }
            let rule = self.rule();
            if rule.unreadable {
                return Err(CallError::Local("unreadable"));
            }
            if !rule.neighbours.contains(node) {
                return Err(CallError::Local("removed"));
            }
            if step_two && self.legacy(node) {
                return Err(CallError::Local("legacy"));
            }
            let target = format!("maild.{node}");
            #[cfg(test)]
            let hide_made = command == "maild.peer.change"
                && body["orNever"] != true
                && std::env::var_os("MAILD_TEST_ROOT").is_some_and(|dir| {
                    std::fs::read_to_string(std::path::Path::new(&dir).join("change-refusal"))
                        .as_deref()
                        .is_ok_and(|s| s == "made")
                });
            mark_dispatch(&mut sent, &mut before_call)?;
            let request = session.bus.client().call_typed(&target, command, body);
            match request.await {
                Ok(::bus::PortReply::Ok { value, .. }) => {
                    #[cfg(test)]
                    if hide_made && value["error"].is_null() {
                        return Err(CallError::Refused("bounds"));
                    }
                    if command == "maild.peer.hello" && value["allowed"] != true {
                        Err(CallError::Refused("update"))
                    } else {
                        Ok(value)
                    }
                }
                Ok(::bus::PortReply::AppError { message, .. }) => {
                    if message.starts_with("Mesh bridge error: ")
                        || message.starts_with("Unknown mesh node: ")
                    {
                        Err(CallError::NoAnswer("away"))
                    } else {
                        Err(CallError::Refused(refusal(command, &message)))
                    }
                }
                _ => Err(CallError::NoAnswer("away")),
            }
        })
        .await;
        result.unwrap_or(Err(if sent {
            CallError::NoAnswer("away")
        } else {
            CallError::Local("away")
        }))
    }

    pub(in crate::jmap::chat::groups) fn find_person(
        &self,
        sender: &Member,
        address: &str,
        lookup: Lookup,
    ) -> Result<Person> {
        if !sender.access.is_open() {
            return Err(Refusal::Recipient.into());
        }
        let rule = self.rule();
        let node = rule.node(domain(address)).ok_or(Refusal::Recipient)?;
        let known = {
            let db = self.conn()?;
            db.prepare_cached(
                "SELECT full_key,name FROM chat_people WHERE address=?1
                AND last_answer IS NOT 'gone' AND last_answer IS NOT 'unavailable'
                ORDER BY answered_at DESC",
            )?
            .query_map([address], |r| {
                Ok(Person {
                    key: r.get(0)?,
                    email: address.into(),
                    name: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut prior = None;
        let group = matches!(lookup, Lookup::Group);
        for p in known.into_iter().filter(|_| !group) {
            if self.store.read_chat(sender.account, |db| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM mail_chats WHERE peer_key=?1)",
                    [&p.key],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(sql)
            })? {
                if rule.unreadable || !rule.neighbours.contains(node) {
                    return Err(Refusal::Peer(
                        if rule.unreadable {
                            "later"
                        } else {
                            "notAllowed"
                        }
                        .into(),
                        node.into(),
                    )
                    .into());
                }
                if matches!(lookup, Lookup::Pair) {
                    return Ok(p);
                }
                prior = Some(p);
                break;
            }
        }
        if rule.unreadable {
            return Err(Refusal::Peer("later".into(), node.into()).into());
        }
        if !self.policy(&sender.address, address)? {
            return Err(Refusal::Peer("notAllowed".into(), node.into()).into());
        }
        if !crate::submission_guard::recipients_allowed(
            sender.allowed.as_deref(),
            &[address.to_owned()],
        )? {
            return Err(Refusal::Recipient.into());
        }
        let mut from = Person::from(sender);
        from.key = full_key(&sender.key, &sender.address);
        let reply = match self.call_peer(
            node,
            "maild.peer.person",
            json!({"address":address,"from":from,"kind":if group{"group"}else{"pair"}}),
        ) {
            Ok(reply) => reply,
            Err("unavailable") => {
                if let Some(p) = prior {
                    self.conn()?.execute(
                        "UPDATE chat_people SET last_answer='unavailable'
                         WHERE full_key=?1 AND last_answer IS NOT 'gone'",
                        [&p.key],
                    )?;
                }
                return Err(Refusal::Recipient.into());
            }
            Err(code) => {
                return prior
                    .filter(|_| code != "removed")
                    .ok_or_else(|| Refusal::Peer(code.into(), node.into()).into());
            }
        };
        let p = Person {
            key: reply["key"].as_str().ok_or(Refusal::Recipient)?.into(),
            email: if group {
                reply["email"].as_str().ok_or(Refusal::Recipient)?.into()
            } else {
                address.into()
            },
            name: reply["name"].as_str().map(str::to_owned),
        };
        if !valid_sender(&p, node, &rule) {
            return Err(Refusal::Recipient.into());
        }
        let mut people = self.people();
        let db = self.conn()?;
        check_person(&db, &p)?.map_err(|code| Refusal::Peer(code.into(), node.into()))?;
        let _claim = people
            .claim(&p)
            .ok_or_else(|| Refusal::Peer("sender".into(), node.into()))?;
        remember(&db, &p)?;
        Ok(p)
    }

    pub(in crate::jmap::chat::groups) fn send_pair(
        &self,
        account: i32,
        value: &Value,
        hash: &str,
    ) -> Result<Option<String>> {
        let rule = self.rule();
        let (existing, address) = if let Some(address) = value["to"].as_str() {
            let address = address.to_ascii_lowercase();
            if !rule
                .node(domain(&address))
                .is_some_and(|n| rule.neighbours.contains(n))
            {
                return Ok(None);
            }
            (None, address)
        } else {
            let Some(id) = value["id"].as_str() else {
                return Ok(None);
            };
            let Some(chat) = self
                .store
                .chat(account, id)?
                .filter(|c| c.peer_key.contains('@'))
            else {
                return Ok(None);
            };
            let address = self.conn()?.query_row(
                "SELECT address FROM chat_people WHERE full_key=?1",
                [&chat.peer_key],
                |r| r.get::<_, String>(0),
            )?;
            (Some(chat), address)
        };
        let request: Request =
            serde_json::from_value(value.clone()).map_err(|_| Refusal::Recipient)?;
        let (text, topic, line, files, from) = match request {
            Request::Existing(a) => (
                a.text,
                existing.as_ref().ok_or(Refusal::Recipient)?.topic.clone(),
                a.line_id,
                a.files,
                None,
            ),
            Request::Start(a) => (a.text, a.topic, a.line_id, a.files, a.from),
        };
        if !files.is_null() && files != json!([]) {
            return Err(Refusal::RemoteFiles.into());
        }
        if text.is_empty() || text.len() > MAX_TEXT_BYTES || topic.chars().count() > MAX_TOPIC_CHARS
        {
            return Err(Refusal::TooLarge.into());
        }
        email::header_value(&topic).map_err(|_| Refusal::Recipient)?;
        let line = line.to_string();
        let sender = member(&*self.conn()?, "id", account)?
            .filter(|m| m.access != ChatAccess::Off)
            .ok_or(Refusal::Recipient)?;
        // Between machines a chat has mailbox addresses only. Never fall back to
        // the mailbox when the line asked to go out from an alias.
        if from.is_some_and(|from| !address_spellings(&from).contains(&sender.address)) {
            return Err(Refusal::Recipient.into());
        }
        let peer = if let Some(chat) = &existing {
            let (name, answer): (Option<String>, Option<String>) = self.conn()?.query_row(
                "SELECT name,last_answer FROM chat_people WHERE full_key=?1",
                [&chat.peer_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let node = domain(&chat.peer_key).split('.').next().unwrap_or_default();
            if answer.as_deref() == Some("gone") {
                return Err(Refusal::Peer("gone".into(), node.into()).into());
            }
            Person {
                key: chat.peer_key.clone(),
                email: address.clone(),
                name,
            }
        } else {
            self.find_person(&sender, &address, Lookup::Pair)?
        };
        let _lane = self.store.groups.lane(account);
        if let Some((id, old)) = self.prior(account, &line)? {
            if old != hash {
                return Err(Refusal::DifferentRequest.into());
            }
            return Ok(Some(id));
        }
        if member(&*self.conn()?, "id", account)?.as_ref() != Some(&sender) {
            return Err(Refusal::Recipient.into());
        }
        if existing.is_none() && !self.policy(&sender.address, &address)? {
            let code = if self.rule().unreadable {
                "later"
            } else {
                "notAllowed"
            };
            let node = domain(&address).split('.').next().unwrap_or_default();
            return Err(Refusal::Peer(code.into(), node.into()).into());
        }
        let mut actor = Person::from(&sender);
        actor.key = full_key(&sender.key, &sender.address);
        let chat = existing.unwrap_or_else(|| Chat {
            id: if topic.is_empty() {
                standing_id(&actor.key, &peer.key)
            } else {
                Uuid::new_v4().to_string()
            },
            peer_key: peer.key.clone(),
            topic,
            addresses: Default::default(),
        });
        let raw = compose(&sender, &remote_member(&peer), &chat.topic, &text, &[])?;
        let now = now_ms();
        let mut message = import(self.store.put_blob(&raw)?, &parse(&raw)?, now);
        message.flags = Flags(Flags::SEEN);
        let stamp = Stamp {
            sender: &actor,
            sent_id: &line,
            parent: None,
            change: None,
            request: Some(hash),
            revision: Some(0),
        };
        let to = Audience {
            revision: 0,
            people: vec![peer],
        };
        let node = domain(&address).split('.').next().unwrap_or_default();
        let away = self.conn()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_nodes WHERE node=?1 AND away_since IS NOT NULL)",
            [node],
            |r| r.get::<_, bool>(0),
        )?;
        let slot = reserve(&self.db, account, now)?;
        checkpoint("checked");
        let filed = self.store.file_line(
            account,
            sender.quota,
            &chat,
            &line,
            &message,
            &[],
            true,
            |db, seq| {
                stamp.write(db, &chat.id, seq, account)?;
                enqueue(db, &chat.id, seq, &to)?;
                db.execute(
                    "INSERT INTO mail_chat_attempts(chat_id,seq,member_key,reason)
                SELECT chat_id,seq,member_key,CASE state WHEN 'dropped' THEN 'queueFull' ELSE ?3 END
                FROM mail_chat_copies WHERE chat_id=?1 AND seq=?2",
                    params![chat.id, seq, if away { "away" } else { "queued" }],
                )
                .map_err(sql)?;
                Ok(())
            },
        );
        if let Err(e) = filed {
            self.conn()?.execute(
                "DELETE FROM mail_chat_rate WHERE rowid=?1 AND account_id=?2 AND reserved_at=?3",
                params![slot, account, now],
            )?;
            return Err(e);
        }
        checkpoint("filed");
        Ok(Some(chat.id))
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::jmap::chat::groups) fn forward(
        &self,
        account: i32,
        key: &str,
        chat: &Chat,
        seq: i64,
        actor: &Person,
        sent: &str,
        hash: Option<&str>,
        quiet: bool,
    ) -> Result<(bool, bool)> {
        anyhow::ensure!(key == chat.peer_key);
        let rule = self.rule();
        let node = rule.node(domain(key));
        let id = &chat.id;
        let sender = member(&*self.conn()?, "id", account)?;
        let address: String = self.conn()?.query_row(
            "SELECT address FROM chat_people WHERE full_key=?1",
            [key],
            |r| r.get(0),
        )?;
        let blocked = if rule.unreadable {
            Some(("later", "later"))
        } else if !sender
            .as_ref()
            .is_some_and(|s| full_key(&s.key, &s.address) == actor.key && s.address == actor.email)
        {
            Some(("dropped", "changed"))
        } else if hash.is_none() {
            Some(("dropped", "deleted"))
        } else if rule.neighbours.is_empty() || node.is_some_and(|n| !rule.neighbours.contains(n)) {
            Some(("dropped", "removed"))
        } else if node.is_none() {
            // The setting names another mail suffix, not another neighbour.
            Some(("later", "later"))
        } else if sender.as_ref().is_some_and(|s| !s.access.is_open()) {
            Some(("later", "locked"))
        } else if !self.policy(&actor.email, key)?
            || !crate::submission_guard::recipients_allowed(
                sender.as_ref().and_then(|s| s.allowed.as_deref()),
                &[address],
            )?
        {
            Some(("later", "notAllowed"))
        } else {
            None
        };
        let body = if let Some(hash) = hash.filter(|_| blocked.is_none()) {
            let blob = mds::blob::from_hex(hash).ok_or_else(|| anyhow!("bad message hash"))?;
            let raw = self.store.mds().get_blob(&blob)?;
            let parsed = parse(&raw)?;
            let text = parsed.body_text(0).ok_or_else(|| anyhow!("missing text"))?;
            let time=self.store.read_chat(account,|db|db.query_row("SELECT received_at FROM item JOIN mail_chat_lines ON item.id=item_id WHERE chat_id=?1 AND seq=?2",
                params![id,seq],|r|r.get::<_,i64>(0)).optional().map_err(sql))?;
            json!({"chat":id,"to":[key],"line":{"id":sent,"from":actor,"text":text,"topic":chat.topic,"time":time,"quiet":quiet}})
        } else {
            Value::Null
        };
        let Some(flight) = self.begin_copy(account, id, seq, key)? else {
            return Ok((false, false));
        };
        checkpoint("flight");
        let reply = match blocked {
            Some((_, code)) => Err(CallError::Local(code)),
            None => self.bound(node.unwrap_or_default(), "maild.peer.line", body, |retry| {
                flight.before_call(retry)
            }),
        };
        checkpoint("receipt");
        let (state, reason) = blocked.unwrap_or_else(|| match &reply {
            Ok(reply) => line_answer(reply, key).unwrap_or(("later", "update")),
            Err(CallError::Local("removed")) => ("dropped", "removed"),
            Err(error) => ("later", error.code()),
        });
        if reply.is_ok() {
            self.record_person_answer(key, state, reason)?;
        }
        let waiting = !matches!(state, "filed" | "dropped" | "gone");
        flight.settle(state, reason, reply.is_ok())?;
        checkpoint("settled");
        Ok((waiting, state == "filed"))
    }

    pub(in crate::jmap::chat::groups::peer) fn record_person_answer(
        &self,
        key: &str,
        state: &str,
        reason: &str,
    ) -> Result<()> {
        if matches!(
            (state, reason),
            ("gone", "gone")
                | ("later", "notAllowed")
                | ("filed", "ok")
                | ("dropped", "unavailable")
        ) {
            self.conn()?.execute(
                "UPDATE chat_people SET last_answer=?2 WHERE full_key=?1 AND last_answer IS NOT 'gone'",
                params![key, if state == "filed" { None } else { Some(reason) }],
            )?;
        }
        Ok(())
    }
}
