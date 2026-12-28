// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Real agent input and service isolation on a private broker. Build viud,
//! noded and testkit-input-probe before running the ignored render-node tests.
#[path = "support/bus.rs"]
mod bus;
#[path = "support/pattern.rs"]
#[allow(dead_code)]
mod pattern;
#[path = "support/process.rs"]
mod process;
#[path = "support/seats.rs"]
mod seats;

use bus::{Bus, binary, test_binaries};
use comp_model::catalogue::{FOCUS_TOPIC_SUFFIX, topic_name};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use world::comp::injection::BackendInput;

const SERVICE: &str = "comp-headless";

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn floating_window_output_follows_position() {
    use std::os::unix::net::UnixStream;

    let label = "window-output-position";
    let bus = Bus::start(label);
    let process = process::spawn_preferences(label, &bus.url, json!({"_test_two_outputs":true}));
    bus.ready(SERVICE);
    let stream = UnixStream::connect(process.root.join("wayland-headless-test")).unwrap();
    let mut client = pattern::Pattern::sized(stream, label, (180, 140), false);
    client.wait_callback(0);
    let row = window(&bus, SERVICE, label);
    let place = |output: Option<&str>, x| {
        let mut args = target(&row);
        args["x"] = json!(x);
        args["y"] = json!(100);
        if let Some(output) = output {
            args["output"] = json!(output);
        }
        bus.call(SERVICE, "comp.window.place", args);
        window(&bus, SERVICE, label)
    };

    for (output, key, origin) in [
        ("headless-0", "o_headless_0", 0.0),
        ("headless-1", "o_headless_1", 1280.0),
    ] {
        let row = place(Some(output), 100);
        assert_eq!(row["x"].as_f64(), Some(origin + 100.0), "{row}");
        assert_eq!(row["output"], key, "{row}");
    }
    let row = place(None, 200);
    assert_eq!(row["x"].as_f64(), Some(1480.0), "{row}");
    assert_eq!(row["output"], "o_headless_1", "{row}");
}

#[test]
#[ignore = "needs a GPU render node and built viud, mixd and testkit-input-probe"]
fn agent_extents_cross_own_zones_and_clamp_without_moving_human() {
    let bus = Bus::start("agent-extents");
    let mut process = process::spawn_agent_extents("agent-extents", &bus.url);
    for command in [b'A', b'T'] {
        let control = process.control.as_ref().unwrap();
        control.send(&[command]).unwrap();
        let mut ack = [0];
        control.recv(&mut ack).unwrap();
        assert_eq!(ack, [command]);
    }
    let mut probe = Probe::start(&mut process, "headless-agent-extents");
    bus.ready(SERVICE);
    let row = window(&bus, SERVICE, "headless-agent-extents");
    let stream =
        std::os::unix::net::UnixStream::connect(process.root.join("wayland-headless-test"))
            .unwrap();
    let mut confined_app =
        pattern::Pattern::sized(stream, "headless-agent-confinement", (180, 140), false);
    confined_app.wait_callback(0);
    let windows = bus.call(SERVICE, "comp.windows.list", json!({}));
    let mut confined_row = windows["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["app_id"] == "headless-agent-confinement")
        .unwrap()
        .clone();
    // Name the output: the window may open on either, and only on output0 does
    // the pointer keep its second zone when it moves there.
    let mut place = target(&confined_row);
    place.as_object_mut().unwrap().extend(
        json!({"output":"headless-0","x":100,"y":100})
            .as_object()
            .unwrap()
            .clone(),
    );
    bus.call(SERVICE, "comp.window.place", place);
    let windows = bus.call(SERVICE, "comp.windows.list", json!({}));
    confined_row = windows["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["app_id"] == "headless-agent-confinement")
        .unwrap()
        .clone();
    // Row positions are global, so 100,100 is on output0: output1 starts at
    // 1280. The row's `output` cannot tell, as viud enters every window on
    // every output and names whichever comes first.
    let position = json!([confined_row["x"], confined_row["y"]]);
    assert_eq!(
        position,
        json!([100, 100]),
        "the window did not move to headless-0: {confined_row}"
    );
    bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({"seat":"human","window":target(&row),"x":40,"y":50}),
    );
    bus.call(
        SERVICE,
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"press"}),
    );
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"seat":"human","window":target(&row),"key":"a","action":"press"}),
    );
    probe.wait_for("PROBE seat \"seat0\" key 30 1");
    thread::sleep(Duration::from_millis(510));
    let human = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}))["human"].clone();
    // Right: first zone of output0 -> output1 -> second zone of output0.
    // Left from that duplicate must return to output1, not clamp at zone1.
    for (index, (from, x, dx, to, expected_x)) in [
        ("headless-0", 1279, 20, "headless-1", 1),
        ("headless-1", 1279, 20, "headless-0", 1),
        ("headless-0", 0, -20, "headless-1", 1279),
    ]
    .into_iter()
    .enumerate()
    {
        bus.call(
            SERVICE,
            "comp.input.pointer.move",
            json!({"seat":"agent","output":from,"x":x,"y":360}),
        );
        let moved = bus.call(
            SERVICE,
            "comp.input.pointer.move",
            json!({"seat":"agent","dx":dx,"dy":0}),
        );
        let seats = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
        let pointer = &seats["agent"]["pointer"];
        assert_eq!(pointer["output"], to, "crossing {index}: {moved} {seats}");
        assert_eq!(
            pointer["x"], expected_x,
            "crossing {index}: {moved} {seats}"
        );
        assert_eq!(seats["human"], human);
        if index == 1 {
            // A client confines a move while this seat occupies output0's
            // second zone. Ending confinement must retain that zone; the next
            // left crossing must not start from output0's first zone instead.
            bus.call(
                SERVICE,
                "comp.input.pointer.move",
                json!({"seat":"agent","window":target(&confined_row),"x":60,"y":60}),
            );
            bus.call(
                SERVICE,
                "comp.input.key",
                json!({"seat":"agent","window":target(&confined_row),"key":"b"}),
            );
            for _ in 0..20 {
                confined_app.pump();
                thread::sleep(Duration::from_millis(5));
            }
            let confinement = confined_app.confine_region(100, 100);
            assert!(confined_app.state.confined);
            let moved = bus.call(
                SERVICE,
                "comp.input.pointer.move",
                json!({"seat":"agent","dx":500,"dy":0}),
            );
            let pointer = &moved["pointer"];
            assert!(pointer["x"].as_f64().unwrap() < confined_row["x"].as_f64().unwrap() + 180.0);
            confinement.destroy();
            for _ in 0..20 {
                confined_app.pump();
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
    // No neighbour above either zone: both absolute and relative agent input
    // stay on the output, without an invisible off-output cursor or camera pan.
    bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({"seat":"agent","output":"headless-1","x":500,"y":0}),
    );
    bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({"seat":"agent","dx":0,"dy":-100}),
    );
    let seats = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    assert_eq!(seats["agent"]["pointer"]["y"], 0);
    assert_eq!(seats["human"], human);
    let agent = seats["agent"].clone();
    // The human's first crossing still starts at its own first zone. Agent
    // crossings must never have written the human CURSOR_PLACEMENT token.
    bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({"seat":"human","dx":2000,"dy":0}),
    );
    let seats = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    assert_eq!(seats["human"]["pointer"]["output"], "headless-1");
    assert_eq!(seats["agent"], agent);
    // The held human key/button survive all agent extent events.
    assert!(!probe.text().contains("PROBE seat \"seat0\" key 30 0"));
    assert!(!probe.text().contains("PROBE seat \"seat0\" button 272 0"));
    bus.call(SERVICE, "comp.input.pointer.off", json!({"seat":"agent"}));
    let seats = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    assert!(seats["agent"]["pointer"].is_null());
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn agent_drag_transfers_between_clients_and_stop_cancels_without_touching_human() {
    use std::io::{ErrorKind, Read};
    use std::os::unix::net::UnixStream;
    let bus = Bus::start("agent-drag");
    let process = process::spawn_agent_transitions("agent-drag", &bus.url);
    let control = process.control.as_ref().unwrap();
    control.send(b"A").unwrap();
    let mut ack = [0];
    control.recv(&mut ack).unwrap();
    assert_eq!(ack, *b"A");
    bus.ready(SERVICE);
    let connect = || UnixStream::connect(process.root.join("wayland-headless-test")).unwrap();
    let mut source = pattern::Pattern::sized(connect(), "agent-drag-source", (180, 140), false);
    source.wait_callback(0);
    let mut target_client =
        pattern::Pattern::sized(connect(), "agent-drag-target", (180, 140), false);
    target_client.wait_callback(0);
    let rows = bus.call(SERVICE, "comp.windows.list", json!({}));
    assert_eq!(rows["windows"].as_array().unwrap().len(), 2);
    let row = |app: &str| {
        rows["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["app_id"] == app)
            .unwrap()
            .clone()
    };
    let a = row("agent-drag-source");
    let b = row("agent-drag-target");
    assert_eq!(a["agent_seat"], true);
    assert_eq!(b["agent_seat"], true);
    for (row, x) in [(&a, 100), (&b, 500)] {
        let mut args = target(row);
        args.as_object_mut()
            .unwrap()
            .extend(json!({"x":x,"y":100}).as_object().unwrap().clone());
        bus.call(SERVICE, "comp.window.place", args);
    }
    let source_device = source.drag_device("agent");
    let _target_agent_device = target_client.drag_device("agent");
    let _target_human_device = target_client.drag_device("seat0");
    let pump = |source: &mut pattern::Pattern, target: &mut pattern::Pattern| {
        for _ in 0..20 {
            source.pump();
            target.pump();
            thread::sleep(Duration::from_millis(5));
        }
    };
    pump(&mut source, &mut target_client);
    let mut human =
        bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}))["human"].clone();
    for end in ["drop", "stop", "off"] {
        bus.call(
            SERVICE,
            "comp.input.pointer.move",
            json!({"seat":"agent","window":target(&a),"x":60,"y":60}),
        );
        bus.call(
            SERVICE,
            "comp.input.pointer.button",
            json!({"seat":"agent","button":"left","action":"press"}),
        );
        pump(&mut source, &mut target_client);
        let _icon = source.start_drag(&source_device);
        pump(&mut source, &mut target_client);
        bus.call(
            SERVICE,
            "comp.input.pointer.move",
            json!({"seat":"agent","window":target(&b),"x":60,"y":60}),
        );
        pump(&mut source, &mut target_client);
        assert_eq!(
            target_client.state.dnd_enters.last().map(String::as_str),
            Some("agent")
        );
        assert!(
            target_client
                .state
                .dnd_enters
                .iter()
                .all(|seat| seat == "agent")
        );
        let performed = source.state.dnd_performed;
        let drops = target_client.state.dnd_drops;
        if end == "drop" {
            let mut read = target_client.receive_drag();
            let mut bytes = Vec::new();
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                source.pump();
                target_client.pump();
                match read.read_to_end(&mut bytes) {
                    Ok(_) => break,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(e) => panic!("drag receive: {e}"),
                }
                assert!(Instant::now() < until, "drag transfer timed out");
                thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(bytes, b"agent drag payload");
            bus.call(
                SERVICE,
                "comp.input.pointer.button",
                json!({"seat":"agent","button":"left","action":"release"}),
            );
            pump(&mut source, &mut target_client);
            assert_eq!(target_client.state.dnd_drops, drops + 1);
            target_client.finish_drag();
            pump(&mut source, &mut target_client);
            assert_eq!(source.state.dnd_finished, 1);
            assert_eq!(source.state.dnd_performed, performed + 1);
        } else {
            let cancelled = source.state.dnd_cancelled;
            if end == "stop" {
                bus.call(
                    SERVICE,
                    "comp.input.key",
                    json!({"seat":"human","key":"Escape","modifiers":["ctrl","super"]}),
                );
            } else {
                bus.call(SERVICE, "comp.input.pointer.off", json!({"seat":"agent"}));
            }
            pump(&mut source, &mut target_client);
            assert_eq!(source.state.dnd_cancelled, cancelled + 1);
            assert_eq!(
                source.state.dnd_performed, performed,
                "cancellation must never drop"
            );
            assert_eq!(target_client.state.dnd_drops, drops);
            let seats = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
            assert!(seats["agent"]["pointer"].is_null());
        }
        let seats = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
        if end == "stop" {
            // The real human Stop chord counts as human input. Its timestamp
            // advances; pointer, focus and the rest of the seat must stay put.
            assert!(seats["human"]["last_input_us"].is_number());
            assert_ne!(seats["human"]["last_input_us"], human["last_input_us"]);
            human["last_input_us"] = seats["human"]["last_input_us"].clone();
            // The agent waits only for the window that human input reached: here
            // the source, which has the human keyboard focus. The target is free.
            let held = bus.request(
                SERVICE,
                "comp.input.pointer.move",
                json!({"seat":"agent","window":target(&a),"x":60,"y":60}),
            );
            assert_ne!(held["rc"], 0);
            assert!(held.to_string().contains("human_input"), "{held}");
            bus.call(
                SERVICE,
                "comp.input.pointer.move",
                json!({"seat":"agent","window":target(&b),"x":60,"y":60}),
            );
            let seats = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
            assert_eq!(seats["human"], human);
            thread::sleep(Duration::from_millis(510));
        }
        assert_eq!(seats["human"], human);
    }
}

