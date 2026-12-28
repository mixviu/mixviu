// SPDX-License-Identifier: MIT OR Apache-2.0
//! SSH sessions call setsid, so the Mix spawn group alone cannot contain them.
//! Adopt orphaned descendants and finish reaping them before Mix removes files.

use rustix::{
    io::Errno,
    process::{Pid, Signal, WaitOptions, getpid, kill_process, set_child_subreaper, wait},
};
use std::{
    env, fs, io,
    process::{Command, ExitCode},
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(20);
const SHUTDOWN: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Cleanup {
    reaped: usize,
    killed: usize,
}

fn drain_children() -> io::Result<Cleanup> {
    let deadline = Instant::now() + SHUTDOWN;
    let mut cleanup = Cleanup::default();
    loop {
        match wait(WaitOptions::NOHANG) {
            Ok(Some((_, status))) => {
                cleanup.reaped += 1;
                if status.terminating_signal() == Some(Signal::KILL.as_raw()) {
                    cleanup.killed += 1;
                }
                continue;
            }
            Err(Errno::CHILD) => return Ok(cleanup),
            Err(Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(None) => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::other("fixture children survived SIGKILL"));
        }
        let signal = if remaining > SHUTDOWN / 2 {
            Signal::TERM
        } else {
            Signal::KILL
        };
        // Only our direct children can appear here. This single-threaded
        // process does not reap between reading the list and signalling, so
        // exited children still hold their PIDs. Recheck until wait says ECHILD.
        for pid in fs::read_to_string("/proc/thread-self/children")?.split_whitespace() {
            let pid = Pid::from_raw(pid.parse().map_err(io::Error::other)?)
                .ok_or_else(|| io::Error::other("invalid child PID"))?;
            match kill_process(pid, signal) {
                Ok(()) | Err(Errno::SRCH) => {}
                Err(error) => return Err(error.into()),
            }
        }
        thread::sleep(POLL);
    }
}

fn self_test_child(mode: &str) -> io::Result<ExitCode> {
    if !matches!(mode, "deadline" | "orphan") {
        return Err(io::Error::other("expected a shutdown self-test mode"));
    }
    // The test starts this process with TERM ignored. The sleep command
    // inherits that disposition. Leave its wait to the subreaper.
    #[allow(
        clippy::zombie_processes,
        reason = "deliberate adoption by the supervisor"
    )]
    let descendant = Command::new("sleep").arg("30").spawn()?;
    drop(descendant);
    if mode == "deadline" {
        thread::sleep(Duration::from_secs(30));
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> io::Result<ExitCode> {
    let mut args = env::args_os().skip(1);
    let first = args
        .next()
        .ok_or_else(|| io::Error::other("expected a fixture deadline in seconds"))?;
    if first == "--self-test-child" {
        let mode = args.next().unwrap_or_default();
        return self_test_child(&mode.to_string_lossy());
    }
    let seconds = first
        .to_str()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| io::Error::other("invalid fixture deadline in seconds"))?;
    let program = args
        .next()
        .ok_or_else(|| io::Error::other("expected a fixture command"))?;

    set_child_subreaper(Some(getpid()))?;
    let mut child = Command::new(program).args(args).spawn()?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status.code().unwrap_or(1) as u8),
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
            Ok(None) => {
                eprintln!("fixture command timed out");
                break Ok(124);
            }
            Err(error) => break Err(error),
        }
    };
    let cleanup = drain_children()?;
    println!(
        "Remote fixture cleanup: pass (no child processes remain, reaped {}, SIGKILL required for {})",
        cleanup.reaped, cleanup.killed
    );
    result.map(ExitCode::from)
}
