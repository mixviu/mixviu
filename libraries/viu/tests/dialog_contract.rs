// SPDX-License-Identifier: MIT OR Apache-2.0
//! Dialog contract tests address fields and choices by accessible name.
use egui::{Event, Key, Modifiers};
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
use serde_json::{Value, json};
use viu::widgets::{Intent, Widget, Widgets};

struct Fixture {
    widgets: Widgets,
    widget: Widget,
    visible: bool,
    events: Vec<Intent>,
}

fn fixture(
    style: &str,
    presentation: &str,
    field: Value,
    choices: Value,
) -> Harness<'static, Fixture> {
    let mut widget = Widget::new(
        "dialog",
        "dialog-form",
        "",
        json!({
            "open":false,"instance":1,"title":"Edit item","body":"","field_label":"Name","field":field,"choices":choices
        }),
    );
    widget.properties = json!({"style":style,"presentation":presentation});
    let mut h = Harness::builder()
        .with_size(egui::vec2(800.0, 600.0))
        // The look a window has: egui's own scroll bars take no room.
        .with_context_setup(|ctx| {
            viu::appearance::install_theme(ctx, &toolkit::Theme::embedded()).unwrap();
        })
        .build_ui_state(
            |ui, s: &mut Fixture| {
                ui.add(toolkit::button::PushButton::secondary("Open dialog"));
                s.widgets.begin_frame();
                if s.visible {
                    s.events.extend(s.widgets.widget(ui, &s.widget, &json!({})));
                }
                s.widgets.finish_frame().unwrap();
            },
            Fixture {
                widgets: Widgets::default(),
                widget,
                visible: true,
                events: Vec::new(),
            },
        );
    h.run_steps(3);
    h.get_by_label("Open dialog").focus();
    h.run_steps(2);
    h.state_mut().widget.initial["open"] = json!(true);
    h.run_steps(3);
    h
}

fn choices() -> Value {
    json!([{ "id":"save","label":"Save","default":true,"enabled":true },
        {"id":"cancel","label":"Cancel","cancel":true,"enabled":true}])
}

#[test]
fn selectable_items_answer_with_only_the_chosen_id_and_instance() {
    let mut h = fixture("gold", "", json!("seed"), json!([]));
    h.state_mut().widget.initial["row_layout"] = json!("selectable");
    h.state_mut().widget.initial["items"] = json!([
        {"label":"Archive","choices":[{"id":"archive","label":"Archive","enabled":true}]},
        {"label":"Inbox","choices":[{"id":"inbox","label":"Inbox","enabled":true}]}
    ]);
    h.run_steps(3);
    let at = h.state().widgets.geometry["dialog.choice.inbox"].center();
    h.hover_at(at);
    h.drag_at(at);
    h.drop_at(at);
    h.run_steps(2);
    assert_eq!(h.state().events.len(), 1);
    let answer = &h.state().events[0];
    assert_eq!(answer.action, "answer");
    assert_eq!(answer.value, json!({"choice":"inbox","instance":1}));
}

#[test]
fn inline_and_grid_items_answer_with_the_local_field() {
    for layout in [Some("inline"), None] {
        let mut h = fixture("gold", "", json!("seed"), json!([]));
        if let Some(layout) = layout {
            h.state_mut().widget.initial["row_layout"] = json!(layout);
        }
        h.state_mut().widget.initial["items"] = json!([
            {"label":"Document","choices":[{"id":"open","label":"Open","enabled":true}]}
        ]);
        h.event(Event::Text("typed".into()));
        h.run_steps(3);
        h.get_by_label("Open").click();
        h.run_steps(2);
        let [answer] = h.state().events.as_slice() else {
            panic!("expected one answer");
        };
        assert_eq!(answer.action, "answer");
        assert_eq!(
            answer.value,
            json!({"choice":"open","field":"typed","instance":1})
        );
    }
}

fn wheel_down(h: &mut Harness<'static, Fixture>, at: egui::Pos2) {
    h.hover_at(at);
    h.event(Event::MouseWheel {
        source: egui::MouseWheelSource::Unknown,
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -9000.0),
        phase: egui::TouchPhase::Move,
        modifiers: Modifiers::NONE,
    });
    h.run_steps(90);
}

