#![cfg(feature = "image-svg")]

mod common;

use common::{ok, pixel, png_rgba, run};
use serde_json::json;
use std::fs;

const TEXT_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='96' height='48'>
    <style>.title { font-family: 'Liberation Sans'; font-size: 20px }</style>
    <rect width='96' height='48' fill='white'/>
    <text class='title' x='10' y='30'><tspan>Hello</tspan></text>
</svg>";
const LIBERATION: &[u8] = include_bytes!("../../../share/fonts/LiberationSans-Regular.ttf");
const NOTO: &[u8] = include_bytes!("../../../share/fonts/NotoSans-Regular.ttf");
const INTER: &[u8] = include_bytes!("../../../libraries/toolkit/assets/fonts/Inter-SemiBold.ttf");

fn text_inputs(root: &tempfile::TempDir) {
    fs::write(root.path().join("in.svg"), TEXT_SVG).unwrap();
    fs::write(root.path().join("liberation.ttf"), LIBERATION).unwrap();
    fs::write(root.path().join("noto.ttf"), NOTO).unwrap();
}

fn liberation_table_record<'a>(font: &'a mut [u8], tag: &[u8; 4]) -> &'a mut [u8] {
    let count = usize::from(u16::from_be_bytes([font[4], font[5]]));
    font[12..12 + 16 * count]
        .chunks_exact_mut(16)
        .find(|record| &record[..4] == tag)
        .unwrap()
}

fn liberation_with_table(tag: &[u8; 4], table: Vec<u8>) -> Vec<u8> {
    let mut font = LIBERATION.to_vec();
    let offset = u32::try_from(font.len()).unwrap();
    let record = liberation_table_record(&mut font, b"GSUB");
    record[..4].copy_from_slice(tag);
    record[8..12].copy_from_slice(&offset.to_be_bytes());
    record[12..16].copy_from_slice(&u32::try_from(table.len()).unwrap().to_be_bytes());
    let count = usize::from(u16::from_be_bytes([font[4], font[5]]));
    font[12..12 + 16 * count]
        .as_chunks_mut::<16>()
        .0
        .sort_unstable_by(|a, b| a[..4].cmp(&b[..4]));
    font.extend(table);
    font
}

fn words(values: &[u16]) -> Vec<u8> {
    values.iter().copied().flat_map(u16::to_be_bytes).collect()
}

const MULTIPLE: &[u16] = &[1, 8, 1, 14, 1, 1, 36, 2, 36, 37]; // A → AB
const SINGLE: &[u16] = &[1, 6, 1, 1, 1, 36]; // A → B
const LIGATURE: &[u16] = &[1, 8, 1, 14, 1, 1, 36, 1, 4, 38, 2, 37]; // AB → C

fn gsub_font(
    script: &[u8; 4],
    feature: Option<&[u8; 4]>,
    required: bool,
    kind: u16,
    subtable: &[u16],
    variations: &[u16],
) -> Vec<u8> {
    let mut scripts = words(&[1]);
    scripts.extend(script);
    scripts.extend(words(&[8, 4, 0, 0, if required { 0 } else { 0xffff }]));
    scripts.extend(words(if feature.is_some() { &[1, 0] } else { &[0] }));
    let mut features = words(&[u16::from(feature.is_some())]);
    if let Some(tag) = feature {
        features.extend(tag);
        features.extend(words(&[8, 0, 1, 0]));
    }
    let mut lookups = words(&[1, 4, kind, 0, 1, 8]);
    lookups.extend(words(subtable));

    let version = u16::from(!variations.is_empty());
    let script_offset = 10 + version * 4;
    let feature_offset = script_offset + u16::try_from(scripts.len()).unwrap();
    let lookup_offset = feature_offset + u16::try_from(features.len()).unwrap();
    let mut gsub = words(&[1, version, script_offset, feature_offset, lookup_offset]);
    if version == 1 {
        let offset = u32::from(lookup_offset) + u32::try_from(lookups.len()).unwrap();
        gsub.extend(offset.to_be_bytes());
    }
    gsub.extend(scripts);
    gsub.extend(features);
    gsub.extend(lookups);
    gsub.extend(words(variations));
    liberation_with_table(b"GSUB", gsub)
}

