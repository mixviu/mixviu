// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::{
    Error, Result, Store,
    access::{Caller, Identity},
    crypto,
    format::Mode,
    history::MAX_LIMIT,
    items,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use zeroize::Zeroize;

pub const COMMANDS: &[(&str, bool)] = &[
    ("secret.search", true),
    ("secret.item.get", true),
    ("secret.item.info", true),
    ("secret.item.create", false),
    ("secret.item.set", false),
    ("secret.item.delete", false),
    ("secret.unlock", false),
    ("secret.lock", false),
    ("secret.prompt.show", false),
    ("secret.prompt.cancel", false),
    ("secret.history", true),
    ("secret.props.get", true),
    ("secret.actions", true),
    ("secret.execute", false),
    ("secret.reset", false),
];
const ACTIONS: [(&str, &str); 5] = [
    ("lock", "secret.lock"),
    ("unlock", "secret.unlock"),
    ("search", "secret.search"),
    ("delete", "secret.item.delete"),
    ("history", "secret.history"),
];

impl Error {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Tampered => "tampered",
            Self::WrongPassphrase => "wrong_passphrase",
            Self::KeyMissing => "key_missing",
            Self::Changed => "changed",
            Self::Unsafe => "unsafe_permissions",
            Self::Busy => "busy",
            Self::Io => "io",
            Self::DirectorySync => "directory_sync",
            Self::ResetIncomplete => "reset_incomplete",
            Self::Crypto => "crypto",
            Self::Locked => "locked",
            Self::Missing => "not_found",
            Self::Forbidden => "forbidden",
            Self::Unavailable => "prompt_unavailable",
        }
    }
    fn reply(self) -> Value {
        let hint = match self {
            Self::DirectorySync | Self::ResetIncomplete => {
                "The result is uncertain. The service stops. Check the store after restart."
            }
            Self::Unavailable => {
                "Interactive unlock is unavailable. Cancel this prompt with secret.prompt.cancel."
            }
            Self::KeyMissing => "Restore the matching private key file and call secret.unlock.",
            Self::Unsafe => {
                "Check ownership and permissions. Use 0700 for directories and 0600 for files."
            }
            Self::Changed => "Check the changed files. Call secret.unlock to read them again.",
            Self::Tampered => "Restore a verified backup and call secret.unlock.",
            Self::Locked => "Call secret.unlock first.",
            Self::Forbidden => {
                "Use a registered local application connection with the same user ID."
            }
            _ => "Check secret.props.get and the documented command arguments.",
        };
        json!({"error":self.code(),"hint":hint})
    }
}
#[test]
fn uncertain_write_hints() {
    for err in [Error::DirectorySync, Error::ResetIncomplete] {
        let reply = err.reply();
        let hint = reply["hint"].as_str().unwrap();
        assert!(hint.contains("uncertain") && hint.contains("stops") && hint.contains("restart"));
    }
}
struct Prompt {
    deadline: Instant,
    owner: Identity,
    sender: Option<Value>,
}
pub struct Service {
    pub store: Store,
    pub(crate) broker_unit_binding: bool,
    prompts: BTreeMap<String, Prompt>,
    pub events: Vec<(String, Value)>,
}
impl Service {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            broker_unit_binding: false,
            prompts: BTreeMap::new(),
            events: Vec::new(),
        }
    }
    fn props(&self) -> Value {
        let state = self.store.state();
        let item_count = if state == "changed" {
            0
        } else {
            self.store.image.as_ref().map_or(0, |i| i.table.len())
        };
        json!({"state":state,"protection":self.store.mode().name(),
            "history":self.store.history.status(), "old_keys":self.store.old_keys,
            "broker_unit_binding":self.broker_unit_binding,
            "key_move":if self.store.move_refused {"refused"} else {"ok"},
            "item_count":item_count,"generation":self.store.generation()})
    }
    fn dismiss(&mut self, id: &str) {
        if self.prompts.remove(id).is_some() {
            self.events.push((
                "secret.prompt.done".into(),
                json!({"prompt":id,"dismissed":true,"unlocked":[]}),
            ));
        }
    }
    pub fn expire(&mut self, now: Option<Instant>) {
        let expired: Vec<_> = self
            .prompts
            .iter()
            .filter(|(_, p)| now.is_none_or(|t| p.deadline <= t))
            .map(|(k, _)| k.clone())
            .collect();
        for id in expired {
            self.dismiss(&id)
        }
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.prompts.values().map(|p| p.deadline).min()
    }
    fn unlock(&mut self, owner: &Identity, sender: Option<Value>, b: &Value) -> Result<Value> {
        let table = self.store.table()?;
        if b.get("ids").is_some()
            && items::ids(b)?
                .iter()
                .any(|id| !table.is_some_and(|t| t.contains_key(id)))
        {
            return Err(Error::Missing);
        }
        if self.store.mode() == Mode::KeyFile {
            self.store.open_key()?
        } else if self.store.open.is_none() {
            if self.prompts.len() >= 128
                || self
                    .prompts
                    .values()
                    .filter(|p| &p.owner == owner && p.sender == sender)
                    .count()
                    >= 8
            {
                return Err(Error::Busy);
            }
            let id = hex::encode(crypto::random::<16>()?);
            self.prompts.insert(
                id.clone(),
                Prompt {
                    deadline: Instant::now() + Duration::from_secs(120),
                    owner: owner.clone(),
                    sender,
                },
            );
            return Ok(json!({"prompt":id}));
        }
        let ids: Vec<_> = self
            .store
            .table()?
            .into_iter()
            .flat_map(|t| t.keys())
            .collect();
        Ok(json!({"unlocked":ids}))
    }
    fn dispatch(
        &mut self,
        verb: &str,
        b: &Value,
        owner: &Identity,
        sender: Option<Value>,
        agent: bool,
    ) -> Result<Value> {
        if agent
            && matches!(
                verb,
                "secret.item.get" | "secret.item.create" | "secret.item.set" | "secret.item.delete"
            )
        {
            return Err(Error::Forbidden);
        }
        if let Err(e) = self.store.check_absence()
            && verb != "secret.props.get"
        {
            return Err(e);
        }
        match verb {
            "secret.props.get" => {
                self.store.count_keys();
                Ok(self.props())
            }
            "secret.search" => items::search(&self.store, b),
            "secret.item.info" => items::info(&self.store, b, agent),
            "secret.item.get" => items::get(&self.store, b),
            "secret.item.create" | "secret.item.set" | "secret.item.delete" => {
                let (reply, event) = items::mutate(&mut self.store, verb, b)?;
                if let Some(event) = event {
                    self.events.push(("secret.changed".into(), event))
                }
                Ok(reply)
            }
            "secret.lock" => {
                self.store.lock();
                self.expire(None);
                Ok(json!({}))
            }
            "secret.prompt.cancel" | "secret.prompt.show" => {
                let id = items::string(b, "prompt")?;
                let prompt = self.prompts.get(id).ok_or(Error::Missing)?;
                if &prompt.owner != owner || prompt.sender != sender {
                    return Err(Error::Forbidden);
                }
                if verb == "secret.prompt.show" {
                    return Err(Error::Unavailable);
                }
                self.dismiss(id);
                Ok(json!({}))
            }
            "secret.history" => {
                if b.get("limit")
                    .is_some_and(|v| v.as_u64().is_none_or(|n| n > MAX_LIMIT))
                {
                    return Err(Error::Invalid);
                }
                for field in ["since", "until"] {
                    if b.get(field).is_some() {
                        items::string(b, field)?;
                    }
                }
                Ok(self
                    .store
                    .history
                    .query(b)
                    .unwrap_or_else(|_| json!({"rows":[],"history":"degraded"})))
            }
            "secret.reset" => {
                self.store.reset()?;
                self.expire(None);
                Ok(json!({}))
            }
            "secret.actions" => Ok(
                json!({"actions":ACTIONS.map(|(id,command)|json!({"id":id,"command":command,"label":id,"enabled":true}))}),
            ),
            _ => Err(Error::Invalid),
        }
    }
    pub fn handle(&mut self, caller: &Caller<'_>, name: &str, body: &Value) -> (u8, Value) {
        let before = self.props();
        let mut verb = COMMANDS
            .iter()
            .find(|v| v.0 == name)
            .map_or("unknown", |v| v.0);
        let mut data = json!({"principal":caller.audit(),"ids":[]});
        let reloads = self.store.reloads;
        let result = (|| {
            let sender = caller.check(verb, body)?;
            if !body.is_object() {
                return Err(Error::Invalid);
            }
            if let Some(s) = &sender {
                data["on_behalf_of"] = s.clone()
            }
            let empty = json!({});
            let mut b = body;
            if verb == "secret.execute" {
                let action = items::string(body, "id")?;
                verb = ACTIONS
                    .iter()
                    .find(|v| v.0 == action)
                    .ok_or(Error::Forbidden)?
                    .1;
                b = body.get("params").unwrap_or(&empty);
                if !b.is_object() || b.get("on_behalf_of").is_some() {
                    return Err(Error::Forbidden);
                }
            }
            let principal = caller.principal.as_ref().ok_or(Error::Forbidden)?;
            let reply = if verb == "secret.unlock" {
                let result = self.store.refresh_for_unlock();
                if self.store.reloads != reloads {
                    self.expire(None);
                }
                result?;
                self.unlock(principal, sender, b)?
            } else {
                self.dispatch(verb, b, principal, sender, caller.from.starts_with("mcp-"))?
            };
            data["ids"] = match verb {
                "secret.item.create" => json!([reply["id"]]),
                "secret.item.info" | "secret.item.set" => json!([b["id"]]),
                "secret.item.get" | "secret.item.delete" => b["ids"].clone(),
                "secret.unlock" => reply.get("unlocked").cloned().unwrap_or(json!([])),
                "secret.search" => {
                    if self.store.open.is_some() {
                        reply["unlocked"].clone()
                    } else {
                        reply["locked"].clone()
                    }
                }
                _ => json!([]),
            };
            Ok(reply)
        })();
        data["verb"] = json!(verb);
        data["outcome"] = json!(result.as_ref().map_or_else(|e| e.code(), |_| "ok"));
        let node = caller
            .principal
            .as_ref()
            .map_or("local", |p| p.node.as_str());
        self.store.history.append(node, "operation", data);
        let after = self.props();
        if self.store.reloads != reloads || after != before {
            self.events
                .push((props::publish::props_changed_topic("secret"), after.clone()))
        }
        match result {
            Ok(_) if verb == "secret.props.get" => (0, after),
            Ok(reply) => (0, reply),
            Err(e) => (10, e.reply()),
        }
    }
}
/// Clear owned JSON strings, including attribute names, at the transport boundary.
pub fn wipe(value: &mut Value) {
    match value {
        Value::Object(m) => {
            for (mut key, mut v) in std::mem::take(m) {
                key.zeroize();
                wipe(&mut v)
            }
        }
        Value::Array(a) => a.iter_mut().for_each(wipe),
        Value::String(s) => s.zeroize(),
        _ => {}
    }
}
