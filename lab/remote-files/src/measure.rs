// SPDX-License-Identifier: MIT OR Apache-2.0
//! 2ms sampled aggregate RSS of client and descendants, excludes fixture.
use std::{
    fs,
    process::Command,
    time::{Duration, Instant},
};
fn rss(pid: u32) -> u64 {
    let own = fs::read_to_string(format!("/proc/{pid}/status"))
        .unwrap_or_default()
        .lines()
        .find(|s| s.starts_with("VmRSS:"))
        .and_then(|s| s.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let kids = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap_or_default();
    own + kids
        .split_whitespace()
        .filter_map(|s| s.parse().ok())
        .map(rss)
        .sum::<u64>()
}
fn main() {
    let mut a: Vec<_> = std::env::args().skip(1).collect();
    let quiet = a[0] == "--quiet";
    if quiet {
        a.remove(0);
    }
    let t = Instant::now();
    let mut command = Command::new(&a[0]);
    command.args(&a[1..]);
    if quiet {
        command.stdout(std::process::Stdio::null());
    }
    let mut c = command.spawn().unwrap();
    let mut peak = 0;
    loop {
        peak = peak.max(rss(c.id()));
        if let Some(status) = c.try_wait().unwrap() {
            println!(
                "measure wall_s={} peak_tree_rss_kib={peak} rc={}",
                t.elapsed().as_secs_f64(),
                status.code().unwrap_or(-1)
            );
            std::process::exit(status.code().unwrap_or(1))
        }
        std::thread::sleep(Duration::from_millis(2))
    }
}
