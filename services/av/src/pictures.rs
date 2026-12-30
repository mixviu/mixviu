use crate::{
    hint,
    still::{self, Format, Result},
};
use media_audio::pending::Pending;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

mod redact;
mod video;

const CONVERT: &[&str] = &["--quality", "--max-size", "--size", "--to", "--out"];

pub struct Args {
    files: Vec<PathBuf>,
    fonts: Vec<PathBuf>,
    options: BTreeMap<String, OsString>,
    switches: HashSet<String>,
}

pub fn receipt(value: Value) -> Result<u8> {
    writeln!(io::stdout().lock(), "{value}")?;
    Ok(0)
}

fn parse(command: &str, args: &[OsString]) -> Result<Args> {
    let allowed: &[&str] = match command {
        "convert" => CONVERT,
        "frame" => &["--at"],
        "frames" => &["--fps"],
        "thumbs" => &["--every", "--max-size"],
        "gif" => &["--from", "--to", "--fps", "--width", "--loop"],
        "slideshow" => &["--each", "--size"],
        _ => unreachable!(),
    };
    let mut parsed = Args {
        files: Vec::new(),
        fonts: Vec::new(),
        options: BTreeMap::new(),
        switches: HashSet::new(),
    };
    let mut args = args.iter().enumerate();
    let mut literal = false;
    while let Some((index, arg)) = args.next() {
        let name = arg.to_str().unwrap_or_default();
        if literal || !name.starts_with("--") {
            parsed.files.push(arg.into());
        } else if name == "--" {
            literal = true;
        } else if command == "convert" && name == "--font" {
            let (_, path) = args
                .next()
                .filter(|(_, v)| !v.to_string_lossy().starts_with("--"))
                .ok_or("missing value for --font. Prefix paths starting with -- with ./")?;
            parsed.fonts.push(path.into());
        } else if allowed.contains(&name) {
            let value = args
                .next()
                .filter(|(_, v)| !v.to_string_lossy().starts_with("--"))
                .ok_or_else(|| format!("missing value for {name}"))?;
            if parsed
                .options
                .insert(name.to_owned(), value.1.clone())
                .is_some()
            {
                return Err(format!("duplicate option {name}").into());
            }
        } else if matches!(name, "--json" | "--dry-run")
            || command == "convert" && matches!(name, "--lossless" | "--strip" | "--srgb")
        {
            if !parsed.switches.insert(name.to_owned()) {
                return Err(format!("duplicate option {name}").into());
            }
        } else {
            let mut retry = vec![OsString::from("av"), OsString::from(command)];
            retry.extend(args_without_option(
                parsed,
                arg,
                args.map(|(_, a)| a.clone()),
                index,
            ));
            return hint::refuse(
                format!("{name} is not an option for av {command}"),
                hint::command(retry),
            );
        }
    }
    Ok(parsed)
}

fn args_without_option(
    args: Args,
    flag: &OsStr,
    tail: impl Iterator<Item = OsString>,
    index: usize,
) -> Vec<OsString> {
    let mut retry: Vec<_> = args
        .files
        .iter()
        .map(|p| p.as_os_str().to_owned())
        .collect();
    let takes_value = [
        "--quality",
        "--max-size",
        "--size",
        "--to",
        "--out",
        "--at",
        "--fps",
        "--every",
        "--from",
        "--width",
        "--loop",
        "--each",
        "--font",
    ]
    .iter()
    .any(|name| flag == *name);
    retry.extend(tail.skip(usize::from(takes_value)));
    for (key, value) in args.options {
        retry.extend([key.into(), value]);
    }
    retry.extend(
        args.fonts
            .into_iter()
            .flat_map(|path| ["--font".into(), path.into_os_string()]),
    );
    retry.extend(args.switches.into_iter().map(OsString::from));
    if retry.is_empty() && index == 0 {
        return vec![OsString::from("--help")];
    }
    retry
}

impl Args {
    fn get(&self, name: &str) -> Option<&OsStr> {
        self.options.get(name).map(OsString::as_os_str)
    }

    fn value(&self, name: &str) -> Result<Option<&str>> {
        self.get(name)
            .map(|value| {
                value
                    .to_str()
                    .ok_or_else(|| format!("{name} expects UTF-8").into())
            })
            .transpose()
    }

