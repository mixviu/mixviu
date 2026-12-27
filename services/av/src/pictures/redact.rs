//! `av redact`: a destructive frosted cover for personal content in stills.
//!
//! A cover keeps only an area-average grid of the original rectangle, at
//! least 16 pixels a side per cell, then smooths it back to size. Nothing
//! finer than the grid can survive, so text under a cover is destroyed rather
//! than softened, and nothing outside the rectangle leaks in.
use super::{STILL_HINTS, hint_output, receipt};
use crate::{
    hint,
    still::{self, Format, Result},
};
use media_audio::pending::Pending;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

/// The default downsample factor.
pub const FACTOR: u32 = 24;
/// The floor. It cannot be lowered: finer grids can leave large text readable.
pub const MIN_FACTOR: u32 = 16;
const MAX_FACTOR: u32 = 1024;
const MAX_REGIONS: usize = 1024;
const MAX_REGIONS_BYTES: u64 = 1024 * 1024;
/// How far a cover moves towards the rectangle's mean colour, for the frosted look.
const LIFT: f32 = 0.12;
/// av redact reads and writes these still formats.
const STILLS: [Format; 4] = [Format::Png, Format::Jpeg, Format::Avif, Format::Webp];
const KEYS: [&str; 5] = ["op", "x", "y", "w", "h"];
const EXAMPLE: &str = r#"{"regions":[{"op":"cover","x":0,"y":0,"w":100,"h":50}]}"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Cover,
    Keep,
}

/// One entry of the ordered paint list, in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Region {
    op: Op,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

impl Region {
    fn json(self) -> Value {
        let op = match self.op {
            Op::Cover => "cover",
            Op::Keep => "keep",
        };
        json!({"op": op, "x": self.x, "y": self.y, "w": self.w, "h": self.h})
    }
}

struct Args {
    input: PathBuf,
    output: PathBuf,
    regions: PathBuf,
    factor: Option<OsString>,
    json: bool,
    dry_run: bool,
}

impl Args {
    /// The same command with `output` and `factor` replaced when given.
    fn command(&self, output: Option<&Path>, factor: Option<u32>) -> String {
        let mut argv: Vec<OsString> = vec![
            "av".into(),
            "redact".into(),
            self.input.clone().into(),
            output.unwrap_or(&self.output).into(),
            "--regions".into(),
            self.regions.clone().into(),
        ];
        if let Some(factor) = factor.map(|f| OsString::from(f.to_string())) {
            argv.extend(["--factor".into(), factor]);
        } else if let Some(factor) = &self.factor {
            argv.extend(["--factor".into(), factor.clone()]);
        }
        if self.dry_run {
            argv.push("--dry-run".into());
        }
        if self.json {
            argv.push("--json".into());
        }
        hint::command(argv)
    }

    fn refuse<T>(&self, reason: impl Into<String>) -> Result<T> {
        hint::refuse(reason, self.command(None, None))
    }

    fn factor(&self) -> Result<u32> {
        let Some(raw) = &self.factor else {
            return Ok(FACTOR);
        };
        match raw.to_str().and_then(|s| s.parse::<u32>().ok()) {
            Some(n) if (MIN_FACTOR..=MAX_FACTOR).contains(&n) => Ok(n),
            Some(n) if n < MIN_FACTOR => hint::refuse(
                format!(
                    "--factor {n} is below the floor of {MIN_FACTOR}: a finer grid can leave text readable"
                ),
                self.command(None, Some(MIN_FACTOR)),
            ),
            _ => hint::refuse(
                format!("--factor expects a whole number in {MIN_FACTOR}..={MAX_FACTOR}"),
                self.command(None, Some(FACTOR)),
            ),
        }
    }
}

fn usage<T>(reason: &str) -> Result<T> {
    hint::refuse(
        format!("{reason}. Usage: av redact IN OUT --regions FILE [--factor N] [--json]"),
        hint::command([
            "av",
            "redact",
            "in.png",
            "out.png",
            "--regions",
            "regions.json",
        ]),
    )
}

