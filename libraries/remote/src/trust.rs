// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use crate::{BytePath, Location};

/// The native store reference. Its value is an owned site id, never the
/// credential returned by the store.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CredentialHandle(pub String);

/// Reference to the persisted peer binding for a site.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustHandle(pub String);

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
    pub fn acceptable(&self) -> bool {
        self.signature_ok && self.dates_ok
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TrustChallenge {
    CertificatePin(Box<CertificateCheck>),
    HostKey { fingerprint_sha256: [u8; 32] },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustReplacement {
    pub old: CertificateIdentity,
    pub new: CertificateCheck,
    pub names_match_old: bool,
    pub old_expired_or_near: bool,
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
