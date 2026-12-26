// SPDX-License-Identifier: MIT OR Apache-2.0
//! A key held on a scene toggle, a disclosure or a settings row sends one
//! change, not one at every auto-repeat.
use egui::{Event, Key, Modifiers};
use egui_kittest::{Harness, kittest::Queryable};
use serde_json::{Value, json};
use viu::widgets::{Intent, Widget, Widgets};

struct Fixture {
    widgets: Widgets,
    widget: Widget,
    events: Vec<Intent>,
}

fn harness(widget: Widget) -> Harness<'static, Fixture> {
    let mut h = Harness::builder()
        .with_size(egui::vec2(700.0, 400.0))
        // The settings browser's search box has no accessible name yet.
        .with_accessibility_check(false)
        .with_context_setup(|ctx| {
            viu::appearance::install_theme(ctx, &toolkit::Theme::embedded()).unwrap();
        })
        .build_ui_state(
            |ui, s: &mut Fixture| {
                s.widgets.begin_frame();
                s.events
                    .extend(s.widgets.widget(ui, &s.widget, &json!({})));
                s.widgets.finish_frame().unwrap();
            },
            Fixture {
                widgets: Widgets::default(),
                widget,
                events: Vec::new(),
            },
        );
    h.run_steps(3);
    h
}

fn hold_space(h: &mut Harness<'_, Fixture>) {
    for pressed in [true, true, true, true, true, true, false] {
        h.event(Event::Key {
            key: Key::Space,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        h.run_steps(1);
    }
}

/// Tab to the only control, hold Space on it, and return what it sent.
fn held(widget: Widget, label: &str) -> Vec<Value> {
    let mut h = harness(widget);
    h.get_by_label(label).focus();
    h.run_steps(2);
    h.state_mut().events.clear();
    hold_space(&mut h);
    h.state()
        .events
        .iter()
        .map(|event| event.value.clone())
        .collect()
}

#[test]
fn a_held_key_sends_one_change_from_each_kind_of_toggle() {
    for (kind, style) in [
        ("checkbox", ""),
        ("toggle", ""),
        ("toggle", "gold"),
        ("toggle", "selectable"),
    ] {
        let mut widget = Widget::new("wrap", kind, "", json!(false));
        widget.properties = json!({"text":"Word wrap","style":style});
        assert_eq!(held(widget, "Word wrap"), [json!(true)], "{kind} {style}");
    }
}

#[test]
fn a_held_key_opens_a_disclosure_once() {
    let mut widget = Widget::new("more", "collapse", "", json!(false));
    widget.properties = json!({"text":"Details","body":"Text"});
    assert_eq!(held(widget, "> Details"), [json!(true)]);
}

#[test]
fn a_held_key_makes_one_edit_of_a_settings_row() {
    let widget = Widget::new(
        "browser",
        "settings-browser",
        "",
        json!({
            "title":"Settings","pages":[{"id":"page","title":"Page"}],
            "sections":[{"rows":[{"id":"toggle","title":"Enabled","kind":"toggle","value":false}]}]
        }),
    );
    let mut h = harness(widget);
    h.get_by_role(egui::accesskit::Role::Switch).focus();
    h.run_steps(2);
    h.state_mut().events.clear();
    hold_space(&mut h);
    let edits: Vec<_> = h
        .state()
        .events
        .iter()
        .filter(|event| event.action == "edit")
        .map(|event| event.value.clone())
        .collect();
    assert_eq!(edits, [json!({"row":"toggle","value":true})]);
}
