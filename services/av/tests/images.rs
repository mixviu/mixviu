#![cfg(all(
    feature = "image-jpeg",
    feature = "image-avif",
    feature = "image-webp",
    feature = "image-gif"
))]

use serde_json::Value;
use std::{
    fs, io,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Output},
};
use tempfile::TempDir;

fn run(root: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_av"))
        .current_dir(root.path())
        .args(args)
        .output()
        .unwrap()
}

fn ok(root: &TempDir, args: &[&str]) -> Value {
    let out = run(root, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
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
        enc.add_itxt_chunk("XML:com.adobe.xmp".into(), "<x:xmpmeta/>".into())
            .unwrap();
    }
    enc.write_header()
        .unwrap()
        .write_image_data(&rgb.repeat(32 * 24))
        .unwrap();
}

#[test]
fn frame_exports_use_bounded_file_descriptors() {
    const FD_LIMIT: libc::rlim_t = 80;
    let root = tempfile::tempdir().unwrap();
    png(&root.path().join("slide.png"), [100, 120, 140, 255], false);
    ok(
        &root,
        &["slideshow", "slide.png", "long.mp4", "--each", "3s"],
    );
    for args in [
        &["frames", "long.mp4", "frames"][..],
        &["thumbs", "long.mp4", "thumbs", "--every", "0.033s"][..],
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_av"));
        child.current_dir(root.path()).args(args);
        // SAFETY: only async-signal-safe rlimit calls run before exec. The
        // lowered soft limit applies to the av child, leaving other tests alone.
        unsafe {
            child.pre_exec(|| {
                let mut limit = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
                    return Err(io::Error::last_os_error());
                }
                limit.rlim_cur = FD_LIMIT;
                if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let result = child.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let receipt: Value = serde_json::from_slice(&result.stdout).unwrap();
        let frames = receipt["frames"].as_u64().unwrap();
        assert!(frames > FD_LIMIT);
        let output = root.path().join(args[2]);
        assert_eq!(fs::read_dir(&output).unwrap().count() as u64, frames);
        assert!(output.join(format!("{frames:06}.png")).is_file());
    }

    let partial = root.path().join("partial");
    fs::create_dir(&partial).unwrap();
    fs::write(partial.join("000070.png"), b"existing").unwrap();
    let result = run(&root, &["frames", "long.mp4", "partial", "--json"]);
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("Retry in a fresh output directory."),
        "{stderr}"
    );
    let hint: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        hint["hint"]["command"],
        "av frames long.mp4 partial.retry-1 --json"
    );
    assert_eq!(fs::read_dir(&partial).unwrap().count(), 65);
    assert!(partial.join("000064.png").is_file());
    assert_eq!(fs::read(partial.join("000070.png")).unwrap(), b"existing");
}

fn pixel(path: &Path) -> [u8; 4] {
    let bytes = fs::read(path).unwrap();
    png_rgba(&bytes)[0..4].try_into().unwrap()
}

// Decode the PNG written by the CLI independently of av's still image path.
fn png_rgba(bytes: &[u8]) -> Vec<u8> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().unwrap();
    let mut data = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut data).unwrap();
    data.truncate(frame.buffer_size());
    match frame.color_type {
        png::ColorType::Rgb => data
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::Rgba => data,
        other => panic!("expected RGB or RGBA, got {other:?}"),
    }
}

#[cfg(feature = "image-svg")]
#[test]
fn svg_convert_rasterises_at_4k() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("in.svg"),
        include_bytes!("fixtures/still.svg"),
    )
    .unwrap();
    for output in ["out.png", "out.avif"] {
        ok(&root, &["convert", "in.svg", output, "--size", "3840x2160"]);
        let info = ok(&root, &["probe", output]);
        assert_eq!(
            (info["width"].as_u64(), info["height"].as_u64()),
            (Some(3840), Some(2160))
        );
        let png = if output == "out.avif" {
            ok(&root, &["convert", output, "decoded.png"]);
            "decoded.png"
        } else {
            output
        };
        let pixels = png_rgba(&fs::read(root.path().join(png)).unwrap());
        for (x, y, expected) in [
            (240, 240, [255u8, 0, 0, 255]),
            (1920, 1080, [0, 0, 255, 255]),
        ] {
            let at = (y * 3840 + x) * 4;
            let tolerance = if output == "out.avif" { 12 } else { 0 };
            assert!(
                pixels[at..at + 4]
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| a.abs_diff(b) <= tolerance)
            );
        }
    }
}

