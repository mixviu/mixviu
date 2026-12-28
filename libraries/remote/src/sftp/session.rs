// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use crate::{
    ByteName, BytePath, Capabilities, DeleteOutcome, EntryType, Listing, ListingEntry, ListingPage,
    Metadata, MkdirOutcome, PageBudget, ProviderError, ReadCompletion, ReadExtent, RenameMode,
    RenameOutcome, Result, Session, SessionIdentity, Step, UtcTime, WriteCompletion,
};

use super::child::{Leader, Process};
use super::connect::failure;
use super::{
    Attrs, INIT, LENGTH_BYTES, Limits, MAX_PACKET, MAX_REQUESTS, Reply, Request, Requests, Status,
    frame, version,
};

const START_WINDOW: usize = 128;
const MIN_WINDOW: usize = 64;
const INBOX_LIMIT: usize = (MAX_REQUESTS + 1) * MAX_PACKET;

struct Wire {
    process: Process,
    requests: Requests<u64>,
    buffer: Vec<u8>,
    consumed: usize,
    limits: Limits,
    atomic: bool,
    retired: bool,
}

impl Wire {
    fn new(process: Process) -> Self {
        Self {
            process,
            requests: Requests::new(),
            buffer: Vec::new(),
            consumed: 0,
            limits: Limits {
                packet: 0,
                read: 0,
                write: 0,
                handles: 0,
            },
            atomic: false,
            retired: false,
        }
    }

    fn initialize(&mut self, step: &Step<'_>) -> Result<()> {
        self.process
            .write(&INIT, &mut self.buffer, INBOX_LIMIT, step)?;
        let extensions = version(&self.packet(step)?)?;
        if extensions.limits {
            self.limits = match self.call(Request::Limits, step)?.as_reply() {
                Reply::Limits(limits) => limits,
                other => return Err(reply_error(other)),
            };
        }
        self.atomic = extensions.posix_rename;
        Ok(())
    }

    fn compact(&mut self) {
        if self.consumed == self.buffer.len() || self.consumed >= MAX_PACKET {
            self.buffer.drain(..self.consumed);
            self.consumed = 0;
        }
    }

    fn packet(&mut self, step: &Step<'_>) -> Result<Vec<u8>> {
        let mut bytes = [0u8; 8192];
        loop {
            step.check()?;
            if let Some((body, _)) =
                frame(&self.buffer[self.consumed..], self.limits.packet_limit())?
            {
                self.consumed += body.len() + LENGTH_BYTES;
                return Ok(body.to_vec());
            }
            self.compact();
            let n = self.process.read(&mut bytes, step)?;
            if n == 0 {
                return if self.buffer.len() == self.consumed {
                    Err(failure(&self.process))
                } else {
                    Err(ProviderError::Protocol)
                };
            }
            self.buffer.extend_from_slice(&bytes[..n]);
        }
    }

    fn send(&mut self, request: Request<'_>, context: u64, step: &Step<'_>) -> Result<()> {
        step.check()?;
        let packet = self
            .requests
            .prepare(request, context, self.limits.packet_limit())?;
        self.compact();
        self.process
            .write(&packet, &mut self.buffer, INBOX_LIMIT, step)
    }

    fn receive(&mut self, step: &Step<'_>) -> Result<(u64, Payload)> {
        let packet = self.packet(step)?;
        let (context, reply) = self.requests.receive(&packet)?;
        if matches!(reply, Reply::Status(status) if !settled_status(status)) {
            self.retired = true;
        }
        let reply = Payload::from(reply).inspect_err(|_| self.retired = true)?;
        Ok((context, reply))
    }

    fn call(&mut self, request: Request<'_>, step: &Step<'_>) -> Result<Payload> {
        self.send(request, 0, step)?;
        self.receive(step).map(|(_, reply)| reply)
    }

    fn status(&mut self, request: Request<'_>, step: &Step<'_>) -> Result<()> {
        match self.call(request, step)?.as_reply() {
            Reply::Status(Status::Ok) => Ok(()),
            other => Err(reply_error(other)),
        }
    }

