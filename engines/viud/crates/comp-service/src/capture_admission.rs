// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Capture authority until native session roles and grants are defined.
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
        for (label, caller, protected, expected) in [
            ("no principal", None, true, Err(Refusal::CallerUnverified)),
            (
                "TCP recipient",
                Some(&local),
                false,
                Err(Refusal::CallerUnverified),
            ),
            ("other uid", Some(&other), true, Err(Refusal::CallerUid)),
            ("root", Some(&root), true, Err(Refusal::CallerUid)),
            ("local", Some(&local), true, Ok(())),
            ("session", Some(&session), true, Ok(())),
        ] {
            assert_eq!(
                admit(Some(CommandClass::Capture), caller, protected, 1000),
                expected,
                "{label}"
            );
            for class in [
                None,
                Some(CommandClass::Read),
                Some(CommandClass::Window),
                Some(CommandClass::Input),
                Some(CommandClass::Debug),
            ] {
                assert_eq!(admit(class, caller, protected, 1000), Ok(()), "{label}");
            }
        }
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
