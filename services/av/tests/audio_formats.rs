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
    let (frames, channels) = (SAMPLES, 2);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let samples = (0..frames)
        .flat_map(|i| {
            let t = f64::from(i) * std::f64::consts::TAU / f64::from(RATE);
            let mix = if i < frames / 2 { 0.07 } else { 0.01 };
            [0.1 * (440.0 * t).sin(), mix * (783.0 * t).sin()]
                .into_iter()
                .take(usize::from(channels))
        })
        .collect();
    media_audio::Audio::new(RATE, channels, samples)
        .unwrap()
        .write_wav(
            fs::File::create(root.join("tone.wav")).unwrap(),
            media_audio::WavFormat::Float32,
        )
        .unwrap();
    fs::write(
        root.join("audio.json"),
        json!({
            "version":1, "duration_s":f64::from(frames)/f64::from(RATE),
            "channels":channels,"sample_rate":RATE,"sources":[{"path":"tone.wav","at_s":0}],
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
    assert_eq!(probe["container"], if ext == "opus" { "ogg" } else { ext });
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
    let stream = &bytes[10 + tag_size..];
    let header = mpa::parse_header(stream).unwrap();
    let at = if header.channels() == 1 { 21 } else { 36 };
    assert_eq!(&stream[at..at + 4], name);
    let integer =
        |offset| u32::from_be_bytes(stream[at + offset..at + offset + 4].try_into().unwrap());
    assert_eq!(integer(4), 15);
    assert_eq!(integer(8), 23);
    assert_eq!(integer(12) as usize, stream.len());
    let toc = &stream[at + 16..at + 116];
    assert_eq!(toc[0], 0);
    assert!(toc.windows(2).all(|pair| pair[0] <= pair[1]));
    assert!(toc[99] > 200);
    assert_eq!(integer(116), if constant.is_some() { 0 } else { 40 });
    assert_eq!(&stream[at + 120..at + 129], b"LAME-av  ");
    assert_eq!(&stream[at + 141..at + 144], &[0x21, 0x02, 0xe1]); // 528 delay, 737 padding
    let tag = mp3::InfoTag::parse(stream).unwrap();
    assert_eq!(tag.delay_padding, Some((528, 737)));
    let mut stream = &stream[header.frame_bytes..];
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
        for (out, value) in [
            (format!("out.{ext}"), bad),
            ("out.webm".into(), bad),
            ("out.webm".into(), good),
        ] {
            let output = run(
                root.path(),
                &["audio", "unused", "--out", &out, flag, value],
            );
            assert_eq!(output.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&output.stderr).contains(flag));
            if value == bad {
                assert!(output.stdout.is_empty());
            }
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
        ("out.webm", &["--artist", "Jóhann"], "--artist requires"),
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
    let _ = receipt(run(root, &["audio", "audio.json", "--out", "out.FLAC"]));
    let wav = root.join("decoded.wav");
    fs::write(&wav, "previous").unwrap();
    for (flags, diagnostic) in [
        (
            &["--wav", "decoded.wav", "--max-output-bytes", "60"][..],
            "OUTPUT_LIMIT_EXCEEDED",
        ),
        (&["--y4m", "out.y4m"], "only WAV output"),
        (&["--wav", "./out.FLAC"], "OUTPUT_PATH_CONFLICT"),
    ] {
        let mut args = vec!["decode", "out.FLAC"];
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

fn refusal_hint(output: Output, expected: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["published"], false);
    assert_eq!(receipt["hint"]["command"], expected);
    assert!(receipt["hint"]["reason"].as_str().is_some());
}

#[test]
fn mismatches_print_copyable_commands_and_receipts() {
    let root = fixture();
    let root = root.path();
    refusal_hint(
        run(
            root,
            &[
                "audio",
                "audio.json",
                "--out",
                "out.webm",
                "--mp3-kbps",
                "160",
                "--json",
            ],
        ),
        "av audio audio.json --out out.mp3 --mp3-kbps 160 --json",
    );
    refusal_hint(
        run(
            root,
            &[
                "audio",
                "audio.json",
                "--out",
                "Coast mix.m4a",
                "--title",
                "Coast at dusk",
                "--json",
            ],
        ),
        "av audio audio.json --out 'Coast mix.mp3' --title 'Coast at dusk' --json",
    );
    refusal_hint(
        run(
            root,
            &[
                "audio",
                "audio.json",
                "--out",
                "song.mp3",
                "--aac-kbps",
                "192",
                "--json",
            ],
        ),
        "av audio audio.json --out song.mp4 --aac-kbps 192 --json",
    );
    receipt(run(root, &["audio", "audio.json", "--out", "out.flac"]));
    refusal_hint(
        run(
            root,
            &[
                "decode",
                "out.flac",
                "--y4m",
                "out.y4m",
                "--max-output-bytes",
                "999999",
                "--json",
            ],
        ),
        "av decode out.flac --wav out.wav --max-output-bytes 999999 --json",
    );
}

#[test]
fn render_audio_options_offer_a_working_audio_command() {
    let root = fixture();
    let refused = run(
        root.path(),
        &[
            "render",
            "audio.json",
            "--out",
            "mix.mp3",
            "--title",
            "Coast",
            "--json",
        ],
    );
    let diagnostic = String::from_utf8_lossy(&refused.stderr);
    assert!(
        diagnostic.contains("--title is an audio option. av render does not write audio tags.")
    );
    refusal_hint(
        refused,
        "av audio audio.json --out mix.mp3 --title Coast --json",
    );
    receipt(run(
        root.path(),
        &[
            "audio",
            "audio.json",
            "--out",
            "mix.mp3",
            "--title",
            "Coast",
            "--json",
        ],
    ));

    let invalid = run(
        root.path(),
        &[
            "audio",
            "audio.json",
            "--out",
            "mix.webm",
            "--aac-kbps",
            "999",
        ],
    );
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("--aac-kbps"));
    assert!(invalid.stdout.is_empty());
    receipt(run(
        root.path(),
        &[
            "audio",
            "audio.json",
            "--out",
            "mix.mp4",
            "--aac-kbps",
            "192",
        ],
    ));
}

#[test]
fn opus_is_ogg_opus_with_tags_and_an_exact_length() {
    let root = fixture();
    let root = root.path();
    let (rendered, probe) = round_trip(root, "opus", "A_OPUS", &[], json!({"opus_kbps":128}));
    assert!(probe["tracks"][0]["bitrate"].as_u64().unwrap() > 0);
    assert_loudness(root, &rendered);
    let bytes = fs::read(root.join("out.opus")).unwrap();
    assert!(bytes.starts_with(b"OggS"));
    assert_eq!(&bytes[28..36], b"OpusHead");
    let decoded = receipt(run(root, &["decode", "out.opus"]));
    assert_eq!(decoded["sample_count"], SAMPLES);
    assert_eq!(decoded["output_bytes"], 0);

    // Without its last page the file has lost its end: say so.
    let last = bytes.windows(4).rposition(|w| w == b"OggS").unwrap();
    fs::write(root.join("cut.opus"), &bytes[..last]).unwrap();
    let cut = run(root, &["decode", "cut.opus"]);
    assert_eq!(cut.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&cut.stderr).contains("truncated Opus stream"));
}

/// An independent reader agrees on the length and the sound, and av reads a
/// file from another encoder: mono, with 60 ms packets.
#[test]
fn opus_interoperates_with_ffmpeg() {
    let ffmpeg = |root: &Path, args: &[&str]| {
        let output = Command::new("ffmpeg")
            .current_dir(root)
            .args(["-v", "error", "-y"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("ffmpeg unavailable");
        return;
    }
    let root = fixture();
    let root = root.path();
    let read = |name: &str| -> Vec<f32> {
        hound::WavReader::open(root.join(name))
            .unwrap()
            .samples::<f32>()
            .map(Result::unwrap)
            .collect()
    };
    receipt(run(root, &["audio", "audio.json", "--out", "ours.opus"]));
    receipt(run(root, &["decode", "ours.opus", "--wav", "ours.wav"]));
    ffmpeg(
        root,
        &["-i", "ours.opus", "-c:a", "pcm_f32le", "theirs.wav"],
    );
    let (ours, theirs) = (read("ours.wav"), read("theirs.wav"));
    assert_eq!(ours.len(), SAMPLES as usize * 2);
    let same = |ours: &[f32], theirs: &[f32]| {
        assert_eq!(ours.len(), theirs.len());
        let worst = ours
            .iter()
            .zip(theirs)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        println!("largest sample difference from ffmpeg: {worst}");
        assert!(worst < 0.01, "{worst}");
    };
    same(&ours, &theirs);

    ffmpeg(
        root,
        &[
            "-i",
            "tone.wav",
            "-ac",
            "1",
            "-c:a",
            "libopus",
            "-frame_duration",
            "60",
            "foreign.opus",
        ],
    );
    let probe = receipt(run(root, &["probe", "foreign.opus"]));
    assert_eq!(probe["tracks"][0]["channels"], 1);
    receipt(run(
        root,
        &["decode", "foreign.opus", "--wav", "foreign.wav"],
    ));
    ffmpeg(
        root,
        &["-i", "foreign.opus", "-c:a", "pcm_f32le", "foreign-ff.wav"],
    );
    same(&read("foreign.wav"), &read("foreign-ff.wav"));
}

/// av used to write WebM under the `.opus` name. Those files still open.
#[test]
fn webm_named_opus_still_probes_and_decodes() {
    let root = fixture();
    let root = root.path();
    receipt(run(root, &["audio", "audio.json", "--out", "out.webm"]));
    fs::rename(root.join("out.webm"), root.join("out.opus")).unwrap();
    assert!(
        fs::read(root.join("out.opus"))
            .unwrap()
            .starts_with(b"\x1a\x45\xdf\xa3")
    );
    let probe = receipt(run(root, &["probe", "out.opus"]));
    assert_eq!(probe["tracks"][0]["codec"], "A_OPUS");
    refusal_hint(
        run(root, &["decode", "out.opus", "--json"]),
        "av decode out.opus --wav out.wav --json",
    );
    receipt(run(root, &["decode", "out.opus", "--wav", "out.wav"]));
    assert_eq!(
        hound::WavReader::open(root.join("out.wav"))
            .unwrap()
            .duration(),
        SAMPLES
    );
}

#[test]
fn surround_ogg_opus_names_the_unsupported_format() {
    let root = tempfile::tempdir().unwrap();
    let mut writer = craft_media::ogg::PageWriter::new(1);
    let mut bytes = writer
        .header(b"OpusHead\x01\x06\x38\x01\x80\xbb\0\0\0\0\x01\x04\x02\0\x04\x01\x02\x03\x05");
    bytes.extend(writer.header(b"OpusTags\0\0\0\0\0\0\0\0"));
    bytes.extend(writer.finish(None));
    fs::write(root.path().join("foreign.ogg"), bytes).unwrap();
    for verb in ["probe", "decode"] {
        let result = run(root.path(), &[verb, "foreign.ogg", "--json"]);
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("Ogg Opus with a channel mapping")
        );
        refusal_hint(result, "ffmpeg -i foreign.ogg foreign.wav");
    }
    fs::rename(root.path().join("foreign.ogg"), root.path().join("-i.ogg")).unwrap();
    refusal_hint(
        run(root.path(), &["decode", "-i.ogg", "--json"]),
        "ffmpeg -i './-i.ogg' './-i.wav'",
    );
}

#[test]
fn lame_fixture_keeps_head_alignment_and_sample_count() {
    let root = tempfile::tempdir().unwrap();
    let mp3 = include_bytes!("fixtures/lame-chirp.mp3");
    assert_eq!(&mp3[162..165], &[0x24, 0x04, 0xe0]); // 576 encoder delay, 1248 padding
    fs::write(root.path().join("lame.mp3"), mp3).unwrap();
    receipt(run(
        root.path(),
        &["decode", "lame.mp3", "--wav", "lame.wav"],
    ));
    let wav = hound::WavReader::open(root.path().join("lame.wav")).unwrap();
    let samples: Vec<_> = wav.into_samples::<f32>().map(Result::unwrap).collect();
    assert_eq!(samples.len(), 12_000);
    let error = |offset: i32| {
        samples[..2048]
            .iter()
            .enumerate()
            .map(|(i, &actual)| {
                let i = i as f64 + f64::from(offset);
                let expected = (0.6 + 0.067 * i + 0.000005 * i * i).sin() * (15000.0 / 32768.0);
                (f64::from(actual) - expected).powi(2)
            })
            .sum::<f64>()
    };
    assert!(error(0) / 2048.0 < 0.002);
    assert!(error(0) < error(-1) && error(0) < error(1));
}

fn flac20() -> (Vec<u8>, [i32; 5]) {
    let pcm = [-524_288, -17, 0, 19, 524_287];
    let mut encoder =
        craft_audio::flac::Encoder::new(craft_audio::flac::EncoderConfig::new(RATE, 1, 20))
            .unwrap();
    let mut bytes = encoder.header(&[]);
    bytes.extend(encoder.encode(&[&pcm]).unwrap());
    bytes.extend(encoder.finish());
    let start = craft_audio::flac::STREAMINFO_OFFSET as usize;
    bytes[start..start + 34].copy_from_slice(&encoder.streaminfo());
    (bytes, pcm)
}

fn append_ape_footer(bytes: &mut Vec<u8>) {
    // The title starts with TAG inside the padded ID3v1 search window.
    let item = [b"\x62\0\0\0\0\0\0\0Title\0TAG".as_slice(), &[b'x'; 95]].concat();
    let record = |bytes: &mut Vec<u8>, flags| {
        bytes.extend_from_slice(b"APETAGEX");
        for field in [2000, (item.len() + 32) as u32, 1, flags, 0, 0] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
    };
    record(bytes, 0xa000_0000);
    bytes.extend_from_slice(&item);
    record(bytes, 0x8000_0000);
}

#[test]
fn flac_20_bit_decode_and_trailers_preserve_pcm() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let (mut bytes, pcm) = flac20();
    append_ape_footer(&mut bytes);
    bytes.extend([0; 12]);
    fs::write(root.join("foreign.flac"), bytes).unwrap();
    let probe = receipt(run(root, &["probe", "foreign.flac"]));
    assert_eq!(probe["tracks"][0]["bits_per_sample"], 20);
    receipt(run(root, &["decode", "foreign.flac", "--wav", "out.wav"]));
    let wav = hound::WavReader::open(root.join("out.wav")).unwrap();
    assert_eq!(wav.spec().bits_per_sample, 24);
    assert!(
        wav.into_samples::<i32>()
            .map(Result::unwrap)
            .eq(pcm.map(|x| x << 4))
    );
}

fn small_mp3() -> Vec<u8> {
    let mut encoder = mp3::Encoder::new(mp3::Config::cbr(RATE, 1, 128)).unwrap();
    let mut bytes = encoder.encode(&[&[0.1; 1153]]);
    bytes.extend(encoder.flush());
    bytes
}

#[test]
fn id3_versions_and_mp3_trailers() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let audio = small_mp3();
    let mut id3v22 = b"ID3\x02\0\0\0\0\0\x07TT2\0\0\x01\0".to_vec();
    id3v22.extend_from_slice(&audio);
    append_ape_footer(&mut id3v22);
    let mut legacy = [0; 128];
    legacy[..9].copy_from_slice(b"TAGLegacy");
    id3v22.extend(legacy);
    id3v22.extend([0; 192]);
    fs::write(root.join("v22.mp3"), id3v22).unwrap();
    let probe = receipt(run(root, &["probe", "v22.mp3"]));
    assert_eq!(probe["tags"]["title"], "Legacy");
    receipt(run(root, &["decode", "v22.mp3", "--wav", "v22.wav"]));

    let mut id3v23 = b"ID3\x03\0\x40\0\0\0\x1d\0\0\0\x06\0\0\0\0\0\0".to_vec();
    id3v23.extend_from_slice(b"TIT2\0\0\0\x09\0\0\x01\xff\xfeJ\0\xf3\0\0\0");
    id3v23.extend_from_slice(&audio);
    id3v23.extend([0; 128]);
    fs::write(root.join("v23.mp3"), id3v23).unwrap();
    let probe = receipt(run(root, &["probe", "v23.mp3"]));
    assert_eq!(probe["tags"]["title"], "Jó");
    receipt(run(root, &["decode", "v23.mp3", "--wav", "v23.wav"]));
}

