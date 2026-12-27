#![cfg(all(feature = "image-jpeg", feature = "image-webp"))]

mod common;

use common::{ok, png_rgba, run};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, time::Instant};
use tempfile::TempDir;

/// A synthetic high-contrast test card: rows of text-like glyphs drawn from
/// black strokes 1-3 px wide on white. Never a real screenshot.
fn card(width: usize, height: usize) -> Vec<u8> {
    let mut seed = 0x2545_f491_u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize
    };
    let mut ink = vec![false; width * height];
    for line in (4..height.saturating_sub(16)).step_by(20) {
        for glyph in (4..width.saturating_sub(11)).step_by(8) {
            if next() % 7 == 0 {
                continue;
            }
            for _ in 0..1 + next() % 3 {
                let (x, stroke) = (glyph + next() % 6, 1 + next() % 3);
                let (top, tall) = (line + next() % 4, 6 + next() % 7);
                for y in top..top + tall {
                    ink[y * width + x..][..stroke].fill(true);
                }
            }
            if next() % 2 == 0 {
                let y = line + next() % 12;
                ink[y * width + glyph..][..6].fill(true);
            }
        }
    }
    ink.iter()
        .flat_map(|&ink| if ink { [0, 0, 0] } else { [255, 255, 255] })
        .collect()
}

fn write_png(path: &Path, width: usize, height: usize, rgb: &[u8]) {
    let mut info = png::Info::with_size(width as u32, height as u32);
    info.color_type = png::ColorType::Rgb;
    png::Encoder::with_info(fs::File::create(path).unwrap(), info)
        .unwrap()
        .write_header()
        .unwrap()
        .write_image_data(rgb)
        .unwrap();
}

fn read_rgb(path: &Path) -> Vec<u8> {
    png_rgba(&fs::read(path).unwrap())
        .chunks_exact(4)
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect()
}

fn regions(root: &TempDir, name: &str, list: Value) {
    fs::write(
        root.path().join(name),
        json!({ "regions": list }).to_string(),
    )
    .unwrap();
}

fn rect(op: &str, [x, y, w, h]: [usize; 4]) -> Value {
    json!({"op": op, "x": x, "y": y, "w": w, "h": h})
}

fn inside([x, y, w, h]: [usize; 4], px: usize, py: usize) -> bool {
    (x..x + w).contains(&px) && (y..y + h).contains(&py)
}

/// The sum of absolute neighbour differences inside a rectangle.
fn energy(rgb: &[u8], width: usize, [x, y, w, h]: [usize; 4]) -> u64 {
    let at = |px: usize, py: usize, c: usize| i64::from(rgb[(py * width + px) * 3 + c]);
    let mut sum = 0;
    for py in y..y + h {
        for px in x..x + w {
            for c in 0..3 {
                if px + 1 < x + w {
                    sum += at(px + 1, py, c).abs_diff(at(px, py, c));
                }
                if py + 1 < y + h {
                    sum += at(px, py + 1, c).abs_diff(at(px, py, c));
                }
            }
        }
    }
    sum
}

