// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Args {
    pub(super) id: Option<Uuid>,
    pub(super) parent_id: Option<Uuid>,
    pub(super) topic: Option<String>,
    pub(super) to: Option<Vec<String>>,
    pub(super) add: Option<Vec<String>>,
    pub(super) remove: Option<Vec<Uuid>>,
    pub(super) line_id: Uuid,
    pub(super) text: String,
    #[serde(default, rename = "files")]
    _files: Value,
}

pub(in crate::jmap::chat) async fn create(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    account: i32,
    value: &Value,
) -> Option<std::result::Result<Value, Refused>> {
    let explicit = value["to"].is_array()
        || ["parentId", "add", "remove"]
            .iter()
            .any(|k| value.get(k).is_some());
    if !explicit && !value["id"].is_string() && !value["to"].is_string() {
        return None;
    }
    if explicit && let Err(reason) = validate_lists(value) {
        return Some(Err(refused(reason.into())));
    }
    let home = Home {
        db: db.conn.clone(),
        store: store.clone(),
        domains: domains.clone(),
    };
    let value = value.clone();
    let deadline = tokio::time::Instant::now() + REFUSAL_FLOOR;
    let result = tokio::task::spawn_blocking(move || home.submit(account, value, explicit)).await;
    match result {
        Ok(Ok(answer)) => answer.map(Ok),
        Ok(Err(e)) => {
            if e.downcast_ref::<Refusal>()
                .is_some_and(|r| matches!(r, Refusal::Recipient | Refusal::ChatDisabled))
            {
                tokio::time::sleep_until(deadline).await;
            }
            Some(Err(refused(e)))
        }
        Err(e) => Some(Err(refused(e.into()))),
    }
}

