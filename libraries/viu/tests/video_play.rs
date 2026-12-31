// SPDX-License-Identifier: MIT OR Apache-2.0
#![cfg(feature = "test-support")]

use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

static PLAYBACK_LOCK: Mutex<()> = Mutex::new(());

fn lock_playback() -> std::sync::MutexGuard<'static, ()> {
    PLAYBACK_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
use viu::{
    runtime::{Program, Runtime, Services},
    video::play::{Videos, resolve_helper_beside, validate},
    view::SceneView,
};

const STUB_BIN: &str = env!("CARGO_BIN_EXE_viu-video-stub");

fn base_value(source: &str, token: u64) -> Value {
    json!({
        "source": source,
        "token": token,
        "autoplay": false,
        "fit": "fit",
        "colour": "design.base",
        "controls": false,
        "enabled": true,
        "empty_text": "No video",
    })
}

fn scene_source() -> &'static str {
    r#"---
scene: 1
name: video-test
citizen: video-test
---
```mix
root: {widget:"column", fill:true, children:["film"]}
film: {widget:"control", definition:{id:"film", kind:"video", label:"Video", initial:{source:"", token:0, autoplay:false, fit:"fit", colour:"design.base", controls:false, enabled:true, empty_text:"No video"}}, on_intent:"video.intent"}
```"#
}

fn write_script(dir: &Path, name: &str, body: Value) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body.to_string()).unwrap();
    path
}

fn pid_alive(pid: u32) -> bool {
    // SAFETY: kill(pid, 0) checks process existence without sending a signal.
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

fn pump_scene(
    ctx: &egui::Context,
    view: &mut SceneView,
    input: egui::RawInput,
) -> Vec<viu::view::Event> {
    let mut events = Vec::new();
    let output = ctx.run_ui(input, |ui| {
        events = view.show(ui);
    });
    output.drop_without_applying_deltas();
    events
}

fn pump_until(
    ctx: &egui::Context,
    view: &mut SceneView,
    timeout: Duration,
    mut pred: impl FnMut(&[viu::view::Event]) -> bool,
) -> Vec<viu::view::Event> {
    let deadline = Instant::now() + timeout;
    let mut all = Vec::new();
    loop {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            ..Default::default()
        };
        all.extend(pump_scene(ctx, view, input));
        if pred(&all) {
            return all;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for video events; got {all:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn make_videos() -> (Videos, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    let videos = Videos::with_wake(Arc::new(move || {
        w.fetch_add(1, Ordering::AcqRel);
    }));
    videos.set_helper(PathBuf::from(STUB_BIN), Vec::new());
    videos.set_ready_timeout(Duration::from_millis(400));
    (videos, wakes)
}

#[test]
fn value_validation_checks_every_field_once_and_names_what_is_allowed() {
    assert!(validate(&base_value("/home/user/clip.webm", 7)).is_ok());
    assert!(validate(&base_value("", 0)).is_ok());
    let mut null_src = base_value("", 0);
    null_src["source"] = Value::Null;
    assert!(validate(&null_src).is_ok());
    let mut rgb = base_value("/home/user/clip.webm", 1);
    rgb["colour"] = json!([10, 20, 30]);
    assert!(validate(&rgb).is_ok());

    let err = validate(&json!("not-an-object")).unwrap_err();
    assert!(
        err.contains("source") && err.contains("empty_text"),
        "{err}"
    );

    let mut extra = base_value("", 0);
    extra["bogus"] = json!(true);
    let err = validate(&extra).unwrap_err();
    assert!(err.contains("bogus") && err.contains("source"), "{err}");

    let cases: [(&str, Value, &str); 8] = [
        ("source", json!("relative/clip.webm"), "absolute"),
        ("token", json!(-1), "whole number"),
        ("autoplay", json!("yes"), "boolean"),
        ("fit", json!("zoom"), "fill, fit, centre, tile, stretch"),
        ("colour", json!("design.unknown"), "design.base"),
        ("controls", json!(1), "boolean"),
        ("enabled", json!("true"), "boolean"),
        ("empty_text", json!(42), "string"),
    ];
    for (field, bad, expected_hint) in cases {
        let mut candidate = base_value("/home/user/clip.webm", 1);
        candidate[field] = bad;
        let err = validate(&candidate).unwrap_err();
        assert!(
            err.contains(expected_hint),
            "field {field}: expected '{expected_hint}' in '{err}'"
        );
    }
}

#[test]
fn helper_lookup_uses_sibling_only_and_missing_helper_reports_error_once() {
    let dir = tempfile::tempdir().unwrap();
    let fake_exe = dir.path().join("bin").join("viu");
    assert_eq!(
        resolve_helper_beside(&fake_exe),
        Some(dir.path().join("bin").join("av-play"))
    );

    let (videos, _) = make_videos();
    videos.set_helper(dir.path().join("missing-av-play"), Vec::new());
    let ctx = egui::Context::default();
    let mut view = SceneView::with_model(
        scene_source(),
        json!({"values": {"film": base_value("/home/user/clip.webm", 1)}}),
    )
    .unwrap();
    view.set_videos(videos.clone());
    let events = pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "error")
    });
    let errors: Vec<_> = events
        .iter()
        .filter(|e| e.body["action"] == "error")
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].body["value"]["hint"]
            .as_str()
            .unwrap()
            .contains("av-play")
    );
    // Subsequent frames must not repeat the error event.
    let more = pump_scene(
        &ctx,
        &mut view,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            ..Default::default()
        },
    );
    assert!(more.is_empty(), "{more:?}");
    videos.shutdown();
}

