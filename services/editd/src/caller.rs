// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Verified Bus identity, buffer holders and edit origin derivation.

use ::bus::native_client::IncomingCommand;
use ::bus::{SupervisedDelivery, native_session::Caller as BusCaller};
use edit::error::{ErrorCode, reason};
use edit::origin::{Origin, OriginKind, Via};
use edit::wire::Refusal;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CallerKey {
    Local(String),
    Mesh {
        service: Option<String>,
        peer: String,
        account: String,
    },
    Anon,
}

impl std::fmt::Display for CallerKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallerKey::Local(from) => write!(f, "local:{from}"),
            CallerKey::Mesh {
                service,
                peer,
                account,
            } => {
                write!(f, "mesh:{account}@{peer}")?;
                if let Some(service) = service {
                    write!(f, "/{service}")?;
                }
                Ok(())
            }
            CallerKey::Anon => f.write_str("anon"),
        }
    }
}

pub enum Identity {
    Local {
        service: Option<String>,
    },
    Remote {
        node: String,
        account: String,
        service: Option<String>,
    },
    Unverified,
}

impl Identity {
    pub fn from_bus(caller: BusCaller<'_>, registered_name: &str) -> Self {
        match caller {
            // The verified broker canonicalises the registered name. Keep it
            // for existing local holder keys and human edit lanes.
            BusCaller::Local(_) => Self::Local {
                service: (!registered_name.is_empty()).then(|| registered_name.to_owned()),
            },
            BusCaller::Remote(remote) if remote.account.name_resolved => Self::Remote {
                node: remote.node.clone(),
                account: remote.account.name.clone(),
                service: remote.service.clone(),
            },
            _ => Self::Unverified,
        }
    }

    pub fn require_verified(&self) -> Result<(), Refusal> {
        if matches!(self, Self::Unverified) {
            return Err(crate::refusal::refusal(
                ErrorCode::InvalidArgument,
                Some(reason::UNSTAMPED),
                "this edit command requires a verified local caller or a resolved remote account",
            ));
        }
        Ok(())
    }
}

pub struct Request {
    pub command: IncomingCommand,
    pub identity: Identity,
}

impl From<SupervisedDelivery> for Request {
    fn from(delivery: SupervisedDelivery) -> Self {
        let identity = Identity::from_bus(delivery.caller(), &delivery.command().from);
        Self {
            command: delivery.into_command(),
            identity,
        }
    }
}

/// The resolved caller of one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub key: CallerKey,
    pub origin: Origin,
    pub origin_downgraded: bool,
    pub via: Via,
}

/// Preserve refusal precedence by validating the origin claim before identity.
pub fn resolve(identity: &Identity, claim: Option<&str>) -> Result<Caller, Refusal> {
    let claimed = match claim {
        Some(text) => Some(
            text.parse::<Origin>()
                .map_err(|e| crate::refusal::from_core(e, None))?,
        ),
        None => None,
    };
    identity.require_verified()?;
    let (key, via) = match identity {
        Identity::Local { service } => (
            service.clone().map_or(CallerKey::Anon, CallerKey::Local),
            Via {
                from: service.clone(),
                broker_origin: "local".into(),
                broker_peer: None,
                broker_service: None,
            },
        ),
        Identity::Remote {
            node,
            account,
            service,
        } => (
            CallerKey::Mesh {
                service: service.clone(),
                peer: node.clone(),
                account: account.clone(),
            },
            Via {
                from: None,
                broker_origin: "mesh".into(),
                broker_peer: Some(node.clone()),
                broker_service: service.clone(),
            },
        ),
        Identity::Unverified => unreachable!("identity already checked"),
    };
    let local_registered = matches!(key, CallerKey::Local(_));
    let (origin, origin_downgraded) = match claimed {
        Some(origin) => downgrade(origin, local_registered),
        None => (Origin::new(OriginKind::Agent, derived_label(&key)), false),
    };
    Ok(Caller {
        key,
        origin,
        origin_downgraded,
        via,
    })
}

/// Rule 4: `human:` only for a local registered caller, `tool:` never.
pub fn downgrade(origin: Origin, local_registered: bool) -> (Origin, bool) {
    match origin.kind {
        OriginKind::Agent => (origin, false),
        OriginKind::Human if local_registered => (origin, false),
        OriginKind::Human | OriginKind::Tool => {
            (Origin::new(OriginKind::Agent, origin.label), true)
        }
    }
}

/// Rule 3's derived label: `<from>` / `<service>@<peer>` / `anon`, mapped
/// into the label grammar (never a `:`), truncated with a blake3 suffix
/// past 64 chars so it always parses.
pub fn derived_label(key: &CallerKey) -> String {
    let raw = match key {
        CallerKey::Local(from) => from.clone(),
        CallerKey::Mesh { .. } => key.to_string().trim_start_matches("mesh:").to_owned(),
        CallerKey::Anon => "anon".to_string(),
    };
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '/' | '+' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = if clean.is_empty() {
        "anon".to_string()
    } else {
        clean
    };
    let hash = blake3::hash(clean.as_bytes()).to_hex();
    Origin::truncate_label(&clean, &hash.as_str()[..8])
}

