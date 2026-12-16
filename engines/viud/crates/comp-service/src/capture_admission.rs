// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Local operator admission for capture and Human-seat input.
use bus::native_session::{Assurance, BrokerPrincipal};
use comp_model::catalogue::CommandClass;

#[cfg(test)]
#[path = "capture_broker_tests.rs"]
mod broker_tests;

/// A session may own its broker instead of using the system noded account.
/// Socket ownership only selects the account to verify: the native client
/// still checks every path component and SO_PEERCRED before trusting headers.
pub async fn broker_options(
    url: &str,
) -> Result<Option<bus::native_client::UnixConnectOptions>, String> {
    // SAFETY: credential getters have no preconditions.
    let account = unsafe {
        bus::native_client::BrokerAccount {
            uid: libc::geteuid(),
            gid: libc::getegid(),
        }
    };
    broker_options_for(url, account).await
}

async fn broker_options_for(
    url: &str,
    account: bus::native_client::BrokerAccount,
) -> Result<Option<bus::native_client::UnixConnectOptions>, String> {
    use std::os::unix::fs::MetadataExt;

    // Explicit TCP/remote URLs stay unprotected. Never discover a Unix socket
    // from their configuration or ping and silently reroute capture to it.
    let Some(path) = url.strip_prefix("unix://") else {
        return Ok(None);
    };
    let endpoint = std::path::PathBuf::from(path);
    if !endpoint.is_absolute() {
        return Err(Refusal::CallerUnverified.as_str().into());
    }
    // Missing endpoints and discovery/metadata failures cannot select an
    // account or fall through to the compatibility Unix connection.
    let metadata = std::fs::symlink_metadata(&endpoint)
        .map_err(|_| Refusal::CallerUnverified.as_str().to_owned())?;
    let options = if metadata.uid() == account.uid {
        bus::client_helpers::unix_connect_options(account)
    } else {
        bus::client_helpers::BrokerEnvironment::capture()
            .configuration()
            .and_then(|configuration| configuration.into_explicit_account_options())
    };
    let mut options = options.map_err(|error| {
        if error.is::<bus::client_helpers::BrokerAccountUnconfigured>() {
            error.to_string()
        } else {
            Refusal::CallerUnverified.as_str().to_owned()
        }
    })?;
    options.endpoint = Some(endpoint);
    options.endpoint_only = true;
    options.discover_by_ping = false;
    options.require_native_session = true;
    options.allow_unverified_tcp_fallback = false;
    Ok(Some(options))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    CallerUnverified,
    CallerUid,
}

impl Refusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CallerUnverified => "caller_unverified",
            Self::CallerUid => "caller_uid",
        }
    }
}

/// The principal must come from SupervisedDelivery, never caller headers.
/// Bus currently defines exactly LocalUnix (kernel-attested Unix peer) and
/// SessionBound (that peer bound to a native session). Only these local
/// assurances qualify; a future mesh/foreign assurance must fail closed.
pub fn admit(
    class: Option<CommandClass>,
    principal: Option<&BrokerPrincipal>,
    protected_recipient: bool,
    own_uid: u32,
) -> Result<(), Refusal> {
    if class != Some(CommandClass::Capture) {
        return Ok(());
    }
    admit_operator(principal, protected_recipient, own_uid)
}

pub fn admit_operator(
    principal: Option<&BrokerPrincipal>,
    protected_recipient: bool,
    own_uid: u32,
) -> Result<(), Refusal> {
    let principal = principal
        .filter(|_| protected_recipient)
        .ok_or(Refusal::CallerUnverified)?;
    #[allow(unreachable_patterns)] // Both current variants are local; retain the future refusal.
    match principal.assurance {
        Assurance::LocalUnix | Assurance::SessionBound => {}
        _ => return Err(Refusal::CallerUnverified),
    }
    if principal.unix_uid != own_uid {
        return Err(Refusal::CallerUid);
    }
    Ok(())
}

