// SPDX-License-Identifier: MIT OR Apache-2.0
//! Metadata asserted between admitted brokers and delivered on a verified
//! broker connection. Local Unix authority lives in `BrokerPrincipal`.

use super::{
    BrokerPrincipal, HexBytes, MAX_PRINCIPAL_BYTES, PRINCIPAL_HEADER, Role, WireError,
    present_nullable, validate_json,
};
use crate::BusMessage;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub const ORIGIN_ASSERTION_HEADER: &str = "broker_account";
pub const REMOTE_VERDICT_HEADER: &str = "broker_remote_verdict";
pub const PRINCIPAL_VERSIONS_HEADER: &str = "principal_versions";
pub const DELIVERY_IDENTITY_EXTENSION: &str = "delivery-identity";
pub const DELIVERY_IDENTITY_ADVERTISEMENT: &str = "delivery_identity";
pub const DELIVERY_IDENTITY_VERSION: u8 = 2;
/// Registration provenance key. This is an unbound local declaration.
pub const DECLARED_AGENT: &str = "agent";
const MAX_ASSERTION_BYTES: usize = 1024;
const MAX_VERDICT_BYTES: usize = 1024;

/// The caller on a verified delivery. Remote metadata stays separate from
/// the kernel-backed principal of a local caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller<'a> {
    Local(&'a BrokerPrincipal),
    Remote(&'a DeliveryIdentity),
    Anonymous,
}

impl<'a> Caller<'a> {
    pub fn local(self) -> Option<&'a BrokerPrincipal> {
        match self {
            Self::Local(principal) => Some(principal),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) enum CallerContext {
    #[default]
    Anonymous,
    Local(BrokerPrincipal),
    Remote(DeliveryIdentity),
}

impl CallerContext {
    pub(crate) fn caller(&self) -> Caller<'_> {
        match self {
            Self::Local(principal) => Caller::Local(principal),
            Self::Remote(identity) => Caller::Remote(identity),
            Self::Anonymous => Caller::Anonymous,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeliveryAssurance {
    PeerAdmitted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MeshTransport {
    WsD2,
    Tls,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryLink {
    pub transport: MeshTransport,
    pub epoch: u64,
    pub key_fp: HexBytes<32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AssertedAccount {
    pub name: String,
    pub uid: u32,
    pub name_resolved: bool,
}

pub const INVALID_ACCOUNT: &str = "invalid-account";

pub fn valid_account_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

impl AssertedAccount {
    fn valid(&self) -> bool {
        if self.name_resolved {
            self.name != INVALID_ACCOUNT && valid_account_name(&self.name)
        } else {
            self.name == INVALID_ACCOUNT
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AssertedSession {
    pub id: HexBytes<16>,
    pub role: Role,
}

/// Until agent sessions are broker-bound, Unix credentials alone cannot
/// distinguish an agent from another process under the same account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentMarker {
    Unclassified,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OriginAssertion {
    pub origin_node: String,
    pub broker_epoch: HexBytes<16>,
    pub account: AssertedAccount,
    #[serde(deserialize_with = "present_nullable")]
    pub session: Option<AssertedSession>,
    pub agent: AgentMarker,
}

impl OriginAssertion {
    pub fn encode(&self) -> Result<String, WireError> {
        self.validate(&self.origin_node)?;
        encode(self, MAX_ASSERTION_BYTES)
    }

    /// Always consumes every spelling. The peer must come from admission.
    pub fn take(
        message: &mut BusMessage,
        wire: &str,
        peer: &str,
    ) -> Result<Option<Self>, WireError> {
        let value = take_header(message, ORIGIN_ASSERTION_HEADER, true)?;
        let Some(value) = value else { return Ok(None) };
        if repeated_header(wire, ORIGIN_ASSERTION_HEADER) {
            return Err(WireError("repeated origin assertion"));
        }
        let assertion: Self = decode(&value, MAX_ASSERTION_BYTES)?;
        assertion.validate(peer)?;
        Ok(Some(assertion))
    }

    fn validate(&self, peer: &str) -> Result<(), WireError> {
        validate_peer(&self.origin_node, peer)?;
        if !self.account.valid() {
            return Err(WireError("invalid asserted account"));
        }
        Ok(())
    }
}

/// V2 carries peer metadata only, with a distinct shape from the local
/// principal. Read it only after authenticating the delivering broker.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryIdentity {
    pub version: u8,
    pub assurance: DeliveryAssurance,
    pub node: String,
    pub link: DeliveryLink,
    pub account: AssertedAccount,
    #[serde(deserialize_with = "present_nullable")]
    pub service: Option<String>,
    #[serde(deserialize_with = "present_nullable")]
    pub session: Option<AssertedSession>,
    pub agent: AgentMarker,
    #[serde(deserialize_with = "present_nullable")]
    pub kind: Option<RemoteKind>,
    #[serde(deserialize_with = "present_nullable")]
    pub allow: Option<String>,
    pub connection_id: HexBytes<16>,
    pub broker_epoch: HexBytes<16>,
}

impl DeliveryIdentity {
    pub fn read(message: &BusMessage) -> Result<Option<Self>, WireError> {
        let mut fields = message
            .headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(PRINCIPAL_HEADER));
        let Some((key, value)) = fields.next() else {
            return Ok(None);
        };
        if key != PRINCIPAL_HEADER || fields.next().is_some() {
            return Err(WireError("invalid delivery identity header"));
        }
        let identity: Self = decode(value, MAX_PRINCIPAL_BYTES)?;
        identity.validate(message.get("broker_peer").unwrap_or_default())?;
        Ok(Some(identity))
    }

    pub fn encode(&self, peer: &str) -> Result<String, WireError> {
        self.validate(peer)?;
        encode(self, MAX_PRINCIPAL_BYTES)
    }

    fn validate(&self, peer: &str) -> Result<(), WireError> {
        validate_peer(&self.node, peer)?;
        if self.version != DELIVERY_IDENTITY_VERSION
            || self.link.epoch == 0
            || !self.account.valid()
            || self.service.as_deref().is_some_and(|s| !valid_service(s))
            || self
                .allow
                .as_deref()
                .is_some_and(|id| self.kind.is_none() || !valid_account_name(id))
        {
            return Err(WireError("invalid delivery identity"));
        }
        Ok(())
    }
}

fn valid_service(name: &str) -> bool {
    (2..=31).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn validate_peer(node: &str, peer: &str) -> Result<(), WireError> {
    if node != peer || !crate::wire::is_valid_label(node) {
        return Err(WireError("identity node does not match broker peer"));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteKind {
    Query,
    Private,
    Intent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteDecision {
    Free,
    Allowed,
    Trusted,
    Refused,
    WouldRefuse,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteVerdict {
    pub correlation_id: String,
    pub kind: RemoteKind,
    pub decision: RemoteDecision,
    #[serde(deserialize_with = "present_nullable")]
    pub allow: Option<String>,
}

impl RemoteVerdict {
    pub fn encode(&self) -> Result<String, WireError> {
        self.validate(&self.correlation_id)?;
        encode(self, MAX_VERDICT_BYTES)
    }

    pub fn take(
        message: &mut BusMessage,
        wire: &str,
        expected_id: &str,
    ) -> Result<Option<Self>, WireError> {
        let value = take_header(message, REMOTE_VERDICT_HEADER, false)?;
        let Some(value) = value else { return Ok(None) };
        if repeated_header(wire, REMOTE_VERDICT_HEADER) {
            return Err(WireError("repeated remote verdict"));
        }
        let verdict: Self = decode(&value, MAX_VERDICT_BYTES)?;
        verdict.validate(expected_id)?;
        Ok(Some(verdict))
    }

    fn validate(&self, expected_id: &str) -> Result<(), WireError> {
        if self.correlation_id.is_empty()
            || self.correlation_id.len() > 192
            || self.correlation_id != expected_id
            || !self.correlation_id.bytes().all(|b| b.is_ascii_graphic())
            || (self.decision == RemoteDecision::Allowed) != self.allow.is_some()
            || self
                .allow
                .as_deref()
                .is_some_and(|id| !valid_account_name(id))
        {
            return Err(WireError("invalid remote verdict"));
        }
        Ok(())
    }
}

/// Remove all three broker-owned identity headers from an untrusted frame.
pub fn strip_identity_headers(message: &mut BusMessage) {
    strip_mesh_egress_identity_headers(message, false);
}

/// Only the canonical, broker-stamped assertion may leave on an advertised link.
pub fn strip_mesh_egress_identity_headers(message: &mut BusMessage, advertised: bool) {
    message.headers.retain(|key, _| {
        (advertised && key == ORIGIN_ASSERTION_HEADER)
            || ![
                PRINCIPAL_HEADER,
                ORIGIN_ASSERTION_HEADER,
                REMOTE_VERDICT_HEADER,
            ]
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
    });
}

/// The compatibility parser keeps only the last exact spelling in its map.
fn repeated_header(wire: &str, name: &str) -> bool {
    wire.strip_prefix("---\n").is_some_and(|rest| {
        rest.lines()
            .take_while(|line| *line != "---")
            .filter_map(|line| line.split_once(": "))
            .filter(|(key, _)| key.trim().eq_ignore_ascii_case(name))
            .nth(1)
            .is_some()
    })
}

fn take_header(
    message: &mut BusMessage,
    header: &str,
    canonical: bool,
) -> Result<Option<String>, WireError> {
    let mut value = None;
    let mut invalid = false;
    message.headers.retain(|key, encoded| {
        if key.eq_ignore_ascii_case(header) {
            invalid |= value.is_some() || (canonical && key != header);
            value = Some(std::mem::take(encoded));
            false
        } else {
            true
        }
    });
    if invalid {
        return Err(WireError("ambiguous or noncanonical identity header"));
    }
    Ok(value)
}

fn encode<T: Serialize>(value: &T, limit: usize) -> Result<String, WireError> {
    let encoded = serde_json::to_string(value).map_err(|_| WireError("invalid identity JSON"))?;
    if encoded.len() > limit {
        return Err(WireError("identity byte limit"));
    }
    Ok(encoded)
}

fn decode<T: DeserializeOwned>(value: &str, limit: usize) -> Result<T, WireError> {
    if value.len() > limit {
        return Err(WireError("identity byte limit"));
    }
    validate_json(value.as_bytes())?;
    serde_json::from_str(value).map_err(|_| WireError("invalid identity fields"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn envelope() -> serde_json::Value {
        json!({
            "version": 2, "assurance": "peer-admitted", "node": "alpha",
            "link": {"transport": "ws-d2", "epoch": 7, "key_fp": "ab".repeat(32)},
            "account": {"name": "example_user", "uid": 1000, "name_resolved": true},
            "service": "echo", "session": null, "agent": "unclassified",
            "kind": null, "allow": null,
            "connection_id": "01".repeat(16), "broker_epoch": "02".repeat(16)
        })
    }

    fn delivery(key: &str, encoded: &str) -> BusMessage {
        BusMessage::new()
            .with_header("broker_peer", "alpha")
            .with_header(key, encoded)
    }

    #[test]
    fn delivery_identity_validation_matrix() {
        let valid = envelope().to_string();
        let message = delivery(PRINCIPAL_HEADER, &valid);
        assert!(DeliveryIdentity::read(&message).unwrap().is_some());
        assert!(super::super::read_principal(&message).is_err());
        for (field, value) in [
            ("unix_uid", json!(1000)),
            ("UNIX_UID", json!(1000)),
            ("node", json!("beta")),
            ("version", json!(1)),
            ("assurance", json!("local-unix")),
            (
                "link",
                json!({"epoch":0,"transport":"tls","key_fp":"ab".repeat(32)}),
            ),
            (
                "link",
                json!({"epoch":7,"transport":"tls","key_fp":"AA".repeat(32)}),
            ),
            ("link", json!({"epoch":7,"key_fp":"ab".repeat(32)})),
            (
                "link",
                json!({"epoch":7,"transport":"tcp","key_fp":"ab".repeat(32)}),
            ),
        ] {
            let mut value_to_test = envelope();
            value_to_test[field] = value;
            let wire = delivery(PRINCIPAL_HEADER, &value_to_test.to_string());
            assert!(DeliveryIdentity::read(&wire).is_err(), "{field}");
        }
        for wire in [
            delivery(PRINCIPAL_HEADER, &" ".repeat(MAX_PRINCIPAL_BYTES + 1)),
            delivery(PRINCIPAL_HEADER, "{"),
            delivery(
                PRINCIPAL_HEADER,
                &valid.replacen("\"version\":2", "\"version\":2,\"version\":2", 1),
            ),
            delivery("Broker_Principal", &valid),
            message.clone().with_header("Broker_Principal", &valid),
            message.with_header("broker_peer", ""),
        ] {
            assert!(DeliveryIdentity::read(&wire).is_err());
        }
    }

    #[test]
    fn resolved_account_with_empty_node_is_refused_even_if_peer_matches() {
        let mut value = envelope();
        value["node"] = json!("");
        let message = delivery(PRINCIPAL_HEADER, &value.to_string()).with_header("broker_peer", "");
        assert!(DeliveryIdentity::read(&message).is_err());
    }

    #[test]
    fn transit_assertion_is_refused_and_consumed() {
        let assertion = OriginAssertion {
            origin_node: "alpha".into(),
            broker_epoch: HexBytes([1; 16]),
            account: AssertedAccount {
                name: "example_user".into(),
                uid: 1000,
                name_resolved: true,
            },
            session: None,
            agent: AgentMarker::Unclassified,
        };
        let encoded = assertion.encode().unwrap();
        let mut forwarded = BusMessage::new().with_header(ORIGIN_ASSERTION_HEADER, &encoded);
        let wire = forwarded.to_wire();
        assert!(OriginAssertion::take(&mut forwarded, &wire, "beta").is_err());
        assert!(forwarded.headers.is_empty());
        let mut direct = BusMessage::new().with_header(ORIGIN_ASSERTION_HEADER, &encoded);
        let wire = direct.to_wire();
        assert_eq!(
            OriginAssertion::take(&mut direct, &wire, "alpha").unwrap(),
            Some(assertion)
        );
        assert!(direct.headers.is_empty());
    }

    #[test]
    fn invalid_account_label_requires_unresolved_name() {
        let mut account = AssertedAccount {
            name: INVALID_ACCOUNT.into(),
            uid: 1000,
            name_resolved: true,
        };
        assert!(!account.valid());
        account.name_resolved = false;
        assert!(account.valid());
    }

    #[test]
    fn trusted_verdict_round_trips_without_an_allow_id() {
        let verdict = RemoteVerdict {
            correlation_id: "mesh-id".into(),
            kind: RemoteKind::Intent,
            decision: RemoteDecision::Trusted,
            allow: None,
        };
        let encoded = verdict.encode().unwrap();
        let mut reply = BusMessage::new().with_header(REMOTE_VERDICT_HEADER, &encoded);
        let wire = reply.to_wire();
        assert_eq!(
            RemoteVerdict::take(&mut reply, &wire, "mesh-id").unwrap(),
            Some(verdict)
        );
    }

    #[test]
    fn verdict_is_bound_to_request_and_removed_case_insensitively() {
        let verdict = RemoteVerdict {
            correlation_id: "mesh-id".into(),
            kind: RemoteKind::Intent,
            decision: RemoteDecision::Refused,
            allow: None,
        };
        let encoded = verdict.encode().unwrap();
        let mut reply = BusMessage::new().with_header("Broker_Remote_Verdict", &encoded);
        let wire = reply.to_wire();
        assert_eq!(
            RemoteVerdict::take(&mut reply, &wire, "mesh-id").unwrap(),
            Some(verdict)
        );
        assert!(reply.headers.is_empty());
        for value in [encoded.as_str(), "{"] {
            let mut reply = BusMessage::new().with_header("BROKER_REMOTE_VERDICT", value);
            let wire = reply.to_wire();
            assert!(RemoteVerdict::take(&mut reply, &wire, "different-id").is_err());
            assert!(reply.headers.is_empty());
        }
        let wire = format!(
            "---\n{REMOTE_VERDICT_HEADER}: {encoded}\n{REMOTE_VERDICT_HEADER}: {encoded}\n---\n"
        );
        let mut reply = crate::parse(&wire).unwrap();
        assert!(RemoteVerdict::take(&mut reply, &wire, "mesh-id").is_err());
        assert!(reply.headers.is_empty());
    }
}
