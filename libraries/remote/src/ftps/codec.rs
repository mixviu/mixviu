// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use zeroize::Zeroizing;

use crate::{
    ByteName, ByteString, EntryType, ListingEntry, Metadata, ProviderError, Result, UtcTime,
};

pub(super) const MAX_LINE: usize = 16 * 1024;
const MAX_REPLY: usize = 64 * 1024;

pub(super) struct Reply {
    pub code: u16,
    pub lines: Vec<Zeroizing<Vec<u8>>>,
}

impl Reply {
    pub fn text(&self) -> Result<&[u8]> {
        if self.lines.len() != 1 {
            return Err(ProviderError::Protocol);
        }
        self.lines[0].get(4..).ok_or(ProviderError::Protocol)
    }
}

#[derive(Default)]
pub(super) struct ReplyParser {
    code: Option<u16>,
    lines: Vec<Zeroizing<Vec<u8>>>,
    bytes: usize,
}

impl ReplyParser {
    /// One RFC 959 reply. Only the opening code followed by a space
    /// terminates a multiline reply, regardless of its intervening text.
    pub fn line(&mut self, line: impl Into<Zeroizing<Vec<u8>>>) -> Result<Option<Reply>> {
        let mut line = line.into();
        self.bytes = self
            .bytes
            .checked_add(line.len())
            .ok_or(ProviderError::Protocol)?;
        if line.len() > MAX_LINE || self.bytes > MAX_REPLY || !line.ends_with(b"\r\n") {
            return Err(ProviderError::Protocol);
        }
        let end = line.len() - 2;
        line.truncate(end);
        if line.iter().any(|&b| matches!(b, 0 | b'\r' | b'\n')) {
            return Err(ProviderError::Protocol);
        }
        let prefix = reply_code(&line);
        let separator = line.get(3).copied();
        let (code, done) = match self.code {
            Some(code) => (code, prefix == Some(code) && separator == Some(b' ')),
            None => {
                let code = prefix.ok_or(ProviderError::Protocol)?;
                match separator {
                    Some(b' ') => (code, true),
                    Some(b'-') => (code, false),
                    _ => return Err(ProviderError::Protocol),
                }
            }
        };
        self.code = Some(code);
        self.lines.push(line);
        Ok(done.then(|| Reply {
            code,
            lines: std::mem::take(&mut self.lines),
        }))
    }
}

fn reply_code(line: &[u8]) -> Option<u16> {
    let digits = line.get(..3)?;
    if !(b'1'..=b'5').contains(&digits[0]) || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(
        u16::from(digits[0] - b'0') * 100
            + u16::from(digits[1] - b'0') * 10
            + u16::from(digits[2] - b'0'),
    )
}

pub(super) fn valid_arg(arg: &[u8]) -> bool {
    !arg.iter().any(|&b| matches!(b, 0 | b'\r' | b'\n'))
}

pub(super) fn command(verb: &'static [u8], arg: Option<&[u8]>) -> Result<Zeroizing<Vec<u8>>> {
    let mut line = Zeroizing::new(Vec::new());
    if let Some(arg) = arg {
        if arg.len() > MAX_LINE || !valid_arg(arg) {
            return Err(ProviderError::PathUnrepresentable);
        }
        let escaped = arg.iter().filter(|&&b| b == 0xff).count();
        let len = verb.len() + 1 + arg.len() + escaped + 2;
        if len > MAX_LINE {
            return Err(ProviderError::PathUnrepresentable);
        }
        // Preallocate the complete command so PASS never reallocates an
        // allocation containing a fragment of the password.
        line.reserve_exact(len);
        line.extend_from_slice(verb);
        line.push(b' ');
        for &b in arg {
            line.push(b);
            // ProFTPD reads commands through its Telnet control-line reader.
            if b == 0xff {
                line.push(b);
            }
        }
    } else {
        line.extend_from_slice(verb);
    }
    line.extend_from_slice(b"\r\n");
    Ok(line)
}

fn decimal<T: std::str::FromStr>(bytes: &[u8]) -> Result<T> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return Err(ProviderError::Protocol);
    }
    std::str::from_utf8(bytes)
        .map_err(|_| ProviderError::Protocol)?
        .parse()
        .map_err(|_| ProviderError::Protocol)
}