struct Probe {
    child: Child,
    log: PathBuf,
}
impl Drop for Probe {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!("probe log: {}", self.text());
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Probe {
    fn start(process: &mut process::Process, app: &str) -> Self {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !process.root.join("wayland-headless-test").exists() {
            process.assert_running();
            assert!(Instant::now() < deadline, "socket timeout");
            thread::sleep(Duration::from_millis(10));
        }
        let log = process.root.join("probe.log");
        let file = fs::File::create(&log).unwrap();
        let child = Command::new(binary("testkit-input-probe"))
            .args([
                "--seats",
                "--size",
                "400x240",
                "--seconds",
                "35",
                "--app-id",
                app,
            ])
            .env("XDG_RUNTIME_DIR", &process.root)
            .env("WAYLAND_DISPLAY", "wayland-headless-test")
            .stdout(Stdio::from(file.try_clone().unwrap()))
            .stderr(file)
            .spawn()
            .unwrap();
        let mut probe = Self { child, log };
        probe.wait_for("PROBE seats_ready");
        probe.wait_for("PROBE presented 1");
        probe
    }
    fn text(&self) -> String {
        fs::read_to_string(&self.log).unwrap()
    }
    fn wait_for(&mut self, line: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if self.text().lines().any(|entry| entry == line) {
                return;
            }
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "probe exited: {}",
                self.text()
            );
            assert!(Instant::now() < deadline, "missing {line}: {}", self.text());
            thread::sleep(Duration::from_millis(10));
        }
    }
    /// seat0 keeps a keyboard for window focus, so focus may enter and
    /// leave on it; no key, pointer or button event ever reaches it.
    fn no_human_input(&self) {
        for line in self
            .text()
            .lines()
            .filter_map(|line| line.strip_prefix("PROBE seat \"seat0\" "))
        {
            assert!(
                line.starts_with("bound keyboard=1 pointer=0 ")
                    || line == "keyboard_enter"
                    || line == "keyboard_leave",
                "human input: {line}"
            );
        }
    }
}

fn window(bus: &Bus, service: &str, app: &str) -> Value {
    // Probe owns the Wayland connection in another process and continuously
    // dispatches it; there is no local event queue to pump here. Probe::start
    // also waits for its first presentation before this Bus lookup.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let reply = bus.call(service, "comp.windows.list", json!({}));
        let rows = reply["windows"].as_array().unwrap();
        if let Some(row) = rows.first() {
            assert_eq!(rows.len(), 1, "{service}: {reply}");
            assert_eq!(row["app_id"], app, "{service}: {reply}");
            return row.clone();
        }
        assert!(
            Instant::now() < deadline,
            "timed out after 10 s waiting for mapped window app_id={app} on {service}: {reply}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn target(row: &Value) -> Value {
    json!({"id":row["id"],"generation":row["generation"]})
}

#[test]
#[ignore = "needs a GPU render node and built viud, mixd and testkit-input-probe"]
fn human_input_yields_agent_injection_for_500_ms() {
    let bus = Bus::start("agent-yield");
    let mut process = process::spawn_agent_transitions("agent-yield", &bus.url);
    let control = process.control.as_ref().unwrap();
    control.send(b"A").unwrap();
    let mut ack = [0];
    control.recv(&mut ack).unwrap();
    assert_eq!(ack, *b"A");
    let mut probe = Probe::start(&mut process, "headless-agent-yield");
    bus.ready(SERVICE);
    let row = window(&bus, SERVICE, "headless-agent-yield");
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"seat":"human","window":target(&row),"key":"a"}),
    );
    probe.wait_for("PROBE seat \"seat0\" key 30 0");
    let before = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    let refused = bus.request(
        SERVICE,
        "comp.input.key",
        json!({"seat":"agent","window":target(&row),"key":"b"}),
    );
    assert_ne!(refused["rc"], 0, "{refused}");
    assert!(refused.to_string().contains("human_input"), "{refused}");
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"seat":"agent","window":target(&row),"key":"b","action":"release"}),
    );
    thread::sleep(Duration::from_millis(510));
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"seat":"agent","window":target(&row),"key":"b"}),
    );
    probe.wait_for("PROBE seat \"agent\" key 48 0");
    let after = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    assert_eq!(after["human"], before["human"]);
}

