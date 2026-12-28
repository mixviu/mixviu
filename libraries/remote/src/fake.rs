// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! In-memory fixture for native provider, service and queue tests.

use std::{
    collections::{BTreeMap, VecDeque},
    io::{Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use crate::*;

#[derive(Clone)]
enum Node {
    Directory,
    File(Vec<u8>),
    Failure(ProviderError),
}

impl Node {
    fn metadata(&self) -> Result<Metadata> {
        let (kind, size) = match self {
            Self::Directory => (EntryType::Directory, None),
            Self::File(bytes) => (EntryType::File, Some(bytes.len() as u64)),
            Self::Failure(code) => return Err(*code),
        };
        Ok(Metadata {
            kind: Some(kind),
            size,
            ..Metadata::default()
        })
    }
}

pub enum FakePeer {
    Ftps(CertificateCheck),
    Sftp {
        known_hosts: Option<KnownHostsRef>,
        revoked: bool,
    },
}

#[derive(Clone, Copy, Default)]
pub enum FakeReply {
    #[default]
    Received,
    Lost,
    Blocked,
}

impl FakeReply {
    fn wait(self, step: &Step<'_>) -> Result<()> {
        match self {
            Self::Received => step.check(),
            Self::Lost => Err(ProviderError::Disconnected),
            Self::Blocked => loop {
                thread::sleep(step.network_wait()?);
            },
        }
    }
}

#[derive(Default)]
pub struct FakeCredentialSource {
    pub reads: AtomicUsize,
}

const PASSWORD: &[u8] = b"fixture password";

impl CredentialSource for FakeCredentialSource {
    fn password(&self, _: &CredentialHandle, step: &Step<'_>) -> Result<Secret> {
        step.check()?;
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(Secret::new(PASSWORD.to_vec()))
    }
}

pub struct FakeProvider {
    scheme: &'static str,
    files: Arc<Mutex<BTreeMap<BytePath, Node>>>,
    pub login_attempts: Arc<AtomicUsize>,
    pub listings: Arc<AtomicUsize>,
    pub peer: FakePeer,
    pub mutation_reply: FakeReply,
    pub confirm_upload_size: bool,
}

impl FakeProvider {
    pub fn new(scheme: &'static str) -> Self {
        let files = BTreeMap::from([
            (path(b"/"), Node::Directory),
            (path(b"/video"), Node::Directory),
            (
                path(b"/video/\xff"),
                Node::File(b"fixture file payload".to_vec()),
            ),
            (
                path(b"/refused"),
                Node::Failure(ProviderError::RemoteRefused),
            ),
            (path(b"/denied"), Node::Failure(ProviderError::Permission)),
            (path(b"/broken"), Node::Failure(ProviderError::Protocol)),
        ]);
        Self {
            scheme,
            files: Arc::new(Mutex::new(files)),
            login_attempts: Arc::new(AtomicUsize::new(0)),
            listings: Arc::new(AtomicUsize::new(0)),
            peer: FakePeer::Ftps(Self::certificate()),
            mutation_reply: FakeReply::Received,
            confirm_upload_size: true,
        }
    }

    pub fn certificate() -> CertificateCheck {
        CertificateCheck {
            identity: CertificateIdentity {
                fingerprint_sha256: [2; 32],
                subject: "files.example.org".into(),
                names: vec!["files.example.org".into()],
                valid_from_utc: "2026-01-01T00:00:00Z".into(),
                valid_until_utc: "2027-01-01T00:00:00Z".into(),
            },
            signature_ok: true,
            dates_ok: true,
            names_match_host: true,
            publicly_trusted: false,
        }
    }
}

fn path(bytes: &[u8]) -> BytePath {
    BytePath::new(bytes.to_vec()).unwrap()
}

fn parent(path: &BytePath) -> Option<BytePath> {
    let bytes = path.as_bytes();
    let slash = bytes.iter().rposition(|&byte| byte == b'/').unwrap();
    if bytes == b"/" {
        return None;
    }
    BytePath::new(bytes[..slash.max(1)].to_vec()).ok()
}

impl Provider for FakeProvider {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            scheme: self.scheme,
            label: "Fixture provider",
            default_port: 21,
            credential_kinds: match self.peer {
                FakePeer::Ftps(_) => &[CredentialKind::Password],
                FakePeer::Sftp { .. } => &[CredentialKind::AgentKey, CredentialKind::KeyFile],
            },
        }
    }

    fn connect(
        &self,
        request: &ConnectRequest<'_>,
        credentials: &dyn CredentialSource,
        step: &Step<'_>,
    ) -> Result<ConnectOutcome> {
        step.check()?;
        if !self
            .descriptor()
            .credential_kinds
            .contains(&request.auth.kind)
        {
            return Err(ProviderError::Unsupported);
        }
        let mut session = FakeSession {
            files: Arc::clone(&self.files),
            listings: Arc::clone(&self.listings),
            login_attempts: Arc::clone(&self.login_attempts),
            mutation_reply: self.mutation_reply,
            confirm_upload_size: self.confirm_upload_size,
            identity: SessionIdentity {
                scheme: self.scheme,
                endpoint: request.endpoint.clone(),
                role: request.role,
                auth: request.auth.clone(),
                credential: request.credential.cloned(),
                trust: request.trust.cloned(),
            },
        };
        let (challenge, accepted_binding) = match (&self.peer, request.trust) {
            (FakePeer::Ftps(check), binding) => {
                if let Some(binding) = binding {
                    let matches_pin = matches!(
                        binding, TrustBinding::CertificatePin(pin)
                            if pin.fingerprint_sha256 == check.identity.fingerprint_sha256
                    );
                    if !matches_pin {
                        return Err(ProviderError::TrustChanged);
                    }
                }
                if !check.acceptable() {
                    return Err(ProviderError::TrustInvalid);
                }
                if binding.is_some() || check.trusted_without_pin() {
                    return session
                        .login(credentials, step)
                        .map(ConnectOutcome::Connected);
                }
                (
                    TrustChallenge::CertificatePin(Box::new(check.clone())),
                    TrustBinding::CertificatePin(check.identity.clone()),
                )
            }
            (FakePeer::Sftp { revoked: true, .. }, _) => {
                return Err(ProviderError::TrustRevoked);
            }
            (FakePeer::Sftp { known_hosts, .. }, binding) => {
                if let Some(binding) = binding
                    && !matches!(binding, TrustBinding::KnownHosts(expected)
                        if Some(expected) == known_hosts.as_ref())
                {
                    return Err(ProviderError::TrustChanged);
                }
                if known_hosts.is_some() {
                    session.identity.trust = known_hosts.clone().map(TrustBinding::KnownHosts);
                    return session
                        .login(credentials, step)
                        .map(ConnectOutcome::Connected);
                }
                (
                    TrustChallenge::HostKey {
                        fingerprint_sha256: [3; 32],
                    },
                    TrustBinding::KnownHosts(KnownHostsRef("fixture-approved".into())),
                )
            }
        };
        session.identity.trust = Some(accepted_binding);
        Ok(ConnectOutcome::Waiting {
            challenge,
            pending: Box::new(FakePending(session)),
        })
    }

    fn review(&self, _: &ReviewRequest<'_>, step: &Step<'_>) -> Result<CertificateCheck> {
        step.check()?;
        match &self.peer {
            FakePeer::Ftps(check) => Ok(check.clone()),
            FakePeer::Sftp { .. } => Err(ProviderError::Unsupported),
        }
    }
}