fn split_at_byte(bytes: &[u8], delimiter: u8) -> Option<(&[u8], &[u8])> {
    let at = bytes.iter().position(|&byte| byte == delimiter)?;
    Some((&bytes[..at], &bytes[at + 1..]))
}

fn tuple(text: &[u8]) -> Result<&[u8]> {
    let open = text
        .iter()
        .position(|&b| b == b'(')
        .ok_or(ProviderError::Protocol)?;
    let close = text[open + 1..]
        .iter()
        .position(|&b| b == b')')
        .ok_or(ProviderError::Protocol)?;
    Ok(&text[open + 1..open + 1 + close])
}

pub(super) fn epsv(text: &[u8]) -> Result<u16> {
    // The delimiter can itself be a parenthesis. The grammar and final
    // delimiter matter, so find the enclosing pair from both ends.
    let open = text
        .iter()
        .position(|&b| b == b'(')
        .ok_or(ProviderError::Protocol)?;
    let close = text
        .iter()
        .rposition(|&b| b == b')')
        .ok_or(ProviderError::Protocol)?;
    let value = text.get(open + 1..close).ok_or(ProviderError::Protocol)?;
    let [a, b, c, rest @ .., d] = value else {
        return Err(ProviderError::Protocol);
    };
    if !(33..=126).contains(a) || a != b || b != c || c != d {
        return Err(ProviderError::Protocol);
    }
    nonzero_port(decimal(rest)?)
}

pub(super) fn pasv(text: &[u8]) -> Result<u16> {
    let mut fields = tuple(text)?.split(|&b| b == b',');
    // Ignore all four advertised address octets, including their values.
    for _ in 0..4 {
        fields.next().ok_or(ProviderError::Protocol)?;
    }
    let high: u8 = decimal(fields.next().ok_or(ProviderError::Protocol)?)?;
    let low: u8 = decimal(fields.next().ok_or(ProviderError::Protocol)?)?;
    if fields.next().is_some() {
        return Err(ProviderError::Protocol);
    }
    nonzero_port(u16::from_be_bytes([high, low]))
}

fn nonzero_port(port: u16) -> Result<u16> {
    if port == 0 {
        Err(ProviderError::Protocol)
    } else {
        Ok(port)
    }
}

pub(super) fn size(text: &[u8]) -> Result<u64> {
    decimal(text.trim_ascii())
}

pub(super) fn mdtm(text: &[u8]) -> Result<UtcTime> {
    let text = text.trim_ascii();
    let (main, fraction) = split_at_byte(text, b'.').unwrap_or((text, &[]));
    if main.len() != 14
        || !main.iter().all(u8::is_ascii_digit)
        || (!fraction.is_empty() && !fraction.iter().all(u8::is_ascii_digit))
        || text.ends_with(b".")
    {
        return Err(ProviderError::Protocol);
    }
    let time = std::str::from_utf8(main).map_err(|_| ProviderError::Protocol)?;
    format!(
        "{}-{}-{}T{}:{}:{}Z",
        &time[..4],
        &time[4..6],
        &time[6..8],
        &time[8..10],
        &time[10..12],
        &time[12..14]
    )
    .parse()
}

fn facts(line: &[u8]) -> Result<(&[u8], Option<Metadata>)> {
    let (facts, name) = split_at_byte(line, b' ').ok_or(ProviderError::Protocol)?;
    let mut meta = Metadata::default();
    if !facts.is_empty() && !facts.ends_with(b";") {
        return Err(ProviderError::Protocol);
    }
    for fact in facts
        .strip_suffix(b";")
        .unwrap_or(facts)
        .split(|&b| b == b';')
    {
        if fact.is_empty() && facts.is_empty() {
            break;
        }
        let (key, val) = split_at_byte(fact, b'=').ok_or(ProviderError::Protocol)?;
        if key.eq_ignore_ascii_case(b"type") {
            if meta.kind.is_some() {
                return Err(ProviderError::Protocol);
            }
            meta.kind = Some(if val.eq_ignore_ascii_case(b"file") {
                EntryType::File
            } else if val.eq_ignore_ascii_case(b"dir") {
                EntryType::Directory
            } else if val.eq_ignore_ascii_case(b"cdir") || val.eq_ignore_ascii_case(b"pdir") {
                return Ok((name, None));
            } else if val
                .get(..13)
                .is_some_and(|kind| kind.eq_ignore_ascii_case(b"OS.unix=slink"))
            {
                EntryType::Symlink
            } else {
                EntryType::Other
            });
        } else if key.eq_ignore_ascii_case(b"size") {
            if meta.size.replace(decimal(val)?).is_some() {
                return Err(ProviderError::Protocol);
            }
        } else if key.eq_ignore_ascii_case(b"modify")
            && meta.mtime_utc.replace(mdtm(val)?).is_some()
        {
            return Err(ProviderError::Protocol);
        }
    }
    if name.is_empty() {
        return Err(ProviderError::Protocol);
    }
    Ok((name, Some(meta)))
}