#[cfg(feature = "image-svg")]
#[test]
fn svg_convert_uses_intrinsic_size_and_fits_max_size() {
    let root = tempfile::tempdir().unwrap();
    let svg = include_str!("fixtures/still.svg");
    for source in [
        svg.to_owned(),
        svg.replace(" width=\"160\" height=\"90\" viewBox", " viewBox"),
    ] {
        fs::write(root.path().join("in.svg"), source).unwrap();
        for (output, args, dimensions) in [
            ("intrinsic.png", &[][..], (160, 90)),
            ("fitted.png", &["--max-size", "80"][..], (80, 45)),
        ] {
            let mut command = vec!["convert", "in.svg", output];
            command.extend_from_slice(args);
            ok(&root, &command);
            let info = ok(&root, &["probe", output]);
            assert_eq!(
                (
                    info["width"].as_u64().unwrap(),
                    info["height"].as_u64().unwrap()
                ),
                dimensions
            );
            fs::remove_file(root.path().join(output)).unwrap();
        }
    }
}

#[cfg(feature = "image-svg")]
#[test]
fn svg_convert_fits_a_large_intrinsic_size() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("in.svg"),
        "<svg xmlns='http://www.w3.org/2000/svg' width='20000' height='10000'><rect width='20000' height='10000'/></svg>",
    )
    .unwrap();
    ok(
        &root,
        &["convert", "in.svg", "fitted.png", "--max-size", "512"],
    );
    let info = ok(&root, &["probe", "fitted.png"]);
    assert_eq!(
        (info["width"].as_u64(), info["height"].as_u64()),
        (Some(512), Some(256))
    );
    let output = run(&root, &["convert", "in.svg", "intrinsic.png"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("SVG raster target side limit"));
}

#[cfg(feature = "image-svg")]
#[test]
fn svg_convert_writes_one_gif_frame() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("in.svg"),
        include_bytes!("fixtures/still.svg"),
    )
    .unwrap();
    ok(&root, &["convert", "in.svg", "out.gif"]);
    let bytes = fs::read(root.path().join("out.gif")).unwrap();
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut gif = options.read_info(bytes.as_slice()).unwrap();
    assert_eq!((gif.width(), gif.height()), (160, 90));
    let frame = gif.read_next_frame().unwrap().unwrap();
    assert_eq!(&frame.buffer[..4], &[255, 0, 0, 255]);
    assert!(gif.read_next_frame().unwrap().is_none());
}

#[cfg(feature = "image-svg")]
#[test]
fn svg_convert_accepts_embedded_raster_formats() {
    use std::fmt::Write as _;

    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("in.svg");
    fs::write(
        &source,
        "<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'><rect width='8' height='8' fill='red'/></svg>",
    )
    .unwrap();
    for (raster, format, extra) in [
        ("a.png", "png", &[][..]),
        ("a.jpg", "jpeg", &[][..]),
        ("a.gif", "gif", &[][..]),
        ("a.webp", "webp", &[][..]),
        ("lossless.webp", "webp", &["--lossless"][..]),
    ] {
        let mut args = vec!["convert", "in.svg", raster];
        args.extend_from_slice(extra);
        ok(&root, &args);
        let mut svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'><image href='data:image/{format},"
        );
        for byte in fs::read(root.path().join(raster)).unwrap() {
            write!(svg, "%{byte:02X}").unwrap();
        }
        svg.push_str("'/></svg>");
        fs::write(root.path().join("embedded.svg"), svg).unwrap();
        ok(&root, &["convert", "embedded.svg", "out.png"]);
        let [red, green, blue, alpha] = pixel(&root.path().join("out.png"));
        assert!(
            red >= 240 && green <= 15 && blue <= 15,
            "{raster}: {red}, {green}, {blue}"
        );
        assert_eq!(alpha, 255, "{raster}");
        fs::remove_file(root.path().join("out.png")).unwrap();
    }
}

