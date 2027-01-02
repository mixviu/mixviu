// SPDX-License-Identifier: MIT OR Apache-2.0
//! Phase 2c delivery decisions. The caller holds the delivery fence through
//! evaluation and final enqueue.

use super::{allows, commands, history_projection::HistoryRegistry};
use bus::BusMessage;
use bus::native_session::{
    AgentMarker, DELIVERY_IDENTITY_VERSION, INVALID_ACCOUNT, MeshTransport, OriginAssertion,
    PeerContext, RemoteDecision, RemoteKind, RemoteVerdict, TransportIdentity, valid_account_name,
};
use config::node::AdmissionMode;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub(super) const ALLOW_CHANGED: &str = "noded.allow.changed";

// Handshake and link registration still run their own admission checks.
pub(super) const EXEMPT: &[&str] = &[
    "noded.identity.challenge",
    "noded.admit.response",
    "noded.register",
    "noded.deregister",
];

const LOCAL_ONLY: &[&str] = &[
    "noded.actions",
    "noded.execute",
    "noded.remote.status",
    "noded.commands.owner",
    "noded.history.identities",
    "noded.observe.start",
    "noded.observe.stop",
    "noded.tap",
];

const BROKER_MUTATIONS: &[&str] = &[
    "noded.identity.response",
    "noded.admit.challenge",
    "noded.commands.set",
    "topic.publish",
    "topic.subscribe",
    "topic.unsubscribe",
    "topic.clear",
    "ui.subscribe",
    "ui.unsubscribe",
    "noded.props.subscribe_grant",
    "noded.props.watch",
    "props.watch",
];

#[cfg(test)]
pub(super) const READ_ONLY_BROKER_VERBS: &[&str] = &[
    "HELP",
    "app.describe",
    "noded.ping",
    "noded.list",
    "noded.info",
    "noded.peers",
    "noded.inventory",
    "topic.subscriber_count",
    "topic.list",
    "noded.props.get",
    "noded.props.list",
    "noded.props.describe",
    "spec.get",
    "spec.v2.get",
    "log.props.get",
    "log.props.list",
    "log.props.describe",
];

pub(super) fn never_grant(command: &str) -> bool {
    command.starts_with("noded.allow.")
        || EXEMPT.contains(&command)
        || LOCAL_ONLY.contains(&command)
        || BROKER_MUTATIONS.contains(&command)
        || command.starts_with("noded.session.")
}

fn sensitive(command: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "agentd.session.",
        "clipboard.",
        "filesd.",
        "inputd.",
        "maild.",
        "portald.screencast.",
        "settings.",
    ];
    const SEGMENTS: &[&str] = &[
        "capture",
        "record",
        "clipboard",
        "windows",
        "screencast",
        "credentials",
        "token",
    ];
    PREFIXES.iter().any(|prefix| command.starts_with(prefix))
        || command
            .split('.')
            .any(|segment| SEGMENTS.contains(&segment))
}

// Chat between two maild. Exact names: a new one is a decision of its own.
const MAILD_PEER: &[&str] = &[
    "maild.peer.change",
    "maild.peer.consent",
    "maild.peer.group",
    "maild.peer.hello",
    "maild.peer.line",
    "maild.peer.list",
    "maild.peer.person",
    "maild.peer.withdraw",
];

pub(super) fn standing_command(service: &str, command: &str) -> bool {
    !command.starts_with("noded.")
        && !command.ends_with(".history")
        && !commands::execute(command)
        && (!sensitive(command)
            || command.starts_with("settings.mirror.")
            || (service == "maild" && MAILD_PEER.contains(&command)))
}

