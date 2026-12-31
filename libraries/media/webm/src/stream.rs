//! Finite-file incremental demuxing. Memory is bounded metadata plus one block.
use crate::{Demuxer, Error, Packet, Result, children, reader::signed, uint, vint};
use std::io::{Read, Seek, SeekFrom};

const LIMIT: u64 = 64 * 1024 * 1024;
const CLUSTER: u64 = 0x1f43b675;
const CUES: u64 = 0x1c53bb6b;

#[derive(Debug)]
pub struct OwnedPacket {
    pub track: u64,
    pub timestamp: i64,
    pub key_frame: bool,
    pub data: Vec<u8>,
    pub duration: Option<u64>,
    pub discard_padding_ns: i64,
}
impl OwnedPacket {
    pub fn as_packet(&self) -> Packet<'_> {
        Packet {
            track: self.track,
            timestamp: self.timestamp,
            key_frame: self.key_frame,
            data: &self.data,
            duration: self.duration,
            discard_padding_ns: self.discard_padding_ns,
        }
    }
}
struct Header {
    id: u64,
    start: u64,
    body: u64,
    end: u64,
    unknown: bool,
}
fn declared_header(r: &mut (impl Read + Seek), end: u64) -> Result<Header> {
    let start = r.stream_position()?;
    let mut bytes = Vec::with_capacity(12);
    for id in [true, false] {
        let mut b = [0];
        read_exact(r, &mut b)?;
        let n = b[0].leading_zeros() as usize + 1;
        if n > if id { 4 } else { 8 } {
            return Err(Error::SizeOverflow);
        }
        bytes.push(b[0]);
        for _ in 1..n {
            read_exact(r, &mut b)?;
            bytes.push(b[0]);
        }
    }
    let mut p = 0;
    let (id, _) = vint(&bytes, &mut p, true)?;
    let (size, unknown) = vint(&bytes, &mut p, false)?;
    let body = r.stream_position()?;
    if unknown && id != 0x18538067 {
        return Err(Error::Invalid("unknown element size"));
    }
    let next = if unknown {
        end
    } else {
        body.checked_add(size).ok_or(Error::SizeOverflow)?
    };
    Ok(Header {
        id,
        start,
        body,
        end: next,
        unknown,
    })
}
fn header(r: &mut (impl Read + Seek), end: u64) -> Result<Header> {
    let h = declared_header(r, end)?;
    if h.end > end {
        return Err(Error::Truncated);
    }
    Ok(h)
}
fn read_exact(r: &mut impl Read, bytes: &mut [u8]) -> Result<()> {
    r.read_exact(bytes).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            Error::Truncated
        } else {
            Error::Io(e)
        }
    })
}
fn payload(r: &mut (impl Read + Seek), h: &Header) -> Result<Vec<u8>> {
    if h.end - h.body > LIMIT {
        return Err(Error::Invalid("element size limit"));
    }
    r.seek(SeekFrom::Start(h.body))?;
    let mut b = vec![0; (h.end - h.body) as usize];
    read_exact(r, &mut b)?;
    Ok(b)
}

