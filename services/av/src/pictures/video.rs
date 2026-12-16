use super::{Args, extension, publish, receipt};
use crate::{
    decode, hint,
    still::{self, Cicp, Format, Image, Result},
};
use media_audio::pending::Pending;
use serde_json::{Value, json};
use std::{
    cell::Cell,
    ffi::{OsStr, OsString},
    fs, io,
    path::Path,
};

const SECOND: u64 = 1_000_000_000;
const MAX_OUTPUT_FRAMES: usize = 10_000;
const FRAME_BATCH: usize = 64;
const MAX_SLIDES: usize = 256;

#[derive(Debug)]
struct SamplingComplete;

impl std::fmt::Display for SamplingComplete {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("av image sampling complete")
    }
}

impl std::error::Error for SamplingComplete {}

pub fn is_video(path: &Path) -> bool {
    ["mp4", "webm"]
        .iter()
        .any(|ext| extension(path).eq_ignore_ascii_case(ext))
}

fn time(value: &str) -> Result<u64> {
    let parts: Vec<_> = value.trim_end_matches('s').split(':').collect();
    if parts.len() > 3 {
        return Err("expected seconds, MM:SS or HH:MM:SS".into());
    }
    let mut seconds = 0.0;
    for (i, part) in parts.iter().enumerate() {
        let part: f64 = if i + 1 == parts.len() {
            part.parse()?
        } else {
            f64::from(part.parse::<u32>()?)
        };
        if !part.is_finite() || part < 0.0 || (i > 0 && part >= 60.0) {
            return Err("invalid timestamp component".into());
        }
        seconds = seconds * 60.0 + part;
    }
    if seconds > 10800.0 {
        return Err("time exceeds three hours".into());
    }
    Ok((seconds * SECOND as f64).round() as u64)
}

fn ns(args: &Args, option: &str, default: u64) -> Result<u64> {
    args.value(option)?.map_or(Ok(default), time)
}

fn picture(frame: &media_av1::DecodedFrame) -> Result<Image> {
    let (w, h) = (frame.width, frame.height);
    let (width, height) = (w.try_into()?, h.try_into()?);
    still::check_size(width, height)?;
    let cw = w.div_ceil(2);
    let chroma = cw * h.div_ceil(2);
    let [y, u, v] = &frame.planes;
    if y.len() != w * h || u.len() != chroma || v.len() != chroma {
        return Err("video frame is not planar 8-bit YUV 4:2:0".into());
    }
    // ITU-T H.273 Table 4. YCgCo (8) needs a separate transform.
    let (kr, kb) = match frame.matrix {
        1 | 2 => (0.2126, 0.0722), // Use BT.709 when the stream leaves the matrix unspecified.
        4 => (0.30, 0.11),
        5 | 6 => (0.299, 0.114), // BT.601, including SMPTE ST 170.
        7 => (0.212, 0.087),     // SMPTE ST 240.
        9 => (0.2627, 0.0593),
        12 if matches!(frame.primaries, 1 | 9 | 12) => {
            let [kr, _, kb] = still::luma_weights(frame.primaries);
            (kr, kb)
        }
        12 => {
            return Err(format!(
                "unsupported primaries {} for video colour matrix 12",
                frame.primaries
            )
            .into());
        }
        matrix => return Err(format!("unsupported video colour matrix {matrix}").into()),
    };
    let kg = 1.0 - kr - kb;
    let (black, y_scale, c_scale) = if frame.full_range {
        (0.0, 1.0, 1.0)
    } else {
        (16.0, 255.0 / 219.0, 255.0 / 224.0)
    };
    let mut pixels = Vec::with_capacity(w * h * 4);
    for (i, luma) in y.iter().enumerate() {
        let j = (i / w / 2) * cw + i % w / 2;
        let y = (f32::from(*luma) - black) * y_scale;
        let cb = (f32::from(u[j]) - 128.0) * c_scale;
        let cr = (f32::from(v[j]) - 128.0) * c_scale;
        let r = 2.0 * (1.0 - kr) * cr;
        let b = 2.0 * (1.0 - kb) * cb;
        pixels.extend(
            [y + r, y - (kb * b + kr * r) / kg, y + b, 255.0]
                .map(|c| c.round().clamp(0.0, 255.0) as u8),
        );
    }
    let mut image = still::rgba(width, height, pixels)?;
    image.cicp = Some(Cicp {
        primaries: frame.primaries,
        transfer: frame.transfer,
        #[cfg(feature = "image-avif")]
        matrix: 0,
        full_range: true,
    });
    Ok(image)
}

