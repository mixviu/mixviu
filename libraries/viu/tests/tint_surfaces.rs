// SPDX-License-Identifier: MIT OR Apache-2.0
use egui::Color32;
use serde_json::json;

fn contrast(a: Color32, b: Color32) -> f64 {
    let luminance = |c: Color32| {
        let linear = |v: u8| {
            let v = f64::from(v) / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn colour(c: design::LinearRgba) -> Color32 {
    let [r, g, b, a] = c.to_srgba8();
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

#[test]
fn tint_surfaces_resolve_render_and_clear_contrast_floors() {
    let mut previous = Vec::new();
    for name in ["ocean", "crimson", "stone", "forest", "sunset", "mono"] {
        for mode in [design::Mode::Dark, design::Mode::Light] {
            let theme = toolkit::Theme::for_context(design::DesignContext {
                scheme: design::Scheme::from_name(name).unwrap(),
                mode,
                ..Default::default()
            });
            let p = toolkit::chrome::Chrome::for_theme(&theme).palette;
            let look = viu::settings_browser::Look::of(&theme, &json!({}));
            assert_eq!(
                [look.window, look.sidebar, look.card],
                [p.dock, p.chrome, p.card]
            );
            assert_eq!([look.text, look.value], [p.text, p.text_dim]);
            assert_eq!(look.sidebar_selected, p.row_selected);
            for surface in [
                look.window,
                look.sidebar,
                look.card,
                look.field,
                look.card_hover,
                look.sidebar_selected,
            ] {
                for text in [look.text, look.value] {
                    assert!(
                        contrast(text, surface) >= 4.5,
                        "{name} {mode:?}: text {text:?} on {surface:?}: {}",
                        contrast(text, surface)
                    );
                }
            }
            let colours = &theme.dictionary().colours;
            let active = colour(colours.non_text["window_border"].value);
            let inactive = colour(colours.non_text["border"].value);
            let title = colour(colours.pairs["card"].rendered_surface);
            let ring = colour(colours.non_text["ring"].value);
            assert_ne!(active, ring);
            assert!(contrast(active, inactive) >= 3.0);
            assert!(contrast(active, title) >= 3.0);
            let text_min = [
                look.window,
                look.sidebar,
                look.card,
                look.field,
                look.card_hover,
                look.sidebar_selected,
            ]
            .into_iter()
            .flat_map(|s| [contrast(look.text, s), contrast(look.value, s)])
            .fold(f64::INFINITY, f64::min);
            let ring_min = colours.non_text["ring"]
                .adjacent
                .iter()
                .map(|s| contrast(ring, colour(colours.pairs[s].rendered_surface)))
                .fold(f64::INFINITY, f64::min);
            println!("CONTRAST {name} {mode:?} text_min={text_min:.3} ring_min={ring_min:.3}");
            for adjacent in &colours.non_text["ring"].adjacent {
                assert!(contrast(ring, colour(colours.pairs[adjacent].rendered_surface)) >= 3.0);
            }
            let light = toolkit::content::light_theme(&theme);
            assert_eq!(light.context().scheme, theme.context().scheme);
            assert_eq!(light.mode(), design::Mode::Light);
            let paper = editor::Palette::from_theme(&light).background;
            let expected_paper =
                editor::Palette::from_theme(&toolkit::Theme::for_context(design::DesignContext {
                    mode: design::Mode::Light,
                    ..theme.context().clone()
                }))
                .background;
            assert_eq!(paper, expected_paper);
            let ctx = egui::Context::default();
            viu::appearance::install_theme(&ctx, &theme).unwrap();
            let scene = |source: &str, literal: &str, role: &str| {
                assert!(source.contains(literal), "scene must paint {literal}");
                viu::appearance::colour(&ctx, role).unwrap()
            };
            let toast = scene(
                include_str!("../../../share/scenes/toast/scene.mix"),
                "\"background\":\"design.card\"",
                "card",
            );
            let topbar = scene(
                include_str!("../../../share/scenes/topbar/scene.mix"),
                "\"background\":\"design.dock@242\"",
                "dock@242",
            );
            let notes = scene(
                include_str!("../../../share/scenes/notes/scene.mix"),
                "\"background\":\"design.card\"",
                "card",
            );
            assert_eq!([toast, notes], [p.card; 2]);
            assert_eq!(topbar, p.dock.gamma_multiply(242. / 255.));
            let mut bar_model = json!({"clock":{"time":"12:00","tip":{"title":"Clock"}}});
            for key in [
                "apps", "term", "files", "shot", "settings", "notes", "network", "restart",
                "poweroff",
            ] {
                bar_model[key] = json!({"label":key,"icon":"icon:settings","has_icon":false,
                    "show_label":true,"background":null,"tip":{"title":key}});
            }
            for (source, model, expected) in [
                (
                    include_str!("../../../share/scenes/toast/scene.mix"),
                    json!({}),
                    toast,
                ),
                (
                    include_str!("../../../share/scenes/topbar/scene.mix"),
                    bar_model,
                    topbar,
                ),
                (
                    include_str!("../../../share/scenes/notes/scene.mix"),
                    json!({"empty":false,"count":1,"rows":[{"id":"one","cells":["App","Summary","Body"]}]}),
                    notes,
                ),
            ] {
                let mut view = if model == json!({}) {
                    viu::view::SceneView::new(source)
                } else {
                    viu::view::SceneView::with_model(source, model)
                }
                .unwrap();
                let theme = theme.clone();
                let mut installed = false;
                let mut harness = egui_kittest::Harness::builder()
                    .with_size(egui::vec2(900., 200.))
                    .wgpu()
                    .build_ui(move |ui| {
                        if !installed {
                            viu::appearance::install_theme(ui.ctx(), &theme).unwrap();
                            installed = true;
                        }
                        ui.painter().rect_filled(ui.max_rect(), 0., Color32::BLACK);
                        let _ = view.show(ui);
                    });
                harness.run();
                let image = harness.render().unwrap();
                let hits = image
                    .pixels()
                    .filter(|pixel| {
                        pixel.0[..3]
                            .iter()
                            .zip([expected.r(), expected.g(), expected.b()])
                            .all(|(a, b)| a.abs_diff(b) <= 1)
                    })
                    .count();
                assert!(
                    hits >= 100,
                    "{name} {mode:?}: scene never paints {expected:?}"
                );
            }
            let samples = [
                active,
                inactive,
                look.window,
                look.sidebar,
                look.card,
                toast,
                topbar,
                notes,
                paper,
            ];
            // Same GPU delivery path as the survey, with opaque black under
            // translucent swatches so compositing has a deterministic oracle.
            let mut harness = egui_kittest::Harness::builder()
                .with_size(egui::vec2(900., 100.))
                .wgpu()
                .build_ui(move |ui| {
                    ui.painter().rect_filled(ui.max_rect(), 0., Color32::BLACK);
                    for (i, c) in samples.iter().enumerate() {
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(
                                egui::pos2(i as f32 * 100., 0.),
                                egui::vec2(100., 100.),
                            ),
                            0.,
                            *c,
                        );
                    }
                });
            harness.run();
            let pixels = harness.render().unwrap();
            for (i, c) in samples.iter().enumerate() {
                let pixel = pixels.get_pixel(i as u32 * 100 + 50, 50).0;
                for (actual, expected) in pixel[..3].iter().zip([c.r(), c.g(), c.b()]) {
                    assert!(
                        actual.abs_diff(expected) <= 1,
                        "{name} {mode:?} swatch {i}: {pixel:?} != {c:?}"
                    );
                }
            }
            let hex = |c: Color32| format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b());
            let old = design::seeds::derived_theme(theme.context());
            let old_hex = |c: design::SrgbColour| {
                let [r, g, b, _] = c.to_srgba8();
                format!("#{r:02X}{g:02X}{b:02X}")
            };
            let old_paper =
                editor::Palette::from_theme(&toolkit::Theme::for_context(design::DesignContext {
                    mode: design::Mode::Light,
                    ..Default::default()
                }))
                .background;
            println!(
                "BEFORE {name} {mode:?} Prefs {}/{}/{} paper {}",
                old_hex(old.background.base),
                old_hex(old.primary.base),
                old_hex(old.background.component.base),
                hex(old_paper)
            );
            println!(
                "TINT {name} {mode:?} | ring {} -> {} | Prefs body/sidebar/card {}/{}/{} | toast/notes {} | topbar {} | paper {} | border/inactive {:.3} | border/title {:.3}",
                hex(ring),
                hex(active),
                hex(look.window),
                hex(look.sidebar),
                hex(look.card),
                hex(toast),
                hex(topbar),
                hex(paper),
                contrast(active, inactive),
                contrast(active, title)
            );
            previous.push((name, mode, samples));
        }
    }
    // Different authored tints must not collapse to Prefs' old neutral palette.
    for mode in [design::Mode::Dark, design::Mode::Light] {
        let ocean = previous
            .iter()
            .find(|r| r.0 == "ocean" && r.1 == mode)
            .unwrap();
        let crimson = previous
            .iter()
            .find(|r| r.0 == "crimson" && r.1 == mode)
            .unwrap();
        for index in [0, 2, 3, 4, 5, 6, 7, 8] {
            assert_ne!(
                ocean.2[index], crimson.2[index],
                "surface {index} ignores tint"
            );
        }
    }
}
