// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Terminal model and PTY launch, including the issuing endpoint for native handoffs.
use crate::terminal::clusters::ClusterInterner;
pub use crate::terminal::clusters::{CellWidth, Clusters};
use crate::terminal::metrics::Metrics;
#[path = "mouse.rs"]
mod mouse;
pub use mouse::MouseModifiers;
#[path = "search.rs"]
mod search;
#[path = "selection.rs"]
mod selection;
use rio_vt::selection::SelectionRange;
use rio_vt::{
    ansi::CursorShape,
    corcovado::{Poll, PollOpt, Ready, Token, channel},
    crosswords::{Crosswords, CrosswordsSize, TermDamage, pos::Column, style::StyleFlags},
    event::{EventListener, Msg, RioEvent, WindowId, WindowSize, sync::FairMutex},
    performer::Machine,
    teletypewriter::{self, ChildEvent, EventedPty, ProcessReadWrite, WinsizeBuilder},
};
pub use rio_vt::{crosswords::pos::Side as SelectionSide, selection::SelectionType};
pub use search::{
    SearchColors, SearchOutcome, SearchPattern, SearchPoint, SearchRange, SearchRequest,
};
use std::{
    borrow::Cow,
    collections::VecDeque,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
#[path = "conformance.rs"]
mod conformance;
#[cfg(test)]
#[path = "startup_signals.rs"]
mod startup_signals;
#[test]
fn pending_input_cap_order_agent_refusal_and_notice_boundaries() {
    Terminal::assert_pending_input_and_notice();
}
#[test]
fn first_signal_key_keeps_the_shell_alive_for_typeahead() {
    let home = tempfile::tempdir().unwrap();
    for chord in ['c', '\\', 'z'] {
        let mut terminal = Terminal::empty(80, 24, 100);
        terminal.hold_launch();
        terminal.key(Key::Control(chord), Instant::now()).unwrap();
        let command = r#"print("FIRST_" .. "KEY")"#;
        for c in command.chars() {
            terminal.key(Key::Char(c), Instant::now()).unwrap();
        }
        terminal.key(Key::Enter, Instant::now()).unwrap();
        terminal
            .launch_in(
                crate::terminal::config::Settings {
                    config: Default::default(),
                    term: "xterm-256color".into(),
                },
                None,
                1,
                Some(home.path().to_string_lossy().into_owned()),
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !terminal.snapshot().contains("FIRST_KEY") {
            assert!(
                !terminal.listener.quit.load(Ordering::Acquire) && Instant::now() < deadline,
                "Ctrl+{chord} lost the shell or its typeahead: {}",
                terminal.snapshot()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            terminal.stats.lock().unwrap().input_written,
            command.len() as u64 + 1
        );
        terminal.shutdown();
    }
}
#[test]
fn first_interrupt_reaches_running_mixrc_and_direct_program() {
    let home = tempfile::tempdir().unwrap();
    let cwd = home.path().to_string_lossy().into_owned();
    std::fs::write(
        home.path().join(".mixrc"),
        "fn prompt()\nreturn \"AFTER_RC> \"\nend\n\
         print(\"IN_RC\")\n$until = time() + 30\nwhile time() < $until\nsleep(0.01)\nend\n",
    )
    .unwrap();
    let mix = crate::test_binaries::binary("mix", env!("CARGO_MANIFEST_DIR"));
    let cat = startup_signals::cat();
    for (program, shell) in [(&mix, true), (&cat, false)] {
        let mut terminal = Terminal::empty(80, 24, 100);
        terminal.default_shell = shell;
        terminal
            .launch_with(
                crate::terminal::config::Settings {
                    config: Default::default(),
                    term: "xterm-256color".into(),
                },
                None,
                1,
                LaunchSettings {
                    program: program.to_str().unwrap(),
                    home: None,
                    cwd: Some(cwd.clone()),
                    environment: vec![("HOME".into(), cwd.clone())],
                },
            )
            .unwrap();
        if shell {
            startup_signals::until(|| terminal.snapshot().contains("IN_RC"));
        } else {
            startup_signals::wait_for_cat(terminal.pid);
        }
        terminal.key(Key::Control('c'), Instant::now()).unwrap();
        startup_signals::until(|| {
            if shell {
                terminal.snapshot().contains("AFTER_RC>")
            } else {
                terminal.listener.quit.load(Ordering::Acquire)
            }
        });
        terminal.shutdown();
    }
}
#[test]
fn pending_input_flushes_through_metered_pty_before_later_input_and_latest_size_wins() {
    let home = tempfile::tempdir().unwrap();
    let mut terminal = Terminal::empty(80, 24, 100);
    terminal.hold_launch();
    terminal
        .listener
        .key(Key::Char('a'), Instant::now())
        .unwrap();
    terminal.paste("bc\n").unwrap();
    terminal.resize(90, 30, 0, 0);
    terminal.resize(100, 40, 0, 0);
    terminal
        .launch_with(
            crate::terminal::config::Settings {
                config: Default::default(),
                term: "xterm-256color".into(),
            },
            None,
            1,
            LaunchSettings {
                program: startup_signals::cat().to_str().unwrap(),
                home: None,
                cwd: Some(home.path().to_string_lossy().into_owned()),
                environment: Vec::new(),
            },
        )
        .unwrap();
    terminal.paste("later\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let snapshot = terminal.snapshot();
        if snapshot.contains("abc") && snapshot.contains("later") {
            assert!(snapshot.find("abc") < snapshot.find("later"));
            break;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        std::thread::sleep(Duration::from_millis(5));
    }
    let stats = terminal.stats.lock().unwrap();
    assert_eq!(stats.bytes_written, 10);
    assert_eq!(stats.input_written, 10);
    assert_eq!(stats.reply_written, 0);
    drop(stats);
    let writes = terminal.listener.writes.lock().unwrap();
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe {
            libc::ioctl(
                writes.pty.as_ref().unwrap().as_raw_fd(),
                libc::TIOCGWINSZ,
                &mut size,
            )
        },
        0
    );
    assert_eq!((size.ws_col, size.ws_row), (100, 40));
    drop(writes);
    terminal.shutdown();
}
pub type Stats = Arc<Mutex<Metrics>>;
type Grid = Arc<FairMutex<Crosswords<Listener>>>;
type WeakGrid = std::sync::Weak<FairMutex<Crosswords<Listener>>>;

fn rearm_damage(term: &mut Crosswords<Listener>) {
    term.reset_damage();
    term.damage_event_in_flight = false;
}

/// Rows changed since the last `rearm_damage`. Cursor changes are added by
/// capture, relative to the last consuming read. Scrolled-back views
/// are repainted whole: rio reports their damage in scrollback coordinates.
///
/// rio's `damage()` is not read-only. In insert mode (IRM) it calls
/// `mark_fully_damaged`, which after a rearm emits `RenderRoute`, which
/// `Listener` turns into a fresh damage token and wake: every snapshot would
/// schedule the next. Insert mode repaints whole anyway, so skip the call.
fn dirty_rows(term: &mut Crosswords<Listener>, previous_offset: usize) -> Vec<bool> {
    let mut dirty = vec![false; term.screen_lines()];
    if term.display_offset() != previous_offset
        || term.display_offset() != 0
        || term.mode().contains(rio_vt::crosswords::Mode::INSERT)
    {
        dirty.fill(true);
        return dirty;
    }
    match term.damage() {
        TermDamage::Partial(lines) => {
            for line in lines {
                if let Some(row) = dirty.get_mut(line.line) {
                    *row = true;
                }
            }
        }
        _ => dirty.fill(true),
    }
    dirty
}

#[derive(Clone, Copy)]
enum WriteSource {
    TimedInput(Instant),
    Paste,
    Reply,
}

impl WriteSource {
    fn is_input(self) -> bool {
        !matches!(self, Self::Reply)
    }

    fn signal_key(self, bytes: &[u8]) -> Option<i32> {
        // VINTR, VQUIT and VSUSP on the fresh PTY. A paste is opaque.
        match (self, bytes) {
            (Self::TimedInput(_), [3]) => Some(libc::SIGINT),
            (Self::TimedInput(_), [28]) => Some(libc::SIGQUIT),
            (Self::TimedInput(_), [26]) => Some(libc::SIGTSTP),
            _ => None,
        }
    }
}

struct Pending {
    remaining: usize,
    source: WriteSource,
    permit: Option<Arc<crate::terminal::control::Permit>>,
    control: bool,
}
#[derive(Default)]
struct Writes {
    #[cfg(test)]
    after_spawn: Option<fn(&Listener)>,
    #[cfg(test)]
    test_status: Option<Box<dyn Fn() -> String + Send>>,
    bell_until: Option<Instant>,
    launching: bool,
    starting_shell: Option<StartingShell>,
    launch_bytes: VecDeque<(Vec<u8>, WriteSource)>,
    launch_size: usize,
    #[cfg(test)]
    block_control: bool,
    pty: Option<OwnedFd>,
    group: i32,
    sender: Option<channel::Sender<Msg>>,
    pending: VecDeque<Pending>,
    // Only Bus/control input consumes the bounded admission budget. Human
    // input and VT replies must remain admissible while a paste drains.
    control_bytes: usize,
    foreground: u64,
    last_permit: Option<Arc<crate::terminal::control::Permit>>,
}

struct StartingShell {
    pid: i32,
    deadline: Instant,
}

fn signal_bit(signal: i32) -> u64 {
    1 << (signal - 1)
}

fn handled_signals(status: &str) -> Option<u64> {
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .map(str::trim)
    };
    // Term execs env, which execs the prefix's mix. A later exec can keep
    // both the pid and the foreground group but change the program.
    if !matches!(field("Name:")?, "mix" | "env") {
        return None;
    }
    let mask = |name| u64::from_str_radix(field(name)?, 16).ok();
    // Mix briefly blocks signals while starting threads. SigBlk describes
    // one thread and a pending signal can still kill Mix on unblock.
    Some(mask("SigCgt:")? | mask("SigIgn:")?)
}

impl Writes {
    // Run under the writer lock just before spawn. Input admitted during
    // spawn or Machine setup stays in the queue for the live PTY check.
    fn prepare_shell_input(&mut self) {
        let mut line_start = Some(0);
        for (bytes, source) in std::mem::take(&mut self.launch_bytes) {
            if let Some(signal) = source.signal_key(&bytes) {
                if signal == libc::SIGINT && !self.launch_bytes.is_empty() {
                    if let Some(start) = line_start
                        && start < self.launch_bytes.len()
                    {
                        // Cancel unfinished typing before Enter can submit it.
                        self.launch_bytes.truncate(start);
                    } else {
                        // An entered command or an opaque paste needs the
                        // interrupt itself, in order, at the live PTY.
                        self.launch_bytes.push_back((bytes, source));
                        line_start = Some(self.launch_bytes.len());
                    }
                }
                continue;
            }
            if matches!(bytes.last(), Some(b'\r' | b'\n')) {
                line_start = Some(self.launch_bytes.len() + 1);
            } else if matches!(source, WriteSource::Paste) {
                line_start = None;
            }
            self.launch_bytes.push_back((bytes, source));
        }
        self.launch_size = self.launch_bytes.iter().map(|(bytes, _)| bytes.len()).sum();
    }

    fn shell_status(&self, pid: i32) -> io::Result<String> {
        #[cfg(test)]
        if let Some(status) = &self.test_status {
            return Ok(status());
        }
        let mut status = String::new();
        std::fs::File::open(format!("/proc/{pid}/status"))?
            .take(8192)
            .read_to_string(&mut status)?;
        Ok(status)
    }

    // Only the Machine thread probes the child. It is also the sole reaper
    // until it exits, so the pid cannot be reused between check and read.
    fn hold_signal(&mut self, signal: i32) -> bool {
        let Some(shell) = self.starting_shell.take() else {
            return false;
        };
        if self.group != shell.pid || Instant::now() >= shell.deadline {
            return false;
        }
        let Some(handled) = self
            .shell_status(shell.pid)
            .ok()
            .as_deref()
            .and_then(handled_signals)
        else {
            return false;
        };
        let all = signal_bit(libc::SIGINT) | signal_bit(libc::SIGQUIT) | signal_bit(libc::SIGTSTP);
        if handled & all != all {
            self.starting_shell = Some(shell);
        }
        handled & signal_bit(signal) == 0
    }
}

#[derive(Clone)]
pub struct Listener {
    grid: Arc<OnceLock<WeakGrid>>,
    damage: SyncSender<()>,
    wake: Arc<OnceLock<Wake>>,
    writes: Arc<Mutex<Writes>>,
    stats: Stats,
    pub quit: Arc<AtomicBool>,
    title: Arc<Mutex<String>>,
    title_changed: Arc<OnceLock<Arc<tokio::sync::Notify>>>,
    clipboard: Arc<ClipboardQueue>,
}

/// The most OSC 52 text one write may carry: 1 MiB. A larger write is
/// refused (logged), so a program cannot fill the clipboard without bound.
pub const OSC52_LIMIT: usize = 1 << 20;
/// The most clipboard requests a pane holds before the window takes them.
const CLIPBOARD_QUEUE: usize = 16;

/// A clipboard request a program made with OSC 52, for the window to carry out.
#[derive(Clone)]
pub enum ClipboardRequest {
    /// Set the clipboard (`primary`: the primary selection) to `text`.
    Store { primary: bool, text: String },
    /// Answer with the clipboard: write `reply(text)` back to the program
    /// ([`Terminal::clipboard_reply`]). Only queued while reads are allowed.
    Load {
        primary: bool,
        reply: Arc<dyn Fn(&str) -> String + Send + Sync>,
    },
}

impl std::fmt::Debug for ClipboardRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Store { primary, text } => f
                .debug_struct("Store")
                .field("primary", primary)
                .field("bytes", &text.len())
                .finish(),
            Self::Load { primary, .. } => f.debug_struct("Load").field("primary", primary).finish(),
        }
    }
}

/// OSC 52 requests waiting for the window, and whether reads are allowed.
#[derive(Default)]
struct ClipboardQueue {
    requests: Mutex<std::collections::VecDeque<ClipboardRequest>>,
    read_allowed: AtomicBool,
}

