// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use super::*;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;

fn panel_pixel(bus: &Bus, process: &process::Process, label: &str, panel: bool) {
    let (w, _, pixels) = ppm(bus, process, label, None);
    assert_eq!(
        &pixels[(w * 700 + 20) * 3..][..3],
        if panel {
            &[0x21, 0x32, 0x43]
        } else {
            &[0x30, 0x40, 0xd0]
        },
        "panel pixels: {label}"
    );
}

fn move_to(bus: &Bus, x: i32, y: i32) {
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"agent","output":"headless-0","x":x,"y":y}),
    );
}

fn click(bus: &Bus, receiver: &mut Pattern, other: &mut Pattern) {
    let before = receiver.state.pointer_buttons;
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"agent","button":"left","action":"click"}),
    );
    pump_patterns(&mut [receiver, other]);
    assert_eq!(receiver.state.pointer_buttons, before + 2);
}

/// The compositor fixture reads this file on any loop turn and parses it at
/// once, so it must appear whole: write beside it, then rename into place.
fn put_request(path: &std::path::Path, request: &Value) {
    let staged = path.with_extension("staged");
    fs::write(&staged, serde_json::to_vec(request).unwrap()).unwrap();
    fs::rename(&staged, path).unwrap();
}

pub(super) fn authority_fixture(
    process: &process::Process,
    app: &mut Pattern,
    request: Value,
) -> Value {
    let path = process
        .root
        .join(format!("fullscreen-gap-{}", process.child.id()));
    let ack = path.with_extension("ack");
    let _ = fs::remove_file(&ack);
    put_request(&path, &request);
    app.commit(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ack.exists() {
        app.pump();
        assert!(Instant::now() < deadline, "authority fixture timeout");
        thread::sleep(Duration::from_millis(5));
    }
    serde_json::from_slice(&fs::read(ack).unwrap()).unwrap()
}

#[test]
fn fullscreen_requests_preserve_foreign_denial_until_click_or_operator() {
    if !inactive_fixture_available() {
        return;
    }
    for mode in ["xdg", "deferred", "effect"] {
        let bus = Bus::start(&format!("fullscreen-authority-{mode}"));
        let mut process =
            process::spawn_transitions(&format!("fullscreen-authority-{mode}"), &bus.url);
        let mut app = Pattern::named(connect(&mut process), "authority-app", false);
        app.wait_callback(0);
        app.allow_resize(); // The Bus deliberately refuses fixed-size clients.
        let mut panel = Pattern::named(connect(&mut process), "authority-panel", false);
        panel.wait_callback(0);
        let _layer = panel.layer("viu-panel-bottom", Layer::Top, 0xff213243);
        bus.ready();
        let row = bus.window_for("authority-app", &mut [&mut app, &mut panel]);
        let control = process.control.as_ref().unwrap();
        control.send(b"A").unwrap();
        let mut ack = [0];
        control.recv(&mut ack).unwrap();
        assert_eq!(ack, *b"A");
        assert_eq!(
            authority_fixture(&process, &mut app, json!({"id":row["id"],"activate":true}))["target_focused"],
            true
        );
        match mode {
            "xdg" => app.fullscreen(true),
            "deferred" => {
                authority_fixture(
                    &process,
                    &mut app,
                    json!({"id":row["id"],"client_fullscreen":true}),
                );
            }
            _ => {
                let result =
                    authority_fixture(&process, &mut app, json!({"id":row["id"],"effects":true}));
                assert_eq!(
                    result["cover_allowed"], false,
                    "foreign-then-effect-denied: fullscreen must preserve cover denial"
                );
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.state.size != (1280, 720) {
            app.pump();
            assert!(Instant::now() < deadline, "fullscreen configure");
            thread::sleep(Duration::from_millis(5));
        }
        app.solid_buffer(COLOURS[2]);
        let cb = app.state.callbacks;
        app.commit(true);
        app.wait_callback(cb);
        let applied = bus.window_for("authority-app", &mut [&mut app, &mut panel]);
        assert_eq!(applied["fullscreen"], true);
        assert_eq!(applied["fullscreen_pending"], false);
        panel_pixel(&bus, &process, &format!("foreign-then-{mode}-denied"), true);
        bus.call(
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":20,"y":700}),
        );
        let before = panel.state.pointer_buttons;
        bus.call(
            "comp.input.pointer.button",
            json!({"seat":"human","button":"left","action":"click"}),
        );
        pump_patterns(&mut [&mut panel, &mut app]);
        assert_eq!(
            panel.state.pointer_buttons,
            before + 2,
            "denied cover leaves panel hit-testable"
        );
        // Real primary-seat user input is the authority, including unchanged focus.
        bus.call(
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":400,"y":400}),
        );
        bus.call(
            "comp.input.pointer.button",
            json!({"seat":"human","button":"left","action":"click"}),
        );
        panel_pixel(&bus, &process, &format!("user-click-{mode}-covers"), false);
        assert_eq!(
            authority_fixture(&process, &mut app, json!({"id":row["id"],"activate":true}))["target_focused"],
            true
        );
        panel_pixel(
            &bus,
            &process,
            &format!("foreign-again-{mode}-denied"),
            true,
        );
        bus.call("comp.window.fullscreen", place_args(&row, json!({})));
        panel_pixel(&bus, &process, &format!("operator-{mode}-covers"), false);
    }
}

#[test]
fn initial_map_self_fullscreen_retains_placement_authority() {
    if !process::record_available() {
        return;
    }
    let bus = Bus::start("fullscreen-initial-authority");
    let mut process = process::spawn(1, None, "fullscreen-initial-authority", Some(&bus.url));
    let mut panel = Pattern::named(connect(&mut process), "initial-panel", false);
    panel.wait_callback(0);
    let _layer = panel.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    bus.ready();
    let mut app = Pattern::named(connect(&mut process), "initial-app", true);
    app.wait_callback(0);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let row = bus.window_for("initial-app", &mut [&mut app, &mut panel]);
        if row["fullscreen"] == true {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "initial fullscreen did not settle: {row}"
        );
    }
    app.solid_buffer(COLOURS[2]);
    let cb = app.state.callbacks;
    app.commit(true);
    app.wait_callback(cb);
    panel_pixel(&bus, &process, "initial-map-self-fullscreen-covered", false);
    app.fullscreen(false);
    panel_pixel(&bus, &process, "initial-map-unset-control", true);
}

#[test]
fn fullscreen_effect_batch_cannot_focus_or_raise_under_lock() {
    if !process::record_available() {
        return;
    }
    let bus = Bus::start("fullscreen-effect-lock");
    let mut process = process::spawn(1, None, "fullscreen-effect-lock", Some(&bus.url));
    let mut app = Pattern::named(connect(&mut process), "effect-target", false);
    app.wait_callback(0);
    let mut other = Pattern::named(connect(&mut process), "effect-other", false);
    other.wait_callback(0);
    bus.ready();
    let row = bus.window_for("effect-target", &mut [&mut app, &mut other]);
    let _lock = other.lock_session();
    let reply = authority_fixture(
        &process,
        &mut app,
        json!({"id":row["id"],"effects":true,"focus_raise":true}),
    );
    assert_eq!(
        reply["target_focused"], false,
        "locked effect focus refused"
    );
    assert_eq!(
        reply["stack_unchanged"], true,
        "locked effect raise refused"
    );
}

#[test]
fn unfocused_fullscreen_and_self_activation_never_cover_and_focus_loss_is_immediate() {
    if !process::record_available() {
        return;
    }
    let bus = Bus::start("fullscreen-real-focus");
    let mut process = process::spawn(1, None, "fullscreen-real-focus", Some(&bus.url));
    let mut app = Pattern::named(connect(&mut process), "fullscreen-app", false);
    app.wait_callback(0);
    let mut furniture = Pattern::named(connect(&mut process), "furniture", false);
    furniture.wait_callback(0);
    let _panel = furniture.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    bus.ready();
    let ar = bus.window_for("fullscreen-app", &mut [&mut app, &mut furniture]);
    let fr = bus.window_for("furniture", &mut [&mut app, &mut furniture]);
    app.fullscreen(true);
    pump_patterns(&mut [&mut app, &mut furniture]);
    // Pattern must honour the fullscreen configure, as a real app would.
    let configured = Instant::now() + Duration::from_secs(5);
    while app.state.size != (1280, 720) {
        app.pump();
        assert!(
            Instant::now() < configured,
            "fullscreen configure not received"
        );
        thread::sleep(Duration::from_millis(5));
    }
    app.solid_buffer(COLOURS[2]);
    let callback = app.state.callbacks;
    app.commit(true);
    app.wait_callback(callback);
    assert_eq!(
        bus.window_for("fullscreen-app", &mut [&mut app, &mut furniture])["fullscreen"],
        true
    );
    move_to(&bus, 20, 700);
    panel_pixel(&bus, &process, "unfocused-request", true);
    click(&bus, &mut furniture, &mut app);
    app.self_activate_without_serial();
    panel_pixel(&bus, &process, "no-serial-activation", true);
    click(&bus, &mut furniture, &mut app);
    // Positive control: trusted operator focus immediately enables cover.
    bus.call("comp.window.focus", place_args(&ar, json!({})));
    panel_pixel(&bus, &process, "operator-focus", false);
    click(&bus, &mut app, &mut furniture);
    bus.call("comp.window.focus", place_args(&fr, json!({})));
    // No pump or sleep between focus loss and capture: same-frame visibility.
    panel_pixel(&bus, &process, "focus-lost", true);
    click(&bus, &mut furniture, &mut app);
    assert_eq!(
        bus.window_for("fullscreen-app", &mut [&mut app, &mut furniture])["fullscreen"],
        true
    );
    // The still-fullscreen app stays in workspace 1 while another world is shown.
    bus.call(
        "comp.window.send_to_workspace",
        place_args(&fr, json!({"index":2})),
    );
    bus.call("comp.workspace.switch", json!({"index":2}));
    panel_pixel(&bus, &process, "other-world-visible", true);
    click(&bus, &mut furniture, &mut app);
    bus.call("comp.workspace.switch", json!({"index":1}));
    bus.call("comp.window.focus", place_args(&ar, json!({})));
    panel_pixel(&bus, &process, "return-to-fullscreen-world", false);
}

#[test]
fn edge_dwell_reveals_panel_and_popup_holds_it_until_pointer_leaves() {
    if !process::record_available() {
        return;
    }
    let bus = Bus::start("fullscreen-edge");
    let mut process = process::spawn(1, None, "fullscreen-edge", Some(&bus.url));
    let mut app = Pattern::named(connect(&mut process), "edge-app", true);
    app.wait_callback(0);
    let mut furniture = Pattern::named(connect(&mut process), "edge-furniture", false);
    furniture.wait_callback(0);
    let (_panel, panel_role) = furniture.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    bus.ready();
    let ar = bus.window_for("edge-app", &mut [&mut app, &mut furniture]);
    bus.call("comp.window.focus", place_args(&ar, json!({})));
    // A rail hover off the edge does not reveal it (negative control).
    move_to(&bus, 20, 700);
    thread::sleep(Duration::from_millis(350));
    panel_pixel(&bus, &process, "rail-still-covered", false);
    move_to(&bus, 20, 719);
    thread::sleep(Duration::from_millis(100));
    panel_pixel(&bus, &process, "short-dwell", false);
    thread::sleep(Duration::from_millis(250));
    panel_pixel(&bus, &process, "edge-revealed", true);
    move_to(&bus, 20, 700);
    click(&bus, &mut furniture, &mut app);
    let (popup_surface, popup_role) = furniture.layer_popup(&panel_role);
    pump_patterns(&mut [&mut furniture, &mut app]);
    // The popup is above the panel's top edge, in the app's covered region.
    move_to(&bus, 40, 650);
    click(&bus, &mut furniture, &mut app);
    let (w, _, pixels) = ppm(&bus, &process, "panel-popup-held", None);
    assert_eq!(&pixels[(w * 650 + 40) * 3..][..3], &[0xff, 0, 0xff]);
    popup_role.destroy();
    popup_surface.destroy();
    move_to(&bus, 400, 400);
    pump_patterns(&mut [&mut furniture, &mut app]);
    panel_pixel(&bus, &process, "popup-ended-recovered", false);
    move_to(&bus, 20, 719);
    thread::sleep(Duration::from_millis(350));
    move_to(&bus, 20, 700);
    panel_pixel(&bus, &process, "reveal-before-exit", true);
    app.fullscreen(false);
    panel_pixel(&bus, &process, "exit-clears-reveal", true);
    app.fullscreen(true);
    panel_pixel(&bus, &process, "next-fullscreen-covers", false);
}

#[test]
fn confined_pointer_still_reveals_and_clicks_fullscreen_panel() {
    confined_reveal(false);
}

#[test]
fn absolute_motion_discards_confined_reveal_intent() {
    confined_reveal(true);
}

fn confined_reveal(reset_absolute: bool) {
    if !inactive_fixture_available() {
        return;
    }
    let label = if reset_absolute {
        "fullscreen-absolute"
    } else {
        "fullscreen-confine"
    };
    let bus = Bus::start(label);
    let mut process = process::spawn_transitions(label, &bus.url);
    let mut app = Pattern::new(connect(&mut process));
    app.wait_callback(0);
    let mut furniture = Pattern::named(connect(&mut process), "confine-panel", false);
    furniture.wait_callback(0);
    let _panel = furniture.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    bus.ready();
    let row = bus.window(&mut app);
    let control = process.control.as_ref().unwrap();
    control.send(b"A").unwrap();
    let mut ack = [0];
    control.recv(&mut ack).unwrap();
    assert_eq!(ack, *b"A");
    bus.call("comp.window.focus", place_args(&row, json!({})));
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":400,"y":400}),
    );
    pump_patterns(&mut [&mut app, &mut furniture]);
    let confined = app.confine();
    // spawn_transitions fixes the output at 1280x720; confine ends at y680.
    assert!(
        app.state.confined,
        "client really confined the human pointer"
    );
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","dx":0,"dy":290}),
    );
    pump_patterns(&mut [&mut app, &mut furniture]);
    assert!(
        app.state.confined,
        "motion short of the edge stays confined"
    );
    panel_pixel(&bus, &process, "confine-short-of-edge", false);
    let pointer = bus.call(
        "comp.props.get",
        json!({"path":"input.seats.human.pointer"}),
    );
    assert_eq!(
        pointer["y"], 400,
        "the region really stopped the first move"
    );
    if reset_absolute {
        bus.call(
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":400,"y":400}),
        );
        for _ in 0..5 {
            bus.call(
                "comp.input.pointer.move",
                json!({"seat":"human","dx":0,"dy":10}),
            );
        }
        thread::sleep(Duration::from_millis(350));
        panel_pixel(&bus, &process, "absolute-discards-old-intent", false);
        bus.call(
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":400,"y":400}),
        );
        bus.call(
            "comp.input.pointer.move",
            json!({"seat":"human","dx":0,"dy":290}),
        );
    }
    for _ in 0..5 {
        bus.call(
            "comp.input.pointer.move",
            json!({"seat":"human","dx":0,"dy":10}),
        );
        thread::sleep(Duration::from_millis(5));
    }
    thread::sleep(Duration::from_millis(350));
    panel_pixel(&bus, &process, "confine-small-pushes-revealed", true);
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","dx":0,"dy":500}),
    );
    thread::sleep(Duration::from_millis(350));
    panel_pixel(&bus, &process, "confine-edge-revealed", true);
    let before = furniture.state.pointer_buttons;
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"click"}),
    );
    pump_patterns(&mut [&mut app, &mut furniture]);
    assert_eq!(furniture.state.pointer_buttons, before + 2);
    confined.destroy();
}

