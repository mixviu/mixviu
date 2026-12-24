use super::Result;
use craft_media::isobmff::boxes::BoxHeader;
use std::{fs::File, os::unix::fs::FileExt};

// Bound total sample expansion across tracks and fragments before craft-media
// builds its sample vectors and indexes. The input cap alone does not do this.
const MAX_SAMPLES: u64 = 1_000_000;
const MAX_TRACKS: u32 = 256;
const MAX_BOXES: u32 = 250_000;
const MAX_EDITS: u32 = 16;
const MAX_GROUP_DESCRIPTIONS: u32 = 256;
// Multiple sgpd boxes on a track can have different grouping types.
const MAX_TOTAL_GROUP_DESCRIPTIONS: u32 = MAX_TRACKS * MAX_GROUP_DESCRIPTIONS;

#[derive(Debug)]
pub(in crate::decode) struct EntryLimit {
    pub(in crate::decode) kind: &'static str,
    count: u32,
    cap: u32,
    total: bool,
}

impl std::fmt::Display for EntryLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.total {
            write!(
                f,
                "MP4: {} boxes have at least {} entries in total, exceeding the file cap of {}",
                self.kind, self.count, self.cap
            )
        } else {
            write!(
                f,
                "MP4: {} box has {} entries, exceeding the cap of {}",
                self.kind, self.count, self.cap
            )
        }
    }
}

impl std::error::Error for EntryLimit {}

pub(super) fn check(file: &File, len: u64) -> Result<()> {
    Scan {
        file,
        len,
        samples_left: sample_limit(len),
        tracks: 0,
        boxes_left: MAX_BOXES,
        group_descriptions: 0,
    }
    .boxes(*b"root", 0, len)
}

fn sample_limit(len: u64) -> u64 {
    // A 4-bit stz2 table packs two samples into each byte.
    (2 * len).min(MAX_SAMPLES)
}

struct Scan<'a> {
    file: &'a File,
    len: u64,
    samples_left: u64,
    tracks: u32,
    boxes_left: u32,
    group_descriptions: u32,
}

