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