fn refuse_font(svg: &str, font: &[u8], cause: &str) {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("in.svg"), svg).unwrap();
    fs::write(root.path().join("test.ttf"), font).unwrap();
    refused(
        &root,
        &["convert", "in.svg", "out.png", "--font", "test.ttf"],
        &[cause],
    );
    assert!(!root.path().join("out.png").exists());
}

#[test]
fn svg_convert_refuses_unused_multiple_substitution() {
    let font = gsub_font(b"DFLT", None, false, 2, MULTIPLE, &[]);
    refuse_font(
        TEXT_SVG,
        &font,
        "GSUB lookup 0 (MultipleSubst) can add glyphs",
    );
}

#[test]
fn svg_convert_refuses_extension_multiple_substitution() {
    let mut subtable = vec![1, 2, 0, 8];
    subtable.extend_from_slice(MULTIPLE);
    let font = gsub_font(b"DFLT", None, false, 7, &subtable, &[]);
    refuse_font(
        TEXT_SVG,
        &font,
        "GSUB lookup 0 (MultipleSubst) can add glyphs",
    );
}

#[test]
fn svg_convert_refuses_both_required_feature_regressions() {
    // Keep the LangSys and lookup wiring from the two reported shapes.
    // Two output glyphs suffice to exercise font admission.
    for tag in [b"ccmp", b"zzzz"] {
        let font = gsub_font(b"latn", Some(tag), true, 2, MULTIPLE, &[]);
        refuse_font(
            &TEXT_SVG.replace("Hello", "A"),
            &font,
            "GSUB lookup 0 (MultipleSubst) can add glyphs",
        );
    }
}

#[test]
fn svg_convert_refuses_syriac_stch_with_and_without_a_variation() {
    // An unconditional variation substitutes a Feature table for FeatureList
    // index 0. Both tables inherit the stch tag.
    let substitutions = [1, 0, 0, 1, 0, 0, 0, 16, 1, 0, 1, 0, 0, 12, 0, 1, 0];
    for variations in [&[][..], &substitutions] {
        let font = gsub_font(b"syrc", Some(b"stch"), false, 1, SINGLE, variations);
        refuse_font(
            &TEXT_SVG.replace("Hello", "\u{0702}"),
            &font,
            "GSUB feature stch can add glyphs",
        );
    }
}

#[test]
fn svg_convert_refuses_morx_insertion() {
    let table = words(&[
        2, 0, 0, 1, // morx version and chain count
        0, 1, 0, 76, 0, 0, 0, 1, // chain flags, length, features and subtables
        0, 60, 0, 5, 0, 1, // Insertion subtable
        0, 5, 0, 20, 0, 28, 0, 38, 0, 46, // state table and insertion offsets
        8, 36, 1, 4, // lookup maps A to class 4
        0, 0, 0, 0, 0, // state array maps all classes to entry 0
        0, 0, 0xffff, 0xffff, // entry 0 has no action
        37,     // insertion glyph
    ]);
    let font = liberation_with_table(b"morx", table);
    refuse_font(
        TEXT_SVG,
        &font,
        "morx chain 0 subtable 0 (Insertion) can add glyphs",
    );
}

#[test]
fn svg_convert_admits_ligature_only_gsub() {
    let root = tempfile::tempdir().unwrap();
    let font = gsub_font(b"DFLT", Some(b"liga"), false, 4, LIGATURE, &[]);
    fs::write(root.path().join("in.svg"), TEXT_SVG.replace("Hello", "AB")).unwrap();
    fs::write(root.path().join("test.ttf"), font).unwrap();
    ok(
        &root,
        &["convert", "in.svg", "out.png", "--font", "test.ttf"],
    );
    assert_lettering(&root, "out.png");
}

