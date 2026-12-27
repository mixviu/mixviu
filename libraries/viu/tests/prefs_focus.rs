// SPDX-License-Identifier: MIT OR Apache-2.0
use eframe::egui::{self, Key, accesskit::Role};
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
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

struct Browser {
    view: SceneView,
    events: Vec<viu::view::Event>,
}

fn check_row(row: &str, role: Role, key: Key, initial: Value, expected: &[Value]) {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/prefs"),
        &["--page".into(), "email".into()],
    )
    .unwrap();
    let (tx, wakes) = mpsc::channel();
    let (jobs, pending) = mpsc::channel();
    let mut runtime = Runtime::with_services(
        8,
        Arc::new(move || tx.send(()).unwrap()),
        Some(Box::new(move || Rc::new(Jobs(jobs)))),
        viu::runtime::Services {
            timers: Some(Default::default()),
            ..Default::default()
        },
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
    let mut h = Harness::builder()
        .with_size(egui::vec2(1040.0, 900.0))
        .with_context_setup(viu::icons::install)
        .build_ui_state(
            |ui, s: &mut Browser| s.events.extend(s.view.show(ui)),
            Browser {
                view: viu::gold_frame::mount(&bundle.scene, model).unwrap(),
                events: Vec::new(),
            },
        );
    h.run_steps(2);
    let suffix = if role == Role::RadioButton {
        "choice.1"
    } else {
        "control"
    };
    let target = h.state().view.geometry[&format!("browser.row.{row}.{suffix}")];
    h.get_all_by_role(role)
        .find(|node| target.contains(node.rect().center()))
        .unwrap()
        .focus();
    h.run_steps(2);
    let id = h.ctx.memory(|m| m.focused()).unwrap();
    let apply = |h: &mut Harness<'_, Browser>, model, phase, shown: &Value| {
        h.state_mut().view.apply_model(model).unwrap();
        h.run_steps(1);
        let item = h.state().view.model()["values"]["browser"]["sections"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["rows"].as_array().unwrap())
            .find(|r| r["id"] == row)
            .unwrap();
        assert_eq!(h.ctx.memory(|m| m.focused()), Some(id), "{phase}: {item}");
        assert_eq!(&item["value"], shown, "{phase} frame: {item}");
    };
    for value in expected {
        h.key_press(key);
        h.run_steps(1);
        assert_eq!(h.ctx.memory(|m| m.focused()), Some(id));
        let events = std::mem::take(&mut h.state_mut().events);
        let event = events
            .iter()
            .find(|e| e.command == "prefs.intent")
            .unwrap_or_else(|| panic!("no edit for {row}: {events:?}"));
        assert_eq!(event.body["value"]["row"], row);
        let model = send(&event.command, event.body.clone());
        apply(&mut h, model, "edit", value);
    }
    let latest = expected.last().unwrap();
    for (i, value) in expected.iter().enumerate() {
        let accepted = complete(json!({"op":"write","answer":{}}), Some(value));
        let model = send("viu.job.completed", accepted);
        apply(&mut h, model, "write", latest);
        let reply = complete(read(i + 2, value), None);
        apply(&mut h, send("viu.job.completed", reply), "read", latest);
    }
    let offline = send("prefs.notice", json!({"command":"bus.disconnected"}));
    h.state_mut().view.apply_model(offline).unwrap();
    h.run_steps(1);
    assert_ne!(h.ctx.memory(|m| m.focused()), Some(id));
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
