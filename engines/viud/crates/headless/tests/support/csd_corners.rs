// SPDX-License-Identifier: MIT OR Apache-2.0
//! Real settingsd, live compositor follower and a real viu/egui alpha surface.
use super::*;
use std::os::unix::process::CommandExt;

pub(super) struct Child(std::process::Child);
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn request(bus: &Bus, command: &str, args: Value) -> Value {
    service_request(bus, "settingsd", command, args)
}

fn service_request(bus: &Bus, service: &str, command: &str, args: Value) -> Value {
    let output = helper(
        "call",
        &bus.root,
        &[command, &args.to_string(), service],
        Some(&bus.url),
    );
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["rc"], 0, "{command}: {reply}");
    match &reply["body"] {
        Value::String(body) => serde_json::from_str(body).unwrap(),
        body => body.clone(),
    }
}

fn viu_command(bus: &Bus, process: &process::Process, label: &str) -> Command {
    let log = fs::File::create(process.root.join(format!("{label}.log"))).unwrap();
    let mut command = Command::new(binary("viu"));
    command
        .env("XDG_RUNTIME_DIR", &process.root)
        .env("WAYLAND_DISPLAY", "wayland-headless-test")
        .env("XDG_CONFIG_HOME", process.root.join("config"))
        .env("XDG_STATE_HOME", process.root.join("state"))
        .env(
            "MIX_NODED_URL",
            format!("unix://{}", bus.root.join("run/noded/bus.sock").display()),
        )
        .env("MIX_RUN", bus.root.join("run"))
        .env("MIX_ETC", bus.root.join("etc"))
        .env("MIX_VAR", bus.root.join("var"))
        .env("MIX_NODE_CONFIG", bus.root.join("etc/node.conf.mix"))
        .env("MIX_VIU_COMP_SERVICE", "comp-headless")
        .env("MIX_INSTANCE", "headless-test")
        .env("MIX_SETTINGS_INSTANCE", "headless-test")
        .env("WGPU_BACKEND", "vulkan")
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    command
}

pub(super) fn apply(bus: &Bus, changes: Value) {
    let binding = json!({"instance":"headless-test","profile":"default"});
    let snapshot = request(
        bus,
        "settings.get",
        json!({"binding":binding,"view":"values"}),
    );
    let reply = request(
        bus,
        "settings.apply",
        json!({"binding":binding,
        "expected_incarnation":snapshot["incarnation"], "expected_revision":snapshot["revision"],
        "operation_id":format!("csd-{}", snapshot["revision"].as_str().unwrap()),
        "changes":changes,"reset":[]}),
    );
    assert_eq!(reply["status"], "changed", "{reply}");
}

pub(super) fn settings(bus: &Bus) -> Child {
    let root = bus.root.join("profile");
    drop(
        settingsd::store::Store::create(
            &root,
            settings::Binding {
                instance: "headless-test".into(),
                profile: "default".into(),
            },
            settings::registry::Values::from([
                ("appearance.mode".into(), json!("light")),
                // S6 replaced the legacy scheme names; exercise a current registry value.
                ("appearance.scheme".into(), json!("mono")),
            ]),
        )
        .unwrap(),
    );
    let log = fs::File::create(bus.root.join("settingsd.log")).unwrap();
    let mut command = Command::new(binary("mixd"));
    command
        .arg0("settingsd")
        .args(["serve", "--instance", "headless-test", "--root"])
        .arg(root)
        .env(
            "MIX_NODED_URL",
            format!("unix://{}", bus.root.join("run/noded/bus.sock").display()),
        )
        .env("MIX_RUN", bus.root.join("run"))
        .env("MIX_ETC", bus.root.join("etc"))
        .env("MIX_VAR", bus.root.join("var"))
        .env("MIX_NODE_CONFIG", bus.root.join("etc/node.conf.mix"))
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    let mut child = Child(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let output = helper(
            "call",
            &bus.root,
            &["HELP", "{}", "settingsd"],
            Some(&bus.url),
        );
        if serde_json::from_slice::<Value>(&output.stdout).is_ok_and(|r| r["rc"] == 0) {
            break;
        }
        assert!(
            child.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
            "settingsd startup: {}",
            fs::read_to_string(bus.root.join("settingsd.log")).unwrap()
        );
        thread::sleep(Duration::from_millis(20));
    }
    child
}

