// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool, mpsc},
    time::Duration,
};
use viu::{
    bundle::Bundle,
    runtime::{Runtime, Services},
};
mod fixture {
    include!("support/documents.rs");
}
struct Accepted;
struct Compositor(std::sync::Arc<AtomicBool>);
impl mix::BusHandler for Compositor {
    fn send<'a>(
        &'a self,
        target: &'a str,
        command: &'a str,
        args: &'a mix::value::Value,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<(i32, mix::value::Value)>> {
        Box::pin(async move {
            assert_eq!(target, "comp-status-test");
            let args = viu::runtime::to_json(args)?;
            let body = args.get("body").unwrap_or(&args);
            if command == "comp.window.wait" {
                assert_eq!(body["match"]["app_id"], "example.ced");
            }
            assert!(
                self.0.load(std::sync::atomic::Ordering::SeqCst),
                "no request before registration"
            );
            let body = match command {
                "comp.window.wait" => json!({"mapped":true}),
                "comp.windows.list" => {
                    json!({"windows":[{"id":7,"generation":3,"app_id":"example.ced","pid":std::process::id()}]})
                }
                "comp.window.restore" => json!({"minimized":false}),
                "comp.window.focus" => json!({"focused":true}),
                _ => panic!("unexpected {command}"),
            };
            Ok((0, viu::runtime::from_json(body)?))
        })
    }
    fn emit<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a mix::value::Value,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn port_exists<'a>(
        &'a self,
        target: &'a str,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<bool>> {
        Box::pin(async move {
            assert_eq!(target, "comp-status-test");
            Ok(self.0.load(std::sync::atomic::Ordering::SeqCst))
        })
    }
    fn next_incoming<'a>(
        &'a self,
    ) -> mix::evaluator::BusFuture<'a, Option<mix::evaluator::IncomingEvent>> {
        Box::pin(async { None })
    }
}

#[test]
fn ced_worker_recovers_when_compositor_registers_after_start() {
    let available = Arc::new(AtomicBool::new(false));
    let bus = available.clone();
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        4,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        Some(Box::new(move || std::rc::Rc::new(Compositor(bus.clone())))),
    );
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced/job.mix");
    runtime
        .load(viu::runtime::Program {
            source: std::fs::read_to_string(&path).unwrap()
                + r#"
$core=require("core.mix")
on test.queue
  $s=$core.queue_job({serial:0,queue:[]},"show",$event.args)
  reply(0,json_encode($s.queue[0]))
end
"#,
            path,
            scene: "worker-test".into(),
            citizen: "ced".into(),
        })
        .unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(runtime.try_completion().unwrap().error.is_none());
    for registered in [false, true] {
        available.store(registered, std::sync::atomic::Ordering::SeqCst);
        runtime
            .event(
                "test.queue".into(),
                json!({"app_id":"example.ced","comp":"comp-status-test"}),
            )
            .unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let queued = runtime.try_completion().unwrap().reply.unwrap().body;
        assert_eq!(
            queued,
            json!({"id":"ced-1","kind":"show","payload":{"app_id":"example.ced","comp":"comp-status-test"}})
        );
        runtime.event("job.run".into(), queued).unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let done = runtime.try_completion().unwrap();
        assert!(done.error.is_none(), "{:?}", done.error);
        let reply = done.reply.unwrap();
        let body = reply.body;
        if registered {
            assert_eq!(reply.rc, 0, "{body}");
            assert_eq!(body["shown"], true);
        } else {
            assert_eq!(reply.rc, 10, "{body}");
            assert_eq!(body["error_code"], "ACTIVATION");
            assert_eq!(body["reason"], "compositor_unavailable");
            assert!(
                body["hint"]["reason"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
            );
        }
    }
}
#[test]
fn every_ced_worker_program_parses_with_its_real_includes() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced/job.mix");
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        4,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    runtime
        .load(viu::runtime::Program {
            source: std::fs::read_to_string(&path).unwrap(),
            path,
            scene: "ced-worker".into(),
            citizen: "ced".into(),
        })
        .unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let done = runtime.try_completion().unwrap();
    assert!(done.error.is_none(), "{:?}", done.error);
}
impl mix::BusHandler for Accepted {
    fn subscribe_topic<'a>(
        &'a self,
        _: &'a str,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn send<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a mix::value::Value,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<(i32, mix::value::Value)>> {
        Box::pin(async { Ok((0, mix::value::Value::Nil)) })
    }
    fn emit<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a mix::value::Value,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn port_exists<'a>(
        &'a self,
        _: &'a str,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<bool>> {
        Box::pin(async { Ok(false) })
    }
    fn next_incoming<'a>(
        &'a self,
    ) -> mix::evaluator::BusFuture<'a, Option<mix::evaluator::IncomingEvent>> {
        Box::pin(async { None })
    }
}
/// Gives one answer, and only to the service and command it names.
struct Answering(i32, Value, (&'static str, &'static str));
impl mix::BusHandler for Answering {
    fn subscribe_topic<'a>(
        &'a self,
        _: &'a str,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn send<'a>(
        &'a self,
        target: &'a str,
        command: &'a str,
        _: &'a mix::value::Value,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<(i32, mix::value::Value)>> {
        Box::pin(async move {
            assert_eq!((target, command), self.2);
            Ok((self.0, viu::runtime::from_json(self.1.clone())?))
        })
    }
    fn emit<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a mix::value::Value,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn port_exists<'a>(
        &'a self,
        _: &'a str,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<bool>> {
        Box::pin(async { Ok(true) })
    }
    fn next_incoming<'a>(
        &'a self,
    ) -> mix::evaluator::BusFuture<'a, Option<mix::evaluator::IncomingEvent>> {
        Box::pin(async { None })
    }
}

/// The other light tests answer the job themselves, so only this one runs it.
#[test]
fn the_real_job_writes_and_imports_the_light_setting() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced/job.mix");
    for (kind, command, status) in [
        ("light-apply", "settings.apply", "changed"),
        ("light-import", "settings.import", "completed"),
    ] {
        let (tx, rx) = mpsc::channel();
        let mut runtime = Runtime::new(
            4,
            Arc::new(move || {
                let _ = tx.send(());
            }),
            Some(Box::new(move || {
                std::rc::Rc::new(Answering(
                    0,
                    json!({"status":status}),
                    ("settingsd", command),
                ))
            })),
        );
        runtime
            .load(viu::runtime::Program {
                source: std::fs::read_to_string(&path).unwrap(),
                path: path.clone(),
                scene: "ced-worker".into(),
                citizen: "ced".into(),
            })
            .unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let loaded = runtime.try_completion().unwrap();
        assert!(loaded.error.is_none(), "{kind}: load: {:?}", loaded.error);
        runtime
            .event(
                "job.run".into(),
                json!({"id":"ced-1","kind":kind,"payload":{"request":{"changes":{}}}}),
            )
            .unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let done = runtime.try_completion().unwrap();
        assert!(done.error.is_none(), "{kind}: {:?}", done.error);
        let reply = done.reply.unwrap();
        assert_eq!(
            (reply.rc, &reply.body["status"]),
            (0, &json!(status)),
            "{kind}"
        );
    }
}

#[test]
fn a_refused_open_is_an_answer_in_words_not_a_job_fault() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced/job.mix");
    let gone = json!({"buffer":null,"error_code":"NOT_FOUND","message":"/tmp/gone.txt does not exist; pass create:true to start it","path":"/tmp/gone.txt","reason":"file_not_found","rev":null});
    for (rc, answer, expected) in [
        (
            10,
            gone,
            json!({"error_code":"NOT_FOUND","message":"/tmp/gone.txt does not exist","reason":"file_not_found","path":"/tmp/gone.txt"}),
        ),
        (
            -2,
            Value::Null,
            json!({"error_code":"UNAVAILABLE","message":"The editing service did not answer","reason":"no_reply","path":null}),
        ),
    ] {
        for kind in ["open", "reattach"] {
            let (tx, rx) = mpsc::channel();
            let answer = answer.clone();
            let mut runtime = Runtime::new(
                4,
                Arc::new(move || {
                    let _ = tx.send(());
                }),
                Some(Box::new(move || {
                    std::rc::Rc::new(Answering(rc, answer.clone(), ("edit", "edit.open")))
                })),
            );
            runtime
                .load(viu::runtime::Program {
                    source: std::fs::read_to_string(&path).unwrap(),
                    path: path.clone(),
                    scene: "ced-worker".into(),
                    citizen: "ced".into(),
                })
                .unwrap();
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(runtime.try_completion().unwrap().error.is_none());
            runtime
                .event(
                    "job.run".into(),
                    json!({"id":"ced-1","kind":kind,"payload":{"document":"1","args":{"path":"/tmp/gone.txt"}}}),
                )
                .unwrap();
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let done = runtime.try_completion().unwrap();
            assert!(done.error.is_none(), "{:?}", done.error);
            let reply = done.reply.unwrap();
            assert_eq!(reply.rc, 10);
            assert_eq!(reply.body, expected);
        }
    }
}

#[test]
fn a_fault_while_opening_names_the_line_that_failed() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced/job.mix");
    let source = std::fs::read_to_string(&path).unwrap();
    let line = 1 + source
        .lines()
        .position(|line| line.contains("$reply.mail_missing=$missing"))
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        4,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        // Success with a body that is not a map: no service sends it.
        Some(Box::new(|| {
            std::rc::Rc::new(Answering(0, json!("odd"), ("edit", "edit.open")))
        })),
    );
    runtime
        .load(viu::runtime::Program {
            source,
            path,
            scene: "ced-worker".into(),
            citizen: "ced".into(),
        })
        .unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(runtime.try_completion().unwrap().error.is_none());
    runtime
        .event(
            "job.run".into(),
            json!({"id":"ced-1","kind":"open","payload":{"document":"1","args":{"path":"/tmp/a.txt"}}}),
        )
        .unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let error = runtime.try_completion().unwrap().error.unwrap();
    assert!(error.contains(&format!("job.mix:{line}:")), "{error}");
}

