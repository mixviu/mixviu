// SPDX-License-Identifier: MIT OR Apache-2.0
//! Phase 2c lab. The link assertion and the delivery principal are separate.
use bus::BusMessage;
use bus::native_session::{BrokerPrincipal, PeerContext, PeerIdentity, TransportIdentity};
use config::node::AdmissionMode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(super) const ASSERTION: &str = "broker_account";
pub(super) const VERDICT: &str = "broker_remote_verdict";

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Query,
    Private,
    #[default]
    Intent,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Descriptor {
    pub name: String,
    pub kind: Kind,
    pub selector: Option<Selector>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Selector {
    Id,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Account {
    name: String,
    uid: u32,
}

impl Account {
    pub fn resolve(uid: u32) -> Option<Self> {
        let mut size = 16_384;
        loop {
            let mut buffer = vec![0u8; size];
            let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
            let mut found = std::ptr::null_mut();
            // NSS reads the kernel UID captured for this connection.
            let rc = unsafe {
                libc::getpwuid_r(
                    uid,
                    entry.as_mut_ptr(),
                    buffer.as_mut_ptr().cast(),
                    size,
                    &mut found,
                )
            };
            if rc == libc::ERANGE && size < 1024 * 1024 {
                size *= 2;
                continue;
            }
            if rc != 0 || found.is_null() {
                return None;
            }
            let name = unsafe { std::ffi::CStr::from_ptr((*found).pw_name) }
                .to_str()
                .ok()?;
            return valid_account(name).then(|| Self {
                name: name.into(),
                uid,
            });
        }
    }
}

fn valid_account(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Assertion {
    account: Account,
    session: Option<Session>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Session {
    id: bus::native_session::HexBytes<16>,
    role: bus::native_session::Role,
}

impl Assertion {
    pub fn from_local(account: &Account, principal: Option<&BrokerPrincipal>) -> Self {
        Self {
            account: account.clone(),
            session: principal.and_then(|p| p.session.as_ref()).map(|s| Session {
                id: s.instance_id,
                role: s.role,
            }),
        }
    }

    pub fn take(msg: &mut BusMessage) -> Option<Self> {
        let encoded = msg.headers.remove(ASSERTION);
        msg.headers
            .retain(|header, _| !header.eq_ignore_ascii_case(ASSERTION));
        encoded
            .filter(|value| value.len() < 512)
            .and_then(|value| serde_json::from_str::<Self>(&value).ok())
            .filter(|claim| valid_account(&claim.account.name))
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum AgentScope {
    #[default]
    Deny,
    Allow,
    Require,
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Transport {
    Tls,
    WsD2,
}

fn tls() -> Transport {
    Transport::Tls
}

fn eight_hours() -> u64 {
    8 * 60 * 60
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    node: String,
    account: String,
    #[serde(default)]
    agent: AgentScope,
    service: String,
    commands: Vec<String>,
    ids: Option<Vec<String>>,
    #[serde(default = "tls")]
    transport: Transport,
    #[serde(default = "eight_hours")]
    seconds: u64,
    #[serde(default)]
    note: String,
}

#[derive(Serialize)]
struct Entry {
    id: String,
    #[serde(flatten)]
    grant: Grant,
    #[serde(skip)]
    expires: Instant,
    expires_utc: String,
    granted_at: String,
    granted_by: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revoke {
    id: String,
}

pub(super) struct Policy {
    pub mode: AdmissionMode,
    allows: Mutex<BTreeMap<String, Entry>>,
    handles: Mutex<BTreeMap<String, String>>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            mode: AdmissionMode::Off,
            allows: Mutex::default(),
            handles: Mutex::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Decision {
    Free,
    Allowed,
    Refused,
    WouldRefuse,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Verdict {
    pub kind: Kind,
    pub decision: Decision,
    pub allow: Option<String>,
}

pub(super) struct Delivery {
    pub verdict: Verdict,
    pub caller: Value,
    pub principal: Option<String>,
    pub refusal: Option<Value>,
}

impl Policy {
    pub fn configured(
        config: &config::node::NodedConfig,
        admission: AdmissionMode,
        frame: AdmissionMode,
    ) -> anyhow::Result<Self> {
        let mode = match config.extra.get("remote_policy") {
            None => AdmissionMode::Observe,
            Some(value) => match value.as_str() {
                Some("off") => AdmissionMode::Off,
                Some("observe") => AdmissionMode::Observe,
                Some("enforce") => AdmissionMode::Enforce,
                _ => anyhow::bail!("noded.remote_policy must be off, observe or enforce"),
            },
        };
        anyhow::ensure!(
            mode != AdmissionMode::Enforce
                || (admission == AdmissionMode::Enforce && frame == AdmissionMode::Enforce),
            "remote_policy enforce requires admission and frame_policy enforce"
        );
        Ok(Self {
            mode,
            ..Self::default()
        })
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Entry>> {
        let mut entries = self.allows.lock().unwrap();
        let now = Instant::now();
        entries.retain(|_, entry| {
            let live = entry.expires > now;
            if !live {
                tracing::info!(allow = %entry.id, "remote allow expired");
            }
            live
        });
        entries
    }

    pub fn operator(
        &self,
        command: &str,
        body: &str,
        connection: &PeerContext,
    ) -> Result<Value, &'static str> {
        let PeerIdentity::UnixPeer { uid, .. } = connection.identity else {
            return Err("local_only");
        };
        if uid != 0 && uid != unsafe { libc::geteuid() } {
            return Err("local_only");
        }
        let mut entries = self.entries();
        match command {
            "noded.allow.grant" => {
                let grant: Grant = serde_json::from_str(body).map_err(|_| "invalid_grant")?;
                if !super::valid_service_name(&grant.node)
                    || !(grant.account == "*" || valid_account(&grant.account))
                    || !super::valid_service_name(&grant.service)
                    || grant.service == "noded"
                    || super::is_reserved_service_name(&grant.service)
                    || grant.commands.is_empty()
                    || grant.commands.iter().enumerate().any(|(i, name)| {
                        bus::validate_manifest_name(name, i).is_err()
                            || name.starts_with("noded.allow.")
                    })
                    || !(1..=30 * 24 * 60 * 60).contains(&grant.seconds)
                    || grant
                        .ids
                        .as_ref()
                        .is_some_and(|ids| ids.is_empty() || ids.iter().any(String::is_empty))
                {
                    return Err("invalid_grant");
                }
                let now = datetime::Utc::now();
                let entry = Entry {
                    id: format!("{:032x}", rand::random::<u128>()),
                    expires: Instant::now() + Duration::from_secs(grant.seconds),
                    expires_utc: (now + datetime::Duration::seconds(grant.seconds as i64))
                        .to_rfc3339(),
                    granted_at: now.to_rfc3339(),
                    granted_by: Account::resolve(uid)
                        .map_or_else(|| "invalid-account".into(), |account| account.name),
                    grant,
                };
                let response = json!(&entry);
                entries.insert(entry.id.clone(), entry);
                Ok(response)
            }
            "noded.allow.revoke" => {
                let request: Revoke = serde_json::from_str(body).map_err(|_| "invalid_revoke")?;
                let entry = entries.remove(&request.id).ok_or("unknown_allow")?;
                Ok(json!({"id": entry.id}))
            }
            "noded.allow.list" => Ok(json!(entries.values().collect::<Vec<_>>())),
            _ => Err("unknown_command"),
        }
    }

    pub fn history(
        &self,
        node: &str,
        assertion: Option<&Assertion>,
        service: Option<&str>,
        assurance: Option<&str>,
        verdict: &Verdict,
    ) -> Value {
        let mut handles = self.handles.lock().unwrap();
        let mut handle = |kind: &str, id: &str| {
            let key = format!("{node}/{kind}/{id}");
            let next = handles.len() + 1;
            handles
                .entry(key)
                .or_insert_with(|| format!("{kind}-{next}"))
                .clone()
        };
        json!({
            "assurance": assurance,
            "node": node,
            "account": assertion.map_or_else(|| "invalid-account".into(), |a| format!("{}@{node}", a.account.name)),
            "agent": agent_id(service).map(|id| handle("agent", id)),
            "session": assertion.and_then(|a| a.session.as_ref()).map(|s| handle("session", &format!("{:?}", s.id))),
            "kind": verdict.kind,
            "decision": verdict.decision,
            "allow": verdict.allow,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn evaluate(
        &self,
        context: &PeerContext,
        assertion: Option<&Assertion>,
        service: &str,
        from: Option<&str>,
        descriptor: Option<&Descriptor>,
        msg: &BusMessage,
        broker_epoch: bus::native_session::HexBytes<16>,
        connection_id: &str,
        observing: bool,
    ) -> Option<Delivery> {
        if self.mode == AdmissionMode::Off {
            return None;
        }
        let PeerIdentity::MeshAdmitted {
            node,
            fingerprint,
            epoch,
            ..
        } = &context.identity
        else {
            return None;
        };
        let command = msg.command_name().unwrap_or("");
        let execute = command.rsplit('.').next() == Some("execute");
        let selector =
            execute && descriptor.is_some_and(|desc| desc.selector == Some(Selector::Id));
        let kind = if execute || command.starts_with("noded.") || command.ends_with(".history") {
            Kind::Intent
        } else {
            descriptor.map_or(Kind::Intent, |desc| desc.kind)
        };
        let transport = if matches!(context.transport, Some(TransportIdentity::MeshTls { .. })) {
            Transport::Tls
        } else {
            Transport::WsD2
        };
        let from = from.filter(|name| {
            super::valid_service_name(name) && !super::is_reserved_infrastructure_name(name)
        });
        let agent = agent_id(from);
        let body = selector
            .then(|| serde_json::from_str::<Value>(&msg.body).ok())
            .flatten();
        let selected = body
            .as_ref()
            .and_then(|value| value.get("id"))
            .and_then(Value::as_str);
        let allow = if self.mode == AdmissionMode::Enforce
            && kind != Kind::Query
            && (!selector || selected.is_some())
        {
            assertion.and_then(|claim| {
                self.entries()
                    .values()
                    .find(|entry| {
                        let grant = &entry.grant;
                        grant.node == *node
                            && (grant.account == "*" || grant.account == claim.account.name)
                            && match grant.agent {
                                AgentScope::Deny => agent.is_none(),
                                AgentScope::Allow => true,
                                AgentScope::Require => agent.is_some(),
                            }
                            && grant.service == service
                            && grant.commands.iter().any(|name| name == command)
                            && grant.ids.as_ref().is_none_or(|ids| {
                                selected.is_some_and(|id| ids.iter().any(|i| i == id))
                            })
                            && grant.transport == transport
                    })
                    .map(|entry| entry.id.clone())
            })
        } else {
            None
        };
        let decision = if kind == Kind::Query && assertion.is_some() {
            Decision::Free
        } else if allow.is_some() {
            Decision::Allowed
        } else if self.mode == AdmissionMode::Observe {
            Decision::WouldRefuse
        } else {
            Decision::Refused
        };
        let verdict = Verdict {
            kind,
            decision,
            allow,
        };
        let principal = assertion.filter(|_| self.mode == AdmissionMode::Enforce && matches!(decision, Decision::Allowed | Decision::Free)).map(|claim| json!({
            "version": 2, "assurance": "peer-admitted", "node": node,
            "link": {"transport": transport, "epoch": epoch, "key_fp": fingerprint},
            "account": claim.account, "service": from, "session": claim.session,
            "agent": agent.map(|id| json!({"id": id, "issuer": null, "bound": false})),
            "kind": kind, "allow": verdict.allow, "connection_id": connection_id, "broker_epoch": broker_epoch,
        }).to_string());
        let refusal = (decision == Decision::Refused).then(|| {
            let grant = json!({
                "node": node, "account": assertion.map(|claim| claim.account.name.as_str()).unwrap_or("*"),
                "agent": if agent.is_some() {"allow"} else {"deny"},
                "service": service, "commands": [command], "transport": transport, "seconds": 60,
                "ids": selected.map(|id| vec![id]),
            });
            json!({"error":"remote_not_allowed", "kind":kind, "hint":{
                "command":format!("mix services/noded/lab/bus-2c/operator.mix grant '{}'", grant.to_string().replace('\'', "'\"'\"'")),
                "reason":"Grant this account permission on the receiving broker",
            }})
        });
        let caller = observing
            .then(|| {
                self.history(
                    node,
                    assertion,
                    from,
                    principal.as_ref().map(|_| "peer-admitted"),
                    &verdict,
                )
            })
            .unwrap_or(Value::Null);
        Some(Delivery {
            verdict,
            caller,
            principal,
            refusal,
        })
    }
}

fn agent_id(service: Option<&str>) -> Option<&str> {
    let suffix = service?.strip_prefix("mcp-s-")?;
    Some(suffix.rsplit_once('-').map_or(suffix, |(id, _)| id))
}
