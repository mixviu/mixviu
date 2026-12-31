#![cfg(feature = "mp4")]
// SPDX-License-Identifier: MIT OR Apache-2.0
use craft_audio::aac;
use craft_media::{
    bitstream::BitWriter,
    isobmff::{
        self, AvcConfig, Brand, Edit, Mp4Writer, SampleEntry, TrackConfig, WriteSample,
        WriterOptions,
    },
};
use craft_video::h264::{
    ColorConfig, Encoder, EncoderConfig, PacketFormat, Preset, Profile, RateControl, YuvFrame,
};
use media_play::{
    Container, DecodedFrame, Result, Source, hint,
    player::{PictureSink, Player, SoundReading, SoundSink},
};
use media_play_wire::{Event, Phase, Position, SeekMode};
use std::{
    io::{Cursor, Read, Seek, SeekFrom},
    path::Path,
};

const MS: u64 = 1_000_000;
const W: usize = 64;
const H: usize = 48;
const FPS: u32 = 30;

fn frame_luma(index: usize) -> u8 {
    // Distinct BT.709 limited-range luma values (24..220) survive H.264 encode.
    (24 + (index % 32) * 6) as u8
}

fn mean_luma(frame: &DecodedFrame) -> f64 {
    let sum: u64 = frame.planes[0].iter().map(|&v| u64::from(v)).sum();
    sum as f64 / frame.planes[0].len() as f64
}

struct BuildOpts {
    frames: usize,
    keyint: u32,
    bframes: u8,
    audio: Option<(u32, usize)>,
    tone_after_ms: Option<u64>,
    leading_gap_ms: u64,
}

fn build_mp4(opts: BuildOpts) -> Vec<u8> {
    let mut cfg = EncoderConfig::new(W as u32, H as u32, FPS, 1);
    cfg.profile = if opts.bframes > 0 {
        Profile::High
    } else {
        Profile::Main
    };
    cfg.preset = Preset::Speed;
    cfg.rate = RateControl::Crf(12.0);
    cfg.color = ColorConfig {
        primaries: 1,
        transfer: 1,
        matrix: 1,
        full_range: false,
    };
    cfg.keyint = opts.keyint;
    cfg.bframes = opts.bframes;
    cfg.scenecut = false;
    cfg.format = PacketFormat::LengthPrefixed;
    cfg.threads = 1;

    let mut enc = Encoder::new(cfg).unwrap();
    let avcc = AvcConfig::parse(&enc.avcc()).unwrap();
    let mut packets = Vec::new();
    let u = vec![128u8; (W / 2) * (H / 2)];
    let v = vec![128u8; (W / 2) * (H / 2)];
    for i in 0..opts.frames {
        let y = vec![frame_luma(i); W * H];
        let frame = YuvFrame {
            y: &y,
            u: &u,
            v: &v,
            y_stride: W,
            uv_stride: W / 2,
        };
        packets.extend(enc.encode(&frame, i as i64).unwrap());
    }
    packets.extend(enc.flush());
    assert_eq!(packets.len(), opts.frames);

    // Ensure unsigned ctts (v0): compute minimum (pts - dts) shift.
    let mut min_offset = 0i64;
    for (dts, pkt) in packets.iter().enumerate() {
        min_offset = min_offset.min(pkt.pts - dts as i64);
    }
    let shift = (-min_offset) as u64;

    let movie_timescale = 48_000u32;
    let gap_movie_ticks = opts.leading_gap_ms * u64::from(movie_timescale) / 1000;
    let media_duration_movie_ticks =
        opts.frames as u64 * u64::from(movie_timescale) / u64::from(FPS);

    let mut writer_opts = WriterOptions::new(Brand::Mp4);
    writer_opts.movie_timescale = movie_timescale;
    let mut writer = Mp4Writer::new(Cursor::new(Vec::new()), writer_opts).unwrap();

    let mut video_cfg = TrackConfig::new(SampleEntry::avc(avcc, W as u16, H as u16), FPS);
    if gap_movie_ticks > 0 {
        video_cfg.edits.push(Edit {
            segment_duration: gap_movie_ticks,
            media_time: -1,
            media_rate: 0x0001_0000,
        });
    }
    if shift > 0 || gap_movie_ticks > 0 {
        video_cfg.edits.push(Edit {
            segment_duration: media_duration_movie_ticks,
            media_time: shift as i64,
            media_rate: 0x0001_0000,
        });
    }
    let vid = writer.add_track(video_cfg).unwrap();

    let audio_data = opts.audio.map(|(rate, channels)| {
        let total_samples = (opts.frames as u64 * u64::from(rate) / u64::from(FPS)) as usize;
        let tone_start = opts
            .tone_after_ms
            .map_or(0, |ms| (ms * u64::from(rate) / 1000) as usize);
        let mut aac_enc =
            aac::Encoder::new(aac::EncoderConfig::cbr(rate, channels, 128_000)).unwrap();
        let mut aac_packets = Vec::new();
        for start in (0..total_samples).step_by(aac::FRAME_LEN) {
            let len = (total_samples - start).min(aac::FRAME_LEN);
            let mut planes = vec![vec![0.0f32; len]; channels];
            for i in 0..len {
                let sample_idx = start + i;
                let value = if sample_idx >= tone_start {
                    (sample_idx as f32 * std::f32::consts::TAU * 440.0 / rate as f32).sin() * 0.4
                } else {
                    0.0
                };
                for plane in &mut planes {
                    plane[i] = value;
                }
            }
            let refs: Vec<&[f32]> = planes.iter().map(Vec::as_slice).collect();
            aac_packets.extend(aac_enc.encode(&refs));
        }
        aac_packets.extend(aac_enc.flush());
        let asc = aac_enc.audio_specific_config();
        let priming = aac_enc.priming_samples();
        let mut track = TrackConfig::new(SampleEntry::aac(asc, channels as u32, rate), rate);
        if gap_movie_ticks > 0 {
            track.edits.push(Edit {
                segment_duration: gap_movie_ticks,
                media_time: -1,
                media_rate: 0x0001_0000,
            });
        }
        track.edits.push(Edit {
            segment_duration: media_duration_movie_ticks,
            media_time: i64::from(priming),
            media_rate: 0x0001_0000,
        });
        let aid = writer.add_track(track).unwrap();
        (aid, aac_packets)
    });

    for (dts, pkt) in packets.iter().enumerate() {
        let pts = pkt.pts + shift as i64;
        writer
            .write_sample(
                vid,
                WriteSample {
                    data: &pkt.data,
                    duration: 1,
                    composition_offset: i32::try_from(pts - dts as i64).unwrap(),
                    is_sync: pkt.keyframe,
                },
            )
            .unwrap();
    }
    if let Some((aid, aac_packets)) = audio_data {
        for pkt in &aac_packets {
            writer
                .write_sample(
                    aid,
                    WriteSample {
                        data: pkt,
                        duration: aac::FRAME_LEN as u32,
                        composition_offset: 0,
                        is_sync: true,
                    },
                )
                .unwrap();
        }
    }
    writer.finish_faststart().unwrap().into_inner()
}

