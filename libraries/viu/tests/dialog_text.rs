// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::json;
use viu::widgets::{Widget, Widgets};

fn key(key: egui::Key) -> Vec<egui::Event> {
    [true, false]
        .into_iter()
        .map(|pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        })
        .collect()
}

fn frame(
    ctx: &egui::Context,
    widgets: &mut Widgets,
    widget: &Widget,
    input: Vec<egui::Event>,
) -> Vec<viu::widgets::Intent> {
    let mut events = Vec::new();
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            events: input,
            ..Default::default()
        },
        |ui| {
            widgets.begin_frame();
            events = widgets.widget(ui, widget, &json!({}));
        },
    )
    .drop_without_applying_deltas();
    events
}

#[test]
fn dialog_owns_text_focus_choices_required_and_instances() {
    for presentation in ["", "form"] {
        let ctx = egui::Context::default();
        let mut widgets = Widgets::default();
        let mut widget = Widget::new(
            "dialog",
            "dialog-form",
            "",
            json!({"open":true,"title":"Name","body":"","instance":1,"field":"prefill","field_fill":true,"choices":[{"id":"ok","label":"OK","default":true,"enabled":true},{"id":"cancel","label":"Cancel","cancel":true,"enabled":true}]}),
        );
        widget.properties = json!({"style":"gold","presentation":presentation,"required":true});
        for _ in 0..3 {
            frame(&ctx, &mut widgets, &widget, vec![]);
        }
        assert!(ctx.memory(|m| m.focused().is_some()), "focus on open");
        assert!(
            frame(
                &ctx,
                &mut widgets,
                &widget,
                vec![egui::Event::Text("typed".into())]
            )
            .is_empty()
        );
        widget.initial["field"] = json!("rerender");
        frame(&ctx, &mut widgets, &widget, vec![]);
        let answer = frame(&ctx, &mut widgets, &widget, key(egui::Key::Enter));
        assert_eq!(answer.len(), 1, "{answer:?}");
        assert_eq!(answer[0].value["value"], "typed");
        frame(&ctx, &mut widgets, &widget, vec![]);
        let cancel = frame(&ctx, &mut widgets, &widget, key(egui::Key::Escape));
        assert_eq!(cancel.len(), 1);
        assert!(cancel[0].value.get("value").is_none());
        assert!(cancel[0].value.get("field").is_none());
        widget.initial["instance"] = json!(2);
        widget.initial["field"] = json!("   ");
        for _ in 0..3 {
            frame(&ctx, &mut widgets, &widget, vec![]);
        }
        assert!(frame(&ctx, &mut widgets, &widget, key(egui::Key::Enter)).is_empty());
        widget.initial["instance"] = json!(3);
        widget.initial["field"] = json!("new instance");
        for _ in 0..3 {
            frame(&ctx, &mut widgets, &widget, vec![]);
        }
        let answer = frame(&ctx, &mut widgets, &widget, key(egui::Key::Enter));
        assert_eq!(answer[0].value["value"], "new instance");
    }
}

#[test]
fn dialog_typing_emits_no_bus_messages() {
    let broker = test_broker::Broker::start();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        use bus::native_client::NodedClient;
        let observer = NodedClient::connect("dialog-observer", &broker.url).await.unwrap();
        observer.call("noded", "noded.observe.start", json!({"filter":{"commands":["dialog.edit"]},"body":"none","capacity":128})).await.unwrap();
        let mut incoming = observer.incoming_async().await.unwrap();
        let sender = NodedClient::connect("dialog-scene", &broker.url).await.unwrap();
        let ctx = egui::Context::default();
        let mut widgets = Widgets::default();
        let mut widget = Widget::new("dialog", "dialog-form", "", json!({"open":true,"title":"Name","body":"","instance":1,"field":"","field_fill":true,"choices":[{"id":"ok","label":"OK","default":true,"enabled":true}]}));
        widget.properties = json!({"style":"gold"});
        let mut edits = 0;
        for frame in 0..23 {
            let mut events = Vec::new();
            ctx.run_ui(egui::RawInput {screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(800.0,600.0))),events:if frame>=3 {vec![egui::Event::Text("x".into())]}else{vec![]},..Default::default()}, |ui| {
                widgets.begin_frame();
                events = widgets.widget(ui, &widget, &json!({}));
            }).drop_without_applying_deltas();
            for intent in events {
                assert_eq!(intent.action, "edit");
                edits += 1;
                // The scene host forwards intents to the owning citizen; the
                // app host instead calls Runtime::event_with_headers locally.
                let event = viu::view::Event::from_intent("dialog.edit", "fixture", intent);
                sender.call("noded", &event.command, event.body).await.ok();
            }
        }
        let mut messages = 0;
        while let Ok(Some(event)) = tokio::time::timeout(std::time::Duration::from_millis(100), incoming.recv()).await {
            let metadata: serde_json::Value = serde_json::from_str(&event.body).unwrap();
            if metadata["command"] == "dialog.edit" { messages += 1; }
        }
        println!("20 characters: app edit events={edits}; scene noded metadata rows={messages}");
        assert_eq!(edits, 0);
        assert_eq!(messages, 0);
        let accepted = frame(&ctx, &mut widgets, &widget, key(egui::Key::Enter));
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].value["value"], "x".repeat(20), "the measured keystrokes must actually edit the field");
    });
}
