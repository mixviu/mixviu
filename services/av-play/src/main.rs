// SPDX-License-Identifier: MIT OR Apache-2.0
use clap::{Parser, ValueEnum};
use media_play::{
    DecodedFrame, Result, Source, hint,
    player::{PictureSink, Player, SoundReading, SoundSink},
};
use media_play_wire::{
    Colour, Command, Event, Layout, PictureWriter, Position, SHM_FD, read_command, write_line,
};
use std::{
    fs::File,
    io::{self, Write},
    os::fd::{FromRawFd, RawFd},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver},
    },
    time::Duration,
};

const MS: u64 = 1_000_000;

#[derive(Parser)]
struct Args {
    file: PathBuf,
    /// Inherited read-write picture memory descriptor.
    #[arg(long, default_value_t = SHM_FD, value_parser = clap::value_parser!(i32).range(3..))]
    shm_fd: RawFd,
    #[arg(long, value_enum, default_value_t = Sound::Pipewire)]
    sound: Sound,
    #[arg(long, value_enum, default_value_t = Clock::Monotonic)]
    clock: Clock,
    #[arg(long, value_enum, default_value_t = Frames::Shared)]
    frames: Frames,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Sound {
    Pipewire,
    None,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Clock {
    Monotonic,
    Manual,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Frames {
    Shared,
    None,
}

struct Pictures<W> {
    writer: Option<PictureWriter>,
    stdout: W,
}

impl<W: Write> PictureSink for Pictures<W> {
    fn present(&mut self, pts_ns: u64, picture: &DecodedFrame) -> Result<bool> {
        let Some(writer) = self.writer.as_mut() else {
            return Ok(true);
        };
        let Some(slot) = writer.publish(picture.planes.each_ref().map(Vec::as_slice))? else {
            return Ok(false);
        };
        self.event(Event::Frame {
            slot,
            pts_ns: pts_ns.try_into()?,
            colour: Colour {
                primaries: picture.primaries,
                transfer: picture.transfer,
                matrix: picture.matrix,
                full_range: picture.full_range,
            },
        })?;
        Ok(true)
    }

    fn position(&mut self, position: Position) {
        if let Some(writer) = self.writer.as_mut() {
            writer.set_position(position);
        }
    }

    fn event(&mut self, event: Event) -> Result<()> {
        Ok(write_line(&mut self.stdout, &event)?)
    }
}

#[derive(Default)]
struct Pipewire(Option<media_out::Output>);

impl Pipewire {
    fn output(&mut self) -> Result<&mut media_out::Output> {
        self.0.as_mut().ok_or_else(|| "PipeWire is not open".into())
    }
}

impl SoundSink for Pipewire {
    fn open(&mut self, channels: usize) -> Result<bool> {
        if !media_out::reachable() {
            return Ok(false);
        }
        self.0 = Some(media_out::Output::open(48_000, channels, 24_000)?);
        Ok(true)
    }

    fn read(&self) -> SoundReading {
        let Some(output) = self.0.as_ref() else {
            return SoundReading::default();
        };
        let clock = output.clock();
        SoundReading {
            epoch: clock.epoch,
            frames: clock.position_frames.saturating_sub(clock.epoch_origin),
            monotonic_ns: clock.timestamp_ns.max(0) as u64,
            valid: clock.valid,
        }
    }

    fn write(&mut self, pcm: &[f32]) -> Result<usize> {
        Ok(self.output()?.write(pcm)?)
    }

    fn pause(&mut self) -> Result<()> {
        Ok(self.output()?.pause()?)
    }

    fn resume(&mut self) -> Result<()> {
        Ok(self.output()?.resume()?)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(self.output()?.flush()?)
    }

    fn disconnect(&mut self) {
        self.0 = None;
    }
}

struct Input {
    command: std::result::Result<Command, String>,
    seek: Option<u64>,
}

fn input() -> io::Result<(Receiver<Input>, Arc<AtomicU64>)> {
    let (send, receive) = mpsc::sync_channel(256);
    let latest = Arc::new(AtomicU64::new(0));
    let generation = latest.clone();
    std::thread::Builder::new()
        .name("av-play-input".into())
        .spawn(move || {
            let mut stdin = io::stdin().lock();
            loop {
                let command = match read_command(&mut stdin) {
                    Ok(Some(command)) => command,
                    Ok(None) => exit_from_input(0),
                    Err(error) => {
                        logging::debug::failure("av-play", &error);
                        exit_from_input(1);
                    }
                };
                let seek = matches!(command, Ok(Command::Seek { .. }))
                    .then(|| generation.fetch_add(1, Ordering::AcqRel) + 1);
                if send.try_send(Input { command, seek }).is_err() {
                    logging::debug::failure("av-play", &"control queue is full or closed");
                    exit_from_input(1);
                }
            }
        })?;
    Ok((receive, latest))
}

fn exit_from_input(code: i32) -> ! {
    // SAFETY: this helper is a child process with no persistent state. _exit
    // closes the device, pipes and mappings even if the player is inside a
    // decoder or blocked on stdout or on a sound backend control request.
    unsafe { libc::_exit(code) }
}

fn now(clock: Clock, manual_ns: u64) -> u64 {
    if clock == Clock::Manual {
        return manual_ns;
    }
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid clock and writable timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

fn open_source(args: &Args) -> Result<Source> {
    let file = File::open(&args.file)?;
    if !file.metadata()?.is_file() {
        return Err("video input must be a regular file".into());
    }
    Source::from_reader(io::BufReader::new(file))
}

fn run(args: &Args, receiver: &Receiver<Input>, latest: &AtomicU64) -> Result<()> {
    let source = open_source(args)?;
    let facts = Player::<_, Pipewire, Pictures<io::StdoutLock<'_>>>::facts(&source)?;
    let audio = if facts.has_sound && args.sound == Sound::Pipewire && args.clock != Clock::Manual {
        Some(open_source(args)?)
    } else {
        None
    };
    let writer = if args.frames == Frames::Shared {
        // Duplicate before taking ownership so an invalid fd is reported as
        // an ordinary error and Rust's standard descriptors stay untouched.
        // SAFETY: fcntl has no pointer arguments for F_DUPFD_CLOEXEC.
        let fd = unsafe { libc::fcntl(args.shm_fd, libc::F_DUPFD_CLOEXEC, 3) };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: fcntl produced a new owned fd. The parent must keep the
        // size fixed and grant this helper sole writer ownership.
        let writer = unsafe { PictureWriter::open(&File::from_raw_fd(fd))? };
        if writer.layout().slot_bytes() < Layout::picture_bytes(facts.width, facts.height)? {
            return Err("picture slots are too small for this video".into());
        }
        Some(writer)
    } else {
        None
    };
    let pictures = Pictures {
        writer,
        stdout: io::stdout().lock(),
    };
    let mut player = Player::new(source, audio, Pipewire::default(), pictures)?;
    let mut manual_ns = 0u64;
    let mut current_seek = 0;
    player.ready(now(args.clock, manual_ns))?;
    loop {
        let input = if player.busy() {
            receiver.try_recv()
        } else {
            receiver
                .recv_timeout(Duration::from_millis(2))
                .map_err(|error| match error {
                    mpsc::RecvTimeoutError::Timeout => mpsc::TryRecvError::Empty,
                    mpsc::RecvTimeoutError::Disconnected => mpsc::TryRecvError::Disconnected,
                })
        };
        if matches!(input, Err(mpsc::TryRecvError::Disconnected)) {
            // Nobody can stop this process any more.
            return Ok(());
        }
        let input = input.ok();
        if let Some(Input { command, seek }) = input {
            let time = now(args.clock, manual_ns);
            let result = match command {
                Ok(Command::Close) => return Ok(()),
                Ok(Command::Play) => player.play(time),
                Ok(Command::Pause { reason }) => player.pause(time, reason),
                Ok(Command::Seek { ms, mode, id }) => {
                    current_seek = seek.expect("seek generation");
                    if current_seek != latest.load(Ordering::Acquire) {
                        continue;
                    }
                    player.seek(time, ms.saturating_mul(MS), mode, id)
                }
                Ok(Command::Step { frames }) => player.step(time, frames),
                Ok(Command::Gain { level }) => player.gain(time, level),
                Ok(Command::Release { slot }) => {
                    let released = player
                        .pictures_mut()
                        .writer
                        .as_mut()
                        .ok_or_else(|| io::Error::other("picture output disabled"))
                        .and_then(|writer| writer.release(slot));
                    match released {
                        Err(error) => player.error(time, error.to_string()),
                        Ok(()) => Ok(()),
                    }
                }
                Ok(Command::Advance { ms }) if args.clock == Clock::Manual => {
                    manual_ns = manual_ns.saturating_add(ms.saturating_mul(MS));
                    Ok(())
                }
                Ok(Command::Advance { .. }) => {
                    player.error(time, "advance needs --clock manual".into())
                }
                Err(message) => player.error(time, message),
            };
            if let Err(error) = result {
                let hint = hint::playback(&args.file, &*error);
                player.fail(time, error.to_string(), hint)?;
            }
        }
        if current_seek == latest.load(Ordering::Acquire) {
            let time = now(args.clock, manual_ns);
            if let Err(error) = player.tick(time) {
                let hint = hint::playback(&args.file, &*error);
                player.fail(time, error.to_string(), hint)?;
            }
        }
    }
}

fn main() {
    let args = Args::parse();
    let _logging = logging::init(
        &logging::LogOpts {
            log_stderr: Some(logging::TriState::Always),
            ..Default::default()
        },
        &logging::StatsOpts::default(),
        logging::LogDefaults::gui("av-play"),
    );
    let result = input()
        .map_err(Into::into)
        .and_then(|(receiver, latest)| run(&args, &receiver, &latest));
    if let Err(error) = result {
        let _ = write_line(
            &mut io::stdout().lock(),
            &Event::Error {
                position_ms: 0,
                message: error.to_string(),
                hint: hint::playback(&args.file, &*error),
            },
        );
        logging::debug::failure("av-play", &error);
        std::process::exit(1);
    }
}
