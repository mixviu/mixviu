// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::{ProviderError, Result, Step};

const IO_BUFFER: usize = 8192;
const MAX_DIAGNOSTIC: usize = 16 * 1024;
const REAP: Duration = Duration::from_secs(1);
static REAPER: Mutex<Option<mpsc::Sender<Child>>> = Mutex::new(None);

fn start_reaper(
    cache: &Mutex<Option<mpsc::Sender<Child>>>,
    start: impl FnOnce(mpsc::Receiver<Child>) -> io::Result<()>,
) -> Result<mpsc::Sender<Child>> {
    let mut cache = cache.lock().unwrap();
    if let Some(send) = &*cache {
        return Ok(send.clone());
    }
    let (send, recv) = mpsc::channel();
    start(recv).map_err(|_| ProviderError::Unavailable)?;
    *cache = Some(send.clone());
    Ok(send)
}

fn reap_children(receiver: mpsc::Receiver<Child>) {
    let mut pending = Vec::<Child>::new();
    loop {
        if pending.is_empty() {
            match receiver.recv() {
                Ok(child) => pending.push(child),
                Err(_) => return,
            }
        } else if let Ok(child) = receiver.recv_timeout(Duration::from_millis(50)) {
            pending.push(child);
        }
        pending.retain_mut(|child| match child.try_wait() {
            Ok(status) => status.is_none(),
            Err(error) => error.raw_os_error() != Some(libc::ECHILD),
        });
    }
}

pub(super) struct Leader {
    child: Mutex<Option<Child>>,
    pid: libc::pid_t,
    reaper: mpsc::Sender<Child>,
}

impl Leader {
    pub(super) fn pid(&self) -> libc::pid_t {
        self.pid
    }

    pub(super) fn stop(&self) {
        let Some(mut child) = self.child.lock().unwrap().take() else {
            return;
        };
        // The process-group leader remains unreaped until after this signal, so
        // the group number cannot refer to another launch.
        unsafe { libc::kill(-self.pid, libc::SIGKILL) };
        let deadline = Instant::now() + REAP;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Err(error) if error.raw_os_error() == Some(libc::ECHILD) => return,
                _ if Instant::now() >= deadline => break,
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        // A task blocked inside the kernel can outlive the caller's budget.
        // Keep the wait owned by a reaper in that case.
        let _ = self.reaper.send(child);
    }
}

pub(super) struct Process {
    pub(super) leader: Arc<Leader>,
    input: Option<ChildStdin>,
    pub(super) output: ChildStdout,
    error: ChildStderr,
    diagnostics: Vec<u8>,
    error_eof: bool,
    /// The launch goes through a jump host, whose own `ssh` writes to the
    /// same stderr.
    pub(super) routed: bool,
}

impl Process {
    pub(super) fn spawn(command: &mut Command, pipe_input: bool) -> Result<Self> {
        let reaper = start_reaper(&REAPER, |recv| {
            std::thread::Builder::new()
                .name("sftp-reaper".into())
                .spawn(move || reap_children(recv))?;
            Ok(())
        })?;
        command
            .stdin(if pipe_input {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // POSIX setsid is async-signal-safe. It gives SSH no controlling TTY
        // and lets cleanup signal its private group, including proxy children.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => ProviderError::EdgeMissing,
            _ => ProviderError::Unavailable,
        })?;
        // These descriptors were requested above and are always present.
        let input = child.stdin.take();
        let output = child.stdout.take().expect("piped ssh stdout");
        let error = child.stderr.take().expect("piped ssh stderr");
        let process = Self {
            input,
            output,
            error,
            leader: Arc::new(Leader {
                pid: child.id() as libc::pid_t,
                child: Mutex::new(Some(child)),
                reaper,
            }),
            diagnostics: Vec::new(),
            error_eof: false,
            routed: false,
        };
        nonblocking(process.output.as_fd())?;
        nonblocking(process.error.as_fd())?;
        if let Some(input) = &process.input {
            nonblocking(input.as_fd())?;
        }
        Ok(process)
    }

    pub(super) fn diagnostics(&self) -> &[u8] {
        &self.diagnostics
    }

    pub(super) fn drain_error(&mut self) -> Result<()> {
        let mut buffer = [0; IO_BUFFER];
        match self.error.read(&mut buffer) {
            Ok(0) => self.error_eof = true,
            Ok(n) => {
                // Keep the prefix so truncation cannot hide the boundary
                // between OpenSSH diagnostics and peer disconnect text.
                let keep = n.min(MAX_DIAGNOSTIC - self.diagnostics.len());
                self.diagnostics.extend_from_slice(&buffer[..keep]);
            }
            Err(error) if retry(&error) => (),
            Err(_) => return Err(ProviderError::Disconnected),
        }
        Ok(())
    }

    pub(super) fn read(&mut self, buffer: &mut [u8], step: &Step<'_>) -> Result<usize> {
        loop {
            step.check()?;
            self.drain_error()?;
            match self.output.read(buffer) {
                Ok(n) => return Ok(n),
                Err(error) if retry(&error) => {
                    self.pause(Some((self.output.as_raw_fd(), libc::POLLIN)), step)?
                }
                Err(_) => return Err(ProviderError::Disconnected),
            }
        }
    }

