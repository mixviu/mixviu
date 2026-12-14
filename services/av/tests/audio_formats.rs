use craft_audio::{mp3, mpa};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

const RATE: u32 = 48_000;
const SAMPLES: u32 = 25_231;
const TAGS: &[&str] = &[
    "--title",
    "Coast at dusk",
    "--artist",
    "Jóhann",
    "--album",
    "Field notes",
    "--date",
    "2026-12-15",
    "--comment",
    "Left and right",
];

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_av"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

fn receipt(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn fixture() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let samples = (0..SAMPLES)
        .flat_map(|i| {
            let t = f64::from(i) * std::f64::consts::TAU / f64::from(RATE);
            let mix = if i < SAMPLES / 2 { 0.07 } else { 0.01 };
            [0.1 * (440.0 * t).sin(), mix * (783.0 * t).sin()]
        })
        .collect();
    media_audio::Audio::new(RATE, 2, samples)
        .unwrap()
        .write_wav(
            fs::File::create(root.join("tone.wav")).unwrap(),
            media_audio::WavFormat::Float32,
        )
        .unwrap();
    fs::write(
        root.join("audio.json"),
        json!({
            "version":1, "duration_s":f64::from(SAMPLES)/f64::from(RATE),
            "channels":2,"sample_rate":RATE,"sources":[{"path":"tone.wav","at_s":0}],
            "master":{"integrated_lufs":-14.0,"true_peak_dbtp":-1.0}
        })
        .to_string(),
    )
    .unwrap();
    temp
}

fn round_trip(
    root: &Path,
    ext: &str,
    codec: &str,
    flags: &[&str],
    encode: Value,
) -> (Value, Value) {
    let file = format!("out.{ext}");
    let mut args = vec!["audio", "audio.json", "--out", &file, "--wav", "master.wav"];
    args.extend_from_slice(flags);
    args.extend_from_slice(TAGS);
    let rendered = receipt(run(root, &args));
    assert_eq!(rendered["encode"], encode);
    assert_eq!(rendered["target_reached"], true);
    let probe = receipt(run(root, &["probe", &file]));
    assert_eq!(probe["container"], ext);
    assert_eq!(probe["tracks"][0]["codec"], codec);
    assert_eq!(probe["duration"], f64::from(SAMPLES) / f64::from(RATE));
    assert_eq!(probe["tracks"][0]["sample_rate"], RATE);
    assert_eq!(probe["tracks"][0]["channels"], 2);
    assert_eq!(
        probe["tags"],
        json!({"title":"Coast at dusk","artist":"Jóhann",
        "album":"Field notes","date":"2026-12-15","comment":"Left and right"})
    );
    let decoded = receipt(run(root, &["decode", &file, "--wav", "decoded.wav"]));
    assert_eq!(decoded["sample_count"], SAMPLES);
    assert_eq!(
        decoded["output_bytes"],
        fs::metadata(root.join("decoded.wav")).unwrap().len()
    );
    let wav = hound::WavReader::open(root.join("decoded.wav")).unwrap();
    assert_eq!(wav.duration(), SAMPLES);
    assert_eq!(wav.spec().sample_rate, RATE);
    assert_eq!(wav.spec().channels, 2);
    (rendered, probe)
}

fn assert_loudness(root: &Path, rendered: &Value) {
    let audio =
        media_audio::Audio::read_wav(fs::File::open(root.join("decoded.wav")).unwrap()).unwrap();
    let meter = audio.measure().unwrap();
    assert!((meter.integrated_lufs + 14.0).abs() <= 0.5, "{meter:?}");
    assert!(meter.true_peak_dbtp <= -1.0);
    assert!(
        (meter.integrated_lufs - rendered["encoded"]["integrated_lufs"].as_f64().unwrap()).abs()
            < 1e-6
    );
}

fn assert_mp3_frames(root: &Path, name: &[u8; 4], constant: Option<u32>) {
    let bytes = fs::read(root.join("out.mp3")).unwrap();
    assert_eq!(&bytes[..6], b"ID3\x04\0\0");
    let tag_size = bytes[6..10].iter().fold(0, |n, &b| n << 7 | usize::from(b));
    let mut stream = &bytes[10 + tag_size..];
    assert_eq!(&stream[36..40], name);
    let tag = mp3::InfoTag::parse(stream).unwrap();
    assert!(tag.delay_padding.is_some());
    stream = &stream[mpa::parse_header(stream).unwrap().frame_bytes..];
    let mut rates = std::collections::BTreeSet::new();
    let mut count = 0;
    while !stream.is_empty() {
        let header = mpa::parse_header(stream).unwrap();
        rates.insert(header.bitrate_kbps);
        stream = &stream[header.frame_bytes..];
        count += 1;
    }
    assert_eq!(tag.frames, Some(count));
    if let Some(kbps) = constant {
        assert_eq!(rates, [kbps].into_iter().collect());
    } else {
        assert!(rates.len() > 1, "{rates:?}");
    }
}

#[test]
fn mp3_default_cbr() {
    let root = fixture();
    let root = root.path();
    let (rendered, probe) = round_trip(root, "mp3", "A_MPEG/L3", &[], json!({"mp3_kbps":320}));
    assert_eq!(probe["tracks"][0]["bitrate"], 320_000);
    assert_mp3_frames(root, b"Info", Some(320));
    assert_loudness(root, &rendered);
}