#[derive(Default)]
struct Capture {
    events: Vec<Event>,
    frames: Vec<(u64, f64)>,
    position: Position,
}

impl PictureSink for Capture {
    fn present(&mut self, pts_ns: u64, picture: &DecodedFrame) -> Result<bool> {
        self.frames.push((pts_ns, mean_luma(picture)));
        Ok(true)
    }

    fn position(&mut self, position: Position) {
        self.position = position;
    }

    fn event(&mut self, event: Event) -> Result<()> {
        self.events.push(event);
        Ok(())
    }
}

#[derive(Default)]
struct FakeSound {
    opened_rate: Option<u32>,
    opened_channels: Option<usize>,
    reading: SoundReading,
    playing: bool,
    samples: Vec<f32>,
}

impl SoundSink for FakeSound {
    fn open(&mut self, sample_rate: u32, channels: usize) -> Result<bool> {
        self.opened_rate = Some(sample_rate);
        self.opened_channels = Some(channels);
        Ok(true)
    }

    fn read(&self) -> SoundReading {
        self.reading
    }

    fn write(&mut self, pcm: &[f32]) -> Result<usize> {
        let ch = self.opened_channels.unwrap_or(1);
        self.samples.extend_from_slice(pcm);
        Ok(pcm.len() / ch)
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

#[test]
fn mp4_sniff_by_content_bframes_presentation_order_and_seek() {
    let bytes = build_mp4(BuildOpts {
        frames: 30,
        keyint: 15,
        bframes: 2,
        audio: Some((48_000, 2)),
        tone_after_ms: None,
        leading_gap_ms: 0,
    });
    // Confirm the encoder actually wrote B-frames (reordered PTS vs DTS).
    let movie = isobmff::open(bytes.as_slice()).unwrap();
    assert!(
        movie.tracks[0].samples.iter().any(|s| s.pts != s.dts),
        "expected B-frame composition offsets"
    );

    // Content sniffing ignores a misleading .webm filename.
    let dir = tempfile::tempdir().unwrap();
    let disguised = dir.path().join("actually-mp4.webm");
    std::fs::write(&disguised, &bytes).unwrap();
    let mut source = Source::open(&disguised).unwrap();
    assert_eq!(source.container(), Container::Mp4);

    // Full playback yields every picture once in presentation order.
    let mut decoder = source.video_decoder(1).unwrap();
    let mut got = Vec::new();
    let mut emit = |frame: DecodedFrame| {
        got.push((frame.timestamp_ns as u64, mean_luma(&frame)));
        Ok(())
    };
    while let Some(pkt) = source.next_packet().unwrap() {
        decoder.submit(pkt.as_packet(), &mut emit).unwrap();
    }
    decoder.finish(&mut emit).unwrap();
    assert_eq!(got.len(), 30);
    for (i, &(pts_ns, luma)) in got.iter().enumerate() {
        let expected_ns = i as u64 * 1_000_000_000 / u64::from(FPS);
        assert_eq!(pts_ns, expected_ns, "frame {i} timestamp");
        assert!(
            (luma - f64::from(frame_luma(i))).abs() <= 2.5,
            "frame {i} luma {luma} vs {}",
            frame_luma(i)
        );
    }

    // Rewind repeats the exact sequence.
    source.rewind();
    let first = source.seek_picture(0, 1).unwrap().unwrap();
    assert_eq!(first.timestamp_ns, 0);
    assert!((mean_luma(&first) - f64::from(frame_luma(0))).abs() <= 2.5);

    // Seek to a picture between sync samples (keyint=15 -> syncs at 0 and 15).
    for target_frame in [7usize, 22] {
        let target_ns = target_frame as u64 * 1_000_000_000 / u64::from(FPS);
        let expected_sync_frame = if target_frame < 15 { 0 } else { 15 };
        assert_eq!(
            source.seek_keyframe(target_ns).unwrap(),
            Some(expected_sync_frame * 1_000_000_000 / u64::from(FPS))
        );
        let pic = source.seek_picture(target_ns, 1).unwrap().unwrap();
        assert_eq!(pic.timestamp_ns as u64, target_ns);
        assert!(
            (mean_luma(&pic) - f64::from(frame_luma(target_frame))).abs() <= 2.5,
            "seek target frame {target_frame}: luma {} vs {}",
            mean_luma(&pic),
            frame_luma(target_frame)
        );
    }
}

#[test]
fn mp4_without_sound_plays_all_pictures_and_seeks_exact_and_keyframe() {
    let bytes = build_mp4(BuildOpts {
        frames: 30,
        keyint: 15,
        bframes: 2,
        audio: None,
        tone_after_ms: None,
        leading_gap_ms: 0,
    });
    let mut player = Player::new(
        Source::from_reader(Cursor::new(bytes)).unwrap(),
        None,
        FakeSound::default(),
        Capture::default(),
    )
    .unwrap();
    player.ready(0).unwrap();
    assert!(!player.facts.has_sound);
    player.play(0).unwrap();
    for step in 0..=80u64 {
        let now = step * 15 * MS;
        for _ in 0..8 {
            player.tick(now).unwrap();
        }
    }
    assert!(
        player
            .pictures_mut()
            .events
            .iter()
            .any(|e| matches!(e, Event::Ended { message: None, .. }))
    );
    assert_eq!(player.pictures_mut().frames.len(), 30);
    for (i, &(pts_ns, luma)) in player.pictures_mut().frames.iter().enumerate() {
        assert_eq!(pts_ns, i as u64 * 1_000_000_000 / u64::from(FPS));
        assert!((luma - f64::from(frame_luma(i))).abs() <= 2.5);
    }

    // Keyframe seek to 700 ms (frame 21) lands on sync sample 15 (500 ms).
    player
        .seek(2000 * MS, 700 * MS, SeekMode::Keyframe, 1)
        .unwrap();
    for _ in 0..32 {
        player.tick(2000 * MS).unwrap();
    }
    assert!(player.pictures_mut().events.iter().any(|e| matches!(
        e,
        Event::Seeked {
            id: 1,
            position_ms: 500,
            exact: false
        }
    )));

    // Exact seek to frame 21 (700 ms) lands on exact frame 21.
    let before = player.pictures_mut().frames.len();
    player
        .seek(2100 * MS, 700 * MS, SeekMode::Exact, 2)
        .unwrap();
    for _ in 0..64 {
        player.tick(2100 * MS).unwrap();
    }
    assert!(player.pictures_mut().events.iter().any(|e| matches!(
        e,
        Event::Seeked {
            id: 2,
            position_ms: 700,
            exact: true
        }
    )));
    let &(pts_ns, luma) = player.pictures_mut().frames[before..].last().unwrap();
    assert_eq!(pts_ns, 700 * MS);
    assert!((luma - f64::from(frame_luma(21))).abs() <= 2.5);

    // Seek to 0 gives the first picture.
    let before = player.pictures_mut().frames.len();
    player.seek(2200 * MS, 0, SeekMode::Exact, 3).unwrap();
    for _ in 0..32 {
        player.tick(2200 * MS).unwrap();
    }
    let &(pts_ns, luma) = player.pictures_mut().frames[before..].last().unwrap();
    assert_eq!(pts_ns, 0);
    assert!((luma - f64::from(frame_luma(0))).abs() <= 2.5);
}

#[test]
fn mp4_aac_sound_and_picture_agree_at_open_and_after_seek() {
    use std::sync::{Arc, Mutex};

    struct DrivenSound {
        inner: FakeSound,
        reading: Arc<Mutex<SoundReading>>,
    }
    impl SoundSink for DrivenSound {
        fn open(&mut self, sample_rate: u32, channels: usize) -> Result<bool> {
            self.inner.open(sample_rate, channels)
        }
        fn read(&self) -> SoundReading {
            *self.reading.lock().unwrap()
        }
        fn write(&mut self, pcm: &[f32]) -> Result<usize> {
            self.inner.write(pcm)
        }
        fn pause(&mut self) -> Result<()> {
            self.inner.pause()
        }
        fn resume(&mut self) -> Result<()> {
            self.inner.resume()
        }
        fn flush(&mut self) -> Result<()> {
            self.inner.flush()?;
            let mut r = self.reading.lock().unwrap();
            r.epoch += 1;
            r.frames = 0;
            r.valid = false;
            Ok(())
        }
        fn disconnect(&mut self) {
            self.inner.disconnect()
        }
    }

    for (rate, channels) in [(48_000u32, 2usize), (44_100u32, 1usize)] {
        let bytes = build_mp4(BuildOpts {
            frames: 75,
            keyint: 15,
            bframes: 2,
            audio: Some((rate, channels)),
            tone_after_ms: Some(500),
            leading_gap_ms: 0,
        });
        let video_src = Source::from_reader(Cursor::new(bytes.clone())).unwrap();
        let audio_src = Source::from_reader(Cursor::new(bytes)).unwrap();
        let shared = Arc::new(Mutex::new(SoundReading::default()));
        let mut player = Player::new(
            video_src,
            Some(audio_src),
            DrivenSound {
                inner: FakeSound::default(),
                reading: shared.clone(),
            },
            Capture::default(),
        )
        .unwrap();
        player.ready(0).unwrap();
        player.play(0).unwrap();
        for _ in 0..32 {
            player.tick(0).unwrap();
        }
        // At open (0 ms): first picture is 0 ns.
        assert_eq!(player.pictures_mut().frames[0].0, 0);

        // Advance the sound clock 2 s in 25 ms steps: picture time must agree within 1 frame.
        // Long enough that 44.1 kHz taken for 48 kHz is about five pictures out.
        let mut now = 0u64;
        for step in 0..=80u64 {
            now = step * 25 * MS;
            {
                let mut r = shared.lock().unwrap();
                r.valid = true;
                r.frames = u64::from(rate) * (step * 25) / 1000;
                r.monotonic_ns = now;
            }
            for _ in 0..8 {
                player.tick(now).unwrap();
            }
        }
        let pic_after_open = player.pictures_mut().frames.last().unwrap().0;
        assert!(
            pic_after_open.abs_diff(2000 * MS) <= 34 * MS,
            "rate={rate}: picture {pic_after_open} ns drifted from 2000 ms sound clock"
        );

        // Seek to 500 ms, then advance the new sound epoch by 500 ms -> picture near 1000 ms.
        now += 50 * MS;
        player.seek(now, 500 * MS, SeekMode::Exact, 10).unwrap();
        for _ in 0..64 {
            player.tick(now).unwrap();
        }
        assert_eq!(player.pictures_mut().position.position_ns, 500 * MS);
        for step in 0..=20u64 {
            let t = now + step * 25 * MS;
            {
                let mut r = shared.lock().unwrap();
                r.valid = true;
                r.frames = u64::from(rate) * (step * 25) / 1000;
                r.monotonic_ns = t;
            }
            for _ in 0..8 {
                player.tick(t).unwrap();
            }
        }
        let pic_after_seek = player.pictures_mut().frames.last().unwrap().0;
        assert!(
            pic_after_seek.abs_diff(1000 * MS) <= 34 * MS,
            "rate={rate}: picture {pic_after_seek} ns drifted from 1000 ms after seek"
        );
    }
}

#[test]
fn mp4_aac_edit_list_aligns_sound_onset_within_one_picture() {
    for (rate, channels, gap_ms) in [
        (48_000u32, 2usize, 0u64),
        (44_100u32, 1usize, 0u64),
        (48_000u32, 2usize, 200u64),
    ] {
        let bytes = build_mp4(BuildOpts {
            frames: 36,
            keyint: 15,
            bframes: 2,
            audio: Some((rate, channels)),
            tone_after_ms: Some(400),
            leading_gap_ms: gap_ms,
        });
        // Inspect sound output directly through a dedicated sink check:
        // Audio opens at (rate, channels); before (gap_ms + 400 ms) is silence,
        // right at (gap_ms + 400 ms) the 440 Hz tone is active (peak > 0.1).
        let sound_samples_at = |seek_ms: u64| -> (u32, usize, Vec<f32>, u64) {
            let video_src = Source::from_reader(Cursor::new(bytes.clone())).unwrap();
            let audio_src = Source::from_reader(Cursor::new(bytes.clone())).unwrap();
            struct ProbeSound {
                inner: FakeSound,
                tx: std::sync::mpsc::Sender<(u32, usize, Vec<f32>)>,
            }
            impl SoundSink for ProbeSound {
                fn open(&mut self, r: u32, c: usize) -> Result<bool> {
                    self.inner.open(r, c)
                }
                fn read(&self) -> SoundReading {
                    self.inner.read()
                }
                fn write(&mut self, pcm: &[f32]) -> Result<usize> {
                    self.inner.write(pcm)
                }
                fn pause(&mut self) -> Result<()> {
                    self.inner.pause()
                }
                fn resume(&mut self) -> Result<()> {
                    let r = self.inner.resume();
                    let _ = self.tx.send((
                        self.inner.opened_rate.unwrap(),
                        self.inner.opened_channels.unwrap(),
                        self.inner.samples.clone(),
                    ));
                    r
                }
                fn flush(&mut self) -> Result<()> {
                    self.inner.flush()
                }
                fn disconnect(&mut self) {
                    self.inner.disconnect()
                }
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let mut player = Player::new(
                video_src,
                Some(audio_src),
                ProbeSound {
                    inner: FakeSound::default(),
                    tx,
                },
                Capture::default(),
            )
            .unwrap();
            player.ready(0).unwrap();
            if seek_ms > 0 {
                player.seek(0, seek_ms * MS, SeekMode::Exact, 1).unwrap();
                for _ in 0..64 {
                    player.tick(0).unwrap();
                }
            }
            player.play(0).unwrap();
            for _ in 0..64 {
                player.tick(0).unwrap();
            }
            let (r, c, pcm) = rx.try_recv().expect("sound prefilled and resumed");
            let pic_pts = player.pictures_mut().frames.last().unwrap().0;
            (r, c, pcm, pic_pts)
        };

        // At start (0 ms): first picture is at gap_ms, and audio for 0..200 ms is silent.
        let (r, c, pcm_start, pic_pts_start) = sound_samples_at(0);
        assert_eq!((r, c), (rate, channels));
        assert_eq!(pic_pts_start, gap_ms * MS);
        let peak_start = pcm_start.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak_start < 0.01,
            "expected silence at start, got {peak_start}"
        );

        // When a leading empty edit shifts media by gap_ms, seeking to the unshifted
        // media onset (400 ms) must still be silent (tone has not started yet).
        if gap_ms > 0 {
            let (_, _, pcm_pre, _) = sound_samples_at(400);
            let one_frame_samples = (rate as usize / 30) * channels;
            let peak_pre = pcm_pre[..one_frame_samples.min(pcm_pre.len())]
                .iter()
                .fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(
                peak_pre < 0.01,
                "expected silence before empty-edit shift (gap={gap_ms}), got peak {peak_pre}"
            );
        }

        // Seek to (gap_ms + 400 ms): tone starts right here, and picture is within 1 frame (34 ms).
        let target_ms = gap_ms + 400;
        let (r, c, pcm_tone, pic_pts_tone) = sound_samples_at(target_ms);
        assert_eq!((r, c), (rate, channels));
        assert!(
            pic_pts_tone.abs_diff(target_ms * MS) <= 34 * MS,
            "picture {pic_pts_tone} ns vs seek {target_ms} ms"
        );
        // First 33 ms (~1 frame) of audio after seeking to onset must contain the tone!
        let one_frame_samples = (rate as usize / 30) * channels;
        let peak_tone = pcm_tone[..one_frame_samples.min(pcm_tone.len())]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak_tone > 0.1,
            "expected tone within 1 frame of onset (rate={rate}, gap={gap_ms}), got peak {peak_tone}"
        );
    }
}

#[test]
fn cut_off_mp4_plays_to_cut_and_reports_early_end() {
    let mut bytes = build_mp4(BuildOpts {
        frames: 30,
        keyint: 15,
        bframes: 0,
        audio: None,
        tone_after_ms: None,
        leading_gap_ms: 0,
    });
    let movie = isobmff::open(bytes.as_slice()).unwrap();
    // Cut inside sample 18 so samples 0..18 are intact and 18..30 are lost.
    let cut_at = movie.tracks[0].samples[18].offset as usize + 1;
    bytes.truncate(cut_at);

    let mut player = Player::new(
        Source::from_reader(Cursor::new(bytes)).unwrap(),
        None,
        FakeSound::default(),
        Capture::default(),
    )
    .unwrap();
    player.ready(0).unwrap();
    player.play(0).unwrap();
    for step in 0..=50u64 {
        let now = step * 15 * MS;
        for _ in 0..8 {
            player.tick(now).unwrap();
        }
    }
    assert_eq!(player.pictures_mut().frames.len(), 18);
    let ended = player.pictures_mut().events.iter().find_map(|e| match e {
        Event::Ended {
            position_ms,
            message,
        } => Some((*position_ms, message.clone())),
        _ => None,
    });
    let (end_ms, msg) = ended.expect("expected Ended event");
    assert_eq!(end_ms, 600);
    assert_eq!(msg.as_deref(), Some("Ends early at 0:00"));
}

#[test]
fn damaged_mp4_tables_are_refused_without_panic() {
    let bytes = build_mp4(BuildOpts {
        frames: 10,
        keyint: 10,
        bframes: 0,
        audio: None,
        tone_after_ms: None,
        leading_gap_ms: 0,
    });
    // Truncated moov (cut right after ftyp + partial moov).
    assert!(Source::from_reader(Cursor::new(bytes[..64].to_vec())).is_err());

    // Corrupt stts run count and stsz sample count to u32::MAX.
    for tag in [b"stts", b"stsz"] {
        let pos = bytes.windows(4).position(|w| w == tag).unwrap();
        let mut damaged = bytes.clone();
        // Box header (4 size + 4 type) + fullbox header (4) + entry_count (4) or sample_size (4) + count (4).
        let field_offset = if tag == b"stsz" { pos + 12 } else { pos + 8 };
        damaged[field_offset..field_offset + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(
            Source::from_reader(Cursor::new(damaged)).is_err(),
            "corrupted {} must be refused",
            std::str::from_utf8(tag).unwrap()
        );
    }

    // Valid-length 1-entry stts box claiming 2,000,000 samples (> MAX_SAMPLES):
    // must be rejected by preflight without allocating a huge sample table.
    let pos = bytes.windows(4).position(|w| w == b"stts").unwrap();
    let mut inflated = bytes.clone();
    // Box type (4) + version/flags (4) + entry_count (4) + first entry sample_count (4).
    inflated[pos + 12..pos + 16].copy_from_slice(&2_000_000u32.to_be_bytes());
    let err = Source::from_reader(Cursor::new(inflated))
        .err()
        .expect("inflated stts must be refused");
    assert!(
        err.to_string().contains("MAX_SAMPLES"),
        "expected MAX_SAMPLES preflight refusal, got {err}"
    );
}

#[test]
fn mp4_refusals_give_expected_hint_commands() {
    // 1. Sound-only AAC MP4 -> av decode + pw-play hint.
    let mut aac_enc = aac::Encoder::new(aac::EncoderConfig::cbr(48_000, 2, 128_000)).unwrap();
    let mut pkts = aac_enc.encode(&[&[0.0; 1024], &[0.0; 1024]]);
    pkts.extend(aac_enc.flush());
    let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    let aid = w
        .add_track(TrackConfig::new(
            SampleEntry::aac(aac_enc.audio_specific_config(), 2, 48_000),
            48_000,
        ))
        .unwrap();
    for p in &pkts {
        w.write_sample(
            aid,
            WriteSample {
                data: p,
                duration: 1024,
                composition_offset: 0,
                is_sync: true,
            },
        )
        .unwrap();
    }
    let audio_only = w.finish_faststart().unwrap().into_inner();
    let src = Source::from_reader(Cursor::new(audio_only)).unwrap();
    let err = Player::<_, FakeSound, Capture>::facts(&src).unwrap_err();
    let h = hint::playback(Path::new("/tmp/song.mp4"), &*err).unwrap();
    assert!(
        h.contains("av decode /tmp/song.mp4 --wav /tmp/song.mp4.wav && pw-play"),
        "{h}"
    );

    // 2. HEVC MP4 -> HEVC error + ffmpeg av1 webm hint.
    let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    let mut entry = SampleEntry::avc(AvcConfig::new(vec![], vec![], 4), 64, 48);
    entry.format = isobmff::FourCc(*b"hvc1");
    let vid = w.add_track(TrackConfig::new(entry, 30)).unwrap();
    w.write_sample(
        vid,
        WriteSample {
            data: &[0, 0, 0, 1, 0x26],
            duration: 1,
            composition_offset: 0,
            is_sync: true,
        },
    )
    .unwrap();
    let hevc = w.finish_faststart().unwrap().into_inner();
    let src = Source::from_reader(Cursor::new(hevc)).unwrap();
    let err = Player::<_, FakeSound, Capture>::facts(&src).unwrap_err();
    assert!(err.to_string().contains("HEVC"), "{err}");
    let h = hint::playback(Path::new("/tmp/cam.mp4"), &*err).unwrap();
    assert!(
        h.contains(
            "ffmpeg -i /tmp/cam.mp4 -c:v libaom-av1 -c:a libopus /tmp/cam.mp4.av1.webm && viewer"
        ),
        "{h}"
    );

    // 3. Interlaced (frame_mbs_only = 0) AVC SPS -> refused with ffmpeg hint.
    let mut bits = BitWriter::new();
    bits.write_bytes(&[77, 0, 31]); // Main profile, level 3.1
    for value in [0, 0, 0, 0, 1] {
        bits.write_ue(value);
    }
    bits.write_bit(false);
    bits.write_ue(3); // 64 px
    bits.write_ue(2); // height
    bits.write_bit(false); // frame_mbs_only = 0 (interlaced!)
    bits.write_bit(false); // mb_adaptive_frame_field_flag
    bits.write_bit(true); // direct_8x8_inference
    bits.write_bit(false); // frame_cropping
    bits.write_bit(false); // vui
    bits.rbsp_trailing();
    let mut sps_nal = vec![0x67];
    sps_nal.extend(craft_media::bitstream::escape_rbsp(&bits.finish()));
    let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    let vid = w
        .add_track(TrackConfig::new(
            SampleEntry::avc(AvcConfig::new(vec![sps_nal], vec![], 4), 64, 48),
            30,
        ))
        .unwrap();
    w.write_sample(
        vid,
        WriteSample {
            data: &[0, 0, 0, 1, 0x65],
            duration: 1,
            composition_offset: 0,
            is_sync: true,
        },
    )
    .unwrap();
    let interlaced = w.finish_faststart().unwrap().into_inner();
    let src = Source::from_reader(Cursor::new(interlaced)).unwrap();
    let err = Player::<_, FakeSound, Capture>::facts(&src).unwrap_err();
    assert!(err.to_string().contains("progressive 8-bit 4:2:0"), "{err}");
    let h = hint::playback(Path::new("/tmp/tv.mp4"), &*err).unwrap();
    assert!(h.contains("ffmpeg -i /tmp/tv.mp4 -c:v libaom-av1"), "{h}");
}

#[test]
fn mp4_reads_one_sample_at_a_time() {
    struct Counted<R> {
        inner: R,
        bytes: std::rc::Rc<std::cell::Cell<usize>>,
    }
    impl<R: Read> Read for Counted<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.bytes.set(self.bytes.get() + n);
            Ok(n)
        }
    }
    impl<R: Seek> Seek for Counted<R> {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    let bytes = build_mp4(BuildOpts {
        frames: 30,
        keyint: 15,
        bframes: 0,
        audio: None,
        tone_after_ms: None,
        leading_gap_ms: 0,
    });
    let total_len = bytes.len();
    let read = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut src = Source::from_reader(Counted {
        inner: Cursor::new(bytes),
        bytes: read.clone(),
    })
    .unwrap();
    let after_open = read.get();
    assert!(
        after_open < total_len / 2,
        "opening should read tables only ({after_open} vs {total_len})"
    );
    let p0 = src.next_packet().unwrap().unwrap();
    let after_first = read.get();
    assert_eq!(after_first - after_open, p0.data.len());
}

fn rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

#[test]
fn large_sparse_mp4_opens_reading_tables_only_up_to_4_gib() {
    struct CountedFile {
        file: std::fs::File,
        bytes: std::rc::Rc<std::cell::Cell<usize>>,
    }
    impl Read for CountedFile {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.file.read(buf)?;
            self.bytes.set(self.bytes.get() + n);
            Ok(n)
        }
    }
    impl Seek for CountedFile {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.file.seek(pos)
        }
    }

    let mut bytes = build_mp4(BuildOpts {
        frames: 15,
        keyint: 15,
        bframes: 0,
        audio: Some((48_000, 2)),
        tone_after_ms: None,
        leading_gap_ms: 0,
    });
    // Rewrite the trailing top-level mdat size to 0 (extends to EOF) so we can
    // pad the file sparsely past 256 MiB without moving any sample offsets.
    let mdat = bytes
        .windows(4)
        .rposition(|w| w == b"mdat")
        .expect("mdat box")
        - 4;
    bytes[mdat..mdat + 4].copy_from_slice(&0u32.to_be_bytes());

    let dir = tempfile::tempdir().unwrap();
    let sparse_path = dir.path().join("sparse-512m.mp4");
    std::fs::write(&sparse_path, &bytes).unwrap();
    let target_len = 512 * 1024 * 1024u64;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&sparse_path)
        .unwrap()
        .set_len(target_len)
        .unwrap();
    assert_eq!(std::fs::metadata(&sparse_path).unwrap().len(), target_len);

    // av's strict MP4 reader still keeps its 256 MiB limit.
    let av_file = std::fs::File::open(&sparse_path).unwrap();
    let av_err = media_play::mp4::Source::open(&av_file)
        .err()
        .expect("av must keep 256 MiB limit");
    assert!(av_err.to_string().contains("256 MiB"), "{av_err}");

    // Playback opens the 512 MiB sparse MP4 reading only the box headers and moov tables.
    let rss_before = rss_kib().unwrap_or(0);
    let read = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut src = Source::from_reader(CountedFile {
        file: std::fs::File::open(&sparse_path).unwrap(),
        bytes: read.clone(),
    })
    .unwrap();
    let open_bytes = read.get();
    let rss_after = rss_kib().unwrap_or(0);
    eprintln!(
        "LARGE_MP4_OPEN file_bytes={target_len} bytes_read={open_bytes} rss_before_kib={rss_before} rss_after_kib={rss_after}"
    );
    assert!(
        open_bytes < 64 * 1024,
        "opening 512 MiB MP4 read {open_bytes} bytes (expected tables only)"
    );
    let pic = src.seek_picture(0, 1).unwrap().unwrap();
    assert_eq!(pic.timestamp_ns, 0);

    // Over 4 GiB is refused with an ffmpeg hint.
    let over_4g = dir.path().join("over-4g.mp4");
    std::fs::write(&over_4g, &bytes[..16]).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&over_4g)
        .unwrap()
        .set_len(4 * 1024 * 1024 * 1024 + 1)
        .unwrap();
    let err = Source::open(&over_4g)
        .err()
        .expect("over 4 GiB must be refused");
    assert!(err.to_string().contains("4096 MiB"), "{err}");
    let h = hint::playback(&over_4g, &*err).unwrap();
    assert!(h.contains("ffmpeg -i") && h.contains("&& viewer"), "{h}");
}

