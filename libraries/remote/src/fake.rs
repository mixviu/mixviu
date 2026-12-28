// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! In-memory fixture, linked only into this crate's test binary.

use std::{
    collections::{BTreeMap, VecDeque},
    io::{Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use crate::*;

#[derive(Clone)]
enum Node {
    Directory,
    File(Vec<u8>),
    Failure(ErrorCode),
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

pub(crate) struct FakeProvider {
    scheme: &'static str,
    files: Arc<Mutex<BTreeMap<BytePath, Node>>>,
    pub login_attempts: Arc<AtomicUsize>,
    pub listings: Arc<AtomicUsize>,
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
            (path(b"/refused"), Node::Failure(ErrorCode::RemoteRefused)),
            (path(b"/denied"), Node::Failure(ErrorCode::Permission)),
            (path(b"/broken"), Node::Failure(ErrorCode::Protocol)),
        ]);
        Self {
            scheme,
            files: Arc::new(Mutex::new(files)),
            login_attempts: Arc::new(AtomicUsize::new(0)),
            listings: Arc::new(AtomicUsize::new(0)),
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

fn certificate(octet: u8) -> CertificateIdentity {
    CertificateIdentity {
        fingerprint_sha256: [octet; 32],
        subject: "files.example.org".into(),
        names: vec!["files.example.org".into()],
        valid_from_utc: "2026-01-01T00:00:00Z".into(),
        valid_until_utc: "2027-01-01T00:00:00Z".into(),
    }
}

fn new_certificate() -> CertificateCheck {
    CertificateCheck {
        identity: certificate(2),
        signature_ok: true,
        dates_ok: true,
        names_match_host: true,
        publicly_trusted: false,
    }
}

impl Provider for FakeProvider {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            scheme: self.scheme,
            label: "Fixture provider",
            default_port: 21,
            credential_kinds: &[CredentialKind::Password, CredentialKind::AgentKey],
        }
    }

    fn connect(&self, request: &ConnectRequest<'_>, step: &Step<'_>) -> Result<ConnectOutcome> {
        step.check()?;
        let session = FakeSession {
            files: Arc::clone(&self.files),
            listings: Arc::clone(&self.listings),
            identity: SessionIdentity {
                scheme: self.scheme,
                endpoint: request.endpoint.clone(),
                role: request.role,
                auth: request.auth.clone(),
                credential: request.credential.cloned(),
                trust: request.trust.cloned(),
            },
        };
        match request.trust.map(|trust| trust.0.as_str()) {
            Some("old-pin") => Err(ErrorCode::TrustChanged),
            Some("current-pin") => {
                self.login_attempts.fetch_add(1, Ordering::Relaxed);
                Ok(ConnectOutcome::Connected(Box::new(session)))
            }
            _ => {
                let challenge = match request.auth.kind {
                    CredentialKind::Password => {
                        TrustChallenge::CertificatePin(Box::new(new_certificate()))
                    }
                    CredentialKind::AgentKey | CredentialKind::KeyFile => TrustChallenge::HostKey {
                        fingerprint_sha256: [3; 32],
                    },
                };
                Ok(ConnectOutcome::Waiting {
                    challenge,
                    pending: Box::new(FakePending {
                        session,
                        login_attempts: Arc::clone(&self.login_attempts),
                    }),
                })
            }
        }
    }

    fn review(&self, request: &ReviewRequest<'_>, step: &Step<'_>) -> Result<TrustReplacement> {
        step.check()?;
        if request.trust.0 != "old-pin" {
            return Err(ErrorCode::Stale);
        }
        Ok(TrustReplacement {
            old: certificate(1),
            new: new_certificate(),
            names_match_old: true,
            old_expired_or_near: true,
        })
    }
}

struct FakePending {
    session: FakeSession,
    login_attempts: Arc<AtomicUsize>,
}

impl PendingConnect for FakePending {
    fn accept(self: Box<Self>, step: &Step<'_>) -> Result<Box<dyn Session>> {
        step.check()?;
        self.login_attempts.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(self.session))
    }
}