#[test]
fn mp3_explicit_cbr() {
    let root = fixture();
    let root = root.path();
    let (rendered, _) = round_trip(
        root,
        "mp3",
        "A_MPEG/L3",
        &["--mp3-kbps", "160"],
        json!({"mp3_kbps":160}),
    );
    assert_mp3_frames(root, b"Info", Some(160));
    assert_loudness(root, &rendered);
}

#[test]
fn mp3_vbr() {
    let root = fixture();
    let root = root.path();
    let (rendered, _) = round_trip(
        root,
        "mp3",
        "A_MPEG/L3",
        &["--mp3-vbr", "4"],
        json!({"mp3_vbr":4}),
    );
    assert_mp3_frames(root, b"Xing", None);
    assert_loudness(root, &rendered);
}

fn assert_flac(flags: &[&str], level: u8, bits: u16) {
    let root = fixture();
    let root = root.path();
    let (rendered, probe) = round_trip(
        root,
        "flac",
        "A_FLAC",
        flags,
        json!({"flac_level":level,"bits":bits}),
    );
    assert_eq!(rendered["bit_exact"], true);
    assert_eq!(probe["tracks"][0]["bits_per_sample"], bits);
    let mut mastered = hound::WavReader::open(root.join("master.wav")).unwrap();
    let mut decoded = hound::WavReader::open(root.join("decoded.wav")).unwrap();
    assert_eq!(decoded.spec().bits_per_sample, bits);
    let scale = 1_i32 << (bits - 1);
    assert!(
        decoded
            .samples::<i32>()
            .map(Result::unwrap)
            .eq(mastered.samples::<f32>().map(|v| {
                ((f64::from(v.unwrap()) * f64::from(scale)).round() as i32).clamp(-scale, scale - 1)
            }))
    );
}

#[test]
fn flac_default_level_and_depth() {
    assert_flac(&[], 5, 24);
}

#[test]
fn flac_explicit_level_and_depth() {
    assert_flac(&["--flac-level", "0", "--bits", "16"], 0, 16);
}

#[test]
fn vorbis_default_quality() {
    let root = fixture();
    let root = root.path();
    let (rendered, probe) = round_trip(root, "ogg", "A_VORBIS", &[], json!({"vorbis_quality":6.0}));
    assert!(probe["tracks"][0]["bitrate"].as_u64().unwrap() > 0);
    assert_loudness(root, &rendered);
}

#[test]
fn vorbis_explicit_quality() {
    let root = fixture();
    let root = root.path();
    let (rendered, _) = round_trip(
        root,
        "ogg",
        "A_VORBIS",
        &["--vorbis-quality", "3.5"],
        json!({"vorbis_quality":3.5}),
    );
    assert_loudness(root, &rendered);
    let decoded = receipt(run(root, &["decode", "out.ogg"]));
    assert_eq!(decoded["sample_count"], SAMPLES);
    assert_eq!(decoded["output_bytes"], 0);
}

#[test]
fn codec_options_refuse_invalid_values_and_containers() {
    let root = tempfile::tempdir().unwrap();
    for (ext, flag, bad, good) in [
        ("mp3", "--mp3-kbps", "119", "320"),
        ("mp3", "--mp3-kbps", "321", "32"),
        ("mp3", "--mp3-vbr", "10", "0"),
        ("flac", "--flac-level", "9", "8"),
        ("flac", "--bits", "32", "24"),
        ("ogg", "--vorbis-quality", "NaN", "-1"),
        ("ogg", "--vorbis-quality", "-2", "10"),
    ] {
        for (out, value) in [(format!("out.{ext}"), bad), ("out.webm".into(), good)] {
            let output = run(
                root.path(),
                &["audio", "unused", "--out", &out, flag, value],
            );
            assert_eq!(output.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&output.stderr).contains(flag));
            assert!(!root.path().join(out).exists());
        }
    }
    for (out, flags, diagnostic) in [
        (
            "out.mp3",
            &["--mp3-kbps", "128", "--mp3-vbr", "3"][..],
            "mutually exclusive",
        ),
        (
            "out.m4a",
            &["--title", "Coast"],
            "MP4 tag writing is unavailable",
        ),
        ("out.opus", &["--artist", "Jóhann"], "--artist requires"),
    ] {
        let mut args = vec!["audio", "unused", "--out", out];
        args.extend_from_slice(flags);
        let output = run(root.path(), &args);
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains(diagnostic));
    }
}

#[test]
fn decode_refuses_excess_output_and_video_flags() {
    let root = fixture();
    let root = root.path();
    let _ = receipt(run(root, &["audio", "audio.json", "--out", "out.flac"]));
    let wav = root.join("decoded.wav");
    fs::write(&wav, "previous").unwrap();
    for (flags, diagnostic) in [
        (
            &["--wav", "decoded.wav", "--max-output-bytes", "60"][..],
            "OUTPUT_LIMIT_EXCEEDED",
        ),
        (&["--y4m", "out.y4m"], "only WAV output"),
        (&["--wav", "./out.flac"], "OUTPUT_PATH_CONFLICT"),
    ] {
        let mut args = vec!["decode", "out.flac"];
        args.extend_from_slice(flags);
        let output = run(root, &args);
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains(diagnostic));
        assert_eq!(fs::read_to_string(&wav).unwrap(), "previous");
    }
}

#[test]
fn mp3_refuses_free_format_headers() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("free.mp3"), [0xff, 0xfb, 0x04, 0]).unwrap();
    let output = run(root.path(), &["probe", "free.mp3"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("free-format bitrate"));
}
