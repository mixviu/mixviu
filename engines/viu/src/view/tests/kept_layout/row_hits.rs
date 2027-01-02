// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

const INNER: &str = r#"---
scene: 1
name: nested
citizen: test
---
```mix
root: {widget:list, rows:[{id:group,name:Group}], row:group, row_height:100, scroll:false}
group: {widget:column, children:[actions], motion:false}
actions: {widget:list, rows:[{id:a,name:Alpha},{id:b,name:Beta}], row:tile, row_height:32, gap:16, scroll:false, on_click:pick, on_context:menu}
tile: {widget:row, children:[caption], height:32, motion:false}
caption: {widget:text, text:"= $item.name"}
```
"#;

#[test]
fn inner_hover_leave_and_enter_keep_the_item_path() {
    for (action, owner) in [("", "actions"), (", on_click:pick", "tile")] {
        // Give Tab exactly one action per item.
        let source = if owner == "tile" {
            INNER.replace(", on_click:pick", "")
        } else {
            INNER.to_owned()
        };
        let source = source.replace(
            "height:32, motion:false",
            &format!("height:32, motion:false, on_hover:over, on_leave:away{action}"),
        );
        for app in [false, true] {
            let ctx = egui::Context::default();
            let mut frame = row_pass(&source, app, &ctx);
            frame(vec![]).0.drop_without_applying_deltas();
            let (out, _) = frame(vec![]);
            let pos = label_centre(&out, "Alpha");
            out.drop_without_applying_deltas();
            let key = |key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            };
            for (input, command, kind) in [
                (vec![egui::Event::PointerMoved(pos)], "over", "hover"),
                (
                    vec![egui::Event::PointerMoved(egui::pos2(260., 200.))],
                    "away",
                    "leave",
                ),
                (vec![key(egui::Key::Tab)], "", ""),
                (vec![], "", ""),
                (vec![key(egui::Key::Enter)], "pick", "click"),
            ] {
                let (out, events) = frame(input);
                out.drop_without_applying_deltas();
                if command.is_empty() {
                    assert!(events.is_empty());
                    continue;
                }
                assert_eq!(
                    events,
                    [(
                        command.to_owned(),
                        json!({
                            "scene":"nested","node":owner,"kind":kind,"item":{"id":"a","name":"Alpha"},
                            "ancestors":[{"list":"root","item":"group"}]
                        })
                    )],
                    "app={app} owner={owner} kind={kind}"
                );
            }
        }
    }
}

#[test]
fn inner_fields_and_toggles_are_refused_before_either_host() {
    for field in [
        "widget:field, value:\"x\"",
        "widget:toggle, label:X, value:false",
    ] {
        let source = INNER.replace("widget:text, text:\"= $item.name\"", field);
        let errors = scene::resolve(&scene::parse(&source).unwrap())
            .err()
            .unwrap();
        assert!(
            errors.iter().any(|e| e.code == "invalid-template"),
            "{errors:?}"
        );
        assert!(viu::view::SceneView::new(&source).is_err());
    }
}

#[test]
fn inner_gap_context_keeps_the_flat_outer_item() {
    for app in [false, true] {
        let events = secondary_at(INNER, app, Some(egui::pos2(12., 40.)));
        assert_eq!(
            events,
            [(
                "menu".to_owned(),
                json!({
                    "scene":"nested","node":"actions","kind":"context","item":{"id":"group","name":"Group"}
                })
            )],
            "app={app}"
        );
    }
}