fn reopen(h: &mut Harness<'static, Fixture>) {
    h.state_mut().widget.initial["open"] = json!(false);
    h.run_steps(3);
    h.state_mut().widget.initial["open"] = json!(true);
    h.run_steps(4);
}

#[test]
fn a_long_list_of_items_scrolls_above_the_buttons_and_opens_at_its_top() {
    for layout in ["inline", "selectable", "grid"] {
        let mut h = fixture("gold", "", Value::Null, choices());
        h.state_mut().widget.initial["row_layout"] = json!(layout);
        h.state_mut().widget.initial["items"] = (0..60)
            .map(|i| {
                json!({"label":format!("Item {i}"),"choices":[
                    {"id":format!("open-{i}"),"label":format!("Open {i}"),"enabled":true}]})
            })
            .collect();
        h.run_steps(4);
        let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let save = h.get_by_label("Save").rect();
        assert!(window.contains_rect(save), "{layout}: {save:?}");
        let row = h.state().widgets.geometry["dialog.choice.open-3"];
        wheel_down(&mut h, row.center());
        let last = h.state().widgets.geometry["dialog.choice.open-59"];
        assert!(
            last.bottom() <= save.top(),
            "{layout}: {last:?} under {save:?}"
        );
        assert_eq!(h.get_by_label("Save").rect(), save, "{layout}");

        reopen(&mut h);
        // Opened at its full height, the dialog itself may sit elsewhere.
        let again = h.state().widgets.geometry["dialog.choice.open-3"];
        let moved = h.get_by_label("Save").rect().min - save.min;
        assert_eq!(again, row.translate(moved), "{layout}: not at its top");
    }
}

#[test]
fn the_wheel_scrolls_beside_short_rows_without_widening_the_dialog() {
    for layout in ["inline", "selectable", "grid"] {
        let mut h = fixture("gold", "", Value::Null, choices());
        h.state_mut().widget.initial["row_layout"] = json!(layout);
        h.state_mut().widget.initial["items"] = (0..60)
            .map(|i| {
                json!({"label":format!("Item {i}"),"choices":[
                    {"id":format!("open-{i}"),"label":"Open","enabled":true}]})
            })
            .collect();
        h.run_steps(4);
        let dialog = h.state().widgets.geometry["dialog"];
        assert_eq!(dialog.width(), 458.0, "{layout}: width on origin/main");
        let row = h.state().widgets.geometry["dialog.choice.open-3"];
        let at = egui::pos2(dialog.right() - 30.0, row.center().y);
        assert!(at.x > row.right() && dialog.contains(at), "{layout}");
        wheel_down(&mut h, at);
        let last = h.state().widgets.geometry["dialog.choice.open-59"];
        let save = h.get_by_label("Save").rect();
        assert!(
            last.bottom() <= save.top(),
            "{layout}: {last:?} below {save:?} in {dialog:?}"
        );
        let bar = h.get_by_role(egui::accesskit::Role::ScrollBar).rect();
        assert!(
            bar.left() > at.x && bar.right() <= dialog.right(),
            "{layout}: {bar:?}"
        );
    }
}

#[test]
fn a_dialog_without_buttons_gets_no_wider_when_it_scrolls() {
    let text = (0..60).map(|i| format!("Line {i}\n")).collect::<String>();
    for layout in ["inline", "selectable", "grid", "shortcuts"] {
        for body in ["", text.as_str()] {
            let mut h = fixture("gold", "", Value::Null, json!([]));
            let least = h.state().widgets.geometry["dialog"].width();
            h.state_mut().widget.initial["body"] = json!(body);
            if layout == "shortcuts" {
                h.state_mut().widget.initial["shortcuts"] = sixty_shortcuts();
            } else {
                h.state_mut().widget.initial["row_layout"] = json!(layout);
                h.state_mut().widget.initial["items"] = (0..60)
                    .map(|i| {
                        json!({"label":format!("Item {i}"),"choices":[
                            {"id":format!("open-{i}"),"label":"Open","enabled":true}]})
                    })
                    .collect();
            }
            for step in 0..6 {
                h.run_steps(1);
                assert_eq!(
                    h.state().widgets.geometry["dialog"].width(),
                    least,
                    "{layout}, {} bytes of text, step {step}",
                    body.len()
                );
            }
        }
    }
}

