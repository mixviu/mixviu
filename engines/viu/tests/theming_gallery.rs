// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use viu::{bundle::Bundle, runtime::Runtime};

fn specimens(first: usize) {
    let started = std::time::Instant::now();
    viu::furniture_palette::register(furniture::view::panel_palette_preview);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/theming-gallery");
    let bundle = Bundle::load(&root, &[]).unwrap();
    let source = std::fs::read_to_string(root.join("scene.mix")).unwrap();
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    runtime.load(bundle.program).unwrap();
    // These are CPU-heavy correctness specimens, not latency assertions.
    // Twelve fixtures also share the worker with the full-gate test pool.
    rx.recv_timeout(Duration::from_secs(60)).unwrap();
    let boot = runtime.try_completion().unwrap();
    assert!(boot.error.is_none(), "{:?}", boot.error);
    for index in first..first + 3 {
        runtime
            .event("theming-gallery.select".into(), json!({"index":index}))
            .unwrap();
        rx.recv_timeout(Duration::from_secs(60)).unwrap();
        let completion = runtime.try_completion().unwrap();
        assert!(completion.error.is_none(), "{:?}", completion.error);
        assert_eq!(completion.reply.unwrap().rc, 0);
        let model = completion.model.unwrap();
        assert_eq!(model["frame"]["hide_status"], true);
        let choice = &model["theme_choice"];
        let theme = toolkit::Theme::for_context(design::DesignContext {
            scheme: design::Scheme::from_name(choice["scheme"].as_str().unwrap()).unwrap(),
            mode: design::Mode::from_name(choice["mode"].as_str().unwrap()).unwrap(),
            ..Default::default()
        });
        let visuals = toolkit::style::visuals(&theme);
        let chrome = toolkit::chrome::Chrome::for_theme(&theme);
        let hex = |c: egui::Color32| format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b());
        println!(
            "THEMING_TILE={}",
            json!({"label":model["label"],"panel":model["panel"],"selection":hex(visuals.selection.bg_fill),"focus":hex(visuals.selection.stroke.color),"link":hex(visuals.hyperlink_color),"primary":hex(chrome.palette.primary_bg),"danger":hex(visuals.error_fg_color),"hover":hex(visuals.widgets.hovered.weak_bg_fill)})
        );
        let mut actual = model["panel"].clone();
        for row in actual["changes"].as_array_mut().unwrap() {
            let label = row.as_object_mut().unwrap().remove("label").unwrap();
            assert!(label.as_str().unwrap().contains(" → "));
        }
        assert_eq!(
            actual,
            furniture::view::panel_palette_preview(
                choice["scheme"].as_str().unwrap(),
                choice["mode"].as_str().unwrap(),
                model["strength"].as_f64().unwrap(),
                design::Contrast::Normal
            )
            .unwrap()
        );
        let mut view = viu::view::SceneView::with_model(&source, model).unwrap();
        let ctx = egui::Context::default();
        viu::appearance::install_theme(&ctx, &theme).unwrap();
        for t in [0., 1.] {
            ctx.run_ui(
                egui::RawInput {
                    time: Some(t),
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(520., 800.),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            )
            .drop_without_applying_deltas();
            if t == 0. {
                view.request_focus("field").unwrap();
            }
        }
        for id in [
            "normal-profile",
            "high-profile",
            "primary",
            "field",
            "list.0",
            "list.1",
            "error",
            "link",
        ] {
            assert!(
                view.geometry.contains_key(id),
                "missing {id} in tile {index}"
            );
        }
        for prefix in ["normal-profile", "high-profile"] {
            for ramp in ["neutral", "accent-ramp"] {
                for step in 0..11 {
                    let rect = view.geometry[&format!("{prefix}-{ramp}{step}")];
                    assert!(
                        (rect.width() - 20.0).abs() < 0.1 && rect.height() >= 14.0,
                        "{prefix} {ramp} {step}: {rect:?}"
                    );
                }
            }
        }
        assert!(view.geometry["list.1"].top() >= view.geometry["list.0"].bottom());
        let error = view.geometry["error"];
        assert!(error.is_positive() && error.right() <= 520. && error.bottom() <= 800.);
        assert!(error.left() >= view.geometry["list.0"].right());
    }
    println!(
        "THEMING_FIXTURE first={first} seconds={:.3}",
        started.elapsed().as_secs_f64()
    );
}

macro_rules! fixture {
    ($name:ident,$first:expr) => {
        #[test]
        fn $name() {
            specimens($first);
        }
    };
}
fixture!(ocean_light, 0);
fixture!(ocean_dark, 3);
fixture!(crimson_light, 6);
fixture!(crimson_dark, 9);
fixture!(stone_light, 12);
fixture!(stone_dark, 15);
fixture!(forest_light, 18);
fixture!(forest_dark, 21);
fixture!(sunset_light, 24);
fixture!(sunset_dark, 27);
fixture!(mono_light, 30);
fixture!(mono_dark, 33);
