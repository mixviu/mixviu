// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use viu::{
    bundle::Bundle,
    runtime::{Completion, Runtime, Services},
    view::SceneView,
};

fn completed(runtime: &mut Runtime, ready: &mpsc::Receiver<()>) -> Completion {
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let done = runtime.try_completion().unwrap();
    assert!(done.error.is_none(), "{:?}", done.error);
    done
}

#[cfg(feature = "test-support")]
mod native_bus {
    use super::*;
    use std::{collections::BTreeMap, time::Instant};
    use viu::app_host::test_support::Harness;

    fn settle(host: &mut Harness, ready: impl Fn(&Harness) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            host.pump();
            host.draw();
            assert!(host.error().is_empty(), "{}", host.error());
            if ready(host) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "calculator owner did not settle: {}",
                host.state()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn call(
        host: &mut Harness,
        rt: &tokio::runtime::Runtime,
        client: &Arc<bus::SupervisedClient>,
        command: &str,
        args: Value,
    ) -> (u8, Value) {
        let client = client.clone();
        let command = command.to_owned();
        let task = rt.spawn(async move {
            client
                .call_with_headers_raw_within(
                    "calc",
                    &command,
                    &BTreeMap::new(),
                    &args.to_string(),
                    Duration::from_secs(5),
                )
                .await
        });
        settle(host, |_| task.is_finished());
        let (rc, body, _) = rt.block_on(task).unwrap().unwrap();
        if rc != 0 {
            eprintln!("CALC_BUS_REFUSAL rc={rc} body={body}");
        }
        (rc, serde_json::from_str(&body).unwrap())
    }

    #[test]
    fn app_focus_fixture_take_is_42_from_content_and_header_focus() {
        // The calculator takes Tab, Space and Enter itself (`key_focus: "app"`).
        for drive in [false, true] {
            for parked in ["content", "header"] {
                let broker = test_broker::Broker::start();
                let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
                let mut bundle = Bundle::load(&root, &[]).unwrap();
                bundle.manifest.bus_url = Some(broker.url.clone());
                let mut host = Harness::new(bundle);
                settle(&mut host, |h| h.ready() && h.callbacks_idle());
                host.windowed();
                host.session_snapshot(json!({"appearance":{"scheme":"studio","mode":"dark"},"state":{"lost":false,"values":{"window.decorations":"csd"}}}));
                settle(&mut host, |h| h.callbacks_idle());
                let rt = tokio::runtime::Runtime::new().unwrap();
                let client = Arc::new(
                    rt.block_on(
                        bus::SupervisedClient::connect_options("focus-test", &broker.url).connect(),
                    )
                    .unwrap(),
                );
                // Park a native focus before any reserved keys are delivered.
                // A header focus must not steal Space from the app.
                if parked == "header" {
                    let tree =
                        toolkit::drive::request(&host.ctx, 999, "ui.tree", &json!({})).unwrap();
                    let header = tree.body["nodes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|node| {
                            node["role"] == "Button"
                                && node["rect"][1].as_f64().is_some_and(|y| y < 32.0)
                        })
                        .unwrap_or_else(|| panic!("header widget: {}", tree.body));
                    let bits = header["id"]
                        .as_str()
                        .and_then(|id| id.parse::<u64>().ok())
                        .unwrap_or_else(|| panic!("header widget ID: {}", tree.body));
                    // SAFETY: this ID was produced by egui for the header
                    // widget, so it retains egui's high-entropy hash.
                    let id = unsafe { egui::Id::from_high_entropy_bits(bits) };
                    host.ctx.memory_mut(|m| m.request_focus(id));
                    assert_eq!(host.ctx.memory(|m| m.focused()), Some(id));
                } else {
                    host.ctx.memory_mut(|m| m.stop_text_input());
                }
                for key in ["Escape", "7", "Tab", "Tab", "Tab", "Space", "6", "Enter"] {
                    if drive {
                        assert_eq!(
                            call(&mut host, &rt, &client, "calc.ui.key", json!({"key":key})).0,
                            0
                        );
                    } else {
                        host.draw_input(vec![egui::Event::Key {
                            key: toolkit::drive::key_name(key).unwrap(),
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        }]);
                    }
                    settle(&mut host, |h| h.callbacks_idle());
                }
                assert_eq!(
                    host.state()["model"]["display"],
                    "42",
                    "drive={drive} parked={parked}"
                );
            }
        }
    }

    #[test]
    fn calculator_local_mode_overlays_session_appearance() {
        let broker = test_broker::Broker::start();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
        let mut bundle = Bundle::load(&root, &[]).unwrap();
        bundle.manifest.bus_url = Some(broker.url.clone());
        let mut host = Harness::new(bundle);
        settle(&mut host, |h| h.ready());
        host.windowed();
        let snapshot = |mode: &str| {
            json!({
                "appearance":{"scheme":"studio","mode":mode},
                "state":{"lost":false,"values":{"appearance.mode":mode}}
            })
        };
        host.session_snapshot(snapshot("dark"));
        settle(&mut host, |h| h.callbacks_idle());
        assert!(host.dark_visuals());
        assert!(host.state()["model"]["local_mode"].is_null());
        for (mode, dark, icon) in [("light", false, "moon"), ("dark", true, "sun")] {
            host.owner_event("viu.frame.intent", json!({"value":{"command":"mode"}}));
            settle(&mut host, |h| h.state()["model"]["local_mode"] == mode);
            assert_eq!(
                host.dark_visuals(),
                dark,
                "rendered mode after toolbar toggle"
            );
            assert_eq!(
                host.state()["model"]["values"]["gold-toolbar"][1]["icon"],
                icon
            );
        }
        // A fresh settings snapshot clears the host's local-choice latch.
        // The authored choice must be reapplied over the new session base.
        host.session_snapshot(snapshot("light"));
        settle(&mut host, |h| h.callbacks_idle());
        assert!(host.dark_visuals());
        host.owner_event(
            "viu.theme.changed",
            json!({"scheme":"classic","mode":"light"}),
        );
        settle(&mut host, |h| {
            h.state()["model"]["appearance"]["scheme"] == "classic"
        });
        assert!(host.dark_visuals());
        assert_eq!(
            host.state()["model"]["values"]["gold-toolbar"][1]["icon"],
            "sun"
        );
    }