#[test]
fn svg_convert_refuses_malformed_gsub_variations() {
    // One FeatureVariations record with an out-of-bounds substitution offset.
    let variations = [1, 0, 0, 1, 0, 0, 0xffff, 0xffff];
    let font = gsub_font(b"DFLT", Some(b"rvrn"), false, 1, SINGLE, &variations);
    refuse_font(TEXT_SVG, &font, "malformed GSUB FeatureVariations");
}

#[test]
fn svg_convert_explains_font_policy_refusal() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("in.svg"), TEXT_SVG).unwrap();
    let font = gsub_font(b"DFLT", Some(b"ccmp"), false, 2, MULTIPLE, &[]);
    fs::write(root.path().join("Inter-Foo.ttf"), font).unwrap();
    refused(
        &root,
        &["convert", "in.svg", "out.png", "--font", "Inter-Foo.ttf"],
        &[
            "SVG font Inter-Foo.ttf: GSUB lookup 0 (MultipleSubst) can add glyphs",
            "SVG text in av needs fonts that cannot add glyphs",
            "Use a font without complex-script expansions, such as Inter, Noto Sans or Liberation Sans",
        ],
    );
}

#[test]
fn svg_convert_refuses_a_font_without_family_records() {
    let root = tempfile::tempdir().unwrap();
    text_inputs(&root);
    let mut font = LIBERATION.to_vec();
    let record = liberation_table_record(&mut font, b"name");
    let offset = u32::from_be_bytes(record[8..12].try_into().unwrap()) as usize;
    let count = u16::from_be_bytes([font[offset + 2], font[offset + 3]]);
    for name in font[offset + 6..][..12 * usize::from(count)].chunks_exact_mut(12) {
        if matches!(u16::from_be_bytes([name[6], name[7]]), 1 | 16) {
            name[6..8].copy_from_slice(&0u16.to_be_bytes());
        }
    }
    fs::write(root.path().join("unnamed.ttf"), font).unwrap();
    refused(
        &root,
        &["convert", "in.svg", "out.png", "--font", "unnamed.ttf"],
        &["expected 1 face", "fontdb loaded 0"],
    );
}

fn assert_lettering(root: &tempfile::TempDir, output: &str) {
    let pixels = png_rgba(&fs::read(root.path().join(output)).unwrap());
    assert!(pixels[0..3].iter().all(|&c| c > 240));
    assert!((10..30).any(|y| (10..60).any(|x| pixels[(y * 96 + x) * 4] < 64)));
}

fn refused(root: &tempfile::TempDir, args: &[&str], expected: &[&str]) {
    let out = run(root, args);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{args:?}");
    for reason in expected {
        assert!(error.contains(reason), "{args:?}: {error}");
    }
}

#[test]
fn svg_convert_outlines_text_with_repeatable_fonts() {
    let root = tempfile::tempdir().unwrap();
    text_inputs(&root);
    ok(
        &root,
        &[
            "convert",
            "in.svg",
            "out.png",
            "--font",
            "noto.ttf",
            "--font",
            "liberation.ttf",
        ],
    );
    assert_lettering(&root, "out.png");
    refused(
        &root,
        &["convert", "in.svg", "no-font.png"],
        &["av convert in.svg out.avif --font /path/Inter.ttf"],
    );
    let unknown = TEXT_SVG.replace("'Liberation Sans'", "'Missing Family', 'Liberation Sans'");
    fs::write(root.path().join("in.svg"), unknown).unwrap();
    refused(
        &root,
        &[
            "convert",
            "in.svg",
            "unknown.png",
            "--font",
            "liberation.ttf",
            "--font",
            "noto.ttf",
        ],
        &[
            "Missing Family",
            "Loaded families: Liberation Sans, Noto Sans",
        ],
    );
}

#[test]
fn svg_convert_matches_family_ignoring_ascii_case() {
    let root = tempfile::tempdir().unwrap();
    text_inputs(&root);
    fs::write(
        root.path().join("in.svg"),
        TEXT_SVG.replace("Liberation Sans", "liberation sans"),
    )
    .unwrap();
    ok(
        &root,
        &["convert", "in.svg", "out.png", "--font", "liberation.ttf"],
    );
    assert_lettering(&root, "out.png");
}

