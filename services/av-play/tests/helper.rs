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