struct FakePending(FakeSession);

impl PendingConnect for FakePending {
    fn accept(
        self: Box<Self>,
        credentials: &dyn CredentialSource,
        step: &Step<'_>,
    ) -> Result<Box<dyn Session>> {
        self.0.login(credentials, step)
    }
}

struct FakeSession {
    files: Arc<Mutex<BTreeMap<BytePath, Node>>>,
    identity: SessionIdentity,
    listings: Arc<AtomicUsize>,
    login_attempts: Arc<AtomicUsize>,
    mutation_reply: FakeReply,
    confirm_upload_size: bool,
}

impl FakeSession {
    fn login(
        self,
        credentials: &dyn CredentialSource,
        step: &Step<'_>,
    ) -> Result<Box<dyn Session>> {
        step.check()?;
        if self.identity.auth.kind == CredentialKind::Password {
            let handle = self
                .identity
                .credential
                .as_ref()
                .ok_or(ProviderError::SecretMissing)?;
            let password = credentials.password(handle, step)?;
            step.check()?;
            self.login_attempts.fetch_add(1, Ordering::Relaxed);
            if password.expose_bytes() != PASSWORD {
                return Err(ProviderError::AuthFailed);
            }
        } else {
            self.login_attempts.fetch_add(1, Ordering::Relaxed);
        }
        Ok(Box::new(self))
    }
}

