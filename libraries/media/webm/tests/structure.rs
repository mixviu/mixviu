use media_webm::{Demuxer, Error, Reader, Video, Writer, av1_config};
use std::io::Cursor;

fn writer() -> Writer<Cursor<Vec<u8>>> {
    Writer::new(
        Cursor::new(Vec::new()),
        Video {
            width: 16,
            height: 16,
            codec_private: vec![0x81, 0, 12, 0],
        },
        None,
    )
    .unwrap()
}
#[test]
fn cluster_boundaries_and_cue_seek() {
    let mut w = writer();
    for (t, key) in [
        (0, true),
        (4999, false),
        (5000, false),
        (6000, true),
        (11000, false),
        (11001, true),
    ] {
        w.packet(1, t, 1, key, &[42]).unwrap();
    }
    let b = w.finish().unwrap().into_inner();
    assert_eq!(
        b.windows(4)
            .filter(|x| *x == [0x1f, 0x43, 0xb6, 0x75])
            .count(),
        5
    );
    let mut d = Demuxer::new(&b).unwrap();
    assert_eq!(d.cues.len(), 3);
    assert_eq!(
        d.packets().iter().map(|p| p.timestamp).collect::<Vec<_>>(),
        [0, 4999, 5000, 6000, 11000, 11001]
    );
    for (t, want) in [
        (0, 0),
        (5999, 0),
        (6000, 6000),
        (11000, 6000),
        (11001, 11001),
        (u64::MAX, 11001),
    ] {
        assert_eq!(d.seek(t), Some(want));
        let p = d.next_packet().unwrap();
        assert_eq!(p.timestamp, want as i64);
        assert!(p.key_frame);
    }
}
#[test]
fn unknown_ids_and_size_errors() {
    let mut w = writer();
    w.packet(1, 0, 1, true, &[42]).unwrap();
    let b = w.finish().unwrap().into_inner();
    // The writer's reserved Void is an unknown ID to the reader and is skipped.
    assert!(Demuxer::new(&b).is_ok());
    let mut hostile = b.clone();
    // EBML header size with all payload bits set except the last bit: huge finite size.
    hostile[4..12].copy_from_slice(&[1, 255, 255, 255, 255, 255, 255, 254]);
    assert!(matches!(
        Demuxer::new(&hostile),
        Err(Error::Truncated) | Err(Error::SizeOverflow)
    ));
    let mut hostile = b.clone();
    hostile[4] = 0;
    assert!(matches!(Demuxer::new(&hostile), Err(Error::SizeOverflow)));
    // Unknown-sized Segment is the supported streaming-input fallback.
    let mut streaming = b.clone();
    let seg = streaming
        .windows(4)
        .position(|b| b == [0x18, 0x53, 0x80, 0x67])
        .unwrap();
    streaming[seg + 4..seg + 12].copy_from_slice(&[1, 255, 255, 255, 255, 255, 255, 255]);
    assert!(Demuxer::new(&streaming).is_ok());
}
#[test]
fn invalid_calls_and_sequence_headers() {
    assert!(writer().finish().is_err());
    let mut w = writer();
    assert!(w.packet(1, 0, 1, false, &[42]).is_err());
    let mut w = writer();
    assert!(w.packet(1, i64::MAX as u64 + 1, 0, true, &[42]).is_err());
    let mut w = writer();
    w.packet(1, 100, 1, true, &[42]).unwrap();
    assert!(w.packet(1, 99, 1, false, &[42]).is_err());
    assert!(w.finish().is_err());
    let mut w = writer();
    assert!(w.packet(2, 0, 1, true, &[42]).is_err());
    let mut w = writer();
    assert!(w.packet(1, u64::MAX, 1, true, &[42]).is_err());
    for b in [&[][..], &[0x0a], &[0x0a, 0xff], &[0x0a, 1, 0], &[0xff]] {
        assert!(av1_config(b).is_err());
    }
}