#[test]
fn svg_convert_suggests_the_loaded_family_name() {
    let root = tempfile::tempdir().unwrap();
    text_inputs(&root);
    fs::write(
        root.path().join("in.svg"),
        TEXT_SVG.replace("Liberation Sans", "liberation"),
    )
    .unwrap();
    refused(
        &root,
        &["convert", "in.svg", "out.png", "--font", "liberation.ttf"],
        &[
            "SVG font family liberation is unavailable",
            "Use font-family: \"Liberation Sans\".",
        ],
    );
}

#[test]
fn svg_convert_shapes_long_text_with_noto_liberation_and_inter() {
    let root = tempfile::tempdir().unwrap();
    text_inputs(&root);
    fs::write(root.path().join("inter.ttf"), INTER).unwrap();
    for (font, family) in [
        ("noto.ttf", "Noto Sans"),
        ("liberation.ttf", "Liberation Sans"),
        ("inter.ttf", "Inter"),
    ] {
        shapes_long_text(&root, font, family);
    }
}

#[test]
#[ignore = "set AV_TEST_INTER_VARIABLE to the Inter Variable font pinned in share/assets/core.conf.mix"]
fn svg_convert_shapes_long_text_with_inter_variable() {
    let source = std::env::var_os("AV_TEST_INTER_VARIABLE")
        .expect("provide the path to the pinned Inter Variable font");
    let root = tempfile::tempdir().unwrap();
    fs::copy(source, root.path().join("inter-variable.ttf")).unwrap();
    shapes_long_text(&root, "inter-variable.ttf", "Inter Variable");
}

fn shapes_long_text(root: &tempfile::TempDir, font: &str, family: &str) {
    fs::write(
        root.path().join("in.svg"),
        TEXT_SVG
            .replace("Liberation Sans", family)
            .replace("Hello", &"Hello".repeat(400)),
    )
    .unwrap();
    ok(root, &["convert", "in.svg", "out.png", "--font", font]);
    assert_lettering(root, "out.png");
}

#[test]
fn svg_convert_accepts_colons_in_local_font_paths() {
    let root = tempfile::tempdir().unwrap();
    text_inputs(&root);
    fs::create_dir(root.path().join("fonts")).unwrap();
    for (font, output) in [
        ("Inter:v2.ttf", "bare.png"),
        ("fonts/Inter:v2.ttf", "nested.png"),
    ] {
        fs::write(root.path().join(font), LIBERATION).unwrap();
        ok(&root, &["convert", "in.svg", output, "--font", font]);
        assert_lettering(&root, output);
    }
}

#[test]
fn svg_font_option_explains_how_to_pass_a_path_starting_with_dashes() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &["convert", "in.svg", "out.png", "--font", "--local.ttf"][..],
        &[
            "render",
            "timeline.json",
            "--out",
            "out.webm",
            "--font",
            "--local.ttf",
        ],
        &["render", "timeline.json", "--out", "out.webm", "--font"],
    ] {
        refused(&root, args, &["missing value for --font", "./"]);
    }
}

