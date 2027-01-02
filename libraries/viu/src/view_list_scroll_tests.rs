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

/// A row with a click of its own is still one list item: its name keeps the
/// text of an inner row that can be clicked too.
#[test]
fn a_list_row_with_its_own_click_keeps_its_full_name() {
    let source = r#"---
scene: 1
name: names
citizen: test
---
```mix
root: {widget:list, rows:[{id:a}], row:tile, scroll:false}
tile: {widget:row, children:[label, more], on_click:open, height:32}
label: {widget:text, text:Alpha}
more: {widget:row, children:[more-label], on_click:more}
more-label: {widget:text, text:Details}
```
"#;
    let mut view = SceneView::new(source).unwrap();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut names = Vec::new();
    for _ in 0..2 {
        let mut out = ctx.run_ui(Default::default(), |ui| {
            view.show(ui);
        });
        let tree = out.platform_output.accesskit_update.take().unwrap();
        out.drop_without_applying_deltas();
        names = tree
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == egui::accesskit::Role::Button)
            .filter_map(|(_, n)| n.label().map(str::to_owned))
            .collect();
    }
    assert!(names.iter().any(|n| n == "Alpha Details"), "{names:?}");
}

/// Sharing out the width of a horizontal list clips a cell at its sides only:
/// without a row_height, a cell of several lines is drawn in full.
#[test]
fn a_tall_horizontal_cell_keeps_its_whole_height() {
    let source = r#"---
scene: 1
name: tall
citizen: test
---
```mix
root: {widget:list, flow:horizontal, rows:[{id:a},{id:b}], row:tile}
tile: {widget:column, children:[one, two, three, four], grow:1, min_width:40}
one: {widget:text, text:One}
two: {widget:text, text:Two}
three: {widget:text, text:Three}
four: {widget:text, text:Four}
```
"#;
    let mut view = SceneView::new(source).unwrap();
    let ctx = egui::Context::default();
    let mut lines = Vec::new();
    for _ in 0..3 {
        let out = ctx.run_ui(Default::default(), |ui| {
            view.show(ui);
        });
        lines = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(text) => Some((
                    text.galley.text().to_owned(),
                    text.visual_bounding_rect().y_range(),
                    s.clip_rect.y_range(),
                )),
                _ => None,
            })
            .collect::<Vec<_>>();
        out.drop_without_applying_deltas();
    }
    assert_eq!(lines.len(), 8, "{lines:?}");
    for (text, line, clip) in lines {
        assert!(
            clip.min <= line.min && line.max <= clip.max,
            "{text} is cut: {line:?} in {clip:?}"
        );
    }
}

#[test]
fn focus_and_accessible_name_follow_the_item_and_release_never_selects_a_replacement() {
    exercise_row("", false);
}

#[test]
fn same_slot_replacement_does_not_inherit_a_press() {
    exercise_row("", true);
}

#[test]
fn a_row_containing_a_button_keeps_focus_and_rejects_replacement_clicks() {
    let child = "action: {widget:button, label:Go, on_click:run}";
    exercise_row(child, false);
    exercise_row(child, true);
}

#[test]
fn a_row_containing_a_list_keeps_focus_and_rejects_replacement_clicks() {
    let child = "action: {widget:list, rows:[{id:go}], row:inner, scroll:false, on_click:run}\ninner: {widget:text, text:Go}";
    exercise_row(child, false);
    exercise_row(child, true);
}

