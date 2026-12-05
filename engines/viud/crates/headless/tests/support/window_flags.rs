// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

fn set(bus: &Bus, row: &Value, flag: &str, value: Value) {
    bus.call("comp.props.set", json!({"path":format!("windows.s{}.{}", row["id"], flag), "generation":row["generation"], "value":value}));
}

#[test]
fn pre_map_flags_preserve_keyboard_and_keep_above_across_workspaces() {
    if !process::record_available() {
        return;
    }
    let bus = Bus::start("window-flags");
    let mut process = process::spawn_transitions("window-flags", &bus.url);
    let mut panel = Pattern::named(connect(&mut process), "flags-panel", false);
    panel.wait_callback(0);
    let _layer = panel.layer(
        "viu-panel-bottom",
        wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer::Top,
        0xff213243,
    );
    let mut first = Pattern::sized(connect(&mut process), "flags-first", (1000, 600), false);
    first.wait_callback(0);
    bus.ready();
    let control = process.control.as_ref().unwrap();
    control.send(b"A").unwrap();
    let mut ack = [0];
    control.recv(&mut ack).unwrap();
    assert_eq!(ack, *b"A");
    let first_row = bus.window_for("flags-first", &mut [&mut first]);
    bus.call("comp.window.focus", target(&first_row));
    bus.call("comp.window.expect", json!({"app_id":"flags-above", "band":"above", "all_workspaces":true, "skip_tasks":true, "restore":false, "no_focus_on_map":true, "placement":"maximized"}));
    let mut above = Pattern::sized(connect(&mut process), "flags-above", (1000, 600), false);
    above.wait_callback(0);
    let row = bus.window_for("flags-above", &mut [&mut first, &mut above]);
    for (flag, expected) in [
        ("band", json!("above")),
        ("all_workspaces", json!(true)),
        ("skip_tasks", json!(true)),
        ("restore", json!(false)),
        ("no_focus_on_map", json!(true)),
        ("attention", json!(true)),
        ("maximized", json!(true)),
    ] {
        assert_eq!(row[flag], expected, "{flag}");
    }
    assert_eq!(
        bus.window_for("flags-first", &mut [&mut first])["focused"],
        true
    );
    let before = first.state.key_codes.len();
    let other = above.state.key_codes.len();
    bus.call("comp.input.key", json!({"seat":"human", "key":"a"}));
    pump_patterns(&mut [&mut first, &mut above]);
    assert!(first.state.key_codes.len() > before);
    assert_eq!(above.state.key_codes.len(), other);
    // Props can arm an existing toplevel before its first buffer too.
    let mut pending = TestClient::new(connect(&mut process));
    roundtrip(&mut pending);
    pending.bind_globals();
    roundtrip(&mut pending);
    let surface = pending.create_surface();
    let (_, top) = pending.toplevel(&surface);
    top.set_app_id("flags-props".into());
    pending.commit(&surface);
    roundtrip(&mut pending);
    let records = bus.call("comp.props.get", json!({"path":"surfaces"}));
    let pending_row = records
        .as_object()
        .unwrap()
        .values()
        .find(|r| r["app_id"] == "flags-props")
        .unwrap();
    for (flag, value) in [
        ("band", json!("above")),
        ("all_workspaces", json!(true)),
        ("skip_tasks", json!(true)),
        ("restore", json!(false)),
        ("no_focus_on_map", json!(true)),
    ] {
        set(&bus, pending_row, flag, value);
    }
    pending.attach(&surface, 200, 100);
    roundtrip(&mut pending);
    let prop_row = bus.window_for("flags-props", &mut [&mut first]);
    assert_eq!(prop_row["no_focus_on_map"], true);
    assert_eq!(prop_row["focused"], false);
    let refusal = bus.call_rc(
        "comp.props.set",
        json!({"path":format!("windows.s{}.no_focus_on_map", prop_row["id"]), "value":false}),
        10,
    );
    assert_eq!(refusal["error"], "already_mapped");
    let rows = bus.call("comp.windows.list", json!({}));
    for candidate in rows["windows"].as_array().unwrap() {
        if candidate["id"] != first_row["id"] {
            set(&bus, candidate, "skip_tasks", json!(true));
        }
    }
    bus.call(
        "comp.input.key",
        json!({"seat":"human", "key":"Tab", "modifiers":["alt"]}),
    );
    assert_eq!(
        bus.window_for("flags-first", &mut [&mut first])["focused"],
        true
    );
    // Every writable post-map flag is reported by the same list path.
    for (flag, value) in [
        ("band", json!("above")),
        ("all_workspaces", json!(true)),
        ("skip_tasks", json!(false)),
        ("restore", json!(true)),
    ] {
        set(&bus, &first_row, flag, value.clone());
        assert_eq!(
            bus.window_for("flags-first", &mut [&mut first])[flag],
            value
        );
    }
    set(&bus, &first_row, "band", json!("normal"));
    bus.call("comp.window.focus", target(&first_row));
    above.solid_buffer(COLOURS[2]);
    let before = above.state.callbacks;
    above.commit(true);
    above.wait_callback(before);
    let (width, _, pixels) = ppm(&bus, &process, "above-focused-normal", None);
    assert_eq!(&pixels[(width * 200 + 300) * 3..][..3], &rgb(COLOURS[2]));
    assert_eq!(&pixels[(width * 700 + 20) * 3..][..3], &[0x21, 0x32, 0x43]);
    assert_eq!(
        bus.window_for("flags-above", &mut [&mut above])["band"],
        "above"
    );
    bus.call("comp.workspace.switch", json!({"index":2}));
    let row = bus.window_for("flags-above", &mut [&mut above]);
    assert_eq!(row["visible"], true);
    assert_eq!(row["maximized"], true);
    let before = above.state.pointer_buttons;
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":300,"y":200}),
    );
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"click"}),
    );
    pump_patterns(&mut [&mut first, &mut above]);
    assert_eq!(above.state.pointer_buttons, before + 2);
    bus.call("comp.window.focus", target(&row));
    assert_eq!(
        bus.window_for("flags-above", &mut [&mut above])["focused"],
        true
    );
    bus.call(
        "comp.window.send_to_workspace",
        place_args(&row, json!({"index":2})),
    );
    assert_eq!(
        bus.window_for("flags-above", &mut [&mut above])["all_workspaces"],
        false
    );
}
