// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::{
    collections::{BTreeMap, btree_map::Entry},
    io::{Read, Write},
    time::{Duration, Instant},
};

use serde::{Serialize, ser::SerializeStruct};

use crate::{
    ByteName, BytePath, ByteString, CertificateCheck, CertificateIdentity, CredentialHandle,
    CredentialSource, ProviderError, Result, TrustBinding, TrustChallenge, UtcTime,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    Password,
    AgentKey,
    /// An unencrypted key file read by OpenSSH.
    KeyFile,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Descriptor {
    pub scheme: &'static str,
    pub label: &'static str,
    pub default_port: u16,
    pub credential_kinds: &'static [CredentialKind],
}

#[derive(Default)]
pub struct Registry(BTreeMap<&'static str, Box<dyn Provider>>);

impl Registry {
    pub fn register(&mut self, provider: Box<dyn Provider>) -> Result<()> {
        let scheme = provider.descriptor().scheme;
        let mut bytes = scheme.bytes();
        if scheme == "file"
            || !bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
            || !bytes.all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'+' | b'-' | b'.')
            })
        {
            return Err(ProviderError::Argument);
        }
        match self.0.entry(scheme) {
            Entry::Vacant(slot) => {
                slot.insert(provider);
                Ok(())
            }
            Entry::Occupied(_) => Err(ProviderError::Conflict),
        }
    }

    pub fn providers(&self) -> impl Iterator<Item = Descriptor> + '_ {
        self.0.values().map(|provider| provider.descriptor())
    }

    pub fn get(&self, scheme: &str) -> Result<&dyn Provider> {
        self.0
            .get(scheme)
            .map(Box::as_ref)
            .ok_or(ProviderError::UnknownScheme)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Capabilities {
    pub read: bool,
    pub write: bool,
    pub mkdir: bool,
    pub delete: bool,
    pub atomic_rename: bool,
    pub no_clobber_rename: bool,
    pub download_resume: bool,
}

impl Serialize for Capabilities {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        // These wire keys always report false until the seam has operations
        // that can act on them. Stat metadata can still describe modes,
        // ownership and links.
        const DEFERRED: [&str; 11] = [
            "upload_resume",
            "random_read",
            "range_read",
            "server_copy",
            "posix_modes",
            "posix_ownership",
            "symlinks",
            "server_checksum",
            "locking",
            "change_notify",
            "connection_sharing",
        ];
        let mut fields = serializer.serialize_struct("Capabilities", 7 + DEFERRED.len())?;
        fields.serialize_field("read", &self.read)?;
        fields.serialize_field("write", &self.write)?;
        fields.serialize_field("mkdir", &self.mkdir)?;
        fields.serialize_field("delete", &self.delete)?;
        fields.serialize_field("atomic_rename", &self.atomic_rename)?;
        fields.serialize_field("no_clobber_rename", &self.no_clobber_rename)?;
        fields.serialize_field("download_resume", &self.download_resume)?;
        for key in DEFERRED {
            fields.serialize_field(key, &false)?;
        }
        fields.end()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Location {
    pub scheme: String,
    pub site_id: String,
    pub path: BytePath,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub user: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthSelection {
    pub kind: CredentialKind,
    /// Native provider profile selector. SFTP uses the SSH config alias.
    /// OpenSSH reads the selected unencrypted file via `IdentityFile`
    /// with `IdentitiesOnly=yes` for key-file authentication.
    pub profile_ref: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionRole {
    Browse,
    Transfer,
}

pub struct ConnectRequest<'a> {
    pub endpoint: &'a Endpoint,
    pub role: SessionRole,
    pub auth: &'a AuthSelection,
    pub credential: Option<&'a CredentialHandle>,
    pub trust: Option<&'a TrustBinding>,
}

/// A certificate review can check peer identity and close.
///
/// ```compile_fail
/// # use remote::ReviewRequest;
/// fn password_input(review: &ReviewRequest<'_>) { let _ = review.credential; }
/// ```
pub struct ReviewRequest<'a> {
    pub host: &'a str,
    pub port: u16,
    pub pin: &'a CertificateIdentity,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionIdentity {
    pub scheme: &'static str,
    pub endpoint: Endpoint,
    pub role: SessionRole,
    pub auth: AuthSelection,
    pub credential: Option<CredentialHandle>,
    pub trust: Option<TrustBinding>,
}

pub struct Step<'a> {
    pub deadline: Instant,
    pub cancelled: &'a (dyn Fn() -> bool + Sync),
}

impl Step<'_> {
    pub const MAX_NETWORK_WAIT: Duration = Duration::from_millis(50);

    pub fn check(&self) -> Result<()> {
        if (self.cancelled)() {
            return Err(ProviderError::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(ProviderError::Timeout);
        }
        Ok(())
    }

    /// Check the step and bound one network wait by 50 ms and the deadline.
    pub fn network_wait(&self) -> Result<Duration> {
        self.check()?;
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ProviderError::Timeout);
        }
        Ok(remaining.min(Self::MAX_NETWORK_WAIT))
    }
}