#[test]
#[ignore = "needs a GPU render node and built viud, mixd and testkit-input-probe"]
fn agent_chord_tiles_its_window_without_human_input_or_focus_changes() {
    let bus = Bus::start("agent-chord");
    let mut process = process::spawn(1, None, "agent-chord", Some(&bus.url));
    let mut probe = Probe::start(&mut process, "headless-agent-chord");
    bus.ready(SERVICE);
    let row = window(&bus, SERVICE, "headless-agent-chord");
    assert_eq!(row["agent_seat"], true);
    let before = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({
            "seat":"agent", "window":target(&row), "key":"Left", "action":"press", "modifiers":["super"]
        }),
    );
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let windows = bus.call(SERVICE, "comp.windows.list", json!({}));
        if windows["windows"][0]["placement"] == "left" {
            break;
        }
        assert!(
            Instant::now() < until,
            "agent binding did not tile its window: {windows}"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let after = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    assert_eq!(after["human"], before["human"]);
    assert_eq!(after["agent"]["keyboard_focus"]["id"], row["id"]);
    // An agent may drive this window and has just done so. Its place is still
    // remembered, so the app comes back to it after a restart.
    let snapshot = bus.call(SERVICE, "comp.windows.snapshot", json!({}));
    assert_eq!(snapshot["persisted"], true, "{snapshot}");
    let saved = bus.call(SERVICE, "comp.windows.remembered", json!({}));
    let place = &saved["apps"]["headless-agent-chord"][0];
    assert_eq!(place["placement"], "tiled", "{saved}");
    assert_eq!(place["slot"], "left", "{saved}");
    assert_eq!(place["workspace"], row["workspace"], "{saved}");
    probe.no_human_input();
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"seat":"agent","key":"Escape","modifiers":["ctrl","super"]}),
    );
    probe.wait_for("PROBE seat \"agent\" key 125 0");
    assert!(
        !probe.text().contains("PROBE seat \"agent\" key 105 1"),
        "binding leaked to client"
    );
    assert!(
        !probe.text().contains("PROBE seat \"agent\" key 105 0"),
        "Stop leaked an intercepted release"
    );
    let stopped = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    assert_eq!(stopped["human"], before["human"]);
    probe.no_human_input();
}

fn place_window(process: &process::Process, app: &str) -> pattern::Pattern {
    let socket = process.root.join("wayland-headless-test");
    let stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
    let mut client = pattern::Pattern::sized(stream, app, (180, 140), false);
    client.wait_callback(0);
    client
}

fn window_truth(bus: &Bus) -> Vec<Value> {
    bus.call(SERVICE, "viud.truth", json!({}))["windows"]
        .as_array()
        .unwrap()
        .clone()
}

