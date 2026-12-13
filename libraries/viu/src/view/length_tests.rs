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