fn extract_command(command: &str, args: &Args, input: &Path, output: &Path) -> String {
    fn operand(path: &Path) -> OsString {
        if path.as_os_str().as_encoded_bytes().starts_with(b"--") {
            Path::new(".").join(path).into_os_string()
        } else {
            path.as_os_str().to_owned()
        }
    }
    let mut argv = vec![
        OsString::from("av"),
        command.into(),
        operand(input),
        operand(output),
    ];
    for (key, value) in &args.options {
        argv.extend([key.into(), value.clone()]);
    }
    if args.has("--json") {
        argv.push("--json".into());
    }
    hint::command(argv)
}

pub fn extract(command: &str, args: &Args) -> Result<u8> {
    let (input, output) = args.pair()?;
    let grab = command == "frame";
    let gif = command == "gif";
    let thumbs = command == "thumbs";
    let format = match (grab, gif, Format::from_path(output)) {
        (true, _, Some(format)) if format != Format::Gif => format,
        (false, true, Some(Format::Gif)) => Format::Gif,
        (false, false, _) => Format::Png,
        _ => {
            let good = output.with_extension(if gif { "gif" } else { "png" });
            let mut argv = vec![
                OsString::from("av"),
                command.into(),
                input.into(),
                good.into(),
            ];
            for (name, value) in &args.options {
                argv.extend([name.into(), value.clone()]);
            }
            if grab && args.get("--at").is_none() {
                argv.extend(["--at".into(), "0".into()]);
            }
            return hint::refuse(
                "unsupported image extension for this command",
                hint::command(argv),
            );
        }
    };
    if !format.enabled() {
        return disabled_family(format);
    }
    let start = if grab {
        time(args.value("--at")?.ok_or("frame requires --at TIME")?)?
    } else {
        ns(args, "--from", 0)?
    };
    let end = ns(args, "--to", u64::MAX)?;
    let (step, _fps) = if thumbs {
        (ns(args, "--every", 10 * SECOND)?, None)
    } else {
        let fps = args.number("--fps", 1, 60)?.or(gif.then_some(12));
        (fps.map_or(0, |fps| SECOND.div_ceil(u64::from(fps))), fps)
    };
    if end <= start || thumbs && step == 0 {
        return Err("expected --to after --from and a positive thumbnail interval".into());
    }
    let width = args.number("--width", 1, still::MAX_SIDE)?.unwrap_or(480);
    let cap = args.number("--max-size", 1, still::MAX_SIDE)?;
    let _repeats = args.number("--loop", 0, u16::MAX.into())?.unwrap_or(0) as u16;
    if args.has("--dry-run") {
        return receipt(
            json!({"published":false, "command":command, "input":input, "output":output}),
        );
    }

    let mut files = Vec::new();
    let mut animation = Vec::new();
    let mut animation_bytes = 0;
    let mut count = 0;
    let mut next = start;
    let mut last = None;
    let mut origin = None;
    let mut found = false;
    let mut previous = None;
    let partial = Cell::new(false);
    let retry_partial = |error: Box<dyn std::error::Error>| -> Box<dyn std::error::Error> {
        if !partial.get() {
            return error;
        }
        let name = output.file_name().unwrap_or_else(|| OsStr::new("frames"));
        let parent = output
            .file_name()
            .and_then(|_| output.parent())
            .unwrap_or(output);
        let retry = (1..)
            .map(|n| {
                let mut name = name.to_owned();
                name.push(format!(".retry-{n}"));
                parent.join(name)
            })
            .find(|path| path.symlink_metadata().is_err())
            .expect("unbounded retry suffixes");
        Box::new(hint::Refusal {
            reason: format!(
                "{error}. Completed batches remain in {}. Retry in a fresh output directory.",
                output.display()
            ),
            command: extract_command(command, args, input, &retry),
        })
    };
    let mut output_frame = |frame: &media_av1::DecodedFrame| -> Result<()> {
        if count >= MAX_OUTPUT_FRAMES {
            return Err("image output exceeds the 10,000 frame limit".into());
        }
        let mut image = picture(frame)?;
        if format != Format::Png {
            still::srgb(&mut image)?;
        }
        let dims = (image.width(), image.height());
        if gif {
            let height = (u64::from(dims.1) * u64::from(width) / u64::from(dims.0)).max(1) as u32;
            if dims.0 > width {
                still::resize(&mut image, (width, height))?;
            }
            let buffer = image.to_rgba8();
            animation_bytes += buffer.len();
            if animation_bytes > still::MAX_BYTES {
                return Err("GIF clip exceeds the 256 MiB working limit. Shorten it with --to or lower --width.".into());
            }
            animation.push((image.width(), image.height(), buffer));
        } else {
            if let Some(cap) = cap {
                still::resize(&mut image, still::fit(dims.0, dims.1, cap))?;
            }
            let path = if grab {
                output.to_owned()
            } else {
                fs::create_dir_all(output)?;
                output.join(format!("{:06}.png", count + 1))
            };
            let mut pending =
                Pending::new(&path).map_err(|error| format!("{}: {error}", path.display()))?;
            still::encode(&mut pending.file, &image, format, 80, false)?;
            files.push(pending);
            // Keep only one batch open. Earlier committed batches survive a
            // later failure. Pending rolls back files from an uncommitted batch.
            if files.len() == FRAME_BATCH {
                publish(&mut files)?;
                files.clear();
                partial.set(true);
            }
        }
        count += 1;
        Ok(())
    };

    let result = decode::visit_video(input, |frame| {
        found = true;
        let first = *origin.get_or_insert(frame.timestamp_ns);
        let ts = frame.timestamp_ns.saturating_sub(first).max(0) as u64;
        if last.is_some_and(|last| ts < last) {
            return Err("video presentation timestamps run backwards".into());
        }
        last = Some(ts);
        if step == 0 && !grab {
            return output_frame(&frame);
        }
        if grab && ts > start {
            output_frame(previous.as_ref().unwrap_or(&frame))?;
            return Err(SamplingComplete.into());
        }
        if !grab {
            while next < ts && next < end {
                output_frame(previous.as_ref().unwrap_or(&frame))?;
                next = next.saturating_add(step);
            }
            if ts >= end {
                return Err(SamplingComplete.into());
            }
        }
        previous = Some(frame);
        Ok(())
    });
    let complete = match result {
        Err(error) if error.is::<SamplingComplete>() => true,
        Err(error) if !found && error.is::<decode::VideoInputError>() => {
            let message = if matches!(
                error.downcast_ref::<decode::VideoInputError>(),
                Some(decode::VideoInputError::Hevc)
            ) {
                hint::HEVC.to_owned()
            } else {
                format!("{error}. av takes AV1 WebM or H.264 MP4 for this job. Use ffmpeg first.")
            };
            return hint::refuse(
                message,
                hint::video(input, |path| extract_command(command, args, path, output)),
            );
        }
        Err(error) if !found => {
            return decode::mp4_rewrite(Err(error), input, |path| {
                extract_command(command, args, path, output)
            });
        }
        other => {
            other.map_err(&retry_partial)?;
            false
        }
    };
    if let Some(frame) = previous
        && !complete
    {
        let last = last.unwrap_or(0);
        if grab && last >= start || !grab && next <= last && next < end {
            output_frame(&frame).map_err(&retry_partial)?;
        }
    }
    if count == 0 {
        return Err("no video frame in the requested time range".into());
    }
    #[cfg(feature = "image-gif")]
    if gif {
        let mut file = Pending::new(output)?;
        write_clip(&mut file.file, &animation, _fps.unwrap_or(12), _repeats)?;
        files.push(file);
    }
    publish(&mut files).map_err(retry_partial)?;
    receipt(json!({"published":true, "frames":count, "output":output}))
}