fn el(id: u32, b: &[u8]) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    let mut out = bytes[bytes.iter().position(|x| *x != 0).unwrap()..].to_vec();
    out.extend(((1u64 << 56) | b.len() as u64).to_be_bytes());
    out.extend(b);
    out
}
fn u(id: u32, n: u64) -> Vec<u8> {
    el(id, &n.to_be_bytes())
}
fn file(body: &[u8]) -> Vec<u8> {
    let mut b = el(0x1a45dfa3, &el(0x4282, b"webm"));
    b.extend(el(0xec, &[]));
    b.extend(el(0x18538067, body));
    b
}
fn track(n: u64, kind: u64) -> Vec<u8> {
    el(
        0xae,
        &[u(0xd7, n), u(0x83, kind), el(0x86, b"V_AV1")].concat(),
    )
}
#[test]
fn missing_timestamp_bad_cue_and_unknown_cluster() {
    let tracks = el(0x1654ae6b, &track(1, 1));
    let block = el(0xa3, &[0x81, 0, 0, 0x80, 42]);
    let missing = file(&[tracks.clone(), el(0x1f43b675, &block)].concat());
    assert!(matches!(
        Demuxer::new(&missing),
        Err(Error::Invalid("Cluster missing Timestamp"))
    ));
    let cluster = el(0x1f43b675, &[el(0xe7, &[]), block].concat());
    let cue = el(
        0x1c53bb6b,
        &el(
            0xbb,
            &[el(0xb3, &[]), el(0xb7, &[u(0xf7, 1), u(0xf1, 0)].concat())].concat(),
        ),
    );
    let bytes = file(&[tracks.clone(), cluster.clone(), cue].concat());
    let d = Demuxer::new(&bytes).unwrap();
    assert_eq!(d.packets()[0].timestamp, 0);
    assert!(d.cues.is_empty());
    let unknown = file(&[tracks, vec![0x1f, 0x43, 0xb6, 0x75, 0xff]].concat());
    assert!(matches!(
        Demuxer::new(&unknown),
        Err(Error::Invalid("unknown size only supported for Segment"))
    ));
}
#[test]
fn hostile_many_tracks_blocks_and_cues_refused_within_bound() {
    const N: u64 = 20_000;
    let tracks = el(
        0x1654ae6b,
        &(1..=N)
            .flat_map(|n| track(n, if n == N { 1 } else { 2 }))
            .collect::<Vec<_>>(),
    );
    let mut blocks = el(0xe7, &[]);
    for i in 0..N * 2 {
        let mut b = ((1u32 << 21) | N as u32).to_be_bytes()[1..].to_vec();
        b.extend([0, 0, if i == N * 2 - 1 { 0x80 } else { 0 }, 42]);
        blocks.extend(el(0xa3, &b));
    }
    let cue = el(
        0xbb,
        &[
            el(0xb3, &[]),
            el(0xb7, &[u(0xf7, N), u(0xf1, tracks.len() as u64)].concat()),
        ]
        .concat(),
    );
    let cues = el(0x1c53bb6b, &cue.repeat(N as usize));
    let bytes = file(&[tracks, el(0x1f43b675, &blocks), cues].concat());
    let start = std::time::Instant::now();
    assert!(Demuxer::new(&bytes).is_err());
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "indexed open exceeded five-second bound"
    );
}

#[test]
fn depth_and_codec_limits() {
    let mut nested = Vec::new();
    for _ in 0..10 {
        nested = el(0xae, &nested);
    }
    assert!(matches!(
        Demuxer::new(&file(&nested)),
        Err(Error::Invalid("nesting depth limit"))
    ));
    let bad = el(
        0x1654ae6b,
        &el(0xae, &[u(0xd7, 1), u(0x83, 1), el(0x86, b"V_VP9")].concat()),
    );
    assert!(
        matches!(Demuxer::new(&file(&bad)),Err(Error::UnsupportedCodec(name)) if name == "V_VP9")
    );
}

#[test]
fn blockless_group_never_changes_previous_packet() {
    let tracks = el(0x1654ae6b, &track(1, 1));
    let previous = el(0xa3, &[0x81, 0, 0, 0x80, 42]);
    let group = el(
        0xa0,
        &[u(0x9b, 999), el(0x75a2, &123i64.to_be_bytes())].concat(),
    );
    for prior in [Vec::new(), previous] {
        let cluster = el(0x1f43b675, &[u(0xe7, 0), prior, group.clone()].concat());
        assert!(matches!(
            Demuxer::new(&file(&[tracks.clone(), cluster].concat())),
            Err(Error::Invalid("BlockGroup missing Block"))
        ));
    }
}

