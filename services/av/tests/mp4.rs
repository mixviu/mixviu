use craft_media::{
    bitstream::{BitWriter, unescape_rbsp},
    isobmff::{self, CodecConfig, parse_asc},
};
use craft_video::h264::decode::{Decoder, params::Sps};
use serde_json::{Value, json};
use std::{fs, process::Command};

const SECONDS: f64 = 2.1;
const FRAMES: usize = 63;
const SAMPLES: u32 = 100_800;

fn run(root: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_av"))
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
    fixture_for(SECONDS)
}

fn fixture_for(seconds: f64) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let path = |name| root.path().join(name);
    let samples = (0..(seconds * 48_000.0).round() as u32)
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
        "version": 1, "duration_s": seconds,
        "video": {"width": 64, "height": 64, "fps": 30,
            "segments": [{"solid": [10, 80, 180], "at_s": 0, "duration_s": seconds}]},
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
    audio["duration_s"] = json!(seconds);
    fs::write(path("audio.json"), audio.to_string()).unwrap();
    root
}

// A still, eleven changing slots, then a long hold on picture 13. With
// two B-frames that last reference used to leapfrog pictures 11 and 12.
fn blink() -> tempfile::TempDir {
    let root = fixture_for(6.01);
    let path = root.path().join("timeline.json");
    let mut t: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    t["encode"]["hold_identical"] = json!(true);
    t["encode"]["keyint_s"] = json!(1);
    t["encode"]["chunks"] = json!(2);
    let mut segments = vec![json!({"solid":[0,0,0],"at_s":0,"duration_s":2.8})];
    for slot in 84..95 {
        segments.push(json!({"solid":[(slot-83)*20,0,0],
            "at_s":slot as f64 / 30.0,"duration_s":1.0 / 30.0}));
    }
    segments.push(json!({"solid":[0,0,0],"at_s":95.0 / 30.0,"duration_s":6.01 - 95.0 / 30.0}));
    t["video"]["segments"] = json!(segments);
    fs::write(path, t.to_string()).unwrap();
    root
}

#[test]
fn blink_with_aac_stays_in_presentation_order() {
    let root = blink();
    let result = receipt(&run(
        root.path(),
        &[
            "render",
            "timeline.json",
            "--out",
            "blink.mp4",
            "--bframes",
            "2",
            "--keyint-s",
            "60",
        ],
    ));
    let bytes = fs::read(root.path().join("blink.mp4")).unwrap();
    let movie = isobmff::open(bytes.as_slice()).unwrap();
    let video = &movie.tracks[0];
    let audio = &movie.tracks[1];
    assert_eq!(movie.duration, 288_480);
    assert_eq!(video.timescale, 48_000);
    assert_eq!(video.duration, movie.duration);
    assert_eq!(video.tkhd_duration, movie.duration);
    assert_eq!(audio.tkhd_duration, movie.duration);
    // No video edit means the whole mdhd interval plays from zero.
    assert!(video.edits.is_empty());
    assert_eq!(video.edit_offset, 0);
    assert_eq!(video.samples.len(), 13);
    let starts = std::iter::once(0).chain(84..=95);
    for (s, slot) in video.samples.iter().zip(starts) {
        assert_eq!(s.pts, slot * 1600);
        assert_eq!(s.dts, s.pts);
        // Compare the last preceding AAC packet in file order, allowing
        // contiguous audio runs while the same picture remains on screen.
        let n = audio.samples.partition_point(|a| a.offset < s.offset);
        let before = audio.samples[n - 1].pts + audio.edit_offset;
        assert!(s.pts.abs_diff(before) <= 1024);
    }
    assert_eq!(video.samples.last().unwrap().duration, 136_480);
    assert_eq!(result["encode"]["bframes"], 0);
}

#[test]
fn blink_with_opus_keeps_audio_through_the_last_hold() {
    let root = blink();
    let result = receipt(&run(
        root.path(),
        &["render", "timeline.json", "--out", "blink.webm"],
    ));
    let bytes = fs::read(root.path().join("blink.webm")).unwrap();
    let webm = media_webm::Demuxer::new(&bytes).unwrap();
    let video: Vec<_> = webm.packets().iter().filter(|p| p.track == 1).collect();
    assert_eq!(webm.duration, Some(6010.0));
    assert_eq!(video.len(), 13);
    assert_eq!(video[0].duration, Some(2800));
    assert_eq!(video[12].timestamp, 3166);
    assert_eq!(video[12].duration, Some(2844));
    let mut audio = webm.packets().iter().filter(|p| p.track == 2);
    assert_eq!(audio.next().unwrap().timestamp, 0);
    assert!(audio.next_back().unwrap().timestamp >= 6000);
    assert_eq!(result["chunks"], 13);
    assert_eq!(result["stages"]["video"]["codec_attempts"], 13);
}

