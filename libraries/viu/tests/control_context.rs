// SPDX-License-Identifier: MIT OR Apache-2.0
use egui::{Context, Event, Key, Modifiers, RawInput, Rect, pos2, vec2};
use serde_json::{Value, json};
use viu::{view::SceneView, widgets::Widget};

fn scene() -> &'static str {
    "---
scene: 1
name: context-test
citizen: test
---
```mix
{root:{widget:\"control\",definition:'= $model.control',on_intent:\"acted\"}}
```
"
}

fn model(kind: &str, text: &str, context: Option<&str>) -> Value {
    let mut properties = json!({"rows":2,"text":"Act"});
    if let Some(context) = context {
        properties["context"] = json!(context);
    }
    if kind == "editor" {
        properties["submit_chord"] = json!("Shift+Enter");
        properties["max_rows"] = json!(8);
    }
    json!({"control":{"id":"root","kind":kind,"label":"Act","initial":text,"properties":properties}})
}

fn draw(ctx: &Context, view: &mut SceneView, events: Vec<Event>) -> Vec<Value> {
    let mut bodies = Vec::new();
    ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 450.0))),
            events,
            ..Default::default()
        },
        |ui| {
            for event in view.show(ui) {
                assert_eq!(event.command, "acted");
                bodies.push(event.body);
            }
        },
    )
    .drop_without_applying_deltas();
    bodies
}

fn key(key: Key, modifiers: Modifiers) -> Vec<Event> {
    let mut events = vec![Event::ModifiersChanged(modifiers)];
    events.extend([true, false].map(|pressed| Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    }));
    events
}

#[test]
fn context_tags_pointer_keyboard_accessibility_and_drive_intents() {
    let ctx = Context::default();
    toolkit::drive::install(&ctx, "context-test");
    ctx.enable_accesskit();
    let mut view = SceneView::with_model(scene(), model("button", "", Some("alpha"))).unwrap();
    draw(&ctx, &mut view, vec![]);
    let pos = view.geometry["root"].center();
    let click = |pressed| Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    draw(&ctx, &mut view, vec![Event::PointerMoved(pos), click(true)]);
    let a = draw(&ctx, &mut view, vec![click(false)]);
    assert_eq!(
        a,
        [json!({"id":"root","action":"activate","value":null,
        "scene":"context-test","node":"root","context":"alpha"})]
    );

    view.apply_model(model("button", "", Some("beta"))).unwrap();
    view.request_focus("root").unwrap();
    draw(&ctx, &mut view, vec![]);
    let b = draw(&ctx, &mut view, key(Key::Enter, Modifiers::NONE));
    assert_eq!(b[0]["context"], "beta");
    assert_eq!(a[0]["context"], "alpha");

    let id = ctx.memory(|m| m.focused()).unwrap();
    let accessible = Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::Click,
        target_node: id.accesskit_id(),
        target_tree: egui::accesskit::TreeId::ROOT,
        data: None,
    });
    assert_eq!(draw(&ctx, &mut view, vec![accessible]), b);

    let _ = toolkit::drive::logic(&ctx);
    assert!(toolkit::drive::request(&ctx, 1, "ui.click", &json!({"key":"root"})).is_none());
    let mut driven = Vec::new();
    for _ in 0..12 {
        driven.extend(draw(&ctx, &mut view, vec![]));
        let _ = toolkit::drive::logic(&ctx);
    }
    assert_eq!(driven, b);

    view.apply_model(model("button", "", None)).unwrap();
    let old = draw(&ctx, &mut view, key(Key::Enter, Modifiers::NONE));
    assert_eq!(
        old,
        [json!({"id":"root","action":"activate","value":null,
        "scene":"context-test","node":"root"})]
    );
}

#[test]
fn text_context_switch_discards_pending_edits_selection_and_undo() {
    for kind in ["editor", "multiline", "field"] {
        let ctx = Context::default();
        viu::appearance::install(&ctx);
        let mut view = SceneView::with_model(scene(), model(kind, "same", Some("a"))).unwrap();
        draw(&ctx, &mut view, vec![]);
        view.request_focus_value(&json!({"id":"root","selection":[0,4]}))
            .unwrap();
        draw(&ctx, &mut view, vec![]);
        let a = draw(&ctx, &mut view, vec![Event::Text("unacknowledged".into())]);
        assert_eq!(a[0]["value"], "unacknowledged");
        assert_eq!(a[0]["context"], "a");
        let focus = ctx.memory(|mem| mem.focused()).unwrap();

        for context in ["b", "a"] {
            view.apply_model(model(kind, "same", Some(context)))
                .unwrap();
            assert!(draw(&ctx, &mut view, vec![]).is_empty());
            assert_eq!(ctx.memory(|mem| mem.focused()), Some(focus));
            let state = egui::TextEdit::load_state(&ctx, focus).unwrap();
            let caret = state.cursor.char_range().unwrap();
            assert_eq!((caret.primary.index.0, caret.secondary.index.0), (4, 4));
            let undo = draw(
                &ctx,
                &mut view,
                key(Key::Z, Modifiers::CTRL.plus(Modifiers::COMMAND)),
            );
            assert!(undo.is_empty(), "{kind}: {undo:?}");
            let entered = draw(&ctx, &mut view, vec![Event::Text("!".into())]);
            assert_eq!(entered[0]["value"], "same!");
            assert_eq!(entered[0]["context"], context);
        }
        if kind == "editor" {
            let sent = draw(&ctx, &mut view, key(Key::Enter, Modifiers::SHIFT));
            assert_eq!(sent[0]["context"], "a");
            assert_eq!(sent[0]["value"], "same!");
            assert_eq!(sent[0]["action"], "submit");
        }
    }
}

#[test]
fn a_rows_context_resets_the_text_fields_in_it() {
    let model = |context: &str| {
        json!({"control":{"id":"root","kind":"widget-row","label":"Row","properties":{"context":context},
            "initial":{"left":[{"id":"note","kind":"field","label":"Note","initial":"same","properties":{}}],"right":[]}}})
    };
    let ctx = Context::default();
    viu::appearance::install(&ctx);
    let mut view = SceneView::with_model(scene(), model("a")).unwrap();
    draw(&ctx, &mut view, vec![]);
    let pos = view.geometry["note"].center();
    for pressed in [true, false] {
        let click = Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        draw(&ctx, &mut view, vec![Event::PointerMoved(pos), click]);
    }
    draw(&ctx, &mut view, key(Key::End, Modifiers::NONE));
    let typed = draw(&ctx, &mut view, vec![Event::Text(" one".into())]);
    assert_eq!(typed[0]["value"], "same one");
    assert_eq!(typed[0]["context"], "a");

    view.apply_model(model("b")).unwrap();
    draw(&ctx, &mut view, vec![]);
    let typed = draw(&ctx, &mut view, vec![Event::Text("!".into())]);
    assert_eq!(typed[0]["value"], "same!");
    assert_eq!(typed[0]["context"], "b");
}

#[test]
fn context_validation_counts_utf8_bytes() {
    for bad in [
        json!(null),
        json!(false),
        json!(1),
        json!(""),
        json!("é".repeat(65)),
    ] {
        let definition = model("button", "", Some("a"));
        let mut widget = definition["control"].clone();
        widget["properties"]["context"] = bad;
        assert!(
            Widget::decode(&widget)
                .unwrap_err()
                .contains("1 to 128 bytes")
        );
    }
    let limit = model("button", "", Some(&"é".repeat(64)));
    assert!(Widget::decode(&limit["control"]).is_ok());
}
