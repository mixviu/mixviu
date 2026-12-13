// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer, zwlr_layer_surface_v1::KeyboardInteractivity,
};

struct Reporter(std::process::Child, String);
impl Drop for Reporter {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Reporter {
    fn named(bus: &Bus, name: &str) -> Self {
        let child = Command::new(
            std::env::var_os("MIX_TEST_MIX_EXE").unwrap_or_else(|| "/opt/mix/bin/mix".into()),
        )
        .arg("--serve")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/panel-focus.mix"))
        .args(["--name", name])
        .env("MIX_NODED_URL", &bus.url)
        .env("MIX_RUN", bus.root.join("run"))
        .env("MIX_ETC", bus.root.join("etc"))
        .env("MIX_VAR", bus.root.join("var"))
        .env("MIX_NODE_CONFIG", bus.root.join("etc/node.conf.mix"))
        .spawn()
        .unwrap();
        Self(child, name.into())
    }
    fn call(&self, bus: &Bus, command: &str, body: Value, rc: i32) -> Value {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let output = helper(
                "call",
                &bus.root,
                &[
                    "focus.forward",
                    &json!({"command":command,"body":body}).to_string(),
                    &self.1,
                ],
                Some(&bus.url),
            );
            assert!(output.status.success(), "{output:?}");
            let text = String::from_utf8_lossy(&output.stdout);
            let reply: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
            assert!(
                reply["rc"].as_i64().is_some(),
                "malformed rc reply: {reply}"
            );
            if reply["rc"] == 0 {
                let forwarded: Value = match &reply["body"] {
                    Value::String(s) => serde_json::from_str(s).unwrap(),
                    v => v.clone(),
                };
                assert_eq!(forwarded["rc"], rc, "{command} {body}: {forwarded}");
                return forwarded;
            }
            assert!(Instant::now() < until, "reporter readiness: {reply}");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn hover_panel(bus: &Bus, bottom: bool) {
    for (x, y) in [(600, 100), if bottom { (200, 700) } else { (20, 200) }] {
        bus.call(
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":x,"y":y}),
        );
    }
}

fn wait_keyboard_return(clients: &mut [&mut Pattern], previous: u64) {
    let until = Instant::now() + Duration::from_secs(60);
    while clients[0].state.keyboard_enters <= previous {
        assert!(
            Instant::now() < until,
            "modal keyboard return was not delivered"
        );
        pump_patterns(clients);
        thread::sleep(Duration::from_millis(20));
    }
}

fn human_authority(process: &process::Process) -> Vec<u8> {
    let control = process.control.as_ref().unwrap();
    control.send(b"Q").unwrap();
    let mut bytes = vec![0; 65536];
    let n = control.recv(&mut bytes).unwrap();
    bytes.truncate(n);
    bytes
}

fn seat_focus(bus: &Bus, seat: &str) -> Value {
    bus.call(
        "comp.props.get",
        json!({"path":format!("input.seats.{seat}.keyboard_focus")}),
    )
}

fn two_seat_panel_proof(case: u8) {
    assert!(
        inactive_fixture_available(),
        "two-seat proofs require the native fixture"
    );
    let bus = Bus::start(&format!("panel-two-seat-{case}"));
    let mut process = process::spawn_agent_transitions("panel-two-seat", &bus.url);
    let mut prior = Pattern::named(connect(&mut process), "focus-prior", false);
    prior.wait_callback(0);
    let mut owner = Pattern::named(connect(&mut process), "focus-owner", false);
    owner.wait_callback(0);
    let (surface, role) = owner.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    surface.commit();
    owner.pump();
    bus.ready();
    let control = process.control.as_ref().unwrap();
    control.send(b"A").unwrap();
    let mut ack = [0];
    control.recv(&mut ack).unwrap();
    assert_eq!(ack, *b"A");
    let row = bus.window_for("focus-prior", &mut [&mut prior, &mut owner]);
    let agent_row = bus.window_for("focus-owner", &mut [&mut prior, &mut owner]);
    bus.call(
        "comp.window.focus",
        place_args(&row, json!({"raise":false})),
    );
    let reporter = Reporter::named(&bus, "panel-two-seat-holder");
    let args = |extra: Value| {
        let mut args = json!({"output":"headless-0","edge":"bottom","surface":"viu-panel-bottom"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
    let initial_human = seat_focus(&bus, "human");
    let agent_move = |panel: bool| {
        if panel {
            bus.call(
                "comp.input.pointer.move",
                json!({"seat":"agent","output":"headless-0","x":200,"y":700}),
            );
        } else {
            bus.call("comp.input.pointer.move", json!({"seat":"agent","window":{"id":agent_row["id"],"generation":agent_row["generation"]},"x":10,"y":10,"require_hit":true}));
        }
    };
    if case == 1 {
        let before = human_authority(&process);
        agent_move(true);
        bus.call(
            "comp.input.pointer.button",
            json!({"seat":"agent","button":"left","action":"click"}),
        );
        bus.call("comp.input.key", json!({"seat":"agent","key":"a"}));
        assert!(
            !seat_focus(&bus, "agent").is_null(),
            "Agent panel input was not delivered"
        );
        assert_eq!(
            human_authority(&process),
            before,
            "Agent input minted Human authority"
        );
        reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
        assert_eq!(
            seat_focus(&bus, "human"),
            initial_human,
            "Agent input stole Human focus"
        );
        return;
    }
    hover_panel(&bus, true);
    if case == 2 {
        // Fresh admitted Human delivery, then every Agent input class elsewhere.
        bus.call(
            "comp.input.pointer.button",
            json!({"seat":"human","button":"left","action":"click"}),
        );
        bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
        let before = human_authority(&process);
        agent_move(false);
        bus.call(
            "comp.input.pointer.button",
            json!({"seat":"agent","button":"left","action":"click"}),
        );
        bus.call("comp.input.key", json!({"seat":"agent","key":"a"}));
        bus.call("comp.input.pointer.scroll", json!({"seat":"agent","dy":1}));
        assert_eq!(
            human_authority(&process),
            before,
            "Agent input revoked Human authority"
        );
        reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
        // Positive counterpart: real Human input elsewhere still revokes.
        hover_panel(&bus, true);
        bus.call(
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":600,"y":100}),
        );
        reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
        return;
    }
    if case == 5 {
        agent_move(true);
        let before = human_authority(&process);
        reporter.call(
            &bus,
            "comp.panel.mode",
            args(json!({"mode":"pinned","seat":"agent"})),
            0,
        );
        assert_ne!(
            seat_focus(&bus, "agent"),
            Value::Null,
            "Agent panel request did not focus"
        );
        assert_eq!(
            seat_focus(&bus, "human"),
            initial_human,
            "Agent panel request moved Human keyboard"
        );
        assert_eq!(
            human_authority(&process),
            before,
            "Agent panel request consumed Human authority"
        );
        reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
        return;
    }
    if case == 4 {
        agent_move(false);
        bus.call(
            "comp.input.pointer.button",
            json!({"seat":"agent","button":"left","action":"click"}),
        );
        let agent = seat_focus(&bus, "agent");
        assert!(!agent.is_null(), "Agent keyboard must start elsewhere");
        assert_eq!(
            agent["id"], agent_row["id"],
            "Agent keyboard missed its window"
        );
        reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
        assert_eq!(
            seat_focus(&bus, "agent"),
            agent,
            "Human grant moved Agent keyboard"
        );
        return;
    }
    assert_eq!(case, 3);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    let human = seat_focus(&bus, "human");
    let before = human_authority(&process);
    agent_move(false);
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"agent","button":"left","action":"click"}),
    );
    assert_eq!(
        seat_focus(&bus, "agent")["id"],
        agent_row["id"],
        "Agent window action did not focus its own keyboard"
    );
    assert_eq!(
        seat_focus(&bus, "human"),
        human,
        "Agent window action moved Human keyboard"
    );
    assert_eq!(
        human_authority(&process),
        before,
        "Agent window action changed saved return or authority"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        seat_focus(&bus, "human"),
        initial_human,
        "Agent window action lost Human return"
    );
}

#[test]
fn agent_panel_input_cannot_authorise_human_request() {
    two_seat_panel_proof(1);
}
#[test]
fn agent_elsewhere_input_preserves_human_authority() {
    two_seat_panel_proof(2);
}
#[test]
fn agent_window_focus_preserves_human_panel_return() {
    two_seat_panel_proof(3);
}
#[test]
fn human_panel_grant_preserves_agent_keyboard() {
    two_seat_panel_proof(4);
}
#[test]
fn agent_panel_request_preserves_fresh_human_authority() {
    two_seat_panel_proof(5);
}

#[test]
fn refused_human_input_records_no_panel_credit_or_revocation() {
    assert!(
        inactive_fixture_available(),
        "admission proof requires the native fixture"
    );
    let bus = Bus::start("panel-refused-human");
    let mut process = process::spawn_transitions("panel-refused-human", &bus.url);
    let mut prior = Pattern::named(connect(&mut process), "focus-prior", false);
    prior.wait_callback(0);
    let mut owner = Pattern::named(connect(&mut process), "focus-owner", false);
    owner.wait_callback(0);
    let (surface, role) = owner.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    surface.commit();
    owner.pump();
    bus.ready();
    let control = process.control.as_ref().unwrap();
    control.send(b"A").unwrap();
    let mut ack = [0];
    control.recv(&mut ack).unwrap();
    assert_eq!(ack, *b"A");
    let reporter = Reporter::named(&bus, "panel-refused-holder");
    let args = |extra: Value| {
        let mut args = json!({"output":"headless-0","edge":"bottom","surface":"viu-panel-bottom"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
    // Deliberately use the owned broker's TCP endpoint: no attested local
    // principal. The ordinary positive tests use its protected Unix endpoint.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let caller = runtime
        .block_on(bus::native_client::NodedClient::connect(
            "panel-unverified",
            &bus._owner.url,
        ))
        .unwrap();
    let refuse = |command: &str, body: Value| {
        let refusal = runtime
            .block_on(caller.call("comp-headless", command, body))
            .expect_err("unadmitted Human operation ran");
        assert!(
            refusal.to_string().contains("caller_unverified"),
            "wrong refusal: {refusal}"
        );
    };
    let before = human_authority(&process);
    refuse(
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":200,"y":700}),
    );
    assert_eq!(
        human_authority(&process),
        before,
        "refused Human input minted panel authority"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    let fresh = human_authority(&process);
    refuse("comp.input.key", json!({"seat":"human","key":"a"}));
    assert_eq!(
        human_authority(&process),
        fresh,
        "refused Human input revoked panel authority"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
}

fn physical_input(
    bus: &Bus,
    process: &process::Process,
    command: u8,
    clients: &mut [&mut Pattern],
) -> String {
    process.control.as_ref().unwrap().send(&[command]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let title = format!("physical-input-{}", command as char);
    loop {
        // comp.windows.list deliberately hides windows while locked. The
        // owned fixture observes its applied marker through compositor truth.
        let row = if matches!(command, b'K' | b'r' | b'z') {
            let truth = bus.call("viud.truth", json!({}));
            truth["windows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["app_id"] == "focus-prior")
                .unwrap()
                .clone()
        } else {
            bus.window_for("focus-prior", clients)
        };
        if let Some(applied) = row["title"]
            .as_str()
            .filter(|value| value.starts_with(&title))
        {
            return applied.to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "physical input was not applied: {title}"
        );
        pump_patterns(clients);
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn native_panel_focus_restores_prior_and_refuses_dead_or_foreign_layers() {
    if !inactive_fixture_available() {
        return;
    }
    let bus = Bus::start("panel-focus");
    let mut process = process::spawn_transitions("panel-focus", &bus.url);
    let mut prior = Pattern::named(connect(&mut process), "focus-prior", false);
    prior.wait_callback(0);
    let mut top = Pattern::named(connect(&mut process), "focus-top", false);
    top.wait_callback(0);
    let mut owner = Pattern::named(connect(&mut process), "focus-owner", false);
    owner.wait_callback(0);
    let (surface, mut role) = owner.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    surface.commit();
    owner.pump();
    bus.ready();
    let control = process.control.as_ref().unwrap();
    control.send(b"A").unwrap();
    let mut ack = [0];
    control.recv(&mut ack).unwrap();
    assert_eq!(ack, *b"A");
    let prior_row = bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner]);
    let reporter = Reporter::named(&bus, "panel-focus-gate");
    let second = Reporter::named(&bus, "panel-focus-other");
    let identity = json!({"output":"headless-0","edge":"bottom","surface":"viu-panel-bottom"});
    let args = |extra: Value| {
        let mut args = identity.clone();
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
    physical_input(
        &bus,
        &process,
        b'e',
        &mut [&mut prior, &mut top, &mut owner],
    );
    // Focus without raising: the previous window deliberately differs from
    // the highest visible window, making the restore negative control useful.
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    physical_input(
        &bus,
        &process,
        b'v',
        &mut [&mut prior, &mut top, &mut owner],
    );
    let owed_lock = owner.lock_session();
    physical_input(
        &bus,
        &process,
        b'z',
        &mut [&mut prior, &mut top, &mut owner],
    );
    let enters = prior.state.keyboard_enters;
    owed_lock.unlock_and_destroy();
    owner.pump();
    wait_keyboard_return(&mut [&mut prior, &mut top, &mut owner], enters);
    let before = owner.state.keyboard_enters;
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    // Unconsumed hover authority still loses to typing elsewhere.
    let keys_before = prior.state.keys;
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert!(
        prior.state.keys > keys_before,
        "typing missed the focused window"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    owner.pump();
    // Same-surface physical motion must not revive old enter authority after
    // the user typed elsewhere. Fresh enter and click remain deliberate input.
    let pointer = owner.state.pointer_focus.clone();
    physical_input(
        &bus,
        &process,
        b'M',
        &mut [&mut prior, &mut top, &mut owner],
    );
    owner.pump();
    assert_eq!(
        owner.state.pointer_focus, pointer,
        "motion unexpectedly entered a surface"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":600,"y":100}),
    );
    physical_input(
        &bus,
        &process,
        b'I',
        &mut [&mut prior, &mut top, &mut owner],
    );
    owner.pump();
    assert_eq!(
        owner.state.pointer_focus.as_ref(),
        Some(&surface),
        "physical enter missed the panel"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    hover_panel(&bus, true);
    let fresh_top = bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner]);
    bus.call(
        "comp.window.focus",
        place_args(&fresh_top, json!({"raise":false})),
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    pump_patterns(&mut [&mut owner, &mut prior, &mut top]);
    assert!(
        owner.state.keyboard_enters > before,
        "native grant never reached layer"
    );
    // A grant is one-shot, even while this layer still has keyboard focus.
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    let panel_keys = owner.state.keys;
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert!(
        owner.state.keys > panel_keys,
        "typing missed the focused panel"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    // This grant did not move focus: consumption itself must prevent reuse.
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "release did not restore displaced window"
    );
    let keys_before = prior.state.keys;
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert!(
        prior.state.keys > keys_before,
        "typing missed the restored window"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    let locked = owner.lock_session();
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    let restore_enters = owner.state.keyboard_enters;
    locked.unlock_and_destroy();
    owner.pump();
    wait_keyboard_return(&mut [&mut owner, &mut prior, &mut top], restore_enters);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "lock lost panel return"
    );

    // A complete unguarded P -> W -> P queue must replace the stale return.
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    physical_input(
        &bus,
        &process,
        b'o',
        &mut [&mut prior, &mut top, &mut owner],
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "roundtrip retained stale saved return"
    );
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    let locked_release = owner.lock_session();
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        physical_input(
            &bus,
            &process,
            b'r',
            &mut [&mut prior, &mut top, &mut owner]
        ),
        "physical-input-r",
        "guarded release retained authority"
    );
    locked_release.unlock_and_destroy();
    owner.pump();
    let deadline = Instant::now() + Duration::from_secs(60);
    while bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"] != true
    {
        assert!(
            Instant::now() < deadline,
            "guarded release restore was not serviced"
        );
        pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    }
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);

    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"press"}),
    );
    owner.pump();
    let popup_enters = owner.state.keyboard_enters;
    let (popup_surface, popup) = owner.layer_popup_grabbed(&role, true);
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert!(
        owner.state.keyboard_enters > popup_enters,
        "popup never grabbed keyboard"
    );
    let restore_enters = owner.state.keyboard_enters;
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"release"}),
    );
    // The client dismisses its popup in response to Escape, with no later button.
    let key_events = owner.state.key_codes.len();
    bus.call("comp.input.key", json!({"seat":"human","key":"Escape"}));
    owner.pump();
    assert!(
        owner.state.key_codes[key_events..].contains(&1),
        "popup client missed Escape"
    );
    popup.destroy();
    popup_surface.destroy();
    owner.pump();
    // Smithay services an ended popup keyboard grab on the next input.
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    wait_keyboard_return(&mut [&mut owner, &mut prior, &mut top], restore_enters);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "popup grab lost panel return"
    );

    // A deliberate departure happened before this lock. Defer its queued
    // notification to force service while locked, then prove it was dropped.
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    physical_input(
        &bus,
        &process,
        b'J',
        &mut [&mut prior, &mut top, &mut owner],
    );
    let lock = owner.lock_session();
    assert_eq!(
        physical_input(
            &bus,
            &process,
            b'K',
            &mut [&mut prior, &mut top, &mut owner]
        ),
        "physical-input-K-cleared",
        "deliberate departure retained its return under a later lock"
    );
    let enters = top.state.keyboard_enters;
    lock.unlock_and_destroy();
    owner.pump();
    wait_keyboard_return(&mut [&mut top, &mut prior, &mut owner], enters);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "deferred return stole keyboard after unlock"
    );
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );

    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    control.send(b"t").unwrap();
    let until = Instant::now() + Duration::from_secs(60);
    while bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["title"]
        != "touch-gesture-consumed"
    {
        assert!(Instant::now() < until, "touch gesture was not applied");
        pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    }
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    // Pointer already belongs to W; keyboard stays on the panel. Rearm by key,
    // then motion within W (no enter) must revoke that authority.
    let other_window = bus.window_for("focus-owner", &mut [&mut prior, &mut top, &mut owner]);
    let move_to_window = |x| json!({"seat":"human","window":{"id":other_window["id"],"generation":other_window["generation"]},"x":x,"y":10,"require_hit":true});
    bus.call("comp.input.pointer.move", move_to_window(10));
    owner.pump();
    let pointer_focus = owner.state.pointer_focus.clone();
    assert!(
        pointer_focus.is_some() && pointer_focus.as_ref() != Some(&surface),
        "motion did not enter another window"
    );
    let motions = owner.state.pointer_motions;
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    bus.call("comp.input.pointer.move", move_to_window(11));
    owner.pump();
    assert_eq!(
        owner.state.pointer_focus, pointer_focus,
        "motion changed enter target"
    );
    assert!(
        owner.state.pointer_motions > motions,
        "motion was not delivered"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);