#[cfg(feature = "image-svg")]
#[test]
fn svg_convert_preserves_straight_alpha_and_refuses_text_and_external_hrefs() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("in.svg");
    let svg = |body: &str| {
        format!("<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'>{body}</svg>")
    };
    fs::write(
        &path,
        svg("<rect width='8' height='8' fill='red' opacity='.5'/>"),
    )
    .unwrap();
    ok(&root, &["convert", "in.svg", "alpha.png"]);
    assert_eq!(pixel(&root.path().join("alpha.png")), [255, 0, 0, 128]);
    for (body, reason) in [
        ("<text>label</text>", "convert text to paths first"),
        (
            "<image href='https://example.com/logo.png'/>",
            "external href",
        ),
        ("<image href='&#102;ile:///tmp/logo.png'/>", "external href"),
    ] {
        fs::write(&path, svg(body)).unwrap();
        let out = run(&root, &["convert", "in.svg", "refused.png"]);
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && error.contains(reason), "{error}");
        assert!(!root.path().join("refused.png").exists());
    }
}

fn round_trip(ext: &str, alpha: u8, lossless: bool, tolerance: u8) {
    let root = tempfile::tempdir().unwrap();
    let expected = [81, 103, 144, alpha];
    png(&root.path().join("source.png"), expected, false);
    let target = format!("result.{ext}");
    let mut args = vec!["convert", "source.png", &target];
    if lossless {
        args.push("--lossless");
    }
    ok(&root, &args);
    let info = ok(&root, &["probe", &target, "--json"]);
    assert_eq!(info["width"], 32);
    assert_eq!(info["height"], 24);
    assert_eq!(info["frames"], 1);
    if ext != "png" {
        ok(&root, &["convert", &target, "result.png"]);
    }
    let got = pixel(&root.path().join("result.png"));
    assert!(
        got.iter()
            .zip(expected)
            .all(|(a, b)| a.abs_diff(b) <= tolerance),
        "{ext}: {got:?}"
    );
}

#[test]
fn png_round_trip() {
    round_trip("png", 192, false, 0);
}
#[test]
fn jpeg_round_trip() {
    round_trip("jpg", 255, false, 5);
}
#[test]
fn avif_round_trip() {
    round_trip("avif", 192, false, 10);
}
#[test]
fn webp_lossy_round_trip() {
    round_trip("webp", 192, false, 10);
}
#[test]
fn webp_lossless_round_trip() {
    round_trip("webp", 192, true, 0);
}
#[test]
fn gif_round_trip() {
    round_trip("gif", 255, false, 0);
}

#[test]
fn resize_keeps_hue_and_filters_premultiplied_alpha() {
    let root = tempfile::tempdir().unwrap();
    let file = fs::File::create(root.path().join("edge.png")).unwrap();
    let mut enc = png::Encoder::new(file, 2, 1);
    enc.set_color(png::ColorType::Rgba);
    enc.write_header()
        .unwrap()
        .write_image_data(&[255, 0, 0, 255, 0, 0, 0, 0])
        .unwrap();
    ok(
        &root,
        &["convert", "edge.png", "pixel.png", "--max-size", "1"],
    );
    let p = pixel(&root.path().join("pixel.png"));
    assert_eq!(p[..3], [255, 0, 0]);
    assert!(p[3].abs_diff(128) <= 1);

    png(&root.path().join("colour.png"), [190, 40, 90, 255], false);
    ok(
        &root,
        &["convert", "colour.png", "small.png", "--max-size", "16"],
    );
    assert_eq!(pixel(&root.path().join("small.png")), [190, 40, 90, 255]);

    ok(&root, &["convert", "edge.png", "alpha.gif"]);
    let bytes = fs::read(root.path().join("alpha.gif")).unwrap();
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut gif = options.read_info(bytes.as_slice()).unwrap();
    let rgba = &gif.read_next_frame().unwrap().unwrap().buffer;
    assert_eq!(&rgba[..4], &[255, 0, 0, 255]);
    assert_eq!(rgba[7], 0);
}