struct App {
    runtime: Runtime,
    ready: mpsc::Receiver<()>,
    calls: viu::calls::Calls,
    timers: viu::timers::Timers,
    docs: viu::documents::Documents,
    model: Value,
}
impl App {
    fn new() -> Self {
        let mut bundle = Bundle::load(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced"),
            &[],
        )
        .unwrap();
        bundle.program.source.push_str(
            "\n$state.tabs=[viu_document(\"state\",\"1\",{})]\n$state.next_tab=1
$state.classified={\"1\":true}\n$ced_core.publish_ced($state)\n",
        );
        bundle.program.source.push_str(
            r#"
on test.mail
  $state.mail["1"]=$event.args
  $state.session_loaded=true;$state.session_path="/tmp/ced-test-session.json"
  $state.session_seen=$ced_session.session_value($state);$state.session_dirty=false
end
on test.job
  $state.running["status-test"]={id:"status-test",kind:$event.args.kind ?? "show",payload:{}}
end
on test.launch
  $state.launch=$event.args
end
on test.asks
  $state.chooser={body:{mode:"open",title:$event.args.title,correlation:"ced-test"},deadline:monotonic()+90}
end
"#,
        );
        let docs = viu::documents::Documents::default();
        fixture::seed(&docs, "1", "/tmp/contract.rs", "λ one\ntwo\n");
        Self::with_bundle(bundle, docs)
    }
    fn with_bundle(bundle: Bundle, docs: viu::documents::Documents) -> Self {
        let calls = viu::calls::Calls::default();
        let timers = viu::timers::Timers::default();
        let (tx, ready) = mpsc::channel();
        let mut runtime = Runtime::with_services(
            16,
            Arc::new(move || {
                let _ = tx.send(());
            }),
            Some(Box::new(|| std::rc::Rc::new(Accepted))),
            Services {
                documents: Some(docs.clone()),
                calls: Some(calls.clone()),
                timers: Some(timers.clone()),
                ..Default::default()
            },
        );
        runtime.load(bundle.program).unwrap();
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        let first = runtime.try_completion().unwrap();
        assert!(first.error.is_none(), "{:?}", first.error);
        Self {
            runtime,
            ready,
            calls,
            timers,
            docs,
            model: first.model.unwrap(),
        }
    }
    fn command(&mut self, name: &str, body: Value) -> tokio::sync::oneshot::Receiver<(u8, Value)> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let token = self
            .calls
            .begin(tx, Arc::new(AtomicBool::new(false)))
            .unwrap();
        self.runtime
            .event_with_headers(
                name.into(),
                body,
                BTreeMap::from([
                    ("viu-call".into(), token.clone()),
                    ("from".into(), "contract-agent".into()),
                    ("broker_origin".into(), "local".into()),
                ]),
            )
            .unwrap();
        self.ready.recv_timeout(Duration::from_secs(5)).unwrap();
        let done = self.runtime.try_completion().unwrap();
        assert!(done.error.is_none(), "{name}: {:?}", done.error);
        let r = done.reply.unwrap();
        self.calls.complete(&token, r.rc, r.body);
        rx
    }
    fn answered(&mut self, name: &str, body: Value) -> (u8, Value) {
        self.command(name, body)
            .try_recv()
            .expect("synchronous reply")
    }
    fn event(&mut self, name: &str, body: Value) {
        self.runtime.event(name.into(), body).unwrap();
        self.ready.recv_timeout(Duration::from_secs(5)).unwrap();
        let done = self.runtime.try_completion().unwrap();
        assert!(done.error.is_none(), "{name}: {:?}", done.error);
        if let Some(model) = done.model {
            self.model = model;
        }
    }
    fn jobs(&mut self, kind: &str) -> Vec<Value> {
        let (_, state) = self.answered("ced.specimen", json!({}));
        state["running"]
            .as_object()
            .unwrap()
            .values()
            .filter(|job| job["kind"] == kind)
            .cloned()
            .collect()
    }
    fn job(&mut self, kind: &str) -> Value {
        let jobs = self.jobs(kind);
        assert_eq!(jobs.len(), 1, "expected one {kind} job");
        jobs.into_iter().next().unwrap()
    }
    fn complete_job(&mut self, job: &Value, rc: u8, body: Value) {
        self.event(
            "viu.job.completed",
            json!({"tag":{"owner":job},"rc":rc,"body":body}),
        );
    }
    fn attach(&mut self, job: &Value) -> editor_model::fake::FakeEditd {
        let key = job["payload"]["document"].as_str().unwrap();
        let server = if let Some(path) = job["payload"]["args"]["path"].as_str() {
            fixture::seed(&self.docs, key, path, "file\n")
        } else {
            let mut server = editor_model::fake::FakeEditd::new("12345678");
            let text = job["payload"]["args"]["text"].as_str().unwrap_or("");
            let open = server.handle("ced", "edit.open", &json!({"text":text}));
            assert_eq!(open.rc, 0);
            self.docs.call("open", key, open.body).unwrap();
            fixture::settle(&self.docs, key, &mut server);
            server
        };
        self.complete_job(job, 0, json!({}));
        if let Some(classify) = self
            .jobs("classify")
            .into_iter()
            .find(|j| j["payload"]["document"] == key)
        {
            self.complete_job(&classify, 0, json!({"kind":"text"}));
        }
        server
    }

    fn status_line(&self) -> &str {
        self.model["status_detail"].as_str().unwrap()
    }
}

/// The broker sends one marker in place of the events it dropped. Its body is
/// not a document event, so Ced reads the history of every open document.
#[test]
fn a_drop_marker_recovers_every_document_without_a_fault() {
    for seen in [None, Some(7)] {
        let mut app = App::new();
        let state = app.docs.call("state", "1", json!({})).unwrap();
        assert_eq!(state["phase"], "live");
        if let Some(event_seq) = seen {
            app.event(
                "edit.changed",
                json!({"event":"cursor","buffer":state["buffer"],"epoch":state["epoch"],
                    "rev":state["rev"],"event_seq":event_seq,"origin":"human:other",
                    "selections":[{"anchor":0,"head":0}]}),
            );
            assert_eq!(
                app.docs.call("state", "1", json!({})).unwrap()["phase"],
                "live"
            );
        }
        app.runtime
            .notify_with_headers(
                "edit.changed".into(),
                json!({"gap":true,"lost_count":3}),
                BTreeMap::from([
                    ("topic".into(), "edit.changed".into()),
                    ("gap".into(), "true".into()),
                ]),
            )
            .unwrap();
        app.ready.recv_timeout(Duration::from_secs(5)).unwrap();
        let done = app.runtime.try_completion().unwrap();
        assert!(done.error.is_none(), "{seen:?}: {:?}", done.error);
        assert_ne!(
            app.docs.call("state", "1", json!({})).unwrap()["phase"],
            "live",
            "{seen:?}: the document must recover from its history"
        );
    }
}

fn load_session(launch: &[String], path: &std::path::Path, restored: Option<&str>) -> App {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced");
    let bundle = viu::launch::load(&root, launch).unwrap();
    let mut app = App::with_bundle(bundle, viu::documents::Documents::default());
    app.event("bus.connected", json!({}));
    let load = app.job("session-load");
    let tabs = restored.map_or_else(Vec::new, |p| {
        vec![json!({"path":p,"caret":0,"first_line":1})]
    });
    app.complete_job(
        &load,
        0,
        json!({"path":path,"value":{"version":1,"active":restored.map(|_| 0),"tabs":tabs,"recent":[]}}),
    );
    let probe = app.job("probe");
    app.complete_job(&probe, 0, json!({"epoch":"12345678"}));
    app
}

fn attach_placeholder(app: &mut App) {
    let open = app.job("open");
    assert_eq!(open["payload"]["document"], "0");
    app.attach(&open);
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["active"], 0);
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
    assert!(tabs["tabs"][0]["path"].is_null());
    assert_eq!(tabs["tabs"][0]["dirty"], false);
    assert_eq!(tabs["tabs"][0]["phase"], "live");
}

#[test]
fn startup_placeholder_depends_on_the_launch_and_restored_tabs() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.json");
    attach_placeholder(&mut load_session(&[], &path, None));

    let file = "/tmp/ced-start.txt";
    let mut app = load_session(&[file.into()], &path, None);
    assert!(app.jobs("open").is_empty());
    let mut receipt = app.command("ced.open", json!({"paths":[file]}));
    let open = app.job("open");
    app.attach(&open);
    assert_eq!(receipt.try_recv().unwrap().1["tabs"][0]["tab"], 1);
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(tabs["active"], 1);

    let mut app = load_session(&[file.into()], &path, None);
    let mut receipt = app.command("ced.open", json!({"paths":[file]}));
    let open = app.job("open");
    app.complete_job(
        &open,
        10,
        json!({"error_code":"NOT_FOUND","message":"File unavailable","reason":"file_not_found"}),
    );
    let (rc, body) = receipt.try_recv().unwrap();
    assert_eq!(rc, 10);
    assert_eq!(body["error_code"], "NOT_FOUND");
    assert_eq!(body["message"], "File unavailable");
    assert_eq!(body["hint"]["command"], "ced.new");
    assert!(app.jobs("open").is_empty());
    let (_, state) = app.answered("ced.specimen", json!({}));
    assert_eq!(state["tabs"], json!([]));
    assert_eq!(state["status"], "Failed: File unavailable");

    let mut app = load_session(&[], &path, Some(file));
    let open = app.job("open");
    assert_eq!(open["payload"]["args"]["path"], file);
    app.attach(&open);
    assert!(app.jobs("open").is_empty());
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(tabs["tabs"][0]["path"], file);

    let mut app = load_session(&[], &path, Some(file));
    let open = app.job("open");
    app.complete_job(&open, 10, json!({"message":"File unavailable"}));
    attach_placeholder(&mut app);

    let mut app = load_session(&[], &path, None);
    let open = app.job("open");
    app.complete_job(&open, 10, json!({"message":"Editor unavailable"}));
    assert!(app.jobs("open").is_empty());
}

#[test]
fn later_file_opens_close_the_pristine_placeholder_and_keep_focus() {
    for paths in [vec!["/tmp/one.txt"], vec!["/tmp/one.txt", "/tmp/two.txt"]] {
        let root = tempfile::tempdir().unwrap();
        let mut app = load_session(&[], &root.path().join("session.json"), None);
        attach_placeholder(&mut app);
        let mut receipt = app.command("ced.open", json!({"paths":paths}));
        for open in app.jobs("open") {
            app.attach(&open);
        }
        let (rc, opened) = receipt.try_recv().unwrap();
        assert_eq!(rc, 0);
        assert_eq!(opened["tabs"][0]["tab"], 1);
        let close = app.job("close");
        assert_eq!(close["payload"]["document"], "0");
        assert_eq!(close["payload"]["force"], false);
        assert_ne!(close["payload"]["prompt"], true);
        app.complete_job(&close, 0, json!({}));
        let (_, tabs) = app.answered("ced.tabs", json!({}));
        assert_eq!(tabs["tabs"].as_array().unwrap().len(), paths.len());
        assert_eq!(tabs["active"], paths.len());
    }
}

#[test]
fn later_opens_keep_used_scratch_tabs_and_new_keeps_the_placeholder() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.json");
    let mut app = load_session(&[], &path, None);
    attach_placeholder(&mut app);
    let mut receipt = app.command("ced.new", json!({}));
    let open = app.job("open");
    app.attach(&open);
    assert_eq!(receipt.try_recv().unwrap().1["tab"], 1);
    assert!(app.jobs("close").is_empty());
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 2);
    assert_eq!(tabs["active"], 1);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(saved["active"], 0);

    assert_eq!(
        app.answered("ced.type", json!({"tab":0,"text":"draft"})).0,
        0
    );
    let mut receipt = app.command("ced.open", json!({"paths":["/tmp/later.txt"]}));
    let open = app.job("open");
    app.attach(&open);
    assert_eq!(receipt.try_recv().unwrap().0, 0);
    assert!(app.jobs("close").is_empty());
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 3);
    assert_eq!(tabs["active"], 2);
    let (_, scratch) = app.answered("ced.state", json!({"tab":0,"text":true}));
    assert_eq!(scratch["text"], "draft");
}

#[test]
fn quitting_a_fresh_window_closes_the_placeholder_and_saves_no_tabs() {
    for command in ["viu.frame.close", "app.quit", "ced.execute", "ced.key"] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.json");
        let mut app = load_session(&[], &path, None);
        attach_placeholder(&mut app);
        let body = if command.starts_with("ced.") {
            json!({"id":"file.exit"})
        } else {
            json!({})
        };
        let mut receipt = if command == "ced.key" {
            app.event(command, body);
            None
        } else {
            Some(app.command(command, body))
        };
        if matches!(command, "ced.execute" | "ced.key") {
            let publish = app.job("action-publish");
            app.complete_job(&publish, 0, json!({}));
        }
        let close = app.job("close");
        let (_, state) = app.answered("ced.specimen", json!({}));
        assert_eq!(state["window_close"], false);
        assert_eq!(close["payload"]["document"], "0");
        assert_eq!(close["payload"]["force"], false);
        app.complete_job(&close, 0, json!({}));
        if let Some(receipt) = receipt.as_mut() {
            assert_eq!(receipt.try_recv().unwrap().0, 0);
        }
        let (_, state) = app.answered("ced.specimen", json!({}));
        assert_eq!(state["window_close"], true);
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(saved["tabs"], json!([]));
        assert!(saved["active"].is_null());
    }
}

#[test]
fn quitting_after_typing_keeps_the_scratch_in_editd_and_the_session() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.json");
    let mut app = load_session(&[], &path, None);
    attach_placeholder(&mut app);
    assert_eq!(
        app.answered("ced.type", json!({"tab":0,"text":"draft"})).0,
        0
    );
    let mut quit = app.command("app.quit", json!({}));
    assert!(app.jobs("close").is_empty());
    assert_eq!(quit.try_recv().unwrap().0, 0);
    let (_, state) = app.answered("ced.specimen", json!({}));
    assert_eq!(state["window_close"], true);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(saved["tabs"].as_array().unwrap().len(), 1);
    assert!(saved["tabs"][0]["path"].is_null());
    assert!(saved["tabs"][0]["recovery_id"].is_string());
    assert_eq!(saved["active"], 0);
}

