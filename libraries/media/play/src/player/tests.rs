// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use media_webm::{Demuxer, Opus, Reader, Video as TrackVideo, Writer};
use std::io::Cursor;

const WEBM: &[u8] = include_bytes!("../../../webm/tests/fixtures/rav1e.webm");
const SINE: &[u8] = include_bytes!("../../../webm/tests/fixtures/sine.webm");
const SILENCE: &[u8] = &[0xf8, 0xff, 0xfe];
type TestPlayer = Player<Cursor<Vec<u8>>, FakeSound, Capture>;

#[derive(Default)]
struct Capture {
    events: Vec<Event>,
    frames: Vec<u64>,
    position: Position,
    refuse: usize,
}

impl PictureSink for Capture {
    fn event(&mut self, event: Event) -> Result<()> {
        self.events.push(event);
        Ok(())
    }

    fn present(&mut self, pts: u64, _: &DecodedFrame) -> Result<bool> {
        if self.refuse > 0 {
            self.refuse -= 1;
            return Ok(false);
        }
        self.frames.push(pts / MS);
        Ok(true)
    }

    fn position(&mut self, position: Position) {
        self.position = position;
    }
}

#[derive(Default)]
struct FakeSound {
    reading: SoundReading,
    playing: bool,
    queued: usize,
    samples: Vec<f32>,
    dead: bool,
}

impl SoundSink for FakeSound {
    fn open(&mut self, _: usize) -> Result<bool> {
        Ok(true)
    }

    fn read(&self) -> SoundReading {
        self.reading
    }

    fn write(&mut self, pcm: &[f32]) -> Result<usize> {
        self.queued += pcm.len();
        self.samples.extend_from_slice(pcm);
        Ok(pcm.len())
    }

    fn pause(&mut self) -> Result<()> {
        if self.dead {
            return Err("the sound server has gone".into());
        }
        self.playing = false;
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        self.playing = true;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.queued = 0;
        self.samples.clear();
        self.playing = false;
        self.reading.epoch += 1;
        self.reading.valid = false;
        Ok(())
    }

    fn disconnect(&mut self) {
        self.playing = false;
    }
}

