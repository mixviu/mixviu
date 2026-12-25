// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Managed children have one reaper. poll(2) waits on pidfd + cancellation FD,
//! with an infinite deadline for leader exit; bounded deadlines apply only to
//! cancellation grace and draining inherited pipes after exit.
use crate::{
    error::MixResult,
    native_events::{Queue, refusal},
};
use std::{process::Child, sync::Arc};

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::{
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::{net::UnixStream, process::ExitStatusExt},
        },
        thread,
    };

    /// Pin the identity before inspecting or signalling a process.
    fn open_pidfd(pid: i32) -> std::io::Result<OwnedFd> {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32 };
        if fd < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn signal_group(pid: i32, signal: i32) {
        unsafe {
            libc::kill(-pid, signal);
        }
    }

    fn signal_leader(pidfd: &OwnedFd, signal: i32) -> bool {
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                pidfd.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            ) == 0
        }
    }

    /// The same generation-owned, sole-reaper model as ChildWatch, with
    /// stdout/stderr, an optional stdin writer and cancellation in one poll
    /// set. No evaluator values or runtime handles cross the worker boundary.
    pub(crate) struct ProcessWatch {
        cancel: UnixStream,
        completed: Arc<std::sync::atomic::AtomicBool>,
        worker: Option<thread::JoinHandle<()>>,
        /// Shared stdin buffer and the kick that wakes the worker to write it.
        stdin: Option<(Arc<std::sync::Mutex<Stdin>>, UnixStream)>,
    }

    /// Bytes accepted by `process_write` and not yet written. The worker
    /// owns the pipe; the evaluator only appends and kicks, so a slow child
    /// never blocks the evaluator.
    pub(crate) struct Stdin {
        buf: std::collections::VecDeque<u8>,
        cap: usize,
        /// `process_close_stdin` asked for EOF after the buffer drains.
        close: bool,
        /// The pipe is closed: by request, a write error, or the watch ending.
        done: bool,
    }

    fn set_nonblocking(fd: i32) -> std::io::Result<()> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Read and discard wake bytes. False once the peer is gone (EOF), so a
    /// hung-up wake socket leaves the poll set instead of spinning.
    fn drain_wake(socket: &UnixStream) -> bool {
        use std::io::Read;
        let mut bytes = [0; 64];
        loop {
            match (&*socket).read(&mut bytes) {
                Ok(0) => return false,
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return e.kind() == std::io::ErrorKind::WouldBlock,
            }
        }
    }

    /// Write what the pipe takes now. True when bytes remain and the worker
    /// should poll for POLLOUT. A write error (the child closed its stdin)
    /// discards the buffer and ends the pipe: later writes return false.
    fn flush_stdin(fd: &mut Option<OwnedFd>, state: &std::sync::Mutex<Stdin>) -> bool {
        let Some(raw) = fd.as_ref().map(|f| f.as_raw_fd()) else {
            return false;
        };
        let mut s = state.lock().unwrap();
        while !s.buf.is_empty() {
            let (head, _) = s.buf.as_slices();
            let n = unsafe { libc::write(raw, head.as_ptr().cast(), head.len()) };
            if n > 0 {
                s.buf.drain(..n as usize);
                continue;
            }
            let kind = std::io::Error::last_os_error().kind();
            if n < 0 && kind == std::io::ErrorKind::Interrupted {
                continue;
            }
            if n == 0 || kind == std::io::ErrorKind::WouldBlock {
                return true;
            }
            s.buf.clear();
            s.done = true;
            *fd = None;
            return false;
        }
        if s.close {
            s.done = true;
            *fd = None;
        }
        false
    }

    /// Mark stdin done under the lock before closing the fd, so a
    /// concurrent `process_write` sees `done` rather than appending to a
    /// buffer about to be discarded.
    fn end_stdin(fd: &mut Option<OwnedFd>, state: Option<&std::sync::Mutex<Stdin>>) {
        if let Some(state) = state {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            s.buf.clear();
            s.done = true;
        }
        *fd = None;
    }

    /// Queue one wake byte. WouldBlock means a wake is already pending; any
    /// other failure means the peer is gone and nothing waits on it.
    pub(crate) fn wake(socket: &UnixStream) {
        use std::io::Write;
        while let Err(e) = (&*socket).write(&[1]) {
            if e.kind() != std::io::ErrorKind::Interrupted {
                break;
            }
        }
    }

    struct Pipe {
        fd: OwnedFd,
        stream: &'static str,
        line: Vec<u8>,
        truncated: bool,
        /// A lossless watch saw a line longer than max_line.
        overlong: bool,
        closed: bool,
    }

    impl Pipe {
        fn new(fd: OwnedFd, stream: &'static str) -> std::io::Result<Self> {
            set_nonblocking(fd.as_raw_fd())?;
            Ok(Self {
                fd,
                stream,
                line: Vec::new(),
                truncated: false,
                overlong: false,
                closed: false,
            })
        }

        fn emit(&mut self, queue: &Queue, handle: &str) {
            // Lossy UTF-8 is explicit in the manual; retained storage stays
            // bounded even for an indefinitely long unterminated line.
            queue.process_line(
                handle,
                self.stream,
                String::from_utf8_lossy(&self.line).into_owned(),
                self.truncated,
            );
            self.line.clear();
            self.truncated = false;
        }

        fn read(&mut self, queue: &Queue, handle: &str, max: usize, lossless: bool) {
            let mut bytes = [0; 4096];
            let n =
                unsafe { libc::read(self.fd.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
            if n > 0 {
                for &b in &bytes[..n as usize] {
                    if b == b'\n' {
                        self.emit(queue, handle);
                    } else if self.line.len() < max {
                        self.line.push(b);
                    } else if lossless {
                        // A cut frame is a lost message: the worker ends
                        // the watch instead of emitting it.
                        self.overlong = true;
                        return;
                    } else {
                        self.truncated = true;
                    }
                }
            } else if n == 0
                || !matches!(
                    std::io::Error::last_os_error().kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                )
            {
                if !self.line.is_empty() || self.truncated {
                    self.emit(queue, handle);
                }
                self.closed = true;
            }
        }
    }

    impl ProcessWatch {
        pub fn new(
            spec: crate::builtins::ProcessWatchSpec,
            queue: Arc<Queue>,
            handle: String,
            room_wait: Option<UnixStream>,
        ) -> MixResult<Self> {
            use std::os::unix::process::CommandExt;
            let crate::builtins::ProcessWatchSpec {
                mut command,
                max_line,
                stdin_buffer,
                lossless,
                ..
            } = spec;
            command.process_group(0);
            crate::desktop_events::arm_parent_death(&mut command);
            let mut child = command
                .spawn()
                .map_err(|e| refusal("PROCESS_SPAWN", e.to_string()))?;
            let pid = child.id() as i32;
            let setup = (|| -> std::io::Result<_> {
                let pidfd = open_pidfd(pid)?;
                let (cancel, wake) = UnixStream::pair()?;
                let mut pipes = vec![Pipe::new(child.stdout.take().unwrap().into(), "stdout")?];
                if let Some(stderr) = child.stderr.take() {
                    pipes.push(Pipe::new(stderr.into(), "stderr")?);
                }
                let stdin = match (stdin_buffer, child.stdin.take()) {
                    (Some(cap), Some(pipe)) => {
                        let fd: OwnedFd = pipe.into();
                        set_nonblocking(fd.as_raw_fd())?;
                        let (kick, kicked) = UnixStream::pair()?;
                        kick.set_nonblocking(true)?;
                        kicked.set_nonblocking(true)?;
                        let state = Arc::new(std::sync::Mutex::new(Stdin {
                            buf: std::collections::VecDeque::new(),
                            cap,
                            close: false,
                            done: false,
                        }));
                        Some((state, kick, kicked, fd))
                    }
                    _ => None,
                };
                if let Some(room) = &room_wait {
                    room.set_nonblocking(true)?;
                }
                Ok((pidfd, cancel, wake, pipes, stdin))
            })();
            let (pidfd, cancel, wake, mut pipes, stdin) = match setup {
                Ok(v) => v,
                Err(e) => {
                    signal_group(pid, libc::SIGKILL);
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(refusal("PROC_MONITOR", e.to_string()));
                }
            };
            crate::builtins::register_managed_pid(pid);
            let (stdin_shared, mut stdin_worker) = match stdin {
                Some((state, kick, kicked, fd)) => (
                    Some((state.clone(), kick)),
                    Some((state, Some(kicked), Some(fd))),
                ),
                None => (None, None),
            };
            let mut room_wait = room_wait;
            let slot = Arc::new(std::sync::Mutex::new(Some(child)));
            let worker_slot = slot.clone();
            let completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let worker_completed = completed.clone();
            let worker = thread::Builder::new()
                .name("mix-process-lines".into())
                .spawn(move || {
                    // A child that closes its stdin must surface as EPIPE on
                    // this thread, never as a process-wide SIGPIPE.
                    unsafe {
                        let mut set: libc::sigset_t = std::mem::zeroed();
                        libc::sigemptyset(&mut set);
                        libc::sigaddset(&mut set, libc::SIGPIPE);
                        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                    }
                    let mut child = worker_slot.lock().unwrap().take().unwrap();
                    let mut exited = false;
                    let mut cancelled = false;
                    let mut line_limit = false;
                    let mut drain_deadline = None;
                    let mut detached_output = false;
                    // Keep Child outside the unwind boundary: std's Child Drop
                    // does not kill or reap. A failed reader still owns cleanup.
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        #[cfg(test)]
                        assert_ne!(max_line, usize::MAX, "injected process worker panic");
                        loop {
                            let timeout =
                                drain_deadline.map_or(-1, |deadline: std::time::Instant| {
                                    deadline
                                        .saturating_duration_since(std::time::Instant::now())
                                        .as_millis()
                                        .min(500) as i32
                                });
                            if timeout == 0 {
                                detached_output = pipes.iter().any(|p| !p.closed);
                                for pipe in &mut pipes {
                                    if !pipe.closed && (!pipe.line.is_empty() || pipe.truncated) {
                                        pipe.emit(&queue, &handle);
                                    }
                                }
                                break;
                            }
                            let want_out = match &mut stdin_worker {
                                Some((state, _, fd)) => flush_stdin(fd, state),
                                None => false,
                            };
                            // Lossless: a full queue parks the pipes until
                            // delivery writes to `room`. After leader exit the
                            // pipes drain regardless, bounded by the deadline.
                            let blocked = lossless && !exited && queue.process_full(&handle);
                            let poll_fd = |on: bool, fd: i32| if on { fd } else { -1 };
                            // Fixed slots: 0 pidfd, 1 cancel wake, 2 stdin kick,
                            // 3 stdin pipe, 4 room; pipes follow from 5.
                            let mut fds = vec![
                                libc::pollfd {
                                    fd: if exited { -1 } else { pidfd.as_raw_fd() },
                                    events: libc::POLLIN,
                                    revents: 0,
                                },
                                libc::pollfd {
                                    fd: wake.as_raw_fd(),
                                    events: libc::POLLIN,
                                    revents: 0,
                                },
                                libc::pollfd {
                                    fd: stdin_worker
                                        .as_ref()
                                        .and_then(|(_, kicked, _)| kicked.as_ref())
                                        .map_or(-1, |k| k.as_raw_fd()),
                                    events: libc::POLLIN,
                                    revents: 0,
                                },
                                // Always polled: with no bytes pending (events 0)
                                // poll still reports POLLERR once the child closes
                                // its stdin, so later writes return false.
                                libc::pollfd {
                                    fd: stdin_worker
                                        .as_ref()
                                        .and_then(|(_, _, fd)| fd.as_ref())
                                        .map_or(-1, |fd| fd.as_raw_fd()),
                                    events: if want_out { libc::POLLOUT } else { 0 },
                                    revents: 0,
                                },
                                libc::pollfd {
                                    fd: room_wait
                                        .as_ref()
                                        .map_or(-1, |r| poll_fd(blocked, r.as_raw_fd())),
                                    events: libc::POLLIN,
                                    revents: 0,
                                },
                            ];
                            for pipe in &pipes {
                                fds.push(libc::pollfd {
                                    fd: poll_fd(!pipe.closed && !blocked, pipe.fd.as_raw_fd()),
                                    events: libc::POLLIN,
                                    revents: 0,
                                });
                            }
                            let rc =
                                unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
                            if rc < 0
                                && std::io::Error::last_os_error().kind()
                                    == std::io::ErrorKind::Interrupted
                            {
                                continue;
                            }
                            if rc < 0 || fds[1].revents != 0 {
                                cancelled = true;
                                // Keep the leader unreaped during grace: its PID pins
                                // the group, even when it exits immediately on TERM.
                                signal_group(pid, libc::SIGTERM);
                                signal_leader(&pidfd, libc::SIGTERM);
                                let deadline = std::time::Instant::now()
                                    + std::time::Duration::from_millis(150);
                                let mut grace = libc::pollfd {
                                    fd: pidfd.as_raw_fd(),
                                    events: libc::POLLIN,
                                    revents: 0,
                                };
                                loop {
                                    let remaining = deadline
                                        .saturating_duration_since(std::time::Instant::now())
                                        .as_millis()
                                        as i32;
                                    if remaining == 0
                                        || unsafe { libc::poll(&mut grace, 1, remaining) } >= 0
                                    {
                                        break;
                                    }
                                    if std::io::Error::last_os_error().kind()
                                        != std::io::ErrorKind::Interrupted
                                    {
                                        break;
                                    }
                                }
                                signal_group(pid, libc::SIGKILL);
                                signal_leader(&pidfd, libc::SIGKILL);
                                break;
                            }
                            if fds[0].revents != 0 {
                                exited = true;
                                drain_deadline = Some(
                                    std::time::Instant::now()
                                        + std::time::Duration::from_millis(500),
                                );
                                // End descendants in the original group. Detached
                                // pipe holders are bounded by the drain deadline.
                                signal_group(pid, libc::SIGKILL);
                                if let Some((state, _, fd)) = &mut stdin_worker {
                                    end_stdin(fd, Some(&**state));
                                }
                            }
                            if fds[3].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)
                                != 0
                                && let Some((state, _, fd)) = &mut stdin_worker
                            {
                                end_stdin(fd, Some(&**state));
                            }
                            if fds[2].revents != 0
                                && let Some((_, kicked, _)) = &mut stdin_worker
                                && kicked.as_ref().is_some_and(|k| !drain_wake(k))
                            {
                                *kicked = None;
                            }
                            if fds[4].revents != 0
                                && room_wait.as_ref().is_some_and(|r| !drain_wake(r))
                            {
                                room_wait = None;
                            }
                            for (pipe, fd) in pipes.iter_mut().zip(&fds[5..]) {
                                if fd.revents != 0 {
                                    pipe.read(&queue, &handle, max_line, lossless);
                                }
                            }
                            if pipes.iter().any(|p| p.overlong) {
                                line_limit = true;
                                signal_group(pid, libc::SIGKILL);
                                signal_leader(&pidfd, libc::SIGKILL);
                                break;
                            }
                            if exited && pipes.iter().all(|p| p.closed) {
                                break;
                            }
                        }
                    }));
                    if outcome.is_err() {
                        signal_group(pid, libc::SIGKILL);
                        signal_leader(&pidfd, libc::SIGKILL);
                    }
                    if let Some((state, _, fd)) = &mut stdin_worker {
                        end_stdin(fd, Some(&**state));
                    }
                    drop(pipes);
                    let status = child.wait();
                    crate::builtins::unregister_managed_pid(pid);
                    // Publish completion before notifying the consumer. Pruning
                    // joins this worker, so it cannot observe a live owner with
                    // an already drained terminal and park without another wake.
                    worker_completed.store(true, std::sync::atomic::Ordering::Release);
                    if outcome.is_err() {
                        queue.process_failed(&handle);
                    } else if line_limit {
                        queue.process_line_limit(&handle, max_line);
                    } else if !cancelled {
                        match status {
                            Ok(s) => {
                                queue.process_exited(&handle, s.code(), s.signal(), detached_output)
                            }
                            Err(_) => queue.process_exited(&handle, None, None, detached_output),
                        }
                    }
                });
            match worker {
                Ok(worker) => Ok(Self {
                    cancel,
                    completed,
                    worker: Some(worker),
                    stdin: stdin_shared,
                }),
                Err(e) => {
                    if let Some(mut child) = slot.lock().unwrap().take() {
                        signal_group(pid, libc::SIGKILL);
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    crate::builtins::unregister_managed_pid(pid);
                    Err(refusal("PROC_MONITOR", e.to_string()))
                }
            }
        }
        pub fn finished(&self) -> bool {
            self.completed.load(std::sync::atomic::Ordering::Acquire)
        }

        fn stdin(&self, caller: &str) -> MixResult<&(Arc<std::sync::Mutex<Stdin>>, UnixStream)> {
            self.stdin.as_ref().ok_or_else(|| {
                refusal(
                    "PROC_STDIN_NOT_PIPED",
                    format!("{caller} needs a watch started with {{stdin: \"pipe\"}}"),
                )
            })
        }

        /// Append whole or not at all, so a framed message is never split
        /// by a full buffer. The worker writes it in order.
        pub fn write(&self, data: &[u8]) -> MixResult<bool> {
            let (state, kick) = self.stdin("process_write")?;
            if self.finished() {
                return Ok(false);
            }
            let mut s = state.lock().unwrap();
            if s.done || s.close || s.buf.len() + data.len() > s.cap {
                return Ok(false);
            }
            s.buf.extend(data);
            drop(s);
            wake(kick);
            Ok(true)
        }

        pub fn close_stdin(&self) -> MixResult<bool> {
            let (state, kick) = self.stdin("process_close_stdin")?;
            let mut s = state.lock().unwrap();
            let open = !s.done && !s.close;
            s.close = true;
            drop(s);
            wake(kick);
            Ok(open)
        }

        pub fn cancel(&self) {
            let _ = self.cancel.shutdown(std::net::Shutdown::Write);
        }
    }

    impl Drop for ProcessWatch {
        fn drop(&mut self) {
            self.cancel();
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    /// The worker stays the sole reaper across handover. A released entry
    /// retains the pidfd and wait ownership, but no evaluator or event target.
    /// Adoption and exit collection take the same lock, so a silent reap
    /// either precedes adoption or delivers the status to its new target.
    /// A worker queues its exit event under this lock, so take it before a
    /// queue's own lock, never while holding one.
    static CHILDREN: std::sync::Mutex<std::collections::BTreeMap<i32, Monitor>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());

    struct Monitor {
        pidfd: Arc<OwnedFd>,
        child: Option<Child>,
        target: Option<ExitTarget>,
        keep_wake: Option<UnixStream>,
    }

    struct ExitTarget {
        queue: Arc<Queue>,
        tag: String,
        adopted: bool,
    }

    pub(crate) struct ChildWatch {
        pub pid: u32,
        pidfd: Arc<OwnedFd>,
        worker: Option<(UnixStream, thread::JoinHandle<()>)>,
        release: bool,
        adopted: bool,
    }

    fn gone(pid: i32) -> crate::error::MixError {
        refusal(
            "PROC_GONE",
            format!("process {pid} is gone or its start time changed"),
        )
    }

    pub(crate) fn start_ticks(pid: i32) -> MixResult<u64> {
        // comm can contain spaces, parentheses, newlines and non-UTF-8 bytes.
        let stat = std::fs::read(format!("/proc/{pid}/stat")).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                gone(pid)
            } else {
                refusal("PROC_STAT", e.to_string())
            }
        })?;
        // Field 3 starts after the last ')'; field 22 is 19 tokens later.
        stat.iter()
            .rposition(|b| *b == b')')
            .and_then(|end| {
                let fields = &stat[end + 1..];
                fields
                    .split(|b| b.is_ascii_whitespace())
                    .filter(|f| !f.is_empty())
                    .nth(19)
            })
            .and_then(|ticks| std::str::from_utf8(ticks).ok()?.parse().ok())
            .ok_or_else(|| refusal("PROC_STAT", format!("invalid start time for process {pid}")))
    }

    fn still_names(pidfd: &OwnedFd, pid: i32) -> MixResult<bool> {
        // A pidfd pins the identity, but the numeric PID may be reused after
        // a reap. fdinfo then reports Pid: -1 for this descriptor.
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", pidfd.as_raw_fd()))
            .map_err(|e| refusal("PROC_MONITOR", e.to_string()))?;
        Ok(info.lines().any(|line| {
            line.strip_prefix("Pid:")
                .is_some_and(|value| value.trim().parse::<i32>() == Ok(pid))
        }))
    }

    /// Lock the monitors once none of them holds `pid` for an earlier process.
    /// A process with another parent can be reaped, and its number given to a
    /// new one, before our worker has taken its own entry. That worker's pidfd
    /// is ready, so it needs only the lock to finish. The limit covers a /proc
    /// that numbers processes differently, where no entry would ever match.
    fn monitors_for(
        pid: i32,
    ) -> MixResult<std::sync::MutexGuard<'static, std::collections::BTreeMap<i32, Monitor>>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let monitors = CHILDREN.lock().unwrap();
            let stale = match monitors.get(&pid) {
                Some(monitor) => !still_names(&monitor.pidfd, pid)?,
                None => false,
            };
            if !stale {
                return Ok(monitors);
            }
            drop(monitors);
            if std::time::Instant::now() >= deadline {
                return Err(refusal(
                    "PROC_MONITOR",
                    format!("process {pid} still has the monitor of an earlier process"),
                ));
            }
            thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn wait_pidfd(pidfd: &OwnedFd, flags: i32) -> std::io::Result<libc::siginfo_t> {
        loop {
            let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PIDFD,
                    pidfd.as_raw_fd() as _,
                    &mut info,
                    libc::WEXITED | flags,
                )
            };
            if rc == 0 {
                return Ok(info);
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    fn adopted_status(pidfd: &OwnedFd) -> std::io::Result<(Option<i32>, Option<i32>)> {
        match wait_pidfd(pidfd, libc::WNOHANG) {
            Ok(info) => match info.si_code {
                libc::CLD_EXITED => Ok((Some(unsafe { info.si_status() }), None)),
                libc::CLD_KILLED | libc::CLD_DUMPED => {
                    Ok((None, Some(unsafe { info.si_status() })))
                }
                _ => Ok((None, None)),
            },
            Err(e) if e.raw_os_error() == Some(libc::ECHILD) => Ok((None, None)),
            Err(e) => Err(e),
        }
    }

    fn wait_ready(fds: &mut [libc::pollfd], timeout: i32) -> i32 {
        loop {
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
            if rc >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
            {
                return rc;
            }
        }
    }

    fn poll_in(fd: i32) -> libc::pollfd {
        libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        }
    }

    fn monitor_exit(pid: i32, pidfd: &OwnedFd, wake: UnixStream, spawned: bool) {
        let mut fds = [poll_in(pidfd.as_raw_fd()), poll_in(wake.as_raw_fd())];
        let cancelled = wait_ready(&mut fds, -1) < 0 || fds[1].revents != 0;
        if cancelled && spawned {
            // The leader may have left its original group. Signal both
            // before waiting, while its unreaped PID still pins the group.
            signal_group(pid, libc::SIGKILL);
            signal_leader(pidfd, libc::SIGKILL);
            wait_ready(&mut fds[..1], -1);
        }
        let mut monitors = CHILDREN.lock().unwrap();
        let Monitor {
            mut child, target, ..
        } = monitors.remove(&pid).unwrap();
        if !cancelled && target.as_ref().is_some_and(|t| !t.adopted) {
            // Preserve managed spawn's natural-exit group cleanup. A
            // released or adopted watch never owns the process group.
            signal_group(pid, libc::SIGKILL);
        }
        let status = match &mut child {
            Some(child) => child.wait().map(|s| (s.code(), s.signal())),
            None => adopted_status(pidfd),
        };
        crate::builtins::unregister_managed_pid(pid);
        if !cancelled && let Some(target) = target {
            let mut event = match status {
                Ok((exit_code, signal)) => serde_json::json!({
                    "pid": pid, "tag": target.tag, "exit_code": exit_code, "signal": signal
                }),
                Err(e) => serde_json::json!({
                    "pid": pid, "tag": target.tag, "exit_code": null, "signal": null,
                    "error_code": "PROC_REAP", "message": e.to_string()
                }),
            };
            if target.adopted {
                event["adopted"] = serde_json::Value::Bool(true);
            }
            target.queue.child(event);
        }
    }

    impl ChildWatch {
        pub fn new(child: Child, tag: String, keep: bool, queue: Arc<Queue>) -> MixResult<Self> {
            let pid = child.id() as i32;
            let mut child = Some(child);
            let result = (|| {
                let pidfd = open_pidfd(pid).map_err(|e| {
                    refusal(
                        "PROC_UNSUPPORTED",
                        format!("managed spawn requires pidfd: {e}"),
                    )
                })?;
                let mut monitors = monitors_for(pid)?;
                crate::builtins::register_managed_pid(pid);
                Self::start(
                    &mut monitors,
                    pid,
                    pidfd,
                    &mut child,
                    ExitTarget {
                        queue,
                        tag,
                        adopted: false,
                    },
                    keep,
                )
            })();
            if let Some(mut child) = child {
                let _ = child.kill();
                let _ = child.wait();
            }
            result
        }

        pub fn adopt(pid: i32, ticks: u64, tag: String, queue: Arc<Queue>) -> MixResult<Self> {
            let mut monitors = monitors_for(pid)?;
            let pidfd = open_pidfd(pid).map_err(|e| match e.raw_os_error() {
                Some(libc::ESRCH) => gone(pid),
                Some(libc::ENOSYS) => {
                    refusal("PROC_UNSUPPORTED", "proc_adopt requires Linux pidfd")
                }
                _ => refusal("PROC_MONITOR", e.to_string()),
            })?;
            if start_ticks(pid)? != ticks || !still_names(&pidfd, pid)? {
                return Err(gone(pid));
            }
            let target = ExitTarget {
                queue,
                tag,
                adopted: true,
            };
            if let Some(monitor) = monitors.get_mut(&pid) {
                if !still_names(&monitor.pidfd, pid)? {
                    return Err(gone(pid));
                }
                if monitor.target.is_some() {
                    return Err(refusal(
                        "PROC_OWNED",
                        format!("process {pid} already has a monitor"),
                    ));
                }
                monitor.target = Some(target);
                return Ok(Self {
                    pid: pid as u32,
                    pidfd: monitor.pidfd.clone(),
                    worker: None,
                    release: true,
                    adopted: true,
                });
            }
            if crate::builtins::owned_spawns::owns_pid(pid)
                || !crate::builtins::try_register_managed_pid(pid)
            {
                return Err(refusal(
                    "PROC_OWNED",
                    format!("process {pid} already has a reaper"),
                ));
            }
            // If this is our child, retirement must leave a silent reaper.
            // WNOWAIT checks parentage without consuming even a zombie.
            let setup = (|| {
                // process_alive could have reaped an unmanaged child before
                // our registration acquired its no-reap lock.
                if !still_names(&pidfd, pid)? {
                    return Err(gone(pid));
                }
                match wait_pidfd(&pidfd, libc::WNOHANG | libc::WNOWAIT) {
                    Ok(_) => Ok(true),
                    Err(e) if e.raw_os_error() == Some(libc::ECHILD) => Ok(false),
                    Err(e) => Err(refusal("PROC_MONITOR", e.to_string())),
                }
            })();
            let release = match setup {
                Ok(release) => release,
                Err(e) => {
                    crate::builtins::unregister_managed_pid(pid);
                    return Err(e);
                }
            };
            Self::start(&mut monitors, pid, pidfd, &mut None, target, release)
        }

        /// The caller registers the wait owner before starting the worker.
        /// Keep the Child in the caller's hands if monitor setup fails.
        fn start(
            monitors: &mut std::collections::BTreeMap<i32, Monitor>,
            pid: i32,
            pidfd: OwnedFd,
            child: &mut Option<Child>,
            target: ExitTarget,
            release: bool,
        ) -> MixResult<Self> {
            let pidfd = Arc::new(pidfd);
            let spawned = child.is_some();
            let worker_fd = pidfd.clone();
            let started = UnixStream::pair().and_then(|(cancel, wake)| {
                thread::Builder::new()
                    .name("mix-child-exit".into())
                    .spawn(move || monitor_exit(pid, &worker_fd, wake, spawned))
                    .map(|worker| (cancel, worker))
            });
            let worker = started.map_err(|e| {
                crate::builtins::unregister_managed_pid(pid);
                refusal("PROC_MONITOR", e.to_string())
            })?;
            let adopted = target.adopted;
            monitors.insert(
                pid,
                Monitor {
                    pidfd: pidfd.clone(),
                    child: child.take(),
                    target: Some(target),
                    keep_wake: None,
                },
            );
            Ok(Self {
                pid: pid as u32,
                pidfd,
                worker: Some(worker),
                release,
                adopted,
            })
        }

        pub fn finished(&self) -> bool {
            // The worker holds this lock until it has also queued the exit.
            !CHILDREN
                .lock()
                .unwrap()
                .get(&(self.pid as i32))
                .is_some_and(|monitor| Arc::ptr_eq(&monitor.pidfd, &self.pidfd))
        }

        pub fn signal(&self, signal: i32, liveness: bool) -> bool {
            if liveness && self.adopted {
                return wait_ready(&mut [poll_in(self.pidfd.as_raw_fd())], 0) == 0;
            }
            signal_leader(&self.pidfd, signal)
        }

        pub fn start_ticks(&self) -> MixResult<u64> {
            let pid = self.pid as i32;
            let ticks = start_ticks(pid)?;
            if !still_names(&self.pidfd, pid)? {
                return Err(gone(pid));
            }
            Ok(ticks)
        }
    }

    impl Drop for ChildWatch {
        fn drop(&mut self) {
            if self.release
                && let Some(monitor) = CHILDREN.lock().unwrap().get_mut(&(self.pid as i32))
                && Arc::ptr_eq(&monitor.pidfd, &self.pidfd)
            {
                monitor.target = None;
                // Dropping the wake peer would cancel the worker. Keep
                // it alive in the monitor until exit or final reap.
                if let Some((cancel, _)) = self.worker.take() {
                    monitor.keep_wake = Some(cancel);
                }
            }
            if let Some((cancel, worker)) = self.worker.take() {
                let _ = cancel.shutdown(std::net::Shutdown::Write);
                let _ = worker.join();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{process::Command, time::Duration};

        /// Kernel PID reuse cannot be forced here, so the entry of a reaped
        /// process is filed under the number of a live one.
        #[test]
        fn a_reused_pid_waits_for_the_earlier_monitor() {
            let mut gone = Command::new("true").spawn().unwrap();
            let earlier = Arc::new(open_pidfd(gone.id() as i32).unwrap());
            gone.wait().unwrap();
            let child = Command::new("sleep").arg("60").spawn().unwrap();
            let pid = child.id() as i32;
            CHILDREN.lock().unwrap().insert(
                pid,
                Monitor {
                    pidfd: earlier.clone(),
                    child: None,
                    target: None,
                    keep_wake: None,
                },
            );
            let worker = thread::spawn(move || {
                thread::sleep(Duration::from_millis(100));
                let own = CHILDREN.lock().unwrap().remove(&pid).unwrap();
                Arc::ptr_eq(&own.pidfd, &earlier)
            });
            let watch = ChildWatch::new(child, "next".into(), false, Arc::default()).unwrap();
            assert!(worker.join().unwrap(), "the earlier worker lost its entry");
            assert!(!watch.finished());
            assert!(watch.signal(0, false));
            drop(watch);
            assert!(!CHILDREN.lock().unwrap().contains_key(&pid));
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{ChildWatch, ProcessWatch, start_ticks, wake};

#[cfg(not(target_os = "linux"))]
pub(crate) fn start_ticks(_: i32) -> MixResult<u64> {
    Err(refusal(
        "PROC_UNSUPPORTED",
        "proc_start_ticks requires Linux",
    ))
}

#[cfg(not(target_os = "linux"))]
pub(crate) struct ProcessWatch;
#[cfg(not(target_os = "linux"))]
impl ProcessWatch {
    pub fn cancel(&self) {}
    pub fn new(_: crate::builtins::ProcessWatchSpec, _: Arc<Queue>, _: String) -> MixResult<Self> {
        Err(refusal(
            "PROC_UNSUPPORTED",
            "process_watch requires Linux pidfd",
        ))
    }
    pub fn finished(&self) -> bool {
        true
    }
    pub fn write(&self, _: &[u8]) -> MixResult<bool> {
        Ok(false)
    }
    pub fn close_stdin(&self) -> MixResult<bool> {
        Ok(false)
    }
}
#[cfg(not(target_os = "linux"))]
pub(crate) struct ChildWatch {
    pub pid: u32,
}
#[cfg(not(target_os = "linux"))]
impl ChildWatch {
    pub fn new(mut child: Child, _: String, _: bool, _: Arc<Queue>) -> MixResult<Self> {
        let _ = child.kill();
        let _ = child.wait();
        Err(refusal(
            "PROC_UNSUPPORTED",
            "managed spawn requires Linux pidfd",
        ))
    }
    pub fn adopt(_: i32, _: u64, _: String, _: Arc<Queue>) -> MixResult<Self> {
        Err(refusal(
            "PROC_UNSUPPORTED",
            "proc_adopt requires Linux pidfd",
        ))
    }
    pub fn finished(&self) -> bool {
        true
    }
    pub fn signal(&self, _: i32, _: bool) -> bool {
        false
    }
    pub fn start_ticks(&self) -> MixResult<u64> {
        start_ticks(self.pid as i32)
    }
}
