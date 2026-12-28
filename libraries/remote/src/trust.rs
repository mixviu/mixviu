// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use zeroize::Zeroizing;

use crate::{BytePath, Location, Result, Step};

/// The native store reference. Its value is an owned site id, never the
/// credential returned by the store.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CredentialHandle(pub String);

/// A native login buffer. Move owned password bytes into it as soon as they
/// leave the store. The backing allocation is zeroed on drop.
///
/// ```compile_fail
/// # use remote::Secret;
/// fn debug(secret: &Secret) { let _ = format!("{secret:?}"); }
/// ```
/// ```compile_fail
/// # use remote::Secret;
/// fn display(secret: &Secret) { let _ = format!("{secret}"); }
/// ```
/// ```compile_fail
/// # use remote::Secret;
/// fn duplicate(secret: &Secret) -> Secret { secret.clone() }
/// ```
/// ```compile_fail
/// # use remote::Secret;
/// fn encode(secret: &Secret) { let _ = serde_json::to_vec(secret); }
/// ```
pub struct Secret(Zeroizing<Vec<u8>>);

impl Secret {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// Borrow the password only for the verified peer's login exchange.
    pub fn expose_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Native password store access. Implementations fetch without caching
/// and bound store I/O using [`Step::network_wait`].
pub trait CredentialSource: Send + Sync {
    fn password(&self, credential: &CredentialHandle, step: &Step<'_>) -> Result<Secret>;
}

/// Resolved peer binding for the selected endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TrustBinding {
    CertificatePin(CertificateIdentity),
    KnownHosts(KnownHostsRef),
}

/// Reference to the OpenSSH known_hosts binding for the selected endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KnownHostsRef(pub String);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CertificateIdentity {
    pub fingerprint_sha256: [u8; 32],
    pub subject: String,
    pub names: Vec<String>,
    pub valid_from_utc: String,
    pub valid_until_utc: String,
}

/// Only local verification results and bounded identity fields belong here.
/// A provider keeps raw replies, prompts and certificate bytes private.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CertificateCheck {
    pub identity: CertificateIdentity,
    pub signature_ok: bool,
    pub dates_ok: bool,
    pub names_match_host: bool,
    pub publicly_trusted: bool,
}

impl CertificateCheck {
    /// Whether a person can pin this leaf after reviewing its identity.
    /// Unpinned login also requires the public CA and host-name checks.
    pub fn acceptable(&self) -> bool {
        self.signature_ok && self.dates_ok
    }

    pub fn trusted_without_pin(&self) -> bool {
        self.acceptable() && self.publicly_trusted && self.names_match_host
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TrustChallenge {
    CertificatePin(Box<CertificateCheck>),
    HostKey { fingerprint_sha256: [u8; 32] },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Destination {
    Local(BytePath),
    Remote(Location),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverwriteChallenge {
    pub destination: Destination,
    pub size: Option<u64>,
    pub mtime_utc: Option<String>,
}