#[test]
fn text_typed_while_the_placeholder_closes_moves_to_a_new_tab() {
    for (opening, quitting, quit_first) in [
        (true, false, false),
        (false, true, true),
        (true, true, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.json");
        let mut app = load_session(&[], &path, None);
        attach_placeholder(&mut app);
        if opening {
            let mut receipt = app.command("ced.open", json!({"paths":["/tmp/one.txt"]}));
            let open = app.job("open");
            app.attach(&open);
            assert_eq!(receipt.try_recv().unwrap().0, 0);
        }
        let mut quit = quit_first.then(|| app.command("app.quit", json!({})));
        // The close job has looked at the placeholder; the key lands after that.
        let close = app.job("close");
        let (rc, _) = app.answered("ced.type", json!({"tab":0,"text":"late"}));
        assert_eq!(rc, 0);
        if quitting && !quit_first {
            quit = Some(app.command("app.quit", json!({})));
        }
        if let Some(quit) = quit.as_mut() {
            assert!(quit.try_recv().is_err(), "quit waits for the close");
        }
        app.complete_job(&close, 0, json!({}));
        let open = app.job("open");
        assert_eq!(open["payload"]["args"]["text"], "late");
        if let Some(quit) = quit.as_mut() {
            assert!(quit.try_recv().is_err(), "quit waits for the new tab");
            let (_, state) = app.answered("ced.specimen", json!({}));
            assert_eq!(state["window_close"], false);
        }
        app.attach(&open);
        if let Some(quit) = quit.as_mut() {
            assert_eq!(quit.try_recv().unwrap().0, 0);
        }
        let tab = if opening { 2 } else { 1 };
        let (_, kept) = app.answered("ced.state", json!({"tab":tab,"text":true}));
        assert_eq!(kept["text"], "late");
        let state = app.docs.call("state", &tab.to_string(), json!({})).unwrap();
        assert_eq!(
            state["selection"]["head"]["offset"], 4,
            "caret after the text"
        );
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["tabs"].as_array().unwrap().len(), tab);
        let (_, state) = app.answered("ced.specimen", json!({}));
        assert_eq!(state["window_close"], quitting);
    }
}

#[test]
fn opening_a_recovered_document_closes_the_pristine_placeholder() {
    let root = tempfile::tempdir().unwrap();
    let mut app = load_session(&[], &root.path().join("session.json"), None);
    attach_placeholder(&mut app);
    app.event("viu.timer", json!({"value":{"kind":"recovery-survey"}}));
    let survey = app.job("recovered-list");
    app.complete_job(
        &survey,
        0,
        json!({"buffers":[{"buffer":"b9","recovery_id":"kept","path":null,"bytes":5,"recovered":true,"holders":[]}]}),
    );
    app.event(
        "ced.intent",
        json!({"id":"recovered-dialog","action":"answer","value":{"choice":"recover:b9"}}),
    );
    let open = app.job("open");
    assert_eq!(open["payload"]["args"]["recovery_id"], "kept");
    app.attach(&open);
    let close = app.job("close");
    assert_eq!(close["payload"]["document"], "0");
    assert_eq!(close["payload"]["force"], false);
    app.complete_job(&close, 0, json!({}));
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(tabs["tabs"][0]["tab"], 1);
    assert_eq!(tabs["active"], 1);
}

#[test]
fn closing_the_last_file_opens_a_new_placeholder() {
    for restored in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.json");
        let file = "/tmp/ced-last.txt";
        let launch = if restored { vec![] } else { vec![file.into()] };
        let mut app = load_session(&launch, &path, restored.then_some(file));
        let mut launched = (!restored).then(|| app.command("ced.open", json!({"paths":[file]})));
        let open = app.job("open");
        app.attach(&open);
        if let Some(receipt) = launched.as_mut() {
            assert_eq!(receipt.try_recv().unwrap().0, 0);
        }
        let (_, tabs) = app.answered("ced.tabs", json!({}));
        assert!(tabs["tabs"][0].get("placeholder").is_none());
        let mut receipt = app.command("ced.execute", json!({"id":"file.close","params":{"tab":1}}));
        let close = app.job("close");
        assert_eq!(close["payload"]["document"], "1");
        app.complete_job(&close, 0, json!({}));
        assert_eq!(receipt.try_recv().unwrap().0, 0);
        let open = app.job("open");
        assert_eq!(open["payload"]["document"], "2");
        assert_eq!(open["payload"]["placeholder"], true);
        assert_eq!(
            open["payload"]["args"],
            json!({"text":"","language":"text"})
        );
        app.attach(&open);
        assert!(app.jobs("open").is_empty());
        let (_, tabs) = app.answered("ced.tabs", json!({}));
        assert_eq!(tabs["active"], 2);
        assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
        assert_eq!(tabs["tabs"][0]["placeholder"], true);
        assert_eq!(tabs["tabs"][0]["dirty"], false);
        let publish = app.job("action-publish");
        app.complete_job(&publish, 0, json!({}));

        let mut opened = app.command("ced.open", json!({"paths":["/tmp/ced-next.txt"]}));
        let open = app.job("open");
        app.attach(&open);
        assert_eq!(opened.try_recv().unwrap().1["tabs"][0]["tab"], 3);
        let close = app.job("close");
        assert_eq!(close["payload"]["document"], "2");
        assert_eq!(close["payload"]["placeholder"], true);
        app.complete_job(&close, 0, json!({}));
        assert!(app.jobs("open").is_empty());
        let (_, tabs) = app.answered("ced.tabs", json!({}));
        assert_eq!(tabs["active"], 3);
        assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
        assert!(tabs["tabs"][0].get("placeholder").is_none());
    }
}

#[test]
fn a_file_closed_before_the_unused_tab_it_replaced_still_leaves_a_document() {
    let root = tempfile::tempdir().unwrap();
    let mut app = load_session(&[], &root.path().join("session.json"), None);
    attach_placeholder(&mut app);
    let mut opened = app.command("ced.open", json!({"paths":["/tmp/ced-brief.txt"]}));
    let open = app.job("open");
    app.attach(&open);
    assert_eq!(opened.try_recv().unwrap().0, 0);
    let unused = app.job("close");
    assert_eq!(unused["payload"]["document"], "0");
    assert_eq!(unused["payload"]["placeholder"], true);

    let mut closed = app.command("ced.execute", json!({"id":"file.close","params":{"tab":1}}));
    let file = app
        .jobs("close")
        .into_iter()
        .find(|job| job["payload"]["document"] == "1")
        .unwrap();
    app.complete_job(&file, 0, json!({}));
    assert_eq!(closed.try_recv().unwrap().0, 0);
    assert!(app.jobs("open").is_empty());
    app.complete_job(&unused, 0, json!({}));

    let open = app.job("open");
    assert_eq!(open["payload"]["document"], "2");
    assert_eq!(open["payload"]["placeholder"], true);
    app.attach(&open);
    assert!(app.jobs("close").is_empty());
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["active"], 2);
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(tabs["tabs"][0]["placeholder"], true);
}

#[test]
fn closing_the_only_unused_tab_is_disabled_and_refused_on_the_bus() {
    let root = tempfile::tempdir().unwrap();
    let mut app = load_session(&[], &root.path().join("session.json"), None);
    attach_placeholder(&mut app);
    let (rc, body) = app.answered("ced.execute", json!({"id":"file.close","params":{"tab":0}}));
    assert_eq!(rc, 10);
    assert_eq!(body["error_code"], "CONFLICT");
    assert_eq!(body["message"], "The only tab is an unused document");
    assert_eq!(body["hint"]["command"], "ced.tabs");
    assert_eq!(
        body["hint"]["reason"],
        "ced.tabs marks this tab placeholder: true"
    );
    let (_, actions) = app.answered("ced.actions", json!({}));
    let close = actions["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "file.close")
        .unwrap();
    assert_eq!(close["enabled"], false);
    app.event("ced.key", json!({"id":"file.close"}));
    app.event(
        "ced.intent",
        json!({"id":"tabs","action":"close","value":"0"}),
    );
    assert!(app.jobs("close").is_empty());
    assert!(app.jobs("open").is_empty());
    assert!(app.jobs("action-publish").is_empty());
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["active"], 0);
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(tabs["tabs"][0]["placeholder"], true);
}

#[test]
fn editing_the_only_unused_tab_brings_back_its_cross() {
    let root = tempfile::tempdir().unwrap();
    let mut app = load_session(&[], &root.path().join("session.json"), None);
    attach_placeholder(&mut app);
    assert_eq!(app.model["tabs"]["initial"]["items"][0]["closable"], false);
    app.event("ced.draft", json!({"text":"draft"}));
    assert_eq!(app.model["tabs"]["initial"]["items"][0]["dirty"], true);
    assert!(
        app.model["tabs"]["initial"]["items"][0]
            .get("closable")
            .is_none()
    );
}

/// A file opened and closed while the session is still being read leaves an
/// unused document for a moment. The restored file then takes its place.
#[test]
fn a_close_during_the_session_load_leaves_only_the_restored_tab() {
    for restored_first in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let ced = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced");
        let bundle = viu::launch::load(&ced, &["/tmp/ced-brief.txt".into()]).unwrap();
        let mut app = App::with_bundle(bundle, viu::documents::Documents::default());
        app.event("bus.connected", json!({}));
        let load = app.job("session-load");
        let probe = app.job("probe");
        app.complete_job(&probe, 0, json!({"epoch":"12345678"}));

        let mut opened = app.command("ced.open", json!({"paths":["/tmp/ced-brief.txt"]}));
        let open = app.job("open");
        app.attach(&open);
        assert_eq!(opened.try_recv().unwrap().0, 0);
        let mut closed = app.command("ced.execute", json!({"id":"file.close","params":{"tab":1}}));
        let close = app.job("close");
        app.complete_job(&close, 0, json!({}));
        assert_eq!(closed.try_recv().unwrap().0, 0);
        let unused = app.job("open");
        assert_eq!(unused["payload"]["placeholder"], true);

        app.complete_job(
            &load,
            0,
            json!({"path":root.path().join("session.json"),"value":{"version":1,"active":0,
                "tabs":[{"path":"/tmp/ced-restored.txt","caret":0,"first_line":1}],"recent":[]}}),
        );
        let restored = app
            .jobs("open")
            .into_iter()
            .find(|job| job["payload"]["args"]["path"] == "/tmp/ced-restored.txt")
            .unwrap();
        for job in if restored_first {
            [&restored, &unused]
        } else {
            [&unused, &restored]
        } {
            app.attach(job);
        }
        let close = app.job("close");
        assert_eq!(close["payload"]["placeholder"], true);
        app.complete_job(&close, 0, json!({}));
        assert!(app.jobs("open").is_empty());
        let (_, tabs) = app.answered("ced.tabs", json!({}));
        assert_eq!(
            tabs["tabs"].as_array().unwrap().len(),
            1,
            "{restored_first}"
        );
        assert_eq!(tabs["tabs"][0]["path"], "/tmp/ced-restored.txt");
        assert!(tabs["tabs"][0].get("placeholder").is_none());
    }
}

/// Answer the save of `document` that is running: with this refusal, or as done.
fn answer_save(app: &mut App, document: &str, refusal: Option<&Value>) {
    let io = app
        .jobs("io")
        .into_iter()
        .find(|job| job["payload"]["document"] == document)
        .expect("a save is running");
    let request = &io["payload"]["request"];
    assert_eq!(request["command"], "edit.save");
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    let asked: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
    let row = document.parse::<usize>().unwrap() - 1;
    let done = json!({"buffer":asked["buffer"],"epoch":"12345678","path":tabs["tabs"][row]["path"],"rev":0,"saved_rev":0,
        "file_bytes":11,"disk":"clean","durable":true,"warning":null});
    let (rc, body) = refusal.map_or((0, &done), |r| (10, r));
    app.docs
        .call(
            "reply",
            document,
            json!({"op_id":request["op_id"],"rc":rc,"body":body}),
        )
        .unwrap();
    app.complete_job(&io, 0, json!({}));
}

#[test]
fn a_refused_save_says_why_until_the_document_is_saved_or_closed() {
    let refusal = json!({"error_code":"CONFLICT","message":"/tmp/contract.rs was not saved: a folder on its path now leads to another place"});
    let why = "a folder on its path now leads to another place";
    // The key, the toolbar and Save All.
    for (name, body) in [
        ("ced.key", json!({"id":"file.save"})),
        (
            "viu.frame.intent",
            json!({"id":"toolbar","value":{"command":"save"}}),
        ),
        ("ced.key", json!({"id":"file.save_all"})),
    ] {
        let mut app = App::new();
        app.event(name, body.clone());
        answer_save(&mut app, "1", Some(&refusal));
        assert!(app.status_line().contains(why), "{}", app.status_line());
        app.event(name, body);
        answer_save(&mut app, "1", None);
        assert_eq!(app.status_line(), "");
    }
    // Closed instead.
    let mut app = App::new();
    app.event("ced.key", json!({"id":"file.save"}));
    answer_save(&mut app, "1", Some(&refusal));
    assert!(app.status_line().contains(why));
    app.event("ced.key", json!({"id":"file.close"}));
    let close = app.job("close");
    app.complete_job(&close, 0, json!({}));
    assert!(!app.status_line().contains(why), "{}", app.status_line());
    // A program's save: the program has the answer.
    for (name, body) in [
        ("ced.execute", json!({"id":"file.save"})),
        ("ced.command", json!({"op":"save"})),
    ] {
        let mut app = App::new();
        let _call = app.command(name, body);
        answer_save(&mut app, "1", Some(&refusal));
        assert_eq!(app.status_line(), "", "{name}");
    }
}

