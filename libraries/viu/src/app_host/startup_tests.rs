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
    let before = stats();
    assert_eq!(before["available"], false);
    assert_eq!(before["launch"]["frames"], json!([]));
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
    for (creator, changed) in [(false, false), (true, false), (true, true)] {
        let ctx = egui::Context::default();
        let mut host = startup_host();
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

#[test]
fn first_pump_retries_incomplete_creator_fonts_without_reinstalling_theme() {
    use toolkit::fonts::{self, optional};

    let source = optional::directory();
    let dir = tempfile::tempdir().unwrap();
    let (last, rest) = optional::FILES.split_last().unwrap();
    for file in rest {
        std::fs::copy(source.join(file), dir.path().join(file)).unwrap();
    }
    let ctx = egui::Context::default();
    fonts::set_optional_directory(&ctx, dir.path().to_owned());
    let mut host = startup_host();
    crate::appearance::install_theme(&ctx, &host.file_theme).unwrap();
    let roles = crate::appearance::roles(&ctx);
    let assert_optional_faces = |expected| {
        ctx.run_ui(Default::default(), |ui| {
            ui.ctx().fonts(|fonts| {
                let definitions = fonts.definitions();
                for &file in optional::FILES {
                    assert_eq!(definitions.font_data.contains_key(file), expected, "{file}");
                }
            });
        })
        .drop_without_applying_deltas();
    };
    assert_optional_faces(false);

    std::fs::copy(source.join(last), dir.path().join(last)).unwrap();
    host.pump(&ctx);
    assert_optional_faces(true);
    assert!(Arc::ptr_eq(&roles, &crate::appearance::roles(&ctx)));
}

fn startup_host() -> Host {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
    let mut bundle = Bundle::load(&root, &[]).unwrap();
    bundle.manifest.bus = false;
    assert!(bundle.manifest.frame.is_some());
    // Keep model and session appearance out of the startup install tests.
    bundle.program.source = "nil".into();
    let mut host = create_with_theme(
        bundle,
        Arc::new(|| {}),
        #[cfg(feature = "test-support")]
        false,
        Some(toolkit::Theme::embedded()),
        None,
    );
    host.session = None;
    host
}
