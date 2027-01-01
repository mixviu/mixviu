// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[test]
fn nested_readback_orders_reused_ids_by_current_parent_and_drops_exits() {
    let source = r#"---
scene: 1
name: nested
citizen: test
---
```mix
root: {widget:list, rows:"= $model.groups", row:group, scroll:false}
group: {widget:column, children:[actions]}
actions: {widget:list, rows:"= $item.entries", row:tile, scroll:false}
tile: {widget:row, children:[caption], height:30}
caption: {widget:text, text:"= $item.name"}
```
"#;
    let model = |ids: &[&str]| json!({"groups":ids.iter().map(|id| json!({"id":id,"entries":[{"id":"open","name":id}]})).collect::<Vec<_>>()});
    let ctx = egui::Context::default();
    let mut view = SceneView::with_model(source, model(&["a", "b"])).unwrap();
    for ids in [vec!["a", "b"], vec!["b", "a"], vec!["b"]] {
        view.apply_model(model(&ids)).unwrap();
        for _ in 0..3 {
            view.request_scene_layout();
            ctx.run_ui(Default::default(), |ui| {
                view.show(ui);
            })
            .drop_without_applying_deltas();
        }
        let (_, _, geometry) = view.take_scene_layout().unwrap();
        let (_, rows) = geometry.reply(egui::emath::TSTransform::IDENTITY, None);
        assert_eq!(rows["actions"].as_array().unwrap().len(), ids.len());
        for (i, id) in ids.iter().enumerate() {
            assert!(rows["root"][i].get("ancestors").is_none());
            assert_eq!(rows["actions"][i]["item"], "open");
            assert_eq!(
                rows["actions"][i]["ancestors"],
                json!([{"list":"root","item":id}])
            );
        }
    }
}

#[test]
fn focus_and_accessible_name_follow_the_item_and_release_never_selects_a_replacement() {
    let source = r#"---
scene: 1
name: moving
citizen: test
---
```mix
root: {widget:list, row:tile, rows:"= $model.rows", on_click:pick, scroll:false}
tile: {widget:row, children:[label], height:32, motion:false}
label: {widget:text, text:"= $item.name"}
```
"#;
    let model = |ids: &[&str]| json!({"rows": ids.iter().map(|id| json!({"id":id,"name":id})).collect::<Vec<_>>()});
    let mut view = SceneView::with_model(source, model(&["Alpha", "Beta"])).unwrap();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let draw = |view: &mut SceneView, events| {
        let mut emitted = Vec::new();
        let raw = egui::RawInput {
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| emitted.extend(view.show(ui)));
        let tree = out.platform_output.accesskit_update.take().unwrap();
        out.drop_without_applying_deltas();
        (tree, emitted)
    };
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    };
    draw(&mut view, vec![]);
    draw(&mut view, vec![key(egui::Key::Tab)]);
    draw(&mut view, vec![]);
    let focus = ctx.memory(|m| m.focused()).unwrap();
    view.apply_model(model(&["Gamma", "Beta", "Alpha"]))
        .unwrap();
    let (tree, _) = draw(&mut view, vec![]);
    assert_eq!(ctx.memory(|m| m.focused()), Some(focus));
    assert!(
        tree.nodes
            .iter()
            .any(|(id, n)| *id == tree.focus && n.label() == Some("Alpha"))
    );
    let (_, events) = draw(&mut view, vec![key(egui::Key::Enter)]);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].body["item"]["id"], "Alpha");
    let pos = view.geometry["Alpha#tile"].center();
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    draw(&mut view, vec![egui::Event::PointerMoved(pos)]);
    draw(&mut view, vec![button(true)]);
    view.apply_model(model(&["Gamma", "Beta", "Delta"]))
        .unwrap();
    draw(&mut view, vec![]);
    assert!(draw(&mut view, vec![button(false)]).1.is_empty());
    assert_ne!(ctx.memory(|m| m.focused()), Some(focus));
}

#[test]
fn scene_key_survives_layout_change_and_drives_the_scene_button() {
    let source = "---\nscene: 1\nname: scene-keys\ncitizen: test\n---\n```mix\n{root:{widget:\"column\",children:[\"pick\"]},pick:{widget:\"button\",label:\"Choose\",on_click:\"pick\"}}\n```\n";
    let ctx = egui::Context::default();
    toolkit::drive::install(&ctx, "fixture");
    let mut view = SceneView::new(source).unwrap();
    let mut picked = false;
    let mut answers = Vec::new();
    for frame in 0..12 {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(if frame < 3 { 400.0 } else { 600.0 }, 300.0),
                )),
                time: Some(frame as f64 * 0.02),
                ..Default::default()
            },
            |ui| {
                picked |= view.show(ui).iter().any(|event| event.command == "pick");
            },
        )
        .drop_without_applying_deltas();
        answers.extend(toolkit::drive::logic(&ctx));
        if frame == 2 {
            let tree = toolkit::drive::request(&ctx, 1, "ui.tree", &json!({})).unwrap();
            assert!(
                tree.body["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n["key"] == "pick")
            );
            assert!(
                toolkit::drive::request(&ctx, 2, "ui.click", &json!({"key":"pick","trace":true}))
                    .is_none()
            );
        }
    }
    assert!(
        picked,
        "stable scene key must produce the native button event: {answers:?}"
    );
}

