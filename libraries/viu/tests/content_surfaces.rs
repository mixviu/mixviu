// SPDX-License-Identifier: MIT OR Apache-2.0
//! Adapter swatches, using the survey's GPU delivery path. Document-owned
//! pixels (glyphs, ANSI cells, selection and syntax) are outside this oracle.
use egui::Color32;

fn colour(c: design::LinearRgba) -> Color32 {
    let [r, g, b, a] = c.to_srgba8();
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

#[test]
fn document_adapter_swatches_equal_previous_field_in_every_context() {
    // These paint sites all consume native_palette, rather than owning RGB.
    for source in [
        include_str!("../src/documents.rs"),
        include_str!("../src/terminal/view.rs"),
        include_str!("../src/editor.rs"),
    ] {
        assert!(source.contains("native_palette(ui, widget)"));
        assert!(source.contains(".background"));
    }
    let mut failures = Vec::new();
    for scheme in design::Scheme::ALL {
        for mode in [design::Mode::Dark, design::Mode::Light] {
            let theme = toolkit::Theme::for_context(design::DesignContext {
                scheme,
                mode,
                ..Default::default()
            });
            let old = toolkit::chrome::Chrome::for_theme(&theme).palette;
            let pair = &theme.dictionary().colours.pairs["content"];
            let resolved = colour(pair.surface);
            assert_eq!(colour(pair.foreground), old.text);
            let palette = editor::Palette::from_theme(&theme);
            let ctx = egui::Context::default();
            viu::appearance::install_theme(&ctx, &theme).unwrap();
            let alias = viu::appearance::colour(&ctx, "editor.background").unwrap();
            let named = viu::appearance::colour(&ctx, "content").unwrap();
            let light = toolkit::content::light_theme(&theme);
            assert_eq!(light.context().scheme, scheme);
            let paper = editor::Palette::from_theme(&light).background;
            assert_eq!(
                paper,
                colour(light.dictionary().colours.pairs["content"].surface)
            );
            let samples = [
                ("Ced document", palette.background),
                ("Markdown preview", palette.background),
                ("Workshop editor", palette.background),
                ("Term grid and padding", palette.background),
                ("composer wrapper", palette.background),
                ("editor.background alias", alias),
                ("design.content scene", named),
            ];
            let mut harness = egui_kittest::Harness::builder()
                .with_size(egui::vec2(700., 100.))
                .wgpu()
                .build_ui(move |ui| {
                    for (i, (_, c)) in samples.iter().enumerate() {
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
            let image = harness.render().unwrap();
            for (i, (name, sample)) in samples.iter().enumerate() {
                let mut ok = *sample == old.field && *sample == resolved;
                for x in i * 100 + 10..i * 100 + 90 {
                    for y in 10..90 {
                        let pixel = image.get_pixel(x as u32, y).0;
                        ok &= pixel == [old.field.r(), old.field.g(), old.field.b(), old.field.a()];
                        ok &= pixel == [resolved.r(), resolved.g(), resolved.b(), resolved.a()];
                    }
                }
                if !ok {
                    failures.push(format!("{scheme:?}/{mode:?}: {name}"));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "content differs from previous field: {failures:?}"
    );
}

#[test]
fn custom_source_keeps_its_field_pair_for_content() {
    for mode in [design::Mode::Dark, design::Mode::Light] {
        let theme = toolkit::Theme::from_source_in(
            "custom-content",
            design::EMBEDDED_DEFAULT_SOURCE,
            design::DesignContext {
                scheme: design::Scheme::Breeze,
                mode,
                ..Default::default()
            },
        )
        .unwrap();
        let p = toolkit::chrome::Chrome::for_theme(&theme).palette;
        let pair = &theme.dictionary().colours.pairs["content"];
        assert_eq!(colour(pair.surface), p.field);
        assert_eq!(colour(pair.foreground), p.text);
        let light = toolkit::content::light_theme(&theme);
        assert_eq!(
            editor::Palette::from_theme(&light).background,
            toolkit::chrome::Chrome::for_theme(&light).palette.field
        );
    }
}
