// SPDX-License-Identifier: MIT OR Apache-2.0
//! Exercise each engine in a fresh process through mimalloc's startup report,
//! which names every option. It catches an initialiser that ran too late or
//! was dropped by the linker, and an option number that moved in an update.
//! Memory use itself depends on the host's huge-page mode, so it is measured
//! on a desk and not asserted here.
#![cfg(target_os = "linux")]

use std::process::Command;

const ENGINE: &str = env!(concat!("CARGO_BIN_EXE_", env!("CARGO_PKG_NAME")));

fn option(report: &str, name: &str) -> i64 {
    let prefix = format!("option '{name}': ");
    let value = report
        .lines()
        .find_map(|line| line.split_once(prefix.as_str()))
        .unwrap_or_else(|| panic!("no {name} in the report:\n{report}"))
        .1;
    value.split_whitespace().next().unwrap().parse().unwrap()
}

fn report(setting: Option<&str>) -> String {
    let mut cmd = Command::new(ENGINE);
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_uppercase()
            .starts_with("MIMALLOC_")
        {
            cmd.env_remove(name);
        }
    }
    cmd.env("MIMALLOC_VERBOSE", "1");
    if let Some(value) = setting {
        cmd.env("MIMALLOC_ARENA_EAGER_COMMIT", value);
    }
    let output = cmd.args(["-c", "print(1)"]).output().unwrap();
    let report = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{report}");
    report
}

#[test]
fn arenas_commit_on_demand_by_default() {
    let report = report(None);
    assert_eq!(option(&report, "arena_eager_commit"), 0, "{report}");
    // The options either side keep mimalloc's defaults. If this fails after
    // an update, the option number in allocator.rs or those defaults changed.
    assert_eq!(option(&report, "deprecated_eager_commit"), 1, "{report}");
    assert_eq!(option(&report, "purge_decommits"), 1, "{report}");
}

#[test]
fn the_environment_wins() {
    for value in ["1", "2"] {
        let report = report(Some(value));
        assert_eq!(
            option(&report, "arena_eager_commit").to_string(),
            value,
            "{report}"
        );
    }
}