#[cfg(all(
    feature = "image-jpeg",
    feature = "image-avif",
    feature = "image-webp",
    feature = "image-gif"
))]
#[test]
fn readme_examples_run_with_small_media() {
    let root = fixture();
    let path = root.path();
    fs::copy(path.join("timeline.json"), path.join("episode.json")).unwrap();
    fs::copy(path.join("audio.json"), path.join("narration.json")).unwrap();
    for (name, colour) in [
        ("harbour.png", [90, 120, 180]),
        ("headland.png", [120, 90, 50]),
    ] {
        let mut enc = png::Encoder::new(fs::File::create(path.join(name)).unwrap(), 32, 24);
        enc.set_color(png::ColorType::Rgb);
        enc.write_header()
            .unwrap()
            .write_image_data(&colour.repeat(32 * 24))
            .unwrap();
    }
    for (png, jpg) in [
        ("harbour.png", "holiday.jpg"),
        ("headland.png", "headland.jpg"),
    ] {
        receipt(&run(path, &["convert", png, jpg]));
    }
    fs::copy(path.join("harbour.png"), path.join("desk.png")).unwrap();
    fs::write(
        path.join("regions.json"),
        r#"{"regions":[{"op":"cover","x":0,"y":0,"w":16,"h":24}]}"#,
    )
    .unwrap();

    let table = include_str!("../README.md")
        .split_once("## Everyday examples")
        .unwrap()
        .1
        .split_once("## Scope")
        .unwrap()
        .0;
    let mut count = 0;
    for line in table.lines() {
        let Some((_, command)) = line.split_once("| `av ") else {
            continue;
        };
        let (command, _) = command.split_once('`').unwrap();
        let args: Vec<_> = command
            .split_ascii_whitespace()
            .map(|arg| match arg {
                "1920" | "480" => "16",
                "3s" | "2s" => "1s",
                "1920x1080" => "32x24",
                "0:03.50" => "0:00.04",
                "4.5s" => "0.15s",
                _ => arg,
            })
            .collect();
        let output = run(path, &args);
        assert!(
            output.status.success(),
            "av {command}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        receipt(&output);
        count += 1;
    }
    assert_eq!(count, 14);
}

fn render_mp4(flags: &[&str]) -> (tempfile::TempDir, Value) {
    let root = fixture();
    let mut args = vec![
        "render",
        "timeline.json",
        "--out",
        "output.MP4",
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
    fs::rename(root.path().join("output.MP4"), &input).unwrap();
    let probe = Command::new(env!("CARGO_BIN_EXE_av"))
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
    assert_eq!(probe["tracks"].as_array().unwrap().len(), 2);
    assert_eq!(probe["packets"], video.samples.len() + audio.samples.len());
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
    assert!(video.samples.iter().all(|s| s.pts >= s.dts));
    let mut pts: Vec<_> = video.samples.iter().map(|s| s.pts).collect();
    pts.sort_unstable();
    assert!(
        pts.into_iter()
            .map(|pts| pts + video.edit_offset)
            .eq(0..FRAMES as i64)
    );
    assert_raw_timing(&bytes);

    let CodecConfig::Avc(config) = &video.entries[0].codec else {
        panic!("expected AVC config");
    };
    assert_eq!(config.profile, 100);
    let sps = Sps::parse(&unescape_rbsp(&config.sps[0][1..])).unwrap();
    let vui = sps.vui.unwrap();
    assert!(!vui.full_range);
    assert_eq!(
        (
            vui.colour_primaries,
            vui.transfer_characteristics,
            vui.matrix_coefficients
        ),
        (1, 1, 1)
    );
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
    let bytes = fs::read(root.path().join("output.MP4")).unwrap();
    let movie = isobmff::open(bytes.as_slice()).unwrap();
    assert_stream_controls(&bytes, &movie, 77, 27, 15, false, 128);
}

#[test]
fn mp4_cli_decode_round_trip_and_output_budget() {
    let (root, _) = render_mp4(&[]);
    let root = root.path();
    let args = [
        "decode",
        "output.MP4",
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
    refusal(
        root,
        &[
            "decode",
            "output.MP4",
            "--framemd5",
            "out.md5",
            "--max-output-bytes",
            "6143",
        ],
        "decode-memory admission requires one AVC frame",
    );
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
    let audio_only = receipt(&run(
        root,
        &["decode", "output.MP4", "--wav", "audio-only.wav"],
    ));
    assert_eq!(audio_only["frames"], 0);
    assert_eq!(
        fs::read(root.join("audio-only.wav")).unwrap(),
        fs::read(root.join("out.wav")).unwrap()
    );
}

#[test]
fn mp4_video_timestamps_include_a_leading_empty_edit() {
    let (root, _) = render_mp4(&[]);
    let root = root.path();
    let bytes = fs::read(root.join("output.MP4")).unwrap();
    let movie = isobmff::open(bytes.as_slice()).unwrap();
    let video = &movie.tracks[0];
    let mut options = isobmff::WriterOptions::new(isobmff::Brand::Mp4);
    options.movie_timescale = movie.timescale;
    let mut config = isobmff::TrackConfig::new(video.entries[0].clone(), video.timescale);
    config.edits = vec![
        isobmff::Edit {
            segment_duration: u64::from(movie.timescale) / 2,
            media_time: -1,
            media_rate: 0x10000,
        },
        video.edits[0],
    ];
    let mut writer =
        isobmff::Mp4Writer::new(fs::File::create(root.join("gap.mp4")).unwrap(), options).unwrap();
    let track = writer.add_track(config).unwrap();
    for (i, sample) in video.samples.iter().enumerate() {
        writer
            .write_sample(
                track,
                isobmff::WriteSample {
                    data: &movie.read_sample(bytes.as_slice(), 0, i).unwrap(),
                    duration: sample.duration,
                    composition_offset: (sample.pts - sample.dts).try_into().unwrap(),
                    is_sync: sample.is_sync,
                },
            )
            .unwrap();
    }
    writer.finish().unwrap();
    receipt(&run(root, &["decode", "gap.mp4", "--framemd5", "gap.md5"]));
    let hashes = fs::read_to_string(root.join("gap.md5")).unwrap();
    let timestamps: Vec<u64> = hashes
        .lines()
        .skip(1)
        .map(|line| {
            line.split_ascii_whitespace()
                .last()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect();
    assert_eq!(timestamps.len(), FRAMES);
    for (i, timestamp) in timestamps.into_iter().enumerate() {
        assert_eq!(timestamp, 500_000_000 + i as u64 * 1_000_000_000 / 30);
    }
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
            "master.M4A",
            "--wav",
            "master-reference.wav",
            "--aac-kbps",
            "128",
        ],
    ));
    assert_eq!(output["codec"], "aac");
    assert_eq!(output["encode"], json!({"aac_kbps":128}));
    assert_eq!(output["target_reached"], true);
    assert!((output["encoded"]["integrated_lufs"].as_f64().unwrap() + 14.0).abs() <= 0.5);
    assert!(output["encoded"]["true_peak_dbtp"].as_f64().unwrap() <= -1.0);
    let probe = receipt(&run(root, &["probe", "master.M4A"]));
    assert_eq!(probe["duration"], SECONDS);
    assert_eq!(probe["tracks"].as_array().unwrap().len(), 1);
    assert_eq!(probe["tracks"][0]["codec"], "A_AAC");
    let bytes = fs::read(root.join("master.M4A")).unwrap();
    let movie = isobmff::open(bytes.as_slice()).unwrap();
    let CodecConfig::Aac(config) = &movie.tracks[0].entries[0].codec else {
        panic!("expected AAC config");
    };
    assert_eq!(parse_asc(&config.asc), Some((2, 48_000, 2)));
    assert_aac_bitrate(&movie.tracks[0], 128);
    assert_eq!(
        hound::WavReader::open(root.join("master-reference.wav"))
            .unwrap()
            .duration(),
        SAMPLES
    );
    let refused = run(root, &["decode", "master.M4A", "--json"]);
    assert_eq!(refused.status.code(), Some(2));
    let hint: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(hint["published"], false);
    assert_eq!(
        hint["hint"]["reason"],
        "audio input accepts only WAV output"
    );
    let command = hint["hint"]["command"].as_str().unwrap();
    assert_eq!(command, "av decode master.M4A --wav master.wav --json");
    let video_refusal = run(
        root,
        &["decode", "master.M4A", "--y4m", "out.y4m", "--json"],
    );
    assert_eq!(video_refusal.status.code(), Some(2));
    assert_eq!(video_refusal.stdout, refused.stdout);
    let args: Vec<_> = command.split_whitespace().skip(1).collect();
    let decoded = receipt(&run(root, &args));
    assert_eq!(decoded["frames"], 0);
    let audio =
        media_audio::Audio::read_wav(fs::File::open(root.join("master.wav")).unwrap()).unwrap();
    assert_eq!(audio.frames(), SAMPLES as usize);
    let meter = audio.measure().unwrap();
    assert!(
        (meter.integrated_lufs - output["encoded"]["integrated_lufs"].as_f64().unwrap()).abs()
            < 1e-6
    );

    let &[edit] = movie.tracks[0].edits.as_slice() else {
        panic!("expected one media edit on the decoded AAC fixture");
    };
    let gap = isobmff::Edit {
        segment_duration: 480,
        media_time: -1,
        media_rate: 0x10000,
    };
    for (name, edits) in [
        ("gap.m4a", vec![gap, edit]),
        ("segments.m4a", vec![edit, edit]),
    ] {
        let mut options = isobmff::WriterOptions::new(isobmff::Brand::Mp4);
        options.movie_timescale = movie.timescale;
        let mut writer =
            isobmff::Mp4Writer::new(fs::File::create(root.join(name)).unwrap(), options).unwrap();
        let mut config = isobmff::TrackConfig::new(movie.tracks[0].entries[0].clone(), 48_000);
        config.edits = edits;
        let track = writer.add_track(config).unwrap();
        for (i, sample) in movie.tracks[0].samples.iter().enumerate() {
            writer
                .write_sample(
                    track,
                    isobmff::WriteSample {
                        data: &movie.read_sample(bytes.as_slice(), 0, i).unwrap(),
                        duration: sample.duration,
                        composition_offset: 0,
                        is_sync: true,
                    },
                )
                .unwrap();
        }
        writer.finish().unwrap();
    }
    receipt(&run(root, &["decode", "gap.m4a", "--wav", "gap.wav"]));
    let mut gap = hound::WavReader::open(root.join("gap.wav")).unwrap();
    assert_eq!(gap.duration(), 480 + SAMPLES);
    let mut samples = gap.samples::<f32>().map(|sample| sample.unwrap());
    assert!(samples.by_ref().take(480 * 2).all(|sample| sample == 0.0));
    let decoded = hound::WavReader::open(root.join("master.wav")).unwrap();
    assert!(samples.eq(decoded.into_samples::<f32>().map(|sample| sample.unwrap())));
    let error = refusal(
        root,
        &["decode", "segments.m4a", "--wav", "segments.wav", "--json"],
        "unsupported AAC edit list",
    );
    let hint: Value = serde_json::from_slice(&error.stdout).unwrap();
    assert!(
        hint["hint"]["reason"]
            .as_str()
            .unwrap()
            .contains("priming trim")
    );
    let command = hint["hint"]["command"].as_str().unwrap();
    let nested = root.join("nested");
    fs::create_dir(&nested).unwrap();
    fs::rename(root.join("segments.m4a"), nested.join("segments.m4a")).unwrap();
    let error = refusal(
        root,
        &[
            "decode",
            "nested/segments.m4a",
            "--wav",
            "segments.wav",
            "--json",
        ],
        "unsupported AAC edit list",
    );
    let nested_hint: Value = serde_json::from_slice(&error.stdout).unwrap();
    assert!(nested_hint["hint"]["command"].as_str().unwrap().contains(
        "nested/segments.m4a.rewritten.mp4 && av decode nested/segments.m4a.rewritten.mp4"
    ));
    let bare = refusal(
        root,
        &["decode", "nested/segments.m4a", "--json"],
        "unsupported AAC edit list",
    );
    let bare_hint: Value = serde_json::from_slice(&bare.stdout).unwrap();
    assert_eq!(
        bare_hint["hint"]["command"],
        "ffmpeg -ignore_editlist 1 -i nested/segments.m4a -c copy -use_editlist 0 nested/segments.m4a.rewritten.mp4 && av decode nested/segments.m4a.rewritten.mp4 --wav nested/segments.wav --json"
    );
    assert!(
        command.contains("segments.m4a")
            && command.contains("&& av decode")
            && command.contains("--wav segments.wav --json")
    );
    assert!(!root.join("segments.wav").exists());
    // Supply the rewritten media directly so this test needs no ffmpeg binary.
    fs::copy(
        root.join("master.M4A"),
        nested.join("segments.m4a.rewritten.mp4"),
    )
    .unwrap();
    receipt(&run(
        root,
        &[
            "decode",
            "nested/segments.m4a.rewritten.mp4",
            "--wav",
            "segments.wav",
        ],
    ));
}

#[test]
fn video_timeline_with_audio_options_retries_render() {
    let root = fixture();
    let error = refusal(
        root.path(),
        &[
            "render",
            "timeline.json",
            "--out",
            "video.mp4",
            "--title",
            "Title",
            "--json",
        ],
        "av render does not write audio tags",
    );
    let hint: Value = serde_json::from_slice(&error.stdout).unwrap();
    assert_eq!(
        hint["hint"]["command"],
        "av render timeline.json --out video.mp4 --json"
    );
}

#[test]
fn mp4_codec_flags_refuse_invalid_values_and_webm() {
    let temp = tempfile::tempdir().unwrap();
    for output in ["out.m4a", "out.MP3", "no-extension"] {
        let error = run(temp.path(), &["render", "unused", "--out", output]);
        assert_eq!(error.status.code(), Some(64));
        assert!(String::from_utf8_lossy(&error.stderr).contains("av audio"));
        assert!(!temp.path().join(output).exists());
    }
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

fn u32_at(bytes: &[u8], pos: usize) -> u32 {
    u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap())
}

fn boxes(
    bytes: &[u8],
    parent: std::ops::Range<usize>,
    kind: &[u8; 4],
) -> Vec<std::ops::Range<usize>> {
    let mut matches = Vec::new();
    let mut at = parent.start;
    while at < parent.end {
        let size = u32_at(bytes, at) as usize;
        assert!(size >= 8 && size <= parent.end - at);
        if &bytes[at + 4..at + 8] == kind {
            matches.push(at + 8..at + size);
        }
        at += size;
    }
    matches
}

fn child(bytes: &[u8], parent: std::ops::Range<usize>, kind: &[u8; 4]) -> std::ops::Range<usize> {
    boxes(bytes, parent, kind).remove(0)
}

fn tracks(bytes: &[u8]) -> Vec<std::ops::Range<usize>> {
    boxes(bytes, child(bytes, 0..bytes.len(), b"moov"), b"trak")
}

fn sample_table(bytes: &[u8], track: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let mdia = child(bytes, track, b"mdia");
    let minf = child(bytes, mdia, b"minf");
    child(bytes, minf, b"stbl")
}

fn assert_raw_timing(bytes: &[u8]) {
    let tracks = tracks(bytes);
    let elst =
        |track: usize| &bytes[child(bytes, child(bytes, tracks[track].clone(), b"edts"), b"elst")];
    let video = elst(0);
    let audio = elst(1);
    for (edit, media_time) in [(video, 1), (audio, 1024)] {
        assert_eq!(edit.len(), 20);
        assert_eq!(u32_at(edit, 0), 0); // version and flags
        assert_eq!(u32_at(edit, 4), 1); // one entry
        assert_eq!(u32_at(edit, 8), SAMPLES); // in 48 kHz movie ticks
        assert_eq!(u32_at(edit, 12), media_time); // in track ticks
        assert_eq!(u32_at(edit, 16), 0x10000);
    }
    let ctts = &bytes[child(bytes, sample_table(bytes, tracks[0].clone()), b"ctts")];
    assert_eq!(u32_at(ctts, 0), 0); // unsigned composition offsets
    assert_eq!(ctts.len(), 8 + 8 * u32_at(ctts, 4) as usize);
    let mut pts = Vec::new();
    let mut offsets = Vec::new();
    for (count, offset) in ctts[8..]
        .chunks_exact(8)
        .map(|entry| (u32_at(entry, 0), u32_at(entry, 4)))
    {
        offsets.push(offset);
        for _ in 0..count {
            pts.push(pts.len() as u32 + offset);
        }
    }
    assert_eq!(
        (offsets.iter().min(), offsets.iter().max()),
        (Some(&0), Some(&3))
    );
    pts.sort_unstable();
    assert!(pts.into_iter().eq(1..=FRAMES as u32));
}

fn refusal(root: &std::path::Path, args: &[&str], reason: &str) -> std::process::Output {
    let output = run(root, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains(reason), "{stderr}");
    output
}

#[test]
fn mp4_preflight_caps_edit_and_group_description_entries() {
    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&((8 + body.len()) as u32).to_be_bytes(), &kind[..], body].concat()
    }
    fn group(version: u8, count: u32) -> Vec<u8> {
        let mut body = vec![version, 0, 0, 0];
        body.extend(b"roll");
        if version >= 1 {
            body.extend(2u32.to_be_bytes());
        }
        if version >= 2 {
            body.extend(0u32.to_be_bytes());
        }
        body.extend(count.to_be_bytes());
        boxed(b"sgpd", &body)
    }
    let track =
        |kind: &[u8; 4], children: &[u8]| boxed(b"moov", &boxed(b"trak", &boxed(kind, children)));
    let sample_groups = |groups: &[u8]| track(b"mdia", &boxed(b"minf", &boxed(b"stbl", groups)));
    let fragment = |groups: &[u8]| boxed(b"moof", &boxed(b"traf", groups));

    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("nested")).unwrap();
    let input = "nested/tables.mp4";
    let ftyp = boxed(b"ftyp", b"isom\0\0\0\0isom");
    let mut elst = [0, 0, 0, 0, 0, 0, 0, 17].to_vec();
    elst.extend([0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 0].repeat(17));
    let write = |boxes: &[u8]| {
        fs::write(root.path().join(input), [&ftyp[..], boxes].concat()).unwrap();
    };
    let check = |args: &[&str], reason: &str, command: &str| {
        let refused = refusal(root.path(), args, reason);
        let hint: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(hint["hint"]["command"], command);
    };
    write(&track(b"edts", &boxed(b"elst", &elst)));
    let edit_rewrite = "ffmpeg -ignore_editlist 1 -i nested/tables.mp4 -c copy -use_editlist 0 nested/tables.mp4.rewritten.mp4";
    let edit_limit = "elst box has 17 entries, exceeding the cap of 16";
    check(
        &["probe", input, "--json"],
        edit_limit,
        &format!("{edit_rewrite} && av probe nested/tables.mp4.rewritten.mp4 --json"),
    );
    check(
        &[
            "decode",
            input,
            "--json",
            "--y4m",
            "out.y4m",
            "--framemd5",
            "out.md5",
            "--wav",
            "out.wav",
            "--max-output-bytes",
            "12000",
        ],
        edit_limit,
        &format!(
            "{edit_rewrite} && av decode nested/tables.mp4.rewritten.mp4 --json --y4m out.y4m --framemd5 out.md5 --wav out.wav --max-output-bytes 12000"
        ),
    );

    let group_rewrite = "ffmpeg -n -i nested/tables.mp4 -sn -dn -c:v libx264 -pix_fmt yuv420p -c:a aac nested/tables.mp4.rewritten.mp4 && av probe nested/tables.mp4.rewritten.mp4 --json";
    let group_limit = "sgpd box has 257 entries, exceeding the cap of 256";
    // Stub tables suffice: preflight reads the declaration before demux.
    for version in [0, 1, 2, 255] {
        write(&sample_groups(&group(version, 257)));
        check(&["probe", input, "--json"], group_limit, group_rewrite);
    }
    write(&fragment(&group(1, 257)));
    check(&["probe", input, "--json"], group_limit, group_rewrite);

    let stub = group(1, 256);
    write(&[sample_groups(&stub), fragment(&stub.repeat(256))].concat());
    check(
        &["probe", input, "--json"],
        "sgpd boxes have at least 65792 entries in total, exceeding the file cap of 65536",
        group_rewrite,
    );
}

