// SPDX-License-Identifier: MIT OR Apache-2.0
//! Capture authority until native session roles and grants are defined.
use bus::native_session::BrokerPrincipal;
use comp_model::catalogue::CommandClass;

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
    if principal.unix_uid != own_uid {
        return Err(Refusal::CallerUid);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bus::native_session::{Assurance, PrincipalVersion};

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
            session: None,
        }
    }

    #[test]
    fn capture_admission_table() {
        let local = principal(1000, Assurance::LocalUnix);
        let session = principal(1000, Assurance::SessionBound);
        let other = principal(1001, Assurance::LocalUnix);
        let root = principal(0, Assurance::LocalUnix);
        for (label, caller, protected, expected) in [
            ("no principal", None, true, Err(Refusal::CallerUnverified)),
            ("TCP recipient", Some(&local), false, Err(Refusal::CallerUnverified)),
            ("other uid", Some(&other), true, Err(Refusal::CallerUid)),
            ("root", Some(&root), true, Err(Refusal::CallerUid)),
            ("local", Some(&local), true, Ok(())),
            ("session", Some(&session), true, Ok(())),
        ] {
            assert_eq!(admit(Some(CommandClass::Capture), caller, protected, 1000), expected, "{label}");
            for class in [None, Some(CommandClass::Read)] {
                assert_eq!(admit(class, caller, protected, 1000), Ok(()), "{label}");
            }
        }
    }
}
