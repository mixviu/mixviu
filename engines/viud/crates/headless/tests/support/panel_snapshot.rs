// SPDX-License-Identifier: MIT OR Apache-2.0
//! CI's scoped compositor-fixtures pass supplies all four exact binaries.
use std::os::unix::fs::PermissionsExt;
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

struct BoundedChild {
    child: Child,
    active: bool,
}
impl BoundedChild {
    fn stop(&mut self) {
        if self.active {
            kill_group(self.child.id());
            let _ = self.child.wait();
            self.active = false;
        }
    }
}
impl Drop for BoundedChild {
    fn drop(&mut self) {
        self.stop();
    }
}

fn live_process(pid: u64) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
        s.rsplit_once(") ")
            .is_some_and(|(_, state)| !state.starts_with('Z'))
    })
}

fn bounded(mut command: Command, seconds: u64) -> std::io::Result<std::process::Output> {
    let logs = tempfile::tempdir()?;
    let stdout = logs.path().join("stdout.log");
    let stderr = logs.path().join("stderr.log");
    command
        .process_group(0)
        .stdout(fs::File::create(&stdout)?)
        .stderr(fs::File::create(&stderr)?);
    let mut child = BoundedChild {
        child: command.spawn()?,
        active: true,
    };
    let until = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(status) = child.child.try_wait()? {
            // try_wait reaped the child: disarm before fallible reads, because
            // its pid can now be reused by an unrelated process group.
            child.active = false;
            let output = std::process::Output {
                status,
                stdout: fs::read(&stdout)?,
                stderr: fs::read(&stderr)?,
            };
            return Ok(output);
        }
        if Instant::now() >= until {
            child.stop();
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
    let mix = test_binaries::binary("mix", env!("CARGO_MANIFEST_DIR")).into_os_string();
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/panel_snapshot_test.mix");
    let mut command = Command::new(mix);
    command.arg(script);
    let root = tempfile::tempdir().unwrap();
    for (key, name) in [
        ("HOME", "home"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_RUNTIME_DIR", "run"),
    ] {
        let path = root.path().join(name);
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        command.env(key, path);
    }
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
fn furniture_events_carry_output_context() {
    run_case("output-context");
}

#[test]
fn agent_corner_pins_and_docks_the_native_panel_with_seat_attribution() {
    run_case("agent-seat");
}

#[test]
fn real_loader_and_host_restore_panel_snapshots_without_retry() {
    run_case("normal");
}

#[test]
fn page_order_persists_and_fences_managed_records() {
    run_case("order");
}

#[test]
fn panel_modes_persist_through_settings_and_host_restart() {
    run_case("mode");
}

#[test]
fn panel_mode_echo_coalesces_and_recovers() {
    run_case("mode-echo");
}

#[test]
fn panel_mode_uses_record_id_and_surfaces_retired_top_owner() {
    run_case("mode-owner");
}

#[test]
fn side_percent_follows_output_width_without_settings_writes() {
    run_case("side-percent");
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
fn popup_end_releases_pinned_baseline_and_refuses_stale_snapshot() {
    run_case("popup-end");
}

#[test]
fn settings_tile_pointer_click_changes_native_settings() {
    run_case("settings-click");
}

fn run_case(case: &str) {
    let root = tempfile::tempdir().unwrap();
    {
        // Seed and release the private profile before starting any daemon.
        let binding = settings::Binding {
            instance: if case == "order" {
                "page-order"
            } else {
                "side-percent"
            }
            .into(),
            profile: "default".into(),
        };
        let _seed = settingsd::store::Store::create(
            &root.path().join("profile"),
            binding,
            if case == "order" {
                settings::registry::Values::from([(
                    "shell.panels.top.enabled".into(),
                    serde_json::json!(true),
                )])
            } else if case == "mode-owner" {
                settings::registry::Values::from([
                    ("shell.panels.top.enabled".into(), serde_json::json!(true)),
                    ("shell.panels.top.edge".into(), serde_json::json!("left")),
                    ("shell.panels.left.enabled".into(), serde_json::json!(true)),
                    ("shell.panels.left.edge".into(), serde_json::json!("right")),
                    (
                        "shell.panels.bottom.enabled".into(),
                        serde_json::json!(false),
                    ),
                ])
            } else if matches!(case, "normal" | "publication") {
                settings::registry::Values::from([
                    ("shell.panels.left.enabled".into(), serde_json::json!(true)),
                    ("shell.panels.right.enabled".into(), serde_json::json!(true)),
                    ("shell.panels.left.autohide".into(), serde_json::json!(true)),
                    (
                        "shell.panels.right.autohide".into(),
                        serde_json::json!(true),
                    ),
                ])
            } else if matches!(case, "agent-seat" | "output-context") {
                // Shell layers are public even when the host executable's app
                // windows are explicitly denied agent-seat sharing.
                settings::registry::Values::from([(
                    "agent_seat.deny".into(),
                    serde_json::json!(["viu"]),
                )])
            } else {
                Default::default()
            },
        )
        .unwrap();
    }
    // Use the freshly built multi-call service host, never a stale standalone.
    let settingsd = root.path().join("settingsd");
    std::os::unix::fs::symlink(super::binary("mixd"), &settingsd).unwrap();
    let mix =
        PathBuf::from(test_binaries::binary("mix", env!("CARGO_MANIFEST_DIR")).into_os_string());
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
            "viud":viud,"viu":viu,"noded":noded,"settingsd":settingsd,"settings":settings,"node":super::process::render_node(),"case":case}).to_string())
        .stdout(file.try_clone().unwrap()).stderr(file).spawn().unwrap();
    let stop_window = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let window_thread = (case == "output-context").then(|| {
        let root = root.path().to_owned();
        let stop = stop_window.clone();
        thread::spawn(move || {
            let socket = root.join("wayland-panel-snapshot");
            let until = Instant::now() + Duration::from_secs(30);
            while !socket.exists() {
                assert!(Instant::now() < until, "context compositor socket deadline");
                thread::sleep(Duration::from_millis(20));
            }
            let mut window = super::Pattern::named(
                std::os::unix::net::UnixStream::connect(socket).unwrap(),
                "output-context-window",
                false,
            );
            while !stop.load(std::sync::atomic::Ordering::Relaxed)
                && !root.join("context-window-stop").exists()
                && Instant::now() < until + Duration::from_secs(90)
            {
                window.pump();
                thread::sleep(Duration::from_millis(10));
            }
        })
    });
    let mut harness = Harness {
        child,
        root,
        mix,
        script,
    };
    let mut native = None;
    let mut windows = None;
    let until = Instant::now() + Duration::from_secs(150);
    let status = loop {
        if case == "popup-end"
            && native.is_none()
            && harness.root.path().join("native-needed").exists()
        {
            let bus: serde_json::Value =
                serde_json::from_slice(&fs::read(harness.root.path().join("bus.json")).unwrap())
                    .unwrap();
            let url = format!("unix://{}/run/noded/bus.sock", bus["dir"].as_str().unwrap());
            let process = super::process::spawn_transitions("popup-end", &url);
            let control = process.control.as_ref().unwrap();
            control.send(b"A").unwrap();
            let mut ack = [0];
            control.recv(&mut ack).unwrap();
            assert_eq!(ack, *b"A");
            let socket = process.root.join("wayland-headless-test");
            let mut prior = super::pattern::Pattern::named(
                std::os::unix::net::UnixStream::connect(&socket).unwrap(),
                "popup-prior",
                false,
            );
            prior.wait_callback(0);
            prior.allow_resize();
            let mut top = super::pattern::Pattern::named(
                std::os::unix::net::UnixStream::connect(&socket).unwrap(),
                "popup-top",
                false,
            );
            top.wait_callback(0);
            top.allow_resize();
            fs::write(
                harness.root.path().join("native.json"),
                serde_json::to_vec(&serde_json::json!({"runtime":process.root})).unwrap(),
            )
            .unwrap();
            windows = Some((prior, top));
            native = Some(process);
        }
        if let Some((prior, top)) = &mut windows {
            prior.pump();
            top.pump();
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
            assert!(
                harness.child.try_wait().unwrap().is_none() && live_process(managed),
                "timeout requires a live managed harness"
            );
            for name in ["compositor", "host", "loader"] {
                let pid = children[name]
                    .as_u64()
                    .expect("timeout requires named native children");
                assert!(live_process(pid), "timeout requires live {name}");
            }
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
    stop_window.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(window) = window_thread {
        let joined = window.join();
        if let Err(error) = &joined {
            eprintln!("owned context window thread failed: {error:?}");
        }
        if status.success() {
            joined.expect("owned context window thread");
        }
    }
    let output = fs::read_to_string(&log).unwrap();
    println!("PANEL_SNAPSHOT_CHILD_STATUS={status}\n{output}");
    assert!(status.success(), "live harness failed: {output}");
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

use super::test_binaries;