#[test]
fn the_bar_of_a_list_stays_clear_of_the_bar_of_the_text_above_it() {
    let lines = (0..60).map(|i| format!("Line {i}\n")).collect::<String>();
    for layout in ["selectable", "grid", "shortcuts"] {
        // Wide text makes the dialog wider than its least width.
        for first in ["Short".to_owned(), "Wide text ".repeat(30)] {
            let mut h = fixture("gold", "", Value::Null, json!([]));
            assert!(h.ctx.global_style().spacing.scroll.allocated_width() > 0.0);
            h.state_mut().widget.initial["body"] = json!(format!("{first}\n{lines}"));
            if layout == "shortcuts" {
                h.state_mut().widget.initial["shortcuts"] = sixty_shortcuts();
            } else {
                h.state_mut().widget.initial["row_layout"] = json!(layout);
                h.state_mut().widget.initial["items"] = (0..60)
                    .map(|i| {
                        json!({"label":format!("Item {i}"),"choices":[
                            {"id":format!("open-{i}"),"label":"Open","enabled":true}]})
                    })
                    .collect();
            }
            h.run_steps(6);
            let dialog = h.state().widgets.geometry["dialog"];
            wheel_down(&mut h, dialog.center());
            let mut bars = h
                .get_all_by_role(egui::accesskit::Role::ScrollBar)
                .map(|bar| bar.rect())
                .collect::<Vec<_>>();
            bars.sort_by(|a, b| a.height().total_cmp(&b.height()));
            // The list's bar is the shorter one.
            let [list, body] = bars[..] else {
                panic!("{layout}: expected two bars, got {bars:?}");
            };
            assert!(
                list.right() <= body.left() && body.right() <= dialog.right(),
                "{layout}: {list:?} over {body:?} in {dialog:?}"
            );
        }
    }
}

#[test]
fn a_list_below_more_text_than_fits_can_still_be_reached() {
    let text = (0..60).map(|i| format!("Line {i}\n")).collect::<String>();
    for layout in ["inline", "selectable", "grid", "shortcuts"] {
        let mut h = fixture("gold", "", Value::Null, choices());
        h.state_mut().widget.initial["body"] = json!(text);
        if layout == "shortcuts" {
            h.state_mut().widget.initial["shortcuts"] = sixty_shortcuts();
        } else {
            h.state_mut().widget.initial["row_layout"] = json!(layout);
            h.state_mut().widget.initial["items"] = (0..60)
                .map(|i| {
                    json!({"label":format!("Item {i}"),"choices":[
                        {"id":format!("open-{i}"),"label":"Open","enabled":true}]})
                })
                .collect();
        }
        let row = |h: &Harness<'static, Fixture>, i: usize| {
            if layout == "shortcuts" {
                h.get_by_label(&format!("Command {i}")).rect()
            } else {
                h.state().widgets.geometry[&format!("dialog.choice.open-{i}")]
            }
        };
        h.run_steps(4);
        let save = h.get_by_label("Save").rect();
        let dialog = h.state().widgets.geometry["dialog"];
        // Over the text the wheel brings up the list, then over the list its rows.
        wheel_down(&mut h, dialog.center());
        if layout != "inline" {
            let first = row(&h, 0);
            assert!(
                first.bottom() <= save.top(),
                "{layout}: {first:?} below {save:?}"
            );
            wheel_down(&mut h, first.center());
        }
        let last = row(&h, 59);
        assert!(
            last.bottom() <= save.top(),
            "{layout}: {last:?} below {save:?}"
        );
        assert_eq!(h.get_by_label("Save").rect(), save, "{layout}");
    }
}