    // Physical discrete scroll in W revokes a key delivered to the panel,
    // even though no keyboard focus change or pointer enter occurs.
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    let scroll_window = bus.window_for("focus-owner", &mut [&mut prior, &mut top, &mut owner]);
    bus.call("comp.input.pointer.move", json!({"seat":"human","window":{
        "id":scroll_window["id"],"generation":scroll_window["generation"]},"x":10,"y":10,"require_hit":true}));
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    owner.pump();
    let axes = owner.state.pointer_axes;
    physical_input(
        &bus,
        &process,
        b'S',
        &mut [&mut prior, &mut top, &mut owner],
    );
    owner.pump();
    assert!(
        owner.state.pointer_axes > axes,
        "physical scroll never reached the window"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    // The compositor consumes this scroll while the pointer is on the panel.
    // Its former authority must still be revoked before region routing.
    hover_panel(&bus, true);
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    owner.pump();
    let axes = owner.state.pointer_axes;
    physical_input(
        &bus,
        &process,
        b'C',
        &mut [&mut prior, &mut top, &mut owner],
    );
    owner.pump();
    assert_eq!(
        owner.state.pointer_axes, axes,
        "region selection did not consume scroll"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);

    // A role recreated on the same wl_surface receives neither old authority
    // nor the previous incarnation's displaced-window return.
    hover_panel(&bus, true);
    surface.attach(None, 0, 0);
    surface.commit();
    role.destroy();
    owner.pump();
    (_, role) = owner.layer_on(
        Some(surface.clone()),
        "viu-panel-bottom",
        Layer::Top,
        0xff213243,
    );
    role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    surface.commit();
    owner.pump();
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    surface.attach(None, 0, 0);
    surface.commit();
    role.destroy();
    owner.pump();
    (_, role) = owner.layer_on(
        Some(surface.clone()),
        "viu-panel-bottom",
        Layer::Top,
        0xff213243,
    );
    role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    surface.commit();
    owner.pump();
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
    let top_row = bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner]);
    bus.call(
        "comp.window.focus",
        place_args(&top_row, json!({"raise":false})),
    );
    hover_panel(&bus, true);
    let recreated_enters = owner.state.keyboard_enters;
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"click"}),
    );
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert!(
        owner.state.keyboard_enters > recreated_enters,
        "click missed recreated layer"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "new layer inherited an old saved return"
    );
    // xdg activation currently records correlation only. It changes neither
    // keyboard focus nor recency, and cannot rearm consumed panel authority.
    let focus_path = json!({"path":"input.seats.human.keyboard_focus"});
    let before_activation = bus.call("comp.props.get", focus_path.clone());
    prior.self_activate_without_serial();
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert_eq!(
        bus.call("comp.props.get", focus_path.clone()),
        before_activation,
        "xdg activation moved focus"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    prior.self_activate_without_serial();
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    bus.call_rc("comp.panel.focus", args(json!({"acquire":true})), 10);
    let mut unknown = args(json!({"acquire":true}));
    unknown["edge"] = json!("right");
    reporter.call(&bus, "comp.panel.focus", unknown, 10);
    let lock = owner.lock_session();
    let focus_path = json!({"path":"input.seats.human.keyboard_focus"});
    let locked_focus = bus.call("comp.props.get", focus_path.clone());
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    assert_eq!(
        bus.call("comp.props.get", focus_path),
        locked_focus,
        "locked request moved focus"
    );
    lock.unlock_and_destroy();
    owner.pump();
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    // A click into a persistent OnDemand layer also needs an exact return.
    let before = owner.state.keyboard_enters;
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":20,"y":700}),
    );
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"click"}),
    );
    pump_patterns(&mut [&mut owner, &mut prior, &mut top]);
    assert!(
        owner.state.keyboard_enters > before,
        "click did not focus layer"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true
    );
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    let top_row = bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner]);
    bus.call(
        "comp.window.focus",
        place_args(&top_row, json!({"raise":false})),
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","window":{"id":top_row["id"],"generation":top_row["generation"]},"button":"left","action":"click","raise":false}),
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    assert_eq!(
        bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "stale panel request stole keyboard"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true
    );
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    bus.call(
        "comp.workspaces.set_count",
        json!({"count":2,"persist":false}),
    );
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    // Change visibility before focus settlement: release must check its saved target.
    control.send(b"W").unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let row = bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner]);
        if row["workspace"] == 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "hidden workspace was not applied: {row}"
        );
        pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
        thread::sleep(Duration::from_millis(20));
    }
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    let hidden_enters = prior.state.keyboard_enters;
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert_eq!(
        prior.state.keyboard_enters, hidden_enters,
        "keyboard entered hidden return target"
    );
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        false,
        "restored hidden target"
    );
    bus.call(
        "comp.window.send_to_workspace",
        place_args(&prior_row, json!({"index":1,"follow":false})),
    );
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    // The original pinned transition remains a one-shot grant.
    let before = owner.state.keyboard_enters;
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"pinned"})), 0);
    pump_patterns(&mut [&mut owner, &mut prior, &mut top]);
    assert!(
        owner.state.keyboard_enters > before,
        "pin transition lost keyboard grant"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true
    );
    // A reporter cannot use another client's namespace as its layer.
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":20,"y":200}),
    );
    let (other_surface, other_role) = top.layer("viu-panel-left", Layer::Top, 0xff213243);
    other_role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    other_surface.commit();
    top.pump();
    let other = |extra: Value| {
        let mut a = args(extra);
        a["edge"] = json!("left");
        a["surface"] = json!("viu-panel-left");
        a
    };
    second.call(&bus, "comp.panel.mode", other(json!({"mode":"docked"})), 0);
    // Mapping under a stationary cursor supplies no user-input authority.
    second.call(&bus, "comp.panel.focus", other(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    hover_panel(&bus, false);
    second.call(&bus, "comp.panel.focus", other(json!({"acquire":true})), 0);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    second.call(&bus, "comp.panel.focus", other(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true
    );
    // Keep both layers alive for the concurrent destruction case below.
    let (_foreign_surface, _foreign_role) = top.layer("foreign-panel", Layer::Top, 0xff213243);
    let mut foreign = args(json!({"acquire":true}));
    foreign["surface"] = json!("foreign-panel");
    reporter.call(&bus, "comp.panel.focus", foreign, 10);
    _foreign_role.destroy();
    _foreign_surface.destroy();
    top.pump();
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    hover_panel(&bus, false);
    second.call(&bus, "comp.panel.focus", other(json!({"acquire":true})), 0);
    role.destroy();
    surface.destroy();
    other_role.destroy();
    other_surface.destroy();
    top.pump();
    owner.pump();
    let until = Instant::now() + Duration::from_secs(5);
    while bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"] != true
    {
        assert!(
            Instant::now() < until,
            "destroyed layer did not restore prior focus"
        );
        pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    }
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    let (_replacement, _replacement_role) = top.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true
    );
    println!("PANEL_FOCUS_NATIVE_CHILD_RC=0");
}