    fn handle(&mut self, request: Request<'_>, step: &Step<'_>) -> Result<Vec<u8>> {
        match self.call(request, step)? {
            Payload::Handle(handle) => Ok(handle),
            other => Err(reply_error(other.as_reply())),
        }
    }

    fn transfer<T>(
        &mut self,
        request: Request<'_>,
        step: &Step<'_>,
        operation: impl FnOnce(&mut Self, &[u8]) -> Result<T>,
    ) -> Result<T> {
        let handle = self.handle(request, step)?;
        operation(self, &handle).inspect_err(|_| self.retired = true)
    }

    fn stat(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Metadata> {
        match self.call(Request::Lstat(path.as_bytes()), step)?.as_reply() {
            Reply::Attrs(attrs) => metadata(attrs),
            other => Err(reply_error(other)),
        }
    }
}

enum Payload {
    Status(Status),
    Handle(Vec<u8>),
    Data(Vec<u8>),
    Names(VecDeque<ListingEntry>),
    Attrs(Attrs),
    Limits(Limits),
}

impl Payload {
    fn from(reply: Reply<'_>) -> Result<Self> {
        Ok(match reply {
            Reply::Status(status) => Self::Status(status),
            Reply::Handle(handle) => Self::Handle(handle.into()),
            Reply::Data(data) => Self::Data(data.into()),
            Reply::Names(names) => {
                let mut rows = VecDeque::new();
                for row in names.entries() {
                    let (name, attrs) = row?;
                    if matches!(name, b"." | b"..") {
                        continue;
                    }
                    rows.push_back(ListingEntry {
                        name: ByteName::new(name.into())
                            .map_err(|_| ProviderError::PathUnrepresentable)?,
                        meta: metadata(attrs)?,
                    });
                }
                Self::Names(rows)
            }
            Reply::Attrs(attrs) => Self::Attrs(attrs),
            Reply::Limits(limits) => Self::Limits(limits),
        })
    }

    fn as_reply(&self) -> Reply<'_> {
        match self {
            Self::Status(status) => Reply::Status(*status),
            Self::Handle(handle) => Reply::Handle(handle),
            Self::Data(data) => Reply::Data(data),
            Self::Attrs(attrs) => Reply::Attrs(*attrs),
            Self::Limits(limits) => Reply::Limits(*limits),
            // Listing consumes Names directly. In every other context it is
            // an unexpected reply (and the codec has already checked the id).
            Self::Names(_) => Reply::Status(Status::BadMessage),
        }
    }
}

fn metadata(attrs: Attrs) -> Result<Metadata> {
    Ok(Metadata {
        kind: attrs.mode.map(|mode| match mode & 0o170000 {
            0o100000 => EntryType::File,
            0o040000 => EntryType::Directory,
            0o120000 => EntryType::Symlink,
            _ => EntryType::Other,
        }),
        size: attrs.size,
        mtime_utc: attrs
            .mtime
            .map(|time| UtcTime::from_unix_seconds(time.into()))
            .transpose()?,
        mode: attrs.mode,
        uid: attrs.owner.map(|o| o.0),
        gid: attrs.owner.map(|o| o.1),
        link_target: None,
    })
}

fn reply_error(reply: Reply<'_>) -> ProviderError {
    match reply {
        Reply::Status(Status::NoSuchFile) => ProviderError::NotFound,
        Reply::Status(Status::PermissionDenied) => ProviderError::Permission,
        Reply::Status(Status::Failure | Status::Other(_)) => ProviderError::RemoteRefused,
        Reply::Status(Status::NoConnection | Status::ConnectionLost) => ProviderError::Disconnected,
        Reply::Status(Status::Unsupported) => ProviderError::Unsupported,
        _ => ProviderError::Protocol,
    }
}

fn settled_status(status: Status) -> bool {
    matches!(
        status,
        Status::Ok
            | Status::Eof
            | Status::NoSuchFile
            | Status::PermissionDenied
            | Status::Failure
            | Status::Unsupported
    )
}

enum Slot {
    Ready(Box<Wire>),
    Listing,
    Gone,
}

impl Slot {
    fn restore(&mut self, wire: Box<Wire>) {
        // prepare records the id before the first write and receive removes
        // it only after the entire, matching reply is validated.
        *self = if !wire.retired
            && wire.requests.pending.is_empty()
            && wire.consumed == wire.buffer.len()
        {
            Self::Ready(wire)
        } else {
            Self::Gone
        };
    }
}

