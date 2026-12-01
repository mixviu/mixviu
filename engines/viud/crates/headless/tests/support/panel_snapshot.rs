// SPDX-License-Identifier: MIT OR Apache-2.0
//! CI's scoped compositor-fixtures pass supplies all four exact binaries.
use std::os::unix::process::CommandExt;
use std::{
    fs,
    path::PathBuf,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

fn kill_group(pid: u32) {
    // Every process is owned by this fixture; Mix also gives managed children
    // separate groups and parent-death SIGKILL, so retain their group ids.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

fn bounded(mut command: Command, seconds: u64) -> std::io::Result<std::process::Output> {
    let logs = tempfile::tempdir()?;
    let stdout = logs.path().join("stdout.log");
    let stderr = logs.path().join("stderr.log");
    command
        .process_group(0)
        .stdout(fs::File::create(&stdout)?)
        .stderr(fs::File::create(&stderr)?);
    let mut child = command.spawn()?;
    let until = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(std::process::Output {
                status,
                stdout: fs::read(&stdout)?,
                stderr: fs::read(&stderr)?,
            });
        }
        if Instant::now() >= until {
            kill_group(child.id());
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "fixture child deadline; logs retained at {}\nstdout:\n{}\nstderr:\n{}",
                    logs.keep().display(),
                    fs::read_to_string(&stdout).unwrap_or_default(),
                    fs::read_to_string(&stderr).unwrap_or_default()
                ),
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn loader_panel_snapshot_read_fence_survives_restart_and_failed_reads() {
    let mix = std::env::var_os("MIX_TEST_MIX_EXE").expect("CI supplies built Mix");
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/panel_snapshot_test.mix");
    let mut command = Command::new(mix);
    command.arg(script);
    let output = bounded(command, 30).expect("bounded fence runner");
    println!(
        "PANEL_FENCE_CHILD_STATUS={}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

struct Harness {
    child: Child,
    root: tempfile::TempDir,
    mix: PathBuf,
    script: PathBuf,
}

impl Drop for Harness {
    fn drop(&mut self) {
        kill_group(self.child.id());
        if let Ok(pid) = fs::read_to_string(self.root.path().join("managed.pid"))
            && let Ok(pid) = pid.trim().parse()
        {
            kill_group(pid);
        }
        if let Ok(bytes) = fs::read(self.root.path().join("children.json"))
            && let Ok(children) = serde_json::from_slice::<serde_json::Value>(&bytes)
        {
            for pid in children
                .as_object()
                .into_iter()
                .flat_map(|map| map.values())
            {
                if let Some(pid) = pid.as_u64() {
                    kill_group(pid as u32);
                }
            }
        }
        let _ = self.child.wait();
        // private_bus.mix owns the detached broker and verifies its recorded
        // pid/start-time/argv before signalling, including after a timeout.
        let mut command = Command::new(&self.mix);
        command
            .arg(&self.script)
            .arg("--cleanup")
            .arg(self.root.path());
        let error = match bounded(command, 10) {
            Ok(output) if output.status.success() => None,
            result => Some(format!("private broker cleanup: {result:?}")),
        };
        if let Some(error) = error {
            eprintln!("{error}");
            if !thread::panicking() {
                panic!("{error}");
            }
        }
    }
}

#[test]
fn real_loader_and_host_restore_panel_snapshots_without_retry() {
    run_case("normal");
}

#[test]
fn host_publishes_panel_changes_independently_of_loader_retries() {
    run_case("publication");
}

#[test]
fn loader_recovers_a_lost_final_notice_with_bounded_retry() {
    run_case("lost-final");
}

#[test]
fn loader_reads_a_new_incarnation_after_native_host_restart() {
    run_case("restart");
}

#[test]
fn forced_timeout_reaps_managed_harness_and_native_descendants() {
    run_case("timeout");
}

#[test]
fn real_launcher_focus_escape_and_click_away() {
    run_case("focus");
}

fn run_case(case: &str) {
    let root = tempfile::tempdir().unwrap();
    let mix = PathBuf::from(std::env::var_os("MIX_TEST_MIX_EXE").expect("CI supplies built Mix"));
    let viud =
        PathBuf::from(std::env::var_os("MIX_TEST_VIUD_EXE").expect("CI supplies native viud"));
    let viu = PathBuf::from(std::env::var_os("MIX_TEST_VIU_EXE").expect("CI supplies built viu"));
    let noded = super::binary("noded");
    for path in [&mix, &viud, &viu, &noded] {
        assert!(path.is_file(), "missing {}", path.display());
    }
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/panel_snapshot_live.mix");
    let settings = root.path().join("settings.json");
    let mut config = model::environment::config::base::default_settings();
    config.log_level = "warn,error".into();
    fs::write(&settings, serde_json::to_vec(&config).unwrap()).unwrap();
    let log = root.path().join("harness.log");
    let file = fs::File::create(&log).unwrap();
    let child = Command::new(&mix).process_group(0).arg(&script)
        .env("QUOIN_SNAPSHOT_TEST", serde_json::json!({"root":root.path(),"mix":mix,
            "viud":viud,"viu":viu,"noded":noded,"settings":settings,"node":super::process::render_node(),"case":case}).to_string())
        .stdout(file.try_clone().unwrap()).stderr(file).spawn().unwrap();
    let mut harness = Harness {
        child,
        root,
        mix,
        script,
    };
    let mut windows = None;
    let until = Instant::now() + Duration::from_secs(150);
    let status = loop {
        if case == "focus"
            && windows.is_none()
            && harness.root.path().join("focus-ready").exists()
            && !harness.root.path().join("focus-checked").exists()
            && !harness.root.path().join("focus-stopping").exists()
        {
            let socket = harness.root.path().join("wayland-panel-snapshot");
            let mut prior = super::pattern::Pattern::named(
                std::os::unix::net::UnixStream::connect(&socket).unwrap(),
                "focus-prior",
                false,
            );
            prior.wait_callback(0);
            prior.allow_resize();
            let mut top = super::pattern::Pattern::named(
                std::os::unix::net::UnixStream::connect(&socket).unwrap(),
                "focus-top",
                false,
            );
            top.wait_callback(0);
            top.allow_resize();
            windows = Some((prior, top));
            fs::write(harness.root.path().join("focus-window-ready"), "ready").unwrap();
        }
        if harness.root.path().join("focus-stopping").exists() {
            windows = None;
            fs::write(harness.root.path().join("focus-stopped"), "ready").unwrap();
        } else if let Some((prior, top)) = &mut windows {
            prior.pump();
            top.pump();
        }
        if harness.root.path().join("focus-done").exists()
            && let Some((mut prior, mut top)) = windows.take()
        {
            super::pump_patterns(&mut [&mut prior, &mut top]);
            for code in [30, 46, 34] {
                assert!(
                    !prior.state.key_codes.contains(&code) && !top.state.key_codes.contains(&code),
                    "launcher key {code} escaped to a window"
                );
            }
            assert_eq!(
                prior
                    .state
                    .key_codes
                    .iter()
                    .filter(|&&key| key == 48)
                    .count(),
                2,
                "typing after Escape"
            );
            for code in [32, 18, 33] {
                assert_eq!(
                    top.state
                        .key_codes
                        .iter()
                        .filter(|&&key| key == code)
                        .count(),
                    2,
                    "typing after click-away {code}"
                );
            }
            assert_eq!(
                top.state.pointer_buttons, 6,
                "three outside clicks delivered once each"
            );
            fs::write(harness.root.path().join("focus-checked"), "ready").unwrap();
        }
        if case == "timeout" && harness.root.path().join("timeout-ready").is_file() {
            let children: serde_json::Value = serde_json::from_slice(
                &fs::read(harness.root.path().join("children.json")).unwrap(),
            )
            .unwrap();
            let managed: u64 = fs::read_to_string(harness.root.path().join("managed.pid"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let mut pids: Vec<_> = children
                .as_object()
                .unwrap()
                .values()
                .map(|pid| pid.as_u64().unwrap())
                .collect();
            pids.extend([managed, u64::from(harness.child.id())]);
            // private_bus.stop owns the broker: it verifies identity and waits
            // for death; the recorded harness groups below exclude that broker.
            let logs: String = fs::read_dir(harness.root.path())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "log"))
                .map(|entry| {
                    format!(
                        "\n{}:\n{}",
                        entry.path().display(),
                        fs::read_to_string(entry.path()).unwrap_or_default()
                    )
                })
                .collect();
            drop(harness);
            let until = Instant::now() + Duration::from_secs(5);
            for pid in pids {
                let path = format!("/proc/{pid}/stat");
                while fs::read_to_string(&path).is_ok_and(|s| {
                    s.rsplit_once(") ")
                        .is_none_or(|(_, state)| !state.starts_with('Z'))
                }) {
                    assert!(
                        Instant::now() < until,
                        "timeout leaked {path}; captured harness and child logs: {logs}"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
            }
            return;
        }
        if let Some(status) = harness.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < until,
            "harness timeout: {}",
            fs::read_to_string(&log).unwrap()
        );
        thread::sleep(Duration::from_millis(25));
    };
    let output = fs::read_to_string(&log).unwrap();
    println!("PANEL_SNAPSHOT_CHILD_STATUS={status}\n{output}");
    assert!(status.success(), "live harness failed: {output}");
    if case == "focus" {
        assert!(harness.root.path().join("focus-checked").exists());
    }
    if case == "normal" {
        assert!(output.contains("NATIVE_LAUNCHER_MAPPED"));
    }
    if case == "restart" {
        assert!(output.contains("NATIVE_RESTART_RECOVERED"));
    }
    if case == "lost-final" {
        assert!(output.contains("LOST_FINAL_RECOVERED"));
    }
    if case == "publication" {
        assert!(output.contains("PANEL_PUBLICATION animation mapped=false"));
    }
    assert!(output.contains("LIVE_RESULT {\"ok\":true}"));
}