#[test]
fn each_refused_save_keeps_its_own_words() {
    let mut app = App::new();
    let _call = app.command("ced.open", json!({"paths":["/tmp/second.rs"]}));
    let open = app.job("open");
    assert_eq!(open["payload"]["document"], "2");
    app.attach(&open);
    app.event("ced.key", json!({"id":"file.save_all"}));
    let first = json!({"error_code":"CONFLICT","message":"/tmp/contract.rs was not saved"});
    // These words do not name their file, so the line does.
    let second = json!({"error_code":"IO_ERROR","message":"the disk is full"});
    answer_save(&mut app, "1", Some(&first));
    answer_save(&mut app, "2", Some(&second));
    let (one, two) = (
        "Failed: /tmp/contract.rs was not saved",
        "Failed: /tmp/second.rs: the disk is full",
    );
    assert_eq!(app.status_line(), format!("{one} · {two}"));
    app.event("ced.key", json!({"id":"file.save"}));
    answer_save(&mut app, "2", None);
    assert_eq!(app.status_line(), one);
}

#[test]
fn an_unused_document_saved_while_empty_can_be_closed() {
    let root = tempfile::tempdir().unwrap();
    let mut app = load_session(&[], &root.path().join("session.json"), None);
    let open = app.job("open");
    let mut server = app.attach(&open);
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["tabs"][0]["placeholder"], true);

    let _saved = app.command(
        "ced.execute",
        json!({"id":"file.save_as","params":{"args":{"path":root.path().join("empty.txt")}}}),
    );
    let io = app.job("io");
    let request = &io["payload"]["request"];
    assert_eq!(request["command"], "edit.save");
    let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
    let reply = server.handle("ced", "edit.save", &body);
    assert_eq!(reply.rc, 0);
    app.docs
        .call(
            "reply",
            "0",
            json!({"op_id":request["op_id"],"rc":reply.rc,"body":reply.body}),
        )
        .unwrap();
    app.complete_job(&io, 0, json!({}));

    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert!(tabs["tabs"][0]["path"].is_string());
    assert!(tabs["tabs"][0].get("placeholder").is_none());
    let (_, actions) = app.answered("ced.actions", json!({}));
    let close = actions["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "file.close")
        .unwrap();
    assert_eq!(close["enabled"], true);
}

#[test]
fn restart_failure_blocks_more_typing_and_offers_the_draft_before_exit() {
    let mut app = App::new();
    app.event(
        "noded.props.changed",
        json!({"path":"services.registered","new":["edit"]}),
    );
    let probe = app.job("probe");
    app.complete_job(&probe, 0, json!({"epoch":"87654321"}));
    let reopen = app.job("reattach");
    assert_eq!(app.model["editor"]["properties"]["read_only"], false);
    assert_eq!(app.answered("ced.type", json!({"text":"draft"})).0, 0);
    app.complete_job(&reopen, 10, json!({"message":"file gone"}));
    assert_eq!(app.model["editor"]["properties"]["read_only"], true);
    assert_ne!(app.answered("ced.type", json!({"text":"lost"})).0, 0);
    assert_eq!(app.model["show_notice"], true);
    assert_ne!(app.answered("app.quit", json!({})).0, 0);
    app.event("viu.frame.close", json!({}));
    let (_, state) = app.answered("ced.specimen", json!({}));
    assert_eq!(state["window_close"], false);
    assert_eq!(state["close_dialog"], "1");
    let (_, tab) = app.answered("ced.state", json!({"text":true}));
    assert!(tab["text"].as_str().unwrap().contains("draft"));
    let draft = app.docs.call("copy-draft", "1", json!({})).unwrap();
    assert_eq!(draft["text"], tab["text"]);
    app.event(
        "ced.intent",
        json!({"id":"close-dialog","action":"answer","value":{"choice":"cancel"}}),
    );
    let retry = json!({"value":{"kind":"reattach","document":"1"}});
    app.event("viu.timer", retry.clone());
    let reopen = app.job("reattach");
    assert_eq!(app.model["editor"]["properties"]["read_only"], true);
    let mut server = editor_model::fake::FakeEditd::new("87654321");
    let buffer = server.create(Some("/tmp/contract.rs"), "λ one\ntwo\n");
    let open = server.handle("ced", "edit.open", &json!({"path":"/tmp/contract.rs"}));
    app.docs.call("reattach", "1", open.body).unwrap();
    fixture::settle(&app.docs, "1", &mut server);
    app.complete_job(&reopen, 0, json!({}));
    assert_eq!(tab["text"], server.text(&buffer));
    assert_eq!(app.model["editor"]["properties"]["read_only"], false);
    assert_eq!(app.model["show_notice"], false);
    app.event("viu.timer", retry);
    assert!(app.jobs("reattach").is_empty());
}

#[test]
fn restart_does_not_write_the_session_for_each_key() {
    let root = tempfile::tempdir().unwrap();
    let mut app = load_session(&[], &root.path().join("session.json"), None);
    attach_placeholder(&mut app);
    app.docs.call("epoch", "0", json!({})).unwrap();
    let mut saved = Value::Null;
    for key in ["a", "b", "c"] {
        assert_eq!(app.answered("ced.type", json!({"text":key})).0, 0);
        let (_, state) = app.answered("ced.specimen", json!({}));
        if key == "a" {
            saved = state["session_seen"].clone();
        }
        assert_eq!(state["session_seen"], saved);
        assert_eq!(app.jobs("reattach").len(), 1);
        assert!(app.jobs("io").is_empty());
    }
}

#[test]
fn a_file_that_stays_gone_is_reported_once_while_ced_keeps_trying() {
    fn finish(app: &mut App, kind: &str, rc: u8, body: Value) {
        app.event("test.job", json!({"kind":kind}));
        app.complete_job(
            &json!({"id":"status-test","kind":kind,"payload":{}}),
            rc,
            body,
        );
    }
    let newer = "Failed: Something newer";
    let gone = json!({"message":"/tmp/contract.rs does not exist","reason":"file_not_found"});
    let retry = json!({"value":{"kind":"reattach","document":"1"}});
    let mut app = App::new();
    finish(&mut app, "probe", 0, json!({"epoch":"87654321"}));
    let job = app.job("reattach");
    app.complete_job(&job, 10, gone.clone());
    let missing = "Failed: /tmp/contract.rs does not exist";
    assert_eq!(app.status_line(), missing);

    let both = format!("{newer} · {missing}");
    finish(&mut app, "show", 10, json!({"message":"Something newer"}));
    for _ in 0..2 {
        app.event("viu.timer", retry.clone());
        let job = app.job("reattach");
        app.complete_job(&job, 10, gone.clone());
        assert_eq!(app.status_line(), both);
    }

    app.event(
        "noded.props.changed",
        json!({"path":"services.registered","new":["edit","another-service"]}),
    );
    let probe = app.job("probe");
    app.complete_job(&probe, 0, json!({"epoch":"87654321"}));
    assert!(app.jobs("reattach").is_empty(), "keep the pending retry");
    app.event("viu.timer", retry.clone());
    let job = app.job("reattach");
    app.complete_job(&job, 10, gone);
    assert_eq!(app.status_line(), both);

    app.event("viu.timer", retry);
    let job = app.job("reattach");
    app.complete_job(&job, 10, json!({"message":"Permission denied"}));
    let denied = format!("{newer} · /tmp/contract.rs: Failed: Permission denied");
    assert_eq!(app.status_line(), denied);

    // A new edit service starts afresh: nothing is missing until it says so.
    finish(&mut app, "probe", 0, json!({"epoch":"abcdef12"}));
    assert_eq!(app.status_line(), newer);
    let job = app.job("reattach");
    app.complete_job(&job, 10, json!({"message":"Permission denied"}));
    assert_eq!(app.status_line(), denied);
}

#[test]
fn two_missing_files_stay_in_the_status_until_each_recovers() {
    let mut app = App::new();
    let _opened = app.command("ced.open", json!({"paths":["/tmp/other.txt"]}));
    let open = app.job("open");
    app.attach(&open);
    app.event(
        "noded.props.changed",
        json!({"path":"services.registered","new":["edit"]}),
    );
    let probe = app.job("probe");
    let epoch = "87654321";
    app.complete_job(&probe, 0, json!({"epoch":epoch}));
    let jobs = app.jobs("reattach");
    assert_eq!(jobs.len(), 2);
    let contract = "Failed: /tmp/contract.rs does not exist";
    let other = "Failed: /tmp/other.txt does not exist";
    for job in &jobs {
        let path = job["payload"]["args"]["path"].as_str().unwrap();
        app.complete_job(job, 10, json!({"message":format!("{path} does not exist")}));
        app.event("test.job", json!({"kind":"show"}));
        app.complete_job(
            &json!({"id":"status-test","kind":"show","payload":{}}),
            10,
            json!({"message":"Something newer"}),
        );
    }
    let newer = "Failed: Something newer";
    assert!(
        app.status_line().starts_with(newer),
        "{}",
        app.status_line()
    );
    assert!(
        app.status_line().contains(contract),
        "{}",
        app.status_line()
    );
    assert!(app.status_line().contains(other), "{}", app.status_line());

    let retry = json!({"value":{"kind":"reattach","document":"1"}});
    app.event("viu.timer", retry.clone());
    let reattach = app.job("reattach");
    let mut server = editor_model::fake::FakeEditd::new(epoch);
    server.create(Some("/tmp/contract.rs"), "λ one\ntwo\n");
    let open = server.handle("ced", "edit.open", &json!({"path":"/tmp/contract.rs"}));
    assert_eq!(open.rc, 0);
    app.docs.call("reattach", "1", open.body).unwrap();
    fixture::settle(&app.docs, "1", &mut server);
    app.complete_job(&reattach, 0, json!({}));
    assert_eq!(app.status_line(), format!("{newer} · {other}"));

    app.docs.call("epoch", "1", json!({})).unwrap();
    app.event("viu.timer", retry);
    let reattach = app.job("reattach");
    app.complete_job(
        &reattach,
        10,
        json!({"message":"/tmp/contract.rs does not exist"}),
    );
    assert!(
        app.status_line().contains(contract),
        "{}",
        app.status_line()
    );
    assert!(app.status_line().contains(other), "{}", app.status_line());
}

fn close_last_restored_file(app: &mut App) {
    let open = app.job("open");
    app.attach(&open);
    let mut receipt = app.command("ced.execute", json!({"id":"file.close"}));
    let close = app.job("close");
    app.complete_job(&close, 0, json!({}));
    assert_eq!(receipt.try_recv().unwrap().0, 0);
    let published = app.job("action-publish");
    app.complete_job(&published, 0, json!({}));
}

#[test]
fn typing_in_the_replacement_enables_close_and_prompts_for_unsaved_text() {
    for choice in ["discard", "save"] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.json");
        let mut app = load_session(&[], &path, Some("/tmp/ced-last.txt"));
        close_last_restored_file(&mut app);
        let open = app.job("open");
        assert_eq!(open["payload"]["document"], "2");
        let mut server = app.attach(&open);
        app.docs
            .call("command", "2", json!({"name":"insert","text":"keep me"}))
            .unwrap();
        fixture::settle(&app.docs, "2", &mut server);
        app.event("ced.intent", json!({"id":"editor"}));
        let (_, tabs) = app.answered("ced.tabs", json!({}));
        assert!(tabs["tabs"][0].get("placeholder").is_none());
        assert_eq!(tabs["tabs"][0]["dirty"], true);

        app.event("ced.key", json!({"id":"file.close"}));
        let close = app.job("close");
        assert_eq!(close["payload"]["prompt"], true);
        assert_eq!(close["payload"]["force"], false);
        app.complete_job(&close, 10, json!({"reason":"dirty"}));
        let (_, state) = app.answered("ced.specimen", json!({}));
        assert_eq!(state["close_dialog"], "2");
        assert!(app.jobs("open").is_empty());
        let published = app.job("action-publish");
        app.complete_job(&published, 0, json!({}));
        app.event(
            "ced.intent",
            json!({"id":"close-dialog","action":"answer","value":{"choice":choice}}),
        );
        if choice == "save" {
            let (_, state) = app.answered("ced.specimen", json!({}));
            assert_eq!(state["save_dialog"], true);
            assert!(app.jobs("close").is_empty());
            app.event(
                "ced.intent",
                json!({"id":"save-dialog","action":"answer","value":{"choice":"ok","field":root.path().join("kept.txt")}}),
            );
            let io = app.job("io");
            let request = &io["payload"]["request"];
            assert_eq!(request["command"], "edit.save");
            assert!(app.jobs("close").is_empty());
            let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
            let reply = server.handle("ced", "edit.save", &body);
            assert_eq!(reply.rc, 0);
            app.docs
                .call(
                    "reply",
                    "2",
                    json!({"op_id":request["op_id"],"rc":reply.rc,"body":reply.body}),
                )
                .unwrap();
            app.complete_job(&io, 0, json!({}));
        }
        let close = app.job("close");
        assert_eq!(close["payload"]["document"], "2");
        assert_eq!(close["payload"]["force"], choice == "discard");
        app.complete_job(&close, 0, json!({}));
        let open = app.job("open");
        assert_eq!(open["payload"]["document"], "3");
        app.attach(&open);
        let (_, tabs) = app.answered("ced.tabs", json!({}));
        assert_eq!(tabs["active"], 3);
        assert_eq!(tabs["tabs"][0]["placeholder"], true);
    }
}

