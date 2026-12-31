// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use media_webm::{Demuxer, Opus, Reader, Video as TrackVideo, Writer};
use std::io::Cursor;

const WEBM: &[u8] = include_bytes!("../../../webm/tests/fixtures/rav1e.webm");
const SILENCE: &[u8] = &[0xf8, 0xff, 0xfe];
type TestPlayer = Player<Cursor<Vec<u8>>, FakeSound, Capture>;

#[derive(Default)]
struct Capture {
    events: Vec<Event>,
    frames: Vec<u64>,
    position: Position,
}

impl PictureSink for Capture {
    fn event(&mut self, event: Event) -> Result<()> {
        self.events.push(event);
        Ok(())
    }

    fn present(&mut self, pts: u64, _: &DecodedFrame) -> Result<bool> {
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
        Ok(pcm.len())
    }

    fn pause(&mut self) -> Result<()> {
        self.playing = false;
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        self.playing = true;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.queued = 0;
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
fn auto_seek_beyond_budget_lands_on_cue() {
    let mut player = player(clip(false), false);
    player.seek(0, 60 * MS, SeekMode::Auto, 3).unwrap();
    // Expire the budget deterministically, without sleeping four seconds.
    player.roll.as_mut().unwrap().started -= SEEK_BUDGET;
    tick(&mut player, 0);
    assert!(player.pictures.events.iter().any(|event| matches!(
        event,
        Event::Seeked {
            id: 3,
            position_ms: 0,
            exact: false
        }
    )));
}

#[test]
fn no_cues_rolls_from_start() {
    let mut bytes = clip(false);
    for id in [[0x11, 0x4d, 0x9b, 0x74], [0x1c, 0x53, 0xbb, 0x6b]] {
        let at = bytes.windows(4).rposition(|window| window == id).unwrap();
        bytes[at..at + 4].copy_from_slice(&[0x1a, 0xbc, 0xde, 0xf0]);
    }
    let mut player = player(bytes, false);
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