fn sha256(path: &Path) -> String {
    Sha256::digest(fs::read(path).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

const W: usize = 480;
const H: usize = 288;

fn setup() -> (TempDir, Vec<u8>) {
    let root = tempfile::tempdir().unwrap();
    let pixels = card(W, H);
    write_png(&root.path().join("card.png"), W, H, &pixels);
    (root, pixels)
}

#[test]
fn a_cover_destroys_strokes_and_leaves_the_rest() {
    let (root, original) = setup();
    let cover = [48, 40, 320, 200];
    regions(&root, "regions.json", json!([rect("cover", cover)]));
    let receipt = ok(
        &root,
        &[
            "redact",
            "card.png",
            "out.png",
            "--regions",
            "regions.json",
            "--json",
        ],
    );
    let output = read_rgb(&root.path().join("out.png"));
    let before = energy(&original, W, cover);
    let after = energy(&output, W, cover);
    assert!(before > 0);
    assert!(
        after * 50 < before,
        "covered energy {after} is not below 2% of {before}"
    );
    for (i, (a, b)) in original.chunks(3).zip(output.chunks(3)).enumerate() {
        if !inside(cover, i % W, i / W) {
            assert_eq!(a, b, "pixel {} {} changed outside the cover", i % W, i / W);
        }
    }
    assert_eq!(receipt["published"], true);
    assert_eq!(receipt["in_sha256"], sha256(&root.path().join("card.png")));
    assert_eq!(receipt["out_sha256"], sha256(&root.path().join("out.png")));
    assert_eq!(receipt["width"], W);
    assert_eq!(receipt["height"], H);
    assert_eq!(receipt["factor"], 24);
    assert_eq!(receipt["regions"], json!([rect("cover", cover)]));
}

#[test]
fn later_entries_win() {
    let (root, original) = setup();
    let all = [0, 0, W, H];
    let keep = [100, 96, 64, 40];
    regions(&root, "cover.json", json!([rect("cover", all)]));
    regions(
        &root,
        "cover-keep.json",
        json!([rect("cover", all), rect("keep", keep)]),
    );
    regions(
        &root,
        "keep-cover.json",
        json!([rect("keep", keep), rect("cover", all)]),
    );
    for name in ["cover", "cover-keep", "keep-cover"] {
        ok(
            &root,
            &[
                "redact",
                "card.png",
                &format!("{name}.png"),
                "--regions",
                &format!("{name}.json"),
                "--factor",
                "16",
            ],
        );
    }
    let covered = read_rgb(&root.path().join("cover.png"));
    let cover_keep = read_rgb(&root.path().join("cover-keep.png"));
    let keep_cover = read_rgb(&root.path().join("keep-cover.png"));
    assert_eq!(keep_cover, covered);
    assert_ne!(covered, original);
    for i in 0..W * H {
        let expected = if inside(keep, i % W, i / W) {
            &original
        } else {
            &covered
        };
        assert_eq!(
            cover_keep[i * 3..][..3],
            expected[i * 3..][..3],
            "pixel {i}"
        );
    }
}

#[test]
fn output_carries_no_metadata_or_profile() {
    let root = tempfile::tempdir().unwrap();
    let mut info = png::Info::with_size(64, 48);
    info.color_type = png::ColorType::Rgba;
    info.icc_profile = Some(craft_cms::builtin::srgb_v2().into());
    info.exif_metadata = Some(b"II*\0\x08\0\0\0\0\0\0\0\0\0".as_slice().into());
    let mut enc = png::Encoder::with_info(
        fs::File::create(root.path().join("tagged.png")).unwrap(),
        info,
    )
    .unwrap();
    enc.add_itxt_chunk("XML:com.adobe.xmp".into(), "<x:xmpmeta/>".into())
        .unwrap();
    enc.write_header()
        .unwrap()
        .write_image_data(&[200, 40, 90, 128].repeat(64 * 48))
        .unwrap();
    regions(
        &root,
        "regions.json",
        json!([rect("cover", [0, 0, 32, 48])]),
    );
    for out in ["clean.png", "clean.jpg", "clean.webp"] {
        ok(
            &root,
            &["redact", "tagged.png", out, "--regions", "regions.json"],
        );
        let info = ok(&root, &["probe", out, "--json"]);
        assert_eq!(info["exif"], false, "{out}");
        assert_eq!(info["xmp"], false, "{out}");
        assert_eq!(info["colour_profile"], "unspecified", "{out}");
        assert_eq!(info["alpha"], false, "{out}");
    }
    // Half-transparent colour flattens over black.
    let pixel = read_rgb(&root.path().join("clean.png"));
    for (got, want) in pixel[63 * 3..][..3].iter().zip([100u8, 20, 45]) {
        assert!(got.abs_diff(want) <= 1, "{:?}", &pixel[63 * 3..][..3]);
    }
}

fn refused(root: &TempDir, args: &[&str], reason: &str, command: &str) {
    let mut argv = vec!["redact"];
    argv.extend(args);
    argv.push("--json");
    let output = run(root, &argv);
    assert_eq!(output.status.code(), Some(2), "{args:?}");
    let receipt: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{args:?}: {}", String::from_utf8_lossy(&output.stderr)));
    assert_eq!(receipt["published"], false);
    let hint = &receipt["hint"];
    assert!(
        hint["reason"].as_str().unwrap().contains(reason),
        "{args:?}: {hint}"
    );
    assert!(
        hint["command"].as_str().unwrap().contains(command),
        "{args:?}: {hint}"
    );
    assert!(!root.path().join("out.png").exists(), "{args:?}");
}

#[test]
fn mistakes_are_refused_with_a_hint() {
    let (root, _) = setup();
    let base = ["card.png", "out.png", "--regions"];
    let with = |file: &'static str| {
        let mut args = base.to_vec();
        args.push(file);
        args
    };
    let mut low = with("ok.json");
    low.extend(["--factor", "15"]);
    let mut unknown = with("ok.json");
    unknown.push("--blur");
    regions(&root, "ok.json", json!([rect("cover", [0, 0, 10, 10])]));
    refused(
        &root,
        &low,
        "below the floor of 16",
        "av redact card.png out.png --regions ok.json --factor 16 --json",
    );
    regions(
        &root,
        "outside.json",
        json!([rect("cover", [400, 0, 81, 10])]),
    );
    refused(
        &root,
        &with("outside.json"),
        "480x288 image",
        "av redact card.png",
    );
    regions(&root, "empty.json", json!([]));
    refused(&root, &with("empty.json"), "empty", "av redact card.png");
    regions(&root, "keeps.json", json!([rect("keep", [0, 0, 10, 10])]));
    refused(&root, &with("keeps.json"), "no cover", "av redact card.png");
    regions(
        &root,
        "blur.json",
        json!([{"op": "blur", "x": 0, "y": 0, "w": 10, "h": 10}]),
    );
    refused(&root, &with("blur.json"), "\"blur\"", "av redact card.png");
    fs::write(
        root.path().join("fraction.json"),
        r#"{"regions":[{"op":"cover","x":0,"y":0,"w":10.5,"h":10}]}"#,
    )
    .unwrap();
    refused(
        &root,
        &with("fraction.json"),
        "w is 10.5",
        "av redact card.png",
    );
    refused(
        &root,
        &with("missing.json"),
        "does not exist",
        "--regions missing.json",
    );
    refused(
        &root,
        &["absent.png", "out.png", "--regions", "ok.json"],
        "does not exist",
        "av redact absent.png",
    );
    refused(
        &root,
        &["card.png", "out.gif", "--regions", "ok.json"],
        "writes PNG, JPEG, AVIF and WebP",
        "av redact card.png out.png --regions ok.json",
    );
    refused(
        &root,
        &unknown,
        "--blur is not an option",
        "av redact card.png out.png --regions ok.json --json",
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "timing needs a release build")]
fn a_4k_frame_covers_in_under_two_seconds() {
    let root = tempfile::tempdir().unwrap();
    let (w, h) = (3840, 2160);
    write_png(&root.path().join("4k.png"), w, h, &card(w, h));
    regions(&root, "all.json", json!([rect("cover", [0, 0, w, h])]));
    let started = Instant::now();
    ok(
        &root,
        &["redact", "4k.png", "4k-out.png", "--regions", "all.json"],
    );
    let elapsed = started.elapsed();
    println!("av redact 3840x2160 full-frame cover: {elapsed:?}");
    assert!(elapsed.as_secs_f64() < 2.0, "{elapsed:?}");
}

#[test]
fn regions_apply_to_the_upright_picture() {
    // A 2x1 WebP tagged EXIF orientation 6 displays as 1x2. Regions are in
    // displayed coordinates, so (0,1) is inside it; before the fix the
    // stored 2x1 frame refused it as out of range.
    let root = tempfile::tempdir().unwrap();
    let file = fs::File::create(root.path().join("oriented.webp")).unwrap();
    let mut webp = image_webp::WebPEncoder::new(file);
    webp.set_exif_metadata(
        b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec(),
    );
    webp.encode(&[255, 0, 0, 0, 0, 255], 2, 1, image_webp::ColorType::Rgb8)
        .unwrap();
    regions(
        &root,
        "upright.json",
        json!([rect("cover", [0, 1, 1, 1]), rect("keep", [0, 1, 1, 1])]),
    );
    ok(
        &root,
        &[
            "redact",
            "oriented.webp",
            "upright.png",
            "--regions",
            "upright.json",
        ],
    );
    assert_eq!(
        png_rgba(&fs::read(root.path().join("upright.png")).unwrap()),
        [255, 0, 0, 255, 0, 0, 255, 255]
    );
}