#[test]
fn webp_orientation_is_baked_and_invalid_xmp_is_dropped() {
    let root = tempfile::tempdir().unwrap();
    let file = fs::File::create(root.path().join("oriented.webp")).unwrap();
    let mut webp = image_webp::WebPEncoder::new(file);
    webp.set_exif_metadata(
        b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec(),
    );
    webp.set_xmp_metadata(vec![0xff]);
    webp.encode(&[255, 0, 0, 0, 0, 255], 2, 1, image_webp::ColorType::Rgb8)
        .unwrap();
    let info = ok(&root, &["probe", "oriented.webp"]);
    assert_eq!(info["exif"], true);
    assert_eq!(info["xmp"], false);
    ok(
        &root,
        &["convert", "oriented.webp", "upright.png", "--strip"],
    );
    let info = ok(&root, &["probe", "upright.png"]);
    assert_eq!(info["width"], 1);
    assert_eq!(info["height"], 2);
    assert_eq!(
        png_rgba(&fs::read(root.path().join("upright.png")).unwrap()),
        [255, 0, 0, 255, 0, 0, 255, 255]
    );
}

#[test]
fn p3_pq_and_hlg_require_srgb_for_outputs_that_cannot_preserve_them() {
    let root = tempfile::tempdir().unwrap();
    for (input, primaries, transfer) in [("p3.png", 12, 13), ("pq.png", 9, 16), ("hlg.png", 9, 18)]
    {
        let file = fs::File::create(root.path().join(input)).unwrap();
        let mut enc = png::Encoder::new(file, 16, 16);
        enc.set_color(png::ColorType::Rgba);
        let mut writer = enc.write_header().unwrap();
        writer
            .write_chunk(png::chunk::cICP, &[primaries, transfer, 0, 1])
            .unwrap();
        writer
            .write_image_data(&[90, 119, 150, 255].repeat(256))
            .unwrap();
        writer.finish().unwrap();
        for ext in ["jpg", "webp", "gif", "avif"] {
            let output = format!("{input}.{ext}");
            let refused = run(&root, &["convert", input, &output, "--json"]);
            assert!(!refused.status.success(), "{input} {output}");
            let hint: Value = serde_json::from_slice(&refused.stdout)
                .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&refused.stderr)));
            assert_eq!(
                hint["hint"]["command"],
                format!("av convert {input} {output} --srgb --json")
            );
            ok(&root, &["convert", input, &output, "--srgb", "--json"]);
        }
    }
}

#[test]
fn render_codec_retry_keeps_the_video_output() {
    let root = tempfile::tempdir().unwrap();
    let output = run(
        &root,
        &[
            "render",
            "unused.json",
            "--out",
            "movie.mp4",
            "--h264-crf",
            "99",
            "--json",
        ],
    );
    let hint: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        hint["hint"]["command"],
        "av render unused.json --out movie.mp4 --json"
    );
    let retry = run(
        &root,
        &["render", "unused.json", "--out", "movie.mp4", "--json"],
    );
    let diagnostic = String::from_utf8_lossy(&retry.stderr);
    assert!(
        diagnostic.contains("No such file") && !diagnostic.contains("missing --out"),
        "{diagnostic}"
    );
}

