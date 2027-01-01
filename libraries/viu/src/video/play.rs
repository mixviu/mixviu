// SPDX-License-Identifier: MIT OR Apache-2.0
//! `video` control and helper process lifecycle (`av-play`).
//!
//! `viu` owns the shared memory file and the helper's stdin/stdout pipes.
//! Starting, reading from, writing to and ending the helper never block the
//! paint thread. At most one active player exists per window.

use media_av1::DecodedFrame;
use media_play_wire::{
    Command, Event, Layout, PauseReason, Phase as WirePhase, PictureReader, Position, SHM_FD,
    SeekMode, SoundStatus, VERSION, write_line,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::File,
    io::{self, BufRead, BufReader, Read},
    os::fd::{AsRawFd, FromRawFd},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command as Process, Stdio},
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_SOURCE_BYTES: usize = 4096;
const MAX_EMPTY_TEXT_BYTES: usize = 4096;
const MAX_EVENT_LINE_BYTES: usize = 64 * 1024;
const MAX_STDERR_BYTES: usize = 4096;
const DEFAULT_SLOT_WIDTH: u32 = 3840;
const DEFAULT_SLOT_HEIGHT: u32 = 2160;
const MAX_SLOT_WIDTH: u32 = 8192;
const MAX_SLOT_HEIGHT: u32 = 4320;
const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_GRACE: Duration = Duration::from_millis(300);

const ALLOWED_FIELDS: &[&str] = &[
    "source",
    "token",
    "autoplay",
    "fit",
    "colour",
    "controls",
    "enabled",
    "empty_text",
];

pub const ACTIONS: &[&str] = &[
    "ready",
    "playing",
    "paused",
    "seeking",
    "seeked",
    "ended",
    "sound",
    "error",
    "toggle",
    "seek",
    "fullscreen",
    "mute",
];

/// Held while one player takes over from the others, and while one is stopped.
static TAKE_OVER: Mutex<()> = Mutex::new(());
static ACTIVE_PLAYERS: LazyLock<Mutex<Vec<Weak<Session>>>> = LazyLock::new(Default::default);
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub(crate) struct HelperSpec {
    pub program: PathBuf,
    pub prefix_args: Vec<String>,
}

/// Resolve `av-play` strictly beside the running executable, never on `PATH`.
pub fn resolve_helper_beside(executable: &Path) -> Option<PathBuf> {
    executable.parent().map(|dir| dir.join("av-play"))
}

fn default_helper_spec() -> Result<HelperSpec, (String, String)> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(exe) = std::env::var_os("MIX_TEST_AV_PLAY_EXE") {
        let mut prefix_args = Vec::new();
        if let Some(arg) = std::env::var_os("MIX_TEST_AV_PLAY_ARG") {
            let arg = arg.to_string_lossy().into_owned();
            if !arg.is_empty() {
                prefix_args.push(arg);
            }
        }
        return Ok(HelperSpec {
            program: PathBuf::from(exe),
            prefix_args,
        });
    }
    let exe = std::env::current_exe().map_err(|error| {
        (
            format!("Cannot locate viu executable to start av-play: {error}"),
            "Reinstall viu and av-play together in the same directory".to_owned(),
        )
    })?;
    let program = resolve_helper_beside(&exe).ok_or_else(|| {
        (
            format!("Cannot locate av-play beside {}", exe.display()),
            "Install av-play in the same directory as viu".to_owned(),
        )
    })?;
    Ok(HelperSpec {
        program,
        prefix_args: Vec::new(),
    })
}

pub fn validate(value: &Value) -> Result<(), String> {
    let Some(object) = value.as_object() else {
        return Err(
            "video value must be an object with fields source, token, autoplay, fit, colour, controls, enabled, empty_text"
                .into(),
        );
    };
    for key in object.keys() {
        if !ALLOWED_FIELDS.contains(&key.as_str()) {
            return Err(format!(
                "unknown video field '{key}'; allowed fields are: {}",
                ALLOWED_FIELDS.join(", ")
            ));
        }
    }
    match value.get("source") {
        Some(Value::Null) => {}
        Some(Value::String(path)) if path.is_empty() => {}
        Some(Value::String(path))
            if path.len() <= MAX_SOURCE_BYTES && path.starts_with('/') && !path.contains('\0') => {}
        _ => {
            return Err(
                "video source must be an absolute file path (at most 4096 bytes), empty string, or null"
                    .into(),
            );
        }
    }
    if value.get("token").and_then(crate::widgets::whole).is_none() {
        return Err("video token must be a nonnegative whole number".into());
    }
    if !value.get("autoplay").is_some_and(Value::is_boolean) {
        return Err("video autoplay must be a boolean (true or false)".into());
    }
    if !value
        .get("fit")
        .and_then(Value::as_str)
        .is_some_and(|fit| ["fill", "fit", "centre", "tile", "stretch"].contains(&fit))
    {
        return Err("video fit must be one of fill, fit, centre, tile, stretch".into());
    }
    let colour_ok = match value.get("colour") {
        Some(Value::String(token)) => {
            matches!(
                token.as_str(),
                "design.canvas" | "design.dock" | "design.base"
            )
        }
        Some(Value::Array(rgb)) => {
            rgb.len() == 3
                && rgb
                    .iter()
                    .all(|v| crate::widgets::whole(v).is_some_and(|n| n <= 255))
        }
        _ => false,
    };
    if !colour_ok {
        return Err(
            "video colour must be design.canvas, design.dock, design.base, or an RGB triple [0..255, 0..255, 0..255]"
                .into(),
        );
    }
    if !value.get("controls").is_some_and(Value::is_boolean) {
        return Err("video controls must be a boolean (true or false)".into());
    }
    if !value.get("enabled").is_some_and(Value::is_boolean) {
        return Err("video enabled must be a boolean (true or false)".into());
    }
    if !value
        .get("empty_text")
        .and_then(Value::as_str)
        .is_some_and(|text| text.len() <= MAX_EMPTY_TEXT_BYTES)
    {
        return Err("video empty_text must be a string of at most 4096 bytes".into());
    }
    Ok(())
}

pub fn admit(current: &Value, action: &str, payload: &Value) -> Result<(), String> {
    if !ACTIONS.contains(&action) {
        return Err(format!(
            "unknown video action '{action}'; allowed actions are: {}",
            ACTIONS.join(", ")
        ));
    }
    let gesture = matches!(action, "toggle" | "seek" | "fullscreen" | "mute");
    if gesture && current["enabled"] != true {
        return Err("DISABLED".into());
    }
    if !payload.is_object() || crate::widgets::whole(&payload["position_ms"]).is_none() {
        return Err("video intent requires an object with nonnegative integer position_ms".into());
    }
    match action {
        "seek" => {
            if crate::widgets::whole(&payload["ms"]).is_none() {
                return Err("video seek intent requires nonnegative integer ms".into());
            }
            if !payload["mode"].is_null()
                && !matches!(
                    payload["mode"].as_str(),
                    Some("auto" | "exact" | "keyframe")
                )
            {
                return Err("video seek mode must be auto, exact, or keyframe".into());
            }
        }
        "mute" => {
            if !payload["on"].is_boolean() {
                return Err("video mute intent requires boolean on".into());
            }
        }
        "paused" => {
            if !matches!(
                payload["reason"].as_str(),
                Some("user" | "hidden" | "other" | "stall")
            ) {
                return Err(
                    "video paused intent requires reason user, hidden, other, or stall".into(),
                );
            }
        }
        "seeked" => {
            if !payload["exact"].is_boolean() {
                return Err("video seeked intent requires boolean exact".into());
            }
        }
        "sound" => {
            if !matches!(
                payload["status"].as_str(),
                Some("ok" | "none" | "unavailable" | "lost")
            ) {
                return Err(
                    "video sound intent requires status ok, none, unavailable, or lost".into(),
                );
            }
        }
        "error" => {
            if !payload["message"].is_string() {
                return Err("video error intent requires string message".into());
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Phase {
    #[default]
    None,
    Opening,
    Ready,
    Playing,
    Paused,
    Seeking,
    Ended,
    Error,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Opening => "opening",
            Self::Ready => "ready",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Seeking => "seeking",
            Self::Ended => "ended",
            Self::Error => "error",
        }
    }
}

fn sound_str(status: SoundStatus) -> &'static str {
    match status {
        SoundStatus::Ok => "ok",
        SoundStatus::None => "none",
        SoundStatus::Unavailable => "unavailable",
        SoundStatus::Lost => "lost",
    }
}

fn pause_reason_str(reason: PauseReason) -> &'static str {
    match reason {
        PauseReason::User => "user",
        PauseReason::Hidden => "hidden",
        PauseReason::Other => "other",
        PauseReason::Stall => "stall",
    }
}

fn monotonic_now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid clock id and writable timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec.max(0) as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec.max(0) as u64)
}

fn create_shm_file() -> io::Result<File> {
    // SAFETY: valid NUL-terminated name and MFD_CLOEXEC flag.
    let fd = unsafe { libc::memfd_create(c"viu-video".as_ptr(), libc::MFD_CLOEXEC) };
    if fd >= 0 {
        // SAFETY: memfd_create returned a fresh owned file descriptor.
        return Ok(unsafe { File::from_raw_fd(fd) });
    }
    Err(io::Error::last_os_error())
}

/// More than a helper that still reads can have waiting.
const MAX_QUEUED_COMMANDS: usize = 256;
/// More than a window can leave unread; only a broken helper gets there.
const MAX_QUEUED_EVENTS: usize = 256;

fn read_bounded_line(
    reader: &mut impl BufRead,
    limit: usize,
) -> io::Result<Option<Result<Vec<u8>, &'static str>>> {
    let mut line = Vec::new();
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            return Ok((!line.is_empty()).then_some(Ok(line)));
        }
        let newline = bytes.iter().position(|&b| b == b'\n');
        let take = newline.map_or(bytes.len(), |index| index + 1);
        if line.len() + take > limit {
            // Say so at once: the rest of the line may never come.
            return Ok(Some(Err("video helper sent an overlong line")));
        }
        line.extend_from_slice(&bytes[..take]);
        reader.consume(take);
        if newline.is_some() {
            return Ok(Some(Ok(line)));
        }
    }
}

#[derive(Clone, Debug)]
struct ErrorInfo {
    message: String,
    hint: String,
}

#[derive(Default)]
struct SessionState {
    phase: Phase,
    last_position_ms: u64,
    duration_ms: Option<u64>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<f64>,
    has_sound: bool,
    sound: Option<SoundStatus>,
    sound_message: Option<String>,
    dropped_frames: u64,
    last_pause_reason: Option<PauseReason>,
    error: Option<ErrorInfo>,
    error_emitted: bool,
    ready: bool,
    /// Whether the film should run whenever its window shows. `play` and
    /// autoplay set it; `pause`, the end and another player clear it.
    want_play: bool,
    /// Who cleared it, for the reason of a late pause.
    halted_by: Option<PauseReason>,
    hidden: bool,
    volume: f32,
    muted: bool,
    frame: Option<Arc<DecodedFrame>>,
    reader: Option<Arc<PictureReader>>,
    events: VecDeque<crate::widgets::Intent>,
    wake: Option<crate::runtime::Wake>,
    repaint_ctx: Option<(egui::Context, egui::ViewportId)>,
    cmd_tx: Option<mpsc::SyncSender<Command>>,
    #[cfg(any(test, feature = "test-support"))]
    child_pid: Option<u32>,
}