#[test]
fn quitting_after_last_close_saves_no_tabs_and_does_not_open_another() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.json");
    let mut app = load_session(&[], &path, Some("/tmp/ced-last.txt"));
    close_last_restored_file(&mut app);
    let open = app.job("open");
    app.attach(&open);
    let mut quit = app.command("app.quit", json!({}));
    let close = app.job("close");
    assert_eq!(close["payload"]["document"], "2");
    app.complete_job(&close, 0, json!({}));
    assert_eq!(quit.try_recv().unwrap().0, 0);
    assert!(app.jobs("open").is_empty());
    let (_, state) = app.answered("ced.specimen", json!({}));
    assert_eq!(state["window_close"], true);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(saved["tabs"], json!([]));
    assert!(saved["active"].is_null());
}

#[test]
fn closing_while_an_open_is_running_does_not_open_a_placeholder() {
    let root = tempfile::tempdir().unwrap();
    let mut app = load_session(
        &[],
        &root.path().join("session.json"),
        Some("/tmp/ced-last.txt"),
    );
    let open = app.job("open");
    app.attach(&open);
    let mut opened = app.command("ced.open", json!({"paths":["/tmp/ced-next.txt"]}));
    let open = app.job("open");
    let mut closed = app.command("ced.execute", json!({"id":"file.close","params":{"tab":1}}));
    let close = app.job("close");
    app.complete_job(&close, 0, json!({}));
    assert_eq!(closed.try_recv().unwrap().0, 0);
    assert_eq!(app.jobs("open"), vec![open.clone()]);
    app.attach(&open);
    assert_eq!(opened.try_recv().unwrap().0, 0);
    assert!(app.jobs("open").is_empty());
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["active"], 2);
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
    assert!(tabs["tabs"][0].get("placeholder").is_none());
}

#[test]
fn a_failed_open_that_a_close_waited_for_still_leaves_a_document() {
    let root = tempfile::tempdir().unwrap();
    let mut app = load_session(
        &[],
        &root.path().join("session.json"),
        Some("/tmp/ced-last.txt"),
    );
    let open = app.job("open");
    app.attach(&open);
    let _opened = app.command(
        "ced.open",
        json!({"paths":["/tmp/ced-gone-a.txt","/tmp/ced-gone-b.txt"]}),
    );
    let failing = app.jobs("open");
    assert_eq!(failing.len(), 2);
    let mut closed = app.command("ced.execute", json!({"id":"file.close","params":{"tab":1}}));
    let close = app.job("close");
    app.complete_job(&close, 0, json!({}));
    assert_eq!(closed.try_recv().unwrap().0, 0);

    app.complete_job(&failing[0], 10, json!({"message":"File unavailable"}));
    assert_eq!(app.jobs("open"), vec![failing[1].clone()]);
    app.complete_job(&failing[1], 10, json!({"message":"File unavailable"}));
    let open = app.job("open");
    assert_eq!(open["payload"]["document"], "4");
    assert_eq!(open["payload"]["placeholder"], true);
    app.attach(&open);
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["active"], 4);
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(tabs["tabs"][0]["placeholder"], true);
    let (_, state) = app.answered("ced.specimen", json!({}));
    assert_eq!(state["status"], "Failed: File unavailable");
}

#[test]
fn a_refused_replacement_open_leaves_the_window_empty_without_retrying() {
    let root = tempfile::tempdir().unwrap();
    let mut app = load_session(
        &[],
        &root.path().join("session.json"),
        Some("/tmp/ced-last.txt"),
    );
    close_last_restored_file(&mut app);
    let open = app.job("open");
    app.complete_job(&open, 10, json!({"message":"Editor unavailable"}));
    app.event("viu.timer", json!({"value":{"kind":"drain"}}));
    assert!(app.jobs("open").is_empty());
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs, json!({"tabs":[],"active":null}));
    let (_, state) = app.answered("ced.specimen", json!({}));
    assert_eq!(state["status"], "Failed: Editor unavailable");
    assert!(state["placeholder"].is_null());
}

#[test]
fn saving_and_closing_the_last_mail_draft_opens_a_placeholder() {
    let root = tempfile::tempdir().unwrap();
    let session = root.path().join("session.json");
    let mut app = load_session(&[], &session, Some("/tmp/ced-draft.md"));
    let open = app.job("open");
    fixture::seed(&app.docs, "1", "/tmp/ced-draft.md", "Body");
    app.complete_job(&open, 0, json!({}));
    let classify = app.job("classify");
    let headers = json!({"from":"","to":"","cc":"","bcc":"","reply_to":"","subject":"Draft","in_reply_to":null,"references":[],"attachments":[]});
    app.complete_job(
        &classify,
        0,
        json!({"kind":"mail","path":"/tmp/ced-draft.md","disk":"---\nmail-subject: Draft\n---\nBody","body":"Body","headers":headers,"saved_headers":headers,"body_hash":"same","saved_body_hash":"same","hash_gen":1,"saving":false,"sending":false,"parked":false,"undo":[],"redo":[]}),
    );
    let seed = app.job("mail-seed");
    app.complete_job(&seed, 0, json!({}));
    let (_, state) = app.answered("ced.state", json!({}));
    assert_eq!(state["mail"]["headers"]["subject"], "Draft");

    let mut receipt = app.command(
        "ced.execute",
        json!({"id":"file.close","params":{"args":{"save":true}}}),
    );
    let save = app.job("mail-save");
    assert!(app.jobs("close").is_empty());
    app.complete_job(&save, 0, json!({"text":"Body","hash":"same"}));
    let close = app.job("close");
    assert_eq!(close["payload"]["document"], "1");
    app.complete_job(&close, 0, json!({}));
    assert_eq!(receipt.try_recv().unwrap().0, 0);
    let open = app.job("open");
    assert_eq!(open["payload"]["document"], "2");
    app.attach(&open);
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(tabs["tabs"][0]["placeholder"], true);
}

#[test]
fn a_stalled_or_unavailable_editd_does_not_block_quit() {
    for stalled in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut app = load_session(&[], &root.path().join("session.json"), None);
        attach_placeholder(&mut app);
        let mut quit = app.command("app.quit", json!({}));
        let close = app.job("close");
        assert!(quit.try_recv().is_err());
        if stalled {
            app.event("viu.timer", json!({"value":{"kind":"placeholder-exit"}}));
        } else {
            app.complete_job(&close, 20, json!("editd unavailable"));
        }
        assert_eq!(quit.try_recv().unwrap().0, 0);
        let (_, state) = app.answered("ced.specimen", json!({}));
        assert_eq!(state["window_close"], true);
    }
}

fn ced_frame(ctx: &egui::Context, view: &mut viu::view::SceneView, events: Vec<egui::Event>) {
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 720.0),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            view.show(ui);
        },
    )
    .drop_without_applying_deltas();
}

#[test]
fn typing_across_an_edit_restart_reaches_the_untouched_scratch() {
    let root = tempfile::tempdir().unwrap();
    let mut app = load_session(&[], &root.path().join("session.json"), None);
    attach_placeholder(&mut app);
    let scene = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced"),
        &[],
    )
    .unwrap()
    .scene;
    let mut view = viu::gold_frame::mount(&scene, app.model.clone()).unwrap();
    view.set_documents(app.docs.clone());
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    ced_frame(&ctx, &mut view, vec![]);
    let state = app.docs.call("state", "0", json!({})).unwrap();
    assert_eq!(state["dirty"], false);
    ced_frame(&ctx, &mut view, vec![egui::Event::Text("d".into())]);
    app.event("ced.intent", json!({"id":"editor"}));
    assert!(app.jobs("classify").is_empty());
    let lost = app.job("io");
    assert_eq!(lost["payload"]["request"]["command"], "edit.insert");

    app.event(
        "noded.props.changed",
        json!({"path":"services.registered","new":["edit"]}),
    );
    let probe = app.job("probe");
    app.complete_job(&probe, 0, json!({"epoch":"87654321"}));
    let reattach = app.job("reattach");
    let state = app.docs.call("state", "0", json!({})).unwrap();
    assert_eq!(state["phase"], "detached");
    assert_eq!(state["dirty"], true);
    app.complete_job(&lost, 0, json!({}));
    view.apply_model(app.model.clone()).unwrap();
    ced_frame(&ctx, &mut view, vec![egui::Event::Text("r".into())]);

    let mut server = editor_model::fake::FakeEditd::new("87654321");
    let open = server.handle("ced", "edit.open", &json!({"text":""}));
    let buffer = open.body["buffer"].as_str().unwrap().to_owned();
    app.docs.call("reattach", "0", open.body).unwrap();
    app.complete_job(&reattach, 0, json!({}));
    let io = app.job("io");
    let request = &io["payload"]["request"];
    assert_eq!(request["command"], "edit.get");
    let args = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
    let snapshot = server.handle("ced", "edit.get", &args);
    view.apply_model(app.model.clone()).unwrap();
    for ch in ["a", "f", "t"] {
        ced_frame(&ctx, &mut view, vec![egui::Event::Text(ch.into())]);
        app.event("ced.intent", json!({"id":"editor"}));
        assert_eq!(app.job("io")["id"], io["id"]);
        assert!(app.jobs("reattach").is_empty());
        view.apply_model(app.model.clone()).unwrap();
    }
    app.docs
        .call(
            "reply",
            "0",
            json!({"op_id":request["op_id"],"rc":snapshot.rc,"body":snapshot.body}),
        )
        .unwrap();
    fixture::settle(&app.docs, "0", &mut server);
    let state = app.docs.call("state", "0", json!({})).unwrap();
    assert_eq!(state["phase"], "live");
    assert_eq!(server.text(&buffer), "draft", "{state}");
    assert_eq!(state["selection"]["head"]["offset"], 5);
    assert_eq!(state["selection"]["anchor"]["offset"], 5);
    assert_eq!(state["detached_copy"], false);
    assert_eq!(state["dirty"], true);
}

#[test]
fn document_focus_returns_to_ced_after_startup_recovery_closes() {
    let scene = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced"),
        &[],
    )
    .unwrap()
    .scene;
    let mut app = App::new();
    app.runtime
        .event("viu.timer".into(), json!({"value":{"kind":"drain"}}))
        .unwrap();
    app.ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut model = app.runtime.try_completion().unwrap().model.unwrap();
    model["values"]["recovered-dialog"]["open"] = json!(true);
    let mut waiting = model.clone();
    waiting["has_document"] = json!(false);
    let mut view = viu::gold_frame::mount(&scene, waiting).unwrap();
    view.set_documents(app.docs.clone());
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    let frame = |view: &mut viu::view::SceneView, events| ced_frame(&ctx, view, events);
    frame(&mut view, vec![]);
    let dialog_focus = ctx
        .memory(|m| m.focused())
        .expect("recovery control focused");
    view.apply_model(model.clone()).unwrap();
    frame(&mut view, vec![]);
    frame(&mut view, vec![egui::Event::Text("blocked".into())]);
    assert_eq!(ctx.memory(|m| m.focused()), Some(dialog_focus));
    assert_eq!(
        app.docs.call("read", "1", json!({})).unwrap()["text"],
        "λ one\ntwo\n"
    );

    model["values"]["recovered-dialog"]["open"] = json!(false);
    view.apply_model(model).unwrap();
    frame(&mut view, vec![]);
    frame(&mut view, vec![egui::Event::Text("resumed ".into())]);
    assert_eq!(
        app.docs.call("read", "1", json!({})).unwrap()["text"],
        "resumed λ one\ntwo\n"
    );
}