#[test]
fn a_window_frame_does_not_end_the_player_in_its_content() {
    let _guard = lock_playback();
    let dir = tempfile::tempdir().unwrap();
    let clip = write_script(
        dir.path(),
        "framed.json",
        json!({
            "mode": "normal",
            "width": 64,
            "height": 48,
            "duration_ms": 2000,
            "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
        }),
    );
    let (videos, _) = make_videos();
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    let mut film = base_value(clip.to_str().unwrap(), 1);
    film["autoplay"] = json!(true);
    let mut view = viu::gold_frame::mount(
        scene_source(),
        json!({
            "values": {"film": film},
            "frame": {"icon": "icon:monitor", "groups": {
                "gold-menu": {"preferred":200,"minimum":100,"align":"left","order":1,"shrink":1},
                "gold-title": {"preferred":100,"minimum":0,"align":"center","order":2,"shrink":1},
                "gold-toolbar": {"preferred":100,"minimum":0,"align":"right","order":3,"shrink":1},
                "gold-captions": {"preferred":"window.captions","minimum":"window.captions","align":"window.captions","order":4,"shrink":null}
            }}
        }),
    )
    .unwrap();
    view.set_videos(videos.clone());

    pump_until(&ctx, &mut view, Duration::from_secs(3), |_| {
        videos.helper_pid("film").is_some()
    });
    let pid = videos.helper_pid("film");
    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    assert_eq!(
        videos.helper_pid("film"),
        pid,
        "one player for the whole time"
    );
    videos.shutdown();
}

#[test]
fn source_or_token_restarts_other_fields_do_not_and_close_reaps_helper() {
    let _guard = lock_playback();
    let dir = tempfile::tempdir().unwrap();
    let clip_a = write_script(
        dir.path(),
        "a.json",
        json!({
            "mode": "normal",
            "width": 64,
            "height": 48,
            "duration_ms": 2000,
            "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
        }),
    );
    let clip_b = write_script(
        dir.path(),
        "b.json",
        json!({
            "mode": "normal",
            "width": 64,
            "height": 48,
            "duration_ms": 3000,
            "frames": [{"pts_ns": 0, "y": 200, "u": 128, "v": 128}],
        }),
    );
    let (videos, _) = make_videos();
    let ctx = egui::Context::default();
    let mut val = base_value(clip_a.to_str().unwrap(), 1);
    val["autoplay"] = json!(true);
    let mut view = SceneView::with_model(scene_source(), json!({"values": {"film": val}})).unwrap();
    view.set_videos(videos.clone());

    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    let pid1 = videos.helper_pid("film").expect("helper pid");
    assert!(pid_alive(pid1));

    // Changing fit, colour, controls, enabled, empty_text, autoplay must NOT restart.
    val["fit"] = json!("fill");
    val["colour"] = json!([12, 34, 56]);
    val["controls"] = json!(true);
    val["enabled"] = json!(false);
    val["empty_text"] = json!("Changed");
    val["autoplay"] = json!(false);
    view.apply_model(json!({"values": {"film": val}})).unwrap();
    pump_scene(
        &ctx,
        &mut view,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            ..Default::default()
        },
    );
    assert_eq!(videos.helper_pid("film"), Some(pid1));
    assert!(pid_alive(pid1));

    // Changing token restarts the helper and terminates the old one.
    val["token"] = json!(2);
    view.apply_model(json!({"values": {"film": val}})).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "ready")
    });
    let pid2 = videos.helper_pid("film").expect("restarted pid");
    assert_ne!(pid1, pid2);
    assert!(wait_pid_gone(pid1, Duration::from_secs(2)));

    // Changing source while playing ends old helper and starts new one.
    videos.call("play", "film", &Value::Null).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    val["source"] = json!(clip_b.to_str().unwrap());
    view.apply_model(json!({"values": {"film": val}})).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "ready")
    });
    let pid3 = videos.helper_pid("film").expect("source-changed pid");
    assert_ne!(pid2, pid3);
    assert!(wait_pid_gone(pid2, Duration::from_secs(2)));
    assert_eq!(videos.state_of("film")["duration_ms"], 3000);

    // Closing the window while playing leaves no helper process behind.
    videos.call("play", "film", &Value::Null).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    videos.shutdown();
    assert!(wait_pid_gone(pid3, Duration::from_secs(2)));
}