impl SessionState {
    fn current_position_ms(&self) -> u64 {
        if self.phase == Phase::Error {
            // The helper may have died with its clock still running.
            return self.last_position_ms;
        }
        let pos = self
            .reader
            .as_ref()
            .and_then(|reader| reader.position())
            .map(|sample: Position| {
                let ns = if sample.playing {
                    let now = monotonic_now_ns();
                    sample
                        .position_ns
                        .saturating_add(now.saturating_sub(sample.monotonic_ns))
                } else {
                    sample.position_ns
                };
                ns / 1_000_000
            })
            .unwrap_or(self.last_position_ms);
        if let Some(duration) = self.duration_ms {
            pos.min(duration)
        } else {
            pos
        }
    }

    fn push_event(&mut self, id: &str, action: &str, value: Value) {
        if self.events.len() >= MAX_QUEUED_EVENTS {
            let oldest = self.events.iter().position(|e| e.action != "error");
            self.events.remove(oldest.unwrap_or(0));
        }
        self.events.push_back(crate::widgets::Intent {
            id: id.into(),
            action: action.into(),
            value,
        });
        self.wake_host();
    }

    fn wake_host(&self) {
        if let Some(wake) = &self.wake {
            wake();
        }
        if let Some((ctx, viewport)) = &self.repaint_ctx {
            ctx.request_repaint_of(*viewport);
        }
    }

    fn record_error_once(&mut self, id: &str, position_ms: u64, message: String, hint: String) {
        if self.error_emitted {
            return;
        }
        self.error_emitted = true;
        self.phase = Phase::Error;
        self.last_position_ms = position_ms;
        self.error = Some(ErrorInfo {
            message: message.clone(),
            hint: hint.clone(),
        });
        self.push_event(
            id,
            "error",
            json!({
                "position_ms": position_ms,
                "message": message,
                "hint": hint,
            }),
        );
    }

    /// A helper that is there but takes no command has failed, and that is
    /// said: a pause that got lost must not look like one that worked.
    fn send_command(&mut self, id: &str, command: Command) -> bool {
        if self.error_emitted {
            return false;
        }
        let Some(tx) = &self.cmd_tx else {
            return false;
        };
        if tx.try_send(command).is_ok() {
            return true;
        }
        let position_ms = self.current_position_ms();
        self.record_error_once(
            id,
            position_ms,
            "Video helper no longer takes commands".into(),
            "Play again to retry".into(),
        );
        false
    }

    /// Like `send_command`, for what a failed film can take without harm.
    fn tell(&mut self, id: &str, command: Command) -> Result<(), String> {
        if self.error_emitted || self.send_command(id, command) {
            Ok(())
        } else {
            Err("video helper is no longer running; call play again to retry".into())
        }
    }

    /// The one rule for running: the helper plays when that is wanted and the
    /// window shows. Its reports are late, so this runs after every change;
    /// asking twice does no harm.
    fn settle(&mut self, id: &str) {
        if !self.ready || self.error_emitted {
            return;
        }
        // A helper that waits for its own decoder goes on by itself.
        let stalled =
            self.phase == Phase::Paused && self.last_pause_reason == Some(PauseReason::Stall);
        match self.phase {
            Phase::Playing if !self.want_play || self.hidden => {
                let reason = if self.want_play {
                    PauseReason::Hidden
                } else {
                    self.halted_by.unwrap_or(PauseReason::User)
                };
                self.send_command(id, Command::Pause { reason });
            }
            Phase::Ready | Phase::Paused | Phase::Ended
                if self.want_play && !self.hidden && !stalled =>
            {
                self.send_command(id, Command::Play);
            }
            _ => {}
        }
    }
}

