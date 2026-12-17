use media_webm::{Demuxer, Reader, Video, Writer};
use std::io::{Cursor, Seek};

#[test]
fn unfinished_writer_prefixes_play_through_last_complete_cluster() {
    let source = Demuxer::new(include_bytes!("fixtures/rav1e.webm")).unwrap();
    let mut output = Cursor::new(Vec::new());
    let mut boundaries = Vec::new();
    {
        let mut writer = Writer::new(
            &mut output,
            Video {
                width: 64,
                height: 48,
                codec_private: source.tracks[0].codec_private.to_vec(),
            },
            None,
        )
        .unwrap();
        for p in source.packets() {
            writer
                .packet(1, p.timestamp as u64, 40, p.key_frame, p.data)
                .unwrap();
        }
        // Drop without finish: the second cluster stays in memory.
    }
    let bytes = output.into_inner();
    let mut r = Reader::open(Cursor::new(&bytes)).unwrap();
    let mut actual = Vec::new();
    while let Some(p) = r.next_packet().unwrap() {
        actual.push(p.data);
    }
    assert_eq!(
        actual,
        source.packets()[..5]
            .iter()
            .map(|p| p.data.to_vec())
            .collect::<Vec<_>>()
    );
    // A completed write has exactly the same cluster prefix. Cut before each
    // later cluster to model interruption while a cluster is still buffered.
    let mut output = Cursor::new(Vec::new());
    {
        let mut w = Writer::new(
            &mut output,
            Video {
                width: 64,
                height: 48,
                codec_private: source.tracks[0].codec_private.to_vec(),
            },
            None,
        )
        .unwrap();
        for i in 0..4 {
            w.packet(1, i * 100, 100, true, source.packets()[0].data)
                .unwrap();
        }
        w.finish().unwrap();
    }
    let bytes = output.get_ref();
    for (at, window) in bytes.windows(4).enumerate() {
        if window == [0x1f, 0x43, 0xb6, 0x75] {
            boundaries.push(at);
        }
    }
    // Restore the pre-finish header (unknown Segment, Void, no Cues seek).
    let segment = bytes
        .windows(4)
        .position(|b| b == [0x18, 0x53, 0x80, 0x67])
        .unwrap();
    for (count, end) in boundaries.into_iter().enumerate().skip(1) {
        let cut = unfinished_prefix(bytes, end, segment);
        assert_eq!(Demuxer::new(&cut).unwrap().packets().len(), count);
        let mut r = Reader::open(Cursor::new(cut)).unwrap();
        for _ in 0..count {
            assert!(r.next_packet().unwrap().is_some());
        }
        assert!(r.next_packet().unwrap().is_none());
        // A torn write of the next cluster still permits streaming every
        // preceding packet; the strict reader reports the torn tail afterward.
        let mut torn = bytes[..end + 13].to_vec();
        torn[..end].copy_from_slice(&unfinished_prefix(bytes, end, segment));
        let mut r = Reader::open(Cursor::new(torn)).unwrap();
        for _ in 0..count {
            assert!(r.next_packet().unwrap().is_some());
        }
        assert!(r.next_packet().is_err());
    }
    assert!(output.stream_position().unwrap() > 0);
}

fn unfinished_prefix(bytes: &[u8], end: usize, segment: usize) -> Vec<u8> {
    let mut cut = bytes[..end].to_vec();
    cut[segment + 4..segment + 12].copy_from_slice(&[1, 255, 255, 255, 255, 255, 255, 255]);
    let start = segment + 12;
    cut[start..start + 256].fill(0);
    cut[start] = 0xec;
    cut[start + 1..start + 9].copy_from_slice(&(247u64 | 1 << 56).to_be_bytes());
    cut
}
