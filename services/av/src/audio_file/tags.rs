use super::{Result, Tags};
use craft_audio::flac::StreamInfo;

const FIELDS: [(&str, &[u8; 4]); 5] = [
    ("title", b"TIT2"),
    ("artist", b"TPE1"),
    ("album", b"TALB"),
    ("date", b"TDRC"),
    ("comment", b"COMM"),
];

fn syncsafe(n: usize) -> [u8; 4] {
    [21, 14, 7, 0].map(|shift| ((n >> shift) & 127) as u8)
}

fn from_syncsafe(bytes: &[u8]) -> Result<usize> {
    if bytes.len() != 4 || bytes.iter().any(|b| *b >= 128) {
        return Err("ID3: invalid syncsafe integer".into());
    }
    Ok(bytes.iter().fold(0, |n, b| n << 7 | usize::from(*b)))
}

pub(super) fn write_id3(tags: &Tags) -> Vec<u8> {
    if tags.is_empty() {
        return Vec::new();
    }
    let mut frames = Vec::new();
    for (key, id) in FIELDS {
        let Some(value) = tags.get(key) else { continue };
        let prefix: &[u8] = if id == b"COMM" { b"\x03eng\0" } else { b"\x03" };
        frames.extend_from_slice(id);
        frames.extend_from_slice(&syncsafe(prefix.len() + value.len()));
        frames.extend_from_slice(&[0, 0]);
        frames.extend_from_slice(prefix);
        frames.extend_from_slice(value.as_bytes());
    }
    let mut bytes = b"ID3\x04\x00\x00".to_vec();
    bytes.extend_from_slice(&syncsafe(frames.len()));
    bytes.extend(frames);
    bytes
}

pub(super) fn read_id3(bytes: &[u8]) -> Result<(&[u8], Tags)> {
    let mut tags = Tags::new();
    if !bytes.starts_with(b"ID3") {
        return Ok((bytes, tags));
    }
    let header = bytes.get(..10).ok_or("ID3: truncated header")?;
    let (version, flags) = (header[3], header[5]);
    let size = from_syncsafe(&header[6..])?;
    let mut frames = bytes.get(10..10 + size).ok_or("ID3: truncated tag")?;
    let rest = bytes
        .get(
            10 + size
                + if version == 4 && flags & 0x10 != 0 {
                    10
                } else {
                    0
                }..,
        )
        .ok_or("ID3: truncated footer")?;
    // ID3v2.2 shares the ten-byte tag header. Its three-byte sizes
    // are in the frame headers, which av skips.
    if !matches!(version, 3 | 4) || flags & 0x80 != 0 {
        return Ok((rest, tags));
    }
    if flags & 0x40 != 0 {
        let len = frames.get(..4).ok_or("ID3: truncated extended header")?;
        let len = if version == 4 {
            from_syncsafe(len)?
        } else {
            (u32::from_be_bytes(len.try_into()?) as usize)
                .checked_add(4)
                .ok_or("ID3: invalid extended header size")?
        };
        if len < if version == 4 { 6 } else { 10 } {
            return Err("ID3: invalid extended header size".into());
        }
        frames = frames.get(len..).ok_or("ID3: truncated extended header")?;
    }
    while let Some(head) = frames.get(..10).filter(|h| h[0] != 0) {
        let len = if version == 4 {
            from_syncsafe(&head[4..8])?
        } else {
            u32::from_be_bytes(head[4..8].try_into()?) as usize
        };
        let (body, remaining) = frames[10..]
            .split_at_checked(len)
            .ok_or("ID3: truncated frame")?;
        frames = remaining;
        let field = FIELDS
            .iter()
            .find(|(_, id)| **id == head[..4])
            .map(|(key, _)| *key)
            .or_else(|| (&head[..4] == b"TYER").then_some("date"));
        if let Some(field) = field
            && head[9] == 0
            && let Some(value) = read_text(body, field == "comment")
        {
            tags.entry(field.into()).or_insert(value);
        }
    }
    if !is_padding(frames) {
        return Err("ID3: truncated frame header or invalid padding".into());
    }
    Ok((rest, tags))
}

pub(super) fn is_padding(bytes: &[u8]) -> bool {
    bytes.iter().all(|&byte| byte == 0)
}

pub(super) fn strip_trailing_metadata<'a>(
    mut bytes: &'a [u8],
    tags: &mut Tags,
) -> Result<&'a [u8]> {
    loop {
        let nonzero = bytes
            .iter()
            .rposition(|&byte| byte != 0)
            .map_or(0, |i| i + 1);
        if let Some(at) = id3v1_offset(bytes, nonzero) {
            let tag = &bytes[at..at + 128];
            for (name, range) in [
                ("title", 3..33),
                ("artist", 33..63),
                ("album", 63..93),
                ("date", 93..97),
                ("comment", 97..127),
            ] {
                let text: String = tag[range]
                    .iter()
                    .take_while(|&&byte| byte != 0)
                    .map(|&byte| char::from(byte))
                    .collect();
                let text = text.trim_end();
                if !text.is_empty() {
                    tags.entry(name.into()).or_insert_with(|| text.into());
                }
            }
            bytes = &bytes[..at];
            continue;
        }
        // An APEv2 footer ends in eight reserved zeros. Find it even if
        // further zero padding follows, without shortening an audio frame.
        // Version, size, count and flags may themselves end in zero bytes.
        let start = nonzero.saturating_sub(24);
        let Some(footer_at) = bytes[start..nonzero]
            .windows(8)
            .rposition(|p| p == b"APETAGEX")
            .map(|i| start + i)
        else {
            break;
        };
        let Some(footer) = bytes.get(footer_at..footer_at + 32) else {
            break;
        };
        if !is_padding(&bytes[footer_at + 24..]) {
            break;
        }
        let version = u32::from_le_bytes(footer[8..12].try_into()?);
        if version != 2000 {
            break;
        }
        let size = u32::from_le_bytes(footer[12..16].try_into()?) as usize;
        let flags = u32::from_le_bytes(footer[20..24].try_into()?);
        // Bits 29 (is a header) and 30 (no footer) cannot describe a footer.
        if size < 32 || flags & 0x6000_0000 != 0 {
            return Err("APEv2: invalid footer".into());
        }
        let mut at = (footer_at + 32)
            .checked_sub(size)
            .ok_or("APEv2: truncated tag")?;
        if flags & 0x8000_0000 != 0 {
            let header = at.checked_sub(32).ok_or("APEv2: missing header")?;
            if !bytes[header..at].starts_with(b"APETAGEX") {
                return Err("APEv2: missing header".into());
            }
            at = header;
        }
        bytes = &bytes[..at];
    }
    Ok(bytes)
}