#[test]
fn a_short_dialog_keeps_the_footer_below_a_single_scrolling_list() {
    let mut h = fixture("gold", "", Value::Null, choices());
    h.set_size(egui::vec2(800.0, 400.0));
    h.state_mut().widget.initial["items"] = (0..60)
        .map(|i| {
            json!({"label":format!("Item {i}"),"choices":[
                {"id":format!("open-{i}"),"label":"Open","enabled":true}]})
        })
        .collect();
    h.state_mut().widget.initial["footer"] = json!("The end");
    reopen(&mut h);
    h.run_steps(4);
    let bars = h
        .query_all_by_role(egui::accesskit::Role::ScrollBar)
        .count();
    let row = h.state().widgets.geometry["dialog.choice.open-3"];
    let footer = h.get_by_label("The end").rect();
    let save_before = h.get_by_label("Save").rect();
    wheel_down(&mut h, row.center());
    let last = h.state().widgets.geometry["dialog.choice.open-59"];
    let save = h.get_by_label("Save").rect();
    let end = h.get_by_label("The end").rect();
    let dialog = h.state().widgets.geometry["dialog"];
    assert!(
        last.bottom() <= end.top() && end.bottom() <= save.top(),
        "last {last:?}, footer {end:?}, Save {save:?}, {bars} initial bars"
    );
    assert!(dialog.contains_rect(end));
    assert_eq!(save, save_before);
    assert_eq!(end, footer);
    assert_eq!(bars, 1);
    assert_eq!(
        h.query_all_by_role(egui::accesskit::Role::ScrollBar)
            .count(),
        1
    );
}

fn sixty_shortcuts() -> Value {
    (0..60_u8)
        .map(|i| {
            let modifier = ["ctrl", "alt", "ctrl+shift"][usize::from(i / 26)];
            let key = char::from(b'A' + i % 26);
            json!({"id":format!("command-{i}"),"label":format!("Command {i}"),
                "enabled":true,"keys":[format!("{modifier}+{key}")]})
        })
        .collect()
}

#[test]
fn the_wheel_scrolls_beside_a_shortcut_list_without_widening_the_dialog() {
    let mut h = fixture("gold", "", Value::Null, choices());
    let width = h.state().widgets.geometry["dialog"].width();
    h.state_mut().widget.initial["shortcuts"] = sixty_shortcuts();
    h.run_steps(4);
    let dialog = h.state().widgets.geometry["dialog"];
    assert_eq!(dialog.width(), width);
    let row = h.get_by_label("Command 3").rect();
    let at = egui::pos2(dialog.right() - 30.0, row.center().y);
    wheel_down(&mut h, at);
    let last = h.get_by_label("Command 59").rect();
    let save = h.get_by_label("Save").rect();
    assert!(last.bottom() <= save.top(), "{last:?} below {save:?}");
    let bar = h.get_by_role(egui::accesskit::Role::ScrollBar).rect();
    assert!(
        bar.left() > at.x && bar.right() <= dialog.right(),
        "{bar:?} in {dialog:?}"
    );
}

#[test]
fn a_short_dialog_keeps_the_footer_below_a_single_shortcut_list() {
    let mut h = fixture("gold", "", Value::Null, choices());
    h.set_size(egui::vec2(800.0, 400.0));
    h.state_mut().widget.initial["shortcuts"] = sixty_shortcuts();
    h.state_mut().widget.initial["footer"] = json!("The end");
    reopen(&mut h);
    h.run_steps(4);
    let bars = h
        .query_all_by_role(egui::accesskit::Role::ScrollBar)
        .count();
    let row = h.get_by_label("Command 3").rect();
    let footer = h.get_by_label("The end").rect();
    let save_before = h.get_by_label("Save").rect();
    wheel_down(&mut h, row.center());
    let last = h.get_by_label("Command 59").rect();
    let save = h.get_by_label("Save").rect();
    let dialog = h.state().widgets.geometry["dialog"];
    assert!(dialog.contains_rect(footer));
    assert_eq!(save, save_before);
    assert_eq!(bars, 1);
    assert_eq!(h.get_by_label("The end").rect(), footer);
    assert!(
        last.bottom() <= footer.top() && footer.bottom() <= save.top(),
        "last {last:?}, footer {footer:?}, Save {save:?}"
    );
    assert_eq!(
        h.query_all_by_role(egui::accesskit::Role::ScrollBar)
            .count(),
        1
    );
}