    fn number(&self, name: &str, min: u32, max: u32) -> Result<Option<u32>> {
        self.value(name)?
            .map(|value| {
                value
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (min..=max).contains(n))
                    .ok_or_else(|| format!("{name} expects an integer in {min}..={max}").into())
            })
            .transpose()
    }

    fn size(&self) -> Result<Option<(u32, u32)>> {
        self.value("--size")?
            .map(|value| {
                let (w, h) = value
                    .split_once(['x', 'X'])
                    .ok_or("--size expects WIDTHxHEIGHT")?;
                let (w, h) = (w.parse()?, h.parse()?);
                still::check_size(w, h)?;
                Ok((w, h))
            })
            .transpose()
    }

    fn has(&self, name: &str) -> bool {
        self.switches.contains(name)
    }

    fn pair(&self) -> Result<(&Path, &Path)> {
        match self.files.as_slice() {
            [input, output] => Ok((input, output)),
            _ => Err("expected one input and one output path".into()),
        }
    }

    fn convert_command(
        &self,
        input: &Path,
        output: &Path,
        omit: &[&str],
        add: Option<&str>,
    ) -> String {
        let mut argv = vec![
            "av".into(),
            "convert".into(),
            input.as_os_str().to_owned(),
            output.as_os_str().to_owned(),
        ];
        for (name, value) in &self.options {
            if !omit.contains(&name.as_str()) && !matches!(name.as_str(), "--to" | "--out") {
                argv.extend([name.into(), value.clone()]);
            }
        }
        if extension(input).eq_ignore_ascii_case("svg") {
            argv.extend(
                self.fonts
                    .iter()
                    .flat_map(|path| ["--font".into(), path.as_os_str().to_owned()]),
            );
        }
        for name in ["--lossless", "--strip", "--srgb"] {
            if self.has(name) && !omit.contains(&name) {
                argv.push(name.into());
            }
        }
        argv.extend(add.map(OsString::from));
        if self.has("--json") {
            argv.push("--json".into());
        }
        hint::command(argv)
    }
}

pub fn run(command: &str, raw: &[OsString]) -> Result<u8> {
    if command == "redact" {
        return redact::run(raw);
    }
    let args = parse(command, raw)?;
    match command {
        "convert" => convert(&args),
        "slideshow" => video::slideshow(&args),
        _ => video::extract(command, &args),
    }
}

fn extension(path: &Path) -> &str {
    path.extension().and_then(OsStr::to_str).unwrap_or("")
}

/// Still formats a refusal hint may suggest, in order of preference.
const STILL_HINTS: &[&str] = &["png", "jpg", "webp", "avif"];

/// The output a refusal hint suggests: `output` with the first extension in
/// `prefer` that this build writes and that does not name the input, so the
/// hint does not point back at the source (`av convert a.png a.heic` suggests
/// `a.jpg`, not `a.png`). When none fits, PNG under a `-converted` stem.
/// The comparison is lexical (`./` ignored): good enough for advisory text.
fn hint_output(input: &Path, output: &Path, prefer: &[&str]) -> PathBuf {
    hint_output_with(input, output, prefer, Format::enabled)
}

fn hint_output_with(
    input: &Path,
    output: &Path,
    prefer: &[&str],
    writes: impl Fn(Format) -> bool,
) -> PathBuf {
    let strip_curdir = |path: &Path| -> PathBuf {
        path.components()
            .filter(|part| *part != std::path::Component::CurDir)
            .collect()
    };
    let source = strip_curdir(input);
    let distinct = |path: &PathBuf| strip_curdir(path) != source;
    prefer
        .iter()
        .map(|ext| output.with_extension(ext))
        .find(|path| distinct(path) && Format::from_path(path).is_some_and(&writes))
        .or_else(|| Some(output.with_extension("png")).filter(distinct))
        .unwrap_or_else(|| {
            let stem = output.file_stem().unwrap_or(OsStr::new("output"));
            let mut name = stem.to_os_string();
            name.push("-converted.png");
            output.with_file_name(name)
        })
}