    pub(super) fn write(
        &mut self,
        mut data: &[u8],
        received: &mut Vec<u8>,
        limit: usize,
        step: &Step<'_>,
    ) -> Result<()> {
        let mut buffer = [0; IO_BUFFER];
        while !data.is_empty() {
            step.check()?;
            self.drain_error()?;
            let input = self.input.as_mut().ok_or(ProviderError::Disconnected)?;
            let fd = input.as_raw_fd();
            match input.write(data) {
                Ok(0) => return Err(ProviderError::Disconnected),
                Ok(n) => data = &data[n..],
                Err(error) if retry(&error) => match self.output.read(&mut buffer) {
                    Ok(0) => return Err(ProviderError::Disconnected),
                    Ok(n) if n <= limit.saturating_sub(received.len()) => {
                        received.extend_from_slice(&buffer[..n])
                    }
                    Ok(_) => return Err(ProviderError::Protocol),
                    Err(error) if retry(&error) => {
                        let stderr = if self.error_eof {
                            -1
                        } else {
                            self.error.as_raw_fd()
                        };
                        poll(
                            &mut [
                                poll_fd(fd, libc::POLLOUT),
                                poll_fd(self.output.as_raw_fd(), libc::POLLIN),
                                poll_fd(stderr, libc::POLLIN),
                            ],
                            step,
                        )?;
                    }
                    Err(_) => return Err(ProviderError::Disconnected),
                },
                Err(_) => return Err(ProviderError::Disconnected),
            }
        }
        Ok(())
    }

    pub(super) fn pause(
        &self,
        fd: Option<(libc::c_int, libc::c_short)>,
        step: &Step<'_>,
    ) -> Result<()> {
        let (fd, events) = fd.unwrap_or((-1, 0));
        let error = if self.error_eof {
            -1
        } else {
            self.error.as_raw_fd()
        };
        poll(
            &mut [poll_fd(fd, events), poll_fd(error, libc::POLLIN)],
            step,
        )
    }

    pub(super) fn wait(&mut self, step: &Step<'_>) -> Result<ExitStatus> {
        loop {
            step.check()?;
            self.drain_error()?;
            if self.exited()? {
                // The leader still owns its PID. Kill any remaining proxy
                // process before releasing it, even after a successful exit.
                let mut guard = self.leader.child.lock().unwrap();
                let child = guard.as_mut().ok_or(ProviderError::Disconnected)?;
                unsafe { libc::kill(-self.leader.pid, libc::SIGKILL) };
                let status = child.try_wait().map_err(|_| ProviderError::Disconnected)?;
                if let Some(status) = status {
                    guard.take();
                    return Ok(status);
                }
            }
            self.pause(None, step)?;
        }
    }

    pub(super) fn exited(&self) -> Result<bool> {
        let guard = self.leader.child.lock().unwrap();
        if guard.is_none() {
            return Ok(true);
        }
        // WNOWAIT observes exit without releasing the process group identity.
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                self.leader.pid as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            return Ok(unsafe { info.assume_init().si_pid() } != 0);
        }
        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        Err(ProviderError::Disconnected)
    }

    pub(super) fn check_idle(&mut self) -> Result<()> {
        self.drain_error()?;
        if self.exited()? {
            return Err(ProviderError::Disconnected);
        }
        Ok(())
    }

    pub(super) fn close(&mut self, step: &Step<'_>) -> Result<()> {
        self.input.take();
        let mut discard = [0; IO_BUFFER];
        while self.read(&mut discard, step)? != 0 {}
        self.wait(step)?;
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.leader.stop();
    }
}

fn nonblocking(fd: BorrowedFd<'_>) -> Result<()> {
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(ProviderError::Io);
    }
    Ok(())
}

pub(super) fn poll_fd(fd: libc::c_int, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

pub(super) fn poll(fds: &mut [libc::pollfd], step: &Step<'_>) -> Result<()> {
    let wait = step.network_wait()?;
    let rc = unsafe {
        libc::poll(
            fds.as_mut_ptr(),
            fds.len() as libc::nfds_t,
            wait.as_millis() as libc::c_int,
        )
    };
    step.check()?;
    if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
        return Err(ProviderError::Io);
    }
    Ok(())
}

pub(super) fn retry(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reaper_start_retries_a_failure_and_caches_success() {
        let cache = Mutex::new(None);
        let failed = start_reaper(&cache, |_| Err(io::Error::from(io::ErrorKind::WouldBlock)));
        assert!(matches!(failed, Err(ProviderError::Unavailable)));
        let reaper = start_reaper(&cache, |recv| {
            std::thread::Builder::new().spawn(move || reap_children(recv))?;
            Ok(())
        });
        assert!(reaper.is_ok());
        assert!(start_reaper(&cache, |_| panic!("the running reaper should be reused")).is_ok());
    }
}