fn lookup<'a>(files: &'a BTreeMap<BytePath, Node>, path: &BytePath) -> Result<&'a Node> {
    match files.get(path) {
        Some(Node::Failure(code)) => Err(*code),
        Some(node) => Ok(node),
        None => Err(ProviderError::NotFound),
    }
}

fn directory(files: &BTreeMap<BytePath, Node>, path: &BytePath) -> Result<()> {
    match lookup(files, path)? {
        Node::Directory => Ok(()),
        _ => Err(ProviderError::Argument),
    }
}

fn new_path(files: &BTreeMap<BytePath, Node>, path: &BytePath) -> Result<()> {
    let parent = parent(path).ok_or(ProviderError::Argument)?;
    directory(files, &parent)?;
    if files.contains_key(path) {
        return Err(ProviderError::Exists);
    }
    Ok(())
}

impl Session for FakeSession {
    fn identity(&self) -> &SessionIdentity {
        &self.identity
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            read: true,
            write: true,
            mkdir: true,
            delete: true,
            atomic_rename: true,
            no_clobber_rename: true,
            download_resume: true,
        }
    }

    fn capabilities_at(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Capabilities> {
        step.check()?;
        Ok(Capabilities {
            delete: path.as_bytes() != b"/",
            ..self.capabilities()
        })
    }

    fn list(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Box<dyn Listing>> {
        step.check()?;
        let files = self.files.lock().unwrap();
        directory(&files, path)?;
        self.listings.fetch_add(1, Ordering::Relaxed);
        let entries = files
            .iter()
            .filter(|(name, _)| parent(name).as_ref() == Some(path))
            .map(|(path, node)| {
                let name = path.as_bytes().rsplit(|&byte| byte == b'/').next().unwrap();
                Ok(ListingEntry {
                    name: ByteName::new(name.to_vec())?,
                    meta: node.metadata()?,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Box::new(FakeListing(Some(entries))))
    }

    fn stat(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Metadata> {
        step.check()?;
        lookup(&self.files.lock().unwrap(), path)?.metadata()
    }

    fn mkdir(&mut self, path: &BytePath, step: &Step<'_>) -> Result<()> {
        step.check()?;
        let mut files = self.files.lock().unwrap();
        new_path(&files, path)?;
        files.insert(path.clone(), Node::Directory);
        drop(files);
        self.mutation_reply.wait(step)
    }

    fn rename(
        &mut self,
        from: &BytePath,
        to: &BytePath,
        mode: RenameMode,
        step: &Step<'_>,
    ) -> Result<RenameOutcome> {
        step.check()?;
        if mode == RenameMode::Plain {
            return Ok(RenameOutcome::Unsupported);
        }
        let mut files = self.files.lock().unwrap();
        match lookup(&files, from)? {
            Node::File(_) => {}
            _ => return Ok(RenameOutcome::Unsupported),
        }
        match new_path(&files, to) {
            Err(ProviderError::Exists) if mode == RenameMode::NoClobber => {
                return Ok(RenameOutcome::TargetExists);
            }
            Err(ProviderError::Exists) if matches!(lookup(&files, to)?, Node::File(_)) => {}
            result => result?,
        }
        let node = files.remove(from).unwrap();
        files.insert(to.clone(), node);
        drop(files);
        Ok(match self.mutation_reply.wait(step) {
            Ok(()) => RenameOutcome::Renamed,
            Err(_) => RenameOutcome::Unknown,
        })
    }

    fn delete(&mut self, path: &BytePath, step: &Step<'_>) -> Result<DeleteOutcome> {
        step.check()?;
        if path.as_bytes() == b"/" {
            return Err(ProviderError::Permission);
        }
        let mut files = self.files.lock().unwrap();
        lookup(&files, path)?;
        if files.keys().any(|name| parent(name).as_ref() == Some(path)) {
            return Err(ProviderError::NotEmpty);
        }
        files.remove(path);
        drop(files);
        Ok(match self.mutation_reply.wait(step) {
            Ok(()) => DeleteOutcome::Deleted,
            Err(_) => DeleteOutcome::Unknown,
        })
    }

    fn read(
        &mut self,
        path: &BytePath,
        extent: ReadExtent,
        sink: &mut (dyn Write + Send),
        step: &Step<'_>,
    ) -> Result<ReadCompletion> {
        step.check()?;
        let files = self.files.lock().unwrap();
        let Node::File(bytes) = lookup(&files, path)? else {
            return Err(ProviderError::Argument);
        };
        let offset = match extent {
            ReadExtent::Full => 0,
            ReadExtent::OffsetToEof(offset) => {
                usize::try_from(offset).map_err(|_| ProviderError::Argument)?
            }
        };
        let bytes = bytes.get(offset..).ok_or(ProviderError::Argument)?;
        sink.write_all(bytes).map_err(|_| ProviderError::Io)?;
        Ok(ReadCompletion {
            bytes: bytes.len() as u64,
        })
    }

    fn write_temporary(
        &mut self,
        path: &BytePath,
        source: &mut (dyn Read + Send),
        step: &Step<'_>,
    ) -> Result<WriteCompletion> {
        step.check()?;
        let mut bytes = Vec::new();
        source
            .read_to_end(&mut bytes)
            .map_err(|_| ProviderError::Io)?;
        step.check()?;
        let mut files = self.files.lock().unwrap();
        new_path(&files, path)?;
        let count = bytes.len() as u64;
        let node = Node::File(bytes);
        files.insert(path.clone(), node);
        let mut temporary = lookup(&files, path)?.metadata()?;
        if !self.confirm_upload_size {
            temporary.size = None;
        }
        WriteCompletion::from_confirmed_stat(count, temporary)
    }

    fn close(self: Box<Self>, step: &Step<'_>) -> Result<()> {
        step.check()
    }
}

struct FakeListing(Option<VecDeque<ListingEntry>>);

impl Listing for FakeListing {
    fn next_page(&mut self, budget: PageBudget, step: &Step<'_>) -> Result<ListingPage> {
        let Some(mut remaining) = self.0.take() else {
            return ListingPage::new(Vec::new(), false);
        };
        step.check()?;
        if budget.entries == 0 {
            return Err(ProviderError::Argument);
        }
        let mut entries = Vec::new();
        let mut bytes_left = budget.encoded_bytes;
        while let Some(entry) = remaining.front() {
            if entries.len() == budget.entries {
                break;
            }
            let cost = entry.encoded_len()? + usize::from(!entries.is_empty());
            if cost > bytes_left {
                if entries.is_empty() {
                    return Err(ProviderError::Protocol);
                }
                break;
            }
            entries.push(remaining.pop_front().unwrap());
            bytes_left -= cost;
        }
        let page = ListingPage::new(entries, !remaining.is_empty())?;
        self.0 = page.more().then_some(remaining);
        Ok(page)
    }
}
