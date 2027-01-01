// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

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
    let ctx = egui::Context::default();
    let mut frame = row_pass(source, app, &ctx);
    frame(vec![]).0.drop_without_applying_deltas();
    let (out, _) = frame(vec![]);
    let pos = label_centre(&out, "More");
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

fn hover_child(app: bool) {
    let source = CARD
        .replace(
            "on_click:card",
            "on_click:card, on_hover:outer_in, on_leave:outer_out",
        )
        .replace("on_click:close", "on_hover:inner_in, on_leave:inner_out");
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
    let mut expected = vec!["outer_in", "inner_in", "inner_out", "outer_out"];
    if app {
        // The app gives the parent the click. The shell consumes it on the child.
        expected.insert(2, "card");
    }
    assert_eq!(commands, expected);
}

#[test]
fn app_hover_child_keeps_parent_click() {
    hover_child(true);
}

#[test]
fn shell_hover_child_hears_enter_and_leave() {
    hover_child(false);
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