impl Listener {
    /// Queue an OSC 52 request (oldest dropped past [`CLIPBOARD_QUEUE`]).
    fn clipboard(&self, request: ClipboardRequest) {
        let mut requests = self.clipboard.requests.lock().unwrap();
        if requests.len() >= CLIPBOARD_QUEUE {
            requests.pop_front();
        }
        requests.push_back(request);
        drop(requests);
        self.wake();
    }
    /// Call only after dropping the writes lock: the parser takes grid then
    /// writes when answering VT queries. A weak link avoids a grid/listener cycle.
    fn follow_input(&self) {
        if let Some(grid) = self.grid.get().and_then(std::sync::Weak::upgrade) {
            let mut term = grid.lock();
            if term.display_offset() != 0 {
                term.scroll_display(rio_vt::crosswords::grid::Scroll::Bottom);
                self.dirty();
            }
        }
    }
    pub(crate) fn title(&self) -> String {
        self.title.lock().unwrap().clone()
    }
    #[cfg(test)]
    pub(crate) fn watch_title(&self, notify: Arc<tokio::sync::Notify>) {
        let _ = self.title_changed.set(notify);
    }
    fn set_title(&self, title: String) {
        let title = sanitise_title(&title);
        let mut current = self.title.lock().unwrap();
        if *current == title {
            return;
        }
        *current = title;
        drop(current);
        if let Some(notify) = self.title_changed.get() {
            notify.notify_one();
        }
        self.wake();
    }
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn test_input_receiver(&self) -> channel::Receiver<Msg> {
        let (sender, receiver) = channel::channel();
        self.writes.lock().unwrap().sender = Some(sender);
        receiver
    }
    /// Capture queued PTY input without exposing Rio types to frontend tests.
    #[cfg(feature = "test-support")]
    pub fn test_input_reader(&self) -> impl Fn() -> Option<Vec<u8>> + use<> {
        let receiver = self.test_input_receiver();
        move || {
            while let Ok(message) = receiver.try_recv() {
                if let Msg::Input(bytes) = message {
                    return Some(bytes.into_owned());
                }
            }
            None
        }
    }
    #[cfg(test)]
    pub(crate) fn block_control_writes(&self, block: bool) {
        self.writes.lock().unwrap().block_control = block;
    }
    pub fn wake(&self) {
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }
    fn dirty(&self) {
        self.stats.lock().unwrap().wakes += 1;
        let _ = self.damage.try_send(());
        self.wake();
    }
    fn write_reply(&self, bytes: Vec<u8>) -> Result<(), String> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut writes = self.writes.lock().unwrap();
        self.enqueue(&mut writes, bytes, WriteSource::Reply, None, false)
    }
    fn enqueue(
        &self,
        writes: &mut Writes,
        bytes: Vec<u8>,
        source: WriteSource,
        permit: Option<Arc<crate::terminal::control::Permit>>,
        control: bool,
    ) -> Result<(), String> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.quit.load(Ordering::Acquire) {
            return Err("terminal closing".into());
        }
        let control = control || permit.is_some();
        if writes.launching {
            if !source.is_input() {
                // Replies belong to the PTY that issued the query.
                return Ok(());
            }
            if control {
                return Err("pending: Bus session launch unresolved".into());
            }
            if bytes.len() > 65536_usize.saturating_sub(writes.launch_size) {
                writes.bell_until = Some(Instant::now() + Duration::from_millis(200));
                // Visible bell, with an error for paste callers. Refuse the
                // whole event; never admit a prefix of a key/paste sequence.
                self.dirty();
                return Err("pending input queue full (64 KiB)".into());
            }
            writes.launch_size += bytes.len();
            writes.launch_bytes.push_back((bytes, source));
            return Ok(());
        }
        if control && bytes.len() > 65536_usize.saturating_sub(writes.control_bytes) {
            return Err("PTY input queue full".into());
        }
        let sender = writes.sender.as_ref().ok_or("PTY unavailable")?.clone();
        let len = bytes.len();
        // Serialise enqueue and accounting with actual writes, including VT replies.
        sender
            .send(Msg::Input(Cow::Owned(bytes)))
            .map_err(|e| e.to_string())?;
        if control {
            writes.control_bytes += len;
        }
        writes.pending.push_back(Pending {
            remaining: len,
            source,
            permit,
            control,
        });
        Ok(())
    }
    // Synthetic keys assert foreground authority exactly like real ones:
    // revoke any delegated control writer before enqueuing, mirroring key().
    // The empty-bytes early return is deliberately BEFORE the revoke, unlike
    // key() which revokes unconditionally: a no-op write must not invalidate
    // a live control writer.
    pub fn type_text(&self, text: &str) -> Result<(), String> {
        self.type_text_in_lane(text, false)
    }
    /// Legacy diagnostic Bus input is still bounded, even without a permit.
    pub(crate) fn bus_text(&self, text: &str) -> Result<(), String> {
        self.type_text_in_lane(text, true)
    }
    fn type_text_in_lane(&self, text: &str, control: bool) -> Result<(), String> {
        if control && self.writes.lock().unwrap().launching {
            return Err("pending: Bus session launch unresolved".into());
        }
        let bytes = encode_text(text)?;
        if bytes.is_empty() {
            return Ok(());
        }
        let mut writes = self.writes.lock().unwrap();
        Self::revoke_writer(&mut writes);
        self.enqueue(
            &mut writes,
            bytes,
            WriteSource::TimedInput(Instant::now()),
            None,
            control,
        )?;
        drop(writes);
        self.follow_input();
        Ok(())
    }
    pub fn key(&self, key: Key, at: Instant) -> Result<(), String> {
        self.keys(&[key], at)
    }
    fn keys(&self, keys: &[Key], at: Instant) -> Result<(), String> {
        let mut writes = self.writes.lock().unwrap();
        Self::revoke_writer(&mut writes);
        let bytes: Vec<u8> = keys.iter().flat_map(|key| encode(*key)).collect();
        let sends_bytes = !bytes.is_empty();
        self.enqueue(&mut writes, bytes, WriteSource::TimedInput(at), None, false)?;
        drop(writes);
        if sends_bytes {
            self.follow_input();
        }
        Ok(())
    }
    fn revoke_writer(writes: &mut Writes) {
        writes.foreground = writes.foreground.saturating_add(1);
        if let Some(permit) = writes.last_permit.take() {
            permit.revoke();
        }
        for pending in &writes.pending {
            if let Some(permit) = &pending.permit {
                permit.revoke();
            }
        }
    }
    pub fn revoke_control(&self) {
        Self::revoke_writer(&mut self.writes.lock().unwrap_or_else(|e| e.into_inner()));
    }
    pub fn foreground_generation(&self) -> u64 {
        let mut writes = self.writes.lock().unwrap();
        Self::check_foreground(&mut writes);
        writes.foreground + 1
    }
    fn check_foreground(writes: &mut Writes) -> bool {
        let Some(fd) = &writes.pty else {
            return false;
        };
        // The descriptor is owned for the entire locked query; PID/name
        // inference never establishes input authority.
        let group = unsafe { libc::tcgetpgrp(fd.as_raw_fd()) };
        if group != writes.group {
            Self::revoke_writer(writes);
            writes.group = group;
        }
        group > 0
    }
    pub fn control_text(
        &self,
        text: &str,
        generation: u64,
        permit: Arc<crate::terminal::control::Permit>,
    ) -> Result<(), &'static str> {
        let bytes = encode_text(text).map_err(|_| "INVALID_ARGUMENT")?;
        let sends_bytes = !bytes.is_empty();
        let mut writes = self.writes.lock().unwrap();
        if writes.launching {
            return Err("pending");
        }
        if !Self::check_foreground(&mut writes) {
            return Err("FORBIDDEN");
        }
        if generation != writes.foreground + 1 {
            return Err("STALE_GENERATION");
        }
        if !permit.valid() {
            return Err("FORBIDDEN");
        }
        self.enqueue(
            &mut writes,
            bytes,
            WriteSource::TimedInput(Instant::now()),
            Some(permit.clone()),
            true,
        )
        .map_err(|_| "RESOURCE_LIMIT")?;
        writes.last_permit = Some(permit);
        drop(writes);
        if sends_bytes {
            self.follow_input();
        }
        Ok(())
    }
}
/// The catch-all's message (T11): the event's Debug name, which is stable
/// across rio-vt's compiled feature sets. The discriminant index it
/// replaced shifts when variants compile out — without the `graphics`
/// feature `Discriminant(28)` was MouseCursorDirty — so the number named
/// nothing a reader could look up.
fn dropped_event(event: &RioEvent) -> String {
    format!("term unsupported VT event dropped: {event:?}")
}

impl EventListener for Listener {
    fn send_event(&self, event: RioEvent, _: WindowId) {
        match event {
            // Expected and frequent (T11): OSC 0/2 titles, most shell
            // prompts — consumed here as the pane title, which is what
            // feeds tab titles; the tab-title follow-up is TODO-term T3.
            RioEvent::Title(title) | RioEvent::TitleWithSubtitle(title, _) => self.set_title(title),
            RioEvent::ResetTitle => self.set_title(String::new()),
            RioEvent::PtyWrite(_, text) => {
                if let Err(e) = self.write_reply(text.into_bytes()) {
                    eprintln!("PTY reply failed: {e}");
                }
            }
            RioEvent::TerminalDamaged(_) => {
                // Machine calls this after parser.advance, while holding the grid lock.
                self.stats.lock().unwrap().parsed_boundary();
                self.dirty();
            }
            RioEvent::Render | RioEvent::RenderRoute(_) => self.dirty(),
            RioEvent::ChildExited(_, status) => {
                eprintln!("DIAGNOSTIC child exited/reaped by Machine: {status:?}");
                self.quit.store(true, Ordering::Release);
                self.dirty();
            }
            RioEvent::Exit | RioEvent::Quit | RioEvent::CloseTerminal(_) => {
                self.quit.store(true, Ordering::Release);
                self.wake();
            }
            // Expected and harmless (T11): the grid asks the host to
            // re-decide the mouse-cursor shape on every scroll and
            // mouse-mode DECSET, and this frontend has no host cursor.
            RioEvent::MouseCursorDirty => {}
            // OSC 52 write: always allowed, within OSC52_LIMIT.
            RioEvent::ClipboardStore(kind, text) => {
                if text.len() > OSC52_LIMIT {
                    eprintln!(
                        "term: warning: OSC 52 clipboard write of {} bytes refused (limit {OSC52_LIMIT})",
                        text.len()
                    );
                } else {
                    let primary = kind == rio_vt::clipboard::ClipboardType::Selection;
                    self.clipboard(ClipboardRequest::Store { primary, text });
                }
            }
            // OSC 52 query: answered only when the setting allows reads.
            RioEvent::ClipboardLoad(_, kind, reply) => {
                if self.clipboard.read_allowed.load(Ordering::Acquire) {
                    let primary = kind == rio_vt::clipboard::ClipboardType::Selection;
                    self.clipboard(ClipboardRequest::Load { primary, reply });
                } else {
                    eprintln!(
                        "term: OSC 52 clipboard query refused (terminal.clipboard.osc52_read is off)"
                    );
                }
            }
            other => eprintln!("{}", dropped_event(&other)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Interrupt,
    Eof,
    Escape,
    Home,
    End,
    Delete,
    PageUp,
    PageDown,
    Control(char),
    /// A cursor key with xterm modifiers: CSI 1 ; `modifier` `code`, e.g.
    /// Alt+Left is `code` b'D' with `modifier` 3.
    Modified {
        code: u8,
        modifier: u8,
    },
}
pub fn encode(key: Key) -> Vec<u8> {
    match key {
        Key::Char(c) if !c.is_control() => c.encode_utf8(&mut [0; 4]).as_bytes().to_vec(),
        Key::Char(_) => Vec::new(),
        Key::Enter => vec![b'\r'],
        Key::Backspace => vec![127],
        Key::Tab => vec![b'\t'],
        Key::Up => b"\x1b[A".to_vec(),
        Key::Down => b"\x1b[B".to_vec(),
        Key::Right => b"\x1b[C".to_vec(),
        Key::Left => b"\x1b[D".to_vec(),
        Key::Interrupt => vec![3],
        Key::Eof => vec![4],
        Key::Escape => vec![27],
        Key::Home => b"\x1b[H".to_vec(),
        Key::End => b"\x1b[F".to_vec(),
        Key::Delete => b"\x1b[3~".to_vec(),
        Key::PageUp => b"\x1b[5~".to_vec(),
        Key::PageDown => b"\x1b[6~".to_vec(),
        Key::Control(c) if c.is_ascii_alphabetic() => vec![c.to_ascii_lowercase() as u8 - b'a' + 1],
        // The conventional control punctuation: Ctrl+@ and Ctrl+Space NUL,
        // Ctrl+[ ESC, Ctrl+\ FS, Ctrl+] GS, Ctrl+^ RS, Ctrl+_ US.
        Key::Control(c @ ('@' | '[' | '\\' | ']' | '^' | '_')) => vec![c as u8 & 0x1f],
        Key::Control(' ') => vec![0],
        Key::Modified { code, modifier } => {
            let mut bytes = format!("\x1b[1;{modifier}").into_bytes();
            bytes.push(code);
            bytes
        }
        Key::Control(_) => Vec::new(),
    }
}
pub fn encode_text(text: &str) -> Result<Vec<u8>, String> {
    if text.len() > 8192 {
        return Err("DIAGNOSTIC type limit is 8192 bytes".into());
    }
    let mut bytes = Vec::new();
    for c in text.chars() {
        let key = match c {
            '\r' | '\n' => Key::Enter,
            '\t' => Key::Tab,
            '\u{7f}' | '\u{8}' => Key::Backspace,
            '\u{3}' => Key::Interrupt,
            '\u{4}' => Key::Eof,
            c if c.is_ascii() && !c.is_control() => Key::Char(c),
            _ => {
                return Err(
                    "DIAGNOSTIC type accepts ASCII, newline, tab, backspace, Ctrl+C/D".into(),
                );
            }
        };
        bytes.extend(encode(key));
    }
    Ok(bytes)
}

// Delegate readiness and session ownership to Rio, instrument only real I/O.
struct MeteredPty {
    pty: teletypewriter::Pty,
    listener: Listener,
    session_exit: Option<Box<dyn Fn() + Send + Sync>>,
}
impl Read for MeteredPty {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let n = self.pty.read(bytes)?;
        if n > 0 {
            let mut stats = self.listener.stats.lock().unwrap();
            stats.reads += 1;
            stats.bytes_read += n as u64;
            stats.last_read = Some(Instant::now());
        }
        Ok(n)
    }
}
impl Write for MeteredPty {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut writes = self.listener.writes.lock().unwrap();
        Listener::check_foreground(&mut writes);
        #[cfg(test)]
        if writes.block_control && writes.pending.front().is_some_and(|p| p.permit.is_some()) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        // Keep revocation, human admission and actual writes ordered. Rio may
        // retain an unwritten remainder; report discarded bytes as consumed to
        // its queue, never write them or count them as delivered PTY input.
        let limit = writes
            .pending
            .front()
            .map_or(bytes.len(), |p| p.remaining.min(bytes.len()));
        if writes.starting_shell.is_some()
            && let Some(pending) = writes.pending.front()
            && !pending.control
            && let Some(signal) = pending.source.signal_key(&bytes[..limit])
            && writes.hold_signal(signal)
        {
            // Rio keeps the original FIFO entry on WouldBlock. Its PTY is
            // level-triggered, so back off without holding the input lock.
            drop(writes);
            std::thread::sleep(Duration::from_millis(1));
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let discarded = writes
            .pending
            .front()
            .is_some_and(|p| p.permit.as_ref().is_some_and(|p| !p.valid()));
        let n = if discarded {
            limit
        } else {
            self.pty.write(&bytes[..limit])?
        };
        let mut stats = self.listener.stats.lock().unwrap();
        if !discarded {
            stats.bytes_written += n as u64;
        }
        let mut left = n;
        while left > 0 {
            let Some(pending) = writes.pending.front_mut() else {
                break;
            };
            let consumed = left.min(pending.remaining);
            if !discarded && let Some(permit) = &pending.permit {
                permit.written.fetch_add(consumed as u64, Ordering::Release);
            }
            if !discarded {
                match pending.source {
                    WriteSource::TimedInput(at) => {
                        stats.input_written += consumed as u64;
                        stats.key_write.add(at.elapsed());
                    }
                    WriteSource::Paste => stats.input_written += consumed as u64,
                    WriteSource::Reply => stats.reply_written += consumed as u64,
                }
            }
            pending.remaining -= consumed;
            left -= consumed;
            let control = pending.control;
            if pending.remaining == 0 {
                writes.pending.pop_front();
            }
            if control {
                writes.control_bytes -= consumed;
            }
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.pty.flush()
    }
}
impl ProcessReadWrite for MeteredPty {
    type Reader = Self;
    type Writer = Self;
    fn reader(&mut self) -> &mut Self {
        self
    }
    fn writer(&mut self) -> &mut Self {
        self
    }
    fn read_token(&self) -> Token {
        self.pty.read_token()
    }
    fn write_token(&self) -> Token {
        self.pty.write_token()
    }
    fn set_winsize(&mut self, size: WinsizeBuilder) -> io::Result<()> {
        self.pty.set_winsize(size)
    }
    fn register(
        &mut self,
        poll: &Poll,
        tokens: &mut dyn Iterator<Item = Token>,
        ready: Ready,
        opts: PollOpt,
    ) -> io::Result<()> {
        self.pty.register(poll, tokens, ready, opts)
    }
    fn reregister(&mut self, poll: &Poll, ready: Ready, opts: PollOpt) -> io::Result<()> {
        self.pty.reregister(poll, ready, opts)
    }
    fn deregister(&mut self, poll: &Poll) -> io::Result<()> {
        self.pty.deregister(poll)
    }
}
impl EventedPty for MeteredPty {
    fn child_event_token(&self) -> Token {
        self.pty.child_event_token()
    }
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        let event = self.pty.next_child_event();
        if event.is_some() {
            self.listener.writes.lock().unwrap().starting_shell = None;
            if let Some(notify) = self.session_exit.take() {
                notify();
            }
        }
        event
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub c: char,
    /// Full cluster in `Screen::clusters`; zero keeps a scalar inline.
    pub extra: u32,
    pub width: CellWidth,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub bold: bool,
}
pub struct Screen {
    pub cursor_colour: [u8; 3],
    pub clusters: Clusters,
    pub cols: usize,
    pub rows: usize,
    /// Viewport identity for raster invalidation; captured under the grid lock.
    pub display_offset: usize,
    pub cursor: (usize, usize),
    pub cursor_visible: bool,
    pub cells: Vec<Cell>,
    pub updated: Instant,
}
/// A consuming read for a frontend that repaints by row.
pub struct GridSnapshot {
    pub screen: Screen,
    /// One flag per visible row: true when that row may differ from the
    /// previous consuming read. All true after a resize, a viewport change, a
    /// full-screen mode change or on the first read.
    pub dirty_rows: Vec<bool>,
}
/// Frontend-neutral requests to move the history viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollRequest {
    Lines(i64),
    Pages(i64),
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// Default foreground, background and, when the scheme has its own terminal
/// palette, the sixteen ANSI colours.
type ThemeColours = ([u8; 3], [u8; 3], Option<[[u8; 3]; 16]>);

pub struct Terminal {
    rebind_wake: Option<std::thread::Thread>,
    default_shell: bool,
    pub(crate) rebind_requested: bool,
    pub(crate) rebind_attempted: bool,
    pub(crate) pending_owner: Option<(crate::terminal::session_actor::NativeSession, u64)>,
    pub(crate) launch_notice: Option<String>,
    pub(crate) launch_created: Option<Instant>,
    #[cfg(test)]
    pub before_pty_cleanup: Option<Box<dyn FnMut() + Send>>,
    session: Option<crate::terminal::native_session::PaneSession>,
    pub listener: Listener,
    pub stats: Stats,
    grid: Grid,
    /// Updated only by consuming captures, under the grid lock.
    captured_offset: Mutex<usize>,
    default_colours: Mutex<Option<ThemeColours>>,
    prompt_colour: Mutex<Option<[u8; 3]>>,
    captured_colours: Mutex<Option<ThemeColours>>,
    damage: Mutex<Receiver<()>>,
    captured_cursor: Mutex<Option<((usize, usize), bool)>>,
    captured_selection: Mutex<Option<SelectionRange>>,
    captured_search: Mutex<Option<(SearchRange, SearchColors)>>,
    clusters: Mutex<ClusterInterner>,
    pub pid: i32,
    thread: Option<JoinHandle<(Machine<MeteredPty, Listener>, rio_vt::performer::State)>>,
}
/// Bounded WNOHANG reap of a single direct child (mirrors the shutdown reaper):
/// used on a start-time Machine-spawn failure so the SIGHUP'd child can't zombie.
/// ECHILD means it was already reaped; timeout logs and returns rather than hang.
fn reap_child(pid: i32, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let mut status = 0;
        let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if rc == pid || (rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD))
        {
            return;
        }
        if Instant::now() >= deadline {
            eprintln!("DIAGNOSTIC start-failure child reap timed out for pid {pid}");
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct LaunchSettings<'a> {
    /// The prefix's Mix — the only shell Term spawns (mandate: Mix is the
    /// shell). Probed for executability before spawn; see `Terminal::start_session`.
    program: &'a str,
    home: Option<String>,
    cwd: Option<String>,
    environment: Vec<(String, String)>,
}

pub(crate) fn validate_cwd(cwd: &str) -> Result<(), String> {
    let path = std::path::Path::new(cwd);
    if !path.is_absolute() || !path.is_dir() {
        return Err("invalid-argument: cwd must be an absolute existing directory".into());
    }
    let path = std::ffi::CString::new(cwd)
        .map_err(|_| "invalid-argument: cwd contains NUL".to_string())?;
    // SAFETY: path is NUL-terminated and alive for this effective-ID check.
    if unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) } != 0
    {
        return Err("invalid-argument: cwd is not searchable by the current user".into());
    }
    Ok(())
}

fn launch_directory(term_cwd: Option<String>, home: Option<String>) -> Result<String, String> {
    term_cwd
        .filter(|dir| {
            if dir.is_empty() || !std::path::Path::new(dir).is_dir() {
                return false;
            }
            let Ok(path) = std::ffi::CString::new(dir.as_bytes()) else {
                return false;
            };
            // SAFETY: path is NUL-terminated and alive for this effective-ID check.
            unsafe {
                libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) == 0
            }
        })
        .or(home)
        .ok_or_else(|| "HOME is required".into())
}

