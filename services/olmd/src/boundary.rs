// SPDX-License-Identifier: MIT OR Apache-2.0
use bus::native_session::{Assurance, BrokerPrincipal, HexBytes};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub const VERBS: &[&str] = &[
    "olm.open",
    "olm.sync",
    "olm.sent",
    "olm.encrypt",
    "olm.decrypt",
    "olm.status",
    "olm.actions",
    "olm.history",
    "olm.reset",
];

/// Only constructed with the epoch from hello on the verified connection.
pub struct Boundary {
    uid: u32,
    node: String,
    epoch: HexBytes<16>,
    owner: Option<(HexBytes<16>, u32)>,
    history: VecDeque<Value>,
    refusals: VecDeque<(String, Option<u32>, Instant, Value)>,
    seq: u64,
    current: Option<(BrokerPrincipal, String)>,
}
impl Boundary {
    pub fn new(
        uid: u32,
        node: String,
        epoch: HexBytes<16>,
        caller: &str,
    ) -> Result<Self, &'static str> {
        if caller != "uid" {
            return Err("CALLER_POLICY");
        }
        Ok(Self {
            uid,
            node,
            epoch,
            owner: None,
            history: VecDeque::new(),
            refusals: VecDeque::new(),
            seq: 0,
            current: None,
        })
    }
    pub fn record(&mut self, kind: &str, mut metadata: Value) {
        if let Some((p, verb)) = &self.current {
            metadata["uid"] = json!(p.unix_uid);
            metadata["connection_id"] = json!(p.connection_id);
            metadata["pid_hint"] = json!(p.peer_pid);
            metadata["verb"] = json!(verb);
            metadata["result_code"] = json!(0);
        }
        self.seq += 1;
        if self.history.len() == 256 {
            self.history.pop_front();
        }
        self.history
            .push_back(json!({"ts_utc": datetime::Utc::now().to_rfc3339(), "node": self.node, "source": "olm", "seq": self.seq, "kind": kind, "class": "operator", "ref": {}, "data": metadata}));
    }
    pub fn history(&self) -> Value {
        let mut rows: Vec<_> = self
            .history
            .iter()
            .cloned()
            .chain(self.refusals.iter().map(|r| r.3.clone()))
            .collect();
        rows.sort_by_key(|r| r["seq"].as_u64());
        json!({"rows": rows})
    }
    pub fn take_records(&mut self) -> Vec<Value> {
        self.history.drain(..).collect()
    }
    pub fn set_epoch(&mut self, epoch: HexBytes<16>) {
        if self.epoch != epoch {
            self.owner = None;
            self.epoch = epoch;
        }
    }
    pub fn refusal(&mut self, verb: &str, principal: Option<&BrokerPrincipal>, code: &str) {
        let uid = principal.map(|p| p.unix_uid);
        if let Some(row) = self
            .refusals
            .iter_mut()
            .find(|r| r.0 == code && r.1 == uid && r.2.elapsed() < Duration::from_secs(60))
        {
            let count = row.3["data"]["count"].as_u64().unwrap_or(1);
            row.3["data"]["count"] = json!(count + 1);
            return;
        }
        self.seq += 1;
        if self.refusals.len() == 256 {
            self.refusals.pop_front();
        }
        self.refusals.push_back((code.into(), uid, Instant::now(), json!({"ts_utc":datetime::Utc::now().to_rfc3339(), "node":self.node, "source":"olm", "seq":self.seq,"kind":"refused","class":"operator","ref":{},"data":{"verb":if VERBS.contains(&verb){verb}else{"unknown"},"error_code":code,"count":1,"uid":uid,"connection_id":principal.map(|p| p.connection_id),"pid_hint":principal.map(|p| p.peer_pid)}})));
    }
    pub fn authenticate(
        &mut self,
        verb: &str,
        principal: Option<&BrokerPrincipal>,
    ) -> Result<(), &'static str> {
        let result = (|| {
            let p = principal.ok_or("FORBIDDEN")?;
            if p.validate().is_err()
                || !matches!(p.assurance, Assurance::LocalUnix | Assurance::SessionBound)
                || p.unix_uid != self.uid
                || p.owner_node != self.node
                || p.broker_epoch != self.epoch
            {
                return Err("FORBIDDEN");
            }
            if !VERBS.contains(&verb) {
                return Err("UNKNOWN_VERB");
            }
            Ok(())
        })();
        if let Err(code) = result {
            self.refusal(verb, principal, code);
        } else if let Some(p) = principal {
            self.current = Some((p.clone(), verb.into()));
        }
        result
    }
    pub fn admit(
        &mut self,
        verb: &str,
        principal: Option<&BrokerPrincipal>,
    ) -> Result<(), &'static str> {
        self.authenticate(verb, principal)?;
        if !matches!(
            verb,
            "olm.open" | "olm.status" | "olm.actions" | "olm.history"
        ) {
            let p = principal.ok_or("FORBIDDEN")?;
            if self.owner.is_none() || self.owner.is_some_and(|(id, _)| id != p.connection_id) {
                return Err("NOT_OWNER");
            }
        }
        Ok(())
    }
    /// Call only after open succeeds, so a malformed open cannot steal a feeder.
    pub fn claim(&mut self, p: &BrokerPrincipal) {
        if let Some((id, pid)) = self.owner {
            if id != p.connection_id {
                self.record(
                    "owner-changed",
                    json!({"old_pid": pid, "new_pid": p.peer_pid,"old_connection_id":id,"connection_id":p.connection_id,"uid":p.unix_uid,"pid_hint":p.peer_pid,"verb":"olm.open","result_code":0}),
                );
            }
        }
        self.owner = Some((p.connection_id, p.peer_pid));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bus::native_session::PrincipalVersion;
    fn principal() -> BrokerPrincipal {
        BrokerPrincipal {
            version: PrincipalVersion::V1,
            assurance: Assurance::LocalUnix,
            owner_node: "example".into(),
            unix_uid: 1000,
            unix_gid: 1000,
            peer_pid: 10,
            broker_epoch: HexBytes([1; 16]),
            connection_id: HexBytes([2; 16]),
            session: None,
        }
    }
    #[test]
    fn every_verb_refuses_unattested_remote_other_uid_node_and_epoch() {
        let p = principal();
        for verb in VERBS {
            let mut b = Boundary::new(1000, "example".into(), HexBytes([1; 16]), "uid").unwrap();
            assert_eq!(b.admit(verb, None), Err("FORBIDDEN"));
            for field in ["uid", "node", "epoch", "assurance"] {
                let mut wrong = p.clone();
                match field {
                    "uid" => wrong.unix_uid = 1001,
                    "node" => wrong.owner_node = "other.example".into(),
                    "epoch" => wrong.broker_epoch = HexBytes([3; 16]),
                    _ => wrong.assurance = Assurance::SessionBound,
                }
                assert_eq!(b.admit(verb, Some(&wrong)), Err("FORBIDDEN"));
            }
            assert!(b.authenticate(verb, Some(&p)).is_ok());
            assert_eq!(b.history()["rows"].as_array().unwrap().len(), 3);
        }
    }
    #[test]
    fn owner_fence_records_explicit_takeover_and_ignores_service_names() {
        let mut b = Boundary::new(1000, "example".into(), HexBytes([1; 16]), "uid").unwrap();
        let p = principal();
        b.claim(&p);
        let mut other = p.clone();
        other.connection_id = HexBytes([9; 16]);
        other.peer_pid = 11;
        for verb in [
            "olm.sync",
            "olm.sent",
            "olm.encrypt",
            "olm.decrypt",
            "olm.reset",
        ] {
            assert_eq!(b.admit(verb, Some(&other)), Err("NOT_OWNER"));
        }
        for verb in ["olm.status", "olm.actions", "olm.history"] {
            assert!(b.admit(verb, Some(&other)).is_ok());
        }
        assert!(b.admit("olm.open", Some(&other)).is_ok());
        b.claim(&other);
        assert_eq!(b.admit("olm.sync", Some(&p)), Err("NOT_OWNER"));
        assert!(b.admit("olm.sync", Some(&other)).is_ok());
        let rows = b.history();
        let changed = rows["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["kind"] == "owner-changed")
            .unwrap();
        assert_eq!(changed["data"]["old_pid"], 10);
        assert_eq!(changed["data"]["new_pid"], 11);
        let mut diagnostic = other.clone();
        diagnostic.peer_pid = 999;
        assert!(b.admit("olm.sync", Some(&diagnostic)).is_ok());
        b.claim(&diagnostic);
        assert_eq!(
            b.history()["rows"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["kind"] == "owner-changed")
                .count(),
            1
        );
        b.set_epoch(HexBytes([8; 16]));
        assert_eq!(b.admit("olm.sync", Some(&other)), Err("FORBIDDEN"));
        other.broker_epoch = HexBytes([8; 16]);
        assert_eq!(b.admit("olm.sync", Some(&other)), Err("NOT_OWNER"));
        assert!(Boundary::new(1000, "example".into(), HexBytes([1; 16]), "grant").is_err());
        assert!(Boundary::new(1000, "example".into(), HexBytes([1; 16]), "unknown").is_err());
    }
    #[test]
    fn refusal_flood_counts_without_evicting_integrity_history() {
        let mut b = Boundary::new(1000, "example".into(), HexBytes([1; 16]), "uid").unwrap();
        b.record("machine-created", json!({}));
        for _ in 0..1000 {
            assert_eq!(b.authenticate("olm.sync", None), Err("FORBIDDEN"));
        }
        let rows = b.history();
        assert_eq!(rows["rows"].as_array().unwrap().len(), 2);
        assert_eq!(rows["rows"][0]["kind"], "machine-created");
        assert_eq!(rows["rows"][1]["data"]["count"], 1000);
    }
}