#[test]
fn a_press_on_a_scroll_bar_spares_the_card_around_it() {
    let rows = (0..40)
        .map(|i| format!("{{id:r{i}}}"))
        .collect::<Vec<_>>()
        .join(",");
    let list = format!("{{widget:list, rows:[{rows}], row:tile, row_height:32, fill:true}}");
    let column = "{widget:column, scroll:true, fill:true, children:[tile]}";
    let keyed = "{widget:column, scroll:true, fill:true, scroll_key:page, children:[tile]}";
    use egui::PointerButton::{Primary, Secondary};
    // A list keeps left clicks to itself; a right click goes to the card.
    for (name, pane, height, button) in [
        ("list", list.as_str(), 32, Secondary),
        ("column", column, 900, Primary),
        ("keyed column", keyed, 900, Primary),
    ] {
        let source = format!(
            "---\nscene: 1\nname: bars\ncitizen: test\n---\n```mix\nroot: {{widget:row, children:[wide], height:240, on_click:card, on_context:card, motion:false}}\nwide: {{widget:column, children:[pane], min_width:400, height:240}}\npane: {pane}\ntile: {{widget:row, children:[caption], min_width:400, height:{height}, motion:false}}\ncaption: {{widget:text, text:Row}}\n```\n"
        );
        for app in [false, true] {
            let ctx = egui::Context::default();
            let mut frame = row_pass(&source, app, &ctx);
            toolkit::install(&ctx, &toolkit::Theme::embedded());
            frame(vec![]).0.drop_without_applying_deltas();
            let (out, _) = frame(vec![]);
            let width = ctx.global_style().spacing.scroll.bar_width;
            let shapes: Vec<_> = out
                .shapes
                .iter()
                .map(|s| s.shape.visual_bounding_rect())
                .collect();
            out.drop_without_applying_deltas();
            let bar = shapes
                .iter()
                .find(|r| (r.width() - width).abs() <= 1. && r.height() > width)
                .unwrap_or_else(|| panic!("{name} app={app}: no bar {width} in {shapes:?}"));
            let mut press = |x: f32| {
                let pos = egui::pos2(x, 40.);
                let edge = |pressed| egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: Default::default(),
                };
                let mut events = Vec::new();
                for event in [egui::Event::PointerMoved(pos), edge(true), edge(false)] {
                    let (out, emitted) = frame(vec![event]);
                    out.drop_without_applying_deltas();
                    events.extend(emitted);
                }
                events
            };
            assert_eq!(press(100.).len(), 1, "{name} app={app}: the card");
            assert_eq!(press(bar.center().x), [], "{name} app={app}: {bar:?}");
        }
    }
}

#[test]
fn transformed_button_beats_its_clickable_parent() {
    for transform in ["offset:[24,0], motion:false", "enter:up"] {
        let source = format!(
            r#"---
scene: 1
name: motion
citizen: test
---
```mix
root: {{widget:row, children:[child], height:80, on_click:card}}
child: {{widget:button, label:Open, width:144, height:40, on_click:open, {transform}}}
```
"#
        );
        for app in [false, true] {
            let ctx = egui::Context::default();
            let mut frame = row_pass(&source, app, &ctx);
            frame(vec![]).0.drop_without_applying_deltas();
            let (out, _) = frame(vec![]);
            let pos = label_centre(&out, "Open");
            out.drop_without_applying_deltas();
            let mut events = Vec::new();
            for event in [
                egui::Event::PointerMoved(pos),
                primary(pos, true),
                primary(pos, false),
            ] {
                let (out, emitted) = frame(vec![event]);
                out.drop_without_applying_deltas();
                let layers = ctx.memory(|m| m.layer_ids().collect::<Vec<_>>());
                assert!(
                    layers.iter().any(|&id| ctx
                        .layer_transform_to_global(id)
                        .is_some_and(|t| t.translation != egui::Vec2::ZERO)),
                    "app={app} {transform} {layers:?}"
                );
                events.extend(emitted);
            }
            assert_eq!(
                events,
                [(
                    "open".to_owned(),
                    json!({"scene":"motion","node":"child","kind":"click"})
                )],
                "app={app} {transform}"
            );
        }
    }
}

#[test]
fn crowded_fixed_cells_keep_their_width_in_both_hosts() {
    for template in [
        r#"tile: {widget:row, children:[], min_width:"= $item.w", max_width:"= $item.w", min_height:32, grow:"= $item.g", motion:false}"#,
        r#"tile: {widget:row, children:[action], min_width:80, grow:"= $item.g", motion:false}
action: {widget:button, label:OK, width:"= $item.w"}"#,
    ] {
        for grow in [0, 1] {
            let source = format!(
                r#"---
scene: 1
name: crowded
citizen: test
---
```mix
root: {{widget:list, flow:horizontal, row_height:32, gap:4, row:tile, rows:[{{id:a,w:240,g:0}},{{id:b,w:240,g:0}},{{id:c,w:80,g:{grow}}}]}}
{template}
```
"#
            );
            let (panel, _) = settle(&source);
            let mut inline = viu::view::SceneView::new(&source).unwrap();
            let ctx = egui::Context::default();
            for _ in 0..3 {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(400., 240.),
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        inline.show(ui);
                    },
                )
                .drop_without_applying_deltas();
            }
            for (item, left, width) in [("a", 0., 240.), ("b", 244., 240.), ("c", 488., 80.)] {
                let cell = panel.layout.instances["root"][item];
                let app = inline.geometry[&format!("{item}#tile")];
                assert_eq!(
                    (cell.left(), cell.width()),
                    (left, width),
                    "panel {template} grow={grow} {item}, app={app:?}"
                );
                assert_eq!(
                    (app.left(), app.width()),
                    (left, width),
                    "app {template} grow={grow} {item}"
                );
            }
        }
    }
}

