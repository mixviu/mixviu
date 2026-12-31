use media_play::Source;
use media_webm::{Demuxer, Video, Writer};
use std::io::Cursor;

const AV1_WEBM: &[u8] = include_bytes!("../../webm/tests/fixtures/rav1e.webm");
const MS: u64 = 1_000_000;

fn video() -> Vec<u8> {
    let input = Demuxer::new(AV1_WEBM).unwrap();
    let track = &input.tracks[0];
    let mut writer = Writer::new(
        Cursor::new(Vec::new()),
        Video {
            width: 64,
            height: 48,
            codec_private: track.codec_private.to_vec(),
        },
        None,
    )
    .unwrap();
    let key = input.packets()[0].data;
    let inter = input.packets()[1].data;
    writer.packet(1, 0, 40, true, key).unwrap();
    writer.packet(1, 40, 11_960, false, inter).unwrap();
    writer.packet(1, 12_000, 40, true, key).unwrap();
    writer.finish().unwrap().into_inner()
}

fn offset(bytes: &[u8], id: [u8; 4]) -> usize {
    bytes.windows(4).position(|window| window == id).unwrap()
}

fn picture_time(source: &mut Source, time_ns: u64) -> i64 {
    source
        .seek_picture(time_ns, 1)
        .unwrap()
        .unwrap()
        .timestamp_ns
}

#[test]
fn cue_boundaries_and_a_held_picture() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("video.mp4");
    std::fs::write(&path, video()).unwrap();
    let mut source = Source::open(path).unwrap();
    let key = 12_000 * MS;

    for (target, cue, picture) in [
        (9_000 * MS, 0, 40 * MS),
        (key - 1, 0, 40 * MS),
        (key, key, key),
        (key + 1, key, key),
    ] {
        assert_eq!(source.seek_keyframe(target).unwrap(), Some(cue));
        let packet = source.next_packet().unwrap().unwrap();
        assert!(packet.key_frame);
        assert_eq!(packet.timestamp as u64 * MS, cue);
        assert_eq!(picture_time(&mut source, target) as u64, picture);
    }
}

#[test]
fn no_cues_rewinds_before_decoding_forward() {
    let mut bytes = video();
    let head = offset(&bytes, [0x11, 0x4d, 0x9b, 0x74]);
    // SeekHead also contains the Cues ID. The top-level Cues come last.
    let cues = bytes
        .windows(4)
        .rposition(|b| b == [0x1c, 0x53, 0xbb, 0x6b])
        .unwrap();
    for at in [head, cues] {
        bytes[at..at + 4].copy_from_slice(&[0x1a, 0xbc, 0xde, 0xf0]);
    }
    let mut source = Source::from_reader(Cursor::new(bytes)).unwrap();
    while source.next_packet().unwrap().is_some() {}
    assert_eq!(source.seek_keyframe(12_000 * MS).unwrap(), None);
    assert_eq!(source.next_packet().unwrap().unwrap().timestamp, 0);
    let frame = source.seek_picture(9_000 * MS, 1).unwrap().unwrap();
    assert_eq!(frame.timestamp_ns, 40 * MS as i64);
}