#[test]
fn job_notice_is_readable_retains_diagnostics_and_clears_on_success() {
    let mut app = App::new();
    app.answered("test.job", json!({}));
    let error = json!({"error_code":"ACTIVATION","message":"Cannot focus the window."});
    app.answered("viu.job.completed", json!({"tag":{"owner":{"id":"status-test","kind":"show","payload":{}}},"rc":10,"body":error}));
    let (_, state) = app.answered("ced.specimen", json!({}));
    assert_eq!(state["status"], "Failed: Cannot focus the window.");
    assert_eq!(state["last_job_error"]["body"], error);
    app.answered("test.job", json!({"kind":"notify"}));
    app.answered("viu.job.completed", json!({"tag":{"owner":{"id":"status-test","kind":"notify","payload":{}}},"rc":0,"body":{"fallback":true,"text":"Unrelated notification"}}));
    let (_, state) = app.answered("ced.specimen", json!({}));
    assert_eq!(state["status"], "Failed: Cannot focus the window.");
    assert_eq!(state["last_job_error"]["body"], error);
    app.answered("test.job", json!({}));
    app.answered("viu.job.completed", json!({"tag":{"owner":{"id":"status-test","kind":"show","payload":{}}},"rc":0,"body":{"shown":true}}));
    let (_, state) = app.answered("ced.specimen", json!({}));
    assert_eq!(state["status"], "");
    assert_eq!(state["last_job_error"]["body"], error);
}

#[test]
fn malformed_notify_success_is_reported_without_faulting() {
    let mut app = App::new();
    for body in [
        json!("unexpected"),
        json!(17),
        Value::Null,
        json!({"fallback":true,"text":17}),
    ] {
        app.answered("test.job", json!({"kind":"notify"}));
        app.answered("viu.job.completed", json!({"tag":{"owner":{"id":"status-test","kind":"notify","payload":{}}},"rc":0,"body":body}));
        let (_, state) = app.answered("ced.specimen", json!({}));
        assert_eq!(state["status"], "Failed: The operation failed.");
        assert_eq!(state["last_job_error"]["body"], body);
    }
}

#[test]
fn non_map_job_failures_keep_diagnostics_and_use_plain_fallback() {
    let mut app = App::new();
    for body in [
        json!("transport stopped"),
        json!(17),
        Value::Null,
        json!({"message":17}),
    ] {
        app.answered("test.job", json!({}));
        app.answered("viu.job.completed", json!({"tag":{"owner":{"id":"status-test","kind":"show","payload":{}}},"rc":10,"body":body}));
        let (_, state) = app.answered("ced.specimen", json!({}));
        assert_eq!(state["status"], "Failed: The operation failed.");
        assert_eq!(state["last_job_error"]["body"], body);
    }
}

#[test]
fn show_forwards_launch_identity_and_holds_past_the_worker_budget() {
    let mut app = App::new();
    app.answered(
        "test.launch",
        json!({"app_id":"example.ced","comp":"comp-status-test"}),
    );
    let mut pending = app.command("ced.show", json!({}));
    assert!(pending.try_recv().is_err());
    let (_, state) = app.answered("ced.specimen", json!({}));
    let job = state["running"]
        .as_object()
        .unwrap()
        .values()
        .find(|j| j["kind"] == "show")
        .unwrap();
    assert_eq!(job["payload"]["app_id"], "example.ced");
    assert_eq!(job["payload"]["comp"], "comp-status-test");
    assert_eq!(job["payload"]["asks"], Value::Null);
    let held = state["waits"]
        .as_object()
        .unwrap()
        .values()
        .find(|w| w["kind"] == "job")
        .unwrap();
    assert!(
        held["timeout_ms"].as_u64().unwrap() > 4 * 15_000,
        "hold must outlast all four sends"
    );
}

#[test]
fn show_names_the_file_requester_it_waits_for() {
    let mut app = App::new();
    app.answered("test.asks", json!({"title":"Save As"}));
    let mut pending = app.command("ced.show", json!({}));
    assert!(pending.try_recv().is_err());
    let (_, state) = app.answered("ced.specimen", json!({}));
    let job = state["running"]
        .as_object()
        .unwrap()
        .values()
        .find(|j| j["kind"] == "show")
        .unwrap();
    assert_eq!(
        job["payload"]["asks"],
        json!({"app_id":"mix.dopus.choose","title":"Save As"})
    );
    let held = state["waits"]
        .as_object()
        .unwrap()
        .values()
        .find(|w| w["kind"] == "job")
        .unwrap();
    assert!(
        held["timeout_ms"].as_u64().unwrap() > 8 * 15_000,
        "hold must outlast five sends, the time to raise and two more sends"
    );
}

#[test]
fn status_without_right_fields_and_priority_error_stay_visible_at_desktop_scales() {
    for scale in [1.0, 2.5] {
        for right in [json!([]), json!(["INS", "Saved"])] {
            for message in [Value::Null, json!("Cannot save the document.")] {
                let ctx = egui::Context::default();
                viu::appearance::install(&ctx);
                ctx.set_pixels_per_point(scale);
                let widget = viu::widgets::Widget::new(
                    "status",
                    "status-line",
                    "",
                    json!({"left":"Long notice 界 ".repeat(300),"right":right,"message":message,"error":false}),
                );
                let mut widgets = viu::widgets::Widgets::default();
                let mut error_colour = egui::Color32::TRANSPARENT;
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(3840.0 / scale, 2160.0 / scale),
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        ui.set_max_size(egui::vec2(3840.0 / scale, 2160.0 / scale));
                        error_colour = ui.visuals().error_fg_color;
                        widgets.begin_frame();
                        widgets.widget(ui, &widget, &json!({}));
                        widgets.finish_frame().unwrap();
                    },
                );
                output.textures_delta.clear();
                let texts: Vec<_> = output
                    .shapes
                    .iter()
                    .filter_map(|s| {
                        if let egui::Shape::Text(t) = &s.shape {
                            Some((s.clip_rect, t))
                        } else {
                            None
                        }
                    })
                    .collect();
                let (clip, left) = texts
                    .iter()
                    .find(|(_, t)| t.galley.text().starts_with("Long notice"))
                    .expect("notice painted");
                let left_bounds = left
                    .galley
                    .rect
                    .translate(left.pos.to_vec2())
                    .intersect(*clip);
                assert!(
                    left_bounds.width() > 10.0,
                    "scale {scale}: visible left text"
                );
                assert!(left.galley.elided, "left text must ellipsise");
                if message.is_string() {
                    let (clip, error) = texts
                        .iter()
                        .find(|(_, t)| t.galley.text() == message.as_str().unwrap())
                        .expect("error has its own label");
                    assert!(!error.galley.elided, "full error message takes priority");
                    assert!(
                        error
                            .galley
                            .job
                            .sections
                            .iter()
                            .all(|s| s.format.color == error_colour)
                    );
                    let bounds = error.galley.mesh_bounds.translate(error.pos.to_vec2());
                    assert!(
                        clip.contains_rect(bounds),
                        "scale {scale}, right={right}: error {bounds:?} outside {clip:?}"
                    );
                    assert!(!left_bounds.intersects(bounds));
                }
                output.drop_without_applying_deltas();
            }
        }
    }
}

#[test]
fn long_status_paint_never_intersects_right_fields_at_desktop_scales() {
    for scale in [1.0, 2.5] {
        let ctx = egui::Context::default();
        viu::appearance::install(&ctx);
        ctx.set_pixels_per_point(scale);
        let widget = viu::widgets::Widget::new(
            "status",
            "status-line",
            "",
            json!({"left":"Long activation failure ".repeat(100),"right":["INS","Rust","UTF-8 · LF","rev 0","Saved"],"icon":"plug"}),
        );
        let mut widgets = viu::widgets::Widgets::default();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(3840.0 / scale, 2160.0 / scale),
                )),
                ..Default::default()
            },
            |ui| {
                ui.set_max_size(egui::vec2(3840.0 / scale, 2160.0 / scale));
                widgets.begin_frame();
                widgets.widget(ui, &widget, &json!({}));
                widgets.finish_frame().unwrap();
            },
        );
        output.textures_delta.clear();
        let mut left = None;
        let mut right = Vec::new();
        for clipped in &output.shapes {
            if let egui::Shape::Text(text) = &clipped.shape {
                let bounds = text
                    .galley
                    .rect
                    .translate(text.pos.to_vec2())
                    .intersect(clipped.clip_rect);
                if text.galley.text().starts_with("Long activation") {
                    left = Some(bounds);
                }
                if ["INS", "Rust", "UTF-8 · LF", "rev 0", "Saved"].contains(&text.galley.text()) {
                    right.push(bounds);
                }
            }
        }
        assert_eq!(right.len(), 5);
        let left = left.expect("left notice painted");
        for field in right {
            assert!(
                !left.intersects(field),
                "scale {scale}: {left:?} intersects {field:?}"
            );
        }
        output.drop_without_applying_deltas();
    }
}

#[test]
fn narrow_status_keeps_the_highest_priority_fields_inside_the_bar() {
    let fields = [
        "INS",
        "text",
        "UTF-8 · LF",
        "rev 0",
        "Modified",
        "Reconnecting…",
        "1 pending",
        "Ln 1, Col 1",
    ];
    let notice = "A long status notice";
    let input = |width| egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 100.0),
        )),
        ..Default::default()
    };
    // The original unbounded row is the reference for a bar that fits.
    let reference_ctx = egui::Context::default();
    viu::appearance::install(&reference_ctx);
    let mut plug = egui::Rect::NOTHING;
    let mut reference = reference_ctx.run_ui(input(1000.0), |ui| {
        ui.spacing_mut().item_spacing.x = ui.ctx().global_style().spacing.item_spacing.x;
        toolkit::bars::status(ui, |ui| {
            let colour = ui.visuals().weak_text_color();
            plug = ui
                .add(viu::icons::image_of(
                    ui.ctx(),
                    viu::icons::Icon::Plug,
                    14.0,
                    colour,
                ))
                .rect;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for field in fields {
                    ui.small(field);
                }
            });
        });
    });
    reference.textures_delta.clear();
    let original: Vec<_> = reference
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((t.galley.text(), t.pos)),
            _ => None,
        })
        .collect();
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    ctx.enable_accesskit();
    let widget = viu::widgets::Widget::new(
        "status",
        "status-line",
        "",
        json!({"left":notice,"right":fields,"icon":"plug"}),
    );
    let mut widgets = viu::widgets::Widgets::default();
    let mut previous_count = fields.len();
    // Include a smaller width where the position field itself needs eliding.
    for width in (64..=1000).rev() {
        let mut output = ctx.run_ui(input(width as f32), |ui| {
            widgets.begin_frame();
            widgets.widget(ui, &widget, &json!({}));
            widgets.finish_frame().unwrap();
        });
        output.textures_delta.clear();
        let mut right = Vec::new();
        for shape in &output.shapes {
            let egui::Shape::Text(text) = &shape.shape else {
                continue;
            };
            let visible = text.visual_bounding_rect().intersect(shape.clip_rect);
            if visible.is_positive() {
                assert!(
                    visible.left() >= plug.right() && visible.right() <= width as f32,
                    "{width}px: {:?} paints at {visible:?} beside plug {plug:?}",
                    text.galley.text()
                );
            }
            if text.galley.text() != notice {
                let bounds = text.galley.rect.translate(text.pos.to_vec2());
                assert!(
                    bounds.left() >= plug.right() && bounds.right() <= width as f32,
                    "{width}px: {:?} is laid out at {bounds:?} beside plug {plug:?}",
                    text.galley.text()
                );
                right.push(text);
            }
        }
        let drawn: Vec<_> = right.iter().map(|text| text.galley.text()).collect();
        assert!(
            !drawn.is_empty() && fields.ends_with(&drawn),
            "{width}px: {drawn:?}"
        );
        // A right-aligned galley is placed by its right edge, so this holds
        // whichever field is now the rightmost.
        assert_eq!(
            right[0].pos.x,
            width as f32 - (1000.0 - original[0].1.x),
            "{width}px: {drawn:?}"
        );
        assert!(drawn.len() <= previous_count, "{width}px: {drawn:?}");
        previous_count = drawn.len();
        for pair in right.windows(2) {
            assert!(pair[0].pos.x > pair[1].pos.x, "{width}px: {drawn:?}");
        }
        if width == 1000 {
            let actual: Vec<_> = right.iter().map(|t| (t.galley.text(), t.pos)).collect();
            assert_eq!(drawn, fields);
            assert_eq!(actual, original);
        }
        if width == 80 {
            assert_eq!(drawn, ["Ln 1, Col 1"]);
            assert!(!right[0].galley.elided);
        }
        if width == 64 {
            assert_eq!(drawn, ["Ln 1, Col 1"]);
            assert!(right[0].galley.elided);
            assert!(
                right[0].galley.rows[0]
                    .glyphs
                    .iter()
                    .any(|glyph| glyph.chr == '…')
            );
            let update = output.platform_output.accesskit_update.as_ref().unwrap();
            for field in fields {
                assert!(
                    update
                        .nodes
                        .iter()
                        .any(|(_, node)| node.value() == Some(field)),
                    "accessibility tree is missing {field:?}"
                );
            }
        }
        output.drop_without_applying_deltas();
    }
}