fn move_for_close(bus: &Bus, row: &Value, x: i32) -> Value {
    let mut place = target(row);
    place["x"] = json!(x);
    place["y"] = json!(100);
    place["output"] = json!("headless-0");
    bus.call(SERVICE, "comp.window.place", place);
    let mut live = window_truth(bus)
        .into_iter()
        .find(|live| live["id"] == row["id"])
        .unwrap();
    assert_eq!(live["x"].as_f64(), Some(f64::from(x)), "{live}");
    assert_eq!(live["y"].as_f64(), Some(100.0), "{live}");
    let listed = bus.call(SERVICE, "comp.windows.list", json!({}));
    live["output"] = listed["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|listed| listed["id"] == row["id"])
        .unwrap()["output"]
        .clone();
    live
}

fn remembered_after_close(bus: &Bus, ids: &[&Value]) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let windows = window_truth(bus);
        if windows.iter().all(|row| !ids.contains(&&row["id"])) {
            return bus.call(SERVICE, "comp.windows.remembered", json!({}));
        }
        assert!(
            Instant::now() < deadline,
            "windows still mapped: {windows:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn assert_saved_geometry(rows: &Value, live: &Value, size: (i32, i32)) {
    let x = live["x"].as_f64().unwrap() as i32;
    let y = live["y"].as_f64().unwrap() as i32;
    assert_eq!(live["width"].as_f64(), Some(f64::from(size.0)), "{live}");
    assert_eq!(live["height"].as_f64(), Some(f64::from(size.1)), "{live}");
    let geometry = json!({"x":x,"y":y,"w":size.0,"h":size.1});
    let saved = rows
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["float_geometry"] == geometry))
        .unwrap_or_else(|| panic!("missing {geometry} in {rows}"));
    let output = saved["output"]
        .as_str()
        .unwrap_or_else(|| panic!("missing output in {saved}"));
    assert_eq!(
        comp_model::snapshot::output_key(output),
        live["output"],
        "{saved}"
    );
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_waits_for_the_last_window_and_uses_the_snapshot_key() {
    let raw_app = "dev.mixos.close-places-pair";
    let app = "mix.close-places-pair";
    let bus = Bus::start(app);
    let process = process::spawn(1, None, app, Some(&bus.url));
    bus.ready(SERVICE);
    let mut a = place_window(&process, raw_app);
    let live_a = move_for_close(&bus, &window_truth(&bus)[0], 120);
    let mut b = a.another_window(raw_app);
    b.wait_callback(0);
    let row = window_truth(&bus)
        .into_iter()
        .find(|row| row["id"] != live_a["id"])
        .unwrap();
    assert_eq!(row["app_id"], raw_app);
    let live_b = move_for_close(&bus, &row, 520);

    bus.call(SERVICE, "comp.windows.snapshot", json!({}));
    // Clear the snapshot guard without touching the pair's saved places.
    bus.call(SERVICE, "comp.windows.forget", json!({"app_id": "unused"}));
    let before = bus.call(SERVICE, "comp.windows.remembered", json!({}));
    assert_eq!(before["apps"][app].as_array().unwrap().len(), 2, "{before}");
    assert!(before["apps"].get(raw_app).is_none(), "{before}");

    a.destroy_window();
    assert_eq!(remembered_after_close(&bus, &[&live_a["id"]]), before);
    assert!(
        window_truth(&bus)
            .iter()
            .any(|row| row["id"] == live_b["id"])
    );

    b.destroy_window();
    let after = remembered_after_close(&bus, &[&live_b["id"]]);
    assert!(after["apps"].get(raw_app).is_none(), "{after}");
    let rows = &after["apps"][app];
    assert_eq!(rows.as_array().unwrap().len(), 1, "{after}");
    assert!(rows[0].get("open_at_shutdown").is_none(), "{after}");
    assert_saved_geometry(rows, &live_b, (200, 160));
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_disconnect_saves_both_windows_with_last_drawn_sizes() {
    let app = "close-places-disconnect";
    let bus = Bus::start(app);
    let process = process::spawn(1, None, app, Some(&bus.url));
    bus.ready(SERVICE);
    let mut a = place_window(&process, app);
    a.inset_geometry();
    let live_a = move_for_close(&bus, &window_truth(&bus)[0], 120);
    let mut b = a.another_window(app);
    b.wait_callback(0);
    let row = window_truth(&bus)
        .into_iter()
        .find(|row| row["id"] != live_a["id"])
        .unwrap();
    let live_b = move_for_close(&bus, &row, 520);

    a.disconnect();
    let saved = remembered_after_close(&bus, &[&live_a["id"], &live_b["id"]]);
    let rows = &saved["apps"][app];
    assert_saved_geometry(rows, &live_a, (180, 140));
    assert_saved_geometry(rows, &live_b, (200, 160));
    assert_eq!(rows.as_array().unwrap().len(), 2, "{saved}");
}

fn inset_close_window(
    app: &str,
    width: i32,
    x: i32,
    two_outputs: bool,
) -> (Bus, process::Process, pattern::Pattern, Value) {
    let bus = Bus::start(app);
    let process = process::spawn_preferences(
        app,
        &bus.url,
        json!({
            "_test_two_outputs": two_outputs,
            "remembered_windows": {app: [{"float_geometry": {"x":40,"y":50,"w":180,"h":140}}]}
        }),
    );
    bus.ready(SERVICE);
    let socket = process.root.join("wayland-headless-test");
    let stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
    // Map at the intended logical size before adding the buffer's shadow.
    let mut client = pattern::Pattern::sized(stream, app, (width, 140), false);
    client.wait_callback(0);
    client.geometry_width(width);
    let live = move_for_close(&bus, &window_truth(&bus)[0], x);
    (bus, process, client, live)
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_matches_the_snapshot_slot_when_content_is_smaller() {
    let app = "close-places-slot";
    let bus = Bus::start(app);
    let process = process::spawn(1, None, app, Some(&bus.url));
    bus.ready(SERVICE);
    let socket = process.root.join("wayland-headless-test");
    let stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
    let mut client = pattern::Pattern::named(stream, app, false);
    client.wait_callback(0);
    client.inset_geometry();
    let live = move_for_close(&bus, &window_truth(&bus)[0], 240);
    assert_eq!(live["width"], 180.0, "{live}");
    bus.call(SERVICE, "comp.windows.snapshot", json!({}));
    let before = bus.call(SERVICE, "comp.windows.remembered", json!({}));
    let geometry = &before["apps"][app][0]["float_geometry"];
    assert_eq!(geometry, &json!({"x":240,"y":100,"w":200,"h":160}));
    bus.call(SERVICE, "comp.windows.forget", json!({"app_id": app}));
    client.destroy_window();
    let saved = remembered_after_close(&bus, &[&live["id"]]);
    assert_eq!(&saved["apps"][app][0]["float_geometry"], geometry);
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_destroyed_toplevel_keeps_its_last_drawn_size() {
    let app = "close-places-role";
    let (bus, _process, mut client, live) = inset_close_window(app, 180, 240, false);
    client.destroy_toplevel();
    let saved = remembered_after_close(&bus, &[&live["id"]]);
    assert_saved_geometry(&saved["apps"][app], &live, (180, 140));
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_null_buffer_picks_the_screen_that_a_snapshot_picks() {
    let app = "close-places-shadow";
    // The window itself is mostly on headless-0. With the shadow to its right,
    // which a snapshot counts, most of it is on headless-1.
    let (bus, _process, mut client, live) = inset_close_window(app, 60, 1230, true);
    assert_eq!(live["output"], "o_headless_1", "{live}");
    client.unmap();
    let saved = remembered_after_close(&bus, &[&live["id"]]);
    assert_saved_geometry(&saved["apps"][app], &live, (60, 140));
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_destroyed_toplevel_picks_the_screen_that_a_snapshot_picks() {
    let app = "close-places-inset";
    // Most of the drawn window, shadow included, is on headless-0. Without the
    // 10 of inset, which the client takes with the toplevel, it would not be.
    let (bus, _process, mut client, live) = inset_close_window(app, 180, 1185, true);
    assert_eq!(live["output"], "o_headless_0", "{live}");
    client.destroy_toplevel();
    let saved = remembered_after_close(&bus, &[&live["id"]]);
    assert_saved_geometry(&saved["apps"][app], &live, (180, 140));
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_null_buffer_saves_once() {
    let app = "close-places-unmap";
    // The corner is on headless-0, and most of the window is on headless-1.
    let (bus, process, mut client, live) = inset_close_window(app, 180, 1230, true);
    assert_eq!(live["output"], "o_headless_1", "{live}");
    client.unmap();
    let saved = remembered_after_close(&bus, &[&live["id"]]);
    assert_saved_geometry(&saved["apps"][app], &live, (180, 140));

    // Make an erroneous second save observable even if its row would be identical.
    bus.call(SERVICE, "comp.windows.forget", json!({"app_id": app}));
    let prefs = process.root.join("preferences.json");
    let before = fs::read(&prefs).unwrap();
    client.destroy_toplevel();
    let saved = remembered_after_close(&bus, &[&live["id"]]);
    assert!(saved["apps"].get(app).is_none(), "{saved}");
    assert_eq!(fs::read(&prefs).unwrap(), before);
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_limits_app_ids_to_256_bytes() {
    let label = "close-places-app-id-length";
    let bus = Bus::start(label);
    let process = process::spawn(1, None, label, Some(&bus.url));
    bus.ready(SERVICE);
    for (characters, fits) in [(128, true), (129, false)] {
        let app = "é".repeat(characters);
        let mut client = place_window(&process, &app);
        let row = window(&bus, SERVICE, &app);
        client.destroy_window();
        let saved = remembered_after_close(&bus, &[&row["id"]]);
        assert_eq!(saved["apps"].get(&app).is_some(), fits, "{saved}");
        if !fits {
            let _client = place_window(&process, &app);
            bus.call(SERVICE, "comp.windows.snapshot", json!({}));
            let saved = bus.call(SERVICE, "comp.windows.remembered", json!({}));
            assert!(saved["apps"].get(&app).is_some(), "{saved}");
        }
    }
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_preserves_a_recent_snapshot() {
    let app = "close-places-guard";
    let bus = Bus::start(app);
    let process = process::spawn(1, None, app, Some(&bus.url));
    bus.ready(SERVICE);
    let mut client = place_window(&process, app);
    let row = window(&bus, SERVICE, app);
    let snapshot = bus.call(SERVICE, "comp.windows.snapshot", json!({}));
    assert_eq!(snapshot["persisted"], true, "{snapshot}");
    let before = bus.call(SERVICE, "comp.windows.remembered", json!({}));
    let live = move_for_close(&bus, &row, 320);
    assert_ne!(
        before["apps"][app][0]["float_geometry"]["x"].as_f64(),
        live["x"].as_f64()
    );
    client.destroy_window();
    assert_eq!(remembered_after_close(&bus, &[&row["id"]]), before);
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_ignores_dialogs() {
    let app = "close-places-dialog";
    let bus = Bus::start(app);
    let process = process::spawn(1, None, app, Some(&bus.url));
    bus.ready(SERVICE);
    let mut client = place_window(&process, app);
    let live = move_for_close(&bus, &window_truth(&bus)[0], 160);
    let (surface, xdg, top) = client.dialog(app, 0xff336699);
    let deadline = Instant::now() + Duration::from_secs(10);
    let dialog = loop {
        let windows = window_truth(&bus);
        if let Some(dialog) = windows.into_iter().find(|row| row["id"] != live["id"]) {
            break dialog;
        }
        assert!(Instant::now() < deadline, "dialog did not map");
        thread::sleep(Duration::from_millis(10));
    };

    client.destroy_toplevel();
    let saved = remembered_after_close(&bus, &[&live["id"]]);
    assert_saved_geometry(&saved["apps"][app], &live, (180, 140));
    assert!(
        window_truth(&bus)
            .iter()
            .any(|row| row["id"] == dialog["id"])
    );
    bus.call(SERVICE, "comp.windows.forget", json!({"app_id": app}));
    top.destroy();
    xdg.destroy();
    surface.destroy();
    client.roundtrip();
    let saved = remembered_after_close(&bus, &[&dialog["id"]]);
    assert!(saved["apps"].get(app).is_none(), "{saved}");
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_forget_survives_another_apps_save() {
    let app = "close-places-forget";
    let bus = Bus::start(app);
    let process = process::spawn(1, None, app, Some(&bus.url));
    bus.ready(SERVICE);
    let mut a = place_window(&process, app);
    let a_row = window(&bus, SERVICE, app);
    let other = "close-places-other";
    let _b = place_window(&process, other);
    a.destroy_window();
    let saved = remembered_after_close(&bus, &[&a_row["id"]]);
    assert!(saved["apps"].get(app).is_some(), "{saved}");
    bus.call(SERVICE, "comp.windows.forget", json!({"app_id": app}));
    let b = window(&bus, SERVICE, other);
    bus.call(SERVICE, "comp.window.keep_above", target(&b));
    bus.call(SERVICE, "comp.windows.snapshot", json!({}));
    let saved = bus.call(SERVICE, "comp.windows.remembered", json!({}));
    assert!(saved["apps"].get(app).is_none(), "{saved}");
    assert_eq!(saved["apps"][other][0]["keep_above"], true, "{saved}");
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_keeps_a_personal_title_bar_choice() {
    let app = "close-places-title-bar";
    let bus = Bus::start(app);
    let process = process::spawn_preferences(app, &bus.url, json!({"decorations_ssd": true}));
    bus.ready(SERVICE);
    let socket = process.root.join("wayland-headless-test");
    let stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
    let mut client = pattern::Pattern::sized(stream, app, (180, 140), true);
    client.wait_callback(0);
    let row = window(&bus, SERVICE, app);
    let mut args = target(&row);
    args["show"] = json!(false);
    args["remember"] = json!(false);
    let reply = bus.call(SERVICE, "comp.window.decorations", args);
    assert_eq!(reply["title_bar"], "hidden", "{reply}");
    client.commit_then_destroy();
    let saved = remembered_after_close(&bus, &[&row["id"]]);
    assert_eq!(saved["apps"][app][0]["title_bar"], false, "{saved}");
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_fullscreen_saves_the_floating_restore_place() {
    let app = "close-places-fullscreen";
    let bus = Bus::start(app);
    let process = process::spawn(1, None, app, Some(&bus.url));
    bus.ready(SERVICE);
    let mut client = place_window(&process, app);
    client.allow_resize();
    let live = move_for_close(&bus, &window_truth(&bus)[0], 320);
    let reply = bus.call(SERVICE, "comp.window.fullscreen", target(&live));
    assert_eq!(reply["fullscreen"], true, "{reply}");
    assert_ne!(window_truth(&bus)[0]["x"], live["x"]);
    client.destroy_window();
    let saved = remembered_after_close(&bus, &[&live["id"]]);
    let rows = &saved["apps"][app];
    assert_eq!(rows[0]["placement"], "floating", "{saved}");
    assert_saved_geometry(rows, &live, (180, 140));
    assert!(rows[0].get("title_bar").is_none(), "{saved}");
    assert!(rows[0].get("open_at_shutdown").is_none(), "{saved}");
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_leaves_saved_split_specs_alone() {
    let app = "close-places-splits";
    let bus = Bus::start(app);
    // An extra field makes a rewrite from the compositor's split model visible.
    let splits = json!([{
        "output": "headless-0", "workspace": 1,
        "spec": {"layout": "split", "fraction": 0.7, "fill": false},
        "extra": true
    }]);
    let prefs = json!({"remembered_tile_splits": splits});
    let process = process::spawn_preferences(app, &bus.url, prefs);
    bus.ready(SERVICE);
    let mut client = place_window(&process, app);
    let row = window(&bus, SERVICE, app);
    client.destroy_window();
    let saved = remembered_after_close(&bus, &[&row["id"]]);
    assert_eq!(saved["apps"][app][0]["app_id"], app, "{saved}");
    let bytes = fs::read(process.root.join("preferences.json")).unwrap();
    let prefs: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(prefs["remembered_tile_splits"], splits);
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn close_places_keeps_floating_geometry_under_maximized_and_tiled_windows() {
    let label = "close-places-constrained";
    let bus = Bus::start(label);
    let process = process::spawn(1, None, label, Some(&bus.url));
    bus.ready(SERVICE);
    for (app, placement, slot) in [
        ("close-places-max", "maximized", None),
        ("close-places-tile", "tiled", Some("left")),
    ] {
        let mut client = place_window(&process, app);
        client.allow_resize();
        let live = move_for_close(&bus, &window_truth(&bus)[0], 120);
        let mut args = target(&live);
        args["placement"] = json!(placement);
        if let Some(slot) = slot {
            args["slot"] = json!(slot);
        }
        bus.call(SERVICE, "comp.window.place_as", args);
        bus.call(SERVICE, "comp.windows.snapshot", json!({}));
        let before = bus.call(SERVICE, "comp.windows.remembered", json!({}));
        let mut expected = before["apps"][app][0].clone();
        assert_eq!(expected["placement"], placement, "{expected}");
        assert_eq!(expected["slot"], json!(slot), "{expected}");
        assert_saved_geometry(&before["apps"][app], &live, (180, 140));
        expected.as_object_mut().unwrap().remove("saved_at");
        assert_eq!(
            expected.as_object_mut().unwrap().remove("open_at_shutdown"),
            Some(json!(true))
        );

        bus.call(SERVICE, "comp.windows.forget", json!({"app_id": app}));
        client.destroy_window();
        let saved = remembered_after_close(&bus, &[&live["id"]]);
        let mut row = saved["apps"][app][0].clone();
        assert!(row.is_object(), "{saved}");
        row.as_object_mut().unwrap().remove("saved_at");
        assert_eq!(row, expected);
    }
}

fn save_then_close_one(label: &str) -> (Bus, process::Process, pattern::Pattern, Value) {
    let bus = Bus::start(label);
    let process = process::spawn(1, None, label, Some(&bus.url));
    bus.ready(SERVICE);
    let mut a = place_window(&process, "places-a");
    let b = place_window(&process, "places-b");
    bus.call(SERVICE, "comp.windows.snapshot", json!({}));
    let before = bus.call(SERVICE, "comp.windows.remembered", json!({}));
    assert_eq!(before["apps"]["places-a"][0]["app_id"], "places-a");
    assert_eq!(before["apps"]["places-b"][0]["keep_above"], false);
    a.destroy_window();
    let row = window(&bus, SERVICE, "places-b");
    bus.call(SERVICE, "comp.window.keep_above", target(&row));
    (bus, process, b, before)
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn keep_above_is_saved_at_the_next_snapshot() {
    let (bus, _process, _b, before) = save_then_close_one("places-keep");
    let unchanged = bus.call(SERVICE, "comp.windows.remembered", json!({}));
    assert_eq!(unchanged, before);
    bus.call(SERVICE, "comp.windows.snapshot", json!({}));
    let after = bus.call(SERVICE, "comp.windows.remembered", json!({}));
    let mut closed = before["apps"]["places-a"].clone();
    closed[0]
        .as_object_mut()
        .unwrap()
        .remove("open_at_shutdown");
    assert_eq!(after["apps"]["places-a"], closed);
    assert_eq!(after["apps"]["places-b"][0]["keep_above"], true);
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn snapshot_does_not_restore_forgotten_places() {
    let (bus, _process, mut b, _) = save_then_close_one("places-forget");
    let remembered = || bus.call(SERVICE, "comp.windows.remembered", json!({}));
    assert!(remembered()["apps"].get("places-a").is_some());
    bus.call(SERVICE, "comp.windows.forget", json!({"app_id":"places-a"}));
    bus.call(SERVICE, "comp.windows.snapshot", json!({}));
    let after = remembered();
    assert!(after["apps"].get("places-a").is_none(), "{after}");
    assert_eq!(after["apps"]["places-b"][0]["keep_above"], true);
    b.destroy_window();
    bus.call(SERVICE, "comp.windows.forget", json!({}));
    assert_eq!(remembered()["apps"], json!({}));
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn snapshot_reports_kept_apps_even_when_no_windows_remain() {
    let label = "places-count";
    let bus = Bus::start(label);
    let prefs = json!({
        "remembered_windows": {"old": [{"workspace": 2, "title": "private"}, {"workspace": 3}]}
    });
    let process = process::spawn_preferences(label, &bus.url, prefs);
    bus.ready(SERVICE);
    let mut client = place_window(&process, "places-open");
    let snapshot = || bus.call(SERVICE, "comp.windows.snapshot", json!({}));
    let written = snapshot();
    assert_eq!(written["persisted"], true, "{written}");
    assert_eq!(written["kept"], 1, "{written}");
    // Check the write itself, before a subsequent read can strip the title.
    let bytes = fs::read(process.root.join("preferences.json")).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        saved["remembered_windows"]["old"],
        json!([{"workspace": 2}, {"workspace": 3}])
    );
    client.destroy_window();
    let skipped = snapshot();
    assert_eq!(skipped["persisted"], false, "{skipped}");
    assert_eq!(skipped["kept"], 2, "{skipped}");
}

#[test]
#[ignore = "needs a GPU render node and built viud, mixd and testkit-input-probe"]
fn stop_binding_releases_agent_holds_and_preserves_human_pointer() {
    let bus = Bus::start("agent-stop");
    let mut process = process::spawn_agent_transitions("agent-stop", &bus.url);
    let control = process.control.as_ref().unwrap();
    control.send(b"A").unwrap();
    let mut ack = [0];
    control.recv(&mut ack).unwrap();
    assert_eq!(ack, *b"A");
    let mut probe = Probe::start(&mut process, "headless-agent-stop");
    bus.ready(SERVICE);
    let row = window(&bus, SERVICE, "headless-agent-stop");
    assert_eq!(row["agent_seat"], true);
    bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({"window":target(&row),"x":40,"y":50}),
    );
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"window":target(&row),"key":"a","action":"press"}),
    );
    probe.wait_for("PROBE seat \"agent\" key 30 1");
    bus.call(
        SERVICE,
        "comp.input.pointer.button",
        json!({"button":"left","action":"press"}),
    );
    let before = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"seat":"human","key":"Escape","modifiers":["ctrl","super"]}),
    );
    probe.wait_for("PROBE seat \"agent\" key 30 0");
    probe.wait_for("PROBE seat \"agent\" button 272 0 40 50");
    probe.wait_for("PROBE seat \"agent\" leave");
    let after = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    assert!(after["agent"]["pointer"].is_null());
    assert!(after["agent"]["keyboard_focus"].is_null());
    assert_eq!(after["human"]["pointer"], before["human"]["pointer"]);
}

#[test]
#[ignore = "needs a GPU render node and built viud and mixd"]
fn agent_pointer_off_dismisses_popup_and_restores_parent_keyboard() {
    let bus = Bus::start("pointer-off-popup");
    let mut process = process::spawn(1, None, "pointer-off-popup", Some(&bus.url));
    let deadline = Instant::now() + Duration::from_secs(20);
    let stream = loop {
        if let Ok(stream) =
            std::os::unix::net::UnixStream::connect(process.root.join("wayland-headless-test"))
        {
            break stream;
        }
        process.assert_running();
        assert!(Instant::now() < deadline, "Wayland socket timeout");
        thread::sleep(Duration::from_millis(10));
    };
    let mut app = pattern::Pattern::named(stream, "pointer-off-popup", false);
    app.wait_callback(0);
    bus.ready(SERVICE);
    let row = window(&bus, SERVICE, "pointer-off-popup");
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"window":target(&row),"key":"a","action":"press"}),
    );
    bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({"window":target(&row),"x":40,"y":50}),
    );
    bus.call(
        SERVICE,
        "comp.input.pointer.button",
        json!({"button":"left","action":"press"}),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.state.pointer_buttons == 0 {
        app.pump();
        assert!(Instant::now() < deadline, "press not delivered");
        thread::sleep(Duration::from_millis(5));
    }
    let (surface, popup) = app.popup(true);
    let seats = || bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    let before = seats();
    assert!(!before["agent"]["keyboard_focus"].is_null(), "{before}");
    assert_ne!(
        before["agent"]["keyboard_focus"]["id"], row["id"],
        "popup must hold keyboard grab"
    );
    bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({"seat":"agent","window":target(&row),"x":45,"y":55}),
    );
    let moved = seats();
    assert_eq!(moved["human"], before["human"]);
    assert_eq!(
        moved["agent"]["keyboard_focus"],
        before["agent"]["keyboard_focus"]
    );
    bus.call(SERVICE, "comp.input.pointer.off", json!({}));
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.state.popup_done == 0 || app.state.keyboard_focus.as_ref() != Some(&app.surface) {
        app.pump();
        assert!(
            Instant::now() < deadline,
            "popup_done or parent keyboard enter missing"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let after = seats();
    assert!(after["agent"]["pointer"].is_null(), "{after}");
    assert!(after["agent"]["pointer_focus"].is_null(), "{after}");
    assert_eq!(after["agent"]["keyboard_focus"]["id"], row["id"], "{after}");
    // Untargeted typing must reach the parent, without a focus-repair command.
    let keys = app.state.keys;
    bus.call(SERVICE, "comp.input.key", json!({"key":"b"}));
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.state.keys < keys + 2 {
        app.pump();
        assert!(Instant::now() < deadline, "parent keyboard stranded");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(app.state.keyboard_focus.as_ref(), Some(&app.surface));
    bus.call(SERVICE, "comp.input.pointer.off", json!({}));
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"key":"a","action":"release"}),
    );
    popup.destroy();
    surface.destroy();
    app.pump();
}

#[test]
#[ignore = "needs a GPU render node and built viud, mixd and testkit-input-probe"]
fn agent_sequence_keeps_pointer_through_idle_gap_and_off_replies_are_numbered() {
    let bus = Bus::start("pointer-sequence-idle");
    let mut process = process::spawn(1, None, "pointer-sequence-idle", Some(&bus.url));
    let mut probe = Probe::start(&mut process, "headless-pointer-sequence-idle");
    bus.ready(SERVICE);
    let row = window(&bus, SERVICE, "headless-pointer-sequence-idle");
    let refused = bus.request(SERVICE, "comp.input.sequence", json!({"seat":"human","steps":[
        {"command":"comp.input.pointer.move","args":{"seat":"agent","window":target(&row),"x":40,"y":50}},
        {"command":"comp.input.pointer.off"}
    ]}));
    assert_ne!(refused["rc"], 0, "{refused}");
    assert_ne!(
        refused["body"]["error"], "step_failed",
        "must refuse before execution: {refused}"
    );
    let seats = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    assert!(
        seats["agent"]["pointer"].is_null(),
        "earlier step ran: {seats}"
    );
    assert!(!probe.text().contains("PROBE seat \"agent\" enter"));
    let reply = bus.call(SERVICE, "comp.input.sequence", json!({"seat":"agent","steps":[
        {"command":"comp.input.pointer.move","args":{"window":target(&row),"x":40,"y":50}},
        {"command":"comp.input.pointer.button","delay_ms":11000,"args":{"button":"left","action":"click"}},
        {"command":"comp.input.pointer.off"},
        {"command":"comp.input.pointer.off","args":{"seat":"agent"}},
        {"command":"comp.input.pointer.move","args":{"window":target(&row),"x":40,"y":50}}
    ]}));
    probe.wait_for("PROBE seat \"agent\" button 272 0 40 50");
    probe.wait_for("PROBE seat \"agent\" leave");
    let text = probe.text();
    let click = text
        .find("PROBE seat \"agent\" button 272 1 40 50")
        .unwrap();
    let leave = text.find("PROBE seat \"agent\" leave").unwrap();
    assert!(
        click < leave,
        "idle must not leave before the delayed click: {text}"
    );
    let steps = reply["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 5, "{reply}");
    let mut previous = 0;
    for step in steps {
        let seq = step["input_seq"].as_u64().unwrap();
        assert!(seq > previous, "{reply}");
        previous = seq;
        assert!(step["injected_at_us"].is_u64(), "{step}");
        for field in ["pointer", "target", "targeted", "completed_events", "seat"] {
            assert!(step.get(field).is_some(), "missing {field}: {step}");
        }
    }
    for step in &steps[2..4] {
        assert!(step["pointer"].is_null());
        assert!(step["target"].is_null());
        assert_eq!(step["completed_events"], 0);
    }
    // Finishing the sequence must restore ordinary idle expiry.
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let seats = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
        if seats["agent"]["pointer"].is_null() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "idle did not rearm after sequence end"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[ignore = "needs a GPU render node and built viud, mixd and testkit-input-probe"]
fn agent_pointer_off_leaves_preserves_keys_and_expires_only_when_idle() {
    let bus = Bus::start("pointer-off");
    let mut process = process::spawn(1, None, "pointer-off", Some(&bus.url));
    let mut probe = Probe::start(&mut process, "headless-pointer-off");
    bus.ready(SERVICE);
    let row = window(&bus, SERVICE, "headless-pointer-off");
    let seats = || bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    assert!(seats()["agent"]["pointer"].is_null());
    assert!(seats()["agent"]["pointer_focus"].is_null());
    let move_args = json!({"window":target(&row),"x":40,"y":50});
    bus.call(SERVICE, "comp.input.pointer.move", move_args.clone());
    probe.wait_for("PROBE seat \"agent\" enter 40 50");
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"window":target(&row),"key":"a","action":"press"}),
    );
    probe.wait_for("PROBE seat \"agent\" key 30 1");
    bus.call(
        SERVICE,
        "comp.input.pointer.button",
        json!({"button":"left","action":"press"}),
    );
    bus.call(SERVICE, "comp.input.pointer.off", json!({}));
    probe.wait_for("PROBE seat \"agent\" button 272 0 40 50");
    probe.wait_for("PROBE seat \"agent\" leave");
    let off = seats();
    assert!(off["agent"]["pointer"].is_null());
    assert!(off["agent"]["pointer_focus"].is_null());
    assert!(!off["agent"]["keyboard_focus"].is_null());
    assert!(!probe.text().contains("PROBE seat \"agent\" key 30 0"));
    bus.call(SERVICE, "comp.input.pointer.off", json!({}));
    assert_eq!(seats()["agent"], off["agent"]);
    assert_ne!(
        bus.request(SERVICE, "comp.input.pointer.off", json!({"x":1}))["rc"],
        0
    );
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"key":"a","action":"release"}),
    );
    bus.call(SERVICE, "comp.input.pointer.move", move_args.clone());
    assert!(!seats()["agent"]["pointer"].is_null());
    bus.call(
        SERVICE,
        "comp.input.pointer.button",
        json!({"button":"left","action":"press"}),
    );
    thread::sleep(Duration::from_secs(11));
    assert!(
        !seats()["agent"]["pointer"].is_null(),
        "held click grab must survive"
    );
    // A hold prevents idle-off, so even a release after ten seconds is safe.
    let releases = probe.text().matches("button 272 0").count();
    bus.call(
        SERVICE,
        "comp.input.pointer.button",
        json!({"button":"left","action":"release"}),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while probe.text().matches("button 272 0").count() == releases {
        assert!(
            Instant::now() < deadline,
            "held button release must deliver"
        );
        thread::sleep(Duration::from_millis(10));
    }
    bus.call(
        SERVICE,
        "comp.input.pointer.button",
        json!({"button":"left","action":"press"}),
    );
    let leaves = probe.text().matches("PROBE seat \"agent\" leave").count();
    bus.call(SERVICE, "comp.input.release_all", json!({}));
    assert!(
        !seats()["agent"]["pointer"].is_null(),
        "release_all owes a fresh idle window"
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    while !seats()["agent"]["pointer"].is_null() {
        assert!(Instant::now() < deadline, "idle pointer stayed on");
        thread::sleep(Duration::from_millis(50));
    }
    assert!(seats()["agent"]["pointer_focus"].is_null());
    let deadline = Instant::now() + Duration::from_secs(5);
    while probe.text().matches("PROBE seat \"agent\" leave").count() == leaves {
        assert!(Instant::now() < deadline, "idle-off leave must arrive");
        thread::sleep(Duration::from_millis(10));
    }
    let before = probe.text();
    for (command, args) in [
        ("comp.input.pointer.button", json!({"button":"left"})),
        (
            "comp.input.pointer.button",
            json!({"button":"left","action":"release"}),
        ),
        ("comp.input.pointer.scroll", json!({"dy":12})),
    ] {
        let refused = bus.request(SERVICE, command, args);
        assert_ne!(refused["rc"], 0, "{refused}");
        assert_eq!(refused["body"]["error"], "no_pointer_target");
        assert!(refused["body"]["hint"].as_str().unwrap().contains("move"));
    }
    thread::sleep(Duration::from_millis(100));
    assert_eq!(probe.text(), before, "off input must deliver nothing");
    bus.call(SERVICE, "comp.input.pointer.move", move_args);
    assert!(!seats()["agent"]["pointer"].is_null());
    let before = probe.text().matches("button 272 1").count();
    bus.call(
        SERVICE,
        "comp.input.pointer.button",
        json!({"button":"left"}),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while probe.text().matches("button 272 1").count() == before {
        assert!(
            Instant::now() < deadline,
            "fresh move must restore button delivery"
        );
        thread::sleep(Duration::from_millis(10));
    }
    bus.call(SERVICE, "comp.input.pointer.scroll", json!({"dy":12}));
    probe.wait_for("PROBE seat \"agent\" axis Value(VerticalScroll) 12");
}

#[test]
#[ignore = "needs a GPU render node and built viud, noded and testkit-input-probe"]
fn unapproved_client_sees_one_seat_and_agent_input_is_refused() {
    let bus = Bus::start("seat-denied");
    let mut process = process::spawn_denied("seat-denied", &bus.url);
    let probe = Probe::start(&mut process, "headless-denied");
    bus.ready(SERVICE);
    let caps = seats::capabilities(&process.root);
    assert_eq!(caps.len(), 1, "Firefox regression: {caps:?}");
    assert!(caps.contains_key("seat0"));
    assert!(!probe.text().contains("PROBE seat \"agent\""));
    let row = window(&bus, SERVICE, "headless-denied");
    assert_eq!(row["agent_seat"], false);
    for (command, args) in [
        (
            "comp.input.key",
            json!({"seat":"agent","window":target(&row),"key":"a"}),
        ),
        (
            "comp.input.pointer.move",
            json!({"seat":"agent","window":target(&row),"x":40,"y":50}),
        ),
        (
            "comp.input.pointer.move",
            json!({"seat":"agent","output":"headless-0","x":row["window_x"].as_f64().unwrap()+40.0,"y":row["window_y"].as_f64().unwrap()+50.0}),
        ),
    ] {
        let reply = bus.request(SERVICE, command, args);
        assert_eq!(reply["body"]["error"], "seat_unavailable", "{reply}");
        assert_eq!(reply["body"]["seat"], "agent");
        assert_eq!(reply["body"]["window"], row["id"]);
        assert_eq!(reply["body"]["setting"], "agent_seat.allow");
    }
}

#[test]
fn backend_authority_and_coordinate_bounds_preserve_session_rules() {
    assert!(BackendInput::Headless.agent_authoritative(true));
    assert!(BackendInput::Headless.agent_authoritative(false));
    assert!(BackendInput::Session.agent_authoritative(false));
    assert!(!BackendInput::Session.agent_authoritative(true));
    assert_eq!(BackendInput::default(), BackendInput::Session);
    for (x, y, expected) in [
        (-20.0, 900.0, (0.0, 719.0)),
        (1280.0, -1.0, (1279.0, 0.0)),
        (10.25, 20.5, (10.25, 20.5)),
    ] {
        assert_eq!(
            BackendInput::Headless.output_position(x, y, 1280, 720),
            Some(expected)
        );
    }
    assert_eq!(
        BackendInput::Session.output_position(-1.0, 0.0, 1280, 720),
        None
    );
    assert_eq!(
        BackendInput::Session.output_position(1280.0, 0.0, 1280, 720),
        None
    );
    assert_eq!(
        BackendInput::Session.output_position(1279.5, 719.5, 1280, 720),
        Some((1279.5, 719.5))
    );
}

#[test]
#[ignore = "needs a GPU render node and built viud, noded and testkit-input-probe"]
fn agent_sequence_types_into_a_probe_window() {
    let bus = Bus::start("input");
    let mut process = process::spawn(1, None, "input", Some(&bus.url));
    let mut probe = Probe::start(&mut process, "headless-input");
    bus.ready(SERVICE);
    let row = window(&bus, SERVICE, "headless-input");
    assert_eq!(row["agent_seat"], true);
    // Read the initial pointer before moving it (the camera is pinned).
    let seats = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    println!("initial seats: {seats}");
    assert!(seats["agent"]["pointer"].is_null());
    assert!(seats["agent"]["pointer_focus"].is_null());
    let output_x = row["window_x"].as_f64().unwrap() + 40.0;
    let output_y = row["window_y"].as_f64().unwrap() + 50.0;
    let reply = bus.call(SERVICE, "comp.input.sequence", json!({"seat":"agent","steps":[
        {"command":"comp.input.pointer.move","args":{"output":"headless-0","x":output_x,"y":output_y}},
        {"command":"comp.input.pointer.button","args":{"button":"left","action":"click"}},
        {"command":"comp.input.key","args":{"window":target(&row),"text":"abc"}}
    ]}));
    assert_eq!(reply["steps"].as_array().unwrap().len(), 3, "{reply}");
    for line in [
        "enter 40 50",
        "button 272 1 40 50",
        "button 272 0 40 50",
        "keyboard_enter",
        "key 30 1",
        "key 30 0",
        "key 48 1",
        "key 48 0",
        "key 46 1",
        "key 46 0",
    ] {
        probe.wait_for(&format!("PROBE seat \"agent\" {line}"));
    }
    // The single-step output-name path must project to the same window
    // point as the window-local path, independently of initial placement.
    let moved = bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({"seat":"agent","output":"headless-0","x":output_x+1.0,"y":output_y+1.0}),
    );
    assert_eq!(moved["pointer"]["x"], output_x + 1.0);
    probe.wait_for("PROBE seat \"agent\" motion 41 51");
    bus.call(
        SERVICE,
        "comp.input.pointer.button",
        json!({"seat":"agent","action":"click"}),
    );
    bus.call(SERVICE, "comp.input.key", json!({"seat":"agent","key":"d"}));
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"seat":"agent","text":"e"}),
    );
    probe.wait_for("PROBE seat \"agent\" key 32 0");
    probe.wait_for("PROBE seat \"agent\" key 18 0");
    for (x, y, expected_x, expected_y) in [(-100, 900, 0.0, 719.0), (9000, -20, 1279.0, 0.0)] {
        let reply = bus.call(
            SERVICE,
            "comp.input.pointer.move",
            json!({"seat":"agent","output":"headless-0","x":x,"y":y}),
        );
        assert_eq!(reply["pointer"]["x"], expected_x, "{reply}");
        assert_eq!(reply["pointer"]["y"], expected_y, "{reply}");
    }
    let unknown = bus.request(
        SERVICE,
        "comp.input.pointer.move",
        json!({"output":"unknown-0","x":0,"y":0}),
    );
    assert_eq!(unknown["body"]["error"], "unknown_output", "{unknown}");
    probe.no_human_input();
    println!(
        "sequence + single commands: agent-only enter/motion/button/text; headless-0 bounds clamped"
    );
}