    #[test]
    fn local_mode_works_before_the_first_settings_arrive() {
        let broker = test_broker::Broker::start();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
        let mut bundle = Bundle::load(&root, &[]).unwrap();
        bundle.manifest.bus_url = Some(broker.url.clone());
        let mut host = Harness::new(bundle);
        host.withhold_session();
        settle(&mut host, |h| h.ready());
        host.windowed();
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("theme.conf.mix");
        std::fs::write(&path, "scheme: \"forest\"\n").unwrap();
        let file = toolkit::Theme::load_from(&path);
        assert!(file.load_error().is_none(), "{:?}", file.load_error());
        assert_ne!(file.scheme(), toolkit::Theme::embedded().scheme());
        host.reload_theme_file(&path);
        // `settle` also fails on any error the window would show.
        for _ in 0..2 {
            let before = host.state()["model"]["local_mode"].clone();
            host.owner_event("viu.frame.intent", json!({"value":{"command":"mode"}}));
            settle(&mut host, |h| {
                h.callbacks_idle() && h.state()["model"]["local_mode"] != before
            });
            let mode = host.state()["model"]["local_mode"].clone();
            settle(&mut host, |h| h.dark_visuals() == (mode == "dark"));
            let shown = viu::appearance::session_theme(&host.ctx);
            assert_eq!(shown.scheme(), file.scheme(), "the theme file is the base");
        }
        assert_eq!(host.state()["session"], json!({}), "no settings came");
        assert!(!host.session_told(), "an empty session is not announced");
    }