#[test]
fn a_shortcut_list_reopens_at_its_top() {
    let mut h = fixture("gold", "", Value::Null, choices());
    h.state_mut().widget.initial["shortcuts"] = sixty_shortcuts();
    h.run_steps(4);
    let row = h.get_by_label("Command 3").rect();
    let save = h.get_by_label("Save").rect();
    wheel_down(&mut h, row.center());
    let last = h.get_by_label("Command 59").rect();
    assert!(last.bottom() <= save.top(), "{last:?} below {save:?}");

    reopen(&mut h);
    let moved = h.get_by_label("Save").rect().min - save.min;
    assert_eq!(h.get_by_label("Command 3").rect(), row.translate(moved));
}

#[test]
fn a_field_stays_above_a_long_list_of_choices() {
    let list = (0..60)
        .map(|i| json!({"id":format!("c-{i}"),"label":format!("Command {i}"),"enabled":true}))
        .collect();
    let mut h = fixture("gold", "form", json!(""), list);
    h.state_mut().widget.initial["choice_layout"] = json!("list");
    h.run_steps(4);
    let field = h.state().widgets.geometry["dialog.field"];
    let row = h.state().widgets.geometry["dialog.choice.c-3"];
    wheel_down(&mut h, row.center());
    let last = h.state().widgets.geometry["dialog.choice.c-59"];
    assert!(last.bottom() <= 600.0, "{last:?}");
    assert_eq!(h.state().widgets.geometry["dialog.field"], field);

    reopen(&mut h);
    let again = h.state().widgets.geometry["dialog.choice.c-3"];
    let moved = h.state().widgets.geometry["dialog.field"].min - field.min;
    assert_eq!(again, row.translate(moved), "not at its top");
}

#[test]
fn a_long_grid_or_text_scrolls_in_one_place() {
    let rows: Value = (0..60)
        .map(|i| json!({"label":format!("Row {i}"),"shortcut":"F1"}))
        .collect();
    let lines = (0..60).map(|i| format!("Line {i}\n")).collect::<String>();
    for (key, value) in [("grid", rows), ("lines", json!(lines))] {
        let mut h = fixture("gold", "", Value::Null, choices());
        h.state_mut().widget.initial[key] = value;
        h.state_mut().widget.initial["footer"] = json!("The end");
        h.run_steps(4);
        let save = h.get_by_label("Save").rect();
        let below = h.get_by_label("The end").rect();
        assert!(below.top() > save.bottom(), "{key}: nothing to scroll");
        // Beside the short rows, not over them.
        let dialog = h.state().widgets.geometry["dialog"];
        wheel_down(&mut h, egui::pos2(dialog.right() - 30.0, 300.0));
        let end = h.get_by_label("The end").rect();
        assert!(end.bottom() <= save.top(), "{key}: {end:?} under {save:?}");
        assert_eq!(h.get_by_label("Save").rect(), save, "{key}");
    }
}