#[test]
#[ignore = "needs a GPU render node and built viud, noded and testkit-input-probe"]
fn agent_runs_survive_without_a_vt() {
    let bus = Bus::start("yield");
    let mut process = process::spawn(1, None, "yield", Some(&bus.url));
    let mut probe = Probe::start(&mut process, "headless-yield");
    bus.ready(SERVICE);
    let row = window(&bus, SERVICE, "headless-yield");
    // 200 taps inject 400 events, crossing SEQUENCE_YIELD_EVENTS (256).
    // A delayed final step also crosses a calloop timer dispatch.
    let mut steps =
        vec![json!({"command":"comp.input.key","args":{"window":target(&row),"key":"a"}}); 200];
    steps.push(json!({"command":"comp.input.key","args":{"key":"b"},"delay_ms":50}));
    let reply = bus.call(
        SERVICE,
        "comp.input.sequence",
        json!({"seat":"agent","steps":steps}),
    );
    assert_eq!(reply["steps"].as_array().unwrap().len(), 201, "{reply}");
    assert!(reply.get("input_cleared").is_none());
    assert!(reply.get("error").is_none(), "{reply}");
    probe.wait_for("PROBE seat \"agent\" key 48 0");
    assert_eq!(
        probe
            .text()
            .lines()
            .filter(|line| *line == "PROBE seat \"agent\" key 30 1")
            .count(),
        200
    );
    probe.no_human_input();
    assert!(process.child.try_wait().unwrap().is_none());
    println!(
        "201 steps / 402 key events completed without a VT, through yield and delay; no input_cleared"
    );
}