#[test]
fn mp4_probe_refuses_large_and_malformed_inputs() {
    let (root, _) = render_mp4(&[]);
    let root = root.path();
    let bytes = fs::read(root.join("output.MP4")).unwrap();
    let huge = root.join("huge.mp4");
    fs::write(&huge, &bytes[..12]).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&huge)
        .unwrap()
        .set_len(256 * 1024 * 1024 + 1)
        .unwrap();
    refusal(root, &["probe", "huge.mp4"], "INPUT_LIMIT");

    let table = sample_table(&bytes, tracks(&bytes)[0].clone());
    let stts = child(&bytes, table.clone(), b"stts").start;
    let stsz = child(&bytes, table, b"stsz").start;
    assert_eq!(u32_at(&bytes, stsz + 4), 0);
    for (offset, reason) in [
        (stts + 8, "timing run sample count"),
        (stsz + 8, "sample count"),
        (stsz + 12, "exceeds remaining input"),
    ] {
        let mut damaged = bytes.clone();
        damaged[offset..offset + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        fs::write(root.join("damaged.mp4"), damaged).unwrap();
        refusal(root, &["probe", "damaged.mp4"], reason);
        refusal(root, &["decode", "damaged.mp4", "--y4m", "no.y4m"], reason);
    }
    fs::write(root.join("damaged.mp4"), &bytes[..bytes.len() - 1]).unwrap();
    refusal(root, &["probe", "damaged.mp4"], "truncated mdat");
    refusal(
        root,
        &["decode", "damaged.mp4", "--y4m", "no.y4m"],
        "truncated mdat",
    );
    assert!(!root.join("no.y4m").exists());

    let mut trimmed = bytes;
    let edts = child(&trimmed, tracks(&trimmed)[0].clone(), b"edts");
    let elst = child(&trimmed, edts, b"elst").start;
    trimmed[elst + 8..elst + 12].copy_from_slice(&(SAMPLES - 4800).to_be_bytes());
    fs::write(root.join("trimmed.mp4"), trimmed).unwrap();
    refusal(
        root,
        &["decode", "trimmed.mp4", "--y4m", "no.y4m"],
        "unsupported AVC trimming edit list",
    );
    assert!(!root.join("no.y4m").exists());
}

