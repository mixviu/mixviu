use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn take(path: &Path, fps: u32, frames: u64, complete: bool) {
    let mut writer = media_vfl::Writer::new(path.to_path_buf(), 32, 32, fps).unwrap();
    writer.origin(0).unwrap();
    for slot in 0..frames {
        writer
            .frame(media_vfl::Frame {
                slot,
                pixels: media_vfl::Pixels::Bgra([10, 80, 180, 255].repeat(32 * 32).into()),
            })
            .unwrap();
    }
    writer
        .finish(
            frames,
            0,
            0,
            (!complete).then(|| "window resized".into()),
            complete,
        )
        .unwrap();
}

fn probe(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_av"))
        .arg("probe")
        .arg(path)
        .arg("--json")
        .output()
        .unwrap()
}

fn render(dir: &Path, path: &str, slots: u64, interrupted: bool) -> Output {
    let mut segment = json!({"path":path,"from_slot":0,"to_slot":slots,"at_s":0});
    if interrupted {
        segment["interrupted"] = json!(true);
    }
    let timeline = json!({"version":1,"duration_s":slots as f64/30.0,
        "video":{"width":32,"height":32,"fps":30,"segments":[segment]},
        "encode":{"threads":1,"speed":10,"qp":100,"keyint_s":1,"chunks":1,"tile_cols":1,"tile_rows":1}});
    let file = dir.join("timeline.json");
    fs::write(&file, timeline.to_string()).unwrap();
    let out = dir.join("movie.webm");
    let result = Command::new(env!("CARGO_BIN_EXE_av"))
        .arg("render")
        .arg(file)
        .arg("--out")
        .arg(&out)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(out.exists(), result.status.success());
    if out.exists() {
        fs::remove_file(out).unwrap();
    }
    result
}

fn receipt(result: Output) -> Value {
    assert!(result.status.success(), "{:?}", result);
    serde_json::from_slice(&result.stdout).unwrap()
}

fn refused(result: Output, message: &str) {
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains(message), "{stderr}");
}

#[test]
fn complete_and_interrupted_takes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let complete = dir.join("complete.vfl");
    let failed = dir.join("failed.vfl.token.part");
    take(&complete, 30, 3, true);
    take(&failed, 30, 3, false);

    assert_eq!(
        receipt(probe(&complete)),
        json!({
            "width":32,"height":32,"fps":30,"frames":3,"complete":true,"error":null
        })
    );
    let complete_render = receipt(render(dir, "complete.vfl", 3, false));
    assert_eq!(complete_render["frames_out"], 3);
    assert!(complete_render.get("interrupted_sources").is_none());

    assert_eq!(
        receipt(probe(&failed)),
        json!({
            "width":32,"height":32,"fps":30,"frames":3,"complete":false,"error":"window resized"
        })
    );
    let result = render(dir, "failed.vfl.token.part", 3, false);
    let hint: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(
        hint["hint"]["command"]
            .as_str()
            .unwrap()
            .contains("\"interrupted\": true")
    );
    refused(result, "segment_complete_30fps_required");
    let interrupted_render = receipt(render(dir, "failed.vfl.token.part", 3, true));
    assert_eq!(interrupted_render["frames_out"], 3);
    assert_eq!(
        interrupted_render["interrupted_sources"],
        json!(["failed.vfl.token.part"])
    );
}

#[test]
fn torn_take_uses_only_intact_frames() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let torn = dir.join("torn.vfl");
    take(&torn, 30, 3, false);
    let chunk = fs::OpenOptions::new()
        .write(true)
        .open(torn.join("chunk-000000.bin"))
        .unwrap();
    chunk.set_len(chunk.metadata().unwrap().len() - 1).unwrap();
    fs::remove_file(torn.join("chunk-000000.json")).unwrap();
    let sidecar = torn.join("frames.jsonl");
    let rows = fs::read_to_string(&sidecar).unwrap();
    fs::write(
        sidecar,
        rows.lines().take(2).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();

    assert_eq!(receipt(probe(&torn))["frames"], 2);
    assert_eq!(receipt(render(dir, "torn.vfl", 2, true))["frames_out"], 2);
    refused(render(dir, "torn.vfl", 3, true), "segment_trim_outside_vfl");
}

#[test]
fn empty_take_and_wrong_rate_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let empty = dir.join("empty.vfl");
    take(&empty, 30, 0, false);
    refused(probe(&empty), "The VFL take has no usable frames");
    refused(
        render(dir, "empty.vfl", 1, true),
        "The VFL take has no usable frames",
    );
    take(&dir.join("25fps.vfl"), 25, 3, false);
    refused(
        render(dir, "25fps.vfl", 3, true),
        "segment_complete_30fps_required",
    );
}