fn convert(args: &Args) -> Result<u8> {
    let max = args.number("--max-size", 1, still::MAX_SIDE)?;
    let size = args.size()?;
    let quality = args.number("--quality", 0, 100)?;
    let lossless = args.has("--lossless");
    let batch = match (args.value("--to")?, args.get("--out")) {
        (None, None) => None,
        (Some(ext), Some(dir))
            if !args.files.is_empty() && ext.bytes().all(|c| c.is_ascii_alphanumeric()) =>
        {
            Some((ext, Path::new(dir)))
        }
        _ => return Err("batch conversion requires input files, --to FORMAT and --out DIR".into()),
    };
    let jobs = if let Some((ext, dir)) = batch {
        let mut names = HashSet::new();
        let mut jobs = Vec::new();
        for input in &args.files {
            let stem = input.file_stem().ok_or("input has no file name")?;
            let mut file = dir.join(stem);
            file.set_extension(ext);
            if !names.insert(file.clone()) {
                return Err(format!("batch outputs collide at {}", file.display()).into());
            }
            jobs.push((input.as_path(), file));
        }
        jobs
    } else {
        let (input, output) = args.pair()?;
        vec![(input, output.to_owned())]
    };
    if !args.fonts.is_empty()
        && !jobs
            .iter()
            .any(|(input, _)| extension(input).eq_ignore_ascii_case("svg"))
    {
        return Err("--font requires SVG input".into());
    }
    #[cfg(feature = "image-svg")]
    if args.fonts.len() > av::svg::MAX_FONT_FILES {
        return Err(format!("SVG accepts at most {} font files", av::svg::MAX_FONT_FILES).into());
    }

    for (input, output) in &jobs {
        if max.is_some() && size.is_some() {
            return hint::refuse(
                "choose either --size or --max-size",
                args.convert_command(input, output, &["--max-size"], None),
            );
        }
        if quality.is_some() && lossless {
            return hint::refuse(
                "--quality controls lossy encoding and cannot be used with --lossless",
                args.convert_command(input, output, &["--quality"], None),
            );
        }
        let format = Format::from_path(output);
        if !lossless
            && !args.has("--strip")
            && !args.has("--srgb")
            && quality.is_none()
            && max.is_none()
            && size.is_none()
        {
            if format == Some(Format::Gif)
                && Format::from_path(input).is_none()
                && !extension(input).eq_ignore_ascii_case("svg")
            {
                if args.has("--dry-run") {
                    return receipt(
                        json!({"published":false, "command":"gif", "input":input, "output":output}),
                    );
                }
                return video::extract(
                    "gif",
                    &Args {
                        files: vec![input.to_path_buf(), output.clone()],
                        fonts: Vec::new(),
                        options: Default::default(),
                        switches: args.switches.clone(),
                    },
                );
            }
            #[cfg(feature = "image-gif")]
            if video::is_video(output) && Format::from_path(input) == Some(Format::Gif) {
                return video::gif_to_video(input, output, args.has("--dry-run"));
            }
            #[cfg(feature = "image-webp")]
            if video::is_video(output) && Format::from_path(input) == Some(Format::Webp) {
                return video::webp_to_video(input, output, args.has("--dry-run"));
            }
        }
        let Some(format) = format else {
            return hint::refuse(
                "av convert writes PNG, JPEG, AVIF, WebP and GIF, or video from animated GIF and WebP",
                args.convert_command(
                    input,
                    &hint_output(input, output, STILL_HINTS),
                    &["--quality", "--lossless"],
                    None,
                ),
            );
        };
        if !format.enabled() {
            return hint::refuse(
                format!("{} support is disabled in this build", format.name()),
                args.convert_command(
                    input,
                    &hint_output(input, output, STILL_HINTS),
                    &["--quality", "--lossless"],
                    None,
                ),
            );
        }
        if let Some(reason) = match (format, quality, lossless) {
            (Format::Png, Some(_), _) => {
                Some("PNG is always lossless and does not accept --quality")
            }
            (Format::Jpeg, _, true) => Some("av writes baseline JPEG, which is lossy"),
            (Format::Avif, _, true) => Some("the rav1e encoder cannot write bit-exact AVIF"),
            (Format::Png, _, true) => Some("PNG is already lossless"),
            (Format::Gif, _, true) => {
                Some("GIF quantises colours to a palette and cannot promise lossless output")
            }
            _ => None,
        } {
            let alternative = if lossless && format != Format::Png {
                hint_output(input, output, &["webp", "png"])
            } else {
                output.clone()
            };
            let keep_lossless = Format::from_path(&alternative) == Some(Format::Webp);
            return hint::refuse(
                reason,
                args.convert_command(
                    input,
                    &alternative,
                    &["--quality", "--lossless"],
                    (lossless && keep_lossless).then_some("--lossless"),
                ),
            );
        }
        if extension(input).eq_ignore_ascii_case("svg") {
            #[cfg(not(feature = "image-svg"))]
            return hint::refuse(
                "SVG input requires an av build with image-svg enabled",
                "cargo build --release -p av --features image-svg".into(),
            );
        } else if Format::from_path(input).is_none() {
            return hint::refuse(
                "av does not support this image input extension. Use ffmpeg first.",
                hint::image(input, |png| args.convert_command(png, output, &[], None)),
            );
        }
    }
    if args.has("--dry-run") {
        return receipt(json!({"published":false, "jobs":jobs}));
    }
    #[cfg(feature = "image-svg")]
    let text = if args.fonts.is_empty() {
        av::svg::Text::Refuse
    } else {
        av::svg::Text::Fonts(av::svg::Fonts::load(&args.fonts)?)
    };
    if let Some((_, dir)) = batch {
        fs::create_dir_all(dir)?;
    }
    let mut pending = Vec::new();
    for (input, output) in &jobs {
        let format = Format::from_path(output).expect("validated output format");
        let source = Format::from_path(input);
        let picture = if let Some(source) = source {
            still::decode(source, &still::read(input)?)?
        } else {
            #[cfg(feature = "image-svg")]
            {
                let svg = av::svg::Svg::read_with_text(fs::File::open(input)?, text.clone())
                    .map_err(|error| {
                        if error == av::svg::TEXT_NEEDS_FONTS {
                            format!("{error}. Supply --font (e.g. av convert in.svg out.avif --font /path/Inter.ttf), or convert text to paths first.")
                        } else {
                            error
                        }
                    })?;
                let (w, h) = svg.size();
                let target = size
                    .or_else(|| max.map(|cap| still::fit(w, h, cap)))
                    .unwrap_or((w, h));
                still::Picture {
                    image: still::rgba(target.0, target.1, svg.render(target)?)?,
                    depth: 8,
                    frames: 1,
                }
            }
            #[cfg(not(feature = "image-svg"))]
            unreachable!("validated input format")
        };
        if picture.frames > 1 {
            let path = output.with_extension("webm");
            let command = if matches!(source, Some(Format::Gif | Format::Webp)) {
                args.convert_command(
                    input,
                    &path,
                    &[
                        "--quality",
                        "--lossless",
                        "--max-size",
                        "--size",
                        "--strip",
                        "--srgb",
                    ],
                    None,
                )
            } else {
                hint::command([
                    OsStr::new("ffmpeg"),
                    OsStr::new("-i"),
                    input.as_os_str(),
                    path.as_os_str(),
                ])
            };
            return hint::refuse("still conversion would discard animation frames", command);
        }
        let mut image = picture.image;
        if args.has("--strip") {
            image.meta.exif = None;
            image.meta.xmp = None;
        }
        if args.has("--srgb") {
            still::srgb(&mut image)?;
        }
        let target = size.or_else(|| max.map(|cap| still::fit(image.width(), image.height(), cap)));
        if let Some(reason) = still::colour_refusal(
            &image,
            format,
            target.is_some_and(|dims| dims != (image.width(), image.height())),
        ) {
            return hint::refuse(
                reason,
                args.convert_command(input, output, &[], Some("--srgb")),
            );
        }
        if let Some(target) = target {
            still::resize(&mut image, target)?;
        }
        if format == Format::Gif && (image.meta.exif.is_some() || image.meta.xmp.is_some()) {
            return hint::refuse(
                "GIF output cannot carry this EXIF or XMP metadata",
                args.convert_command(input, output, &[], Some("--strip")),
            );
        }
        let mut file = Pending::new(output)?;
        still::encode(
            &mut file.file,
            &image,
            format,
            quality.unwrap_or(80) as u8,
            lossless,
        )?;
        pending.push(file);
    }
    publish(&mut pending)?;
    receipt(
        json!({"published":true, "outputs":jobs.iter().map(|(_, out)| out).collect::<Vec<_>>()}),
    )
}

