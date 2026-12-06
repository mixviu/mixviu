// SPDX-License-Identifier: MIT OR Apache-2.0
//! Real Mix controller, native Jobs, retained pixels, timers and call receipts.
use mix::{
    BusHandler, MixResult,
    evaluator::{BusFuture, IncomingEvent},
    value::Value as MixValue,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use viu::{
    bundle::Bundle,
    runtime::{Runtime, Services},
};
struct Fixture;
impl BusHandler for Fixture {
    fn send<'a>(
        &'a self,
        _: &'a str,
        command: &'a str,
        _: &'a MixValue,
    ) -> BusFuture<'a, MixResult<(i32, MixValue)>> {
        Box::pin(async move {
            match command {
                "topic.publish" => Ok((0, viu::runtime::from_json(json!({}))?)),
                "train.queue" | "train.history" | "train.gate" | "buildd.queue" => Ok((
                    10,
                    viu::runtime::from_json(json!({"error":"fixture service unavailable"}))?,
                )),
                _ => panic!("unexpected inter-process effect: {command}"),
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
struct App {
    runtime: Runtime,
    jobs: viu::jobs::Jobs,
    rasters: viu::raster::Rasters,
    calls: viu::calls::Calls,
    timers: viu::timers::Timers,
    wakes: mpsc::Receiver<()>,
    model: Value,
    tokens: BTreeMap<u64, String>,
    directory: tempfile::TempDir,
}
impl App {
    fn new() -> Self {
        Self::with_backend(Box::new(|| Rc::new(Fixture)))
    }
    fn with_backend(backend: viu::runtime::BackendFactory) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("backdrop.mx");
        std::fs::write(&config, "schema: 1\ndefault: { colour: \"#1234ab\" }\n").unwrap();
        let bundle = Bundle::load(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/backdrop"),
            &["--config".into(), config.to_str().unwrap().into()],
        )
        .unwrap();
        let (tx, wakes) = mpsc::channel();
        let wake: viu::runtime::Wake = Arc::new(move || {
            let _ = tx.send(());
        });
        let rasters = viu::raster::Rasters::default();
        let calls = viu::calls::Calls::default();
        let timers = viu::timers::Timers::default();
        let services = Services {
            rasters: Some(rasters.clone()),
            calls: Some(calls.clone()),
            timers: Some(timers.clone()),
            ui_state: Some(Default::default()),
            ..Default::default()
        };
        let mut jobs = viu::jobs::Jobs::new(4, wake.clone());
        jobs.set_services(services.clone());
        let runtime = Runtime::with_services(32, wake, Some(jobs.backend(Some(backend))), services);
        let mut app = Self {
            runtime,
            jobs,
            rasters,
            calls,
            timers,
            wakes,
            model: Value::Null,
            tokens: BTreeMap::new(),
            directory,
        };
        app.runtime.load(bundle.program).unwrap();
        let end = Instant::now() + Duration::from_secs(60);
        while app.model.is_null() {
            app.pump();
            assert!(Instant::now() < end);
        }
        app
    }
    fn pump(&mut self) {
        for done in self.jobs.poll() {
            self.runtime
                .notify(
                    "viu.job.completed".into(),
                    json!({"tag":done.tag,"rc":done.rc,"body":done.body}),
                )
                .unwrap();
        }
        for timer in self.timers.poll().0 {
            self.runtime.notify("viu.timer".into(), timer).unwrap();
        }
        for done in self.runtime.drain() {
            assert!(
                done.error.is_none(),
                "{:?}\n{}\n{}",
                done.error,
                done.stdout,
                done.stderr
            );
            if let Some(model) = done.model {
                self.model = model;
            }
            if let Some(token) = self.tokens.remove(&done.sequence) {
                let (rc, body) = done
                    .reply
                    .map_or((0, json!({})), |reply| (reply.rc, reply.body));
                self.calls.complete(&token, rc, body);
            }
        }
        let _ = self.wakes.recv_timeout(Duration::from_millis(2));
    }
    fn request(
        &mut self,
        command: &str,
        args: Value,
    ) -> tokio::sync::oneshot::Receiver<(u8, Value)> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let token = self
            .calls
            .begin(tx, Arc::new(std::sync::atomic::AtomicBool::new(false)))
            .unwrap();
        let seq = self
            .runtime
            .event_with_headers(
                command.into(),
                args,
                BTreeMap::from([("viu-call".into(), token.clone())]),
            )
            .unwrap();
        self.tokens.insert(seq, token);
        rx
    }
    fn wait(&mut self, mut rx: tokio::sync::oneshot::Receiver<(u8, Value)>) -> (u8, Value) {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            self.pump();
            if let Ok(reply) = rx.try_recv() {
                return reply;
            }
            assert!(Instant::now() < end, "deferred native reply timed out");
        }
    }
    fn wait_model(&mut self, ready: impl Fn(&Value) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !ready(&self.model) {
            self.pump();
            assert!(Instant::now() < end, "model timed out: {}", self.model);
        }
    }
    fn state(&mut self) -> Value {
        // Read application state through the same request/reply lane as set.
        // Clients query this state; app.model is the host's asynchronous mirror.
        let rx = self.request("backdrop.state", json!({}));
        let (rc, body) = self.wait(rx);
        assert_eq!(rc, 0, "{body}");
        body
    }
    fn call(&mut self, command: &str, args: Value) -> (u8, Value) {
        // Query/immediate refusal completions go through the same Calls owner
        // that Host uses. Its completion lane is driven here explicitly.
        let sequence = self.runtime.event(command.into(), args).unwrap();
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            for done in self.jobs.poll() {
                self.runtime
                    .notify(
                        "viu.job.completed".into(),
                        json!({"tag":done.tag,"rc":done.rc,"body":done.body}),
                    )
                    .unwrap();
            }
            for done in self.runtime.drain() {
                assert!(done.error.is_none(), "{:?}", done.error);
                if let Some(model) = done.model {
                    self.model = model;
                }
                if done.sequence == sequence {
                    let reply = done.reply.unwrap();
                    return (reply.rc, reply.body);
                }
            }
            assert!(Instant::now() < end);
            let _ = self.wakes.recv_timeout(Duration::from_millis(2));
        }
    }
    fn png(&self, name: &str, colour: [u8; 4]) -> String {
        let path = self.directory.path().join(name);
        image::RgbaImage::from_pixel(7, 5, image::Rgba(colour))
            .save(&path)
            .unwrap();
        path.to_str().unwrap().into()
    }
}
#[test]
fn view_reply_survives_native_model_and_job_sends() {
    let mut app = App::new();
    assert_eq!(
        app.call("backdrop.view.set", json!({"view":"wallpaper"})),
        (0, json!({"view":"wallpaper"}))
    );
    assert_eq!(
        app.call("backdrop.view.cycle", json!({"dir":"next"})),
        (0, json!({"view":"train"}))
    );
    assert_eq!(
        app.call("backdrop.view.cycle", json!({"dir":"prev"})),
        (0, json!({"view":"wallpaper"}))
    );
}