#[test]
fn shared_children_and_children_on_a_label_fail_before_either_host() {
    let shared = CARD.replace("children:[label]", "children:[title]");
    let leaf = CARD.replace("text:Card", "text:Card, children:[label]");
    for (source, code) in [(shared, "multiple-parents"), (leaf, "unknown-port")] {
        let doc = scene::parse(&source).unwrap();
        let errors = scene::resolve(&doc).err().unwrap();
        assert!(errors.iter().any(|e| e.code == code), "{errors:?}");
        assert!(viu::view::SceneView::new(&source).is_err());
    }
}

fn secondary_on_more(source: &str, app: bool) -> RowEvents {
    secondary_at(source, app, None)
}

fn secondary_at(source: &str, app: bool, point: Option<egui::Pos2>) -> RowEvents {
    let ctx = egui::Context::default();
    let mut frame = row_pass(source, app, &ctx);
    frame(vec![]).0.drop_without_applying_deltas();
    let (out, _) = frame(vec![]);
    let pos = point.unwrap_or_else(|| label_centre(&out, "More"));
    out.drop_without_applying_deltas();
    let mut result = Vec::new();
    for pressed in [None, Some(true), Some(false)] {
        let event = match pressed {
            None => egui::Event::PointerMoved(pos),
            Some(pressed) => egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Secondary,
                modifiers: Default::default(),
            },
        };
        let (out, events) = frame(vec![event]);
        out.drop_without_applying_deltas();
        result.extend(events);
    }
    if app && toolkit::menu::is_open(&ctx) {
        for key in [egui::Key::ArrowDown, egui::Key::Enter] {
            let (out, events) = frame(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }]);
            out.drop_without_applying_deltas();
            result.extend(events);
        }
    }
    result
}

fn check_button_menu(app: bool) {
    let card = CARD
        .replace("on_click:card", "on_click:card, on_context:menu")
        .replace(
            "widget:row, children:[label], on_click:close",
            "widget:button, label:More, on_click:more",
        );
    for list in [false, true] {
        let source = if list {
            card.replace("widget:column, children:[outer]", "widget:list, row:outer, rows:[{id:one}], on_context:listmenu, scroll:false, row_height:44")
        } else {
            card.clone()
        };
        for (scene, expected, owner) in [
            (
                source.replace("on_click:more", "on_click:more, on_context:options"),
                "options",
                "inner",
            ),
            (source.clone(), "menu", "outer"),
            (source.replace(", on_context:menu", ""), "listmenu", "root"),
        ] {
            let events = secondary_on_more(&scene, app);
            if !list && expected == "listmenu" {
                assert!(events.is_empty());
                continue;
            }
            assert_eq!(
                events.len(),
                1,
                "app={app} list={list} expected={expected} {events:?}"
            );
            assert_eq!(events[0].0, expected);
            assert_eq!(events[0].1["node"], owner);
            if list {
                assert_eq!(events[0].1["item"]["id"], "one");
            }
        }
    }
}

#[test]
fn app_button_uses_nearest_menu() {
    check_button_menu(true);
}

#[test]
fn shell_button_uses_nearest_menu() {
    check_button_menu(false);
}

fn check_outer_menu(app: bool) {
    let source = r#"---
scene: 1
name: button-menu
citizen: test
---
```mix
root: {widget:list, rows:[{id:one, entries:[{id:open}]}], row:group, row_height:48, scroll:false, on_context:listmenu}
group: {widget:row, children:[actions], on_context:menu, motion:false}
actions: {widget:list, rows:"= $item.entries", row:tile, row_height:36, scroll:false}
tile: {widget:row, children:[button], height:36, motion:false}
button: {widget:button, label:More, on_click:more}
```
"#;
    let events = secondary_on_more(source, app);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].0, "menu");
    assert_eq!(events[0].1["node"], "group");
    assert_eq!(events[0].1["item"]["id"], "one");
    assert!(events[0].1.get("ancestors").is_none());
}

