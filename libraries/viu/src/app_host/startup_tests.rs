// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[test]
fn hosted_app_reports_launch_in_ui_stats() {
    let start = Instant::now();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
    let mut bundle_read = 0.0;
    let mut bundle = crate::launch::load_with_bundle_read(&root, &[], || {
        bundle_read = elapsed_ms(start);
    })
    .unwrap();
    let policy_ready = elapsed_ms(start);
    bundle.manifest.bus = false;
    let ctx = egui::Context::default();
    let graphics_ready = elapsed_ms(start);
    crate::appearance::install(&ctx);
    toolkit::drive::install(&ctx, bundle.manifest.app());
    let mut host = create_with_theme(
        bundle,
        Arc::new(|| {}),
        #[cfg(feature = "test-support")]
        false,
        Some(toolkit::Theme::embedded()),
        None,
    );
    register_window_stats(
        &host,
        &ctx,
        start,
        [bundle_read, policy_ready, graphics_ready],
    );

    let stats = || {
        toolkit::drive::request(&ctx, 1, "ui.stats", &json!({}))
            .unwrap()
            .body
    };
    assert_eq!(stats()["launch"]["frames"], json!([]));
    let adapter = wgpu::AdapterInfo::new(wgpu::DeviceType::Cpu, wgpu::Backend::Vulkan);
    for frame in 1..=4 {
        let frame_start = Instant::now();
        let output = ctx.run_ui(Default::default(), |ui| {
            host.pump(ui.ctx());
            host.frame(ui);
        });
        output.drop_without_applying_deltas();
        egui_wgpu::baseline::record(
            &ctx,
            egui::ViewportId::ROOT,
            frame_start.elapsed().as_secs_f64(),
            [640, 480],
            1.0,
            &adapter,
        );
        assert_eq!(
            stats()["launch"]["frames"].as_array().unwrap().len(),
            frame.min(3)
        );
    }
    let launch = stats()["launch"].clone();
    let mut completed = 0.0;
    for key in [
        "bundle_read_ms",
        "policy_ready_ms",
        "graphics_ready_ms",
        "host_created_ms",
    ] {
        let milestone = launch[key].as_f64().unwrap();
        assert!(milestone >= completed, "{launch}");
        completed = milestone;
    }
    for frame in launch["frames"].as_array().unwrap() {
        let elapsed = frame["elapsed_ms"].as_f64().unwrap();
        assert!(elapsed >= completed, "{launch}");
        assert!(frame["cpu_ms"].as_f64().unwrap() >= 0.0, "{launch}");
        completed = elapsed;
    }
    println!("launch={launch}");
}