#[test]
#[ignore = "4K H.264 decode speed measurement (1 and 4 threads) on CBC"]
fn measure_4k_h264_decode_speed() {
    const W4K: usize = 3840;
    const H4K: usize = 2160;
    const FRAMES: usize = 60;
    let mut cfg = EncoderConfig::new(W4K as u32, H4K as u32, 30, 1);
    cfg.profile = Profile::High;
    cfg.preset = Preset::Speed;
    cfg.rate = RateControl::Crf(18.0);
    cfg.color = ColorConfig {
        primaries: 1,
        transfer: 1,
        matrix: 1,
        full_range: false,
    };
    cfg.keyint = 30;
    cfg.bframes = 2;
    cfg.scenecut = false;
    cfg.format = PacketFormat::LengthPrefixed;
    cfg.threads = 4;

    let mut enc = Encoder::new(cfg).unwrap();
    let avcc = AvcConfig::parse(&enc.avcc()).unwrap();
    let mut y = vec![32u8; W4K * H4K];
    let u = vec![128u8; (W4K / 2) * (H4K / 2)];
    let v = vec![128u8; (W4K / 2) * (H4K / 2)];
    let mut packets = Vec::new();
    for i in 0..FRAMES {
        // Draw a moving bright bar and horizontal gradient so frames have real motion.
        let bar_x = (i * 60) % (W4K - 256);
        for row in 0..H4K {
            let line = &mut y[row * W4K..(row + 1) * W4K];
            let base = ((row / 16 + i * 3) % 180 + 32) as u8;
            line.fill(base);
            line[bar_x..bar_x + 256].fill(220);
        }
        let frame = YuvFrame {
            y: &y,
            u: &u,
            v: &v,
            y_stride: W4K,
            uv_stride: W4K / 2,
        };
        packets.extend(enc.encode(&frame, i as i64).unwrap());
    }
    packets.extend(enc.flush());
    assert_eq!(packets.len(), FRAMES);

    let mut min_offset = 0i64;
    for (dts, pkt) in packets.iter().enumerate() {
        min_offset = min_offset.min(pkt.pts - dts as i64);
    }
    let shift = (-min_offset) as u64;
    let mut writer_opts = WriterOptions::new(Brand::Mp4);
    writer_opts.movie_timescale = 48_000;
    let mut writer = Mp4Writer::new(Cursor::new(Vec::new()), writer_opts).unwrap();
    let mut video_cfg = TrackConfig::new(SampleEntry::avc(avcc, W4K as u16, H4K as u16), 30);
    if shift > 0 {
        video_cfg.edits.push(Edit {
            segment_duration: FRAMES as u64 * 1600,
            media_time: shift as i64,
            media_rate: 0x0001_0000,
        });
    }
    let vid = writer.add_track(video_cfg).unwrap();
    for (dts, pkt) in packets.iter().enumerate() {
        let pts = pkt.pts + shift as i64;
        writer
            .write_sample(
                vid,
                WriteSample {
                    data: &pkt.data,
                    duration: 1,
                    composition_offset: i32::try_from(pts - dts as i64).unwrap(),
                    is_sync: pkt.keyframe,
                },
            )
            .unwrap();
    }
    let mp4 = writer.finish_faststart().unwrap().into_inner();
    let mp4_len = mp4.len();

    let run = |threads: u8| -> (f64, f64) {
        let mut src = Source::from_reader(Cursor::new(mp4.clone())).unwrap();
        let mut dec = src.video_decoder(threads).unwrap();
        let start = std::time::Instant::now();
        let mut count = 0usize;
        let mut emit = |f: DecodedFrame| {
            assert_eq!((f.width, f.height), (W4K, H4K));
            count += 1;
            Ok(())
        };
        while let Some(pkt) = src.next_packet().unwrap() {
            dec.submit(pkt.as_packet(), &mut emit).unwrap();
        }
        dec.finish(&mut emit).unwrap();
        let secs = start.elapsed().as_secs_f64();
        assert_eq!(count, FRAMES);
        (secs * 1000.0, FRAMES as f64 / secs)
    };
    let (t1_ms, fps1) = run(1);
    let (t4_ms, fps4) = run(4);
    println!(
        "DECODE_4K_H264 frames={FRAMES} mp4_bytes={mp4_len} t1_ms={t1_ms:.1} fps1={fps1:.2} t4_ms={t4_ms:.1} fps4={fps4:.2}"
    );
}