#[test]
fn client_minimize_under_lock_preserves_record_and_window() {
    if !process::record_available() {
        return;
    }
    let bus = Bus::start("fullscreen-minimize-lock");
    let mut process = process::spawn(1, None, "fullscreen-minimize-lock", Some(&bus.url));
    let mut app = Pattern::named(connect(&mut process), "minimize-app", true);
    app.wait_callback(0);
    let mut locker = Pattern::named(connect(&mut process), "minimize-locker", false);
    locker.wait_callback(0);
    bus.ready();
    let row = bus.window_for("minimize-app", &mut [&mut app, &mut locker]);
    bus.call("comp.window.focus", place_args(&row, json!({})));
    let lock = locker.lock_session();
    app.minimize();
    pump_patterns(&mut [&mut app, &mut locker]);
    // windows.list intentionally hides all windows while locked. The surface
    // record remains inspectable and must still agree with the engine.
    let surfaces = bus.call("comp.props.get", json!({"path":"surfaces"}));
    assert_eq!(surfaces[format!("s{}", row["id"])]["minimized"], false);
    lock.unlock_and_destroy();
    pump_patterns(&mut [&mut app, &mut locker]);
    assert_eq!(
        bus.window_for("minimize-app", &mut [&mut app, &mut locker])["minimized"],
        false
    );
    let (w, _, pixels) = ppm(&bus, &process, "minimize-unlocked-window", None);
    assert_eq!(&pixels[(w * 400 + 400) * 3..][..3], &[0x30, 0x40, 0xd0]);
    app.minimize();
    let deadline = Instant::now() + Duration::from_secs(5);
    while bus.window_for("minimize-app", &mut [&mut app, &mut locker])["minimized"] != true {
        assert!(Instant::now() < deadline, "unlocked positive control");
    }
}

