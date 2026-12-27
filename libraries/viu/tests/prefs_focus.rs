// SPDX-License-Identifier: MIT OR Apache-2.0
use eframe::egui::{self, Key, accesskit::Role};
use egui_kittest::{Harness, kittest::Queryable};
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
                    // A job is sent as one body or as plain arguments.
                    let body = job.get("body").unwrap_or(&job);
                    self.0.send(body.clone()).unwrap();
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

const SWITCH: &str = "email.mail.mark_read_on_open";
const SIZE: &str = "email.mail.page_size";

struct Prefs {
    runtime: Runtime,
    wakes: mpsc::Receiver<()>,
    jobs: mpsc::Receiver<Value>,
    scene: String,
    model: Value,
}

impl Prefs {
    fn new(page: &str) -> Self {
        let bundle = Bundle::load(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/prefs"),
            &["--page".into(), page.into()],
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
        let mut app = Self {
            runtime,
            wakes,
            jobs: pending,
            scene: bundle.scene,
            model: Value::Null,
        };
        app.done();
        app.send("prefs.notice", json!({"command":"bus.connected"}));
        app
    }

    fn done(&mut self) -> Value {
        self.wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        let result = self.runtime.try_completion().unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        if let Some(model) = result.model {
            self.model = model;
        }
        if let Some(reply) = result.reply {
            assert_eq!(reply.rc, 0, "{}", reply.body);
            return reply.body;
        }
        Value::Null
    }

    fn send(&mut self, command: &str, body: Value) -> Value {
        if matches!(command, "prefs.notice" | "viu.job.completed") {
            self.runtime.notify(command.into(), body).unwrap();
        } else {
            self.runtime.event(command.into(), body).unwrap();
        }
        self.done()
    }

    fn edit(&mut self, row: &str, value: Value) {
        self.send(
            "prefs.intent",
            json!({"id":"browser","action":"edit","value":{"row":row,"value":value}}),
        );
    }

    fn finish(&mut self, rc: u8, body: Value) -> Value {
        let job = self.jobs.try_recv().unwrap();
        assert!(self.jobs.try_recv().is_err(), "duplicate job");
        self.complete(job, rc, body)
    }

    fn complete(&mut self, job: Value, rc: u8, mut body: Value) -> Value {
        assert_eq!(job["id"], "prefs-work");
        assert_eq!(job["args"]["op"], body["op"]);
        if rc == 0 && body["op"] == "write" {
            let request = &job["args"]["request"];
            let revision: u64 = request["expected_revision"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            body["answer"]["receipt"] = json!({
                "operation_id":request["operation_id"], "incarnation":request["expected_incarnation"],
                "revision":(revision + 1).to_string(), "outcome":"changed"
            });
        }
        self.send(
            "viu.job.completed",
            json!({"tag":{"id":job["id"],"owner":job["owner"]},"rc":rc,"body":body}),
        );
        job["args"].clone()
    }

    fn read(&mut self, revision: usize, values: Value) -> Value {
        let mut body = json!({"op":"read","status":{"role":"authority"},
            "read":{"incarnation":"test","revision":revision.to_string(),"values":values}});
        if revision == 1 {
            let keys: Vec<_> = settings::registry::keys()
                .iter()
                .filter(|k| {
                    matches!(k.path, "appearance.density" | "workspaces.wraparound")
                        || k.path.starts_with("email.mail.")
                })
                .map(settings::registry::describe_key)
                .collect();
            body["catalog"] = json!({"keys":keys});
        }
        self.finish(0, body)
    }

    fn accepted(&mut self, changes: Value) -> Value {
        let args = self.finish(0, json!({"op":"write","answer":{}}));
        assert_eq!(args["request"]["changes"], changes);
        assert_eq!(args["request"]["reset"], json!([]));
        args["request"]["expected_revision"].clone()
    }

    fn idle(&mut self) {
        if let Ok(job) = self.jobs.try_recv() {
            panic!("unexpected trailing job: {}", job["args"]);
        }
        let info = self.send("prefs.info", json!({}));
        assert_eq!(info["store"]["waiting"], json!([]));
        assert_eq!(info["store"]["writing"], false);
    }

    fn row(&self, row: &str) -> &Value {
        self.model["values"]["browser"]["sections"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["rows"].as_array().unwrap())
            .find(|r| r["id"] == row)
            .unwrap()
    }
}

struct Focused {
    h: Harness<'static, Browser>,
    id: egui::Id,
    row: &'static str,
}

impl Focused {
    fn new(app: &Prefs, row: &'static str, role: Role) -> Self {
        let mut h = Harness::builder()
            .with_size(egui::vec2(1040.0, 900.0))
            .with_context_setup(viu::icons::install)
            .build_ui_state(
                |ui, s: &mut Browser| s.events.extend(s.view.show(ui)),
                Browser {
                    view: viu::gold_frame::mount(&app.scene, app.model.clone()).unwrap(),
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
        Self { h, id, row }
    }

    fn frame(&mut self, app: &Prefs, shown: &Value) {
        self.h
            .state_mut()
            .view
            .apply_model(app.model.clone())
            .unwrap();
        self.h.run_steps(1);
        let item = app.row(self.row);
        assert_eq!(self.h.ctx.memory(|m| m.focused()), Some(self.id), "{item}");
        assert_eq!(&item["value"], shown, "{item}");
    }

    fn press(&mut self, app: &mut Prefs, key: Key, shown: &Value) {
        self.h.key_press(key);
        self.h.run_steps(1);
        assert_eq!(self.h.ctx.memory(|m| m.focused()), Some(self.id));
        let events = std::mem::take(&mut self.h.state_mut().events);
        let mut intents = events.iter().filter(|e| e.command == "prefs.intent");
        let event = intents.next().unwrap();
        assert!(intents.next().is_none(), "duplicate intent: {events:?}");
        assert_eq!(event.body["value"]["row"], self.row);
        app.send(&event.command, event.body.clone());
        self.frame(app, shown);
    }
}

fn check_row(row: &'static str, role: Role, key: Key, initial: Value, expected: &[Value]) {
    let mut app = Prefs::new("email");
    app.read(1, json!({(row):initial}));
    let mut ui = Focused::new(&app, row, role);
    for value in expected {
        ui.press(&mut app, key, value);
    }
    let latest = expected.last().unwrap();
    for (i, value) in expected.iter().enumerate() {
        app.accepted(json!({(row):value}));
        ui.frame(&app, latest);
        app.read(i + 2, json!({(row):value}));
        ui.frame(&app, latest);
    }
    app.idle();
    app.send("prefs.notice", json!({"command":"bus.disconnected"}));
    ui.h.state_mut().view.apply_model(app.model).unwrap();
    ui.h.run_steps(1);
    assert_ne!(ui.h.ctx.memory(|m| m.focused()), Some(ui.id));
}

#[test]
fn switch_can_return_to_the_stored_value_during_readback() {
    let mut app = Prefs::new("email");
    app.read(1, json!({(SWITCH):true}));
    let mut ui = Focused::new(&app, SWITCH, Role::CheckBox);
    ui.press(&mut app, Key::Space, &json!(false));
    app.accepted(json!({(SWITCH):false}));
    ui.frame(&app, &json!(false));
    ui.press(&mut app, Key::Space, &json!(true));
    app.read(2, json!({(SWITCH):false}));
    ui.frame(&app, &json!(true));
    app.accepted(json!({(SWITCH):true}));
    ui.frame(&app, &json!(true));
    app.read(3, json!({(SWITCH):true}));
    ui.frame(&app, &json!(true));
    app.idle();
}

#[test]
fn slider_steps_from_accepted_value_after_failed_readback() {
    let mut app = Prefs::new("email");
    app.read(1, json!({(SIZE):100}));
    let mut ui = Focused::new(&app, SIZE, Role::Slider);
    ui.press(&mut app, Key::ArrowRight, &json!(105));
    app.accepted(json!({(SIZE):105}));
    ui.frame(&app, &json!(105));
    app.finish(10, json!({"op":"read","answer":{"message":"timeout"}}));
    ui.frame(&app, &json!(105));
    ui.press(&mut app, Key::ArrowRight, &json!(110));
    assert_eq!(app.accepted(json!({(SIZE):110})), "2");
    ui.frame(&app, &json!(110));
    app.read(3, json!({(SIZE):110}));
    ui.frame(&app, &json!(110));
    app.idle();
}

#[test]
fn queued_write_does_not_hide_a_different_accepted_value() {
    let mut app = Prefs::new("email");
    app.read(1, json!({(SIZE):100,(SWITCH):true}));
    app.edit(SIZE, json!(105));
    app.accepted(json!({(SIZE):105}));
    app.edit(SWITCH, json!(false));
    app.finish(10, json!({"op":"read","answer":{"message":"timeout"}}));
    let shown = app.row(SIZE)["value"].clone();
    assert_eq!(app.accepted(json!({(SWITCH):false})), "2");
    assert_eq!(shown, 105);
    assert_eq!(app.row(SIZE)["value"], 105);
    // A subsequent successful read supersedes both accepted values.
    app.read(4, json!({(SIZE):125,(SWITCH):true}));
    assert_eq!(app.row(SIZE)["value"], 125);
    assert_eq!(app.row(SWITCH)["value"], true);
    app.idle();
}

fn retarget(page: &str, row: &str, key: &str) {
    let mut app = Prefs::new(page);
    let values = json!({(key):true});
    app.read(1, values.clone());
    app.send("prefs.refresh", json!({}));
    assert!(app.row(row)["blocked"].is_null());
    app.edit(row, json!(false));
    assert_eq!(app.row(row)["value"], false);
    let other = json!({"instance":"other","profile":"default"});
    app.finish(
        10,
        json!({"op":"read","answer":{"status":"wrong_target","binding":other}}),
    );
    let read = app.read(1, values);
    assert_eq!(read["binding"], other);
    app.idle();
    let info = app.send("prefs.info", json!({}));
    assert!(info["store"]["error"].is_string(), "the user must be told");
    assert_eq!(app.row(row)["value"], true);
}

#[test]
fn queued_custom_edit_stays_with_its_binding() {
    retarget("email", SWITCH, SWITCH);
}

#[test]
fn queued_standard_edit_stays_with_its_binding() {
    retarget("workspaces", "wraparound", "workspaces.wraparound");
}

/// Remove an account while the Email service is not running, answer the write,
/// then move to a binding without that account. Returns the job that follows.
fn removal_then_retarget(rc: u8, answer: Value) -> Option<Value> {
    let other = json!({"status":"wrong_target",
        "binding":{"instance":"other","profile":"default"}});
    let retargets = answer == other;
    let mut app = Prefs::new("email");
    app.read(
        1,
        json!({"email.accounts":[{"id":"acct-1","name":"Home","url":"https://mail.example.org",
            "email":"user@example.org","ca_path":null,"enabled":true,"signature":""}]}),
    );
    app.send("prefs.email.set", json!({"op":"remove","id":"acct-1"}));
    let task = app.jobs.try_iter().last().unwrap();
    assert_eq!(task["id"], "prefs-email-task");
    app.send(
        "viu.job.completed",
        json!({"tag":{"id":task["id"],"owner":task["owner"]},"rc":0,
            "body":{"rc":20,"absent":true,"answer":{}}}),
    );
    // Preferences writes the removal itself. It may also ask for the accounts;
    // that question stays open here.
    let jobs: Vec<_> = app.jobs.try_iter().collect();
    let write = jobs
        .into_iter()
        .find(|job| job["id"] == "prefs-work")
        .unwrap();
    assert_eq!(
        write["args"]["request"]["changes"]["email.accounts"],
        json!([])
    );
    app.complete(write, rc, json!({"op":"write","answer":answer}));
    if !retargets {
        if rc != 0 {
            app.send("prefs.refresh", json!({}));
        }
        app.finish(10, json!({"op":"read","answer":other}));
    }
    app.read(1, json!({"email.accounts":[]}));
    app.jobs.try_iter().next()
}

#[test]
fn account_removal_that_was_dropped_keeps_the_password() {
    let retarget = json!({"status":"wrong_target",
        "binding":{"instance":"other","profile":"default"}});
    assert_eq!(removal_then_retarget(10, retarget), None);
    let refused = json!({"status":"validation_failed","message":"refused"});
    assert_eq!(removal_then_retarget(10, refused), None);
}

#[test]
fn account_removal_that_was_written_forgets_the_password() {
    let job = removal_then_retarget(0, json!({})).unwrap();
    assert_eq!(job["id"], "prefs-email-task");
    assert_eq!(job["args"]["kind"], "forget");
    assert_eq!(job["args"]["body"]["id"], "acct-1");
}

#[test]
fn unread_stale_and_uncertain_stores_disable_custom_rows() {
    let mut app = Prefs::new("email");
    assert!(!app.row(SWITCH)["blocked"].is_null());
    let values = json!({(SWITCH):true});
    app.read(1, values.clone());
    app.send("prefs.refresh", json!({}));
    app.finish(
        0,
        json!({"op":"read","status":{"role":"mirror","stale":true},
            "read":{"incarnation":"test","revision":"1","values":values}}),
    );
    assert!(!app.row(SWITCH)["blocked"].is_null());
    app.send("prefs.refresh", json!({}));
    app.read(2, values);
    app.edit(SWITCH, json!(false));
    app.finish(
        10,
        json!({"op":"write","answer":{"status":"authority_unreachable"}}),
    );
    assert!(!app.row(SWITCH)["blocked"].is_null());
    app.send("prefs.refresh", json!({}));
    app.read(3, json!({(SWITCH):true}));
    app.accepted(json!({(SWITCH):false}));
    app.read(4, json!({(SWITCH):false}));
    app.idle();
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
