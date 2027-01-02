// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `mix edit FILE` on a real terminal: it saves, gives the terminal back as it
//! was, and keeps unsaved text when the terminal goes away.
#![cfg(target_os = "linux")]
#[path = "support/pty.rs"]
mod pty;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(20);
const ENTER: &str = "\x1b[?1049h";
const LEAVE: &str = "\x1b[?1049l";

// openpty has no atomic CLOEXEC variant, so fixtures run one at a time.
static FIXTURE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Terminal {
    child: Child,
    session: pty::Session,
    master: Option<File>,
    slave: File,
    seen: String,
    home: tempfile::TempDir,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.session.kill();
        self.session.reap();
    }
}

/// The settings that raw mode changes.
fn modes(f: &File) -> (u32, u32, u32, u32) {
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::tcgetattr(f.as_raw_fd(), &mut t) }, 0);
    (t.c_iflag, t.c_oflag, t.c_cflag, t.c_lflag)
}

impl Terminal {
    /// Run `mix` with `f` seeded in its home; `editing`: as `mix edit f`.
    fn new(editing: bool) -> Self {
        let lock = FIXTURE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = tempfile::tempdir().unwrap();
        fs::write(home.path().join("f"), "one\ntwo\n").unwrap();
        fs::write(
            home.path().join(".mixrc"),
            "fn prompt()\nreturn \"EDPTY> \"\nend\n",
        )
        .unwrap();
        let (mut master, mut slave) = (-1, -1);
        let size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let opened = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size,
            )
        };
        assert_eq!(opened, 0);
        for fd in [master, slave] {
            let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            assert_eq!(rc, 0);
        }
        let master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_mix"));
        pty::guard(&mut cmd);
        if editing {
            cmd.args(["edit", "f"]);
        }
        cmd.current_dir(home.path())
            .env("HOME", home.path())
            .env("TERM", "xterm-256color")
            .env("MIX_STATS", "off")
            .env_remove("MIX_SESSION_FD")
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap());
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().unwrap();
        Self {
            session: pty::Session::new(&child),
            child,
            master: Some(master),
            slave,
            seen: String::new(),
            home,
            _lock: lock,
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn send(&mut self, bytes: &str) {
        let master = self.master.as_mut().unwrap();
        master.write_all(bytes.as_bytes()).unwrap();
    }

    /// Read until `marker`, and forget everything up to it.
    fn until(&mut self, marker: &str) {
        let deadline = Instant::now() + LIMIT;
        loop {
            if let Some(at) = self.seen.find(marker) {
                self.seen.drain(..at + marker.len());
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no {marker:?} in {:?}",
                self.seen
            );
            let master = self.master.as_mut().unwrap();
            let mut fd = libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fd, 1, 50) } <= 0 {
                continue;
            }
            let mut bytes = [0; 4096];
            let n = master.read(&mut bytes).unwrap();
            let new = String::from_utf8_lossy(&bytes[..n]).into_owned();
            // The prompt asks where the cursor is.
            if new.contains("\x1b[6n") {
                master.write_all(b"\x1b[1;1R").unwrap();
            }
            self.seen.push_str(&new);
        }
    }

    fn wait(&mut self) -> i32 {
        let deadline = Instant::now() + LIMIT;
        loop {
            if let Some(status) = pty::try_wait(&mut self.child).unwrap() {
                return status.code().unwrap_or(-1);
            }
            assert!(Instant::now() < deadline, "mix did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn body(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn it_saves_and_gives_the_terminal_back() {
    let mut t = Terminal::new(true);
    let before = modes(&t.slave);
    t.until(ENTER);
    t.until("line 1/3");
    assert_ne!(modes(&t.slave), before, "raw while editing");
    // An arrow key split in two, then a word and ^X.
    t.send("\x1b");
    std::thread::sleep(Duration::from_millis(150));
    t.send("[Bnew ");
    t.until("Modified");
    t.send("\x18");
    t.until(LEAVE);
    assert_eq!(t.wait(), 0);
    assert_eq!(modes(&t.slave), before);
    assert_eq!(body(&t.file("f")), "one\nnew two\n");
}

#[test]
fn a_lost_terminal_keeps_the_text_beside_the_file() {
    let mut t = Terminal::new(true);
    t.until("line 1/3");
    t.send("unsaved ");
    t.until("Modified");
    drop(t.master.take());
    assert_eq!(t.wait(), 3);
    assert_eq!(body(&t.file("f")), "one\ntwo\n");
    let copy = t.file("f.save");
    assert_eq!(body(&copy), "unsaved one\ntwo\n");
    let mode = fs::metadata(&copy).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// Typed ahead, `y` must not answer a question nobody has seen.
#[test]
fn keys_typed_ahead_do_not_answer_a_question() {
    let mut t = Terminal::new(true);
    t.until("line 1/3");
    fs::write(t.file("f"), "theirs\n").unwrap();
    t.send("X\x18y");
    t.until("[y/N]");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(body(&t.file("f")), "theirs\n");
    t.send("y");
    t.until(LEAVE);
    assert_eq!(t.wait(), 0);
    assert_eq!(body(&t.file("f")), "Xone\ntwo\n");
}

/// Nor does the rest of a paste that began before the question.
#[test]
fn a_paste_around_a_question_does_not_answer_it() {
    let mut t = Terminal::new(true);
    t.until("line 1/3");
    fs::write(t.file("f"), "theirs\n").unwrap();
    t.send("X\x18\x1b[200~");
    t.until("[y/N]");
    std::thread::sleep(Duration::from_millis(200));
    t.send("yes\x1b[201~");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(body(&t.file("f")), "theirs\n");
    t.send("y");
    t.until(LEAVE);
    assert_eq!(t.wait(), 0);
    assert_eq!(body(&t.file("f")), "Xone\ntwo\n");
}

#[test]
fn an_interrupt_from_outside_keeps_the_text() {
    let mut t = Terminal::new(true);
    let before = modes(&t.slave);
    t.until("line 1/3");
    t.send("unsaved ");
    t.until("Modified");
    assert_eq!(unsafe { libc::kill(t.child.id() as i32, libc::SIGINT) }, 0);
    assert_eq!(t.wait(), 3);
    assert_eq!(modes(&t.slave), before);
    assert_eq!(body(&t.file("f.save")), "unsaved one\ntwo\n");
}

#[test]
fn from_the_prompt_it_comes_back_to_the_prompt() {
    let mut t = Terminal::new(false);
    t.until("EDPTY> ");
    t.send("mix edit +2 f\r");
    t.until(ENTER);
    t.until("line 2/3");
    t.send("X\x18");
    t.until(LEAVE);
    t.until("EDPTY> ");
    assert_eq!(body(&t.file("f")), "one\nXtwo\n");
    t.send("print(\"still \" .. \"here\")\r");
    t.until("still here");
}