#[test]
fn a_sliver_of_a_status_bar_paints_inside_itself() {
    let long = "Unbreakable".repeat(20);
    for icon in [json!("plug"), Value::Null] {
        let mut value = json!({"left":"A long status notice","right":["", long, "Ln 1, Col 1"]});
        if !icon.is_null() {
            value["icon"] = icon;
        }
        let ctx = egui::Context::default();
        viu::appearance::install(&ctx);
        let widget = viu::widgets::Widget::new("status", "status-line", "", value);
        let mut widgets = viu::widgets::Widgets::default();
        for width in (16..=200).rev() {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width as f32, 100.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    widgets.begin_frame();
                    widgets.widget(ui, &widget, &json!({}));
                    widgets.finish_frame().unwrap();
                },
            );
            output.textures_delta.clear();
            for shape in &output.shapes {
                let egui::Shape::Text(text) = &shape.shape else {
                    continue;
                };
                assert_ne!(text.galley.text(), long, "{width}px");
                assert!(text.pos.x.is_finite(), "{width}px");
                assert!(shape.clip_rect.is_finite(), "{width}px");
                let visible = text.visual_bounding_rect().intersect(shape.clip_rect);
                assert!(
                    !visible.is_positive()
                        || (visible.left() >= 0.0 && visible.right() <= width as f32),
                    "{width}px: {:?} paints at {visible:?}",
                    text.galley.text()
                );
            }
            output.drop_without_applying_deltas();
        }
    }
}

#[test]
fn gold_info_tabs_state_unicode_selection_and_refusal_shapes() {
    let mut app = App::new();
    let (rc, info) = app.answered("ced.info", json!({}));
    assert_eq!(rc, 0);
    assert_eq!(info["tabs"], 1);
    assert!(info["edit"].is_object());
    assert_eq!(info["headless"], false);
    let (_, tabs) = app.answered("ced.tabs", json!({}));
    assert_eq!(tabs["active"], 1);
    assert_eq!(tabs["tabs"][0]["preview"], "source");
    let (rc, state) = app.answered("ced.state", json!({"text":true}));
    assert_eq!(rc, 0);
    assert_eq!(state["text"], "λ one\ntwo\n");
    assert_eq!(
        state["text_hash"],
        blake3::hash("λ one\ntwo\n".as_bytes()).to_hex().to_string()
    );
    assert!(state["conflicts"].is_array());
    let (rc, selected) = app.answered(
        "ced.select",
        json!({"anchor":{"line":1,"col":2},"head":"end"}),
    );
    assert_eq!(rc, 0);
    assert_eq!(selected["selection"]["anchor"]["offset"], 2);
    let (rc, bad) = app.answered("ced.select", json!({"anchor":1,"head":0}));
    assert_eq!(rc, 10);
    assert_eq!(bad["error_code"], "INVALID_ARGUMENT");
    assert_eq!(bad["reason"], "bad_position");
    let (rc, missing) = app.answered("ced.focus", json!({"tab":999}));
    assert_eq!(rc, 10);
    assert_eq!(missing["error_code"], "NOT_FOUND");
    assert!(missing["reason"].is_null());
    let (rc, typed) = app.answered("ced.type", json!({"text":" replaced"}));
    assert_eq!(rc, 0);
    assert_eq!(typed["tab"], 1);
    assert!(typed["pending"].as_u64().unwrap() > 0);
    assert_eq!(
        app.docs.call("read", "1", json!({})).unwrap()["text"],
        "λ replaced"
    );
}
#[test]
fn gold_waits_are_deferred_and_event_driven_and_validate_exactly_one_condition() {
    let mut app = App::new();
    let (rc, ready) = app.answered("ced.wait", json!({"idle":true,"timeout_ms":1000}));
    assert_eq!(rc, 0);
    assert_eq!(ready["tab"], 1);
    assert_eq!(ready["phase"], "live");
    let (rc, bad) = app.answered("ced.wait", json!({"idle":true,"rev":1,"timeout_ms":1000}));
    assert_eq!(rc, 10);
    assert_eq!(bad["error_code"], "INVALID_ARGUMENT");
    let mut waiting = app.command("ced.wait", json!({"rev":100,"timeout_ms":0}));
    assert!(waiting.try_recv().is_err());
    let (due, _) = app.timers.poll();
    assert_eq!(due.len(), 1);
    app.runtime
        .event("viu.timer".into(), due[0].clone())
        .unwrap();
    app.ready.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(app.runtime.try_completion().unwrap().error.is_none());
    let (rc, body) = waiting.try_recv().unwrap();
    assert_eq!(rc, 10);
    assert_eq!(body["error_code"], "CONFLICT");
    assert_eq!(body["reason"], "timeout");
}

#[test]
fn action_inventory_and_execute_share_native_editor_semantics() {
    let mut app = App::new();
    let (rc, rows) = app.answered("ced.actions", json!({}));
    assert_eq!(rc, 0);
    let rows = rows["actions"].as_array().unwrap();
    assert_eq!(rows.len(), 65);
    assert_eq!(rows[0]["id"], "file.new");
    for id in ["view.mode.light", "view.mode.dark", "view.mode.session"] {
        let row = rows
            .iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("missing {id}"));
        assert_eq!(row["menu"], "View");
        assert_eq!(row["enabled"], true);
    }
    let text_light = |rows: &[Value]| {
        let row = rows.iter().find(|r| r["id"] == "view.text_light").unwrap();
        row["checked"].as_bool().unwrap()
    };
    assert!(!text_light(rows));
    let (rc, failure) = app.answered("ced.execute", json!({"id":"view.text_light"}));
    assert_eq!(rc, 10);
    assert!(failure["message"].as_str().unwrap().contains("not stored"));
    let settings = |revision: &str, light: bool| {
        json!({"appearance":{"mode":"dark"},"state":{"binding":{"instance":"example","profile":"default"},
            "confirmed":true,"incarnation":"test","revision":revision,"lost":false,
            "values":{"ced.editor.light":light,"state.imported.ced_light":{"state":"completed"}}}})
    };
    app.event("viu.session", settings("1", false));
    for checked in [true, false] {
        let mut wait = app.command("ced.execute", json!({"id":"view.text_light"}));
        let job = app.job("light-apply");
        let change = &job["payload"]["request"]["changes"];
        assert_eq!(change["ced.editor.light"], checked);
        app.complete_job(&job, 0, json!({"status":"changed"}));
        assert_eq!(wait.try_recv().unwrap().0, 0);
        let revision = if checked { "2" } else { "3" };
        app.event("viu.session", settings(revision, checked));
        let (rc, actions) = app.answered("ced.actions", json!({}));
        assert_eq!(rc, 0);
        assert_eq!(text_light(actions["actions"].as_array().unwrap()), checked);
    }
    assert_eq!(rows[0]["keys"], json!(["Ctrl+N"]));
    let (rc, unknown) = app.answered("ced.execute", json!({"id":"edit.unknown"}));
    assert_eq!(rc, 10);
    assert_eq!(unknown["error_code"], "UNKNOWN_ACTION");
    // An unknown id is refused before its params are checked (#863).
    let (rc, unknown) = app.answered(
        "ced.execute",
        json!({"id":"edit.unknown","params":{"misspelt":1}}),
    );
    assert_eq!(rc, 10);
    assert_eq!(unknown["error_code"], "UNKNOWN_ACTION");
    assert_eq!(unknown["reason"], "unknown_action");
    let (rc, bad) = app.answered(
        "ced.execute",
        json!({"id":"edit.select_all","params":{"misspelt":1}}),
    );
    assert_eq!(rc, 10);
    assert_eq!(bad["reason"], "unknown_param");
    assert_eq!(
        bad["message"],
        "Unknown params key misspelt; accepted keys: tab, buffer, args. This action takes no arguments"
    );
    let (rc, result) = app.answered("ced.execute", json!({"id":"edit.select_all"}));
    assert_eq!(rc, 0);
    assert_eq!(
        result,
        json!({"id":"edit.select_all","ok":true,"result":null})
    );
    let (rc, result) = app.answered("ced.execute", json!({"id":"edit.delete_line"}));
    assert_eq!(rc, 0);
    assert_eq!(result["ok"], true);
    assert_eq!(app.docs.call("read", "1", json!({})).unwrap()["text"], "");
}

#[test]
fn window_actions_wait_for_dialog_acceptance_or_cancellation() {
    let mut app = App::new();
    for id in ["file.open", "file.save_as", "search.goto_line"] {
        let mut pending = app.command("ced.execute", json!({"id":id}));
        assert!(
            pending.try_recv().is_err(),
            "{id} answered before the window"
        );
        if id != "search.goto_line" {
            let (_, state) = app.answered("ced.specimen", json!({}));
            let job = state["running"]
                .as_object()
                .unwrap()
                .values()
                .find(|job| job["kind"] == "choose")
                .unwrap();
            app.answered(
                "viu.job.completed",
                json!({"tag":{"owner":job},"rc":0,"body":{"unavailable":"The DOpus requester service is unavailable."}}),
            );
        }
        let control = match id {
            "file.open" => "open-dialog",
            "file.save_as" => "save-dialog",
            _ => "goto-dialog",
        };
        assert_eq!(
            app.answered(
                "ced.intent",
                json!({"id":control,"action":"answer","value":{"choice":"cancel","field":""}})
            )
            .0,
            0
        );
        let (rc, body) = pending.try_recv().unwrap();
        assert_eq!(rc, 10);
        assert_eq!(body["error_code"], "CONFLICT");
        assert_eq!(body["reason"], "cancelled");
    }
    let mut pending = app.command("ced.execute", json!({"id":"search.goto_line"}));
    app.answered(
        "ced.intent",
        json!({"id":"goto-dialog","action":"answer","value":{"choice":"ok","field":"2:2"}}),
    );
    let (rc, body) = pending.try_recv().unwrap();
    assert_eq!(rc, 0);
    assert_eq!(body["result"], json!({"line":2,"col":2}));
    assert_eq!(
        app.docs.call("state", "1", json!({})).unwrap()["selection"]["head"]["line"],
        2
    );
}

#[test]
fn gold_dialog_surface_reads_opens_refuses_and_answers_the_window() {
    let mut app = App::new();
    assert_eq!(
        app.answered("ced.dialog", json!({})),
        (0, json!({"dialog":null}))
    );
    assert_eq!(
        app.answered("ced.dialog", json!({"answer":"done"})).1["error_code"],
        "NO_DIALOG"
    );
    assert_eq!(
        app.answered("ced.dialog", json!({"unknown":true})).1["error_code"],
        "ARGUMENT"
    );
    let (rc, body) = app.answered("ced.dialog", json!({"open":"keys"}));
    assert_eq!(rc, 0);
    assert_eq!(body["dialog"]["kind"], "keys");
    assert_eq!(
        body["dialog"]["buttons"],
        json!([{"id":"done","label":"Close","role":"default"}])
    );
    assert_eq!(
        app.answered("ced.dialog", json!({"open":"about"})).1["error_code"],
        "DIALOG_OPEN"
    );
    assert_eq!(
        app.answered("ced.dialog", json!({"answer":"done"})),
        (0, json!({"dialog":null}))
    );
    let mut pending = app.command("ced.execute", json!({"id":"search.goto_line"}));
    assert!(pending.try_recv().is_err());
    assert_eq!(
        app.answered("ced.dialog", json!({})).1["dialog"]["kind"],
        "goto"
    );
    assert_eq!(
        app.answered("ced.dialog", json!({"answer":"go","text":"2:2"})),
        (0, json!({"dialog":null}))
    );
    assert_eq!(
        pending.try_recv().unwrap().1["result"],
        json!({"line":2,"col":2})
    );
}