fn patch_tkhd(bytes: &mut [u8], size: Option<(u32, u32)>, matrix: Option<[i32; 9]>) {
    let tkhd = bytes.windows(4).position(|w| w == b"tkhd").unwrap() - 4;
    let len = u32::from_be_bytes(bytes[tkhd..tkhd + 4].try_into().unwrap()) as usize;
    let end = tkhd + len;
    if let Some(m) = matrix {
        for (i, v) in m.iter().enumerate() {
            bytes[end - 44 + i * 4..end - 40 + i * 4].copy_from_slice(&v.to_be_bytes());
        }
    }
    if let Some((w, h)) = size {
        bytes[end - 8..end - 4].copy_from_slice(&(w << 16).to_be_bytes());
        bytes[end - 4..end].copy_from_slice(&(h << 16).to_be_bytes());
    }
}

fn build_mp4_shaped(
    width: usize,
    height: usize,
    frames: usize,
    sar: (u16, u16),
    pixel_aspect: Option<(u32, u32)>,
) -> Vec<u8> {
    let mut cfg = EncoderConfig::new(width as u32, height as u32, FPS, 1);
    cfg.profile = Profile::Main;
    cfg.preset = Preset::Speed;
    cfg.rate = RateControl::Crf(12.0);
    cfg.color = ColorConfig {
        primaries: 1,
        transfer: 1,
        matrix: 1,
        full_range: false,
    };
    cfg.sar = sar;
    cfg.keyint = frames as u32;
    cfg.bframes = 0;
    cfg.scenecut = false;
    cfg.format = PacketFormat::LengthPrefixed;
    cfg.threads = 1;

    let mut enc = Encoder::new(cfg).unwrap();
    let avcc = AvcConfig::parse(&enc.avcc()).unwrap();
    let mut packets = Vec::new();
    let u = vec![128u8; (width / 2) * (height / 2)];
    let v = vec![128u8; (width / 2) * (height / 2)];
    for i in 0..frames {
        let y = vec![frame_luma(i); width * height];
        let frame = YuvFrame {
            y: &y,
            u: &u,
            v: &v,
            y_stride: width,
            uv_stride: width / 2,
        };
        packets.extend(enc.encode(&frame, i as i64).unwrap());
    }
    packets.extend(enc.flush());
    assert_eq!(packets.len(), frames);

    let mut writer_opts = WriterOptions::new(Brand::Mp4);
    writer_opts.movie_timescale = 48_000;
    let mut writer = Mp4Writer::new(Cursor::new(Vec::new()), writer_opts).unwrap();
    let mut entry = SampleEntry::avc(avcc, width as u16, height as u16);
    if let Some(pa) = pixel_aspect {
        entry.video.as_mut().unwrap().pixel_aspect = Some(pa);
    }
    let vid = writer.add_track(TrackConfig::new(entry, FPS)).unwrap();
    for pkt in &packets {
        writer
            .write_sample(
                vid,
                WriteSample {
                    data: &pkt.data,
                    duration: 1,
                    composition_offset: 0,
                    is_sync: pkt.keyframe,
                },
            )
            .unwrap();
    }
    writer.finish_faststart().unwrap().into_inner()
}