fn parse(raw: &[OsString]) -> Result<Args> {
    let mut files = Vec::new();
    let mut regions = None;
    let mut factor = None;
    let (mut json, mut dry_run, mut literal) = (false, false, false);
    let mut unknown = None;
    let mut args = raw.iter();
    while let Some(arg) = args.next() {
        let name = arg.to_str().unwrap_or_default();
        if literal || !name.starts_with("--") {
            files.push(PathBuf::from(arg));
        } else if name == "--" {
            literal = true;
        } else if matches!(name, "--regions" | "--factor") {
            let value = args
                .next()
                .filter(|v| !v.to_string_lossy().starts_with("--"))
                .ok_or_else(|| format!("missing value for {name}"))?;
            let slot = if name == "--regions" {
                &mut regions
            } else {
                &mut factor
            };
            if slot.replace(value.clone()).is_some() {
                return Err(format!("duplicate option {name}").into());
            }
        } else if matches!(name, "--json" | "--dry-run") {
            let flag = if name == "--json" {
                &mut json
            } else {
                &mut dry_run
            };
            if std::mem::replace(flag, true) {
                return Err(format!("duplicate option {name}").into());
            }
        } else if unknown.is_none() {
            unknown = Some(name.to_owned());
        }
    }
    let (Some(regions), [input, output]) = (regions, files.as_slice()) else {
        if let Some(name) = unknown {
            return usage(&format!("{name} is not an option for av redact"));
        }
        return usage("av redact needs one input, one output and --regions FILE");
    };
    let args = Args {
        input: input.clone(),
        output: output.clone(),
        regions: regions.into(),
        factor,
        json,
        dry_run,
    };
    if let Some(name) = unknown {
        return args.refuse(format!("{name} is not an option for av redact"));
    }
    Ok(args)
}

pub fn run(raw: &[OsString]) -> Result<u8> {
    let args = parse(raw)?;
    let factor = args.factor()?;
    let input = &args.input;
    let source = match Format::from_path(input) {
        Some(format) if STILLS.contains(&format) => format,
        _ => {
            let png = input.with_extension("png");
            return hint::refuse(
                "av redact reads PNG, JPEG, AVIF and WebP stills. Convert the input to PNG first.",
                format!(
                    "{} && {}",
                    hint::command([
                        OsStr::new("av"),
                        OsStr::new("convert"),
                        input.as_os_str(),
                        png.as_os_str()
                    ]),
                    hint::command([
                        OsStr::new("av"),
                        OsStr::new("redact"),
                        png.as_os_str(),
                        args.output.as_os_str(),
                        "--regions".as_ref(),
                        args.regions.as_os_str(),
                    ])
                ),
            );
        }
    };
    let target = Format::from_path(&args.output).filter(|format| STILLS.contains(format));
    let Some(target) = target.filter(|format| format.enabled()) else {
        return hint::refuse(
            "av redact writes PNG, JPEG, AVIF and WebP stills",
            args.command(Some(&hint_output(input, &args.output, STILL_HINTS)), None),
        );
    };
    if !source.enabled() {
        return hint::refuse(
            format!("{} support is disabled in this build", source.name()),
            format!(
                "cargo build --release -p av --features image-{}",
                source.name()
            ),
        );
    }
    if args.output.symlink_metadata().is_ok() {
        let mut name = args.output.file_stem().unwrap_or_default().to_owned();
        name.push("-redacted.");
        name.push(args.output.extension().unwrap_or_default());
        return hint::refuse(
            "the output already exists, and av never replaces a file",
            args.command(Some(&args.output.with_file_name(name)), None),
        );
    }
    let regions = match read_limited(&args.regions, MAX_REGIONS_BYTES) {
        Ok(bytes) => parse_regions(&bytes).or_else(|reason| args.refuse(reason))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return args.refuse(format!(
                "the regions file {} does not exist. Write one like {EXAMPLE}",
                args.regions.display()
            ));
        }
        Err(error) => return Err(format!("{}: {error}", args.regions.display()).into()),
    };
    let bytes = match fs::metadata(input) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return args.refuse(format!("the input {} does not exist", input.display()));
        }
        _ => still::read(input)?,
    };
    let picture = still::decode(source, &bytes)?;
    if picture.frames > 1 {
        let webm = input.with_extension("webm");
        let frame = input.with_extension("frame.png");
        return hint::refuse(
            "av redact covers stills, and this input is animated. Save one frame first.",
            format!(
                "{} && {} && {}",
                hint::command([
                    OsStr::new("av"),
                    OsStr::new("convert"),
                    input.as_os_str(),
                    webm.as_os_str()
                ]),
                hint::command([
                    OsStr::new("av"),
                    OsStr::new("frame"),
                    webm.as_os_str(),
                    frame.as_os_str(),
                    "--at".as_ref(),
                    OsStr::new("0"),
                ]),
                hint::command([
                    OsStr::new("av"),
                    OsStr::new("redact"),
                    frame.as_os_str(),
                    args.output.as_os_str(),
                    "--regions".as_ref(),
                    args.regions.as_os_str(),
                ])
            ),
        );
    }
    let mut image = picture.image;
    // Bake EXIF orientation first, so regions are placed on the picture as it
    // displays; then drop EXIF, XMP and text chunks. The ICC profile lives in
    // `image.icc`, not `image.meta`, so `srgb` below still converts it.
    image.upright(true);
    image.meta = Default::default();
    still::srgb(&mut image)?;
    let (width, height) = (image.width(), image.height());
    check_bounds(&regions, width, height).or_else(|reason| args.refuse(reason))?;
    let applied: Vec<_> = regions.iter().map(|r| r.json()).collect();
    if args.dry_run {
        return receipt(json!({
            "published": false, "in_sha256": sha256(&bytes), "width": width, "height": height,
            "factor": factor, "regions": applied, "output": args.output,
        }));
    }
    let original = flatten(&image.to_rgba8());
    let redacted = apply(&original, width as usize, &regions, factor as usize);
    let image = still::rgb(width, height, redacted)?;
    let mut encoded = Vec::new();
    still::encode(&mut encoded, &image, target, 80, false)?;
    let mut file = Pending::new(&args.output)?;
    file.file.write_all(&encoded)?;
    file.publish()?;
    file.commit();
    receipt(json!({
        "published": true, "in_sha256": sha256(&bytes), "out_sha256": sha256(&encoded),
        "width": width, "height": height, "factor": factor, "regions": applied,
        "output": args.output,
    }))
}