fn handoff_endpoint(fd: &crate::terminal::session_fd::LaunchFd) -> io::Result<&str> {
    fd.endpoint()
        .ok_or_else(|| io::Error::other("a launch handoff requires the parent's broker endpoint"))?
        .to_str()
        .ok_or_else(|| io::Error::other("broker endpoint is not valid UTF-8"))
}

/// Titles are single-line labels, bounded in UTF-8 bytes at both ingest points.
pub(crate) fn sanitise_title(title: &str) -> String {
    let mut out = String::new();
    for c in title
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
    {
        if out.len() + c.len_utf8() > 256 {
            break;
        }
        out.push(c);
    }
    out
}

// Reserve ample space for metadata, identity and transport headers below the
// MCP 1 MiB and Bus 8 MiB limits. Budget JSON-escaped bytes too, even though
// the native reply body is plain text.
const SNAPSHOT_TEXT_BYTES: usize = 512 * 1024;

pub(crate) struct TextSnapshot {
    cols: usize,
    rows: usize,
    cursor: (usize, usize),
    pid: i32,
    summary: String,
    contents: bool,
    lines: Vec<Vec<char>>,
    truncated: bool,
}

impl TextSnapshot {
    pub(crate) fn render(self) -> String {
        let mut out = format!(
            "cols={} rows={} cursor={},{} child_pid={} truncated={} lines_returned={}\n{}\n",
            self.cols,
            self.rows,
            self.cursor.0,
            self.cursor.1,
            self.pid,
            self.truncated,
            self.lines.len(),
            self.summary
        );
        if self.contents {
            out.push_str("--- screen ---\n");
            for line in self.lines {
                out.extend(line);
                out.push('\n');
            }
        }
        out
    }
}

impl Terminal {
    #[cfg(test)]
    fn assert_pending_input_and_notice() {
        let mut terminal = Self::empty(80, 24, 100);
        let now = Instant::now();
        terminal.launch_created = Some(now);
        terminal.hold_launch();
        terminal.listener.key(Key::Char('a'), now).unwrap();
        terminal.paste("bc").unwrap();
        assert!(
            terminal
                .listener
                .bus_text("agent")
                .unwrap_err()
                .contains("pending")
        );
        assert_eq!(
            terminal.launch_label(now + Duration::from_millis(299)),
            None
        );
        assert_eq!(
            terminal.launch_label(now + Duration::from_millis(300)),
            Some("Attaching Bus session…")
        );
        {
            let writes = terminal.listener.writes.lock().unwrap();
            let bytes: Vec<_> = writes
                .launch_bytes
                .iter()
                .flat_map(|(bytes, _)| bytes.clone())
                .collect();
            assert_eq!(bytes, b"abc");
        }
        terminal.paste(&"x".repeat(65533)).unwrap();
        assert!(terminal.paste("z").unwrap_err().contains("64 KiB"));
        assert_eq!(terminal.listener.writes.lock().unwrap().launch_size, 65536);
        assert!(terminal.input_bell(Instant::now()));
        terminal.failed_launch();
        terminal.launch_notice = Some("mint floor".into());
        assert_eq!(
            terminal.launch_label(now + Duration::from_secs(60)),
            Some("no Bus session")
        );
        terminal.retire();
        assert!(
            terminal
                .listener
                .writes
                .lock()
                .unwrap()
                .launch_bytes
                .is_empty()
        );
    }