#[test]
fn open_location_suffix_focuses_the_existing_document_and_ignores_invalid_positions() {
    let mut app = App::new();
    for (path, offset) in [
        ("/tmp/contract.rs:2:2", 8),
        ("/tmp/contract.rs:9999", 8),
        ("/tmp/contract.rs:1:2", 2),
    ] {
        let (rc, reply) = app.answered("ced.open", json!({"paths":[path]}));
        assert_eq!(rc, 0);
        assert_eq!(
            reply["tabs"],
            json!([{"tab":1,"buffer":"b1_12345678","path":"/tmp/contract.rs"}])
        );
        assert_eq!(
            app.docs.call("state", "1", json!({})).unwrap()["selection"]["head"]["offset"],
            offset
        );
        assert_eq!(
            app.answered("ced.tabs", json!({})).1["tabs"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
}

#[test]
fn header_form_rejects_hidden_read_only_and_unoffered_choices() {
    let value = json!({"enabled":true,"fields":[{"id":"to","label":"To","value":"","visible":true,"actions":[]},{"id":"thread","label":"Thread","value":"fixed","visible":true,"read_only":true,"actions":[]},{"id":"cc","label":"Cc","value":"","visible":false,"actions":[]}],"attachments":[],"attachment_label":"Attachments","attach_label":"Attach…","remove_label":"Remove","chooser":{"open":false,"title":"Attach…","directory":"/"}});
    let widget = viu::widgets::Widget::new("headers", "header-form", "Headers", value.clone());
    widget.validate(&value).unwrap();
    let model = json!({"values":{"headers":value}});
    assert!(
        widget
            .admit(&model, "edit", &json!({"to":"reader@example.org"}))
            .is_ok()
    );
    for payload in [
        json!({"thread":"forged"}),
        json!({"cc":"hidden"}),
        json!({"unknown":"forged"}),
    ] {
        assert!(widget.admit(&model, "edit", &payload).is_err());
    }
    assert!(widget.admit(&model, "remove", &json!(0)).is_err());
    assert!(
        widget
            .admit(&model, "picked", &json!(["/tmp/file"]))
            .is_err()
    );
    assert!(widget.admit(&model, "command", &json!("unknown")).is_err());
}

#[test]
fn recovery_notice_choices_refuse_disabled_and_unoffered_commands() {
    let value = json!([{"icon":"info","label":"Retained edit","choices":[{"id":"reinsert:1","label":"Re-insert at Caret","enabled":false},{"id":"dismiss:1","label":"Dismiss","enabled":true}]}]);
    let widget =
        viu::widgets::Widget::new("notice-actions", "notice-bar", "Recovery", value.clone());
    widget.validate(&value).unwrap();
    let model = json!({"values":{"notice-actions":value}});
    assert!(
        widget
            .admit(&model, "command", &json!({"command":"dismiss:1"}))
            .is_ok()
    );
    for command in ["reinsert:1", "dismiss:2", "keep-mine"] {
        assert!(
            widget
                .admit(&model, "command", &json!({"command":command}))
                .is_err()
        );
    }
}

#[test]
fn conflict_choices_reinsert_retained_text_or_dismiss_without_changing_it() {
    for reinsert in [false, true] {
        let mut app = App::new();
        app.docs.call("close", "1", json!({})).unwrap();
        let mut server = fixture::seed(&app.docs, "1", "/tmp/conflict.txt", "hello world\n");
        app.docs
            .call("select", "1", json!({"anchor":2,"head":4}))
            .unwrap();
        app.docs
            .call("command", "1", json!({"name":"insert","text":"XY"}))
            .unwrap();
        let effects = app.docs.call("effects", "1", json!({})).unwrap();
        let request = &effects["out"][0];
        let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
        let remote = server.handle(
            "agent",
            "edit.replace",
            &json!({"buffer":body["buffer"],"range":[3,5],"text":"Q","origin":"agent:witness"}),
        );
        assert_eq!(remote.rc, 0);
        let refused = server.handle("ced", request["command"].as_str().unwrap(), &body);
        assert_eq!(refused.rc, 10);
        app.docs
            .call(
                "reply",
                "1",
                json!({"op_id":request["op_id"],"rc":refused.rc,"body":refused.body}),
            )
            .unwrap();
        for event in server.take_events() {
            app.docs
                .call("event", "1", serde_json::to_value(event).unwrap())
                .unwrap();
        }
        fixture::settle(&app.docs, "1", &mut server);
        let state = app.docs.call("inspect", "1", json!({})).unwrap();
        assert_eq!(state["conflicts"].as_array().unwrap().len(), 1);
        assert_eq!(
            app.docs.call("read", "1", json!({})).unwrap()["text"],
            "helQ world\n"
        );
        app.docs
            .call("select", "1", json!({"anchor":0,"head":0}))
            .unwrap();
        let choice = format!(
            "{}:{}",
            if reinsert { "reinsert" } else { "dismiss" },
            state["conflicts"][0]["rev"]
        );
        assert_eq!(
            app.answered(
                "ced.intent",
                json!({"id":"notice-actions","action":"command","value":{"command":choice}})
            )
            .0,
            0
        );
        // Mix owns draining; the local choice has already updated its mirror.
        assert_eq!(
            app.docs.call("inspect", "1", json!({})).unwrap()["conflicts"],
            json!([])
        );
        assert_eq!(
            app.docs.call("read", "1", json!({})).unwrap()["text"],
            if reinsert {
                "XYhelQ world\n"
            } else {
                "helQ world\n"
            }
        );
    }
}

#[test]
fn bus_mail_header_edits_save_session_and_keep_header_undo() {
    let mut app = App::new();
    let headers = json!({"from":"","to":"recipient@example.org","cc":"","bcc":"","reply_to":"","subject":"Before","in_reply_to":null,"references":[],"attachments":[]});
    app.runtime.event("test.mail".into(),json!({"path":"/tmp/message.md","disk":"---\nmail-subject: Before\n---\nBody","headers":headers,"saved_headers":headers,"body_hash":"same","saved_body_hash":"same","hash_gen":1,"saving":false,"sending":false,"parked":false,"notice":null,"undo":[],"redo":[]})).unwrap();
    app.ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let setup = app.runtime.try_completion().unwrap();
    assert!(setup.error.is_none(), "{:?}", setup.error);
    let mut changed = headers.clone();
    changed["subject"] = json!("After");
    assert_eq!(
        app.answered(
            "ced.execute",
            json!({"id":"mail.headers","params":{"args":{"headers":changed}}})
        )
        .0,
        0
    );
    let (_, state) = app.answered("ced.specimen", json!({}));
    assert_eq!(state["session_dirty"], false);
    assert_eq!(
        state["session_seen"]["tabs"][0]["mail"]["headers"]["subject"],
        "After"
    );
    assert_eq!(app.answered("ced.execute", json!({"id":"edit.undo"})).0, 0);
    assert_eq!(
        app.answered("ced.state", json!({})).1["mail"]["headers"]["subject"],
        "Before"
    );
    assert_eq!(app.answered("ced.execute", json!({"id":"edit.redo"})).0, 0);
    assert_eq!(
        app.answered("ced.state", json!({})).1["mail"]["headers"]["subject"],
        "After"
    );
    assert_eq!(
        app.docs.call("read", "1", json!({})).unwrap()["text"],
        "λ one\ntwo\n"
    );
}

#[test]
fn reusable_header_form_keeps_all_rows_in_its_allocated_height() {
    let rows = vec![json!({"id":"field","label":"Header","value":"recipient@example.org"}); 6];
    let widget = viu::widgets::Widget::new("headers", "form-fields", "Mail headers", json!(rows));
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    let mut widgets = viu::widgets::Widgets::default();
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 720.0),
            )),
            ..Default::default()
        },
        |ui| {
            widgets.begin_frame();
            widgets.widget(ui, &widget, &json!({}));
            widgets.finish_frame().unwrap();
        },
    )
    .drop_without_applying_deltas();
    let height = widgets.geometry["headers"].height();
    assert!(
        height > 100.0 && height < 300.0,
        "six headers must not be clipped to a one-row options bar: {height}"
    );
}

#[test]
fn close_session_child() {
    let Ok(root) = std::env::var("CED_CLOSE_TEST_ROOT") else {
        return;
    };
    let path = PathBuf::from(&root).join("session.json");
    let mut app = App::new();
    let mut bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced"),
        &[],
    )
    .unwrap();
    bundle.program.source.push_str("\n$state.tabs=[viu_document(\"state\",\"1\",{})]\n$state.next_tab=1\n$state.classified={\"1\":true}\n");
    bundle.program.source.push_str(&format!(
        r#"
$session=require("session.mix")
on test.session
  $state.session_loaded=true;$state.session_path={}
  $state.session_seen=nil
  $state=$session.session_changed($state)
end
on test.restore
  $state.tabs=[]
  $state=$session.restore_session($state,{{path:{},value:json_parse(read_file({}))}})
  reply(0,json_encode($state.queue))
end
"#,
        json!(path),
        json!(path),
        json!(path)
    ));
    app.runtime.load(bundle.program).unwrap();
    app.ready.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(app.runtime.try_completion().unwrap().error.is_none());
    if std::env::var("CED_CLOSE_RESTORE").is_ok() {
        let (rc, jobs) = app.answered("test.restore", json!({}));
        assert_eq!(rc, 0);
        assert!(jobs.as_array().unwrap().iter().all(|j| j["kind"] != "open"));
        return;
    }
    app.answered("test.session", json!({}));
    let refuse = std::env::var("CED_CLOSE_REFUSE").is_ok();
    if refuse {
        let saved = PathBuf::from(&root).join("saved.json");
        std::fs::rename(&path, &saved).unwrap();
        std::os::unix::fs::symlink(saved, &path).unwrap();
    }
    let mut close = app.command(
        "ced.execute",
        json!({"id":"file.close","params":{"args":{"force":true}}}),
    );
    let (_, state) = app.answered("ced.specimen", json!({}));
    let job = state["running"]
        .as_object()
        .unwrap()
        .values()
        .find(|j| j["kind"] == "close")
        .unwrap();
    app.answered(
        "viu.job.completed",
        json!({"tag":{"owner":job},"rc":0,"body":{}}),
    );
    let (rc, body) = close.try_recv().expect("close answers after completion");
    if refuse {
        assert_eq!(rc, 10);
        assert_eq!(body["reason"], "session_save");
        app.answered("viu.frame.close", json!({}));
        let (_, state) = app.answered("ced.specimen", json!({}));
        assert_eq!(state["session_dirty"], true);
        assert_eq!(state["window_close"], false);
        return;
    }
    assert_eq!(rc, 0);
    std::fs::write(PathBuf::from(root).join("answered"), "ready").unwrap();
    // No timer dispatch or orderly runtime teardown before the parent kills us.
    loop {
        std::thread::park();
    }
}

#[test]
fn failed_session_write_refuses_close_success_and_window_exit() {
    let root = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "close_session_child", "--nocapture"])
            .env("CED_CLOSE_TEST_ROOT", root.path())
            .env("CED_CLOSE_REFUSE", "1")
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn close_answer_survives_immediate_sigterm_and_relaunch() {
    use std::os::unix::process::ExitStatusExt;
    let root = tempfile::tempdir().unwrap();
    // The old saved session must contain the tab, so failure cannot look like
    // a successful empty first launch.
    std::fs::write(root.path().join("session.json"), r#"{"version":1,"active":0,"tabs":[{"path":"/tmp/contract.rs","caret":0,"first_line":1}],"recent":[]}"#).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "close_session_child", "--nocapture"])
        .env("CED_CLOSE_TEST_ROOT", root.path())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !root.path().join("answered").exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "child failed before close answered"
        );
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("close did not answer");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        std::process::Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(child.wait().unwrap().signal(), Some(15));
    let session: Value =
        serde_json::from_str(&std::fs::read_to_string(root.path().join("session.json")).unwrap())
            .unwrap();
    assert_eq!(
        session["tabs"],
        json!([]),
        "close must be durable before its answer"
    );
    assert!(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "close_session_child", "--nocapture"])
            .env("CED_CLOSE_TEST_ROOT", root.path())
            .env("CED_CLOSE_RESTORE", "1")
            .status()
            .unwrap()
            .success()
    );
}