#[test]
#[ignore = "needs a GPU render node and built viud, noded and testkit clients"]
fn lock_clears_agent_input() {
    let bus = Bus::start("lock");
    let mut process = process::spawn(1, None, "lock", Some(&bus.url));
    let mut probe = Probe::start(&mut process, "headless-lock");
    bus.ready(SERVICE);
    let row = window(&bus, SERVICE, "headless-lock");
    thread::scope(|scope| {
        let run = scope.spawn(|| {
            bus.request(
                SERVICE,
                "comp.input.sequence",
                json!({
                    "seat":"agent", "steps":[
                        {"command":"comp.input.key","args":{"window":target(&row),"key":"a"}},
                        {"command":"comp.input.key","args":{"key":"b"},"delay_ms":3000}
                    ]
                }),
            )
        });
        // The first event proves admission and that the delayed run is active.
        probe.wait_for("PROBE seat \"agent\" key 30 0");
        assert!(
            !run.is_finished(),
            "sequence must still be waiting when locked"
        );
        let log = process.root.join("lock.log");
        let file = fs::File::create(&log).unwrap();
        let child = Command::new(binary("testkit-lock-client"))
            .args(["--hold", "30"])
            .env("XDG_RUNTIME_DIR", &process.root)
            .env("WAYLAND_DISPLAY", "wayland-headless-test")
            .stdout(Stdio::from(file.try_clone().unwrap()))
            .stderr(file)
            .spawn()
            .unwrap();
        let mut lock = Probe { child, log };
        lock.wait_for("locked");
        let reply = run.join().unwrap();
        assert_eq!(reply["body"]["error"], "input_cleared", "{reply}");
        assert_ne!(reply["rc"], 0, "{reply}");
        // Allow focus-leave cleanup to reach the probe, then wait beyond the
        // cancelled step's original deadline: no agent event may follow it.
        thread::sleep(Duration::from_millis(200));
        let agent_events = |text: String| {
            text.lines()
                .filter(|line| line.starts_with("PROBE seat \"agent\" "))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let before = agent_events(probe.text());
        thread::sleep(Duration::from_millis(3200));
        assert_eq!(agent_events(probe.text()), before);
        assert!(!probe.text().contains("PROBE seat \"agent\" key 48 "));
        assert_eq!(
            unsafe { libc::kill(lock.child.id() as i32, libc::SIGUSR1) },
            0
        );
        lock.wait_for("unlocked");
        let reply = bus.call(
            SERVICE,
            "comp.input.sequence",
            json!({
                "seat":"agent", "steps":[
                    {"command":"comp.input.key","args":{"window":target(&row),"key":"c"}}
                ]
            }),
        );
        assert_eq!(reply["steps"].as_array().unwrap().len(), 1, "{reply}");
        probe.wait_for("PROBE seat \"agent\" key 46 0");
    });
    probe.no_human_input();
}

#[test]
#[ignore = "needs a GPU render node and built viud, noded and testkit-input-probe"]
fn scale_two_starts_off_clamps_and_delivers_logical_coordinates() {
    let bus = Bus::start("scale-two");
    let mut process = process::spawn(2, None, "scale-two", Some(&bus.url));
    let mut probe = Probe::start(&mut process, "headless-scale-two");
    bus.ready(SERVICE);
    let row = window(&bus, SERVICE, "headless-scale-two");
    let seats = bus.call(SERVICE, "comp.props.get", json!({"path":"input.seats"}));
    assert!(seats["agent"]["pointer"].is_null(), "{seats}");
    assert!(seats["agent"]["pointer_focus"].is_null(), "{seats}");
    let clamped = bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({
            "seat":"agent", "output":"headless-0", "x":10000, "y":10000
        }),
    );
    assert_eq!(clamped["pointer"]["x"], 639.0, "{clamped}");
    assert_eq!(clamped["pointer"]["y"], 359.0, "{clamped}");
    // Leave the surface before asserting its next enter. Output positions
    // and the probe's local positions must both stay logical at scale two.
    bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({
            "seat":"agent", "output":"headless-0", "x":0, "y":0
        }),
    );
    let x = row["window_x"].as_f64().unwrap() + 40.0;
    let y = row["window_y"].as_f64().unwrap() + 50.0;
    bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({
            "seat":"agent", "output":"headless-0", "x":x, "y":y
        }),
    );
    probe.wait_for("PROBE seat \"agent\" enter 40 50");
    bus.call(
        SERVICE,
        "comp.input.pointer.move",
        json!({
            "seat":"agent", "output":"headless-0", "x":x+1.0, "y":y+1.0
        }),
    );
    probe.wait_for("PROBE seat \"agent\" motion 41 51");
    probe.no_human_input();
}