#[cfg(feature = "image-gif")]
fn write_clip(
    out: &mut impl io::Write,
    frames: &[(u32, u32, Vec<u8>)],
    fps: u32,
    repeats: u16,
) -> Result<()> {
    let (w, h, _) = &frames[0];
    let mut bins = vec![[0u64; 4]; 32 * 32 * 32];
    let bin = |r: u8, g: u8, b: u8| {
        ((r as usize >> 3) << 10) | ((g as usize >> 3) << 5) | (b as usize >> 3)
    };
    for (width, height, pixels) in frames {
        if (width, height) != (w, h) {
            return Err("video dimensions change within the GIF clip".into());
        }
        for p in pixels.chunks_exact(4) {
            let row = &mut bins[bin(p[0], p[1], p[2])];
            row[0] += 1;
            for c in 0..3 {
                row[c + 1] += u64::from(p[c]);
            }
        }
    }
    bins.retain(|row| row[0] != 0);
    bins.sort_unstable_by_key(|row| std::cmp::Reverse(row[0]));
    let palette: Vec<[u8; 3]> = bins
        .iter()
        .take(256)
        .map(|row| [row[1], row[2], row[3]].map(|sum| (sum / row[0]) as u8))
        .collect();
    let indexed: Vec<_> = (0..32768)
        .map(|i| {
            let colour = [(i >> 10) & 31, (i >> 5) & 31, i & 31].map(|c| c * 8 + 4);
            palette
                .iter()
                .enumerate()
                .min_by_key(|(_, p)| {
                    (0..3)
                        .map(|c| (colour[c] - i32::from(p[c])).pow(2))
                        .sum::<i32>()
                })
                .map_or(0, |(i, _)| i as u8)
        })
        .collect();
    // gif::Encoder pads the table to the size encoded in the GIF header.
    let colours: Vec<_> = palette.into_iter().flatten().collect();
    let mut writer = gif::Encoder::new(out, (*w).try_into()?, (*h).try_into()?, &colours)?;
    writer.set_repeat(if repeats == 0 {
        gif::Repeat::Infinite
    } else {
        gif::Repeat::Finite(repeats)
    })?;
    const DITHER: [[i16; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    for (i, (_, _, pixels)) in frames.iter().enumerate() {
        let data: Vec<_> = pixels
            .chunks_exact(4)
            .enumerate()
            .map(|(j, p)| {
                let d = DITHER[(j / *w as usize) % 4][j % *w as usize % 4] - 8;
                let [r, g, b] = [p[0], p[1], p[2]].map(|c| (i16::from(c) + d).clamp(0, 255) as u8);
                indexed[bin(r, g, b)]
            })
            .collect();
        let tick = |i| (i * 100 + fps as usize / 2) / fps as usize;
        writer.write_frame(&gif::Frame {
            width: *w as u16,
            height: *h as u16,
            delay: (tick(i + 1) - tick(i)) as u16,
            buffer: data.into(),
            ..Default::default()
        })?;
    }
    writer.into_inner()?;
    Ok(())
}

pub fn slideshow(args: &Args) -> Result<u8> {
    let (output, inputs) = args
        .files
        .split_last()
        .ok_or("expected images and an output video")?;
    if !is_video(output) {
        let alt = output.with_extension("webm");
        let mut argv = vec![OsString::from("av"), "slideshow".into()];
        argv.extend(inputs.iter().map(|p| p.as_os_str().to_owned()));
        argv.push(alt.into());
        for (name, value) in &args.options {
            argv.extend([name.into(), value.clone()]);
        }
        return hint::refuse(
            "slideshow writes AV1 WebM or H.264 MP4",
            hint::command(argv),
        );
    }
    let each = ns(args, "--each", 3 * SECOND)?;
    if each == 0 {
        return Err("--each must be greater than zero".into());
    }
    let paths = if let [dir] = inputs
        && dir.is_dir()
    {
        let mut paths = fs::read_dir(dir)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<io::Result<Vec<_>>>()?;
        paths.retain(|path| path.is_file() && Format::from_path(path).is_some());
        paths.sort();
        paths
    } else {
        inputs.to_vec()
    };
    if paths.is_empty() || paths.len() > MAX_SLIDES {
        return Err("slideshow needs 1–256 images".into());
    }
    let size = args.size()?;
    if args.has("--dry-run") {
        return receipt(
            json!({"published":false, "inputs":paths, "output":output, "each_ns":each}),
        );
    }
    let slides = paths.iter().map(|path| {
        let format = Format::from_path(path)
            .ok_or_else(|| format!("unsupported image: {}", path.display()))?;
        if !format.enabled() {
            return disabled_family(format);
        }
        let image = still::decode(format, &still::read(path)?)?;
        if image.frames > 1 {
            return hint::refuse(
                "slideshow expects stills; use convert for animated GIF",
                hint::command([
                    OsStr::new("av"),
                    OsStr::new("convert"),
                    path.as_os_str(),
                    output.as_os_str(),
                ]),
            );
        }
        Ok((image.image, each))
    });
    render(output, size, slides)
}

fn disabled_family<T>(format: Format) -> Result<T> {
    hint::refuse(
        format!("{} support is disabled in this build", format.name()),
        "cargo build --release -p av".into(),
    )
}

#[cfg(feature = "image-gif")]
pub fn gif_to_video(input: &Path, output: &Path, dry: bool) -> Result<u8> {
    if dry {
        return receipt(json!({"published":false, "input":input, "output":output}));
    }
    let decoded = still::gif_image::animation(&still::read(input)?, MAX_SLIDES)?;
    let slides = decoded.frames.into_iter().map(|frame| {
        let mut image = still::rgba(decoded.width, decoded.height, frame.rgba)?;
        image.icc = decoded.icc.clone();
        Ok((image, u64::from(frame.delay_ms.max(20)) * 1_000_000))
    });
    render(output, None, slides)
}

fn render(
    output: &Path,
    size: Option<(u32, u32)>,
    slides: impl Iterator<Item = Result<(Image, u64)>>,
) -> Result<u8> {
    let root = tempfile::tempdir()?;
    let mut segments: Vec<Value> = Vec::new();
    let mut ns = 0u64;
    let mut slot = 0u64;
    let mut canvas = size;
    let mut staged = 0;
    let mp4 = extension(output).eq_ignore_ascii_case("mp4");
    for (i, slide) in slides.enumerate() {
        let (mut image, delay) = slide?;
        let dims = *canvas.get_or_insert_with(|| {
            let (w, h) = (image.width(), image.height());
            (((w + 1) & !1).max(16), ((h + 1) & !1).clamp(16, 4320))
        });
        still::check_size(dims.0, dims.1)?;
        if !dims.0.is_multiple_of(2) || !dims.1.is_multiple_of(2) {
            return Err("video size must be even on both axes".into());
        }
        still::srgb(&mut image)?;
        image.meta = Default::default();
        let name = format!("{i:06}.png");
        let mut file = fs::File::create(root.path().join(&name))?;
        still::encode(&mut file, &image, Format::Png, 0, true)?;
        staged += file.metadata()?.len();
        if staged > 512 * 1024 * 1024 {
            return Err("slideshow PNG staging limit exceeded (512 MiB)".into());
        }
        // Round cumulative time on the render engine's 30 fps grid.
        let frame = |ns| (ns * 30 + SECOND / 2) / SECOND;
        let start = slot;
        ns += delay;
        let end = frame(ns).max(start + 1);
        slot = end;
        segments.push(json!({"still":name, "at_s":start as f64 / 30.0, "duration_s":(end-start) as f64 / 30.0}));
    }
    let (w, h) = canvas.ok_or("no images")?;
    let last = segments.last().ok_or("no images")?;
    let duration = last["at_s"].as_f64().unwrap() + last["duration_s"].as_f64().unwrap();
    let timeline = json!({"version":1,"duration_s":duration,
        "video":{"width":w,"height":h,"fps":30,"segments":segments},
        "audio":{"sample_rate":48000,"channels":2,"sources":[],"master":{"integrated_lufs":-14,"true_peak_dbtp":-1}},
        "encode":{"speed":10,"qp":100,"tile_cols":1,"tile_rows":1,"threads":2,"chunks":1,"keyint_s":2}});
    let path = root.path().join("timeline.json");
    fs::write(&path, serde_json::to_vec(&timeline)?)?;
    av::render::run_video_only(&path, output, mp4)
}

#[cfg(feature = "image-webp")]
pub fn webp_to_video(input: &Path, output: &Path, dry: bool) -> Result<u8> {
    if dry {
        return receipt(json!({"published":false, "input":input, "output":output}));
    }
    let bytes = still::read(input)?;
    let mut decoder = image_webp::WebPDecoder::new(io::Cursor::new(&bytes))?;
    decoder.set_memory_limit(still::MAX_BYTES);
    let (w, h) = decoder.dimensions();
    still::check_size(w, h)?;
    let count = decoder.num_frames();
    if count == 0 || count as usize > MAX_SLIDES {
        return Err("WebP input needs 1–256 animation frames".into());
    }
    let icc = decoder.icc_profile()?;
    let exif = decoder.exif_metadata()?.map(still::webp_exif);
    let len = decoder.output_buffer_size().ok_or("WebP size overflow")?;
    let slides = (0..count).map(|_| {
        let mut pixels = vec![0; len];
        let delay = decoder.read_frame(&mut pixels)?;
        let mut image = still::from_web_pixels(w, h, pixels, decoder.has_alpha())?;
        image.icc = icc.clone();
        image.meta.exif = exif.clone();
        image.upright(true);
        Ok((image, u64::from(delay.max(20)) * 1_000_000))
    });
    render(output, None, slides)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_matrix_codes_follow_h273() {
        let mut frame = media_av1::DecodedFrame {
            width: 2,
            height: 2,
            timestamp_ns: 0,
            planes: [vec![100; 4], vec![100], vec![170]],
            primaries: 6,
            transfer: 6,
            matrix: 6,
            full_range: true,
        };
        assert_eq!(
            picture(&frame).unwrap().to_rgba8(),
            [159, 80, 50, 255].repeat(4)
        );
        frame.matrix = 7;
        assert_eq!(
            picture(&frame).unwrap().to_rgba8(),
            [166, 86, 49, 255].repeat(4)
        );
        frame.matrix = 8;
        assert_eq!(
            picture(&frame).err().unwrap().to_string(),
            "unsupported video colour matrix 8"
        );
        frame.matrix = 12;
        assert!(
            picture(&frame)
                .err()
                .unwrap()
                .to_string()
                .contains("unsupported primaries 6")
        );
        frame.primaries = 1;
        let derived = picture(&frame).unwrap().to_rgba8();
        frame.matrix = 1;
        assert_eq!(derived, picture(&frame).unwrap().to_rgba8());
    }

    #[test]
    fn bt2020_pq_frame_preserves_colour_through_png_and_srgb_conversion() {
        let frame = media_av1::DecodedFrame {
            width: 2,
            height: 2,
            timestamp_ns: 0,
            planes: [vec![100; 4], vec![128], vec![128]],
            primaries: 9,
            transfer: 16,
            matrix: 9,
            full_range: false,
        };
        let mut image = picture(&frame).unwrap();
        let cicp = image.cicp.unwrap();
        assert_eq!((cicp.primaries, cicp.transfer), (9, 16));
        assert!(cicp.full_range);

        let mut png = Vec::new();
        still::encode(&mut png, &image, Format::Png, 80, false).unwrap();
        let decoded = still::decode(Format::Png, &png).unwrap().image;
        assert_eq!(decoded.cicp, Some(cicp));

        let pq_pixels = image.to_rgba8();
        still::srgb(&mut image).unwrap();
        assert!(image.cicp.is_none());
        assert_ne!(image.to_rgba8(), pq_pixels);
    }

    #[cfg(feature = "image-gif")]
    #[test]
    fn odd_clip_palette_decodes_with_the_gif_reader() {
        let rgb = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];
        let frame = rgb.concat();
        let mut bytes = Vec::new();
        write_clip(
            &mut bytes,
            &[(3, 1, frame.clone()), (3, 1, frame.clone())],
            12,
            3,
        )
        .unwrap();
        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::RGBA);
        let mut decoder = options.read_info(bytes.as_slice()).unwrap();
        assert_eq!(decoder.global_palette().unwrap().len(), 12);
        for _ in 0..2 {
            assert_eq!(
                decoder.read_next_frame().unwrap().unwrap().buffer.as_ref(),
                frame
            );
        }
        assert!(decoder.read_next_frame().unwrap().is_none());
    }
}