impl Scan<'_> {
    fn boxes(&mut self, parent: [u8; 4], mut pos: u64, end: u64) -> Result<()> {
        while pos < end {
            self.boxes_left = self
                .boxes_left
                .checked_sub(1)
                .ok_or_else(|| format!("MP4: box count exceeds MAX_BOXES ({MAX_BOXES})"))?;
            let mut buf = [0; 32];
            let n = (end - pos).min(buf.len() as u64) as usize;
            self.file.read_exact_at(&mut buf[..n], pos)?;
            if parent == *b"root" && n == 4 && buf[..4] == [0; 4] {
                break; // QuickTime terminator
            }
            let header = BoxHeader::parse(&buf[..n])?;
            let size = header.size.unwrap_or(end - pos);
            if size < header.header_len || size > end - pos {
                return Err(format!("MP4: truncated {} box", header.kind).into());
            }
            let body = pos + header.header_len;
            pos += size;
            let kind = header.kind.0;
            match (&parent, &kind) {
                (b"moov", b"trak") => {
                    self.tracks += 1;
                    if self.tracks > MAX_TRACKS {
                        return Err(
                            format!("MP4: track count exceeds MAX_TRACKS ({MAX_TRACKS})").into(),
                        );
                    }
                    self.boxes(kind, body, pos)?;
                }
                (b"root", b"moov" | b"moof")
                | (b"trak", b"mdia" | b"edts")
                | (b"mdia", b"minf")
                | (b"minf", b"stbl")
                | (b"moof", b"traf") => self.boxes(kind, body, pos)?,
                (b"stbl", b"stsz" | b"stz2" | b"stts" | b"ctts") | (b"traf", b"trun") => {
                    self.table(kind, body, pos - body)?;
                }
                (b"edts", b"elst") | (b"stbl" | b"traf", b"sgpd") => {
                    self.check_entry_count(kind, body, pos - body)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn check_entry_count(&mut self, kind: [u8; 4], body: u64, len: u64) -> Result<()> {
        let (name, cap, offset) = if &kind == b"elst" {
            ("elst", MAX_EDITS, 4)
        } else {
            let mut version = [0];
            if len == 0 {
                return Err("MP4: truncated sgpd box".into());
            }
            self.file.read_exact_at(&mut version, body)?;
            // Match craft-media's sgpd layout: it reads default_length
            // from v1 and default_sample_description_index from v2 onwards.
            let version = version[0];
            let offset = 8 + 4 * u64::from(version >= 1) + 4 * u64::from(version >= 2);
            ("sgpd", MAX_GROUP_DESCRIPTIONS, offset)
        };
        if len < offset + 4 {
            return Err(format!("MP4: truncated {name} box").into());
        }
        let mut count = [0; 4];
        self.file.read_exact_at(&mut count, body + offset)?;
        let count = u32::from_be_bytes(count);
        if count > cap {
            return Err(EntryLimit {
                kind: name,
                count,
                cap,
                total: false,
            }
            .into());
        }
        if &kind == b"sgpd" {
            self.group_descriptions += count;
            if self.group_descriptions > MAX_TOTAL_GROUP_DESCRIPTIONS {
                return Err(EntryLimit {
                    kind: name,
                    count: self.group_descriptions,
                    cap: MAX_TOTAL_GROUP_DESCRIPTIONS,
                    total: true,
                }
                .into());
            }
        }
        Ok(())
    }

    fn table(&mut self, kind: [u8; 4], body: u64, len: u64) -> Result<()> {
        let mut header = [0; 12];
        let sized = matches!(&kind, b"stsz" | b"stz2");
        let header_len = if sized { 12 } else { 8 };
        if len < header_len as u64 {
            return Err("MP4: truncated sample table".into());
        }
        self.file.read_exact_at(&mut header[..header_len], body)?;
        let field = u64::from(u32::from_be_bytes(header[4..8].try_into()?));
        let count = if sized {
            u64::from(u32::from_be_bytes(header[8..12].try_into()?))
        } else {
            field
        };
        let available = len - header_len as u64;
        let limit = sample_limit(self.len);
        if count > limit {
            return Err(format!("MP4: sample count exceeds {limit} (MAX_SAMPLES {MAX_SAMPLES}, at most two per input byte)").into());
        }
        match &kind {
            b"stsz" if field != 0 && count * field > self.len => {
                return Err("MP4: sample sizes exceed input length".into());
            }
            b"stsz" if field == 0 && count * 4 > available => {
                return Err("MP4: truncated stsz sample table".into());
            }
            b"stz2" if (count * (field & 255)).div_ceil(8) > available => {
                return Err("MP4: truncated stz2 sample table".into());
            }
            b"stts" | b"ctts" => {
                if count * 8 > available {
                    return Err("MP4: truncated timing sample table".into());
                }
                let mut total = 0;
                // Read runs in blocks, with no allocation based on the declared count.
                let mut buf = [0; 4096];
                for offset in (0..count * 8).step_by(buf.len()) {
                    let n = (count * 8 - offset).min(buf.len() as u64) as usize;
                    self.file.read_exact_at(&mut buf[..n], body + 8 + offset)?;
                    for entry in buf[..n].chunks_exact(8) {
                        total += u64::from(u32::from_be_bytes(entry[..4].try_into()?));
                    }
                    if total > limit {
                        return Err(format!("MP4: timing run sample count exceeds {limit} (MAX_SAMPLES {MAX_SAMPLES}, at most two per input byte)").into());
                    }
                }
                return Ok(());
            }
            _ => {}
        }
        self.samples_left = self
            .samples_left
            .checked_sub(count)
            .ok_or_else(|| format!("MP4: total sample count exceeds {limit} (MAX_SAMPLES {MAX_SAMPLES}, at most two per input byte)"))?;
        Ok(())
    }
}
