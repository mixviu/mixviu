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
            "viewer",
            command,
            &Default::default(),
            &args.to_string(),
            Duration::from_secs(8),
        )
        .await
        .unwrap();
    (rc, serde_json::from_str(&body).unwrap_or(json!(body)))
}
async fn capture(c: &NodedClient, name: &str) -> image::RgbaImage {
    let (rc, body) = call(c, "viu.capture", json!({"name":name})).await;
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
async fn close(c: &NodedClient, app: &mut Owned) {
    assert_eq!(call(c, "viu.quit", json!({})).await.0, 0);
    let start = Instant::now();
    loop {
        if let Some(status) = app.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "launcher/host did not close"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Let broker withdrawal settle before exercising the next fresh launch.
    tokio::time::sleep(Duration::from_millis(150)).await;
}

#[test]
#[ignore = "explicit CBC native acceptance: build mix, mixd, viu and viud backend-headless first"]
fn launcher_png_and_error_pages_reach_the_real_window_host() {
    let bin = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned();
    for name in ["mix", "mixd", "viu", "viud"] {
        assert!(bin.join(name).is_file(), "build {name} first");
    }
    let broker = test_broker::Broker::start();
    let root = tempfile::tempdir().unwrap();
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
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
    let log = std::fs::File::create(&log_path).unwrap();
    let command = |name: &str| {
        let mut c = Command::new(bin.join(name));
        c.env("HOME", root.path())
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
    let bad_bundle = root.path().join("bad/apps/viewer");
    std::fs::create_dir_all(&bad_bundle).unwrap();
    for entry in std::fs::read_dir(workspace.join("apps/viewer")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            std::fs::copy(entry.path(), bad_bundle.join(entry.file_name())).unwrap();
        }
    }
    let frame = root.path().join("bad/libraries/viu/mix");
    std::fs::create_dir_all(&frame).unwrap();
    std::fs::copy(
        workspace.join("libraries/viu/mix/gold-frame.mix"),
        frame.join("gold-frame.mix"),
    )
    .unwrap();
    let source = std::fs::read_to_string(bad_bundle.join("app.mix")).unwrap();
    assert!(source.contains("$m.appearance={}"));
    std::fs::write(
        bad_bundle.join("app.mix"),
        source.replace("$m.appearance={}", "$m.appearance=[]"),
    )
    .unwrap();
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
        for scenario in ["png", "missing", "design"] {
            let mut launch = command("mix");
            launch.arg(if scenario == "design" {
                bad_bundle.join("viewer.mix")
            } else {
                workspace.join("apps/viewer/viewer.mix")
            });
            launch.arg(if scenario == "missing" {
                root.path().join("absent.png")
            } else {
                png.clone()
            });
            let mut app = spawn(launch);
            let start = Instant::now();
            let state = loop {
                if let Ok((0, body, _)) = c
                    .call_with_headers_raw_within(
                        "viewer",
                        "viu.state",
                        &Default::default(),
                        "{}",
                        Duration::from_secs(1),
                    )
                    .await
                {
                    let state: Value = serde_json::from_str(&body).unwrap();
                    if (scenario == "design"
                        && state["error"]
                            .as_str()
                            .unwrap_or("")
                            .contains("design context must be an object"))
                        || (scenario != "design" && state["ready"] == true)
                    {
                        break state;
                    }
                }
                assert!(
                    start.elapsed() < Duration::from_secs(30),
                    "{scenario}: {}",
                    std::fs::read_to_string(&log_path).unwrap()
                );
                tokio::time::sleep(Duration::from_millis(30)).await;
            };
            if scenario == "design" {
                assert_eq!(state["ready"], false, "invalid model must remain refused");
                themed(&capture(c, "bad-design.png").await);
            } else {
                let start = Instant::now();
                let state = loop {
                    let (rc, state) = call(c, "viewer.state", json!({})).await;
                    assert_eq!(rc, 0, "{state}");
                    if state["busy"] == false {
                        break state;
                    }
                    assert!(start.elapsed() < Duration::from_secs(20));
                    tokio::time::sleep(Duration::from_millis(20)).await;
                };
                if scenario == "png" {
                    assert_eq!(state["image"]["original_size"], json!([64, 64]));
                    let image = capture(c, "image.png").await;
                    for colour in colours {
                        assert!(
                            image
                                .pixels()
                                .filter(|p| p.0.iter().zip(colour).all(|(a, b)| a.abs_diff(b) < 5))
                                .count()
                                > 1000,
                            "decoded PNG quadrant missing from native GPU readback"
                        );
                    }
                } else {
                    assert!(state["image"].is_null());
                    assert!(!state["message"].as_str().unwrap().is_empty());
                    themed(&capture(c, "unreadable.png").await);
                }
            }
            close(c, &mut app).await;
        }
        caller.client().close().await;
    });
}
