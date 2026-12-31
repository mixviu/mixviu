// SPDX-License-Identifier: MIT OR Apache-2.0
//! Viewer helper protocol. Control times are milliseconds. Picture and clock
//! timestamps use nanoseconds. The clock uses the host's CLOCK_MONOTONIC.

mod memory;

pub use memory::{Layout, PictureReader, PictureWriter, Position, SLOT_COUNT};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Write};

pub const VERSION: u32 = 2;
pub const MAX_COMMAND_BYTES: usize = 4096;
/// Descriptor chosen by the caller unless it supplies --shm-fd.
pub const SHM_FD: i32 = 3;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeekMode {
    #[default]
    Auto,
    Exact,
    Keyframe,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    User,
    Hidden,
    Other,
    Stall,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Ready,
    Playing,
    Paused,
    Seeking,
    Ended,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundStatus {
    Ok,
    None,
    Unavailable,
    Lost,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Slot {
    pub slot: u8,
    pub serial: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Colour {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    Play,
    Pause {
        #[serde(default = "user_pause")]
        reason: PauseReason,
    },
    Seek {
        ms: u64,
        #[serde(default)]
        mode: SeekMode,
        #[serde(default)]
        id: u64,
    },
    Step {
        frames: i32,
    },
    Gain {
        level: f32,
    },
    Release {
        #[serde(flatten)]
        slot: Slot,
    },
    Close,
    /// Only accepted with --clock manual. Advances a synthetic monotonic clock.
    Advance {
        ms: u64,
    },
}

fn user_pause() -> PauseReason {
    PauseReason::User
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Ready {
        version: u32,
        width: u32,
        height: u32,
        display_width: u32,
        display_height: u32,
        rotation: u8,
        duration_ms: Option<u64>,
        fps: Option<f64>,
        has_sound: bool,
    },
    Frame {
        #[serde(flatten)]
        slot: Slot,
        pts_ns: i64,
        colour: Colour,
    },
    State {
        phase: Phase,
        position_ms: u64,
        reason: Option<PauseReason>,
        dropped_frames: u64,
    },
    Seeked {
        id: u64,
        position_ms: u64,
        exact: bool,
    },
    Sound {
        status: SoundStatus,
        position_ms: u64,
        message: Option<String>,
    },
    Ended {
        position_ms: u64,
        message: Option<String>,
    },
    Error {
        position_ms: u64,
        message: String,
        hint: Option<String>,
    },
}

/// Reads through an overlong or invalid line so the next command still works.
/// An incomplete final line is discarded on EOF.
pub fn read_command(reader: &mut impl BufRead) -> io::Result<Option<Result<Command, String>>> {
    let mut line = Vec::new();
    let mut overlong = false;
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            return Ok(None);
        }
        let newline = bytes.iter().position(|&byte| byte == b'\n');
        let len = newline.map_or(bytes.len(), |index| index + 1);
        overlong |= line.len() + len > MAX_COMMAND_BYTES;
        if !overlong {
            line.extend_from_slice(&bytes[..len]);
        }
        reader.consume(len);
        if newline.is_some() {
            return Ok(Some(if overlong {
                Err("command line exceeds 4096 bytes".into())
            } else {
                serde_json::from_slice(&line).map_err(|error| error.to_string())
            }));
        }
    }
}

pub fn write_line(writer: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, message)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_and_bad_lines() {
        let slot = Slot { slot: 1, serial: 2 };
        let commands = [
            Command::Play,
            Command::Pause {
                reason: PauseReason::Hidden,
            },
            Command::Seek {
                ms: 20,
                mode: SeekMode::Auto,
                id: 3,
            },
            Command::Step { frames: -1 },
            Command::Gain { level: 0.5 },
            Command::Release { slot },
            Command::Advance { ms: 42 },
            Command::Close,
        ];
        let mut bytes = b"{bad}\n{\"cmd\":\"unknown\"}\n".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', MAX_COMMAND_BYTES));
        bytes.push(b'\n');
        for command in &commands {
            write_line(&mut bytes, command).unwrap();
        }
        let mut input = bytes.as_slice();
        for _ in 0..3 {
            assert!(read_command(&mut input).unwrap().unwrap().is_err());
        }
        for command in commands {
            assert_eq!(read_command(&mut input).unwrap(), Some(Ok(command)));
        }
        assert_eq!(read_command(&mut input).unwrap(), None);
    }

    #[test]
    fn events() {
        let events = [
            Event::Ready {
                version: VERSION,
                width: 640,
                height: 480,
                display_width: 854,
                display_height: 480,
                rotation: 1,
                duration_ms: Some(2000),
                fps: Some(30.0),
                has_sound: true,
            },
            Event::Frame {
                slot: Slot { slot: 1, serial: 2 },
                pts_ns: 30_000_000,
                colour: Colour {
                    primaries: 1,
                    transfer: 1,
                    matrix: 1,
                    full_range: false,
                },
            },
            Event::State {
                phase: Phase::Paused,
                position_ms: 30,
                reason: Some(PauseReason::User),
                dropped_frames: 1,
            },
            Event::Seeked {
                id: 3,
                position_ms: 600,
                exact: true,
            },
            Event::Sound {
                status: SoundStatus::Lost,
                position_ms: 600,
                message: None,
            },
            Event::Ended {
                position_ms: 2000,
                message: None,
            },
            Event::Error {
                position_ms: 2000,
                message: "bad line".into(),
                hint: None,
            },
        ];
        for event in events {
            let mut bytes = Vec::new();
            write_line(&mut bytes, &event).unwrap();
            assert_eq!(serde_json::from_slice::<Event>(&bytes).unwrap(), event);
        }
    }

    #[test]
    fn memory_bounds_ownership_and_position() {
        let file = tempfile::tempfile().unwrap();
        // SAFETY: this test owns the file and changes the length before mapping.
        unsafe {
            assert!(PictureWriter::open(&file).is_err());
            let reader = PictureReader::create(&file, Layout::new(6).unwrap()).unwrap();
            let mut writer = PictureWriter::open(&file).unwrap();
            let planes: [&[u8]; 3] = [&[1, 2, 3, 4], &[5], &[6]];
            let first = writer.publish(planes).unwrap().unwrap();
            for _ in 1..SLOT_COUNT {
                assert!(writer.publish(planes).unwrap().is_some());
            }
            assert!(writer.publish(planes).unwrap().is_none());
            assert!(reader.copy(first, &mut [0; 7]).is_err());
            let mut pixels = [0; 6];
            reader.copy(first, &mut pixels).unwrap();
            assert_eq!(pixels, [1, 2, 3, 4, 5, 6]);
            writer.release(first).unwrap();
            let next = writer.publish(planes).unwrap().unwrap();
            assert_eq!(first.slot, next.slot);
            assert!(writer.release(first).is_err());
            let position = Position {
                position_ns: 123,
                monotonic_ns: 456,
                playing: true,
            };
            writer.set_position(position);
            assert_eq!(reader.position(), Some(position));
        }
    }

    #[test]
    fn concurrent_position_snapshots_never_mix_writes() {
        let file = tempfile::tempfile().unwrap();
        // SAFETY: both sides use the protocol and the file stays the same size.
        let reader = unsafe { PictureReader::create(&file, Layout::new(6).unwrap()).unwrap() };
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut writer = unsafe { PictureWriter::open(&file).unwrap() };
                for ns in 1..50_000 {
                    writer.set_position(Position {
                        position_ns: ns,
                        monotonic_ns: ns * 2,
                        playing: ns % 2 == 1,
                    });
                }
            });
            for _ in 0..50_000 {
                if let Some(sample) = reader.position() {
                    assert_eq!(sample.monotonic_ns, sample.position_ns * 2);
                    assert_eq!(sample.playing, sample.position_ns % 2 == 1);
                }
            }
        });
    }
}
