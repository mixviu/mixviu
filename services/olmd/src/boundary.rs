// SPDX-License-Identifier: MIT OR Apache-2.0
use bus::native_session::{Assurance, BrokerPrincipal, HexBytes};
use serde_json::{Value, json};
use std::collections::VecDeque;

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
    seq: u64,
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
            seq: 0,
        })
    }
    pub fn record(&mut self, kind: &str, metadata: Value) {
        self.seq += 1;
        if self.history.len() == 256 {
            self.history.pop_front();
        }
        self.history
            .push_back(json!({"ts_utc": datetime::Utc::now().to_rfc3339(), "node": self.node, "source": "olm", "seq": self.seq, "kind": kind, "class": "operator", "ref": {}, "data": metadata}));
    }
    pub fn history(&self) -> Value {
        json!({"rows": self.history})
    }
    pub fn admit(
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
            if verb != "olm.open"
                && self
                    .owner
                    .is_some_and(|(id, pid)| id != p.connection_id || pid != p.peer_pid)
            {
                return Err("NOT_OWNER");
            }
            Ok(())
        })();
        if let Err(code) = result {
            self.record("refused", json!({"verb": if VERBS.contains(&verb) { verb } else { "unknown" }, "error_code": code}));
        }
        result
    }
    /// Call only after open succeeds, so a malformed open cannot steal a feeder.
    pub fn claim(&mut self, p: &BrokerPrincipal) {
        if let Some((id, pid)) = self.owner {
            if id != p.connection_id || pid != p.peer_pid {
                self.record(
                    "owner-changed",
                    json!({"old_pid": pid, "new_pid": p.peer_pid}),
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
            assert!(b.admit(verb, Some(&p)).is_ok());
            assert_eq!(b.history()["rows"].as_array().unwrap().len(), 5);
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
        for verb in VERBS.iter().filter(|v| **v != "olm.open") {
            assert_eq!(b.admit(verb, Some(&other)), Err("NOT_OWNER"));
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
        assert_eq!(changed["data"], json!({"old_pid":10,"new_pid":11}));
        assert!(Boundary::new(1000, "example".into(), HexBytes([1; 16]), "grant").is_err());
        assert!(Boundary::new(1000, "example".into(), HexBytes([1; 16]), "unknown").is_err());
    }
}