#[test]
fn the_page_keys_scroll_every_kind_of_long_dialog() {
    let items: Value = (0..60)
        .map(|i| {
            json!({"label":format!("Item {i}"),"choices":[
                {"id":format!("open-{i}"),"label":format!("Open {i}"),"enabled":true}]})
        })
        .collect();
    let grid: Value = (0..60)
        .map(|i| json!({"label":format!("Row {i}"),"shortcut":"F1"}))
        .collect();
    for (kind, layout, value, last) in [
        ("grid", "", grid, "Row 59"),
        ("shortcuts", "", sixty_shortcuts(), "Command 59"),
        ("items", "", items.clone(), "Item 59"),
        ("items", "inline", items.clone(), "Item 59"),
        ("items", "selectable", items, "Open 59"),
    ] {
        let when = format!("{kind} {layout}");
        let mut h = fixture("gold", "", Value::Null, choices());
        h.state_mut().widget.initial["row_layout"] = json!(layout);
        h.state_mut().widget.initial[kind] = value;
        h.run_steps(4);
        // The keyboard is on Save, as when a person opens the dialog.
        assert!(
            h.get_by_label("Save").accesskit_node().is_focused(),
            "{when}"
        );
        let save = h.get_by_label("Save").rect();
        let top = h.get_by_label(last).rect();
        assert!(top.top() > save.bottom(), "{when}: nothing to scroll");

        h.key_press(Key::PageDown);
        h.run_steps(3);
        let page = h.get_by_label(last).rect();
        assert!(page.top() < top.top(), "{when}: Page Down");
        h.key_press(Key::End);
        h.run_steps(3);
        let end = h.get_by_label(last).rect();
        assert!(end.bottom() <= save.top(), "{when}: {end:?} under {save:?}");
        h.key_press(Key::Home);
        h.run_steps(3);
        assert_eq!(h.get_by_label(last).rect(), top, "{when}: Home");
        assert!(h.state().events.is_empty(), "{when}: a key answered");
    }
}

#[test]
fn a_field_above_a_long_list_keeps_home_and_end() {
    let list = (0..60)
        .map(|i| json!({"id":format!("c-{i}"),"label":format!("Command {i}"),"enabled":true}))
        .collect();
    let mut h = fixture("gold", "form", json!(""), list);
    h.state_mut().widget.initial["choice_layout"] = json!("list");
    h.run_steps(4);
    for (key, scrolls) in [(Key::End, false), (Key::PageDown, true), (Key::Home, false)] {
        let before = h.state().widgets.geometry["dialog.choice.c-3"];
        h.key_press(key);
        h.run_steps(3);
        let after = h.state().widgets.geometry["dialog.choice.c-3"];
        assert_eq!(after != before, scrolls, "{key:?}");
    }
}

#[test]
fn default_item_grid_formats_shortcuts_and_keeps_unknown_text() {
    let mut h = fixture("gold", "", Value::Null, json!([]));
    h.state_mut().widget.initial["items"] = json!([
        {"label":"Save","shortcut":"ctrl+s","choices":[]},
        {"label":"Unknown","shortcut":"custom chord","choices":[]}
    ]);
    h.run_steps(3);
    let formatted = h
        .ctx
        .format_shortcut(&toolkit::keymap::parse_chord("ctrl+s").unwrap());
    assert_ne!(formatted, "ctrl+s");
    h.get_by_label(&formatted);
    h.get_by_label("custom chord");
}

#[test]
fn warning_errors_use_the_warning_colour() {
    let mut h = fixture("gold", "", Value::Null, choices());
    let message = "Identity could not be saved";
    h.state_mut().widget.initial["error"] = json!(message);
    for warning in [false, true] {
        h.state_mut().widget.initial["error_warning"] = json!(warning);
        h.run_steps(3);
        let style = h.ctx.global_style();
        let expected = if warning {
            style.visuals.warn_fg_color
        } else {
            style.visuals.error_fg_color
        };
        let shape = h
            .output()
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(shape) if shape.galley.job.text == message => Some(shape),
                _ => None,
            })
            .expect("dialog error label should be painted");
        assert!(
            shape
                .galley
                .job
                .sections
                .iter()
                .all(|s| s.format.color == expected)
        );
    }
}

#[test]
fn every_layout_names_the_field_keeps_local_edits_and_restores_the_opener() {
    for (style, presentation) in [("gold", ""), ("gold", "form"), ("", "")] {
        let mut h = fixture(style, presentation, json!("seed"), choices());
        assert!(
            h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Name")
                .is_focused()
        );
        h.event(Event::Text("typed".into()));
        h.run_steps(2);
        assert!(h.state().events.is_empty());
        h.state_mut().widget.initial["field"] = json!("stale echo");
        h.run_steps(2);
        h.key_press(Key::Enter);
        h.run_steps(2);
        assert_eq!(h.state().events.len(), 1);
        assert_eq!(h.state().events[0].value["value"], "typed");
        h.state_mut().widget.initial["open"] = json!(false);
        h.run_steps(2);
        assert!(h.get_by_label("Open dialog").is_focused());
    }
}