fn exercise_row(child: &str, same_slot: bool) {
    let source = r#"---
scene: 1
name: moving
citizen: test
---
```mix
root: {widget:list, row:tile, rows:"= $model.rows", on_click:pick, on_context:menu, scroll:false}
tile: {widget:row, children:[label], min_width:300, height:32, motion:false}
label: {widget:text, text:"= $item.name"}
EXTRA
```
"#
    .replace(
        "[label]",
        if child.is_empty() {
            "[label]"
        } else {
            "[label,action]"
        },
    )
    .replace("EXTRA", child);
    let model = |ids: &[&str]| json!({"rows": ids.iter().map(|id| json!({"id":id,"name":id})).collect::<Vec<_>>()});
    let mut view = SceneView::with_model(&source, model(&["Alpha", "Beta"])).unwrap();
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
    if same_slot {
        let rect = view.geometry["Alpha#tile"];
        let pos = egui::pos2(rect.right() - 8., rect.center().y);
        for button in [egui::PointerButton::Primary, egui::PointerButton::Secondary] {
            let press = |pressed| egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Default::default(),
            };
            draw(&mut view, vec![egui::Event::PointerMoved(pos)]);
            draw(&mut view, vec![press(true)]);
            let clicked = draw(&mut view, vec![press(false)]).1;
            assert_eq!(clicked.len(), 1);
            assert_eq!(clicked[0].command, expected_command(button));
            assert_eq!(clicked[0].body["item"]["id"], "Alpha");
            draw(&mut view, vec![press(true)]);
            view.apply_model(model(&["Delta", "Beta"])).unwrap();
            let release = draw(&mut view, vec![press(false)]).1;
            assert!(
                release.is_empty(),
                "{button:?} clicked replacement: {:?}",
                release[0].body
            );
            draw(&mut view, vec![]);
            assert_ne!(ctx.memory(|m| m.focused()), Some(focus));
            assert!(draw(&mut view, vec![key(egui::Key::Enter)]).1.is_empty());
            view.apply_model(model(&["Alpha", "Beta"])).unwrap();
            draw(&mut view, vec![]);
            assert_ne!(ctx.memory(|m| m.focused()), Some(focus));
        }
        // A missing frame cancels the press, even if the same ID returns.
        let press = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        draw(&mut view, vec![press(true)]);
        view.apply_model(model(&["Beta"])).unwrap();
        draw(&mut view, vec![]);
        view.apply_model(model(&["Alpha", "Beta"])).unwrap();
        assert!(draw(&mut view, vec![press(false)]).1.is_empty());
        return;
    }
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
    view.apply_model(model(&["Gamma", "Beta", "Delta"]))
        .unwrap();
    assert!(draw(&mut view, vec![key(egui::Key::Enter)]).1.is_empty());
    draw(&mut view, vec![]);
    assert_ne!(ctx.memory(|m| m.focused()), Some(focus));
    view.apply_model(model(&["Gamma", "Beta", "Alpha"]))
        .unwrap();
    draw(&mut view, vec![]);
    assert_ne!(ctx.memory(|m| m.focused()), Some(focus));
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

fn expected_command(button: egui::PointerButton) -> &'static str {
    match button {
        egui::PointerButton::Primary => "pick",
        egui::PointerButton::Secondary => "menu",
        _ => unreachable!(),
    }
}

#[test]
fn reserved_row_clips_both_buttons() {
    let source = r#"---
scene: 1
name: clipped
citizen: test
---
```mix
root: {widget:list, row:tile, rows:[{id:one}], on_click:pick, on_context:menu}
tile: {widget:row, children:[child], min_height:720, min_width:240, motion:false}
child: {widget:button, label:Go, on_click:child}
```
"#;
    let mut view = SceneView::new(source).unwrap();
    let ctx = egui::Context::default();
    let draw = |view: &mut SceneView, events| {
        let mut events_out = Vec::new();
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| events_out.extend(view.show(ui)),
        )
        .drop_without_applying_deltas();
        events_out
    };
    draw(&mut view, vec![]);
    draw(&mut view, vec![]);
    let viewport = view.scroll_layouts.last().unwrap().1;
    let row = view.geometry["one#tile"];
    // Clear of both the child button and the floating scrollbar.
    let inside = egui::pos2(row.center().x, viewport.center().y);
    let outside = egui::pos2(inside.x, viewport.bottom() + 30.);
    assert!(row.contains(outside));
    for button in [egui::PointerButton::Primary, egui::PointerButton::Secondary] {
        for pos in [inside, outside] {
            let click = |pressed| egui::Event::PointerButton {
                pos,
                pressed,
                button,
                modifiers: Default::default(),
            };
            draw(&mut view, vec![egui::Event::PointerMoved(pos)]);
            draw(&mut view, vec![click(true)]);
            let result = draw(&mut view, vec![click(false)]);
            if let Some(event) = result.first() {
                assert_eq!(event.command, expected_command(button));
                assert_eq!(event.body["item"]["id"], "one");
                assert_eq!(event.body["node"], "root");
            }
            assert_eq!(
                result.len(),
                usize::from(pos == inside),
                "{button:?} {pos:?}"
            );
        }
    }
}

#[test]
fn same_scene_in_distinct_mounts_has_distinct_targets() {
    egui::Context::default()
        .run_ui(Default::default(), |ui| {
            let target = |ui: &mut egui::Ui| Cell::id(ui, "same", "list", "item");
            assert_ne!(
                ui.push_id("left", target).inner,
                ui.push_id("right", target).inner
            );
        })
        .drop_without_applying_deltas();
}