    /// A synchronous VT fixture with no PTY, child process or reader thread.
    /// Frontend tests opt in through their dev-dependency's `test-support` feature.
    pub(crate) fn empty(cols: usize, rows: usize, scrollback: usize) -> Self {
        let stats = Arc::new(Mutex::new(Metrics::default()));
        let (damage, rx) = mpsc::sync_channel(1);
        let listener = Listener {
            grid: Arc::new(OnceLock::new()),
            damage,
            wake: Arc::new(OnceLock::new()),
            writes: Arc::new(Mutex::new(Writes::default())),
            stats: stats.clone(),
            quit: Arc::new(AtomicBool::new(false)),
            title: Arc::new(Mutex::new(String::new())),
            title_changed: Arc::new(OnceLock::new()),
            clipboard: Arc::default(),
        };
        let grid = Crosswords::new(
            CrosswordsSize::new(cols, rows),
            CursorShape::Block,
            listener.clone(),
            WindowId::from(0),
            0,
            scrollback,
        );
        let grid = Arc::new(FairMutex::new(grid));
        let _ = listener.grid.set(Arc::downgrade(&grid));
        Self {
            rebind_wake: None,
            default_shell: false,
            rebind_requested: false,
            rebind_attempted: false,
            launch_notice: None,
            launch_created: None,
            pending_owner: None,
            #[cfg(test)]
            before_pty_cleanup: None,
            session: None,
            listener,
            stats,
            grid,
            captured_offset: Mutex::new(0),
            default_colours: Mutex::new(None),
            prompt_colour: Mutex::new(None),
            captured_colours: Mutex::new(None),
            damage: Mutex::new(rx),
            captured_cursor: Mutex::new(None),
            captured_selection: Mutex::new(None),
            captured_search: Mutex::new(None),
            clusters: Mutex::new(ClusterInterner::default()),
            pid: 0,
            thread: None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn from_test_vt(cols: usize, rows: usize, bytes: &[u8]) -> Self {
        let terminal = Self::empty(cols, rows, 1000);
        rio_vt::performer::handler::Processor::default().advance(&mut *terminal.grid.lock(), bytes);
        terminal
    }

    pub(crate) fn hold_launch(&self) {
        self.listener.writes.lock().unwrap().launching = true;
    }

    /// Called before physical input is dispatched, so the first event can
    /// reach the replacement shell when the broker is already available.
    pub(crate) fn physical_launch_input(&mut self) {
        match self.launch_notice.as_deref() {
            Some(super::session_actor::NO_LAUNCH_PRESENCE) => {}
            Some(super::session_actor::BROKER_UNAVAILABLE)
                if self
                    .pending_owner
                    .as_ref()
                    .is_some_and(|(native, _)| native.broker_rebind_ready()) => {}
            _ => return,
        }
        self.request_rebind();
    }

    /// Callers check the launch notice and broker readiness before requesting
    /// a rebind. The writer lock excludes input racing the eligibility check.
    pub(crate) fn request_rebind(&mut self) -> bool {
        if self.rebind_attempted
            || self.launching()
            || !self.default_shell
            || !self
                .pending_owner
                .as_ref()
                .is_some_and(|(native, id)| native.never_minted(*id))
            || self.session.is_some()
            || self.pid <= 0
        {
            return false;
        }
        let mut writes = self.listener.writes.lock().unwrap();
        if writes
            .pending
            .iter()
            .any(|pending| pending.source.is_input())
            || self.stats.lock().unwrap().input_written != 0
            || !writes
                .pty
                .as_ref()
                .is_some_and(|fd| unsafe { libc::tcgetpgrp(fd.as_raw_fd()) } == self.pid)
        {
            return false;
        }
        // Hold subsequent input until the replacement shell is ready.
        writes.launching = true;
        self.rebind_attempted = true;
        self.rebind_requested = true;
        if let Some(worker) = &self.rebind_wake {
            worker.unpark();
        }
        self.listener.wake();
        true
    }

    pub(crate) fn arm_rebind_wake(&mut self) {
        self.rebind_wake = Some(std::thread::current());
    }

    pub(crate) fn reset_for_rebind(&mut self, scrollback: usize) -> Result<(), String> {
        let (cols, rows) = self.dimensions();
        let wake = self.listener.wake.get().cloned();
        let osc52 = self.listener.clipboard.read_allowed.load(Ordering::Acquire);
        let (bytes, size) = {
            let mut writes = self.listener.writes.lock().unwrap();
            (std::mem::take(&mut writes.launch_bytes), writes.launch_size)
        };
        let pid = self.pid;
        self.shutdown();
        // Shutdown joins the Machine and reaps the shell. Fail closed if its
        // bounded cleanup did not finish; never spawn over a surviving shell.
        if unsafe { libc::kill(pid, 0) } == 0
            || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
        {
            return Err("old shell cleanup incomplete".into());
        }
        let fresh = Self::empty(cols, rows, scrollback);
        fresh.set_osc52_read(osc52);
        if let Some(wake) = wake {
            fresh.set_wake(wake);
        }
        {
            let mut writes = fresh.listener.writes.lock().unwrap();
            writes.launching = true;
            writes.launch_bytes = bytes;
            writes.launch_size = size;
        }
        *self = fresh;
        self.rebind_attempted = true;
        Ok(())
    }

    pub(crate) fn launching(&self) -> bool {
        self.listener.writes.lock().unwrap().launching
    }

    pub(crate) fn input_bell(&self, now: Instant) -> bool {
        self.listener
            .writes
            .lock()
            .unwrap()
            .bell_until
            .is_some_and(|until| now < until)
    }

    pub(crate) fn failed_launch(&self) {
        let mut writes = self.listener.writes.lock().unwrap();
        writes.launching = false;
        writes.launch_bytes.clear();
        writes.launch_size = 0;
    }

    /// What the pane would have said about its Bus session. Term draws no
    /// Bus message in the pane (Mark, 2026-12-19: the top bar's Bus light is
    /// the indicator); tests use this to read the launch state.
    #[cfg(test)]
    pub(crate) fn launch_label(&self, now: Instant) -> Option<&str> {
        if self.launching() {
            self.launch_created
                .filter(|start| now.saturating_duration_since(*start) >= Duration::from_millis(300))
                .map(|_| "Attaching Bus session…")
        } else {
            // A pane waiting for its first input is not a fault: no mark
            // (Mark, 2026-12-19). Keyed to the actor's own reason.
            self.launch_notice
                .as_deref()
                .filter(|reason| *reason != super::session_actor::NO_LAUNCH_PRESENCE)
                .map(|_| "no Bus session")
        }
    }

    #[cfg(test)]
    pub(crate) fn advance_test_vt(&self, bytes: &[u8]) {
        rio_vt::performer::handler::Processor::default().advance(&mut *self.grid.lock(), bytes);
    }

    pub fn start_session(
        settings: crate::terminal::config::Settings,
        native: Option<&dyn crate::terminal::native_session::SessionIssuer>,
        pane_id: u64,
    ) -> Result<Self, String> {
        Self::start_session_in(settings, native, pane_id, None)
    }

    pub(crate) fn start_session_in(
        settings: crate::terminal::config::Settings,
        native: Option<&dyn crate::terminal::native_session::SessionIssuer>,
        pane_id: u64,
        cwd: Option<String>,
    ) -> Result<Self, String> {
        let mut terminal = Self::empty(80, 24, settings.config.scrollback);
        terminal.launch_in(settings, native, pane_id, cwd)?;
        Ok(terminal)
    }

    pub(crate) fn launch_in(
        &mut self,
        settings: crate::terminal::config::Settings,
        native: Option<&dyn crate::terminal::native_session::SessionIssuer>,
        pane_id: u64,
        cwd: Option<String>,
    ) -> Result<(), String> {
        if let Some(cwd) = &cwd {
            validate_cwd(cwd)?;
        }
        let explicit_cwd = cwd.is_some();
        #[cfg(not(test))]
        let program = ::paths::bin("mix");
        #[cfg(test)]
        let program = crate::test_binaries::binary("mix", env!("CARGO_MANIFEST_DIR"));
        self.default_shell = true;
        self.launch_with(
            settings,
            native,
            pane_id,
            LaunchSettings {
                program: &program.to_string_lossy(),
                // Explicit cwd must never silently fall back to HOME, even
                // when a directory disappears between validation and chdir.
                home: if explicit_cwd {
                    None
                } else {
                    std::env::var("HOME").ok()
                },
                cwd: cwd.or_else(|| std::env::var("TERM_CWD").ok()),
                environment: Vec::new(),
            },
        )
    }

    /// Test inputs only; every spawn, fd mapping, Machine and exit-notifier
    /// operation below is shared with start_session, not a fixture launcher.
    #[cfg(test)]
    pub(crate) fn start_session_e2e(
        settings: crate::terminal::config::Settings,
        native: &dyn crate::terminal::native_session::SessionIssuer,
        program: &str,
        home: String,
        environment: Vec<(String, String)>,
    ) -> Result<Self, String> {
        Self::start_session_scoped_e2e(settings, native, 1, program, home, environment)
    }

    #[cfg(test)]
    pub(crate) fn start_session_scoped_e2e(
        settings: crate::terminal::config::Settings,
        native: &dyn crate::terminal::native_session::SessionIssuer,
        pane_id: u64,
        program: &str,
        home: String,
        environment: Vec<(String, String)>,
    ) -> Result<Self, String> {
        Self::start_session_with_launch(
            settings,
            Some(native),
            pane_id,
            LaunchSettings {
                program,
                cwd: Some(home.clone()),
                home: Some(home),
                environment,
            },
        )
    }

    #[cfg(test)]
    fn start_session_with_launch(
        settings: crate::terminal::config::Settings,
        native: Option<&dyn crate::terminal::native_session::SessionIssuer>,
        pane_id: u64,
        launch_settings: LaunchSettings<'_>,
    ) -> Result<Self, String> {
        let mut terminal = Self::empty(80, 24, settings.config.scrollback);
        terminal.launch_with(settings, native, pane_id, launch_settings)?;
        Ok(terminal)
    }

    fn launch_with(
        &mut self,
        settings: crate::terminal::config::Settings,
        native: Option<&dyn crate::terminal::native_session::SessionIssuer>,
        pane_id: u64,
        launch_settings: LaunchSettings<'_>,
    ) -> Result<(), String> {
        if std::path::Path::new("/.flatpak-info").exists() {
            return Err("spike requires native session (controlling PTY)".into());
        }
        let listener = self.listener.clone();
        let grid = self.grid.clone();
        let (cols, rows) = self.dimensions();
        // "Open here": a valid TERM_CWD directory is the child shell's working
        // directory (the desktop launcher / `mix --gui` stamps it from the
        // invoking cwd). Absent or invalid, fall back to HOME so a bare
        // desktop launch keeps its historical home-directory default.
        // The pinned PTY API takes String; non-UTF-8 TERM_CWD falls back to HOME.
        let home = launch_settings.home;
        let cwd = launch_directory(launch_settings.cwd, home.clone())?;
        // The PTY API only adds environment entries. env removes TERM_CWD in
        // the child before execing Mix, without mutating our threaded process's
        // environment; later mix --gui launches can stamp their own cwd.
        // env(1) in front of Mix hides a missing/non-executable Mix from the
        // spawn error path: env itself execs fine, then exits 126/127 inside
        // the pty, which would read as a spontaneous shell exit (and notify).
        // Probe the real target up front so startup fails loudly instead; the
        // probe-to-exec race is a broken install mid-launch, not a state this
        // check needs to survive.
        let program = launch_settings.program;
        let mix_bin = std::ffi::CString::new(program).map_err(|e| e.to_string())?;
        // SAFETY: mix_bin is NUL-terminated and alive for this effective-ID check.
        let mix_executable = unsafe {
            libc::faccessat(
                libc::AT_FDCWD,
                mix_bin.as_ptr(),
                libc::X_OK,
                libc::AT_EACCESS,
            ) == 0
        };
        if !mix_executable {
            return Err(format!("{program} is not installed or not executable"));
        }
        // Explicit program + argv: native create_pty_with_spawn selects
        // setsid + TIOCSCTTY (Flatpak's non-controlling branch refused above).
        let launch = native
            .and_then(|native| native.prepare(pane_id))
            .and_then(|(session, fd)| {
                if let Err(error) = handoff_endpoint(&fd) {
                    session.reject_launch(&error.to_string());
                    None
                } else {
                    Some((session, fd))
                }
            });
        let (session, fd) = match launch {
            Some((session, fd)) => (Some(session), Some(fd)),
            None => (None, None),
        };
        let spawn = |dir: String| {
            let mut env = launch_settings.environment.clone();
            env.push(("TERM".into(), settings.term.clone()));
            env.push((::paths::env::TERM_PROGRAM.into(), "MixViu-Term".into()));
            let mut args = vec!["-u".into(), "TERM_CWD".into()];
            // Never propagate a marker inherited by Term itself. The one
            // current launch marker is supplied explicitly after env's unsets.
            args.extend(["-u".into(), crate::terminal::session_fd::MARKER.into()]);
            if let Some(fd) = &fd {
                let (name, value) = fd.marker();
                args.push(format!("{name}={value}"));
                let endpoint = handoff_endpoint(fd)?;
                args.push(format!("MIX_BUS_SOCKET={endpoint}"));
            }
            args.push(program.into());
            teletypewriter::create_pty_with_spawn_fd(
                Some("/usr/bin/env"),
                args,
                &Some(dir),
                Some(env),
                cols as u16,
                rows as u16,
                800,
                480,
                fd.as_ref()
                    .map(crate::terminal::session_fd::LaunchFd::mapping),
            )
        };
        if self.default_shell {
            listener.writes.lock().unwrap().prepare_shell_input();
        }
        // Search access can change after the probe. A spawn/chdir error gets
        // one HOME retry, rather than reporting completion for an unrun shell.
        let pty = spawn(cwd.clone())
            .or_else(|error| match home {
                Some(home) if home != cwd => spawn(home),
                _ => Err(error),
            })
            .map_err(|e| e.to_string())?;
        // No parent key material or memfd survives the successful spawn.
        drop(fd);
        let pid = *pty.child.pid;
        #[cfg(test)]
        {
            let hook = listener.writes.lock().unwrap().after_spawn.take();
            if let Some(hook) = hook {
                hook(&listener);
            }
        }
        // INVARIANT: MeteredPty below is the ONLY writer to this PTY, and that is
        // the whole of permit enforcement for agent input. The permit is
        // rechecked there, at the actual write, which is the last point where
        // revoked bytes can still be discarded. Any second write path to this
        // descriptor — a direct write elsewhere, another wrapper, a helper that
        // takes the fd — silently bypasses every check in control.rs. The dup
        // below exists only so the foreground process group can be read; it
        // must never be written to.
        let fd = unsafe { libc::fcntl(*pty.child, libc::F_DUPFD_CLOEXEC, 3) };
        if fd >= 0 {
            let mut writes = listener.writes.lock().unwrap();
            writes.pty = Some(unsafe { OwnedFd::from_raw_fd(fd) });
            Listener::check_foreground(&mut writes);
        }
        let machine = Machine::new(
            grid.clone(),
            MeteredPty {
                pty,
                listener: listener.clone(),
                session_exit: session
                    .as_ref()
                    .map(|pane| Box::new(pane.exit_notifier()) as Box<dyn Fn() + Send + Sync>),
            },
            listener.clone(),
            WindowId::from(0),
            0,
        )
        .map_err(|e| e.to_string())?;
        {
            let mut writes = listener.writes.lock().unwrap();
            writes.sender = Some(machine.channel());
            writes.launching = false;
            // Under the writer lock, before any later input can be admitted.
            while let Some((bytes, source)) = writes.launch_bytes.pop_front() {
                listener.enqueue(&mut writes, bytes, source, None, false)?;
            }
            writes.launch_size = 0;
            // Bound the whole startup guard by elapsed time, independent
            // of retry scheduling. A ready signal goes through immediately.
            writes.starting_shell = self.default_shell.then_some(StartingShell {
                pid,
                deadline: Instant::now() + Duration::from_secs(1),
            });
        }
        // machine.spawn() delegates to std::thread::Builder::spawn().expect(),
        // which panics under thread exhaustion. If it does, the child we just
        // created is dropped together with the Machine — Child::drop sends
        // SIGHUP but never waits — which would leave a zombie. Catch the panic,
        // reap the (now-signalled) child, and surface an error instead.
        let thread =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| machine.spawn())) {
                Ok(thread) => thread,
                Err(_) => {
                    reap_child(pid, Duration::from_millis(1800));
                    return Err("terminal Machine thread failed to start".into());
                }
            };
        listener.dirty();
        self.session = session;
        self.pid = pid;
        self.thread = Some(thread);
        Ok(())
    }
    /// Install the change callback. Once only: a second call is ignored
    /// (debug builds assert), so wrap a changing target inside one callback.
    pub fn set_wake(&self, wake: Wake) {
        let installed = self.listener.wake.set(wake).is_ok();
        debug_assert!(
            installed,
            "Terminal::set_wake called twice; the second waker is ignored"
        );
        self.listener.wake();
    }
    pub fn take_damage(&self) -> bool {
        self.damage.lock().unwrap().try_recv().is_ok()
    }
    /// Render defaults follow the embedding widget; SGR/OSC colours retain precedence.
    #[cfg(test)]
    pub(crate) fn set_default_colours(&self, foreground: [u8; 3], background: [u8; 3]) {
        self.set_theme_colours(foreground, background, None);
    }
    /// As [`Self::set_default_colours`], plus the scheme's sixteen ANSI
    /// colours when it has its own terminal palette. Programs that set a
    /// palette entry (OSC 4) still win.
    pub(crate) fn set_theme_colours(
        &self,
        foreground: [u8; 3],
        background: [u8; 3],
        ansi: Option<[[u8; 3]; 16]>,
    ) {
        *self.default_colours.lock().unwrap() = Some((foreground, background, ansi));
    }
    pub(crate) fn set_prompt_colour(&self, colour: [u8; 3]) {
        let mut previous = self.prompt_colour.lock().unwrap();
        if *previous != Some(colour) {
            *previous = Some(colour);
            drop(previous);
            self.grid.lock().mark_fully_damaged();
        }
    }
    pub fn screen(&self, consume: bool) -> Screen {
        self.capture(consume, None)
    }
    pub fn scroll_view(&self, request: ScrollRequest) {
        self.scroll_view_state(request);
    }

    /// Move only the viewport and capture offset/history atomically for Bus replies.
    pub(crate) fn scroll_view_state(&self, request: ScrollRequest) -> (usize, usize, bool) {
        use rio_vt::crosswords::grid::Dimensions;
        use rio_vt::crosswords::grid::Scroll;
        let mut term = self.grid.lock();
        // Rio's PageUp/PageDown move by rows, but terminal pages overlap by
        // one row. Delta also preserves that contract at either history edge.
        let page = term.screen_lines().saturating_sub(1) as i32;
        let before = term.display_offset();
        let history = term.grid.history_size();
        // Clamp before entering Rio: its Delta adds in i32 and can overflow
        // for a large positive request while already viewing history.
        let delta = |lines: i64| {
            let target = (before as i64).saturating_add(lines);
            if target <= 0 {
                Scroll::Bottom
            } else if target >= history as i64 {
                Scroll::Top
            } else {
                Scroll::Delta(lines as i32)
            }
        };
        let scroll = match request {
            ScrollRequest::Lines(lines) => delta(lines),
            ScrollRequest::Pages(pages) => delta(pages.saturating_mul(page as i64)),
            ScrollRequest::PageUp => Scroll::Delta(page),
            ScrollRequest::PageDown => Scroll::Delta(-page),
            ScrollRequest::Top => Scroll::Top,
            ScrollRequest::Bottom => Scroll::Bottom,
        };
        term.scroll_display(scroll);
        let offset = term.display_offset();
        drop(term);
        if offset != before {
            self.listener.dirty();
        }
        (offset, history, offset != before)
    }

    /// Human key input follows the live output once bytes reach the queue.
    /// VT replies use Listener directly and must not move the viewport.
    pub fn key(&self, key: Key, at: Instant) -> Result<(), String> {
        self.listener.key(key, at)
    }

    /// One seat event, including a whole IME commit, occupies one FIFO entry.
    pub fn keys(&self, keys: &[Key], at: Instant) -> Result<(), String> {
        self.listener.keys(keys, at)
    }

    /// The OSC 52 requests programs made since the last call, oldest first.
    pub fn take_clipboard_requests(&self) -> Vec<ClipboardRequest> {
        self.listener
            .clipboard
            .requests
            .lock()
            .unwrap()
            .drain(..)
            .collect()
    }

    pub(crate) fn take_clipboard_request(&self) -> Option<ClipboardRequest> {
        self.listener.clipboard.requests.lock().unwrap().pop_front()
    }

