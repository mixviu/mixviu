// SPDX-License-Identifier: MIT OR Apache-2.0
//! SSH sessions call setsid, so the Mix spawn group alone cannot contain them.
//! Adopt orphaned descendants and finish reaping them before Mix removes files.

use rustix::{
    io::Errno,
    process::{Pid, Signal, WaitOptions, getpid, kill_process, set_child_subreaper, wait},
};
use std::{
    collections::{HashMap, HashSet},
    env, fs, io,
    process::{Command, ExitCode},
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(20);
const TERM_GRACE: Duration = Duration::from_millis(400);
const SHUTDOWN: Duration = Duration::from_secs(2);
const FINAL_REAP: Duration = Duration::from_secs(1);
const TEST_LIFETIME: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Cleanup {
    reaped: usize,
    terminated: usize,
    killed: usize,
    escalated: usize,
    final_killed: usize,
    shortest_grace: Option<Duration>,
}

fn drain_children() -> io::Result<Cleanup> {
    let deadline = Instant::now() + SHUTDOWN;
    let reap_deadline = deadline + FINAL_REAP;
    let mut cleanup = Cleanup::default();
    let mut term_sent = HashMap::<Pid, Instant>::new();
    let mut escalated = HashSet::new();
    let mut final_kills = HashSet::new();
    loop {
        match wait(WaitOptions::NOHANG) {
            Ok(Some((pid, status))) => {
                cleanup.reaped += 1;
                term_sent.remove(&pid);
                let after_term = escalated.remove(&pid);
                let final_kill = final_kills.remove(&pid);
                let signal = status.terminating_signal();
                if signal == Some(Signal::TERM.as_raw()) {
                    cleanup.terminated += 1;
                }
                if signal == Some(Signal::KILL.as_raw()) {
                    cleanup.killed += 1;
                    cleanup.escalated += usize::from(after_term);
                    cleanup.final_killed += usize::from(final_kill);
                }
                continue;
            }
            Err(Errno::CHILD) => return Ok(cleanup),
            Err(Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(None) => {}
        }
        if Instant::now() >= reap_deadline {
            return Err(io::Error::other(
                "fixture children survived the final SIGKILL sweep",
            ));
        }
        // Only our direct children can appear here. This single-threaded
        // process does not reap between reading the list and signalling, so
        // exited children still hold their PIDs. Recheck until wait says ECHILD.
        for pid in fs::read_to_string("/proc/thread-self/children")?.split_whitespace() {
            let pid = Pid::from_raw(pid.parse().map_err(io::Error::other)?)
                .ok_or_else(|| io::Error::other("invalid child PID"))?;
            // An orphan adopted after its parent is killed gets its own
            // grace period, inside the overall shutdown deadline.
            let final_sweep = Instant::now() >= deadline;
            let signal = if final_sweep {
                if final_kills.contains(&pid) {
                    continue;
                }
                Signal::KILL
            } else {
                match term_sent.get(&pid) {
                    None => Signal::TERM,
                    Some(sent) if sent.elapsed() >= TERM_GRACE && !escalated.contains(&pid) => {
                        Signal::KILL
                    }
                    Some(_) => continue,
                }
            };
            match kill_process(pid, signal) {
                Ok(()) if final_sweep => {
                    final_kills.insert(pid);
                }
                Ok(()) if signal == Signal::TERM => {
                    term_sent.insert(pid, Instant::now());
                }
                Ok(()) => {
                    escalated.insert(pid);
                    let grace = term_sent[&pid].elapsed();
                    cleanup.shortest_grace =
                        Some(cleanup.shortest_grace.map_or(grace, |old| old.min(grace)));
                }
                Err(Errno::SRCH) => {}
                Err(error) => return Err(error.into()),
            }
        }
        thread::sleep(POLL);
    }
}

fn self_test_child(mode: &str) -> io::Result<ExitCode> {
    // Each test descendant inherits the root's ignored TERM disposition.
    let mut command = if let Some(depth) = mode.strip_prefix("chain-") {
        let depth = depth
            .parse::<u8>()
            .ok()
            .filter(|depth| (1..=7).contains(depth))
            .ok_or_else(|| io::Error::other("invalid shutdown test chain depth"))?;
        if depth == 1 {
            thread::sleep(TEST_LIFETIME);
            return Ok(ExitCode::SUCCESS);
        }
        let mut command = Command::new(env::current_exe()?);
        command.args(["--self-test-child", &format!("chain-{}", depth - 1)]);
        command
    } else if matches!(mode, "deadline" | "orphan") {
        let mut command = Command::new("sleep");
        command.arg(TEST_LIFETIME.as_secs().to_string());
        command
    } else {
        return Err(io::Error::other("expected a shutdown self-test mode"));
    };
    #[allow(
        clippy::zombie_processes,
        reason = "deliberate adoption by the supervisor"
    )]
    let descendant = command.spawn()?;
    drop(descendant);
    if mode != "orphan" {
        thread::sleep(TEST_LIFETIME);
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
    let (receipt, first) = if first == "--cleanup-receipt" {
        let path = args
            .next()
            .ok_or_else(|| io::Error::other("expected a cleanup receipt path"))?;
        let timeout = args
            .next()
            .ok_or_else(|| io::Error::other("expected a fixture deadline"))?;
        (Some(path), timeout)
    } else {
        (None, first)
    };
    let seconds = first
        .to_str()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| io::Error::other("invalid fixture deadline in seconds"))?;
    let program = args
        .next()
        .ok_or_else(|| io::Error::other("expected a fixture command"))?;

    set_child_subreaper(Some(getpid()))?;
    let mut child = Command::new(program).args(args).spawn()?;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(seconds);
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status.code().unwrap_or(1) as u8),
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
            Ok(None) => {
                eprintln!(
                    "fixture command timed out after {} ms",
                    started.elapsed().as_millis()
                );
                break Ok(124);
            }
            Err(error) => break Err(error),
        }
    };
    let cleanup = drain_children()?;
    if let Some(grace) = cleanup.shortest_grace {
        println!("Supervisor shortest TERM grace: {} ms", grace.as_millis());
    }
    println!("Supervisor final-sweep SIGKILLs: {}", cleanup.final_killed);
    println!(
        "Remote fixture cleanup: pass (no child processes remain, reaped {}, SIGTERM exits {}, SIGKILL required for {}, SIGKILL after SIGTERM {})",
        cleanup.reaped, cleanup.terminated, cleanup.killed, cleanup.escalated
    );
    if let Some(path) = receipt {
        fs::write(path, "clean\n")?;
    }
    result.map(ExitCode::from)
}