#[test]
fn hostile_flac_ogg_and_id3_refuse_cleanly() {
    let root = fixture();
    let root = root.path();
    let (mut flac, _) = flac20();
    flac.pop();
    receipt(run(root, &["audio", "audio.json", "--out", "out.ogg"]));
    let mut ogg = fs::read(root.join("out.ogg")).unwrap();
    ogg.pop();
    for (name, bytes) in [
        ("header.flac", b"fLaC\x80\x00\x00\x22\xff".as_slice()),
        ("frame.flac", &flac),
        ("header.ogg", b"OggS\0".as_slice()),
        ("page.ogg", &ogg),
        ("header.mp3", b"ID3\x02\0\0\0\0\0".as_slice()),
        ("tag.mp3", b"ID3\x04\0\0\0\0\0\x20short".as_slice()),
        ("ext3.mp3", b"ID3\x03\0\x40\0\0\0\x04\0\0\0\0".as_slice()),
        ("ext4.mp3", b"ID3\x04\0\x40\0\0\0\x04\0\0\0\x03".as_slice()),
    ] {
        fs::write(root.join(name), bytes).unwrap();
        let wav = root.join("previous.wav");
        fs::write(&wav, "previous").unwrap();
        let out = run(root, &["decode", name, "--wav", "previous.wav"]);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(fs::read_to_string(wav).unwrap(), "previous", "{name}");
    }
}