pub(super) fn mlst(reply: &Reply) -> Result<(&[u8], Metadata)> {
    let [_, line, _] = reply.lines.as_slice() else {
        return Err(ProviderError::Protocol);
    };
    let (name, meta) = facts(line.strip_prefix(b" ").ok_or(ProviderError::Protocol)?)?;
    let meta = if meta.is_none() {
        Metadata {
            kind: Some(EntryType::Directory),
            ..Metadata::default()
        }
    } else {
        meta.ok_or(ProviderError::Protocol)?
    };
    Ok((name, meta))
}

pub(super) fn mlsd(line: &[u8]) -> Result<Option<ListingEntry>> {
    let (name, meta) = facts(line)?;
    meta.map(|meta| entry(name, meta)).transpose()
}

fn entry(name: &[u8], meta: Metadata) -> Result<ListingEntry> {
    Ok(ListingEntry {
        name: ByteName::new(name.to_vec()).map_err(|_| ProviderError::Protocol)?,
        meta,
    })
}

/// Parse Unix long listings. Unrecognised entries fail the whole listing
/// so a partial enumeration cannot be used to prove absence.
pub(super) fn list(line: &[u8]) -> Result<Option<ListingEntry>> {
    if let Some(total) = line.strip_prefix(b"total ") {
        decimal::<u64>(total.trim_ascii())?;
        return Ok(None);
    }
    let mut rest = line;
    let mut columns = [&[][..]; 8];
    for field in &mut columns {
        rest = rest.trim_ascii_start();
        let end = rest
            .iter()
            .position(u8::is_ascii_whitespace)
            .ok_or(ProviderError::Protocol)?;
        *field = &rest[..end];
        rest = &rest[end..];
    }
    let permissions = columns[0];
    if !(10..=11).contains(&permissions.len())
        || !permissions[1..10].iter().all(|b| b"rwxstST-".contains(b))
    {
        return Err(ProviderError::Protocol);
    }
    let kind = match permissions[0] {
        b'-' => EntryType::File,
        b'd' => EntryType::Directory,
        b'l' => EntryType::Symlink,
        b'b' | b'c' | b'p' | b's' => EntryType::Other,
        _ => return Err(ProviderError::Protocol),
    };
    decimal::<u64>(columns[1])?;
    let mut name = rest.get(1..).ok_or(ProviderError::Protocol)?;
    // Extra padding and a leading whitespace byte in the name are indistinguishable.
    // `is_ascii_whitespace` leaves out the vertical tab.
    if name
        .first()
        .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == 0x0b)
    {
        return Err(ProviderError::Protocol);
    }
    if matches!(name, b"." | b"..") {
        return Ok(None);
    }
    let mut meta = Metadata {
        kind: Some(kind),
        ..Metadata::default()
    };
    if kind == EntryType::Symlink {
        let mut separators = name
            .windows(4)
            .enumerate()
            .filter(|(_, bytes)| *bytes == b" -> ");
        let (delimiter, _) = separators.next().ok_or(ProviderError::Protocol)?;
        if separators.next().is_some() {
            return Err(ProviderError::Protocol);
        }
        meta.link_target = Some(
            ByteString::new(name[delimiter + 4..].to_vec()).map_err(|_| ProviderError::Protocol)?,
        );
        name = &name[..delimiter];
    } else if kind == EntryType::File {
        meta.size = Some(decimal(columns[4])?);
    }
    entry(name, meta).map(Some)
}