fn id3v1_offset(bytes: &[u8], nonzero: usize) -> Option<usize> {
    let exact = bytes.len().checked_sub(128)?;
    let is_tag = |at: usize| {
        // A preceding APEv2 footer also contains the bytes "TAG".
        bytes[at..].starts_with(b"TAG") && (at < 3 || !bytes[at - 3..].starts_with(b"APETAGEX"))
    };
    if is_tag(exact) {
        return Some(exact);
    }
    // A padded tag must still cover the last nonzero byte. Its own trailing
    // fields may contain zeros, so look for its start within that window.
    let start = nonzero.saturating_sub(128);
    let end = nonzero.saturating_sub(3).min(exact);
    (start..=end).find(|&at| {
        is_tag(at)
            && bytes[at + 93..at + 97]
                .iter()
                .all(|&byte| byte.is_ascii_digit() || matches!(byte, 0 | b' '))
    })
}

fn read_text(bytes: &[u8], comment: bool) -> Option<String> {
    let (&encoding, body) = bytes.split_first()?;
    let body = if comment {
        let text = body.get(3..)?;
        let width = if matches!(encoding, 1 | 2) { 2 } else { 1 };
        let end = text
            .chunks_exact(width)
            .position(|c| c.iter().all(|&b| b == 0))?;
        &text[(end + 1) * width..]
    } else {
        body
    };
    let value = match encoding {
        0 => body.iter().map(|&b| char::from(b)).collect(),
        1 | 2 => {
            let (body, little) = match body {
                [0xff, 0xfe, body @ ..] if encoding == 1 => (body, true),
                [0xfe, 0xff, body @ ..] if encoding == 1 => (body, false),
                _ => (body, false),
            };
            let units = body.chunks_exact(2).map(|b| {
                if little {
                    u16::from_le_bytes([b[0], b[1]])
                } else {
                    u16::from_be_bytes([b[0], b[1]])
                }
            });
            char::decode_utf16(units)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect()
        }
        3 => String::from_utf8_lossy(body).into_owned(),
        _ => return None,
    };
    Some(value.trim_end_matches('\0').to_owned())
}

pub(super) fn read_comments(mut body: &[u8]) -> Result<Tags> {
    fn take_len(body: &mut &[u8]) -> Result<usize> {
        let (head, rest) = body
            .split_at_checked(4)
            .ok_or("truncated Vorbis comment length")?;
        *body = rest;
        Ok(u32::from_le_bytes(head.try_into()?) as usize)
    }
    let vendor = take_len(&mut body)?;
    body = body
        .get(vendor..)
        .ok_or("truncated Vorbis comment vendor")?;
    let count = take_len(&mut body)?;
    let mut tags = Tags::new();
    for _ in 0..count {
        let len = take_len(&mut body)?;
        let (comment, rest) = body
            .split_at_checked(len)
            .ok_or("truncated Vorbis comment")?;
        body = rest;
        if let Ok(comment) = std::str::from_utf8(comment)
            && let Some((key, value)) = comment.split_once('=')
            && let Some((field, _)) = FIELDS
                .iter()
                .find(|(field, _)| field.eq_ignore_ascii_case(key))
        {
            tags.entry((*field).to_owned())
                .or_insert_with(|| value.to_owned());
        }
    }
    Ok(tags)
}

pub(super) fn read_flac(mut bytes: &[u8]) -> Result<(StreamInfo, Tags, &[u8])> {
    let mut tags = Tags::new();
    let mut info = None;
    loop {
        let head = bytes.get(..4).ok_or("FLAC: truncated metadata header")?;
        let len = u32::from_be_bytes([0, head[1], head[2], head[3]]) as usize;
        let block = bytes
            .get(4..4 + len)
            .ok_or("FLAC: truncated metadata block")?;
        match (head[0] & 127, info.is_some()) {
            (0, false) if len == 34 => info = Some(StreamInfo::parse(block)?),
            (_, false) | (0 | 127, true) => return Err("FLAC: invalid metadata block".into()),
            (4, true) => tags.extend(read_comments(block)?),
            _ => {}
        }
        bytes = &bytes[4 + len..];
        if head[0] & 128 != 0 {
            return Ok((info.ok_or("FLAC: no STREAMINFO")?, tags, bytes));
        }
    }
}