#[test]
fn options_and_batch() {
    let root = tempfile::tempdir().unwrap();
    png(&root.path().join("first.png"), [81, 103, 144, 255], true);
    let info = ok(&root, &["probe", "first.png"]);
    assert_eq!(info["exif"], true);
    assert_eq!(info["xmp"], true);
    ok(&root, &["convert", "first.png", "tagged.avif"]);
    let info = ok(&root, &["probe", "tagged.avif"]);
    assert_eq!(info["colour_profile"], "icc");
    assert_eq!(info["xmp"], true);
    assert_eq!(info["exif"], true);
    ok(
        &root,
        &[
            "convert",
            "first.png",
            "palette.gif",
            "--quality",
            "30",
            "--strip",
        ],
    );
    assert_eq!(
        ok(&root, &["probe", "palette.gif"])["colour_profile"],
        "icc"
    );
    ok(
        &root,
        &[
            "convert",
            "first.png",
            "small.webp",
            "--lossless",
            "--max-size",
            "16",
            "--strip",
        ],
    );
    let info = ok(&root, &["probe", "small.webp"]);
    assert_eq!(info["width"], 16);
    assert_eq!(info["height"], 12);
    assert_eq!(info["colour_profile"], "icc");
    assert_eq!(info["exif"], false);
    assert_eq!(info["xmp"], false);
    ok(
        &root,
        &[
            "convert",
            "first.png",
            "sized.png",
            "--size",
            "12x24",
            "--srgb",
        ],
    );
    let info = ok(&root, &["probe", "sized.png"]);
    assert_eq!(info["width"], 12);
    assert_eq!(info["height"], 24);
    assert_eq!(info["icc_bytes"], Value::Null);
    ok(
        &root,
        &["convert", "first.png", "large.png", "--max-size", "64"],
    );
    assert_eq!(ok(&root, &["probe", "large.png"])["width"], 32);
    ok(
        &root,
        &["convert", "first.png", "one.jpg", "--quality", "0"],
    );
    ok(
        &root,
        &["convert", "first.png", "two.jpg", "--quality", "100"],
    );
    ok(
        &root,
        &[
            "convert", "one.jpg", "two.jpg", "--srgb", "--strip", "--to", "avif", "--out", "made",
        ],
    );
    assert!(root.path().join("made/one.avif").is_file());
    assert!(root.path().join("made/two.avif").is_file());
    assert_eq!(
        ok(&root, &["convert", "one.jpg", "plan.webp", "--dry-run"])["published"],
        false
    );
    assert!(!root.path().join("plan.webp").exists());
}

#[test]
fn lossy_png_refusal() {
    let root = tempfile::tempdir().unwrap();
    let out = run(
        &root,
        &[
            "convert",
            "picture one.jpg",
            "out image.png",
            "--quality",
            "40",
            "--json",
        ],
    );
    assert_eq!(out.status.code(), Some(2));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        json["hint"]["command"],
        "av convert 'picture one.jpg' 'out image.png' --json"
    );
    assert!(
        json["hint"]["reason"]
            .as_str()
            .unwrap()
            .contains("lossless")
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("Try:"));
    assert!(
        !run(&root, &["convert", "source.png", "out.jpg", "--lossless"])
            .status
            .success()
    );
    assert!(
        !run(&root, &["convert", "source.png", "out.avif", "--lossless"])
            .status
            .success()
    );
}

#[test]
fn video_image_jobs() {
    let root = tempfile::tempdir().unwrap();
    png(&root.path().join("first.png"), [100, 120, 140, 255], false);
    png(&root.path().join("next.png"), [160, 130, 100, 255], false);
    ok(
        &root,
        &[
            "slideshow",
            "first.png",
            "next.png",
            "short.webm",
            "--each",
            "0.1s",
            "--size",
            "32x24",
        ],
    );
    ok(
        &root,
        &["frame", "short.webm", "frame.jpg", "--at", "0:00.04"],
    );
    assert_eq!(ok(&root, &["probe", "frame.jpg"])["width"], 32);
    ok(
        &root,
        &[
            "thumbs",
            "short.webm",
            "thumbs",
            "--every",
            "0.1s",
            "--max-size",
            "16",
        ],
    );
    assert_eq!(ok(&root, &["probe", "thumbs/000001.png"])["width"], 16);
    assert_eq!(
        ok(&root, &["frames", "short.webm", "frames", "--fps", "10"])["frames"],
        2
    );
    ok(
        &root,
        &[
            "gif",
            "short.webm",
            "clip.gif",
            "--from",
            "0",
            "--to",
            "0.15s",
            "--width",
            "16",
            "--fps",
            "12",
            "--loop",
            "3",
        ],
    );
    let info = ok(&root, &["probe", "clip.gif"]);
    assert_eq!(info["frames"], 2);
    assert_eq!(info["width"], 16);
    let bytes = fs::read(root.path().join("clip.gif")).unwrap();
    assert_eq!(craft_gif::scan(&bytes, 100).unwrap().loop_count, Some(3));
    ok(&root, &["convert", "clip.gif", "from-gif.mp4"]);
    let refusal = run(
        &root,
        &[
            "convert",
            "clip.gif",
            "still.jpg",
            "--strip",
            "--srgb",
            "--json",
        ],
    );
    let hint: Value = serde_json::from_slice(&refusal.stdout).unwrap();
    assert_eq!(
        hint["hint"]["command"],
        "av convert clip.gif still.webm --json"
    );
    ok(&root, &["convert", "clip.gif", "still.webm", "--json"]);
    ok(&root, &["convert", "from-gif.mp4", "back.gif"]);
    assert_eq!(ok(&root, &["probe", "back.gif"])["animated"], true);
}