#[test]
fn srgb_identity_sequence_is_refused() {
    // Reduced still Main sequence through color_description: 1/13/0. This
    // branch omits color_range/chroma_sample_position, so no such bits follow.
    let fields = [
        (0, 3),
        (1, 1),
        (1, 1),
        (0, 5),
        (0, 4),
        (0, 4),
        (0, 1),
        (0, 1),
        (0, 3),
        (0, 3),
        (0, 1),
        (0, 1),
        (1, 1),
        (1, 8),
        (13, 8),
        (0, 8),
    ];
    let mut bits = Vec::new();
    for (v, n) in fields {
        for i in (0..n).rev() {
            bits.push(((v >> i) & 1) as u8);
        }
    }
    let mut bytes = vec![0u8; bits.len().div_ceil(8)];
    for (i, b) in bits.into_iter().enumerate() {
        bytes[i / 8] |= b << (7 - i % 8);
    }
    let mut obu = vec![0x0a, bytes.len() as u8];
    obu.extend(bytes);
    assert!(matches!(
        av1_config(&obu),
        Err(Error::Invalid("sRGB identity colour is not Main 4:2:0"))
    ));
}

#[test]
fn a_seekhead_entry_is_only_a_hint() {
    const TRACKS: u32 = 0x1654ae6b;
    let cluster = el(
        0x1f43b675,
        &[u(0xe7, 0), el(0xa3, &[0x81, 0, 0, 0x80, 42])].concat(),
    );
    // Every id and number below has a fixed width, so the head's size is known.
    let head = |pos: u64| {
        let entry = el(
            0x4dbb,
            &[el(0x53ab, &TRACKS.to_be_bytes()), u(0x53ac, pos)].concat(),
        );
        el(0x114d9b74, &entry)
    };
    let head_len = head(0).len() as u64;
    let own = el(TRACKS, &track(1, 1));
    let numbers = |bytes: Vec<u8>| {
        let mut reader = Reader::open(Cursor::new(bytes)).unwrap();
        assert_eq!(reader.next_packet().unwrap().unwrap().data, [42]);
        let tracks = reader.metadata().unwrap().tracks;
        tracks.iter().map(|t| t.number).collect::<Vec<_>>()
    };

    // Bytes inside a Void that read as Tracks, and an entry that names them.
    let forged = el(0xec, &el(TRACKS, &track(2, 1)));
    let inside = head_len + (own.len() + cluster.len()) as u64 + 9;
    assert_eq!(forged[9..13], TRACKS.to_be_bytes());
    let bytes = file(&[head(inside), own.clone(), cluster.clone(), forged].concat());
    assert_eq!(numbers(bytes), [1]);

    // Entries past the end, and at an element that is something else.
    for pos in [1 << 40, head_len + own.len() as u64] {
        let bytes = file(&[head(pos), own.clone(), cluster.clone()].concat());
        assert_eq!(numbers(bytes), [1]);
    }

    // Tracks stored after the first Cluster are still found through it.
    let after = head_len + cluster.len() as u64;
    assert_eq!(numbers(file(&[head(after), cluster, own].concat())), [1]);
}

#[test]
fn nested_cluster_preserves_outer_blocks() {
    let tracks = el(0x1654ae6b, &track(1, 1));
    let first = el(0xa3, &[0x81, 0, 0, 0x80, 1]);
    let inner = el(
        0x1f43b675,
        &[u(0xe7, 99), el(0xa3, &[0x81, 0, 0, 0x80, 2])].concat(),
    );
    let second = el(0xa3, &[0x81, 0, 10, 0, 3]);
    let outer = el(0x1f43b675, &[u(0xe7, 0), first, inner, second].concat());
    let bytes = file(&[tracks, outer].concat());
    let mut reader = Reader::open(Cursor::new(bytes)).unwrap();
    let p1 = reader.next_packet().unwrap().unwrap();
    let p2 = reader.next_packet().unwrap().unwrap();
    assert_eq!((p1.timestamp, p1.data), (0, vec![1]));
    assert_eq!((p2.timestamp, p2.data), (10, vec![3]));
    assert!(reader.next_packet().unwrap().is_none());
}

