// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Explicit FTPS using the native remote provider seam.

mod certificate;
mod codec;
#[cfg(test)]
mod tests;
mod wire;

use std::{
    io::{Read, Write},
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use rustls::RootCertStore;

use crate::{
    BytePath, Capabilities, CertificateCheck, CertificateIdentity, ConnectOutcome, ConnectRequest,
    CredentialKind, CredentialSource, DeleteOutcome, Descriptor, EntryType, Listing, ListingEntry,
    ListingPage, Metadata, MkdirOutcome, PageBudget, PendingConnect, Provider, ProviderError,
    ReadCompletion, ReadExtent, RenameMode, RenameOutcome, Result, ReviewRequest, Session,
    SessionIdentity, Step, TrustBinding, TrustChallenge, WriteCompletion,
};

use certificate::Tls;
use codec::{MAX_LINE, Reply, ReplyParser};
use wire::{HandshakeError, Lines, Wire};

const DESCRIPTOR: Descriptor = Descriptor {
    scheme: "ftps",
    label: "FTP over TLS",
    default_port: 21,
    credential_kinds: &[CredentialKind::Password],
};
const LIST_LIMIT: usize = 64 * 1024 * 1024;
const STAT_SCAN_LIMIT: usize = 100_000;

/// Native explicit FTPS. Register this provider for the service profile.
pub struct FtpsProvider {
    roots: Arc<RootCertStore>,
}

impl Default for FtpsProvider {
    fn default() -> Self {
        Self {
            roots: Arc::new(RootCertStore::from_iter(
                webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
            )),
        }
    }
}

impl FtpsProvider {
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn with_fixture_roots(roots: RootCertStore) -> Self {
        Self {
            roots: Arc::new(roots),
        }
    }
}

impl Provider for FtpsProvider {
    fn descriptor(&self) -> Descriptor {
        DESCRIPTOR
    }

    fn connect(
        &self,
        request: &ConnectRequest<'_>,
        credentials: &dyn CredentialSource,
        step: &Step<'_>,
    ) -> Result<ConnectOutcome> {
        if request.auth.kind != CredentialKind::Password
            || request.auth.profile_ref.is_some()
            || request.endpoint.user.is_empty()
            || request.endpoint.user.len() > 4096
            || !codec::valid_arg(request.endpoint.user.as_bytes())
        {
            return Err(ProviderError::Argument);
        }
        let pin = match request.trust {
            Some(TrustBinding::CertificatePin(pin)) => Some(pin),
            Some(_) => return Err(ProviderError::Argument),
            None => None,
        };
        let credential = request.credential.ok_or(ProviderError::SecretMissing)?;
        let endpoint = request.endpoint;
        let (control, handshake) = Control::negotiate(
            &endpoint.host,
            endpoint.port,
            pin,
            self.roots.clone(),
            false,
            step,
        )?;
        handshake?;
        let check = control.tls.check()?;
        let identity = SessionIdentity {
            scheme: DESCRIPTOR.scheme,
            endpoint: endpoint.clone(),
            role: request.role,
            auth: request.auth.clone(),
            credential: Some(credential.clone()),
            trust: request.trust.cloned(),
        };
        if pin.is_none() && !check.trusted_without_pin() {
            let pending = Pending {
                identity,
                pin: check.identity.clone(),
                roots: self.roots.clone(),
                version: control.tls.version,
            };
            drop(control);
            return Ok(ConnectOutcome::Waiting {
                challenge: TrustChallenge::CertificatePin(Box::new(check)),
                pending: Box::new(pending),
            });
        }
        login(control, identity, credentials, step).map(ConnectOutcome::Connected)
    }

    fn review(&self, request: &ReviewRequest<'_>, step: &Step<'_>) -> Result<CertificateCheck> {
        let (control, handshake) = Control::negotiate(
            request.host,
            request.port,
            Some(request.pin),
            self.roots.clone(),
            true,
            step,
        )?;
        match handshake {
            Ok(()) => control.tls.check(),
            Err(ProviderError::TrustInvalid) if control.tls.rejection().is_some() => {
                control.tls.check()
            }
            Err(error) => Err(error),
        }
    }
}

struct Pending {
    identity: SessionIdentity,
    pin: CertificateIdentity,
    roots: Arc<RootCertStore>,
    version: &'static rustls::SupportedProtocolVersion,
}

impl PendingConnect for Pending {
    fn accept(
        self: Box<Self>,
        credentials: &dyn CredentialSource,
        step: &Step<'_>,
    ) -> Result<Box<dyn Session>> {
        let mut identity = self.identity;
        let endpoint = &identity.endpoint;
        let tls = Tls::new(
            &endpoint.host,
            Some(&self.pin),
            self.roots,
            false,
            self.version,
        )?;
        let mut control = Control::open(&endpoint.host, endpoint.port, tls, step)?;
        control
            .handshake(step)
            .map_err(HandshakeError::into_provider)?;
        identity.trust = Some(TrustBinding::CertificatePin(self.pin));
        login(control, identity, credentials, step)
    }
}

fn login(
    mut control: Control,
    identity: SessionIdentity,
    credentials: &dyn CredentialSource,
    step: &Step<'_>,
) -> Result<Box<dyn Session>> {
    if identity.role == crate::SessionRole::Transfer {
        control.input.wire.keepalive()?;
    }
    for (verb, arg) in [(b"PBSZ".as_slice(), b"0".as_slice()), (b"PROT", b"P")] {
        require(
            control.command(verb, Some(arg), step)?,
            200,
            ProviderError::ProtectionRequired,
        )?;
    }
    require(
        control.command(b"USER", Some(identity.endpoint.user.as_bytes()), step)?,
        331,
        ProviderError::AuthFailed,
    )?;
    step.check()?;
    let password = credentials.password(
        identity
            .credential
            .as_ref()
            .ok_or(ProviderError::SecretMissing)?,
        step,
    )?;
    let pass = codec::command(b"PASS", Some(password.expose_bytes()))
        .map_err(|_| ProviderError::AuthFailed)?;
    drop(password);
    control.input.wire.write(&pass, step, &mut false)?;
    drop(pass);
    require(control.reply(step)?, 230, ProviderError::AuthFailed)?;
    require(
        control.command(b"TYPE", Some(b"I"), step)?,
        200,
        ProviderError::Unsupported,
    )?;
    let features = control.command(b"FEAT", None, step)?;
    let resume = features.code == 211
        && features
            .lines
            .iter()
            .any(|line| line.trim_ascii().eq_ignore_ascii_case(b"REST STREAM"));
    if features.code != 211 && !unimplemented(features.code) {
        return Err(refusal(features.code));
    }
    let caps = Capabilities {
        read: true,
        write: true,
        mkdir: true,
        delete: true,
        download_resume: resume,
        ..Capabilities::default()
    };
    Ok(Box::new(FtpsSession {
        identity,
        caps,
        control: Arc::new(Mutex::new(Some(Box::new(control)))),
    }))
}

fn require(reply: Reply, code: u16, error: ProviderError) -> Result<()> {
    if reply.code == code {
        Ok(())
    } else if reply.code == 421 {
        Err(ProviderError::Disconnected)
    } else {
        Err(error)
    }
}

fn unimplemented(code: u16) -> bool {
    matches!(code, 500 | 501 | 502 | 504)
}

fn refusal(code: u16) -> ProviderError {
    match code {
        421 => ProviderError::Disconnected,
        425 | 522 | 534 | 536 => ProviderError::ProtectionRequired,
        426 => ProviderError::Integrity,
        452 | 552 => ProviderError::NoSpace,
        530 => ProviderError::AuthFailed,
        532 => ProviderError::Permission,
        code if unimplemented(code) => ProviderError::Unsupported,
        400..=599 => ProviderError::RemoteRefused,
        _ => ProviderError::Protocol,
    }
}

struct Control {
    input: Lines,
    tls: Tls,
    healthy: bool,
}

impl Control {
    fn negotiate(
        host: &str,
        port: u16,
        pin: Option<&CertificateIdentity>,
        roots: Arc<RootCertStore>,
        review: bool,
        step: &Step<'_>,
    ) -> Result<(Self, Result<()>)> {
        let attempt = |version| -> Result<_> {
            let tls = Tls::new(host, pin, roots.clone(), review, version)?;
            let mut control = Self::open(host, port, tls, step)?;
            let handshake = control.handshake(step);
            Ok((control, handshake))
        };
        let (control, handshake) = attempt(&rustls::version::TLS12)?;
        let (control, handshake) = if matches!(handshake, Err(HandshakeError::VersionAlert)) {
            drop(control);
            attempt(&rustls::version::TLS13)?
        } else {
            (control, handshake)
        };
        Ok((control, handshake.map_err(HandshakeError::into_provider)))
    }

    fn open(host: &str, port: u16, tls: Tls, step: &Step<'_>) -> Result<Self> {
        if port == 0 {
            return Err(ProviderError::Argument);
        }
        let tcp = wire::connect_host(host, port, step)?;
        let mut control = Self {
            input: Lines::new(Wire::new(tcp)),
            tls,
            healthy: true,
        };
        let mut greeting = control.reply(step)?;
        if greeting.code == 120 {
            greeting = control.reply(step)?;
        }
        require(greeting, 220, ProviderError::Unavailable)?;
        require(
            control.command(b"AUTH", Some(b"TLS"), step)?,
            234,
            ProviderError::ProtectionRequired,
        )?;
        Ok(control)
    }

    fn handshake(&mut self, step: &Step<'_>) -> std::result::Result<(), HandshakeError> {
        let conn = self.tls.connection()?;
        self.input
            .upgrade(conn, step)
            .map_err(|error| self.tls.rejection().map_or(error, HandshakeError::from))
    }

    fn reply(&mut self, step: &Step<'_>) -> Result<Reply> {
        let mut parser = ReplyParser::default();
        loop {
            let line = self
                .input
                .line(MAX_LINE, step)
                .map_err(|error| match error {
                    ProviderError::Disconnected | ProviderError::ProtectionRequired => {
                        ProviderError::Protocol
                    }
                    other => other,
                })?
                .ok_or(ProviderError::Protocol)?;
            if let Some(reply) = parser.line(line)? {
                if reply.code == 421 {
                    self.healthy = false;
                }
                return Ok(reply);
            }
        }
    }

    fn command(
        &mut self,
        verb: &'static [u8],
        arg: Option<&[u8]>,
        step: &Step<'_>,
    ) -> Result<Reply> {
        let line = codec::command(verb, arg)?;
        step.check()?;
        self.healthy = false;
        self.input.wire.write(&line, step, &mut false)?;
        self.healthy = true;
        let reply = self.reply(step);
        self.healthy &= reply.is_ok();
        reply
    }

    fn mutation(
        &mut self,
        verb: &'static [u8],
        path: &BytePath,
        step: &Step<'_>,
    ) -> Result<Option<Reply>> {
        let line = codec::command(verb, Some(path.as_bytes()))?;
        step.check()?;
        let mut sent = false;
        self.healthy = false;
        let result = self
            .input
            .wire
            .write(&line, step, &mut sent)
            .and_then(|()| {
                self.healthy = true;
                self.reply(step)
            });
        self.healthy &= result.is_ok();
        match result {
            Ok(reply) => Ok(Some(reply)),
            Err(_) if sent => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn passive(&mut self, step: &Step<'_>) -> Result<SocketAddr> {
        let peer = self.input.wire.peer()?;
        let epsv = self.command(b"EPSV", None, step)?;
        let port = if epsv.code == 229 {
            codec::epsv(epsv.text()?)?
        } else if peer.is_ipv4() && (unimplemented(epsv.code) || epsv.code == 522) {
            let pasv = self.command(b"PASV", None, step)?;
            if pasv.code != 227 {
                return Err(refusal(pasv.code));
            }
            codec::pasv(pasv.text()?)?
        } else {
            return Err(refusal(epsv.code));
        };
        let mut peer = peer;
        peer.set_port(port);
        Ok(peer)
    }

    fn open_data(
        &mut self,
        verb: &'static [u8],
        arg: Option<&[u8]>,
        offset: u64,
        step: &Step<'_>,
    ) -> Result<OpenData> {
        let address = self.passive(step)?;
        let mut wire = Wire::new(wire::connect(address, step)?);
        if offset != 0 {
            require(
                self.command(b"REST", Some(offset.to_string().as_bytes()), step)?,
                350,
                ProviderError::Unsupported,
            )?;
        }
        let reply = self.command(verb, arg, step);
        if offset != 0
            && !reply
                .as_ref()
                .is_ok_and(|reply| matches!(reply.code, 125 | 150))
        {
            self.healthy = false;
        }
        let reply = reply?;
        if !matches!(reply.code, 125 | 150) {
            return Ok(OpenData::Refused(reply.code));
        }
        // From this point until a terminal reply, dropping the data stream
        // also poisons the control session. Offsets and incomplete replies
        // cannot leak into a subsequent request.
        self.healthy = false;
        let conn = self.tls.connection()?;
        if let Err(error) = wire.upgrade(conn, step) {
            if let Some(rejection) = self.tls.rejection() {
                return Err(rejection);
            }
            let error = error.into_provider();
            if error == ProviderError::Disconnected {
                drop(wire);
                return Err(self.closed_data_error(step));
            }
            return Err(error);
        }
        self.tls.check_data(wire.tls()?)?;
        Ok(OpenData::Open(wire))
    }

    fn complete_transfer(&mut self, step: &Step<'_>) -> Result<()> {
        let reply = self.reply(step)?;
        if reply.code == 226 {
            self.healthy = true;
            return Ok(());
        }
        Err(match reply.code {
            400..=599 => refusal(reply.code),
            _ => ProviderError::Integrity,
        })
    }

    fn closed_data_error(&mut self, step: &Step<'_>) -> ProviderError {
        // A server can close the data socket before sending the reason on
        // control, for example when the data handshake did not resume.
        match self.reply(step) {
            Ok(reply) if refusal(reply.code) == ProviderError::ProtectionRequired => {
                ProviderError::ProtectionRequired
            }
            Err(error @ (ProviderError::Cancelled | ProviderError::Timeout)) => error,
            _ => ProviderError::Disconnected,
        }
    }

    fn begin_list(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Directory> {
        match self.open_data(b"MLSD", Some(path.as_bytes()), 0, step)? {
            OpenData::Open(wire) => Ok(Directory::new(wire, true)),
            OpenData::Refused(code) if unimplemented(code) || code == 550 => {
                // LIST arguments may be treated as patterns. CWD selects
                // the exact directory and LIST enumerates it without one.
                let cwd = self.command(b"CWD", Some(path.as_bytes()), step)?;
                if cwd.code != 250 {
                    return Err(refusal(cwd.code));
                }
                self.open_data(b"LIST", None, 0, step)?
                    .wire()
                    .map(|wire| Directory::new(wire, false))
            }
            OpenData::Refused(code) => Err(refusal(code)),
        }
    }

    fn stat_entry(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Metadata> {
        let reply = self.command(b"MLST", Some(path.as_bytes()), step)?;
        if reply.code == 250 {
            let (reported, meta) = codec::mlst(&reply)?;
            if reported == path.as_bytes() && meta.kind.is_some() {
                return Ok(meta);
            }
        } else if !unimplemented(reply.code) && reply.code != 550 {
            return Err(refusal(reply.code));
        }
        if path.as_bytes() == b"/" {
            let cwd = self.command(b"CWD", Some(b"/"), step)?;
            if cwd.code == 250 {
                return Ok(Metadata {
                    kind: Some(EntryType::Directory),
                    ..Metadata::default()
                });
            }
            return Err(refusal(cwd.code));
        }
        let (parent, name) = parent_name(path)?;
        let mut dir = self.begin_list(&parent, step)?;
        let mut found = None;
        let mut scanned = 0;
        while let Some(entry) = dir.next(self, step)? {
            scanned += 1;
            if scanned > STAT_SCAN_LIMIT {
                return Err(ProviderError::Unsupported);
            }
            if entry.name.as_bytes() == name && found.replace(entry.meta).is_some() {
                return Err(ProviderError::Protocol);
            }
        }
        // Plain LIST can omit dot names. A complete MLSD can still establish
        // absence, and a positive LIST entry is usable even for a dot name.
        found.ok_or(if !dir.machine && name.starts_with(b".") {
            ProviderError::RemoteRefused
        } else {
            ProviderError::NotFound
        })
    }

    fn file_metadata(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Metadata> {
        let mut meta = self.stat_entry(path, step)?;
        if meta.kind != Some(EntryType::File) {
            return Err(ProviderError::Unsupported);
        }
        self.complete_metadata(path, &mut meta, step)?;
        Ok(meta)
    }

    fn complete_metadata(
        &mut self,
        path: &BytePath,
        meta: &mut Metadata,
        step: &Step<'_>,
    ) -> Result<()> {
        if meta.size.is_none() {
            let reply = self.command(b"SIZE", Some(path.as_bytes()), step)?;
            match reply.code {
                213 => meta.size = Some(codec::size(reply.text()?)?),
                code if unimplemented(code) || code == 550 => {}
                code => return Err(refusal(code)),
            }
        }
        if meta.mtime_utc.is_none() {
            let reply = self.command(b"MDTM", Some(path.as_bytes()), step)?;
            match reply.code {
                213 => meta.mtime_utc = Some(codec::mdtm(reply.text()?)?),
                code if unimplemented(code) || code == 550 => {}
                code => return Err(refusal(code)),
            }
        }
        Ok(())
    }
}

fn valid_path(path: &BytePath) -> Result<()> {
    if codec::valid_arg(path.as_bytes()) {
        Ok(())
    } else {
        Err(ProviderError::PathUnrepresentable)
    }
}

fn mutable_path(path: &BytePath) -> Result<()> {
    if path.as_bytes() == b"/" {
        return Err(ProviderError::Argument);
    }
    valid_path(path)
}

fn parent_name(path: &BytePath) -> Result<(BytePath, &[u8])> {
    let bytes = path.as_bytes();
    let split = bytes
        .iter()
        .rposition(|b| *b == b'/')
        .ok_or(ProviderError::Argument)?;
    let parent = BytePath::new(bytes[..split.max(1)].to_vec())?;
    Ok((parent, &bytes[split + 1..]))
}

enum OpenData {
    Open(Wire),
    Refused(u16),
}

impl OpenData {
    fn wire(self) -> Result<Wire> {
        match self {
            Self::Open(wire) => Ok(wire),
            Self::Refused(code) => Err(refusal(code)),
        }
    }
}

struct Directory {
    input: Option<Lines>,
    machine: bool,
    bytes: usize,
}

impl Directory {
    fn new(wire: Wire, machine: bool) -> Self {
        Self {
            input: Some(Lines::new(wire)),
            machine,
            bytes: 0,
        }
    }

    fn next(&mut self, control: &mut Control, step: &Step<'_>) -> Result<Option<ListingEntry>> {
        let Some(input) = &mut self.input else {
            return Ok(None);
        };
        loop {
            let line = match input.line(MAX_LINE, step) {
                Err(ProviderError::Disconnected) => {
                    drop(self.input.take());
                    return Err(control.closed_data_error(step));
                }
                other => other?,
            };
            let Some(line) = line else { break };
            self.bytes += line.len();
            if self.bytes > LIST_LIMIT {
                return Err(ProviderError::Unsupported);
            }
            let line = line.strip_suffix(b"\r\n").ok_or(ProviderError::Protocol)?;
            let value = if self.machine {
                codec::mlsd(line)
            } else {
                codec::list(line)
            }?;
            if value.is_some() {
                return Ok(value);
            }
        }
        let clean = input.wire.finish_read(step)?;
        drop(self.input.take());
        control.complete_transfer(step)?;
        if !clean {
            return Err(ProviderError::Integrity);
        }
        Ok(None)
    }
}

type SharedControl = Arc<Mutex<Option<Box<Control>>>>;

struct FtpsSession {
    identity: SessionIdentity,
    caps: Capabilities,
    control: SharedControl,
}

impl FtpsSession {
    fn with_control<T>(&mut self, f: impl FnOnce(&mut Control) -> Result<T>) -> Result<T> {
        let mut slot = self.control.lock().unwrap_or_else(|e| e.into_inner());
        let control = slot.as_mut().ok_or(ProviderError::Disconnected)?;
        let result = f(control);
        if matches!(result, Err(ProviderError::Protocol)) {
            control.healthy = false;
        }
        if !control.healthy {
            drop(slot.take());
        }
        result
    }
}

impl Session for FtpsSession {
    fn identity(&self) -> &SessionIdentity {
        &self.identity
    }

    fn capabilities(&self) -> Capabilities {
        self.caps
    }

    fn capabilities_at(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Capabilities> {
        valid_path(path)?;
        step.check()?;
        let caps = self.caps;
        self.with_control(|_| Ok(caps))
    }

    fn list(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Box<dyn Listing>> {
        valid_path(path)?;
        let mut slot = self.control.lock().unwrap_or_else(|e| e.into_inner());
        let mut control = slot.take().ok_or(ProviderError::Disconnected)?;
        match control.begin_list(path, step) {
            Ok(dir) => Ok(Box::new(FtpsListing {
                session: self.control.clone(),
                active: Some((control, dir)),
                pending: None,
                finished: false,
            })),
            Err(error) => {
                if control.healthy && error != ProviderError::Protocol {
                    *slot = Some(control);
                }
                Err(error)
            }
        }
    }

    fn stat(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Metadata> {
        valid_path(path)?;
        self.with_control(|control| {
            let mut meta = control.stat_entry(path, step)?;
            if meta.kind == Some(EntryType::File) {
                control.complete_metadata(path, &mut meta, step)?;
            }
            Ok(meta)
        })
    }

    fn mkdir(&mut self, path: &BytePath, step: &Step<'_>) -> Result<MkdirOutcome> {
        mutable_path(path)?;
        self.with_control(|control| match control.mutation(b"MKD", path, step)? {
            Some(reply) if reply.code == 257 => Ok(MkdirOutcome::Created),
            // The seam has no variant for definite refusal. Err is allowed
            // for an explicit denial; an unclear reply leaves state unknown.
            Some(reply) if (400..=599).contains(&reply.code) && reply.code != 421 => {
                Err(refusal(reply.code))
            }
            _ => {
                control.healthy = false;
                Ok(MkdirOutcome::Unknown)
            }
        })
    }

    fn rename(
        &mut self,
        from: &BytePath,
        to: &BytePath,
        mode: RenameMode,
        step: &Step<'_>,
    ) -> Result<RenameOutcome> {
        mutable_path(from)?;
        mutable_path(to)?;
        if mode != RenameMode::Plain {
            return Ok(RenameOutcome::Unsupported);
        }
        self.with_control(|control| {
            let reply = control.command(b"RNFR", Some(from.as_bytes()), step)?;
            match reply.code {
                350 => {}
                421 => return Err(ProviderError::Disconnected),
                532 => return Ok(RenameOutcome::PermissionDenied),
                550 => {
                    return match control.stat_entry(from, step) {
                        Err(ProviderError::NotFound) => Ok(RenameOutcome::NotFound),
                        Ok(_)
                        | Err(
                            ProviderError::RemoteRefused
                            | ProviderError::Permission
                            | ProviderError::Unsupported,
                        ) => Ok(RenameOutcome::Refused),
                        Err(error) => Err(error),
                    };
                }
                code if unimplemented(code) => return Ok(RenameOutcome::Unsupported),
                400..=599 => return Ok(RenameOutcome::Refused),
                _ => return Err(ProviderError::Protocol),
            }
            // If RNTO could not be sent, keep the server's armed RNFR
            // state from leaking into the next caller's operation.
            let result = control.mutation(b"RNTO", to, step);
            match result {
                Err(error) => {
                    control.healthy = false;
                    Err(error)
                }
                Ok(reply) => Ok(match reply.map(|r| r.code) {
                    Some(250) => RenameOutcome::Renamed,
                    Some(532) => RenameOutcome::PermissionDenied,
                    Some(code) if unimplemented(code) => RenameOutcome::Unsupported,
                    Some(421) | None => RenameOutcome::Unknown,
                    Some(400..=599) => RenameOutcome::Refused,
                    _ => {
                        control.healthy = false;
                        RenameOutcome::Unknown
                    }
                }),
            }
        })
    }

    fn delete(&mut self, path: &BytePath, step: &Step<'_>) -> Result<DeleteOutcome> {
        mutable_path(path)?;
        self.with_control(|control| {
            let verb: &'static [u8] = match control.stat_entry(path, step) {
                Ok(Metadata {
                    kind: Some(EntryType::Directory),
                    ..
                }) => b"RMD",
                Ok(Metadata { kind: Some(_), .. }) => b"DELE",
                Ok(_) => return Ok(DeleteOutcome::Refused),
                Err(ProviderError::NotFound) => return Ok(DeleteOutcome::NotFound),
                Err(ProviderError::RemoteRefused) => return Ok(DeleteOutcome::Refused),
                Err(error) => return Err(error),
            };
            Ok(match control.mutation(verb, path, step)?.map(|r| r.code) {
                Some(250) => DeleteOutcome::Deleted,
                Some(532) => DeleteOutcome::PermissionDenied,
                Some(code) if unimplemented(code) => DeleteOutcome::Unsupported,
                Some(421) | None => DeleteOutcome::Unknown,
                Some(400..=599) => DeleteOutcome::Refused,
                _ => {
                    control.healthy = false;
                    DeleteOutcome::Unknown
                }
            })
        })
    }

    fn read(
        &mut self,
        path: &BytePath,
        extent: ReadExtent,
        sink: &mut (dyn Write + Send),
        step: &Step<'_>,
    ) -> Result<ReadCompletion> {
        valid_path(path)?;
        self.with_control(|control| {
            let offset = match extent {
                ReadExtent::Full => 0,
                ReadExtent::OffsetToEof(offset) => offset,
            };
            let meta = control.file_metadata(path, step)?;
            let expected = meta
                .size
                .map(|size| size.checked_sub(offset).ok_or(ProviderError::Integrity))
                .transpose()?;
            let mut data = control
                .open_data(b"RETR", Some(path.as_bytes()), offset, step)?
                .wire()?;
            let mut buffer = [0u8; 32 * 1024];
            let mut bytes = 0u64;
            let ended = loop {
                let n = match data.read(&mut buffer, step) {
                    Ok(0) => break true,
                    Err(ProviderError::Disconnected) => break false,
                    other => other?,
                };
                bytes = bytes
                    .checked_add(n as u64)
                    .ok_or(ProviderError::Integrity)?;
                if expected.is_some_and(|expected| bytes > expected) {
                    return Err(ProviderError::Integrity);
                }
                sink.write_all(&buffer[..n])
                    .map_err(|_| ProviderError::Io)?;
            };
            let clean = ended && data.finish_read(step)?;
            drop(data);
            control.complete_transfer(step)?;
            if !ended || expected.map_or_else(|| !clean, |n| bytes != n) {
                return Err(ProviderError::Integrity);
            }
            Ok(ReadCompletion { bytes })
        })
    }

    fn write_temporary(
        &mut self,
        path: &BytePath,
        source: &mut (dyn Read + Send),
        step: &Step<'_>,
    ) -> Result<WriteCompletion> {
        mutable_path(path)?;
        self.with_control(|control| {
            let mut data = match control.open_data(b"STOR", Some(path.as_bytes()), 0, step)? {
                OpenData::Refused(550 | 553) => return Err(ProviderError::Unsupported),
                other => other.wire()?,
            };
            let written = send_upload(&mut data, source, step);
            drop(data);
            let bytes = match written {
                Err(ProviderError::Disconnected) => return Err(control.closed_data_error(step)),
                other => other?,
            };
            control.complete_transfer(step)?;
            let temporary = match control.file_metadata(path, step) {
                Err(
                    ProviderError::NotFound
                    | ProviderError::RemoteRefused
                    | ProviderError::Unsupported,
                ) => return Err(ProviderError::Integrity),
                other => other?,
            };
            WriteCompletion::from_confirmed_stat(bytes, temporary)
        })
    }

    fn close(mut self: Box<Self>, step: &Step<'_>) -> Result<()> {
        self.with_control(|control| {
            require(
                control.command(b"QUIT", None, step)?,
                221,
                ProviderError::Protocol,
            )?;
            // A peer may close as soon as it sends 221.
            match control.input.wire.finish_write(step) {
                Err(ProviderError::Disconnected) => Ok(()),
                other => other,
            }
        })
    }
}

fn send_upload(data: &mut Wire, source: &mut (dyn Read + Send), step: &Step<'_>) -> Result<u64> {
    let mut buffer = [0u8; 32 * 1024];
    let mut bytes = 0u64;
    loop {
        step.check()?;
        let n = match source.read(&mut buffer) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(ProviderError::Io),
            Ok(n) => n,
        };
        if n == 0 {
            break;
        }
        let chunk = buffer.get(..n).ok_or(ProviderError::Io)?;
        data.write(chunk, step, &mut false)?;
        bytes = bytes
            .checked_add(n as u64)
            .ok_or(ProviderError::Integrity)?;
    }
    data.finish_write(step)?;
    // Wait for the peer to close before releasing the data socket and reading 226.
    if data.read(&mut buffer, step)? != 0 {
        return Err(ProviderError::Protocol);
    }
    Ok(bytes)
}

struct FtpsListing {
    session: SharedControl,
    active: Option<(Box<Control>, Directory)>,
    pending: Option<ListingEntry>,
    finished: bool,
}

impl Listing for FtpsListing {
    fn next_page(&mut self, budget: PageBudget, step: &Step<'_>) -> Result<ListingPage> {
        let Some((mut control, mut dir)) = self.active.take() else {
            return if self.finished {
                ListingPage::new(Vec::new(), false)
            } else {
                Err(ProviderError::Disconnected)
            };
        };
        let mut entries = Vec::new();
        let mut bytes = 0;
        loop {
            step.check()?;
            let candidate = match self.pending.take() {
                Some(entry) => Some(entry),
                None => dir.next(&mut control, step)?,
            };
            let Some(entry) = candidate else {
                *self.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(control);
                self.finished = true;
                return ListingPage::new(entries, false);
            };
            let encoded = entry.encoded_len()?;
            if encoded > budget.encoded_bytes || budget.entries == 0 {
                return Err(ProviderError::Protocol);
            }
            let next = bytes + encoded + usize::from(!entries.is_empty());
            if entries.len() >= budget.entries || next > budget.encoded_bytes {
                self.pending = Some(entry);
                self.active = Some((control, dir));
                return ListingPage::new(entries, true);
            }
            bytes = next;
            entries.push(entry);
        }
    }
}
