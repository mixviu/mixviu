use media_webm::{Demuxer, Opus, Reader, Video, Writer};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};

fn fixture() -> Vec<u8> {
    let mut w = Writer::new(
        Cursor::new(Vec::new()),
        Video {
            width: 32,
            height: 24,
            codec_private: vec![0x81, 0, 0, 0],
        },
        Some(Opus {
            channels: 2,
            pre_skip: 312,
            input_sample_rate: 48000,
        }),
    )
    .unwrap();
    for i in 0..12 {
        w.packet(1, i * 20, 20, i % 3 == 0, &[i as u8, 42]).unwrap();
        w.opus_packet(i * 20, &[i as u8, 19], if i == 11 { 7 } else { 0 })
            .unwrap();
    }
    w.finish().unwrap().into_inner()
}

#[test]
fn packet_metadata_and_seek_compatibility() {
    let bytes = fixture();
    let mut memory = Demuxer::new(&bytes).unwrap();
    let mut file = Reader::open(Cursor::new(&bytes)).unwrap();
    let meta = file.metadata().unwrap();
    assert_eq!(meta.scale_ns, memory.scale_ns);
    assert_eq!(meta.duration, memory.duration);
    assert_eq!(format!("{:?}", meta.tracks), format!("{:?}", memory.tracks));
    for p in memory.packets() {
        assert_eq!(
            meta.presentation_timestamp(p).unwrap(),
            memory.presentation_timestamp(p).unwrap()
        );
    }
    drop(meta);
    for p in memory.packets() {
        let owned = file.next_packet().unwrap().unwrap();
        assert_eq!(owned.as_packet(), *p);
    }
    assert!(file.next_packet().unwrap().is_none());
    for t in [0, 1, 59, 60, 79, 140, 220, 999] {
        assert_eq!(file.seek(t).unwrap(), memory.seek(t));
        while let Some(p) = memory.next_packet() {
            assert_eq!(file.next_packet().unwrap().unwrap().as_packet(), p);
        }
        assert!(file.next_packet().unwrap().is_none());
    }
    file.rewind();
    assert_eq!(
        file.next_packet().unwrap().unwrap().as_packet(),
        memory.packets()[0]
    );
}

// Count actual bytes read: sparse length alone must not hide a whole-file scan.
struct Counted<R> {
    inner: R,
    read: std::rc::Rc<std::cell::Cell<usize>>,
}
impl<R: Read> Read for Counted<R> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(b)?;
        self.read.set(self.read.get() + n);
        Ok(n)
    }
}
impl<R: Seek> Seek for Counted<R> {
    fn seek(&mut self, p: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(p)
    }
}
fn elem(id: u32, b: &[u8]) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    let mut out = bytes[bytes.iter().position(|b| *b != 0).unwrap()..].to_vec();
    out.extend_from_slice(&(b.len() as u64 | 1 << 56).to_be_bytes());
    out.extend_from_slice(b);
    out
}

#[test]
fn sparse_file_over_256_mib_reads_incrementally_and_seeks_without_seekhead() {
    let original = fixture();
    // Preserve the original header/metadata, but remove SeekHead. Clusters and
    // cues are built below so positions remain correct around the sparse Void.
    let segment_id = [0x18, 0x53, 0x80, 0x67];
    let segment = original.windows(4).position(|b| b == segment_id).unwrap() + 12;
    let cluster = original
        .windows(4)
        .position(|b| b == [0x1f, 0x43, 0xb6, 0x75])
        .unwrap();
    let mut f = tempfile::tempfile().unwrap();
    f.write_all(&original[..segment]).unwrap();
    f.seek(SeekFrom::Start((segment - 8) as u64)).unwrap();
    f.write_all(&[0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff])
        .unwrap();
    f.write_all(&original[segment + 256..cluster]).unwrap();
    let first = f.stream_position().unwrap() - segment as u64;
    let block = elem(0xa3, &[0x81, 0, 0, 0x80, 42]);
    f.write_all(&elem(
        0x1f43b675,
        &[elem(0xe7, &[0]), block.clone()].concat(),
    ))
    .unwrap();
    f.write_all(&[0xec]).unwrap();
    let gap = 257u64 * 1024 * 1024;
    f.write_all(&(gap | 1 << 56).to_be_bytes()).unwrap();
    f.seek(SeekFrom::Current(gap as i64)).unwrap();
    let second = f.stream_position().unwrap() - segment as u64;
    f.write_all(&elem(0x1f43b675, &[block, elem(0xe7, &[100])].concat()))
        .unwrap();
    let cues: Vec<_> = [(0u64, first), (100, second)]
        .iter()
        .flat_map(|(t, p)| {
            elem(
                0xbb,
                &[
                    elem(0xb3, &t.to_be_bytes()),
                    elem(
                        0xb7,
                        &[elem(0xf7, &[1]), elem(0xf1, &p.to_be_bytes())].concat(),
                    ),
                ]
                .concat(),
            )
        })
        .collect();
    f.write_all(&elem(0x1c53bb6b, &cues)).unwrap();
    assert!(f.stream_position().unwrap() > 256 * 1024 * 1024);
    let read = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut r = Reader::open(Counted {
        inner: f,
        read: read.clone(),
    })
    .unwrap();
    assert!(read.get() < 4096, "open must not scan packets");
    assert_eq!(r.next_packet().unwrap().unwrap().timestamp, 0);
    assert_eq!(r.next_packet().unwrap().unwrap().timestamp, 100);
    assert!(r.next_packet().unwrap().is_none());
    assert_eq!(r.seek(150).unwrap(), Some(100));
    assert_eq!(r.next_packet().unwrap().unwrap().data, [42]);
    assert_eq!(r.seek(0).unwrap(), Some(0));
    assert_eq!(r.next_packet().unwrap().unwrap().timestamp, 0);
    assert!(read.get() < 16 * 1024, "payload holes must be skipped");
}

#[test]
fn truncated_files_and_forged_cues_fail() {
    let bytes = fixture();
    assert!(Reader::open(Cursor::new(&bytes[..bytes.len() - 1])).is_err());
    let mut bad = bytes.clone();
    let cue = bad.windows(2).rposition(|b| b == [0xf1, 0x01]).unwrap();
    bad[cue + 9..cue + 17].copy_from_slice(&0u64.to_be_bytes());
    let mut r = Reader::open(Cursor::new(bad)).unwrap();
    let first = r.next_packet().unwrap().unwrap();
    assert!(r.seek(999).is_err());
    assert_eq!(r.next_packet().unwrap().unwrap().timestamp, first.timestamp);
}

#[test]
fn invalid_packet_tracks_and_lacing_are_rejected_on_pull() {
    for (offset, value) in [(0, 0x83), (3, 0x82)] {
        let mut bytes = fixture();
        let simple = [0xa3, 1, 0, 0, 0, 0, 0, 0, 6];
        let block = bytes
            .windows(simple.len())
            .position(|b| b == simple)
            .unwrap();
        bytes[block + 9 + offset] = value;
        let mut r = Reader::open(Cursor::new(bytes)).unwrap();
        assert!(r.next_packet().unwrap().is_some());
        let error = r.next_packet().unwrap_err();
        match offset {
            0 => assert!(matches!(
                error,
                media_webm::Error::Invalid("missing packet track")
            )),
            _ => assert!(matches!(error, media_webm::Error::UnsupportedLacing)),
        }
    }
}
