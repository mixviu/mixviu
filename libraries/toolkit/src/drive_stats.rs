// SPDX-License-Identifier: MIT OR Apache-2.0
//! Host-written bounded frame samples. Reading never requests a repaint.
use serde_json::{Value, json};
use std::{collections::VecDeque, time::Instant};

// Shared storage contract with vendor/egui-wgpu/src/baseline.rs.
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

#[derive(Clone, Copy)]
struct Launch {
    start: Instant,
    milestones: [f64; 4],
}

pub(crate) fn record_launch(ctx: &egui::Context, start: Instant, milestones: [f64; 4]) {
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("ui.stats.launch"),
            Launch { start, milestones },
        );
    });
}

pub(crate) fn read(ctx: &egui::Context, viewport: egui::ViewportId) -> Value {
    let (samples, launch) = ctx.data(|d| {
        (
            d.get_temp::<Samples>(egui::Id::unique(("ui.stats.v3", viewport))),
            if viewport == egui::ViewportId::ROOT {
                d.get_temp::<Launch>(egui::Id::unique("ui.stats.launch"))
            } else {
                None
            },
        )
    });
    let mut stats = frame_stats(samples.as_ref());
    if let Some(Launch { start, milestones }) = launch {
        let [bundle_read, policy_ready, graphics_ready, host_created] = milestones;
        let frames = samples
            .iter()
            .flat_map(|samples| samples.9.iter().flatten())
            .map(|(cpu_ms, at)| {
                json!({"elapsed_ms":at.duration_since(start).as_secs_f64()*1000.0,"cpu_ms":cpu_ms})
            })
            .collect::<Vec<_>>();
        stats["launch"] = json!({
            "bundle_read_ms":bundle_read,"policy_ready_ms":policy_ready,
            "graphics_ready_ms":graphics_ready,"host_created_ms":host_created,"frames":frames
        });
    }
    stats
}

fn frame_stats(samples: Option<&Samples>) -> Value {
    let Some((frames, samples, last, size, scale, backend, adapter, total_ms, max_ms, _)) = samples
    else {
        return json!({"available": false});
    };
    if samples.is_empty() {
        return json!({"available": false});
    }
    let mut times: Vec<_> = samples.iter().copied().collect();
    times.sort_by(f64::total_cmp);
    let percentile = |p: f64| times[((times.len() as f64 * p).ceil() as usize).saturating_sub(1)];
    let mid = times.len() / 2;
    let median = if times.len().is_multiple_of(2) {
        (times[mid - 1] + times[mid]) / 2.0
    } else {
        times[mid]
    };
    json!({"available":true,"frames_drawn":frames,"sample_count":times.len(),
        "cpu_frame_total_ms":total_ms,"cpu_frame_max_ms":max_ms,
        "cpu_frame_ms":{"median":median,"p95":percentile(0.95),"max":times.last()},
        "last_frame_ms":last.elapsed().as_secs_f64()*1000.0,"surface_pixels":size,
        "scale":scale,"backend":backend,"adapter":adapter})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_ring_is_unavailable() {
        let ctx = egui::Context::default();
        let sample: Samples = (
            0,
            VecDeque::new(),
            Instant::now(),
            [640, 480],
            1.0,
            "Vulkan".into(),
            "fixture".into(),
            0.0,
            0.0,
            [None; 3],
        );
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique(("ui.stats.v3", egui::ViewportId::ROOT)),
                sample,
            )
        });
        assert_eq!(
            read(&ctx, egui::ViewportId::ROOT),
            json!({"available":false})
        );
    }
    #[cfg(feature = "layer")]
    #[test]
    fn completed_frames_advance_a_bounded_viewport_ring() {
        let ctx = egui::Context::default();
        let viewport = egui::ViewportId::ROOT;
        // Storage ABI guard: use the real writer, then decode every field
        // through the reader's independent tuple definition. Toolkit cannot
        // import the renderer's type in builds without its optional GPU dep.
        let mut adapter = wgpu::AdapterInfo::new(wgpu::DeviceType::Cpu, wgpu::Backend::Vulkan);
        adapter.name = "fixture GPU".into();
        record_launch(&ctx, Instant::now(), [0.0; 4]);
        egui_wgpu::baseline::record(&ctx, viewport, 1.0, [640, 480], 2.0, &adapter);
        for i in 0..300 {
            egui_wgpu::baseline::record(
                &ctx,
                viewport,
                f64::from(i) / 1000.0,
                [640, 480],
                2.0,
                &adapter,
            );
        }
        let stored = ctx
            .data(|d| d.get_temp::<Samples>(egui::Id::unique(("ui.stats.v3", viewport))))
            .unwrap();
        assert_eq!(
            (stored.1.len(), stored.9.iter().flatten().count()),
            (256, 3)
        );
        let stats = read(&ctx, viewport);
        assert_eq!(stats["frames_drawn"], 301);
        assert_eq!(stats["sample_count"], 256);
        assert_eq!(stats["cpu_frame_total_ms"], 45850.0);
        assert_eq!(stats["cpu_frame_max_ms"], 1000.0);
        assert_eq!(stats["cpu_frame_ms"]["max"], 299.0);
        assert_eq!(stats["cpu_frame_ms"]["median"], 171.5);
        let frames = stats["launch"]["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0]["cpu_ms"], 1000.0);
        assert_eq!(frames[1]["cpu_ms"], 0.0);
        assert_eq!(frames[2]["cpu_ms"], 1.0);
        assert_eq!(stats["backend"], "Vulkan");
        assert_eq!(stats["adapter"], "fixture GPU");
        assert_eq!(stats["surface_pixels"], json!([640, 480]));
        assert_eq!(stats["scale"], 2.0);
        assert!(stats["last_frame_ms"].as_f64().unwrap() >= 0.0);
        assert_eq!(
            read(&ctx, egui::ViewportId::from_hash_of("other"))["available"],
            false
        );
    }
    #[test]
    fn passive_reads_preserve_counts_and_never_wake() {
        let ctx = egui::Context::default();
        let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = wakes.clone();
        ctx.set_request_repaint_callback(move |_| {
            observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let viewport = egui::ViewportId::ROOT;
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique(("ui.stats.v3", viewport)),
                (
                    3_u64,
                    VecDeque::from([1.0_f64, 2.0, 9.0]),
                    Instant::now(),
                    [640_u32, 480],
                    1.0_f32,
                    "Vulkan".to_owned(),
                    "fixture".to_owned(),
                    12.0_f64,
                    9.0_f64,
                    [None::<(f64, Instant)>; 3],
                ),
            )
        });
        let before = wakes.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(read(&ctx, viewport)["frames_drawn"], 3);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let stats = read(&ctx, viewport);
        assert_eq!(stats["frames_drawn"], 3);
        assert_eq!(stats["cpu_frame_ms"]["p95"], 9.0);
        assert!(stats["last_frame_ms"].as_f64().unwrap() >= 20.0);
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), before);
    }
}
