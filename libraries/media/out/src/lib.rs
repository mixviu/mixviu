// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded PCM playback on the default PipeWire sink. See the crate README.
use anyhow::{Result, anyhow, bail, ensure};
use pipewire::{self as pw, spa};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A cycle-granularity estimate, frozen while paused; frames use the input rate.
#[derive(Clone, Copy, Debug, Default)]
pub struct Clock {
    /// Lifetime monotonic position, including underrun silence.
    pub position_frames: u64,
    /// Incremented by flush. Map this epoch's origin to the seek target.
    pub epoch: u64,
    pub epoch_origin: u64,
    /// Ring + PipeWire queue + converter + nonnegative graph delay.
    pub latency_frames: u64,
    /// PipeWire CLOCK_MONOTONIC timestamp of the graph snapshot.
    pub timestamp_ns: i64,
    pub underrun_frames: u64,
    /// False until the first graph timing snapshot after open/flush.
    pub valid: bool,
}

struct State {
    ring: VecDeque<f32>,
    capacity: usize,
    channels: usize,
    submitted: u64,
    clock: Clock,
}

impl State {
    fn new(channels: usize, frames: usize) -> Self {
        Self {
            ring: VecDeque::with_capacity(channels * frames),
            capacity: channels * frames,
            channels,
            submitted: 0,
            clock: Clock::default(),
        }
    }

    fn push(&mut self, samples: &[f32]) -> usize {
        let n = samples.len().min(self.capacity - self.ring.len()) / self.channels * self.channels;
        self.ring.extend(&samples[..n]);
        n / self.channels
    }

    fn render(&mut self, bytes: &mut [u8]) -> usize {
        let samples = bytes.len() / (4 * self.channels) * self.channels;
        let missing = samples.saturating_sub(self.ring.len()) / self.channels;
        for dest in bytes[..samples * 4].chunks_exact_mut(4) {
            dest.copy_from_slice(&self.ring.pop_front().unwrap_or(0.0).to_ne_bytes());
        }
        let frames = samples / self.channels;
        self.submitted = self.submitted.saturating_add(frames as u64);
        self.clock.underrun_frames += missing as u64;
        frames
    }

    fn timing(&mut self, pending: u64, timestamp: i64) {
        let position = self
            .clock
            .epoch_origin
            .saturating_add(self.submitted.saturating_sub(pending));
        self.clock.position_frames = self.clock.position_frames.max(position);
        self.clock.latency_frames =
            pending.saturating_add((self.ring.len() / self.channels) as u64);
        self.clock.timestamp_ns = timestamp;
        self.clock.valid = true;
    }

    fn flush(&mut self) {
        self.ring.clear();
        self.submitted = 0;
        self.clock.epoch += 1;
        self.clock.epoch_origin = self.clock.position_frames;
        self.clock.latency_frames = 0;
        self.clock.valid = false;
    }
}

fn delay_frames(delay: i64, num: u32, denom: u32, rate: u32) -> u64 {
    if denom == 0 {
        return 0;
    }
    let n = delay.max(0) as u128 * num as u128 * rate as u128;
    n.div_ceil(denom as u128).min(u64::MAX as u128) as u64
}

enum Command {
    Active(bool),
    Flush,
    Close,
}
type Request = (Command, mpsc::SyncSender<Result<()>>);

/// Own from a player thread. Control methods synchronously acknowledge completion.
pub struct Output {
    state: Arc<Mutex<State>>,
    commands: mpsc::SyncSender<Request>,
    thread: Option<JoinHandle<()>>,
}

impl Output {
    /// Opens paused. Supports mono/stereo at 44.1/48 kHz; capacity is in frames.
    pub fn open(rate: u32, channels: usize, capacity_frames: usize) -> Result<Self> {
        ensure!([44100, 48000].contains(&rate), "unsupported PCM rate");
        ensure!([1, 2].contains(&channels), "unsupported PCM channels");
        ensure!(
            capacity_frames > 0 && capacity_frames <= rate as usize * 10,
            "capacity must be 1 frame..10 seconds"
        );
        let state = Arc::new(Mutex::new(State::new(channels, capacity_frames)));
        let (commands, receiver) = mpsc::sync_channel(1);
        let (ready, opened) = mpsc::sync_channel(1);
        let shared = state.clone();
        let thread = std::thread::Builder::new()
            .name("media-out".into())
            .spawn(move || {
                let result = serve(rate, channels, shared, receiver, &ready);
                if let Err(error) = result {
                    let _ = ready.try_send(Err(error));
                }
            })?;
        let mut output = Self {
            state,
            commands,
            thread: Some(thread),
        };
        match opened.recv_timeout(Duration::from_secs(6)) {
            Ok(Ok(())) => Ok(output),
            result => {
                // Disconnect requests before joining: the owner observes it within 5 ms.
                let (dummy, _) = mpsc::sync_channel(1);
                output.commands = dummy;
                if let Some(thread) = output.thread.take() {
                    let _ = thread.join();
                }
                match result {
                    Ok(Err(e)) => Err(e),
                    _ => bail!("PipeWire open timed out or owner exited"),
                }
            }
        }
    }