    #[test]
    fn calculator_actions_and_native_input_cross_the_real_broker() {
        let broker = test_broker::Broker::start();
        let clip = viu::native_bus::Endpoint::start(
            "clipd".into(),
            broker.url.clone(),
            vec![
                bus::CommandDescriptor::new("clipboard.set", &["data", "mime"], "Set", false),
                bus::CommandDescriptor::new("clipboard.get", &[], "Get", true),
            ],
            "clipd.quit".into(),
            Arc::new(|| {}),
        );
        let clipboard = Arc::new(std::sync::Mutex::new(String::from("12*3")));
        let text = clipboard.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished = stop.clone();
        let clipboard_worker = std::thread::spawn(move || {
            while !finished.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(request) = clip.requests.try_recv() {
                    let body: Value = serde_json::from_str(&request.body).unwrap();
                    if request.command == "clipboard.set" {
                        *text.lock().unwrap() = body["data"].as_str().unwrap().into();
                    }
                    let _ = request.reply.send((
                        0,
                        json!({"data":*text.lock().unwrap(),"encoding":"utf8","eof":true}),
                    ));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let client = Arc::new(
            rt.block_on(bus::SupervisedClient::connect_options("calc-test", &broker.url).connect())
                .unwrap(),
        );
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
        let mut bundle = Bundle::load(&root, &[]).unwrap();
        bundle.manifest.bus_url = Some(broker.url.clone());
        bundle.launch = json!({"headless":true});
        let mut host = Harness::new(bundle);
        settle(&mut host, |h| h.ready());
        host.windowed();
        settle(&mut host, |h| h.drawn());
        let (rc, actions) = call(&mut host, &rt, &client, "calc.actions", json!({}));
        assert_eq!(rc, 0);
        assert_eq!(actions["actions"].as_array().unwrap().len(), 10);
        let (rc, menus) = call(&mut host, &rt, &client, "calc.ui.menu.list", json!({}));
        assert_eq!(rc, 0);
        let (rc, bar) = call(
            &mut host,
            &rt,
            &client,
            "calc.ui.menu.list",
            json!({"bar":true}),
        );
        assert_eq!(rc, 0);
        let mut count = 0;
        for (index, menu) in menus["menus"].as_array().unwrap().iter().enumerate() {
            assert_eq!(bar["menus"][index]["title"], menu["title"]);
            assert_eq!(bar["menus"][index]["rows"], menu["rows"]);
            for row in menu["rows"].as_array().unwrap() {
                let registered = actions["actions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|a| a["id"] == row["id"])
                    .unwrap();
                assert_eq!(row["shortcut"], registered["shortcut"]);
                count += 1;
            }
        }
        assert_eq!(count, 7);
        let contract: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("contract.json")).unwrap())
                .unwrap();
        let (rc, help) = call(&mut host, &rt, &client, "HELP", json!({}));
        assert_eq!(rc, 0);
        for descriptor in contract["host"]["bus_surface"]["commands"]
            .as_array()
            .unwrap()
        {
            assert!(
                help.as_array().unwrap().contains(descriptor),
                "{descriptor}: {help}"
            );
        }
        for id in [
            "calc.paste",
            "calc.copy",
            "calc.paste",
            "calc.backspace",
            "calc.entry",
            "calc.clear",
            "calc.mode",
            "calc.shortcuts",
        ] {
            assert_eq!(
                call(&mut host, &rt, &client, "calc.execute", json!({"id":id})).0,
                0
            );
            if id == "calc.copy" {
                assert_eq!(*clipboard.lock().unwrap(), "36");
            }
        }
        settle(&mut host, |h| {
            h.state()["model"]["values"]["shortcut-help"]["open"] == true
        });
        assert!(host.drawn_text().contains("Keyboard shortcuts"));
        host.owner_event("calc.help.close", json!({}));
        settle(&mut host, |h| {
            h.state()["model"]["values"]["shortcut-help"]["open"] == false
        });
        *clipboard.lock().unwrap() = "1+".into();
        let (rc, bad_paste) = call(
            &mut host,
            &rt,
            &client,
            "calc.execute",
            json!({"id":"calc.paste"}),
        );
        assert_eq!(rc, 10);
        assert_eq!(bad_paste["error_code"], "INVALID_EXPRESSION");
        assert_eq!(host.state()["model"]["display"], "0");
        // Drive emits native key events; owner_events supplies canonical names
        // and modifier booleans to viu.key, independently of registry strings.
        *clipboard.lock().unwrap() = "12*3".into();
        for key in ["v", "c"] {
            assert_eq!(
                call(
                    &mut host,
                    &rt,
                    &client,
                    "calc.ui.key",
                    json!({"key":key,"modifiers":["ctrl"]})
                )
                .0,
                0
            );
            settle(&mut host, |h| h.state()["model"]["display"] == "36");
        }
        assert_eq!(*clipboard.lock().unwrap(), "36");
        // Start below the compositor: inputd must emit no bare F1 edge to
        // the app. The native driver alone deliberately bypasses inputd.
        let resolver = inputd_core::Resolver::new(inputd_core::default_keymap());
        let mut input = inputd_core::Interceptor::new();
        let before = host.state()["model"].clone();
        for edge in [1, 2, 0] {
            let step = input.key(&resolver, 59, edge);
            if step.emit {
                call(&mut host, &rt, &client, "calc.ui.key", json!({"key":"F1"}));
            }
            assert!(!step.emit, "operator F1 reached the app input queue");
        }
        assert_eq!(host.state()["model"], before);
        assert!(input.key(&resolver, 29, 1).emit); // Left Ctrl
        assert!(input.key(&resolver, 59, 1).emit); // Ctrl+F1 is an app chord.
        assert!(input.key(&resolver, 59, 0).emit);
        assert!(input.key(&resolver, 29, 0).emit);
        let mode = host.state()["model"]["appearance"]["mode"].clone();
        assert_eq!(
            call(
                &mut host,
                &rt,
                &client,
                "calc.ui.key",
                json!({"key":"l","modifiers":["ctrl","shift"]})
            )
            .0,
            0
        );
        settle(&mut host, |h| {
            h.state()["model"]["appearance"]["mode"] != mode
        });
        for close in ["Escape", "Enter", "Space"] {
            eprintln!("CALC_MODAL_CLOSE={close}");
            assert_eq!(
                call(
                    &mut host,
                    &rt,
                    &client,
                    "calc.ui.key",
                    json!({"key":"F1","modifiers":["ctrl"]})
                )
                .0,
                0
            );
            settle(&mut host, |h| {
                h.state()["model"]["values"]["shortcut-help"]["open"] == true
            });
            assert!(host.drawn_text().contains("Copy result"));
            assert!(host.drawn_text().contains("Ctrl+F1"));
            for key in ["7", "Tab"] {
                assert_eq!(
                    call(&mut host, &rt, &client, "calc.ui.key", json!({"key":key})).0,
                    0
                );
            }
            assert_eq!(host.state()["model"]["display"], "36");
            assert_eq!(
                call(&mut host, &rt, &client, "calc.ui.key", json!({"key":close})).0,
                0
            );
            settle(&mut host, |h| {
                h.state()["model"]["values"]["shortcut-help"]["open"] == false
            });
            assert_eq!(host.state()["model"]["display"], "36");
        }
        assert_eq!(
            call(
                &mut host,
                &rt,
                &client,
                "calc.ui.key",
                json!({"key":"Escape"})
            )
            .0,
            0
        );
        settle(&mut host, |h| h.state()["model"]["display"] == "0");
        call(&mut host, &rt, &client, "calc.ui.key", json!({"key":"Tab"}));
        let focus = host.state()["model"]["keys"].clone();
        call(
            &mut host,
            &rt,
            &client,
            "calc.execute",
            json!({"id":"calc.entry"}),
        );
        assert_eq!(host.state()["model"]["keys"], focus);
        for modifiers in [json!(["alt"]), json!(["ctrl"]), json!(["shift"])] {
            call(
                &mut host,
                &rt,
                &client,
                "calc.ui.key",
                json!({"key":"Space","modifiers":modifiers}),
            );
            assert_eq!(host.state()["model"]["keys"], focus);
            assert_eq!(host.state()["model"]["display"], "0");
        }
        // Closed help leaves Tab cycling the keypad only.
        for _ in 0..18 {
            call(&mut host, &rt, &client, "calc.ui.key", json!({"key":"Tab"}));
            let keys = host.state()["model"]["keys"].clone();
            assert_eq!(
                keys.as_object()
                    .unwrap()
                    .values()
                    .filter(|key| key["focused"] == true)
                    .count(),
                1
            );
        }
        assert_eq!(
            call(
                &mut host,
                &rt,
                &client,
                "calc.ui.menu.open",
                json!({"menu":"Edit"})
            )
            .0,
            0
        );
        call(
            &mut host,
            &rt,
            &client,
            "calc.ui.click",
            json!({"label":"Clear entry (C)"}),
        );
        settle(&mut host, |h| {
            h.state()["model"]["keys"]["clear"]["focused"] == true
        });
        // Reset focus to the prior last key before the existing input checks.
        call(
            &mut host,
            &rt,
            &client,
            "calc.ui.key",
            json!({"key":"Tab","modifiers":["shift"]}),
        );
        let geometry = host.state()["geometry"].clone();
        assert!(
            (geometry["root"]["max"][1].as_f64().unwrap() - 760.).abs() <= 1.,
            "{geometry}"
        );
        for (args, display) in [
            (json!({"expression":"0.1+0.2"}), "0.3"),
            (json!({"id":"calc.press","params":{"key":"="}}), "0.5"),
            (json!({"id":"calc.clear"}), "0"),
        ] {
            let (rc, reply) = call(&mut host, &rt, &client, "calc.execute", args);
            assert_eq!(rc, 0);
            assert_eq!(reply["display"], display);
        }
        let (rc, refusal) = call(
            &mut host,
            &rt,
            &client,
            "calc.execute",
            json!({"expression":"1+"}),
        );
        assert_eq!(rc, 10);
        assert_eq!(refusal["error_code"], "INVALID_EXPRESSION");
        assert_eq!(
            call(&mut host, &rt, &client, "calc.read", json!({})).1["display"],
            "0"
        );
        let state = host.state();
        let rect = &state["geometry"]["key-7"];
        let x = (rect["min"][0].as_f64().unwrap() + rect["max"][0].as_f64().unwrap()) / 2.;
        let y = (rect["min"][1].as_f64().unwrap() + rect["max"][1].as_f64().unwrap()) / 2.;
        for action in ["press", "release"] {
            assert_eq!(
                call(
                    &mut host,
                    &rt,
                    &client,
                    "calc.ui.pointer",
                    json!({"action":action,"x":x,"y":y})
                )
                .0,
                0
            );
        }
        settle(&mut host, |h| h.state()["model"]["display"] == "7");
        for (key, display) in [
            ("Enter", "7"),
            ("Escape", "0"),
            ("2", "2"),
            ("+", "2"),
            ("3", "3"),
            ("Enter", "5"),
        ] {
            assert_eq!(
                call(&mut host, &rt, &client, "calc.ui.key", json!({"key":key})).0,
                0
            );
            settle(&mut host, |h| h.state()["model"]["display"] == display);
        }
        assert_eq!(
            call(&mut host, &rt, &client, "calc.ui.key", json!({"key":"Tab"})).0,
            0
        );
        settle(&mut host, |h| {
            h.state()["model"]["keys"]["clear"]["focused"] == true
        });
        assert_eq!(
            call(
                &mut host,
                &rt,
                &client,
                "calc.ui.key",
                json!({"key":"Space"})
            )
            .0,
            0
        );
        settle(&mut host, |h| h.state()["model"]["display"] == "0");
        // One press of Space on a focused key types it once: the native button
        // under it must not act on the same key.
        for _ in 0..19 {
            if host.state()["model"]["keys"]["7"]["focused"] == true {
                break;
            }
            call(&mut host, &rt, &client, "calc.ui.key", json!({"key":"Tab"}));
        }
        assert_eq!(host.state()["model"]["keys"]["7"]["focused"], true);
        call(
            &mut host,
            &rt,
            &client,
            "calc.ui.key",
            json!({"key":"Space"}),
        );
        assert_eq!(
            call(&mut host, &rt, &client, "calc.read", json!({})).1["display"],
            "7"
        );
        // Native drive aliases are normalised to the same logical names as
        // Wayland/winit input before app_host sends viu.key to Mix.
        for (key, display) in [
            ("Escape", "0"),
            ("Numpad9", "9"),
            ("NumpadDecimal", "9."),
            ("Numpad0", "9.0"),
            ("NumpadAdd", "9.0"),
            ("Numpad3", "3"),
            ("NumpadEnter", "12"),
            ("NumpadSubtract", "12"),
            ("Numpad4", "4"),
            ("NumpadEnter", "8"),
            ("NumpadDivide", "8"),
            ("Numpad2", "2"),
            ("NumpadEnter", "4"),
        ] {
            assert_eq!(
                call(&mut host, &rt, &client, "calc.ui.key", json!({"key":key})).0,
                0
            );
            settle(&mut host, |h| h.state()["model"]["display"] == display);
        }
        assert_eq!(
            call(&mut host, &rt, &client, "calc.read", json!({})).1["display"],
            "4"
        );
        assert_eq!(
            call(
                &mut host,
                &rt,
                &client,
                "calc.ui.key",
                json!({"key":"NumLock"})
            )
            .0,
            0
        );
        assert_eq!(
            call(&mut host, &rt, &client, "calc.read", json!({})).1["display"],
            "4"
        );
        // Numpad multiply has no egui Key variant: the native adapter emits
        // Text("*"). Exercise that native input path through the real broker.
        assert_eq!(
            call(&mut host, &rt, &client, "calc.ui.type", json!({"text":"*"})).0,
            0
        );
        settle(&mut host, |h| h.state()["model"]["pending"] == "4 ×");
        for (key, display) in [("Numpad3", "3"), ("NumpadEnter", "12")] {
            assert_eq!(
                call(&mut host, &rt, &client, "calc.ui.key", json!({"key":key})).0,
                0
            );
            settle(&mut host, |h| h.state()["model"]["display"] == display);
        }
        // A top-row Shift+8 has both a key event and the same text. Its key
        // half must be ignored so the multiplication is performed once.
        assert_eq!(
            call(
                &mut host,
                &rt,
                &client,
                "calc.ui.key",
                json!({"key":"8","modifiers":["shift"]})
            )
            .0,
            0
        );
        assert_eq!(
            call(&mut host, &rt, &client, "calc.read", json!({})).1["display"],
            "12"
        );
        assert_eq!(
            call(&mut host, &rt, &client, "calc.ui.type", json!({"text":"*"})).0,
            0
        );
        settle(&mut host, |h| h.state()["model"]["pending"] == "12 ×");
        for (key, display) in [("Numpad2", "2"), ("NumpadEnter", "24")] {
            assert_eq!(
                call(&mut host, &rt, &client, "calc.ui.key", json!({"key":key})).0,
                0
            );
            settle(&mut host, |h| h.state()["model"]["display"] == display);
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        clipboard_worker.join().unwrap();
        let display = host.state()["model"]["display"].clone();
        let started = Instant::now();
        call(
            &mut host,
            &rt,
            &client,
            "calc.ui.key",
            json!({"key":"v","modifiers":["ctrl"]}),
        );
        settle(&mut host, |h| {
            h.state()["model"]["hint"]
                .as_str()
                .is_some_and(|s| s.contains("clipboard"))
        });
        assert!(started.elapsed() < Duration::from_secs(11));
        assert_eq!(host.state()["model"]["display"], display);
        rt.block_on(client.close());
    }
}

#[test]
fn calculator_real_handlers_scene_and_keyboard() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
    let bundle = Bundle::load(&root, &[]).unwrap();
    assert_eq!(bundle.manifest.app_id.as_deref(), Some("mix.calc"));
    let (tx, ready) = mpsc::channel();
    let mut runtime = Runtime::with_services(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
        Services {
            timers: Some(viu::timers::Timers::default()),
            ..Default::default()
        },
    );
    runtime.load(bundle.program).unwrap();
    let first = completed(&mut runtime, &ready);
    let source = std::fs::read_to_string(root.join("scene.mix")).unwrap();
    let initial = first.model.unwrap();
    let mut document = scene::parse(&source).unwrap();
    document.model = Some(initial.clone());
    let diagnostics = scene::lint(&document);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let mut view = SceneView::with_model(&source, initial).unwrap();
    let mut call = |command: &str, args: Value| {
        runtime.event(command.into(), args).unwrap();
        completed(&mut runtime, &ready)
    };
    for (shift, id) in [(true, "equals"), (false, "clear"), (true, "equals")] {
        let model = call("viu.key", json!({"key":"Tab","shift":shift}))
            .model
            .unwrap();
        assert_eq!(model["keys"][id]["focused"], true);
    }
    for (key, focus) in [
        ("Backspace", "equals"),
        ("Escape", "equals"),
        ("Delete", "clear"),
        ("C", "clear"),
    ] {
        call("calc.clear", json!({}));
        call("viu.key", json!({"key":"Enter"}));
        let model = call("viu.key", json!({"key":key})).model.unwrap();
        assert_eq!(model["keys"][focus]["focused"], true, "{key}");
        assert_eq!(model["keys"]["multiply"]["focused"], false, "{key}");
        assert_eq!(
            model["keys"]["multiply"]["background"], "design.control.well",
            "{key}"
        );
        assert_eq!(model["display"], "0");
    }
    let model = call("viu.frame.intent", json!({"value":{"command":"backspace"}}))
        .model
        .unwrap();
    assert_eq!(model["keys"]["clear"]["focused"], true);
    for command in ["calc.actions", "calc.read", "calc.clear"] {
        assert_eq!(call(command, Value::Null).reply.unwrap().rc, 0);
    }
    let actions = call("calc.actions", json!({})).reply.unwrap();
    assert_eq!(actions.rc, 0);
    assert_eq!(actions.body["actions"].as_array().unwrap().len(), 10);
    for (args, expected) in [
        (json!({"expression":"0.1+0.2"}), "0.3"),
        (json!({"id":"calc.press","params":{"key":"="}}), "0.5"),
        (json!({"id":"calc.clear"}), "0"),
        (json!({"expression":"1/0"}), "Error"),
        (json!({"id":"calc.press","params":{"key":"7"}}), "7"),
    ] {
        let done = call("calc.execute", args);
        let reply = done.reply.unwrap();
        assert_eq!(reply.rc, 0);
        assert_eq!(reply.body["display"], expected);
        view.apply_model(done.model.unwrap()).unwrap();
    }
    let bad = call("calc.execute", json!({"expression":"1+"}))
        .reply
        .unwrap();
    assert_ne!(bad.rc, 0);
    assert_eq!(bad.body["error_code"], "INVALID_EXPRESSION");
    assert_eq!(
        call("calc.read", json!({})).reply.unwrap().body["display"],
        "7"
    );
    call("calc.clear", json!({}));
    for key in [
        egui::Key::Num2,
        egui::Key::Plus,
        egui::Key::Num3,
        egui::Key::Enter,
    ] {
        let key = viu::input::key_name(key);
        let done = call(
            "viu.key",
            json!({"key":key,"shift":false,"ctrl":false,"alt":false}),
        );
        view.apply_model(done.model.unwrap()).unwrap();
    }
    assert_eq!(view.model()["display"], "5");
    // The compositor's internal Kp vocabulary is distinct from Viu's
    // canonical logical names; both are explicit accepted spellings.
    for (key, expected) in [
        ("Escape", "0"),
        ("Kp6", "6"),
        ("KpMultiply", "6"),
        ("Kp7", "7"),
        ("KpEnter", "42"),
        ("KpDivide", "42"),
        ("Kp2", "2"),
        ("KpEnter", "21"),
        ("KpSubtract", "21"),
        ("Kp1", "1"),
        ("KpDecimal", "1."),
        ("Kp5", "1.5"),
        ("KpEnter", "19.5"),
        ("KpAdd", "19.5"),
        ("Kp0", "0"),
        ("KpEnter", "19.5"),
    ] {
        let model = call("viu.key", json!({"key":key})).model.unwrap();
        assert_eq!(model["display"], expected, "{key}");
    }
    let focused = call("viu.key", json!({"key":"Tab","shift":false}))
        .model
        .unwrap();
    assert!(
        focused["keys"]
            .as_object()
            .unwrap()
            .values()
            .any(|key| key["focused"] == true)
    );
    call("calc.key", json!({"node":"key-clear"}));
    call("calc.key", json!({"node":"key-9"}));
    assert_eq!(
        call("calc.read", json!({})).reply.unwrap().body["display"],
        "9"
    );
    for mode in ["light", "dark"] {
        let model = call("viu.theme.changed", json!({"scheme":"studio","mode":mode}))
            .model
            .unwrap();
        view.apply_model(model).unwrap();
        let ctx = egui::Context::default();
        viu::appearance::install(&ctx);
        viu::appearance::local_mode(&ctx, mode).unwrap();
        for _ in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(380., 520.),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            )
            .drop_without_applying_deltas();
        }
        for id in ["key-0", "key-7", "key-equals", "display"] {
            assert!(view.geometry.contains_key(id), "missing {id}");
        }
        assert!(view.geometry["key-0"].width() > view.geometry["key-equals"].width() * 1.8);
        assert!(view.geometry["key-7"].height() >= 50.);
        assert!(view.geometry["key-equals"].bottom() <= 520.);
        let position = view.geometry["key-7"].center();
        let mut events = Vec::new();
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(380., 520.),
                )),
                events: vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                events.extend(view.show(ui));
            },
        )
        .drop_without_applying_deltas();
        assert!(
            events
                .iter()
                .any(|event| event.command == "calc.key" && event.body["node"] == "key-7"),
            "native pointer press must route to the calculator key"
        );
    }
}