/// The key as listed in `holders`: [`CallerKey`]'s text; past
/// `HOLDER_KEY_MAX` bytes, or holding a character JSON must escape, a
/// sanitized prefix + `+` + 8 hex of blake3(full key). Its ENCODED size is
/// bounded (the list/props budgets) and it is deterministic, so a caller's
/// close still matches its own open.
pub fn holder_key(key: &CallerKey) -> String {
    let full = key.to_string();
    let max = crate::limits::HOLDER_KEY_MAX;
    let escapes = |c: char| c.is_control() || matches!(c, '"' | '\\');
    if full.len() <= max && !full.chars().any(escapes) {
        return full;
    }
    let mut prefix = String::new();
    for c in full.chars().map(|c| if escapes(c) { '_' } else { c }) {
        if prefix.len() + c.len_utf8() > max - 9 {
            break;
        }
        prefix.push(c);
    }
    let hash = blake3::hash(full.as_bytes()).to_hex();
    format!("{prefix}+{}", &hash.as_str()[..8])
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::bus::native_session::{
        AgentMarker, AssertedAccount, DeliveryAssurance, DeliveryIdentity, DeliveryLink, HexBytes,
        MeshTransport,
    };

    #[test]
    fn identity_from_bus_uses_remote_account_and_node() {
        let mut remote = DeliveryIdentity {
            version: 2,
            assurance: DeliveryAssurance::PeerAdmitted,
            node: "alpha".into(),
            link: DeliveryLink {
                transport: MeshTransport::WsD2,
                epoch: 1,
                key_fp: HexBytes([0; 32]),
            },
            account: AssertedAccount {
                name: "operator".into(),
                uid: 1000,
                name_resolved: true,
            },
            service: Some("ced".into()),
            session: None,
            agent: AgentMarker::Agent,
            kind: None,
            allow: None,
            connection_id: HexBytes([0; 16]),
            broker_epoch: HexBytes([0; 16]),
        };
        let identity = Identity::from_bus(BusCaller::Remote(&remote), "ignored");
        let caller = resolve(&identity, None).unwrap();
        assert_eq!(caller.key.to_string(), "mesh:operator@alpha/ced");
        assert_eq!(caller.origin.to_string(), "agent:operator@alpha/ced");
        assert_eq!(caller.via.broker_peer.as_deref(), Some("alpha"));
        remote.account.name = "reviewer".into();
        let other = resolve(&Identity::from_bus(BusCaller::Remote(&remote), ""), None).unwrap();
        assert_ne!(holder_key(&caller.key), holder_key(&other.key));
        remote.account.name_resolved = false;
        let unknown = Identity::from_bus(BusCaller::Remote(&remote), "ignored");
        assert_eq!(
            resolve(&unknown, None).unwrap_err().reason.as_deref(),
            Some("unstamped")
        );
    }

    #[test]
    fn bad_claim_precedes_missing_identity() {
        let err = resolve(&Identity::Unverified, Some("agent:has space")).unwrap_err();
        assert_eq!(err.error_code, ErrorCode::InvalidArgument);
        assert_eq!(err.reason.as_deref(), Some("bad_origin"));
    }

    #[test]
    fn long_derived_label_truncates_and_parses() {
        let long = "s".repeat(50);
        let key = CallerKey::Mesh {
            service: Some(long.clone()),
            account: "operator".into(),
            peer: "p".repeat(40),
        };
        let label = derived_label(&key);
        assert_eq!(label.len(), 64);
        assert_eq!(&label[55..56], "+");
        assert!(
            label[56..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        let origin: Origin = format!("agent:{label}").parse().unwrap();
        assert_eq!(origin.label, label);
        // Stable, and distinct for a different full label.
        assert_eq!(label, derived_label(&key));
        let other = CallerKey::Mesh {
            service: Some(long),
            account: "operator".into(),
            peer: "q".repeat(40),
        };
        assert_ne!(label, derived_label(&other));
    }

    #[test]
    fn holder_keys_are_bounded_stable_and_distinct() {
        assert_eq!(holder_key(&CallerKey::Local("ced".into())), "local:ced");
        assert_eq!(holder_key(&CallerKey::Anon), "anon");
        let long = CallerKey::Mesh {
            service: Some("s".repeat(4_000)),
            account: "operator".into(),
            peer: "beta".into(),
        };
        let key = holder_key(&long);
        assert!(key.len() <= crate::limits::HOLDER_KEY_MAX, "{}", key.len());
        assert_eq!(key, holder_key(&long), "stable");
        let other = CallerKey::Mesh {
            service: Some("s".repeat(4_000)),
            account: "operator".into(),
            peer: "gamma".into(),
        };
        assert_ne!(key, holder_key(&other), "distinct");
        // Characters JSON must escape are rewritten, so the encoded size is bounded too.
        let odd = holder_key(&CallerKey::Local("a\"b\\c\u{1}".into()));
        assert_eq!(crate::events::encoded_len(&odd), odd.len() + 2, "{odd}");
    }

    #[test]
    fn derived_labels_stay_in_the_grammar() {
        let label = derived_label(&CallerKey::Local("weird name:x".into()));
        assert!(Origin::is_valid_label(&label), "{label}");
        assert!(!label.contains(':'));
    }
}