// Only the inventory and topic subscription use the private broker. Data
// reads deliberately fail, exercising the partial-data presentation too.
struct Inventory {
    connection: Arc<bus::native_client::VerifiedConnection>,
    handle: tokio::runtime::Handle,
    published: Arc<std::sync::Mutex<Vec<Value>>>,
}
impl BusHandler for Inventory {
    fn send<'a>(
        &'a self,
        _: &'a str,
        command: &'a str,
        args: &'a MixValue,
    ) -> BusFuture<'a, MixResult<(i32, MixValue)>> {
        if command == "topic.publish" {
            self.published
                .lock()
                .unwrap()
                .push(viu::runtime::to_json(args).unwrap());
        }
        Box::pin(async move {
            Ok((
                if command == "topic.publish" { 0 } else { 10 },
                viu::runtime::from_json(
                    json!({"error":"Service data unavailable: raw Bus error"}),
                )?,
            ))
        })
    }
    fn emit<'a>(&'a self, _: &'a str, _: &'a str, _: &'a MixValue) -> BusFuture<'a, MixResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn port_exists<'a>(&'a self, target: &'a str) -> BusFuture<'a, MixResult<bool>> {
        let connection = self.connection.clone();
        let target = target.to_owned();
        let task = self.handle.spawn(async move {
            connection
                .client()
                .list_services()
                .await
                .unwrap()
                .contains(&target)
        });
        Box::pin(async move { Ok(task.await.unwrap()) })
    }
    fn subscribe_topic<'a>(&'a self, topic: &'a str) -> BusFuture<'a, MixResult<()>> {
        let connection = self.connection.clone();
        let topic = topic.to_owned();
        let task = self.handle.spawn(async move {
            connection
                .client()
                .call_with_headers(
                    "noded",
                    "topic.subscribe",
                    &BTreeMap::from([("name".into(), topic)]),
                    "",
                )
                .await
                .unwrap();
        });
        Box::pin(async move {
            task.await.unwrap();
            Ok(())
        })
    }
    fn next_incoming<'a>(&'a self) -> BusFuture<'a, Option<IncomingEvent>> {
        Box::pin(async { None })
    }
}