fn clip(sound: bool) -> Vec<u8> {
    let demo = Demuxer::new(WEBM).unwrap();
    let key = demo.packets()[0].data;
    let inter = demo.packets()[1].data;
    let mut writer = Writer::new(
        Cursor::new(Vec::new()),
        TrackVideo {
            width: 64,
            height: 48,
            codec_private: demo.tracks[0].codec_private.to_vec(),
        },
        sound.then_some(Opus {
            channels: 1,
            pre_skip: 0,
            input_sample_rate: 48_000,
        }),
    )
    .unwrap();
    writer.packet(1, 0, 40, true, key).unwrap();
    writer.packet(1, 40, 40, false, inter).unwrap();
    writer.packet(1, 100, 10_000, true, key).unwrap();
    if sound {
        writer.packet(2, 100, 20, true, SILENCE).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn player(bytes: Vec<u8>, sound: bool) -> TestPlayer {
    let audio = sound.then(|| Source::from_reader(Cursor::new(bytes.clone())).unwrap());
    let mut player = Player::new(
        Source::from_reader(Cursor::new(bytes)).unwrap(),
        audio,
        FakeSound::default(),
        Capture::default(),
    )
    .unwrap();
    player.ready(0).unwrap();
    player
}

fn tick(player: &mut TestPlayer, ms: u64) {
    for _ in 0..16 {
        player.tick(ms * MS).unwrap();
    }
}

#[test]
fn cue_skips_earlier_audio_but_cluster_seek_supplies_it() {
    let mut bytes = clip(true);
    let cluster_time = [0xe7, 1, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 100];
    let key_at = bytes
        .windows(cluster_time.len())
        .position(|w| w == cluster_time)
        .unwrap()
        + cluster_time.len();
    let audio_block = [
        0xa3, 1, 0, 0, 0, 0, 0, 0, 7, 0x82, 0, 0, 0x80, 0xf8, 0xff, 0xfe,
    ];
    let audio_at = bytes
        .windows(audio_block.len())
        .position(|w| w == audio_block)
        .unwrap();
    bytes[audio_at + 10..audio_at + 12].copy_from_slice(&(-20i16).to_be_bytes());
    bytes[key_at..audio_at + audio_block.len()].rotate_right(audio_block.len());
    let mut reader = Reader::open(Cursor::new(bytes)).unwrap();
    assert_eq!(reader.seek(100).unwrap(), Some(100));
    assert_eq!(reader.next_packet().unwrap().unwrap().track, 1);
    assert_eq!(reader.seek_cluster(100).unwrap(), Some(100));
    let packet = reader.next_packet().unwrap().unwrap();
    assert_eq!((packet.track, packet.timestamp), (2, 80));
    assert_eq!(reader.next_packet().unwrap().unwrap().track, 1);
}

#[test]
fn fake_sound_leads_picture_deadlines_and_seek_starts_a_new_epoch() {
    let mut player = player(clip(true), true);
    player.play(0).unwrap();
    tick(&mut player, 0);
    assert_eq!(player.sound.queued, 9600);
    assert_eq!(player.pictures.frames, [0]);
    let epoch = player.sound.reading.epoch;
    player.sound.reading = SoundReading {
        epoch,
        frames: 0,
        monotonic_ns: 40 * MS,
        valid: true,
    };
    tick(&mut player, 40);
    tick(&mut player, 79);
    assert_eq!(player.pictures.frames, [0]);
    assert_eq!(player.held.as_ref().unwrap().pts, 0);
    tick(&mut player, 80);
    assert_eq!(player.held.as_ref().unwrap().pts, 40 * MS);
    tick(&mut player, 540);
    assert_eq!(player.sound_status, Some(SoundStatus::Lost));
    player.sound.reading.monotonic_ns = 550 * MS;
    tick(&mut player, 550);
    assert_eq!(player.sound_status, Some(SoundStatus::Ok));
    assert_eq!(player.sound.reading.epoch, epoch + 1);
    player.pause(560 * MS, PauseReason::User).unwrap();
    let paused = player.pictures.position.position_ns;
    tick(&mut player, 660);
    assert_eq!(player.pictures.position.position_ns, paused);
    player.seek(660 * MS, 100 * MS, SeekMode::Exact, 9).unwrap();
    tick(&mut player, 660);
    assert_eq!(player.sound.reading.epoch, epoch + 2);
    assert_eq!(player.pictures.position.position_ns, 100 * MS);
}

#[test]
fn long_held_picture_ends_at_duration_without_sound() {
    let mut player = player(clip(false), false);
    player.play(0).unwrap();
    for time in [0, 40, 100, 10_099] {
        tick(&mut player, time);
    }
    assert_eq!(player.held.as_ref().unwrap().pts, 100 * MS);
    assert_eq!(player.phase, Phase::Playing);
    tick(&mut player, 10_100);
    assert_eq!(player.phase, Phase::Ended);
    assert!(matches!(
        player.pictures.events.last(),
        Some(Event::Ended {
            position_ms: 10_100,
            ..
        })
    ));
}

#[test]
fn exact_seek_replaces_an_in_progress_seek() {
    let mut player = player(clip(false), false);
    player.seek(0, 60 * MS, SeekMode::Exact, 1).unwrap();
    player.tick(0).unwrap();
    player.seek(0, 500 * MS, SeekMode::Exact, 2).unwrap();
    tick(&mut player, 0);
    let landed: Vec<_> = player
        .pictures
        .events
        .iter()
        .filter_map(|event| match event {
            Event::Seeked {
                id,
                position_ms,
                exact,
            } => Some((*id, *position_ms, *exact)),
            _ => None,
        })
        .collect();
    assert_eq!(landed, [(2, 500, true)]);
}

#[test]
fn steps_during_a_seek_or_while_playing_are_dropped_without_an_error() {
    let mut player = player(clip(false), false);
    player.seek(0, 500 * MS, SeekMode::Exact, 1).unwrap();
    player.tick(0).unwrap();
    assert_eq!(player.phase, Phase::Seeking);
    player.step(0, 1).unwrap();
    player.step(0, -1).unwrap();
    tick(&mut player, 0);
    assert_eq!(seeked_events(&player), [(1, 500, true)]);
    let landed = player.held.as_ref().unwrap().pts;
    player.kept.clear();

    // A held key: the first step back is a seek, the others arrive during it.
    for _ in 0..4 {
        player.step(0, -1).unwrap();
    }
    tick(&mut player, 0);
    assert_eq!(player.phase, Phase::Paused);
    let back = player.held.as_ref().unwrap().pts;
    assert!(back < landed);
    player.step(0, 1).unwrap();
    tick(&mut player, 0);
    assert_eq!(player.held.as_ref().unwrap().pts, landed);

    player.play(0).unwrap();
    player.step(0, 1).unwrap();
    assert_eq!(player.phase, Phase::Playing);
    assert!(
        !player
            .pictures
            .events
            .iter()
            .any(|event| matches!(event, Event::Error { .. }))
    );
}

#[test]
fn a_picture_that_found_no_free_slot_is_shown_later() {
    let mut player = player(clip(false), false);
    tick(&mut player, 0);
    player.pictures.refuse = 2;
    // The clip's pictures are all alike, and one like the last is not sent.
    player.shown = None;
    player.step(0, 1).unwrap();
    for _ in 0..16 {
        if player.pictures.refuse == 2 {
            player.tick(0).unwrap();
        }
    }
    assert_eq!(player.pictures.frames, [0]);
    assert_eq!(player.dropped, 1);
    tick(&mut player, 0);
    assert_eq!(player.pictures.frames, [0, 40]);
    assert_eq!(player.dropped, 0);
}

#[test]
fn pausing_shows_the_picture_that_has_just_come_due() {
    let mut player = player(clip(false), false);
    tick(&mut player, 0);
    player.play(0).unwrap();
    tick(&mut player, 10);
    assert_eq!(player.held.as_ref().unwrap().pts, 0);
    player.pause(45 * MS, PauseReason::User).unwrap();
    assert_eq!(player.held.as_ref().unwrap().pts, 40 * MS);
    assert_eq!(player.pictures.position.position_ns, 45 * MS);
}

#[test]
fn a_pause_after_the_sound_server_died_stops_the_clock() {
    let mut player = player(clip(true), true);
    player.play(0).unwrap();
    tick(&mut player, 0);
    player.sound.reading = SoundReading {
        epoch: player.sound.reading.epoch,
        frames: 0,
        monotonic_ns: 40 * MS,
        valid: true,
    };
    tick(&mut player, 40);
    tick(&mut player, 200);
    player.sound.dead = true;
    player.pause(200 * MS, PauseReason::User).unwrap();
    let paused = player.pictures.position;
    assert!(!paused.playing);
    assert_eq!(player.clock.position(9_000 * MS), paused.position_ns);
}

#[test]
fn a_film_that_starts_after_zero_plays_again_from_its_first_picture() {
    let mut player = player(sequenced_clip(&[200], 3, false), false);
    tick(&mut player, 0);
    player.seek(0, 0, SeekMode::Exact, 7).unwrap();
    tick(&mut player, 0);
    assert_eq!(seeked_events(&player), [(7, 200, false)]);
    assert_eq!(player.held.as_ref().unwrap().pts, 200 * MS);
}

#[test]
fn play_pressed_while_several_steps_back_are_under_way_is_kept() {
    let mut player = player(clip(false), false);
    player.seek(0, 500 * MS, SeekMode::Exact, 1).unwrap();
    tick(&mut player, 0);
    player.kept.clear();
    player.step(0, -2).unwrap();
    player.tick(0).unwrap();
    assert_eq!(player.phase, Phase::Seeking);
    player.play(0).unwrap();
    tick(&mut player, 0);
    assert_eq!(player.phase, Phase::Playing);
}

#[test]
fn steps_back_come_from_the_pictures_of_the_last_pass() {
    let mut player = player(sequenced_clip(&[0, 400], 10, true), true);
    player.seek(0, 720 * MS, SeekMode::Exact, 1).unwrap();
    tick(&mut player, 0);
    let held = |player: &TestPlayer| player.held.as_ref().unwrap().pts / MS;
    assert_eq!(held(&player), 720);
    // Back to the key picture without another seek, one picture at a time.
    for index in 1..=8 {
        let want = 720 - index * 40;
        player.step(0, -1).unwrap();
        assert_eq!(player.phase, Phase::Paused);
        assert_eq!(held(&player), want);
        assert_eq!(player.pictures.position.position_ns, want * MS);
    }
    assert_eq!(seeked_events(&player).len(), 1);
    // Before the key picture it takes a pass, which leaves more to step on.
    player.step(0, -1).unwrap();
    assert_eq!(player.phase, Phase::Seeking);
    tick(&mut player, 0);
    assert_eq!(held(&player), 360);
    player.step(0, -3).unwrap();
    assert_eq!(held(&player), 240);
    // The way on gives the same pictures, none left out and none twice.
    for want in (280..=760).step_by(40) {
        player.step(0, 1).unwrap();
        tick(&mut player, 0);
        assert_eq!(held(&player), want);
    }
    assert_eq!(seeked_events(&player).len(), 2);
}

#[test]
fn the_kept_pictures_stay_within_their_limits() {
    use video::{KEPT_BYTES, KEPT_PICTURES};
    let picture = |pts, bytes| Picture {
        pts,
        pixels: Arc::new(DecodedFrame {
            width: 1,
            height: 1,
            timestamp_ns: 0,
            planes: [vec![0; bytes], Vec::new(), Vec::new()],
            primaries: 1,
            transfer: 1,
            matrix: 1,
            full_range: false,
        }),
    };
    // Different pictures: the oldest go once the bytes are used up.
    let mut kept = Kept::default();
    for pts in 0..6 {
        kept.push(picture(pts, KEPT_BYTES / 4));
    }
    assert_eq!(kept.len(), 4);
    let left: Vec<_> = std::iter::from_fn(|| kept.pop()).map(|p| p.pts).collect();
    assert_eq!(left, [5, 4, 3, 2]);

    // Two of one time are one step.
    for (pts, want) in [(7, 1), (8, 2), (8, 2)] {
        kept.push(picture(pts, 1));
        assert_eq!(kept.len(), want);
    }
    kept.keep_before(8);
    assert_eq!(kept.pop().unwrap().pts, 7);
    assert_eq!(kept.len(), 0);

    // A still shares its pixels and counts once, up to the count of pictures.
    let still = picture(0, KEPT_BYTES / 2);
    for pts in 0..KEPT_PICTURES as u64 + 5 {
        kept.push(Picture {
            pts,
            ..still.clone()
        });
    }
    assert_eq!(kept.len(), KEPT_PICTURES);
    assert_eq!(kept.pop().unwrap().pts, KEPT_PICTURES as u64 + 4);
}

#[test]
fn a_film_plays_on_from_a_step_back() {
    let mut player = player(sequenced_clip(&[0], 10, false), false);
    player.seek(0, 360 * MS, SeekMode::Exact, 1).unwrap();
    tick(&mut player, 0);
    player.step(0, -5).unwrap();
    assert_eq!(player.held.as_ref().unwrap().pts, 160 * MS);
    player.play(0).unwrap();
    let mut seen = Vec::new();
    for ms in (0..400).step_by(40) {
        tick(&mut player, ms);
        seen.push(player.held.as_ref().unwrap().pts / MS);
    }
    seen.dedup();
    assert_eq!(seen, [160, 200, 240, 280, 320, 360]);
    assert_eq!(player.phase, Phase::Ended);
    assert_eq!(player.kept.len(), 0);
}

#[test]
fn a_step_on_needs_a_picture_and_leaves_the_end_alone() {
    let mut player = player(clip(false), false);
    player.step(0, 1).unwrap();
    tick(&mut player, 0);
    assert_eq!(player.held.as_ref().unwrap().pts, 0);
    player.play(0).unwrap();
    for ms in (0..60_000).step_by(40) {
        if player.phase != Phase::Ended {
            tick(&mut player, ms);
        }
    }
    assert_eq!(player.phase, Phase::Ended);
    player.step(60_000 * MS, 1).unwrap();
    tick(&mut player, 60_000);
    assert_eq!(player.phase, Phase::Ended);
    player.play(60_000 * MS).unwrap();
    tick(&mut player, 60_000);
    assert_eq!(player.held.as_ref().unwrap().pts, 0);
    assert_eq!(player.phase, Phase::Playing);
}

#[test]
fn a_still_picture_of_minutes_does_not_stop_the_sound() {
    let demo = Demuxer::new(WEBM).unwrap();
    let key = demo.packets()[0].data;
    let mut writer = Writer::new(
        Cursor::new(Vec::new()),
        TrackVideo {
            width: 64,
            height: 48,
            codec_private: demo.tracks[0].codec_private.to_vec(),
        },
        Some(Opus {
            channels: 1,
            pre_skip: 0,
            input_sample_rate: 48_000,
        }),
    )
    .unwrap();
    writer.packet(1, 0, 40, true, key).unwrap();
    for at in (0..120_000).step_by(20) {
        writer.packet(2, at, 20, true, SILENCE).unwrap();
    }
    writer.packet(1, 120_000, 40, true, key).unwrap();
    let mut player = player(writer.finish().unwrap().into_inner(), true);
    player.play(0).unwrap();
    for ms in (0..3_000).step_by(100) {
        player.sound.reading = SoundReading {
            epoch: player.sound.reading.epoch,
            frames: ms * 48,
            monotonic_ns: (ms + 1) * MS,
            valid: true,
        };
        tick(&mut player, ms + 1);
    }
    assert!(player.sound.playing);
    assert!(!player.pictures.events.iter().any(|event| matches!(
        event,
        Event::State {
            reason: Some(PauseReason::Stall),
            ..
        }
    )));
}

#[test]
fn auto_seek_beyond_budget_lands_on_cue() {
    let mut player = player(clip(false), false);
    player.seek(0, 60 * MS, SeekMode::Auto, 3).unwrap();
    // Expire the budget deterministically via the test clock.
    tick(&mut player, 4_000);
    assert!(player.pictures.events.iter().any(|event| matches!(
        event,
        Event::Seeked {
            id: 3,
            position_ms: 0,
            exact: false
        }
    )));
}

fn strip_cues(mut bytes: Vec<u8>) -> Vec<u8> {
    for id in [[0x11, 0x4d, 0x9b, 0x74], [0x1c, 0x53, 0xbb, 0x6b]] {
        let at = bytes.windows(4).rposition(|window| window == id).unwrap();
        bytes[at..at + 4].copy_from_slice(&[0x1a, 0xbc, 0xde, 0xf0]);
    }
    bytes
}

fn sequenced_clip(keyframes_ms: &[u64], frames_per_gop: u64, with_sound: bool) -> Vec<u8> {
    let demo = Demuxer::new(WEBM).unwrap();
    let key = demo.packets()[0].data;
    let inter = demo.packets()[1].data;
    let sine = Demuxer::new(SINE).unwrap();
    let audio_track = sine
        .tracks
        .iter()
        .find(|track| track.kind == 2)
        .unwrap()
        .number;
    let tone: Vec<_> = sine
        .packets()
        .iter()
        .filter(|packet| packet.track == audio_track)
        .skip(2)
        .map(|packet| packet.data)
        .collect();
    let mut writer = Writer::new(
        Cursor::new(Vec::new()),
        TrackVideo {
            width: 64,
            height: 48,
            codec_private: demo.tracks[0].codec_private.to_vec(),
        },
        with_sound.then_some(Opus {
            channels: 1,
            pre_skip: 0,
            input_sample_rate: 48_000,
        }),
    )
    .unwrap();
    let mut events = Vec::new();
    let mut max_ms = 0;
    for &start in keyframes_ms {
        for index in 0..frames_per_gop {
            let at = start + index * 40;
            max_ms = max_ms.max(at + 40);
            let data = if index == 0 { key } else { inter };
            events.push((at, 1u8, 40u64, index == 0, data));
        }
    }
    if with_sound {
        let mut at = 0;
        let mut index = 0usize;
        while at < max_ms + 240 {
            let payload = if !(80..200).contains(&at) {
                SILENCE
            } else {
                let packet = tone[index % tone.len()];
                index += 1;
                packet
            };
            events.push((at, 2u8, 20u64, true, payload));
            at += 20;
        }
    }
    events.sort_by_key(|&(at, track, ..)| (at, track));
    for (at, track, duration, is_key, data) in events {
        writer.packet(track, at, duration, is_key, data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn roll_to_candidate(player: &mut TestPlayer, now_ms: u64, want_pts_ms: u64) {
    for _ in 0..16 {
        player.tick(now_ms * MS).unwrap();
        let candidate = player
            .roll
            .as_ref()
            .and_then(|roll| roll.candidate.as_ref())
            .map(|picture| picture.pts);
        if candidate == Some(want_pts_ms * MS) {
            return;
        }
    }
    panic!("did not decode candidate {want_pts_ms} ms");
}

fn seeked_events(player: &TestPlayer) -> Vec<(u64, u64, bool)> {
    player
        .pictures
        .events
        .iter()
        .filter_map(|event| match event {
            Event::Seeked {
                id,
                position_ms,
                exact,
            } => Some((*id, *position_ms, *exact)),
            _ => None,
        })
        .collect()
}

#[test]
fn no_cues_rolls_from_start() {
    let mut player = player(strip_cues(clip(false)), false);
    player.seek(0, 60 * MS, SeekMode::Auto, 4).unwrap();
    tick(&mut player, 0);
    assert!(player.pictures.events.iter().any(|event| matches!(
        event,
        Event::Seeked {
            id: 4,
            position_ms: 60,
            exact: true
        }
    )));
    assert_eq!(player.held.as_ref().unwrap().pts, 40 * MS);
}

#[test]
fn auto_seek_budget_in_middle_lands_between_keyframe_and_target_with_sound() {
    let mut player = player(sequenced_clip(&[0], 6, true), true);
    player.play(0).unwrap();
    tick(&mut player, 0);
    player.seek(0, 200 * MS, SeekMode::Auto, 7).unwrap();
    roll_to_candidate(&mut player, 0, 0);
    assert_eq!(player.held.as_ref().unwrap().pts, 0);
    roll_to_candidate(&mut player, 1_500, 40);
    assert_eq!(player.held.as_ref().unwrap().pts, 0);
    roll_to_candidate(&mut player, 3_000, 80);
    assert_eq!(player.held.as_ref().unwrap().pts, 0);

    // Budget expires at 4 s: stay on 80 ms, show it, report exact:false, start sound at 80 ms.
    player.tick(4_000 * MS).unwrap();
    assert!(player.roll.is_none());
    assert_eq!(seeked_events(&player), [(7, 80, false)]);
    assert_eq!(player.held.as_ref().unwrap().pts, 80 * MS);
    assert_eq!(player.pictures.position.position_ns, 80 * MS);
    assert_eq!(player.audio.as_ref().unwrap().origin_ns, 80 * MS);

    tick(&mut player, 4_000);
    assert!(player.sound.playing);
    assert!(player.sound.samples.len() >= 9_600);
    let initial_peak = player.sound.samples[..1_920]
        .iter()
        .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
    assert!(
        initial_peak > 0.01,
        "expected sound from 80 ms tone, got peak {initial_peak}"
    );

    let epoch = player.sound.reading.epoch;
    player.sound.reading = SoundReading {
        epoch,
        frames: 0,
        monotonic_ns: 4_000 * MS,
        valid: true,
    };
    tick(&mut player, 4_039);
    assert_eq!(player.held.as_ref().unwrap().pts, 80 * MS);
    tick(&mut player, 4_040);
    assert_eq!(player.held.as_ref().unwrap().pts, 120 * MS);
}

#[test]
fn auto_seek_without_cues_budget_in_middle_lands_without_refusal() {
    let mut player = player(strip_cues(sequenced_clip(&[0], 6, true)), true);
    player.seek(0, 200 * MS, SeekMode::Auto, 8).unwrap();
    roll_to_candidate(&mut player, 0, 0);
    roll_to_candidate(&mut player, 1_500, 40);
    roll_to_candidate(&mut player, 3_000, 80);

    player.tick(4_000 * MS).unwrap();
    assert!(player.roll.is_none());
    assert_eq!(seeked_events(&player), [(8, 80, false)]);
    assert_eq!(player.held.as_ref().unwrap().pts, 80 * MS);
    assert_eq!(player.audio.as_ref().unwrap().origin_ns, 80 * MS);
    assert!(
        !player
            .pictures
            .events
            .iter()
            .any(|event| matches!(event, Event::Error { .. }))
    );
}

#[test]
fn auto_seek_high_initial_cost_but_quick_decode_lands_exact() {
    // 51 pictures at 40 ms (0..2000 ms) from one keyframe at 0.
    // A 250 ms first inter-frame would yield a >12 s linear estimate,
    // yet total decoding finishes in 1.23 s (< 4 s) and must land exact.
    let mut player = player(sequenced_clip(&[0], 51, false), false);
    player.seek(0, 2_000 * MS, SeekMode::Auto, 9).unwrap();
    player.tick(0).unwrap();
    player.tick(250 * MS).unwrap();
    assert!(player.roll.is_some());
    let mut now_ms = 250;
    while player.roll.is_some() {
        now_ms += 20;
        assert!(now_ms < 4_000, "seek should finish well within 4 s");
        player.tick(now_ms * MS).unwrap();
    }
    assert_eq!(seeked_events(&player), [(9, 2_000, true)]);
    assert_eq!(player.held.as_ref().unwrap().pts, 2_000 * MS);
}

#[test]
fn newer_auto_seek_during_budget_wins_with_fresh_budget() {
    let mut player = player(sequenced_clip(&[0, 400], 6, false), false);
    player.play(0).unwrap();
    tick(&mut player, 0);
    player.seek(0, 200 * MS, SeekMode::Auto, 10).unwrap();
    roll_to_candidate(&mut player, 0, 0);
    roll_to_candidate(&mut player, 1_500, 40);
    roll_to_candidate(&mut player, 3_000, 80);

    // Replace mid-budget and pause while rolling.
    player
        .seek(3_500 * MS, 480 * MS, SeekMode::Auto, 11)
        .unwrap();
    player.pause(3_500 * MS, PauseReason::User).unwrap();
    roll_to_candidate(&mut player, 3_500, 400);
    // Past the first seek's 4000 ms deadline, still well within the new seek's budget.
    roll_to_candidate(&mut player, 4_100, 440);
    player.tick(4_200 * MS).unwrap();

    assert!(player.roll.is_none());
    assert_eq!(seeked_events(&player), [(11, 480, true)]);
    assert_eq!(player.held.as_ref().unwrap().pts, 480 * MS);
    assert_eq!(player.pictures.position.position_ns, 480 * MS);
    assert_eq!(player.phase, Phase::Paused);
}
