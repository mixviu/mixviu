// SPDX-License-Identifier: MIT OR Apache-2.0
use media_play::Source;
use media_play_wire::{
    Command, Event, Layout, PauseReason, Phase, PictureReader, SHM_FD, SeekMode, VERSION,
    write_line,
};
use media_webm::{Demuxer, Video, Writer};
use std::{
    fs::File,
    io::{BufRead, BufReader, Cursor, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, Command as Process, Stdio},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

const FILE: &[u8] = include_bytes!("../../../libraries/media/webm/tests/fixtures/rav1e.webm");

struct Helper {
    child: Child,
    events: Receiver<Event>,
    screen: PictureReader,
    deadline: Instant,
}

impl Helper {
    fn start(file: &std::path::Path) -> Self {
        let memory = tempfile::tempfile().unwrap();
        // SAFETY: this test owns the file. The helper is its only writer.
        let screen = unsafe {
            PictureReader::create(
                &memory,
                Layout::new(Layout::picture_bytes(64, 48).unwrap()).unwrap(),
            )
            .unwrap()
        };
        let backing = memory.as_raw_fd();
        let mut command = Process::new(env!("CARGO_BIN_EXE_av-play"));
        command
            .arg(file)
            .args(["--sound", "none", "--clock", "manual"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        // SAFETY: the child only makes async-signal-safe fd calls after fork.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(backing, SHM_FD) < 0 || libc::fcntl(SHM_FD, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            })
        };
        let mut child = command.spawn().unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let (send, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in reader.lines() {
                let line = line.unwrap();
                let event =
                    serde_json::from_str(&line).unwrap_or_else(|_| panic!("invalid event {line}"));
                if send.send(event).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            events,
            screen,
            deadline: Instant::now() + Duration::from_secs(3),
        }
    }

    fn send(&mut self, command: Command) {
        write_line(self.child.stdin.as_mut().unwrap(), &command).unwrap();
    }

    #[track_caller]
    fn wait_for(&self, predicate: impl Fn(&Event) -> bool) -> Event {
        let mut ignored = Vec::new();
        loop {
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            let event = self
                .events
                .recv_timeout(remaining)
                .unwrap_or_else(|error| panic!("{error} waiting for event after {ignored:?}"));
            if predicate(&event) {
                return event;
            }
            ignored.push(event);
        }
    }

    fn closes_in_one_second(&mut self) {
        drop(self.child.stdin.take());
        let until = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                return;
            }
            assert!(
                Instant::now() < until,
                "helper did not exit after stdin EOF"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn fixture(pictures: u64) -> tempfile::NamedTempFile {
    let input = Demuxer::new(FILE).unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let mut writer = Writer::new(
        File::options().write(true).open(output.path()).unwrap(),
        Video {
            width: 64,
            height: 48,
            codec_private: input.tracks[0].codec_private.to_vec(),
        },
        None,
    )
    .unwrap();
    writer
        .packet(1, 0, 40, true, input.packets()[0].data)
        .unwrap();
    writer
        .packet(1, 40, 40, false, input.packets()[1].data)
        .unwrap();
    for index in 2..pictures {
        writer
            .packet(1, 40 * index, 40, false, input.packets()[0].data)
            .unwrap();
    }
    writer.finish().unwrap();
    output
}

fn hash(bytes: impl Iterator<Item = u8>) -> u64 {
    bytes.fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    })
}

#[test]
fn manual_clock_events_and_picture_hashes() {
    let file = fixture(2);
    let mut helper = Helper::start(file.path());
    let ready = helper.wait_for(|event| matches!(event, Event::Ready { .. }));
    assert!(matches!(
        ready,
        Event::Ready {
            version: VERSION,
            width: 64,
            height: 48,
            display_width: 64,
            display_height: 48,
            rotation: 0,
            duration_ms: Some(80),
            ..
        }
    ));
    let Event::Frame { slot, pts_ns, .. } =
        helper.wait_for(|event| matches!(event, Event::Frame { .. }))
    else {
        unreachable!()
    };
    assert_eq!(pts_ns, 0);
    let mut bytes = vec![0; 64 * 48 * 3 / 2];
    helper.screen.copy(slot, &mut bytes).unwrap();
    let mut oracle = Source::from_reader(Cursor::new(FILE)).unwrap();
    let frame = oracle.seek_picture(0, 1).unwrap().unwrap();
    let mut offset = 0;
    for plane in frame.planes {
        let end = offset + plane.len();
        assert_eq!(
            hash(bytes[offset..end].iter().copied()),
            hash(plane.into_iter())
        );
        offset = end;
    }
    helper.send(Command::Release { slot });
    writeln!(helper.child.stdin.as_mut().unwrap(), "not JSON").unwrap();
    helper.wait_for(|event| matches!(event, Event::Error { .. }));
    helper.send(Command::Play);
    helper.wait_for(|event| {
        matches!(
            event,
            Event::State {
                phase: Phase::Playing,
                ..
            }
        )
    });
    helper.send(Command::Advance { ms: 40 });
    helper.send(Command::Pause {
        reason: PauseReason::User,
    });
    helper.wait_for(|event| {
        assert!(
            !matches!(event, Event::Frame { .. }),
            "unchanged picture was written"
        );
        matches!(
            event,
            Event::State {
                phase: Phase::Paused,
                position_ms: 40,
                ..
            }
        )
    });
    let paused = helper.screen.position().unwrap();
    assert_eq!(paused.position_ns, 40_000_000);
    assert!(!paused.playing);
    helper.send(Command::Advance { ms: 1000 });
    helper.send(Command::Play);
    helper.wait_for(|event| {
        matches!(
            event,
            Event::State {
                phase: Phase::Playing,
                position_ms: 40,
                ..
            }
        )
    });
    helper.send(Command::Advance { ms: 40 });
    helper.wait_for(|event| {
        matches!(
            event,
            Event::Ended {
                position_ms: 80,
                ..
            }
        )
    });
    helper.closes_in_one_second();
}

#[test]
fn eof_interrupts_exact_seek() {
    let file = fixture(3_000);
    let mut helper = Helper::start(file.path());
    helper.wait_for(|event| matches!(event, Event::Ready { .. }));
    helper.send(Command::Seek {
        ms: 110_000,
        mode: SeekMode::Exact,
        id: 1,
    });
    helper.wait_for(|event| {
        matches!(
            event,
            Event::State {
                phase: Phase::Seeking,
                ..
            }
        )
    });
    helper.closes_in_one_second();
    assert!(
        !helper
            .events
            .try_iter()
            .any(|event| matches!(event, Event::Seeked { .. }))
    );
}

fn mp4_fixture(with_sound: bool) -> tempfile::NamedTempFile {
    use craft_audio::aac;
    use craft_media::isobmff::{
        AvcConfig, Brand, Edit, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions,
    };
    use craft_video::h264::{
        ColorConfig, Encoder, EncoderConfig, PacketFormat, Preset, Profile, RateControl, YuvFrame,
    };
    const W: usize = 64;
    const H: usize = 48;
    const FPS: u32 = 30;
    const FRAMES: usize = 30;

    let mut cfg = EncoderConfig::new(W as u32, H as u32, FPS, 1);
    cfg.profile = Profile::High;
    cfg.preset = Preset::Speed;
    cfg.rate = RateControl::Crf(14.0);
    cfg.color = ColorConfig {
        primaries: 1,
        transfer: 1,
        matrix: 1,
        full_range: false,
    };
    cfg.keyint = 15;
    cfg.bframes = 2;
    cfg.scenecut = false;
    cfg.format = PacketFormat::LengthPrefixed;
    cfg.threads = 1;
    let mut enc = Encoder::new(cfg).unwrap();
    let avcc = AvcConfig::parse(&enc.avcc()).unwrap();
    let mut packets = Vec::new();
    let u = vec![128u8; (W / 2) * (H / 2)];
    let v = vec![128u8; (W / 2) * (H / 2)];
    for i in 0..FRAMES {
        let y = vec![(24 + i * 6) as u8; W * H];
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
    let mut min_offset = 0i64;
    for (dts, pkt) in packets.iter().enumerate() {
        min_offset = min_offset.min(pkt.pts - dts as i64);
    }
    let shift = (-min_offset) as u64;

    let mut opts = WriterOptions::new(Brand::Mp4);
    opts.movie_timescale = 48_000;
    let output = tempfile::NamedTempFile::new().unwrap();
    let mut writer = Mp4Writer::new(Cursor::new(Vec::new()), opts).unwrap();
    let mut video_cfg = TrackConfig::new(SampleEntry::avc(avcc, W as u16, H as u16), FPS);
    if shift > 0 {
        video_cfg.edits.push(Edit {
            segment_duration: 48_000,
            media_time: shift as i64,
            media_rate: 0x0001_0000,
        });
    }
    let vid = writer.add_track(video_cfg).unwrap();
    let audio = with_sound.then(|| {
        let mut aac_enc = aac::Encoder::new(aac::EncoderConfig::cbr(48_000, 2, 128_000)).unwrap();
        let mut pkts = Vec::new();
        for start in (0..48_000usize).step_by(aac::FRAME_LEN) {
            let len = (48_000 - start).min(aac::FRAME_LEN);
            let tone: Vec<f32> = (0..len)
                .map(|j| {
                    ((start + j) as f32 * std::f32::consts::TAU * 440.0 / 48_000.0).sin() * 0.2
                })
                .collect();
            pkts.extend(aac_enc.encode(&[&tone, &tone]));
        }
        pkts.extend(aac_enc.flush());
        let mut track = TrackConfig::new(
            SampleEntry::aac(aac_enc.audio_specific_config(), 2, 48_000),
            48_000,
        );
        track.edits.push(Edit {
            segment_duration: 48_000,
            media_time: i64::from(aac_enc.priming_samples()),
            media_rate: 0x0001_0000,
        });
        let aid = writer.add_track(track).unwrap();
        (aid, pkts)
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
    if let Some((aid, pkts)) = audio {
        for pkt in &pkts {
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
    let bytes = writer.finish_faststart().unwrap().into_inner();
    std::fs::write(output.path(), bytes).unwrap();
    output
}

fn frame_hash(frame: &media_play::DecodedFrame) -> Vec<u64> {
    frame
        .planes
        .iter()
        .map(|plane| hash(plane.iter().copied()))
        .collect()
}

fn shm_plane_hashes(screen: &PictureReader, slot: media_play_wire::Slot) -> Vec<u64> {
    let mut bytes = vec![0; 64 * 48 * 3 / 2];
    screen.copy(slot, &mut bytes).unwrap();
    let y = 64 * 48;
    let uv = 32 * 24;
    vec![
        hash(bytes[..y].iter().copied()),
        hash(bytes[y..y + uv].iter().copied()),
        hash(bytes[y + uv..y + 2 * uv].iter().copied()),
    ]
}

#[test]
fn mp4_with_bframes_plays_seeks_exact_and_keyframe() {
    let file = mp4_fixture(true);
    let mut helper = Helper::start(file.path());
    let ready = helper.wait_for(|event| matches!(event, Event::Ready { .. }));
    assert!(matches!(
        ready,
        Event::Ready {
            version: VERSION,
            width: 64,
            height: 48,
            display_width: 64,
            display_height: 48,
            rotation: 0,
            duration_ms: Some(1000),
            has_sound: true,
            ..
        }
    ));
    let Event::Frame { slot, pts_ns, .. } =
        helper.wait_for(|event| matches!(event, Event::Frame { .. }))
    else {
        unreachable!()
    };
    assert_eq!(pts_ns, 0);
    let mut oracle = Source::open(file.path()).unwrap();
    assert_eq!(
        shm_plane_hashes(&helper.screen, slot),
        frame_hash(&oracle.seek_picture(0, 1).unwrap().unwrap())
    );
    helper.send(Command::Release { slot });

    // Keyframe seek to 700 ms lands on sync sample at 500 ms.
    helper.send(Command::Seek {
        ms: 700,
        mode: SeekMode::Keyframe,
        id: 1,
    });
    let mut last_slot = None;
    let mut last_pts = None;
    loop {
        let ev = helper.wait_for(|_| true);
        match ev {
            Event::Frame { slot, pts_ns, .. } => {
                if let Some(prev) = last_slot.replace(slot) {
                    helper.send(Command::Release { slot: prev });
                }
                last_pts = Some(pts_ns);
            }
            Event::Seeked {
                id: 1,
                position_ms,
                exact,
            } => {
                assert_eq!(position_ms, 500);
                assert!(!exact);
                break;
            }
            _ => {}
        }
    }
    let slot = last_slot.take().unwrap();
    assert_eq!(last_pts, Some(500_000_000));
    assert_eq!(
        shm_plane_hashes(&helper.screen, slot),
        frame_hash(&oracle.seek_picture(500_000_000, 1).unwrap().unwrap())
    );
    helper.send(Command::Release { slot });

    // Exact seek to 700 ms lands on exact frame 21 (700 ms).
    helper.send(Command::Seek {
        ms: 700,
        mode: SeekMode::Exact,
        id: 2,
    });
    loop {
        let ev = helper.wait_for(|_| true);
        match ev {
            Event::Frame { slot, pts_ns, .. } => {
                if let Some(prev) = last_slot.replace(slot) {
                    helper.send(Command::Release { slot: prev });
                }
                last_pts = Some(pts_ns);
            }
            Event::Seeked {
                id: 2,
                position_ms,
                exact,
            } => {
                assert_eq!(position_ms, 700);
                assert!(exact);
                break;
            }
            _ => {}
        }
    }
    let slot = last_slot.take().unwrap();
    assert_eq!(last_pts, Some(700_000_000));
    assert_eq!(
        shm_plane_hashes(&helper.screen, slot),
        frame_hash(&oracle.seek_picture(700_000_000, 1).unwrap().unwrap())
    );
    helper.send(Command::Release { slot });

    // Play to end.
    helper.send(Command::Play);
    helper.wait_for(|event| {
        matches!(
            event,
            Event::State {
                phase: Phase::Playing,
                ..
            }
        )
    });
    for _ in 0..25 {
        helper.send(Command::Advance { ms: 20 });
    }
    loop {
        match helper.wait_for(|_| true) {
            Event::Frame { slot, .. } => helper.send(Command::Release { slot }),
            Event::Ended {
                position_ms: 1000,
                message: None,
            } => break,
            _ => {}
        }
    }
    helper.closes_in_one_second();
}

#[test]
fn mp4_hevc_is_refused_by_content_with_hint() {
    use craft_media::isobmff::{
        AvcConfig, Brand, FourCc, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions,
    };
    let dir = tempfile::tempdir().unwrap();
    // Misleading .mp4 name containing HEVC (hvc1).
    let path = dir.path().join("iphone.mp4");
    let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    let mut entry = SampleEntry::avc(AvcConfig::new(vec![], vec![], 4), 64, 48);
    entry.format = FourCc(*b"hvc1");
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
    std::fs::write(&path, w.finish_faststart().unwrap().into_inner()).unwrap();

    let mut child = Process::new(env!("CARGO_BIN_EXE_av-play"))
        .arg(&path)
        .args(["--sound", "none", "--frames", "none", "--clock", "manual"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _keep_stdin_open = child.stdin.take();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    let line = String::from_utf8(output.stdout).unwrap();
    let event: Event = serde_json::from_str(line.trim()).unwrap();
    match event {
        Event::Error { message, hint, .. } => {
            assert!(message.contains("HEVC"), "{message}");
            let hint = hint.expect("HEVC refusal must include ffmpeg hint");
            assert!(
                hint.contains("ffmpeg -i") && hint.contains("&& viewer"),
                "{hint}"
            );
        }
        other => panic!("expected Error, got {other:?}"),
    }
}
