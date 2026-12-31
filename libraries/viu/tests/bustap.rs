// SPDX-License-Identifier: MIT OR Apache-2.0
use mix::{
    BusHandler, MixResult,
    evaluator::{BusFuture, IncomingEvent},
    value::Value as MixValue,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};
use viu::{
    bundle::Bundle,
    runtime::{Completion, Runtime, from_json},
};

#[derive(Default)]
struct BrokerState {
    calls: Vec<(String, Value)>,
    refused: bool,
    stop_refused: bool,
    stop_hangs: bool,
    serial: usize,
}
struct Broker(Arc<Mutex<BrokerState>>);
impl BusHandler for Broker {
    fn send<'a>(
        &'a self,
        _: &'a str,
        command: &'a str,
        body: &'a MixValue,
    ) -> BusFuture<'a, MixResult<(i32, MixValue)>> {
        Box::pin(async move {
            if command == "noded.observe.stop" && self.0.lock().unwrap().stop_hangs {
                self.0
                    .lock()
                    .unwrap()
                    .calls
                    .push((command.into(), viu::runtime::to_json(body)?));
                return std::future::pending().await;
            }
            let mut s = self.0.lock().unwrap();
            s.calls.push((command.into(), viu::runtime::to_json(body)?));
            let (rc, value) = match command {
                "noded.observe.start" if s.refused => (10, json!({"error":"refused"})),
                "noded.observe.start" => {
                    s.serial += 1;
                    (
                        0,
                        json!({"subscription_id":format!("observe-{}", s.serial)}),
                    )
                }
                "noded.observe.stop" if s.stop_refused => (10, json!({"error":"refused"})),
                "noded.observe.stop" => (0, json!({"stopped":true})),
                _ => panic!("unexpected broker command {command}"),
            };
            Ok((rc, from_json(value)?))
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
fn done(runtime: &Runtime, rx: &mpsc::Receiver<()>) -> Completion {
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let result = runtime.try_completion().unwrap();
    assert!(
        result.error.is_none(),
        "{:?} {} {}",
        result.error,
        result.stdout,
        result.stderr
    );
    result
}
fn event(runtime: &mut Runtime, rx: &mpsc::Receiver<()>, name: &str, args: Value) -> Completion {
    runtime.event(name.into(), args).unwrap();
    done(runtime, rx)
}
fn snapshot_stats(runtime: &mut Runtime, rx: &mpsc::Receiver<()>) -> Value {
    event(runtime, rx, "bustap.stats", json!({}))
        .reply
        .unwrap()
        .body
}
fn clock(runtime: &mut Runtime, rx: &mpsc::Receiver<()>, now: u64) {
    event(runtime, rx, "test.clock", json!({"now":now}));
}
// Loss is a hole in `seq`. The count noded sends beside it must not matter.
fn observation(runtime: &mut Runtime, rx: &mpsc::Receiver<()>, id: &str, seq: u64) {
    runtime.notify_with_headers("noded.observe.event".into(), json!({"seq":seq,"ts":"2026-11-15T01:02:03.000Z","message_type":"request","from":null,"to":"example","command":"example.ping","size":42,"direction":"local","outcome":"rejected","rc":10,"dropped_count":99}), [("subscription_id".into(),id.into())].into()).unwrap();
    assert!(done(runtime, rx).reply.is_none());
}
fn named_frame(
    runtime: &mut Runtime,
    rx: &mpsc::Receiver<()>,
    sub: &str,
    seq: u64,
    kind: &str,
    id: &str,
) {
    let request = kind == "request";
    runtime.notify_with_headers("noded.observe.event".into(), json!({"seq":seq,"ts":"2026-11-15T01:02:03.000Z","message_type":kind,"from":if request {"client"} else {"example"},"to":if request {"example"} else {"client"},"command":"example.ping","correlation_id":id,"rc":0,"size":42,"direction":"local","outcome":"delivered","dropped_count":0}), [("subscription_id".into(),sub.into())].into()).unwrap();
    done(runtime, rx);
}
#[test]
fn pure_mix_policy_contracts() {
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/bustap/core-test.mix");
    runtime
        .load(viu::runtime::Program {
            source: std::fs::read_to_string(&path).unwrap(),
            path,
            scene: "probe".into(),
            citizen: "probe".into(),
        })
        .unwrap();
    done(&runtime, &rx);
}
#[test]
fn hosted_bustap_subscribes_switches_filters_recovers_and_exposes_rows() {
    let broker = Arc::new(Mutex::new(BrokerState::default()));
    let keep = broker.clone();
    let (tx, rx) = mpsc::channel();
    let backend: viu::runtime::BackendFactory = Box::new(move || Rc::new(Broker(broker)));
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        Some(backend),
    );
    let mut bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/bustap"),
        &[],
    )
    .unwrap();
    // timeout is evaluator control metadata, not a downstream Bus argument.
    assert!(
        bundle
            .program
            .source
            .contains("body={subscription_id:$id} timeout=1")
    );
    // Deterministic clock for the real tick/retry handlers, no wall-clock sleeps.
    bundle.program.source = format!(
        "$test_now=100\n{}\non test.clock\n $test_now=$event.args.now\nend\non test.orphan\n $state.retired.orphan={{cursor:0,seq:0,live:true}}\nend\n",
        bundle.program.source.replace("time()", "$test_now")
    );
    runtime.load(bundle.program).unwrap();
    assert!(done(&runtime, &rx).model.is_some());
    event(&mut runtime, &rx, "bus.connected", json!({}));
    {
        let s = keep.lock().unwrap();
        assert_eq!(s.calls[0].0, "noded.observe.start");
        assert_eq!(s.calls[0].1["body"]["body"], "none");
    }
    event(
        &mut runtime,
        &rx,
        "bustap.filter",
        json!({"services":["example"]}),
    );
    {
        let s = keep.lock().unwrap();
        assert_eq!(s.calls[1].0, "noded.observe.start");
        assert_eq!(s.calls[2].0, "noded.observe.stop");
        assert_eq!(s.calls[2].1["body"]["subscription_id"], "observe-1");
    }
    keep.lock().unwrap().refused = true;
    event(
        &mut runtime,
        &rx,
        "bustap.filter",
        json!({"services":["other"]}),
    );
    let stats = event(&mut runtime, &rx, "bustap.stats", json!({}));
    assert_eq!(stats.reply.as_ref().unwrap().rc, 0);
    let stats = stats.reply.unwrap().body;
    assert_eq!(stats["filter"]["services"], json!(["example"]));
    assert_eq!(stats["subscription_id"], "observe-2");
    assert!(!stats["error"].is_null());
    assert_eq!(stats["status"], "Live");
    event(&mut runtime, &rx, "viu.tick", json!({}));
    let s = snapshot_stats(&mut runtime, &rx);
    assert_eq!(s["status"], "Live");
    assert!(s["error"].is_null());
    event(&mut runtime, &rx, "bus.disconnected", json!({}));
    keep.lock().unwrap().refused = false;
    event(&mut runtime, &rx, "bus.connected", json!({}));
    // Notification path is important: replying to this event is a handler fault.
    observation(&mut runtime, &rx, "observe-3", 4);
    let rows = event(&mut runtime, &rx, "bustap.rows", json!({"limit":1}));
    let rows = rows.reply.unwrap().body;
    assert_eq!(rows["rows"][0]["from"], "(anon)");
    assert_eq!(rows["rows"][0]["error"], true);
    let model = event(&mut runtime, &rx, "viu.tick", json!({}))
        .model
        .unwrap();
    assert_eq!(model["table"]["initial"]["rows"][0]["tone"], "danger");
    event(
        &mut runtime,
        &rx,
        "bustap.execute",
        json!({"id":"view.pause"}),
    );
    event(&mut runtime, &rx, "bustap.clear", json!({}));
    let stats = event(&mut runtime, &rx, "bustap.stats", json!({}));
    let stats = stats.reply.unwrap().body;
    assert_eq!(stats["paused"], true);
    assert_eq!(stats["retained"], 0);
    assert_eq!(stats["dropped"], 3);
    assert_eq!(stats["subscription_id"], "observe-3");

    // Every malformed intent returns ARGUMENT and leaves the entire public state intact.
    let before = snapshot_stats(&mut runtime, &rx);
    for bad in [
        json!({"id":"traffic","action":"select"}),
        json!({"id":"traffic","action":"select","value":{"key":1}}),
        json!({"id":"filter","value":123}),
        json!({"id":"pause","value":"yes"}),
        json!({"id":"own","value":1}),
        json!({"id":"clear","value":[]}),
        json!({"id":"hide","value":{}}),
        json!({"id":"unknown"}),
        json!({"id":"hide"}),
    ] {
        let reply = event(&mut runtime, &rx, "bustap.intent", bad)
            .reply
            .unwrap();
        assert_eq!(reply.rc, 10);
        assert_eq!(reply.body["error_code"], "ARGUMENT");
        assert_eq!(snapshot_stats(&mut runtime, &rx), before);
    }
    event(&mut runtime, &rx, "bus.disconnected", json!({}));
    let calls = keep.lock().unwrap().calls.len();
    let reply = event(
        &mut runtime,
        &rx,
        "bustap.filter",
        json!({"text":"ping","hide":["noise"],"own":true,"services":["queued"]}),
    )
    .reply
    .unwrap();
    assert_eq!(reply.rc, 0);
    assert_eq!(keep.lock().unwrap().calls.len(), calls);
    let s = snapshot_stats(&mut runtime, &rx);
    assert_eq!(s["filter"]["text"], "ping");
    assert_eq!(s["filter"]["hide"], json!(["noise"]));
    assert_eq!(s["filter"]["own"], true);
    assert_eq!(s["error"], "Bus connection lost");
    assert_eq!(s["status"], "Disconnected");
    keep.lock().unwrap().refused = true;
    event(&mut runtime, &rx, "bus.connected", json!({}));
    let calls = keep.lock().unwrap().calls.len();
    event(&mut runtime, &rx, "viu.tick", json!({}));
    assert_eq!(keep.lock().unwrap().calls.len(), calls);
    clock(&mut runtime, &rx, 101);
    event(&mut runtime, &rx, "viu.tick", json!({}));
    assert_eq!(keep.lock().unwrap().calls.len(), calls);
    let refused = snapshot_stats(&mut runtime, &rx);
    assert_eq!(refused["status"], "Unavailable");
    assert!(!refused["error"].is_null());
    keep.lock().unwrap().refused = false;
    event(&mut runtime, &rx, "test.orphan", json!({}));
    clock(&mut runtime, &rx, 102);
    let before_retry = keep.lock().unwrap().calls.len();
    event(&mut runtime, &rx, "viu.tick", json!({}));
    assert_eq!(
        keep.lock().unwrap().calls.len(),
        before_retry + 1,
        "start retry skips stop batch"
    );
    let s = snapshot_stats(&mut runtime, &rx);
    assert_eq!(s["subscription_id"], "observe-4");
    assert_eq!(s["status"], "Live");
    assert!(
        s["error"]
            .as_str()
            .unwrap()
            .contains("could not be stopped")
    );
    assert_eq!(
        keep.lock().unwrap().calls.last().unwrap().1["body"]["filter"]["services"],
        json!(["queued"])
    );
    clock(&mut runtime, &rx, 103);
    let before_stops = keep.lock().unwrap().calls.len();
    event(&mut runtime, &rx, "viu.tick", json!({}));
    {
        let s = keep.lock().unwrap();
        assert_eq!(s.calls.len(), before_stops + 1);
        assert_eq!(s.calls.last().unwrap().0, "noded.observe.stop");
    }

    // Several failed stops survive further replacements and report late loss.
    keep.lock().unwrap().stop_refused = true;
    event(
        &mut runtime,
        &rx,
        "bustap.filter",
        json!({"services":["one"]}),
    );
    event(
        &mut runtime,
        &rx,
        "bustap.filter",
        json!({"services":["two"]}),
    );
    observation(&mut runtime, &rx, "observe-4", 5);
    observation(&mut runtime, &rx, "observe-5", 7);
    assert_eq!(snapshot_stats(&mut runtime, &rx)["dropped"], 13);
    let s = snapshot_stats(&mut runtime, &rx);
    assert!(
        s["error"]
            .as_str()
            .unwrap()
            .contains("could not be stopped")
    );
    clock(&mut runtime, &rx, 104);
    event(&mut runtime, &rx, "viu.tick", json!({}));
    assert!(
        snapshot_stats(&mut runtime, &rx)["error"]
            .as_str()
            .unwrap()
            .contains("could not be stopped")
    );
    keep.lock().unwrap().stop_refused = false;
    clock(&mut runtime, &rx, 106);
    let before_stops = keep.lock().unwrap().calls.len();
    event(&mut runtime, &rx, "viu.tick", json!({}));
    assert_eq!(
        keep.lock().unwrap().calls.len(),
        before_stops + 2,
        "at most two stops per tick"
    );
    assert!(snapshot_stats(&mut runtime, &rx)["error"].is_null());
    // Stopped subscriptions keep their place for frames already queued.
    observation(&mut runtime, &rx, "observe-4", 9);
    assert_eq!(snapshot_stats(&mut runtime, &rx)["dropped"], 16);
    observation(&mut runtime, &rx, "observe-4", 9);
    assert_eq!(snapshot_stats(&mut runtime, &rx)["dropped"], 16);
    let calls = keep.lock().unwrap().calls.len();
    clock(&mut runtime, &rx, 108);
    event(&mut runtime, &rx, "viu.tick", json!({}));
    assert_eq!(keep.lock().unwrap().calls.len(), calls);
    // Once the rate settles, identical ticks do not republish the scene model.
    assert!(
        event(&mut runtime, &rx, "viu.tick", json!({}))
            .model
            .is_none()
    );
    // Replacement and clear preserve ambiguity; queued retired replies poison
    // existing or future pairings without adding traffic rows.
    event(&mut runtime, &rx, "bustap.pause", json!({"on":false}));
    event(
        &mut runtime,
        &rx,
        "bustap.filter",
        json!({"services":[],"text":"","hide":[]}),
    );
    let old = snapshot_stats(&mut runtime, &rx)["subscription_id"]
        .as_str()
        .unwrap()
        .to_owned();
    named_frame(&mut runtime, &rx, &old, 1, "request", "first");
    named_frame(&mut runtime, &rx, &old, 2, "request", "first");
    event(
        &mut runtime,
        &rx,
        "bustap.filter",
        json!({"services":["example"]}),
    );
    let current = snapshot_stats(&mut runtime, &rx)["subscription_id"]
        .as_str()
        .unwrap()
        .to_owned();
    named_frame(&mut runtime, &rx, &current, 1, "request", "first");
    named_frame(&mut runtime, &rx, &current, 2, "response", "first");
    let rows = event(&mut runtime, &rx, "bustap.rows", json!({"limit":1}))
        .reply
        .unwrap()
        .body;
    assert!(rows["rows"][0]["latency_ms"].is_null());
    event(&mut runtime, &rx, "bustap.clear", json!({}));
    let before = snapshot_stats(&mut runtime, &rx)["seen"].clone();
    named_frame(&mut runtime, &rx, &old, 3, "response", "second");
    assert_eq!(snapshot_stats(&mut runtime, &rx)["seen"], before);
    for (seq, kind, id) in [
        (3, "request", "first"),
        (4, "response", "first"),
        (5, "request", "second"),
        (6, "response", "second"),
    ] {
        named_frame(&mut runtime, &rx, &current, seq, kind, id);
    }
    let rows = event(&mut runtime, &rx, "bustap.rows", json!({}))
        .reply
        .unwrap()
        .body;
    assert!(rows["rows"][1]["latency_ms"].is_null());
    assert!(rows["rows"][3]["latency_ms"].is_null());

    for (name, args) in [
        ("bustap.execute", json!({"id":"file.quit"})),
        ("viu.frame.intent", json!({"value":{"command":"file.quit"}})),
        ("viu.frame.close", json!({})),
    ] {
        let bundle = Bundle::load(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/bustap"),
            &[],
        )
        .unwrap();
        runtime.load(bundle.program).unwrap();
        done(&runtime, &rx);
        event(&mut runtime, &rx, "bus.connected", json!({}));
        let sub = snapshot_stats(&mut runtime, &rx)["subscription_id"].clone();
        // A hung best-effort close must time out and still publish window_close.
        keep.lock().unwrap().stop_hangs = name == "viu.frame.close";
        let started = std::time::Instant::now();
        let result = event(&mut runtime, &rx, name, args);
        if name == "viu.frame.close" {
            assert!(
                started.elapsed() >= Duration::from_millis(900),
                "exercise real send timeout"
            );
        }
        assert_eq!(result.model.unwrap()["window_close"], true);
        let s = keep.lock().unwrap();
        assert_eq!(s.calls.last().unwrap().0, "noded.observe.stop");
        assert_eq!(s.calls.last().unwrap().1["body"]["subscription_id"], sub);
        let calls = s.calls.len();
        drop(s);
        event(&mut runtime, &rx, "viu.tick", json!({}));
        assert_eq!(
            keep.lock().unwrap().calls.len(),
            calls,
            "closing must not subscribe again"
        );
    }
}