#[test]
fn app_list_uses_its_viewport_and_targets_loaded_rows() {
    let source = "---\nscene: 1\nname: chat-scroll\ncitizen: test\n---\n```mix\n{root:{widget:\"dock\",children:[\"timeline\"],placements:{timeline:{edge:\"fill\"}}},timeline:{widget:\"list\",viewport:true,stick_to_bottom:true,scroll_to:'= $model.target',row:\"item\",row_height:100,rows:'= $model.rows'},item:{widget:\"column\",height:100,children:[]}}\n```\n";
    let mut rows: Vec<_> = (0..20)
        .map(|i| json!({"id":i.to_string(),"cells":[]}))
        .collect();
    let ctx = egui::Context::default();
    let mut view =
        SceneView::with_model(source, json!({"rows":rows,"target":{"id":"19","serial":1}}))
            .unwrap();
    let paint = |view: &mut SceneView| {
        for _ in 0..5 {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400., 600.),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            );
            output.textures_delta.clear();
        }
    };
    paint(&mut view);
    assert!(view.scroll_layouts.last().unwrap().1.height() > 550.);
    assert!(view.scroll_layouts.last().unwrap().3 > 1000.);
    view.apply_model(json!({"rows":rows,"target":{"id":"0","serial":2}}))
        .unwrap();
    paint(&mut view);
    assert!(view.scroll_layouts.last().unwrap().3 < 1.);
    paint(&mut view);
    assert!(view.scroll_layouts.last().unwrap().3 < 1.);
    rows.push(json!({"id":"20","cells":[]}));
    view.apply_model(json!({"rows":rows,"target":{"id":"0","serial":2}}))
        .unwrap();
    paint(&mut view);
    assert!(
        view.scroll_layouts.last().unwrap().3 < 1.,
        "append must preserve the older-event jump"
    );
    view.apply_model(json!({"rows":rows,"target":{"id":"20","serial":3}}))
        .unwrap();
    paint(&mut view);
    let bottom = view.scroll_layouts.last().unwrap().3;
    rows.push(json!({"id":"21","cells":[]}));
    view.apply_model(json!({"rows":rows,"target":{"id":"20","serial":3}}))
        .unwrap();
    paint(&mut view);
    assert!(
        view.scroll_layouts.last().unwrap().3 > bottom + 90.,
        "append must follow while at bottom"
    );
}

#[test]
fn plain_short_list_keeps_content_height() {
    let source = "---\nscene: 1\nname: short-list\ncitizen: test\n---\n```mix\n{root:{widget:\"column\",children:[\"items\",\"sibling\"],gap:0},items:{widget:\"list\",row:\"item\",row_height:100,rows:[{id:\"one\",cells:[]}]},item:{widget:\"column\",height:100,children:[]},sibling:{widget:\"column\",height:20,children:[]}}\n```\n";
    let mut view = SceneView::new(source).unwrap();
    layout(&mut view);
    // ScrollAreaOutput.inner_rect is the pre-shrink viewport in egui 0.37.
    // Scene geometry records the actual allocated response after shrinking.
    let list = view.geometry["items"];
    assert!((list.height() - 100.).abs() < 1., "{list:?}");
    assert!(view.geometry["sibling"].top() < 110.);
}

#[test]
fn clickable_scene_row_keeps_a_separate_keyboard_focus_ring() {
    let source = "---\nscene: 1\nname: focus-row\ncitizen: test\n---\n```mix\n{root:{widget:\"column\",children:[\"row\"]},row:{widget:\"row\",height:40,fill:true,on_click:\"pick\",background:\"design.row_selected\",hover:\"design.hover\",children:[\"label\"]},label:{widget:\"text\",text:\"Room\"}}\n```\n";
    let mut view = SceneView::new(source).unwrap();
    let ctx = egui::Context::default();
    crate::appearance::install_theme(&ctx, &toolkit::Theme::embedded()).unwrap();
    for tab in [false, true, false] {
        let events = if tab {
            vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]
        } else {
            vec![]
        };
        let output = ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400., 200.),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        );
        if !tab && ctx.memory(|m| m.focused()).is_some() {
            let chrome = toolkit::chrome::Chrome::of(&ctx);
            let stroke = egui::Stroke::new(chrome.style.focus_ring as f32, chrome.palette.accent);
            let rect = view.geometry["row"];
            assert!(output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke == stroke && r.rect == rect)
            }));
            return;
        }
        output.drop_without_applying_deltas();
    }
    panic!("row never received native keyboard focus");
}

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
                "mix:prefix/share/icons/mix/scalable/actions/minus-symbolic.svg",
                "icon:folder",
            )
            .replace(
                "mix:prefix/share/icons/mix/scalable/actions/plus-symbolic.svg",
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
