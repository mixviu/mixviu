// SPDX-License-Identifier: MIT OR Apache-2.0
//! Headless capture proof for viu's `video` control: real compositor, real
//! `viu` GPU I420 upload path, and the wire-speaking stub helper.
use super::*;

struct Child(std::process::Child);
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn video_control_paints_stub_pictures_at_place_and_colour() {
    if !process::record_available() {
        return;
    }
    let bus = Bus::start("video-control-capture");
    let _settings = csd_corners::settings(&bus);
    fs::write(
        bus.root.join("etc/theme.conf.mix"),
        design::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    let mut process =
        process::spawn_native_size("video-control-capture", &bus.url, &bus.root, "800x600");
    process.extend_watchdog(Duration::from_secs(90));
    drop(connect(&mut process));
    bus.ready();

    // Stub script: 2:1 (160x80) video so `fit: "fit"` inside a square window
    // produces top/bottom letterbox bars in the background colour [16, 32, 64].
    // Frame 1: BT.709 full-range pure red (Y=54, U=99, V=255) -> ~[254, 0, 0].
    // Frame 2 (sent on Play): BT.709 limited-range pure green (Y=173, U=42, V=26) -> ~[0, 255, 1].
    let clip = process.root.join("stub-clip.json");
    fs::write(
        &clip,
        json!({
            "mode": "normal",
            "width": 160,
            "height": 80,
            "duration_ms": 4000,
            "fps": 30.0,
            "has_sound": false,
            "frames": [
                {
                    "pts_ns": 0,
                    "y": 54,
                    "u": 99,
                    "v": 255,
                    "colour": {"primaries": 1, "transfer": 1, "matrix": 1, "full_range": true}
                },
                {
                    "pts_ns": 33_000_000,
                    "y": 173,
                    "u": 42,
                    "v": 26,
                    "colour": {"primaries": 1, "transfer": 1, "matrix": 1, "full_range": false}
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let app_dir = process.root.join("video-proof-app");
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(
        app_dir.join("contract.json"),
        json!({
            "host": {
                "app": "videoproof",
                "app_id": "mix.videoproof",
                "behaviour": "app.mix",
                "commands": ["app.describe", "videoproof.play", "videoproof.state"],
                "service": "videoproof",
                "size": [400, 400],
                "title": "Video Proof",
                "window_app_id": "mix.videoproof"
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        app_dir.join("scene.mix"),
        r#"---
scene: 1
name: videoproof
citizen: videoproof
---
```mix
{root:{widget:"column",fill:true,children:["film"]},
film:{widget:"control",definition:{id:"film",kind:"video",label:"Video",initial:{source:"",token:0,autoplay:false,fit:"fit",colour:[16,32,64],controls:false,enabled:true,empty_text:"No video"}},on_intent:"videoproof.intent"}}
```"#,
    )
    .unwrap();
    let app_mix = format!(
        r#"-- host: viu
$ctx = viu_context()
$events = []
$model = {{values:{{film:{{source:{src},token:1,autoplay:false,fit:"fit",colour:[16,32,64],controls:false,enabled:true,empty_text:"No video"}}}}}}
send "viu-local" "scenes.model" body={{generation:$ctx.generation,value:$model}}
on videoproof.intent
  push($events, $event.args)
end
on videoproof.play
  viu_video("play", "film")
  reply(0, json_encode({{ok:true}}))
end
on videoproof.state
  reply(0, json_encode({{video:viu_video("state","film"),events:$events}}))
end
on app.describe
  reply(0, json_encode({{app:"videoproof"}}))
end
"#,
        src = json!(clip.to_str().unwrap())
    );
    fs::write(app_dir.join("app.mix"), app_mix).unwrap();

    let log = fs::File::create(process.root.join("viu-video-proof.log")).unwrap();
    let viu_bin = binary("viu");
    let mut cmd = Command::new(&viu_bin);
    cmd.arg("run")
        .arg(&app_dir)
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
        .env("MIX_TEST_AV_PLAY_EXE", &viu_bin)
        .env("MIX_TEST_AV_PLAY_ARG", "--test-video-stub")
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    let mut viu = Child(cmd.spawn().unwrap());

    let row = bus.window_for("mix.videoproof", &mut []);
    bus.call(
        "comp.window.place",
        place_args(
            &row,
            json!({"x": 100, "y": 80, "width": 400, "height": 400}),
        ),
    );
    bus.call("comp.window.focus", target(&row));
    let row = bus.window_for("mix.videoproof", &mut []);
    let wx = row["window_x"].as_f64().unwrap().round() as usize;
    let wy = row["window_y"].as_f64().unwrap().round() as usize;
    let ww = row["window_width"].as_f64().unwrap().round() as usize;
    let wh = row["window_height"].as_f64().unwrap().round() as usize;

    let close = |actual: &[u8], expected: [u8; 3]| -> bool {
        actual
            .iter()
            .zip(expected)
            .all(|(&a, e)| a.abs_diff(e) <= 12)
    };

    // Wait for first picture (BT.709 full-range red) in center and letterbox [16, 32, 64] at top/bottom.
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            viu.0.try_wait().unwrap().is_none(),
            "viu exited early: {}",
            fs::read_to_string(process.root.join("viu-video-proof.log")).unwrap_or_default()
        );
        let (w, _, pixels) = ppm(&bus, &process, "video-frame-1", None);
        let px = |x: usize, y: usize| &pixels[(y * w + x) * 3..][..3];
        let center = px(wx + ww / 2, wy + wh / 2);
        let top_bar = px(wx + ww / 2, wy + 20);
        let bottom_bar = px(wx + ww / 2, wy + wh - 20);
        if close(center, [254, 0, 0])
            && close(top_bar, [16, 32, 64])
            && close(bottom_bar, [16, 32, 64])
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "frame 1 mismatch: center={center:?}, top={top_bar:?}, bottom={bottom_bar:?}, row={row}; log={}",
            fs::read_to_string(process.root.join("viu-video-proof.log")).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(50));
    }

    // Trigger play via Bus -> stub sends second picture (BT.709 limited-range green).
    let play_out = helper(
        "call",
        &bus.root,
        &["videoproof.play", "{}", "videoproof"],
        Some(&bus.url),
    );
    let play_reply: Value = serde_json::from_slice(&play_out.stdout).unwrap();
    assert_eq!(play_reply["rc"], 0, "{play_reply}");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (w, _, pixels) = ppm(&bus, &process, "video-frame-2", None);
        let px = |x: usize, y: usize| &pixels[(y * w + x) * 3..][..3];
        let center = px(wx + ww / 2, wy + wh / 2);
        let top_bar = px(wx + ww / 2, wy + 20);
        if close(center, [0, 255, 0]) && close(top_bar, [16, 32, 64]) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "frame 2 mismatch: center={center:?}, top={top_bar:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}