#[test]
fn removing_control_ends_helper_and_at_most_one_player_per_window() {
    let dir = tempfile::tempdir().unwrap();
    let clip = write_script(
        dir.path(),
        "one.json",
        json!({"mode": "normal", "width": 64, "height": 48, "duration_ms": 2000}),
    );
    let two_scene = r#"---
scene: 1
name: two-video
citizen: two-video
---
```mix
root: {widget:"column", fill:true, children:["first","second"]}
first: {widget:"control", hidden:"= $model.hide_first ?? false", definition:{id:"first", kind:"video", label:"First", initial:{source:"", token:0, autoplay:false, fit:"fit", colour:"design.base", controls:false, enabled:true, empty_text:""}}, on_intent:"video.intent"}
second: {widget:"control", hidden:"= $model.hide_second ?? true", definition:{id:"second", kind:"video", label:"Second", initial:{source:"", token:0, autoplay:false, fit:"fit", colour:"design.base", controls:false, enabled:true, empty_text:""}}, on_intent:"video.intent"}
```"#;
    let (videos, _) = make_videos();
    let ctx = egui::Context::default();
    let v = base_value(clip.to_str().unwrap(), 1);
    let mut view = SceneView::with_model(
        two_scene,
        json!({"hide_first": false, "hide_second": false, "values": {"first": v, "second": v}}),
    )
    .unwrap();
    view.set_videos(videos.clone());
    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter()
            .any(|e| e.body["id"] == "first" && e.body["action"] == "ready")
    });
    let pid1 = videos.helper_pid("first").unwrap();
    assert!(videos.helper_pid("second").is_none());

    // Hiding/removing the first control ends its helper.
    view.apply_model(
        json!({"hide_first": true, "hide_second": true, "values": {"first": v, "second": v}}),
    )
    .unwrap();
    pump_scene(
        &ctx,
        &mut view,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            ..Default::default()
        },
    );
    assert!(wait_pid_gone(pid1, Duration::from_secs(2)));
    videos.shutdown();
}

