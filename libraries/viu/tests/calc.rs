// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::{Value, json};
use std::{path::PathBuf, sync::{Arc, mpsc}, time::Duration};
use viu::{bundle::Bundle, runtime::{Completion, Runtime, Services}, view::SceneView};

fn completed(runtime: &mut Runtime, ready: &mpsc::Receiver<()>) -> Completion {
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let done = runtime.try_completion().unwrap();
    assert!(done.error.is_none(), "{:?}", done.error);
    done
}

#[test]
fn calculator_real_handlers_scene_and_keyboard() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
    let bundle = Bundle::load(&root, &[]).unwrap();
    assert_eq!(bundle.manifest.app_id.as_deref(), Some("mixviu.calc"));
    let (tx, ready) = mpsc::channel();
    let mut runtime = Runtime::with_services(8, Arc::new(move || { let _ = tx.send(()); }), None,
        Services { timers: Some(viu::timers::Timers::default()), ..Default::default() });
    runtime.load(bundle.program).unwrap();
    let first = completed(&mut runtime, &ready);
    let source = std::fs::read_to_string(root.join("scene.mix")).unwrap();
    let initial = first.model.unwrap();
    let mut document = scene::parse(&source).unwrap();
    document.model = Some(initial.clone());
    assert!(scene::lint(&document).is_empty(), "{:?}", scene::lint(&document));
    let mut view = SceneView::with_model(&source, initial).unwrap();
    let mut call = |command: &str, args: Value| {
        runtime.event(command.into(), args).unwrap();
        completed(&mut runtime, &ready)
    };
    let actions = call("calc.actions", json!({})).reply.unwrap();
    assert_eq!(actions.rc, 0);
    assert_eq!(actions.body["actions"].as_array().unwrap().len(), 4);
    for (args, expected) in [
        (json!({"expression":"0.1+0.2"}), "0.3"),
        (json!({"id":"calc.press","params":{"key":"="}}), "0.5"),
        (json!({"id":"calc.clear"}), "0"),
        (json!({"expression":"1/0"}), "Error"),
        (json!({"id":"calc.press","params":{"key":"7"}}), "7"),
    ] {
        let done = call("calc.execute", args);
        let reply = done.reply.unwrap();
        assert_eq!(reply.rc, 0);
        assert_eq!(reply.body["display"], expected);
        view.apply_model(done.model.unwrap()).unwrap();
    }
    let bad = call("calc.execute", json!({"expression":"1+"})).reply.unwrap();
    assert_ne!(bad.rc, 0);
    assert_eq!(call("calc.read", json!({})).reply.unwrap().body["display"], "7");
    call("calc.clear", json!({}));
    for key in [egui::Key::Num2, egui::Key::Plus, egui::Key::Num3, egui::Key::Enter] {
        let key = viu::input::key_name(key);
        let done = call("viu.key", json!({"key":key,"shift":false,"ctrl":false,"alt":false}));
        view.apply_model(done.model.unwrap()).unwrap();
    }
    assert_eq!(view.model()["display"], "5");
    let focused = call("viu.key", json!({"key":"Tab","shift":false})).model.unwrap();
    assert!(focused["keys"].as_object().unwrap().values().any(|key| key["focused"] == true));
    call("calc.key", json!({"node":"key-clear"}));
    call("calc.key", json!({"node":"key-9"}));
    assert_eq!(call("calc.read", json!({})).reply.unwrap().body["display"], "9");
    for mode in ["light", "dark"] {
        let model = call("viu.theme.changed", json!({"scheme":"studio","mode":mode})).model.unwrap();
        view.apply_model(model).unwrap();
        let ctx = egui::Context::default();
        viu::appearance::install(&ctx);
        viu::appearance::local_mode(&ctx, mode).unwrap();
        for _ in 0..3 {
            let _ = ctx.run_ui(egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(380., 520.))), ..Default::default() }, |ui| { view.show(ui); });
        }
        for id in ["key-0", "key-7", "key-equals", "display"] {
            assert!(view.geometry.contains_key(id), "missing {id}");
        }
        assert!(view.geometry["key-0"].width() > view.geometry["key-equals"].width() * 1.8);
        assert!(view.geometry["key-7"].height() >= 50.);
        assert!(view.geometry["key-equals"].bottom() <= 520.);
        let position = view.geometry["key-7"].center();
        let mut events = Vec::new();
        let _ = ctx.run_ui(egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(380., 520.))), events: vec![egui::Event::PointerMoved(position), egui::Event::PointerButton { pos: position, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }], ..Default::default() }, |ui| { events.extend(view.show(ui)); });
        assert!(events.iter().any(|event| event.command == "calc.key" && event.body["node"] == "key-7"), "native pointer press must route to the calculator key");
    }
}
