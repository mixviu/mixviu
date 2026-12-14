use serde_json::Value;
use std::{fs, path::Path, process::{Command, Output}};
use tempfile::TempDir;

fn run(root: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_av")).current_dir(root.path()).args(args).output().unwrap()
}

fn ok(root: &TempDir, args: &[&str]) -> Value {
    let out = run(root, args);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn png(path: &Path, rgb: [u8; 4], metadata: bool) {
    let mut info = png::Info::with_size(32, 24);
    info.color_type = png::ColorType::Rgba;
    if metadata {
        info.icc_profile = Some(craft_cms::builtin::srgb_v2().into());
        info.exif_metadata = Some(b"II*\0\x08\0\0\0\0\0\0\0\0\0".as_slice().into());
    }
    let mut enc = png::Encoder::with_info(fs::File::create(path).unwrap(), info).unwrap();
    if metadata {
        enc.add_itxt_chunk("XML:com.adobe.xmp".into(), "<x:xmpmeta/>".into()).unwrap();
    }
    enc.write_header().unwrap().write_image_data(&rgb.repeat(32 * 24)).unwrap();
}

fn pixel(path: &Path) -> [u8; 4] {
    let bytes = fs::read(path).unwrap();
    let image = craft_image_codecs::decode(&bytes).unwrap();
    image.to_rgba8()[0..4].try_into().unwrap()
}

fn round_trip(ext: &str, alpha: u8, lossless: bool, tolerance: u8) {
    let root = tempfile::tempdir().unwrap();
    let expected = [81, 103, 144, alpha];
    png(&root.path().join("source.png"), expected, false);
    let target = format!("result.{ext}");
    let mut args = vec!["convert", "source.png", &target];
    if lossless { args.push("--lossless"); }
    ok(&root, &args);
    let info = ok(&root, &["probe", &target, "--json"]);
    assert_eq!(info["width"], 32);
    assert_eq!(info["height"], 24);
    assert_eq!(info["frames"], 1);
    if ext != "png" {
        ok(&root, &["convert", &target, "result.png"]);
    }
    let got = pixel(&root.path().join("result.png"));
    assert!(got.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= tolerance), "{ext}: {got:?}");
}

#[test] fn png_round_trip() { round_trip("png", 192, false, 0); }
#[test] fn jpeg_round_trip() { round_trip("jpg", 255, false, 5); }
#[test] fn avif_round_trip() { round_trip("avif", 192, false, 10); }
#[test] fn webp_lossy_round_trip() { round_trip("webp", 192, false, 10); }
#[test] fn webp_lossless_round_trip() { round_trip("webp", 192, true, 0); }
#[test] fn gif_round_trip() { round_trip("gif", 255, false, 0); }

#[test]
fn options_and_batch() {
    let root = tempfile::tempdir().unwrap();
    png(&root.path().join("first.png"), [81, 103, 144, 255], true);
    let info = ok(&root, &["probe", "first.png"]);
    assert_eq!(info["exif"], true);
    assert_eq!(info["xmp"], true);
    ok(&root, &["convert", "first.png", "small.webp", "--lossless", "--max-size", "16", "--strip"]);
    let info = ok(&root, &["probe", "small.webp"]);
    assert_eq!(info["width"], 16);
    assert_eq!(info["height"], 12);
    assert_eq!(info["colour_profile"], "icc");
    assert_eq!(info["exif"], false);
    assert_eq!(info["xmp"], false);
    ok(&root, &["convert", "first.png", "sized.png", "--size", "12x24", "--srgb"]);
    let info = ok(&root, &["probe", "sized.png"]);
    assert_eq!(info["width"], 12);
    assert_eq!(info["height"], 24);
    assert_eq!(info["icc_bytes"], Value::Null);
    ok(&root, &["convert", "first.png", "large.png", "--max-size", "64"]);
    assert_eq!(ok(&root, &["probe", "large.png"])["width"], 32);
    ok(&root, &["convert", "first.png", "one.jpg", "--quality", "0"]);
    ok(&root, &["convert", "first.png", "two.jpg", "--quality", "100"]);
    ok(&root, &["convert", "one.jpg", "two.jpg", "--srgb", "--strip", "--to", "avif", "--out", "made"]);
    assert!(root.path().join("made/one.avif").is_file());
    assert!(root.path().join("made/two.avif").is_file());
    assert_eq!(ok(&root, &["convert", "one.jpg", "plan.webp", "--dry-run"])["published"], false);
    assert!(!root.path().join("plan.webp").exists());
}