pub enum ConnectOutcome {
    Connected(Box<dyn Session>),
    Waiting {
        challenge: TrustChallenge,
        pending: Box<dyn PendingConnect>,
    },
}

/// A continuation bound to the checked peer. The service calls accept only
/// after authorising and consuming the matching, single-use dialog answer.
/// Refusal and expiry drop the continuation and cannot start login.
///
/// FTPS closes the probe connection before waiting. Accept connects again
/// and verifies the same leaf, including its signature and dates, before
/// login or a password read. SFTP keeps the credential-free OpenSSH child
/// waiting at its bound askpass prompt. After acceptance OpenSSH records
/// the key and the provider starts a separate strict working connection.
///
/// Slice every network wait with [`Step::network_wait`] and check the step
/// again when it wakes. Apply the same trust and password rules as connect
/// with the newly accepted binding.
pub trait PendingConnect: Send {
    fn accept(
        self: Box<Self>,
        credentials: &dyn CredentialSource,
        step: &Step<'_>,
    ) -> Result<Box<dyn Session>>;
}

/// Slice every network wait with [`Step::network_wait`] and check the step
/// again when it wakes. This includes handshake, login and review I/O.
pub trait Provider: Send + Sync {
    fn descriptor(&self) -> Descriptor;

    /// With a binding, FTPS checks the pinned leaf's identity, signature
    /// and dates. SFTP passes the resolved options to OpenSSH and requires
    /// its strict host-key check. The provider never compares SSH keys.
    /// Without a binding, require a public CA and host-name check (FTPS)
    /// or OpenSSH strict verification against an already trusted key (SFTP).
    /// Otherwise return `Waiting` for an eligible enrolment or an error.
    /// Changed or revoked peers fail closed. Read no password on these paths.
    ///
    /// For password login ask the native source exactly once, after the
    /// certificate check and just before issuing login, then drop the buffer.
    fn connect(
        &self,
        request: &ConnectRequest<'_>,
        credentials: &dyn CredentialSource,
        step: &Step<'_>,
    ) -> Result<ConnectOutcome>;