fn publish(files: &mut [Pending]) -> Result<()> {
    for file in &mut *files {
        file.publish()?;
    }
    for file in files {
        file.commit();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{STILL_HINTS, hint_output, hint_output_with};
    use crate::still::Format;
    use std::path::{Path, PathBuf};

    #[test]
    fn hint_output_never_names_the_input() {
        for input in ["gallery.png", "./gallery.png"] {
            let got = hint_output(Path::new(input), Path::new("gallery.heic"), STILL_HINTS);
            assert_ne!(got, PathBuf::from("gallery.png"), "{input}");
            assert!(
                Format::from_path(&got).is_some_and(Format::enabled),
                "{got:?}"
            );
        }
        assert_eq!(
            hint_output(Path::new("photo.jpg"), Path::new("photo.heic"), STILL_HINTS),
            PathBuf::from("photo.png")
        );
        assert_eq!(
            hint_output(Path::new("a.png"), Path::new("out/a.heic"), STILL_HINTS),
            PathBuf::from("out/a.png")
        );
        assert_eq!(
            hint_output(Path::new("a.webp"), Path::new("a.avif"), &["webp", "png"]),
            PathBuf::from("a.png")
        );
    }

    #[test]
    fn png_only_build_still_avoids_the_input() {
        let png_only = |format: Format| format == Format::Png;
        assert_eq!(
            hint_output_with(
                Path::new("gallery.png"),
                Path::new("gallery.heic"),
                STILL_HINTS,
                png_only
            ),
            PathBuf::from("gallery-converted.png")
        );
        assert_eq!(
            hint_output_with(
                Path::new("a.png"),
                Path::new("a.avif"),
                &["webp", "png"],
                png_only
            ),
            PathBuf::from("a-converted.png")
        );
        assert_eq!(
            hint_output_with(
                Path::new("a.jpg"),
                Path::new("a.heic"),
                STILL_HINTS,
                png_only
            ),
            PathBuf::from("a.png")
        );
    }
}
