// SPDX-License-Identifier: MIT OR Apache-2.0
use eframe::egui::{self, Key, accesskit::Role};
use mix::{
    BusHandler, MixResult,
    evaluator::{BusFuture, IncomingEvent},
    value::Value as MixValue,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    rc::Rc,
    sync::{Arc, mpsc},
    time::Duration,
};
use viu::{bundle::Bundle, runtime::Runtime, view::SceneView};

// Hold jobs at the host boundary so each published model gets a frame.
struct Jobs(mpsc::Sender<Value>);

impl BusHandler for Jobs {
    fn send<'a>(
        &'a self,
        _: &'a str,
        command: &'a str,
        args: &'a MixValue,
    ) -> BusFuture<'a, MixResult<(i32, MixValue)>> {
        Box::pin(async move {
            match command {
                "scenes.list" => Ok((0, viu::runtime::from_json(json!({"scenes":[]}))?)),
                "jobs.start" => {
                    let job = viu::runtime::to_json(args)?;
                    self.0.send(job["body"].clone()).unwrap();
                    Ok((0, MixValue::Nil))
                }
                _ => panic!("unexpected command {command}"),
            }
        })
    }

    fn emit<'a>(&'a self, _: &'a str, _: &'a str, _: &'a MixValue) -> BusFuture<'a, MixResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn port_exists<'a>(&'a self, _: &'a str) -> BusFuture<'a, MixResult<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn next_incoming<'a>(&'a self) -> BusFuture<'a, Option<IncomingEvent>> {
        Box::pin(async { None })
    }
}

fn frame(
    ctx: &egui::Context,
    view: &mut SceneView,
    key: Key,
    pressed: bool,
) -> (Option<Role>, Vec<viu::view::Event>) {
    let mut events = Vec::new();
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1040.0, 900.0),
            )),
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        },
        |ui| events.extend(view.show(ui)),
    );
    let tree = output.platform_output.accesskit_update.as_ref().unwrap();
    let role = tree
        .nodes
        .iter()
        .find(|(id, _)| *id == tree.focus)
        .map(|(_, node)| node.role());
    output.drop_without_applying_deltas();
    (role, events)
}

fn check_row(row: &str, role: Role, key: Key, initial: Value, expected: &[Value]) {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/prefs"),
        &["--page".into(), "email".into()],
    )
    .unwrap();
    let (tx, wakes) = mpsc::channel();
    let (jobs, pending) = mpsc::channel();
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || tx.send(()).unwrap()),
        Some(Box::new(move || Rc::new(Jobs(jobs)))),
    );
    runtime.load(bundle.program).unwrap();
    let done = |runtime: &Runtime| {
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        let result = runtime.try_completion().unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        if let Some(reply) = result.reply {
            assert_eq!(reply.rc, 0, "{}", reply.body);
        }
        result.model.unwrap()
    };
    done(&runtime);
    let mut send = |command: &str, body| {
        if command == "prefs.intent" {
            runtime.event(command.into(), body).unwrap();
        } else {
            runtime.notify(command.into(), body).unwrap();
        }
        done(&runtime)
    };
    send("prefs.notice", json!({"command":"bus.connected"}));
    let complete = |body: Value, expected_change: Option<&Value>| {
        let job = pending.try_recv().unwrap();
        assert_eq!(job["id"], "prefs-work");
        assert_eq!(job["args"]["op"], body["op"]);
        if let Some(change) = expected_change {
            assert_eq!(&job["args"]["request"]["changes"][row], change);
        }
        json!({"tag":{"id":job["id"],"owner":job["owner"]},"rc":0,"body":body})
    };
    let read = |revision: usize, value: &Value| {
        json!({"op":"read","status":{"role":"authority"},
            "read":{"incarnation":"test","revision":revision.to_string(),"values":{(row):value}}})
    };
    let mut first = read(1, &initial);
    // Keep the catalogue small. The frame also reads the density default.
    let keys: Vec<_> = settings::registry::keys()
        .iter()
        .filter(|k| k.path == "appearance.density" || k.path.starts_with("email.mail."))
        .map(settings::registry::describe_key)
        .collect();
    first["catalog"] = json!({"keys":keys});
    let model = send("viu.job.completed", complete(first, None));
    let mut view = viu::gold_frame::mount(&bundle.scene, model).unwrap();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    viu::icons::install(&ctx);
    let suffix = if role == Role::RadioButton {
        "choice.1"
    } else {
        "control"
    };
    let target = format!("browser.row.{row}.{suffix}");
    let focus = || ctx.memory(|m| m.focused());
    let id = (0..50)
        .find_map(|_| {
            frame(&ctx, &mut view, Key::Tab, true);
            let (current, _) = frame(&ctx, &mut view, Key::Tab, false);
            let response = ctx.read_response(focus()?)?;
            (current == Some(role) && view.geometry[&target].contains(response.rect.center()))
                .then_some(response.id)
        })
        .unwrap_or_else(|| panic!("Tab did not reach {row}"));
    let apply = |view: &mut SceneView, model, phase, shown: &Value| {
        view.apply_model(model).unwrap();
        let (current, _) = frame(&ctx, view, key, false);
        let item = view.model()["values"]["browser"]["sections"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["rows"].as_array().unwrap())
            .find(|r| r["id"] == row)
            .unwrap();
        assert_eq!(focus(), Some(id), "{phase} frame: {item}");
        assert_eq!(current, Some(role));
        assert_eq!(&item["value"], shown, "{phase} frame: {item}");
    };
    for value in expected {
        let (_, events) = frame(&ctx, &mut view, key, true);
        let event = events
            .iter()
            .find(|e| e.command == "prefs.intent")
            .unwrap_or_else(|| panic!("no edit for {row}: {events:?}"));
        assert_eq!(event.body["value"]["row"], row);
        let model = send(&event.command, event.body.clone());
        apply(&mut view, model, "edit", value);
    }
    let latest = expected.last().unwrap();
    for (i, value) in expected.iter().enumerate() {
        let accepted = complete(json!({"op":"write","answer":{}}), Some(value));
        let model = send("viu.job.completed", accepted);
        apply(&mut view, model, "write", latest);
        let reply = complete(read(i + 2, value), None);
        apply(&mut view, send("viu.job.completed", reply), "read", latest);
    }
}

#[test]
fn switch_keeps_focus() {
    check_row(
        "email.mail.mark_read_on_open",
        Role::CheckBox,
        Key::Space,
        json!(true),
        &[json!(false), json!(true)],
    );
}

#[test]
fn slider_keeps_focus() {
    check_row(
        "email.mail.page_size",
        Role::Slider,
        Key::ArrowRight,
        json!(100),
        &[json!(105), json!(110)],
    );
}

#[test]
fn choice_keeps_focus() {
    check_row(
        "email.mail.reply_position",
        Role::RadioButton,
        Key::Space,
        json!("above"),
        &[json!("below")],
    );
}