pub(super) struct SftpSession {
    identity: SessionIdentity,
    capabilities: Capabilities,
    slot: Arc<Mutex<Slot>>,
    leader: Arc<Leader>,
}

impl SftpSession {
    pub(super) fn connect(
        process: Process,
        identity: SessionIdentity,
        step: &Step<'_>,
    ) -> Result<Self> {
        let mut wire = Wire::new(process);
        if let Err(error) = wire.initialize(step) {
            let typed = failure(&wire.process);
            return Err(if error == ProviderError::Disconnected {
                typed
            } else {
                error
            });
        }
        Ok(Self::established(wire, identity))
    }

    fn established(wire: Wire, identity: SessionIdentity) -> Self {
        Self {
            identity,
            capabilities: Capabilities {
                read: wire.limits.read_size() != 0,
                write: wire.limits.write_size(&[0; super::MAX_HANDLE]) != 0,
                mkdir: true,
                delete: true,
                atomic_rename: wire.atomic,
                no_clobber_rename: false,
                download_resume: wire.limits.read_size() != 0,
            },
            leader: Arc::clone(&wire.process.leader),
            slot: Arc::new(Mutex::new(Slot::Ready(Box::new(wire)))),
        }
    }

    fn take(&self, step: &Step<'_>) -> Result<Box<Wire>> {
        step.check()?;
        let mut slot = self.slot.lock().unwrap();
        match &*slot {
            Slot::Ready(_) => (),
            Slot::Listing => return Err(ProviderError::Conflict),
            Slot::Gone => return Err(ProviderError::Disconnected),
        }
        let Slot::Ready(mut wire) = std::mem::replace(&mut *slot, Slot::Gone) else {
            unreachable!()
        };
        drop(slot);
        wire.process.check_idle()?;
        Ok(wire)
    }

    fn run<T>(&self, step: &Step<'_>, operation: impl FnOnce(&mut Wire) -> Result<T>) -> Result<T> {
        let mut wire = self.take(step)?;
        let result = operation(&mut wire);
        self.slot.lock().unwrap().restore(wire);
        result
    }

    fn mutate<T>(
        &self,
        request: Request<'_>,
        step: &Step<'_>,
        unknown: T,
        status_to_outcome: impl FnOnce(Status) -> Result<T>,
    ) -> Result<T> {
        self.run(step, |wire| {
            step.check()?;
            let packet = wire
                .requests
                .prepare(request, 0, wire.limits.packet_limit())?;
            wire.compact();
            let reply = wire
                .process
                .write(&packet, &mut wire.buffer, INBOX_LIMIT, step)
                .and_then(|()| wire.receive(step));
            match reply {
                Ok((_, Payload::Status(status))) if settled_status(status) => {
                    status_to_outcome(status)
                }
                _ => Ok(unknown),
            }
        })
    }
}

impl Drop for SftpSession {
    fn drop(&mut self) {
        *self.slot.lock().unwrap() = Slot::Gone;
        self.leader.stop();
    }
}

impl Session for SftpSession {
    fn identity(&self) -> &SessionIdentity {
        &self.identity
    }
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn capabilities_at(&mut self, _: &BytePath, step: &Step<'_>) -> Result<Capabilities> {
        self.run(step, |_| Ok(self.capabilities))
    }

