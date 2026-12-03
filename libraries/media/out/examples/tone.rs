// SPDX-License-Identifier: MIT OR Apache-2.0
use media_out::Output;
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    let mut output = Output::open(48000, 2, 48000)?;
    let samples: Vec<f32> = (0..48000)
        .flat_map(|i| {
            let sample = (i as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin() * 0.1;
            [sample, sample]
        })
        .collect();
    assert_eq!(output.write(&samples)?, 48000);
    output.resume()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while output.clock().position_frames < 48000 {
        anyhow::ensure!(Instant::now() < deadline, "playback clock stalled");
        std::thread::sleep(Duration::from_millis(10));
    }
    output.close()
}
