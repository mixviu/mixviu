use craft_media::isobmff::{self, CodecConfig, parse_asc};
use craft_video::h264::decode::Decoder;
use serde_json::{Value, json};
use std::{fs, process::Command};

fn render_mp4() -> (tempfile::TempDir, Value) {
    let root = tempfile::tempdir().unwrap();
    let path = |name| root.path().join(name);
    let samples = (0..96_000)
        .map(|n| 0.1 * (f64::from(n) * 440.0 * std::f64::consts::TAU / 48_000.0).sin())
        .collect();
    media_audio::Audio::new(48_000, 1, samples)
        .unwrap()
        .write_wav(
            fs::File::create(path("tone.wav")).unwrap(),
            media_audio::WavFormat::Float32,
        )
        .unwrap();
    let timeline = json!({
        "version": 1, "duration_s": 2,
        "video": {"width": 64, "height": 64, "fps": 30,
            "segments": [{"solid": [10, 80, 180], "at_s": 0, "duration_s": 2}]},
        "audio": {"sample_rate": 48000, "channels": 2, "sources": [{"path": "tone.wav", "at_s": 0}],
            "master": {"integrated_lufs": -14, "true_peak_dbtp": -1}},
        "chapters": [{"t": 0, "title": "Start"}, {"t": 1, "title": "Second"}],
        "encode": {"speed": 10, "qp": 100, "tile_cols": 1, "tile_rows": 1,
            "threads": 1, "chunks": 1, "keyint_s": 60}
    });
    fs::write(
        path("timeline.json"),
        serde_json::to_vec(&timeline).unwrap(),
    )
    .unwrap();
    let render = Command::new(env!("CARGO_BIN_EXE_av2"))
        .current_dir(root.path())
        .args([
            "render",
            "timeline.json",
            "--out",
            "output.mp4",
            "--progress",
        ])
        .output()
        .unwrap();
    let progress = String::from_utf8(render.stderr).unwrap();
    assert!(render.status.success(), "{progress}");
    let done = progress
        .lines()
        .last()
        .unwrap()
        .strip_prefix("AVP ")
        .unwrap();
    let done: Value = serde_json::from_str(done).unwrap();
    assert_eq!(done["stage"], "done");
    assert_eq!(done["ok"], true);
    let receipt: Value = serde_json::from_slice(&render.stdout).unwrap();
    assert_eq!(receipt["video_codec"], "h264");
    assert_eq!(receipt["audio"]["codec"], "aac");
    (root, receipt)
}

#[test]
fn mp4_probe_and_render_round_trip() {
    let (root, _) = render_mp4();
    let input = root.path().join("input");
    fs::rename(root.path().join("output.mp4"), &input).unwrap();
    let probe = Command::new(env!("CARGO_BIN_EXE_av2"))
        .arg("probe")
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let probe: Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(probe["container"], "mp4");
    assert_eq!(probe["duration"], 2.0);
    assert_eq!(probe["frames"], 60);
    assert_eq!(probe["tracks"][0]["codec"], "V_MPEG4/ISO/AVC");
    assert_eq!(probe["tracks"][0]["width"], 64);
    assert_eq!(probe["tracks"][0]["height"], 64);
    assert_eq!(probe["tracks"][0]["fps"], 30.0);
    assert_eq!(probe["tracks"][1]["codec"], "A_AAC");
    assert_eq!(probe["tracks"][1]["sample_rate"], 48_000.0);
    assert_eq!(probe["tracks"][1]["channels"], 2);
    assert_eq!(
        probe["chapters"],
        json!([{"t": 0.0, "title": "Start"}, {"t": 1.0, "title": "Second"}])
    );

    let bytes = fs::read(input).unwrap();
    let movie = isobmff::open(bytes.as_slice()).unwrap();
    assert_eq!(movie.tracks.len(), 3);
    let chapters = movie.read_chapters(bytes.as_slice()).unwrap();
    assert_eq!(chapters.len(), 2);
    assert_eq!(chapters, movie.chpl_chapters);
    assert_eq!(movie.duration, 2 * u64::from(movie.timescale));
    let video = &movie.tracks[0];
    let audio = &movie.tracks[1];
    assert_eq!(video.entries[0].format, b"avc1");
    assert_eq!(audio.entries[0].format, b"mp4a");
    let CodecConfig::Aac(config) = &audio.entries[0].codec else {
        panic!("expected AAC config");
    };
    assert_eq!(parse_asc(&config.asc), Some((2, 48_000, 2)));
    assert_eq!(video.tkhd_duration, movie.duration);
    assert_eq!(audio.tkhd_duration, movie.duration);
    assert_eq!(audio.timescale, 48_000);
    assert_eq!(audio.edits[0].media_time, 1024);
    assert!(movie.moov_offset < video.samples[0].offset.min(audio.samples[0].offset));
    assert_eq!(video.samples.len(), 60);
    assert!(video.samples[0].is_sync);
    assert!(video.samples.iter().any(|s| s.pts < s.dts));
    let mut pts: Vec<_> = video.samples.iter().map(|s| s.pts).collect();
    pts.sort_unstable();
    assert!(pts.into_iter().eq(0..60));

    let CodecConfig::Avc(config) = &video.entries[0].codec else {
        panic!("expected AVC config");
    };
    assert_eq!(config.profile, 100);
    let mut decoder = Decoder::with_threads(1);
    decoder.configure_avcc(&config.to_bytes()).unwrap();
    let sample = movie.read_sample(bytes.as_slice(), 0, 0).unwrap();
    let mut pictures = decoder.decode(&sample, 0).unwrap();
    pictures.extend(decoder.flush());
    assert_eq!(pictures.len(), 1);
    assert_eq!((pictures[0].width, pictures[0].height), (64, 64));
}

#[test]
fn aac_reconstruction_meets_mastering_target() {
    let (_root, receipt) = render_mp4();
    let audio = &receipt["audio"];
    assert_eq!(audio["target_reached"], true);
    assert_eq!(audio["refused"], false);
    let lufs = audio["encoded"]["integrated_lufs"].as_f64().unwrap();
    let peak = audio["encoded"]["true_peak_dbtp"].as_f64().unwrap();
    assert!((lufs + 14.0).abs() <= 0.5, "{lufs} LUFS");
    assert!(peak <= -1.0, "{peak} dBTP");
}