#[test]
fn session_csd_outline_matches_panel_edge_pixels() {
    if !process::record_available() {
        return;
    }
    let bus = Bus::start("csd-session-outline");
    let _settings = settings(&bus);
    apply(
        &bus,
        json!({"appearance.scheme":"crimson", "appearance.mode":"dark"}),
    );
    fs::write(
        bus.root.join("etc/theme.conf.mix"),
        design::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    let scale = 2.5;
    let mut process = process::spawn_session_transitions_size(
        "csd-session-outline",
        &bus.url,
        &bus.root,
        "3840x2160",
        scale,
    );
    process.extend_watchdog(Duration::from_secs(90));
    drop(connect(&mut process));
    bus.ready();
    let _host = Child(
        viu_command(&bus, &process, "panel-outline")
            .arg("--host")
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let ready = helper(
            "call",
            &bus.root,
            &["shell.ping", "{}", "shell"],
            Some(&bus.url),
        );
        if serde_json::from_slice::<Value>(&ready.stdout).is_ok_and(|r| r["rc"] == 0) {
            break;
        }
        assert!(Instant::now() < deadline, "panel host did not register");
        thread::sleep(Duration::from_millis(20));
    }
    service_request(
        &bus,
        "shell",
        "shell.scene.load",
        json!({"source":
            "---\nscene: 1\nname: outline-panel\ncitizen: headless-outline\nwindow: {\"kind\":\"edge\",\"edge\":\"top\",\"h\":40}\n---\n```mix\nroot: {widget: text, text: 'Panel edge reference'}\n```\n"
        }),
    );
    service_request(
        &bus,
        "shell",
        "shell.panel.mode",
        json!({"edge":"top", "mode":"docked"}),
    );
    let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../apps/term");
    let mut viu = Child(
        viu_command(&bus, &process, "viu-outline")
            .arg("run")
            .arg(app)
            .spawn()
            .unwrap(),
    );
    let row = bus.window_for("mixviu.term", &mut []);
    bus.call(
        "comp.window.place",
        place_args(&row, json!({"x":100,"y":100,"width":800,"height":500})),
    );
    bus.call("comp.window.focus", target(&row));
    thread::sleep(Duration::from_millis(1500));
    assert!(viu.0.try_wait().unwrap().is_none());
    let row = bus.window_for("mixviu.term", &mut []);
    let surfaces = bus.call("comp.props.get", json!({"path":"surfaces"}));
    let surface = surfaces
        .as_object()
        .unwrap()
        .values()
        .find(|s| s["app_id"] == "mixviu.term")
        .expect("Term surface");
    assert_eq!(
        surface["decoration"], "client",
        "must exercise CSD: {surface}"
    );
    let x = (row["window_x"].as_f64().unwrap() * scale).round() as usize;
    let y = (row["window_y"].as_f64().unwrap() * scale).round() as usize;
    let height = (row["window_height"].as_f64().unwrap() * scale).round() as usize;
    for (scheme, mode, attach) in [
        ("crimson", "dark", false),
        ("crimson", "dark", true),
        ("ocean", "light", false),
    ] {
        if attach {
            let control = process.control.as_ref().unwrap();
            control.send(b"A").unwrap();
            let mut ack = [0];
            control.recv(&mut ack).unwrap();
            assert_eq!(ack, *b"A");
        }
        if mode == "light" {
            apply(
                &bus,
                json!({"appearance.scheme":scheme, "appearance.mode":mode}),
            );
        }
        let theme = theme::theme::Theme::for_context(design::DesignContext {
            scheme: design::Scheme::from_name(scheme).unwrap(),
            mode: design::Mode::from_name(mode).unwrap(),
            ..Default::default()
        });
        let roles = design::roles::Roles::resolve(
            theme.dictionary(),
            theme.mode(),
            theme.contrast(),
            design::scale::DEFAULT_STRENGTH,
            theme.accent().unwrap().to_linear(),
        )
        .unwrap();
        let border = roles.panel("border").unwrap().to_srgba8();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let (w, _, pixels) = ppm(
                &bus,
                &process,
                &format!("session-outline-{scheme}-{mode}-{attach}"),
                None,
            );
            let outline = &pixels[((y + height / 2) * w + x) * 3..][..3];
            let surfaces = bus.call("comp.props.get", json!({"path":"surfaces"}));
            let top = surfaces
                .as_object()
                .unwrap()
                .values()
                .find(|s| {
                    s["role"] == "layer"
                        && s["mapped"] == true
                        && s["y"] == 0
                        && s["height"].as_f64().is_some_and(|h| h > 10.0 && h < 200.0)
                })
                .expect("mapped top panel");
            let panel_y = (top["height"].as_f64().unwrap() * scale).round() as usize - 1;
            let panel = &pixels[(panel_y * w + 1000) * 3..][..3];
            if outline == &border[..3] && panel == outline {
                eprintln!(
                    "SESSION_OUTLINE {scheme}/{mode} attached={attach} outline={outline:?} panel={panel:?}"
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{scheme}/{mode} attached={attach}: outline={outline:?}, panel={panel:?}, border={border:?}; {row}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn live_roundness_reaches_compositor_and_real_viu_mask_has_one_edge() {
    if !process::record_available() {
        return;
    }
    let bus = Bus::start("csd-live");
    let _settings = settings(&bus);
    let mut process = process::spawn_native_size("csd-live", &bus.url, &bus.root, "1600x900");
    process.extend_watchdog(Duration::from_secs(90));
    drop(connect(&mut process));
    bus.ready();
    let mut opaque = Pattern::named(connect(&mut process), "csd-live-opaque", false);
    opaque.wait_callback(0);
    let row = bus.window_for("csd-live-opaque", &mut [&mut opaque]);
    let x = row["window_x"].as_u64().unwrap() as usize;
    let y = row["window_y"].as_u64().unwrap() as usize;
    let theme = theme::theme::Theme::for_context(design::DesignContext {
        scheme: design::Scheme::Mono,
        mode: design::Mode::Light,
        ..Default::default()
    });
    let roles = design::roles::Roles::resolve(
        theme.dictionary(),
        theme.mode(),
        theme.contrast(),
        design::scale::DEFAULT_STRENGTH,
        theme.accent().unwrap().to_linear(),
    )
    .unwrap();
    let [r, g, b, _] = roles.panel("border").unwrap().to_srgba8();
    let square_border = [r, g, b];
    // #549: the square outer pixel uses the panel edge's border role;
    // the rounded-away pixel exposes the shadow (15,17,21), not the client.
    // Same already-running compositor and client throughout both applies.
    for roundness in ["square", "round"] {
        apply(&bus, json!({"appearance.roundness":roundness}));
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            opaque.pump();
            let (w, _, pixels) = ppm(&bus, &process, roundness, None);
            let corner = &pixels[(y * w + x) * 3..][..3];
            if (roundness == "round" && super::osd::close_pixel(corner, [15, 17, 21]))
                || (roundness == "square" && corner == square_border)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "live {roundness} corner: {corner:?}"
            );
            thread::sleep(Duration::from_millis(30));
        }
    }
    // Genuine surface translucency is independent of rounded coverage. Compare
    // the actual general GLSL clip against a white opaque coverage reference.
    // #549: use a transparent-buffer reference so unchanged border/shadow
    // coverage is not mistaken for client alpha or a second content mask.
    opaque.solid_buffer(0x00000000);
    let before = opaque.state.callbacks;
    opaque.commit(true);
    opaque.wait_callback(before);
    let (_, _, clear) = ppm(&bus, &process, "transparent-coverage", None);
    opaque.solid_buffer(0xffffffff);
    let before = opaque.state.callbacks;
    opaque.commit(true);
    opaque.wait_callback(before);
    let (w, _, white) = ppm(&bus, &process, "opaque-coverage", None);
    opaque.solid_buffer(0x80808080); // premultiplied white, alpha 128/255
    let before = opaque.state.callbacks;
    opaque.commit(true);
    opaque.wait_callback(before);
    let (_, _, translucent) = ppm(&bus, &process, "translucent-coverage", None);
    let mut partial = 0;
    for py in y..y + 20 {
        for px in x..x + 20 {
            let i = (py * w + px) * 3;
            partial += usize::from(white[i] > clear[i] + 3 && white[i] < 245);
            for channel in 0..3 {
                let background = i32::from(clear[i + channel]);
                let expected =
                    background + ((i32::from(white[i + channel]) - background) * 128 + 127) / 255;
                assert!(
                    (i32::from(translucent[i + channel]) - expected).abs() <= 3,
                    "translucent clip must multiply coverage at ({px},{py}), channel {channel}"
                );
            }
        }
    }
    assert!(partial >= 4, "translucent oracle must sample the AA band");
    drop(opaque);
    let log = fs::File::create(process.root.join("viu.log")).unwrap();
    let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../apps/calc");
    let mut viu = Child(
        Command::new(binary("viu"))
            .arg("run")
            .arg(app)
            .env("XDG_RUNTIME_DIR", &process.root)
            .env("WAYLAND_DISPLAY", "wayland-headless-test")
            .env("XDG_CONFIG_HOME", process.root.join("config"))
            .env("XDG_STATE_HOME", process.root.join("state"))
            .env(
                "MIX_NODED_URL",
                format!("unix://{}", bus.root.join("run/noded/bus.sock").display()),
            )
            .env("MIX_RUN", bus.root.join("run"))
            .env("MIX_ETC", bus.root.join("etc"))
            .env("MIX_VAR", bus.root.join("var"))
            .env("MIX_NODE_CONFIG", bus.root.join("etc/node.conf.mix"))
            .env("MIX_VIU_COMP_SERVICE", "comp-headless")
            .env("MIX_INSTANCE", "headless-test")
            // GLES advertises only Opaque in wgpu-hal. The single-mask
            // reference needs a native surface that actually carries alpha.
            .env("WGPU_BACKEND", "vulkan")
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap(),
    );
    let row = bus.window_for("mixviu.calc", &mut []);
    eprintln!("CSD_VIU_INITIAL {row}");
    assert!(viu.0.try_wait().unwrap().is_none());
    let x = row["window_x"].as_u64().unwrap() as usize;
    let y = row["window_y"].as_u64().unwrap() as usize;
    for roundness in ["square", "round"] {
        apply(&bus, json!({"appearance.roundness":roundness}));
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let (w, _, pixels) = ppm(&bus, &process, &format!("viu-{roundness}"), None);
            let corner = &pixels[(y * w + x) * 3..][..3];
            if (roundness == "round" && super::osd::close_pixel(corner, [15, 17, 21]))
                || (roundness == "square" && corner.iter().any(|c| *c > 80))
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "running viu {roundness} corner: {corner:?}"
            );
            thread::sleep(Duration::from_millis(30));
        }
    }
    assert_eq!(
        bus.window_for("mixviu.calc", &mut [])["content_clipped"],
        true
    );
    thread::sleep(Duration::from_millis(300));
    let (w, _, clipped) = ppm(&bus, &process, "viu-double-mask", None);
    apply(&bus, json!({"window.clip_floating":false}));
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if bus.window_for("mixviu.calc", &mut [])["content_clipped"] == false {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "viud did not release content clip"
        );
        thread::sleep(Duration::from_millis(30));
    }
    // Allow the already-running native toolkit follower to paint its own mask.
    thread::sleep(Duration::from_millis(500));
    let (_, _, single) = ppm(&bus, &process, "viu-single-mask", None);
    eprintln!("CSD_VIU_FINAL {}", bus.window_for("mixviu.calc", &mut []));
    bus.call("comp.capture.frame", json!({"path":process.root.join("viu-single-mask.png"),"format":"png","output":"headless-0","cursor":false}));
    let width = row["width"].as_u64().unwrap() as usize;
    let height = row["height"].as_u64().unwrap() as usize;
    let mut maximum = 0;
    let mut edge_samples = 0;
    for (cx, cy) in [
        (x, y),
        (x + width - 20, y),
        (x, y + height - 20),
        (x + width - 20, y + height - 20),
    ] {
        for py in cy..cy + 20 {
            for px in cx..cx + 20 {
                let i = (py * w + px) * 3;
                if single[i] > 35 && single[i] < 180 {
                    edge_samples += 1;
                }
                for channel in 0..3 {
                    maximum = maximum.max(clipped[i + channel].abs_diff(single[i + channel]));
                }
            }
        }
    }
    // #549: transparent client corners expose the compositor shadow.
    assert!(
        super::osd::close_pixel(&single[(y * w + x) * 3..][..3], [15, 17, 21]),
        "viu must supply transparent rounded corners in the single-mask reference"
    );
    assert!(
        edge_samples >= 4,
        "reference must contain partially covered high-contrast edge pixels"
    );
    if let Some(dir) = std::env::var_os("MIX_TEST_CSD_CAPTURE_DIR") {
        fs::create_dir_all(&dir).unwrap();
        for name in [
            "square",
            "round",
            "viu-square",
            "viu-round",
            "viu-double-mask",
            "viu-single-mask",
        ] {
            fs::copy(
                process.root.join(format!("{name}.ppm")),
                Path::new(&dir).join(format!("{name}.ppm")),
            )
            .unwrap();
        }
    }
    // 3/255 permits integer blend/colour conversion rounding, not a second
    // half-coverage pass (which darkens high-contrast edges by ~50 levels).
    assert!(
        maximum <= 3,
        "double-mask edge differs from single mask by {maximum}/255; artifacts: {}",
        process.root.display()
    );
}