struct Session {
    session_id: u64,
    control_id: String,
    source: PathBuf,
    stopped: AtomicBool,
    state: Mutex<SessionState>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Session {
    #[allow(clippy::too_many_arguments)]
    fn start(
        control_id: String,
        source: PathBuf,
        autoplay: bool,
        volume: f32,
        muted: bool,
        hidden: bool,
        previous_frame: Option<Arc<DecodedFrame>>,
        helper_override: Option<HelperSpec>,
        ready_timeout: Duration,
        wake: Option<crate::runtime::Wake>,
        repaint_ctx: Option<(egui::Context, egui::ViewportId)>,
    ) -> Arc<Self> {
        let session = Arc::new(Self {
            session_id: NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
            control_id,
            source,
            stopped: AtomicBool::new(false),
            state: Mutex::new(SessionState {
                phase: Phase::Opening,
                want_play: autoplay,
                hidden,
                volume,
                muted,
                frame: previous_frame,
                wake,
                repaint_ctx,
                ..Default::default()
            }),
            worker: Mutex::new(None),
        });
        register_active(&session);
        let run_session = session.clone();
        let handle = thread::Builder::new()
            .name("viu-video-run".into())
            .spawn(move || run_session.run(helper_override, ready_timeout))
            .ok();
        if let Some(handle) = handle {
            *session.worker.lock().unwrap() = Some(handle);
        } else {
            let mut s = session.state.lock().unwrap();
            let pos = s.current_position_ms();
            s.record_error_once(
                &session.control_id,
                pos,
                "Could not start background thread for video helper".into(),
                "Close unused applications and try playing again".into(),
            );
        }
        session
    }

    fn stop(&self) {
        // After this, nothing this player still says can reach the others, and
        // nothing but `Close` can reach its helper.
        let _turn = TAKE_OVER.lock().unwrap();
        let mut state = self.state.lock().unwrap();
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(tx) = state.cmd_tx.take() {
            let _ = tx.try_send(Command::Close);
            drop(tx);
        }
    }

    /// Stopped or failed: no later report may change what the script sees.
    fn is_over(&self, state: &SessionState) -> bool {
        state.error_emitted || self.stopped.load(Ordering::Acquire)
    }

    /// Become the one player that runs, just before `Play` is sent. False if
    /// this one is stopped, hidden, or no longer wanted.
    fn take_over(&self) -> bool {
        let _turn = TAKE_OVER.lock().unwrap();
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        {
            let s = self.state.lock().unwrap();
            if !s.ready || !s.want_play || s.hidden || s.error_emitted {
                return false;
            }
        }
        pause_other_sessions(self.session_id);
        true
    }

    fn stop_and_join(&self) {
        self.stop();
        if let Some(handle) = self.worker.lock().unwrap().take() {
            let _ = handle.join();
        }
    }

    fn run(&self, helper_override: Option<HelperSpec>, ready_timeout: Duration) {
        let spec = match helper_override {
            Some(spec) => spec,
            None => match default_helper_spec() {
                Ok(spec) => spec,
                Err((message, hint)) => {
                    let mut s = self.state.lock().unwrap();
                    let pos = s.current_position_ms();
                    s.record_error_once(&self.control_id, pos, message, hint);
                    return;
                }
            },
        };
        if !spec.program.is_file() {
            let mut s = self.state.lock().unwrap();
            let pos = s.current_position_ms();
            s.record_error_once(
                &self.control_id,
                pos,
                format!("Video helper not found at {}", spec.program.display()),
                "Install av-play beside viu, then play again".into(),
            );
            return;
        }
        let initial_bytes =
            Layout::picture_bytes(DEFAULT_SLOT_WIDTH, DEFAULT_SLOT_HEIGHT).expect("4K slot layout");
        let retry_8k = self.run_attempt(&spec, initial_bytes, ready_timeout, true);
        if retry_8k && !self.stopped.load(Ordering::Acquire) {
            let max_bytes =
                Layout::picture_bytes(MAX_SLOT_WIDTH, MAX_SLOT_HEIGHT).expect("8K slot layout");
            let _ = self.run_attempt(&spec, max_bytes, ready_timeout, false);
        }
    }

    /// Returns `true` if the attempt failed before `Ready` solely because 4K
    /// slots were too small and should be retried once with 8K slots.
    fn run_attempt(
        &self,
        spec: &HelperSpec,
        slot_bytes: usize,
        ready_timeout: Duration,
        allow_8k_retry: bool,
    ) -> bool {
        let layout = match Layout::new(slot_bytes) {
            Ok(layout) => layout,
            Err(error) => {
                let mut s = self.state.lock().unwrap();
                let pos = s.current_position_ms();
                s.record_error_once(
                    &self.control_id,
                    pos,
                    format!("Could not size video picture memory: {error}"),
                    "Try playing again".into(),
                );
                return false;
            }
        };
        let shm_file = match create_shm_file() {
            Ok(file) => file,
            Err(error) => {
                let mut s = self.state.lock().unwrap();
                let pos = s.current_position_ms();
                s.record_error_once(
                    &self.control_id,
                    pos,
                    format!("Could not create video picture memory: {error}"),
                    "Check available memory and try playing again".into(),
                );
                return false;
            }
        };
        // SAFETY: this process just created `shm_file` and owns it exclusively
        // until the child starts; neither side resizes it after creation.
        let reader = match unsafe { PictureReader::create(&shm_file, layout) } {
            Ok(reader) => Arc::new(reader),
            Err(error) => {
                let mut s = self.state.lock().unwrap();
                let pos = s.current_position_ms();
                s.record_error_once(
                    &self.control_id,
                    pos,
                    format!("Could not map video picture memory: {error}"),
                    "Check available memory and try playing again".into(),
                );
                return false;
            }
        };
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        let backing = shm_file.as_raw_fd();
        let mut command = Process::new(&spec.program);
        command
            .args(&spec.prefix_args)
            .arg(&self.source)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: only async-signal-safe fd operations run in pre_exec.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(backing, SHM_FD) < 0 || libc::fcntl(SHM_FD, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let mut s = self.state.lock().unwrap();
                let pos = s.current_position_ms();
                s.record_error_once(
                    &self.control_id,
                    pos,
                    format!(
                        "Could not start video helper {}: {error}",
                        spec.program.display()
                    ),
                    "Ensure av-play is installed beside viu and executable".into(),
                );
                return false;
            }
        };
        // The child inherited its own descriptor; keep the mapping via `reader`.
        drop(shm_file);

        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");

        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<Command>(MAX_QUEUED_COMMANDS);
        {
            let mut s = self.state.lock().unwrap();
            s.reader = Some(reader.clone());
            s.cmd_tx = Some(cmd_tx.clone());
            #[cfg(any(test, feature = "test-support"))]
            {
                s.child_pid = Some(child.id());
            }
        }
        if self.stopped.load(Ordering::Acquire) {
            self.state.lock().unwrap().cmd_tx.take();
            drop(cmd_tx);
            drop(stdin);
            reap_child(child);
            return false;
        }

        // Dedicated stdin writer thread so a blocked helper stdin cannot stall
        // the reader or shutdown path.
        let writer_thread = thread::Builder::new()
            .name("viu-video-in".into())
            .spawn(move || {
                let mut stdin = stdin;
                while let Ok(command) = cmd_rx.recv() {
                    let close = matches!(command, Command::Close);
                    if write_line(&mut stdin, &command).is_err() || close {
                        break;
                    }
                }
            })
            .ok();

        // Bounded stderr collector (e.g. dynamic linker missing libpipewire).
        let stderr_text = Arc::new(Mutex::new(String::new()));
        let stderr_buf = stderr_text.clone();
        let stderr_thread = thread::Builder::new()
            .name("viu-video-err".into())
            .spawn(move || {
                let mut limited = stderr.take(MAX_STDERR_BYTES as u64);
                let mut bytes = Vec::new();
                let _ = limited.read_to_end(&mut bytes);
                *stderr_buf.lock().unwrap() = String::from_utf8_lossy(&bytes).trim().to_owned();
            })
            .ok();

        // Stdout reader thread sends parsed events/errors to the supervisor loop.
        enum ReadMsg {
            Event(Event),
            Rubbish(String),
            Eof,
        }
        let (out_tx, out_rx) = mpsc::sync_channel::<ReadMsg>(MAX_QUEUED_EVENTS);
        let reader_thread = thread::Builder::new()
            .name("viu-video-out".into())
            .spawn(move || {
                let mut buf = BufReader::new(stdout);
                loop {
                    match read_bounded_line(&mut buf, MAX_EVENT_LINE_BYTES) {
                        Ok(Some(Ok(bytes))) => {
                            if bytes.iter().all(|b| b.is_ascii_whitespace()) {
                                continue;
                            }
                            match serde_json::from_slice::<Event>(&bytes) {
                                Ok(event) => {
                                    if out_tx.send(ReadMsg::Event(event)).is_err() {
                                        break;
                                    }
                                }
                                Err(error) => {
                                    let _ = out_tx.send(ReadMsg::Rubbish(format!(
                                        "Video helper sent an unreadable reply: {error}"
                                    )));
                                    break;
                                }
                            }
                        }
                        Ok(Some(Err(message))) => {
                            let _ = out_tx.send(ReadMsg::Rubbish(message.to_owned()));
                            break;
                        }
                        Ok(None) | Err(_) => {
                            let _ = out_tx.send(ReadMsg::Eof);
                            break;
                        }
                    }
                }
            })
            .ok();

        let ready_deadline = Instant::now() + ready_timeout;
        let mut ready = false;
        let mut want_8k_retry = false;
        let mut scratch = Vec::new();
        if writer_thread.is_none() {
            let mut s = self.state.lock().unwrap();
            let pos = s.current_position_ms();
            s.record_error_once(
                &self.control_id,
                pos,
                "Could not start background thread for video helper".into(),
                "Play again to retry".into(),
            );
        }

        loop {
            if self.is_over(&self.state.lock().unwrap()) {
                break;
            }
            let wait = if !ready {
                let remaining = ready_deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    let mut s = self.state.lock().unwrap();
                    let pos = s.current_position_ms();
                    s.record_error_once(
                        &self.control_id,
                        pos,
                        "Video helper did not answer ready in time".into(),
                        "Try playing again, or check that the file is readable".into(),
                    );
                    break;
                }
                remaining.min(Duration::from_millis(50))
            } else {
                Duration::from_millis(50)
            };
            let message = out_rx.recv_timeout(wait);
            if self.stopped.load(Ordering::Acquire) {
                // Nothing a stopped player still says may reach the others.
                break;
            }
            match message {
                Ok(ReadMsg::Event(event)) => {
                    match event {
                        Event::Ready {
                            version,
                            width,
                            height,
                            duration_ms,
                            fps,
                            has_sound,
                        } => {
                            if version != VERSION {
                                let mut s = self.state.lock().unwrap();
                                let pos = s.current_position_ms();
                                s.record_error_once(
                                    &self.control_id,
                                    pos,
                                    format!(
                                        "Video helper protocol version {version} does not match expected version {VERSION}"
                                    ),
                                    "Reinstall viu and av-play from the same release".into(),
                                );
                                break;
                            }
                            if width == 0
                                || height == 0
                                || width > MAX_SLOT_WIDTH
                                || height > MAX_SLOT_HEIGHT
                            {
                                let mut s = self.state.lock().unwrap();
                                let pos = s.current_position_ms();
                                s.record_error_once(
                                    &self.control_id,
                                    pos,
                                    format!(
                                        "Video dimensions {width} x {height} exceed the {MAX_SLOT_WIDTH} x {MAX_SLOT_HEIGHT} limit"
                                    ),
                                    scale_hint(&self.source),
                                );
                                break;
                            }
                            if ready {
                                let mut s = self.state.lock().unwrap();
                                let pos = s.current_position_ms();
                                s.record_error_once(
                                    &self.control_id,
                                    pos,
                                    "Video helper said it was ready twice".into(),
                                    "Reinstall viu and av-play from the same release, or play again"
                                        .into(),
                                );
                                break;
                            }
                            ready = true;
                            let mut initial_gain: Option<f32> = None;
                            {
                                let mut s = self.state.lock().unwrap();
                                if self.is_over(&s) {
                                    break;
                                }
                                s.ready = true;
                                s.phase = Phase::Ready;
                                s.width = Some(width);
                                s.height = Some(height);
                                s.duration_ms = duration_ms;
                                s.fps = fps;
                                s.has_sound = has_sound;
                                if !has_sound && s.sound.is_none() {
                                    s.sound = Some(SoundStatus::None);
                                }
                                let pos = s.current_position_ms();
                                s.push_event(
                                    &self.control_id,
                                    "ready",
                                    json!({
                                        "position_ms": pos,
                                        "width": width,
                                        "height": height,
                                        "duration_ms": duration_ms,
                                        "fps": fps,
                                        "has_sound": has_sound,
                                    }),
                                );
                                let gain = if s.muted { 0.0 } else { s.volume };
                                if (gain - 1.0).abs() > f32::EPSILON {
                                    initial_gain = Some(gain);
                                }
                            }
                            if let Some(level) = initial_gain {
                                let _ = cmd_tx.try_send(Command::Gain { level });
                            }
                            if self.take_over() {
                                let mut s = self.state.lock().unwrap();
                                s.send_command(&self.control_id, Command::Play);
                            }
                        }
                        Event::Frame {
                            slot,
                            pts_ns,
                            colour,
                        } => {
                            let dims = {
                                let s = self.state.lock().unwrap();
                                s.width.zip(s.height)
                            };
                            let Some((w, h)) = dims else {
                                let _ = cmd_tx.try_send(Command::Release { slot });
                                continue;
                            };
                            let Ok(total) = Layout::picture_bytes(w, h) else {
                                let _ = cmd_tx.try_send(Command::Release { slot });
                                continue;
                            };
                            scratch.resize(total, 0);
                            let copy_result = reader.copy(slot, &mut scratch);
                            // Release the shared memory slot straight after the copy.
                            if cmd_tx.try_send(Command::Release { slot }).is_err() {
                                let mut s = self.state.lock().unwrap();
                                let pos = s.current_position_ms();
                                s.record_error_once(
                                    &self.control_id,
                                    pos,
                                    "Video helper no longer takes commands".into(),
                                    "Play again to retry".into(),
                                );
                                break;
                            }
                            if let Err(error) = copy_result {
                                let mut s = self.state.lock().unwrap();
                                let pos = s.current_position_ms();
                                s.record_error_once(
                                    &self.control_id,
                                    pos,
                                    format!(
                                        "Could not read video picture from shared memory: {error}"
                                    ),
                                    "Try playing again".into(),
                                );
                                break;
                            }
                            let w_usize = w as usize;
                            let h_usize = h as usize;
                            let y_len = w_usize * h_usize;
                            let uv_len = w_usize.div_ceil(2) * h_usize.div_ceil(2);
                            let y = scratch[..y_len].to_vec();
                            let u = scratch[y_len..y_len + uv_len].to_vec();
                            let v = scratch[y_len + uv_len..y_len + 2 * uv_len].to_vec();
                            let frame = Arc::new(DecodedFrame {
                                width: w_usize,
                                height: h_usize,
                                timestamp_ns: pts_ns,
                                planes: [y, u, v],
                                primaries: colour.primaries,
                                transfer: colour.transfer,
                                matrix: colour.matrix,
                                full_range: colour.full_range,
                            });
                            if let Err(reason) = super::gpu::coefficients(&frame) {
                                let mut s = self.state.lock().unwrap();
                                let pos = s.current_position_ms();
                                s.record_error_once(
                                    &self.control_id,
                                    pos,
                                    reason.to_owned(),
                                    transcode_hint(&self.source),
                                );
                                break;
                            }
                            let mut s = self.state.lock().unwrap();
                            if self.is_over(&s) {
                                break;
                            }
                            s.frame = Some(frame);
                            s.wake_host();
                        }
                        Event::State {
                            phase,
                            position_ms,
                            reason,
                            dropped_frames,
                        } => {
                            let mut s = self.state.lock().unwrap();
                            if self.is_over(&s) {
                                break;
                            }
                            s.last_position_ms = position_ms;
                            s.dropped_frames = dropped_frames;
                            let next = match phase {
                                WirePhase::Ready => Phase::Ready,
                                WirePhase::Playing => Phase::Playing,
                                WirePhase::Paused => Phase::Paused,
                                WirePhase::Seeking => Phase::Seeking,
                                WirePhase::Ended => Phase::Ended,
                            };
                            let changed = s.phase != next
                                || (next == Phase::Paused && s.last_pause_reason != reason);
                            s.phase = next;
                            if next == Phase::Paused {
                                s.last_pause_reason = reason;
                            } else {
                                s.last_pause_reason = None;
                            }
                            if next == Phase::Ended {
                                s.want_play = false;
                            }
                            if changed {
                                match next {
                                    Phase::Playing => {
                                        s.push_event(
                                            &self.control_id,
                                            "playing",
                                            json!({"position_ms": position_ms}),
                                        );
                                    }
                                    Phase::Paused => {
                                        let reason = reason.unwrap_or(PauseReason::User);
                                        s.push_event(
                                            &self.control_id,
                                            "paused",
                                            json!({
                                                "position_ms": position_ms,
                                                "reason": pause_reason_str(reason),
                                            }),
                                        );
                                    }
                                    Phase::Seeking => {
                                        s.push_event(
                                            &self.control_id,
                                            "seeking",
                                            json!({"position_ms": position_ms}),
                                        );
                                    }
                                    Phase::Ended => {
                                        s.push_event(
                                            &self.control_id,
                                            "ended",
                                            json!({"position_ms": position_ms}),
                                        );
                                    }
                                    Phase::Ready | Phase::None | Phase::Opening | Phase::Error => {}
                                }
                            }
                            // Last, because an error here must be the last event.
                            s.settle(&self.control_id);
                        }
                        Event::Seeked {
                            id: _,
                            position_ms,
                            exact,
                        } => {
                            let mut s = self.state.lock().unwrap();
                            if self.is_over(&s) {
                                break;
                            }
                            s.last_position_ms = position_ms;
                            s.push_event(
                                &self.control_id,
                                "seeked",
                                json!({
                                    "position_ms": position_ms,
                                    "exact": exact,
                                }),
                            );
                        }
                        Event::Sound {
                            status,
                            position_ms,
                            message,
                        } => {
                            let mut s = self.state.lock().unwrap();
                            if self.is_over(&s) {
                                break;
                            }
                            s.last_position_ms = position_ms;
                            let changed = s.sound != Some(status) || s.sound_message != message;
                            s.sound = Some(status);
                            s.sound_message = message.clone();
                            if changed {
                                let mut payload = json!({
                                    "position_ms": position_ms,
                                    "status": sound_str(status),
                                });
                                if let Some(msg) = message {
                                    payload["message"] = json!(msg);
                                }
                                s.push_event(&self.control_id, "sound", payload);
                            }
                        }
                        Event::Ended {
                            position_ms,
                            message,
                        } => {
                            let mut s = self.state.lock().unwrap();
                            if self.is_over(&s) {
                                break;
                            }
                            s.last_position_ms = position_ms;
                            let changed = s.phase != Phase::Ended;
                            s.phase = Phase::Ended;
                            s.last_pause_reason = None;
                            s.want_play = false;
                            if changed {
                                let mut payload = json!({"position_ms": position_ms});
                                if let Some(msg) = message {
                                    payload["message"] = json!(msg);
                                }
                                s.push_event(&self.control_id, "ended", payload);
                            }
                        }
                        Event::Error {
                            position_ms,
                            message,
                            hint,
                        } => {
                            if !ready
                                && allow_8k_retry
                                && message.contains("picture slots are too small")
                            {
                                want_8k_retry = true;
                                break;
                            }
                            let mut s = self.state.lock().unwrap();
                            if self.is_over(&s) {
                                break;
                            }
                            let hint = hint.unwrap_or_else(|| {
                                "Try playing again, or inspect the file with av probe".into()
                            });
                            s.record_error_once(&self.control_id, position_ms, message, hint);
                            break;
                        }
                    }
                }
                Ok(ReadMsg::Rubbish(message)) => {
                    let mut s = self.state.lock().unwrap();
                    let pos = s.current_position_ms();
                    s.record_error_once(
                        &self.control_id,
                        pos,
                        message,
                        "Reinstall viu and av-play from the same release, or play again".into(),
                    );
                    break;
                }
                Ok(ReadMsg::Eof) => {
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break;
                }
            }
        }

