// SPDX-License-Identifier: MIT OR Apache-2.0
//! CI's scoped compositor-fixtures pass supplies all four exact binaries.
use std::{
    fs,
    path::PathBuf,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

#[test]
fn loader_panel_snapshot_read_fence_survives_restart_and_failed_reads() {
    let mix = std::env::var_os("MIX_TEST_MIX_EXE").expect("CI supplies built Mix");
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/panel_snapshot_test.mix");
    let output = Command::new(mix).arg(script).output().unwrap();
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
        let _ = self.child.kill();
        let _ = self.child.wait();
        // private_bus.mix owns the detached broker and verifies its recorded
        // pid/start-time/argv before signalling, including after a timeout.
        let cleanup = Command::new(&self.mix)
            .arg(&self.script)
            .arg("--cleanup")
            .arg(self.root.path())
            .output()
            .expect("private broker cleanup");
        assert!(
            cleanup.status.success(),
            "cleanup: {}",
            String::from_utf8_lossy(&cleanup.stderr)
        );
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
    let child = Command::new(&mix).arg(&script)
        .env("QUOIN_SNAPSHOT_TEST", serde_json::json!({"root":root.path(),"mix":mix,
            "viud":viud,"viu":viu,"noded":noded,"settings":settings,"node":super::process::render_node(),"case":case}).to_string())
        .stdout(file.try_clone().unwrap()).stderr(file).spawn().unwrap();
    let mut harness = Harness {
        child,
        root,
        mix,
        script,
    };
    let until = Instant::now() + Duration::from_secs(150);
    let status = loop {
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
