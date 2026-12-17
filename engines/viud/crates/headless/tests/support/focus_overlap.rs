// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

fn device_move(f: &Fixture, x: i32, y: i32) -> Value {
    let seats = || {
        f.bus
            .call(COMP, "comp.props.get", json!({"path":"input.seats"}))
    };
    let old = seats()["human"]["pointer"].clone();
    let dx = x - old["x"].as_f64().unwrap().round() as i32;
    let dy = y - old["y"].as_f64().unwrap().round() as i32;
    let mut command = [b'M'; 9];
    command[1..5].copy_from_slice(&dx.to_le_bytes());
    command[5..9].copy_from_slice(&dy.to_le_bytes());
    let control = f.process.control.as_ref().unwrap();
    control.send(&command).unwrap();
    let mut ack = [0];
    control.recv(&mut ack).unwrap();
    assert_eq!(ack, *b"M");
    let human = seats()["human"].clone();
    assert_eq!(
        human["pointer"]["x"].as_f64().unwrap().round(),
        f64::from(x)
    );
    assert_eq!(
        human["pointer"]["y"].as_f64().unwrap().round(),
        f64::from(y)
    );
    human
}

pub(super) fn run() {
    // Keep the same logical output geometry across the two scales.
    run_on_output("1280x720", 1.0);
    run_on_output("3200x1800", 2.5);
}

fn app_prefix(f: &Fixture) -> std::path::PathBuf {
    let prefix = f.process.root.join("prefix");
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    for name in ["mix", "mixd"] {
        std::os::unix::fs::symlink(
            bus::test_binaries::binary(name, env!("CARGO_MANIFEST_DIR")),
            prefix.join("bin").join(name),
        )
        .unwrap();
    }
    prefix
}

fn spawn_app(f: &Fixture, prefix: &std::path::Path, app: &str) -> TitlebarApp {
    let root = &f.process.root;
    TitlebarApp(
            std::process::Command::new(bus::test_binaries::binary(
                "viu",
                env!("CARGO_MANIFEST_DIR"),
            ))
            .arg("run")
            .arg(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../../../apps")
                    .join(app),
            )
            .env("WAYLAND_DISPLAY", "wayland-headless-test")
            .env("XDG_RUNTIME_DIR", root)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("HOME", root)
            .env("MIX_PREFIX", prefix)
            .env_remove("MIX_DECORATIONS")
            .env("MIX_COMP_SERVICE", COMP)
            .env("MIX_SETTINGS_INSTANCE", "headless-test")
            .env("MIX_NODED_URL", &f.bus.url)
            .env("MIX_BUS_SOCKET", f.bus.root().join("run/noded/bus.sock"))
            .env("MIX_RUN", f.bus.root().join("run"))
            .env("MIX_ETC", f.bus.root().join("etc"))
            .env("MIX_VAR", f.bus.root().join("var"))
            .env("MIX_NODE_CONFIG", f.bus.root().join("etc/node.conf.mix"))
            .env_remove("MIX_SESSION_FD")
            .env_remove("MIX_VIU_SERVICE")
            .spawn()
            .unwrap(),
    )
}

pub(super) fn launch_stack() {
    let f = Fixture::with_policy("focus-launch-stack", None, "3840x2160", 2.5);
    let prefix = app_prefix(&f);
    let launch = |app, app_id| {
        let child = spawn_app(&f, &prefix, app);
        f.bus.call(
            COMP,
            "comp.window.wait",
            json!({"match":{"app_id":app_id},"until":"mapped","timeout_ms":10000}),
        );
        (child, f.app_row(app_id).unwrap())
    };
    let (_term, term) = launch("term", "mixviu.term");
    let (_calc, calc) = launch("calc", "mixviu.calc");
    let (_prefs, prefs) = launch("prefs", "dev.mix.prefs");
    let mapped = f.stack_orders();
    let mut args = target(&calc);
    args["raise"] = json!(true);
    let focused = f.bus.call(COMP, "comp.window.focus", args);
    let focus_order = f.stack_orders();
    let raised = f.bus.call(COMP, "comp.window.raise", target(&term));
    let raise_order = f.stack_orders();
    let assert_top = |orders: [Value; 2], id: &Value, command| {
        for order in orders {
            assert_eq!(&order[0], id, "{command}: {order}");
        }
    };
    assert_top(mapped, &prefs["id"], "Preferences map");
    assert_eq!(focused["focused"], true, "{focused}");
    assert_top(focus_order, &calc["id"], "focus and raise Calculator");
    assert_eq!(raised["raised"], true, "{raised}");
    assert_top(raise_order, &term["id"], "raise Term");
}

