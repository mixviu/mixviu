// SPDX-License-Identifier: MIT OR Apache-2.0
//! Exercise each engine in a fresh process, including mimalloc's startup report.
#![cfg(target_os = "linux")]

use std::process::Command;

const ENGINE: &str = env!(concat!("CARGO_BIN_EXE_", env!("CARGO_PKG_NAME")));
const OPTION: &str = "MIMALLOC_ARENA_EAGER_COMMIT";
const SCRIPT: &str = r#"for $name in ["models", "popup-menu", "runtime", "taskbar", "data", "plain", "network"]
  $module = require("./" .. $name .. ".mix")
end
print(read_file("/proc/self/status"))"#;

fn script(setting: Option<&str>, expected: &str) -> usize {
    let mut cmd = Command::new(ENGINE);
    cmd.env_clear().env("MIMALLOC_VERBOSE", "1");
    if let Some(value) = setting {
        cmd.env(OPTION, value);
    }
    let output = cmd
        .current_dir(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../share/scenes/lib"
        ))
        .args(["-c", SCRIPT])
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{report}");
    assert!(
        report.contains(&format!("option 'arena_eager_commit': {expected} ")),
        "{report}"
    );
    let status = String::from_utf8(output.stdout).unwrap();
    status
        .lines()
        .find_map(|line| line.strip_prefix("RssAnon:"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn idle_scene_script_commits_on_demand() {
    let kib = script(None, "0");
    // Allow twice the typical anonymous footprint after loading the scene modules.
    assert!(kib < 16 * 1024, "idle script uses {kib} KiB anonymous RSS");
}

#[test]
fn explicit_eager_commit_wins() {
    script(Some("1"), "1");
}