#[test]
fn viu_video_actions_events_refusals_and_cross_window_pause_other() {
    let _guard = lock_playback();
    let dir = tempfile::tempdir().unwrap();
    let cmd_log = dir.path().join("commands.jsonl");
    let clip = write_script(
        dir.path(),
        "play.json",
        json!({
            "mode": "normal",
            "width": 64,
            "height": 48,
            "duration_ms": 4000,
            "fps": 30.0,
            "has_sound": true,
            "sound_status": "unavailable",
            "sound_message": "No sound: PipeWire is not running",
            "frames": [
                {"pts_ns": 0, "y": 81, "u": 90, "v": 240},
                {"pts_ns": 33000000, "y": 145, "u": 54, "v": 34}
            ],
            "command_log": cmd_log.to_str().unwrap(),
        }),
    );

    let (videos_a, _) = make_videos();
    let (videos_b, _) = make_videos();
    let ctx_a = egui::Context::default();
    let ctx_b = egui::Context::default();
    let val = base_value(clip.to_str().unwrap(), 1);
    let mut view_a =
        SceneView::with_model(scene_source(), json!({"values": {"film": val}})).unwrap();
    view_a.set_videos(videos_a.clone());
    let mut view_b =
        SceneView::with_model(scene_source(), json!({"values": {"film": val}})).unwrap();
    view_b.set_videos(videos_b.clone());

    let ev_a = pump_until(&ctx_a, &mut view_a, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "ready")
            && ev.iter().any(|e| e.body["action"] == "sound")
    });
    assert!(ev_a.iter().any(|e| e.body["action"] == "ready"
        && e.body["value"]["position_ms"] == 0
        && e.body["value"]["width"] == 64));
    assert!(
        ev_a.iter()
            .any(|e| e.body["action"] == "sound" && e.body["value"]["status"] == "unavailable")
    );
    pump_until(&ctx_b, &mut view_b, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "ready")
    });

    // Host function refusals name valid actions/options.
    let err = videos_a.call("rewind", "film", &Value::Null).unwrap_err();
    assert!(
        err.contains("play, pause, seek, step, volume, mute, state"),
        "{err}"
    );
    assert!(videos_a.call("play", "film", &json!({"extra": 1})).is_err());
    assert!(videos_a.call("seek", "film", &json!({"ms": -5})).is_err());
    assert!(
        videos_a
            .call("seek", "film", &json!({"ms": 10, "mode": "fast"}))
            .unwrap_err()
            .contains("auto, exact, keyframe")
    );
    assert!(
        videos_a
            .call("step", "film", &json!({"frames": 0}))
            .is_err()
    );
    assert!(
        videos_a
            .call("volume", "film", &json!({"level": 1.5}))
            .is_err()
    );
    assert!(
        videos_a
            .call("mute", "film", &json!({"on": "yes"}))
            .is_err()
    );

    // Volume & mute work via viu_video and reflect in state.
    videos_a
        .call("volume", "film", &json!({"level": 0.4}))
        .unwrap();
    videos_a.call("mute", "film", &json!({"on": true})).unwrap();
    let st = videos_a.state_of("film");
    assert!((st["volume"].as_f64().unwrap() - 0.4).abs() < 0.01);
    assert_eq!(st["muted"], true);
    videos_a
        .call("mute", "film", &json!({"on": false}))
        .unwrap();

    // Play in window A; step refused while playing.
    videos_a.call("play", "film", &Value::Null).unwrap();
    pump_until(&ctx_a, &mut view_a, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    assert!(
        videos_a
            .call("step", "film", &json!({"frames": 1}))
            .unwrap_err()
            .contains("paused")
    );

    // Starting to play in window B pauses window A with reason "other".
    videos_b.call("play", "film", &Value::Null).unwrap();
    pump_until(&ctx_b, &mut view_b, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    let paused_a = pump_until(&ctx_a, &mut view_a, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "paused")
    });
    assert!(
        paused_a
            .iter()
            .any(|e| e.body["action"] == "paused" && e.body["value"]["reason"] == "other")
    );

    // Pause B (user), seek A (auto & keyframe), step A.
    videos_b.call("pause", "film", &Value::Null).unwrap();
    let paused_b = pump_until(&ctx_b, &mut view_b, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "paused")
    });
    assert!(paused_b.iter().any(|e| e.body["value"]["reason"] == "user"));

    videos_a
        .call("seek", "film", &json!({"ms": 1200, "mode": "keyframe"}))
        .unwrap();
    let seek_ev = pump_until(&ctx_a, &mut view_a, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "seeked")
    });
    assert!(seek_ev.iter().any(|e| e.body["action"] == "seeking"));
    assert!(seek_ev.iter().any(|e| e.body["action"] == "seeked"
        && e.body["value"]["position_ms"] == 1200
        && e.body["value"]["exact"] == false));
    assert_eq!(videos_a.state_of("film")["position_ms"], 1200);

    videos_a
        .call("step", "film", &json!({"frames": 1}))
        .unwrap();
    let step_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < step_deadline && videos_a.state_of("film")["position_ms"] == 1200 {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(videos_a.state_of("film")["position_ms"], 1233);

    // Verify Mix runtime calls viu_video("state", "film") directly.
    let mut rt = Runtime::with_services(
        8,
        Arc::new(|| {}),
        None,
        Services {
            videos: Some(videos_a.clone()),
            ..Default::default()
        },
    );
    rt.load(Program {
        path: dir.path().join("check.mix"),
        source: r#"
on check
  $s = viu_video("state", "film")
  reply(0, json_encode($s))
end
"#
        .into(),
        scene: "check".into(),
        citizen: "check".into(),
    })
    .unwrap();
    let load_deadline = Instant::now() + Duration::from_secs(3);
    while rt.try_completion().is_none() && Instant::now() < load_deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    rt.event("check".into(), json!({})).unwrap();
    let done = loop {
        if let Some(c) = rt.try_completion() {
            break c;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let reply = done.reply.unwrap().body;
    assert_eq!(reply["position_ms"], 1233);
    assert_eq!(reply["width"], 64);

    // Check ended event.
    let end_clip = write_script(
        dir.path(),
        "end.json",
        json!({"mode": "normal", "width": 64, "height": 48, "duration_ms": 500, "end_on_play": true}),
    );
    let mut end_val = base_value(end_clip.to_str().unwrap(), 9);
    end_val["autoplay"] = json!(true);
    view_b
        .apply_model(json!({"values": {"film": end_val}}))
        .unwrap();
    let ended = pump_until(&ctx_b, &mut view_b, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "ended")
    });
    assert!(
        ended
            .iter()
            .any(|e| e.body["action"] == "ended" && e.body["value"]["position_ms"] == 500)
    );

    videos_a.shutdown();
    videos_b.shutdown();
}

#[test]
fn hidden_pauses_with_reason_hidden_and_resumes_only_if_automatic() {
    let _guard = lock_playback();
    let dir = tempfile::tempdir().unwrap();
    let clip = write_script(
        dir.path(),
        "vis.json",
        json!({"mode": "normal", "width": 64, "height": 48, "duration_ms": 4000}),
    );
    let (videos, _) = make_videos();
    let ctx = egui::Context::default();
    let mut val = base_value(clip.to_str().unwrap(), 1);
    val["autoplay"] = json!(true);
    let mut view = SceneView::with_model(scene_source(), json!({"values": {"film": val}})).unwrap();
    view.set_videos(videos.clone());
    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });

    let viewport = ctx.viewport_id();
    let set_hidden = |hidden: bool| {
        ctx.data_mut(|d| {
            toolkit::decorations::set_window_hidden(d, viewport, hidden);
        });
    };

    // Window becomes hidden -> automatic pause (reason: hidden).
    set_hidden(true);
    let paused = pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "paused")
    });
    assert!(paused.iter().any(|e| e.body["value"]["reason"] == "hidden"));

    // Window becomes visible -> auto-resumes.
    set_hidden(false);
    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });

    // Manual pause, then hide + show -> must NOT resume.
    videos.call("pause", "film", &Value::Null).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter()
            .any(|e| e.body["action"] == "paused" && e.body["value"]["reason"] == "user")
    });
    set_hidden(true);
    let _ = pump_scene(
        &ctx,
        &mut view,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            ..Default::default()
        },
    );
    std::thread::sleep(Duration::from_millis(50));
    set_hidden(false);
    let _ = pump_scene(
        &ctx,
        &mut view,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            ..Default::default()
        },
    );
    std::thread::sleep(Duration::from_millis(100));
    let events = pump_scene(
        &ctx,
        &mut view,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            ..Default::default()
        },
    );
    assert!(
        !events.iter().any(|e| e.body["action"] == "playing"),
        "manual pause must not auto-resume: {events:?}"
    );
    assert_eq!(videos.state_of("film")["phase"], "paused");
    videos.shutdown();
}

