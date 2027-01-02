// SPDX-License-Identifier: MIT OR Apache-2.0
//! Exercise the real launch queue and PTY writer. Script the child's signal
//! dispositions only where an actual exec/handler race would make a test flaky.
use super::*;
use std::sync::atomic::AtomicUsize;

pub(super) fn cat() -> std::path::PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("cat"))
        .find(|path| path.is_file())
        .expect("cat on PATH")
}

fn launch(configure: impl FnOnce(&mut Writes)) -> Terminal {
    let mut terminal = Terminal::empty(80, 24, 100);
    // Deliberately give a non-catching program the default shell's slot.
    terminal.default_shell = true;
    terminal.hold_launch();
    configure(&mut terminal.listener.writes.lock().unwrap());
    terminal
        .launch_with(
            crate::terminal::config::Settings {
                config: Default::default(),
                term: "xterm-256color".into(),
            },
            None,
            1,
            LaunchSettings {
                program: cat().to_str().unwrap(),
                home: None,
                cwd: Some("/".into()),
                environment: Vec::new(),
            },
        )
        .unwrap();
    terminal
}

pub(super) fn until(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "PTY condition not reached");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn pre_spawn_interrupt_cancels_the_unfinished_line() {
    let mut terminal = Terminal::empty(80, 24, 100);
    terminal.hold_launch();
    let type_line = |line: &str| {
        for c in line.chars() {
            terminal.key(Key::Char(c), Instant::now()).unwrap();
        }
    };
    type_line(r#"print("DO_" .. "KEEP")"#);
    terminal.key(Key::Enter, Instant::now()).unwrap();
    type_line(r#"print("DO_" .. "CANCEL")"#);
    terminal.key(Key::Control('c'), Instant::now()).unwrap();
    terminal.key(Key::Enter, Instant::now()).unwrap();
    type_line(r#"print("DO_" .. "NEXT")"#);
    terminal.key(Key::Enter, Instant::now()).unwrap();
    terminal
        .launch_in(
            crate::terminal::config::Settings {
                config: Default::default(),
                term: "xterm-256color".into(),
            },
            None,
            1,
            Some("/".into()),
        )
        .unwrap();
    until(|| terminal.snapshot().contains("DO_NEXT"));
    let screen = terminal.snapshot();
    terminal.shutdown();
    assert!(screen.contains("DO_KEEP"), "{screen}");
    assert!(!screen.contains("DO_CANCEL"), "{screen}");
}

pub(super) fn wait_for_cat(pid: i32) {
    until(|| {
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm"));
        name.is_ok_and(|name| name.trim() == "cat")
    });
}

#[test]
fn non_mix_in_shell_slot_remains_interruptible() {
    let mut terminal = launch(|_| {});
    wait_for_cat(terminal.pid);
    terminal.key(Key::Interrupt, Instant::now()).unwrap();
    until(|| terminal.listener.quit.load(Ordering::Acquire));
    terminal.shutdown();
}

fn status(caught: u64, ignored: u64) -> String {
    format!("Name:\tmix\nSigIgn:\t{ignored:016x}\nSigCgt:\t{caught:016x}\n")
}

#[test]
fn interrupt_between_spawn_and_queue_flush_reaches_ready_child() {
    let mut terminal = launch(|writes| {
        writes.test_status = Some(Box::new(|| status(u64::MAX, 0)));
        writes.after_spawn = Some(|listener| {
            listener.key(Key::Interrupt, Instant::now()).unwrap();
        });
    });
    until(|| terminal.listener.quit.load(Ordering::Acquire));
    assert_eq!(terminal.stats.lock().unwrap().input_written, 1);
    terminal.shutdown();
}

#[test]
fn exit_retires_unprobed_shell() {
    let mut terminal = launch(|_| {});
    terminal.key(Key::Eof, Instant::now()).unwrap();
    until(|| terminal.listener.quit.load(Ordering::Acquire));
    let writes = terminal.listener.writes.lock().unwrap();
    let retired = writes.starting_shell.is_none();
    drop(writes);
    assert!(retired);
    terminal.shutdown();
}

#[test]
fn ignored_interrupt_is_handled() {
    let mut terminal = launch(|writes| {
        writes.test_status = Some(Box::new(|| status(0, 1 << (libc::SIGINT - 1))));
    });
    terminal.key(Key::Interrupt, Instant::now()).unwrap();
    until(|| terminal.stats.lock().unwrap().input_written == 1);
    terminal.shutdown();
}

#[test]
fn replacement_named_mix_cannot_hold_the_fifo_forever() {
    let mut terminal = launch(|writes| {
        writes.test_status = Some(Box::new(|| status(0, 0)));
    });
    wait_for_cat(terminal.pid);
    {
        let mut writes = terminal.listener.writes.lock().unwrap();
        writes.starting_shell.as_mut().unwrap().probes_left = 1;
    }
    terminal.key(Key::Interrupt, Instant::now()).unwrap();
    until(|| terminal.listener.quit.load(Ordering::Acquire));
    terminal.shutdown();
}

// On the first probe the signal is unsafe. On the next it is handled.
// The transition depends only on probe count, with no keyboard retry.
fn check_hold(key: Key, signal: i32) {
    let probes = Arc::new(AtomicUsize::new(0));
    let count = probes.clone();
    let mut terminal = launch(|writes| {
        writes.test_status = Some(Box::new(move || {
            let missing: u64 = if count.fetch_add(1, Ordering::SeqCst) == 0 {
                1 << (signal - 1)
            } else {
                0
            };
            status(!missing, 0)
        }));
    });
    terminal.key(key, Instant::now()).unwrap();
    until(|| terminal.stats.lock().unwrap().input_written == 1);
    assert_eq!(probes.load(Ordering::SeqCst), 2);
    terminal.shutdown();
}

#[test]
fn post_spawn_interrupt_waits_then_is_written_once() {
    check_hold(Key::Interrupt, libc::SIGINT);
}

#[test]
fn quit_waits_for_its_own_handler() {
    check_hold(Key::Control('\\'), libc::SIGQUIT);
}

#[test]
fn suspend_waits_for_its_own_handler() {
    check_hold(Key::Control('z'), libc::SIGTSTP);
}