struct FakeSession {
    files: Arc<Mutex<BTreeMap<BytePath, Node>>>,
    identity: SessionIdentity,
    listings: Arc<AtomicUsize>,
}

fn lookup<'a>(files: &'a BTreeMap<BytePath, Node>, path: &BytePath) -> Result<&'a Node> {
    match files.get(path) {
        Some(Node::Failure(code)) => Err(*code),
        Some(node) => Ok(node),
        None => Err(ErrorCode::NotFound),
    }
}

fn directory(files: &BTreeMap<BytePath, Node>, path: &BytePath) -> Result<()> {
    match lookup(files, path)? {
        Node::Directory => Ok(()),
        _ => Err(ErrorCode::Argument),
    }
}

fn new_path(files: &BTreeMap<BytePath, Node>, path: &BytePath) -> Result<()> {
    let parent = parent(path).ok_or(ErrorCode::Argument)?;
    directory(files, &parent)?;
    if files.contains_key(path) {
        return Err(ErrorCode::Exists);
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
            ..Capabilities::default()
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
        Ok(Box::new(FakeListing(entries)))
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
        Ok(())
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
            Err(ErrorCode::Exists) if mode == RenameMode::NoClobber => {
                return Ok(RenameOutcome::TargetExists);
            }
            Err(ErrorCode::Exists) if matches!(lookup(&files, to)?, Node::File(_)) => {}
            result => result?,
        }
        let node = files.remove(from).unwrap();
        files.insert(to.clone(), node);
        Ok(RenameOutcome::Renamed)
    }

    fn delete(&mut self, path: &BytePath, step: &Step<'_>) -> Result<()> {
        step.check()?;
        if path.as_bytes() == b"/" {
            return Err(ErrorCode::Permission);
        }
        let mut files = self.files.lock().unwrap();
        lookup(&files, path)?;
        if files.keys().any(|name| parent(name).as_ref() == Some(path)) {
            return Err(ErrorCode::NotEmpty);
        }
        files.remove(path);
        Ok(())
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
            return Err(ErrorCode::Argument);
        };
        let offset = match extent {
            ReadExtent::Full => 0,
            ReadExtent::OffsetToEof(offset) => {
                usize::try_from(offset).map_err(|_| ErrorCode::Argument)?
            }
        };
        let bytes = bytes.get(offset..).ok_or(ErrorCode::Argument)?;
        sink.write_all(bytes).map_err(|_| ErrorCode::Io)?;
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
        source.read_to_end(&mut bytes).map_err(|_| ErrorCode::Io)?;
        step.check()?;
        let mut files = self.files.lock().unwrap();
        new_path(&files, path)?;
        let count = bytes.len() as u64;
        let node = Node::File(bytes);
        let temporary = node.metadata()?;
        files.insert(path.clone(), node);
        Ok(WriteCompletion {
            bytes: count,
            temporary,
        })
    }

    fn close(self: Box<Self>, step: &Step<'_>) -> Result<()> {
        step.check()
    }
}

struct FakeListing(VecDeque<ListingEntry>);

impl Listing for FakeListing {
    fn next_page(&mut self, budget: PageBudget, step: &Step<'_>) -> Result<ListingPage> {
        step.check()?;
        if budget.entries == 0 {
            return Err(ErrorCode::Argument);
        }
        let mut entries = Vec::new();
        let mut bytes_left = budget.encoded_bytes;
        while let Some(entry) = self.0.front() {
            if entries.len() == budget.entries {
                break;
            }
            let cost = serde_json::to_vec(entry).unwrap().len() + usize::from(!entries.is_empty());
            if cost > bytes_left {
                if entries.is_empty() {
                    return Err(ErrorCode::Protocol);
                }
                break;
            }
            entries.push(self.0.pop_front().unwrap());
            bytes_left -= cost;
        }
        Ok(ListingPage {
            entries,
            more: !self.0.is_empty(),
        })
    }
}
