// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

fn layout(view: &mut SceneView) {
    let ctx = egui::Context::default();
    for frame in 0..3 {
        view.scroll_layouts.clear();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400., 600.),
                )),
                time: Some(frame as f64),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        );
        output.textures_delta.clear();
    }
}

#[test]
fn list_opt_out_gives_parent_all_rows_and_default_retains_cap() {
    for opt_out in [false, true] {
        let scroll = if opt_out { ",scroll:false" } else { "" };
        let source = format!(
            "---\nscene: 1\nname: lists\ncitizen: test\n---\n```mix\n{{root:{{widget:\"column\",scroll:true,gap:0,children:[\"items\"]}},items:{{widget:\"list\",row:\"item\",row_height:100,rows:'= $model.rows'{scroll}}},item:{{widget:\"column\",height:100,children:[]}}}}\n```\n"
        );
        let rows: Vec<_> = (0..10)
            .map(|i| json!({"id":i.to_string(),"cells":[]}))
            .collect();
        let mut view = SceneView::with_model(&source, json!({"rows":rows})).unwrap();
        layout(&mut view);
        assert_eq!(view.scroll_layouts.len(), if opt_out { 1 } else { 2 });
        let outer = view.scroll_layouts.last().unwrap();
        if opt_out {
            assert!((outer.1.height() - 600.).abs() < 1., "{outer:?}");
            assert!((outer.2.y - 1000.).abs() < 1., "{outer:?}");
            assert!((view.geometry["items"].height() - 1000.).abs() < 1.);
        } else {
            let inner = &view.scroll_layouts[0];
            assert!((inner.1.height() - 280.).abs() < 1., "{inner:?}");
            assert!(inner.2.y >= 1000., "{inner:?}");
            assert!(outer.2.y < 300., "{outer:?}");
        }
    }
}

#[test]
fn panel_pages_have_one_full_height_scroll_with_tall_models() {
    let rows: Vec<_> = (0..20).map(|i| json!({"id":i.to_string(),"cells":["App","Summary","Body"],"shown":[false,false,false,false],"labels":["","","",""],"question":false,"history":false,"name":"Device","sub":"Description","level_text":"50%","background":"#222222","mark":""})).collect();
    for (name, source, model) in [
        (
            "settings",
            include_str!("../../../share/scenes/settings/scene.mix"),
            json!({}),
        ),
        (
            "notes",
            include_str!("../../../share/scenes/notes/scene.mix"),
            json!({"empty":false,"rows":rows}),
        ),
        (
            "volume",
            include_str!("../../../share/scenes/volume/scene.mix"),
            json!({"has_inputs":true,"has_outputs":true,"has_streams":true,"inputs":rows,"outputs":rows,"streams":rows}),
        ),
    ] {
        // The scene host resolves prefix file images before handing them to
        // SceneView. Use a bundled icon at the same authored size here: this
        // layout test needs no installed icon tree or raster preparation.
        let source = source
            .replace(
                "mix:prefix/share/icons/mixos/scalable/actions/minus-symbolic.svg",
                "icon:folder",
            )
            .replace(
                "mix:prefix/share/icons/mixos/scalable/actions/plus-symbolic.svg",
                "icon:folder",
            );
        let mut view = SceneView::new(&source).unwrap();
        let mut merged = view.model().clone();
        merged
            .as_object_mut()
            .unwrap()
            .extend(model.as_object().unwrap().clone());
        view.apply_model(merged).unwrap();
        layout(&mut view);
        assert_eq!(
            view.scroll_layouts.len(),
            1,
            "{name}: {:?}",
            view.scroll_layouts
        );
        let outer = &view.scroll_layouts[0];
        assert!(outer.1.height() > 550., "{name}: {outer:?}");
        // Settings has no row model to make tall: since its colours became a
        // compact 2x3 grid (2026-12-07) the page fits the test viewport, so
        // only its single full-height scroll is checked.
        if name == "settings" {
            continue;
        }
        assert!(outer.2.y > outer.1.height(), "{name}: {outer:?}");
        // Reproduce the previous inner cap using the very same scene and model.
        let capped = source.replace("\"scroll\":false,", "");
        let mut old = SceneView::with_model(&capped, view.model().clone()).unwrap();
        layout(&mut old);
        assert!(
            old.scroll_layouts.len() > 1,
            "{name}: {:?}",
            old.scroll_layouts
        );
    }
}
