use craft_media::isobmff::{self, CodecConfig, parse_asc};
use craft_video::h264::decode::Decoder;
use serde_json::{Value, json};
use std::{fs, process::Command};

const SECONDS: f64 = 2.1;
const FRAMES: usize = 63;
const SAMPLES: u32 = 100_800;

fn run(root: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_av2"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

fn receipt(output: &std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let path = |name| root.path().join(name);
    let samples = (0..SAMPLES)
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
        "version": 1, "duration_s": SECONDS,
        "video": {"width": 64, "height": 64, "fps": 30,
            "segments": [{"solid": [10, 80, 180], "at_s": 0, "duration_s": SECONDS}]},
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
    let mut audio = timeline["audio"].clone();
    audio["version"] = json!(1);
    audio["duration_s"] = json!(SECONDS);
    fs::write(path("audio.json"), audio.to_string()).unwrap();
    root
}

fn render_mp4(flags: &[&str]) -> (tempfile::TempDir, Value) {
    let root = fixture();
    let mut args = vec![
        "render",
        "timeline.json",
        "--out",
        "output.mp4",
        "--progress",
    ];
    args.extend_from_slice(flags);
    let render = run(root.path(), &args);
    let receipt = receipt(&render);
    let progress = String::from_utf8(render.stderr).unwrap();
    let done = progress
        .lines()
        .last()
        .unwrap()
        .strip_prefix("AVP ")
        .unwrap();
    let done: Value = serde_json::from_str(done).unwrap();
    assert_eq!(done["stage"], "done");
    assert_eq!(done["ok"], true);
    assert_eq!(receipt["video_codec"], "h264");
    assert_eq!(receipt["audio"]["codec"], "aac");
    (root, receipt)
}

#[test]
fn mp4_probe_and_render_round_trip() {
    let (root, receipt) = render_mp4(&[]);
    assert_eq!(
        receipt["encode"],
        json!({"h264_crf":18,"h264_profile":"high","keyint_s":2.0,
        "bframes":2,"aac_kbps":384})
    );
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
    assert_eq!(probe["duration"], SECONDS);
    assert_eq!(probe["frames"], FRAMES);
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
    assert_eq!(movie.duration, u64::from(SAMPLES));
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
    assert_eq!(video.samples.len(), FRAMES);
    assert!(video.samples[0].is_sync);
    assert!(video.samples.iter().any(|s| s.pts < s.dts));
    let mut pts: Vec<_> = video.samples.iter().map(|s| s.pts).collect();
    pts.sort_unstable();
    assert!(pts.into_iter().eq(0..FRAMES as i64));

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
    assert_stream_controls(&bytes, &movie, 100, 18, 60, true, 384);
}

#[test]
fn aac_reconstruction_meets_mastering_target() {
    let (_root, receipt) = render_mp4(&[]);
    let audio = &receipt["audio"];
    assert_eq!(audio["target_reached"], true);
    assert_eq!(audio["refused"], false);
    let lufs = audio["encoded"]["integrated_lufs"].as_f64().unwrap();
    let peak = audio["encoded"]["true_peak_dbtp"].as_f64().unwrap();
    assert!((lufs + 14.0).abs() <= 0.5, "{lufs} LUFS");
    assert!(peak <= -1.0, "{peak} dBTP");
}

fn assert_aac_bitrate(track: &isobmff::Track, target: u32) {
    let bytes: u64 = track.samples.iter().map(|s| u64::from(s.size)).sum();
    let ticks: u64 = track.samples.iter().map(|s| u64::from(s.duration)).sum();
    let kbps = bytes as f64 * 8.0 * f64::from(track.timescale) / ticks as f64 / 1000.0;
    assert!(
        (0.9..=1.1).contains(&(kbps / f64::from(target))),
        "{kbps} vs {target} kbit/s"
    );
}

fn assert_stream_controls(
    bytes: &[u8],
    movie: &isobmff::Mp4File,
    profile: u8,
    crf: u8,
    gop: usize,
    has_b: bool,
    kbps: u32,
) {
    let video = &movie.tracks[0];
    let CodecConfig::Avc(config) = &video.entries[0].codec else {
        panic!("expected AVC config");
    };
    assert_eq!(config.sps[0][1], profile);
    let first = movie.read_sample(bytes, 0, 0).unwrap();
    let crf = format!("rc=crf crf={crf}.0");
    assert!(first.windows(crf.len()).any(|s| s == crf.as_bytes()));
    let mut idrs = Vec::new();
    let mut b_slice = false;
    for i in 0..video.samples.len() {
        let sample = movie.read_sample(bytes, 0, i).unwrap();
        let mut rest = sample.as_slice();
        while !rest.is_empty() {
            let size = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            let nal = &rest[4..4 + size];
            rest = &rest[4 + size..];
            match nal[0] & 31 {
                5 => idrs.push(i),
                // Single slice at first_mb_in_slice=0 (ue(0)=1).
                // B slice_type is ue(1)=010 or ue(6)=00111.
                1 => b_slice |= nal[1] >> 4 == 0b1010 || nal[1] >> 2 == 0b100111,
                _ => {}
            }
        }
    }
    assert_eq!(
        idrs,
        (0..video.samples.len()).step_by(gop).collect::<Vec<_>>()
    );
    assert_eq!(b_slice, has_b);
    assert_aac_bitrate(&movie.tracks[1], kbps);
}

#[test]
fn mp4_render_uses_non_default_codec_settings() {
    let (root, receipt) = render_mp4(&[
        "--h264-crf",
        "27",
        "--h264-profile",
        "main",
        "--keyint-s",
        "0.5",
        "--bframes",
        "0",
        "--aac-kbps",
        "128",
    ]);
    assert_eq!(
        receipt["encode"],
        json!({"h264_crf":27,"h264_profile":"main",
        "keyint_s":0.5,"bframes":0,"aac_kbps":128})
    );
    let bytes = fs::read(root.path().join("output.mp4")).unwrap();
    let movie = isobmff::open(bytes.as_slice()).unwrap();
    assert_stream_controls(&bytes, &movie, 77, 27, 15, false, 128);
}

#[test]
fn mp4_cli_decode_round_trip_and_output_budget() {
    let (root, _) = render_mp4(&[]);
    let root = root.path();
    let args = [
        "decode",
        "output.mp4",
        "--y4m",
        "out.y4m",
        "--framemd5",
        "out.md5",
        "--wav",
        "out.wav",
    ];
    let mut limited = args.to_vec();
    limited.extend(["--max-output-bytes", "15000"]);
    let failed = run(root, &limited);
    assert_eq!(failed.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("OUTPUT_LIMIT_EXCEEDED"));
    for name in ["out.y4m", "out.md5", "out.wav"] {
        assert!(!root.join(name).exists());
    }
    let decoded = receipt(&run(root, &args));
    assert_eq!(decoded["frames"], FRAMES);
    assert_eq!(decoded["framemd5_lines"], FRAMES);
    let hashes = fs::read_to_string(root.join("out.md5")).unwrap();
    let mut lines = hashes.lines();
    assert_eq!(lines.next(), Some("#av-framemd5 v1 W64 H64 yuv420p"));
    assert_eq!(lines.clone().count(), FRAMES);
    for (i, line) in lines.enumerate() {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        assert_eq!(
            fields,
            [
                i.to_string(),
                fields[1].to_string(),
                "6144".into(),
                (i as u64 * 1_000_000_000 / 30).to_string()
            ]
        );
        assert_eq!(fields[1].len(), 32);
        assert!(fields[1].bytes().all(|b| b.is_ascii_hexdigit()));
    }
    let y4m = fs::read(root.join("out.y4m")).unwrap();
    assert!(y4m.starts_with(b"YUV4MPEG2 W64 H64 F30:1 Ip A1:1 C420jpeg\nFRAME XPTS=0\n"));
    let wav = hound::WavReader::open(root.join("out.wav")).unwrap();
    assert_eq!(wav.duration(), SAMPLES);
    assert_eq!(wav.spec().sample_rate, 48_000);
    assert_eq!(wav.spec().channels, 2);
    let size: u64 = ["out.y4m", "out.md5", "out.wav"]
        .iter()
        .map(|name| fs::metadata(root.join(name)).unwrap().len())
        .sum();
    assert_eq!(decoded["output_bytes"], size);
}

#[test]
fn audio_m4a_masters_probes_and_decodes() {
    let root = fixture();
    let root = root.path();
    let output = receipt(&run(
        root,
        &[
            "audio",
            "audio.json",
            "--out",
            "master.m4a",
            "--wav",
            "master.wav",
            "--aac-kbps",
            "128",
        ],
    ));
    assert_eq!(output["codec"], "aac");
    assert_eq!(output["encode"], json!({"aac_kbps":128}));
    assert_eq!(output["target_reached"], true);
    assert!((output["encoded"]["integrated_lufs"].as_f64().unwrap() + 14.0).abs() <= 0.5);
    assert!(output["encoded"]["true_peak_dbtp"].as_f64().unwrap() <= -1.0);
    let probe = receipt(&run(root, &["probe", "master.m4a"]));
    assert_eq!(probe["duration"], SECONDS);
    assert_eq!(probe["tracks"].as_array().unwrap().len(), 1);
    assert_eq!(probe["tracks"][0]["codec"], "A_AAC");
    let bytes = fs::read(root.join("master.m4a")).unwrap();
    let movie = isobmff::open(bytes.as_slice()).unwrap();
    let CodecConfig::Aac(config) = &movie.tracks[0].entries[0].codec else {
        panic!("expected AAC config");
    };
    assert_eq!(parse_asc(&config.asc), Some((2, 48_000, 2)));
    assert_aac_bitrate(&movie.tracks[0], 128);
    assert_eq!(
        hound::WavReader::open(root.join("master.wav"))
            .unwrap()
            .duration(),
        SAMPLES
    );
    let decoded = receipt(&run(
        root,
        &["decode", "master.m4a", "--wav", "decoded.wav"],
    ));
    assert_eq!(decoded["frames"], 0);
    let audio =
        media_audio::Audio::read_wav(fs::File::open(root.join("decoded.wav")).unwrap()).unwrap();
    assert_eq!(audio.frames(), SAMPLES as usize);
    let meter = audio.measure().unwrap();
    assert!(
        (meter.integrated_lufs - output["encoded"]["integrated_lufs"].as_f64().unwrap()).abs()
            < 1e-6
    );
}

#[test]
fn mp4_codec_flags_refuse_invalid_values_and_webm() {
    let temp = tempfile::tempdir().unwrap();
    for (flag, bad, good) in [
        ("--h264-crf", "52", "18"),
        ("--h264-profile", "high10", "high"),
        ("--keyint-s", "NaN", "2"),
        ("--bframes", "5", "2"),
        ("--aac-kbps", "513", "384"),
    ] {
        for command in ["render", "audio"] {
            for (out, value) in [("out.mp4", bad), ("out.webm", good)] {
                let error = run(temp.path(), &[command, "unused", "--out", out, flag, value]);
                assert_eq!(error.status.code(), Some(2));
                let stderr = String::from_utf8_lossy(&error.stderr);
                assert!(stderr.contains(flag), "{stderr}");
                if out.ends_with(".webm") {
                    assert!(stderr.contains("requires MP4 output"), "{stderr}");
                }
                assert!(!temp.path().join(out).exists());
            }
        }
    }
    let four = run(
        temp.path(),
        &["render", "unused", "--out", "out.mp4", "--bframes", "4"],
    );
    assert_eq!(four.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&four.stderr).contains("supports at most 3"));
}
