use media_av1::{Encoder, Settings, Target, reference::ReferenceTracker};
use media_frame::Bgra;
use media_vfl::reader::{Directory, Reader};
use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
mod mp4;
pub use mp4::{Mp4Options, audio_mp4};

#[derive(Clone, Copy)]
enum Format {
    Webm,
    Mp4(Mp4Options),
}

enum AudioPackets {
    Opus(media_opus::OpusHead, Vec<media_opus::Packet>),
    Aac(mp4::Aac),
}

type Directories = Vec<Input>;
#[derive(Clone, Debug)]
enum Input {
    Vfl(Arc<Directory>, bool),
    Still(Arc<Still>),
    Frames(Arc<FrameSeq>),
    Solid([u8; 3]),
}
/// A folder of numbered PNG frames (for example a renderer's PNG sequence
/// export), played one file per 30 fps slot in name order. It is one source
/// and one segment, so the encoder predicts between its frames instead of
/// starting a keyframe for every picture as separate stills would.
#[derive(Debug)]
struct FrameSeq {
    base: PathBuf,
    dir: PathBuf,
    names: Vec<OsString>,
    width: u32,
    height: u32,
}
/// Three hours at 30 fps: the longest a timeline may be (10800 s, see `time`).
const FRAMES_LIMIT: usize = 10800 * 30;
#[derive(Debug)]
struct Still {
    file: std::fs::File,
    #[cfg(feature = "image-svg")]
    svg: bool,
    #[cfg(feature = "image-svg")]
    svg_fonts: Vec<PathBuf>,
    #[cfg(feature = "image-svg")]
    font_base: Option<PathBuf>,
    scaled: std::sync::Mutex<HashMap<(usize, usize), Arc<Bgra>>>,
    #[cfg(test)]
    decodes: std::sync::atomic::AtomicUsize,
}
const STILL_FILE_BYTES_LIMIT: u64 = 64 * 1024 * 1024;
const STILL_DIMENSION_LIMIT: u32 = 7680;
const STILL_PIXELS_LIMIT: u64 = 7680 * 4320;
const STILL_DECODE_BYTES_LIMIT: usize = 256 * 1024 * 1024;

fn png_reader(
    file: &std::fs::File,
) -> Result<png::Reader<io::BufReader<std::io::Take<std::fs::File>>>> {
    use std::io::{Seek, SeekFrom};
    let mut file = file.try_clone()?;
    file.seek(SeekFrom::Start(0))?;
    let mut decoder = png::Decoder::new_with_limits(
        io::BufReader::new(file.take(STILL_FILE_BYTES_LIMIT)),
        png::Limits {
            bytes: STILL_DECODE_BYTES_LIMIT,
        },
    );
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    // Check IHDR before read_info can initialise row/image decoder buffers.
    let info = decoder.read_header_info()?;
    if info.width == 0
        || info.height == 0
        || info.width > STILL_DIMENSION_LIMIT
        || info.height > STILL_DIMENSION_LIMIT
        || u64::from(info.width) * u64::from(info.height) > STILL_PIXELS_LIMIT
    {
        return refuse("still_dimensions_limit");
    }
    let reader = decoder.read_info()?;
    if reader.info().animation_control.is_some() {
        return refuse("still_animation");
    }
    Ok(reader)
}
/// Open a still inside the canonical `base`: a regular file, no symlink escape,
/// within the per-file size cap.
fn open_confined_image(base: &Path, path: &Path) -> Result<std::fs::File> {
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return refuse("still_regular_file");
    }
    let resolved = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    if !resolved.starts_with(base) {
        return refuse("segment_path_escape");
    }
    if meta.len() > STILL_FILE_BYTES_LIMIT {
        return refuse("still_file_bytes_limit");
    }
    Ok(file)
}
fn composite_channel(channel: u8, alpha: u8) -> u8 {
    ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8
}

#[cfg(feature = "image-svg")]
fn read_svg(
    file: impl io::Read,
    fonts: &[PathBuf],
    font_base: Option<&Path>,
) -> Result<crate::svg::Svg> {
    use crate::svg::{Fonts, Svg, Text};
    let text = if fonts.is_empty() {
        Text::Refuse
    } else if let Some(base) = font_base {
        Text::Fonts(Fonts::load_with(fonts, |path| {
            if path.as_os_str().is_empty()
                || path.components().any(|part| {
                    !matches!(
                        part,
                        std::path::Component::Normal(_) | std::path::Component::CurDir
                    )
                })
            {
                return Err(
                    "timeline font paths must be relative to the timeline directory".into(),
                );
            }
            open_confined_image(base, &base.join(path)).map_err(|e| e.to_string())
        })?)
    } else {
        Text::Fonts(Fonts::load(fonts)?)
    };
    Ok(Svg::read_with_text(file, text).map_err(|error| {
        if error == crate::svg::TEXT_NEEDS_FONTS {
            format!("{error}. Supply --font (e.g. av render timeline.json --out out.webm --font /path/Inter.ttf), or convert text to paths first.")
        } else {
            error
        }
    })?)
}

#[cfg(feature = "image-svg")]
fn decode_svg(svg: crate::svg::Svg, width: usize, height: usize) -> Result<Bgra> {
    let (w, h) = svg.size();
    let (sw, sh) = fit_frame(w as usize, h as usize, width, height);
    let mut pixels = svg.render((sw as u32, sh as u32))?;
    for p in pixels.chunks_exact_mut(4) {
        p.swap(0, 2);
        let alpha = p[3];
        for channel in &mut p[..3] {
            *channel = composite_channel(*channel, alpha);
        }
        p[3] = 255;
    }
    pad_frame(Bgra::new(sw, sh, pixels)?, width, height)
}

/// Decode a PNG to BGRA, compositing any transparency onto black.
fn decode_png(file: &std::fs::File) -> Result<Bgra> {
    let mut r = png_reader(file)?;
    let size = r
        .output_buffer_size()
        .filter(|n| *n <= STILL_DECODE_BYTES_LIMIT)
        .ok_or("render: still_decode_bytes_limit")?;
    let mut pixels = vec![0; size];
    let info = r.next_frame(&mut pixels)?;
    let mut bgra = Vec::with_capacity(info.width as usize * info.height as usize * 4);
    let channels = info.color_type.samples();
    for p in pixels[..info.buffer_size()].chunks_exact(channels) {
        let (red, green, blue, alpha) = match info.color_type {
            png::ColorType::Rgb => (p[0], p[1], p[2], 255),
            png::ColorType::Rgba => (p[0], p[1], p[2], p[3]),
            png::ColorType::Grayscale => (p[0], p[0], p[0], 255),
            png::ColorType::GrayscaleAlpha => (p[0], p[0], p[0], p[1]),
            _ => return refuse("still_colour_type"),
        };
        // Composite transparency onto the programme's black canvas.
        for c in [blue, green, red] {
            bgra.push(composite_channel(c, alpha));
        }
        bgra.push(255);
    }
    Ok(Bgra::new(info.width as usize, info.height as usize, bgra)?)
}
/// Catalogue a frame folder: its `.png` files in name order, sized by the
/// first. Every later frame must match that size (checked as it decodes).
fn open_frames(base: &Path, relative: &Path) -> Result<(Input, u64, u64)> {
    let base = std::fs::canonicalize(base)?;
    let dir = std::fs::canonicalize(base.join(relative))?;
    if !dir.starts_with(&base) {
        return refuse("segment_path_escape");
    }
    if !std::fs::metadata(&dir)?.is_dir() {
        return refuse("frames_directory");
    }
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let name = entry?.file_name();
        let png = Path::new(&name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("png"));
        if png {
            names.push(name);
            if names.len() > FRAMES_LIMIT {
                return refuse(&format!(
                    "frames_limit: {} holds more than {FRAMES_LIMIT} .png files (three hours at 30 fps); split it into several folders, one frames segment each",
                    relative.display()
                ));
            }
        }
    }
    if names.is_empty() {
        return refuse(&format!(
            "frames_empty: {} holds no .png files; export the sequence as PNG, or use a still segment for a single image",
            relative.display()
        ));
    }
    names.sort_unstable();
    let first = open_confined_image(&base, &dir.join(&names[0]))?;
    let reader = png_reader(&first)?;
    let (width, height) = (reader.info().width, reader.info().height);
    Ok((
        Input::Frames(Arc::new(FrameSeq {
            base,
            dir,
            names,
            width,
            height,
        })),
        u64::from(width),
        u64::from(height),
    ))
}
fn open_still(
    base: &Path,
    relative: &Path,
    _canvas: (usize, usize),
    fonts: &[PathBuf],
    _cli_fonts: &[PathBuf],
) -> Result<(Input, u64, u64)> {
    let base = std::fs::canonicalize(base)?;
    let file = open_confined_image(&base, &base.join(relative))?;
    let png_size = || -> Result<(u32, u32)> {
        let reader = png_reader(&file)?;
        Ok((reader.info().width, reader.info().height))
    };
    let svg = is_svg(relative);
    if !svg && !fonts.is_empty() {
        return refuse("fonts require an SVG still");
    }
    #[cfg(feature = "image-svg")]
    let (svg_fonts, font_base) = if !svg {
        (&[][..], None)
    } else if fonts.is_empty() {
        (_cli_fonts, None)
    } else {
        (fonts, Some(base))
    };
    #[cfg(feature = "image-svg")]
    let (w, h) = if svg {
        let size = (_canvas.0 as u32, _canvas.1 as u32);
        crate::svg::check_size(size)?;
        read_svg(&file, svg_fonts, font_base.as_deref())?;
        size
    } else {
        png_size()?
    };
    #[cfg(not(feature = "image-svg"))]
    let (w, h) = if svg {
        return Err("SVG stills require the image-svg build feature".into());
    } else {
        png_size()?
    };
    Ok((
        Input::Still(Arc::new(Still {
            file,
            #[cfg(feature = "image-svg")]
            svg,
            #[cfg(feature = "image-svg")]
            svg_fonts: svg_fonts.to_vec(),
            #[cfg(feature = "image-svg")]
            font_base,
            scaled: Default::default(),
            #[cfg(test)]
            decodes: Default::default(),
        })),
        u64::from(w),
        u64::from(h),
    ))
}

fn is_svg(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

const SOURCE_LIMIT: usize = 256;
use std::collections::{HashMap, HashSet};
struct VflSource {
    complete: bool,
    directory: Arc<Directory>,
    count: u64,
    width: u64,
    height: u64,
}
#[derive(Default)]
struct SourceCatalog {
    paths: HashMap<PathBuf, Arc<VflSource>>,
    resolved: HashMap<PathBuf, Arc<VflSource>>,
    stills: HashMap<(PathBuf, Vec<PathBuf>), (Input, u64, u64)>,
    frames: HashMap<PathBuf, (Input, u64, u64)>,
    cli_fonts: Vec<PathBuf>,
    #[cfg(test)]
    opens: usize,
    #[cfg(test)]
    scans: usize,
}
impl SourceCatalog {
    fn get(&mut self, base: &Path, relative: &Path, interrupted: bool) -> Result<Arc<VflSource>> {
        if let Some(source) = self.paths.get(relative) {
            require_vfl_completion(source.complete, interrupted)?;
            return Ok(source.clone());
        }
        let directory = Arc::new(
            Directory::open(base.join(relative))
                .map_err(|e| format!("render: segment_directory: {e}"))?,
        );
        #[cfg(test)]
        {
            self.opens += 1;
        }
        let resolved = directory.resolved()?;
        if !resolved.starts_with(base) {
            return refuse("segment_path_escape");
        }
        let source = if let Some(source) = self.resolved.get(&resolved) {
            require_vfl_completion(source.complete, interrupted)?;
            source.clone()
        } else {
            let mut r = Reader::from_directory(directory.clone())?;
            if r.fps() != 30 {
                return refuse("segment_complete_30fps_required");
            }
            require_vfl_completion(r.complete(), interrupted)?;
            #[cfg(test)]
            {
                self.scans += 1;
            }
            let source = Arc::new(VflSource {
                count: usable_vfl_frames(&mut r)?,
                width: u64::from(r.width()),
                height: u64::from(r.height()),
                complete: r.complete(),
                directory,
            });
            self.resolved.insert(resolved, source.clone());
            source
        };
        self.paths.insert(relative.to_path_buf(), source.clone());
        Ok(source)
    }
}

fn require_vfl_completion(complete: bool, interrupted: bool) -> Result<()> {
    if !complete && !interrupted {
        return crate::hint::refuse(
            "segment_complete_30fps_required",
            "Set \"interrupted\": true on the VFL segment to use an interrupted 30 fps take."
                .into(),
        );
    }
    Ok(())
}

pub fn probe_vfl(path: &Path) -> Result<serde_json::Value> {
    let mut take = Reader::open(path)?;
    Ok(serde_json::json!({
        "width": take.width(),
        "height": take.height(),
        "fps": take.fps(),
        "frames": usable_vfl_frames(&mut take)?,
        "complete": take.complete(),
        "error": take.recorded_error(),
    }))
}

fn usable_vfl_frames(take: &mut Reader) -> Result<u64> {
    let frames = take.frame_count()?;
    if frames == 0 {
        return Err("The VFL take has no usable frames".into());
    }
    Ok(frames)
}

fn report_interrupted(receipt: &mut serde_json::Value, timeline: &Timeline, inputs: &[Input]) {
    let paths: std::collections::BTreeSet<_> = timeline
        .video
        .segments
        .iter()
        .zip(inputs)
        .filter_map(|(segment, input)| {
            matches!(input, Input::Vfl(_, true)).then_some(&segment.path)
        })
        .collect();
    if !paths.is_empty() {
        receipt["interrupted_sources"] = serde_json::json!(paths);
    }
}
fn source_paths(segments: &[Segment]) -> Result<Vec<PathBuf>> {
    let mut distinct = HashSet::new();
    let mut paths = Vec::with_capacity(segments.len());
    for s in segments {
        if s.solid.is_some() {
            paths.push(PathBuf::new());
            continue;
        }
        if s.path.as_os_str().is_empty()
            || s.path.components().any(|c| {
                !matches!(
                    c,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )
            })
        {
            return refuse("segment_path_relative");
        }
        let relative: PathBuf = s
            .path
            .components()
            .filter_map(|c| {
                if let std::path::Component::Normal(n) = c {
                    Some(n)
                } else {
                    None
                }
            })
            .collect();
        if relative.as_os_str().is_empty() {
            return refuse("segment_path_relative");
        }
        distinct.insert(relative.clone());
        if distinct.len() > SOURCE_LIMIT {
            return refuse("too_many_sources");
        }
        paths.push(relative);
    }
    Ok(paths)
}
fn source_canvas_bytes(w: u64, h: u64) -> Result<u64> {
    w.checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "render: encode_memory_budget".into())
}
fn working_bytes(source: u64, scale: u64, width: u64, height: u64) -> Result<u64> {
    source
        .checked_mul(8)
        .and_then(|n| n.checked_add(scale))
        .and_then(|n| width.checked_mul(height)?.checked_mul(448)?.checked_add(n))
        .and_then(|n| n.checked_add(CHUNK_BYTES_LIMIT as u64))
        .and_then(|n| n.checked_add(64 * 1024 * 1024))
        .ok_or_else(|| "render: encode_memory_budget".into())
}
const CHUNK_BYTES_LIMIT: usize = 64 * 1024 * 1024;
fn collect_packets(
    out: &mut Vec<media_av1::Packet>,
    bytes: &mut usize,
    packets: Vec<media_av1::Packet>,
) -> Result<()> {
    for p in packets {
        *bytes = bytes
            .checked_add(p.data.len())
            .filter(|n| *n <= CHUNK_BYTES_LIMIT)
            .ok_or("render: chunk_bytes_limit")?;
        out.push(p);
    }
    Ok(())
}
fn opened_timeline(path: &Path) -> Result<(std::fs::File, PathBuf)> {
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return refuse("timeline_regular_file");
    }
    let resolved = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    let base = std::fs::canonicalize(resolved.parent().ok_or("timeline_directory")?)?;
    Ok((file, base))
}