#[test]
fn named_highlight_timer_replaces_the_previous_deadline() {
    let timers = viu::timers::Timers::default();
    timers
        .arm("key-release", Some(0.), json!({"press":1}))
        .unwrap();
    timers
        .arm("key-release", Some(60_000.), json!({"press":2}))
        .unwrap();
    assert!(
        timers.poll().0.is_empty(),
        "the first deadline must be replaced"
    );
    timers
        .arm("key-release", Some(0.), json!({"press":3}))
        .unwrap();
    assert_eq!(
        timers.poll().0,
        vec![json!({"timer":"key-release","value":{"press":3}})]
    );
    assert!(timers.poll().0.is_empty());
}

fn layout_view() -> SceneView {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
    let bundle = Bundle::load(&root, &[]).unwrap();
    let (tx, ready) = mpsc::channel();
    let mut runtime = Runtime::with_services(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
        Services::default(),
    );
    runtime.load(bundle.program).unwrap();
    completed(&mut runtime, &ready);
    runtime
        .event("viu.key".into(), json!({"key":"Tab"}))
        .unwrap();
    let model = completed(&mut runtime, &ready).model.unwrap();
    SceneView::with_frame(
        &std::fs::read_to_string(root.join("scene.mix")).unwrap(),
        model,
        &std::fs::read_to_string(root.join("../../libraries/viu/mix/gold-frame.scene.mix"))
            .unwrap(),
    )
    .unwrap()
}