#[test]
fn initial_focus_is_once_per_instance_and_disappeared_overlays_restore_focus() {
    let mut h = fixture("gold", "", json!("seed"), choices());
    let field = h.ctx.memory(|m| m.focused()).unwrap();
    h.ctx.memory_mut(|m| m.surrender_focus(field));
    h.run_steps(3);
    assert!(
        !h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Name")
            .is_focused(),
        "empty focus is not an opening"
    );
    h.state_mut().widget.initial["instance"] = json!(2);
    h.state_mut().widget.initial["field"] = json!("new seed");
    h.run_steps(3);
    assert!(
        h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Name")
            .is_focused()
    );
    h.state_mut().visible = false;
    h.run_steps(2);
    assert!(h.get_by_label("Open dialog").is_focused());
}

#[test]
fn focus_ladder_prefers_default_then_first_safe_control() {
    let h = fixture("gold", "", Value::Null, choices());
    assert!(h.get_by_label("Save").is_focused());
    let h = fixture(
        "gold",
        "",
        Value::Null,
        json!([{ "id":"other","label":"Other","enabled":true }]),
    );
    assert!(h.get_by_label("Other").is_focused());
}

#[test]
fn a_suspended_dialog_defers_its_opening_focus_until_enabled() {
    let mut h = fixture("gold", "", json!("seed"), choices());
    h.state_mut().widget.initial["open"] = json!(false);
    h.run_steps(2);
    h.state_mut().widget.properties["enabled"] = json!(false);
    h.state_mut().widget.initial["instance"] = json!(2);
    h.state_mut().widget.initial["open"] = json!(true);
    h.run_steps(3);
    assert!(
        !h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Name")
            .is_focused()
    );
    h.state_mut().widget.properties["enabled"] = json!(true);
    h.run_steps(3);
    assert!(
        h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Name")
            .is_focused()
    );
}

#[test]
fn local_and_app_refusals_disable_default_with_an_accessible_reason() {
    let mut h = fixture("gold", "form", json!(""), choices());
    h.state_mut().widget.properties["required"] = json!(true);
    h.run_steps(2);
    assert!(h.get_by_label("Save").accesskit_node().is_disabled());
    assert_eq!(
        h.get_by_label("Save")
            .accesskit_node()
            .description()
            .as_deref(),
        Some("A value is required.")
    );
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert!(h.state().events.is_empty());
    h.state_mut().widget.properties["max_len"] = json!(2);
    h.event(Event::Text("éλx".into()));
    h.run_steps(2);
    assert!(h.get_by_label("Save").accesskit_node().is_disabled());
    assert_eq!(
        h.get_by_label("Save")
            .accesskit_node()
            .description()
            .as_deref(),
        Some("Use at most 2 characters.")
    );
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.event(Event::Text("éλ".into()));
    h.run_steps(2);
    assert!(!h.get_by_label("Save").accesskit_node().is_disabled());
    h.state_mut().widget.initial["field_error"] = json!("Already in use");
    h.run_steps(2);
    h.get_by_label("Already in use");
    assert_eq!(
        h.get_by_label("Save")
            .accesskit_node()
            .description()
            .as_deref(),
        Some("Already in use")
    );
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert!(h.state().events.is_empty());
    h.state_mut().widget.initial["field_error"] = json!("");
    h.run_steps(2);
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert_eq!(h.state().events[0].value["value"], "éλ");
}