#[test]
#[ignore = "needs a GPU render node and built viud, noded and testkit-input-probe"]
fn two_instances_register_distinct_services() {
    let bus = Bus::start("two");
    let mut first = process::spawn(1, None, "two-a", Some(&bus.url));
    let mut second = process::spawn_service("two-b", &bus.url, "comp-rec");
    let _observer = bus.observe();
    let counts = || bus.call("headless-observer", "observer.count", json!({}));
    assert_eq!(counts(), json!({"first":0,"second":0}));
    let mut a = Probe::start(&mut first, "headless-first");
    let wait_counts = |expected: Value| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let actual = counts();
            if actual == expected {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "topic counts {actual}, expected {expected}"
            );
            thread::sleep(Duration::from_millis(20));
        }
        // Give an erroneously cross-published edge time to reach the other
        // subscription, then require silence there as well as the own edge.
        thread::sleep(Duration::from_millis(200));
        assert_eq!(counts(), expected);
    };
    wait_counts(json!({"first":1,"second":0}));
    let b = Probe::start(&mut second, "headless-second");
    wait_counts(json!({"first":1,"second":1}));
    for service in [SERVICE, "comp-rec"] {
        bus.ready(service);
    }
    let row_a = window(&bus, SERVICE, "headless-first");
    let row_b = window(&bus, "comp-rec", "headless-second");
    let info_a = bus.call(SERVICE, "comp.props.get", json!({"path":"info"}));
    let info_b = bus.call("comp-rec", "comp.props.get", json!({"path":"info"}));
    assert_eq!(info_a["service"], SERVICE);
    assert_eq!(info_b["service"], "comp-rec");
    assert!(info_a["instance"].is_string(), "{info_a}");
    assert_ne!(info_a["instance"], info_b["instance"]);
    // Focus names come from the same resolver used by the transport. Mapped
    // and session topics prove the live publisher namespaces on the broker.
    assert_eq!(
        topic_name(SERVICE, FOCUS_TOPIC_SUFFIX),
        "comp-headless.focus.changed"
    );
    assert_eq!(
        topic_name("comp-rec", FOCUS_TOPIC_SUFFIX),
        "comp-rec.focus.changed"
    );
    assert_ne!(
        topic_name(SERVICE, FOCUS_TOPIC_SUFFIX),
        topic_name("comp-rec", FOCUS_TOPIC_SUFFIX)
    );
    let topics = bus.call("noded", "topic.list", json!({}));
    println!("broker topics: {topics}");
    for service in [SERVICE, "comp-rec"] {
        for suffix in ["surface.mapped", "session.changed"] {
            let expected = format!("{service}.{suffix}");
            assert!(
                topics
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["name"] == expected && row["last_publisher"] == service),
                "{topics}"
            );
        }
    }
    bus.call(
        SERVICE,
        "comp.input.key",
        json!({"window":target(&row_a),"text":"a"}),
    );
    a.wait_for("PROBE seat \"agent\" key 30 0");
    assert!(!b.text().contains("PROBE seat \"agent\" key "));
    let before_b = bus.call("comp-rec", "comp.window.stats", target(&row_b));
    let reset = bus.call(SERVICE, "comp.window.stats.reset", target(&row_a));
    let after_b = bus.call("comp-rec", "comp.window.stats", target(&row_b));
    assert!(before_b["since_us"].is_number(), "{before_b}");
    assert_eq!(before_b["since_us"], after_b["since_us"]);
    assert_ne!(after_b["since_us"], reset["since_us"]);
    assert!(after_b["presented"].as_u64().unwrap() >= before_b["presented"].as_u64().unwrap());
    window(&bus, SERVICE, "headless-first");
    window(&bus, "comp-rec", "headless-second");
    assert!(first.child.try_wait().unwrap().is_none());
    assert!(second.child.try_wait().unwrap().is_none());
    println!(
        "comp-headless and comp-rec: distinct instance/focus topics, windows and input; both alive"
    );
}