fn calc_theme(ctx: &egui::Context, mode: &str) {
    let theme = toolkit::Theme::for_context(design::DesignContext {
        scheme: design::Scheme::from_name("studio").unwrap(),
        mode: design::Mode::from_name(mode).unwrap(),
        ..Default::default()
    });
    viu::appearance::install_theme(ctx, &theme).unwrap();
    if mode == "light" {
        // foot.png's regression profile: design.chrome aliases the canvas.
        // Preserve the native card/canvas colours; introduce no literal RGB.
        let key = egui::Id::unique("viu-design-colours");
        let mut colours = ctx
            .data(|d| d.get_temp::<Arc<std::collections::BTreeMap<String, egui::Color32>>>(key))
            .unwrap()
            .as_ref()
            .clone();
        colours.insert("chrome".into(), colours["canvas"]);
        ctx.data_mut(|d| d.insert_temp(key, Arc::new(colours)));
    }
}

#[test]
fn footer_margin_matches_keypad_sides_after_resize() {
    let mut view = layout_view();
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    for mode in ["light", "dark"] {
        calc_theme(&ctx, mode);
        for height in [553., 560., 700.] {
            for _ in 0..6 {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(380., height),
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        view.show(ui);
                    },
                )
                .drop_without_applying_deltas();
            }
            let root = view.geometry["root"];
            let side = view.geometry["row4"].left() - root.left();
            let bottom = root.bottom() - view.geometry["hint"].bottom();
            assert!(
                (bottom - side).abs() <= 1.,
                "{mode} {height}: bottom={bottom} side={side} {:?}",
                view.geometry
            );
            // Keys share the window height (#825); 54 px stays the floor.
            assert!(
                view.geometry["key-0"].height() >= 54.,
                "{:?}",
                view.geometry["key-0"]
            );
        }
    }
}

