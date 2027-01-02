// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! In-memory fixture for native provider, service and queue tests.

use std::{
    collections::{BTreeMap, VecDeque},
    io::{Read, Write},
    path::{Path, PathBuf},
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
    Sftp(FakeSsh),
}

impl FakePeer {
    fn credential_kinds(&self) -> &'static [CredentialKind] {
        match self {
            Self::Ftps(_) => &[CredentialKind::Password],
            Self::Sftp(_) => &[CredentialKind::AgentKey, CredentialKind::KeyFile],
        }
    }
}

/// Simulates the OpenSSH child and its known_hosts entry.
pub struct FakeSsh {
    pub host_key: HostKeyIdentity,
    pub options: KnownHostsOptions,
    pub known_hosts: Option<KnownHostsRef>,
    pub revoked: bool,
}

impl Default for FakeSsh {
    fn default() -> Self {
        Self {
            host_key: HostKeyIdentity {
                key_type: "ssh-ed25519".into(),
                fingerprint_sha256: [3; 32],
            },
            options: KnownHostsOptions::default(),
            known_hosts: None,
            revoked: false,
        }
    }
}

impl FakeSsh {
    fn strict(&self, options: Option<&KnownHostsOptions>) -> Result<Option<KnownHostsRef>> {
        if self.revoked {
            return Err(ProviderError::TrustRevoked);
        }
        if let Some(entry) = &self.known_hosts {
            if options.unwrap_or(&self.options) != &entry.options
                || self.host_key != entry.accepted_key
            {
                return Err(ProviderError::TrustChanged);
            }
        } else if options.is_some() {
            return Err(ProviderError::TrustChanged);
        }
        Ok(self.known_hosts.clone())
    }