#[test]
fn complete_packet_survives_a_cut_inside_its_cluster() {
    let mut bytes = video();
    let first_cluster = offset(&bytes, [0x1f, 0x43, 0xb6, 0x75]);
    let second_cluster =
        first_cluster + 4 + offset(&bytes[first_cluster + 4..], [0x1f, 0x43, 0xb6, 0x75]);
    bytes.truncate(second_cluster - 2);
    let mut source = Source::from_reader(Cursor::new(bytes)).unwrap();
    assert_eq!(source.seek_keyframe(0).unwrap(), None);
    let mut decoder = source.video_decoder(1).unwrap();
    let first = source.next_packet().unwrap().unwrap();
    let mut pictures = 0;
    decoder
        .submit(first.as_packet(), |picture| {
            assert_eq!(picture.timestamp_ns, 0);
            pictures += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(pictures, 1);
    let error = source.next_packet().unwrap_err();
    assert!(matches!(
        error.downcast_ref::<media_webm::Error>(),
        Some(media_webm::Error::Truncated)
    ));
}

#[test]
fn a_recording_of_unknown_size_reads_up_to_its_cut() {
    let mut bytes = video();
    let size = offset(&bytes, [0x18, 0x53, 0x80, 0x67]) + 4;
    assert_eq!(bytes[size], 1);
    bytes[size..size + 8].copy_from_slice(&[1, 255, 255, 255, 255, 255, 255, 255]);
    // Cut inside the Timestamp of the second Cluster. The SeekHead still names
    // the Cues behind the cut.
    let first = offset(&bytes, [0x1f, 0x43, 0xb6, 0x75]);
    let second = first + 4 + offset(&bytes[first + 4..], [0x1f, 0x43, 0xb6, 0x75]);
    let size_len = bytes[second + 4].leading_zeros() as usize + 1;
    bytes.truncate(second + 4 + size_len + 1);

    let mut source = Source::from_reader(Cursor::new(bytes)).unwrap();
    assert_eq!(source.next_packet().unwrap().unwrap().timestamp, 0);
    assert_eq!(source.next_packet().unwrap().unwrap().timestamp, 40);
    for _ in 0..2 {
        let error = source.next_packet().unwrap_err();
        assert!(matches!(
            error.downcast_ref::<media_webm::Error>(),
            Some(media_webm::Error::Truncated)
        ));
    }
}

#[test]
fn a_sequence_header_in_the_track_alone_is_enough() {
    let mut bytes = video();
    // Turn the Sequence Header of both key pictures into padding, in place.
    let key = Demuxer::new(AV1_WEBM).unwrap().packets()[0].data.to_vec();
    assert_eq!(key[..3], [0x12, 0, 0x0a]);
    let at: Vec<_> = (0..=bytes.len() - key.len())
        .filter(|&i| bytes[i..].starts_with(&key))
        .collect();
    assert_eq!(at.len(), 2);
    for i in at {
        bytes[i + 2] = 0x7a;
    }

    let mut source = Source::from_reader(Cursor::new(bytes)).unwrap();
    for target in [0, 40, 12_000] {
        let picture = source.seek_picture(target * MS, 1).unwrap().unwrap();
        assert_eq!(picture.timestamp_ns as u64, target * MS);
    }
    source.rewind();
    let mut decoder = source.video_decoder(1).unwrap();
    let mut shown = 0;
    let mut emit = |_| {
        shown += 1;
        Ok(())
    };
    while let Some(packet) = source.next_packet().unwrap() {
        decoder.submit(packet.as_packet(), &mut emit).unwrap();
    }
    decoder.finish(&mut emit).unwrap();
    assert_eq!(shown, 3);
}

#[test]
fn cue_pointing_at_no_keyframe_is_refused() {
    let mut bytes = video();
    // Repoint the last CueClusterPosition (0xf1 + 8-byte VINT size 8 + u64)
    // to the first cluster, which has no keyframe at timestamp 12000.
    let cues = bytes
        .windows(4)
        .rposition(|b| b == [0x1c, 0x53, 0xbb, 0x6b])
        .unwrap();
    let tag = [0xf1, 1, 0, 0, 0, 0, 0, 0, 8];
    let first_f1 = bytes[cues..]
        .windows(tag.len())
        .position(|b| b == tag)
        .unwrap()
        + cues
        + tag.len();
    let last_f1 = bytes[cues..]
        .windows(tag.len())
        .rposition(|b| b == tag)
        .unwrap()
        + cues
        + tag.len();
    assert_ne!(first_f1, last_f1);
    let first_pos = bytes[first_f1..first_f1 + 8].to_vec();
    assert_ne!(bytes[last_f1..last_f1 + 8], first_pos);
    bytes[last_f1..last_f1 + 8].copy_from_slice(&first_pos);

    let mut source = Source::from_reader(Cursor::new(bytes)).unwrap();
    let error = source.seek_picture(12_000 * MS, 1).unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<media_webm::Error>(),
            Some(media_webm::Error::Invalid("cue keyframe"))
        ),
        "unexpected error: {error}"
    );
}

#[test]
fn seek_picture_without_cues_refuses_leading_non_keyframe() {
    let mut bytes = video();
    // Strip SeekHead and Cues so seek_keyframe rewinds to start.
    let head = offset(&bytes, [0x11, 0x4d, 0x9b, 0x74]);
    let cues = bytes
        .windows(4)
        .rposition(|b| b == [0x1c, 0x53, 0xbb, 0x6b])
        .unwrap();
    for at in [head, cues] {
        bytes[at..at + 4].copy_from_slice(&[0x1a, 0xbc, 0xde, 0xf0]);
    }
    // Turn the first video BlockGroup's BlockDuration (0x9b) into a
    // ReferenceBlock (0xfb) so the leading packet is no longer a keyframe.
    let first_cluster = offset(&bytes, [0x1f, 0x43, 0xb6, 0x75]);
    let duration_tag = [0x9b, 1, 0, 0, 0, 0, 0, 0, 8];
    let pos = bytes[first_cluster..]
        .windows(duration_tag.len())
        .position(|w| w == duration_tag)
        .unwrap()
        + first_cluster;
    bytes[pos] = 0xfb;

    let mut source = Source::from_reader(Cursor::new(bytes)).unwrap();
    let error = source.seek_picture(40 * MS, 1).unwrap_err();
    assert!(
        error.to_string().contains("keyframe"),
        "unexpected error: {error}"
    );
}
