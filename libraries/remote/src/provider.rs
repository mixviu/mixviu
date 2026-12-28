// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::{
    collections::{BTreeMap, btree_map::Entry},
    io::{Read, Write},
    time::Instant,
};

use serde::Serialize;

use crate::{
    ByteName, BytePath, ByteString, CredentialHandle, ErrorCode, Result, TrustChallenge,
    TrustHandle, TrustReplacement,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    Password,
    AgentKey,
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
            return Err(ErrorCode::Argument);
        }
        match self.0.entry(scheme) {
            Entry::Vacant(slot) => {
                slot.insert(provider);
                Ok(())
            }
            Entry::Occupied(_) => Err(ErrorCode::Conflict),
        }
    }

    pub fn providers(&self) -> impl Iterator<Item = Descriptor> + '_ {
        self.0.values().map(|provider| provider.descriptor())
    }

    pub fn get(&self, scheme: &str) -> Result<&dyn Provider> {
        self.0
            .get(scheme)
            .map(Box::as_ref)
            .ok_or(ErrorCode::UnknownScheme)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Capabilities {
    pub read: bool,
    pub write: bool,
    pub mkdir: bool,
    pub delete: bool,
    pub atomic_rename: bool,
    pub no_clobber_rename: bool,
    pub download_resume: bool,
    pub upload_resume: bool,
    pub random_read: bool,
    pub range_read: bool,
    pub server_copy: bool,
    pub posix_modes: bool,
    pub posix_ownership: bool,
    pub symlinks: bool,
    pub server_checksum: bool,
    pub locking: bool,
    pub change_notify: bool,
    pub connection_sharing: bool,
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
    pub trust: Option<&'a TrustHandle>,
}

/// A review can check peer identity and close. It has no login inputs.
pub struct ReviewRequest<'a> {
    pub host: &'a str,
    pub port: u16,
    pub trust: &'a TrustHandle,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionIdentity {
    pub scheme: &'static str,
    pub endpoint: Endpoint,
    pub role: SessionRole,
    pub auth: AuthSelection,
    pub credential: Option<CredentialHandle>,
    pub trust: Option<TrustHandle>,
}

pub struct Step<'a> {
    pub deadline: Instant,
    pub cancelled: &'a (dyn Fn() -> bool + Sync),
}

impl Step<'_> {
    pub fn check(&self) -> Result<()> {
        if (self.cancelled)() {
            return Err(ErrorCode::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(ErrorCode::Timeout);
        }
        Ok(())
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
pub trait PendingConnect: Send {
    fn accept(self: Box<Self>, step: &Step<'_>) -> Result<Box<dyn Session>>;
}

pub trait Provider: Send + Sync {
    fn descriptor(&self) -> Descriptor;
    fn connect(&self, request: &ConnectRequest<'_>, step: &Step<'_>) -> Result<ConnectOutcome>;

    /// Probe and close the peer before returning the evidence to the service.
    fn review(&self, request: &ReviewRequest<'_>, step: &Step<'_>) -> Result<TrustReplacement>;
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
    pub mtime_utc: Option<String>,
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

#[derive(Clone, Copy, Debug)]
pub struct PageBudget {
    pub entries: usize,
    /// Encoded entries budget, including separators. The service reserves
    /// space separately for its page envelope and cursor.
    pub encoded_bytes: usize,
}

#[derive(Debug)]
pub struct ListingPage {
    pub entries: Vec<ListingEntry>,
    pub more: bool,
}

/// One enumeration, pulled by the worker under backpressure. The service
/// owns cursor tokens and attaches this handle to the issuing snapshot.
pub trait Listing: Send {
    /// An entry that cannot fit an empty page fails with PROTOCOL.
    fn next_page(&mut self, budget: PageBudget, step: &Step<'_>) -> Result<ListingPage>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenameMode {
    NoClobber,
    AtomicReplace,
    Plain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenameOutcome {
    Renamed,
    TargetExists,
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
    pub temporary: Metadata,
}

pub trait Session: Send {
    fn identity(&self) -> &SessionIdentity;
    fn capabilities(&self) -> Capabilities;
    fn capabilities_at(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Capabilities>;
    fn list(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Box<dyn Listing>>;
    fn stat(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Metadata>;
    fn mkdir(&mut self, path: &BytePath, step: &Step<'_>) -> Result<()>;
    fn rename(
        &mut self,
        from: &BytePath,
        to: &BytePath,
        mode: RenameMode,
        step: &Step<'_>,
    ) -> Result<RenameOutcome>;
    /// Remove one file, link or empty directory by its exact path.
    fn delete(&mut self, path: &BytePath, step: &Step<'_>) -> Result<()>;
    fn read(
        &mut self,
        path: &BytePath,
        extent: ReadExtent,
        sink: &mut (dyn Write + Send),
        step: &Step<'_>,
    ) -> Result<ReadCompletion>;
    /// Write to the attempt's recorded temporary name. Publication is a
    /// separate operation after the worker has verified the returned evidence.
    fn write_temporary(
        &mut self,
        path: &BytePath,
        source: &mut (dyn Read + Send),
        step: &Step<'_>,
    ) -> Result<WriteCompletion>;
    fn close(self: Box<Self>, step: &Step<'_>) -> Result<()>;
}