#[test]
fn mp4_non_square_pixels_plays_with_decoded_size_and_display_shape() {
    // Coded 72x54 (cropped from 80x64 macroblocks) with 4:3 SAR -> tkhd 96x54.
    let bytes = build_mp4_shaped(72, 54, 6, (4, 3), Some((4, 3)));

    #[derive(Default)]
    struct DimCapture {
        events: Vec<Event>,
        dims: Vec<(usize, usize)>,
        lumas: Vec<f64>,
    }
    impl PictureSink for DimCapture {
        fn present(&mut self, _: u64, picture: &DecodedFrame) -> Result<bool> {
            self.dims.push((picture.width, picture.height));
            self.lumas.push(mean_luma(picture));
            Ok(true)
        }
        fn position(&mut self, _: Position) {}
        fn event(&mut self, event: Event) -> Result<()> {
            self.events.push(event);
            Ok(())
        }
    }

    let mut player = Player::new(
        Source::from_reader(Cursor::new(bytes.clone())).unwrap(),
        None,
        FakeSound::default(),
        DimCapture::default(),
    )
    .unwrap();
    player.ready(0).unwrap();
    assert_eq!(
        (
            player.facts.width,
            player.facts.height,
            player.facts.display_width,
            player.facts.display_height,
            player.facts.rotation,
        ),
        (72, 54, 96, 54, 0)
    );
    assert!(matches!(
        player.pictures_mut().events.first(),
        Some(Event::Ready {
            version: media_play_wire::VERSION,
            width: 72,
            height: 54,
            display_width: 96,
            display_height: 54,
            rotation: 0,
            ..
        })
    ));
    player.play(0).unwrap();
    for step in 0..=20u64 {
        let now = step * 20 * MS;
        for _ in 0..8 {
            player.tick(now).unwrap();
        }
    }
    assert_eq!(player.pictures_mut().dims, vec![(72, 54); 6]);
    for (i, &luma) in player.pictures_mut().lumas.iter().enumerate() {
        assert!((luma - f64::from(frame_luma(i))).abs() <= 2.5);
    }

    // Zero tkhd falls back to SPS pixel aspect (4:3 -> 96x54).
    let mut zero_tkhd = bytes;
    patch_tkhd(&mut zero_tkhd, Some((0, 0)), None);
    let src = Source::from_reader(Cursor::new(zero_tkhd)).unwrap();
    let facts = Player::<_, FakeSound, Capture>::facts(&src).unwrap();
    assert_eq!(
        (
            facts.width,
            facts.height,
            facts.display_width,
            facts.display_height
        ),
        (72, 54, 96, 54)
    );

    // Nonsensical tkhd (1x1) with square SPS SAR falls back to decoded size (64x48).
    let mut bad_tkhd = build_mp4_shaped(64, 48, 2, (1, 1), None);
    patch_tkhd(&mut bad_tkhd, Some((1, 1)), None);
    let src = Source::from_reader(Cursor::new(bad_tkhd)).unwrap();
    let facts = Player::<_, FakeSound, Capture>::facts(&src).unwrap();
    assert_eq!(
        (
            facts.width,
            facts.height,
            facts.display_width,
            facts.display_height
        ),
        (64, 48, 64, 48)
    );
}

