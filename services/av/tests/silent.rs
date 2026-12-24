use serde_json::{Value, json};
use std::{fs, process::Command};
/// A timeline without audio sources renders video only, instead of being
/// refused as unmeasurable silence: the audio block may be omitted or empty.
#[test]
fn render_without_audio_sources_writes_video_only() {
    let root = tempfile::tempdir().unwrap();
    for (name, audio) in [
        ("omitted.webm", None),
        (
            "empty.webm",
            Some(
                json!({"sample_rate":48000,"channels":2,"sources":[],"master":{"integrated_lufs":-14,"true_peak_dbtp":-1}}),
            ),
        ),
        ("omitted.mp4", None),
    ] {
        let mut t = json!({"version":1,"duration_s":1,"video":{"width":32,"height":32,"fps":30,
            "segments":[{"solid":[200,40,10],"at_s":0,"duration_s":0.5},{"solid":"black","at_s":0.5,"duration_s":0.5}],
            "crossfades":[]},
            "encode":{"speed":10,"qp":100,"tile_cols":1,"tile_rows":1,"threads":1,"chunks":1,"keyint_s":60}});
        if let Some(a) = audio {
            t["audio"] = a;
        }
        let timeline = root.path().join(format!("{name}.json"));
        fs::write(&timeline, serde_json::to_vec(&t).unwrap()).unwrap();
        let out = root.path().join(name);
        let render = Command::new(env!("CARGO_BIN_EXE_av"))
            .arg("render")
            .arg(&timeline)
            .arg("--out")
            .arg(&out)
            .output()
            .unwrap();
        assert!(
            render.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&render.stderr)
        );
        let receipt: Value = serde_json::from_slice(&render.stdout).unwrap();
        assert_eq!(receipt["frames_out"], 30, "{name}");
        assert!(receipt["audio"].is_null(), "{name}");
        let probe = Command::new(env!("CARGO_BIN_EXE_av"))
            .arg("probe")
            .arg(&out)
            .output()
            .unwrap();
        assert!(probe.status.success(), "{name}");
        let probe: Value = serde_json::from_slice(&probe.stdout).unwrap();
        let tracks = probe["tracks"].as_array().unwrap();
        assert_eq!(tracks.len(), 1, "{name}: {probe}");
    }
}