#[test]
fn stub_errors_emit_once_keep_last_picture_never_block_paint_and_play_retries() {
    let _guard = lock_playback();
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        (
            "exit",
            json!({
                "mode": "exit",
                "after_first_frame": true,
                "width": 32,
                "height": 32,
                "frames": [{"pts_ns": 0, "y": 180, "u": 128, "v": 128}],
            }),
            "",
        ),
        (
            "rubbish",
            json!({
                "mode": "rubbish",
                "after_first_frame": true,
                "width": 32,
                "height": 32,
                "frames": [{"pts_ns": 0, "y": 180, "u": 128, "v": 128}],
            }),
            "unreadable",
        ),
        (
            "wrong_version",
            json!({"mode": "normal", "version": 99, "width": 32, "height": 32}),
            "version",
        ),
        (
            "hang_ready",
            json!({"mode": "hang_ready", "width": 32, "height": 32}),
            "ready",
        ),
        (
            "pipewire_missing",
            json!({"mode": "pipewire_missing"}),
            "pipewire",
        ),
    ];

    for (name, spec, expected_text) in cases {
        let clip = write_script(dir.path(), &format!("{name}.json"), spec);
        let (videos, _) = make_videos();
        let ctx = egui::Context::default();
        // Warm up egui font initialisation once before measuring helper launch latency.
        ctx.run_ui(Default::default(), |_| {})
            .drop_without_applying_deltas();
        let mut view = SceneView::with_model(
            scene_source(),
            json!({"values": {"film": base_value(clip.to_str().unwrap(), 1)}}),
        )
        .unwrap();
        view.set_videos(videos.clone());

        let t0 = Instant::now();
        let _ = pump_scene(
            &ctx,
            &mut view,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 240.0),
                )),
                ..Default::default()
            },
        );
        assert!(
            t0.elapsed() < Duration::from_millis(150),
            "{name}: paint thread blocked for {:?}",
            t0.elapsed()
        );

        let events = pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
            ev.iter().any(|e| e.body["action"] == "error")
        });
        let errors: Vec<_> = events
            .iter()
            .filter(|e| e.body["action"] == "error")
            .collect();
        assert_eq!(errors.len(), 1, "{name}: expected 1 error, got {errors:?}");
        let msg = errors[0].body["value"]["message"].as_str().unwrap();
        let hint = errors[0].body["value"]["hint"].as_str().unwrap();
        assert!(!msg.is_empty() && !hint.is_empty(), "{name}: {errors:?}");
        if !expected_text.is_empty() {
            assert!(
                msg.to_ascii_lowercase().contains(expected_text)
                    || hint.to_ascii_lowercase().contains(expected_text),
                "{name}: expected '{expected_text}' in msg='{msg}' hint='{hint}'"
            );
        }
        // Verify last picture kept when a frame arrived before failure.
        if name == "exit" || name == "rubbish" {
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(320.0, 240.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let _ = view.show(ui);
                },
            );
            let has_callback = output
                .shapes
                .iter()
                .any(|s| matches!(s.shape, egui::Shape::Callback(_)));
            output.drop_without_applying_deltas();
            assert!(
                has_callback,
                "{name}: last picture was not kept after error"
            );
        }
        videos.shutdown();
    }

    // Retry on viu_video("play", ...).
    let marker = dir.path().join("retried.flag");
    let retry_clip = write_script(
        dir.path(),
        "retry.json",
        json!({
            "mode": "fail_once",
            "retry_marker": marker.to_str().unwrap(),
            "width": 32,
            "height": 32,
            "duration_ms": 1000,
        }),
    );
    let (videos, _) = make_videos();
    let ctx = egui::Context::default();
    let mut view = SceneView::with_model(
        scene_source(),
        json!({"values": {"film": base_value(retry_clip.to_str().unwrap(), 1)}}),
    )
    .unwrap();
    view.set_videos(videos.clone());
    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "error")
    });
    assert_eq!(videos.state_of("film")["phase"], "error");
    videos.call("play", "film", &Value::Null).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    assert_eq!(videos.state_of("film")["phase"], "playing");
    videos.shutdown();
}