        // Shutdown helper cleanly and reap child off the paint thread.
        self.state.lock().unwrap().cmd_tx.take();
        drop(cmd_tx);
        // Frees the reader thread if the queue is full.
        drop(out_rx);
        let exit_status = reap_child(child);
        if let Some(t) = writer_thread {
            let _ = t.join();
        }
        if let Some(t) = reader_thread {
            let _ = t.join();
        }
        if let Some(t) = stderr_thread {
            let _ = t.join();
        }

        if !want_8k_retry && !self.stopped.load(Ordering::Acquire) {
            let mut s = self.state.lock().unwrap();
            if !s.error_emitted {
                let stderr_snippet = stderr_text.lock().unwrap().clone();
                let (message, hint) = classify_exit(&stderr_snippet, exit_status);
                let pos = s.current_position_ms();
                s.record_error_once(&self.control_id, pos, message, hint);
            }
        }
        want_8k_retry
    }
}

fn reap_child(mut child: Child) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + STOP_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                return child.wait().ok();
            }
            Err(_) => return None,
        }
    }
}

fn classify_exit(stderr: &str, status: Option<std::process::ExitStatus>) -> (String, String) {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("libpipewire") || lower.contains("pipewire") {
        return (
            "av-play could not start because PipeWire is missing".into(),
            "sudo pacman -S --needed pipewire".into(),
        );
    }
    let detail = match status {
        Some(status) if !stderr.is_empty() => format!("Video helper exited ({status}): {stderr}"),
        Some(status) => format!("Video helper exited unexpectedly ({status})"),
        None if !stderr.is_empty() => format!("Video helper stopped: {stderr}"),
        None => "Video helper stopped unexpectedly".into(),
    };
    (
        detail,
        "Play again to retry, or inspect the file with av probe".into(),
    )
}

fn shell_quote(path: &Path) -> String {
    let raw = path.to_string_lossy();
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn scale_hint(path: &Path) -> String {
    let quoted = shell_quote(path);
    let out = shell_quote(&PathBuf::from(format!("{}.4k.webm", path.display())));
    format!(
        "ffmpeg (not part of MixViu) can scale it: ffmpeg -i {quoted} -vf scale=3840:-2 -c:v libaom-av1 -c:a libopus {out} && viewer {out}"
    )
}

fn transcode_hint(path: &Path) -> String {
    let quoted = shell_quote(path);
    let out = shell_quote(&PathBuf::from(format!("{}.av1.webm", path.display())));
    format!(
        "ffmpeg (not part of MixViu) can convert it: ffmpeg -i {quoted} -c:v libaom-av1 -c:a libopus {out} && viewer {out}"
    )
}

fn register_active(session: &Arc<Session>) {
    let mut active = ACTIVE_PLAYERS.lock().unwrap();
    active.retain(|weak| weak.strong_count() > 0);
    active.push(Arc::downgrade(session));
}

fn pause_other_sessions(winner_id: u64) {
    let others: Vec<Arc<Session>> = {
        let mut active = ACTIVE_PLAYERS.lock().unwrap();
        active.retain(|weak| weak.strong_count() > 0);
        active
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|session| session.session_id != winner_id)
            .collect()
    };
    for session in others {
        let mut state = session.state.lock().unwrap();
        state.want_play = false;
        state.halted_by = Some(PauseReason::Other);
        if matches!(state.phase, Phase::Playing | Phase::Seeking) {
            state.send_command(
                &session.control_id,
                Command::Pause {
                    reason: PauseReason::Other,
                },
            );
        }
    }
}

struct ActivePlayer {
    id: String,
    source: String,
    token: u64,
    autoplay: bool,
    session: Option<Arc<Session>>,
    textures: Arc<super::gpu::Cache>,
    visible_flag: Arc<AtomicBool>,
    drawn_this_frame: bool,
    volume: f32,
    muted: bool,
    next_seek_id: u64,
    scrub_ms: Option<u64>,
    route: Option<IntentRoute>,
}

#[derive(Clone, Debug)]
struct IntentRoute {
    command: String,
    scene: String,
    context: Option<String>,
}

struct VideosInner {
    active: Option<ActivePlayer>,
    pending_settings: BTreeMap<String, (f32, bool)>,
    hidden: bool,
    wake: Option<crate::runtime::Wake>,
    helper_override: Option<HelperSpec>,
    ready_timeout: Duration,
}

impl Default for VideosInner {
    fn default() -> Self {
        Self {
            active: None,
            pending_settings: BTreeMap::new(),
            hidden: false,
            wake: None,
            helper_override: None,
            ready_timeout: DEFAULT_READY_TIMEOUT,
        }
    }
}

#[derive(Clone, Default)]
pub struct Videos {
    inner: Arc<Mutex<VideosInner>>,
}

#[derive(Clone, Default)]
struct VisibilityHook {
    hidden: bool,
    videos: Vec<Weak<Mutex<VideosInner>>>,
}

fn visibility_key() -> egui::Id {
    egui::Id::unique("viu-video-play-visibility")
}

pub(super) fn visibility(ctx: &egui::Context, visible: bool) {
    let targets = ctx.data_mut(|data| {
        let hook = data.get_temp_mut_or_default::<VisibilityHook>(visibility_key());
        hook.hidden = !visible;
        hook.videos.retain(|w| w.strong_count() > 0);
        hook.videos.clone()
    });
    for weak in targets {
        if let Some(inner) = weak.upgrade() {
            let videos = Videos { inner };
            videos.set_hidden(!visible);
        }
    }
}