fn read_limited(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("the regions file is longer than {limit} bytes"),
        ));
    }
    Ok(bytes)
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn parse_regions(bytes: &[u8]) -> std::result::Result<Vec<Region>, String> {
    let shape = format!("the regions file must look like {EXAMPLE}");
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("the regions file is not valid JSON ({error}); {shape}"))?;
    let Value::Object(top) = value else {
        return Err(shape);
    };
    if let Some(key) = top.keys().find(|key| *key != "regions") {
        return Err(format!("unknown key {key:?} in the regions file; {shape}"));
    }
    let Some(Value::Array(list)) = top.get("regions") else {
        return Err(shape);
    };
    if list.is_empty() {
        return Err(
            "the regions list is empty. A redaction needs at least one cover entry.".into(),
        );
    }
    if list.len() > MAX_REGIONS {
        return Err(format!(
            "the regions list has {} entries; av redact takes at most {MAX_REGIONS}",
            list.len()
        ));
    }
    let mut regions = Vec::with_capacity(list.len());
    for (i, entry) in list.iter().enumerate() {
        let Value::Object(entry) = entry else {
            return Err(format!("regions[{i}] is not an object; {shape}"));
        };
        if let Some(key) = entry.keys().find(|key| !KEYS.contains(&key.as_str())) {
            return Err(format!(
                "regions[{i}] has unknown key {key:?}; entries hold only op, x, y, w and h"
            ));
        }
        let op = match entry.get("op").and_then(Value::as_str) {
            Some("cover") => Op::Cover,
            Some("keep") => Op::Keep,
            _ => {
                let got = entry.get("op").map_or("missing".into(), Value::to_string);
                return Err(format!(
                    "regions[{i}].op is {got}; use \"cover\" or \"keep\""
                ));
            }
        };
        let number = |key: &str| {
            match entry.get(key) {
            Some(Value::Number(n)) => n
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| {
                    format!(
                        "regions[{i}].{key} is {n}; use a whole number of physical pixels, rounded outward"
                    )
                }),
            got => Err(format!(
                "regions[{i}].{key} is {}; use a whole number of physical pixels",
                got.map_or("missing".into(), Value::to_string)
            )),
        }
        };
        let region = Region {
            op,
            x: number("x")?,
            y: number("y")?,
            w: number("w")?,
            h: number("h")?,
        };
        if region.w == 0 || region.h == 0 {
            return Err(format!(
                "regions[{i}] has no area; w and h must be at least 1"
            ));
        }
        regions.push(region);
    }
    if !regions.iter().any(|region| region.op == Op::Cover) {
        return Err(
            "the regions list has no cover entry. A redaction that covers nothing is a mistake."
                .into(),
        );
    }
    Ok(regions)
}