#[test]
fn mp4_tkhd_rotation_and_non_quarter_turn_matrices() {
    let base = build_mp4_shaped(64, 48, 4, (1, 1), None);
    const ONE: i32 = 0x10000;
    const W_FIX: i32 = 0x4000_0000;
    let cases: [(&str, [i32; 9], u8); 6] = [
        ("0 deg", [ONE, 0, 0, 0, ONE, 0, 0, 0, W_FIX], 0),
        ("90 deg cw", [0, ONE, 0, -ONE, 0, 0, 0, 0, W_FIX], 1),
        ("180 deg", [-ONE, 0, 0, 0, -ONE, 0, 0, 0, W_FIX], 2),
        ("270 deg cw", [0, -ONE, 0, ONE, 0, 0, 0, 0, W_FIX], 3),
        ("sheared", [ONE, 0, 0, ONE, ONE, 0, 0, 0, W_FIX], 0),
        ("mirrored", [-ONE, 0, 0, 0, ONE, 0, 0, 0, W_FIX], 0),
    ];
    for (label, matrix, expected_rotation) in cases {
        let mut bytes = base.clone();
        patch_tkhd(&mut bytes, None, Some(matrix));
        let mut player = Player::new(
            Source::from_reader(Cursor::new(bytes)).unwrap(),
            None,
            FakeSound::default(),
            Capture::default(),
        )
        .unwrap();
        player.ready(0).unwrap();
        match player.pictures_mut().events.first() {
            Some(Event::Ready {
                width,
                height,
                display_width,
                display_height,
                rotation,
                ..
            }) => {
                assert_eq!(
                    (*width, *height, *display_width, *display_height, *rotation),
                    (64, 48, 64, 48, expected_rotation),
                    "{label}"
                );
            }
            other => panic!("{label}: expected Ready, got {other:?}"),
        }
        player.play(0).unwrap();
        for step in 0..=12u64 {
            let now = step * 20 * MS;
            for _ in 0..8 {
                player.tick(now).unwrap();
            }
        }
        assert_eq!(player.pictures_mut().frames.len(), 4, "{label}");
    }
}

