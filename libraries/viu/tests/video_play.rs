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
    video::play::{IdleInhibitor, IdleLease, Videos, resolve_helper_beside, validate},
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

#[derive(Default)]
struct CountingState {
    active: AtomicUsize,
    acquires: AtomicUsize,
    releases: AtomicUsize,
    peak_active: AtomicUsize,
}

#[derive(Clone, Default)]
struct CountingInhibitor {
    state: Arc<CountingState>,
}

impl CountingInhibitor {
    fn active(&self) -> usize {
        self.state.active.load(Ordering::Acquire)
    }
    fn acquires(&self) -> usize {
        self.state.acquires.load(Ordering::Acquire)
    }
    fn releases(&self) -> usize {
        self.state.releases.load(Ordering::Acquire)
    }
    fn peak_active(&self) -> usize {
        self.state.peak_active.load(Ordering::Acquire)
    }
}

struct CountingLease {
    state: Arc<CountingState>,
}

impl IdleLease for CountingLease {
    fn is_active(&self) -> bool {
        true
    }
}

impl Drop for CountingLease {
    fn drop(&mut self) {
        self.state.active.fetch_sub(1, Ordering::AcqRel);
        self.state.releases.fetch_add(1, Ordering::AcqRel);
    }
}

impl IdleInhibitor for CountingInhibitor {
    fn acquire(&self) -> Box<dyn IdleLease> {
        let now = self.state.active.fetch_add(1, Ordering::AcqRel) + 1;
        self.state.acquires.fetch_add(1, Ordering::AcqRel);
        self.state.peak_active.fetch_max(now, Ordering::AcqRel);
        Box::new(CountingLease {
            state: self.state.clone(),
        })
    }
}

#[test]
fn idle_inhibitor_held_while_playing_and_seeking_then_released_on_pause_end_error() {
    let _guard = lock_playback();
    let dir = tempfile::tempdir().unwrap();
    let seek_clip = write_script(
        dir.path(),
        "seek.json",
        json!({
            "mode": "normal",
            "width": 64,
            "height": 48,
            "duration_ms": 5000,
            "hold_seeks": true,
            "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
        }),
    );
    let end_clip = write_script(
        dir.path(),
        "end.json",
        json!({
            "mode": "normal",
            "width": 64,
            "height": 48,
            "duration_ms": 2000,
            "end_on_seek": true,
            "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
        }),
    );
    let err_clip = write_script(
        dir.path(),
        "err.json",
        json!({
            "mode": "normal",
            "width": 64,
            "height": 48,
            "duration_ms": 2000,
            "error_on_seek": true,
            "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
        }),
    );

    let counter = CountingInhibitor::default();
    let (videos, _) = make_videos();
    videos.set_inhibitor(Arc::new(counter.clone()));
    let ctx = egui::Context::default();
    let mut val = base_value(seek_clip.to_str().unwrap(), 1);
    let mut view = SceneView::with_model(scene_source(), json!({"values": {"film": val}})).unwrap();
    view.set_videos(videos.clone());

    // Ready (paused): not inhibited.
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "ready")
    });
    assert_eq!(counter.active(), 0);
    assert_eq!(videos.state_of("film")["screen_kept_on"], false);

    // Seeking while paused must NOT acquire an inhibitor.
    videos
        .call("seek", "film", &json!({"ms": 500, "mode": "exact"}))
        .unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "seeking")
    });
    assert_eq!(counter.active(), 0);
    assert_eq!(counter.acquires(), 0);
    assert_eq!(videos.state_of("film")["screen_kept_on"], false);

    // Play -> held.
    videos.call("play", "film", &Value::Null).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    assert_eq!(counter.active(), 1);
    assert_eq!(counter.acquires(), 1);
    assert_eq!(videos.state_of("film")["screen_kept_on"], true);

    // Seeking after playing keeps the same inhibitor without dropping it.
    videos
        .call("seek", "film", &json!({"ms": 1000, "mode": "exact"}))
        .unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "seeking")
    });
    assert_eq!(counter.active(), 1);
    assert_eq!(counter.acquires(), 1);
    assert_eq!(counter.releases(), 0);
    assert_eq!(videos.state_of("film")["screen_kept_on"], true);

    // Pause -> let go immediately.
    videos.call("pause", "film", &Value::Null).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "paused")
    });
    assert_eq!(counter.active(), 0);
    assert_eq!(counter.releases(), 1);
    assert_eq!(videos.state_of("film")["screen_kept_on"], false);

    // Playing -> ended: held while playing, let go at the end.
    val["source"] = json!(end_clip.to_str().unwrap());
    val["token"] = json!(2);
    val["autoplay"] = json!(true);
    view.apply_model(json!({"values": {"film": val}})).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    assert_eq!(counter.active(), 1);
    assert_eq!(videos.state_of("film")["screen_kept_on"], true);
    videos.call("seek", "film", &json!({"ms": 2000})).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "ended")
    });
    assert_eq!(counter.active(), 0);
    assert_eq!(videos.state_of("film")["screen_kept_on"], false);

    // Playing -> error: held while playing, let go on error.
    val["source"] = json!(err_clip.to_str().unwrap());
    val["token"] = json!(3);
    val["autoplay"] = json!(true);
    view.apply_model(json!({"values": {"film": val}})).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    assert_eq!(counter.active(), 1);
    assert_eq!(videos.state_of("film")["screen_kept_on"], true);
    videos.call("seek", "film", &json!({"ms": 500})).unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "error")
    });
    assert_eq!(counter.active(), 0);
    assert_eq!(videos.state_of("film")["screen_kept_on"], false);
    assert_eq!(counter.peak_active(), 1, "at most one inhibitor per window");

    videos.shutdown();
}