#[test]
fn views_follow_private_broker_inventory_and_refuse_without_changing_selection() {
    use bus::native_client::{NodedClient, UnixConnectOutcome};
    let broker = test_broker::Broker::start();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let connect = || {
        rt.block_on(async {
            let UnixConnectOutcome::VerifiedUnix(c) =
                NodedClient::connect_unix("", &broker.url, &broker.options(), None)
                    .await
                    .unwrap()
            else {
                panic!("verified Unix connection required")
            };
            Arc::new(c)
        })
    };
    let inventory = connect();
    rt.block_on(inventory.client().register_as("backdrop-test"))
        .unwrap();
    let (events, incoming) = mpsc::channel();
    let receiver = inventory.clone();
    let receive_task = rt.spawn(async move {
        while let Some(event) = receiver.recv_shared().await {
            let event = event.command();
            if events
                .send((event.command.clone(), event.args.clone()))
                .is_err()
            {
                break;
            }
        }
    });
    let published = Arc::new(std::sync::Mutex::new(Vec::new()));
    let backend = Inventory {
        connection: inventory.clone(),
        handle: rt.handle().clone(),
        published: published.clone(),
    };
    let mut app = App::with_backend(Box::new(move || Rc::new(backend)));
    app.runtime
        .notify("bus.connected".into(), json!({}))
        .unwrap();
    let (_, list) = app.call("backdrop.view.list", json!({}));
    assert_eq!(list["views"][0]["available"], true);
    // PR #493 offers available views only, without changing selection.
    assert_eq!(list["views"].as_array().unwrap().len(), 1);
    assert_eq!(list["views"][0]["name"], "wallpaper");
    assert_eq!(list["selected"], "wallpaper");
    let (rc, refusal) = app.call("backdrop.view.set", json!({"view":"train"}));
    assert_eq!(rc, 10);
    assert_eq!(
        refusal,
        json!({"error_code":"UNAVAILABLE","message":"needs Bus services train, buildd","needs":["train","buildd"]})
    );
    assert_eq!(app.state()["view"], "wallpaper");
    assert_eq!(
        app.call("backdrop.view.cycle", json!({"dir":"next"})).1["view"],
        "wallpaper"
    );
    let train = connect();
    let buildd = connect();
    rt.block_on(train.client().register_as("train")).unwrap();
    rt.block_on(buildd.client().register_as("buildd")).unwrap();
    // Availability follows real registry events; querying the cached list
    // must not become a second service-discovery path.
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        while let Ok((command, args)) = incoming.try_recv() {
            if command == "props.changed" {
                app.runtime.notify(command, args).unwrap();
            }
        }
        app.pump();
        if app.call("backdrop.view.list", json!({})).1["views"]
            .as_array()
            .is_some_and(|views| views.len() == 2)
        {
            break;
        }
        assert!(Instant::now() < end, "registry arrival did not offer Train");
    }
    assert_eq!(
        app.call("backdrop.view.list", json!({})).1["views"][1]["available"],
        true
    );
    assert_eq!(app.call("backdrop.view.set", json!({"view":"train"})).0, 0);
    // Discard arrival events before testing the real departure notification.
    while incoming.try_recv().is_ok() {}
    rt.block_on(train.client().deregister()).unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        while let Ok((command, args)) = incoming.try_recv() {
            if command == "props.changed" {
                app.runtime.notify(command, args).unwrap();
            }
        }
        app.pump();
        if app.state()["view"] == "wallpaper" {
            break;
        }
        assert!(
            Instant::now() < end,
            "registry departure did not cause fallback"
        );
    }
    assert!(
        published
            .lock()
            .unwrap()
            .iter()
            .any(|v| v.to_string().contains("needs Bus services train"))
    );
    assert!(!app.model.to_string().contains("raw Bus error"));
    rt.block_on(async {
        inventory.client().close().await;
        train.client().close().await;
        buildd.client().close().await;
    });
    receive_task.abort();
}
#[test]
fn backdrop_colours_modes_outputs_and_refusals_use_mix() {
    let mut app = App::new();
    let image = app.png("fixture.png", [23, 45, 67, 255]);
    for mode in ["fill", "fit", "centre", "tile", "stretch"] {
        let rx=app.request("backdrop.set",json!({"schema":1,"default":{"colour":"#1234ab"},"outputs":{"HEADLESS-2":{"image":image,"fit":mode}}}));
        let (rc, body) = app.wait(rx);
        assert_eq!(rc, 0, "{body}");
        let state = app.state();
        assert_eq!(state["active"], body["active"]);
        assert!(state["pending"].is_null());
        assert_eq!(state["config"]["outputs"]["HEADLESS-2"]["image"], image);
        // The canonical document omits fit for the default fill mode.
        assert_eq!(
            state["config"]["outputs"]["HEADLESS-2"]["fit"]
                .as_str()
                .unwrap_or("fill"),
            mode
        );
        assert_eq!(state["config"]["default"]["colour"], "#1234ab");
        // Calls::finish answers inside the evaluator; the callback's model
        // reaches Runtime::drain only after the callback returns. Its global
        // serial covers both the default and named output values below.
        app.wait_model(|model| {
            model["serial"] == body["active"]
                && model["surfaces"]["HEADLESS-2"]["values"]["root"]["fit"] == mode
                && model["surfaces"]["HEADLESS-2"]["values"]["root"]["handle"].is_string()
        });
        assert_eq!(app.model["values"]["root"]["colour"], json!([18, 52, 171]));
        assert_eq!(
            app.model["surfaces"]["HEADLESS-2"]["values"]["root"]["fit"],
            mode
        );
        assert!(app.model["surfaces"]["HEADLESS-2"]["values"]["root"]["handle"].is_string());
    }
    let before = app.state();
    let (rc, body) = app.call(
        "backdrop.set",
        json!({"schema":1,"default":{"slideshow":{}}}),
    );
    assert_eq!(rc, 10);
    assert_eq!(body["error_code"], "ARGUMENT");
    assert!(!body["message"].as_str().unwrap().is_empty());
    let after = app.state();
    assert_eq!(after["active"], before["active"]);
    assert_eq!(after["config"], before["config"]);
}
#[test]
fn decode_refusal_and_replaced_source_preserve_transactional_pixels_and_storage() {
    let mut app = App::new();
    let image = app.png("fixture.png", [12, 34, 56, 255]);
    let doc = json!({"schema":1,"default":{"image":image}});
    let rx = app.request("backdrop.set", doc.clone());
    let (rc, body) = app.wait(rx);
    assert_eq!(rc, 0, "{body}");
    app.wait_model(|model| {
        model["serial"] == body["active"] && model["values"]["root"]["handle"].is_string()
    });
    let handle = app.model["values"]["root"]["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    // viu_raster(load) synchronously inserts pixels into the shared Rasters
    // store before decode-job can return its handle. Only then can the job
    // completion commit and publish this model serial. Commit detaches the
    // handle before closing its scope, so it stays live until replacement;
    // this fixture issues no replacement before get. No raster delivery lane
    // remains to settle after the serial-keyed model wait.
    let pixels = app.rasters.get(&handle).unwrap();
    let before = app.state();
    assert_eq!(before["active"], body["active"]);
    let stored = std::fs::read(app.directory.path().join("backdrop.mx")).unwrap();
    let rx = app.request(
        "backdrop.set",
        json!({"schema":1,"default":{"image":app.directory.path().join("missing.png")}}),
    );
    let (rc, body) = app.wait(rx);
    assert_eq!(rc, 10);
    assert_eq!(body["error_code"], "IMAGE");
    let after = app.state();
    assert_eq!(after["active"], before["active"]);
    assert_eq!(after["config"], before["config"]);
    assert!(!after["error"].is_null());
    assert_eq!(
        std::fs::read(app.directory.path().join("backdrop.mx")).unwrap(),
        stored
    );
    app.png("fixture.png", [90, 80, 70, 255]);
    let rx = app.request("backdrop.set", doc);
    let (rc, body) = app.wait(rx);
    assert_eq!(rc, 0, "{body}");
    app.wait_model(|model| {
        model["serial"] == body["active"]
            && model["values"]["root"]["handle"]
                .as_str()
                .is_some_and(|h| h != handle)
    });
    assert_ne!(app.model["values"]["root"]["handle"], handle);
    assert_eq!(pixels.decoded.rgba.get_pixel(0, 0).0, [12, 34, 56, 255]);
    let after = app.state();
    assert_eq!(after["active"], body["active"]);
    assert!(after["error"].is_null());
}
#[test]
fn slideshow_next_skips_failed_entries_and_keeps_source_document() {
    let mut app = App::new();
    let a = app.png("a.png", [10, 20, 30, 255]);
    let c = app.png("c.png", [30, 20, 10, 255]);
    let bad = app.directory.path().join("bad.png");
    std::fs::write(&bad, b"bad").unwrap();
    let doc = json!({"schema":1,"default":{"slideshow":{"images":[a,bad,c],"interval_s":5}}});
    let rx = app.request("backdrop.set", doc);
    assert_eq!(app.wait(rx).0, 0);
    let saved = std::fs::read(app.directory.path().join("backdrop.mx")).unwrap();
    let rx = app.request("backdrop.next", json!({}));
    let (rc, body) = app.wait(rx);
    assert_eq!(rc, 10);
    assert_eq!(body["error_code"], "IMAGE");
    let rx = app.request("backdrop.next", json!({}));
    let (rc, body) = app.wait(rx);
    assert_eq!(rc, 0, "{body}");
    assert_eq!(body["slideshows"][0]["current_path"], c);
    assert_eq!(body["slideshows"][0]["index"], 2);
    assert_eq!(body["slideshows"][0]["fading"], true);
    assert_eq!(
        std::fs::read(app.directory.path().join("backdrop.mx")).unwrap(),
        saved
    );
    assert_eq!(body["config"]["default"]["slideshow"]["images"][0], a);
}
