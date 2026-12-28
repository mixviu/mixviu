// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::{Error, Result, disk};
use bus::native_session::BrokerPrincipal;
use serde_json::{Value, json};

#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    pub uid: u32,
    pub pid: u32,
    pub connection: [u8; 16],
    pub epoch: [u8; 16],
    pub node: String,
}
impl From<&BrokerPrincipal> for Identity {
    fn from(p: &BrokerPrincipal) -> Self {
        Self {
            uid: p.unix_uid,
            pid: p.peer_pid,
            connection: p.connection_id.0,
            epoch: p.broker_epoch.0,
            node: p.owner_node.clone(),
        }
    }
}
pub struct Caller<'a> {
    pub origin: Option<&'a str>,
    pub from: &'a str,
    pub principal: Option<Identity>,
}
impl Caller<'_> {
    pub fn audit(&self) -> Value {
        self.principal.as_ref().map_or(
            Value::Null,
            |p| json!({"uid":p.uid,"pid":p.pid,"connection_id":hex::encode(p.connection)}),
        )
    }
    pub fn check(
        &self,
        portal: &mut Option<Identity>,
        verb: &str,
        body: &Value,
    ) -> Result<Option<Value>> {
        let p = self.principal.as_ref().ok_or(Error::Forbidden)?;
        if self.origin != Some("local") || self.from.is_empty() || p.uid != disk::uid() {
            return Err(Error::Forbidden);
        }
        if self.from == "portald" {
            portal.get_or_insert_with(|| p.clone());
        }
        if (verb == "secret.item.get" && self.from.starts_with("mcp-"))
            || (verb == "secret.reset" && self.from != "prefs")
        {
            return Err(Error::Forbidden);
        }
        let Some(delegation) = body.get("on_behalf_of") else {
            return Ok(None);
        };
        if self.from != "portald" || portal.as_ref() != Some(p) {
            return Err(Error::Forbidden);
        }
        // A D-Bus unique sender is the audit identity. Never pass arbitrary
        // app hints or extra caller-supplied fields into operator history.
        let sender = delegation["sender"].as_str().ok_or(Error::Invalid)?;
        if !sender.starts_with(':')
            || sender.len() > 255
            || !sender.contains('.')
            || !sender[1..]
                .split('.')
                .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        {
            return Err(Error::Invalid);
        }
        Ok(Some(json!({"sender":sender})))
    }
}