#[test]
#[ignore = "needs a GPU render node and built viud, noded and testkit-input-probe"]
fn human_seat_has_no_sources() {
    let bus = Bus::start("human");
    let mut process = process::spawn(1, None, "human", Some(&bus.url));
    let probe = Probe::start(&mut process, "headless-seats");
    bus.ready(SERVICE);
    let caps = seats::capabilities(&process.root);
    assert_eq!(caps.len(), 2);
    assert_eq!(
        caps["seat0"],
        wayland_client::protocol::wl_seat::Capability::Keyboard,
        "seat0 advertised capabilities: {caps:?}"
    );
    assert_eq!(
        caps["agent"],
        wayland_client::protocol::wl_seat::Capability::Pointer
            | wayland_client::protocol::wl_seat::Capability::Keyboard
    );
    let text = probe.text();
    assert!(
        text.contains("PROBE seat \"seat0\" bound keyboard=1 pointer=0 "),
        "{text}"
    );
    assert!(
        text.contains("PROBE seat \"agent\" bound keyboard=1 pointer=1 "),
        "{text}"
    );
    for (command, args) in [
        (
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":20,"y":20}),
        ),
        (
            "comp.input.pointer.button",
            json!({"seat":"human","action":"click"}),
        ),
        ("comp.input.key", json!({"seat":"human","key":"a"})),
        ("comp.input.key", json!({"seat":"human","text":"abc"})),
        ("comp.input.pointer.scroll", json!({"seat":"human","dy":10})),
    ] {
        let reply = bus.request(SERVICE, command, args);
        assert_ne!(reply["rc"], 0, "{reply}");
        assert_eq!(reply["body"]["error"], "seat_unavailable", "{reply}");
        assert_eq!(reply["body"]["seat"], "human", "{reply}");
        assert_eq!(reply["body"]["reason"], "no_sources", "{reply}");
    }
    probe.no_human_input();
    assert!(process.child.try_wait().unwrap().is_none());
    bus.call(SERVICE, "comp.windows.list", json!({}));
    println!(
        "seat0: keyboard (focus) only; agent: both; five human commands refused seat_unavailable and viud stayed up"
    );
}