    fn enrol(
        &mut self,
        options: KnownHostsOptions,
        approved: &HostKeyIdentity,
    ) -> Result<KnownHostsRef> {
        if self.revoked {
            return Err(ProviderError::TrustRevoked);
        }
        // The bound askpass exchange still has to represent the approved peer.
        if &self.host_key != approved {
            return Err(ProviderError::TrustChanged);
        }
        if self.known_hosts.is_some() {
            return self
                .strict(Some(&options))?
                .ok_or(ProviderError::TrustChanged);
        }
        let entry = KnownHostsRef {
            options,
            accepted_key: approved.clone(),
        };
        self.known_hosts = Some(entry.clone());
        Ok(entry)
    }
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
    peer: Arc<Mutex<FakePeer>>,
    pub mutation_reply: FakeReply,
    pub confirm_upload_size: bool,
    pub plain_rename_only: bool,
    /// Number of working sessions to disconnect before their first call.
    pub dead_sessions: Arc<AtomicUsize>,
    /// Optional fixture-owned file and call journal across service restarts.
    pub fixture_root: Option<PathBuf>,
    pub refuse_plain_replacement: bool,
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
            peer: Arc::new(Mutex::new(FakePeer::Ftps(Self::certificate()))),
            mutation_reply: FakeReply::Received,
            confirm_upload_size: true,
            plain_rename_only: false,
            dead_sessions: Arc::default(),
            fixture_root: None,
            refuse_plain_replacement: false,
        }
    }

    pub fn set_peer(&self, peer: FakePeer) {
        *self.peer.lock().unwrap() = peer;
    }

    pub fn attach_state(&mut self, root: &Path) -> Result<()> {
        match std::fs::read(root.join("files.json")) {
            Ok(data) => {
                let saved: Vec<(BytePath, Option<Vec<u8>>)> =
                    serde_json::from_slice(&data).map_err(|_| ProviderError::Io)?;
                let mut files = self.files.lock().unwrap();
                files.retain(|_, node| matches!(node, Node::Failure(_)));
                for (path, bytes) in saved {
                    files.insert(path, bytes.map_or(Node::Directory, Node::File));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ProviderError::Io),
        }
        self.fixture_root = Some(root.into());
        Ok(())
    }

    pub fn certificate() -> CertificateCheck {
        CertificateCheck {
            identity: CertificateIdentity {
                fingerprint_sha256: [2; 32],
                subject: "files.example.org".into(),
                names: vec!["files.example.org".into()],
                valid_from_utc: "2026-01-01T00:00:00Z".parse().unwrap(),
                valid_until_utc: "2027-01-01T00:00:00Z".parse().unwrap(),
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

fn check_certificate(check: &CertificateCheck, pin: Option<&CertificateIdentity>) -> Result<()> {
    if pin.is_some_and(|pin| pin.fingerprint_sha256 != check.identity.fingerprint_sha256) {
        return Err(ProviderError::TrustChanged);
    }
    if !check.acceptable() {
        return Err(ProviderError::TrustInvalid);
    }
    Ok(())
}

impl Provider for FakeProvider {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            scheme: self.scheme,
            label: "Fixture provider",
            default_port: 21,
            credential_kinds: self.peer.lock().unwrap().credential_kinds(),
        }
    }

    fn connect(
        &self,
        request: &ConnectRequest<'_>,
        credentials: &dyn CredentialSource,
        step: &Step<'_>,
    ) -> Result<ConnectOutcome> {
        step.check()?;
        let peer = self.peer.lock().unwrap();
        if !peer.credential_kinds().contains(&request.auth.kind) {
            return Err(ProviderError::Unsupported);
        }
        let mut session = FakeSession {
            files: Arc::clone(&self.files),
            listings: Arc::clone(&self.listings),
            login_attempts: Arc::clone(&self.login_attempts),
            mutation_reply: self.mutation_reply,
            confirm_upload_size: self.confirm_upload_size,
            plain_rename_only: self.plain_rename_only,
            dead_sessions: Arc::clone(&self.dead_sessions),
            disconnected: false,
            fixture_root: self.fixture_root.clone(),
            refuse_plain_replacement: self.refuse_plain_replacement,
            identity: SessionIdentity {
                scheme: self.scheme,
                endpoint: request.endpoint.clone(),
                role: request.role,
                auth: request.auth.clone(),
                credential: request.credential.cloned(),
                trust: request.trust.cloned(),
            },
        };
        session.check(step)?;
        let (challenge, ssh_options) = match (&*peer, request.trust) {
            (FakePeer::Ftps(check), binding) => {
                let pin = match binding {
                    Some(TrustBinding::CertificatePin(pin)) => Some(pin),
                    None => None,
                    _ => return Err(ProviderError::TrustChanged),
                };
                check_certificate(check, pin)?;
                if pin.is_none() && !check.trusted_without_pin() {
                    (
                        Some(TrustChallenge::CertificatePin(Box::new(check.clone()))),
                        None,
                    )
                } else {
                    (None, None)
                }
            }
            (FakePeer::Sftp(ssh), binding) => {
                let options = match binding {
                    Some(TrustBinding::KnownHosts(entry)) => Some(&entry.options),
                    None => None,
                    _ => return Err(ProviderError::TrustChanged),
                };
                if let Some(entry) = ssh.strict(options)? {
                    session.identity.trust = options.map(|_| TrustBinding::KnownHosts(entry));
                    (None, None)
                } else {
                    (
                        Some(TrustChallenge::HostKey(ssh.host_key.clone())),
                        Some(ssh.options.clone()),
                    )
                }
            }
        };
        drop(peer);
        match challenge {
            Some(challenge) => Ok(ConnectOutcome::Waiting {
                pending: Box::new(FakePending {
                    session,
                    peer: Arc::clone(&self.peer),
                    challenge: challenge.clone(),
                    ssh_options,
                }),
                challenge,
            }),
            None => session
                .login(credentials, step)
                .map(ConnectOutcome::Connected),
        }
    }

    fn review(&self, _: &ReviewRequest<'_>, step: &Step<'_>) -> Result<CertificateCheck> {
        step.check()?;
        match &*self.peer.lock().unwrap() {
            FakePeer::Ftps(check) => Ok(check.clone()),
            FakePeer::Sftp(_) => Err(ProviderError::Unsupported),
        }
    }
}

struct FakePending {
    session: FakeSession,
    peer: Arc<Mutex<FakePeer>>,
    challenge: TrustChallenge,
    ssh_options: Option<KnownHostsOptions>,
}

impl PendingConnect for FakePending {
    fn accept(
        mut self: Box<Self>,
        credentials: &dyn CredentialSource,
        step: &Step<'_>,
    ) -> Result<Box<dyn Session>> {
        step.check()?;
        let binding = match (
            &mut *self.peer.lock().unwrap(),
            self.challenge,
            self.ssh_options,
        ) {
            (FakePeer::Ftps(check), TrustChallenge::CertificatePin(approved), None) => {
                check_certificate(check, Some(&approved.identity))?;
                TrustBinding::CertificatePin(approved.identity)
            }
            (FakePeer::Sftp(ssh), TrustChallenge::HostKey(approved), Some(options)) => {
                let entry = ssh.enrol(options, &approved)?;
                ssh.strict(Some(&entry.options))?;
                TrustBinding::KnownHosts(entry)
            }
            _ => return Err(ProviderError::TrustChanged),
        };
        self.session.identity.trust = Some(binding);
        self.session.login(credentials, step)
    }
}

struct FakeSession {
    files: Arc<Mutex<BTreeMap<BytePath, Node>>>,
    identity: SessionIdentity,
    listings: Arc<AtomicUsize>,
    login_attempts: Arc<AtomicUsize>,
    mutation_reply: FakeReply,
    confirm_upload_size: bool,
    plain_rename_only: bool,
    dead_sessions: Arc<AtomicUsize>,
    disconnected: bool,
    fixture_root: Option<PathBuf>,
    refuse_plain_replacement: bool,
}

impl FakeSession {
    fn login(
        mut self,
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
        self.disconnected = self
            .dead_sessions
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                count.checked_sub(1)
            })
            .is_ok();
        Ok(Box::new(self))
    }

    fn check(&self, step: &Step<'_>) -> Result<()> {
        if let Some(root) = &self.fixture_root
            && root.join("offline").exists()
        {
            self.record("offline", &path(b"/"))?;
            return Err(ProviderError::Unavailable);
        }
        if self.disconnected {
            return Err(ProviderError::Disconnected);
        }
        step.check()
    }

    fn record(&self, action: &str, path: &BytePath) -> Result<()> {
        let Some(root) = &self.fixture_root else {
            return Ok(());
        };
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(root.join("calls"))
            .map_err(|_| ProviderError::Io)?;
        writeln!(
            log,
            "{action} {}",
            serde_json::to_string(path).map_err(|_| ProviderError::Io)?
        )
        .map_err(|_| ProviderError::Io)
    }

    fn persist(&self, files: &BTreeMap<BytePath, Node>) -> Result<()> {
        let Some(root) = &self.fixture_root else {
            return Ok(());
        };
        let rows = files
            .iter()
            .filter_map(|(path, node)| match node {
                Node::File(bytes) => Some((path, Some(bytes))),
                Node::Directory => Some((path, None)),
                Node::Failure(_) => None,
            })
            .collect::<Vec<_>>();
        let temporary = root.join("files.new");
        let mut file = std::fs::File::create(&temporary).map_err(|_| ProviderError::Io)?;
        serde_json::to_writer(&mut file, &rows).map_err(|_| ProviderError::Io)?;
        file.sync_all().map_err(|_| ProviderError::Io)?;
        std::fs::rename(temporary, root.join("files.json")).map_err(|_| ProviderError::Io)
    }

    fn stat_node(&self, node: &Node) -> Result<Metadata> {
        let mut metadata = node.metadata()?;
        if self.fixture_root.is_some() && metadata.kind == Some(EntryType::File) {
            metadata.mtime_utc = Some("2026-12-28T08:00:00Z".parse().unwrap());
        }
        Ok(metadata)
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

fn rename_file(
    files: &mut BTreeMap<BytePath, Node>,
    from: &BytePath,
    to: &BytePath,
    mode: RenameMode,
) -> RenameOutcome {
    let source_is_file = match lookup(files, from) {
        Ok(node) => matches!(node, Node::File(_)),
        Err(ProviderError::NotFound) => return RenameOutcome::NotFound,
        Err(ProviderError::Permission) => return RenameOutcome::PermissionDenied,
        Err(ProviderError::Protocol) => return RenameOutcome::Unknown,
        Err(_) => return RenameOutcome::Refused,
    };
    let mut prefix = from.as_bytes().to_vec();
    prefix.push(b'/');
    if from.as_bytes() == b"/" || to.as_bytes().starts_with(&prefix) {
        return RenameOutcome::Refused;
    }
    match new_path(files, to) {
        Ok(()) => {}
        Err(ProviderError::Exists) if mode == RenameMode::NoClobber => {
            return RenameOutcome::TargetExists;
        }
        Err(ProviderError::Exists)
            if source_is_file && matches!(lookup(files, to), Ok(Node::File(_))) => {}
        Err(ProviderError::Permission) => return RenameOutcome::PermissionDenied,
        Err(ProviderError::Protocol) => return RenameOutcome::Unknown,
        Err(_) => return RenameOutcome::Refused,
    }
    let children: Result<Vec<_>> = files
        .keys()
        .filter(|path| path.as_bytes().starts_with(&prefix))
        .map(|old| {
            let mut moved = to.as_bytes().to_vec();
            moved.extend_from_slice(&old.as_bytes()[from.as_bytes().len()..]);
            Ok((old.clone(), BytePath::new(moved)?))
        })
        .collect();
    let Ok(children) = children else {
        return RenameOutcome::Refused;
    };
    let node = files.remove(from).unwrap();
    files.insert(to.clone(), node);
    for (old, moved) in children {
        let node = files.remove(&old).unwrap();
        files.insert(moved, node);
    }
    RenameOutcome::Renamed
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
            atomic_rename: !self.plain_rename_only,
            no_clobber_rename: !self.plain_rename_only,
            download_resume: true,
        }
    }

    fn capabilities_at(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Capabilities> {
        self.check(step)?;
        Ok(Capabilities {
            delete: path.as_bytes() != b"/",
            ..self.capabilities()
        })
    }

    fn list(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Box<dyn Listing>> {
        self.check(step)?;
        let files = self.files.lock().unwrap();
        directory(&files, path)?;
        self.listings.fetch_add(1, Ordering::Relaxed);
        let omit_kind = self
            .fixture_root
            .as_ref()
            .is_some_and(|root| root.join("omit-list-kind").exists());
        let entries = files
            .iter()
            .filter(|(name, _)| parent(name).as_ref() == Some(path))
            .map(|(path, node)| {
                let name = path.as_bytes().rsplit(|&byte| byte == b'/').next().unwrap();
                let mut meta = node.metadata()?;
                if omit_kind {
                    meta.kind = None;
                }
                Ok(ListingEntry {
                    name: ByteName::new(name.to_vec())?,
                    meta,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Box::new(FakeListing(Some(entries))))
    }

    fn stat(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Metadata> {
        self.check(step)?;
        self.record("stat", path)?;
        let mut meta = self.stat_node(lookup(&self.files.lock().unwrap(), path)?)?;
        if self.fixture_root.as_ref().is_some_and(|root| {
            std::fs::read(root.join("omit-stat-kind")).is_ok_and(|p| p == path.as_bytes())
        }) {
            meta.kind = None;
        }
        Ok(meta)
    }

    fn mkdir(&mut self, path: &BytePath, step: &Step<'_>) -> Result<MkdirOutcome> {
        self.check(step)?;
        let mut files = self.files.lock().unwrap();
        self.record("mkdir", path)?;
        new_path(&files, path)?;
        files.insert(path.clone(), Node::Directory);
        self.persist(&files)?;
        drop(files);
        Ok(match self.mutation_reply.wait(step) {
            Ok(()) => MkdirOutcome::Created,
            Err(_) => MkdirOutcome::Unknown,
        })
    }

    fn rename(
        &mut self,
        from: &BytePath,
        to: &BytePath,
        mode: RenameMode,
        step: &Step<'_>,
    ) -> Result<RenameOutcome> {
        self.check(step)?;
        if self.plain_rename_only && mode != RenameMode::Plain {
            return Ok(RenameOutcome::Unsupported);
        }
        self.record("rename", to)?;
        let mut files = self.files.lock().unwrap();
        if let Some(root) = &self.fixture_root
            && root.join("refuse-after-delete").exists()
            && !files.contains_key(to)
        {
            std::fs::write(root.join("offline"), "").map_err(|_| ProviderError::Io)?;
            return Ok(RenameOutcome::Refused);
        }
        let reply =
            if self.refuse_plain_replacement && mode == RenameMode::Plain && files.contains_key(to)
            {
                RenameOutcome::Refused
            } else {
                rename_file(&mut files, from, to, mode)
            };
        if reply == RenameOutcome::Renamed {
            self.persist(&files)?;
        }
        drop(files);
        Ok(match self.mutation_reply.wait(step) {
            Ok(()) => reply,
            Err(_) => RenameOutcome::Unknown,
        })
    }

    fn delete(&mut self, path: &BytePath, step: &Step<'_>) -> Result<DeleteOutcome> {
        self.check(step)?;
        if path.as_bytes() == b"/" {
            return Err(ProviderError::Permission);
        }
        let mut files = self.files.lock().unwrap();
        self.record("delete", path)?;
        lookup(&files, path)?;
        if files.keys().any(|name| parent(name).as_ref() == Some(path)) {
            return Err(ProviderError::NotEmpty);
        }
        files.remove(path);
        self.persist(&files)?;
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
        self.check(step)?;
        self.record("read", path)?;
        let bytes = {
            let files = self.files.lock().unwrap();
            let Node::File(bytes) = lookup(&files, path)? else {
                return Err(ProviderError::Argument);
            };
            bytes.clone()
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
        self.check(step)?;
        self.record("upload", path)?;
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
        self.persist(&files)?;
        let mut temporary = self.stat_node(lookup(&files, path)?)?;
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
            return Err(ProviderError::Disconnected);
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
        self.0 = Some(remaining);
        Ok(page)
    }
}
