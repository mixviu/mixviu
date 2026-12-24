// SPDX-License-Identifier: MIT OR Apache-2.0
//! Passive frame observations shared with toolkit's ui.stats reader.
use std::{collections::VecDeque, time::Instant};
type Samples = (
    u64,
    VecDeque<(f64, Instant)>,
    [u32; 2],
    f32,
    String,
    String,
    f64,
    f64,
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
    let key = egui::Id::unique(("ui.stats.v2", viewport));
    ctx.data_mut(|d| {
        let s = d.get_temp_mut_or_insert_with::<Samples>(key, || {
            (
                0,
                VecDeque::with_capacity(3 + 256),
                size,
                scale,
                format!("{:?}", adapter.backend),
                adapter.name.clone(),
                0.0,
                0.0,
            )
        });
        s.0 += 1;
        let ms = seconds * 1000.0;
        s.6 += ms;
        s.7 = s.7.max(ms);
        // Keep the first three in the same buffer as the rolling window.
        if s.1.len() == 3 + 256 {
            let _ = s.1.remove(3);
        }
        s.1.push_back((ms, Instant::now()));
        s.2 = size;
        s.3 = scale;
    });
}