/// Read + Seek demuxer with independent ownership of each returned packet.
/// Open reads metadata only, stopping at the first Cluster. SeekHead targets
/// supply metadata stored later; without SeekHead, cues are discovered lazily
/// on traversal or seek. Unknown-size Clusters and lacing are refused, as in
/// Demuxer. Wrap files in BufReader to avoid small physical reads.
pub struct Reader<R> {
    source: R,
    segment: u64,
    segment_end: u64,
    unknown_segment_end: bool,
    end: u64,
    partial: bool,
    first: u64,
    next: u64,
    cluster_end: u64,
    base: i64,
    // A bounded metadata-only EBML document reuses Demuxer's metadata parser
    // and validation. It contains no Cluster and never retains packet indexes.
    metadata: Vec<u8>,
    cues_loaded: bool,
    track_numbers: Vec<u64>,
}
impl<R: Read + Seek> Reader<R> {
    pub fn open(source: R) -> Result<Self> {
        Self::open_inner(source, false)
    }
    /// Open with complete metadata even if the file ends inside its Segment
    /// or a Cluster. Yield complete packets up to the cut, then Truncated.
    pub fn open_partial(source: R) -> Result<Self> {
        Self::open_inner(source, true)
    }
    fn open_inner(mut source: R, partial: bool) -> Result<Self> {
        let end = source.seek(SeekFrom::End(0))?;
        source.seek(SeekFrom::Start(0))?;
        let h = header(&mut source, end)?;
        if h.id != 0x1a45dfa3 {
            return Err(Error::Invalid("missing EBML header"));
        }
        let mut metadata = Vec::new();
        append_metadata(&mut metadata, h.id, &payload(&mut source, &h)?)?;
        let mut s = declared_header(&mut source, end)?;
        while s.id == 0xec {
            if s.end > end {
                return Err(Error::Truncated);
            }
            source.seek(SeekFrom::Start(s.end))?;
            s = declared_header(&mut source, end)?;
        }
        if s.end > end && !partial {
            return Err(Error::Truncated);
        }
        if s.id != 0x18538067 || s.end < end {
            return Err(Error::Invalid("expected one Segment"));
        }
        metadata.extend([0x18, 0x53, 0x80, 0x67, 0xff]);
        let mut this = Self {
            source,
            segment: s.body,
            segment_end: s.end,
            unknown_segment_end: s.unknown,
            end,
            partial,
            first: end,
            next: s.body,
            cluster_end: 0,
            base: 0,
            metadata,
            cues_loaded: false,
            track_numbers: Vec::new(),
        };
        let mut targets = Vec::new();
        // The file's one Info and one Tracks, once read.
        let mut read = Vec::new();
        while this.next < end {
            this.source.seek(SeekFrom::Start(this.next))?;
            let h = this.segment_child()?;
            if h.id == CLUSTER {
                this.first = h.start;
                break;
            }
            if h.id == 0x114d9b74 {
                let data = payload(&mut this.source, &h)?;
                for entry in children(&data) {
                    let entry = entry?;
                    if entry.id != 0x4dbb {
                        continue;
                    }
                    let (mut id, mut pos) = (0, None);
                    for f in children(entry.data) {
                        let f = f?;
                        match f.id {
                            0x53ab => id = uint(f.data)?,
                            0x53ac => pos = Some(uint(f.data)?),
                            _ => {}
                        }
                    }
                    if matches!(id, 0x1549a966 | 0x1654ae6b | CUES) {
                        if targets.len() >= 64 {
                            return Err(Error::Invalid("seek entry limit"));
                        }
                        targets.push((id, pos.ok_or(Error::Invalid("seek position"))?));
                    }
                }
            }
            this.metadata_element(&h)?;
            if matches!(h.id, 0x1549a966 | 0x1654ae6b) {
                read.push(h.id);
            }
            this.next = h.end;
        }
        // A SeekHead is a hint: an entry that names nothing usable is left out,
        // and one can't put a second Info or Tracks beside those already read.
        for (id, offset) in targets {
            let pos = this
                .segment
                .checked_add(offset)
                .ok_or(Error::SizeOverflow)?;
            if pos < this.next || read.contains(&id) {
                continue;
            }
            this.source.seek(SeekFrom::Start(pos))?;
            let h = match header(&mut this.source, end) {
                Err(Error::Io(error)) => return Err(Error::Io(error)),
                Err(_) => continue,
                Ok(h) if h.id != id => continue,
                Ok(h) => h,
            };
            this.metadata_element(&h)?;
            if id != CUES {
                read.push(id);
            }
        }
        this.track_numbers = this.metadata()?.tracks.iter().map(|t| t.number).collect();
        this.next = this.first;
        Ok(this)
    }
    /// Borrowed metadata view; packets are empty. Cue targets are validated on
    /// seek, not on open. Duration is in container ticks, scale_ns in ns/tick.
    pub fn metadata(&self) -> Result<Demuxer<'_>> {
        Demuxer::parse(&self.metadata, false)
    }
    fn segment_child(&mut self) -> Result<Header> {
        let h = declared_header(&mut self.source, self.end)?;
        if h.end > self.end
            && !(self.partial
                && h.id == CLUSTER
                && (self.unknown_segment_end || h.end <= self.segment_end))
        {
            return Err(Error::Truncated);
        }
        Ok(h)
    }
    fn metadata_element(&mut self, h: &Header) -> Result<()> {
        if matches!(h.id, 0x1549a966 | 0x1654ae6b | CUES) {
            append_metadata(&mut self.metadata, h.id, &payload(&mut self.source, h)?)?;
            if h.id == CUES {
                self.cues_loaded = true;
            }
        }
        Ok(())
    }
    pub fn rewind(&mut self) {
        self.next = self.first;
        self.cluster_end = 0;
    }
    pub fn next_packet(&mut self) -> Result<Option<OwnedPacket>> {
        while self.next < self.end {
            self.source.seek(SeekFrom::Start(self.next))?;
            let h = if self.next < self.cluster_end {
                header(&mut self.source, self.cluster_end.min(self.end))?
            } else {
                self.segment_child()?
            };
            if h.start >= self.cluster_end && h.id == CLUSTER {
                // Keep self.next at the Cluster header until Timestamp validation
                // succeeds so repeated calls return the same error instead of
                // skipping past a malformed or cut Cluster.
                let mut at = h.body;
                let mut base = None;
                let limit = h.end.min(self.end);
                while at < limit {
                    self.source.seek(SeekFrom::Start(at))?;
                    let c = match header(&mut self.source, limit) {
                        Err(Error::Truncated) if base.is_some() && h.end > self.end => break,
                        result => result?,
                    };
                    if c.id == 0xe7 {
                        if base.is_some() {
                            return Err(Error::Invalid("duplicate Cluster Timestamp"));
                        }
                        base = Some(
                            i64::try_from(uint(&payload(&mut self.source, &c)?)?)
                                .map_err(|_| Error::SizeOverflow)?,
                        );
                    }
                    at = c.end;
                }
                self.base = base.ok_or(if h.end > self.end {
                    Error::Truncated
                } else {
                    Error::Invalid("Cluster missing Timestamp")
                })?;
                self.cluster_end = h.end;
                self.next = h.body;
            } else {
                self.next = h.end;
                if h.start < self.cluster_end && matches!(h.id, 0xa3 | 0xa0) {
                    let b = payload(&mut self.source, &h)?;
                    let (mut block, mut key, mut duration, mut padding) =
                        (b.as_slice(), None, None, 0);
                    if h.id == 0xa0 {
                        let mut found = None;
                        key = Some(true);
                        for f in children(&b) {
                            let f = f?;
                            match f.id {
                                0xa1 => found = Some(f.data),
                                0xfb => key = Some(false),
                                0x9b => duration = Some(uint(f.data)?),
                                0x75a2 => padding = signed(f.data)?,
                                _ => {}
                            }
                        }
                        block = found.ok_or(Error::Invalid("BlockGroup missing Block"))?;
                    }
                    let mut p = 0;
                    let (track, unknown) = vint(block, &mut p, false)?;
                    if unknown || track == 0 {
                        return Err(Error::Invalid("block track"));
                    }
                    let hdr = block.get(p..p + 3).ok_or(Error::Truncated)?;
                    if hdr[2] & 6 != 0 {
                        return Err(Error::UnsupportedLacing);
                    }
                    if !self.track_numbers.contains(&track) {
                        return Err(Error::Invalid("missing packet track"));
                    }
                    return Ok(Some(OwnedPacket {
                        track,
                        timestamp: self
                            .base
                            .checked_add(i64::from(i16::from_be_bytes([hdr[0], hdr[1]])))
                            .ok_or(Error::SizeOverflow)?,
                        key_frame: key.unwrap_or(hdr[2] & 128 != 0),
                        data: block[p + 3..].to_vec(),
                        duration,
                        discard_padding_ns: padding,
                    }));
                } else if h.start >= self.cluster_end && h.id == CUES && !self.cues_loaded {
                    self.metadata_element(&h)?;
                    self.metadata()?;
                }
            }
        }
        if self.segment_end > self.end || self.cluster_end > self.end {
            return Err(Error::Truncated);
        }
        Ok(None)
    }
    /// Seek to a video cue at/before container ticks. Audio preroll is the
    /// caller's responsibility. No matching cue leaves the cursor unchanged.
    pub fn seek(&mut self, timestamp: u64) -> Result<Option<u64>> {
        self.seek_cue(timestamp, false)
    }

    /// Verify the same cue as seek, but start at its cluster header so blocks
    /// preceding the keyframe are available for audio preroll.
    pub fn seek_cluster(&mut self, timestamp: u64) -> Result<Option<u64>> {
        self.seek_cue(timestamp, true)
    }

    fn seek_cue(&mut self, timestamp: u64, preroll: bool) -> Result<Option<u64>> {
        if !self.cues_loaded {
            let mut at = self.first;
            while at < self.end {
                self.source.seek(SeekFrom::Start(at))?;
                let h = match self.segment_child() {
                    Err(Error::Truncated) if self.partial => break,
                    result => result?,
                };
                self.metadata_element(&h)?;
                at = h.end;
                if self.cues_loaded {
                    break;
                }
            }
            self.cues_loaded = true;
        }
        let meta = self.metadata()?;
        let Some(video) = meta.tracks.iter().find(|t| t.kind == 1).map(|t| t.number) else {
            return Ok(None);
        };
        let Some(cue) = meta
            .cues
            .iter()
            .filter(|c| c.track == video && c.timestamp <= timestamp)
            .max_by_key(|c| c.timestamp)
        else {
            return Ok(None);
        };
        let (time, pos) = (
            cue.timestamp,
            self.segment
                .checked_add(cue.cluster_position)
                .ok_or(Error::SizeOverflow)?,
        );
        let saved = (self.next, self.cluster_end, self.base);
        let result = (|| {
            // Prove this is a top-level Cluster, not a forged header inside a
            // payload. Walk headers only; no packet index or payload scan.
            let mut at = self.first;
            while at < pos {
                self.source.seek(SeekFrom::Start(at))?;
                at = self.segment_child()?.end;
            }
            self.source.seek(SeekFrom::Start(at))?;
            let target = self.segment_child()?;
            if at != pos || target.id != CLUSTER {
                return Err(Error::Invalid("cue cluster"));
            }
            self.next = pos;
            self.cluster_end = 0;
            while self.next < self.end {
                let before = (self.next, self.cluster_end, self.base);
                let Some(p) = self.next_packet()? else {
                    break;
                };
                if self.next > target.end {
                    break;
                }
                if p.track == video && p.key_frame && u64::try_from(p.timestamp).ok() == Some(time)
                {
                    (self.next, self.cluster_end, self.base) =
                        if preroll { (pos, 0, 0) } else { before };
                    return Ok(Some(time));
                }
                if self.next >= self.cluster_end {
                    break;
                }
            }
            Err(Error::Invalid("cue keyframe"))
        })();
        if result.is_err() {
            (self.next, self.cluster_end, self.base) = saved;
        }
        result
    }
}
fn append_metadata(out: &mut Vec<u8>, id: u64, data: &[u8]) -> Result<()> {
    if out.len() as u64 + data.len() as u64 + 12 > LIMIT {
        return Err(Error::Invalid("metadata limit"));
    }
    let bytes = (id as u32).to_be_bytes();
    out.extend_from_slice(&bytes[bytes.iter().position(|b| *b != 0).unwrap_or(3)..]);
    out.extend_from_slice(&(data.len() as u64 | 1 << 56).to_be_bytes());
    out.extend_from_slice(data);
    Ok(())
}