    /// Allow (or refuse) OSC 52 clipboard queries: the
    /// `terminal.clipboard.osc52_read` setting. Writes are always allowed.
    pub fn set_osc52_read(&self, allowed: bool) {
        self.listener
            .clipboard
            .read_allowed
            .store(allowed, Ordering::Release);
    }

    /// Answer an OSC 52 query: `reply` formats the clipboard `text` as the
    /// escape sequence the program asked for, written back to its PTY.
    pub fn clipboard_reply(
        &self,
        reply: &(dyn Fn(&str) -> String + Send + Sync),
        text: &str,
    ) -> Result<(), String> {
        self.listener.write_reply(reply(text).into_bytes())
    }

    pub fn alternate_screen(&self) -> bool {
        self.grid
            .lock()
            .mode()
            .contains(rio_vt::crosswords::Mode::ALT_SCREEN)
    }

    pub fn display_offset(&self) -> usize {
        self.grid.lock().display_offset()
    }
    /// One coherent scrollbar observation; alternate screens have no history.
    pub(super) fn scroll_metrics(&self) -> (usize, usize, usize) {
        use rio_vt::crosswords::grid::Dimensions;
        let term = self.grid.lock();
        let history = if term.mode().contains(rio_vt::crosswords::Mode::ALT_SCREEN) {
            0
        } else {
            term.grid.history_size()
        };
        (history, term.screen_lines(), term.display_offset())
    }
    pub(crate) fn dimensions(&self) -> (usize, usize) {
        let grid = self.grid.lock();
        (grid.columns(), grid.screen_lines())
    }
    /// Like `screen(true)`, and also reports which rows changed since the
    /// previous consuming read (by either method).
    pub fn grid_snapshot(&self) -> GridSnapshot {
        let mut dirty_rows = Vec::new();
        let screen = self.capture(true, Some(&mut dirty_rows));
        GridSnapshot { screen, dirty_rows }
    }
    fn capture(&self, consume: bool, dirty: Option<&mut Vec<bool>>) -> Screen {
        self.capture_frame(consume, dirty, None)
            .expect("capture without a search request cannot fail")
            .0
    }
    /// Match and paint from the same grid lock. The range is an observation of
    /// this frame only, and never becomes the clipboard selection.
    pub fn grid_snapshot_with_search(
        &self,
        pattern: &mut SearchPattern,
        request: SearchRequest,
        colors: SearchColors,
    ) -> Result<(GridSnapshot, SearchOutcome), String> {
        let mut dirty_rows = Vec::new();
        let (screen, outcome) = self.capture_frame(
            true,
            Some(&mut dirty_rows),
            Some((pattern, request, colors)),
        )?;
        Ok((
            GridSnapshot { screen, dirty_rows },
            outcome.expect("search request has an outcome"),
        ))
    }
    fn capture_frame(
        &self,
        consume: bool,
        dirty: Option<&mut Vec<bool>>,
        search: Option<(&mut SearchPattern, SearchRequest, SearchColors)>,
    ) -> Result<(Screen, Option<SearchOutcome>), String> {
        use rio_vt::config::{
            Colors,
            colors::{AnsiColor, term::List},
        };
        let mut term = self.grid.lock();
        let (search_outcome, search_colors) = match search {
            Some((pattern, request, colors)) => (
                Some(pattern.find_grid(
                    &term,
                    request.origin,
                    request.backwards,
                    request.max_lines,
                )?),
                Some(colors),
            ),
            None => (None, None),
        };
        let highlight = search_outcome
            .as_ref()
            .and_then(|outcome| outcome.matched)
            .zip(search_colors);
        let defaults = *self.default_colours.lock().unwrap();
        // Rio parses the built-in hex colours with fresh regular expressions.
        // Copy only the immutable base. Theme and OSC overrides are per frame.
        static BASE: std::sync::LazyLock<List> =
            std::sync::LazyLock::new(|| List::from(&Colors::default()));
        let mut palette = *BASE;
        if let Some((foreground, background, ansi)) = defaults {
            use rio_vt::config::colors::NamedColor;
            let rgba = |rgb: [u8; 3]| {
                [
                    f32::from(rgb[0]) / 255.0,
                    f32::from(rgb[1]) / 255.0,
                    f32::from(rgb[2]) / 255.0,
                    1.0,
                ]
            };
            for name in [NamedColor::Foreground, NamedColor::Cursor] {
                palette[name] = rgba(foreground);
            }
            let fg = rgba(foreground);
            let bg = rgba(background);
            palette[NamedColor::LightForeground] = [
                (fg[0] + (fg[0] - bg[0]) * 0.18).clamp(0.0, 1.0),
                (fg[1] + (fg[1] - bg[1]) * 0.18).clamp(0.0, 1.0),
                (fg[2] + (fg[2] - bg[2]) * 0.18).clamp(0.0, 1.0),
                1.0,
            ];
            palette[NamedColor::DimForeground] = [
                fg[0] * 0.66 + bg[0] * 0.34,
                fg[1] * 0.66 + bg[1] * 0.34,
                fg[2] * 0.66 + bg[2] * 0.34,
                1.0,
            ];
            palette[NamedColor::Background] = rgba(background);
            // Indices 0..16 are the ANSI colours (Named Black..BrightWhite).
            for (index, rgb) in ansi.iter().flatten().enumerate() {
                palette[index] = rgba(*rgb);
            }
        }
        let colour = |c: AnsiColor| -> [u8; 3] {
            let index = match c {
                AnsiColor::Named(n) => n as usize,
                AnsiColor::Indexed(n) => n as usize,
                AnsiColor::Spec(rgb) => return [rgb.r, rgb.g, rgb.b],
            };
            let rgba = term.colors()[index].unwrap_or(palette[index]);
            [
                (rgba[0] * 255.0).round() as u8,
                (rgba[1] * 255.0).round() as u8,
                (rgba[2] * 255.0).round() as u8,
            ]
        };
        let prompt_colour = *self.prompt_colour.lock().unwrap();
        let cursor_colour = colour(AnsiColor::Named(rio_vt::config::colors::NamedColor::Cursor));
        let cols = term.columns();
        let rows = term.screen_lines();
        let mut cells = Vec::with_capacity(cols * rows);
        let mut clusters = self.clusters.lock().unwrap();
        clusters.begin_capture();
        let offset = term.display_offset();
        let selection = term.selection.as_ref().and_then(|s| s.to_range(&term));
        for attempt in 0..2 {
            cells.clear();
            for y in 0..rows {
                let row = &term.grid[rio_vt::crosswords::pos::Line(y as i32 - offset as i32)];
                for x in 0..cols {
                    let square = &row[Column(x)];
                    let style = term.grid.style_of(square);
                    // Bold maps only unset default ANSI slots to their bright
                    // partners. RGB, cube/ramp and OSC overrides are exact.
                    let bold = style.flags.contains(StyleFlags::BOLD);
                    let fg_source = if bold {
                        let index = match style.fg {
                            AnsiColor::Named(n) => Some(n as usize),
                            AnsiColor::Indexed(n) => Some(n as usize),
                            AnsiColor::Spec(_) => None,
                        };
                        match index {
                            Some(i)
                                if i < 8
                                    && term.colors()[i].is_none()
                                    && term.colors()[i + 8].is_none() =>
                            {
                                AnsiColor::Indexed((i + 8) as u8)
                            }
                            _ => style.fg,
                        }
                    } else {
                        style.fg
                    };
                    let mut fg = if style.flags.contains(StyleFlags::PROMPT)
                        && style.fg
                            == AnsiColor::Named(rio_vt::config::colors::NamedColor::Foreground)
                        && term.colors()[rio_vt::config::colors::NamedColor::Foreground as usize]
                            .is_none()
                    {
                        prompt_colour.unwrap_or_else(|| colour(fg_source))
                    } else {
                        colour(fg_source)
                    };
                    let mut bg = colour(style.bg);
                    if style.flags.contains(StyleFlags::INVERSE) {
                        std::mem::swap(&mut fg, &mut bg);
                    }
                    if selection.is_some_and(|range| {
                        let point = rio_vt::crosswords::pos::Pos::new(
                            rio_vt::crosswords::pos::Line(y as i32 - offset as i32),
                            Column(x),
                        );
                        // Rio's contains_square membership, without its block
                        // cursor exception (our painter owns cursor rendering).
                        range.contains(point)
                            || (matches!(square.wide(), rio_vt::crosswords::square::Wide::Wide)
                                && range.contains(rio_vt::crosswords::pos::Pos::new(
                                    point.row,
                                    point.col + 1,
                                )))
                            || (matches!(square.wide(), rio_vt::crosswords::square::Wide::Spacer)
                                && x > 0
                                && range.contains(rio_vt::crosswords::pos::Pos::new(
                                    point.row,
                                    point.col - 1,
                                )))
                    }) {
                        std::mem::swap(&mut fg, &mut bg);
                    }
                    if let Some((range, colors)) = highlight {
                        let line = y as i32 - offset as i32;
                        let inside = range.contains(line, x)
                            || (matches!(square.wide(), rio_vt::crosswords::square::Wide::Wide)
                                && range.contains(line, x + 1))
                            || (matches!(square.wide(), rio_vt::crosswords::square::Wide::Spacer)
                                && x > 0
                                && range.contains(line, x - 1));
                        if inside {
                            fg = colors.foreground;
                            bg = colors.background;
                        }
                    }
                    cells.push(Cell {
                        // Rio keeps HT in the cell where a tab started so copied
                        // text gets its tab back; it paints as blank.
                        c: match square.c() {
                            '\t' => ' ',
                            c => c,
                        },
                        extra: if square
                            .extras_id_checked()
                            .and_then(|id| term.grid.extras_table.get(id))
                            .is_some_and(|extras| !extras.zerowidth.is_empty())
                        {
                            let pos = rio_vt::crosswords::pos::Pos::new(
                                rio_vt::crosswords::pos::Line(y as i32 - offset as i32),
                                Column(x),
                            );
                            // Bound our temporary string even for pathological VT extras.
                            let text: String = term
                                .grid
                                .cell_text(pos)
                                .take(super::clusters::MAX_CLUSTER_BYTES + 1)
                                .collect();
                            clusters.intern(&text)
                        } else {
                            0
                        },
                        width: match square.wide() {
                            rio_vt::crosswords::square::Wide::Narrow => CellWidth::Narrow,
                            rio_vt::crosswords::square::Wide::Wide => CellWidth::Wide,
                            rio_vt::crosswords::square::Wide::Spacer => CellWidth::Spacer,
                            rio_vt::crosswords::square::Wide::LeadingSpacer => {
                                CellWidth::LeadingSpacer
                            }
                        },
                        fg,
                        bg,
                        bold,
                    });
                }
            }
            if attempt == 0 && clusters.saturated() {
                // No partially interned frame escapes. Keep the grid locked and
                // redo once with room for every visible cell; new identity forces
                // a full repaint even when Rio reports no row damage.
                clusters.restart_capture(cols * rows);
            } else {
                break;
            }
        }
        let pos = term.grid.cursor.pos;
        let cursor = (
            pos.col.0,
            (pos.row.0.max(0) as usize).saturating_add(offset),
        );
        // T15: scrolled back, the cursor stays visible while its live row is
        // still inside the viewport (cursor.1 already includes the offset).
        let cursor_visible =
            cursor.1 < rows && term.mode().contains(rio_vt::crosswords::Mode::SHOW_CURSOR);
        let mut previous = self.captured_cursor.lock().unwrap();
        let mut previous_selection = self.captured_selection.lock().unwrap();
        let mut previous_search = self.captured_search.lock().unwrap();
        let mut previous_colours = self.captured_colours.lock().unwrap();
        if let Some(dirty) = dirty {
            *dirty = dirty_rows(&mut term, *self.captured_offset.lock().unwrap());
            if *previous_colours != defaults {
                dirty.fill(true);
            }
            if *previous_search != highlight {
                for (range, _) in previous_search.iter().chain(highlight.iter()) {
                    for (y, row) in dirty.iter_mut().enumerate() {
                        let line = y as i64 - offset as i64;
                        if (i64::from(range.start.row)..=i64::from(range.end.row)).contains(&line) {
                            *row = true;
                        }
                    }
                }
            }
            // Compare at capture time too: the parser can rotate or clear Rio's
            // selection without going through the frontend's selection methods.
            if *previous_selection != selection {
                for range in previous_selection.iter().chain(selection.iter()) {
                    for (y, row) in dirty.iter_mut().enumerate() {
                        let line = y as i64 - offset as i64;
                        if (i64::from(range.start.row.0)..=i64::from(range.end.row.0))
                            .contains(&line)
                        {
                            *row = true;
                        }
                    }
                }
            }
            if *previous != Some((cursor, cursor_visible)) {
                for ((_, row), visible) in previous
                    .iter()
                    .copied()
                    .chain(std::iter::once((cursor, cursor_visible)))
                {
                    if visible && let Some(row) = dirty.get_mut(row) {
                        *row = true;
                    }
                }
            }
        }
        if consume {
            *previous_search = highlight;
            *previous_colours = defaults;
            *previous_selection = selection;
            *previous = Some((cursor, cursor_visible));
            *self.captured_offset.lock().unwrap() = term.display_offset();
            // Both operations must remain under this same grid lock. reset_damage
            // alone does not re-arm Machine's damage notification latch.
            rearm_damage(&mut term);
        }
        let updated = self
            .stats
            .lock()
            .unwrap()
            .vt_updated
            .unwrap_or_else(Instant::now);
        Ok((
            Screen {
                cursor_colour,
                clusters: clusters.snapshot.clone(),
                cols,
                rows,
                display_offset: offset,
                cursor,
                cursor_visible,
                cells,
                updated,
            },
            search_outcome,
        ))
    }
    pub fn snapshot(&self) -> String {
        self.snapshot_with(true, 0)
    }
    pub fn snapshot_with(&self, contents: bool, scrollback_lines: usize) -> String {
        self.capture_snapshot(contents, scrollback_lines).render()
    }
    pub(crate) fn capture_snapshot(&self, contents: bool, scrollback_lines: usize) -> TextSnapshot {
        use rio_vt::crosswords::{grid::Dimensions, pos::Line};
        // One grid lock makes history and live screen a coherent capture, without
        // moving the scroll offset or consuming the renderer's damage.
        let term = self.grid.lock();
        let cols = term.columns();
        let rows = term.screen_lines();
        let cursor = term.grid.cursor.pos;
        let history = scrollback_lines.min(10000).min(term.grid.history_size());
        let mut lines = Vec::new();
        let mut bytes = 0;
        let mut truncated = false;
        let count = if contents { rows + history } else { 0 };
        // Spend the budget on the newest rows first, preserving the live screen
        // before recent history. Restore oldest-first output after capture.
        for y in (-(history as i32)..rows as i32).rev().take(count) {
            let row = &term.grid[Line(y)];
            let mut line = Vec::new();
            let mut line_bytes = 2; // JSON-escaped newline.
            for x in 0..cols {
                // Rio stores untouched cells as NUL and a tab's first cell as HT;
                // text snapshots use spaces so blank cells preserve columns.
                let c = row[Column(x)].c();
                let c = if c == '\0' || c == '\t' { ' ' } else { c };
                line_bytes += match c {
                    '\\' | '"' => 2,
                    '\u{0000}'..='\u{001f}' => 6,
                    _ => c.len_utf8(),
                };
                if bytes + line_bytes > SNAPSHOT_TEXT_BYTES {
                    truncated = true;
                    break;
                }
                line.push(c);
            }
            if truncated || bytes + line_bytes > SNAPSHOT_TEXT_BYTES {
                truncated = true;
                break;
            }
            bytes += line_bytes;
            lines.push(line);
        }
        drop(term);
        lines.reverse();
        TextSnapshot {
            cols,
            rows,
            cursor: (cursor.col.0, cursor.row.0.max(0) as usize),
            pid: self.pid,
            summary: self.stats.lock().unwrap().summary(),
            contents,
            lines,
            truncated,
        }
    }
    pub fn resize(&self, cols: u16, rows: u16, width: u16, height: u16) {
        self.grid
            .lock()
            .resize(CrosswordsSize::new(cols as usize, rows as usize));
        if let Some(sender) = &self.listener.writes.lock().unwrap().sender
            && let Err(e) = sender.send(Msg::Resize(WindowSize {
                cols,
                rows,
                width,
                height,
            }))
        {
            eprintln!("PTY resize failed: {e}");
        }
        self.stats.lock().unwrap().vt_updated = Some(Instant::now());
        self.listener.dirty();
    }
    /// Invalidate borrowed input owners before a removed pane leaves the
    /// behaviour lane. Remote acknowledgement and PTY reaping happen later.
    pub(crate) fn retire(&self) {
        self.listener.quit.store(true, Ordering::Release);
        // Let the launch worker see quit even if it is parked for recovery.
        if let Some(worker) = &self.rebind_wake {
            worker.unpark();
        }
        if let Some((native, id)) = &self.pending_owner {
            native.revoke_pane(*id);
        }
        {
            let mut writes = self
                .listener
                .writes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            writes.launch_bytes.clear();
            writes.launch_size = 0;
            writes.starting_shell = None;
        }
        self.listener.revoke_control();
        if let Some(session) = &self.session {
            session.revoke();
        }
    }
    pub fn shutdown(&mut self) {
        self.retire();
        if let Some(session) = self.session.take() {
            session.revoke_before_cleanup();
        }
        #[cfg(test)]
        if let Some(mut probe) = self.before_pty_cleanup.take() {
            probe();
        }
        let Some(thread) = self.thread.take() else {
            return;
        };
        self.listener.quit.store(true, Ordering::Release);
        if let Some(sender) = self
            .listener
            .writes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sender
            .take()
        {
            let _ = sender.send(Msg::Shutdown);
        }
        let pid = self.pid;
        let (done, completed) = mpsc::sync_channel(1);
        // Join/drop in a reaper thread so a stuck Machine cannot hang UI teardown.
        std::thread::spawn(move || {
            let result = thread.join();
            drop(result); // Drops Machine, master fd, and Child (SIGHUP).
            let deadline = Instant::now() + Duration::from_millis(1800);
            loop {
                let mut status = 0;
                // Only the direct child; WNOHANG keeps close bounded. ECHILD means
                // Machine already reaped it. No process-group kill is introduced.
                let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
                if rc == pid
                    || (rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD))
                {
                    let _ = done.send(format!(
                        "master dropped; direct child reaped (rc={rc}, status={status})"
                    ));
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = done.send("master dropped; child reap timed out".into());
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        eprintln!(
            "DIAGNOSTIC close: {}",
            completed
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_else(|_| "Machine shutdown timed out".into())
        );
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::config::Settings;
    fn unbound_shell() -> (Terminal, crate::terminal::session_actor::Supervisor) {
        let broker = test_broker::Broker::start();
        let supervisor = crate::terminal::session_actor::Supervisor::with_options(
            broker.options(),
            broker.url.clone(),
        )
        .unwrap();
        let mut terminal = Terminal::start_session(
            Settings {
                config: Default::default(),
                term: "xterm-256color".into(),
            },
            None,
            1,
        )
        .unwrap();
        terminal.launch_notice = Some(crate::terminal::session_actor::NO_LAUNCH_PRESENCE.into());
        terminal.pending_owner = Some((supervisor.handle.clone(), 1));
        (terminal, supervisor)
    }

    #[test]
    fn rebind_ineligible_writes_keep_shell_human_paste_agent() {
        for writer in ["human", "paste", "agent"] {
            let (mut terminal, _supervisor) = unbound_shell();
            let pid = terminal.pid;
            match writer {
                "human" => terminal
                    .listener
                    .key(crate::terminal::Key::Char('x'), Instant::now())
                    .unwrap(),
                "paste" => terminal.paste("x").unwrap(),
                _ => terminal.listener.bus_text("x").unwrap(),
            }
            let deadline = Instant::now() + Duration::from_secs(1);
            // Wait on the admission queue, independently of the byte counter:
            // deleting the counter increment must make this test go red.
            while !terminal.listener.writes.lock().unwrap().pending.is_empty() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            terminal.physical_launch_input();
            assert!(
                !terminal.rebind_requested,
                "{writer} write must prevent replacement"
            );
            assert_eq!(terminal.pid, pid);
            assert!(!terminal.launching());
            assert_eq!(_supervisor.handle.creates_for_test(1), 0);
        }
    }

    #[test]
    fn rebind_requires_default_foreground_shell_and_only_runs_once() {
        let (mut terminal, _supervisor) = unbound_shell();
        let pid = terminal.pid;
        terminal.default_shell = false;
        terminal.physical_launch_input();
        assert!(!terminal.rebind_requested);
        terminal.default_shell = true;
        // A failed foreground query must also fail closed.
        let fd = terminal.listener.writes.lock().unwrap().pty.take();
        terminal.physical_launch_input();
        assert!(!terminal.rebind_requested);
        terminal.listener.writes.lock().unwrap().pty = fd;
        terminal.physical_launch_input();
        assert!(terminal.rebind_requested);
        terminal
            .listener
            .key(crate::terminal::Key::Char('x'), Instant::now())
            .unwrap();
        terminal.reset_for_rebind(1000).unwrap();
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(terminal.pid, 0);
        assert!(terminal.rebind_attempted);
        assert_eq!(terminal.listener.writes.lock().unwrap().launch_size, 1);
        terminal.failed_launch();
        terminal.launch_notice = Some(crate::terminal::session_actor::NO_LAUNCH_PRESENCE.into());
        terminal.physical_launch_input();
        assert!(!terminal.rebind_requested);
    }

    #[test]
    fn rebind_refuses_a_pane_id_that_ever_minted() {
        let (mut terminal, supervisor) = unbound_shell();
        supervisor.handle.mark_minted_for_test(1);
        let pid = terminal.pid;
        terminal.physical_launch_input();
        assert_eq!(terminal.pid, pid);
        assert!(!terminal.rebind_requested);
    }

    #[test]
    fn rebind_refuses_foreground_child_even_with_zero_byte_counter() {
        let (mut terminal, supervisor) = unbound_shell();
        terminal.listener.bus_text("sleep 2\n").unwrap();
        let start = Instant::now();
        loop {
            let writes = terminal.listener.writes.lock().unwrap();
            let group = unsafe { libc::tcgetpgrp(writes.pty.as_ref().unwrap().as_raw_fd()) };
            if group > 0 && group != terminal.pid {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(1));
            drop(writes);
            std::thread::sleep(Duration::from_millis(5));
        }
        // Isolate the foreground guard from the independently tested counter.
        terminal.stats.lock().unwrap().input_written = 0;
        let pid = terminal.pid;
        terminal.physical_launch_input();
        assert_eq!(terminal.pid, pid);
        assert!(!terminal.rebind_requested);
        assert!(supervisor.handle.never_minted(1));
    }
    use rio_vt::corcovado;
    use rio_vt::crosswords::{Mode, grid::Scroll};
    use std::os::{fd::AsRawFd, unix::net::UnixStream};
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    #[test]
    fn launch_handoff_requires_its_own_endpoint_stamp() {
        let fd = crate::terminal::session_fd::LaunchFd::invalid_fixture().unwrap();
        assert_eq!(
            handoff_endpoint(&fd).unwrap_err().to_string(),
            "a launch handoff requires the parent's broker endpoint"
        );
        let fd = fd.with_endpoint(std::path::Path::new("/tmp/issuing.sock"));
        assert_eq!(handoff_endpoint(&fd).unwrap(), "/tmp/issuing.sock");
    }

    #[test]
    fn explicit_cwd_refuses_a_directory_without_search_permission() {
        use std::os::unix::fs::PermissionsExt;
        // Root can search a mode-000 directory; exercise the effective-user
        // refusal only where the permission restriction actually applies.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let temp = tempfile::TempDir::new().expect("create temporary test directory");
        let path = temp.path();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = validate_cwd(path.to_str().unwrap());
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            result
                .unwrap_err()
                .starts_with("invalid-argument: cwd is not searchable")
        );
    }

    #[test]
    fn launch_directory_selects_valid_cwd_or_home() {
        let home = Some("/home/user".to_string());
        assert_eq!(
            launch_directory(Some("/".into()), home.clone()).unwrap(),
            "/"
        );
        for cwd in [
            None,
            Some("".into()),
            Some("/dev/null".into()),
            Some("/dev/null/missing".into()),
        ] {
            assert_eq!(launch_directory(cwd, home.clone()).unwrap(), "/home/user");
        }
        assert!(launch_directory(None, None).is_err());
    }

    // Headless pollable byte-stream fixture. Machine still owns scheduling,
    // parsing and damage events; this test never launches a GUI or shell.
    struct FixturePty {
        stream: UnixStream,
        token: Token,
    }
    impl ProcessReadWrite for FixturePty {
        type Reader = UnixStream;
        type Writer = UnixStream;
        fn reader(&mut self) -> &mut UnixStream {
            &mut self.stream
        }
        fn writer(&mut self) -> &mut UnixStream {
            &mut self.stream
        }
        fn read_token(&self) -> Token {
            self.token
        }
        fn write_token(&self) -> Token {
            self.token
        }
        fn set_winsize(&mut self, _: WinsizeBuilder) -> io::Result<()> {
            Ok(())
        }
        fn register(
            &mut self,
            poll: &Poll,
            tokens: &mut dyn Iterator<Item = Token>,
            ready: Ready,
            opts: PollOpt,
        ) -> io::Result<()> {
            self.token = tokens.next().unwrap();
            poll.register(
                &corcovado::unix::EventedFd(&self.stream.as_raw_fd()),
                self.token,
                ready,
                opts,
            )
        }
        fn reregister(&mut self, poll: &Poll, ready: Ready, opts: PollOpt) -> io::Result<()> {
            poll.reregister(
                &corcovado::unix::EventedFd(&self.stream.as_raw_fd()),
                self.token,
                ready,
                opts,
            )
        }
        fn deregister(&mut self, poll: &Poll) -> io::Result<()> {
            poll.deregister(&corcovado::unix::EventedFd(&self.stream.as_raw_fd()))
        }
    }
    impl EventedPty for FixturePty {
        fn child_event_token(&self) -> Token {
            Token(usize::MAX)
        }
        fn next_child_event(&mut self) -> Option<ChildEvent> {
            None
        }
    }

    #[test]
    fn machine_output_idle_output_rearms_and_forwards_query_reply() {
        let (stream, mut child) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        child
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (damage, rx) = mpsc::sync_channel(1);
        let listener = Listener {
            grid: Arc::new(OnceLock::new()),
            damage,
            wake: Arc::new(OnceLock::new()),
            writes: Arc::new(Mutex::new(Writes::default())),
            stats: Arc::new(Mutex::new(Metrics::default())),
            quit: Arc::new(AtomicBool::new(false)),
            title: Arc::new(Mutex::new(String::new())),
            title_changed: Arc::new(OnceLock::new()),
            clipboard: Arc::default(),
        };
        let grid = Arc::new(FairMutex::new(Crosswords::new(
            CrosswordsSize::new(80, 24),
            CursorShape::Block,
            listener.clone(),
            WindowId::from(0),
            0,
            0,
        )));
        let _ = listener.grid.set(Arc::downgrade(&grid));
        let machine = Machine::new(
            grid.clone(),
            FixturePty {
                stream,
                token: Token(1),
            },
            listener.clone(),
            WindowId::from(0),
            0,
        )
        .unwrap();
        let channel = machine.channel();
        listener.writes.lock().unwrap().sender = Some(channel.clone());
        let thread = machine.spawn();
        child.write_all(b"A").unwrap();
        rx.recv_timeout(Duration::from_secs(2))
            .expect("first damage wake");
        {
            let mut term = grid.lock();
            assert_eq!(term.visible_rows()[0][Column(0)].c(), 'A');
            assert!(term.damage_event_in_flight);
            term.reset_damage();
            assert!(
                term.damage_event_in_flight,
                "upstream reset alone does not re-arm"
            );
            rearm_damage(&mut term);
        }
        assert!(
            rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "idle has no wake"
        );
        child.write_all(b"B\x1b[5n").unwrap();
        rx.recv_timeout(Duration::from_secs(2))
            .expect("second damage wake after idle");
        assert_eq!(grid.lock().visible_rows()[0][Column(1)].c(), 'B');
        let mut reply = [0; 4];
        child
            .read_exact(&mut reply)
            .expect("VT DSR reply forwarded to PTY");
        assert_eq!(&reply, b"\x1b[0n");
        channel.send(Msg::Shutdown).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(thread.is_finished(), "Machine shutdown must finish");
        drop(thread.join().unwrap());
    }
    #[test]
    fn machine_delivers_large_paste_before_the_following_key_and_vt_reply() {
        let mut f = GridFixture::new();
        f.child
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        f.feed(b"\x1b[?2004h", |t| t.mode().contains(Mode::BRACKETED_PASTE));
        let text = "p".repeat(1024 * 1024);
        f.terminal.paste(&text).unwrap();
        f.terminal.key(Key::Char('k'), Instant::now()).unwrap();
        // Real parser reply, while the paste is blocked on the socket's
        // small send buffer. Machine must retain one atomic write buffer.
        f.feed(b"\x1b[6nZ", |t| cell(t, 0, 0) == 'Z');
        let expected = format!("\x1b[200~{text}\x1b[201~k\x1b[1;1R");
        let mut received = vec![0; expected.len()];
        f.child.read_exact(&mut received).unwrap();
        assert_eq!(received, expected.as_bytes());
    }

    type FixtureThread = JoinHandle<(Machine<FixturePty, Listener>, rio_vt::performer::State)>;

    /// A real Terminal whose PTY is a socketpair: grid, Machine, Listener and
    /// damage channel are the production ones, and no child process exists
    /// (`thread: None` makes `shutdown` a no-op; Drop stops the Machine).
    struct GridFixture {
        terminal: Terminal,
        child: UnixStream,
        channel: channel::Sender<Msg>,
        thread: Option<FixtureThread>,
        wakes: Arc<AtomicUsize>,
    }

    impl GridFixture {
        fn new() -> Self {
            Self::with_wake(Arc::new(|| {}))
        }

        fn with_wake(wake: Wake) -> Self {
            let (stream, child) = UnixStream::pair().unwrap();
            stream.set_nonblocking(true).unwrap();
            let stats = Arc::new(Mutex::new(Metrics::default()));
            let (damage, rx) = mpsc::sync_channel(1);
            let listener = Listener {
                grid: Arc::new(OnceLock::new()),
                damage,
                wake: Arc::new(OnceLock::new()),
                writes: Arc::new(Mutex::new(Writes::default())),
                stats: stats.clone(),
                quit: Arc::new(AtomicBool::new(false)),
                title: Arc::new(Mutex::new(String::new())),
                title_changed: Arc::new(OnceLock::new()),
                clipboard: Arc::default(),
            };
            let grid = Arc::new(FairMutex::new(Crosswords::new(
                CrosswordsSize::new(80, 24),
                CursorShape::Block,
                listener.clone(),
                WindowId::from(0),
                0,
                100,
            )));
            let _ = listener.grid.set(Arc::downgrade(&grid));
            let machine = Machine::new(
                grid.clone(),
                FixturePty {
                    stream,
                    token: Token(1),
                },
                listener.clone(),
                WindowId::from(0),
                0,
            )
            .unwrap();
            let channel = machine.channel();
            listener.writes.lock().unwrap().sender = Some(channel.clone());
            let thread = machine.spawn();
            let terminal = Terminal {
                rebind_wake: None,
                default_shell: false,
                rebind_requested: false,
                rebind_attempted: false,
                launch_created: None,
                launch_notice: None,
                pending_owner: None,
                before_pty_cleanup: None,
                session: None,
                listener,
                stats,
                grid,
                captured_offset: Mutex::new(0),
                default_colours: Mutex::new(None),
                prompt_colour: Mutex::new(None),
                captured_colours: Mutex::new(None),
                damage: Mutex::new(rx),
                captured_cursor: Mutex::new(None),
                captured_selection: Mutex::new(None),
                captured_search: Mutex::new(None),
                clusters: Mutex::new(ClusterInterner::default()),
                pid: 0,
                thread: None,
            };
            let wakes = Arc::new(AtomicUsize::new(0));
            let counter = wakes.clone();
            // Wake first, then count: a test that sees the count move knows
            // the frontend wake has already been delivered.
            terminal.set_wake(Arc::new(move || {
                wake();
                counter.fetch_add(1, AtomicOrdering::SeqCst);
            }));
            Self {
                terminal,
                child,
                channel,
                thread: Some(thread),
                wakes,
            }
        }

        /// Write, then wait until `parsed` holds. Machine reports damage under
        /// the grid lock, so once the last byte is visible its event is sent.
        fn feed(&mut self, bytes: &[u8], parsed: impl Fn(&Crosswords<Listener>) -> bool) {
            self.child.write_all(bytes).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !parsed(&self.terminal.grid.lock()) {
                assert!(Instant::now() < deadline, "PTY bytes were never parsed");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// Consume the pending change, as a frontend does before it reads.
        fn settled_snapshot(&self) -> GridSnapshot {
            let _ = self.terminal.take_damage();
            self.terminal.grid_snapshot()
        }

        /// A snapshot with nothing pending must not schedule another one.
        fn quiet_snapshot(&self) -> GridSnapshot {
            assert!(!self.terminal.take_damage(), "no change was pending");
            let before = self.wakes.load(AtomicOrdering::SeqCst);
            let snapshot = self.terminal.grid_snapshot();
            assert!(
                !self.terminal.take_damage(),
                "a snapshot left a damage token behind"
            );
            assert_eq!(
                self.wakes.load(AtomicOrdering::SeqCst),
                before,
                "a snapshot woke the frontend"
            );
            snapshot
        }
    }

    impl Drop for GridFixture {
        fn drop(&mut self) {
            let _ = self.channel.send(Msg::Shutdown);
            if let Some(thread) = self.thread.take() {
                let deadline = Instant::now() + Duration::from_secs(2);
                while !thread.is_finished() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if thread.is_finished() {
                    drop(thread.join());
                }
            }
        }
    }

    fn cell(term: &Crosswords<Listener>, row: usize, col: usize) -> char {
        term.visible_rows()[row][Column(col)].c()
    }

    fn all(rows: &[bool]) -> bool {
        rows.iter().all(|row| *row)
    }

    #[test]
    fn delayed_pty_output_requests_repaint_without_input() {
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        ctx.set_request_repaint_callback(move |request| {
            let _ = tx.send(request.viewport_id);
        });
        let context = ctx.clone();
        let mut f = GridFixture::with_wake(Arc::new(move || {
            context.request_repaint_of(egui::ViewportId::ROOT);
        }));
        f.feed(b"A", |term| cell(term, 0, 0) == 'A');
        // Parsing lands before the reader wakes the frontend; wait for that
        // wake so a late one cannot fall into the idle window below.
        let deadline = Instant::now() + Duration::from_secs(2);
        while f.wakes.load(AtomicOrdering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the first output never woke");
            std::thread::sleep(Duration::from_millis(5));
        }
        let first = f.settled_snapshot();
        assert_eq!(first.screen.cells[0].c, 'A');

        // Finish outstanding repaint passes, then leave the window idle.
        // No keyboard, pointer, resize or synthetic input reaches the host.
        for _ in 0..3 {
            ctx.run_ui(Default::default(), |_| {})
                .drop_without_applying_deltas();
        }
        while rx.try_recv().is_ok() {}
        assert!(
            rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "an idle terminal must not schedule periodic repaints"
        );

        f.child.write_all(b"B").unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2))
                .expect("delayed PTY output must wake the idle window"),
            egui::ViewportId::ROOT
        );
        let next = f.settled_snapshot();
        assert_eq!(next.screen.cells[0].c, 'A');
        assert_eq!(next.screen.cells[1].c, 'B');
        assert!(
            next.dirty_rows[0],
            "the repaint must include the new output"
        );
    }

    #[test]
    fn scheme_ansi_palette_recolours_named_colours_and_marks_rows_dirty() {
        let terminal = Terminal::from_test_vt(8, 2, b"\x1b[31mR\x1b[94mB\x1b[0mD");
        terminal.set_default_colours([230, 230, 230], [16, 16, 16]);
        let rio = terminal.grid_snapshot();
        let mut ansi = [[0; 3]; 16];
        for (index, slot) in ansi.iter_mut().enumerate() {
            *slot = [index as u8 * 10, 7, 9];
        }
        terminal.set_theme_colours([230, 230, 230], [29, 29, 32], Some(ansi));
        let themed = terminal.grid_snapshot();
        assert!(themed.dirty_rows.iter().all(|dirty| *dirty));
        assert_eq!(themed.screen.cells[0].fg, [10, 7, 9]);
        assert_eq!(themed.screen.cells[1].fg, [120, 7, 9]);
        assert_eq!(themed.screen.cells[2].fg, [230, 230, 230]);
        assert_eq!(themed.screen.cells[2].bg, [29, 29, 32]);
        assert_ne!(rio.screen.cells[0].fg, themed.screen.cells[0].fg);
    }

    #[test]
    fn explicit_colours_survive_every_text_theme_and_bold() {
        let document = design::parse_design_source(
            design::SourceIdentity::new("text-test"),
            design::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        for scheme in [
            design::Scheme::Ocean,
            design::Scheme::Crimson,
            design::Scheme::Stone,
            design::Scheme::Forest,
            design::Scheme::Sunset,
            design::Scheme::Mono,
        ] {
            for mode in [design::Mode::Light, design::Mode::Dark] {
                let design::DesignCompileResult::Success(result) = design::compile_design_context(
                    &document,
                    design::DesignContext {
                        scheme,
                        mode,
                        ..Default::default()
                    },
                ) else {
                    panic!("design")
                };
                let p = &result.candidate.dictionary().colours.primitives;
                let rgb = |name| {
                    let [r, g, b, _] = design::SrgbColour::from_linear(p[name]).to_srgba8();
                    [r, g, b]
                };
                let surface = design::SrgbColour::from_linear(p["palette.background.1"]);
                let hues = design::roles::text_hues(surface);
                let ink = design::SrgbColour::from_linear(p["palette.foreground.default"]);
                let slots = hues.ansi(surface);
                let mut defaults = String::new();
                for i in 0..16 {
                    defaults.push_str(&format!("\x1b[0;38;5;{i}mX\x1b[1mX"));
                }
                let unset = Terminal::from_test_vt(40, 2, defaults.as_bytes());
                *unset.default_colours.lock().unwrap() = Some((
                    rgb("palette.foreground.default"),
                    rgb("palette.background.1"),
                    Some(slots),
                ));
                let resolved = unset.screen(false);
                for i in 0..16 {
                    assert_eq!(resolved.cells[i * 2].fg, slots[i]);
                    assert_eq!(
                        resolved.cells[i * 2 + 1].fg,
                        slots[if i < 8 { i + 8 } else { i }]
                    );
                }
                let mut bytes = String::from(
                    "\x1b]4;1;rgb:12/34/56\x07\x1b]10;rgb:23/45/67\x07\x1b]11;rgb:34/56/78\x07\x1b[31mA\x1b[1mB\x1b[0;38;2;18;52;86mC\x1b[1mD\x1b[0mE\x1b[1mF",
                );
                for i in 16..=255 {
                    bytes.push_str(&format!("\x1b[0;38;5;{i}mX\x1b[1mX"));
                }
                let terminal = Terminal::from_test_vt(512, 2, bytes.as_bytes());
                let baseline = terminal.screen(false);
                *terminal.default_colours.lock().unwrap() = Some((
                    rgb("palette.foreground.default"),
                    rgb("palette.background.1"),
                    Some(slots),
                ));
                let themed = terminal.screen(false);
                assert_eq!(themed.cursor_colour, rgb("palette.foreground.default"));
                assert_eq!(themed.cells[0].fg, [18, 52, 86]);
                assert_eq!(themed.cells[1].fg, [18, 52, 86]);
                assert_eq!(themed.cells[2].fg, [18, 52, 86]);
                assert_eq!(themed.cells[3].fg, [18, 52, 86]);
                assert_eq!(themed.cells[4].fg, [35, 69, 103]);
                assert_eq!(themed.cells[5].fg, [35, 69, 103]);
                assert_eq!(themed.cells[4].bg, [52, 86, 120]);
                for (before, after) in baseline.cells.iter().zip(&themed.cells).take(486) {
                    assert_eq!(before.fg, after.fg);
                    assert_eq!(before.bg, after.bg);
                }
                for pair in themed.cells[6..486].as_chunks::<2>().0 {
                    assert_eq!(pair[0].fg, pair[1].fg);
                }
                assert!(design::contrast_ratio(ink.to_linear(), surface.to_linear()) >= 3.0);
            }
        }
    }

    #[test]
    fn prompt_role_is_live_and_explicit_ansi_wins() {
        let terminal = Terminal::from_test_vt(
            20,
            3,
            b"\x1b]133;A\x07P\x1b[31mR\x1b[38;5;196mI\x1b[38;2;12;34;56mT\x1b[0mQ\x1b]133;B\x07X",
        );
        terminal.set_default_colours([230; 3], [16; 3]);
        let baseline = terminal.grid_snapshot().screen;
        terminal.set_prompt_colour([123, 180, 210]);
        let first = terminal.grid_snapshot();
        assert!(first.dirty_rows.iter().all(|d| *d));
        for i in [0, 4] {
            assert_eq!(first.screen.cells[i].fg, [123, 180, 210]);
        }
        for i in [1, 2, 3, 5] {
            assert_eq!(first.screen.cells[i].fg, baseline.cells[i].fg);
        }
        assert_eq!(first.screen.cells[3].fg, [12, 34, 56]);
        terminal.set_prompt_colour([40, 70, 100]);
        let second = terminal.grid_snapshot();
        assert!(second.dirty_rows.iter().all(|d| *d));
        assert_eq!(second.screen.cells[0].fg, [40, 70, 100]);
        assert_eq!(second.screen.cells[4].fg, [40, 70, 100]);
        assert_eq!(second.screen.cells[5].fg, [230; 3]);
        terminal.set_prompt_colour([40, 70, 100]);
        assert!(terminal.grid_snapshot().dirty_rows.iter().all(|d| !*d));
    }

    /// RUSTSEC-2026-0430: guards the patch in `vendor/rio-vt`.
    #[test]
    fn printed_text_cannot_open_or_remove_files() {
        use base64::Engine as _;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tty-graphics-protocol-kept.rgba");
        std::fs::write(&file, [255, 0, 0, 255]).unwrap();
        let name = base64::engine::general_purpose::STANDARD.encode(file.to_str().unwrap());
        for action in ["t", "T", "q"] {
            for medium in ["t", "f"] {
                let bytes = format!("\x1b_Ga={action},t={medium},f=32,s=1,v=1,i=7;{name}\x1b\\");
                let terminal = Terminal::from_test_vt(20, 3, bytes.as_bytes());
                assert!(file.exists(), "a={action},t={medium} removed the file");
                assert!(terminal.grid.lock().graphics.kitty_images.is_empty());
            }
        }
    }

    #[test]
    fn theme_defaults_recolour_idle_cells_without_replacing_ansi_colours() {
        let terminal =
            Terminal::from_test_vt(8, 2, b"A\x1b[31mB\x1b[48;2;18;52;86mC\x1b[0mD\x1b[1mE");
        terminal.set_default_colours([230, 230, 230], [16, 16, 16]);
        let dark = terminal.grid_snapshot();
        let red = dark.screen.cells[1].fg;
        assert_eq!(dark.screen.cells[0].bg, [16, 16, 16]);
        assert_eq!(dark.screen.cells[3].fg, dark.screen.cells[4].fg);
        assert!(
            terminal
                .grid_snapshot()
                .dirty_rows
                .iter()
                .all(|dirty| !dirty)
        );
        terminal.set_default_colours([20, 20, 20], [250, 250, 250]);
        let light = terminal.grid_snapshot();
        assert!(light.dirty_rows.iter().all(|dirty| *dirty));
        assert_eq!(light.screen.cells[0].fg, [20, 20, 20]);
        assert_eq!(light.screen.cells[0].bg, [250, 250, 250]);
        assert_eq!(light.screen.cells[1].fg, red);
        assert_eq!(light.screen.cells[2].bg, [18, 52, 86]);
        assert_eq!(light.screen.cells[3].fg, [20, 20, 20]);
        assert_eq!(light.screen.cells[3].fg, light.screen.cells[4].fg);
        terminal.set_default_colours([20, 20, 20], [250, 250, 250]);
        assert!(
            terminal
                .grid_snapshot()
                .dirty_rows
                .iter()
                .all(|dirty| !dirty)
        );
        terminal.set_default_colours([230, 230, 230], [16, 16, 16]);
        let dark = terminal.grid_snapshot();
        assert!(dark.dirty_rows.iter().all(|dirty| *dirty));
        assert_eq!(dark.screen.cells[0].bg, [16, 16, 16]);
    }

    #[test]
    fn grid_snapshot_reports_changed_rows_and_the_cursor() {
        let mut f = GridFixture::new();
        f.feed(b"A", |t| cell(t, 0, 0) == 'A');
        let first = f.settled_snapshot();
        assert_eq!(first.dirty_rows.len(), 24);
        assert!(all(&first.dirty_rows), "a fresh grid is fully dirty");
        assert_eq!(first.screen.cells[0].c, 'A');
        assert_eq!(
            f.quiet_snapshot().dirty_rows.iter().positions(),
            Vec::<usize>::new(),
            "an unchanged cursor does not dirty an idle grid"
        );
        f.feed(b"\r\n\r\nC", |t| cell(t, 2, 0) == 'C');
        assert_eq!(
            f.settled_snapshot().dirty_rows.iter().positions(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn grid_snapshot_is_fully_dirty_after_resize_alt_screen_palette_and_scrollback() {
        let mut f = GridFixture::new();
        f.feed(b"A", |t| cell(t, 0, 0) == 'A');
        f.settled_snapshot();

        f.terminal.resize(100, 30, 800, 600);
        let resized = f.settled_snapshot();
        assert_eq!(resized.dirty_rows.len(), 30);
        assert_eq!(resized.screen.cols, 100);
        assert!(all(&resized.dirty_rows), "resize");
        assert!(f.quiet_snapshot().dirty_rows.iter().positions().is_empty());

        f.feed(b"\x1b[?1049hB", |t| {
            t.mode().contains(Mode::ALT_SCREEN) && cell(t, 0, 1) == 'B'
        });
        assert!(all(&f.settled_snapshot().dirty_rows), "alt-screen entry");
        assert!(f.quiet_snapshot().dirty_rows.iter().positions().is_empty());
        f.feed(b"\x1b[?1049l", |t| !t.mode().contains(Mode::ALT_SCREEN));
        assert!(all(&f.settled_snapshot().dirty_rows), "alt-screen exit");

        f.feed(b"\x1b]4;1;rgb:ff/00/00\x07", |t| {
            t.colors()[1].is_some_and(|c| c[0] == 1.0 && c[1] == 0.0 && c[2] == 0.0)
        });
        assert!(all(&f.settled_snapshot().dirty_rows), "palette change");
        assert!(f.quiet_snapshot().dirty_rows.iter().positions().is_empty());

        let mut lines = b"\r\n".repeat(40);
        lines.push(b'Z');
        f.feed(&lines, |t| cell(t, 29, 0) == 'Z');
        f.settled_snapshot();
        {
            let mut term = f.terminal.grid.lock();
            term.scroll_display(Scroll::Delta(5));
            assert_ne!(term.display_offset(), 0);
        }
        let scrolled = f.settled_snapshot();
        assert!(all(&scrolled.dirty_rows), "scroll-back");
        assert_eq!(scrolled.screen.display_offset, 5);
        // The cursor sat on the bottom row; five rows back it is off-screen.
        assert!(!scrolled.screen.cursor_visible);
        // Still scrolled back: repainted whole, and still no self-wake.
        assert!(all(&f.quiet_snapshot().dirty_rows), "scrolled view");
    }

    #[test]
    fn snapshot_blank_cells_are_spaces_and_preserve_columns() {
        let mut f = GridFixture::new();
        f.feed(b"A\x1b[3CB", |t| cell(t, 0, 4) == 'B');
        let snapshot = f.terminal.snapshot();
        let text = snapshot.split_once("--- screen ---\n").unwrap().1;
        let rows = text.lines().collect::<Vec<_>>();
        assert!(!text.contains('\0'));
        assert_eq!(rows.len(), 24);
        assert!(rows.iter().all(|row| row.chars().count() == 80));
        assert_eq!(rows[0], format!("A   B{}", " ".repeat(75)));
        assert!(rows[1..].iter().all(|row| *row == " ".repeat(80)));
    }

    #[test]
    fn tab_cells_are_blank_in_grid_and_text_snapshots() {
        let mut f = GridFixture::new();
        f.feed(b"16G\t.", |t| cell(t, 0, 8) == '.');
        assert_eq!(
            cell(&f.terminal.grid.lock(), 0, 3),
            '\t',
            "rio keeps HT for copy"
        );
        let grid = f.settled_snapshot();
        assert_eq!(grid.screen.cells[3].c, ' ', "HT must not reach the painter");
        assert_eq!(grid.screen.cells[8].c, '.');
        let snapshot = f.terminal.snapshot();
        let text = snapshot.split_once("--- screen ---\n").unwrap().1;
        assert_eq!(
            text.lines().next().unwrap(),
            format!("16G     .{}", " ".repeat(71))
        );
    }

    #[test]
    fn snapshot_byte_budget_bounds_wide_unicode_history_and_releases_grid() {
        let mut f = GridFixture::new();
        f.terminal.resize(3000, 24, 0, 0);
        let mut expected: Vec<String> = (0..120)
            .map(|n| format!("{n:04}{}", "𝐀".repeat(2996)))
            .collect();
        let mut input = format!("{}\r\n", expected.join("\r\n")).into_bytes();
        input.push(b'Z');
        expected.push(format!("Z{}", " ".repeat(2999)));
        f.feed(&input, |t| cell(t, 23, 0) == 'Z');
        f.terminal.scroll_view(ScrollRequest::Top);
        assert!(f.terminal.display_offset() > 0);
        let snapshot = f.terminal.capture_snapshot(true, 10000);
        assert!(snapshot.truncated);
        let returned = snapshot.lines.len();
        assert!(returned > 24 && returned < 121);
        let retained: Vec<String> = snapshot
            .lines
            .iter()
            .map(|row| row.iter().collect())
            .collect();
        assert_eq!(retained, expected[expected.len() - returned..]);
        let encoded_bytes: usize = retained
            .iter()
            .map(|row| serde_json::to_string(row).unwrap().len())
            .sum(); // JSON quotes cost the same two bytes as an escaped newline.
        let omitted = &expected[expected.len() - returned - 1];
        assert!(encoded_bytes <= SNAPSHOT_TEXT_BYTES);
        assert!(
            encoded_bytes + serde_json::to_string(omitted).unwrap().len() > SNAPSHOT_TEXT_BYTES
        );
        // Rendering owns only the captured data; it needs none of these locks.
        let _grid = f.terminal.grid.lock();
        let _stats = f.terminal.stats.lock().unwrap();
        let reply = snapshot.render();
        let text = reply.split_once("--- screen ---\n").unwrap().1;
        assert_eq!(text.lines().count(), returned);
        assert!(text.lines().all(|line| line.chars().count() == 3000));
        assert!(reply.contains(&format!("truncated=true lines_returned={returned}")));
        assert!(serde_json::to_string(&reply).unwrap().len() < 1024 * 1024);
        assert!(reply.len() < SNAPSHOT_TEXT_BYTES + 4096);
    }

    #[test]
    fn titles_strip_controls_and_cap_utf8_at_ingest() {
        assert_eq!(sanitise_title("a\n\r\t\x1b\u{0085}\u{2028}\u{2029}b"), "ab");
        assert_eq!(sanitise_title(&"𝐀".repeat(100)), "𝐀".repeat(64));
        let f = GridFixture::new();
        f.terminal.listener.send_event(
            RioEvent::Title(format!("bad\n{}", "𝐀".repeat(100))),
            WindowId::from(0),
        );
        let title = f.terminal.listener.title();
        assert!(!title.contains('\n'));
        assert!(title.len() <= 256);
    }

    #[test]
    fn snapshot_history_caps_at_available_lines_and_preserves_viewport() {
        use rio_vt::crosswords::grid::Dimensions;
        let mut f = GridFixture::new();
        let mut bytes = Vec::new();
        for n in 0..40 {
            bytes.extend_from_slice(format!("line{n:02}\r\n").as_bytes());
        }
        bytes.push(b'Z');
        f.feed(&bytes, |t| cell(t, 23, 0) == 'Z');
        f.settled_snapshot();
        let lines = |n| {
            f.terminal
                .snapshot_with(true, n)
                .split_once("--- screen ---\n")
                .unwrap()
                .1
                .lines()
                .map(str::trim_end)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let history = f.terminal.grid.lock().grid.history_size();
        assert_eq!(history, 17);
        assert_eq!(lines(0).len(), 24);
        assert_eq!(lines(3).len(), 27);
        assert_eq!(lines(10000).len(), 41);
        assert_eq!(lines(10000)[0], "line00");
        assert_eq!(lines(10000)[40], "Z");
        assert!(
            !f.terminal
                .snapshot_with(false, 10000)
                .contains("--- screen ---")
        );
        f.quiet_snapshot();
        f.terminal.grid.lock().scroll_display(Scroll::Delta(5));
        f.settled_snapshot();
        assert_eq!(lines(10000).len(), 41);
        assert_eq!(lines(10000)[0], "line00");
        assert_eq!(lines(0)[0], "line17");
        assert_eq!(lines(3)[0], "line14");
        assert_eq!(lines(10000)[40], "Z");
        assert_eq!(f.terminal.grid.lock().display_offset(), 5);
        f.quiet_snapshot();
    }

    #[test]
    fn osc_titles_wake_without_taking_the_tab_set_lock() {
        let mut f = GridFixture::new();
        let notify = Arc::new(tokio::sync::Notify::new());
        f.terminal.listener.watch_title(notify.clone());
        f.feed(b"\x1b]2;program title\x07X", |t| cell(t, 0, 0) == 'X');
        assert_eq!(f.terminal.listener.title(), "program title");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(1), notify.notified())
                .await
                .unwrap();
        });
        f.terminal
            .listener
            .send_event(RioEvent::ResetTitle, WindowId::from(0));
        assert_eq!(f.terminal.listener.title(), "");
    }

    #[test]
    fn insert_mode_snapshot_neither_wakes_nor_leaves_a_token() {
        let mut f = GridFixture::new();
        f.feed(b"\x1b[4hX", |t| {
            t.mode().contains(Mode::INSERT) && cell(t, 0, 0) == 'X'
        });
        assert!(all(&f.settled_snapshot().dirty_rows));
        for _ in 0..3 {
            assert!(all(&f.quiet_snapshot().dirty_rows), "insert mode");
        }
    }

    #[test]
    fn screen_consume_is_seen_by_the_next_snapshot() {
        let mut f = GridFixture::new();
        f.feed(b"A", |t| cell(t, 0, 0) == 'A');
        f.settled_snapshot();
        f.feed(b"\r\n\r\nC", |t| cell(t, 2, 0) == 'C');
        assert!(f.terminal.take_damage());
        let _ = f.terminal.screen(true);
        // screen(true) consumed both row damage and cursor movement.
        assert!(f.quiet_snapshot().dirty_rows.iter().positions().is_empty());
    }

    trait Positions {
        fn positions(self) -> Vec<usize>;
    }
    impl<'a, I: Iterator<Item = &'a bool>> Positions for I {
        fn positions(self) -> Vec<usize> {
            self.enumerate()
                .filter_map(|(row, dirty)| dirty.then_some(row))
                .collect()
        }
    }
    #[test]
    fn diagnostic_and_keyboard_share_encoding() {
        assert_eq!(
            encode_text("a\n\t\u{3}\u{4}\u{7f}").unwrap(),
            [97, 13, 9, 3, 4, 127]
        );
        assert_eq!(encode(Key::Up), b"\x1b[A");
        assert!(encode_text("aé").is_err());
    }
    #[test]
    fn basic_shell_encodings() {
        for (key, bytes) in [
            (Key::Escape, &b"\x1b"[..]),
            (Key::Home, &b"\x1b[H"[..]),
            (Key::End, &b"\x1b[F"[..]),
            (Key::Delete, &b"\x1b[3~"[..]),
            (Key::PageUp, &b"\x1b[5~"[..]),
            (Key::PageDown, &b"\x1b[6~"[..]),
        ] {
            assert_eq!(encode(key), bytes);
        }
        for c in b'a'..=b'z' {
            assert_eq!(encode(Key::Control(c as char)), [c - b'a' + 1]);
            assert_eq!(
                encode(Key::Control((c as char).to_ascii_uppercase())),
                [c - b'a' + 1]
            );
        }
        assert!(encode(Key::Control('1')).is_empty());
    }

    /// T11: the events a shell session fires by the hundred — Title (OSC
    /// 0/2, most prompts) and MouseCursorDirty (every scroll, mouse-mode
    /// DECSET) — must stay off the unsupported-event log, and a variant
    /// that genuinely survives the match is reported by its Debug NAME,
    /// stable across rio-vt's compiled feature sets, not the discriminant
    /// index that shifts with them (without `graphics`, 28 was
    /// MouseCursorDirty and 29 was Title — pre-C6, when Title still fell
    /// through, that was the log's most frequent line).
    #[test]
    fn expected_vt_noise_stays_silent_and_survivors_log_their_names() {
        let terminal = Terminal::from_test_vt(8, 3, b"");
        let window = WindowId::from(0);
        // Title is consumed as the pane title (TODO-term T3: the tab-title
        // follow-up), never logged.
        terminal
            .listener
            .send_event(RioEvent::Title("prompt".into()), window);
        assert_eq!(terminal.listener.title(), "prompt");
        // MouseCursorDirty is dropped silently: no damage token, no title
        // change, nothing for the frontend to do.
        terminal
            .listener
            .send_event(RioEvent::MouseCursorDirty, window);
        assert!(terminal.damage.lock().unwrap().try_recv().is_err());
        assert_eq!(terminal.listener.title(), "prompt");
        // A survivor names itself.
        let message = dropped_event(&RioEvent::Paste);
        assert_eq!(message, "term unsupported VT event dropped: Paste");
        assert!(
            !message.contains("Discriminant"),
            "names, not shifted indices"
        );
    }

    /// OSC 52 writes reach the window (clipboard and primary); queries are
    /// refused until the setting allows them, then answered in the form asked.
    #[test]
    fn osc52_writes_reach_the_window_and_queries_need_the_setting() {
        let t = Terminal::from_test_vt(80, 24, b"\x1b]52;c;aGVsbG8=\x07\x1b]52;p;d29ybGQ=\x07");
        match &t.take_clipboard_requests()[..] {
            [
                ClipboardRequest::Store {
                    primary: false,
                    text: a,
                },
                ClipboardRequest::Store {
                    primary: true,
                    text: b,
                },
            ] => {
                assert_eq!(a, "hello");
                assert_eq!(b, "world");
            }
            other => panic!("{other:?}"),
        }
        let feed = |bytes: &[u8]| {
            rio_vt::performer::handler::Processor::default().advance(&mut *t.grid.lock(), bytes)
        };
        feed(b"\x1b]52;c;?\x07");
        assert!(
            t.take_clipboard_requests().is_empty(),
            "queries are off by default"
        );
        t.set_osc52_read(true);
        feed(b"\x1b]52;c;?\x07");
        match &t.take_clipboard_requests()[..] {
            [
                ClipboardRequest::Load {
                    primary: false,
                    reply,
                },
            ] => {
                assert_eq!(reply("hi"), "\x1b]52;c;aGk=\x07");
            }
            other => panic!("{other:?}"),
        }
    }

    /// A write past OSC52_LIMIT is refused rather than queued.
    #[test]
    fn an_oversized_osc52_write_is_refused() {
        let groups = OSC52_LIMIT / 3 + 1;
        let mut bytes = b"\x1b]52;c;".to_vec();
        bytes.extend(std::iter::repeat_n(*b"QUFB", groups).flatten());
        bytes.push(0x07);
        let t = Terminal::from_test_vt(80, 24, &bytes);
        assert!(t.take_clipboard_requests().is_empty());
    }
}
