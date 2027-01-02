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

// Choose which side of the shell's read gets the queued interrupt. The
// marker gates only the test's procfs answer. Mix and the PTY are real.
fn interrupt_complete_line(before_read: bool) {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    let mut terminal = Terminal::empty(120, 24, 100);
    terminal.default_shell = true;
    terminal.hold_launch();
    let command = r#"write_file("started","1"); sleep(0.5); write_file("finished","1")"#;
    let marker = if before_read {
        std::fs::write(
            dir.join(".mixrc"),
            "write_file(\"rc\",\"1\")\nwhile not exists(\"go\")\nsleep(0.01)\nend\n",
        )
        .unwrap();
        terminal.paste(&format!("{command}\n")).unwrap();
        dir.join("rc")
    } else {
        for c in command.chars() {
            terminal.key(Key::Char(c), Instant::now()).unwrap();
        }
        terminal.key(Key::Enter, Instant::now()).unwrap();
        dir.join("started")
    };
    terminal.key(Key::Control('c'), Instant::now()).unwrap();
    terminal.listener.writes.lock().unwrap().test_status = Some(Box::new(move || {
        status(if marker.exists() { u64::MAX } else { 0 }, 0)
    }));
    let mix = crate::test_binaries::binary("mix", env!("CARGO_MANIFEST_DIR"));
    let cwd = dir.to_string_lossy().into_owned();
    terminal
        .launch_with(
            crate::terminal::config::Settings {
                config: Default::default(),
                term: "xterm-256color".into(),
            },
            None,
            1,
            LaunchSettings {
                program: mix.to_str().unwrap(),
                home: None,
                cwd: Some(cwd.clone()),
                environment: vec![("HOME".into(), cwd)],
            },
        )
        .unwrap();
    until(|| terminal.listener.writes.lock().unwrap().pending.is_empty());
    std::fs::write(dir.join("go"), "").unwrap();
    terminal.paste("print(\"NEXT_\" .. \"OK\")\n").unwrap();
    until(|| terminal.snapshot().contains("NEXT_OK"));
    let screen = terminal.snapshot();
    terminal.shutdown();
    eprintln!("before_read={before_read} {screen}");
    assert!(!dir.join("finished").exists(), "cancelled command finished");
    assert_eq!(dir.join("started").exists(), !before_read);
}

#[test]
fn completed_paste_interrupted_before_read() {
    interrupt_complete_line(true);
}

#[test]
fn completed_typing_interrupted_during_execution() {
    interrupt_complete_line(false);
}

#[test]
fn blocked_signal_cannot_stall_input_for_the_probe_budget() {
    let mut terminal = launch(|writes| {
        writes.test_status = Some(Box::new(|| format!("{}SigBlk:\t0000000000000002\n", status(0, 0))));
    });
    wait_for_cat(terminal.pid);
    let start = Instant::now();
    terminal.key(Key::Interrupt, Instant::now()).unwrap();
    until(|| terminal.stats.lock().unwrap().input_written == 1);
    let delay = start.elapsed();
    terminal.shutdown();
    assert!(delay < Duration::from_secs(2), "blocked for {delay:?}");
}

#[test]
fn sample_mix_startup_masks() {
    for attempt in 0..20 {
        let mut terminal = Terminal::empty(80, 24, 100);
        terminal.launch_in(
            crate::terminal::config::Settings { config: Default::default(), term: "xterm-256color".into() },
            None, 1, Some("/".into())
        ).unwrap();
        let path = format!("/proc/{}/status", terminal.pid);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut blocked = false;
        while Instant::now() < deadline {
            let s = std::fs::read_to_string(&path).unwrap();
            let mask = |name: &str| {
                let value = s.lines().find_map(|l| l.strip_prefix(name)).unwrap();
                u64::from_str_radix(value.trim(), 16).unwrap()
            };
            if mask("SigCgt:") & 2 != 0 {
                eprintln!("caught on attempt {attempt}: {:016x}", mask("SigCgt:"));
                break;
            }
            if mask("SigBlk:") & 2 != 0 && mask("SigIgn:") & 2 == 0 {
                eprintln!("transient block on attempt {attempt}: {:?}", s.lines().filter(|line| line.starts_with("Sig") || line.starts_with("Name") || line.starts_with("Threads")).collect::<Vec<_>>());
                blocked = true;
            }
        }
        terminal.shutdown();
        if blocked { break; }
    }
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