impl Videos {
    pub fn with_wake(wake: crate::runtime::Wake) -> Self {
        let videos = Self::default();
        videos.inner.lock().unwrap().wake = Some(wake);
        videos
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_helper(&self, program: PathBuf, prefix_args: Vec<String>) {
        self.inner.lock().unwrap().helper_override = Some(HelperSpec {
            program,
            prefix_args,
        });
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_ready_timeout(&self, timeout: Duration) {
        self.inner.lock().unwrap().ready_timeout = timeout;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn helper_pid(&self, id: &str) -> Option<u32> {
        let inner = self.inner.lock().unwrap();
        let active = inner.active.as_ref().filter(|a| a.id == id)?;
        let session = active.session.as_ref()?;
        let pid = session.state.lock().unwrap().child_pid;
        pid
    }

    pub fn set_hidden(&self, hidden: bool) {
        let mut inner = self.inner.lock().unwrap();
        if inner.hidden == hidden {
            return;
        }
        inner.hidden = hidden;
        let Some(active) = inner.active.as_ref() else {
            return;
        };
        active.visible_flag.store(!hidden, Ordering::Release);
        let Some(session) = active.session.as_ref().cloned() else {
            return;
        };
        drop(inner);

        session.state.lock().unwrap().hidden = hidden;
        if hidden || session.take_over() {
            let mut state = session.state.lock().unwrap();
            state.settle(&session.control_id);
        }
    }

    pub fn set_window_hidden(&self, ctx: &egui::Context, hidden: bool) {
        let egui_hidden = ctx.input(|i| {
            i.viewport().minimized.unwrap_or(false) || i.viewport().occluded.unwrap_or(false)
        });
        let layer_hidden = ctx.data(|d| {
            d.get_temp::<VisibilityHook>(visibility_key())
                .is_some_and(|h| h.hidden)
        });
        self.set_hidden(hidden || egui_hidden || layer_hidden);
    }

    pub fn register_route(&self, id: &str, command: &str, scene: &str, context: Option<String>) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(active) = inner.active.as_mut().filter(|a| a.id == id) {
            active.route = Some(IntentRoute {
                command: command.to_owned(),
                scene: scene.to_owned(),
                context,
            });
        }
    }

    pub fn drain_hidden_events(&self) -> Vec<crate::view::Event> {
        let inner = self.inner.lock().unwrap();
        let Some(active) = inner.active.as_ref() else {
            return Vec::new();
        };
        let Some(route) = active.route.clone() else {
            return Vec::new();
        };
        let Some(session) = active.session.as_ref().cloned() else {
            return Vec::new();
        };
        drop(inner);

        let intents: Vec<_> = session.state.lock().unwrap().events.drain(..).collect();
        intents
            .into_iter()
            .map(|intent| {
                let mut body = intent.encode();
                if let Some(context) = &route.context {
                    body["context"] = json!(context);
                }
                body["scene"] = json!(route.scene);
                body["node"] = json!(intent.id);
                crate::view::Event {
                    command: route.command.clone(),
                    body,
                }
            })
            .collect()
    }

    pub fn begin_frame(&self) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(active) = inner.active.as_mut() {
            active.drawn_this_frame = false;
        }
    }

    pub fn finish_frame(&self) {
        let stale = {
            let mut inner = self.inner.lock().unwrap();
            if inner.active.as_ref().is_some_and(|a| !a.drawn_this_frame) {
                inner.active.take().and_then(|a| a.session)
            } else {
                None
            }
        };
        if let Some(session) = stale {
            session.stop();
        }
    }

    pub fn shutdown(&self) {
        let session = self
            .inner
            .lock()
            .unwrap()
            .active
            .take()
            .and_then(|a| a.session);
        if let Some(session) = session {
            session.stop_and_join();
        }
    }

    pub fn draw(
        &self,
        ui: &mut egui::Ui,
        id: &str,
        value: &Value,
        geometry: &mut BTreeMap<String, egui::Rect>,
        events: &mut Vec<crate::widgets::Intent>,
    ) -> egui::Response {
        let ctx = ui.ctx().clone();
        ctx.data_mut(|data| {
            let hook = data.get_temp_mut_or_default::<VisibilityHook>(visibility_key());
            let weak = Arc::downgrade(&self.inner);
            hook.videos.retain(|w| w.strong_count() > 0);
            if !hook.videos.iter().any(|w| w.ptr_eq(&weak)) {
                hook.videos.push(weak);
            }
        });
        let window_hidden = toolkit::decorations::window_hidden(&ctx);
        self.set_window_hidden(&ctx, window_hidden);

        let rect = ui.available_rect_before_wrap();
        let bg = resolve_colour(ui, &value["colour"]);
        ui.painter().rect_filled(rect, 0.0, bg);

        let source = value["source"].as_str().unwrap_or("");
        let token = crate::widgets::whole(&value["token"]).unwrap_or(0);
        let autoplay = value["autoplay"] == true;
        let fit: crate::raster_fit::Fit =
            serde_json::from_value(value["fit"].clone()).unwrap_or(crate::raster_fit::Fit::Fit);
        let show_controls = value["controls"] == true;
        let enabled = value["enabled"] == true;
        let empty_text = value["empty_text"].as_str().unwrap_or("");

        // Ensure at most one player per window.
        let mut second_player_refused = false;
        let mut old_session_to_stop: Option<Arc<Session>> = None;
        let (session_opt, textures, visible_flag) = {
            let mut inner = self.inner.lock().unwrap();
            let hidden = inner.hidden;
            let helper_override = inner.helper_override.clone();
            let ready_timeout = inner.ready_timeout;
            let wake = inner.wake.clone();

            if let Some(active) = inner.active.as_ref()
                && active.id != id
                && active.drawn_this_frame
            {
                second_player_refused = true;
                (None, None, None)
            } else {
                if inner.active.as_ref().is_some_and(|a| a.id != id) {
                    old_session_to_stop = inner.active.take().and_then(|a| a.session);
                }
                let (default_vol, default_muted) = inner
                    .pending_settings
                    .get(id)
                    .copied()
                    .unwrap_or((1.0, false));
                let active = inner.active.get_or_insert_with(|| ActivePlayer {
                    id: id.to_owned(),
                    source: String::new(),
                    token: 0,
                    autoplay,
                    session: None,
                    textures: Arc::default(),
                    visible_flag: Arc::new(AtomicBool::new(!hidden)),
                    drawn_this_frame: true,
                    volume: default_vol,
                    muted: default_muted,
                    next_seek_id: 1,
                    scrub_ms: None,
                    route: None,
                });
                active.drawn_this_frame = true;
                active.autoplay = autoplay;
                active.visible_flag.store(!hidden, Ordering::Release);

                let identity_changed = active.source != source || active.token != token;
                if identity_changed {
                    old_session_to_stop = active.session.take().or(old_session_to_stop);
                    active.source = source.to_owned();
                    active.token = token;
                    active.scrub_ms = None;
                    // First, so that its last words cannot pause the new one.
                    if let Some(old) = &old_session_to_stop {
                        old.stop();
                    }
                    if !source.is_empty() {
                        let repaint = Some((ctx.clone(), ctx.viewport_id()));
                        active.session = Some(Session::start(
                            id.to_owned(),
                            PathBuf::from(source),
                            autoplay,
                            active.volume,
                            active.muted,
                            hidden,
                            None,
                            helper_override,
                            ready_timeout,
                            wake,
                            repaint,
                        ));
                    }
                }
                (
                    active.session.clone(),
                    Some(active.textures.clone()),
                    Some(active.visible_flag.clone()),
                )
            }
        };
        if let Some(old) = old_session_to_stop {
            old.stop();
        }

        if second_player_refused {
            draw_centered_message(ui, rect, "At most one video player is allowed per window");
            return ui.allocate_rect(rect, egui::Sense::hover());
        }

        // Drain queued helper events into `events` (`on_intent`).
        let (frame, phase, position_ms, duration_ms, muted, error_text) =
            if let Some(session) = &session_opt {
                let mut s = session.state.lock().unwrap();
                events.extend(s.events.drain(..));
                (
                    s.frame.clone(),
                    s.phase,
                    s.current_position_ms(),
                    s.duration_ms,
                    s.muted,
                    s.error.as_ref().map(|e| {
                        if e.hint.is_empty() {
                            e.message.clone()
                        } else {
                            format!("{}\n{}", e.message, e.hint)
                        }
                    }),
                )
            } else {
                (None, Phase::None, 0, None, false, None)
            };

        // Reserve space for the transport bar when `controls: true`.
        // `draw_bar` is an options bar, which always takes its full height.
        let bar_height = if show_controls {
            toolkit::chrome::Chrome::of(&ctx)
                .metrics
                .bars
                .options
                .min(rect.height())
        } else {
            0.0
        };
        let picture_rect = egui::Rect::from_min_max(
            rect.min,
            egui::pos2(rect.max.x, (rect.max.y - bar_height).max(rect.min.y)),
        );

        let mut picture_painted = false;
        if let (Some(frame), Some(textures), Some(visible_flag), Some(session)) =
            (frame, textures, visible_flag, session_opt.as_ref())
        {
            let max_side = ui.input(|i| i.max_texture_side);
            if frame.width.max(frame.height) > max_side {
                let mut s = session.state.lock().unwrap();
                let pos = s.current_position_ms();
                s.record_error_once(
                    id,
                    pos,
                    format!(
                        "Video picture {} x {} exceeds the GPU texture limit ({max_side})",
                        frame.width, frame.height
                    ),
                    scale_hint(&session.source),
                );
                events.extend(s.events.drain(..));
                drop(s);
                session.stop();
            } else if let Ok(colour) = super::gpu::coefficients(&frame) {
                let session_weak = Arc::downgrade(session);
                let control_id = id.to_owned();
                super::gpu::paint_control(
                    ui,
                    picture_rect,
                    fit,
                    1.0,
                    frame,
                    colour,
                    textures,
                    visible_flag,
                    Arc::new(move || {
                        if let Some(session) = session_weak.upgrade() {
                            let mut s = session.state.lock().unwrap();
                            let pos = s.current_position_ms();
                            s.record_error_once(
                                &control_id,
                                pos,
                                "Missing video surface format".into(),
                                "Ensure the window uses GPU rendering".into(),
                            );
                            drop(s);
                            session.stop();
                        }
                    }),
                );
                picture_painted = true;
            }
        }

        if !picture_painted {
            let text = error_text.as_deref().unwrap_or(empty_text);
            if !text.is_empty() {
                draw_centered_message(ui, picture_rect, text);
            }
        }

        let sense = if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        };
        let picture_response = ui.allocate_rect(picture_rect, sense);
        if enabled {
            if picture_response.double_clicked() {
                events.push(crate::widgets::Intent {
                    id: id.into(),
                    action: "fullscreen".into(),
                    value: json!({"position_ms": position_ms}),
                });
            } else if picture_response.clicked() {
                events.push(crate::widgets::Intent {
                    id: id.into(),
                    action: "toggle".into(),
                    value: json!({"position_ms": position_ms}),
                });
            }
        }

        if show_controls && bar_height > 0.0 {
            let bar_rect =
                egui::Rect::from_min_max(egui::pos2(rect.min.x, picture_rect.max.y), rect.max);
            self.draw_bar(
                ui,
                id,
                bar_rect,
                enabled,
                phase,
                position_ms,
                duration_ms,
                muted,
                geometry,
                events,
            );
            if phase == Phase::Playing {
                // Ruling 3: while a held picture is on screen, repaint the bar
                // four times a second.
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }

        picture_response.union(ui.allocate_rect(rect, egui::Sense::hover()))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_bar(
        &self,
        ui: &mut egui::Ui,
        id: &str,
        bar_rect: egui::Rect,
        enabled: bool,
        phase: Phase,
        position_ms: u64,
        duration_ms: Option<u64>,
        muted: bool,
        geometry: &mut BTreeMap<String, egui::Rect>,
        events: &mut Vec<crate::widgets::Intent>,
    ) {
        let mut scrub_state = self
            .inner
            .lock()
            .unwrap()
            .active
            .as_ref()
            .filter(|a| a.id == id)
            .and_then(|a| a.scrub_ms);

        ui.scope_builder(egui::UiBuilder::new().max_rect(bar_rect), |ui| {
            toolkit::bars::options(ui, |ui| {
                ui.add_enabled_ui(enabled, |ui| {
                    let play_label = if phase == Phase::Playing {
                        "Pause"
                    } else {
                        "Play"
                    };
                    let play_resp = ui.add(toolkit::button::PushButton::secondary(play_label));
                    geometry.insert(format!("{id}.play"), play_resp.rect);
                    if play_resp.clicked() {
                        events.push(crate::widgets::Intent {
                            id: id.into(),
                            action: "toggle".into(),
                            value: json!({"position_ms": position_ms}),
                        });
                    }

                    let shown_ms = scrub_state.unwrap_or(position_ms);
                    let time_text = clock_text(shown_ms, duration_ms, phase);
                    ui.label(egui::RichText::new(time_text).monospace());

                    let mute_side = toolkit::button::icon_button_of(ui.ctx());
                    let gap = toolkit::bars::row_gap_of(ui.ctx());
                    let slider_width = (ui.available_width() - mute_side - gap * 2.0).max(48.0);
                    let max_ms = duration_ms.unwrap_or(0).max(1) as f64;
                    let mut slider_val = (shown_ms as f64).clamp(0.0, max_ms);
                    let slider_resp = ui.add_enabled(
                        enabled && duration_ms.is_some_and(|d| d > 0),
                        toolkit::slider::Slider::new(&mut slider_val, 0.0..=max_ms)
                            .width(slider_width)
                            .label("Seek"),
                    );
                    geometry.insert(format!("{id}.seek"), slider_resp.rect);
                    if slider_resp.dragged() {
                        scrub_state = Some(slider_val.round().max(0.0) as u64);
                    } else if slider_resp.drag_stopped()
                        || (slider_resp.changed() && !slider_resp.dragged())
                    {
                        let target_ms = slider_val.round().max(0.0) as u64;
                        scrub_state = None;
                        events.push(crate::widgets::Intent {
                            id: id.into(),
                            action: "seek".into(),
                            value: json!({
                                "position_ms": position_ms,
                                "ms": target_ms,
                                "mode": "auto",
                            }),
                        });
                    }

                    let mute_icon = if muted {
                        icons::Icon::VolumeX
                    } else {
                        icons::Icon::Volume2
                    };
                    let mute_resp = ui.add(
                        toolkit::button::IconButton::new(mute_icon).tooltip(if muted {
                            "Unmute"
                        } else {
                            "Mute"
                        }),
                    );
                    geometry.insert(format!("{id}.mute"), mute_resp.rect);
                    if mute_resp.clicked() {
                        events.push(crate::widgets::Intent {
                            id: id.into(),
                            action: "mute".into(),
                            value: json!({
                                "position_ms": position_ms,
                                "on": !muted,
                            }),
                        });
                    }
                });
            });
        });

        if let Some(active) = self
            .inner
            .lock()
            .unwrap()
            .active
            .as_mut()
            .filter(|a| a.id == id)
        {
            active.scrub_ms = scrub_state;
        }
    }

    pub fn call(&self, action: &str, id: &str, options: &Value) -> Result<Value, String> {
        if id.is_empty() || id.len() > 128 {
            return Err("viu_video id must be a non-empty string of at most 128 bytes".into());
        }
        match action {
            "play" => {
                require_empty_options(action, options)?;
                self.cmd_play(id)
            }
            "pause" => {
                require_empty_options(action, options)?;
                self.cmd_pause(id)
            }
            "seek" => {
                let (ms, mode) = parse_seek_options(options)?;
                self.cmd_seek(id, ms, mode)
            }
            "step" => {
                let frames = parse_step_options(options)?;
                self.cmd_step(id, frames)
            }
            "volume" => {
                let level = parse_volume_options(options)?;
                self.cmd_volume(id, level)
            }
            "mute" => {
                let on = parse_mute_options(options)?;
                self.cmd_mute(id, on)
            }
            "state" => {
                require_empty_options(action, options)?;
                Ok(self.state_of(id))
            }
            _ => Err(format!(
                "unknown viu_video action '{action}'; allowed actions are: play, pause, seek, step, volume, mute, state"
            )),
        }
    }

    pub fn binding(&self) -> mix::ExtFn {
        let videos = self.clone();
        mix::sync_ext(move |args| {
            let (action, id, options) = match args.as_slice() {
                [
                    mix::value::Value::String(action),
                    mix::value::Value::String(id),
                ] => (action.as_str(), id.as_str(), Value::Null),
                [
                    mix::value::Value::String(action),
                    mix::value::Value::String(id),
                    options,
                ] => (
                    action.as_str(),
                    id.as_str(),
                    crate::runtime::to_json(options)?,
                ),
                _ => {
                    return Err(mix::MixError::RuntimeError {
                        msg: "viu_video expects (action, id[, options]); allowed actions are: play, pause, seek, step, volume, mute, state"
                            .into(),
                        span: None,
                    });
                }
            };
            let result = videos
                .call(action, id, &options)
                .map_err(|msg| mix::MixError::RuntimeError { msg, span: None })?;
            crate::runtime::from_json(result)
        })
    }

    fn cmd_play(&self, id: &str) -> Result<Value, String> {
        let (session, retry_info) = {
            let mut inner = self.inner.lock().unwrap();
            let hidden = inner.hidden;
            let helper_override = inner.helper_override.clone();
            let ready_timeout = inner.ready_timeout;
            let wake = inner.wake.clone();
            let Some(active) = inner.active.as_mut().filter(|a| a.id == id) else {
                return Err(format!("video control '{id}' has no open media"));
            };
            if active.source.is_empty() {
                return Err(format!("video control '{id}' has no source configured"));
            }
            let needs_retry = active.session.as_ref().is_none_or(|s| {
                let st = s.state.lock().unwrap();
                // While it opens, there is no channel to the helper yet.
                st.phase == Phase::Error || (st.cmd_tx.is_none() && st.phase != Phase::Opening)
            });
            if needs_retry {
                let (prev_frame, repaint_ctx) = active
                    .session
                    .as_ref()
                    .map(|s| {
                        let st = s.state.lock().unwrap();
                        (st.frame.clone(), st.repaint_ctx.clone())
                    })
                    .unwrap_or((None, None));
                let old = active.session.take();
                if let Some(old) = &old {
                    old.stop();
                }
                let new_session = Session::start(
                    id.to_owned(),
                    PathBuf::from(&active.source),
                    true,
                    active.volume,
                    active.muted,
                    hidden,
                    prev_frame,
                    helper_override,
                    ready_timeout,
                    wake,
                    repaint_ctx,
                );
                active.session = Some(new_session.clone());
                (new_session, old)
            } else {
                (active.session.clone().unwrap(), None)
            }
        };
        let hidden = {
            let mut s = session.state.lock().unwrap();
            s.want_play = true;
            s.hidden
        };
        if retry_info.is_none()
            && session.take_over()
            && !session
                .state
                .lock()
                .unwrap()
                .send_command(&session.control_id, Command::Play)
        {
            return Err("video helper is no longer running; call play again to retry".into());
        }
        if hidden {
            // A hidden window does not play; it starts when it shows.
            return Ok(json!({"ok": true, "starts_when_shown": true}));
        }
        Ok(json!({"ok": true}))
    }

    fn cmd_pause(&self, id: &str) -> Result<Value, String> {
        let session = self.session_for(id)?;
        let mut s = session.state.lock().unwrap();
        s.want_play = false;
        s.halted_by = Some(PauseReason::User);
        if s.ready {
            let reason = PauseReason::User;
            s.tell(id, Command::Pause { reason })?;
        }
        Ok(json!({"ok": true}))
    }

    fn cmd_seek(&self, id: &str, ms: u64, mode: SeekMode) -> Result<Value, String> {
        let (session, seek_id) = {
            let mut inner = self.inner.lock().unwrap();
            let Some(active) = inner.active.as_mut().filter(|a| a.id == id) else {
                return Err(format!("video control '{id}' has no open media"));
            };
            let Some(session) = active.session.clone() else {
                return Err(format!("video control '{id}' has no open media"));
            };
            let seek_id = active.next_seek_id;
            active.next_seek_id = active.next_seek_id.saturating_add(1);
            (session, seek_id)
        };
        let mut s = session.state.lock().unwrap();
        if !s.ready {
            return Err("video is not ready to seek yet".into());
        }
        let seek = Command::Seek {
            ms,
            mode,
            id: seek_id,
        };
        if !s.send_command(id, seek) {
            return Err("video helper is no longer running".into());
        }
        Ok(json!({"ok": true, "id": seek_id}))
    }

    fn cmd_step(&self, id: &str, frames: i32) -> Result<Value, String> {
        let session = self.session_for(id)?;
        let mut s = session.state.lock().unwrap();
        if !s.ready {
            return Err("video is not ready to step yet".into());
        }
        if s.phase == Phase::Playing {
            return Err(
                "viu_video(\"step\", id, options) is only allowed while paused; call pause first"
                    .into(),
            );
        }
        if s.phase == Phase::Seeking {
            return Err(
                "a seek is under way; step once viu_video(\"state\", id) says paused".into(),
            );
        }
        if !s.send_command(id, Command::Step { frames }) {
            return Err("video helper is no longer running".into());
        }
        Ok(json!({"ok": true}))
    }

    fn cmd_volume(&self, id: &str, level: f32) -> Result<Value, String> {
        let session = {
            let mut inner = self.inner.lock().unwrap();
            let entry = inner
                .pending_settings
                .entry(id.to_owned())
                .or_insert((1.0, false));
            entry.0 = level;
            if let Some(active) = inner.active.as_mut().filter(|a| a.id == id) {
                active.volume = level;
                active.session.clone()
            } else {
                None
            }
        };
        if let Some(session) = session {
            let mut s = session.state.lock().unwrap();
            s.volume = level;
            if !s.muted && s.ready {
                s.tell(id, Command::Gain { level })?;
            }
        }
        Ok(json!({"ok": true, "volume": level}))
    }

    fn cmd_mute(&self, id: &str, on: bool) -> Result<Value, String> {
        let session = {
            let mut inner = self.inner.lock().unwrap();
            let entry = inner
                .pending_settings
                .entry(id.to_owned())
                .or_insert((1.0, false));
            entry.1 = on;
            if let Some(active) = inner.active.as_mut().filter(|a| a.id == id) {
                active.muted = on;
                active.session.clone()
            } else {
                None
            }
        };
        if let Some(session) = session {
            let mut s = session.state.lock().unwrap();
            s.muted = on;
            let level = if on { 0.0 } else { s.volume };
            if s.ready {
                s.tell(id, Command::Gain { level })?;
            }
        }
        Ok(json!({"ok": true, "muted": on}))
    }

    fn session_for(&self, id: &str) -> Result<Arc<Session>, String> {
        self.inner
            .lock()
            .unwrap()
            .active
            .as_ref()
            .filter(|a| a.id == id)
            .and_then(|a| a.session.clone())
            .ok_or_else(|| format!("video control '{id}' has no open media"))
    }

    pub fn state_of(&self, id: &str) -> Value {
        let inner = self.inner.lock().unwrap();
        let (volume, muted, session) =
            if let Some(active) = inner.active.as_ref().filter(|a| a.id == id) {
                (active.volume, active.muted, active.session.clone())
            } else {
                let (v, m) = inner
                    .pending_settings
                    .get(id)
                    .copied()
                    .unwrap_or((1.0, false));
                (v, m, None)
            };
        drop(inner);

        let Some(session) = session else {
            return json!({
                "phase": Phase::None.as_str(),
                "position_ms": 0,
                "duration_ms": null,
                "width": null,
                "height": null,
                "fps": null,
                "has_sound": false,
                "sound": "none",
                "volume": volume,
                "muted": muted,
                "chapters": [],
                "dropped_frames": 0,
                "error": null,
            });
        };
        let s = session.state.lock().unwrap();
        let sound = s.sound.unwrap_or(if s.has_sound {
            SoundStatus::Ok
        } else {
            SoundStatus::None
        });
        let error = s.error.as_ref().map(|e| {
            json!({
                "message": e.message,
                "hint": e.hint,
            })
        });
        json!({
            "phase": s.phase.as_str(),
            "position_ms": s.current_position_ms(),
            "duration_ms": s.duration_ms,
            "width": s.width,
            "height": s.height,
            "fps": s.fps,
            "has_sound": s.has_sound,
            "sound": sound_str(sound),
            "volume": s.volume,
            "muted": s.muted,
            "chapters": [],
            "dropped_frames": s.dropped_frames,
            "error": error,
        })
    }
}

fn require_empty_options(action: &str, options: &Value) -> Result<(), String> {
    match options {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        _ => Err(format!("viu_video(\"{action}\", id) takes no options")),
    }
}

fn parse_seek_options(options: &Value) -> Result<(u64, SeekMode), String> {
    let Some(map) = options.as_object() else {
        return Err(
            "viu_video(\"seek\", id, options) requires an object with ms (nonnegative whole number) and optional mode (auto, exact, keyframe)"
                .into(),
        );
    };
    for key in map.keys() {
        if !matches!(key.as_str(), "ms" | "mode") {
            return Err(format!(
                "unknown seek option '{key}'; allowed options are: ms, mode (auto, exact, keyframe)"
            ));
        }
    }
    let Some(ms) = map.get("ms").and_then(crate::widgets::whole) else {
        return Err(
            "viu_video(\"seek\", id, options) requires ms (nonnegative whole number)".into(),
        );
    };
    let mode = match map.get("mode") {
        None | Some(Value::Null) => SeekMode::Auto,
        Some(Value::String(s)) => match s.as_str() {
            "auto" => SeekMode::Auto,
            "exact" => SeekMode::Exact,
            "keyframe" => SeekMode::Keyframe,
            other => {
                return Err(format!(
                    "unknown seek mode '{other}'; allowed modes are: auto, exact, keyframe"
                ));
            }
        },
        _ => {
            return Err(
                "viu_video(\"seek\", id, options) mode must be auto, exact, or keyframe".into(),
            );
        }
    };
    Ok((ms, mode))
}

fn parse_step_options(options: &Value) -> Result<i32, String> {
    let Some(map) = options.as_object() else {
        return Err(
            "viu_video(\"step\", id, options) requires an object with frames (non-zero whole number)"
                .into(),
        );
    };
    for key in map.keys() {
        if key != "frames" {
            return Err(format!(
                "unknown step option '{key}'; allowed option is: frames (non-zero whole number)"
            ));
        }
    }
    let frames = map.get("frames").and_then(|v| {
        v.as_i64().or_else(|| {
            v.as_f64()
                .filter(|n| n.is_finite() && n.fract() == 0.0)
                .map(|n| n as i64)
        })
    });
    let Some(frames) = frames
        .and_then(|n| i32::try_from(n).ok())
        .filter(|&n| n != 0)
    else {
        return Err(
            "viu_video(\"step\", id, options) requires frames (non-zero whole number)".into(),
        );
    };
    Ok(frames)
}

fn parse_volume_options(options: &Value) -> Result<f32, String> {
    let Some(map) = options.as_object() else {
        return Err(
            "viu_video(\"volume\", id, options) requires an object with level (number in 0..=1)"
                .into(),
        );
    };
    for key in map.keys() {
        if key != "level" {
            return Err(format!(
                "unknown volume option '{key}'; allowed option is: level (number in 0..=1)"
            ));
        }
    }
    let Some(level) = map
        .get("level")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && (0.0..=1.0).contains(n))
    else {
        return Err("viu_video(\"volume\", id, options) requires level (number in 0..=1)".into());
    };
    Ok(level as f32)
}

fn parse_mute_options(options: &Value) -> Result<bool, String> {
    let Some(map) = options.as_object() else {
        return Err(
            "viu_video(\"mute\", id, options) requires an object with on (true or false)".into(),
        );
    };
    for key in map.keys() {
        if key != "on" {
            return Err(format!(
                "unknown mute option '{key}'; allowed option is: on (true or false)"
            ));
        }
    }
    let Some(on) = map.get("on").and_then(Value::as_bool) else {
        return Err("viu_video(\"mute\", id, options) requires on (true or false)".into());
    };
    Ok(on)
}

fn resolve_colour(ui: &egui::Ui, value: &Value) -> egui::Color32 {
    if let Some(c) = value.as_array() {
        return egui::Color32::from_rgb(
            crate::widgets::whole(&c[0]).unwrap_or(0) as u8,
            crate::widgets::whole(&c[1]).unwrap_or(0) as u8,
            crate::widgets::whole(&c[2]).unwrap_or(0) as u8,
        );
    }
    value
        .as_str()
        .and_then(|s| s.strip_prefix("design."))
        .and_then(|token| crate::appearance::colour(ui.ctx(), token))
        .unwrap_or(ui.visuals().panel_fill)
}

fn draw_centered_message(ui: &egui::Ui, rect: egui::Rect, text: &str) {
    let colour = ui.visuals().weak_text_color();
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(),
        egui::TextStyle::Body.resolve(ui.style()),
        colour,
        (rect.width() - 32.0).max(64.0),
    );
    job.halign = egui::Align::Center;
    let galley = ui.painter().layout_job(job);
    let pos = rect.center() - galley.rect.center().to_vec2();
    ui.painter()
        .with_clip_rect(rect)
        .galley(pos, galley, colour);
}