    /// Probe and close the peer before returning its fresh certificate check.
    /// The service compares with the same resolved pin it passed in, using
    /// both identities for `names_match_old` and the old expiry at review
    /// time for `old_expired_or_near`. SSH enrolment has its own flow.
    fn review(&self, request: &ReviewRequest<'_>, step: &Step<'_>) -> Result<CertificateCheck>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryType {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Metadata {
    #[serde(rename = "type")]
    pub kind: Option<EntryType>,
    #[serde(serialize_with = "serialize_size")]
    pub size: Option<u64>,
    pub mtime_utc: Option<UtcTime>,
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub link_target: Option<ByteString>,
}

fn serialize_size<S: serde::Serializer>(
    size: &Option<u64>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    size.map(|value| value.to_string()).serialize(serializer)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ListingEntry {
    pub name: ByteName,
    pub meta: Metadata,
}

impl ListingEntry {
    pub fn encoded_len(&self) -> Result<usize> {
        serde_json::to_vec(self)
            .map(|encoded| encoded.len())
            .map_err(|_| ProviderError::Protocol)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PageBudget {
    pub entries: usize,
    /// UTF-8 bytes in each compact serde_json ListingEntry, plus one comma
    /// between entries. Excludes array brackets, envelope and cursor.
    pub encoded_bytes: usize,
}

#[derive(Debug)]
pub struct ListingPage {
    entries: Vec<ListingEntry>,
    more: bool,
}

impl ListingPage {
    pub fn new(entries: Vec<ListingEntry>, more: bool) -> Result<Self> {
        if more && entries.is_empty() {
            return Err(ProviderError::Protocol);
        }
        Ok(Self { entries, more })
    }

    pub fn entries(&self) -> &[ListingEntry] {
        &self.entries
    }

    pub fn into_entries(self) -> Vec<ListingEntry> {
        self.entries
    }

    pub fn more(&self) -> bool {
        self.more
    }
}

/// One enumeration, pulled by the worker under backpressure. The service
/// owns cursor tokens and attaches this handle to the issuing snapshot.
/// Slice every network wait with [`Step::network_wait`] and check the step
/// again when it wakes.
pub trait Listing: Send {
    /// An entry that cannot fit an empty page fails with PROTOCOL. An error
    /// ends the enumeration and later pulls return `Disconnected`, so a cut
    /// listing never looks complete. After the last page, later pulls return
    /// an empty terminal page.
    /// Dropping an unfinished listing ends its session: the provider closes
    /// it and the next call returns `Disconnected`.
    fn next_page(&mut self, budget: PageBudget, step: &Step<'_>) -> Result<ListingPage>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenameMode {
    NoClobber,
    AtomicReplace,
    /// The baseline of a writable session, also when it declares neither
    /// `atomic_rename` nor `no_clobber_rename`.
    Plain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenameOutcome {
    Renamed,
    TargetExists,
    /// The server confirmed the source is absent.
    NotFound,
    PermissionDenied,
    /// Other definite server refusal.
    Refused,
    Unsupported,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MkdirOutcome {
    Created,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeleteOutcome {
    Deleted,
    NotFound,
    NotEmpty,
    PermissionDenied,
    Refused,
    Unsupported,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadExtent {
    Full,
    OffsetToEof(u64),
}

/// Returned only when the provider confirms end-of-stream and its protocol's
/// completion checks. The worker still verifies the expected extent and
/// source identity against its admission evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadCompletion {
    pub bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WriteCompletion {
    pub bytes: u64,
    pub confirmed_size: u64,
    pub mtime_utc: Option<UtcTime>,
}

impl WriteCompletion {
    /// Build completion evidence from a server size check after upload.
    pub fn from_confirmed_stat(bytes: u64, temporary: Metadata) -> Result<Self> {
        let confirmed_size = temporary.size.ok_or(ProviderError::Integrity)?;
        if confirmed_size != bytes {
            return Err(ProviderError::Integrity);
        }
        Ok(Self {
            bytes,
            confirmed_size,
            mtime_utc: temporary.mtime_utc,
        })
    }
}

/// Slice every network wait with [`Step::network_wait`] and check the step
/// again when it wakes. This includes data I/O, reply waits and close.
/// An idle session may already be gone. When detected before sending, the
/// next operation fails with `Disconnected` and the service reconnects.
/// Apply the mutation outcome rules if the request may have been sent.
/// This interface has no keepalive call.
pub trait Session: Send {
    fn identity(&self) -> &SessionIdentity;
    fn capabilities(&self) -> Capabilities;
    fn capabilities_at(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Capabilities>;
    /// Entries describe the names in the directory and do not follow links.
    fn list(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Box<dyn Listing>>;
    /// Describe the named entry itself without following a link, so
    /// `NotFound` means that the name is absent.
    fn stat(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Metadata>;
    /// A lost or unclear reply after a possible send returns `Ok(Unknown)`.
    /// The directory may exist. A later stat establishes current state only.
    fn mkdir(&mut self, path: &BytePath, step: &Step<'_>) -> Result<MkdirOutcome>;
    /// `Err` means the rename request was never sent. Once it may have been
    /// sent, a lost or unclear reply, including cancellation and deadline
    /// expiry, returns `Ok(RenameOutcome::Unknown)`.
    fn rename(
        &mut self,
        from: &BytePath,
        to: &BytePath,
        mode: RenameMode,
        step: &Step<'_>,
    ) -> Result<RenameOutcome>;
    /// Remove one file, link or empty directory by its exact path. `Err`
    /// means the request was never sent. Once it may have been sent, a lost
    /// or unclear reply, including cancellation and deadline expiry, returns
    /// `Ok(DeleteOutcome::Unknown)`. Check the path before settling it.
    fn delete(&mut self, path: &BytePath, step: &Step<'_>) -> Result<DeleteOutcome>;
    fn read(
        &mut self,
        path: &BytePath,
        extent: ReadExtent,
        sink: &mut (dyn Write + Send),
        step: &Step<'_>,
    ) -> Result<ReadCompletion>;
    /// Write to the attempt's recorded temporary name. The caller uses a new
    /// name for every attempt: a file already there is refused with `Exists`
    /// where the protocol can create exclusively and may be replaced where it
    /// cannot, as with FTPS. Publication is a
    /// separate operation after the worker has verified the returned evidence.
    /// Require protocol completion and a confirmed server size. Missing size
    /// or a mismatch is `Integrity`.
    fn write_temporary(
        &mut self,
        path: &BytePath,
        source: &mut (dyn Read + Send),
        step: &Step<'_>,
    ) -> Result<WriteCompletion>;
    fn close(self: Box<Self>, step: &Step<'_>) -> Result<()>;
}
