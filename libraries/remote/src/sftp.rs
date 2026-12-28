// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! SFTP v3 packet encoding, decoding and reply correlation. The session owns I/O.

use std::collections::BTreeMap;

use crate::{ProviderError, Result};

const MAX_PACKET: usize = 256 * 1024;
const MAX_REQUESTS: usize = 256;
const MAX_HANDLE: usize = 256;
const LENGTH_BYTES: usize = 4;
const LIMITS: &[u8] = b"limits@openssh.com";
const POSIX_RENAME: &[u8] = b"posix-rename@openssh.com";

/// Return one complete body and the remaining input. An incomplete frame leaves
/// the caller's entire prefix available for the next read. `limit` includes
/// the length field, as does OpenSSH's advertised maximum packet length.
fn frame(input: &[u8], limit: usize) -> Result<Option<(&[u8], &[u8])>> {
    let Some((header, tail)) = input.split_first_chunk::<LENGTH_BYTES>() else {
        return Ok(None);
    };
    let length = u32::from_be_bytes(*header) as usize;
    if length == 0 || length > limit.min(MAX_PACKET).saturating_sub(LENGTH_BYTES) {
        return Err(ProviderError::Protocol);
    }
    Ok(tail.split_at_checked(length))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Extensions {
    limits: bool,
    posix_rename: bool,
}

fn version(body: &[u8]) -> Result<Extensions> {
    let mut cursor = Cursor(body);
    if cursor.byte()? != 2 || cursor.u32()? != 3 {
        return Err(ProviderError::Protocol);
    }
    let mut limits = None;
    let mut posix_rename = None;
    while !cursor.0.is_empty() {
        let name = cursor.string()?;
        let value = cursor.string()?;
        let entry = match name {
            LIMITS => &mut limits,
            POSIX_RENAME => &mut posix_rename,
            _ => continue,
        };
        if entry.replace(value == b"1").is_some() {
            return Err(ProviderError::Protocol);
        }
    }
    Ok(Extensions {
        limits: limits.unwrap_or(false),
        posix_rename: posix_rename.unwrap_or(false),
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Limits {
    packet: u64,
    read: u64,
    write: u64,
    handles: u64,
}

impl Limits {
    fn packet_limit(self) -> usize {
        cap(self.packet, MAX_PACKET)
    }

    fn read_size(self) -> usize {
        // DATA: frame length, type, id, and string length.
        cap(
            self.read,
            (32 * 1024).min(self.packet_limit().saturating_sub(13)),
        )
    }

    fn write_size(self, handle: &[u8]) -> usize {
        // WRITE: frame length, type, id, handle and its length, offset, data length.
        let overhead = 25usize.saturating_add(handle.len());
        cap(
            self.write,
            (32 * 1024).min(self.packet_limit().saturating_sub(overhead)),
        )
    }
}

fn cap(limit: u64, local: usize) -> usize {
    if limit == 0 {
        local
    } else {
        local.min(usize::try_from(limit).unwrap_or(usize::MAX))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Status {
    Ok,
    Eof,
    NoSuchFile,
    PermissionDenied,
    Failure,
    BadMessage,
    NoConnection,
    ConnectionLost,
    Unsupported,
    Other(u32),
}

impl From<u32> for Status {
    fn from(value: u32) -> Self {
        match value {
            0 => Self::Ok,
            1 => Self::Eof,
            2 => Self::NoSuchFile,
            3 => Self::PermissionDenied,
            4 => Self::Failure,
            5 => Self::BadMessage,
            6 => Self::NoConnection,
            7 => Self::ConnectionLost,
            8 => Self::Unsupported,
            other => Self::Other(other),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Attrs {
    size: Option<u64>,
    owner: Option<(u32, u32)>,
    mode: Option<u32>,
    mtime: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Names<'a> {
    bytes: &'a [u8],
    count: u32,
}

impl<'a> Names<'a> {
    fn entries(self) -> impl Iterator<Item = Result<(&'a [u8], Attrs)>> {
        let mut cursor = Cursor(self.bytes);
        (0..self.count).map(move |_| cursor.name())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reply<'a> {
    Status(Status),
    Handle(&'a [u8]),
    Data(&'a [u8]),
    Names(Names<'a>),
    Attrs(Attrs),
    Limits(Limits),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Expected {
    Status,
    Handle,
    Data(u32),
    Names,
    Attrs,
    Limits,
}

impl Expected {
    fn decode<'a>(self, kind: u8, cursor: &mut Cursor<'a>) -> Result<Reply<'a>> {
        if kind == 101 {
            let status = Status::from(cursor.u32()?);
            // Human-readable status and language are ignored and never returned.
            cursor.string()?;
            cursor.string()?;
            if (status == Status::Ok && self != Self::Status)
                || (status == Status::Eof && !matches!(self, Self::Data(_) | Self::Names))
            {
                return Err(ProviderError::Protocol);
            }
            return Ok(Reply::Status(status));
        }
        match (kind, self) {
            (102, Self::Handle) => {
                let handle = cursor.string()?;
                if handle.len() > MAX_HANDLE {
                    return Err(ProviderError::Protocol);
                }
                Ok(Reply::Handle(handle))
            }
            (103, Self::Data(requested)) => {
                let data = cursor.string()?;
                if data.is_empty() || data.len() > requested as usize {
                    return Err(ProviderError::Protocol);
                }
                Ok(Reply::Data(data))
            }
            (104, Self::Names) => {
                let count = cursor.u32()?;
                // Each entry has two string lengths and an attribute flags word.
                if count == 0 || count as usize > cursor.0.len() / 12 {
                    return Err(ProviderError::Protocol);
                }
                let bytes = cursor.0;
                for _ in 0..count {
                    cursor.name()?;
                }
                Ok(Reply::Names(Names { bytes, count }))
            }
            (105, Self::Attrs) => Ok(Reply::Attrs(cursor.attrs()?)),
            (201, Self::Limits) => Ok(Reply::Limits(Limits {
                packet: cursor.u64()?,
                read: cursor.u64()?,
                write: cursor.u64()?,
                handles: cursor.u64()?,
            })),
            _ => Err(ProviderError::Protocol),
        }
    }
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let (value, tail) = self
            .0
            .split_at_checked(length)
            .ok_or(ProviderError::Protocol)?;
        self.0 = tail;
        Ok(value)
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| ProviderError::Protocol)
    }

    fn byte(&mut self) -> Result<u8> {
        let [value] = self.fixed()?;
        Ok(value)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.fixed()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.fixed()?))
    }

    fn string(&mut self) -> Result<&'a [u8]> {
        let length = self.u32()? as usize;
        self.take(length)
    }

    fn name(&mut self) -> Result<(&'a [u8], Attrs)> {
        let name = self.string()?;
        self.string()?; // Display-only longname.
        Ok((name, self.attrs()?))
    }

    fn attrs(&mut self) -> Result<Attrs> {
        let flags = self.u32()?;
        if flags & !0x8000_000f != 0 {
            return Err(ProviderError::Protocol);
        }
        let mut attrs = Attrs::default();
        if flags & 1 != 0 {
            attrs.size = Some(self.u64()?);
        }
        if flags & 2 != 0 {
            attrs.owner = Some((self.u32()?, self.u32()?));
        }
        if flags & 4 != 0 {
            attrs.mode = Some(self.u32()?);
        }
        if flags & 8 != 0 {
            self.u32()?; // atime
            attrs.mtime = Some(self.u32()?);
        }
        if flags & 0x8000_0000 != 0 {
            let count = self.u32()?;
            if count as usize > self.0.len() / 8 {
                return Err(ProviderError::Protocol);
            }
            for _ in 0..count {
                self.string()?;
                self.string()?;
            }
        }
        Ok(attrs)
    }
}

const INIT: [u8; 9] = [0, 0, 0, 5, 1, 0, 0, 0, 3];

#[derive(Clone, Copy)]
enum Request<'a> {
    OpenRead(&'a [u8]),
    OpenTemporary(&'a [u8]),
    Close(&'a [u8]),
    Read(&'a [u8], u64, u32),
    Write(&'a [u8], u64, &'a [u8]),
    Lstat(&'a [u8]),
    OpenDir(&'a [u8]),
    ReadDir(&'a [u8]),
    Remove(&'a [u8]),
    Mkdir(&'a [u8]),
    Rmdir(&'a [u8]),
    Rename(&'a [u8], &'a [u8]),
    PosixRename(&'a [u8], &'a [u8]),
    Limits,
}

impl Request<'_> {
    fn encode(self, id: u32, limit: usize) -> Result<(Vec<u8>, Expected)> {
        let (kind, expected) = match self {
            Self::OpenRead(_) | Self::OpenTemporary(_) => (3, Expected::Handle),
            Self::Close(_) => (4, Expected::Status),
            Self::Read(_, _, len) => (5, Expected::Data(len)),
            Self::Write(..) => (6, Expected::Status),
            Self::Lstat(_) => (7, Expected::Attrs),
            Self::OpenDir(_) => (11, Expected::Handle),
            Self::ReadDir(_) => (12, Expected::Names),
            Self::Remove(_) => (13, Expected::Status),
            Self::Mkdir(_) => (14, Expected::Status),
            Self::Rmdir(_) => (15, Expected::Status),
            Self::Rename(..) => (18, Expected::Status),
            Self::PosixRename(..) => (200, Expected::Status),
            Self::Limits => (200, Expected::Limits),
        };
        let mut packet = Packet {
            bytes: vec![0; LENGTH_BYTES],
            limit: limit.min(MAX_PACKET),
        };
        packet.append(&[kind])?;
        packet.append(&id.to_be_bytes())?;
        match self {
            Self::OpenRead(path) | Self::OpenTemporary(path) => {
                packet.string(path)?;
                // READ or WRITE | CREAT | EXCL, followed by empty attributes.
                let flags: u32 = if matches!(self, Self::OpenRead(_)) {
                    1
                } else {
                    0x2a
                };
                packet.append(&flags.to_be_bytes())?;
                packet.append(&[0; 4])?;
            }
            Self::Read(handle, offset, len) => {
                packet.string(handle)?;
                packet.append(&offset.to_be_bytes())?;
                packet.append(&len.to_be_bytes())?;
            }
            Self::Write(handle, offset, data) => {
                packet.string(handle)?;
                packet.append(&offset.to_be_bytes())?;
                packet.string(data)?;
            }
            Self::Mkdir(path) => {
                packet.string(path)?;
                packet.append(&[0; 4])?;
            }
            Self::Rename(from, to) | Self::PosixRename(from, to) => {
                if matches!(self, Self::PosixRename(..)) {
                    packet.string(POSIX_RENAME)?;
                }
                packet.string(from)?;
                packet.string(to)?;
            }
            Self::Limits => packet.string(LIMITS)?,
            Self::Close(value)
            | Self::Lstat(value)
            | Self::OpenDir(value)
            | Self::ReadDir(value)
            | Self::Remove(value)
            | Self::Rmdir(value) => packet.string(value)?,
        }
        Ok((packet.finish(), expected))
    }
}

struct Packet {
    bytes: Vec<u8>,
    limit: usize,
}

impl Packet {
    fn append(&mut self, data: &[u8]) -> Result<()> {
        if data.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(ProviderError::Protocol);
        }
        self.bytes.extend_from_slice(data);
        Ok(())
    }

    fn string(&mut self, data: &[u8]) -> Result<()> {
        let length = u32::try_from(data.len()).map_err(|_| ProviderError::Protocol)?;
        self.append(&length.to_be_bytes())?;
        self.append(data)
    }

    fn finish(mut self) -> Vec<u8> {
        let length = (self.bytes.len() - LENGTH_BYTES) as u32;
        self.bytes[..LENGTH_BYTES].copy_from_slice(&length.to_be_bytes());
        self.bytes
    }
}

/// A live id is consumed only by a matching, fully decoded reply. Ids are
/// never reused in a session, including after the request has been cancelled.
struct Requests<T> {
    next: Option<u32>,
    pending: BTreeMap<u32, (Expected, T)>,
}

impl<T> Requests<T> {
    fn new() -> Self {
        Self {
            next: Some(0),
            pending: BTreeMap::new(),
        }
    }

    fn prepare(&mut self, request: Request<'_>, context: T, limit: usize) -> Result<Vec<u8>> {
        if self.pending.len() == MAX_REQUESTS {
            return Err(ProviderError::Conflict);
        }
        let id = self.next.ok_or(ProviderError::Disconnected)?;
        let (packet, expected) = request.encode(id, limit)?;
        self.next = id.checked_add(1);
        self.pending.insert(id, (expected, context));
        Ok(packet)
    }

    fn receive<'a>(&mut self, body: &'a [u8]) -> Result<(T, Reply<'a>)> {
        let mut cursor = Cursor(body);
        let kind = cursor.byte()?;
        let id = cursor.u32()?;
        let entry = match self.pending.entry(id) {
            std::collections::btree_map::Entry::Occupied(entry) => entry,
            std::collections::btree_map::Entry::Vacant(_) => return Err(ProviderError::Protocol),
        };
        let reply = entry.get().0.decode(kind, &mut cursor)?;
        if !cursor.0.is_empty() {
            return Err(ProviderError::Protocol);
        }
        Ok((entry.remove().1, reply))
    }
}

mod child;
mod connect;
mod session;

pub use connect::{SftpProvider, askpass};

#[cfg(test)]
mod tests;
