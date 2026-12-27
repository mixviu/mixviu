// SPDX-License-Identifier: MIT OR Apache-2.0
//! Passive frame observations shared with toolkit's ui.stats reader.
use std::{collections::VecDeque, time::Instant};
type Samples = (
    u64,
    VecDeque<f64>,
    Instant,
    [u32; 2],
    f32,
    String,
    String,
    f64,
    f64,
    [Option<(f64, Instant)>; 3],
);

/// Record completed host frame work, without scheduling any work.
pub fn record(
    ctx: &egui::Context,
    viewport: egui::ViewportId,
    seconds: f64,
    size: [u32; 2],
    scale: f32,
    adapter: &wgpu::AdapterInfo,
) {
    let key = egui::Id::unique(("ui.stats.v3", viewport));
    ctx.data_mut(|d| {
        let now = Instant::now();
        let (frames, times, last, dimensions, pixel_scale, _, _, total_ms, max_ms, launch) =
            d.get_temp_mut_or_insert_with::<Samples>(key, || {
                (
                    0,
                    VecDeque::with_capacity(256),
                    now,
                    size,
                    scale,
                    format!("{:?}", adapter.backend),
                    adapter.name.clone(),
                    0.0,
                    0.0,
                    [None; 3],
                )
            });
        let ms = seconds * 1000.0;
        *last = now;
        if *frames < 3 {
            launch[*frames as usize] = Some((ms, *last));
        }
        *frames += 1;
        *total_ms += ms;
        *max_ms = max_ms.max(ms);
        if times.len() == 256 {
            times.pop_front();
        }
        times.push_back(ms);
        *dimensions = size;
        *pixel_scale = scale;
    });
}