#[test]
fn gestures_and_transport_bar_emit_intents_without_acting_locally() {
    let dir = tempfile::tempdir().unwrap();
    let clip = write_script(
        dir.path(),
        "bar.json",
        json!({
            "mode": "normal",
            "width": 64,
            "height": 48,
            "duration_ms": 10000,
            "frames": [{"pts_ns": 0, "y": 120, "u": 128, "v": 128}],
        }),
    );
    let (videos, _) = make_videos();
    let ctx = egui::Context::default();
    let mut val = base_value(clip.to_str().unwrap(), 1);
    val["controls"] = json!(true);
    let mut view = SceneView::with_model(scene_source(), json!({"values": {"film": val}})).unwrap();
    view.set_videos(videos.clone());

    pump_until(&ctx, &mut view, Duration::from_secs(3), |ev| {
        ev.iter().any(|e| e.body["action"] == "ready")
    });
    assert!(view.geometry.contains_key("film.play"));
    assert!(view.geometry.contains_key("film.seek"));
    assert!(view.geometry.contains_key("film.mute"));
    for part in ["film.play", "film.seek", "film.mute"] {
        assert!(
            view.geometry["film"].contains_rect(view.geometry[part]),
            "{part} {:?} is cut off by {:?}",
            view.geometry[part],
            view.geometry["film"]
        );
    }

    // Click on play button -> emits "toggle", does NOT start playing by itself.
    let play_center = view.geometry["film.play"].center();
    let click_at = |ctx: &egui::Context, view: &mut SceneView, pos: egui::Pos2| {
        let mut collected = Vec::new();
        for pressed in [true, false] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 480.0),
                )),
                events: vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            };
            collected.extend(pump_scene(ctx, view, input));
        }
        collected
    };

    let ev = click_at(&ctx, &mut view, play_center);
    assert!(
        ev.iter().any(|e| e.body["action"] == "toggle"),
        "expected toggle intent from play button: {ev:?}"
    );
    assert_eq!(
        videos.state_of("film")["phase"],
        "ready",
        "control must not act on toggle itself"
    );

    // Click on mute button -> emits "mute", does NOT mute by itself.
    let mute_center = view.geometry["film.mute"].center();
    let ev = click_at(&ctx, &mut view, mute_center);
    assert!(
        ev.iter()
            .any(|e| e.body["action"] == "mute" && e.body["value"]["on"] == true),
        "expected mute intent: {ev:?}"
    );
    assert_eq!(videos.state_of("film")["muted"], false);

    // Click on scrubber -> emits "seek", does NOT seek by itself.
    let seek_rect = view.geometry["film.seek"];
    let seek_pos = egui::pos2(seek_rect.center().x, seek_rect.center().y);
    let ev = click_at(&ctx, &mut view, seek_pos);
    assert!(
        ev.iter()
            .any(|e| e.body["action"] == "seek" && e.body["value"]["ms"].as_u64().unwrap() > 0),
        "expected seek intent from scrubber: {ev:?}"
    );
    assert_eq!(videos.state_of("film")["position_ms"], 0);

    // Click on picture -> emits "toggle" without acting locally.
    let pic_pos = egui::pos2(100.0, 100.0);
    let ev = click_at(&ctx, &mut view, pic_pos);
    assert!(
        ev.iter().any(|e| e.body["action"] == "toggle"),
        "expected toggle intent from picture click: {ev:?}"
    );
    assert_eq!(videos.state_of("film")["phase"], "ready");

    // Double click on picture -> emits "fullscreen".
    let mut dbl_events = Vec::new();
    for t in [1.0_f64, 1.05, 1.1, 1.15] {
        let pressed = t == 1.0 || t == 1.1;
        let input = egui::RawInput {
            time: Some(t),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            events: vec![
                egui::Event::PointerMoved(pic_pos),
                egui::Event::PointerButton {
                    pos: pic_pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        dbl_events.extend(pump_scene(&ctx, &mut view, input));
    }
    assert!(
        dbl_events.iter().any(|e| e.body["action"] == "fullscreen"),
        "expected fullscreen intent from double click: {dbl_events:?}"
    );

    videos.shutdown();
}

#[test]
fn video_quad_all_four_turns_wide_and_tall_in_fit_and_fill() {
    use viu::raster_fit::Fit;
    use viu::video::{VideoQuad, video_quad};

    // Pre-rotation display size is 200x100 (2:1).
    // Hand-worked expectations for wide (400x100) and tall (100x400) areas in Fit and Fill.
    let wide = [400.0, 100.0];
    let tall = [100.0, 400.0];

    let fit_cases: [(u8, [f32; 2], VideoQuad); 8] = [
        // Wide area (400x100), Fit:
        (
            0,
            wide,
            VideoQuad {
                min: [100.0, 0.0],
                max: [300.0, 100.0],
                uv: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            },
        ),
        (
            1,
            wide,
            VideoQuad {
                min: [175.0, 0.0],
                max: [225.0, 100.0],
                uv: [[0.0, 1.0], [0.0, 0.0], [1.0, 1.0], [1.0, 0.0]],
            },
        ),
        (
            2,
            wide,
            VideoQuad {
                min: [100.0, 0.0],
                max: [300.0, 100.0],
                uv: [[1.0, 1.0], [0.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
            },
        ),
        (
            3,
            wide,
            VideoQuad {
                min: [175.0, 0.0],
                max: [225.0, 100.0],
                uv: [[1.0, 0.0], [1.0, 1.0], [0.0, 0.0], [0.0, 1.0]],
            },
        ),
        // Tall area (100x400), Fit:
        (
            0,
            tall,
            VideoQuad {
                min: [0.0, 175.0],
                max: [100.0, 225.0],
                uv: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            },
        ),
        (
            1,
            tall,
            VideoQuad {
                min: [0.0, 100.0],
                max: [100.0, 300.0],
                uv: [[0.0, 1.0], [0.0, 0.0], [1.0, 1.0], [1.0, 0.0]],
            },
        ),
        (
            2,
            tall,
            VideoQuad {
                min: [0.0, 175.0],
                max: [100.0, 225.0],
                uv: [[1.0, 1.0], [0.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
            },
        ),
        (
            3,
            tall,
            VideoQuad {
                min: [0.0, 100.0],
                max: [100.0, 300.0],
                uv: [[1.0, 0.0], [1.0, 1.0], [0.0, 0.0], [0.0, 1.0]],
            },
        ),
    ];
    for (rot, area, expected) in fit_cases {
        assert_eq!(
            video_quad([200, 100], rot, area, 1.0, Fit::Fit),
            expected,
            "Fit rot={rot} area={area:?}"
        );
    }

    let fill_cases: [(u8, [f32; 2], VideoQuad); 8] = [
        // Wide area (400x100), Fill:
        (
            0,
            wide,
            VideoQuad {
                min: [0.0, 0.0],
                max: [400.0, 100.0],
                uv: [[0.0, 0.25], [1.0, 0.25], [0.0, 0.75], [1.0, 0.75]],
            },
        ),
        (
            1,
            wide,
            VideoQuad {
                min: [0.0, 0.0],
                max: [400.0, 100.0],
                uv: [[0.4375, 1.0], [0.4375, 0.0], [0.5625, 1.0], [0.5625, 0.0]],
            },
        ),
        (
            2,
            wide,
            VideoQuad {
                min: [0.0, 0.0],
                max: [400.0, 100.0],
                uv: [[1.0, 0.75], [0.0, 0.75], [1.0, 0.25], [0.0, 0.25]],
            },
        ),
        (
            3,
            wide,
            VideoQuad {
                min: [0.0, 0.0],
                max: [400.0, 100.0],
                uv: [[0.5625, 0.0], [0.5625, 1.0], [0.4375, 0.0], [0.4375, 1.0]],
            },
        ),
        // Tall area (100x400), Fill:
        (
            0,
            tall,
            VideoQuad {
                min: [0.0, 0.0],
                max: [100.0, 400.0],
                uv: [[0.4375, 0.0], [0.5625, 0.0], [0.4375, 1.0], [0.5625, 1.0]],
            },
        ),
        (
            1,
            tall,
            VideoQuad {
                min: [0.0, 0.0],
                max: [100.0, 400.0],
                uv: [[0.0, 0.75], [0.0, 0.25], [1.0, 0.75], [1.0, 0.25]],
            },
        ),
        (
            2,
            tall,
            VideoQuad {
                min: [0.0, 0.0],
                max: [100.0, 400.0],
                uv: [[0.5625, 1.0], [0.4375, 1.0], [0.5625, 0.0], [0.4375, 0.0]],
            },
        ),
        (
            3,
            tall,
            VideoQuad {
                min: [0.0, 0.0],
                max: [100.0, 400.0],
                uv: [[1.0, 0.25], [1.0, 0.75], [0.0, 0.25], [0.0, 0.75]],
            },
        ),
    ];
    for (rot, area, expected) in fill_cases {
        assert_eq!(
            video_quad([200, 100], rot, area, 1.0, Fit::Fill),
            expected,
            "Fill rot={rot} area={area:?}"
        );
    }
}

#[test]
fn gpu_rotates_four_corner_picture_and_letterboxes_turned_shape() {
    use egui_kittest::Harness;
    use egui_kittest::wgpu::{WgpuTestRenderer, create_render_state, default_wgpu_setup};

    let _guard = lock_playback();
    let dir = tempfile::tempdir().unwrap();

    // BT.709 full-range YUV triples for four unmistakable corner colours:
    // TL = Red, TR = Green, BL = Blue, BR = Yellow.
    const RED: [u8; 3] = [54, 99, 255];
    const GREEN: [u8; 3] = [182, 30, 12];
    const BLUE: [u8; 3] = [18, 255, 116];
    const YELLOW: [u8; 3] = [237, 0, 140];
    const BG: [u8; 3] = [16, 32, 64];

    fn close_rgb(got: [u8; 4], want: [u8; 3], label: &str) {
        for c in 0..3 {
            assert!(
                got[c].abs_diff(want[c]) <= 12,
                "{label}: got {got:?}, want {want:?}"
            );
        }
        assert_eq!(got[3], 255, "{label}: opaque alpha");
    }

    const RGB_RED: [u8; 3] = [255, 0, 0];
    const RGB_GREEN: [u8; 3] = [0, 255, 0];
    const RGB_BLUE: [u8; 3] = [0, 0, 255];
    const RGB_YELLOW: [u8; 3] = [255, 255, 0];

    let state = create_render_state(
        default_wgpu_setup(),
        egui_wgpu::RendererOptions::PREDICTABLE,
    );
    state
        .renderer
        .write()
        .callback_resources
        .insert(state.target_format);

    let (videos, _) = make_videos();
    let view = Arc::new(Mutex::new(
        SceneView::with_model(
            scene_source(),
            json!({"values": {"film": base_value("", 0)}}),
        )
        .unwrap(),
    ));
    view.lock().unwrap().set_videos(videos.clone());

    let ui_view = view.clone();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(128.0, 128.0))
        .with_pixels_per_point(1.0)
        .renderer(WgpuTestRenderer::from_render_state(state))
        .build_ui(move |ui| {
            let full = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(128.0, 128.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(full), |ui| {
                let _ = ui_view.lock().unwrap().show(ui);
            });
        });

    // Cases: (name, coded_w, coded_h, display_w, display_h, rot, expected_shown, expected_corners [TL, TR, BL, BR], vertical_bars)
    let cases = [
        (
            "rot0",
            64u32,
            32u32,
            64u32,
            32u32,
            0u8,
            (64u32, 32u32),
            [RGB_RED, RGB_GREEN, RGB_BLUE, RGB_YELLOW],
            false,
        ),
        (
            "rot1_90cw",
            64,
            32,
            64,
            32,
            1,
            (32, 64),
            [RGB_BLUE, RGB_RED, RGB_YELLOW, RGB_GREEN],
            true,
        ),
        (
            "rot2_180",
            64,
            32,
            64,
            32,
            2,
            (64, 32),
            [RGB_YELLOW, RGB_BLUE, RGB_GREEN, RGB_RED],
            false,
        ),
        (
            "rot3_270cw",
            64,
            32,
            64,
            32,
            3,
            (32, 64),
            [RGB_GREEN, RGB_YELLOW, RGB_RED, RGB_BLUE],
            true,
        ),
        // Anamorphic square coded 64x64 with 2:1 display shape 128x64 rotated 90 CW -> 64x128 pillarboxed.
        (
            "anamorphic_rot1",
            64,
            64,
            128,
            64,
            1,
            (64, 128),
            [RGB_BLUE, RGB_RED, RGB_YELLOW, RGB_GREEN],
            true,
        ),
    ];

    for (idx, (name, cw, ch, dw, dh, rot, shown, corners, vertical_bars)) in
        cases.into_iter().enumerate()
    {
        let clip = write_script(
            dir.path(),
            &format!("{name}.json"),
            json!({
                "mode": "normal",
                "width": cw,
                "height": ch,
                "display_width": dw,
                "display_height": dh,
                "rotation": rot,
                "duration_ms": 2000,
                "frames": [{
                    "pts_ns": 0,
                    "quadrants": [RED, GREEN, BLUE, YELLOW],
                    "colour": {"primaries": 1, "transfer": 1, "matrix": 1, "full_range": true}
                }],
            }),
        );
        let mut val = base_value(clip.to_str().unwrap(), (idx + 1) as u64);
        val["colour"] = json!([BG[0], BG[1], BG[2]]);
        view.lock()
            .unwrap()
            .apply_model(json!({"values": {"film": val}}))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            harness.step();
            let st = videos.state_of("film");
            if st["phase"] == "ready" && st["width"] == shown.0 && st["height"] == shown.1 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{name}: timed out waiting for ready state; got {st}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // Render until the first frame has been copied from shm and painted on the GPU.
        let mut image = None;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            harness.step();
            let img = harness.render().expect("offscreen wgpu render");
            let probe = img.get_pixel(48, 48).0;
            if probe[0].abs_diff(BG[0]) > 20
                || probe[1].abs_diff(BG[1]) > 20
                || probe[2].abs_diff(BG[2]) > 20
            {
                image = Some(img);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let img = image.unwrap_or_else(|| panic!("{name}: GPU never painted video pixels"));

        if vertical_bars {
            // Pillarbox: picture spans x in [32..96], y in [0..128].
            close_rgb(img.get_pixel(16, 64).0, BG, &format!("{name} left bar"));
            close_rgb(img.get_pixel(112, 64).0, BG, &format!("{name} right bar"));
            close_rgb(img.get_pixel(48, 32).0, corners[0], &format!("{name} TL"));
            close_rgb(img.get_pixel(80, 32).0, corners[1], &format!("{name} TR"));
            close_rgb(img.get_pixel(48, 96).0, corners[2], &format!("{name} BL"));
            close_rgb(img.get_pixel(80, 96).0, corners[3], &format!("{name} BR"));
        } else {
            // Letterbox: picture spans x in [0..128], y in [32..96].
            close_rgb(img.get_pixel(64, 16).0, BG, &format!("{name} top bar"));
            close_rgb(img.get_pixel(64, 112).0, BG, &format!("{name} bottom bar"));
            close_rgb(img.get_pixel(32, 48).0, corners[0], &format!("{name} TL"));
            close_rgb(img.get_pixel(96, 48).0, corners[1], &format!("{name} TR"));
            close_rgb(img.get_pixel(32, 80).0, corners[2], &format!("{name} BL"));
            close_rgb(img.get_pixel(96, 80).0, corners[3], &format!("{name} BR"));
        }
    }

    videos.shutdown();
}
