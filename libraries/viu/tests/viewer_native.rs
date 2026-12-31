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
    use serde_json::{Value, json};
    use std::{
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };
    use viu::{app_host::ProviderWindow, bundle::Bundle};

    const STUB_BIN: &str = env!("CARGO_BIN_EXE_viu-video-stub");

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

    fn draw_provider(ctx: &egui::Context, id: egui::ViewportId, win: &mut ProviderWindow) {
        let mut raw = egui::RawInput {
            viewport_id: id,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1040.0, 720.0),
            )),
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

    #[test]
    fn provider_window_has_video_player_and_viu_video_with_title_bar() {
        assert_eq!(viu::input::key_name(egui::Key::Comma), "Comma");
        assert_eq!(viu::input::key_name(egui::Key::Period), "Period");
        assert_eq!(viu::input::key_name(egui::Key::Num0), "0");
        assert_eq!(viu::input::key_name(egui::Key::Space), "Space");
        assert_eq!(viu::input::key_name(egui::Key::PageUp), "PageUp");
        assert_eq!(viu::input::key_name(egui::Key::PageDown), "PageDown");

        let dir = tempfile::tempdir().unwrap();
        let clip = write_stub_clip(
            dir.path(),
            "probe.webm",
            json!({
                "mode": "normal",
                "width": 64,
                "height": 48,
                "duration_ms": 2000,
                "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
            }),
        );
        let app_dir = dir.path().join("probe_app");
        std::fs::create_dir_all(&app_dir).unwrap();
        let gold_frame = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("mix/gold-frame.mix")
            .canonicalize()
            .unwrap();
        std::fs::write(
            app_dir.join("contract.json"),
            r#"{"host":{"app_id":"mix.viewer.probe","commands":["probe.state","probe.play"],"frame":"gold","service":"probe","size":[1040,720],"title":"Probe"}}"#,
        )
        .unwrap();
        std::fs::write(
            app_dir.join("scene.mix"),
            r#"---
scene: 1
name: probe-viewer
citizen: probe
---
```mix
{root:{widget:"column",children:["film"]},
film:{widget:"control",definition:{id:"film",kind:"video",label:"Video",initial:{source:"",token:0,autoplay:false,fit:"fit",colour:"design.base",controls:true,enabled:true,empty_text:""}},on_intent:"probe.intent"}}
```
"#,
        )
        .unwrap();
        std::fs::write(
            app_dir.join("app.mix"),
            format!(
                r#"-- lint: globals app_args
$frame=require("{}")
$ctx=viu_context()
$src=$app_args[0]
$last=""
fn publish_probe()
  $film={{source:$src,token:1,autoplay:false,fit:"fit",colour:"design.base",controls:true,enabled:true,empty_text:""}}
  $m=$frame.apply({{native_header:true,native_status:true,viewer_state:{{last:$last}},values:{{film:$film}}}},{{icon:"camera",title:"Probe",native_title:"Probe",menus:[],toolbar:[],status:{{left:"",right:[],icon:nil}}}})
  $m.appearance={{}};$m.theme_choice={{}}
  $m=delete($m,"window_settings")
  send "viu-local" "scenes.model" body={{generation:$ctx.generation,value:$m}}
end
publish_probe()
on probe.intent
  $last=$event.args.action
  publish_probe()
end
on probe.play
  viu_video("play","film")
  reply(0,json_encode(viu_video("state","film")))
end
on probe.state
  reply(0,json_encode(viu_video("state","film")))
end
"#,
                gold_frame.display()
            ),
        )
        .unwrap();

        let bundle = Bundle::load(&app_dir, &[clip.to_string_lossy().into_owned()]).unwrap();
        let ctx = egui::Context::default();
        viu::appearance::install(&ctx);
        let id = egui::ViewportId::from_hash_of("provider-video-probe");
        let mut win = ProviderWindow::new(bundle, &ctx, id);
        win.set_video_helper(PathBuf::from(STUB_BIN), Vec::new());
        win.set_video_ready_timeout(Duration::from_secs(2));

        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(3),
            "ready",
            |w| w.is_ready() && w.state()["last"] == "ready",
        );
        let pid = win.video_helper_pid("film").expect("stub helper pid");
        assert!(pid_alive(pid));

        let mut rx = win.call_viewer("probe.play", json!({}));
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(3),
            "playing via viu_video",
            |w| w.state()["last"] == "playing",
        );
        let (rc, body) = rx.try_recv().expect("probe.play reply");
        assert_eq!(rc, 0, "{body}");

        let mut state_rx = win.call_viewer("probe.state", json!({}));
        wait_until(
            &ctx,
            id,
            &mut win,
            Duration::from_secs(2),
            "probe.state reply",
            |_| !state_rx.is_empty(),
        );
        let (rc, media) = state_rx.try_recv().unwrap();
        assert_eq!(rc, 0);
        assert_eq!(media["phase"], "playing");
        assert_eq!(media["width"], 64);

        drop(win);
        assert!(wait_pid_gone(pid, Duration::from_secs(2)), "helper reaped on drop");
    }
}