#[test]
fn damaged_trailing_cues_refused_without_seeking() {
    let tracks = el(0x1654ae6b, &track(1, 1));
    let cluster = el(
        0x1f43b675,
        &[u(0xe7, 0), el(0xa3, &[0x81, 0, 0, 0x80, 42])].concat(),
    );
    // CuePoint without CueTime.
    let bad_cues = el(
        0x1c53bb6b,
        &el(0xbb, &el(0xb7, &[u(0xf7, 1), u(0xf1, 0)].concat())),
    );
    let bytes = file(&[tracks, cluster, bad_cues].concat());
    let mut reader = Reader::open(Cursor::new(bytes)).unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap().data, [42]);
    assert!(matches!(
        reader.next_packet(),
        Err(Error::Invalid("cue time"))
    ));
}

#[test]
fn unknown_block_track_keeps_distinct_error_and_order() {
    let tracks = el(0x1654ae6b, &track(1, 1));
    let zero_track = el(
        0x1f43b675,
        &[u(0xe7, 0), el(0xa3, &[0x80, 0, 0, 0x80, 42])].concat(),
    );
    let mut reader =
        Reader::open(Cursor::new(file(&[tracks.clone(), zero_track].concat()))).unwrap();
    assert!(matches!(
        reader.next_packet(),
        Err(Error::Invalid("block track"))
    ));

    let missing_track = el(
        0x1f43b675,
        &[u(0xe7, 0), el(0xa3, &[0x82, 0, 0, 0x80, 42])].concat(),
    );
    let mut reader =
        Reader::open(Cursor::new(file(&[tracks.clone(), missing_track].concat()))).unwrap();
    assert!(matches!(
        reader.next_packet(),
        Err(Error::Invalid("missing packet track"))
    ));

    let short_unknown = el(0x1f43b675, &[u(0xe7, 0), el(0xa3, &[0x82, 0])].concat());
    let mut reader = Reader::open(Cursor::new(file(&[tracks, short_unknown].concat()))).unwrap();
    assert!(matches!(reader.next_packet(), Err(Error::Truncated)));
}

#[test]
fn duplicate_cluster_timestamp_is_refused() {
    let tracks = el(0x1654ae6b, &track(1, 1));
    let cluster = el(
        0x1f43b675,
        &[u(0xe7, 0), el(0xa3, &[0x81, 0, 0, 0x80, 42]), u(0xe7, 50)].concat(),
    );
    let bytes = file(&[tracks, cluster].concat());
    assert!(matches!(
        Demuxer::new(&bytes),
        Err(Error::Invalid("duplicate Cluster Timestamp"))
    ));
    let mut reader = Reader::open(Cursor::new(bytes)).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            reader.next_packet(),
            Err(Error::Invalid("duplicate Cluster Timestamp"))
        ));
    }
}

#[test]
fn missing_cluster_timestamp_error_is_sticky() {
    let tracks = el(0x1654ae6b, &track(1, 1));
    let bad = el(0x1f43b675, &el(0xa3, &[0x81, 0, 0, 0x80, 1]));
    let good = el(
        0x1f43b675,
        &[u(0xe7, 100), el(0xa3, &[0x81, 0, 0, 0x80, 2])].concat(),
    );
    let bytes = file(&[tracks, bad, good].concat());
    let mut reader = Reader::open(Cursor::new(bytes)).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            reader.next_packet(),
            Err(Error::Invalid("Cluster missing Timestamp"))
        ));
    }
}