#[test]
fn foreign_fullscreen_activation_is_refused_under_session_lock() {
    if !process::record_available() {
        return;
    }
    let bus = Bus::start("fullscreen-lock");
    let mut process = process::spawn(1, None, "fullscreen-lock", Some(&bus.url));
    let mut app = Pattern::named(connect(&mut process), "locked-app", true);
    app.wait_callback(0);
    let mut other = Pattern::named(connect(&mut process), "lock-owner", false);
    other.wait_callback(0);
    let _panel = other.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    bus.ready();
    let row = bus.window_for("locked-app", &mut [&mut app, &mut other]);
    for locked in [false, true] {
        let _lock = locked.then(|| other.lock_session());
        let path = process
            .root
            .join(format!("fullscreen-gap-{}", process.child.id()));
        let ack = path.with_extension("ack");
        let _ = fs::remove_file(&ack);
        put_request(&path, &json!({"id":row["id"],"activate":true}));
        app.commit(false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ack.exists() {
            pump_patterns(&mut [&mut app, &mut other]);
            assert!(
                Instant::now() < deadline,
                "X11 activation fixture not observed"
            );
        }
        let reply: Value = serde_json::from_slice(&fs::read(&ack).unwrap()).unwrap();
        assert_eq!(
            reply["target_focused"], !locked,
            "foreign/X11 activation under lock={locked}"
        );
        if !locked {
            move_to(&bus, 20, 700);
            panel_pixel(&bus, &process, "foreign-focus-denied-cover", true);
            bus.call("comp.workspace.switch", json!({"index":2}));
            bus.call("comp.workspace.switch", json!({"index":1}));
            panel_pixel(
                &bus,
                &process,
                "operator-workspace-focus-restores-cover",
                false,
            );
        }
    }
}

#[test]
fn fullscreen_keyboard_grabbing_popup_keeps_panel_covered() {
    if !inactive_fixture_available() {
        return;
    }
    let bus = Bus::start("fullscreen-popup-grab");
    let mut process = process::spawn_transitions("fullscreen-popup-grab", &bus.url);
    let mut app = Pattern::new(connect(&mut process));
    app.wait_callback(0);
    let mut furniture = Pattern::named(connect(&mut process), "popup-furniture", false);
    furniture.wait_callback(0);
    let _panel = furniture.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    bus.ready();
    let row = bus.window(&mut app);
    let control = process.control.as_ref().unwrap();
    control.send(b"A").unwrap();
    let mut ack = [0];
    control.recv(&mut ack).unwrap();
    assert_eq!(ack, *b"A");
    bus.call("comp.window.focus", place_args(&row, json!({})));
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":400,"y":400}),
    );
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"press"}),
    );
    pump_patterns(&mut [&mut app, &mut furniture]);
    let (surface, popup) = app.popup(true);
    let focus = bus.call(
        "comp.props.get",
        json!({"path":"input.seats.human.keyboard_focus"}),
    );
    assert!(!focus.is_null());
    assert_ne!(focus["id"], row["id"], "keyboard grab really focuses popup");
    panel_pixel(&bus, &process, "fullscreen-popup-grab-covered", false);
    bus.call(
        "comp.input.key",
        json!({"seat":"human","key":"Escape","modifiers":["super"]}),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while bus.window(&mut app)["fullscreen"] != false {
        app.pump();
        assert!(
            Instant::now() < deadline,
            "Super+Escape must resolve popup to toplevel"
        );
    }
    panel_pixel(&bus, &process, "fullscreen-popup-grab-exited", true);
    popup.destroy();
    surface.destroy();
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"release"}),
    );
    pump_patterns(&mut [&mut app, &mut furniture]);
    panel_pixel(&bus, &process, "fullscreen-popup-ended-exited", true);
    app.fullscreen(false);
    panel_pixel(&bus, &process, "fullscreen-popup-unset-control", true);
}

