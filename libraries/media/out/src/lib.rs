// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded PCM playback on the default PipeWire sink. See the crate README.
use anyhow::{Result, anyhow, bail, ensure};
use pipewire::{self as pw, spa};
use std::collections::VecDeque;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const OPEN_TIMEOUT: Duration = Duration::from_secs(6);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(6);
const CLOSE_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const DROP_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(100);
const PROBE_TIMEOUT: Duration = Duration::from_millis(100);

/// Checks whether the configured PipeWire Unix socket accepts a connection.
pub fn reachable() -> bool {
    let remote = PathBuf::from(
        std::env::var_os("PIPEWIRE_REMOTE")
            .filter(|remote| !remote.is_empty())
            .unwrap_or_else(|| "pipewire-0".into()),
    );
    let runtime =
        std::env::var_os("PIPEWIRE_RUNTIME_DIR").or_else(|| std::env::var_os("XDG_RUNTIME_DIR"));
    let path = if remote.is_absolute() {
        remote
    } else if let Some(runtime) = runtime.filter(|dir| !dir.is_empty()) {
        PathBuf::from(runtime).join(remote)
    } else {
        return false;
    };

    // A full Unix socket backlog can block connect. Keep at most one probe in flight.
    static PROBING: AtomicBool = AtomicBool::new(false);
    if PROBING.swap(true, Ordering::Relaxed) {
        return false;
    }
    let (send, result) = mpsc::channel();
    if std::thread::Builder::new()
        .name("media-out-probe".into())
        .spawn(move || {
            let connected = UnixStream::connect(path).is_ok();
            PROBING.store(false, Ordering::Relaxed);
            let _ = send.send(connected);
        })
        .is_err()
    {
        PROBING.store(false, Ordering::Relaxed);
        return false;
    }
    result.recv_timeout(PROBE_TIMEOUT).unwrap_or(false)
}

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

