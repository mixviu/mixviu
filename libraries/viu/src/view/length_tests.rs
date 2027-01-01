// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[test]
fn live_length_changes_invalidate_measurement_nodes_and_cached_rows() {
    let mut view = SceneView::new("---\nscene: 1\nname: lengths\ncitizen: test\n---\n```mix\nroot: {widget: column, children: [list], padding: \"design.space_sm\", padding_x: \"design.tool_margin\", padding_y: \"design.tool_margin\"}\nlist: {widget: list, rows: [{id: one, cells: []}], row: item, row_height: \"design.field_height\"}\nitem: {widget: row, children: [], height: \"design.field_height\"}\n```\n").unwrap();
    let ctx = egui::Context::default();
    let mut previous = None;
    for (density, mode) in [
        (1.0, design::Mode::Dark),
        (1.2, design::Mode::Dark),
        (1.2, design::Mode::Light),
    ] {
        let theme = toolkit::Theme::embedded()
            .with_choice(&toolkit::theme::Choice {
                mode: Some(mode),
                ..Default::default()
            })
            .unwrap()
            .with_ui(settings::model::CommonUi {
                density,
                ..Default::default()
            });
        crate::appearance::install_theme(&ctx, &theme).unwrap();
        ctx.run_ui(Default::default(), |ui| {
            view.show(ui);
        })
        .drop_without_applying_deltas();
        let cached = view.measurement_nodes.as_ref().unwrap();
        for axis in ["padding_x", "padding_y"] {
            assert_eq!(
                cached.1["root"].ports[axis],
                json!(theme.style().tool_margin)
            );
            assert_eq!(view.tree.nodes["root"].ports[axis], "design.tool_margin");
        }
        assert_eq!(
            cached.1["list"].ports["row_height"],
            json!(theme.style().field_height)
        );
        assert_eq!(
            cached.2["list"].instances["one"]["item"].ports["height"],
            json!(theme.style().field_height)
        );
        let current = cached.1.clone();
        if let Some((last, last_density)) = previous {
            assert_eq!(
                std::sync::Arc::ptr_eq(&last, &current),
                last_density == density
            );
        }
        previous = Some((current, density));
    }
}

#[test]
fn scene_view_text_steps_paint_like_authored_numbers() {
    let draw = |size: &str, theme: &toolkit::Theme| {
        let source = format!(
            r#"---
scene: 1
name: text-size
citizen: test
---
```mix
root: {{widget: column, children: [sample, code, list]}}
sample: {{widget: text, text: "Sample", size: {size}, height: 52, line_height: 48}}
code: {{widget: text, text: "Mono", size: {size}, mono: true}}
list: {{widget: list, rows: [{{id: one, cells: ["Row"]}}], row: item, row_height: 48}}
item: {{widget: row, children: [row_text]}}
row_text: {{widget: text, text: "{{cells[0]}}", size: {size}}}
```
"#
        );
        let mut view = SceneView::new(&source).unwrap();
        let ctx = egui::Context::default();
        crate::appearance::install_theme(&ctx, theme).unwrap();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(360., 220.),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        );
        output.textures_delta.clear();
        let painted: Vec<_> = output
            .shapes
            .into_iter()
            .filter_map(|shape| {
                let egui::Shape::Text(text) = shape.shape else {
                    return None;
                };
                let font = text.galley.job.sections.first()?.format.font_id.clone();
                Some((
                    text.galley.job.text.clone(),
                    font,
                    text.visual_bounding_rect(),
                ))
            })
            .collect();
        assert_eq!(painted.len(), 3, "{painted:?}");
        assert_eq!(painted[0].0, "Sample");
        assert_eq!(painted[1].0, "Mono");
        assert_eq!(painted[1].1.family, egui::FontFamily::Monospace);
        assert_eq!(painted[2].0, "Row");
        (view.geometry, painted)
    };

    for font_size in [None, Some(18.0)] {
        let overlay = toolkit::theme::Overlay::from_appearance(&settings::model::Appearance {
            font_size,
            ..Default::default()
        });
        let theme_at = |text_scale| {
            toolkit::Theme::embedded()
                .with_overlay(overlay.clone())
                .unwrap()
                .with_ui(settings::model::CommonUi {
                    text_scale,
                    ..Default::default()
                })
        };
        let theme_one = theme_at(1.0);
        let theme_big = theme_at(1.5);
        for (step, number) in [
            ("caption", "11"),
            ("small", "12"),
            ("label", "13"),
            ("title", "14"),
            ("subheading", "16"),
            ("heading", "18"),
            ("display", "24"),
        ] {
            let token = format!(r#""design.text_{step}""#);
            let one_token = draw(&token, &theme_one);
            let one_literal = draw(number, &theme_one);
            assert_eq!(
                one_token, one_literal,
                "{step} scale=1.0 font={font_size:?}"
            );
            let big_token = draw(&token, &theme_big);
            let big_literal = draw(number, &theme_big);
            assert_eq!(
                big_token, big_literal,
                "{step} scale=1.5 font={font_size:?}"
            );
            for i in 0..3 {
                assert!(
                    big_token.1[i].1.size > one_token.1[i].1.size,
                    "{step} item {i} did not grow at 1.5 ({} <= {})",
                    big_token.1[i].1.size,
                    one_token.1[i].1.size
                );
            }
        }
    }
}