fn run_on_output(size: &str, scale: f64) {
    eprintln!("FOCUS_OVERLAP_SCALE={scale}");
    let mut f = Fixture::with_policy("focus-overlap", None, size, scale);
    let prefix = app_prefix(&f);
    let mut term = spawn_app(&f, &prefix, "term");
    let mut dopus = spawn_app(&f, &prefix, "dopus");
    let snapshot = |f: &Fixture| f.bus.request_raw("term", "term.snapshot", json!({}));
    let deadline = Instant::now() + Duration::from_secs(25);
    let (term_row, dopus_row) = loop {
        let rows = f.rows();
        let mut windows = rows.as_array().unwrap().iter();
        let term_row = windows.clone().find(|r| r["app_id"] == "mixviu.term");
        let dopus_row = windows.find(|r| r["app_id"] == "dev.mix.dopus");
        if let (Some(term_row), Some(dopus_row)) = (term_row, dopus_row)
            && snapshot(&f)["rc"] == 0
        {
            break (term_row.clone(), dopus_row.clone());
        }
        assert_eq!(term.0.try_wait().unwrap(), None, "Term exited");
        assert_eq!(dopus.0.try_wait().unwrap(), None, "Dopus exited");
        assert!(
            Instant::now() < deadline,
            "bundles did not become ready: {rows}"
        );
        f.pump_for(20);
    };
    let place_on_top = |row: &Value, x, y| {
        let mut args = target(row);
        args["x"] = json!(x);
        args["y"] = json!(y);
        f.bus.call(COMP, "comp.window.place", args);
        let mut args = target(row);
        args["raise"] = json!(true);
        f.bus.call(COMP, "comp.window.focus", args);
    };
    place_on_top(&term_row, 50, 65);
    place_on_top(&dopus_row, 320, 120);
    f.pump_for(100);
    let order = stack(&f);
    assert_eq!(order[0], dopus_row["id"]);
    assert_eq!(order[1], term_row["id"]);
    let geometry = f.bus.call(COMP, "viud.truth", json!({}));
    let windows = geometry["windows"].as_array().unwrap();
    let contains = |id: &Value, x, y| {
        let row = windows.iter().find(|row| row["id"] == *id).unwrap();
        let number = |key| row[key].as_f64().unwrap();
        let left = number("x");
        let top = number("y");
        (left..left + number("width")).contains(&x) && (top..top + number("height")).contains(&y)
    };
    assert!(contains(&term_row["id"], 400.0, 240.0));
    assert!(contains(&dopus_row["id"], 400.0, 240.0));
    assert!(contains(&term_row["id"], 110.0, 240.0));
    assert!(!contains(&dopus_row["id"], 110.0, 240.0));
    let ahead = device_move(&f, 400, 240);
    assert_eq!(ahead["pointer_focus"]["id"], dopus_row["id"], "{ahead}");
    assert_eq!(ahead["keyboard_focus"]["id"], dopus_row["id"], "{ahead}");
    assert_term_hover(&mut f, &term_row, &dopus_row, ["q", "z", "v"], "plain");

    // Put Term ahead first, then raise Dopus with the real CSD click from the report.
    let raise_term = |f: &Fixture| {
        let mut args = target(&term_row);
        args["raise"] = json!(true);
        f.bus.call(COMP, "comp.window.focus", args);
        assert_eq!(stack(f)[0], term_row["id"]);
    };
    let form = f.bus.call("dopus", "dopus.ui.titlebar.form", json!({}));
    let band = form["bands"][""].as_f64().unwrap();
    assert!(band > 0.0, "Dopus must draw CSD: {form}");
    let dopus_top = windows
        .iter()
        .find(|row| row["id"] == dopus_row["id"])
        .unwrap()["y"]
        .as_f64()
        .unwrap();
    let title_y = (dopus_top + band / 2.0).round() as i32;
    assert!(contains(&dopus_row["id"], 1100.0, f64::from(title_y)));
    assert!(!contains(&term_row["id"], 1100.0, f64::from(title_y)));
    raise_term(&f);
    let at_title = device_move(&f, 1100, title_y);
    assert_eq!(
        at_title["pointer_focus"]["id"], dopus_row["id"],
        "{at_title}"
    );
    f.click("human");
    assert_term_hover(&mut f, &term_row, &dopus_row, ["j", "q", "x"], "CSD press");

    // SSD uses the compositor's decoration press and move-grab path.
    Fixture::set(&f.bus, json!({"window.decorations":"ssd"}));
    let deadline = Instant::now() + Duration::from_secs(10);
    let bar = loop {
        let truth = f.bus.call(COMP, "viud.truth", json!({}));
        let bar = &truth["chrome"]["windows"][dopus_row["id"].to_string()]["titlebar"];
        if bar.is_array() {
            break bar.clone();
        }
        assert!(Instant::now() < deadline, "Dopus did not switch to SSD");
        f.pump_for(20);
    };
    raise_term(&f);
    let title_y = (bar[1].as_f64().unwrap() + bar[3].as_f64().unwrap() / 2.0).round() as i32;
    device_move(&f, 1100, title_y);
    f.click("human");
    assert_term_hover(&mut f, &term_row, &dopus_row, ["v", "q", "j"], "SSD press");
}

fn stack(f: &Fixture) -> Value {
    f.bus.call(COMP, "comp.props.get", json!({"path":"stack"}))
}

fn assert_term_hover(f: &mut Fixture, term: &Value, dopus: &Value, keys: [&str; 3], case: &str) {
    let order = stack(f);
    assert_eq!(order[0], dopus["id"], "{case}: {order}");
    assert_eq!(order[1], term["id"], "{case}: {order}");
    let crossing = device_move(f, 110, 240);
    assert_eq!(
        crossing["pointer_focus"]["id"], term["id"],
        "{case}: {crossing}"
    );
    f.pump_for(400);
    let seats = f
        .bus
        .call(COMP, "comp.props.get", json!({"path":"input.seats"}));
    assert_eq!(seats["human"]["pointer"], crossing["pointer"], "{case}");
    assert_eq!(
        seats["human"]["keyboard_focus"]["id"], term["id"],
        "{case}: {seats}"
    );
    assert_eq!(stack(f), order, "{case}: hover raised the back window");

    let snapshot = |f: &Fixture| f.bus.request_raw("term", "term.snapshot", json!({}));
    let marker = keys.concat();
    assert!(!snapshot(f)["body"].as_str().unwrap().contains(&marker));
    for key in keys {
        f.bus.call(
            COMP,
            "comp.input.key",
            json!({"seat":"human","key":key,"action":"tap"}),
        );
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let reply = snapshot(f);
        if reply["body"].as_str().is_some_and(|s| s.contains(&marker)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{case}: Term did not receive the keys: {reply}"
        );
        f.pump_for(20);
    }
    assert_eq!(stack(f), order, "{case}: typing raised the back window");
}
