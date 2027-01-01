// SPDX-License-Identifier: MIT OR Apache-2.0
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    viu::video::play::test_stub::run(&args);
}