#[test]
fn output_gap_defers_then_main_loop_service_applies_and_list_agrees() {
    if !process::record_available() {
        return;
    }
    for mode in ["apply", "unset", "bus-unset"] {
        let unset = mode != "apply";
        let label = if mode == "bus-unset" {
            "fullscreen-gap-bus-unset"
        } else if unset {
            "fullscreen-gap-unset"
        } else {
            "fullscreen-gap-apply"
        };
        let bus = Bus::start(label);
        let mut process = process::spawn_size(label, &bus.url, "1536x864");
        let mut app = Pattern::named(connect(&mut process), label, false);
        app.wait_callback(0);
        bus.ready();
        let row = bus.window_for(label, &mut [&mut app]);
        let path = process
            .root
            .join(format!("fullscreen-gap-{}", process.child.id()));
        put_request(
            &path,
            &json!({"id":row["id"],"unset":mode == "unset","bus_unset":mode == "bus-unset"}),
        );
        app.commit(false); // Wake the real Wayland dispatch / output-outage fixture.
        let ack = path.with_extension("ack");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ack.exists() {
            app.pump();
            assert!(Instant::now() < deadline, "output gap fixture not observed");
            thread::sleep(Duration::from_millis(5));
        }
        let deferred: Value = serde_json::from_slice(&fs::read(ack).unwrap()).unwrap();
        assert_eq!(
            deferred,
            json!({"fullscreen":false,"fullscreen_pending":true,"protocol_fullscreen":false})
        );
        loop {
            let after = bus.window_for(label, &mut [&mut app]);
            if after["fullscreen"] == !unset && after["fullscreen_pending"] == false {
                if unset {
                    assert_eq!(after["width"], row["width"]);
                    assert_eq!(after["height"], row["height"]);
                } else {
                    assert_eq!(after["width"], 1536);
                    assert_eq!(after["height"], 864);
                    assert_eq!(after["window_x"], 0);
                    assert_eq!(after["window_y"], 0);
                }
                break;
            }
            assert!(
                Instant::now() < deadline,
                "pending request never settled: {after}"
            );
        }
    }
}