#[test]
fn app_button_reaches_outer_item_menu() {
    check_outer_menu(true);
}

#[test]
fn shell_button_reaches_outer_item_menu() {
    check_outer_menu(false);
}

fn menu_scene(template: &str, action: &str) -> String {
    format!(
        r#"---
scene: 1
name: root-menu
citizen: test
---
```mix
root: {{widget:list, rows:[{{id:one,name:First}}], row:tile, row_height:96, scroll:false, {action}}}
tile: {template}
```
"#
    )
}

#[test]
fn grid_template_is_refused_before_either_host() {
    let source = menu_scene(
        "{widget:grid, columns:1, children:[child]}\nchild: {widget:text, text:More}",
        "on_context:menu",
    );
    let errors = scene::resolve(&scene::parse(&source).unwrap())
        .err()
        .unwrap();
    assert!(
        errors.iter().any(|e| e.code == "invalid-template"),
        "{errors:?}"
    );
    assert!(viu::view::SceneView::new(&source).is_err());
}

fn check_template_menus(app: bool, child: &str) {
    let mut failures = Vec::new();
    for root in [
        "{widget:row, packing:toolbar, children:[child]}",
        "{widget:row, bar:tools, children:[child]}",
        "{widget:row, bar:options, children:[child]}",
        "{widget:column, group_title:Group, children:[child]}",
        "{widget:column, scroll:true, scroll_key:body, children:[child]}",
        "{widget:list, row:inner, rows:[{id:two}], row_height:48, scroll:false}\ninner: {widget:row, children:[child]}",
    ] {
        for (port, command) in [
            ("on_context:menu", "menu"),
            ("context_menu:[{id:choose,label:Choose}]", "choose"),
        ] {
            let source = menu_scene(&format!("{root}\nchild: {{{child}}}"), port);
            let events = secondary_on_more(&source, app);
            if events.len() != 1
                || events[0].0 != command
                || events[0].1["node"] != "root"
                || events[0].1["item"] != json!({"id":"one","name":"First"})
            {
                failures.push(format!("{root} {port}: {events:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn app_special_roots_keep_item_over_button() {
    check_template_menus(true, "widget:button, label:More, on_click:more");
}

#[test]
fn shell_special_roots_keep_item_over_button() {
    check_template_menus(false, "widget:button, label:More, on_click:more");
}

#[test]
fn app_special_roots_keep_item_over_label() {
    check_template_menus(true, "widget:text, text:More");
}

#[test]
fn shell_special_roots_keep_item_over_label() {
    check_template_menus(false, "widget:text, text:More");
}

#[test]
fn leaf_template_context_keeps_item_in_both_hosts() {
    for template in [
        "{widget:text, text:More}",
        "{widget:image, src:\"icon:palette\", w:32, h:32}",
        "{widget:spacer, size:32}",
    ] {
        let source = menu_scene(template, "on_context:menu");
        for app in [false, true] {
            let events = secondary_at(&source, app, Some(egui::pos2(6., 6.)));
            assert_eq!(events.len(), 1, "{template} app={app}");
            assert_eq!(events[0].0, "menu");
            assert_eq!(events[0].1["item"]["id"], "one", "{template} app={app}");
        }
    }
}

#[test]
fn control_template_context_keeps_item_where_rendered() {
    let source = menu_scene(
        "{widget:control, definition:{id:tile, kind:button, label:More, initial:\"\", properties:{text:More}}}",
        "on_context:menu",
    );
    let (scene, _) = settle(&source);
    assert!(!scene.layout.placed.iter().any(|p| p.cell));
    let events = secondary_on_more(&source, true);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "menu");
    assert_eq!(events[0].1["item"]["id"], "one");
}

#[test]
fn toolbar_secondary_release_never_targets_a_replacement_in_either_host() {
    let source = menu_scene(
        "{widget:row, packing:toolbar, children:[child]}\nchild: {widget:text, text:More}",
        "on_context:menu",
    );
    let next = source.replace("id:one", "id:two");
    for app in [false, true] {
        let ctx = egui::Context::default();
        let mut frame = row_pass(&source, app, &ctx);
        frame(vec![]).0.drop_without_applying_deltas();
        let (out, _) = frame(vec![]);
        let pos = label_centre(&out, "More");
        out.drop_without_applying_deltas();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Secondary,
            modifiers: Default::default(),
        };
        frame(vec![egui::Event::PointerMoved(pos), button(true)])
            .0
            .drop_without_applying_deltas();
        drop(frame);
        let mut replaced = row_pass(&next, app, &ctx);
        replaced(vec![]).0.drop_without_applying_deltas();
        let (out, events) = replaced(vec![button(false)]);
        out.drop_without_applying_deltas();
        assert!(
            events.iter().all(|(_, body)| body.get("item").is_none()),
            "{events:?}"
        );
    }
}

fn hover_child(app: bool, list: bool) {
    let source = CARD
        .replace(
            "on_click:card",
            "on_click:card, on_hover:outer_in, on_leave:outer_out",
        )
        .replace("on_click:close", "on_hover:inner_in, on_leave:inner_out");
    let source = if list {
        source.replace(
            "widget:column, children:[outer]",
            "widget:list, row:outer, rows:[{id:one}], on_click:pick, scroll:false, row_height:44",
        )
    } else {
        source
    };
    let ctx = egui::Context::default();
    let mut frame = row_pass(&source, app, &ctx);
    frame(vec![]).0.drop_without_applying_deltas();
    let (out, _) = frame(vec![]);
    let outer = label_centre(&out, "Card");
    let inner = label_centre(&out, "Close");
    out.drop_without_applying_deltas();
    let mut commands = Vec::new();
    for event in [
        egui::Event::PointerMoved(outer),
        egui::Event::PointerMoved(inner),
        primary(inner, true),
        primary(inner, false),
        egui::Event::PointerMoved(outer),
        egui::Event::PointerMoved(egui::pos2(350., 200.)),
    ] {
        let (out, events) = frame(vec![event]);
        out.drop_without_applying_deltas();
        commands.extend(events.into_iter().map(|(command, _)| command));
    }
    assert_eq!(
        commands,
        ["outer_in", "inner_in", "card", "inner_out", "outer_out"]
    );
}

#[test]
fn app_hover_child_keeps_parent_click() {
    hover_child(true, false);
}

#[test]
fn shell_hover_child_keeps_parent_click() {
    hover_child(false, false);
}

#[test]
fn list_hover_child_keeps_parent_click_in_both_hosts() {
    hover_child(true, true);
    hover_child(false, true);
}

#[test]
fn hover_parent_keeps_plain_text_selection() {
    let source = CARD
        .replace("text:Card", "text:Selectable")
        .replace("on_click:card", "on_hover:seen");
    for app in [false, true] {
        assert_eq!(
            copy_selection(&source, app).as_deref(),
            app.then_some("Selectable")
        );
    }
}

#[test]
fn foreground_popup_covers_hover_in_both_hosts() {
    let source = CARD.replace(
        "on_click:card",
        "on_click:card, on_hover:arrive, on_leave:depart",
    );
    for app in [false, true] {
        let ctx = egui::Context::default();
        let open = std::cell::Cell::new(false);
        let id = egui::Id::unique("popup");
        let mut frame = row_pass_with_overlay(&source, app, &ctx, |ctx| {
            if open.get() {
                egui::Area::new(id)
                    .order(egui::Order::Foreground)
                    .fixed_pos(egui::Pos2::ZERO)
                    .show(ctx, |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.set_min_size(egui::vec2(250., 100.));
                            ui.label("Menu");
                        });
                    });
            }
        });
        frame(vec![]).0.drop_without_applying_deltas();
        let (out, _) = frame(vec![]);
        let pos = label_centre(&out, "Card");
        out.drop_without_applying_deltas();
        let mut commands = Vec::new();
        for visible in [false, true, true, true, false, false, false] {
            open.set(visible);
            let (out, events) = frame(vec![egui::Event::PointerMoved(pos)]);
            out.drop_without_applying_deltas();
            commands.extend(events.into_iter().map(|(cmd, _)| cmd));
            if commands.len() == 2 && visible {
                assert_eq!(ctx.layer_id_at(pos).unwrap().id, id);
            }
        }
        assert_eq!(commands, ["arrive", "depart", "arrive"], "app={app}");
    }
}