#[test]
fn large_text_keeps_every_digit_and_key_whole() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
    let scene = std::fs::read_to_string(root.join("scene.mix")).unwrap();
    let frame =
        std::fs::read_to_string(root.join("../../libraries/viu/mix/gold-frame.scene.mix")).unwrap();
    let (tx, ready) = mpsc::channel();
    let mut runtime = Runtime::with_services(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
        Services::default(),
    );
    runtime
        .load(Bundle::load(&root, &[]).unwrap().program)
        .unwrap();
    completed(&mut runtime, &ready);
    let mut call = |command: &str, args: Value| {
        runtime.event(command.into(), args).unwrap();
        completed(&mut runtime, &ready)
    };
    for scale in [1., 1.5, 2., 3.] {
        let look = json!({"scheme":"studio","mode":"dark"});
        let mut session = look.clone();
        session["text_scale"] = json!(scale);
        call("viu.session", json!({ "appearance": session }));
        // It follows each session, without the text size.
        call("viu.theme.changed", look);
        let ctx = egui::Context::default();
        viu::appearance::install(&ctx);
        let theme = toolkit::Theme::for_context(design::DesignContext {
            scheme: design::Scheme::from_name("studio").unwrap(),
            mode: design::Mode::from_name("dark").unwrap(),
            ..Default::default()
        })
        .with_ui(toolkit::ui_scale::CommonUi {
            text_scale: scale,
            ..Default::default()
        });
        viu::appearance::install_theme(&ctx, &theme).unwrap();
        for (expression, digits, normal) in [
            ("7+0", "7", 46.),
            ("1234567+0", "1234567", 46.),
            ("12345678+0", "12345678", 46.),
            ("1234567890+0", "1234567890", 46.),
            ("12345678901+0", "12345678901", 34.),
            ("0-12345678901.2", "-12345678901.2", 34.),
            ("0-1/3", "-0.333333333333", 28.),
            ("0-999999999999*999999999999", "-9.99999999998e+23", 28.),
        ] {
            let model = call("calc.expression", json!({"expression":expression}))
                .model
                .unwrap();
            assert_eq!(model["display"], digits);
            let grown = f64::from(scale.min(1.5));
            let drawn_size = |name: &str| model[name].as_f64().unwrap() * f64::from(scale);
            for (name, size) in [("key_size", 23.), ("pending_size", 12.), ("hint_size", 11.)] {
                assert!(
                    (drawn_size(name) - size * grown).abs() < 0.01,
                    "{scale}: {name} is drawn at {}",
                    drawn_size(name)
                );
            }
            let room = if scale > 1. {
                300. / (0.6 * digits.len() as f64)
            } else {
                normal
            };
            assert!(
                (drawn_size("display_size") - (normal * grown).min(room)).abs() < 0.01,
                "{scale}: {digits} is drawn at {}",
                drawn_size("display_size")
            );
            let mut view = SceneView::with_frame(&scene, model, &frame).unwrap();
            let mut drawn = Vec::new();
            for _ in 0..6 {
                let output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(380., 553.),
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        view.show(ui);
                    },
                );
                drawn = output
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(text) => Some((
                            text.galley.job.text.clone(),
                            text.galley.elided,
                            s.clip_rect.contains_rect(text.visual_bounding_rect()),
                        )),
                        _ => None,
                    })
                    .collect();
                output.drop_without_applying_deltas();
            }
            for text in [
                digits, "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", ".", "%", "+", "−", "×",
                "÷", "=", "±", "AC", "STANDARD",
            ] {
                let shown: Vec<_> = drawn.iter().filter(|(job, ..)| job == text).collect();
                assert!(!shown.is_empty(), "{scale}: no {text} in {drawn:?}");
                assert!(
                    shown.iter().all(|(_, elided, whole)| !elided && *whole),
                    "{scale}: {text} is cut: {shown:?}"
                );
            }
            let hint = drawn
                .iter()
                .find(|(job, ..)| job.starts_with("Tab to focus"));
            assert!(
                hint.is_some_and(|(_, _, whole)| *whole),
                "{scale}: {hint:?}"
            );
        }
    }
}