#[test]
fn inputd_super_escape_exits_focused_fullscreen_without_forwarding_key() {
    exit_fullscreen(false);
}

#[test]
fn keyboard_exit_clears_reveal_constraint_deferral() {
    exit_fullscreen(true);
}

fn exit_fullscreen(edge: bool) {
    use inputd_core::{Edge, Resolver, inputd_schema::SideModifiers};
    if !inactive_fixture_available() {
        return;
    }
    let bus = Bus::start("fullscreen-escape");
    let mut process = process::spawn_transitions("fullscreen-escape", &bus.url);
    let mut app = Pattern::new(connect(&mut process));
    app.wait_callback(0);
    let _furniture = edge.then(|| {
        let mut panel = Pattern::named(connect(&mut process), "exit-panel", false);
        panel.wait_callback(0);
        let layer = panel.layer("viu-panel-bottom", Layer::Top, 0xff213243);
        (panel, layer)
    });
    bus.ready();
    let row = bus.window(&mut app);
    let control = process.control.as_ref().unwrap();
    control.send(b"A").unwrap();
    let mut ack = [0];
    control.recv(&mut ack).unwrap();
    assert_eq!(ack, *b"A");
    bus.call("comp.window.focus", place_args(&row, json!({})));
    let resolver = Resolver::new(inputd_core::default_keymap());
    // This is inputd's physical resolver, not a second viud key matcher.
    assert!(
        !resolver
            .resolve(1, SideModifiers::NONE, Edge::Press)
            .swallow
    );
    let modifiers = SideModifiers {
        left_super: true,
        ..SideModifiers::NONE
    };
    let fire = resolver.resolve(1, modifiers, Edge::Press);
    assert!(fire.swallow);
    assert_eq!(
        fire.command.unwrap().as_str(),
        "comp.window.exit_fullscreen"
    );
    let before = app.state.key_codes.len();
    bus.call("comp.input.key", json!({"seat":"human","key":"Escape"}));
    pump_patterns(&mut [&mut app]);
    assert!(
        app.state.key_codes[before..].contains(&1),
        "bare Escape reaches the client"
    );
    assert_eq!(bus.window(&mut app)["fullscreen"], true);
    let before = app.state.key_codes.len();
    // Inject through the real human keyboard path. That path uses inputd's
    // shared interceptor, then queues the compositor action before forwarding.
    if edge {
        bus.call(
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":400,"y":719}),
        );
        bus.call(
            "comp.input.pointer.move",
            json!({"seat":"human","dx":0,"dy":1}),
        );
        assert_eq!(
            authority_fixture(&process, &mut app, json!({"id":row["id"],"observe":true}))["fullscreen_edge"],
            true
        );
    }
    bus.call(
        "comp.input.key",
        json!({"seat":"human","key":"Escape","modifiers":["super"]}),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while bus.window(&mut app)["fullscreen"] != false {
        app.pump();
        assert!(
            Instant::now() < deadline,
            "native Super+Escape did not exit fullscreen"
        );
    }
    pump_patterns(&mut [&mut app]);
    if edge {
        assert_eq!(
            authority_fixture(&process, &mut app, json!({"id":row["id"],"observe":true}))["fullscreen_edge"],
            false
        );
    }
    assert!(
        !app.state.key_codes[before..].contains(&1),
        "Escape never reaches the fullscreen client"
    );
    let release = resolver.resolve(1, modifiers, Edge::Release);
    assert!(release.swallow);
    assert!(release.command.is_none());
}