#[test]
fn render_and_extract_bt709_colours_in_both_containers() {
    let root = tempfile::tempdir().unwrap();
    let expected = [190, 40, 90, 255];
    png(&root.path().join("colour.png"), expected, false);
    for video in ["bar.webm", "bar.mp4"] {
        ok(
            &root,
            &[
                "slideshow",
                "colour.png",
                video,
                "--each",
                "0.1s",
                "--size",
                "32x24",
            ],
        );
        let output = format!("{video}.png");
        ok(&root, &["frame", video, &output, "--at", "0"]);
        let actual = pixel(&root.path().join(output));
        assert!(
            actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 7),
            "{video}: {actual:?}"
        );
    }
}

#[test]
fn gif_to_video_applies_the_animation_icc_profile() {
    let root = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    let mut gif = gif::Encoder::new(&mut bytes, 32, 24, &[64, 64, 64]).unwrap();
    for _ in 0..2 {
        gif.write_frame(&gif::Frame {
            width: 32,
            height: 24,
            delay: 10,
            buffer: vec![0; 32 * 24].into(),
            ..Default::default()
        })
        .unwrap();
    }
    gif.into_inner().unwrap();
    let icc = craft_cms::builtin::Builtin::LinearSrgb.profile().to_bytes();
    let mut extension = b"\x21\xff\x0bICCRGBG1012".to_vec();
    for block in icc.chunks(255) {
        extension.push(block.len() as u8);
        extension.extend_from_slice(block);
    }
    extension.push(0);
    bytes.splice(19..19, extension);
    fs::write(root.path().join("linear.gif"), bytes).unwrap();
    ok(&root, &["convert", "linear.gif", "linear.webm"]);
    ok(&root, &["frame", "linear.webm", "srgb.png", "--at", "0"]);
    let actual = pixel(&root.path().join("srgb.png"));
    // A quarter-scale linear sample becomes 137 in sRGB.
    assert!(
        actual[..3].iter().all(|p| p.abs_diff(137) <= 5),
        "{actual:?}"
    );
}

#[test]
fn hevc_refusal() {
    let root = tempfile::tempdir().unwrap();
    png(&root.path().join("still.png"), [75, 103, 140, 255], false);
    ok(
        &root,
        &["slideshow", "still.png", "avc.mp4", "--each", "0.1s"],
    );
    let mut bytes = fs::read(root.path().join("avc.mp4")).unwrap();
    let mut entries = 0;
    for i in 0..bytes.len() - 4 {
        if &bytes[i..i + 4] == b"avc1" {
            bytes[i..i + 4].copy_from_slice(b"hvc1");
            entries += 1;
        }
    }
    assert!(entries > 0);
    fs::write(root.path().join("phone clip.mp4"), bytes).unwrap();
    let out = run(&root, &["probe", "phone clip.mp4", "--json"]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        json["hint"]["command"],
        "ffmpeg -i 'phone clip.mp4' -c:v libaom-av1 -c:a libopus 'phone clip.mp4.av1.webm' && av probe 'phone clip.mp4.av1.webm' --json"
    );
    assert!(
        json["hint"]["reason"]
            .as_str()
            .unwrap()
            .contains("patent-encumbered")
    );
}