    /// Accepts whole interleaved frames, returns frames accepted (zero when full).
    pub fn write(&mut self, samples: &[f32]) -> Result<usize> {
        ensure!(
            !self.thread.as_ref().is_none_or(|t| t.is_finished()),
            "PipeWire owner exited"
        );
        let mut state = self.state.lock().unwrap();
        ensure!(
            samples.len().is_multiple_of(state.channels),
            "partial PCM frame"
        );
        Ok(state.push(samples))
    }

    pub fn clock(&self) -> Clock {
        self.state.lock().unwrap().clock
    }
    pub fn pause(&mut self) -> Result<()> {
        self.request(Command::Active(false))
    }
    pub fn resume(&mut self) -> Result<()> {
        self.request(Command::Active(true))
    }
    /// Discards ring and backend queues, starts a new epoch, and leaves paused.
    pub fn flush(&mut self) -> Result<()> {
        self.request(Command::Flush)
    }
    pub fn close(mut self) -> Result<()> {
        let result = self.request(Command::Close);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        result
    }

    fn request(&mut self, command: Command) -> Result<()> {
        let (sender, receiver) = mpsc::sync_channel(1);
        self.commands
            .send((command, sender))
            .map_err(|_| anyhow!("PipeWire owner exited"))?;
        receiver
            .recv_timeout(Duration::from_secs(6))
            .map_err(|_| anyhow!("PipeWire control failed"))?
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if self.thread.is_some() {
            let (dummy, _) = mpsc::sync_channel(1);
            self.commands = dummy;
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

fn serve(
    rate: u32,
    channels: usize,
    shared: Arc<Mutex<State>>,
    commands: mpsc::Receiver<Request>,
    ready: &mpsc::SyncSender<Result<()>>,
) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let stream = pw::stream::StreamRc::new(
        core,
        "media-out",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Playback",
            *pw::keys::MEDIA_ROLE => "Music",
        },
    )?;
    let _listener = stream
        .add_local_listener_with_user_data(shared.clone())
        .process(|stream, shared| {
            // SAFETY: this callback owns the dequeued buffer until it queues it below.
            // MAP_BUFFERS supplies writable mapped storage; no RT_PROCESS flag is used.
            unsafe {
                let raw = stream.dequeue_raw_buffer();
                if raw.is_null() {
                    return;
                }
                (*raw).size = 0;
                let buffer = (*raw).buffer;
                if !buffer.is_null() && (*buffer).n_datas > 0 && !(*buffer).datas.is_null() {
                    let data = &mut *(*buffer).datas;
                    if !data.data.is_null() && !data.chunk.is_null() {
                        let bytes = std::slice::from_raw_parts_mut(
                            data.data.cast::<u8>(),
                            data.maxsize as usize,
                        );
                        let mut state = shared.lock().unwrap();
                        let frames = state.render(bytes);
                        (*raw).size = frames as u64; // pw_time.queued is therefore in frames.
                        (*data.chunk).offset = 0;
                        (*data.chunk).stride = (4 * state.channels) as i32;
                        (*data.chunk).size = (frames * 4 * state.channels) as u32;
                    }
                }
                stream.queue_raw_buffer(raw);
            }
        })
        .register()?;
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(if cfg!(target_endian = "little") {
        spa::param::audio::AudioFormat::F32LE
    } else {
        spa::param::audio::AudioFormat::F32BE
    });
    info.set_rate(rate);
    info.set_channels(channels as u32);
    let mut positions = [0; spa::param::audio::MAX_CHANNELS];
    if channels == 1 {
        positions[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    } else {
        positions[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
        positions[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    }
    info.set_position(positions);
    let bytes = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa::sys::SPA_TYPE_OBJECT_Format,
            id: spa::sys::SPA_PARAM_EnumFormat,
            properties: info.into(),
        }),
    )
    .map_err(|e| anyhow!("audio format: {e:?}"))?
    .0
    .into_inner();
    stream.connect(
        spa::utils::Direction::Output,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::INACTIVE,
        &mut [spa::pod::Pod::from_bytes(&bytes).ok_or_else(|| anyhow!("bad audio format"))?],
    )?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut opened = false;
    let mut active = false;
    loop {
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(5)));
        match stream.state() {
            pw::stream::StreamState::Error(e) => bail!("PipeWire: {e}"),
            pw::stream::StreamState::Unconnected if opened => bail!("PipeWire disconnected"),
            pw::stream::StreamState::Paused if !opened => {
                ready.send(Ok(()))?;
                opened = true;
            }
            _ => {}
        }
        if !opened && Instant::now() >= deadline {
            bail!("PipeWire stream not ready");
        }
        if active && matches!(stream.state(), pw::stream::StreamState::Streaming) {
            // SAFETY: owned stream, writable full-size time struct. get_time_n includes
            // converter buffering omitted by the older safe wrapper at v0_3_34.
            let mut time: pw::sys::pw_time = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                pw::sys::pw_stream_get_time_n(
                    stream.as_raw_ptr(),
                    &mut time,
                    std::mem::size_of_val(&time),
                )
            };
            if rc >= 0 && time.rate.denom != 0 {
                let pending =
                    time.queued
                        .saturating_add(time.buffered)
                        .saturating_add(delay_frames(
                            time.delay,
                            time.rate.num,
                            time.rate.denom,
                            rate,
                        ));
                shared.lock().unwrap().timing(pending, time.now);
            }
        }
        match commands.try_recv() {
            Ok((command, reply)) => {
                let close = matches!(command, Command::Close);
                let result = match command {
                    Command::Active(value) => stream
                        .set_active(value)
                        .map(|()| {
                            active = value;
                        })
                        .map_err(Into::into),
                    Command::Flush => (|| {
                        stream.set_active(false)?;
                        active = false;
                        stream.flush(false)?;
                        shared.lock().unwrap().flush();
                        Ok(())
                    })(),
                    Command::Close => stream.disconnect().map_err(Into::into),
                };
                let _ = reply.send(result);
                if close {
                    return Ok(());
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_ring_wrap_and_underflow() {
        let mut s = State::new(2, 2);
        assert_eq!(s.push(&[1., 2., 3., 4., 5., 6.]), 2);
        let mut bytes = [0; 8];
        s.render(&mut bytes);
        assert_eq!(f32::from_ne_bytes(bytes[..4].try_into().unwrap()), 1.);
        assert_eq!(s.push(&[5., 6.]), 1);
        let mut bytes = [0; 24];
        s.render(&mut bytes);
        assert_eq!(f32::from_ne_bytes(bytes[..4].try_into().unwrap()), 3.);
        assert_eq!(f32::from_ne_bytes(bytes[8..12].try_into().unwrap()), 5.);
        assert_eq!(&bytes[16..], &[0; 8]);
        assert_eq!(s.clock.underrun_frames, 1);
        assert!(s.ring.capacity() >= s.capacity);
    }

    #[test]
    fn clock_delay_monotonic_and_seek_epoch() {
        assert_eq!(delay_frames(480, 1, 48000, 44100), 441);
        assert_eq!(delay_frames(-20, 1, 48000, 48000), 0);
        assert_eq!(delay_frames(1, 1, 48000, 44100), 1);
        let mut s = State::new(1, 8);
        s.submitted = 100;
        s.timing(20, 123);
        assert_eq!(s.clock.position_frames, 80);
        s.timing(40, 124);
        assert_eq!(s.clock.position_frames, 80);
        s.push(&[1., 2.]);
        s.flush();
        assert!(s.ring.is_empty());
        assert!(!s.clock.valid);
        assert_eq!(s.clock.epoch, 1);
        s.render(&mut [0; 16]);
        s.timing(1, 125);
        assert_eq!(s.clock.position_frames, 83);
        assert_eq!(s.clock.epoch_origin, 80);
    }

    #[test]
    fn real_stream_when_reachable() {
        let remote = std::env::var("PIPEWIRE_REMOTE").unwrap_or_else(|_| "pipewire-0".into());
        let path = if remote.starts_with('/') {
            std::path::PathBuf::from(remote)
        } else {
            let runtime =
                std::env::var("PIPEWIRE_RUNTIME_DIR").or_else(|_| std::env::var("XDG_RUNTIME_DIR"));
            let Ok(runtime) = runtime else {
                eprintln!("SKIP: no PipeWire runtime directory");
                return;
            };
            std::path::PathBuf::from(runtime).join(remote)
        };
        if let Err(e) = std::os::unix::net::UnixStream::connect(&path) {
            eprintln!("SKIP: PipeWire unreachable at {}: {e}", path.display());
            return;
        }
        let mut output =
            Output::open(48000, 2, 4800).expect("reachable PipeWire must open playback");
        output.pause().unwrap();
        output.flush().unwrap();
        output.close().unwrap(); // Never activate or play audio in automated tests.
    }
}
