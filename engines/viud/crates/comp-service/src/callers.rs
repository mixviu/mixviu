// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Bounded caller inventory and capture refusal counts. No payloads or headers.
use bus::SupervisedDelivery;
use comp_model::catalogue::{all_commands, command_class};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

const RECENT: usize = 128;

pub struct CallerAudit {
    total: u64,
    legacy: u64,
    capture_refusals: BTreeMap<&'static str, u64>,
    classes: BTreeMap<&'static str, u64>,
    commands: BTreeMap<&'static str, u64>,
    recent: VecDeque<Value>,
}

impl Default for CallerAudit {
    fn default() -> Self {
        Self {
            total: 0,
            legacy: 0,
            capture_refusals: BTreeMap::from([("caller_unverified", 0), ("caller_uid", 0)]),
            classes: BTreeMap::new(),
            commands: BTreeMap::new(),
            recent: VecDeque::new(),
        }
    }
}

impl CallerAudit {
    pub fn capture_refused(&mut self, refusal: crate::capture_admission::Refusal) {
        let counter = self.capture_refusals.entry(refusal.as_str()).or_default();
        *counter = counter.saturating_add(1);
    }

    pub fn record(&mut self, delivery: &SupervisedDelivery) {
        let command = delivery.command();
        if command.is_topic_delivery() {
            return;
        }
        let class = command_class(&command.command).map_or("other", |c| c.as_str());
        // Unknown names share one bucket; hostile names cannot grow the map.
        let name = all_commands().find(|&c| c == command.command).unwrap_or(
            match command.command.as_str() {
                "HELP" => "HELP",
                "app.describe" => "app.describe",
                "viud.truth" => "viud.truth",
                _ => "unknown",
            },
        );
        self.total = self.total.saturating_add(1);
        let counter = self.classes.entry(class).or_default();
        *counter = counter.saturating_add(1);
        let counter = self.commands.entry(name).or_default();
        *counter = counter.saturating_add(1);
        let caller = match delivery.caller() {
            bus::native_session::Caller::Local(p) => {
                json!({"assurance": p.assurance, "uid": p.unix_uid, "pid": p.peer_pid,
                "session_role": p.session.as_ref().map(|s| s.role),
                "registered_name": command.from.chars().take(64).collect::<String>()})
            }
            bus::native_session::Caller::Remote(p) => {
                json!({"assurance": p.assurance, "node": p.node, "service": p.service})
            }
            bus::native_session::Caller::Anonymous => {
                self.legacy = self.legacy.saturating_add(1);
                json!("legacy/no principal")
            }
        };
        if self.recent.len() == RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(json!({"sequence": self.total, "class": class, "command": name, "caller": caller,
            "protected_recipient": delivery.protected_recipient(), "generation": command.generation}));
    }

    pub fn snapshot(&self, protected_recipient: bool) -> Value {
        json!({"mode": "observe", "protected_recipient": protected_recipient,
            "capture_admission": "enforce", "capture_refusals": self.capture_refusals,
            "total": self.total, "legacy": self.legacy, "classes": self.classes,
            "commands": self.commands, "recent_capacity": RECENT, "recent": self.recent})
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;
    use crate::capture_admission::Refusal;

    #[test]
    fn refusal_counts_are_separate_from_the_bounded_inventory() {
        let mut audit = CallerAudit::default();
        let empty = audit.snapshot(true);
        assert_eq!(empty["capture_admission"], "enforce");
        assert_eq!(empty["capture_refusals"]["caller_unverified"], 0);
        assert_eq!(empty["capture_refusals"]["caller_uid"], 0);
        for _ in 0..RECENT + 1 {
            audit.capture_refused(Refusal::CallerUnverified);
        }
        audit.capture_refused(Refusal::CallerUid);
        let snapshot = audit.snapshot(false);
        assert_eq!(snapshot["protected_recipient"], false);
        assert_eq!(
            snapshot["capture_refusals"]["caller_unverified"],
            RECENT + 1
        );
        assert_eq!(snapshot["capture_refusals"]["caller_uid"], 1);
        assert_eq!(snapshot["total"], 0);
        assert_eq!(snapshot["recent"], json!([]));
    }
}