#[test]
fn svg_text_refuses_font_and_text_limits() {
    let root = tempfile::tempdir().unwrap();
    text_inputs(&root);
    let convert = ["convert", "in.svg", "out.png"];
    let mut many_files = convert.to_vec();
    many_files.extend(["--font", "liberation.ttf"].repeat(9));
    refused(&root, &many_files, &["8 font files"]);

    let large = fs::File::create(root.path().join("large.ttf")).unwrap();
    large.set_len(32 * 1024 * 1024 + 1).unwrap();
    fs::write(root.path().join("bad.ttf"), b"this is not a font").unwrap();
    for (file, reason) in [
        ("large.ttf", "32 MiB limit"),
        ("bad.ttf", "could not parse font"),
        ("https://example.com/font.ttf", "local file path"),
        ("data:font/ttf;base64,AAAA", "local file path"),
    ] {
        let args = [&convert[..], &["--font", file]].concat();
        refused(&root, &args, &[reason]);
    }

    let args = [&convert[..], &["--font", "liberation.ttf"]].concat();
    for (body, reason) in [
        ("<tspan/>".repeat(256), "text node limit"),
        ("a".repeat(4097), "glyph limit"),
        ("Hi</tspan></text><style>@font-face {font-family: Other;src: local(Other)}</style><text><tspan>".into(), "SVG @font-face is refused"),
        (r"Hi</tspan></text><style>@\66 ont-face {font-family: Other;src: local(Other)}</style><text><tspan>".into(), "SVG external/CSS references are refused"),
        ("<font-face-format/>".into(), "SVG embedded fonts are refused"),
        ("<font-face-name/>".into(), "SVG embedded fonts are refused"),
    ] {
        fs::write(root.path().join("in.svg"), TEXT_SVG.replace("Hello", &body)).unwrap();
        refused(&root, &args, &[reason]);
    }
    assert!(!root.path().join("out.png").exists());
}

#[test]
fn svg_render_outlines_text_from_timeline_and_cli_fonts() {
    let root = tempfile::tempdir().unwrap();
    text_inputs(&root);
    let mut timeline = json!({
        "version": 1, "duration_s": 0.1,
        "video": {"width": 96, "height": 48, "fps": 30, "segments": [
            {"still": "in.svg", "fonts": ["liberation.ttf"], "at_s": 0, "duration_s": 0.1}
        ]},
        "encode": {"speed": 10, "qp": 60, "tile_cols": 1, "tile_rows": 1,
            "threads": 1, "chunks": 1, "keyint_s": 1}
    });
    let path = root.path().join("timeline.json");
    fs::write(&path, timeline.to_string()).unwrap();
    ok(
        &root,
        &["render", "timeline.json", "--out", "timeline.webm"],
    );
    timeline["video"]["segments"][0]
        .as_object_mut()
        .unwrap()
        .remove("fonts");
    fs::write(&path, timeline.to_string()).unwrap();
    refused(
        &root,
        &["render", "timeline.json", "--out", "no-font.webm"],
        &["av render timeline.json --out out.webm --font /path/Inter.ttf"],
    );
    ok(
        &root,
        &[
            "render",
            "timeline.json",
            "--out",
            "cli.webm",
            "--font",
            "noto.ttf",
            "--font",
            "liberation.ttf",
        ],
    );
    for (video, png) in [("timeline.webm", "timeline.png"), ("cli.webm", "cli.png")] {
        ok(&root, &["frame", video, png, "--at", "0"]);
        assert_lettering(&root, png);
    }
}

#[test]
fn svg_render_refuses_timeline_font_symlink_outside_the_timeline_dir() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    text_inputs(&root);
    let target = outside.path().join("outside.ttf");
    fs::write(&target, LIBERATION).unwrap();
    std::os::unix::fs::symlink(&target, root.path().join("escape.ttf")).unwrap();
    let timeline = json!({
        "version": 1, "duration_s": 0.1,
        "video": {"width": 96, "height": 48, "fps": 30, "segments": [
            {"still": "in.svg", "fonts": ["escape.ttf"], "at_s": 0, "duration_s": 0.1}
        ]},
        "encode": {"speed": 10, "qp": 60, "tile_cols": 1, "tile_rows": 1,
            "threads": 1, "chunks": 1, "keyint_s": 1}
    });
    fs::write(root.path().join("timeline.json"), timeline.to_string()).unwrap();
    refused(
        &root,
        &["render", "timeline.json", "--out", "out.webm"],
        &["SVG font escape.ttf", "segment_path_escape"],
    );
    assert!(!root.path().join("out.webm").exists());
}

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
    let output = run(&root, &["convert", "in.svg", "out.png", "--size", "16x16"]);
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
