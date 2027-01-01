// SPDX-License-Identifier: MIT OR Apache-2.0
//! User entry point, real Wayland host, Bus, asynchronous decode and GPU readback.
use bus::native_client::{NodedClient, UnixConnectOutcome};
use serde_json::{Value, json};
use std::{
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Owned(Child);
struct Diagnostics(std::path::PathBuf);
impl Drop for Diagnostics {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("{}", std::fs::read_to_string(&self.0).unwrap_or_default());
        }
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        // Own the launcher and its child host even on an assertion failure.
        unsafe {
            libc::kill(-(self.0.id() as i32), libc::SIGKILL);
        }
        let _ = self.0.wait();
    }
}
fn spawn(mut command: Command) -> Owned {
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Owned(command.spawn().unwrap())
}
async fn call(c: &NodedClient, command: &str, args: Value) -> (u8, Value) {
    let (rc, body, _) = c
        .call_with_headers_raw_within(
            "files",
            command,
            &Default::default(),
            &args.to_string(),
            Duration::from_secs(20),
        )
        .await
        .unwrap_or_else(|error| panic!("{command} {args}: {error}"));
    (rc, serde_json::from_str(&body).unwrap_or(json!(body)))
}
async fn capture(c: &NodedClient, viewport: &str, name: &str) -> image::RgbaImage {
    let (rc, body) = call(
        c,
        "files.view.capture",
        json!({"name":name,"viewport":viewport}),
    )
    .await;
    assert_eq!(rc, 0, "capture: {body}");
    image::open(body["path"].as_str().unwrap())
        .unwrap()
        .into_rgba8()
}
fn themed(image: &image::RgbaImage) {
    let opaque = image
        .pixels()
        .filter(|p| p[3] == 255 && p[0] > 10 && p[1] > 10 && p[2] > 10)
        .count();
    assert!(
        opaque > (image.width() * image.height()) as usize / 2,
        "error page must paint an opaque themed surface, not a transparent/black window"
    );
}
#[test]
#[ignore = "explicit CBC native acceptance: build mix, mixd, viu and viud backend-headless first"]
fn dopus_provider_png_gif_and_thin_launcher() {
    let bin = test_binaries::profile_dir(env!("CARGO_MANIFEST_DIR"));
    for name in ["mix", "mixd", "viu", "viud"] {
        assert!(bin.join(name).is_file(), "build {name} first");
    }
    let broker = test_broker::Broker::start();
    let root = tempfile::tempdir().unwrap();
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // A private copy permits the previous real-launch failure to be injected
    // after the normal provider windows pass, without changing the checkout.
    let bundle = root.path().join("apps/dopus");
    std::fs::create_dir_all(bundle.join("viewer")).unwrap();
    for relative in ["", "viewer"] {
        for entry in std::fs::read_dir(workspace.join("apps/dopus").join(relative)).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), bundle.join(relative).join(entry.file_name())).unwrap();
            }
        }
    }
    std::os::unix::fs::symlink(workspace.join("libraries"), root.path().join("libraries")).unwrap();
    let user = unsafe { std::ffi::CStr::from_ptr((*libc::getpwuid(libc::geteuid())).pw_name) }
        .to_str()
        .unwrap();
    let config = root.path().join("node.conf.mix");
    std::fs::write(
        &config,
        format!(
            "noded: {{unix_socket:{},account:{}}}\n",
            json!(broker.endpoint),
            json!(user)
        ),
    )
    .unwrap();
    let prefix = root.path().join("prefix");
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    for name in ["mix", "mixd", "viu"] {
        std::os::unix::fs::symlink(bin.join(name), prefix.join("bin").join(name)).unwrap();
    }
    let log_path = root.path().join("native.log");
    let _diagnostics = Diagnostics(log_path.clone());
    let log = std::fs::File::create(&log_path).unwrap();
    let command = |name: &str| {
        let mut c = Command::new(bin.join(name));
        c.env("HOME", root.path())
            .env("RUST_BACKTRACE", "1")
            .env("XDG_RUNTIME_DIR", root.path())
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("XDG_STATE_HOME", root.path().join("state"))
            .env("XDG_CACHE_HOME", root.path().join("cache"))
            .env("MIX_PREFIX", &prefix)
            .env("MIX_VIU_EXE", bin.join("viu"))
            .env("MIX_NODED_URL", &broker.url)
            .env("MIX_BUS_SOCKET", &broker.endpoint)
            .env("MIX_NODE_CONFIG", &config)
            .env("MIX_BROKER_ACCOUNT", user)
            .env("MIX_RUN", root.path().join("run"))
            .env("MIX_ETC", root.path().join("etc"))
            .env("MIX_VAR", root.path().join("var"))
            .env("WAYLAND_DISPLAY", "wayland-viewer")
            .env("WINIT_UNIX_BACKEND", "wayland")
            .env_remove("MIX_SESSION_FD")
            .env_remove("MIX_VT")
            .env_remove("MIX_VIU_SERVICE")
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log.try_clone().unwrap());
        c
    };
    let mut defaults = model::environment::config::base::default_settings();
    defaults.priority = "inherited".into();
    let settings = root.path().join("settings.json");
    std::fs::write(&settings, serde_json::to_vec(&defaults).unwrap()).unwrap();
    let mut compositor = command("viud");
    compositor
        .args([
            "--headless",
            "--size",
            "1280x960",
            "--socket",
            "wayland-viewer",
            "--bus-service",
            "comp-viewer",
            "--config-file",
        ])
        .arg(settings);
    let _compositor = spawn(compositor);
    let start = Instant::now();
    while !root.path().join("wayland-viewer").exists() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{}",
            std::fs::read_to_string(&log_path).unwrap()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let png = root.path().join("quadrants.png");
    let colours = [
        [241, 29, 67, 255],
        [17, 211, 83, 255],
        [31, 61, 239, 255],
        [233, 197, 19, 255],
    ];
    image::RgbaImage::from_fn(64, 64, |x, y| {
        image::Rgba(colours[(x / 32 + 2 * (y / 32)) as usize])
    })
    .save(&png)
    .unwrap();
    let gif = root.path().join("animated.gif");
    let mut encoder = image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif).unwrap());
    encoder
        .set_repeat(image::codecs::gif::Repeat::Infinite)
        .unwrap();
    for colour in [colours[0], colours[1]] {
        encoder
            .encode_frame(image::Frame::from_parts(
                image::RgbaImage::from_pixel(64, 64, image::Rgba(colour)),
                0,
                0,
                image::Delay::from_numer_denom_ms(100, 1),
            ))
            .unwrap();
    }
    drop(encoder);
    let svg = root.path().join("diagonal.svg");
    std::fs::write(&svg, r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><rect width="32" height="32" fill="white"/><path d="M0 0 L32 32 H0Z" fill="black"/><text>omitted</text></svg>"#).unwrap();
    let external = root.path().join("external.svg");
    std::fs::write(&external, r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><image href="file:///etc/passwd"/></svg>"#).unwrap();
    let budget = root.path().join("budget.svg");
    std::fs::write(
        &budget,
        format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='32' height='32'>{}</svg>",
            "<rect/>".repeat(4097)
        ),
    )
    .unwrap();
    let mut provider = command("viu");
    provider
        .arg("run")
        .arg(&bundle)
        .arg("--choose-service")
        .arg("--noded-url")
        .arg(&broker.url);
    let mut provider = spawn(provider);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let UnixConnectOutcome::VerifiedUnix(caller) =
            NodedClient::connect_unix("", &broker.url, &broker.options(), None)
                .await
                .unwrap()
        else {
            panic!("verified ingress required")
        };
        let c = caller.client();
        let start = Instant::now();
        loop {
            if let Ok((0, _, _)) = c
                .call_with_headers_raw_within(
                    "files",
                    "files.choose.list",
                    &Default::default(),
                    "{}",
                    Duration::from_secs(1),
                )
                .await
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "{}",
                std::fs::read_to_string(&log_path).unwrap()
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        for (scenario, path) in [
            ("png", png.clone()),
            ("gif", gif.clone()),
            ("missing", root.path().join("absent.png")),
            ("svg", svg),
            ("external", external),
            ("budget", budget),
            ("design", png.clone()),
        ] {
            eprintln!("provider launch scenario: {scenario}");
            if scenario == "design" {
                let app = bundle.join("viewer/app.mix");
                let source = std::fs::read_to_string(&app).unwrap();
                assert!(source.contains("$m.appearance={}"));
                std::fs::write(app, source.replace("$m.appearance={}", "$m.appearance=[]"))
                    .unwrap();
            }
            let mut launch = command("mix");
            launch
                .arg(workspace.join("apps/viewer/viewer.mix"))
                .arg(path)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let output = launch.output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let opened: Value = serde_json::from_slice(&output.stdout).unwrap();
            let viewport = opened["viewport"].as_str().unwrap();
            let start = Instant::now();
            let state = loop {
                let (rc, state) = call(c, "files.view.state", json!({"viewport":viewport})).await;
                assert_eq!(rc, 0, "{state}");
                if (scenario == "design"
                    && state["error"]
                        .as_str()
                        .unwrap_or("")
                        .contains("design context must be an object"))
                    || (scenario != "design" && state["ready"] == true && state["busy"] == false)
                {
                    break state;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(30),
                    "{scenario}: {state} {}",
                    std::fs::read_to_string(&log_path).unwrap()
                );
                tokio::time::sleep(Duration::from_millis(30)).await;
            };
            if scenario == "design" {
                assert_eq!(
                    state["ready"], false,
                    "invalid design model remains refused"
                );
                themed(&capture(c, viewport, "bad-design.png").await);
            } else if ["missing", "external", "budget"].contains(&scenario) {
                assert!(state["image"].is_null());
                assert!(!state["message"].as_str().unwrap().is_empty());
                themed(&capture(c, viewport, &format!("{scenario}.png")).await);
            } else if scenario == "svg" {
                assert_eq!(state["image"]["format"], "SVG");
                assert_eq!(state["image"]["text_not_rendered"], true);
                let first = capture(c, viewport, "svg.png").await;
                assert!(
                    first
                        .pixels()
                        .filter(|p| p[0] < 5 && p[1] < 5 && p[2] < 5)
                        .count()
                        > 10000
                );
                assert_eq!(
                    call(
                        c,
                        "files.view.execute",
                        json!({"viewport":viewport,"id":"zoom","params":{"factor":4}})
                    )
                    .await
                    .0,
                    0
                );
                let zoomed = capture(c, viewport, "svg-zoom.png").await;
                let grey = zoomed
                    .enumerate_pixels()
                    .filter(|(x, y, p)| {
                        *x > 200
                            && *x < 800
                            && *y > 100
                            && *y < 500
                            && p[0] > 10
                            && p[0] < 245
                            && p[0] == p[1]
                            && p[1] == p[2]
                    })
                    .count();
                assert!(
                    grey < 1000,
                    "SVG diagonal was magnified from a small bitmap: {grey} grey pixels"
                );
            } else if scenario == "png" {
                assert_eq!(state["image"]["original_size"], json!([64, 64]));
                let image = capture(c, viewport, "png.png").await;
                for colour in colours {
                    assert!(
                        image
                            .pixels()
                            .filter(|p| p.0.iter().zip(colour).all(|(a, b)| a.abs_diff(b) < 5))
                            .count()
                            > 1000,
                        "PNG quadrant missing from provider GPU readback"
                    );
                }
                assert_eq!(
                    call(
                        c,
                        "files.view.execute",
                        json!({"viewport":viewport,"id":"fullscreen"})
                    )
                    .await
                    .0,
                    0
                );
                let (_, state) = call(c, "files.view.state", json!({"viewport":viewport})).await;
                assert_eq!(state["fullscreen"], true);
            } else {
                assert_eq!(state["image"]["frames"], 2);
                let mut seen = [false, false];
                let start = Instant::now();
                let mut i = 0;
                while !seen.iter().all(|v| *v) {
                    let image = capture(c, viewport, &format!("gif-{i}.png")).await;
                    i += 1;
                    for (n, colour) in [colours[0], colours[1]].iter().enumerate() {
                        if image
                            .pixels()
                            .filter(|p| p.0.iter().zip(colour).all(|(a, b)| a.abs_diff(*b) < 5))
                            .count()
                            > 1000
                        {
                            seen[n] = true;
                        }
                    }
                    assert!(
                        start.elapsed() < Duration::from_secs(8),
                        "GIF never painted both timed frames"
                    );
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
            }
            assert_eq!(
                call(c, "files.view.close", json!({"viewport":viewport}))
                    .await
                    .0,
                0
            );
            let start = Instant::now();
            loop {
                if call(c, "files.view.state", json!({"viewport":viewport}))
                    .await
                    .0
                    != 0
                {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "provider window did not close"
                );
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        }
        assert_eq!(call(c, "files.quit", json!({})).await.0, 0);
        let start = Instant::now();
        loop {
            if let Some(status) = provider.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "provider did not close"
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        caller.client().close().await;
    });
    let mut unavailable = command("mix");
    let output = unavailable
        .arg(workspace.join("apps/viewer/viewer.mix"))
        .arg(&png)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Dopus image provider is unavailable")
    );
}
#[path = "../../../tests/lib/binaries.rs"]
#[allow(dead_code)] // This target uses the shared profile lookup.
mod test_binaries;

#[cfg(feature = "test-support")]
mod provider_video {
    use mix::{BusHandler, MixResult, evaluator::BusFuture, value::Value as MixValue};
    use serde_json::{Value, json};
    use std::{
        path::{Path, PathBuf},
        rc::Rc,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    use viu::{app_host::ProviderWindow, bundle::Bundle};

    const STUB_BIN: &str = env!("CARGO_BIN_EXE_viu-video-stub");

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn viewer_bundle_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/dopus/viewer")
    }

    fn pid_alive(pid: u32) -> bool {
        // SAFETY: kill(pid, 0) checks existence without delivering a signal.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    fn wait_pid_gone(pid: u32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !pid_alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        !pid_alive(pid)
    }

    fn write_stub_clip(dir: &Path, name: &str, body: Value) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body.to_string()).unwrap();
        path
    }

    fn write_png(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        image::RgbaImage::from_pixel(16, 16, image::Rgba([20, 140, 220, 255]))
            .save(&path)
            .unwrap();
        path
    }

    fn draw_provider(ctx: &egui::Context, id: egui::ViewportId, win: &mut ProviderWindow) {
        draw_with(ctx, id, win, Vec::new());
    }

    fn draw_with(
        ctx: &egui::Context,
        id: egui::ViewportId,
        win: &mut ProviderWindow,
        events: Vec<egui::Event>,
    ) {
        let mut raw = egui::RawInput {
            viewport_id: id,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1040.0, 720.0),
            )),
            events,
            ..Default::default()
        };
        raw.viewports.insert(id, Default::default());
        win.raw_input(ctx, &mut raw);
        ctx.run_ui(raw, |ui| win.show(ui))
            .drop_without_applying_deltas();
    }

    fn wait_until(
        ctx: &egui::Context,
        id: egui::ViewportId,
        win: &mut ProviderWindow,
        timeout: Duration,
        label: &str,
        mut pred: impl FnMut(&mut ProviderWindow) -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        loop {
            draw_provider(ctx, id, win);
            if pred(win) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {label}; state={}",
                win.state()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn call_and_wait(
        ctx: &egui::Context,
        id: egui::ViewportId,
        win: &mut ProviderWindow,
        command: &str,
        args: Value,
    ) -> (u8, Value) {
        let mut rx = win.call_viewer(command, args);
        wait_until(ctx, id, win, Duration::from_secs(3), command, |_| {
            !rx.is_empty()
        });
        rx.try_recv().unwrap()
    }

    type PublishedEvents = Arc<Mutex<Vec<(String, Value)>>>;

    struct RecordingBus {
        published: PublishedEvents,
    }

    impl BusHandler for RecordingBus {
        fn send<'a>(
            &'a self,
            target: &'a str,
            command: &'a str,
            args: &'a MixValue,
        ) -> BusFuture<'a, MixResult<(i32, MixValue)>> {
            let published = self.published.clone();
            let target = target.to_owned();
            let command = command.to_owned();
            let args = args.clone();
            Box::pin(async move {
                if target == "noded"
                    && command == "topic.publish"
                    && let MixValue::Map(ref map) = args
                {
                    let topic = match map.get("name") {
                        Some(MixValue::String(s)) => s.clone(),
                        _ => String::new(),
                    };
                    let body = match map.get("body") {
                        Some(MixValue::String(s)) => {
                            let payload = s.split_once("\n---\n").map_or(s.as_str(), |(_, b)| b);
                            serde_json::from_str(payload.trim()).unwrap_or(json!(payload))
                        }
                        _ => Value::Null,
                    };
                    published.lock().unwrap().push((topic, body));
                }
                Ok((0, MixValue::String("{}".into())))
            })
        }
        fn emit<'a>(
            &'a self,
            _target: &'a str,
            _command: &'a str,
            _args: &'a MixValue,
        ) -> BusFuture<'a, MixResult<()>> {
            Box::pin(async { Ok(()) })
        }
        fn port_exists<'a>(&'a self, _target: &'a str) -> BusFuture<'a, MixResult<bool>> {
            Box::pin(async { Ok(true) })
        }
        fn next_incoming<'a>(&'a self) -> BusFuture<'a, Option<mix::evaluator::IncomingEvent>> {
            Box::pin(async { None })
        }
    }

    fn open_real_viewer(
        request: Value,
        host_meta: Option<Value>,
        published: Option<PublishedEvents>,
    ) -> (egui::Context, egui::ViewportId, ProviderWindow) {
        let mut args = vec![request.to_string()];
        if let Some(meta) = host_meta {
            args.push(meta.to_string());
        }
        let bundle = Bundle::load(&viewer_bundle_dir(), &args).unwrap();
        let ctx = egui::Context::default();
        viu::appearance::install(&ctx);
        let id = egui::ViewportId::from_hash_of(("viewer-native-video", request.to_string()));
        let win = if let Some(published) = published {
            let p1 = published.clone();
            let factory: viu::runtime::BackendFactory =
                Box::new(move || Rc::new(RecordingBus { published: p1 }));
            let maker: viu::runtime::BackendMaker = Arc::new(move || {
                let p2 = published.clone();
                Box::new(move || Rc::new(RecordingBus { published: p2 }))
            });
            ProviderWindow::new_with_bus(bundle, &ctx, id, Some((factory, maker)))
        } else {
            ProviderWindow::new(bundle, &ctx, id)
        };
        win.set_video_helper(PathBuf::from(STUB_BIN), Vec::new());
        win.set_video_ready_timeout(Duration::from_secs(2));
        (ctx, id, win)
    }

    #[test]
    fn viewer_direct_video_plays_media_moves_and_actions_match_kind() {
        let _guard = lock();
        assert_eq!(viu::input::key_name(egui::Key::Comma), "Comma");
        assert_eq!(viu::input::key_name(egui::Key::Period), "Period");
        assert_eq!(viu::input::key_name(egui::Key::Num0), "0");
        assert_eq!(viu::input::key_name(egui::Key::Space), "Space");
        assert_eq!(viu::input::key_name(egui::Key::PageUp), "PageUp");
        assert_eq!(viu::input::key_name(egui::Key::PageDown), "PageDown");

        let dir = tempfile::tempdir().unwrap();
        let clip = write_stub_clip(
            dir.path(),
            "clip.webm",
            json!({
                "mode": "normal",
                "width": 64,
                "height": 48,
                "duration_ms": 5000,
                "sound_status": "unavailable",
                "sound_message": "No sound: PipeWire is not running",
                "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
            }),
        );

        let (ctx, id, mut win) = open_real_viewer(json!({"path": clip}), None, None);
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "direct video playing",
            |w| {
                let s = w.state();
                s["ready"] == true
                    && s["kind"] == "video"
                    && s["media"]["phase"] == "playing"
                    && w.model()["viewer_state"]["media"]["phase"] == "playing"
            },
        );

        // Real window with title bar: Play/Pause takes the place of Fit and 1:1.
        let toolbar = win.model()["values"]["gold-toolbar"].as_array().unwrap();
        let bar_ids: Vec<_> = toolbar.iter().filter_map(|a| a["id"].as_str()).collect();
        assert_eq!(bar_ids, vec!["prev", "next", "toggle", "fullscreen"]);
        assert_eq!(toolbar[2]["icon"], "pause");

        // Quiet no-sound note in status line while video keeps playing.
        let status = win.model()["status_detail"].as_str().unwrap_or("");
        assert!(
            status.contains("No sound: PipeWire is not running"),
            "status_detail={status}"
        );

        // viewer.actions lists only video actions.
        let (rc, actions) = call_and_wait(&ctx, id, &mut win, "viewer.actions", json!({}));
        assert_eq!(rc, 0);
        let ids: Vec<_> = actions["actions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["id"].as_str())
            .collect();
        assert!(ids.contains(&"play") && ids.contains(&"seek") && ids.contains(&"mute"));
        assert!(!ids.contains(&"fit") && !ids.contains(&"actual") && !ids.contains(&"zoom"));

        // state.media.position_ms advances while playing (live shm read, no polling).
        let pos0 = win.state()["media"]["position_ms"].as_u64().unwrap();
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(3),
            "state.media.position_ms advances",
            |w| w.state()["media"]["position_ms"].as_u64().unwrap_or(0) > pos0,
        );

        // Invalid seek options are refused with the allowed options.
        let (rc, err) = call_and_wait(
            &ctx,
            id,
            &mut win,
            "viewer.execute",
            json!({"id": "seek", "params": {"ms": 100, "by_ms": 100}}),
        );
        assert_eq!(rc, 10, "{err}");
        assert!(err["message"].as_str().unwrap().contains("by_ms"));

        let pid = win.video_helper_pid("film").expect("helper pid");
        drop(win);
        assert!(wait_pid_gone(pid, Duration::from_secs(2)));
    }

    #[test]
    fn viewer_next_opens_video_paused_and_next_to_png_ends_helper() {
        let _guard = lock();
        let dir = tempfile::tempdir().unwrap();
        let first_png = write_png(dir.path(), "01-first.png");
        let _clip = write_stub_clip(
            dir.path(),
            "02-clip.webm",
            json!({
                "mode": "normal",
                "width": 64,
                "height": 48,
                "duration_ms": 4000,
                "frames": [{"pts_ns": 0, "y": 120, "u": 128, "v": 128}],
            }),
        );
        let _last_png = write_png(dir.path(), "03-last.png");

        let (ctx, id, mut win) = open_real_viewer(json!({"path": first_png}), None, None);
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "initial PNG ready",
            |w| {
                let s = w.state();
                s["ready"] == true && s["busy"] == false && !s["image"].is_null()
            },
        );
        assert!(win.state()["media"].is_null());
        let (rc, actions) = call_and_wait(&ctx, id, &mut win, "viewer.actions", json!({}));
        assert_eq!(rc, 0);
        let ids: Vec<_> = actions["actions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["id"].as_str())
            .collect();
        assert!(ids.contains(&"fit") && !ids.contains(&"play"));

        // Navigate via "next" into the WebM video: must open paused (phase == ready).
        let (rc, _) = call_and_wait(
            &ctx,
            id,
            &mut win,
            "viewer.execute",
            json!({"id": "next", "params": {}}),
        );
        assert_eq!(rc, 0);
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "video reached by next is ready",
            |w| {
                let s = w.state();
                s["kind"] == "video" && s["media"]["phase"] == "ready"
            },
        );
        let pid = win.video_helper_pid("film").expect("video helper pid");
        assert!(pid_alive(pid));
        for _ in 0..5 {
            draw_provider(&ctx, id, &mut win);
        }
        assert_eq!(
            win.state()["media"]["phase"],
            "ready",
            "video reached by next must stay paused"
        );
        assert_eq!(win.model()["values"]["gold-toolbar"][2]["icon"], "play");

        // Navigate via "next" to a PNG: helper process must exit cleanly.
        let (rc, _) = call_and_wait(
            &ctx,
            id,
            &mut win,
            "viewer.execute",
            json!({"id": "next", "params": {}}),
        );
        assert_eq!(rc, 0);
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "next PNG ready",
            |w| {
                let s = w.state();
                s["kind"] == "image" && s["busy"] == false && !s["image"].is_null()
            },
        );
        assert!(win.state()["media"].is_null());
        assert!(
            wait_pid_gone(pid, Duration::from_secs(2)),
            "helper process must exit when switching from video to PNG"
        );
        assert!(win.video_helper_pid("film").is_none());
    }

    #[test]
    fn viewer_bar_clicks_finish_and_quick_jumps_add_up() {
        let _guard = lock();
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("cmds.jsonl");
        let clip = write_stub_clip(
            dir.path(),
            "long.webm",
            json!({
                "mode": "normal",
                "width": 64,
                "height": 48,
                "duration_ms": 60000,
                "hold_seeks": true,
                "command_log": log_path,
                "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
            }),
        );
        let (ctx, id, mut win) =
            open_real_viewer(json!({"path": clip, "autoplay": false}), None, None);
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "video is ready",
            |w| w.state()["media"]["phase"] == "ready",
        );

        let (rc, body) = call_and_wait(
            &ctx,
            id,
            &mut win,
            "viu.ui.click",
            json!({"id": "film.mute"}),
        );
        assert_eq!(rc, 0, "{body}");
        assert_eq!(win.state()["media"]["muted"], true);

        for _ in 0..3 {
            let (rc, body) = call_and_wait(
                &ctx,
                id,
                &mut win,
                "viewer.execute",
                json!({"id": "seek", "params": {"by_ms": 10000}}),
            );
            assert_eq!(rc, 0, "{body}");
        }
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(3),
            "three jumps of 10 s head for 0:30",
            |_| {
                std::fs::read_to_string(&log_path)
                    .unwrap_or_default()
                    .contains("\"ms\":30000")
            },
        );

        // A step during the seek is refused with the reason; the film goes on.
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(3),
            "the seek is under way",
            |w| w.state()["media"]["phase"] == "seeking",
        );
        let (rc, body) = call_and_wait(
            &ctx,
            id,
            &mut win,
            "viewer.execute",
            json!({"id": "step", "params": {"frames": -1}}),
        );
        assert_ne!(rc, 0, "{body}");
        assert!(body.to_string().contains("a seek is under way"), "{body}");
        assert_eq!(win.state()["media"]["phase"], "seeking");
    }

    #[test]
    fn a_held_step_key_runs_slowly_through_the_film() {
        let _guard = lock();
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("commands");
        let clip = write_stub_clip(
            dir.path(),
            "1.webm",
            json!({"mode": "normal", "width": 64, "height": 48, "duration_ms": 60000,
                   "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
                   "command_log": log.to_str().unwrap()}),
        );
        let (ctx, id, mut win) =
            open_real_viewer(json!({"path": clip, "autoplay": false}), None, None);
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "the film stands",
            |win| {
                matches!(
                    win.state()["media"]["phase"].as_str(),
                    Some("ready" | "paused")
                )
            },
        );
        // A keyboard repeats about every 30 ms; egui marks the later presses.
        let key = |pressed| egui::Event::Key {
            key: egui::Key::Period,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(1_200) {
            draw_with(&ctx, id, &mut win, vec![key(true)]);
            std::thread::sleep(Duration::from_millis(30));
        }
        draw_with(&ctx, id, &mut win, vec![key(false)]);
        let steps = || {
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .matches("\"frames\":1")
                .count()
        };
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(3),
            "more than one step",
            |_| steps() >= 4,
        );
        assert!(steps() <= 13, "{} steps in 1.2 s", steps());
    }

    #[test]
    fn a_list_counts_from_the_file_being_opened() {
        let _guard = lock();
        let dir = tempfile::tempdir().unwrap();
        let clip = json!({"mode": "normal", "width": 64, "height": 48, "duration_ms": 60000});
        let paths: Vec<_> = ["1.webm", "2.webm", "3.webm"]
            .iter()
            .map(|name| write_stub_clip(dir.path(), name, clip.clone()))
            .collect();
        let (ctx, id, mut win) = open_real_viewer(
            json!({"paths": paths, "index": 1, "autoplay": false}),
            None,
            None,
        );
        // Both answers come before the file has been read, or right after.
        let (rc, body) =
            call_and_wait(&ctx, id, &mut win, "viewer.execute", json!({"id": "pause"}));
        assert!(rc == 0 || body["error_code"] == "NOT_READY", "{body}");
        let (_, state) = call_and_wait(&ctx, id, &mut win, "viewer.state", json!({}));
        assert_eq!(state["index"], 1, "{state}");
        assert_eq!(state["files"].as_array().map(Vec::len), Some(3), "{state}");
        let (rc, _) = call_and_wait(&ctx, id, &mut win, "viewer.execute", json!({"id": "next"}));
        assert_eq!(rc, 0);
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "the third",
            |win| {
                let state = &win.model()["viewer_state"];
                state["index"] == 2 && state["kind"] == "video"
            },
        );
    }

    #[test]
    fn a_playing_film_says_it_stopped_when_replaced_or_closed() {
        let _guard = lock();
        let dir = tempfile::tempdir().unwrap();
        let script = json!({
            "mode": "normal",
            "width": 64,
            "height": 48,
            "duration_ms": 60000,
            "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
        });
        let first = write_stub_clip(dir.path(), "1.webm", script.clone());
        let second = write_stub_clip(dir.path(), "2.webm", script);
        let published = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let (ctx, id, mut win) = open_real_viewer(
            json!({"path": first}),
            Some(json!({"viewport": "view-5", "topic_prefix": "files.view"})),
            Some(published.clone()),
        );
        let heard = |topic: &str, file: &str, reason: Option<&str>| {
            published.lock().unwrap().iter().any(|(t, body)| {
                t == topic
                    && body["path"].as_str().is_some_and(|p| p.ends_with(file))
                    && reason.is_none_or(|r| body["reason"] == r)
            })
        };
        let secs = Duration::from_secs(4);
        wait_until(&ctx, id, &mut win, secs, "the first plays", |_| {
            heard("files.view.playing", "1.webm", None)
        });
        let (rc, body) = call_and_wait(
            &ctx,
            id,
            &mut win,
            "viewer.execute",
            json!({"id": "open", "params": {"path": second}}),
        );
        assert_eq!(rc, 0, "{body}");
        wait_until(&ctx, id, &mut win, secs, "the first has stopped", |_| {
            heard("files.view.paused", "1.webm", Some("replaced"))
        });
        wait_until(&ctx, id, &mut win, secs, "the second plays", |_| {
            heard("files.view.playing", "2.webm", None)
        });
        let (rc, _) = call_and_wait(&ctx, id, &mut win, "viewer.close", json!({}));
        assert_eq!(rc, 0);
        wait_until(&ctx, id, &mut win, secs, "the second has stopped", |_| {
            heard("files.view.paused", "2.webm", Some("closed"))
        });
    }

    #[test]
    fn viewer_ended_then_play_starts_from_zero() {
        let _guard = lock();
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("cmds.jsonl");
        let clip = write_stub_clip(
            dir.path(),
            "short.webm",
            json!({
                "mode": "normal",
                "width": 64,
                "height": 48,
                "duration_ms": 1500,
                "end_on_play": true,
                "command_log": log_path,
                "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
            }),
        );

        let published = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let (ctx, id, mut win) = open_real_viewer(
            json!({"path": clip}),
            Some(json!({"viewport": "view-2", "topic_prefix": "files.view"})),
            Some(published.clone()),
        );
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "video reaches ended",
            |w| {
                let s = w.state();
                s["kind"] == "video"
                    && s["media"]["phase"] == "ended"
                    && w.model()["viewer_state"]["media"]["phase"] == "ended"
            },
        );
        assert_eq!(win.state()["media"]["position_ms"], 1500);
        assert_eq!(win.model()["values"]["gold-toolbar"][2]["icon"], "play");
        // The model shows the phase as it is now, so another event can put
        // `ended` there before Viewer has handled the end itself.
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "the end is published",
            |_| {
                let events = published.lock().unwrap();
                events.iter().any(|(t, _)| t == "files.view.ended")
            },
        );
        // A second one would follow within a few frames.
        let until = Instant::now() + Duration::from_millis(300);
        let secs = Duration::from_secs(4);
        wait_until(&ctx, id, &mut win, secs, "a few more frames", |_| {
            Instant::now() >= until
        });
        assert_eq!(
            published
                .lock()
                .unwrap()
                .iter()
                .filter(|(t, _)| t == "files.view.ended")
                .count(),
            1,
            "ended edge published once"
        );

        let (rc, _) = call_and_wait(
            &ctx,
            id,
            &mut win,
            "viewer.execute",
            json!({"id": "play", "params": {}}),
        );
        assert_eq!(rc, 0);
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "play after ended restarts from 0",
            |w| {
                let s = w.state();
                s["media"]["phase"] == "playing"
                    && s["media"]["position_ms"].as_u64().unwrap_or(9999) < 1500
            },
        );
        let cmds = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            cmds.contains("\"cmd\":\"seek\"") && cmds.contains("\"ms\":0"),
            "expected seek to 0 before restarting play; cmds={cmds}"
        );
    }

    #[test]
    fn viewer_video_error_reaches_status_line_and_state() {
        let _guard = lock();
        let dir = tempfile::tempdir().unwrap();
        let clip = write_stub_clip(
            dir.path(),
            "bad.webm",
            json!({
                "mode": "refuse",
                "error_message": "WebM sound must use Opus",
                "error_hint": "ffmpeg -i /p/bad.webm -c:v libaom-av1 -c:a libopus /p/bad.webm.av1.webm && viewer /p/bad.webm.av1.webm",
            }),
        );

        let published = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let (ctx, id, mut win) = open_real_viewer(
            json!({"path": clip}),
            Some(json!({"viewport": "view-3", "topic_prefix": "files.view"})),
            Some(published.clone()),
        );
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "video error reaches status line and state",
            |w| {
                let s = w.state();
                s["kind"] == "video"
                    && s["media"]["phase"] == "error"
                    && w.model()["status_detail"]
                        .as_str()
                        .unwrap_or("")
                        .contains("WebM sound must use Opus")
            },
        );
        assert_eq!(
            published
                .lock()
                .unwrap()
                .iter()
                .filter(|(t, _)| t == "files.view.error")
                .count(),
            1,
            "error edge published once"
        );
        let status = win.model()["status_detail"].as_str().unwrap();
        assert!(status.contains("WebM sound must use Opus"), "{status}");
        assert!(status.contains("ffmpeg -i /p/bad.webm"), "{status}");
        let state = win.state();
        assert!(
            state["message"]
                .as_str()
                .unwrap()
                .contains("WebM sound must use Opus")
        );
        assert!(
            state["hint"]["command"]
                .as_str()
                .unwrap()
                .contains("ffmpeg -i /p/bad.webm")
        );
        assert_eq!(
            state["media"]["error"]["message"],
            "WebM sound must use Opus"
        );
    }

    #[test]
    fn viewer_files_view_options_and_bus_edges_once_each() {
        let _guard = lock();
        let dir = tempfile::tempdir().unwrap();
        let clip = write_stub_clip(
            dir.path(),
            "bus.webm",
            json!({
                "mode": "normal",
                "width": 64,
                "height": 48,
                "duration_ms": 5000,
                "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
            }),
        );

        let published = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let (ctx, id, mut win) = open_real_viewer(
            json!({"path": clip, "autoplay": false, "at_ms": 750}),
            Some(json!({"viewport": "view-1", "topic_prefix": "files.view"})),
            Some(published.clone()),
        );
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "at_ms seeked while paused",
            |w| {
                let s = w.state();
                s["kind"] == "video"
                    && s["media"]["position_ms"] == 750
                    && s["media"]["phase"] == "paused"
            },
        );

        let (rc, _) = call_and_wait(
            &ctx,
            id,
            &mut win,
            "viewer.execute",
            json!({"id": "play", "params": {}}),
        );
        assert_eq!(rc, 0);
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "playing edge published",
            |_| {
                published
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(t, _)| t == "files.view.playing")
            },
        );

        let (rc, _) = call_and_wait(
            &ctx,
            id,
            &mut win,
            "viewer.execute",
            json!({"id": "pause", "params": {}}),
        );
        assert_eq!(rc, 0);
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(4),
            "paused edge published after playing",
            |_| {
                published
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(t, _)| t == "files.view.paused")
                    .count()
                    >= 2
            },
        );

        let events = published.lock().unwrap().clone();
        assert_eq!(
            events
                .iter()
                .filter(|(t, _)| t == "files.view.playing")
                .count(),
            1,
            "playing must be published once per change: {events:?}"
        );
        let (_, playing_body) = events
            .iter()
            .find(|(t, _)| t == "files.view.playing")
            .unwrap();
        assert_eq!(playing_body["viewport"], "view-1");
        assert_eq!(playing_body["event"], "playing");
    }
}