#[test]
fn a_confirmation_is_centred_with_one_row_of_buttons_and_answers_keys() {
    for (key, answer) in [(Key::Enter, "accept"), (Key::Escape, "cancel")] {
        let mut h = fixture("gold", "", Value::Null, choices());
        let mut confirm = Widget::new("confirm", "dialog", "", json!(true));
        confirm.properties = json!({"text":"Open confirmation…","title":"Confirm","body":"Go on?"});
        h.state_mut().widget = confirm;
        h.run_steps(4);
        let accept = h.state().widgets.geometry["confirm.Accept"];
        let cancel = h.state().widgets.geometry["confirm.Cancel"];
        assert_eq!(accept.center().y, cancel.center().y, "one row");
        let title = h
            .get_by_role_and_label(egui::accesskit::Role::Label, "Confirm")
            .rect();
        let middle = (title.left() + accept.max.x.max(cancel.max.x)) / 2.0;
        assert!((middle - 400.0).abs() < 2.0, "{title:?} {accept:?}");
        assert!(title.top() > 100.0, "clear of the title bar: {title:?}");
        h.state_mut().events.clear();
        h.key_press(key);
        h.run_steps(2);
        let said: Vec<_> = h.state().events.iter().map(|e| e.action.as_str()).collect();
        assert_eq!(said, [answer]);
    }
}

#[test]
fn destructive_choices_never_accept_enter_but_can_be_clicked() {
    for list in [false, true] {
        let mut h = fixture(
            "gold",
            "",
            json!("seed"),
            json!([{ "id":"delete","label":"Delete","enabled":true,"default":true,"destructive":true }]),
        );
        if list {
            h.state_mut().widget.initial["choice_layout"] = json!("list");
            h.run_steps(2);
        }
        h.key_press(Key::Enter);
        h.run_steps(2);
        assert!(h.state().events.is_empty());
        h.get_by_label("Delete").focus();
        h.run_steps(2);
        h.key_press(Key::Enter);
        h.run_steps(2);
        assert!(
            h.state().events.is_empty(),
            "even an explicitly focused destructive choice ignores Enter"
        );
        h.get_by_label("Delete").click();
        h.run_steps(2);
        assert_eq!(h.state().events[0].value["choice"], "delete");
        assert_eq!(h.state().events[0].value["value"], "seed");
    }
}

#[test]
fn cancel_escape_and_close_omit_all_draft_values() {
    for cancel in ["button", "escape", "close"] {
        let mut h = fixture(
            "gold",
            "",
            json!("seed"),
            if cancel == "close" {
                json!([])
            } else {
                choices()
            },
        );
        h.event(Event::Text("private edit".into()));
        h.run_steps(2);
        if cancel == "button" {
            h.get_by_label("Cancel").click();
        } else {
            h.key_press(Key::Escape);
        }
        h.run_steps(2);
        let value = &h.state().events[0].value;
        assert!(
            value.get("field").is_none()
                && value.get("value").is_none()
                && value.get("fields").is_none()
        );
        assert_eq!(
            value["choice"],
            if cancel == "close" { "close" } else { "cancel" }
        );
    }
}

#[test]
fn multi_field_drafts_are_local_and_live_edits_require_opt_in() {
    let mut h = fixture("gold", "", Value::Null, choices());
    h.state_mut().widget.initial["instance"] = json!(2);
    h.state_mut().widget.initial["fields"] = json!([
        {"id":"name","label":"Full name","value":"","hint":"","enabled":true,"required":true},
        {"id":"email","label":"Email address","value":"seed@example.test","hint":"","enabled":true}
    ]);
    h.run_steps(3);
    assert!(
        h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Full name")
            .is_focused()
    );
    assert!(h.get_by_label("Save").accesskit_node().is_disabled());
    h.event(Event::Text("Typed".into()));
    h.run_steps(2);
    assert!(h.state().events.is_empty());
    assert!(!h.get_by_label("Save").accesskit_node().is_disabled());
    h.get_by_label("Save").click();
    h.run_steps(2);
    assert_eq!(h.state().events[0].value["fields"]["name"], "Typed");
    let mut h = fixture("gold", "", json!("seed"), choices());
    h.state_mut().widget.properties["live"] = json!(true);
    h.event(Event::Text("filter".into()));
    h.run_steps(2);
    assert_eq!(h.state().events[0].action, "edit");
    assert_eq!(h.state().events[0].value, "filter");
}