fn check_bounds(regions: &[Region], width: u32, height: u32) -> std::result::Result<(), String> {
    for (i, r) in regions.iter().enumerate() {
        let right = u64::from(r.x) + u64::from(r.w);
        let bottom = u64::from(r.y) + u64::from(r.h);
        if right > u64::from(width) || bottom > u64::from(height) {
            return Err(format!(
                "regions[{i}] (x {}, y {}, w {}, h {}) reaches past the {width}x{height} image. \
                 Every rectangle must lie inside it; av refuses rather than clamps.",
                r.x, r.y, r.w, r.h
            ));
        }
    }
    Ok(())
}

/// RGB with any alpha flattened over black.
fn flatten(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4)
        .flat_map(|p| {
            let alpha = u16::from(p[3]);
            [p[0], p[1], p[2]].map(|c| ((u16::from(c) * alpha + 127) / 255) as u8)
        })
        .collect()
}

/// Paints the regions in order over a copy of `original` (RGB, `width` wide).
/// Every cover is computed from the original pixels, never from earlier paint.
fn apply(original: &[u8], width: usize, regions: &[Region], factor: usize) -> Vec<u8> {
    let mut out = original.to_vec();
    for region in regions {
        let [x, y, w, h] = [region.x, region.y, region.w, region.h].map(|v| v as usize);
        let cover = (region.op == Op::Cover).then(|| frost(original, width, [x, y, w, h], factor));
        for row in 0..h {
            let at = ((y + row) * width + x) * 3;
            let line = match &cover {
                Some(cover) => &cover[row * w * 3..(row + 1) * w * 3],
                None => &original[at..at + w * 3],
            };
            out[at..at + w * 3].copy_from_slice(line);
        }
    }
    out
}

/// The frosted cover of one rectangle, as `w * h` RGB pixels.
fn frost(src: &[u8], width: usize, rect: [usize; 4], factor: usize) -> Vec<u8> {
    Grid::sample(src, width, rect, factor).render(rect[2], rect[3], factor)
}

/// The area-average grid of a rectangle: all a cover may keep of the original.
#[derive(Debug, PartialEq)]
struct Grid {
    w: usize,
    h: usize,
    cells: Vec<[f32; 3]>,
    mean: [f32; 3],
}

impl Grid {
    fn sample(src: &[u8], width: usize, [x, y, w, h]: [usize; 4], factor: usize) -> Self {
        let (gw, gh) = (w.div_ceil(factor), h.div_ceil(factor));
        let mut sums = vec![[0u64; 3]; gw * gh];
        for row in 0..h {
            let at = ((y + row) * width + x) * 3;
            let cells = &mut sums[row / factor * gw..][..gw];
            for (cell, run) in cells.iter_mut().zip(src[at..at + w * 3].chunks(factor * 3)) {
                for pixel in run.chunks_exact(3) {
                    for (sum, &v) in cell.iter_mut().zip(pixel) {
                        *sum += u64::from(v);
                    }
                }
            }
        }
        let mut total = [0u64; 3];
        let cells = sums
            .iter()
            .enumerate()
            .map(|(i, sum)| {
                let cw = (w - i % gw * factor).min(factor);
                let ch = (h - i / gw * factor).min(factor);
                for (total, &v) in total.iter_mut().zip(sum) {
                    *total += v;
                }
                sum.map(|v| (v as f64 / (cw * ch) as f64) as f32)
            })
            .collect();
        let mean = total.map(|v| (v as f64 / (w * h) as f64) as f32);
        Self {
            w: gw,
            h: gh,
            cells,
            mean,
        }
    }

    /// Smooth bilinear upsample to `w * h`, a Gaussian blur of `factor / 2`
    /// clamped at the rectangle's border, then a lift towards the mean.
    fn render(&self, w: usize, h: usize, factor: usize) -> Vec<u8> {
        let taps = |n: usize, cells: usize| -> Vec<(usize, usize, f32)> {
            (0..n)
                .map(|i| {
                    let g = ((i as f32 + 0.5) / factor as f32 - 0.5).clamp(0.0, (cells - 1) as f32);
                    let a = g as usize;
                    (a, (a + 1).min(cells - 1), g - a as f32)
                })
                .collect()
        };
        let (cols, rows) = (taps(w, self.w), taps(h, self.h));
        let mut planes: [Vec<f32>; 3] = Default::default();
        for (c, plane) in planes.iter_mut().enumerate() {
            // Interpolate along each grid row first, then between grid rows.
            let lines: Vec<Vec<f32>> = (0..self.h)
                .map(|gy| {
                    let cells = &self.cells[gy * self.w..][..self.w];
                    cols.iter()
                        .map(|&(a, b, t)| cells[a][c] + (cells[b][c] - cells[a][c]) * t)
                        .collect()
                })
                .collect();
            plane.reserve_exact(w * h);
            for &(a, b, t) in &rows {
                let (top, bottom) = (&lines[a], &lines[b]);
                plane.extend(top.iter().zip(bottom).map(|(p, q)| p + (q - p) * t));
            }
            gaussian(plane, w, h, factor as f32 / 2.0);
        }
        let mut out = Vec::with_capacity(w * h * 3);
        for i in 0..w * h {
            for (c, plane) in planes.iter().enumerate() {
                let v = plane[i];
                out.push((v + (self.mean[c] - v) * LIFT).round().clamp(0.0, 255.0) as u8);
            }
        }
        out
    }
}