#[test]
#[ignore = "two-hour WebM cluster-header seek measurement"]
fn measure_two_hour_cluster_header_seek() {
    use std::io::{BufReader, Seek, SeekFrom, Write};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("two-hour.webm");
    {
        let file = std::fs::File::create(&path).unwrap();
        let mut w = Writer::new(
            file,
            Video {
                width: 64,
                height: 48,
                codec_private: vec![0x81, 0, 12, 0],
            },
            None,
        )
        .unwrap();
        // 2 hours = 7,200 s; Writer starts a new Cluster every 5 s (1,440 clusters)
        // or on each keyframe. Write 1,440 keyframes 5 s apart plus 4 inter frames
        // per cluster (7,200 packets total).
        for cluster in 0..1440u64 {
            let base = cluster * 5_000;
            w.packet(1, base, 1_000, true, &[0x12, 0, 0x0a, 0]).unwrap();
            for j in 1..5u64 {
                w.packet(1, base + j * 1_000, 1_000, false, &[0x12, 0])
                    .unwrap();
            }
        }
        w.finish().unwrap();
    }
    let compact_len = std::fs::metadata(&path).unwrap().len();
    let mut reader = Reader::open(BufReader::new(std::fs::File::open(&path).unwrap())).unwrap();
    let mut compact_us = Vec::new();
    for _ in 0..10 {
        let start = std::time::Instant::now();
        assert_eq!(reader.seek(7_195_000).unwrap(), Some(7_195_000));
        compact_us.push(start.elapsed().as_micros());
    }
    compact_us.sort_unstable();

    // Also build a sparse ~500 MiB two-hour file (1,440 clusters with 350 KiB
    // sparse Void gaps between them) so seeks cross real file offsets.
    let sparse_path = dir.path().join("two-hour-sparse.webm");
    {
        let mut f = std::fs::File::create(&sparse_path).unwrap();
        let ebml = el(0x1a45dfa3, &el(0x4282, b"webm"));
        f.write_all(&ebml).unwrap();
        // Unknown-size Segment
        f.write_all(&[0x18, 0x53, 0x80, 0x67, 1, 255, 255, 255, 255, 255, 255, 255])
            .unwrap();
        let seg_start = f.stream_position().unwrap();
        let tracks = el(0x1654ae6b, &track(1, 1));
        f.write_all(&tracks).unwrap();
        let mut cues_body = Vec::new();
        let gap: u64 = 350 * 1024;
        for cluster in 0..1440u64 {
            let t = cluster * 5_000;
            let pos = f.stream_position().unwrap() - seg_start;
            let body = [u(0xe7, t), el(0xa3, &[0x81, 0, 0, 0x80, 42])].concat();
            f.write_all(&el(0x1f43b675, &body)).unwrap();
            cues_body.extend(el(
                0xbb,
                &[u(0xb3, t), el(0xb7, &[u(0xf7, 1), u(0xf1, pos)].concat())].concat(),
            ));
            // Sparse Void element
            f.write_all(&[0xec]).unwrap();
            f.write_all(&((1u64 << 56) | gap).to_be_bytes()).unwrap();
            f.seek(SeekFrom::Current(gap as i64)).unwrap();
        }
        f.write_all(&el(0x1c53bb6b, &cues_body)).unwrap();
        f.flush().unwrap();
    }
    let sparse_len = std::fs::metadata(&sparse_path).unwrap().len();
    let mut sparse_reader =
        Reader::open(BufReader::new(std::fs::File::open(&sparse_path).unwrap())).unwrap();
    // Prime cues first (measuring per-seek cluster walk, not one-time cue discovery).
    assert_eq!(sparse_reader.seek(0).unwrap(), Some(0));
    let mut sparse_us = Vec::new();
    for _ in 0..10 {
        let start = std::time::Instant::now();
        assert_eq!(sparse_reader.seek(7_195_000).unwrap(), Some(7_195_000));
        sparse_us.push(start.elapsed().as_micros());
    }
    sparse_us.sort_unstable();
    println!(
        "TWO_HOUR_SEEK compact_bytes={compact_len} median_us={} max_us={} sparse_bytes={sparse_len} median_us={} max_us={}",
        compact_us[compact_us.len() / 2],
        compact_us[compact_us.len() - 1],
        sparse_us[sparse_us.len() / 2],
        sparse_us[sparse_us.len() - 1],
    );
}