    fn list(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Box<dyn Listing>> {
        let mut wire = self.take(step)?;
        match wire.handle(Request::OpenDir(path.as_bytes()), step) {
            Ok(handle) => {
                *self.slot.lock().unwrap() = Slot::Listing;
                Ok(Box::new(Directory {
                    wire: Some(wire),
                    slot: Arc::clone(&self.slot),
                    handle,
                    rows: VecDeque::new(),
                    failed: false,
                }))
            }
            Err(error) => {
                self.slot.lock().unwrap().restore(wire);
                Err(error)
            }
        }
    }

    fn stat(&mut self, path: &BytePath, step: &Step<'_>) -> Result<Metadata> {
        self.run(step, |wire| wire.stat(path, step))
    }

    fn mkdir(&mut self, path: &BytePath, step: &Step<'_>) -> Result<MkdirOutcome> {
        self.mutate(
            Request::Mkdir(path.as_bytes()),
            step,
            MkdirOutcome::Unknown,
            |status| match status {
                Status::Ok => Ok(MkdirOutcome::Created),
                status => Err(reply_error(Reply::Status(status))),
            },
        )
    }

    fn rename(
        &mut self,
        from: &BytePath,
        to: &BytePath,
        mode: RenameMode,
        step: &Step<'_>,
    ) -> Result<RenameOutcome> {
        let request = match mode {
            RenameMode::NoClobber => return Err(ProviderError::Unsupported),
            RenameMode::AtomicReplace if self.capabilities.atomic_rename => {
                Request::PosixRename(from.as_bytes(), to.as_bytes())
            }
            RenameMode::AtomicReplace => return Err(ProviderError::Unsupported),
            RenameMode::Plain => Request::Rename(from.as_bytes(), to.as_bytes()),
        };
        self.mutate(request, step, RenameOutcome::Unknown, |status| {
            Ok(match status {
                Status::Ok => RenameOutcome::Renamed,
                Status::PermissionDenied => RenameOutcome::PermissionDenied,
                Status::Unsupported => RenameOutcome::Unsupported,
                _ => RenameOutcome::Refused,
            })
        })
    }

    fn delete(&mut self, path: &BytePath, step: &Step<'_>) -> Result<DeleteOutcome> {
        let request = match self.stat(path, step) {
            Ok(Metadata {
                kind: Some(EntryType::Directory),
                ..
            }) => Request::Rmdir(path.as_bytes()),
            Ok(_) => Request::Remove(path.as_bytes()),
            Err(ProviderError::NotFound) => return Ok(DeleteOutcome::NotFound),
            Err(error) => return Err(error),
        };
        self.mutate(request, step, DeleteOutcome::Unknown, |status| {
            Ok(match status {
                Status::Ok => DeleteOutcome::Deleted,
                Status::NoSuchFile => DeleteOutcome::NotFound,
                Status::PermissionDenied => DeleteOutcome::PermissionDenied,
                Status::Unsupported => DeleteOutcome::Unsupported,
                _ => DeleteOutcome::Refused,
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
        self.run(step, |wire| {
            let meta = wire.stat(path, step)?;
            if meta.kind != Some(EntryType::File) {
                return Err(ProviderError::Unsupported);
            }
            let offset = match extent {
                ReadExtent::Full => 0,
                ReadExtent::OffsetToEof(offset) => offset,
            };
            let remaining = meta
                .size
                .map(|size| size.checked_sub(offset).ok_or(ProviderError::Integrity))
                .transpose()?;
            wire.transfer(Request::OpenRead(path.as_bytes()), step, |wire, handle| {
                let bytes = download(wire, handle, offset, meta.size, sink, step)?;
                wire.status(Request::Close(handle), step)?;
                if remaining.is_some_and(|size| size != bytes) {
                    return Err(ProviderError::Integrity);
                }
                Ok(ReadCompletion { bytes })
            })
        })
    }

    fn write_temporary(
        &mut self,
        path: &BytePath,
        source: &mut (dyn Read + Send),
        step: &Step<'_>,
    ) -> Result<WriteCompletion> {
        self.run(step, |wire| {
            // v3 OPEN with EXCL reports an opaque failure for an existing file.
            // A positive LSTAT is useful evidence, while EXCL fences the race.
            match wire.stat(path, step) {
                Ok(_) => return Err(ProviderError::Exists),
                Err(ProviderError::NotFound) => (),
                Err(error) => return Err(error),
            }
            wire.transfer(
                Request::OpenTemporary(path.as_bytes()),
                step,
                |wire, handle| {
                    let bytes = upload(wire, handle, source, step)?;
                    wire.status(Request::Close(handle), step)?;
                    WriteCompletion::from_confirmed_stat(bytes, wire.stat(path, step)?)
                },
            )
        })
    }

    fn close(self: Box<Self>, step: &Step<'_>) -> Result<()> {
        let mut wire = self.take(step)?;
        wire.process.close(step)
    }
}

struct Directory {
    wire: Option<Box<Wire>>,
    slot: Arc<Mutex<Slot>>,
    handle: Vec<u8>,
    rows: VecDeque<ListingEntry>,
    failed: bool,
}

impl Directory {
    fn page(&mut self, budget: PageBudget, step: &Step<'_>) -> Result<ListingPage> {
        let mut page = Vec::new();
        let mut size = 0;
        while let Some(wire) = &mut self.wire {
            step.check()?;
            if let Some(row) = self.rows.front() {
                let encoded = row.encoded_len()? + usize::from(!page.is_empty());
                if page.len() >= budget.entries
                    || encoded > budget.encoded_bytes.saturating_sub(size)
                {
                    if page.is_empty() && encoded > budget.encoded_bytes {
                        return Err(ProviderError::Protocol);
                    }
                    return ListingPage::new(page, true);
                }
                size += encoded;
                page.push(self.rows.pop_front().unwrap());
            } else {
                match wire.call(Request::ReadDir(&self.handle), step)? {
                    Payload::Names(names) => self.rows = names,
                    Payload::Status(Status::Eof) => {
                        wire.status(Request::Close(&self.handle), step)?;
                        let mut slot = self.slot.lock().unwrap();
                        if matches!(*slot, Slot::Listing) {
                            slot.restore(self.wire.take().unwrap());
                        } else {
                            self.wire.take();
                        }
                    }
                    other => return Err(reply_error(other.as_reply())),
                }
            }
        }
        ListingPage::new(page, false)
    }
}

impl Listing for Directory {
    fn next_page(&mut self, budget: PageBudget, step: &Step<'_>) -> Result<ListingPage> {
        if self.failed {
            return Err(ProviderError::Disconnected);
        }
        let result = self.page(budget, step);
        if result.is_err() {
            self.failed = true;
            *self.slot.lock().unwrap() = Slot::Gone;
            self.wire.take();
        }
        result
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        if self.wire.is_some() {
            *self.slot.lock().unwrap() = Slot::Gone;
        }
    }
}

struct Window {
    size: usize,
    full_replies: usize,
}

impl Window {
    fn new() -> Self {
        Self {
            size: START_WINDOW,
            full_replies: 0,
        }
    }

    fn sample(&mut self, short: bool) {
        if short {
            self.size = MIN_WINDOW;
            self.full_replies = 0;
        } else {
            self.full_replies += 1;
            if self.full_replies == self.size {
                self.size = MAX_REQUESTS;
                self.full_replies = 0;
            }
        }
    }
}

struct ReadChunk {
    len: u32,
    data: Vec<u8>,
    done: bool,
}

fn download(
    wire: &mut Wire,
    handle: &[u8],
    offset: u64,
    known_end: Option<u64>,
    sink: &mut (dyn Write + Send),
    step: &Step<'_>,
) -> Result<u64> {
    let size = wire.limits.read_size() as u32;
    if size == 0 {
        return Err(ProviderError::Unsupported);
    }
    let mut window = Window::new();
    let mut chunks = BTreeMap::<u64, ReadChunk>::new();
    let mut cursor = offset;
    let mut next = offset;
    let mut eof = None::<u64>;
    let mut probing_end = false;
    loop {
        step.check()?;
        while eof.is_none() && !probing_end && chunks.len() < window.size {
            // Ask once at the known end to distinguish EOF from a growing file.
            probing_end = known_end == Some(next);
            let len = if probing_end {
                size
            } else {
                (known_end.unwrap_or(u64::MAX) - next).min(size.into()) as u32
            };
            if len == 0 {
                return Err(ProviderError::Integrity);
            }
            wire.send(Request::Read(handle, next, len), next, step)?;
            chunks.insert(
                next,
                ReadChunk {
                    len,
                    data: Vec::new(),
                    done: false,
                },
            );
            if !probing_end {
                next += u64::from(len);
            }
        }
        if chunks.is_empty() {
            return Ok(cursor - offset);
        }
        let (start, reply) = wire.receive(step)?;
        let chunk = chunks.get_mut(&start).ok_or(ProviderError::Protocol)?;
        match reply {
            Payload::Data(data) => {
                let returned = start
                    .checked_add(chunk.data.len() as u64 + data.len() as u64)
                    .ok_or(ProviderError::Integrity)?;
                if eof.is_some_and(|eof| returned > eof)
                    || known_end.is_some_and(|end| returned > end)
                {
                    return Err(ProviderError::Integrity);
                }
                chunk.data.extend_from_slice(&data);
                let remaining = chunk.len - chunk.data.len() as u32;
                chunk.done = remaining == 0;
                window.sample(!chunk.done);
                if remaining != 0 {
                    wire.send(Request::Read(handle, returned, remaining), start, step)?;
                }
            }
            Payload::Status(Status::Eof) => {
                let end = start + chunk.data.len() as u64;
                eof = Some(eof.map_or(end, |old| old.min(end)));
                chunk.done = true;
            }
            other => return Err(reply_error(other.as_reply())),
        }
        while let Some((&start, chunk)) = chunks.first_key_value() {
            if !chunk.done {
                break;
            }
            let (_, chunk) = chunks.pop_first().unwrap();
            if !chunk.data.is_empty() {
                if start != cursor || eof.is_some_and(|eof| start + chunk.data.len() as u64 > eof) {
                    return Err(ProviderError::Integrity);
                }
                step.check()?;
                sink.write_all(&chunk.data).map_err(|_| ProviderError::Io)?;
                cursor += chunk.data.len() as u64;
            }
        }
    }
}

fn upload(
    wire: &mut Wire,
    handle: &[u8],
    source: &mut (dyn Read + Send),
    step: &Step<'_>,
) -> Result<u64> {
    let size = wire.limits.write_size(handle);
    if size == 0 {
        return Err(ProviderError::Unsupported);
    }
    let mut buffer = vec![0; size];
    let mut window = Window::new();
    let mut offset = 0u64;
    let mut eof = false;
    loop {
        while !eof && wire.requests.pending.len() < window.size {
            let mut n = 0;
            while n < size {
                step.check()?;
                match source.read(&mut buffer[n..]) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(read) => n += read,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => (),
                    Err(_) => return Err(ProviderError::Io),
                }
            }
            if n != 0 {
                wire.send(Request::Write(handle, offset, &buffer[..n]), offset, step)?;
                offset = offset
                    .checked_add(n as u64)
                    .ok_or(ProviderError::Integrity)?;
            }
        }
        if wire.requests.pending.is_empty() {
            return Ok(offset);
        }
        match wire.receive(step)?.1.as_reply() {
            Reply::Status(Status::Ok) => window.sample(false),
            other => return Err(reply_error(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AuthSelection, CredentialKind, Endpoint, SessionRole};
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn io_with_an_outstanding_reply_disconnects_the_session() {
        let step = Step {
            deadline: Instant::now() + Duration::from_secs(3),
            cancelled: &|| false,
        };
        let process = Process::spawn(&mut Command::new("/usr/bin/cat"), true).unwrap();
        let mut session = SftpSession::established(
            Wire::new(process),
            SessionIdentity {
                scheme: "sftp",
                endpoint: Endpoint {
                    host: "fixture.example.org".into(),
                    port: 22,
                    user: "fixture".into(),
                },
                role: SessionRole::Browse,
                auth: AuthSelection {
                    kind: CredentialKind::KeyFile,
                    profile_ref: None,
                },
                credential: None,
                trust: None,
            },
        );
        // The request reaches the child pipe. Inject the I/O failure before
        // reading any response, as a failed poll would do.
        let first: Result<()> = session.run(&step, |wire| {
            wire.send(Request::Lstat(b"/first"), 0, &step).unwrap();
            Err(ProviderError::Io)
        });
        assert_eq!(first, Err(ProviderError::Io));
        let second = BytePath::new(b"/second".to_vec()).unwrap();
        assert_eq!(
            session.stat(&second, &step),
            Err(ProviderError::Disconnected)
        );
    }

    #[test]
    fn transfer_window_starts_at_128_then_grows_or_backs_off() {
        let mut window = Window::new();
        assert_eq!(window.size, 128);
        for _ in 0..128 {
            window.sample(false);
        }
        assert_eq!(window.size, 256);
        window.sample(true);
        assert_eq!(window.size, 64);
    }
}