/// Three box blurs approximating a Gaussian of `sigma`, edges clamped.
fn gaussian(plane: &mut Vec<f32>, w: usize, h: usize, sigma: f32) {
    let radii = box_radii(sigma);
    let mut prefix = Vec::with_capacity(w + 1);
    for row in plane.chunks_exact_mut(w) {
        for r in radii {
            box_row(row, r, &mut prefix);
        }
    }
    let mut other = vec![0.0; plane.len()];
    let mut sums = Vec::with_capacity(w);
    for r in radii {
        box_columns(plane, &mut other, w, h, r, &mut sums);
        std::mem::swap(plane, &mut other);
    }
}

fn box_radii(sigma: f32) -> [usize; 3] {
    let twelve = 12.0 * f64::from(sigma) * f64::from(sigma);
    let mut lower = ((twelve / 3.0 + 1.0).sqrt().floor() as usize).max(1);
    if lower % 2 == 0 {
        lower -= 1;
    }
    let l = lower as f64;
    let narrow = ((twelve - 3.0 * l * l - 12.0 * l - 9.0) / (-4.0 * l - 4.0)).round();
    std::array::from_fn(|i| {
        let size = if (i as f64) < narrow {
            lower
        } else {
            lower + 2
        };
        (size - 1) / 2
    })
}

fn box_row(line: &mut [f32], r: usize, prefix: &mut Vec<f64>) {
    let n = line.len();
    prefix.clear();
    prefix.push(0.0);
    let mut sum = 0.0;
    for &v in line.iter() {
        sum += f64::from(v);
        prefix.push(sum);
    }
    let (first, last) = (f64::from(line[0]), f64::from(line[n - 1]));
    let scale = 1.0 / (2 * r + 1) as f64;
    for (i, out) in line.iter_mut().enumerate() {
        let before = r.saturating_sub(i);
        let after = (i + r).saturating_sub(n - 1);
        let (a, b) = (i.saturating_sub(r), (i + r).min(n - 1));
        let total = prefix[b + 1] - prefix[a] + before as f64 * first + after as f64 * last;
        *out = (total * scale) as f32;
    }
}

