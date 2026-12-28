// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::{path::PathBuf, str::FromStr};

use datetime::{DateTime, SecondsFormat};
use serde::Serialize;
use zeroize::Zeroizing;

use crate::{BytePath, Location, ProviderError, Result, Step};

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
    /// Fetch a login password. OpenSSH reads unencrypted key files itself.
    /// Key-file passphrases are outside this interface.
    fn password(&self, credential: &CredentialHandle, step: &Step<'_>) -> Result<Secret>;
}

/// Resolved peer binding for the selected endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TrustBinding {
    CertificatePin(CertificateIdentity),
    KnownHosts(KnownHostsRef),
}

/// Options passed to OpenSSH on enrolment and on the strict reconnect.
/// Absent fields leave the corresponding OpenSSH configuration in effect.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KnownHostsOptions {
    /// OpenSSH `HostKeyAlias`, independent of the SSH profile name.
    pub host_key_alias: Option<String>,
    /// OpenSSH `UserKnownHostsFile`.
    pub user_known_hosts_file: Option<PathBuf>,
}

/// Evidence for display from the checked OpenSSH host-key prompt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostKeyIdentity {
    pub key_type: String,
    pub fingerprint_sha256: [u8; 32],
}

/// OpenSSH writes the entry during the credential-free ask launch, once
/// the authorised helper answers its bound prompt. The provider passes
/// the same options on the strict working launch. OpenSSH alone checks
/// the key on reconnect. The accepted key metadata is for display.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KnownHostsRef {
    pub options: KnownHostsOptions,
    pub accepted_key: HostKeyIdentity,
}

/// An RFC 3339 time in UTC with an uppercase `Z`, for certificate validity
/// and file times. Uses calendar values in `YYYY-MM-DDTHH:MM:SSZ` at
/// whole-second precision. Providers drop any fraction before conversion.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct UtcTime(String);

impl UtcTime {
    /// Convert seconds since 1970, as SFTP reports them. A value outside
    /// the years 0000 to 9999 is `Protocol`.
    pub fn from_unix_seconds(seconds: i64) -> Result<Self> {
        DateTime::from_timestamp(seconds, 0)
            .ok_or(ProviderError::Protocol)?
            .to_rfc3339_opts(SecondsFormat::Secs, true)
            .parse()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for UtcTime {
    type Err = ProviderError;

    fn from_str(value: &str) -> Result<Self> {
        let bytes = value.as_bytes();
        if bytes.len() != 20 {
            return Err(ProviderError::Protocol);
        }
        let separators = [
            bytes[4], bytes[7], bytes[10], bytes[13], bytes[16], bytes[19],
        ];
        if separators != *b"--T::Z" {
            return Err(ProviderError::Protocol);
        }
        let number = |range| {
            let digits: &str = value.get(range).ok_or(ProviderError::Protocol)?;
            if !digits.bytes().all(|digit| digit.is_ascii_digit()) {
                return Err(ProviderError::Protocol);
            }
            digits.parse::<u16>().map_err(|_| ProviderError::Protocol)
        };
        let year = number(0..4)?;
        let month = number(5..7)?;
        let day = number(8..10)?;
        let leap_year =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days = match month {
            2 if leap_year => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            _ => return Err(ProviderError::Protocol),
        };
        if !(1..=days).contains(&day)
            || number(11..13)? > 23
            || number(14..16)? > 59
            || number(17..19)? > 59
        {
            return Err(ProviderError::Protocol);
        }
        Ok(Self(value.into()))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CertificateIdentity {
    pub fingerprint_sha256: [u8; 32],
    pub subject: String,
    pub names: Vec<String>,
    pub valid_from_utc: UtcTime,
    pub valid_until_utc: UtcTime,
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
    HostKey(HostKeyIdentity),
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
    pub mtime_utc: Option<UtcTime>,
}