#[test]
fn operator_background_shares_canvas_in_both_modes() {
    let view = layout_view();
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    for mode in ["light", "dark"] {
        calc_theme(&ctx, mode);
        let well = toolkit::chrome::Chrome::of(&ctx).palette.well();
        for id in ["divide", "multiply", "subtract", "add"] {
            let role = view.model()["keys"][id]["background"]
                .as_str()
                .unwrap()
                .strip_prefix("design.")
                .unwrap();
            let key = viu::appearance::colour(&ctx, role).unwrap();
            assert_eq!(key, well, "{mode} {id}: shared well");
        }
        assert_eq!(
            view.model()["keys"]["equals"]["background"],
            "design.accent_button"
        );
    }
}

#[test]
fn accent_drives_equals_and_focus_border_in_both_modes() {
    let mut view = layout_view();
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    let resolve = |role: &Value| {
        viu::appearance::colour(
            &ctx,
            role.as_str().unwrap().strip_prefix("design.").unwrap(),
        )
        .unwrap()
    };
    for mode in ["light", "dark"] {
        let mut previous = None;
        for scheme in ["ocean", "forest", "crimson"] {
            viu::appearance::install_session(
                &ctx,
                &json!({"state":{"values":{
                    "appearance.scheme":scheme,"appearance.mode":mode
                }}}),
                "calc",
                &toolkit::Theme::embedded(),
                &Default::default(),
            )
            .unwrap();
            let bg = resolve(&view.model()["keys"]["equals"]["background"]);
            let source = viu::appearance::session_theme(&ctx).accent().unwrap();
            let ink = resolve(&view.model()["keys"]["equals"]["ink"]);
            let border = resolve(&view.model()["keys"]["clear"]["border"]);
            assert_eq!(border.to_array(), source.to_srgba8(), "{scheme} {mode}");
            assert_eq!(
                view.model()["keys"]["clear"]["background"],
                "design.control.well"
            );
            let card = viu::appearance::colour(&ctx, "card").unwrap();
            assert!((0..3).any(|c| border[c].abs_diff(card[c]) >= 12));
            let luminance = |colour: egui::Color32| {
                let linear = egui::Rgba::from(colour);
                0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]
            };
            let (a, b) = (luminance(bg), luminance(ink));
            assert!(
                (a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5,
                "{scheme} {mode}: {bg:?} {ink:?}"
            );
            eprintln!("CALC_SCHEME {scheme} {mode} background={bg:?} text={ink:?}");
            if let Some(previous) = previous {
                assert_ne!(bg, previous);
            }
            previous = Some(bg);
            // Verify scene wiring and the real painted stroke, not just model roles.
            let mut painted = false;
            for _ in 0..6 {
                let output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(380., 560.),
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        view.show(ui);
                    },
                );
                painted |= output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
                        if rect.rect == view.geometry["ringclear"].shrink(0.5) && rect.stroke.color == border && rect.stroke.width == 2.));
                output.drop_without_applying_deltas();
            }
            assert!(painted, "missing accent border: {scheme} {mode}");
        }
    }
}