/// Bytes to fill: what the graph asks for this cycle, or the whole buffer when it does
/// not say. Filling more holds the sound and its clock back by that much.
fn fill_len(maxsize: usize, requested: u64, channels: usize) -> usize {
    match usize::try_from(requested) {
        Ok(0) | Err(_) => maxsize,
        Ok(frames) => frames.saturating_mul(4 * channels).min(maxsize),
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
    commands: Option<mpsc::SyncSender<Request>>,
    owner_done: mpsc::Receiver<()>,
    control_timeout: Duration,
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
        let (alive, owner_done) = mpsc::channel();
        let shared = state.clone();
        std::thread::Builder::new()
            .name("media-out".into())
            .spawn(move || {
                let result = serve(rate, channels, shared, receiver, &ready);
                if let Err(error) = result {
                    let _ = ready.try_send(Err(error));
                }
                drop(alive);
            })?;
        let output = Self {
            state,
            commands: Some(commands),
            owner_done,
            control_timeout: CONTROL_TIMEOUT,
        };
        match opened.recv_timeout(OPEN_TIMEOUT) {
            Ok(result) => result.map(|()| output),
            Err(_) => bail!("PipeWire open timed out or owner exited"),
        }
    }

    /// Accepts whole interleaved frames, returns frames accepted (zero when full).
    pub fn write(&mut self, samples: &[f32]) -> Result<usize> {
        self.live_commands()?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(
            samples.len().is_multiple_of(state.channels),
            "partial PCM frame"
        );
        Ok(state.push(samples))
    }

    /// Never `valid` once the output has failed or its owner has exited.
    pub fn clock(&self) -> Clock {
        if self.live_commands().is_err() {
            let mut clock = match self.state.try_lock() {
                Ok(state) => state.clock,
                Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner().clock,
                Err(std::sync::TryLockError::WouldBlock) => Clock::default(),
            };
            clock.valid = false;
            return clock;
        }
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clock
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
        // Eager argument evaluation ensures stop_owner runs even if request failed.
        result.and(self.stop_owner(CLOSE_SHUTDOWN_TIMEOUT))
    }

    fn live_commands(&self) -> Result<&mpsc::SyncSender<Request>> {
        let commands = self
            .commands
            .as_ref()
            .ok_or_else(|| anyhow!("PipeWire output failed; reopen the output"))?;
        ensure!(
            self.owner_done.try_recv() == Err(mpsc::TryRecvError::Empty),
            "PipeWire owner exited"
        );
        Ok(commands)
    }

    fn abandon(&mut self) {
        self.commands = None;
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ring
            .clear();
    }

    fn request(&mut self, command: Command) -> Result<()> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let sent = self.live_commands()?.try_send((command, sender));
        match sent {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => bail!("PipeWire control queue is full"),
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.abandon();
                bail!("PipeWire owner exited")
            }
        }
        match receiver.recv_timeout(self.control_timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.abandon();
                bail!("PipeWire control timed out; reopen the output")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // The owner may still be cleaning up: no later write may succeed.
                self.abandon();
                bail!("PipeWire owner exited")
            }
        }
    }

    fn stop_owner(&mut self, timeout: Duration) -> Result<()> {
        // The thread handle is detached. The owner drops its sender after PipeWire cleanup.
        if self.commands.take().is_some() {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ring
                .clear();
            ensure!(
                self.owner_done.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Disconnected),
                "PipeWire shutdown timed out"
            );
        }
        Ok(())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.stop_owner(DROP_SHUTDOWN_TIMEOUT);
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
                        let len = fill_len(bytes.len(), (*raw).requested, state.channels);
                        let frames = state.render(&mut bytes[..len]);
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
    use std::thread::JoinHandle;

    const TEST_CONTROL_TIMEOUT: Duration = Duration::from_millis(20);
    // Generous for a loaded machine; a call that waits for the owner never returns.
    const PROMPT: Duration = Duration::from_secs(5);

    fn fake_output(
        owner: impl FnOnce(mpsc::Receiver<Request>) + Send + 'static,
    ) -> (Output, JoinHandle<()>) {
        let (commands, receiver) = mpsc::sync_channel(1);
        let (alive, owner_done) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            owner(receiver);
            drop(alive);
        });
        (
            Output {
                state: Arc::new(Mutex::new(State::new(1, 8))),
                commands: Some(commands),
                owner_done,
                control_timeout: TEST_CONTROL_TIMEOUT,
            },
            thread,
        )
    }

    fn stalled_output() -> (Output, mpsc::Sender<()>, JoinHandle<()>) {
        let (release, wait) = mpsc::channel();
        let (output, thread) = fake_output(move |_commands| {
            let _ = wait.recv();
        });
        (output, release, thread)
    }

    #[test]
    fn stalled_control_requires_reopen() {
        let (mut output, release, thread) = stalled_output();
        output.state.lock().unwrap().clock.valid = true;
        assert!(output.clock().valid);
        let start = Instant::now();
        let error = output.pause().unwrap_err().to_string();
        assert!(error.contains("control timed out"), "{error}");
        assert!(!output.clock().valid);
        assert!(start.elapsed() >= TEST_CONTROL_TIMEOUT);
        assert!(start.elapsed() < PROMPT);

        let start = Instant::now();
        for error in [
            output.flush().unwrap_err(),
            output.write(&[0.]).unwrap_err(),
            output.close().unwrap_err(),
        ] {
            assert!(error.to_string().contains("reopen the output"), "{error}");
        }
        assert!(start.elapsed() < PROMPT);
        assert!(!thread.is_finished());
        drop(release);
        thread.join().unwrap();

        let (mut output, release, thread) = stalled_output();
        assert!(output.resume().is_err());
        let start = Instant::now();
        drop(output);
        assert!(start.elapsed() < PROMPT);
        assert!(!thread.is_finished());
        drop(release);
        thread.join().unwrap();
    }

    #[test]
    fn full_command_queue_returns_promptly() {
        let (mut output, release, thread) = stalled_output();
        let (reply, _answer) = mpsc::sync_channel(1);
        assert!(
            output
                .live_commands()
                .unwrap()
                .try_send((Command::Flush, reply))
                .is_ok()
        );
        let start = Instant::now();
        let error = output.pause().unwrap_err().to_string();
        assert!(error.contains("queue is full"), "{error}");
        assert!(start.elapsed() < PROMPT);

        let start = Instant::now();
        drop(output);
        assert!(start.elapsed() < PROMPT);
        assert!(!thread.is_finished());
        drop(release);
        thread.join().unwrap();
    }

    #[test]
    fn close_bounds_cleanup_after_acknowledgement() {
        let (release, wait) = mpsc::channel::<()>();
        let (mut output, thread) = fake_output(move |commands| {
            let (command, reply) = commands.recv().unwrap();
            assert!(matches!(command, Command::Close));
            reply.try_send(Ok(())).unwrap();
            let _ = wait.recv();
        });
        output.control_timeout = CONTROL_TIMEOUT;
        let start = Instant::now();
        let error = output.close().unwrap_err().to_string();
        assert!(error.contains("shutdown timed out"), "{error}");
        assert!(start.elapsed() < PROMPT);
        assert!(!thread.is_finished());
        drop(release);
        thread.join().unwrap();
    }

    #[test]
    fn exited_owner_returns_promptly() {
        let (mut output, thread) = fake_output(|_| {});
        output.state.lock().unwrap().clock.valid = true;
        thread.join().unwrap();
        assert!(!output.clock().valid);
        let start = Instant::now();
        for error in [
            output.pause().unwrap_err(),
            output.write(&[0.]).unwrap_err(),
            output.close().unwrap_err(),
        ] {
            assert_eq!(error.to_string(), "PipeWire owner exited");
        }
        assert!(start.elapsed() < PROMPT);
    }

    #[test]
    fn fills_only_what_the_graph_requests() {
        assert_eq!(fill_len(98_304, 1024, 2), 8192);
        assert_eq!(fill_len(98_304, 1024, 1), 4096);
        assert_eq!(fill_len(98_304, 0, 2), 98_304);
        assert_eq!(fill_len(98_304, 1 << 40, 2), 98_304);
        assert_eq!(fill_len(98_304, u64::MAX, 2), 98_304);

        let mut s = State::new(2, 8);
        assert_eq!(s.push(&[0.5; 16]), 8);
        let mut bytes = [0; 64];
        let len = fill_len(bytes.len(), 3, 2);
        assert_eq!(s.render(&mut bytes[..len]), 3);
        assert_eq!((s.submitted, s.ring.len()), (3, 10));
        assert_eq!(s.clock.underrun_frames, 0);
    }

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
    fn empty_runtime_directory_is_unreachable() {
        const CHILD: &str = "MEDIA_OUT_TEST_EMPTY_RUNTIME";
        if std::env::var_os(CHILD).is_some() {
            assert!(!reachable());
            return;
        }
        // Set PipeWire's environment in a child, away from the parallel live test.
        let dir = std::env::temp_dir().join(format!("media-out-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::empty_runtime_directory_is_unreachable"])
            .env(CHILD, "1")
            .env("PIPEWIRE_RUNTIME_DIR", &dir)
            .env_remove("PIPEWIRE_REMOTE")
            .output();
        std::fs::remove_dir(dir).unwrap();
        let result = result.unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
    }

    #[test]
    fn poisoned_lock_does_not_panic_write_or_clock() {
        let (mut output, release, thread) = stalled_output();
        output.state.lock().unwrap().clock.valid = true;
        let poisoned = output.state.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.lock().unwrap();
            panic!("intentional poison");
        })
        .join();
        assert!(output.state.is_poisoned());
        assert!(output.clock().valid);
        assert_eq!(output.write(&[0.25]).unwrap(), 1);
        drop(release);
        thread.join().unwrap();
        assert!(!output.clock().valid);
        assert_eq!(
            output.write(&[0.25]).unwrap_err().to_string(),
            "PipeWire owner exited"
        );
    }

    #[test]
    fn timed_out_output_clears_buffered_audio() {
        let (mut output, release, thread) = stalled_output();
        assert_eq!(output.write(&[0.5, -0.5, 0.25, -0.25]).unwrap(), 4);
        assert_eq!(output.state.lock().unwrap().ring.len(), 4);
        assert!(
            output
                .pause()
                .unwrap_err()
                .to_string()
                .contains("control timed out")
        );
        let mut state = output.state.lock().unwrap();
        assert!(state.ring.is_empty());
        let mut bytes = [0xff; 16];
        state.render(&mut bytes);
        assert_eq!(bytes, [0; 16]);
        drop(state);
        drop(release);
        thread.join().unwrap();
    }

    #[test]
    fn close_allows_busy_shutdown_past_drop_timeout() {
        let (mut output, thread) = fake_output(move |commands| {
            let (command, reply) = commands.recv().unwrap();
            assert!(matches!(command, Command::Close));
            reply.try_send(Ok(())).unwrap();
            std::thread::sleep(DROP_SHUTDOWN_TIMEOUT + Duration::from_millis(80));
        });
        output.control_timeout = CONTROL_TIMEOUT;
        output.close().unwrap();
        thread.join().unwrap();
    }

    #[test]
    fn real_stream_when_reachable() {
        if !reachable() {
            eprintln!("SKIP: PipeWire socket unreachable");
            return;
        }
        let mut output =
            Output::open(48000, 2, 4800).expect("reachable PipeWire must open playback");
        output.pause().unwrap();
        output.flush().unwrap();
        output.close().unwrap(); // Never activate or play audio in automated tests.
    }
}