fn format_time(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

/// One picture further is a few hundredths of a second, so a film that stands
/// shows them. While it plays the same room stays free, or the bar would jump
/// at every pause.
fn clock_text(shown_ms: u64, duration_ms: Option<u64>, phase: Phase) -> String {
    let (shown, room) = if phase == Phase::Playing {
        (format_time(shown_ms), "   ")
    } else {
        (format_time_exact(shown_ms), "")
    };
    match duration_ms {
        Some(total) => format!("{shown} / {}{room}", format_time(total)),
        None => format!("{shown}{room}"),
    }
}

fn format_time_exact(ms: u64) -> String {
    format!("{}.{:02}", format_time(ms), ms % 1000 / 10)
}

/// Deterministic wire-speaking stub helper for unit and headless capture tests.
#[cfg(any(test, feature = "test-support"))]
pub mod test_stub {
    use media_play_wire::{
        Colour, Command, Event, PauseReason, Phase, PictureWriter, Position, SHM_FD, SoundStatus,
        VERSION, read_command, write_line,
    };
    use serde::Deserialize;
    use std::{
        fs::{File, OpenOptions},
        io::{self, Write},
        os::fd::FromRawFd,
        path::Path,
        time::Duration,
    };

    #[derive(Deserialize)]
    struct FrameSpec {
        #[serde(default)]
        pts_ns: i64,
        y: u8,
        u: u8,
        v: u8,
        #[serde(default = "default_colour")]
        colour: Colour,
    }

    fn default_colour() -> Colour {
        Colour {
            primaries: 1,
            transfer: 1,
            matrix: 1,
            full_range: true,
        }
    }

    #[derive(Deserialize)]
    struct Script {
        #[serde(default = "default_mode")]
        mode: String,
        #[serde(default = "default_width")]
        width: u32,
        #[serde(default = "default_height")]
        height: u32,
        #[serde(default = "default_duration")]
        duration_ms: Option<u64>,
        #[serde(default = "default_fps")]
        fps: Option<f64>,
        #[serde(default)]
        has_sound: bool,
        #[serde(default)]
        frames: Vec<FrameSpec>,
        #[serde(default)]
        version: Option<u32>,
        #[serde(default)]
        after_first_frame: bool,
        #[serde(default)]
        pid_file: Option<String>,
        #[serde(default)]
        command_log: Option<String>,
        #[serde(default)]
        retry_marker: Option<String>,
        /// How long a pause and a seek take to answer.
        #[serde(default)]
        slow_ms: u64,
        #[serde(default)]
        sound_status: Option<SoundStatus>,
        #[serde(default)]
        sound_message: Option<String>,
        #[serde(default)]
        end_on_play: bool,
        #[serde(default)]
        hold_seeks: bool,
        #[serde(default)]
        error_message: Option<String>,
        #[serde(default)]
        error_hint: Option<String>,
    }

    fn default_mode() -> String {
        "normal".into()
    }
    fn default_width() -> u32 {
        64
    }
    fn default_height() -> u32 {
        48
    }
    fn default_duration() -> Option<u64> {
        Some(5000)
    }
    fn default_fps() -> Option<f64> {
        Some(30.0)
    }

    fn log_cmd(path: Option<&str>, command: &Command) {
        if let Some(path) = path
            && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path)
        {
            let _ = write_line(&mut file, command);
        }
    }

    fn publish_frame(
        writer: &mut PictureWriter,
        stdout: &mut impl Write,
        width: u32,
        height: u32,
        spec: &FrameSpec,
    ) {
        let w = width as usize;
        let h = height as usize;
        let y = vec![spec.y; w * h];
        let uv_len = w.div_ceil(2) * h.div_ceil(2);
        let u = vec![spec.u; uv_len];
        let v = vec![spec.v; uv_len];
        if let Ok(Some(slot)) = writer.publish([&y, &u, &v]) {
            let _ = write_line(
                stdout,
                &Event::Frame {
                    slot,
                    pts_ns: spec.pts_ns,
                    colour: spec.colour,
                },
            );
        }
    }

    pub fn run(args: &[String]) {
        let Some(file_arg) = args.first() else {
            eprintln!("stub missing file argument");
            std::process::exit(2);
        };
        let raw = std::fs::read_to_string(file_arg).unwrap_or_else(|_| "{}".into());
        let mut script: Script = serde_json::from_str(&raw).unwrap_or_else(|_| Script {
            mode: "normal".into(),
            width: 64,
            height: 48,
            duration_ms: Some(5000),
            fps: Some(30.0),
            has_sound: false,
            frames: Vec::new(),
            version: None,
            after_first_frame: false,
            pid_file: None,
            command_log: None,
            retry_marker: None,
            slow_ms: 0,
            sound_status: None,
            sound_message: None,
            end_on_play: false,
            hold_seeks: false,
            error_message: None,
            error_hint: None,
        });

        if let Some(pid_file) = &script.pid_file {
            let _ = std::fs::write(pid_file, std::process::id().to_string());
        }

        if script.mode == "fail_once"
            && let Some(marker) = &script.retry_marker
        {
            if Path::new(marker).exists() {
                script.mode = "normal".into();
            } else {
                let _ = std::fs::write(marker, "failed");
                script.mode = "refuse".into();
            }
        }

        if script.mode == "pipewire_missing" {
            eprintln!(
                "error while loading shared libraries: libpipewire-0.3.so.0: cannot open shared object file"
            );
            std::process::exit(127);
        }

        let mut stdout = io::stdout().lock();

        if script.mode == "exit" && !script.after_first_frame {
            std::process::exit(1);
        }
        if script.mode == "rubbish" && !script.after_first_frame {
            let _ = writeln!(stdout, "{{not valid json");
            let _ = stdout.flush();
            std::process::exit(0);
        }
        if script.mode == "refuse" && !script.after_first_frame {
            let _ = write_line(
                &mut stdout,
                &Event::Error {
                    position_ms: 0,
                    message: script
                        .error_message
                        .unwrap_or_else(|| "Unsupported video format".into()),
                    hint: Some(
                        script
                            .error_hint
                            .unwrap_or_else(|| "Convert to AV1 WebM and try again".into()),
                    ),
                },
            );
            std::process::exit(1);
        }
        if script.mode == "hang_ready" {
            let mut stdin = io::stdin().lock();
            loop {
                match read_command(&mut stdin) {
                    Ok(None) | Err(_) => std::process::exit(0),
                    Ok(Some(Ok(Command::Close))) => std::process::exit(0),
                    Ok(Some(_)) => {}
                }
            }
        }

        // Duplicate SHM_FD cleanly as av-play does.
        // SAFETY: fcntl F_DUPFD_CLOEXEC takes no pointers.
        let fd = unsafe { libc::fcntl(SHM_FD, libc::F_DUPFD_CLOEXEC, 3) };
        if fd < 0 {
            let _ = write_line(
                &mut stdout,
                &Event::Error {
                    position_ms: 0,
                    message: "missing shared memory fd".into(),
                    hint: None,
                },
            );
            std::process::exit(1);
        }
        // SAFETY: parent created and owns the memory file with fixed layout.
        let file = unsafe { File::from_raw_fd(fd) };
        let mut writer = unsafe { PictureWriter::open(&file) }.unwrap_or_else(|e| {
            let _ = write_line(
                &mut stdout,
                &Event::Error {
                    position_ms: 0,
                    message: e.to_string(),
                    hint: None,
                },
            );
            std::process::exit(1);
        });

        let version = script.version.unwrap_or(VERSION);
        let _ = write_line(
            &mut stdout,
            &Event::Ready {
                version,
                width: script.width,
                height: script.height,
                duration_ms: script.duration_ms,
                fps: script.fps,
                has_sound: script.has_sound,
            },
        );
        if version != VERSION {
            std::thread::sleep(Duration::from_millis(200));
            std::process::exit(0);
        }

        if let Some(status) = script.sound_status {
            let _ = write_line(
                &mut stdout,
                &Event::Sound {
                    status,
                    position_ms: 0,
                    message: script.sound_message.clone(),
                },
            );
        }

        let mut position_ms: u64 = 0;
        writer.set_position(Position {
            position_ns: 0,
            monotonic_ns: super::monotonic_now_ns(),
            playing: false,
        });

        let mut frame_index = 0usize;
        if let Some(first) = script.frames.first() {
            publish_frame(&mut writer, &mut stdout, script.width, script.height, first);
            frame_index = 1;
        }

        if script.after_first_frame {
            // Give the parent a brief moment to read the first frame before faulting.
            let mut stdin = io::stdin().lock();
            if let Ok(Some(Ok(Command::Release { slot }))) = read_command(&mut stdin) {
                let _ = writer.release(slot);
            }
            match script.mode.as_str() {
                "exit" => std::process::exit(1),
                "rubbish" => {
                    let _ = writeln!(stdout, "not-json-after-frame");
                    let _ = stdout.flush();
                    std::process::exit(0);
                }
                "refuse" => {
                    let _ =
                        write_line(
                            &mut stdout,
                            &Event::Error {
                                position_ms,
                                message: script
                                    .error_message
                                    .unwrap_or_else(|| "Decode failed mid-stream".into()),
                                hint: Some(script.error_hint.unwrap_or_else(|| {
                                    "Seek past the damaged packet or retry".into()
                                })),
                            },
                        );
                    std::process::exit(1);
                }
                _ => {}
            }
        }

        let mut stdin = io::stdin().lock();
        let mut playing = false;
        let mut end_on_play = script.end_on_play;
        loop {
            match read_command(&mut stdin) {
                Ok(Some(Ok(command))) => {
                    log_cmd(script.command_log.as_deref(), &command);
                    match command {
                        Command::Close => std::process::exit(0),
                        Command::Release { slot } => {
                            let _ = writer.release(slot);
                        }
                        Command::Play => {
                            playing = true;
                            writer.set_position(Position {
                                position_ns: position_ms * 1_000_000,
                                monotonic_ns: super::monotonic_now_ns(),
                                playing: true,
                            });
                            let _ = write_line(
                                &mut stdout,
                                &Event::State {
                                    phase: Phase::Playing,
                                    position_ms,
                                    reason: None,
                                    dropped_frames: 0,
                                },
                            );
                            if frame_index < script.frames.len() {
                                publish_frame(
                                    &mut writer,
                                    &mut stdout,
                                    script.width,
                                    script.height,
                                    &script.frames[frame_index],
                                );
                                frame_index += 1;
                            }
                            if end_on_play {
                                end_on_play = false;
                                playing = false;
                                let end_ms = script.duration_ms.unwrap_or(position_ms);
                                position_ms = end_ms;
                                writer.set_position(Position {
                                    position_ns: position_ms * 1_000_000,
                                    monotonic_ns: super::monotonic_now_ns(),
                                    playing: false,
                                });
                                let _ = write_line(
                                    &mut stdout,
                                    &Event::Ended {
                                        position_ms,
                                        message: None,
                                    },
                                );
                            }
                        }
                        Command::Pause { reason } => {
                            std::thread::sleep(Duration::from_millis(script.slow_ms));
                            playing = false;
                            writer.set_position(Position {
                                position_ns: position_ms * 1_000_000,
                                monotonic_ns: super::monotonic_now_ns(),
                                playing: false,
                            });
                            let _ = write_line(
                                &mut stdout,
                                &Event::State {
                                    phase: Phase::Paused,
                                    position_ms,
                                    reason: Some(reason),
                                    dropped_frames: 0,
                                },
                            );
                        }
                        Command::Seek { ms, mode, id } => {
                            let _ = write_line(
                                &mut stdout,
                                &Event::State {
                                    phase: Phase::Seeking,
                                    position_ms,
                                    reason: None,
                                    dropped_frames: 0,
                                },
                            );
                            if script.hold_seeks {
                                continue;
                            }
                            position_ms = ms;
                            let exact = mode != media_play_wire::SeekMode::Keyframe;
                            std::thread::sleep(Duration::from_millis(script.slow_ms));
                            writer.set_position(Position {
                                position_ns: position_ms * 1_000_000,
                                monotonic_ns: super::monotonic_now_ns(),
                                playing,
                            });
                            let _ = write_line(
                                &mut stdout,
                                &Event::Seeked {
                                    id,
                                    position_ms,
                                    exact,
                                },
                            );
                            let _ = write_line(
                                &mut stdout,
                                &Event::State {
                                    phase: if playing {
                                        Phase::Playing
                                    } else {
                                        Phase::Paused
                                    },
                                    position_ms,
                                    reason: (!playing).then_some(PauseReason::User),
                                    dropped_frames: 0,
                                },
                            );
                        }
                        Command::Step { frames } => {
                            let step_ms = 33i64 * i64::from(frames);
                            position_ms = (position_ms as i64 + step_ms).max(0) as u64;
                            writer.set_position(Position {
                                position_ns: position_ms * 1_000_000,
                                monotonic_ns: super::monotonic_now_ns(),
                                playing: false,
                            });
                            if let Some(spec) = script.frames.last() {
                                publish_frame(
                                    &mut writer,
                                    &mut stdout,
                                    script.width,
                                    script.height,
                                    spec,
                                );
                            }
                            let _ = write_line(
                                &mut stdout,
                                &Event::State {
                                    phase: Phase::Paused,
                                    position_ms,
                                    reason: Some(PauseReason::User),
                                    dropped_frames: 0,
                                },
                            );
                        }
                        Command::Gain { .. } | Command::Advance { .. } => {}
                    }
                }
                Ok(Some(Err(_))) => {}
                Ok(None) | Err(_) => std::process::exit(0),
            }
        }
    }
}

