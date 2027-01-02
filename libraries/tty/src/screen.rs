// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! A full-screen session on the process's own terminal.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{Decoder, Key};

const IN: RawFd = libc::STDIN_FILENO;
const OUT: RawFd = libc::STDOUT_FILENO;

/// Alternate screen, bracketed paste, ordinary cursor keys, autowrap.
const ENTER: &[u8] = b"\x1b[?1049h\x1b[?2004h\x1b[?1l\x1b>\x1b[?7h\x1b[0m\x1b[2J";
const LEAVE: &[u8] = b"\x1b[?2004l\x1b[0m\x1b[?25h\x1b[?1049l";

/// What the screen should show. A row may carry SGR styles and must not be
/// wider than the screen; the painter ends each row's styles itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Frame {
    pub rows: Vec<String>,
    /// Column and row, from 0. `None` hides the cursor.
    pub cursor: Option<(usize, usize)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Key(Key),
    Resize,
    /// The terminal went away or the process was asked to end.
    Hangup,
}

/// Raw mode and the alternate screen, until dropped or [`Screen::close`]d.
pub struct Screen {
    saved: Option<libc::termios>,
    decoder: Decoder,
    bytes: VecDeque<u8>,
    shown: Vec<String>,
    wake: UnixStream,
    resized: Arc<AtomicBool>,
    hangup: Arc<AtomicBool>,
    hooks: Vec<signal_hook::SigId>,
}

fn check(rc: libc::c_int) -> io::Result<()> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Wait until any of `fds` is ready or reports an error.
fn wait(fds: &mut [libc::pollfd]) -> io::Result<()> {
    loop {
        // SAFETY: the pointer and count describe the same live slice.
        match check(unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) }) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            other => return other,
        }
    }
}

fn poll_for(fd: RawFd, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

fn write_all(mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: the pointer and length describe the same live slice.
        let n = unsafe { libc::write(OUT, bytes.as_ptr().cast(), bytes.len()) };
        if n >= 0 {
            bytes = &bytes[n as usize..];
            continue;
        }
        let e = io::Error::last_os_error();
        match e.kind() {
            io::ErrorKind::Interrupted => {}
            // Someone else left the shared terminal description non-blocking.
            io::ErrorKind::WouldBlock => wait(&mut [poll_for(OUT, libc::POLLOUT)])?,
            _ => return Err(e),
        }
    }
    Ok(())
}

impl Screen {
    /// Whether standard input and output are both a terminal.
    pub fn available() -> bool {
        // SAFETY: plain calls on descriptor numbers.
        unsafe { libc::isatty(IN) == 1 && libc::isatty(OUT) == 1 }
    }

    /// Take the terminal over. Pastes longer than `max_paste` bytes are read
    /// and reported as [`Key::PasteTooLong`].
    pub fn open(max_paste: usize) -> io::Result<Self> {
        let (wake, notify) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        notify.set_nonblocking(true)?;
        let mut screen = Self {
            saved: None,
            decoder: Decoder::new(max_paste),
            bytes: VecDeque::new(),
            shown: Vec::new(),
            wake,
            resized: Arc::default(),
            hangup: Arc::default(),
            hooks: Vec::new(),
        };
        for (signal, flag) in [
            (libc::SIGWINCH, &screen.resized),
            (libc::SIGHUP, &screen.hangup),
            (libc::SIGTERM, &screen.hangup),
            (libc::SIGINT, &screen.hangup),
            (libc::SIGQUIT, &screen.hangup),
        ] {
            // The flag first: whoever is woken finds it set.
            let hooks = [
                signal_hook::flag::register(signal, flag.clone())?,
                signal_hook::low_level::pipe::register(signal, notify.try_clone()?)?,
            ];
            screen.hooks.extend(hooks);
        }
        // SAFETY: termios is plain data that tcgetattr fills in.
        let mut saved = unsafe { std::mem::zeroed() };
        // SAFETY: both calls get live termios values.
        check(unsafe { libc::tcgetattr(IN, &mut saved) })?;
        let mut raw = saved;
        unsafe { libc::cfmakeraw(&mut raw) };
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        // TCSANOW keeps what was typed ahead.
        check(unsafe { libc::tcsetattr(IN, libc::TCSANOW, &raw) })?;
        // From here the drop restores the terminal.
        screen.saved = Some(saved);
        write_all(ENTER)?;
        Ok(screen)
    }

    /// Columns and rows.
    pub fn size(&self) -> (usize, usize) {
        // SAFETY: winsize is plain data that the ioctl fills in.
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        let known = unsafe { libc::ioctl(OUT, libc::TIOCGWINSZ, &mut size) } == 0;
        if !known || size.ws_col == 0 || size.ws_row == 0 {
            return (80, 24);
        }
        (size.ws_col.into(), size.ws_row.into())
    }

