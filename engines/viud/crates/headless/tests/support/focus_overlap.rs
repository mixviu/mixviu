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
    let mut f = Fixture::new("focus-overlap", true, 250, "titlebar");
    let root = &f.process.root;
    let prefix = root.join("prefix");
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    for name in ["mix", "mixd"] {
        std::os::unix::fs::symlink(
            bus::test_binaries::binary(name, env!("CARGO_MANIFEST_DIR")),
            prefix.join("bin").join(name),
        )
        .unwrap();
    }
    let spawn = |app: &str| {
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
            .env("MIX_PREFIX", &prefix)
            .env("MIX_DECORATIONS", "csd")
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
    };
    let mut term = spawn("term");
    let mut dopus = spawn("dopus");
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
    let stack = |f: &Fixture| f.bus.call(COMP, "comp.props.get", json!({"path":"stack"}));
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
    let crossing = device_move(&f, 110, 240);
    assert_eq!(
        crossing["pointer_focus"]["id"], term_row["id"],
        "{crossing}"
    );
    f.pump_for(400);
    let seats = f
        .bus
        .call(COMP, "comp.props.get", json!({"path":"input.seats"}));
    assert_eq!(seats["human"]["pointer"], crossing["pointer"]);
    assert_eq!(
        seats["human"]["keyboard_focus"]["id"], term_row["id"],
        "{seats}"
    );
    assert_eq!(stack(&f), order, "hover raised the back window");

    let marker = "qzv";
    assert!(!snapshot(&f)["body"].as_str().unwrap().contains(marker));
    for key in ["q", "z", "v"] {
        f.bus.call(
            COMP,
            "comp.input.key",
            json!({"seat":"human","key":key,"action":"tap"}),
        );
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let reply = snapshot(&f);
        if reply["body"].as_str().is_some_and(|s| s.contains(marker)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Term did not receive the keys: {reply}"
        );
        f.pump_for(20);
    }
    assert_eq!(stack(&f), order, "typing raised the back window");
}
