//! A render whose audio cannot be published must not pay for its video.
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn wav(path: &Path, samples: Vec<f64>) {
    media_audio::Audio::new(48000, 1, samples)
        .unwrap()
        .write_wav(
            fs::File::create(path).unwrap(),
            media_audio::WavFormat::Float32,
        )
        .unwrap();
}

fn tone(frames: usize) -> Vec<f64> {
    (0..frames)
        .map(|n| 0.1 * (n as f64 * 440.0 * std::f64::consts::TAU / 48000.0).sin())
        .collect()
}

fn timeline(sources: Value) -> Value {
    json!({"version":1,"duration_s":4,
        "video":{"width":32,"height":32,"fps":30,"segments":[
            {"solid":[10,80,180],"at_s":0,"duration_s":4}]},
        "audio":{"sample_rate":48000,"channels":2,"sources":sources,
            "master":{"integrated_lufs":-14,"true_peak_dbtp":-1}},
        "encode":{"speed":10,"qp":100,"tile_cols":1,"tile_rows":1,"threads":1,"chunks":1,"keyint_s":1}})
}

/// `--cpu 1` runs the audio before the video, so the outcome is not a race.
fn render(root: &Path, timeline: &Value, out: &str) -> Output {
    let path = root.join("timeline.json");
    fs::write(&path, serde_json::to_vec(timeline).unwrap()).unwrap();
    Command::new(env!("CARGO_BIN_EXE_av"))
        .arg("render")
        .arg(&path)
        .arg("--out")
        .arg(root.join(out))
        .args(["--cpu", "1", "--progress"])
        .output()
        .unwrap()
}

#[test]
fn a_bad_source_is_named_before_anything_is_encoded() {
    let root = tempfile::tempdir().unwrap();
    wav(&root.path().join("tone.wav"), tone(4 * 48000));
    wav(&root.path().join("cue.wav"), tone(5760));
    let tone = json!({"path":"tone.wav","at_s":0});
    for (cue, message) in [
        (
            json!({"path":"cue.wav","at_s":1.5,"fade_out_s":0.3}),
            r#"sources[1].fade: longer than source ("cue.wav" at 1.5 s)"#,
        ),
        (
            json!({"path":"cue.wav","at_s":1.5,"from_s":0.1,"to_s":0.2}),
            r#"sources[1].trim: outside WAV ("cue.wav" at 1.5 s)"#,
        ),
        (
            json!({"path":"cue.wav","at_s":1.5,"gain_db":100}),
            r#"sources[1].gain_db ("cue.wav" at 1.5 s)"#,
        ),
    ] {
        let o = render(root.path(), &timeline(json!([tone, cue])), "out.webm");
        let stderr = String::from_utf8(o.stderr).unwrap();
        assert_eq!(o.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains(message), "{stderr}");
        for stage in ["video", "audio"] {
            assert!(
                !stderr.contains(&format!(r#""stage":"{stage}""#)),
                "{stage} started: {stderr}"
            );
        }
        assert!(!root.path().join("out.webm").exists());
    }
}

#[test]
fn a_refused_master_stops_the_video() {
    let root = tempfile::tempdir().unwrap();
    // Quiet programme with full-scale clicks: the ceiling makes -14 LUFS unreachable.
    let clicks = (0..4 * 48000)
        .map(|n| {
            if n % 48000 == 0 {
                0.9
            } else {
                0.01 * (n as f64 * 440.0 * std::f64::consts::TAU / 48000.0).sin()
            }
        })
        .collect();
    wav(&root.path().join("clicks.wav"), clicks);
    wav(&root.path().join("tone.wav"), tone(4 * 48000));
    for out in ["out.webm", "out.mp4"] {
        let refused = render(
            root.path(),
            &timeline(json!([{"path":"clicks.wav","at_s":0}])),
            out,
        );
        let stderr = String::from_utf8(refused.stderr).unwrap();
        assert_eq!(refused.status.code(), Some(3), "{stderr}");
        assert!(stderr.contains("mastering refused:"), "{stderr}");
        let receipt: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(receipt["stages"]["video"]["codec_attempts"], 0);
        assert!(!root.path().join(out).exists());

        let accepted = render(
            root.path(),
            &timeline(json!([{"path":"tone.wav","at_s":0}])),
            out,
        );
        let stderr = String::from_utf8(accepted.stderr).unwrap();
        assert_eq!(accepted.status.code(), Some(0), "{stderr}");
        // Pins the marker the first test looks for.
        assert!(stderr.contains(r#""stage":"video""#), "{stderr}");
        let receipt: Value = serde_json::from_slice(&accepted.stdout).unwrap();
        assert_eq!(
            receipt["stages"]["video"]["codec_attempts"],
            receipt["chunks"]
        );
    }
}