#[cfg(test)]
mod line_tests {
    use super::*;

    #[test]
    fn the_helper_is_told_only_what_it_does_not_do_already() {
        let told = |phase, want_play, hidden, last_pause_reason| {
            let (tx, rx) = mpsc::sync_channel(4);
            let mut state = SessionState {
                phase,
                want_play,
                hidden,
                last_pause_reason,
                ready: true,
                halted_by: Some(PauseReason::Other),
                cmd_tx: Some(tx),
                ..Default::default()
            };
            state.settle("film");
            match rx.try_recv() {
                Ok(Command::Play) => "play",
                Ok(Command::Pause { reason }) => pause_reason_str(reason),
                _ => "",
            }
        };
        assert_eq!(told(Phase::Playing, true, false, None), "");
        assert_eq!(told(Phase::Playing, true, true, None), "hidden");
        assert_eq!(told(Phase::Playing, false, false, None), "other");
        assert_eq!(told(Phase::Seeking, true, true, None), "");
        for phase in [Phase::Ready, Phase::Paused, Phase::Ended] {
            assert_eq!(told(phase, true, false, None), "play");
            assert_eq!(told(phase, true, true, None), "");
            assert_eq!(told(phase, false, false, None), "");
        }
        // It catches up and goes on by itself.
        let stall = Some(PauseReason::Stall);
        assert_eq!(told(Phase::Paused, true, false, stall), "");
        // A stall from before the end does not hold up the next play.
        assert_eq!(told(Phase::Ended, true, false, stall), "play");
    }