#[test]
fn keypad_edges_and_labels_clear_floors_in_all_twelve_palettes() {
    let mut view = layout_view();
    let ctx = egui::Context::default();
    let ratio = |a: egui::Color32, b: egui::Color32| {
        let luminance = |c: egui::Color32| {
            let c = egui::Rgba::from(c);
            0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    };
    for scheme in ["ocean", "crimson", "stone", "forest", "sunset", "mono"] {
        for mode in ["dark", "light"] {
            let theme = toolkit::Theme::for_context(design::DesignContext {
                scheme: design::Scheme::from_name(scheme).unwrap(),
                mode: design::Mode::from_name(mode).unwrap(),
                ..Default::default()
            });
            viu::appearance::install_theme(&ctx, &theme).unwrap();
            let colour = |role| viu::appearance::colour(&ctx, role).unwrap();
            let bg = colour("canvas");
            let edge = colour("control.border");
            let well = colour("control.well");
            let fill = bg.blend(well);
            let ink = colour("text");
            let hover_wash = colour("control.well.hover");
            let hover = bg.blend(hover_wash);
            let pressed = colour("accent_button");
            let pressed_ink = colour("accent_button_text");
            assert!(
                ratio(
                    colour("control.selected.ink"),
                    colour("control.selected.hover")
                ) >= 7.0,
                "{scheme}/{mode} highlight hover label"
            );
            // The equals key is an accent button, also under the pointer.
            assert!(
                ratio(pressed_ink, colour("accent_button_hover")) >= 4.5,
                "{scheme}/{mode} equals hover label"
            );
            eprintln!(
                "CALC_CONTRAST {scheme}/{mode} border={:.3} rest_before={:.3} rest={:.3} hover_before={:.3} hover={:.3} lit={:.3} hover_step={:.3}",
                ratio(edge, bg),
                ratio(ink, colour("card")),
                ratio(ink, fill),
                ratio(ink, colour("hover")),
                ratio(ink, hover),
                ratio(pressed_ink, pressed),
                ratio(fill, hover),
            );
            assert!(ratio(edge, bg) >= 1.5, "{scheme}/{mode} edge");
            assert!(ratio(ink, fill) >= 4.5, "{scheme}/{mode} label");
            assert!(ratio(ink, hover) >= 4.5, "{scheme}/{mode} hover label");
            assert!(
                ratio(pressed_ink, pressed) >= 4.5,
                "{scheme}/{mode} pressed label"
            );
            assert!(ratio(fill, hover) >= 1.1, "{scheme}/{mode} hover");
            assert_ne!(hover, pressed, "{scheme}/{mode} pressed");
            assert_eq!(
                view.model()["keys"]["7"]["border"],
                "design.control.outline"
            );
            assert_eq!(viu::appearance::colour(&ctx, "control.outline"), None);
            for _ in 0..4 {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(380., 560.),
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        view.show(ui);
                    },
                )
                .drop_without_applying_deltas();
            }
            let key = view.geometry["key-7"];
            for down in [false, true] {
                let mut events = vec![egui::Event::PointerMoved(key.center())];
                if down {
                    events.push(egui::Event::PointerButton {
                        pos: key.center(),
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                let output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(380., 560.),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        view.show(ui);
                    },
                );
                let expected = if down { well } else { hover_wash };
                assert!(output.shapes.iter().any(|s| matches!(&s.shape,egui::Shape::Rect(r) if r.rect == key && r.fill == expected)),"{scheme}/{mode} down={down}: missing native row fill");
                output.drop_without_applying_deltas();
            }
            ctx.run_ui(
                egui::RawInput {
                    events: vec![
                        egui::Event::PointerGone,
                        egui::Event::PointerButton {
                            pos: key.center(),
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            )
            .drop_without_applying_deltas();
        }
    }
}