#[test]
fn leaf_roots_route_enter_and_context_with_ancestors() {
    for leaf in [
        "text, text:Go",
        "image, src:\"icon:bell\", w:24, h:24",
        "spacer, size:24",
    ] {
        let source = r#"---
scene: 1
name: leaves
citizen: test
---
```mix
root: {widget:list, rows:[{id:group}], row:box, scroll:false}
box: {widget:column, children:[inner]}
inner: {widget:list, rows:[{id:one}], row:tile, on_click:pick, on_context:menu, scroll:false}
tile: {widget:LEAF}
```
"#
        .replace("LEAF", leaf);
        let mut view = SceneView::new(&source).unwrap();
        let ctx = egui::Context::default();
        let mut draw = |events| {
            let mut out = Vec::new();
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| out.extend(view.show(ui)),
            )
            .drop_without_applying_deltas();
            (
                view.geometry
                    .iter()
                    .find(|(k, _)| k.ends_with("tile"))
                    .unwrap()
                    .1
                    .center(),
                out,
            )
        };
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        draw(vec![]);
        draw(vec![key(egui::Key::Tab)]);
        let (pos, _) = draw(vec![]);
        let enter = draw(vec![key(egui::Key::Enter)]).1;
        let click = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Secondary,
            modifiers: Default::default(),
        };
        draw(vec![egui::Event::PointerMoved(pos)]);
        draw(vec![click(true)]);
        let menu = draw(vec![click(false)]).1;
        for (events, command) in [(enter, "pick"), (menu, "menu")] {
            assert_eq!(events.len(), 1, "{leaf} {command}");
            assert_eq!(events[0].command, command);
            assert_eq!(events[0].body["node"], "inner");
            assert_eq!(
                events[0].body["ancestors"],
                json!([{"list":"root","item":"group"}])
            );
        }
    }
}

#[test]
fn inner_offsets_follow_parents() {
    let source = r#"---
scene: 1
name: offsets
citizen: test
---
```mix
root: {widget:list, rows:"= $model.groups", row:group, scroll:false}
group: {widget:column, children:[actions], motion:false}
actions: {widget:list, rows:"= $item.entries", row:tile, scroll:true, scroll_to:"= $item.target"}
tile: {widget:row, children:[caption], height:32, motion:false}
caption: {widget:text, text:"= $item.id"}
```
"#;
    let model = |ids: [&str; 2]| json!({"groups":ids.map(|id|json!({"id":id,"target":{"id":if id=="a" {"19"}else{"0"}},"entries":(0..20).map(|i|json!({"id":i.to_string()})).collect::<Vec<_>>()}))});
    let mut view = SceneView::with_model(source, model(["a", "b"])).unwrap();
    let ctx = egui::Context::default();
    for ids in [["a", "b"], ["b", "a"]] {
        view.apply_model(model(ids)).unwrap();
        for _ in 0..4 {
            view.scroll_layouts.clear();
            ctx.run_ui(Default::default(), |ui| {
                view.show(ui);
            })
            .drop_without_applying_deltas();
        }
        assert_eq!(view.scroll_layouts.len(), 2);
        for (key, _, _, y) in &view.scroll_layouts {
            assert_eq!(*y > 100., key == "a#actions", "{key} {y}");
        }
    }
}

#[test]
fn mixed_widths_measure_fixed_rows_only_on_cache_miss() {
    let source = r#"---
scene: 1
name: widths
citizen: test
---
```mix
root: {widget:list, flow:horizontal, row:tile, rows:"= $model.rows"}
tile: {widget:row, children:[], grow:"= $item.grow"}
```
"#;
    let rows = (0..500)
        .map(|i| json!({"id":i.to_string(),"grow":i%2}))
        .collect::<Vec<_>>();
    let view = SceneView::with_model(source, json!({"rows":rows})).unwrap();
    let lists = &view.measurement_nodes.as_ref().unwrap().2;
    let plan = Cells::new(&view.tree.nodes["root"], &lists["root"], Viewport::Expanded);
    let ctx = egui::Context::default();
    for frame in 0..4 {
        let mut calls = 0;
        ctx.run_ui(Default::default(), |ui| {
            if frame >= 2 {
                ui.set_width(750.);
            }
            assert_eq!(
                crate::flex::inline_widths(ui, &plan, lists, |_, _| {
                    calls += 1;
                    1.
                })
                .unwrap()
                .len(),
                500
            );
        })
        .drop_without_applying_deltas();
        assert_eq!(calls, if frame % 2 == 0 { 250 } else { 0 });
    }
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
