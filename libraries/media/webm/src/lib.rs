//! AV1 Main 8-bit 4:2:0 + optional Opus WebM. Timestamps are container ticks.
mod reader;
mod stream;
mod writer;
pub use reader::{Cue, Demuxer, Packet, Track};
pub use stream::{OwnedPacket, Reader};
pub use writer::{Opus, Video, Writer, av1_config};

/// A named chapter; starts use nanoseconds, independently of TimestampScale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chapter {
    pub start_ns: u64,
    pub title: String,
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Truncated,
    SizeOverflow,
    UnsupportedLacing,
    Invalid(&'static str),
    UnsupportedCodec(String),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
type Result<T> = std::result::Result<T, Error>;

fn vint(b: &[u8], p: &mut usize, id: bool) -> Result<(u64, bool)> {
    let first = *b.get(*p).ok_or(Error::Truncated)?;
    let n = first.leading_zeros() as usize + 1;
    if n > if id { 4 } else { 8 } {
        return Err(Error::SizeOverflow);
    }
    let end = p.checked_add(n).ok_or(Error::SizeOverflow)?;
    let bytes = b.get(*p..end).ok_or(Error::Truncated)?;
    let mut v = if id {
        first as u64
    } else {
        (first as u64) & (0xffu64 >> n)
    };
    for byte in &bytes[1..] {
        v = (v << 8) | *byte as u64;
    }
    *p = end;
    Ok((v, !id && v == (1u64 << (7 * n)) - 1))
}
struct Element<'a> {
    id: u64,
    data: &'a [u8],
    start: usize,
}
fn element<'a>(b: &'a [u8], p: &mut usize) -> Result<Element<'a>> {
    let start = *p;
    let (id, _) = vint(b, p, true)?;
    let (size, unknown) = vint(b, p, false)?;
    let body = *p;
    if unknown && id != 0x18538067 {
        return Err(Error::Invalid("unknown size only supported for Segment"));
    }
    let end = if unknown {
        b.len()
    } else {
        body.checked_add(usize::try_from(size).map_err(|_| Error::SizeOverflow)?)
            .ok_or(Error::SizeOverflow)?
    };
    let data = b.get(body..end).ok_or(Error::Truncated)?;
    // Masters only borrow data; leaf payloads must fit the packet budget.
    if !matches!(id, 0x18538067 | 0x1f43b675) && data.len() > 64 * 1024 * 1024 {
        return Err(Error::Invalid("element size limit"));
    }
    *p = end;
    Ok(Element { id, data, start })
}
fn uint(b: &[u8]) -> Result<u64> {
    if b.len() > 8 {
        return Err(Error::SizeOverflow);
    }
    Ok(b.iter().fold(0, |v, b| (v << 8) | *b as u64))
}
fn children(b: &[u8]) -> impl Iterator<Item = Result<Element<'_>>> {
    let mut p = 0;
    std::iter::from_fn(move || {
        if p == b.len() {
            return None;
        }
        let r = element(b, &mut p);
        if r.is_err() {
            p = b.len();
        }
        Some(r)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn chapter_file(chapters: Option<&[Chapter]>) -> Vec<u8> {
        let mut w = Writer::new(
            Cursor::new(Vec::new()),
            Video {
                width: 16,
                height: 16,
                codec_private: vec![0x81, 0, 12, 0],
            },
            None,
        )
        .unwrap();
        if let Some(chapters) = chapters {
            w.set_chapters(chapters).unwrap();
        }
        w.packet(1, 0, 3000, true, &[42]).unwrap();
        assert!(w.set_chapters(&[]).is_err());
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn chapters_round_trip_structure_and_seek_head() {
        let chapters: Vec<_> = [
            (0, "Intro"),
            (1_000_000_001, "Proxmox — HA"),
            (2_500_000_000, "End"),
        ]
        .into_iter()
        .map(|(start_ns, title)| Chapter {
            start_ns,
            title: title.into(),
        })
        .collect();
        let b = chapter_file(Some(&chapters));
        assert_eq!(Demuxer::new(&b).unwrap().chapters, chapters);
        let segment = children(&b).nth(1).unwrap().unwrap();
        let elements: Vec<_> = children(segment.data).map(Result::unwrap).collect();
        let at = elements.iter().position(|e| e.id == 0x1043a770).unwrap();
        assert_eq!(elements[at - 1].id, 0x1654ae6b);
        assert_eq!(elements[at + 1].id, 0x1f43b675);
        let edition = children(elements[at].data).next().unwrap().unwrap();
        assert_eq!(edition.id, 0x45b9);
        for (i, atom) in children(edition.data).enumerate() {
            let atom = atom.unwrap();
            assert_eq!(atom.id, 0xb6);
            let fields: Vec<_> = children(atom.data).map(Result::unwrap).collect();
            assert_eq!(uint(fields[0].data).unwrap(), i as u64 + 1);
            assert_eq!(uint(fields[1].data).unwrap(), chapters[i].start_ns);
            let display: Vec<_> = children(fields[2].data).map(Result::unwrap).collect();
            assert_eq!(display[0].id, 0x85);
            assert_eq!(display[0].data, chapters[i].title.as_bytes());
            assert_eq!(display[1].id, 0x437c);
            assert_eq!(display[1].data, b"eng");
        }
        let mut found = false;
        for seek in children(elements[0].data) {
            let seek = seek.unwrap();
            let fields: Vec<_> = children(seek.data).map(Result::unwrap).collect();
            if uint(fields[0].data).unwrap() == 0x1043a770 {
                assert_eq!(uint(fields[1].data).unwrap(), elements[at].start as u64);
                found = true;
            }
        }
        assert!(found);
        // Nested sizes are checked by Demuxer as well as the traversal above.
        let mut truncated = b.clone();
        truncated.pop();
        assert!(Demuxer::new(&truncated).is_err());
    }

    #[test]
    fn empty_chapters_write_nothing() {
        let b = chapter_file(None);
        assert_eq!(b, chapter_file(Some(&[])));
        let segment = children(&b).nth(1).unwrap().unwrap();
        assert!(children(segment.data).all(|e| e.unwrap().id != 0x1043a770));
        assert!(Demuxer::new(&b).unwrap().chapters.is_empty());
    }
    #[test]
    fn all_vint_lengths_and_empty_uint() {
        assert_eq!(uint(&[]).unwrap(), 0);
        for n in 1..=8 {
            let mut b = vec![0; n];
            b[0] = 1 << (8 - n);
            b[n - 1] |= 1;
            let mut p = 0;
            assert_eq!(vint(&b, &mut p, false).unwrap(), (1, false));
            assert_eq!(p, n);
        }
    }
}