// Run explicitly on CBC with --ignored --nocapture to reproduce the PR table.
#[test]
#[ignore = "codec size comparison"]
fn web_size_at_matched_psnr() {
    let root = tempfile::tempdir().unwrap();
    let (width, height) = (128u32, 96u32);
    for (name, target) in [("gradient", 40.0f64), ("texture", 33.0)] {
        let mut rgb = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let grain = if name == "texture" {
                    ((x.wrapping_mul(7139) ^ y.wrapping_mul(4211)).wrapping_mul(2939) >> 5) as i32
                        % 41
                        - 20
                } else {
                    0
                };
                let edge = if x / 24 % 2 == y / 24 % 2 { 14 } else { -14 };
                rgb.extend(
                    [
                        (x + y) as i32 + 20,
                        (2 * y) as i32 + edge,
                        (2 * x) as i32 - edge,
                    ]
                    .map(|v| (v + grain).clamp(0, 255) as u8),
                );
            }
        }
        let file = fs::File::create(root.path().join("source.png")).unwrap();
        let mut enc = png::Encoder::new(file, width, height);
        enc.set_color(png::ColorType::Rgb);
        enc.write_header().unwrap().write_image_data(&rgb).unwrap();
        for format in ["jpg", "avif", "webp"] {
            let measure = |quality: u32| {
                let quality = quality.to_string();
                let encoded = format!("trial.{format}");
                let file = root.path().join(&encoded);
                ok(
                    &root,
                    &["convert", "source.png", &encoded, "--quality", &quality],
                );
                ok(&root, &["convert", &encoded, "decoded.png"]);
                let path = root.path().join("decoded.png");
                let bytes = fs::read(&path).unwrap();
                let mse = png_rgba(&bytes)
                    .chunks_exact(4)
                    .flat_map(|p| [p[0], p[1], p[2]])
                    .zip(&rgb)
                    .map(|(got, want)| (f64::from(got) - f64::from(*want)).powi(2))
                    .sum::<f64>()
                    / rgb.len() as f64;
                let psnr = 10.0 * (65025.0 / mse).log10();
                let size = file.metadata().unwrap().len();
                fs::remove_file(file).unwrap();
                fs::remove_file(path).unwrap();
                (psnr, size)
            };
            let distance = |score: f64| (score - target).abs();
            let mut best = (0, 0.0, 0);
            let try_quality = |q, best: &mut (u32, f64, u64)| {
                let (psnr, bytes) = measure(q);
                if distance(psnr) < distance(best.1) {
                    *best = (q, psnr, bytes);
                }
            };
            for q in (0..=100).step_by(10) {
                try_quality(q, &mut best);
            }
            for q in best.0.saturating_sub(9)..=(best.0 + 9).min(100) {
                if q % 10 != 0 {
                    try_quality(q, &mut best);
                }
            }
            println!(
                "{name} {format} target={target:.1} PSNR={:.2} bytes={} quality={}",
                best.1, best.2, best.0
            );
        }
        fs::remove_file(root.path().join("source.png")).unwrap();
    }
}

#[test]
fn animated_webp_probe_and_conversion() {
    use craft_video::vp8::{Vp8Params, encode_rgba};
    use craft_webp::anim::{AnimFrame, Payload, animation};
    let root = tempfile::tempdir().unwrap();
    let frame = encode_rgba(
        &[81, 103, 144, 255].repeat(32 * 24),
        32,
        24,
        &Vp8Params::default(),
    )
    .unwrap();
    let frame = AnimFrame {
        x: 0,
        y: 0,
        width: 32,
        height: 24,
        duration_ms: 100,
        blend: false,
        dispose_to_background: false,
        payload: Payload::Lossy {
            vp8: &frame.data,
            alpha: None,
        },
    };
    let bytes = animation(32, 24, &[frame, frame], &Default::default()).unwrap();
    fs::write(root.path().join("animated.webp"), bytes).unwrap();
    let info = ok(&root, &["probe", "animated.webp", "--json"]);
    assert_eq!(info["frames"], 2);
    assert_eq!(info["animated"], true);
    ok(&root, &["convert", "animated.webp", "animated.webm"]);
    assert_eq!(ok(&root, &["probe", "animated.webm"])["frames"], 6);
}