fn box_columns(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize, sums: &mut Vec<f64>) {
    let row = |i: isize| {
        let i = i.clamp(0, h as isize - 1) as usize;
        &src[i * w..(i + 1) * w]
    };
    let r = r as isize;
    sums.clear();
    sums.resize(w, 0.0);
    for k in -r..=r {
        for (sum, &v) in sums.iter_mut().zip(row(k)) {
            *sum += f64::from(v);
        }
    }
    let scale = 1.0 / (2 * r + 1) as f64;
    for (i, out) in dst.chunks_exact_mut(w).enumerate() {
        for (o, sum) in out.iter_mut().zip(sums.iter()) {
            *o = (sum * scale) as f32;
        }
        let i = i as isize;
        for ((sum, &add), &sub) in sums.iter_mut().zip(row(i + r + 1)).zip(row(i - r)) {
            *sum += f64::from(add) - f64::from(sub);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: usize, h: usize, pixel: impl Fn(usize, usize) -> [u8; 3]) -> Vec<u8> {
        (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .flat_map(|(x, y)| pixel(x, y))
            .collect()
    }

    #[test]
    fn only_the_grid_survives_a_cover() {
        // Fine strokes and flat fills with the same per-cell averages.
        let level = |x: usize, y: usize| 40 + 10 * (x / 24 + 3 * (y / 24)) as u8;
        let strokes = image(96, 72, |x, y| {
            let v = level(x, y);
            let s = if (x + y / 3) % 2 == 0 { v - 30 } else { v + 30 };
            [s, s, 255 - s]
        });
        let flat = image(96, 72, |x, y| {
            let v = level(x, y);
            [v, v, 255 - v]
        });
        let rect = [0, 0, 96, 72];
        assert_eq!(
            Grid::sample(&strokes, 96, rect, 24),
            Grid::sample(&flat, 96, rect, 24)
        );
        assert_eq!(frost(&strokes, 96, rect, 24), frost(&flat, 96, rect, 24));
        assert_ne!(strokes, flat);
    }

    #[test]
    fn nothing_outside_the_rectangle_leaks_in() {
        let base = image(80, 60, |x, y| [(x * 3) as u8, (y * 4) as u8, 90]);
        let mut changed = base.clone();
        for (i, v) in changed.iter_mut().enumerate() {
            let (x, y) = (i / 3 % 80, i / 3 / 80);
            if !(10..60).contains(&x) || !(5..45).contains(&y) {
                *v = 255 - *v;
            }
        }
        let rect = [10, 5, 50, 40];
        assert_eq!(frost(&base, 80, rect, 16), frost(&changed, 80, rect, 16));
    }

    #[test]
    fn a_flat_area_stays_its_colour() {
        let flat = image(40, 30, |_, _| [12, 200, 77]);
        assert_eq!(
            frost(&flat, 40, [3, 2, 37, 28], 16),
            [12, 200, 77].repeat(37 * 28)
        );
    }

    #[test]
    fn small_rectangles_and_large_factors() {
        let src = image(20, 10, |x, y| [(x * 12) as u8, (y * 25) as u8, 0]);
        for factor in [16, 24, 1024] {
            assert_eq!(frost(&src, 20, [0, 0, 1, 1], factor), src[..3]);
            assert_eq!(frost(&src, 20, [2, 1, 18, 9], factor).len(), 18 * 9 * 3);
        }
    }

    #[test]
    fn box_sizes_follow_sigma() {
        assert_eq!(box_radii(12.0), [11, 11, 12]);
        assert_eq!(box_radii(8.0), [7, 7, 8]);
    }

    #[test]
    fn regions_are_refused_rather_than_guessed() {
        let refused = |text: &str, needle: &str| {
            let reason = parse_regions(text.as_bytes()).unwrap_err();
            assert!(reason.contains(needle), "{text}: {reason}");
        };
        refused(r#"{"regions":[]}"#, "empty");
        refused(
            r#"{"regions":[{"op":"keep","x":0,"y":0,"w":1,"h":1}]}"#,
            "no cover",
        );
        refused(
            r#"{"regions":[{"op":"blur","x":0,"y":0,"w":1,"h":1}]}"#,
            "\"blur\"",
        );
        refused(
            r#"{"regions":[{"op":"cover","x":0.5,"y":0,"w":1,"h":1}]}"#,
            "x is 0.5",
        );
        refused(
            r#"{"regions":[{"op":"cover","x":0,"y":0,"w":1.0,"h":1}]}"#,
            "w is 1.0",
        );
        refused(
            r#"{"regions":[{"op":"cover","x":-1,"y":0,"w":1,"h":1}]}"#,
            "x is -1",
        );
        refused(
            r#"{"regions":[{"op":"cover","x":0,"y":0,"w":1}]}"#,
            "h is missing",
        );
        refused(
            r#"{"regions":[{"op":"cover","x":0,"y":0,"w":0,"h":1}]}"#,
            "no area",
        );
        refused(
            r#"{"regions":[{"op":"cover","x":0,"y":0,"w":1,"h":1,"z":1}]}"#,
            "\"z\"",
        );
        refused(
            r#"{"regions":[{"op":"cover","x":"1","y":0,"w":1,"h":1}]}"#,
            "x is \"1\"",
        );
        refused(r#"{"rects":[]}"#, "\"rects\"");
        refused("[", "not valid JSON");
        let ok = parse_regions(
            br#"{"regions":[{"op":"cover","x":1,"y":2,"w":3,"h":4},{"op":"keep","x":0,"y":0,"w":1,"h":1}]}"#,
        )
        .unwrap();
        assert_eq!(ok.len(), 2);
        assert!(check_bounds(&ok, 4, 6).is_ok());
        assert!(check_bounds(&ok, 3, 6).unwrap_err().contains("3x6 image"));
    }

    #[test]
    fn alpha_flattens_over_black() {
        assert_eq!(
            flatten(&[200, 100, 50, 255, 200, 100, 50, 0, 255, 255, 255, 128]),
            [200, 100, 50, 0, 0, 0, 128, 128, 128]
        );
    }
}