#[test]
fn mp4_oversize_sample_over_64_mib_refused_on_open_without_reading() {
    struct CountedFile {
        file: std::fs::File,
        bytes: std::rc::Rc<std::cell::Cell<usize>>,
    }
    impl Read for CountedFile {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.file.read(buf)?;
            self.bytes.set(self.bytes.get() + n);
            Ok(n)
        }
    }
    impl Seek for CountedFile {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.file.seek(pos)
        }
    }

    let mut bytes = build_mp4_shaped(64, 48, 1, (1, 1), None);
    let mdat = bytes.windows(4).rposition(|w| w == b"mdat").unwrap() - 4;
    bytes[mdat..mdat + 4].copy_from_slice(&0u32.to_be_bytes());
    let stsz = bytes.windows(4).position(|w| w == b"stsz").unwrap() - 4;
    let big = 65u32 * 1024 * 1024;
    let const_sz = u32::from_be_bytes(bytes[stsz + 12..stsz + 16].try_into().unwrap());
    let sz_off = if const_sz == 0 { stsz + 20 } else { stsz + 12 };
    bytes[sz_off..sz_off + 4].copy_from_slice(&big.to_be_bytes());

    let dir = tempfile::tempdir().unwrap();
    let sparse_path = dir.path().join("sample-65m.mp4");
    std::fs::write(&sparse_path, &bytes).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&sparse_path)
        .unwrap()
        .set_len(bytes.len() as u64 + u64::from(big))
        .unwrap();

    let read = std::rc::Rc::new(std::cell::Cell::new(0));
    let err = Source::from_reader(CountedFile {
        file: std::fs::File::open(&sparse_path).unwrap(),
        bytes: read.clone(),
    })
    .err()
    .expect("65 MiB sample must be refused on open for playback");
    assert!(err.to_string().contains("64 MiB"), "{err}");
    assert!(
        read.get() < 64 * 1024,
        "opening read {} bytes (must refuse without reading the 65 MiB sample)",
        read.get()
    );

    // av keeps its behaviour (256 MiB input limit, no 64 MiB per-sample playback cap).
    let av_file = std::fs::File::open(&sparse_path).unwrap();
    assert!(media_play::mp4::Source::open(&av_file).is_ok());
}