fn read_timeline(file: std::fs::File) -> Result<Vec<u8>> {
    const LIMIT: usize = 16 * 1024 * 1024;
    let mut bytes = Vec::new();
    file.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return refuse("timeline_size_limit");
    }
    Ok(bytes)
}

/// Check whether the render CLI can suggest the same input to `av audio`.
pub fn check_audio_timeline(path: &Path) -> Result<()> {
    let (file, _) = opened_timeline(path)?;
    let timeline: media_audio::timeline::Timeline = serde_json::from_slice(&read_timeline(file)?)?;
    timeline.validate()
}

fn slot(s: &Segment, k: u64) -> Result<u64> {
    let delta = k
        .checked_sub(frame(s.at_s))
        .ok_or("render: slot_arithmetic")?;
    let last = s.to_slot.checked_sub(1).ok_or("render: slot_arithmetic")?;
    Ok(s.from_slot
        .checked_add(delta)
        .ok_or("render: slot_arithmetic")?
        .min(last))
}
fn fade_end(f: &Fade) -> u64 {
    frame(f.at_s + f.duration_s)
}
fn fade_weight(f: &Fade, k: u64) -> Result<u8> {
    let start = frame(f.at_s);
    let len = fade_end(f)
        .checked_sub(start)
        .filter(|n| *n > 0)
        .ok_or("render: crossfade_range")?;
    let delta = k
        .checked_sub(start)
        .filter(|n| *n < len)
        .ok_or("render: crossfade_range")?;
    Ok(if len == 1 {
        255
    } else {
        (delta
            .checked_mul(255)
            .ok_or("render: crossfade_arithmetic")?
            / (len - 1)) as u8
    })
}
use serde::Deserialize;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{
    ffi::OsString,
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Timeline {
    version: u32,
    duration_s: f64,
    /// Optional named chapter starts in seconds; the first must be zero.
    #[serde(default)]
    chapters: Vec<Chapter>,
    video: Video,
    /// Omitted, or with no sources: the output has no audio track.
    #[serde(default = "silent_audio")]
    audio: Audio,
    encode: Encode,
    #[serde(skip)]
    limits: Limits,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Chapter {
    t: f64,
    title: String,
}
fn chapter_ns(t: f64) -> u64 {
    (t * 1e9).round() as u64
}
fn validate_chapters(chapters: &[Chapter], duration: f64) -> Result<()> {
    for (i, c) in chapters.iter().enumerate() {
        if i == 0 && c.t != 0.0 {
            return refuse("chapters: first t must be 0");
        }
        if !c.t.is_finite() || c.t < 0.0 || c.t >= duration {
            return refuse("chapters: each t must be finite, nonnegative and less than duration_s");
        }
        if i > 0 && (c.t <= chapters[i - 1].t || chapter_ns(c.t) <= chapter_ns(chapters[i - 1].t)) {
            return refuse("chapters: t must be strictly ascending at nanosecond precision");
        }
        if c.title.trim().is_empty() {
            return refuse("chapters: title must be non-empty after trim");
        }
    }
    Ok(())
}
#[derive(Clone, Copy, Default)]
struct Limits {
    cpu: Option<usize>,
    mem: Option<u64>,
}
fn clamp_cpu(chunks: &mut usize, threads: &mut usize, cpu: usize) {
    *chunks = (*chunks).min((cpu / *threads).max(1));
    *threads = (*threads).min(cpu / *chunks);
}
fn memory_limit(value: &std::ffi::OsStr) -> Result<u64> {
    media_audio::cli::memory_limit(value)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Audio {
    sample_rate: u32,
    channels: u16,
    sources: Vec<media_audio::timeline::Source>,
    master: media_audio::timeline::Master,
}
fn silent_audio() -> Audio {
    Audio {
        sample_rate: 48000,
        channels: 2,
        sources: Vec::new(),
        master: media_audio::timeline::Master {
            integrated_lufs: -14.0,
            true_peak_dbtp: -1.0,
            accept_ceiling_limited: false,
        },
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Video {
    width: usize,
    height: usize,
    fps: u32,
    segments: Vec<Segment>,
    #[serde(default)]
    crossfades: Vec<Fade>,
    #[serde(default)]
    fade_in_s: f64,
    #[serde(default)]
    fade_out_s: f64,
}

// Inclusive endpoints: the first/last envelope pictures are exactly black.
fn programme_gain(v: &Video, k: u64, n: u64) -> Option<(u64, u64)> {
    let incoming = frame(v.fade_in_s);
    let outgoing = frame(v.fade_out_s);
    if incoming > 0 && k < incoming {
        Some((k, incoming - 1))
    } else if outgoing > 0 && k >= n - outgoing {
        Some((n - 1 - k, outgoing - 1))
    } else {
        None
    }
}

fn programme_picture(v: &Video, b: &Bgra, k: u64, n: u64) -> media_frame::Yuv420 {
    let mut yuv = b.to_yuv420();
    if let Some((gain, denominator)) = programme_gain(v, k, n) {
        // BT.709 limited-range black. Work in the composed delivery planes,
        // matching ffmpeg fade on yuv420p, with nearest-integer rounding.
        for (plane, black) in [(&mut yuv.y, 16i64), (&mut yuv.u, 128), (&mut yuv.v, 128)] {
            for value in plane {
                let delta = (i64::from(*value) - black) * gain as i64;
                let rounded = (delta.abs() + denominator as i64 / 2) / denominator as i64;
                *value = (black + rounded * delta.signum()).clamp(0, 255) as u8;
            }
        }
    }
    yuv
}
#[derive(Deserialize, Default)]
#[serde(try_from = "SegmentSpec")]
struct Segment {
    path: PathBuf,
    from_slot: u64,
    to_slot: u64,
    at_s: f64,
    solid: Option<[u8; 3]>,
    still: bool,
    fonts: Vec<PathBuf>,
    frames: bool,
    interrupted: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SegmentSpec {
    path: Option<PathBuf>,
    still: Option<PathBuf>,
    fonts: Option<Vec<PathBuf>>,
    frames: Option<PathBuf>,
    solid: Option<serde_json::Value>,
    from_slot: Option<u64>,
    to_slot: Option<u64>,
    duration_s: Option<f64>,
    interrupted: Option<bool>,
    at_s: f64,
}
impl TryFrom<SegmentSpec> for Segment {
    type Error = String;
    fn try_from(s: SegmentSpec) -> std::result::Result<Self, String> {
        if usize::from(s.path.is_some())
            + usize::from(s.still.is_some())
            + usize::from(s.frames.is_some())
            + usize::from(s.solid.is_some())
            != 1
        {
            return Err("render: segment_kind".into());
        }
        let mut out = Self {
            at_s: s.at_s,
            ..Self::default()
        };
        if let Some(fonts) = s.fonts {
            if !s.still.as_deref().is_some_and(is_svg) {
                return Err("render: fonts require an SVG still".into());
            }
            out.fonts = fonts;
        }
        if let Some(path) = s.path {
            if s.duration_s.is_some() {
                return Err("render: segment_kind_fields".into());
            }
            out.path = path;
            out.interrupted = s.interrupted.unwrap_or(false);
            out.from_slot = s.from_slot.ok_or("render: segment_from_slot")?;
            out.to_slot = s.to_slot.ok_or("render: segment_to_slot")?;
        } else {
            // A frame sequence may start part way in; it never takes to_slot
            // (duration_s sets the length, and slots past its last frame hold it).
            if s.to_slot.is_some()
                || s.interrupted.is_some()
                || (s.from_slot.is_some() && s.frames.is_none())
            {
                return Err("render: segment_kind_fields".into());
            }
            let duration = s.duration_s.ok_or("render: segment_duration_s")?;
            if !time(duration) || frame(duration) == 0 || !time(s.at_s + duration) {
                return Err("render: segment_duration_s".into());
            }
            out.to_slot = frame(s.at_s + duration)
                .checked_sub(frame(s.at_s))
                .filter(|n| *n > 0)
                .ok_or("render: segment_duration_s")?;
            if let Some(path) = s.still {
                out.path = path;
                out.still = true;
            }
            if let Some(path) = s.frames {
                out.path = path;
                out.frames = true;
                out.from_slot = s.from_slot.unwrap_or(0);
                out.to_slot = out
                    .to_slot
                    .checked_add(out.from_slot)
                    .ok_or("render: segment_from_slot")?;
            }
            if let Some(colour) = s.solid {
                out.solid = Some(if colour == "black" {
                    [0, 0, 0]
                } else {
                    serde_json::from_value::<[u8; 3]>(colour.clone()).map_err(|_| format!(
                        "render: solid_colour: got {colour}; expected \"black\" or [r,g,b] (three integers 0..255)"
                    ))?
                });
            }
        }
        Ok(out)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fade {
    at_s: f64,
    duration_s: f64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Encode {
    #[serde(default)]
    hold_identical: bool,
    speed: u8,
    qp: u8,
    tile_cols: usize,
    tile_rows: usize,
    threads: usize,
    #[serde(default = "parallelism")]
    chunks: usize,
    keyint_s: f64,
}
fn parallelism() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 8).max(1))
}
fn frame(s: f64) -> u64 {
    (s * 30.0).round() as u64
}
fn time(s: f64) -> bool {
    s.is_finite() && (0.0..=10800.0).contains(&s)
}
fn refuse<T>(name: &str) -> Result<T> {
    Err(format!("render: {name}").into())
}
impl Timeline {
    fn validate(&mut self, base: &Path) -> Result<(Vec<u64>, Directories)> {
        self.validate_sources(base, &mut SourceCatalog::default())
    }
    fn validate_sources(
        &mut self,
        base: &Path,
        catalog: &mut SourceCatalog,
    ) -> Result<(Vec<u64>, Directories)> {
        self.video
            .crossfades
            .sort_by(|a, b| a.at_s.total_cmp(&b.at_s));
        let v = &self.video;
        if self.version != 1 {
            return refuse("version");
        }
        if !time(self.duration_s) || frame(self.duration_s) == 0 {
            return refuse("duration_s");
        }
        validate_chapters(&self.chapters, self.duration_s)?;
        for duration in [v.fade_in_s, v.fade_out_s] {
            if !time(duration)
                || duration > self.duration_s
                || (duration > 0.0 && frame(duration) < 2)
            {
                return refuse("programme_fade_range");
            }
        }
        if v.fade_in_s + v.fade_out_s > self.duration_s
            || frame(v.fade_in_s) + frame(v.fade_out_s) > frame(self.duration_s)
        {
            return refuse("programme_fade_overlap");
        }
        if v.fps != 30 {
            return refuse("fps: only 30 supported");
        }
        if !(16..=7680).contains(&v.width) || !(16..=4320).contains(&v.height) {
            return refuse("dimensions");
        }
        if v.segments.is_empty() || v.segments.len() > 10000 || v.crossfades.len() > 10000 {
            return refuse("segments_limit");
        }
        // Pure lexical preflight: reject excess source names before any VFL open.
        let paths = source_paths(&v.segments)?;
        if !catalog.cli_fonts.is_empty() && !v.segments.iter().any(|s| s.still && is_svg(&s.path)) {
            return refuse("--font requires an SVG still");
        }
        if self.audio.sample_rate != 48000 {
            return refuse("audio_sample_rate");
        }
        if self.audio.channels != 2 {
            return refuse("audio_channels");
        }
        let e = &mut self.encode;
        if e.threads == 0
            || e.threads > 64
            || e.tile_cols > 64
            || e.tile_rows > 64
            || !e.tile_cols.is_power_of_two()
            || !e.tile_rows.is_power_of_two()
        {
            return refuse("encode_tiles_threads");
        }
        if e.speed > 10
            || e.chunks == 0
            || e.chunks > 64
            || !time(e.keyint_s)
            || frame(e.keyint_s) == 0
        {
            return refuse("encode_settings");
        }
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        if let Some(cpu) = self.limits.cpu {
            if cpu == 0 || cpu > cores {
                return refuse("cpu_limit");
            }
            clamp_cpu(&mut e.chunks, &mut e.threads, cpu.saturating_sub(1).max(1));
        }
        if self.limits.mem.is_none()
            && e.chunks
                .checked_mul(e.threads)
                .is_none_or(|n| n > cores.saturating_mul(2))
        {
            return refuse("encode_thread_budget");
        }
        let mut directories = Vec::new();
        let mut source_bytes = 0u64;
        let mut scale_bytes = 0u64;
        let mut starts = vec![0];
        let mut previous = None;
        for (s, relative) in v.segments.iter().zip(paths) {
            if !time(s.at_s) || s.from_slot >= s.to_slot || frame(s.at_s) >= frame(self.duration_s)
            {
                return refuse("segment_range");
            }
            let (input, w, h) = if let Some(rgb) = s.solid {
                (Input::Solid(rgb), v.width as u64, v.height as u64)
            } else if s.frames {
                let source = if let Some(source) = catalog.frames.get(&relative) {
                    source.clone()
                } else {
                    let source = open_frames(base, &relative)?;
                    catalog.frames.insert(relative.clone(), source.clone());
                    source
                };
                if let Input::Frames(seq) = &source.0
                    && s.from_slot >= seq.names.len() as u64
                {
                    return refuse(&format!(
                        "segment_trim_outside_frames: from_slot {} is past the last frame; {} has {} frames, so from_slot must be below {}",
                        s.from_slot,
                        relative.display(),
                        seq.names.len(),
                        seq.names.len()
                    ));
                }
                source
            } else if s.still {
                let key = (relative, s.fonts.clone());
                if let Some(source) = catalog.stills.get(&key) {
                    source.clone()
                } else {
                    if catalog.stills.len() >= SOURCE_LIMIT {
                        return refuse("too_many_sources");
                    }
                    let source = open_still(
                        base,
                        &key.0,
                        (v.width, v.height),
                        &s.fonts,
                        &catalog.cli_fonts,
                    )?;
                    catalog.stills.insert(key, source.clone());
                    source
                }
            } else {
                let source = catalog.get(base, &relative, s.interrupted)?;
                if s.from_slot >= source.count || s.to_slot > source.count {
                    return refuse("segment_trim_outside_vfl");
                }
                (
                    Input::Vfl(source.directory.clone(), !source.complete),
                    source.width,
                    source.height,
                )
            };
            source_bytes = source_bytes.max(source_canvas_bytes(w, h)?);
            let ratio = (v.width as f64 / w as f64).min(v.height as f64 / h as f64);
            let sw = ((w as f64 * ratio).round() as u64).clamp(1, v.width as u64);
            scale_bytes = scale_bytes.max(
                sw.checked_mul(h)
                    .and_then(|n| n.checked_mul(16))
                    .ok_or("render: encode_memory_budget")?,
            );
            directories.push(input);
            let start = frame(s.at_s);
            start
                .checked_add(
                    s.to_slot
                        .checked_sub(s.from_slot)
                        .ok_or("render: coverage_arithmetic")?,
                )
                .ok_or("render: coverage_arithmetic")?;
            if previous.is_none() && start != 0 {
                return refuse("gap_before_first_segment");
            }
            if previous.is_some_and(|p| start <= p) {
                return refuse("segment_order");
            }
            previous = Some(start);
            starts.push(start);
        }
        for (i, f) in v.crossfades.iter().enumerate() {
            if !time(f.at_s)
                || !time(f.duration_s)
                || !time(f.at_s + f.duration_s)
                || fade_end(f) <= frame(f.at_s)
                || frame(f.at_s + f.duration_s) > frame(self.duration_s)
            {
                return refuse("crossfade_range");
            }
            let Ok(j) = v
                .segments
                .binary_search_by_key(&frame(f.at_s), |s| frame(s.at_s))
            else {
                return refuse("crossfade_segment_start");
            };
            // The outgoing trim may end earlier: compose holds its last frame.
            if j == 0 {
                return refuse("crossfade_requires_overlap");
            }
            if v.segments
                .get(j + 1)
                .is_some_and(|s| frame(s.at_s) < frame(f.at_s + f.duration_s))
            {
                return refuse("crossfade_third_segment");
            }
            if i > 0
                && frame(v.crossfades[i - 1].at_s + v.crossfades[i - 1].duration_s) > frame(f.at_s)
            {
                return refuse("crossfade_order");
            }
        }
        let n = frame(self.duration_s);
        if !catalog.stills.is_empty() || !catalog.frames.is_empty() {
            // PNG ancillary chunks and inflate scratch have a separate bounded
            // allowance, even for a tiny image with large metadata chunks.
            scale_bytes = scale_bytes
                .checked_add(STILL_DECODE_BYTES_LIMIT as u64)
                .ok_or("render: encode_memory_budget")?;
        }
        // Conservative admission estimate, including packet/position metadata,
        // two VFL canvases with payload/scratch, scaler and encoder frame storage.
        let working = working_bytes(source_bytes, scale_bytes, v.width as u64, v.height as u64)?;
        // Retained, scaled stills are shared across segments and encoder chunks.
        let cached = source_canvas_bytes(v.width as u64, v.height as u64)?
            .checked_mul(catalog.stills.len() as u64)
            .ok_or("render: encode_memory_budget")?;
        let audio_peak =
            media_audio::timeline::peak_memory_bytes(self.duration_s, &self.audio.sources, base)?;
        let reserved = cached
            .checked_add(audio_peak)
            .ok_or("render: encode_memory_budget")?;
        let budget = self
            .limits
            .mem
            .unwrap_or(8 * 1024 * 1024 * 1024)
            .checked_sub(reserved)
            .ok_or("render: encode_memory_budget")?;
        if self.limits.mem.is_some() {
            if budget < working {
                return refuse("encode_memory_budget");
            }
            e.chunks = e.chunks.min((budget / working).min(64) as usize);
        }
        if working
            .checked_mul(e.chunks as u64)
            .is_none_or(|n| n > budget)
        {
            return refuse("encode_memory_budget");
        }
        if e.chunks * e.threads > cores.saturating_mul(2) {
            return refuse("encode_thread_budget");
        }
        let step = frame(e.keyint_s);
        starts.extend((0..n).step_by(step as usize));
        starts.push(n);
        starts.sort_unstable();
        starts.dedup();
        Ok((starts, directories))
    }
}
#[derive(Default)]
struct ScaleStats {
    /// How many threads may share the rows of one frame; 0 counts as 1.
    threads: usize,
    frames: usize,
    wall_s: f64,
}
struct Source {
    reader: Option<media_vfl::reader::Reader>,
    /// A frame sequence and the index of the frame now in `current`.
    frames: Option<(Arc<FrameSeq>, Option<usize>)>,
    next: u64,
    current: Option<Arc<Bgra>>,
}
fn scale_frame(b: Bgra, width: usize, height: usize, stats: &mut ScaleStats) -> Result<Bgra> {
    let (w, h) = (b.width(), b.height());
    if w == width && h == height {
        return Ok(b);
    }
    let (sw, sh) = fit_frame(w, h, width, height);
    let start = Instant::now();
    let scaled = b.resample_on(sw, sh, stats.threads)?;
    stats.frames += 1;
    stats.wall_s += start.elapsed().as_secs_f64();
    pad_frame(scaled, width, height)
}
fn fit_frame(w: usize, h: usize, width: usize, height: usize) -> (usize, usize) {
    let ratio = (width as f64 / w as f64).min(height as f64 / h as f64);
    let sw = ((w as f64 * ratio).round() as usize).clamp(1, width);
    let sh = ((h as f64 * ratio).round() as usize).clamp(1, height);
    (sw, sh)
}
fn pad_frame(b: Bgra, width: usize, height: usize) -> Result<Bgra> {
    let (w, h) = (b.width(), b.height());
    if w == width && h == height {
        return Ok(b);
    }
    Ok(b.pad(
        width,
        height,
        (width - w) / 2,
        (height - h) / 2,
        [0, 0, 0, 255],
    )?)
}
impl Source {
    fn new(input: Input, width: usize, height: usize, stats: &mut ScaleStats) -> Result<Self> {
        let (reader, current) = match input {
            Input::Vfl(directory, _) => (Some(Reader::from_directory(directory)?), None),
            Input::Frames(seq) => {
                return Ok(Self {
                    reader: None,
                    frames: Some((seq, None)),
                    next: u64::MAX,
                    current: None,
                });
            }
            Input::Solid(rgb) => (
                None,
                Some(Arc::new(Bgra::solid(
                    width,
                    height,
                    [rgb[2], rgb[1], rgb[0], 255],
                )?)),
            ),
            Input::Still(still) => {
                // Hold the lock through decode and scale: concurrent chunks
                // must not duplicate work or temporary decoded images.
                let mut cache = still
                    .scaled
                    .lock()
                    .map_err(|_| "render: still_cache_poisoned")?;
                if let Some(image) = cache.get(&(width, height)) {
                    return Ok(Self {
                        reader: None,
                        frames: None,
                        next: u64::MAX,
                        current: Some(image.clone()),
                    });
                }
                let file = &still.file;
                // Each chunk has an independent open file description: cloned FDs share offsets.
                let independent =
                    std::fs::File::open(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
                let mut decoded = || scale_frame(decode_png(&independent)?, width, height, stats);
                #[cfg(feature = "image-svg")]
                let image = if still.svg {
                    let svg = read_svg(independent, &still.svg_fonts, still.font_base.as_deref())?;
                    decode_svg(svg, width, height)?
                } else {
                    decoded()?
                };
                #[cfg(not(feature = "image-svg"))]
                let image = decoded()?;
                let image = Arc::new(image);
                #[cfg(test)]
                still
                    .decodes
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                cache.insert((width, height), image.clone());
                (None, Some(image))
            }
        };
        Ok(Self {
            reader,
            frames: None,
            next: u64::MAX,
            current,
        })
    }
    fn get(
        &mut self,
        slot: u64,
        width: usize,
        height: usize,
        stats: &mut ScaleStats,
    ) -> Result<(Arc<Bgra>, bool)> {
        if let Some((seq, shown)) = self.frames.as_mut() {
            // Past the last frame the sequence holds it.
            let k = usize::try_from(slot)
                .unwrap_or(usize::MAX)
                .min(seq.names.len() - 1);
            if *shown == Some(k) {
                return Ok((self.current.as_ref().ok_or("missing_frame")?.clone(), true));
            }
            let file = open_confined_image(&seq.base, &seq.dir.join(&seq.names[k]))?;
            let b = decode_png(&file)?;
            if b.width() != seq.width as usize || b.height() != seq.height as usize {
                return refuse(&format!(
                    "frames_dimensions_mismatch: {} is {}x{}, the first frame is {}x{}; export every frame of the sequence at one size",
                    Path::new(&seq.names[k]).display(),
                    b.width(),
                    b.height(),
                    seq.width,
                    seq.height
                ));
            }
            self.current = Some(Arc::new(scale_frame(b, width, height, stats)?));
            *shown = Some(k);
            return Ok((self.current.as_ref().ok_or("missing_frame")?.clone(), false));
        }
        if self.reader.is_none() {
            let repeat = self.next != u64::MAX;
            if !repeat {
                let image = self.current.as_ref().ok_or("missing_frame")?;
                if image.width() != width || image.height() != height {
                    let b = Arc::unwrap_or_clone(self.current.take().ok_or("missing_frame")?);
                    self.current = Some(Arc::new(scale_frame(b, width, height, stats)?));
                }
                self.next = 0;
            }
            return Ok((
                self.current.as_ref().ok_or("missing_frame")?.clone(),
                repeat,
            ));
        }
        let reader = self.reader.as_mut().ok_or("missing_reader")?;
        let after = slot.checked_add(1).ok_or("render: slot_arithmetic")?;
        if self.next == after {
            return Ok((self.current.as_ref().ok_or("missing_frame")?.clone(), true));
        }
        let w = reader.width() as usize;
        let h = reader.height() as usize;
        let f = if self.next == slot {
            reader.read()?.ok_or("segment_trim_outside_vfl")?
        } else {
            reader.seek(slot)?
        };
        let repeat = f.repeat && self.current.is_some();
        if !repeat {
            let b = Bgra::new(w, h, f.pixels.to_vec())?;
            self.current = Some(Arc::new(scale_frame(b, width, height, stats)?));
        }
        self.next = after;
        Ok((
            self.current.as_ref().ok_or("missing_frame")?.clone(),
            repeat,
        ))
    }
}
struct Chunk {
    packets: Vec<SpoolPacket>,
    config: Vec<u8>,
    encoded: usize,
    scaling: ScaleStats,
}

struct SpoolPacket {
    pts: u64,
    key_frame: bool,
    data: Vec<u8>,
}
fn compose(
    v: &Video,
    directories: &[Input],
    sources: &mut [Option<Source>],
    fade_index: &mut usize,
    k: u64,
    lookbehind: bool,
    stats: &mut ScaleStats,
) -> Result<(Arc<Bgra>, bool)> {
    let j = v.segments.partition_point(|s| frame(s.at_s) <= k) - 1;
    // Execution walks forward. Retain only the current and outgoing segment;
    // opening every reader up front would allocate one canvas per segment.
    if j >= 2 {
        sources[j - 2] = None;
    }
    let s = &v.segments[j];
    if sources[j].is_none() {
        sources[j] = Some(Source::new(
            directories[j].clone(),
            v.width,
            v.height,
            stats,
        )?);
    }
    let current_slot = slot(s, k)?;
    // Source::new may populate the shared still cache on any worker. Count
    // that once, but discard per-reader scaling for the preceding slot.
    let mut scratch = ScaleStats {
        threads: stats.threads,
        ..Default::default()
    };
    let (mut b, mut repeat) = sources[j].as_mut().ok_or("missing_segment_reader")?.get(
        current_slot,
        v.width,
        v.height,
        if lookbehind { &mut scratch } else { stats },
    )?;
    while v
        .crossfades
        .get(*fade_index)
        .is_some_and(|f| k >= fade_end(f))
    {
        *fade_index += 1;
    }
    if let Some(f) = v.crossfades.get(*fade_index).filter(|f| k >= frame(f.at_s)) {
        let old = &v.segments[j - 1];
        if sources[j - 1].is_none() {
            sources[j - 1] = Some(Source::new(
                directories[j - 1].clone(),
                v.width,
                v.height,
                stats,
            )?);
        }
        let old_slot = slot(old, k)?;
        let (a, _) = sources[j - 1]
            .as_mut()
            .ok_or("missing_segment_reader")?
            .get(
                old_slot,
                v.width,
                v.height,
                if lookbehind { &mut scratch } else { stats },
            )?;
        let weight = fade_weight(f, k)?;
        b = Arc::new(a.crossfade(&b, weight)?);
        repeat = false;
    }
    Ok((b, repeat && k != frame(s.at_s)))
}
/// Lossless oracle export: exactly the executor's scaling, padding and fades.
/// Used by the benchmark example, never by render's output path.
pub fn reference(path: &Path, out: impl std::io::Write) -> Result<()> {
    use std::io::Write;
    let (file, base) = opened_timeline(path)?;
    let mut t: Timeline = serde_json::from_reader(file.take(16 * 1024 * 1024 + 1))?;
    let (_, directories) = t.validate(&base)?;
    let v = &t.video;
    let mut scaling = ScaleStats::default();
    let mut fade_index = 0;
    let mut sources: Vec<_> = (0..v.segments.len()).map(|_| None).collect();
    let mut out = BufWriter::new(out);
    writeln!(
        out,
        "YUV4MPEG2 W{} H{} F30:1 Ip A1:1 C420jpeg",
        v.width, v.height
    )?;
    let mut yuv = None;
    for k in 0..frame(t.duration_s) {
        let (b, repeat) = compose(
            v,
            &directories,
            &mut sources,
            &mut fade_index,
            k,
            false,
            &mut scaling,
        )?;
        if !repeat || programme_gain(v, k, frame(t.duration_s)).is_some() {
            yuv = Some(programme_picture(v, &b, k, frame(t.duration_s)));
        }
        let yuv = yuv.as_ref().ok_or("missing_reference_frame")?;
        out.write_all(b"FRAME\n")?;
        out.write_all(&yuv.y)?;
        out.write_all(&yuv.u)?;
        out.write_all(&yuv.v)?;
    }
    out.flush()?;
    Ok(())
}
// Compare the delivery planes after scaling, crossfades and programme fades.
// A one-slot lookbehind lets independent workers share a hold across a cut
// or keyframe boundary. The first change in the new chunk becomes its key.
fn visit_pictures(
    t: &Timeline,
    directories: &[Input],
    start: u64,
    end: u64,
    progress: &media_audio::progress::Progress,
    mut submit: impl FnMut(u64, &media_frame::Yuv420, bool) -> Result<()>,
) -> Result<ScaleStats> {
    let v = &t.video;
    let hold = t.encode.hold_identical;
    let first = start.saturating_sub(u64::from(hold));
    let total = frame(t.duration_s);
    // A chunk scales a picture before it encodes it, so the encoder's threads are free.
    let mut scaling = ScaleStats {
        threads: t.encode.threads,
        ..Default::default()
    };
    let mut fade_index = v.crossfades.partition_point(|f| fade_end(f) <= first);
    let mut sources: Vec<_> = (0..v.segments.len()).map(|_| None).collect();
    let mut picture = None;
    // The canvas behind `picture`. Weak: it pins the address, not the pixels.
    let mut canvas = std::sync::Weak::new();
    for k in first..end {
        let (b, repeat) = compose(
            v,
            directories,
            &mut sources,
            &mut fade_index,
            k,
            k < start,
            &mut scaling,
        )?;
        if k >= start {
            progress.frames(1, 0);
        }
        let faded = programme_gain(v, k, total).is_some();
        // The same canvas with no fade is the same picture: skip the colour
        // conversion and comparison, the main cost of a still recording.
        if hold && !faded && std::ptr::eq(canvas.as_ptr(), Arc::as_ptr(&b)) {
            continue;
        }
        canvas = if faded {
            std::sync::Weak::new()
        } else {
            Arc::downgrade(&b)
        };
        let reuse = repeat && picture.is_some() && !faded;
        if hold || !reuse {
            let next = programme_picture(v, &b, k, total);
            if hold && picture.as_ref() == Some(&next) {
                continue;
            }
            picture = Some(next);
        }
        if k >= start {
            submit(
                k,
                picture.as_ref().ok_or("missing_picture")?,
                !hold && reuse,
            )?;
        }
    }
    Ok(scaling)
}

fn chunk(
    t: &Timeline,
    directories: &[Input],
    start: u64,
    end: u64,
    progress: &media_audio::progress::Progress,
) -> Result<Chunk> {
    let v = &t.video;
    let e = &t.encode;
    let mut enc = Encoder::new_repeats(Settings {
        width: v.width,
        height: v.height,
        fps_num: 30,
        fps_den: 1,
        speed: e.speed,
        target: Target::Quality(e.qp),
        key_interval: end - start + 1,
        tile_cols: e.tile_cols,
        tile_rows: e.tile_rows,
        threads: e.threads,
    })?;
    let mut encoded = Vec::new();
    let mut encoded_bytes = 0usize;
    let mut positions = Vec::new();
    let scaling = visit_pictures(
        t,
        directories,
        start,
        end,
        progress,
        |k, picture, repeat| {
            // The displayed keyframe is not showable. Submit its first successor too.
            let code = !repeat || k < start + 2;
            if code {
                let p = enc.prepare(picture)?;
                let packets = enc.submit(&p)?;
                progress.frames(0, packets.len() as u64);
                collect_packets(&mut encoded, &mut encoded_bytes, packets)?;
            }
            positions.push((k, code));
            Ok(())
        },
    )?;
    if positions.is_empty() {
        return Ok(Chunk {
            packets: Vec::new(),
            config: Vec::new(),
            encoded: 0,
            scaling,
        });
    }
    let packets = enc.finish()?;
    progress.frames(0, packets.len() as u64);
    collect_packets(&mut encoded, &mut encoded_bytes, packets)?;
    let count = positions.iter().filter(|(_, code)| *code).count();
    if count != encoded.len() {
        return refuse("encoder_packet_count");
    }
    let config = media_webm::av1_config(&encoded.first().ok_or("empty_chunk")?.data)?;
    let mut tracker = ReferenceTracker::default();
    let mut input = encoded.into_iter();
    let mut input_index = 0;
    let mut packets = Vec::new();
    for (i, (k, code)) in positions.into_iter().enumerate() {
        let packet = if code {
            let mut p = input.next().ok_or("encoder_packet_count")?;
            if p.pts != input_index || p.duration != 1 {
                return refuse("reordered_encoder_packets");
            }
            input_index += 1;
            let key = tracker.observe(&p.data)?;
            if key != p.key_frame || (i == 0) != key {
                return refuse("unexpected_keyframe");
            }
            p.pts = k;
            p
        } else {
            media_av1::Packet {
                data: tracker.repeat()?,
                pts: k,
                duration: 1,
                key_frame: false,
            }
        };
        packets.push(SpoolPacket {
            pts: packet.pts,
            key_frame: packet.key_frame,
            data: packet.data,
        });
    }
    Ok(Chunk {
        packets,
        config,
        encoded: count,
        scaling,
    })
}
struct VideoResult {
    config: Vec<u8>,
    packets: u64,
    composition_shift: u64,
    ticks_per_slot: u32,
    durations: Vec<u32>,
    encoded: usize,
    scaling: ScaleStats,
    /// Chunks that emitted pictures. A hold can span entire planned chunks.
    chunks: usize,
    wall_s: f64,
}

impl VideoResult {
    fn duration(&self, pts: u64) -> u32 {
        self.durations.get(pts as usize).copied().unwrap_or(1)
    }

    // Both encoders emit held pictures in presentation order. Walk back
    // from the exact end so every duration reaches the next change.
    fn time_holds(&mut self, order: &[u64], t: &Timeline, format: Format) -> Result<()> {
        let slots = frame(t.duration_s);
        let samples = (t.duration_s * 48_000.0).round() as u32;
        // A partial final slot needs the movie clock even if nothing merged.
        let mut end = slots as u32;
        if matches!(format, Format::Mp4(_)) && samples != end * 1600 {
            self.ticks_per_slot = 1600;
            end = samples;
        }
        self.durations.resize(slots as usize, 0);
        for &pts in order.iter().rev() {
            if pts >= slots {
                return refuse("invalid_picture_timestamp");
            }
            let start = pts as u32 * self.ticks_per_slot;
            if start >= end {
                return refuse("invalid_picture_timestamp");
            }
            self.durations[pts as usize] = end - start;
            end = start;
        }
        Ok(())
    }
}

// Return both outcomes only after both stages have ended, including failures.
fn join_stages<A: Send, V>(
    serial: bool,
    audio: impl FnOnce() -> std::result::Result<A, String> + Send,
    video: impl FnOnce() -> Result<V>,
) -> (std::result::Result<A, String>, Result<V>) {
    if serial {
        let a = audio();
        (a, video())
    } else {
        std::thread::scope(|scope| {
            let audio = scope.spawn(audio);
            let video = video();
            let audio = audio
                .join()
                .map_err(|_| "audio_worker_panicked".to_string())
                .and_then(|r| r);
            (audio, video)
        })
    }
}

fn encode_video(
    t: &Timeline,
    directories: &[Input],
    starts: &[u64],
    progress: &media_audio::progress::Progress,
    spool: &mut std::fs::File,
    format: Format,
    stop: &AtomicBool,
) -> Result<VideoResult> {
    let wall = Instant::now();
    let chunk_count = starts.len() - 1;
    progress.event(
        "video",
        "start",
        serde_json::json!({"frames_total":frame(t.duration_s),"chunks_total":chunk_count}),
    );
    let mut result = VideoResult {
        config: Vec::new(),
        packets: 0,
        composition_shift: 0,
        ticks_per_slot: 1,
        durations: Vec::new(),
        encoded: 0,
        scaling: ScaleStats::default(),
        chunks: 0,
        wall_s: 0.0,
    };
    let mut order = Vec::new();
    let mut spool = BufWriter::new(spool);
    for ranges in starts
        .windows(2)
        .collect::<Vec<_>>()
        .chunks(t.encode.chunks)
    {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let batch = std::thread::scope(|scope| {
            let handles: Vec<_> = ranges
                .iter()
                .map(|r| {
                    let index = starts.binary_search(&r[0]).unwrap();
                    scope.spawn(move || {
                        progress.event(
                            "video",
                            "start",
                            serde_json::json!({"chunk":index,"chunks_total":chunk_count}),
                        );
                        let result = match format {
                            Format::Webm => chunk(t, directories, r[0], r[1], progress),
                            Format::Mp4(options) => {
                                mp4::chunk(t, directories, r[0], r[1], progress, options)
                            }
                        }
                        .map_err(|e| e.to_string());
                        progress.event(
                            "video",
                            "end",
                            serde_json::json!({"chunk":index,"chunks_total":chunk_count}),
                        );
                        result
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().map_err(|_| "chunk_worker_panicked".to_string())?)
                .collect::<std::result::Result<Vec<_>, String>>()
        })?;
        for chunk in batch {
            result.scaling.frames += chunk.scaling.frames;
            result.scaling.wall_s += chunk.scaling.wall_s;
            if chunk.packets.is_empty() {
                continue;
            }
            result.chunks += 1;
            if result.config.is_empty() {
                result.config = chunk.config;
            } else if result.config != chunk.config {
                return refuse("sequence_header_mismatch");
            }
            result.encoded += chunk.encoded;
            for p in chunk.packets {
                if t.encode.hold_identical {
                    order.push(p.pts);
                } else if matches!(format, Format::Mp4(_)) {
                    result.composition_shift = result
                        .composition_shift
                        .max(result.packets.saturating_sub(p.pts));
                }
                spool.write_all(&p.pts.to_le_bytes())?;
                spool.write_all(&(p.data.len() as u64).to_le_bytes())?;
                spool.write_all(&[u8::from(p.key_frame)])?;
                spool.write_all(&p.data)?;
                result.packets += 1;
            }
        }
    }
    spool.flush()?;
    if t.encode.hold_identical {
        result.time_holds(&order, t, format)?;
    }
    result.wall_s = wall.elapsed().as_secs_f64();
    progress.event("video", "end", serde_json::json!({}));
    Ok(result)
}

fn read_packet(spool: &mut impl Read) -> Result<SpoolPacket> {
    let mut header = [0u8; 17];
    spool.read_exact(&mut header)?;
    let pts = u64::from_le_bytes(header[..8].try_into().unwrap());
    let len = u64::from_le_bytes(header[8..16].try_into().unwrap());
    if len > CHUNK_BYTES_LIMIT as u64 {
        return refuse("spool_packet_limit");
    }
    let mut data = vec![0; len as usize];
    spool.read_exact(&mut data)?;
    Ok(SpoolPacket {
        pts,
        key_frame: header[16] != 0,
        data,
    })
}

fn mux_webm(
    file: std::fs::File,
    spool: &mut impl Read,
    t: &Timeline,
    mut video: VideoResult,
    head: Option<&media_opus::OpusHead>,
    audio_packets: &[media_opus::Packet],
    audio_samples: usize,
) -> Result<usize> {
    let mut writer = media_webm::Writer::new(
        BufWriter::new(file),
        media_webm::Video {
            width: t.video.width as u32,
            height: t.video.height as u32,
            codec_private: std::mem::take(&mut video.config),
        },
        head.map(|head| media_webm::Opus {
            channels: head.channels,
            pre_skip: head.pre_skip,
            input_sample_rate: head.input_sample_rate,
        }),
    )?;
    writer.set_chapters(
        &t.chapters
            .iter()
            .map(|c| media_webm::Chapter {
                start_ns: chapter_ns(c.t),
                title: c.title.clone(),
            })
            .collect::<Vec<_>>(),
    )?;
    let mut keyframes = 0;
    let mut packets = audio_packets.iter().enumerate().peekable();
    let samples = (t.duration_s * 48_000.0).round() as u64;
    for i in 0..video.packets {
        let packet = read_packet(spool)?;
        let ms = packet.pts * 1000 / 30;
        while packets.peek().is_some_and(|(i, _)| *i as u64 * 20 <= ms) {
            let (i, a) = packets.next().unwrap();
            writer.opus_packet(i as u64 * 20, &a.data, a.discard_padding)?;
        }
        keyframes += usize::from(packet.key_frame);
        let end_ms = if t.encode.hold_identical && i + 1 == video.packets {
            (samples + 24) / 48
        } else {
            (packet.pts + u64::from(video.duration(packet.pts))) * 1000 / 30
        };
        writer.packet(1, ms, end_ms - ms, packet.key_frame, &packet.data)?;
    }
    for (i, a) in packets {
        writer.opus_packet(i as u64 * 20, &a.data, a.discard_padding)?;
    }
    if head.is_some() {
        writer.set_duration_samples(audio_samples as u64);
    } else if t.encode.hold_identical {
        writer.set_duration_samples(samples);
    }
    writer.finish()?.flush()?;
    Ok(keyframes)
}

fn thread_cpu() -> f64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid writable timespec, read only after successful clock call.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) } != 0 {
        return 0.0;
    }
    time.tv_sec as f64 + time.tv_nsec as f64 * 1e-9
}
fn cpu() -> f64 {
    let ticks = std::fs::read("/proc/self/auxv")
        .ok()
        .and_then(|b| {
            b.chunks_exact(16).find_map(|x| {
                (u64::from_ne_bytes(x[..8].try_into().ok()?) == 17)
                    .then(|| u64::from_ne_bytes(x[8..].try_into().unwrap()))
            })
        })
        .unwrap_or(100) as f64;
    std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            let fields: Vec<_> = s.rsplit_once(')')?.1.split_whitespace().collect();
            Some(
                (fields.get(11)?.parse::<f64>().ok()? + fields.get(12)?.parse::<f64>().ok()?)
                    / ticks,
            )
        })
        .unwrap_or(0.0)
}
fn peak_rss_kib() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmHWM:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
}
pub fn run(args: impl Iterator<Item = OsString>) -> Result<u8> {
    run_with_mp4(args, Mp4Options::default())
}

pub fn run_with_mp4(args: impl Iterator<Item = OsString>, options: Mp4Options) -> Result<u8> {
    let (args, progress) = media_audio::progress::arguments(args);
    let result = run_inner(args, &progress, options);
    progress.done(&result);
    result
}
fn run_inner(
    args: Vec<OsString>,
    progress: &media_audio::progress::Progress,
    options: Mp4Options,
) -> Result<u8> {
    let overall = Instant::now();
    let total_cpu = cpu();
    progress.event("input", "start", serde_json::json!({}));
    let path = Path::new(args.first().ok_or("render: missing timeline")?);
    let mut out = None;
    let mut cli_fonts = Vec::new();
    let mut limits = Limits::default();
    let mut i = 1;
    while i < args.len() {
        let option = args[i].to_str();
        let value = args.get(i + 1);
        if option == Some("--font") {
            let value = value
                .filter(|value| !value.to_string_lossy().starts_with("--"))
                .ok_or("missing value for --font. Prefix paths starting with -- with ./")?;
            cli_fonts.push(value.into());
            i += 2;
            continue;
        }
        let value = value.ok_or("missing_option_value")?;
        match option {
            Some("--out") if out.is_none() => out = Some(Path::new(value)),
            Some("--cpu") if limits.cpu.is_none() => {
                limits.cpu = Some(media_audio::cli::cpu_limit(value)?)
            }
            Some("--mem") if limits.mem.is_none() => limits.mem = Some(memory_limit(value)?),
            _ => return Err("unknown_or_duplicate_option".into()),
        }
        i += 2;
    }
    #[cfg(feature = "image-svg")]
    if cli_fonts.len() > crate::svg::MAX_FONT_FILES {
        return Err(format!(
            "SVG accepts at most {} font files",
            crate::svg::MAX_FONT_FILES
        )
        .into());
    }
    let out = out.ok_or("render: missing --out")?;
    let mp4 = match out.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("mp4") => true,
        Some(ext) if ext.eq_ignore_ascii_case("webm") => false,
        _ => {
            let _ = media_audio::cli::diagnostic(format_args!(
                "usage: av render TIMELINE.json --out FILE.webm|FILE.mp4\nFor audio output use av audio TIMELINE.json --out FILE.m4a"
            ));
            return Ok(64);
        }
    };
    let (file, base) = opened_timeline(path)?;
    let mut t: Timeline = serde_json::from_slice(&read_timeline(file)?)?;
    t.limits = limits;
    let requested = serde_json::json!({"chunks":t.encode.chunks,"threads":t.encode.threads,"tile_cols":t.encode.tile_cols,"tile_rows":t.encode.tile_rows});
    let mut catalog = SourceCatalog {
        cli_fonts,
        ..Default::default()
    };
    let (mut starts, directories) = t.validate_sources(&base, &mut catalog)?;
    let format = if mp4 {
        let options = options.for_timeline(&t);
        if !options.keyint_fits(t.video.fps) {
            let _ = media_audio::cli::diagnostic(format_args!(
                "--keyint-s must span at least one frame at {} fps",
                t.video.fps
            ));
            return Ok(64);
        }
        starts = mp4_starts(&t, options)?;
        Format::Mp4(options)
    } else {
        Format::Webm
    };
    if t.audio.sources.is_empty() {
        // No sources: a silent programme has no loudness to master, so the
        // output carries video only instead of refusing.
        return silent(
            &t,
            &directories,
            &starts,
            progress,
            out,
            format,
            requested,
            overall,
        );
    }
    let audio_peak_estimate_bytes =
        media_audio::timeline::peak_memory_bytes(t.duration_s, &t.audio.sources, &base)?;
    let audio = media_audio::timeline::Timeline {
        version: t.version,
        duration_s: t.duration_s,
        sample_rate: t.audio.sample_rate,
        channels: t.audio.channels,
        sources: std::mem::take(&mut t.audio.sources),
        master: t.audio.master,
    };
    // A bad source must not cost a video encode first.
    audio.check(&base)?;
    // Preserve the validated video executor while borrowing the audio specification.
    let input_wall = overall.elapsed().as_secs_f64();
    let input_cpu = cpu() - total_cpu;
    progress.event("input", "end", serde_json::json!({}));
    progress.event("audio", "start", serde_json::json!({"audio_pass":0}));
    let mut pending = media_audio::pending::Pending::new(out)?;
    // Never published: the same pending-file discipline removes the packet spool
    // on success, refusal, I/O error or panic.
    let mut spool = media_audio::pending::Pending::new(out)?;
    let master_audio = || {
        let wall = Instant::now();
        let c = thread_cpu();
        use media_audio::timeline::{prepare, prepare_with_codec};
        let (packets, receipt) = match format {
            Format::Webm => {
                let a = prepare(&audio, &base).map_err(|e| e.to_string())?;
                (AudioPackets::Opus(a.head, a.packets), a.receipt)
            }
            Format::Mp4(options) => {
                let (_, aac, receipt) = prepare_with_codec(&audio, &base, |audio| {
                    mp4::Aac::encode_checked(audio, options.aac_kbps)
                })
                .map_err(|e| e.to_string())?;
                (AudioPackets::Aac(aac), receipt)
            }
        };
        progress.event(
            "audio",
            "end",
            serde_json::json!({"audio_pass":receipt.codec_passes}),
        );
        Ok::<_, String>((
            packets,
            receipt,
            wall.elapsed().as_secs_f64(),
            thread_cpu() - c,
        ))
    };
    // Without publishable audio the video is never muxed, so stop encoding it.
    let stop = AtomicBool::new(false);
    let prepare_audio = || {
        let prepared = master_audio();
        if prepared
            .as_ref()
            .map_or(true, |(_, receipt, _, _)| receipt.refused)
        {
            stop.store(true, Ordering::Relaxed);
        }
        prepared
    };
    let (a, video) = join_stages(limits.cpu == Some(1), prepare_audio, || {
        encode_video(
            &t,
            &directories,
            &starts,
            progress,
            &mut spool.file,
            format,
            &stop,
        )
    });
    let (audio_packets, mastering, audio_wall, audio_cpu) = a?;
    let video = video?;
    // Process CPU over both joined stages, less the serial audio thread's CPU.
    let video_cpu = (cpu() - total_cpu - input_cpu - audio_cpu).max(0.0);
    let stages = serde_json::json!({
        "input": {"wall_s": input_wall, "cpu_s": input_cpu},
        "audio": {"wall_s": audio_wall, "cpu_s": audio_cpu,
            "limiter_passes": mastering.passes, "codec_attempts": mastering.codec_attempts},
        "video": {"wall_s": video.wall_s, "cpu_s": video_cpu,
            "codec_passes_per_chunk": 1, "codec_attempts": video.chunks},
        "mux": {"wall_s": 0.0, "cpu_s": 0.0}
    });
    if mastering.refused {
        let _ = media_audio::cli::diagnostic(format_args!(
            "mastering refused: encoded {:.3} LUFS, {:.3} dBTP; target {:.3} LUFS, ceiling {:.3} dBTP",
            mastering.encoded.integrated_lufs,
            mastering.encoded.true_peak_dbtp,
            audio.master.integrated_lufs,
            audio.master.true_peak_dbtp
        ));
        let mut receipt = serde_json::to_value(&mastering)?;
        if let Format::Mp4(options) = format {
            receipt["audio"] = serde_json::to_value(&mastering)?;
            receipt["audio"]["codec"] = serde_json::json!("aac");
            receipt["video_codec"] = serde_json::json!("h264");
            receipt["encode"] = options.receipt(true);
        }
        receipt["stages"] = stages;
        receipt["wall_s"] = serde_json::json!(overall.elapsed().as_secs_f64());
        return deliver_receipt(&serde_json::to_string(&receipt)?, 3);
    }
    let encoded = video.encoded;
    let scaled_frames = video.scaling.frames;
    let scale_wall_s = video.scaling.wall_s;
    let chunk_count = video.chunks;
    use std::io::{Seek, SeekFrom};
    spool.file.seek(SeekFrom::Start(0))?;
    let mut spool_reader = io::BufReader::new(&mut spool.file);
    progress.event("mux", "start", serde_json::json!({}));
    let wall = Instant::now();
    let c = cpu();
    let mut audio_receipt = serde_json::to_value(&mastering)?;
    let file = pending.file.try_clone()?;
    let keyframes = match audio_packets {
        AudioPackets::Aac(aac) => {
            audio_receipt["mastering_codec"] = serde_json::json!("aac");
            mp4::mux(file, &mut spool_reader, &t, video, Some(aac))?
        }
        AudioPackets::Opus(head, packets) => mux_webm(
            file,
            &mut spool_reader,
            &t,
            video,
            Some(&head),
            &packets,
            mastering.sample_count,
        )?,
    };
    let size = pending.file.metadata()?.len();
    let mux_wall = wall.elapsed().as_secs_f64();
    let mux_cpu = cpu() - c;
    progress.event("mux", "end", serde_json::json!({"bytes":size}));
    let n = frame(t.duration_s);
    let mut receipt = serde_json::json!({"peak_rss_kib":peak_rss_kib(), "scaling": {"filter":"bicubic_catmull_rom_gamma","frames":scaled_frames,"sum_wall_s":scale_wall_s,"mean_ms":scale_wall_s*1000.0/scaled_frames.max(1) as f64}, "frames_out": n, "frames_encoded": encoded, "repeats": n-encoded as u64, "keyframes": keyframes, "chunks": chunk_count, "parallel_chunks": t.encode.chunks, "wall_s": overall.elapsed().as_secs_f64(), "cpu_s": cpu()-total_cpu, "effective_fps": n as f64/overall.elapsed().as_secs_f64(), "bytes": size, "audio": audio_receipt});
    receipt["limits"] = serde_json::json!({"cpu":limits.cpu,"mem_bytes":limits.mem.unwrap_or(8 * 1024 * 1024 * 1024)});
    receipt["audio_peak_estimate_bytes"] = serde_json::json!(audio_peak_estimate_bytes);
    receipt["stages"] = stages;
    receipt["stages"]["mux"] = serde_json::json!({"wall_s":mux_wall,"cpu_s":mux_cpu});
    receipt["encode_requested"] = requested;
    receipt["encode_effective"] = serde_json::json!({"chunks":t.encode.chunks,"threads":t.encode.threads,"tile_cols":t.encode.tile_cols,"tile_rows":t.encode.tile_rows});
    if let Format::Mp4(options) = format {
        receipt["video_codec"] = serde_json::json!("h264");
        receipt["audio"]["codec"] = serde_json::json!("aac");
        receipt["encode"] = options.receipt(true);
    }
    report_interrupted(&mut receipt, &t, &directories);
    let receipt = serde_json::to_string(&receipt)?;
    pending.publish()?;
    pending.commit();
    deliver_receipt(&receipt, 0)
}

/// `av render` for a timeline with no audio sources: video only, with the
/// usual receipt (`audio` is null).
#[allow(clippy::too_many_arguments)]
fn silent(
    t: &Timeline,
    directories: &[Input],
    starts: &[u64],
    progress: &media_audio::progress::Progress,
    out: &Path,
    format: Format,
    requested: serde_json::Value,
    overall: Instant,
) -> Result<u8> {
    use std::io::{Seek, SeekFrom};
    progress.event("input", "end", serde_json::json!({}));
    let total_cpu = cpu();
    let mut pending = media_audio::pending::Pending::new(out)?;
    let mut spool = media_audio::pending::Pending::new(out)?;
    let video = encode_video(
        t,
        directories,
        starts,
        progress,
        &mut spool.file,
        format,
        &AtomicBool::new(false),
    )?;
    let chunk_count = video.chunks;
    let (encoded, scaled, scale_wall, video_wall) = (
        video.encoded,
        video.scaling.frames,
        video.scaling.wall_s,
        video.wall_s,
    );
    spool.file.seek(SeekFrom::Start(0))?;
    let mut reader = io::BufReader::new(&mut spool.file);
    progress.event("mux", "start", serde_json::json!({}));
    let file = pending.file.try_clone()?;
    let keyframes = match format {
        Format::Mp4(_) => mp4::mux(file, &mut reader, t, video, None)?,
        Format::Webm => mux_webm(file, &mut reader, t, video, None, &[], 0)?,
    };
    let size = pending.file.metadata()?.len();
    progress.event("mux", "end", serde_json::json!({"bytes":size}));
    let n = frame(t.duration_s);
    let mut receipt = serde_json::json!({"peak_rss_kib":peak_rss_kib(), "scaling": {"filter":"bicubic_catmull_rom_gamma","frames":scaled,"sum_wall_s":scale_wall,"mean_ms":scale_wall*1000.0/scaled.max(1) as f64}, "frames_out": n, "frames_encoded": encoded, "repeats": n-encoded as u64, "keyframes": keyframes, "chunks": chunk_count, "parallel_chunks": t.encode.chunks, "wall_s": overall.elapsed().as_secs_f64(), "cpu_s": cpu()-total_cpu, "effective_fps": n as f64/overall.elapsed().as_secs_f64(), "bytes": size, "audio": null});
    receipt["limits"] = serde_json::json!({"cpu":t.limits.cpu,"mem_bytes":t.limits.mem.unwrap_or(8 * 1024 * 1024 * 1024)});
    receipt["stages"] = serde_json::json!({"video": {"wall_s": video_wall, "codec_passes_per_chunk": 1, "codec_attempts": chunk_count}});
    receipt["encode_requested"] = requested;
    receipt["encode_effective"] = serde_json::json!({"chunks":t.encode.chunks,"threads":t.encode.threads,"tile_cols":t.encode.tile_cols,"tile_rows":t.encode.tile_rows});
    if let Format::Mp4(options) = format {
        receipt["video_codec"] = serde_json::json!("h264");
        receipt["encode"] = options.receipt(true);
    }
    report_interrupted(&mut receipt, t, directories);
    let receipt = serde_json::to_string(&receipt)?;
    pending.publish()?;
    pending.commit();
    deliver_receipt(&receipt, 0)
}

/// Render an image timeline with no audio track. The same validation,
/// compositing, packet spool and container writers serve both entry points.
pub fn run_video_only(path: &Path, out: &Path, mp4: bool) -> Result<u8> {
    use std::io::{Seek, SeekFrom};
    let (file, base) = opened_timeline(path)?;
    let mut t: Timeline = serde_json::from_reader(io::BufReader::new(file.take(16 * 1024 * 1024)))?;
    let (mut starts, directories) = t.validate(&base)?;
    let format = if mp4 {
        let options = Mp4Options::default().for_timeline(&t);
        starts = mp4_starts(&t, options)?;
        Format::Mp4(options)
    } else {
        Format::Webm
    };
    let progress = media_audio::progress::Progress::new(false);
    let mut pending = media_audio::pending::Pending::new(out)?;
    let mut spool = media_audio::pending::Pending::new(out)?;
    let video = encode_video(
        &t,
        &directories,
        &starts,
        &progress,
        &mut spool.file,
        format,
        &AtomicBool::new(false),
    )?;
    spool.file.seek(SeekFrom::Start(0))?;
    let mut reader = io::BufReader::new(&mut spool.file);
    let file = pending.file.try_clone()?;
    let keyframes = match format {
        Format::Mp4(_) => mp4::mux(file, &mut reader, &t, video, None)?,
        Format::Webm => mux_webm(file, &mut reader, &t, video, None, &[], 0)?,
    };
    let mut receipt = serde_json::json!({"published":true, "frames_out":frame(t.duration_s),
        "keyframes":keyframes, "bytes":pending.file.metadata()?.len()});
    report_interrupted(&mut receipt, &t, &directories);
    pending.publish()?;
    pending.commit();
    deliver_receipt(&serde_json::to_string(&receipt)?, 0)
}

fn mp4_starts(t: &Timeline, options: Mp4Options) -> Result<Vec<u64>> {
    if !t.video.width.is_multiple_of(2) || !t.video.height.is_multiple_of(2) {
        return refuse("render: MP4 requires even dimensions");
    }
    let end = frame(t.duration_s);
    let mut starts: Vec<_> = (0..end)
        .step_by(options.gop_frames(t.video.fps) as usize)
        .collect();
    starts.push(end);
    Ok(starts)
}

fn deliver_receipt(receipt: &str, outcome: u8) -> Result<u8> {
    let mut stdout = io::stdout().lock();
    if let Err(e) = writeln!(stdout, "{receipt}").and_then(|()| stdout.flush())
        && outcome == 0
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        let _ =
            media_audio::cli::diagnostic(format_args!("published but receipt not written: {e}"));
        return Ok(4);
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn either_failure_joins_the_other_stage_and_removes_staging() {
        use std::sync::{
            Barrier,
            atomic::{AtomicBool, Ordering},
        };
        for audio_fails in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let out = root.path().join("out.webm");
            let ended = AtomicBool::new(false);
            let barrier = Barrier::new(2);
            {
                let _pending = media_audio::pending::Pending::new(&out).unwrap();
                let _spool = media_audio::pending::Pending::new(&out).unwrap();
                let (a, v) = join_stages(
                    false,
                    || {
                        barrier.wait();
                        if audio_fails {
                            Err("audio failure".to_string())
                        } else {
                            ended.store(true, Ordering::SeqCst);
                            Ok(())
                        }
                    },
                    || {
                        barrier.wait();
                        if audio_fails {
                            ended.store(true, Ordering::SeqCst);
                            Ok(())
                        } else {
                            Err("video failure".into())
                        }
                    },
                );
                assert_eq!(a.is_err(), audio_fails);
                assert_eq!(v.is_err(), !audio_fails);
                assert!(ended.load(Ordering::SeqCst));
            }
            assert!(!out.exists());
            assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
        }
    }
    #[test]
    fn caller_limits_clamp_and_refuse() {
        let (mut chunks, mut threads) = (4, 8);
        clamp_cpu(&mut chunks, &mut threads, 16);
        assert_eq!((chunks, threads), (2, 8));
        clamp_cpu(&mut chunks, &mut threads, 1);
        assert_eq!((chunks, threads), (1, 1));
        let root = tempfile::tempdir().unwrap();
        let mut t = fixture(root.path());
        t.encode.chunks = 2;
        t.encode.threads = 8;
        t.limits.cpu = Some(1);
        t.validate(root.path()).unwrap();
        assert_eq!((t.encode.chunks, t.encode.threads), (1, 1));
        t.encode.chunks = 2;
        let working = working_bytes(4096, 16384, 32, 32).unwrap();
        let audio_peak =
            media_audio::timeline::peak_memory_bytes(t.duration_s, &t.audio.sources, root.path())
                .unwrap();
        t.limits.cpu = None;
        t.limits.mem = Some(audio_peak + working + working / 2);
        t.validate(root.path()).unwrap();
        assert_eq!(t.encode.chunks, 1);
        t.limits.mem = Some(working - 1);
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("encode_memory_budget")
        );
        t.limits.mem = Some(working + audio_peak - 1);
        assert!(t.validate(root.path()).is_err());
        t.limits.mem = Some(working + audio_peak);
        t.validate(root.path()).unwrap();
        for n in [0, std::thread::available_parallelism().unwrap().get() + 1] {
            assert!(media_audio::cli::cpu_limit(std::ffi::OsStr::new(&n.to_string())).is_err());
        }
        for (s, n) in [
            ("10", 10),
            ("2K", 2048),
            ("3M", 3 * 1024 * 1024),
            ("8G", 8 * 1024 * 1024 * 1024),
        ] {
            assert_eq!(memory_limit(std::ffi::OsStr::new(s)).unwrap(), n);
        }
        for s in ["", "-1", "x", "G", "18446744073709551615G"] {
            assert!(memory_limit(std::ffi::OsStr::new(s)).is_err());
        }
    }
    #[test]
    fn programme_envelope_validation_and_endpoints() {
        let root = tempfile::tempdir().unwrap();
        let mut t = fixture(root.path());
        for (incoming, outgoing, refusal) in [
            (-0.1, 0.0, "programme_fade_range"),
            (0.0, -0.1, "programme_fade_range"),
            (4.1, 0.0, "programme_fade_range"),
            (0.0, 4.1, "programme_fade_range"),
            (0.01, 0.0, "programme_fade_range"),
            (f64::NAN, 0.0, "programme_fade_range"),
            (0.0, f64::INFINITY, "programme_fade_range"),
            (2.1, 2.0, "programme_fade_overlap"),
        ] {
            t.video.fade_in_s = incoming;
            t.video.fade_out_s = outgoing;
            assert!(
                t.validate(root.path())
                    .unwrap_err()
                    .to_string()
                    .contains(refusal)
            );
        }
        t.video.fade_in_s = 2.0;
        t.video.fade_out_s = 2.0;
        t.validate(root.path()).unwrap(); // touching is allowed
        t.duration_s = 4.016;
        t.video.fade_in_s = 2.017;
        t.video.fade_out_s = 1.999;
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("programme_fade_overlap")
        );
        t.duration_s = 4.0;
        t.video.fade_in_s = 0.6;
        t.video.fade_out_s = 1.0;
        t.validate(root.path()).unwrap(); // ordinary crossfades remain valid too
        assert_eq!(programme_gain(&t.video, 0, 120), Some((0, 17)));
        assert_eq!(programme_gain(&t.video, 17, 120), Some((17, 17)));
        assert_eq!(programme_gain(&t.video, 18, 120), None);
        assert_eq!(programme_gain(&t.video, 90, 120), Some((29, 29)));
        assert_eq!(programme_gain(&t.video, 119, 120), Some((0, 29)));
        t.video.fade_in_s = 0.0;
        t.video.fade_out_s = 0.0;
        for k in 0..120 {
            assert_eq!(programme_gain(&t.video, k, 120), None);
        }
    }
    fn png_file(path: &Path, width: u32, height: u32) {
        let file = std::fs::File::create(path).unwrap();
        let mut e = png::Encoder::new(file, width, height);
        e.set_color(png::ColorType::Rgba);
        let mut w = e.write_header().unwrap();
        if u64::from(width) * u64::from(height) <= STILL_PIXELS_LIMIT {
            w.write_image_data(&[100, 80, 60, 128].repeat(width as usize * height as usize))
                .unwrap();
        } else {
            w.write_chunk(png::chunk::IDAT, &[]).unwrap();
        }
    }
    #[test]
    fn segment_kinds_refuse_ambiguous_fields_colours_and_durations() {
        for colour in [json!("white"), json!("#ffffff"), json!([256, 0, 0])] {
            let error = serde_json::from_value::<Segment>(json!({
                "solid":colour,"at_s":0,"duration_s":1
            }))
            .err()
            .unwrap()
            .to_string();
            for expected in [
                colour.to_string(),
                "\"black\"".into(),
                "[r,g,b]".into(),
                "0..255".into(),
            ] {
                assert!(error.contains(&expected), "{error}");
            }
        }
        for value in [
            json!({"solid":"red","at_s":0,"duration_s":1}),
            json!({"solid":[256,0,0],"at_s":0,"duration_s":1}),
            json!({"solid":[0,0],"at_s":0,"duration_s":1}),
            json!({"solid":"black","at_s":0,"duration_s":0}),
            json!({"solid":"black","at_s":0,"duration_s":-1}),
            json!({"solid":"black","at_s":0,"duration_s":10801}),
            json!({"still":"a.png","at_s":0}),
            json!({"still":"a.png","at_s":0,"duration_s":0.001}),
            json!({"still":"a.png","solid":"black","at_s":0,"duration_s":1}),
            json!({"solid":"black","path":"a.vfl","at_s":0,"duration_s":1}),
            json!({"still":"a.png","from_slot":0,"at_s":0,"duration_s":1}),
            json!({"solid":"black","to_slot":1,"at_s":0,"duration_s":1}),
        ] {
            assert!(
                serde_json::from_value::<Segment>(value.clone()).is_err(),
                "{value}"
            );
        }
    }
    #[test]
    fn repeated_still_shares_decode_and_scaled_canvas() {
        let root = tempfile::tempdir().unwrap();
        let mut t = fixture(root.path());
        png_file(&root.path().join("a.png"), 16, 8);
        t.video.crossfades.clear();
        t.video.segments = (0..3)
            .map(|i| {
                serde_json::from_value(json!({
                    "still":"a.png", "at_s":i, "duration_s":1
                }))
                .unwrap()
            })
            .collect();
        let (_, inputs) = t.validate(root.path()).unwrap();
        let mut stats = ScaleStats::default();
        let mut pictures = Vec::new();
        // Recreate each source twice, as separate chunks would.
        for input in inputs.iter().cycle().take(6) {
            let mut source = Source::new(input.clone(), 32, 32, &mut stats).unwrap();
            let (picture, repeat) = source.get(0, 32, 32, &mut stats).unwrap();
            assert!(!repeat);
            pictures.push(picture);
        }
        assert!(pictures.iter().all(|p| Arc::ptr_eq(p, &pictures[0])));
        let Input::Still(still) = &inputs[0] else {
            panic!("expected still")
        };
        assert_eq!(still.decodes.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(stats.frames, 1);
    }
    #[cfg(feature = "image-svg")]
    #[test]
    fn svg_still_rasterises_at_timeline_size_once() {
        let root = tempfile::tempdir().unwrap();
        let svg = include_str!("../tests/fixtures/still.svg");
        // Keep the 16:9 viewBox while making the intrinsic raster too large.
        let svg = svg.replace(
            "width=\"160\" height=\"90\" viewBox",
            "width=\"20000\" height=\"11250\" viewBox",
        );
        std::fs::write(root.path().join("a.svg"), svg).unwrap();
        let mut t = fixture(root.path());
        t.video.crossfades.clear();
        t.video.segments = (0..3)
            .map(|i| {
                serde_json::from_value(json!({"still":"a.svg","at_s":i,"duration_s":1})).unwrap()
            })
            .collect();
        let (_, inputs) = t.validate(root.path()).unwrap();
        let mut stats = ScaleStats::default();
        let first = Source::new(inputs[0].clone(), 32, 32, &mut stats)
            .unwrap()
            .current
            .unwrap();
        for input in inputs {
            let source = Source::new(input, 32, 32, &mut stats).unwrap();
            assert!(Arc::ptr_eq(source.current.as_ref().unwrap(), &first));
        }
        assert_eq!((first.width(), first.height()), (32, 32));
        assert_eq!(&first.pixels()[..4], &[0, 0, 0, 255]);
        let artwork_top = 7 * 32 * 4;
        assert_eq!(
            &first.pixels()[artwork_top..artwork_top + 4],
            &[0, 0, 255, 255]
        );
        let centre = (16 * 32 + 16) * 4;
        assert_eq!(&first.pixels()[centre..centre + 4], &[255, 0, 0, 255]);
        assert_eq!(stats.frames, 0);
    }
    #[test]
    fn svg_still_validation_checks_the_profile_and_input_size() {
        let root = tempfile::tempdir().unwrap();
        let mut t = fixture(root.path());
        t.video.crossfades.clear();
        t.video.segments =
            vec![serde_json::from_value(json!({"still":"a.svg","at_s":0,"duration_s":3})).unwrap()];
        let path = root.path().join("a.svg");
        #[cfg(feature = "image-svg")]
        for (source, reason) in [
            (
                "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'><text>label</text></svg>".into(),
                "convert text to paths first",
            ),
            (" ".repeat(1024 * 1024 + 1), "SVG input exceeds 1 MiB limit"),
            (
                "<svg xmlns='http://www.w3.org/2000/svg' width='0' height='0'/>".into(),
                "SVG intrinsic width and height must be positive and finite",
            ),
        ] {
            std::fs::write(&path, source).unwrap();
            let error = t.validate(root.path()).unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
        }
        #[cfg(not(feature = "image-svg"))]
        {
            std::fs::write(path, include_bytes!("../tests/fixtures/still.svg")).unwrap();
            let error = t.validate(root.path()).unwrap_err().to_string();
            assert!(error.contains("image-svg"), "{error}");
        }
    }
    #[test]
    fn still_memory_admission_counts_each_cached_source_once() {
        let root = tempfile::tempdir().unwrap();
        let mut t = fixture(root.path());
        png_file(&root.path().join("a.png"), 16, 8);
        t.video.crossfades.clear();
        t.video.segments = (0..3)
            .map(|i| {
                serde_json::from_value(json!({
                    "still":"a.png", "at_s":i, "duration_s":1
                }))
                .unwrap()
            })
            .collect();
        let working = working_bytes(
            16 * 8 * 4,
            32 * 8 * 16 + STILL_DECODE_BYTES_LIMIT as u64,
            32,
            32,
        )
        .unwrap();
        let cached = 32 * 32 * 4;
        let audio_peak =
            media_audio::timeline::peak_memory_bytes(t.duration_s, &t.audio.sources, root.path())
                .unwrap();
        t.encode.chunks = 2;
        t.limits.mem = Some(working * 2 + cached + audio_peak);
        t.validate(root.path()).unwrap();
        assert_eq!(t.encode.chunks, 2);
        t.limits.mem = Some(working + cached + audio_peak);
        t.validate(root.path()).unwrap();
        assert_eq!(t.encode.chunks, 1);
        t.limits.mem = Some(working + cached + audio_peak - 1);
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("encode_memory_budget")
        );
    }
    #[test]
    fn solid_needs_no_files_and_repeats_without_scaling() {
        let mut t = fixture(tempfile::tempdir().unwrap().path());
        t.video.crossfades.clear();
        t.video.segments = vec![
            serde_json::from_value(json!({"solid":[10,20,30],"at_s":0,"duration_s":0.6})).unwrap(),
        ];
        let (_, inputs) = t.validate(Path::new("/does-not-exist")).unwrap();
        assert_eq!(t.video.segments[0].to_slot, 18);
        let mut stats = ScaleStats::default();
        let mut source = Source::new(inputs[0].clone(), 32, 32, &mut stats).unwrap();
        let (first, repeat) = source.get(0, 32, 32, &mut stats).unwrap();
        assert!(!repeat);
        assert_eq!(&first.pixels()[..4], &[30, 20, 10, 255]);
        let (held, repeat) = source.get(17, 32, 32, &mut stats).unwrap();
        assert!(repeat && Arc::ptr_eq(&first, &held));
        assert_eq!(stats.frames, 0);
    }
    #[test]
    fn still_confinement_limits_retained_descriptor_and_scaler() {
        let root = tempfile::tempdir().unwrap();
        let mut t = fixture(root.path());
        png_file(&root.path().join("a.png"), 16, 8);
        t.video.crossfades.clear();
        t.video.segments =
            vec![serde_json::from_value(json!({"still":"a.png","at_s":0,"duration_s":1})).unwrap()];
        let (_, inputs) = t.validate(root.path()).unwrap();
        // A base containing '..' (and therefore not a usable raw prefix)
        // must still admit an inside source and refuse a symlink escape.
        std::fs::create_dir(root.path().join("child")).unwrap();
        let noncanonical = root.path().join("child/..");
        assert!(t.validate(&noncanonical).is_ok());
        std::fs::rename(root.path().join("a.png"), root.path().join("saved.png")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", root.path().join("a.png")).unwrap();
        let mut stats = ScaleStats::default();
        let mut source = Source::new(inputs[0].clone(), 32, 32, &mut stats).unwrap();
        let (b, repeat) = source.get(0, 32, 32, &mut stats).unwrap();
        assert!(!repeat);
        assert_eq!(b.width(), 32);
        assert_eq!(&b.pixels()[..4], &[0, 0, 0, 255]); // aspect padding
        assert_eq!(
            &b.pixels()[(16 * 32 + 16) * 4..(16 * 32 + 16) * 4 + 4],
            &[30, 40, 50, 255]
        );
        assert!(source.get(1, 32, 32, &mut stats).unwrap().1);
        assert_eq!(stats.frames, 1);
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("still_regular_file")
        );
        for path in ["../escape.png", "/absolute.png", ""] {
            t.video.segments[0].path = path.into();
            assert!(
                t.validate(root.path())
                    .unwrap_err()
                    .to_string()
                    .contains("segment_path_relative")
            );
        }
        let outside = tempfile::tempdir().unwrap();
        png_file(&outside.path().join("outside.png"), 16, 16);
        std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();
        t.video.segments[0].path = "escape/outside.png".into();
        assert!(
            t.validate(&noncanonical)
                .unwrap_err()
                .to_string()
                .contains("segment_path_escape")
        );
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("segment_path_escape")
        );
        let huge = std::fs::File::create(root.path().join("huge.png")).unwrap();
        huge.set_len(STILL_FILE_BYTES_LIMIT + 1).unwrap();
        t.video.segments[0].path = "huge.png".into();
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("still_file_bytes_limit")
        );
        png_file(
            &root.path().join("dimensions.png"),
            STILL_DIMENSION_LIMIT + 1,
            4320,
        );
        t.video.segments[0].path = "dimensions.png".into();
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("still_dimensions_limit")
        );
        t.video.segments = (0..=SOURCE_LIMIT)
            .map(|i| {
                serde_json::from_value(
                    json!({"still":format!("missing-{i}.png"),"at_s":i as f64/30.0,"duration_s":1}),
                )
                .unwrap()
            })
            .collect();
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("too_many_sources")
        );
    }
    fn png_rgb(path: &Path, width: u32, height: u32, rgb: [u8; 3]) {
        let mut e = png::Encoder::new(std::fs::File::create(path).unwrap(), width, height);
        e.set_color(png::ColorType::Rgb);
        e.write_header()
            .unwrap()
            .write_image_data(&rgb.repeat(width as usize * height as usize))
            .unwrap();
    }
    fn frames_timeline(root: &Path, segment: serde_json::Value) -> Timeline {
        let mut t = fixture(root);
        t.video.crossfades.clear();
        t.video.segments = vec![serde_json::from_value(segment).unwrap()];
        t
    }
    #[test]
    fn frames_play_in_name_order_and_hold_the_last() {
        let root = tempfile::tempdir().unwrap();
        let seq = root.path().join("seq");
        std::fs::create_dir(&seq).unwrap();
        // Written out of order, plus a file that is not a frame.
        png_rgb(&seq.join("f_00002.png"), 32, 32, [0, 0, 200]);
        png_rgb(&seq.join("f_00000.png"), 32, 32, [200, 0, 0]);
        png_rgb(&seq.join("f_00001.PNG"), 32, 32, [0, 200, 0]);
        std::fs::write(seq.join("notes.txt"), "not a frame").unwrap();
        let mut t = frames_timeline(root.path(), json!({"frames":"seq","at_s":0,"duration_s":4}));
        let (_, inputs) = t.validate(root.path()).unwrap();
        assert_eq!(
            (t.video.segments[0].from_slot, t.video.segments[0].to_slot),
            (0, 120)
        );
        let Input::Frames(f) = &inputs[0] else {
            panic!("expected frames")
        };
        assert_eq!(f.names.len(), 3);
        let mut stats = ScaleStats::default();
        let mut source = Source::new(inputs[0].clone(), 32, 32, &mut stats).unwrap();
        let mut seen = Vec::new();
        for k in 0..6 {
            let (b, repeat) = source.get(k, 32, 32, &mut stats).unwrap();
            seen.push((b.pixels()[..3].to_vec(), repeat));
        }
        // BGRA: red, green, blue, then the last frame held as repeats.
        assert_eq!(seen[0], (vec![0, 0, 200], false));
        assert_eq!(seen[1], (vec![0, 200, 0], false));
        assert_eq!(seen[2], (vec![200, 0, 0], false));
        assert!(seen[3..].iter().all(|s| *s == (vec![200, 0, 0], true)));
        assert_eq!(stats.frames, 0); // already programme size: no scaling
        // A later chunk may start mid-sequence.
        let mut late = Source::new(inputs[0].clone(), 32, 32, &mut stats).unwrap();
        assert_eq!(late.get(1, 32, 32, &mut stats).unwrap().0.pixels()[1], 200);
        // from_slot starts part way in and shifts the end by as much.
        t.video.segments = vec![
            serde_json::from_value(json!({"frames":"seq","from_slot":2,"at_s":0,"duration_s":1}))
                .unwrap(),
        ];
        t.validate(root.path()).unwrap();
        assert_eq!(
            (t.video.segments[0].from_slot, t.video.segments[0].to_slot),
            (2, 32)
        );
        t.video.segments = vec![
            serde_json::from_value(json!({"frames":"seq","from_slot":3,"at_s":0,"duration_s":1}))
                .unwrap(),
        ];
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("segment_trim_outside_frames")
        );
    }
    #[test]
    fn frames_refuse_bad_folders_fields_and_sizes() {
        for value in [
            json!({"frames":"seq","at_s":0}),
            json!({"frames":"seq","to_slot":3,"at_s":0,"duration_s":1}),
            json!({"frames":"seq","still":"a.png","at_s":0,"duration_s":1}),
            json!({"frames":"seq","path":"a.vfl","at_s":0,"duration_s":1}),
        ] {
            assert!(
                serde_json::from_value::<Segment>(value.clone()).is_err(),
                "{value}"
            );
        }
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("empty")).unwrap();
        std::fs::write(root.path().join("empty/readme.txt"), "x").unwrap();
        let mut t = frames_timeline(
            root.path(),
            json!({"frames":"empty","at_s":0,"duration_s":1}),
        );
        let err = |t: &mut Timeline| t.validate(root.path()).unwrap_err().to_string();
        assert!(err(&mut t).contains("frames_empty"));
        png_rgb(&root.path().join("a.png"), 32, 32, [1, 2, 3]);
        t.video.segments[0].path = "a.png".into();
        assert!(err(&mut t).contains("frames_directory"));
        t.video.segments[0].path = "../outside".into();
        assert!(err(&mut t).contains("segment_path_relative"));
        let outside = tempfile::tempdir().unwrap();
        png_rgb(&outside.path().join("f_0.png"), 32, 32, [1, 2, 3]);
        std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();
        t.video.segments[0].path = "escape".into();
        assert!(err(&mut t).contains("segment_path_escape"));
        // A frame that links outside the timeline folder is refused when read.
        let seq = root.path().join("seq");
        std::fs::create_dir(&seq).unwrap();
        png_rgb(&seq.join("f_0.png"), 32, 32, [1, 2, 3]);
        std::os::unix::fs::symlink(outside.path().join("f_0.png"), seq.join("f_1.png")).unwrap();
        png_rgb(&seq.join("f_2.png"), 16, 16, [1, 2, 3]);
        t.video.segments[0].path = "seq".into();
        let (_, inputs) = t.validate(root.path()).unwrap();
        let mut stats = ScaleStats::default();
        let mut source = Source::new(inputs[0].clone(), 32, 32, &mut stats).unwrap();
        source.get(0, 32, 32, &mut stats).unwrap();
        let e = source.get(1, 32, 32, &mut stats).unwrap_err().to_string();
        assert!(e.contains("segment_path_escape"), "{e}");
        let e = source.get(2, 32, 32, &mut stats).unwrap_err().to_string();
        assert!(e.contains("frames_dimensions_mismatch"), "{e}");
    }
    #[test]
    fn frames_count_as_one_source_however_long() {
        let root = tempfile::tempdir().unwrap();
        let seq = root.path().join("seq");
        std::fs::create_dir(&seq).unwrap();
        for k in 0..=SOURCE_LIMIT {
            png_rgb(&seq.join(format!("f_{k:05}.png")), 32, 32, [k as u8, 0, 0]);
        }
        let mut t = frames_timeline(root.path(), json!({"frames":"seq","at_s":0,"duration_s":4}));
        t.duration_s = (SOURCE_LIMIT + 1) as f64 / 30.0;
        t.video.segments[0] =
            serde_json::from_value(json!({"frames":"seq","at_s":0,"duration_s":t.duration_s}))
                .unwrap();
        let (_, inputs) = t.validate(root.path()).unwrap();
        assert_eq!(inputs.len(), 1);
    }
    fn fixture(root: &Path) -> Timeline {
        let mut w = media_vfl::Writer::new(root.join("a.vfl"), 32, 32, 30).unwrap();
        w.origin(0).unwrap();
        w.frame(media_vfl::Frame {
            slot: 0,
            pixels: media_vfl::Pixels::Bgra(vec![70; 4096].into()),
        })
        .unwrap();
        w.finish(60, 0, 0, None, true).unwrap();
        serde_json::from_value(json!({"version":1,"duration_s":4,
            "video":{"width":32,"height":32,"fps":30,"segments":[
                {"path":"a.vfl","from_slot":0,"to_slot":30,"at_s":0},
                {"path":"a.vfl","from_slot":0,"to_slot":30,"at_s":1.51},
                {"path":"a.vfl","from_slot":0,"to_slot":30,"at_s":2.51}],
                "crossfades":[{"at_s":2.51,"duration_s":0.041},{"at_s":1.51,"duration_s":0.041}]},
            "audio":{"sample_rate":48000,"channels":2,"sources":[],"master":{"integrated_lufs":-14,"true_peak_dbtp":-1}},
            "encode":{"speed":10,"qp":100,"tile_cols":1,"tile_rows":1,"threads":1,"chunks":1,"keyint_s":1}})).unwrap()
    }
    #[test]
    fn webm_render_bytes_stay_stable() {
        use md5::{Digest, Md5};
        use std::io::{Seek, SeekFrom};

        let root = tempfile::tempdir().unwrap();
        let mut t: Timeline = serde_json::from_value(json!({
            "version": 1, "duration_s": 0.1,
            "video": {"width": 32, "height": 32, "fps": 30, "segments": [
                {"solid": [10, 80, 180], "at_s": 0, "duration_s": 0.1}
            ]},
            "audio": {"sample_rate": 48000, "channels": 2,
                "sources": [], "master": {"integrated_lufs": -14, "true_peak_dbtp": -1}},
            "chapters": [{"t": 0, "title": "Start"}],
            "encode": {"speed": 10, "qp": 100, "tile_cols": 1, "tile_rows": 1,
                "threads": 1, "chunks": 1, "keyint_s": 1}
        }))
        .unwrap();
        let (starts, directories) = t.validate(root.path()).unwrap();
        let mut spool = tempfile::tempfile().unwrap();
        let progress = media_audio::progress::Progress::new(false);
        let video = encode_video(
            &t,
            &directories,
            &starts,
            &progress,
            &mut spool,
            Format::Webm,
            &AtomicBool::new(false),
        )
        .unwrap();
        spool.seek(SeekFrom::Start(0)).unwrap();

        // Keep the Opus packets fixed. The software encoder can produce
        // different packets on different CPUs for the same input.
        let head = media_opus::OpusHead {
            channels: 2,
            pre_skip: 312,
            input_sample_rate: 48_000,
            output_gain: 0,
            mapping_family: 0,
            stream_count: 1,
            coupled_count: 1,
        };
        let audio: Vec<_> = (0..6)
            .map(|i| media_opus::Packet {
                data: vec![0xfc, 0xff, 0xfe],
                discard_padding: if i == 5 { 648 } else { 0 },
            })
            .collect();
        let path = root.path().join("small.webm");
        let file = std::fs::File::create(&path).unwrap();
        mux_webm(file, &mut spool, &t, video, Some(&head), &audio, 4800).unwrap();
        assert_eq!(
            format!("{:x}", Md5::digest(std::fs::read(path).unwrap())),
            "bece7c9c4d522cb73b7d94734e5c3e3a"
        );
    }

    #[test]
    fn repeated_vfl_opens_and_scans_once() {
        let root = tempfile::tempdir().unwrap();
        let mut t = fixture(root.path());
        t.duration_s = 334.0;
        t.video.crossfades.clear();
        t.video.segments = (0..10000)
            .map(|i| Segment {
                path: if i % 2 == 0 { "a.vfl" } else { "./a.vfl/" }.into(),
                from_slot: 0,
                to_slot: 1,
                at_s: f64::from(i) / 30.0,
                ..Segment::default()
            })
            .collect();
        let mut catalog = SourceCatalog::default();
        let (_, directories) = t.validate_sources(root.path(), &mut catalog).unwrap();
        assert_eq!(catalog.opens, 1);
        assert_eq!(catalog.scans, 1);
        assert_eq!(directories.len(), 10000);
        let Input::Vfl(first, false) = &directories[0] else {
            panic!("VFL expected")
        };
        assert!(
            directories
                .iter()
                .all(|d| matches!(d, Input::Vfl(d, false) if Arc::ptr_eq(d, first)))
        );
        // A new alias still needs a confined open, but shares the retained
        // descriptor and scan after descriptor resolution.
        std::os::unix::fs::symlink(root.path(), root.path().join("alias")).unwrap();
        let alias = catalog
            .get(root.path(), Path::new("alias/a.vfl"), false)
            .unwrap();
        assert!(Arc::ptr_eq(&alias.directory, first));
        assert_eq!(catalog.resolved.len(), 1);
        assert_eq!(catalog.scans, 1);
    }
    #[test]
    fn source_limit_precedes_all_directory_opens() {
        let root = tempfile::tempdir().unwrap();
        let mut t = fixture(root.path());
        t.video.segments = (0..=SOURCE_LIMIT)
            .map(|i| Segment {
                path: format!("missing-{i}.vfl").into(),
                from_slot: 0,
                to_slot: 1,
                at_s: i as f64 / 30.0,
                ..Segment::default()
            })
            .collect();
        let mut catalog = SourceCatalog::default();
        assert!(
            t.validate_sources(root.path(), &mut catalog)
                .unwrap_err()
                .to_string()
                .contains("too_many_sources")
        );
        assert_eq!(catalog.opens, 0);
        assert_eq!(catalog.scans, 0);
    }
    #[test]
    fn memory_budget_overflow_is_refused() {
        for result in [
            source_canvas_bytes(u64::MAX, 2),
            source_canvas_bytes(u64::from(u32::MAX), u64::from(u32::MAX)),
            working_bytes(u64::MAX / 8 + 1, 0, 32, 32),
            working_bytes(1, u64::MAX, 32, 32),
            working_bytes(0, 0, u64::MAX, 2),
        ] {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("encode_memory_budget")
            );
        }
        assert_eq!(source_canvas_bytes(32, 32).unwrap(), 4096);
    }
    #[test]
    fn confined_directory_survives_validation_path_swap() {
        let root = tempfile::tempdir().unwrap();
        let mut t = fixture(root.path());
        let (_, directories) = t.validate(root.path()).unwrap();
        std::fs::rename(root.path().join("a.vfl"), root.path().join("original.vfl")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("a.vfl")).unwrap();
        let mut source =
            Source::new(directories[0].clone(), 32, 32, &mut ScaleStats::default()).unwrap();
        assert_eq!(
            source
                .get(0, 32, 32, &mut ScaleStats::default())
                .unwrap()
                .0
                .pixels()[0],
            70
        );
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("segment_directory")
        );
        // An intermediate symlink is followed only during the one directory
        // open; descriptor resolution must still confine the actual result.
        std::os::unix::fs::symlink(outside.path(), root.path().join("parent")).unwrap();
        std::fs::create_dir(outside.path().join("escape.vfl")).unwrap();
        t.video.segments[0].path = "parent/escape.vfl".into();
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("segment_path_escape")
        );
    }
    #[test]
    fn symlink_chunk_and_non_directory_refused() {
        let root = tempfile::tempdir().unwrap();
        let mut t = fixture(root.path());
        let p = root.path().join("a.vfl/chunk-000000.bin");
        std::fs::rename(&p, root.path().join("chunk")).unwrap();
        std::os::unix::fs::symlink(root.path().join("chunk"), &p).unwrap();
        assert!(t.validate(root.path()).is_err());
        std::fs::write(root.path().join("file"), b"not a directory").unwrap();
        t.video.segments[0].path = "file".into();
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("segment_directory")
        );
    }
    #[test]
    fn rounding_hold_sorting_budgets_and_checked_slots() {
        let root = tempfile::tempdir().unwrap();
        let mut t = fixture(root.path());
        t.validate(root.path()).unwrap(); // previous trim ends before fade: held frame covers it
        assert_eq!(t.video.crossfades[0].at_s, 1.51);
        for (at, duration) in [(1.51, 0.041), (1.52, 0.05)] {
            let f = Fade {
                at_s: at,
                duration_s: duration,
            };
            assert_eq!(fade_weight(&f, fade_end(&f) - 1).unwrap(), 255);
            if fade_end(&f) - frame(at) > 1 {
                assert_eq!(fade_weight(&f, frame(at)).unwrap(), 0);
            }
        }
        t.video.crossfades.push(Fade {
            at_s: 1.51,
            duration_s: 0.02,
        });
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("crossfade_order")
        );
        t.video.crossfades.pop();
        t.audio.channels = 1;
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("audio_channels")
        );
        t.audio.channels = 2;
        t.audio.sample_rate = 44100;
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("audio_sample_rate")
        );
        t.audio.sample_rate = 48000;
        t.encode.chunks = 64;
        t.encode.threads = 64;
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("encode_thread_budget")
        );
        t.encode.chunks = 1;
        t.encode.threads = 1;
        if std::thread::available_parallelism().map_or(1, |n| n.get()) >= 2 {
            t.video.crossfades.clear();
            t.video.width = 7680;
            t.video.height = 4320;
            t.encode.chunks = 3;
            assert!(
                t.validate(root.path())
                    .unwrap_err()
                    .to_string()
                    .contains("encode_memory_budget")
            );
            t.video.width = 32;
            t.video.height = 32;
            t.encode.chunks = 1;
        }
        t.video.segments[0].to_slot = u64::MAX;
        assert!(
            t.validate(root.path())
                .unwrap_err()
                .to_string()
                .contains("segment_trim_outside_vfl")
        );
        let s = Segment {
            path: "a.vfl".into(),
            from_slot: u64::MAX - 1,
            to_slot: u64::MAX,
            at_s: 0.0,
            ..Segment::default()
        };
        assert!(
            slot(&s, 2)
                .unwrap_err()
                .to_string()
                .contains("slot_arithmetic")
        );
        let mut bytes = CHUNK_BYTES_LIMIT;
        assert!(
            collect_packets(
                &mut Vec::new(),
                &mut bytes,
                vec![media_av1::Packet {
                    data: vec![1],
                    pts: 0,
                    duration: 1,
                    key_frame: false
                }]
            )
            .unwrap_err()
            .to_string()
            .contains("chunk_bytes_limit")
        );
    }
}
