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

#[test]
fn startup_theme_is_installed_once_with_or_without_the_creator() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
    for (creator, changed) in [(false, false), (true, false), (true, true)] {
        let mut bundle = Bundle::load(&root, &[]).unwrap();
        bundle.manifest.bus = false;
        assert!(bundle.manifest.frame.is_some());
        // Keep model appearance out of the test so the fallback is the only
        // source of a theme in the host without a creator.
        bundle.program.source = "nil".into();
        let ctx = egui::Context::default();
        let mut host = create_with_theme(
            bundle,
            Arc::new(|| {}),
            #[cfg(feature = "test-support")]
            false,
            Some(toolkit::Theme::embedded()),
            None,
        );
        host.session = None;
        if creator {
            crate::appearance::install_theme(&ctx, &host.file_theme).unwrap();
        }
        let before = crate::appearance::roles(&ctx);
        if changed {
            let theme = host
                .file_theme
                .with_choice(&toolkit::theme::Choice {
                    mode: Some(design::Mode::Light),
                    ..Default::default()
                })
                .unwrap();
            assert_ne!(theme, host.file_theme);
            host.accept_file_theme(theme);
        }
        host.pump(&ctx);
        assert!(crate::appearance::theme_installed(&ctx, &host.file_theme));
        let first = crate::appearance::roles(&ctx);
        assert_eq!(Arc::ptr_eq(&before, &first), creator && !changed);
        host.pump(&ctx);
        assert!(Arc::ptr_eq(&first, &crate::appearance::roles(&ctx)));
    }
}