/// The parser wraps Agent ops, including commands without a wire seat.
/// Unwrapped parsed ops drive Human input except bare both-seat cleanup.
pub fn admit_input(
    op: &comp_model::request::InputOp,
    operator: Result<(), Refusal>,
) -> Result<(), Refusal> {
    use comp_model::request::InputOp;
    use surfaces::SeatKind;
    match op {
        InputOp::OnSeat {
            seat: SeatKind::Agent,
            ..
        }
        | InputOp::ReleaseAll => Ok(()),
        _ => operator,
    }
}

pub fn admit_long(
    op: &comp_model::request::LongOp,
    operator: Result<(), Refusal>,
) -> Result<(), Refusal> {
    use comp_model::request::LongOp;
    match op {
        LongOp::Sequence(steps) | LongOp::SeatedSequence { steps, .. } => {
            // The wrapper's seat has already supplied defaults during parsing.
            // At runtime it only labels the reply; the steps drive the seats.
            for step in steps {
                admit_input(&step.op, operator)?;
            }
            Ok(())
        }
        // Capture has its own gate, motion is Agent-only, and the remaining
        // operations do not inject input.
        LongOp::CaptureFrame(_)
        | LongOp::Record(_)
        | LongOp::Motion(_)
        | LongOp::RegionSelect { .. }
        | LongOp::Wait(_)
        | LongOp::ForceClose { .. } => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bus::native_session::{
        Assurance, DecimalU64, HexBytes, PrincipalVersion, Role, SessionIdentity,
    };

    fn principal(uid: u32, assurance: Assurance) -> BrokerPrincipal {
        BrokerPrincipal {
            version: PrincipalVersion::V1,
            assurance,
            owner_node: "example".into(),
            unix_uid: uid,
            unix_gid: uid,
            peer_pid: 123,
            broker_epoch: bus::native_session::HexBytes([1; 16]),
            connection_id: bus::native_session::HexBytes([2; 16]),
            session: (assurance == Assurance::SessionBound).then_some(SessionIdentity {
                record_id: HexBytes([3; 16]),
                instance_id: HexBytes([4; 16]),
                incarnation: HexBytes([5; 16]),
                role: Role::Term,
                parent_instance: None,
                parent_incarnation: None,
                pane_id: None,
                pane_generation: None,
                binding_generation: DecimalU64(1),
                capabilities: vec![bus::native_session::Capability::ReadState],
                lease_remaining_ms: DecimalU64(1000),
            }),
        }
    }

    #[test]
    fn capture_admission_table() {
        let local = principal(1000, Assurance::LocalUnix);
        let session = principal(1000, Assurance::SessionBound);
        let other = principal(1001, Assurance::LocalUnix);
        let root = principal(0, Assurance::LocalUnix);
        for p in [&local, &session, &other, &root] {
            p.validate().unwrap();
        }
        for (label, caller, protected, own_uid, expected) in [
            (
                "no principal",
                None,
                true,
                1000,
                Err(Refusal::CallerUnverified),
            ),
            (
                "TCP recipient",
                Some(&local),
                false,
                1000,
                Err(Refusal::CallerUnverified),
            ),
            (
                "other uid",
                Some(&other),
                true,
                1000,
                Err(Refusal::CallerUid),
            ),
            ("root", Some(&root), true, 1000, Err(Refusal::CallerUid)),
            ("local", Some(&local), true, 1000, Ok(())),
            ("session", Some(&session), true, 1000, Ok(())),
            ("root compositor", Some(&root), true, 0, Ok(())),
        ] {
            assert_eq!(
                admit(Some(CommandClass::Capture), caller, protected, own_uid),
                expected,
                "{label}"
            );
            for class in [
                None,
                Some(CommandClass::Read),
                Some(CommandClass::Window),
                Some(CommandClass::Debug),
            ] {
                assert_eq!(admit(class, caller, protected, own_uid), Ok(()), "{label}");
            }
            use comp_model::request::parse_input_op;
            let operator = admit_operator(caller, protected, own_uid);
            for (seat, verdict) in [("human", expected), ("agent", Ok(()))] {
                let op = parse_input_op(
                    "comp.input.key",
                    &serde_json::json!({"seat":seat,"key":"a"}),
                )
                .unwrap();
                assert_eq!(admit_input(&op, operator), verdict, "{label}: {seat}");
            }
        }
    }

    #[test]
    fn cleanup_and_sequence_admission_use_parsed_seats() {
        use comp_model::request::{parse_input_op, parse_sequence};
        use serde_json::json;
        let refused = Err(Refusal::CallerUnverified);
        for (args, expected) in [
            (json!({}), Ok(())),
            (json!({"seat":"agent"}), Ok(())),
            (json!({"seat":"human"}), refused),
        ] {
            let op = parse_input_op("comp.input.release_all", &args).unwrap();
            assert_eq!(admit_input(&op, refused), expected);
        }
        let seq = parse_sequence(&json!({"seat":"human","steps":[
            {"command":"comp.input.release_all","args":{"seat":"agent"}},
            {"command":"comp.input.release_all"}
        ]}))
        .unwrap();
        assert_eq!(admit_long(&seq, refused), refused);
        assert_eq!(admit_long(&seq, Ok(())), Ok(()));
        // Former Input-class admission was open: this control must differ.
        let op = parse_input_op("comp.input.key", &json!({"seat":"human","key":"a"})).unwrap();
        assert_ne!(
            admit_input(&op, refused),
            admit(Some(CommandClass::Input), None, false, 1000)
        );
        assert_eq!(
            admit_operator(Some(&principal(0, Assurance::LocalUnix)), true, 0),
            Ok(())
        );
    }

    #[test]
    fn only_the_four_mutating_capture_commands_are_gated() {
        use comp_model::catalogue::{all_commands, command_class};
        let mut actual: Vec<_> = all_commands()
            .filter(|name| command_class(name) == Some(CommandClass::Capture))
            .collect();
        actual.sort_unstable();
        assert_eq!(
            actual,
            [
                "comp.capture.frame",
                "comp.record.marker",
                "comp.record.start",
                "comp.record.stop"
            ]
        );
        for name in [
            "comp.capture.frame",
            "comp.record.start",
            "comp.record.marker",
            "comp.record.stop",
        ] {
            assert_eq!(command_class(name), Some(CommandClass::Capture), "{name}");
            assert_eq!(
                admit(command_class(name), None, true, 1000),
                Err(Refusal::CallerUnverified),
                "{name}"
            );
        }
        for name in ["comp.record.status", "comp.callers", "comp.info"] {
            assert_eq!(command_class(name), Some(CommandClass::Read), "{name}");
            assert_eq!(
                admit(command_class(name), None, false, 1000),
                Ok(()),
                "{name}"
            );
        }
    }

    #[test]
    fn unprotected_recipient_wins_even_with_another_uid() {
        let other = principal(1001, Assurance::LocalUnix);
        assert_eq!(
            admit(Some(CommandClass::Capture), Some(&other), false, 1000),
            Err(Refusal::CallerUnverified)
        );
    }

    #[test]
    fn foreign_wire_assurances_are_not_broker_principals() {
        // There are no other Rust variants today. Do not invent an invalid
        // enum discriminant: wire values outside the closed enum are rejected.
        for wire in ["mesh", "forwarded", "remote", "unverified"] {
            assert!(serde_json::from_value::<Assurance>(serde_json::json!(wire)).is_err());
        }
    }

    #[test]
    fn execute_and_unqualified_aliases_cannot_dispatch_capture() {
        use comp_model::request::classify;
        for id in [
            "capture.frame",
            "record.start",
            "record.marker",
            "record.stop",
        ] {
            let args = serde_json::json!({"id":id,"args":{"path":"/tmp/execute-denied.png"}});
            for command in ["comp.execute", id] {
                let Err((rc, body)) = classify(command, &args, false) else {
                    panic!("unexpected capture dispatcher: {command} {id}");
                };
                assert_eq!(rc, 10);
                let body: serde_json::Value = serde_json::from_str(&body).unwrap();
                assert_eq!(body["error_code"], "UNKNOWN_COMMAND");
            }
        }
    }
}
