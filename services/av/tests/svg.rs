#![cfg(feature = "image-svg")]

mod common;

#[cfg(feature = "image-avif")]
use common::png_rgba;
use common::{ok, pixel, run};
use std::fs;

#[cfg(feature = "image-avif")]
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

#[test]
fn svg_convert_refuses_zero_intrinsic_size() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("in.svg"),
        "<svg xmlns='http://www.w3.org/2000/svg' width='0' height='0'/>",
    )
    .unwrap();
    let output = run(
        &root,
        &["convert", "in.svg", "out.png", "--size", "16x16"],
    );
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{error}");
    assert!(
        error.contains("SVG intrinsic width and height must be positive and finite"),
        "{error}"
    );
    assert!(!root.path().join("out.png").exists());
}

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

#[cfg(feature = "image-gif")]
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

#[cfg(all(
    feature = "image-png",
    feature = "image-jpeg",
    feature = "image-gif",
    feature = "image-webp"
))]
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