#[test]
fn idle_inhibitor_released_when_hidden_removed_or_window_closed() {
    let _guard = lock_playback();
    let dir = tempfile::tempdir().unwrap();
    let clip = write_script(
        dir.path(),
        "life.json",
        json!({
            "mode": "normal",
            "width": 64,
            "height": 48,
            "duration_ms": 5000,
            "frames": [{"pts_ns": 0, "y": 100, "u": 128, "v": 128}],
        }),
    );
    let toggle_scene = r#"---
scene: 1
name: video-toggle
citizen: video-toggle
---
```mix
root: {widget:"column", fill:true, children:["film"]}
film: {widget:"control", hidden:"= $model.hide_film ?? false", definition:{id:"film", kind:"video", label:"Video", initial:{source:"", token:0, autoplay:false, fit:"fit", colour:"design.base", controls:false, enabled:true, empty_text:"No video"}}, on_intent:"video.intent"}
```"#;

    let counter = CountingInhibitor::default();
    let (videos, _) = make_videos();
    videos.set_inhibitor(Arc::new(counter.clone()));
    let ctx = egui::Context::default();
    let mut val = base_value(clip.to_str().unwrap(), 1);
    val["autoplay"] = json!(true);
    let mut view = SceneView::with_model(
        toggle_scene,
        json!({"hide_film": false, "values": {"film": val}}),
    )
    .unwrap();
    view.set_videos(videos.clone());

    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    assert_eq!(counter.active(), 1);
    assert_eq!(videos.state_of("film")["screen_kept_on"], true);

    // Window hidden -> let go immediately, then auto-resume reacquires.
    let viewport = ctx.viewport_id();
    ctx.data_mut(|d| {
        toolkit::decorations::set_window_hidden(d, viewport, true);
    });
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter()
            .any(|e| e.body["action"] == "paused" && e.body["value"]["reason"] == "hidden")
    });
    assert_eq!(counter.active(), 0);
    assert_eq!(videos.state_of("film")["screen_kept_on"], false);

    ctx.data_mut(|d| {
        toolkit::decorations::set_window_hidden(d, viewport, false);
    });
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    assert_eq!(counter.active(), 1);
    assert_eq!(videos.state_of("film")["screen_kept_on"], true);

    // Control removed from scene -> let go synchronously on finish_frame.
    view.apply_model(json!({"hide_film": true, "values": {"film": val}}))
        .unwrap();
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
    assert_eq!(counter.active(), 0);
    assert_eq!(videos.state_of("film")["screen_kept_on"], false);

    // Re-add control, play again, then close the window (`shutdown`).
    val["token"] = json!(2);
    view.apply_model(json!({"hide_film": false, "values": {"film": val}}))
        .unwrap();
    pump_until(&ctx, &mut view, Duration::from_secs(2), |ev| {
        ev.iter().any(|e| e.body["action"] == "playing")
    });
    assert_eq!(counter.active(), 1);
    assert_eq!(videos.state_of("film")["screen_kept_on"], true);

    videos.shutdown();
    assert_eq!(counter.active(), 0);
    assert_eq!(videos.state_of("film")["screen_kept_on"], false);
    assert_eq!(counter.peak_active(), 1, "at most one inhibitor per window");
}
