// SPDX-License-Identifier: MIT OR Apache-2.0
//! Phase 2c delivery decisions. The caller holds the delivery fence through
//! evaluation and final enqueue.

use super::{allows, commands, history_projection::HistoryRegistry};
use bus::BusMessage;
use bus::native_session::{
    AgentMarker, INVALID_ACCOUNT, MeshTransport, OriginAssertion, PeerContext, RemoteDecision,
    RemoteKind, RemoteVerdict, TransportIdentity,
};
use config::node::AdmissionMode;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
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

pub(super) fn standing_command(command: &str) -> bool {
    !command.starts_with("noded.")
        && !command.ends_with(".history")
        && !commands::execute(command)
        && (!sensitive(command) || command.starts_with("settings.mirror."))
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

#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Options {
    pub allow: Vec<allows::Grant>,
    never_free: HashSet<String>,
    peers: HashMap<String, PeerAccess>,
}

impl Options {
    pub fn load(config: &config::node::NodedConfig) -> anyhow::Result<Self> {
        let options: Self = config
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
        Ok(options)
    }
}

pub(super) struct Gate {
    pub store: allows::Store,
    options: Options,
    budgets: Mutex<Budgets>,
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
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn evaluate(
        &self,
        mode: AdmissionMode,
        node: &str,
        transport: MeshTransport,
        assertion: Option<&OriginAssertion>,
        service: &str,
        permission: Option<commands::Permission>,
        message: &BusMessage,
    ) -> Decision {
        let command = message.command_name().unwrap_or_default();
        let kind = if message.message_type() == Some("event")
            || (sensitive(command) && permission.is_some_and(|p| p.kind == RemoteKind::Query))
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
        let allow = if !disabled
            && allowed_work
            && kind != RemoteKind::Query
            && (!selector || selected.is_some())
        {
            assertion.and_then(|assertion| {
                self.store
                    .matching(assertion, service, command, selected, transport)
            })
        } else {
            None
        };
        let decision = if kind == RemoteKind::Query && allowed_work && !disabled {
            RemoteDecision::Free
        } else if allow.is_some() {
            RemoteDecision::Allowed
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
                let body = serde_json::to_string(&grant.to_string()).expect("string serialises");
                let source = format!("send noded noded.allow.grant body={body}\nprint($reply)");
                refusal["hint"] = json!({
                    "command": format!("mix -c '{}'", source.replace('\'', "'\"'\"'")),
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
    fn every_broker_control_verb_has_an_explicit_grant_class() {
        for &verb in commands::BROKER_CONTROL_VERBS {
            assert_ne!(
                never_grant(verb),
                READ_ONLY_BROKER_VERBS.contains(&verb),
                "{verb}"
            );
        }
        for &verb in READ_ONLY_BROKER_VERBS.iter().chain(BROKER_MUTATIONS) {
            assert!(commands::BROKER_CONTROL_VERBS.contains(&verb), "{verb}");
        }
    }
}