impl Home {
    pub(super) fn prior(&self, account: i32, line: &str) -> Result<Option<(String, String)>> {
        Ok(self.store.read_chat(account,|db|db.query_row(
            "SELECT chat_id,request FROM mail_chat_line_info WHERE sent_id=?1 AND request IS NOT NULL",
            [line],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(sql))?)
    }

    fn submit(&self, account: i32, value: Value, explicit: bool) -> Result<Option<Value>> {
        let line = value["lineId"]
            .as_str()
            .and_then(|s| s.parse::<Uuid>().ok())
            .map(|v| v.to_string())
            .unwrap_or_default();
        let hash = blake3::hash(&serde_json::to_vec(&value)?)
            .to_hex()
            .to_string();
        let prior = self.prior(account, &line)?;
        if !explicit && prior.is_none() {
            if let Some(id) = self.send_pair(account, &value, &hash)? {
                self.wake(account, &id);
                return self.answer(account, &id, &line).map(Some);
            }
            let Some(id) = value["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) else {
                return Ok(None);
            };
            if !self.store.read_chat(account, |db| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM mail_chats WHERE kind='group' AND chat_id=?1)",
                    [id.to_string()],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(sql)
            })? {
                return Ok(None);
            }
        }
        if prior.is_none()
            && let Some(id) = self.mesh_submit(account, &value, &hash)?
        {
            self.wake(account, &id);
            return self.answer(account, &id, &line).map(Some);
        }
        let (pins, files) = if prior.is_none() {
            let named = named_files(&value["files"]).ok_or(Refusal::Files)?;
            if named.is_empty() {
                (None, Vec::new())
            } else {
                let sender = member(&*self.conn()?, "id", account)?.ok_or(Refusal::Recipient)?;
                let set = self.store.account_set(account)?;
                let service = self.store.files().ok_or(FileError::Unavailable)?;
                let (pins, files) = tokio::runtime::Handle::current()
                    .block_on(service.claim(set, files::owner(&sender.key), named))?
                    .ok_or(Refusal::Files)?;
                (Some(pins), files)
            }
        } else {
            (None, Vec::new())
        };
        let id = (|| -> Result<String> {
            let _lane = self.store.groups.lane(account);
            if let Some((id, old)) = self.prior(account, &line)? {
                if old != hash {
                    return Err(Refusal::DifferentRequest.into());
                }
                Ok(id)
            } else {
                let args: Args =
                    serde_json::from_value(value).map_err(|_| Refusal::InvalidGroup)?;
                self.file(account, args, &hash, &files)
            }
        })();
        if let Some(pins) = pins {
            tokio::runtime::Handle::current().block_on(pins.finish());
        }
        let id = id?;
        if prior.is_some() {
            self.repeat(account, &id);
        }
        self.wake(account, &id);
        self.answer(account, &id, &line).map(Some)
    }

    fn answer(&self, account: i32, id: &str, line: &str) -> Result<Value> {
        let members = addresses(&self.db, account, id)?.unwrap_or_default();
        self.store
            .read_chat(account, |db| {
                let Some((item, seq, state)) = db
                    .query_row(
                        "SELECT item_id,seq,state FROM mail_chat_lines
                         WHERE chat_id=?1 AND mine=1 AND line_id=?2",
                        params![id, line],
                        |r| {
                            Ok((
                                r.get::<_, Option<String>>(0)?,
                                r.get::<_, i64>(1)?,
                                r.get::<_, LineState>(2)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(sql)?
                else {
                    return Ok(None);
                };
                let mut answer = json!({
                    "id":item,"chatId":id,"seq":seq,"state":state,"lineId":line
                });
                if !peer::reason(db, id, seq, &mut answer)? {
                    decorate(db, id, seq, &mut answer, &members)?;
                }
                Ok(Some(answer))
            })?
            .ok_or_else(|| anyhow!("missing group line"))
    }

    fn file(&self, account: i32, args: Args, hash: &str, files: &[ChatFile]) -> Result<String> {
        // The lane has ruled out a replay. Refused attempts keep their slot.
        let reserved = datetime::Utc::now().timestamp_millis();
        let slot = reserve(&self.db, account, reserved)?;
        let line = args.line_id.to_string();
        let mut parent = args.parent_id.map(|p| p.to_string());
        let mut topic = args.topic.clone().unwrap_or_default();
        if args.text.len() > MAX_TEXT_BYTES || topic.chars().count() > MAX_TOPIC_CHARS {
            return Err(Refusal::TooLarge.into());
        }
        email::header_value(&topic).map_err(|_| Refusal::InvalidGroup)?;
        if args.add.is_some() && args.remove.is_some() {
            return Err(Refusal::InvalidGroup.into());
        }
        let sender = member(&*self.conn()?, "id", account)?.ok_or(Refusal::Recipient)?;
        let actor = Person::from(&sender);
        let mut id = Uuid::new_v4().to_string();
        let changing = args.add.is_some() || args.remove.is_some();
        let change = if let Some(existing) = args.id {
            if args.to.is_some() || args.topic.is_some() || parent.is_some() {
                return Err(Refusal::InvalidGroup.into());
            }
            let existing = existing.to_string();
            // Promotion to a group accepts only mailbox pairs.
            if let Some(pair) = self
                .store
                .chat(account, &existing)?
                .filter(|pair| pair.addresses == PairAddresses::default())
            {
                let add = args
                    .add
                    .filter(|v| !v.is_empty())
                    .ok_or(Refusal::InvalidGroup)?;
                parent = Some(existing);
                topic = pair.topic;
                let db = self.conn()?;
                let peer = member(&db, "chat_key", pair.peer_key)?.ok_or(Refusal::Recipient)?;
                let added = resolve(&db, &add)?;
                if added
                    .iter()
                    .any(|p| p.key == actor.key || p.key == peer.key)
                {
                    return Err(Refusal::InvalidGroup.into());
                }
                let mut people = vec![Person::from(&peer)];
                people.extend(added);
                Some(Change::Start(people))
            } else {
                id = existing;
                topic = self
                    .store
                    .read_chat(account, |db| {
                        db.query_row(
                            "SELECT topic FROM mail_chats WHERE kind='group' AND chat_id=?1",
                            [&id],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(sql)
                    })?
                    .ok_or(Refusal::Recipient)?;
                // Earlier lines go on their way even if this one is refused.
                for key in self.routes_in_lane(account, &id)? {
                    self.signal((account, id.clone(), key), None);
                }
                let db = self.conn()?;
                if changing {
                    let list = List::read(&db, &id)?.ok_or(Refusal::Recipient)?;
                    list.require_active(&actor.key)?;
                    if let Some(add) = args.add.filter(|v| !v.is_empty()) {
                        Some(Change::Add(resolve(&db, &add)?))
                    } else if let Some(out) = args.remove.filter(|v| !v.is_empty()) {
                        let mut people = vec![];
                        for target in out {
                            let s = list
                                .active()
                                .find(|s| public_id(&id, &s.key) == target.to_string())
                                .ok_or(Refusal::Recipient)?;
                            people.push(Person {
                                key: s.key.clone(),
                                email: s.address.clone(),
                                name: member(&db, "chat_key", &s.key)?.and_then(|m| m.name),
                            });
                        }
                        Some(Change::Remove(people))
                    } else {
                        return Err(Refusal::InvalidGroup.into());
                    }
                } else {
                    None
                }
            }
        } else {
            let to = args.to.ok_or(Refusal::InvalidGroup)?;
            if args.add.is_some()
                || args.remove.is_some()
                || to.len() < if parent.is_some() { 1 } else { 2 }
            {
                return Err(Refusal::InvalidGroup.into());
            }
            if let Some(p) = &parent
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
            Some(Change::Start(resolve(&*self.conn()?, &to)?))
        };
        if args.text.is_empty() && files.is_empty() && !changing {
            return Err(Refusal::InvalidGroup.into());
        }
        let to = self.audience(&id, &actor, &line, change.as_ref(), None)?;
        let last=self.store.read_chat(account,|db|db.query_row(
            "SELECT json_extract(i.sender,'$.key') FROM mail_chat_line_info i JOIN mail_chat_lines l USING(chat_id,seq)
             WHERE i.chat_id=?1 AND NOT l.mine ORDER BY i.seq DESC LIMIT 1",[&id],|r|r.get::<_,String>(0)).optional().map_err(sql))?;
        let stamp = Stamp {
            sender: &actor,
            sent_id: &line,
            parent: parent.as_deref(),
            change: change.as_ref(),
            request: Some(hash),
            revision: None,
        };
        let chat = Chat {
            id: id.clone(),
            peer_key: String::new(),
            topic,
            addresses: Default::default(),
        };
        let raw = message(&chat, &stamp, &args.text, &to.people, last, files)?;
        if raw.len() > self.store.max_message_size {
            return Err(Refusal::TooLarge.into());
        }
        let parsed = parse(&raw)?;
        let now = datetime::Utc::now().timestamp_millis();
        checkpoint("checked");
        let filed = (|| -> Result<()> {
            let mut message = import(self.store.put_blob(&raw)?, &parsed, now);
            message.flags = Flags(Flags::SEEN);
            self.store.file_line(
                account,
                sender.quota,
                &chat,
                &line,
                &message,
                files,
                true,
                |db, seq| {
                    stamp.write(db, &id, seq, account)?;
                    if change.is_none() {
                        enqueue(db, &id, seq, &to)?
                    }
                    Ok(())
                },
            )?;
            Ok(())
        })();
        if let Err(e) = filed {
            self.conn()?.execute(
                "DELETE FROM mail_chat_rate WHERE rowid=?1 AND account_id=?2 AND reserved_at=?3",
                params![slot, account, reserved],
            )?;
            return Err(e);
        }
        checkpoint("filed");
        Ok(id)
    }
}

pub(super) fn message(
    chat: &Chat,
    stamp: &Stamp<'_>,
    text: &str,
    people: &[Person],
    last: Option<String>,
    files: &[ChatFile],
) -> Result<Vec<u8>> {
    let mut parts = vec![encoded_part(
        ContentType::new("text/plain").attribute("charset", "utf-8"),
        text,
    )?];
    if let Some(change) = stamp.change {
        parts.push(encoded_part(
            ContentType::new("application/vnd.mixviu.members+json"),
            &change.public(&chat.id).to_string(),
        )?);
    }
    if !files.is_empty() {
        parts.push(encoded_part(ContentType::new(RECORD_TYPE), &record(files))?)
    }
    let body = if parts.len() == 1 {
        parts.remove(0)
    } else {
        MimePart::new("multipart/mixed", parts)
    };
    for p in std::iter::once(stamp.sender).chain(people) {
        email::header_value(&p.email).map_err(|_| Refusal::Recipient)?;
        if p.email.contains(['<', '>', ',', ':', ';', '(', ')']) {
            return Err(Refusal::Recipient.into());
        }
    }
    let mid = format!("{}@{}", Uuid::new_v4(), domain(&stamp.sender.email));
    let mut builder = MessageBuilder::new()
        .from(stamp.sender.email.as_str())
        .message_id(mid.as_str())
        .subject(if chat.topic.is_empty() {
            "Chat"
        } else {
            &chat.topic
        });
    let mut addresses: Vec<_> = people.iter().map(|p| p.email.as_str()).collect();
    if !addresses.is_empty() {
        let index = people
            .iter()
            .position(|p| Some(&p.key) == last.as_ref())
            .unwrap_or(0);
        builder = builder.to(addresses.remove(index));
        if !addresses.is_empty() {
            builder = builder.cc(addresses)
        }
    }
    Ok(builder.body(body).write_to_vec()?)
}
