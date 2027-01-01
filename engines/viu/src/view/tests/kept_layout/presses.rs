// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use egui::{Event, PointerButton, pos2, vec2};

const LIST: &str = "root:{widget:list,row:tile,rows:[{id:one},{id:two}],scroll:false,row_height:32,gap:16,on_click:pick,on_context:menu}
tile:{widget:row,children:[label],motion:false,height:32,min_width:120}
label:{widget:text,text:Item,motion:false}";
const CARD_ROW: &str =
    "root:{widget:row,children:[child],on_click:card,on_context:outer,motion:false}
child:{widget:row,children:[caption],motion:false,PORT}
caption:{widget:text,text:More}";
const NESTED: &str =
    "root:{widget:list,row:group,rows:[{id:one}],scroll:false,row_height:80,on_context:outer}
group:{widget:column,children:[actions],motion:false}
actions:{widget:list,row:tile,rows:[{id:sub}],scroll:false,row_height:36,PORT}
tile:{widget:row,children:[child],motion:false}
child:{widget:button,label:More,on_click:more}";

#[derive(Clone, Copy, PartialEq)]
enum At {
    Row,
    Gap,
    ToGap,
    Replace,
    Return,
    Label,
    Scroll,
    Popup,
    Overlap,
}

#[test]
fn press_owner_table() {
    use At::*;
    let mut failures = Vec::new();
    // Each expectation is command/node/item. A leading + means on press.
    for (name, body, at, primary, secondary) in [
        (
            "ordinary",
            LIST.into(),
            Row,
            "pick/root/one",
            "menu/root/one",
        ),
        ("replace", LIST.into(), Replace, "", ""),
        ("return", LIST.into(), Return, "", ""),
        (
            "replace-toolbar",
            LIST.replace("height:32,min_width:120", "packing:toolbar"),
            Replace,
            "",
            "",
        ),
        ("row-to-gap", LIST.into(), ToGap, "", ""),
        ("gap", LIST.into(), Gap, "", "menu/root/"),
        (
            "context",
            CARD_ROW.replace("PORT", "on_context:details"),
            Label,
            "card/root/",
            "details/child/",
        ),
        (
            "menu",
            CARD_ROW.replace("PORT", "context_menu:[{id:details,label:Details}]"),
            Label,
            "card/root/",
            "details/child/",
        ),
        (
            "hover",
            CARD_ROW.replace("PORT", "on_hover:over,on_leave:away"),
            Label,
            "card/root/",
            "outer/root/",
        ),
        (
            "button",
            CARD_ROW.replace(
                "widget:row,children:[caption],motion:false,PORT",
                "widget:button,label:More,on_click:more",
            ),
            Label,
            "more/child/",
            "outer/root/",
        ),
        (
            "button-menu",
            CARD_ROW.replace(
                "widget:row,children:[caption],motion:false,PORT",
                "widget:button,label:More,on_click:more,on_context:details",
            ),
            Label,
            "more/child/",
            "details/child/",
        ),
        (
            "button-down",
            CARD_ROW.replace(
                "widget:row,children:[caption],motion:false,PORT",
                "widget:button,label:More,on_click:more,activate_on_press:true",
            ),
            Label,
            "+more/child/",
            "outer/root/",
        ),
        (
            "row-down",
            LIST.replace("min_width:120", "min_width:120,activate_on_press:true"),
            Row,
            "+pick/root/one",
            "menu/root/one",
        ),
        (
            "inner-menu",
            NESTED.replace("PORT", "on_context:inner"),
            Label,
            "more/child/sub",
            "inner/actions/sub",
        ),
        (
            "outer-menu",
            NESTED.replace("PORT", "on_click:pick"),
            Label,
            "more/child/sub",
            "outer/root/one",
        ),
        (
            "scrolled",
            LIST.replace("scroll:false", "scroll:true")
                .replace("height:32", "height:340"),
            Scroll,
            "pick/root/one",
            "menu/root/one",
        ),
        ("popup", LIST.into(), Popup, "", ""),
        (
            "overlap-bar",
            LIST.replace("gap:16", "gap:0")
                .replace("height:32,min_width:120", "bar:options"),
            Overlap,
            "pick/root/two",
            "menu/root/two",
        ),
        (
            "overlap",
            LIST.replace("gap:16", "gap:0")
                .replace("row_height:32", "row_height:16")
                .replace("height:32,min_width:120", "height:16,min_width:120")
                .replace(
                    "widget:text,text:Item",
                    "widget:image,src:\"icon:palette\",w:32,h:32",
                ),
            Overlap,
            "pick/root/two",
            "menu/root/two",
        ),
    ] {
        let body = body.replace("rows:[{id:one},{id:two}]", "rows:\"= $model.rows\"");
        let source = format!(
            "---\nscene: 1\nname: press-table\ncitizen: test\nmodel: {{\"rows\":[{{\"id\":\"one\"}},{{\"id\":\"two\"}}]}}\n---\n```mix\n{body}\n```\n"
        );
        for app in [false, true] {
            for (button, expected) in [
                (PointerButton::Primary, primary),
                (PointerButton::Secondary, secondary),
            ] {
                let got = gesture(&source, app, at, button);
                let host = if app { "app" } else { "panel" };
                if got != expected {
                    failures.push(format!(
                        "{name} {host} {button:?} expected={expected:?} got={got:?}"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn gesture(source: &str, app: bool, at: At, button: PointerButton) -> String {
    let mut scene = SceneUi::new(content(source, None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    let mut view = viu::view::SceneView::new(source).unwrap();
    let mut result = Vec::new();
    let mut frame = |events: Vec<Event>, step: &str| {
        if step == "replace" || step == "restore" {
            let id = if step == "restore" { "one" } else { "new" };
            let next = source.replace("\"one\"", &format!("\"{id}\""));
            if app {
                view.apply_model(json!({"rows":[{"id":id},{"id":"two"}]}))
                    .unwrap();
            } else {
                scene.update(SceneMessage::Replace(content(&next, None, false)));
            }
        }
        let raw = egui::RawInput {
            events,
            screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(400., 240.))),
            ..Default::default()
        };
        let mut record = |cmd: &str, node: &str, item: &serde_json::Value| {
            if !matches!(cmd, "over" | "away") {
                let prefix = if step == "down" { "+" } else { "" };
                let id = item["id"].as_str().unwrap_or("");
                result.push(format!("{prefix}{cmd}/{node}/{id}"));
            }
        };
        let out = ctx.run_ui(raw, |ui| {
            if app {
                for event in view.show(ui) {
                    record(
                        &event.command,
                        event.body["node"].as_str().unwrap_or(""),
                        &event.body["item"],
                    );
                }
            } else {
                let mut emit = Vec::new();
                scene.show(ui, &mut emit);
                for message in &emit {
                    if let SceneMessage::Menu(route, _, entries) = message {
                        record(
                            entries[0].row().unwrap().id.as_deref().unwrap(),
                            &route.node,
                            route.item.as_ref().unwrap_or(&serde_json::Value::Null),
                        );
                    } else if let Some((_, cmd, body)) = event_of(message) {
                        record(cmd, body["node"].as_str().unwrap_or(""), &body["item"]);
                    }
                }
            }
            if at == At::Popup {
                egui::Area::new(egui::Id::unique("cover"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(pos2(0., 0.))
                    .show(ui.ctx(), |ui| {
                        egui::Frame::popup(ui.style())
                            .show(ui, |ui| ui.set_min_size(vec2(200., 100.)));
                    });
            }
        });
        let mut target = pos2(10., 10.);
        if step == "locate" {
            if at == At::Scroll {
                assert!(
                    if app {
                        view.geometry["one#tile"].top() < 0.
                    } else {
                        scene.scrolled("root") > 0.
                    },
                    "app={app}"
                );
            }
            if at == At::Label {
                target = label_centre(&out, "More");
            }
            if matches!(at, At::Gap | At::ToGap | At::Overlap) {
                let rect = if app {
                    view.geometry["one#tile"]
                } else {
                    scene.layout.instances["root"]["one"]
                };
                target.y = rect.bottom()
                    + match at {
                        At::Gap => 6.,
                        At::ToGap => -1.,
                        _ => 0.,
                    };
                if at == At::Overlap {
                    let second = if app {
                        view.geometry["two#tile"]
                    } else {
                        scene.layout.instances["root"]["two"]
                    };
                    assert!(
                        rect.is_positive()
                            && second.is_positive()
                            && rect.contains(target)
                            && second.contains(target)
                            && target.y < 240.,
                        "app={app} {rect:?} {second:?} {target:?}"
                    );
                }
            }
        }
        out.drop_without_applying_deltas();
        target
    };
    for _ in 0..3 {
        frame(vec![], "");
    }
    if at == At::Scroll {
        frame(wheel_at(pos2(10., 10.), 48.), "");
        for _ in 0..10 {
            frame(vec![], "");
        }
    }
    let pos = frame(vec![], "locate");
    let edge = |pos, pressed| Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Default::default(),
    };
    frame(vec![Event::PointerMoved(pos)], "");
    frame(vec![edge(pos, true)], "down");
    if matches!(at, At::Replace | At::Return) {
        frame(vec![], "replace");
        if at == At::Return {
            frame(vec![], "restore");
        }
    }
    let end = if at == At::ToGap {
        pos + vec2(0., 2.)
    } else {
        pos
    };
    frame(vec![Event::PointerMoved(end), edge(end, false)], "up");
    if app && toolkit::menu::is_open(&ctx) {
        for key in [egui::Key::ArrowDown, egui::Key::Enter] {
            frame(
                vec![Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    physical_key: None,
                    modifiers: Default::default(),
                }],
                "menu",
            );
        }
    }
    result.join(",")
}

#[test]
fn settled_frames_do_no_press_work_in_either_host() {
    use viu::press::take_work;
    for app in [false, true] {
        let ctx = egui::Context::default();
        let mut frame = row_pass(CARD, app, &ctx);
        let mut pass = |events| frame(events).0.drop_without_applying_deltas();
        pass(vec![]);
        pass(vec![Event::PointerMoved(pos2(6., 6.))]);
        take_work();
        for _ in 0..4 {
            pass(vec![]);
            assert_eq!(take_work(), (0, 0));
        }
        for pressed in [true, false] {
            pass(vec![primary(pos2(6., 6.), pressed)]);
            let (hits, searches) = take_work();
            assert!(hits > 0);
            assert_eq!(searches, 1);
        }
        pass(vec![]);
        assert_eq!(take_work(), (0, 0));
    }
}

#[test]
fn overlapping_cells_match_each_button_independently() {
    use PointerButton::{Primary, Secondary};
    let source = format!("---\nscene: 1\nname: stacked\ncitizen: test\n---\n```mix\n{LIST}\n```\n");
    let scene = content(&source, None, false);
    let ctx = egui::Context::default();
    let mut presses = viu::press::Presses::default();
    let mut pass = |events| {
        let mut fired = Vec::new();
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                presses.begin(ui);
                if presses.active() {
                    // Two 100 x 40 cells painted in the same layer, overlapping by 20.
                    for (id, y) in [("first", 0.), ("last", 20.)] {
                        let hit = presses.push(
                            None,
                            egui::Id::unique(id),
                            id,
                            &scene.tree.nodes["root"],
                            true,
                        );
                        presses.place(
                            hit,
                            ui,
                            egui::Rect::from_min_size(pos2(0., y), vec2(100., 40.)),
                        );
                    }
                    fired.extend(presses.finish(ui).into_iter().map(|a| a.target));
                }
            },
        )
        .drop_without_applying_deltas();
        fired
    };
    let edge = |button, pressed, y| Event::PointerButton {
        pos: pos2(10., y),
        button,
        pressed,
        modifiers: Default::default(),
    };
    pass(vec![]);
    assert!(pass(vec![edge(Primary, true, 19.)]).is_empty());
    assert!(pass(vec![edge(Secondary, true, 21.)]).is_empty());
    assert_eq!(pass(vec![edge(Secondary, false, 21.)]), ["last"]);
    assert_eq!(pass(vec![edge(Primary, false, 19.)]), ["first"]);
}
