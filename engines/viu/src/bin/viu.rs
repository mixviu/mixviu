// SPDX-License-Identifier: MIT OR Apache-2.0
fn main() -> eframe::Result {
    let started = std::time::Instant::now();
    viu::app_host::run_from(std::env::args().skip(1).collect(), started)
}