    #[test]
    fn a_pause_that_can_not_be_sent_is_an_error() {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.try_send(Command::Play).unwrap();
        let mut state = SessionState {
            phase: Phase::Playing,
            ready: true,
            cmd_tx: Some(tx),
            ..Default::default()
        };
        state.settle("film");
        assert_eq!(state.phase, Phase::Error);
        assert_eq!(state.events.len(), 1);
        assert_eq!(state.events[0].action, "error");
        // Said once; a film that has failed takes a pause without a word.
        let reason = PauseReason::User;
        assert!(state.tell("film", Command::Pause { reason }).is_ok());
        assert_eq!(state.events.len(), 1);
        // Room in the queue again does not bring it back.
        rx.try_recv().unwrap();
        assert!(!state.send_command("film", Command::Step { frames: 1 }));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_film_that_stands_shows_hundredths() {
        assert_eq!(format_time_exact(57_766), "0:57.76");
        assert_eq!(format_time_exact(57_800), "0:57.80");
        assert_eq!(format_time_exact(3_600_009), "1:00:00.00");
        for total in [Some(169_000), None] {
            let playing = clock_text(57_766, total, Phase::Playing);
            assert!(!playing.contains('.'), "{playing}");
            for phase in [Phase::Ready, Phase::Paused, Phase::Seeking, Phase::Ended] {
                let still = clock_text(57_766, total, phase);
                assert!(still.starts_with("0:57.76"), "{still}");
                assert_eq!(still.len(), playing.len());
            }
        }
    }

    #[test]
    fn a_line_without_an_end_is_refused_at_the_limit() {
        let mut endless = BufReader::new(io::repeat(b'x'));
        assert!(matches!(
            read_bounded_line(&mut endless, 100_000),
            Ok(Some(Err(_)))
        ));
        let mut two = io::Cursor::new(b"ab\ncd".to_vec());
        assert_eq!(
            read_bounded_line(&mut two, 3).unwrap(),
            Some(Ok(b"ab\n".to_vec()))
        );
        assert_eq!(
            read_bounded_line(&mut two, 3).unwrap(),
            Some(Ok(b"cd".to_vec()))
        );
        assert_eq!(read_bounded_line(&mut two, 3).unwrap(), None);
    }
}