#[test]
fn mp4_decode_refuses_huge_sps_before_decoding() {
    let root = tempfile::tempdir().unwrap();
    let mut bits = BitWriter::new();
    bits.write_bytes(&[66, 0, 62]); // baseline, level 6.2
    for value in [0, 0, 0, 0, 1] {
        bits.write_ue(value);
    }
    bits.write_bit(false); // gaps_in_frame_num_value_allowed_flag
    bits.write_ue(512); // 513 macroblocks, wider than 8192
    bits.write_ue(3);
    for flag in [true, true, false, false] {
        bits.write_bit(flag);
    }
    bits.rbsp_trailing();
    let mut nal = vec![0x67];
    nal.extend(craft_media::bitstream::escape_rbsp(&bits.finish()));
    let mut writer = isobmff::Mp4Writer::new(
        fs::File::create(root.path().join("sps.mp4")).unwrap(),
        isobmff::WriterOptions::new(isobmff::Brand::Mp4),
    )
    .unwrap();
    let track = writer
        .add_track(isobmff::TrackConfig::new(
            isobmff::SampleEntry::avc(isobmff::AvcConfig::new(vec![nal], vec![], 4), 64, 64),
            30,
        ))
        .unwrap();
    writer
        .write_sample(
            track,
            isobmff::WriteSample {
                data: &[0, 0, 0, 1, 0x65],
                duration: 1,
                composition_offset: 0,
                is_sync: true,
            },
        )
        .unwrap();
    writer.finish().unwrap();
    refusal(
        root.path(),
        &["decode", "sps.mp4", "--y4m", "no.y4m"],
        "coded dimensions exceed 8192x8192",
    );
    assert!(!root.path().join("no.y4m").exists());
}

#[test]
fn mp4_refuses_odd_dimensions_and_webm_accepts_uppercase_extension() {
    let root = fixture();
    let root = root.path();
    let path = root.join("timeline.json");
    let mut timeline: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    timeline["duration_s"] = json!(1);
    timeline["video"]["segments"][0]["duration_s"] = json!(1);
    timeline["chapters"] = json!([{"t": 0, "title": "Start"}]);
    timeline["video"]["width"] = json!(33);
    fs::write(&path, timeline.to_string()).unwrap();
    refusal(
        root,
        &["render", "timeline.json", "--out", "odd.MP4"],
        "MP4 requires even dimensions",
    );
    assert!(!root.join("odd.MP4").exists());
    timeline["video"]["width"] = json!(32);
    timeline["video"]["height"] = json!(32);
    fs::write(&path, timeline.to_string()).unwrap();
    receipt(&run(
        root,
        &["render", "timeline.json", "--out", "small.WEBM"],
    ));
    let bytes = fs::read(root.join("small.WEBM")).unwrap();
    assert_eq!(media_webm::Demuxer::new(&bytes).unwrap().tracks.len(), 2);
}