pub(super) fn transport(context: &PeerContext) -> MeshTransport {
    if matches!(context.transport, Some(TransportIdentity::MeshTls { .. })) {
        MeshTransport::Tls
    } else {
        MeshTransport::WsD2
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum PeerAccess {
    Query,
    None,
}

const MAX_TRUSTED: usize = 32;

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrustedEntry {
    node: String,
    account: String,
    #[serde(default)]
    agent: allows::AgentScope,
    #[serde(default)]
    sensitive: bool,
    transport: Option<MeshTransport>,
    #[serde(default)]
    note: String,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Options {
    pub allow: Vec<allows::Grant>,
    trusted: Vec<TrustedEntry>,
    never_free: HashSet<String>,
    peers: HashMap<String, PeerAccess>,
}

impl Options {
    pub fn load(
        config: &config::node::NodedConfig,
        default_transport: impl Fn(&str) -> Option<MeshTransport>,
    ) -> anyhow::Result<Self> {
        let mut options: Self = config
            .extra
            .get("remote")
            .map(|value| serde_json::from_value(value.clone()))
            .transpose()?
            .unwrap_or_default();
        anyhow::ensure!(
            options.never_free.len() <= 512
                && options
                    .never_free
                    .iter()
                    .all(|name| bus::validate_manifest_name(name, 0).is_ok())
                && options.peers.len() <= 1024
                && options
                    .peers
                    .keys()
                    .all(|name| bus::wire::is_valid_label(name)),
            "invalid noded.remote policy options"
        );
        anyhow::ensure!(
            options.trusted.len() <= MAX_TRUSTED,
            "too many noded.remote.trusted entries"
        );
        let mut names = HashSet::new();
        for entry in &mut options.trusted {
            anyhow::ensure!(
                bus::wire::is_valid_label(&entry.node)
                    && entry.account != INVALID_ACCOUNT
                    && valid_account_name(&entry.account)
                    && entry.note.len() <= 512,
                "invalid noded.remote.trusted entry"
            );
            anyhow::ensure!(
                names.insert((&entry.node, &entry.account)),
                "duplicate noded.remote.trusted entry"
            );
            entry.transport = entry.transport.or_else(|| default_transport(&entry.node));
            anyhow::ensure!(
                entry.transport.is_some(),
                "trusted entry needs a link transport"
            );
        }
        Ok(options)
    }
}

pub(super) struct Gate {
    pub store: allows::Store,
    options: Options,
    budgets: Mutex<Budgets>,
    totals: DecisionTotals,
}

#[derive(Default)]
struct DecisionTotals {
    free: AtomicU64,
    allowed: AtomicU64,
    trusted: AtomicU64,
    refused: AtomicU64,
    would_refuse: AtomicU64,
}

impl DecisionTotals {
    fn increment(&self, decision: RemoteDecision) {
        match decision {
            RemoteDecision::Free => &self.free,
            RemoteDecision::Allowed => &self.allowed,
            RemoteDecision::Trusted => &self.trusted,
            RemoteDecision::Refused => &self.refused,
            RemoteDecision::WouldRefuse => &self.would_refuse,
        }
        .fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> Value {
        json!({
            "free": self.free.load(Ordering::Relaxed),
            "allowed": self.allowed.load(Ordering::Relaxed),
            "trusted": self.trusted.load(Ordering::Relaxed),
            "refused": self.refused.load(Ordering::Relaxed),
            "would-refuse": self.would_refuse.load(Ordering::Relaxed),
        })
    }
}

const MAX_PEERS: usize = 1024;
const MAX_CALLERS_PER_PEER: usize = 64;
const PEER_WORK: usize = 512;
const CALLER_WORK: usize = 256;
const PEER_REFUSALS: usize = 32;
const CALLER_REFUSALS: usize = 8;

#[derive(Default)]
struct Budget {
    work: usize,
    refusal_rows: usize,
}

#[derive(Default)]
struct PeerBudget {
    total: Budget,
    callers: HashMap<String, Budget>,
    work_limit_reported: bool,
}

struct Budgets {
    since: Instant,
    peer: HashMap<String, PeerBudget>,
    overflow_reported: bool,
}

impl Default for Budgets {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            peer: HashMap::new(),
            overflow_reported: false,
        }
    }
}

impl Budgets {
    fn remaining(&mut self, node: &str, account: &str, refusal: bool) -> bool {
        if self.since.elapsed() >= Duration::from_secs(1) {
            *self = Self::default();
        }
        if self.peer.len() >= MAX_PEERS && !self.peer.contains_key(node) {
            return false;
        }
        let peer = self.peer.entry(node.to_owned()).or_default();
        if peer.callers.len() >= MAX_CALLERS_PER_PEER && !peer.callers.contains_key(account) {
            return false;
        }
        let caller = peer.callers.entry(account.to_owned()).or_default();
        let (peer, caller, peer_max, caller_max) = if refusal {
            (
                &mut peer.total.refusal_rows,
                &mut caller.refusal_rows,
                PEER_REFUSALS,
                CALLER_REFUSALS,
            )
        } else {
            (
                &mut peer.total.work,
                &mut caller.work,
                PEER_WORK,
                CALLER_WORK,
            )
        };
        if *peer >= peer_max || *caller >= caller_max {
            return false;
        }
        *peer += 1;
        *caller += 1;
        true
    }

    fn first_work_limit(&mut self, node: &str) -> bool {
        let reported = self
            .peer
            .get_mut(node)
            .map_or(&mut self.overflow_reported, |peer| {
                &mut peer.work_limit_reported
            });
        !std::mem::replace(reported, true)
    }
}

pub(super) struct Decision {
    pub kind: RemoteKind,
    pub decision: RemoteDecision,
    pub allow: Option<String>,
    pub refusal: Option<Value>,
    pub record: bool,
    pub work_limited: bool,
}

impl Decision {
    pub fn verdict(&self, correlation_id: &str) -> RemoteVerdict {
        RemoteVerdict {
            correlation_id: correlation_id.into(),
            kind: self.kind,
            decision: self.decision,
            allow: self.allow.clone(),
        }
    }
}

impl Gate {
    pub fn new(store: allows::Store, options: Options) -> Self {
        Self {
            store,
            options,
            budgets: Mutex::default(),
            totals: DecisionTotals::default(),
        }
    }

    pub fn trusted_entries(&self) -> &[TrustedEntry] {
        &self.options.trusted
    }

    pub fn decision_totals(&self) -> Value {
        self.totals.snapshot()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn evaluate(
        &self,
        mode: AdmissionMode,
        node: &str,
        transport: MeshTransport,
        assertion: Option<&OriginAssertion>,
        service: &str,
        principal_version: Option<u8>,
        permission: Option<commands::Permission>,
        message: &BusMessage,
    ) -> Decision {
        let command = message.command_name().unwrap_or_default();
        let is_sensitive = sensitive(command);
        let kind = if message.message_type() == Some("event")
            || (is_sensitive && permission.is_some_and(|p| p.kind == RemoteKind::Query))
        {
            RemoteKind::Intent
        } else {
            commands::kind(command, permission, &self.options.never_free)
        };
        let account = assertion
            .filter(|a| a.account.name_resolved)
            .map(|a| a.account.name.as_str());
        let name = account.unwrap_or(INVALID_ACCOUNT);
        let disabled = matches!(self.options.peers.get(node), Some(PeerAccess::None));
        let allowed_work = self
            .budgets
            .lock()
            .expect("remote budgets poisoned")
            .remaining(node, name, false);
        let selector = commands::execute(command)
            && permission
                .is_some_and(|permission| permission.selector == Some(commands::Selector::Id));
        let body = (selector && allowed_work)
            .then(|| serde_json::from_str::<Value>(&message.body).ok())
            .flatten();
        let selected = body
            .as_ref()
            .and_then(|value| value.get("id"))
            .and_then(Value::as_str)
            .filter(|id| (1..=allows::MAX_ID_BYTES).contains(&id.len()));
        let can_grant = !disabled
            && allowed_work
            && kind != RemoteKind::Query
            && (!selector || selected.is_some());
        let allow = if can_grant {
            assertion.and_then(|assertion| {
                self.store
                    .matching(assertion, service, command, selected, transport)
            })
        } else {
            None
        };
        let trusted = can_grant
            && allow.is_none()
            && !self.options.trusted.is_empty()
            && principal_version.is_some()
            && !never_grant(command)
            && bus::validate_manifest_name(command, 0).is_ok()
            && assertion.zip(account).is_some_and(|(assertion, account)| {
                assertion.origin_node == node
                    && self.options.trusted.iter().any(|entry| {
                        entry.node == node
                            && entry.account == account
                            && entry.transport == Some(transport)
                            && entry
                                .agent
                                .markers()
                                .contains(&(assertion.agent == AgentMarker::Agent))
                            && (!is_sensitive || entry.sensitive)
                    })
            });
        let decision = if kind == RemoteKind::Query && allowed_work && !disabled {
            RemoteDecision::Free
        } else if allow.is_some() {
            RemoteDecision::Allowed
        } else if trusted && principal_version == Some(DELIVERY_IDENTITY_VERSION) {
            RemoteDecision::Trusted
        } else if mode == AdmissionMode::Observe {
            RemoteDecision::WouldRefuse
        } else {
            RemoteDecision::Refused
        };
        let refusal = (decision == RemoteDecision::Refused).then(|| {
            if disabled {
                return json!({"error": "remote_not_allowed"});
            }
            if !allowed_work {
                return json!({"error": "remote_work_limit", "kind": kind});
            }
            let mut refusal = json!({"error": "remote_not_allowed", "kind": kind});
            if trusted && principal_version == Some(1) {
                refusal["hint"] = json!({
                    "reason": "Migrate the recipient from Bus principal v1 to v2 by advertising principal_versions with version 2",
                });
                return refusal;
            }
            if message.message_type() != Some("event")
                && let Some(account) = account
                && !never_grant(command)
                && bus::validate_manifest_name(command, 0).is_ok()
                && (!selector || selected.is_some())
            {
                let grant = json!({
                    "node": node,
                    "account": account,
                    "agent": if assertion.is_some_and(|a| a.agent == AgentMarker::Agent) {"require"} else {"deny"},
                    "service": service,
                    "commands": [command],
                    "ids": selected.map(|id| [id]),
                    "transport": transport,
                    "seconds": 60,
                });
                refusal["hint"] = json!({
                    "command": format!("mix remote grant '{}'", grant.to_string().replace('\'', "'\"'\"'")),
                    "reason": "Run on the receiving broker as its operator",
                });
            }
            refusal
        });
        let record = if matches!(
            decision,
            RemoteDecision::Refused | RemoteDecision::WouldRefuse
        ) {
            let mut budgets = self.budgets.lock().expect("remote budgets poisoned");
            if allowed_work {
                budgets.remaining(node, name, true)
            } else {
                budgets.first_work_limit(node)
            }
        } else {
            true
        };
        self.totals.increment(decision);
        Decision {
            kind,
            decision,
            allow,
            refusal,
            record,
            work_limited: !allowed_work,
        }
    }
}

pub(super) fn caller(
    registry: &HistoryRegistry,
    node: &str,
    assertion: Option<&OriginAssertion>,
    agent_service: Option<&str>,
    assurance: Option<&str>,
    verdict: Option<&RemoteVerdict>,
) -> Value {
    json!({
        "node": node,
        "account": assertion.filter(|a| a.account.name_resolved)
            .map_or_else(|| INVALID_ACCOUNT.into(), |a| format!("{}@{node}", a.account.name)),
        "assurance": assurance,
        "agent": assertion.filter(|a| a.agent == AgentMarker::Agent).map(|a| {
            let identity = agent_service
                .filter(|service| super::valid_service_name(service))
                .unwrap_or(&a.account.name);
            registry.caller_handle("agent", node, identity)
        }),
        "session": assertion.and_then(|a| a.session.as_ref()).map(|session| {
            registry.caller_handle("session", node, &format!("{:02x?}", session.id.0))
        }),
        "kind": verdict.map(|verdict| verdict.kind),
        "decision": verdict.map_or_else(|| json!("unknown"), |verdict| json!(verdict.decision)),
        "allow": verdict.and_then(|verdict| verdict.allow.as_deref()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bus::native_session::{AssertedAccount, HexBytes};

    fn options(remote: Value) -> anyhow::Result<Options> {
        let mut config = config::node::NodedConfig::default();
        config.extra.insert("remote".into(), remote);
        Options::load(&config, |_| None)
    }

    fn trusted_entry() -> Value {
        json!({"node":"alpha", "account":"operator", "agent":"require", "transport":"ws-d2"})
    }

    fn gate(remote: Value) -> Gate {
        let directory =
            std::env::temp_dir().join(format!("noded-trusted-{:032x}", rand::random::<u128>()));
        let options = options(remote).unwrap();
        let store = allows::Store::open(&directory, &options.allow, |_| None).unwrap();
        std::fs::remove_dir(directory).unwrap();
        Gate::new(store, options)
    }

    fn assertion() -> OriginAssertion {
        OriginAssertion {
            origin_node: "alpha".into(),
            broker_epoch: HexBytes([0; 16]),
            account: AssertedAccount {
                name: "operator".into(),
                uid: 1000,
                name_resolved: true,
            },
            session: None,
            agent: AgentMarker::Agent,
        }
    }

    fn evaluate(gate: &Gate, assertion: &OriginAssertion, command: &str) -> Decision {
        gate.evaluate(
            AdmissionMode::Enforce,
            &assertion.origin_node,
            MeshTransport::WsD2,
            Some(assertion),
            "probe",
            Some(2),
            None,
            &BusMessage::new().with_header("command", command),
        )
    }

    #[test]
    fn trusted_admits_intents_and_events_in_enforce_and_observe() {
        let gate = gate(json!({"trusted":[trusted_entry()]}));
        let assertion = assertion();
        for mode in [AdmissionMode::Enforce, AdmissionMode::Observe] {
            for message_type in ["request", "event"] {
                let decision = gate.evaluate(
                    mode,
                    "alpha",
                    MeshTransport::WsD2,
                    Some(&assertion),
                    "probe",
                    Some(2),
                    None,
                    &BusMessage::new()
                        .with_header("command", "probe.poke")
                        .with_header("type", message_type),
                );
                assert_eq!(decision.kind, RemoteKind::Intent);
                assert_eq!(decision.decision, RemoteDecision::Trusted);
                assert!(decision.refusal.is_none() && decision.allow.is_none() && decision.record);
            }
        }
        assert_eq!(gate.decision_totals()["trusted"], 4);
        assert_eq!(gate.decision_totals()["allowed"], 0);
        assert_eq!(gate.decision_totals()["would-refuse"], 0);
    }

    #[test]
    fn trusted_needs_the_sensitive_mark_for_calls_between_maild() {
        for (sensitive, expected) in [(false, false), (true, true)] {
            let mut entry = trusted_entry();
            entry["sensitive"] = json!(sensitive);
            let gate = gate(json!({"trusted":[entry]}));
            for command in MAILD_PEER {
                let decision = evaluate(&gate, &assertion(), command);
                assert_eq!(decision.refusal.is_none(), expected, "{command}");
                assert_eq!(decision.kind, RemoteKind::Intent);
            }
        }
    }

    #[test]
    fn trusted_requires_exact_resolved_caller_and_transport() {
        let gate = gate(json!({"trusted":[trusted_entry()]}));
        for mismatch in ["node", "account", "unresolved", "agent", "transport"] {
            let mut assertion = assertion();
            let mut transport = MeshTransport::WsD2;
            match mismatch {
                "node" => assertion.origin_node = "beta".into(),
                "account" => assertion.account.name = "beta".into(),
                "unresolved" => assertion.account.name_resolved = false,
                "agent" => assertion.agent = AgentMarker::Unclassified,
                "transport" => transport = MeshTransport::Tls,
                _ => unreachable!(),
            }
            let decision = gate.evaluate(
                AdmissionMode::Enforce,
                &assertion.origin_node,
                transport,
                Some(&assertion),
                "probe",
                Some(2),
                None,
                &BusMessage::new().with_header("command", "probe.poke"),
            );
            assert_eq!(decision.decision, RemoteDecision::Refused, "{mismatch}");
        }
    }

    #[test]
    fn trusted_preserves_peer_and_command_limits() {
        let assertion = assertion();
        let disabled = gate(json!({"trusted":[trusted_entry()], "peers":{"alpha":"none"}}));
        assert_eq!(
            evaluate(&disabled, &assertion, "probe.poke").decision,
            RemoteDecision::Refused
        );
        for sensitive in [false, true] {
            let mut entry = trusted_entry();
            if sensitive {
                entry["sensitive"] = json!(true);
            }
            let gate = gate(json!({"trusted":[entry]}));
            assert_eq!(
                evaluate(&gate, &assertion, "noded.allow.grant").decision,
                RemoteDecision::Refused
            );
            assert_eq!(
                evaluate(&gate, &assertion, "probe.capture").decision,
                if sensitive {
                    RemoteDecision::Trusted
                } else {
                    RemoteDecision::Refused
                }
            );
        }
    }

    #[test]
    fn trusted_preserves_work_budget() {
        let gate = gate(json!({"trusted":[trusted_entry()]}));
        gate.budgets
            .lock()
            .unwrap()
            .peer
            .entry("alpha".into())
            .or_default()
            .callers
            .entry("operator".into())
            .or_default()
            .work = CALLER_WORK;
        let decision = evaluate(&gate, &assertion(), "probe.poke");
        assert_eq!(decision.decision, RemoteDecision::Refused);
        assert_eq!(decision.refusal.unwrap()["error"], "remote_work_limit");
    }

    #[test]
    fn trusted_entries_are_validated_at_load() {
        let mut entries = vec![trusted_entry(); MAX_TRUSTED + 1];
        for (i, entry) in entries.iter_mut().enumerate() {
            entry["account"] = json!(format!("operator-{i}"));
        }
        assert!(options(json!({"trusted":&entries[..MAX_TRUSTED]})).is_ok());
        assert!(
            options(json!({"trusted":entries}))
                .err()
                .unwrap()
                .to_string()
                .contains("too many")
        );
        let mut duplicate = trusted_entry();
        duplicate["transport"] = json!("tls");
        assert!(
            options(json!({"trusted":[trusted_entry(), duplicate]}))
                .err()
                .unwrap()
                .to_string()
                .contains("duplicate")
        );

        for (field, value) in [
            ("node", json!("*")),
            ("account", json!("*")),
            ("account", json!(INVALID_ACCOUNT)),
            ("agent", json!("other")),
            ("transport", json!("other")),
            ("note", json!("é".repeat(257))),
            ("unknown", json!(true)),
        ] {
            let mut entry = trusted_entry();
            entry[field] = value;
            assert!(options(json!({"trusted":[entry]})).is_err(), "{field}");
        }
    }

    #[test]
    fn work_and_refusal_limits_cover_caller_and_peer() {
        let mut budget = Budgets::default();
        for _ in 0..CALLER_WORK {
            assert!(budget.remaining("alpha", "alice", false));
        }
        assert!(!budget.remaining("alpha", "alice", false));
        for _ in CALLER_WORK..PEER_WORK {
            assert!(budget.remaining("alpha", "bob", false));
        }
        assert!(!budget.remaining("alpha", "carol", false));
        assert!(budget.remaining("beta", "alice", false));
        for account in ["alice", "bob", "carol", "dave"] {
            for _ in 0..CALLER_REFUSALS {
                assert!(budget.remaining("alpha", account, true));
            }
            assert!(!budget.remaining("alpha", account, true));
        }
        assert!(!budget.remaining("alpha", "eve", true));
        assert!(budget.first_work_limit("alpha"));
        assert!(!budget.first_work_limit("alpha"));
        budget.since -= Duration::from_secs(1);
        assert!(budget.remaining("alpha", "alice", false));
        assert!(budget.remaining("alpha", "alice", true));
    }

    #[test]
    fn caller_handles_share_the_history_budget() {
        let registry = HistoryRegistry::with_handle_cap(Default::default(), Default::default(), 1);
        assert_eq!(registry.caller_handle("agent", "alpha", "first"), "agent-1");
        assert_eq!(registry.caller_handle("agent", "alpha", "first"), "agent-1");
        assert_eq!(
            registry.caller_handle("session", "alpha", "second"),
            "session-overflow"
        );
        assert!(registry.identity_map().is_empty());
    }

    #[test]
    fn caller_key_caps_are_isolated_by_peer() {
        let mut budgets = Budgets::default();
        for i in 0..MAX_CALLERS_PER_PEER * 2 {
            assert_eq!(
                budgets.remaining("alpha", &format!("caller-{i}"), false),
                i < MAX_CALLERS_PER_PEER
            );
        }
        assert_eq!(budgets.peer["alpha"].callers.len(), MAX_CALLERS_PER_PEER);
        assert!(budgets.remaining("alpha", "caller-0", false));
        assert!(budgets.remaining("beta", "new-caller", false));
        assert_eq!(budgets.peer["beta"].callers.len(), 1);
    }

    #[test]
    fn discovery_requires_the_same_remote_allow_as_list() {
        let denied = gate(json!({}));
        let directory =
            std::env::temp_dir().join(format!("noded-discovery-{:032x}", rand::random::<u128>()));
        let store = allows::Store::open(&directory, &[], |_| None).unwrap();
        let grant: allows::Grant = serde_json::from_value(json!({
            "node":"alpha", "account":"operator", "agent":"require", "transport":"ws-d2",
            "service":"noded", "commands":["HELP", "app.describe", "noded.list"]
        }))
        .unwrap();
        assert!(grant.valid());
        store.grant(grant, "operator".into()).unwrap();
        let allowed = Gate::new(store, Options::default());
        std::fs::remove_dir_all(directory).unwrap();
        for command in ["HELP", "app.describe", "noded.list"] {
            assert!(!never_grant(command) && !EXEMPT.contains(&command));
            let request = BusMessage::new()
                .with_header("type", "request")
                .with_header("command", command);
            let decide = |gate: &Gate| {
                gate.evaluate(
                    AdmissionMode::Enforce,
                    "alpha",
                    MeshTransport::WsD2,
                    Some(&assertion()),
                    "noded",
                    None,
                    None,
                    &request,
                )
            };
            let decision = decide(&denied);
            assert_eq!(decision.kind, RemoteKind::Intent);
            let reply = super::super::remote_refusal("request", &decision.refusal.unwrap());
            assert_eq!(reply.get("rc"), Some("10"));
            assert_eq!(reply.get("error"), Some("remote_not_allowed"));
            let body: Value = serde_json::from_str(&reply.body).unwrap();
            assert_eq!(body["error"], "remote_not_allowed");
            assert_eq!(decide(&allowed).decision, RemoteDecision::Allowed);
        }
    }

    #[test]
    fn every_broker_control_verb_has_an_explicit_grant_class() {
        for row in crate::noded::control::VERBS {
            let verb = row.name;
            assert_ne!(
                never_grant(verb),
                READ_ONLY_BROKER_VERBS.contains(&verb),
                "{verb}"
            );
            // Some queries are local-only even with an explicit allow.
            let local_read = matches!(
                verb,
                "noded.session.hello"
                    | "noded.session.list"
                    | "noded.session.self"
                    | "noded.session.grant.fetch"
                    | "noded.allow.list"
                    | "noded.actions"
                    | "noded.commands.owner"
                    | "noded.history.identities"
                    | "noded.remote.status"
            );
            assert_eq!(
                row.read_only,
                local_read || READ_ONLY_BROKER_VERBS.contains(&verb),
                "{verb}"
            );
        }
        for &verb in READ_ONLY_BROKER_VERBS.iter().chain(BROKER_MUTATIONS) {
            assert!(commands::BROKER_CONTROL_VERBS.contains(&verb), "{verb}");
        }
    }
}