    /// Forget what is on the screen, so the next [`Self::draw`] repaints it all.
    pub fn repaint(&mut self) {
        self.shown.clear();
    }

    /// Show `frame`, rewriting only the rows that changed.
    pub fn draw(&mut self, frame: &Frame) -> io::Result<()> {
        let mut out = String::from("\x1b[?25l");
        if self.shown.len() != frame.rows.len() {
            out.push_str("\x1b[0m\x1b[2J");
            self.shown = vec![String::new(); frame.rows.len()];
        }
        for (n, (row, shown)) in frame.rows.iter().zip(&mut self.shown).enumerate() {
            if row != shown {
                // Cleared before, not after: a full row leaves the cursor on
                // its last cell, which a clear to the end would erase.
                out.push_str(&format!("\x1b[{};1H\x1b[2K{row}\x1b[0m", n + 1));
                shown.clone_from(row);
            }
        }
        if let Some((column, row)) = frame.cursor {
            out.push_str(&format!("\x1b[{};{}H\x1b[?25h", row + 1, column + 1));
        }
        write_all(out.as_bytes())
    }

    /// The next key already read, if a whole one is. Draw when there is none.
    pub fn buffered(&mut self) -> Option<Key> {
        while let Some(byte) = self.bytes.pop_front() {
            if let Some(key) = self.decoder.feed(byte) {
                return Some(key);
            }
        }
        None
    }

    /// Drop everything typed so far, for a question just drawn: nobody can have
    /// meant it as the answer. It is read, not flushed, so that a paste that
    /// has begun is still a paste when the rest of it arrives.
    pub fn forget_input(&mut self) {
        while self.buffered().is_some() {}
        // Bounded, for input that never stops.
        for _ in 0..1024 {
            let mut fd = poll_for(IN, libc::POLLIN);
            let mut buf = [0u8; 4096];
            // SAFETY: each pointer and length describe one live buffer.
            let n = unsafe {
                if libc::poll(&mut fd, 1, 0) <= 0 || fd.revents & libc::POLLIN == 0 {
                    return;
                }
                libc::read(IN, buf.as_mut_ptr().cast(), buf.len())
            };
            // The next wait reports an end or an error.
            if n <= 0 {
                return;
            }
            self.bytes.extend(&buf[..n as usize]);
            while self.buffered().is_some() {}
        }
    }

    /// The next key or event, waiting for it.
    pub fn wait_input(&mut self) -> io::Result<Input> {
        loop {
            if self.hangup.load(Ordering::SeqCst) {
                return Ok(Input::Hangup);
            }
            if self.resized.swap(false, Ordering::SeqCst) {
                self.repaint();
                return Ok(Input::Resize);
            }
            if let Some(key) = self.buffered() {
                return Ok(Input::Key(key));
            }
            let mut fds = [
                poll_for(IN, libc::POLLIN),
                poll_for(self.wake.as_raw_fd(), libc::POLLIN),
            ];
            wait(&mut fds)?;
            let mut buf = [0u8; 4096];
            if fds[1].revents != 0 {
                // Only a wake-up; the flags say why.
                // SAFETY: the pointer and length describe the same buffer.
                unsafe { libc::read(fds[1].fd, buf.as_mut_ptr().cast(), buf.len()) };
                continue;
            }
            // SAFETY: as above.
            match unsafe { libc::read(IN, buf.as_mut_ptr().cast(), buf.len()) } {
                0 => return Ok(Input::Hangup),
                n if n > 0 => self.bytes.extend(&buf[..n as usize]),
                _ => {
                    let e = io::Error::last_os_error();
                    if !matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) {
                        return Err(e);
                    }
                }
            }
        }
    }

    /// Give the terminal back as it was. Dropping does the same.
    pub fn close(&mut self) {
        if let Some(saved) = self.saved.take() {
            // The modes first: they matter most, and need no output.
            // SAFETY: a live termios this process read earlier.
            unsafe { libc::tcsetattr(IN, libc::TCSANOW, &saved) };
            if !self.hangup.load(Ordering::SeqCst) {
                let _ = write_all(LEAVE);
            } else {
                // Perhaps nobody reads any more: try once, never wait.
                // SAFETY: the pointer and length describe the same constant.
                unsafe {
                    let flags = libc::fcntl(OUT, libc::F_GETFL);
                    libc::fcntl(OUT, libc::F_SETFL, flags | libc::O_NONBLOCK);
                    libc::write(OUT, LEAVE.as_ptr().cast(), LEAVE.len());
                    libc::fcntl(OUT, libc::F_SETFL, flags);
                }
            }
        }
        for hook in self.hooks.drain(..) {
            signal_hook::low_level::unregister(hook);
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.close();
    }
}