#[test]
fn lossy_png_refusal() {
    let root = tempfile::tempdir().unwrap();
    let out = run(&root, &["convert", "picture one.jpg", "out image.png", "--quality", "40", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["hint"]["command"], "av convert 'picture one.jpg' 'out image.png'");
    assert!(json["hint"]["reason"].as_str().unwrap().contains("lossless"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Try:"));
    assert!(!run(&root, &["convert", "source.png", "out.jpg", "--lossless"]).status.success());
    assert!(!run(&root, &["convert", "source.png", "out.avif", "--lossless"]).status.success());
}

#[test]
fn video_image_jobs() {
    let root = tempfile::tempdir().unwrap();
    png(&root.path().join("first.png"), [100, 120, 140, 255], false);
    png(&root.path().join("next.png"), [160, 130, 100, 255], false);
    ok(&root, &["slideshow", "first.png", "next.png", "short.webm", "--each", "0.1s", "--size", "32x24"]);
    ok(&root, &["frame", "short.webm", "frame.jpg", "--at", "0:00.04"]);
    assert_eq!(ok(&root, &["probe", "frame.jpg"])["width"], 32);
    ok(&root, &["thumbs", "short.webm", "thumbs", "--every", "0.1s", "--max-size", "16"]);
    assert_eq!(ok(&root, &["probe", "thumbs/000001.png"])["width"], 16);
    assert_eq!(ok(&root, &["frames", "short.webm", "frames", "--fps", "10"])["frames"], 2);
    ok(&root, &["gif", "short.webm", "clip.gif", "--from", "0", "--to", "0.15s",
        "--width", "16", "--fps", "12", "--loop", "3"]);
    let info = ok(&root, &["probe", "clip.gif"]);
    assert_eq!(info["frames"], 2);
    assert_eq!(info["width"], 16);
    let bytes = fs::read(root.path().join("clip.gif")).unwrap();
    assert_eq!(craft_gif::scan(&bytes, 100).unwrap().loop_count, Some(3));
    ok(&root, &["convert", "clip.gif", "from-gif.mp4"]);
    ok(&root, &["convert", "from-gif.mp4", "back.gif"]);
    assert_eq!(ok(&root, &["probe", "back.gif"])["animated"], true);
}

#[test]
fn hevc_refusal() {
    let root = tempfile::tempdir().unwrap();
    png(&root.path().join("still.png"), [75, 103, 140, 255], false);
    ok(&root, &["slideshow", "still.png", "avc.mp4", "--each", "0.1s"]);
    let mut bytes = fs::read(root.path().join("avc.mp4")).unwrap();
    let mut entries = 0;
    for i in 0..bytes.len() - 4 {
        if &bytes[i..i+4] == b"avc1" {
            bytes[i..i+4].copy_from_slice(b"hvc1");
            entries += 1;
        }
    }
    assert!(entries > 0);
    fs::write(root.path().join("phone clip.mp4"), bytes).unwrap();
    let out = run(&root, &["probe", "phone clip.mp4", "--json"]);
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["hint"]["command"], "ffmpeg -i 'phone clip.mp4' -c:v libaom-av1 -c:a libopus 'phone clip.mp4.av1.webm' && av probe 'phone clip.mp4.av1.webm'");
    assert!(json["hint"]["reason"].as_str().unwrap().contains("patent-encumbered"));
}
