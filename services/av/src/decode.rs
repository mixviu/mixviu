use crate::audio_file::{self, Samples};
use craft_media::isobmff::{CodecConfig, TrackKind};
use md5::{Digest, Md5};
use media_audio::pending::Pending;
pub use media_play::hint::VideoInputError;
use media_play::{Container, MAX_PICTURES, VideoDecoder, hint, mp4};
use media_webm::Demuxer;
use serde_json::json;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufReader, BufWriter, Cursor, Read, Write},
    path::{Component, Path, PathBuf},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const INPUT_LIMIT: u64 = 256 * 1024 * 1024;
const DEFAULT_MAX_OUTPUT_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const FRAME_MARGIN: u64 = 2;
const MAX_PROBE_RATE: i128 = 1000;
const MAX_PROBE_CANDIDATES: i128 = 64;

struct OutputBudget {
    limit: u64,
    used: u64,
}
impl OutputBudget {
    fn charge(&mut self, bytes: u64) -> Result<()> {
        self.used = self
            .used
            .checked_add(bytes)
            .filter(|n| *n <= self.limit)
            .ok_or("OUTPUT_LIMIT_EXCEEDED: total output byte cap")?;
        Ok(())
    }
}

pub fn run(probe: bool, mut args: impl Iterator<Item = OsString>) -> Result<u8> {
    let input = args.next().ok_or("expected input file")?;
    let flags: Vec<_> = args.collect();
    let mut args = flags.iter().cloned();
    let mut y4m = None;
    let mut framemd5 = None;
    let mut wav = None;
    let mut max_output_bytes = None;
    let mut json = false;
    while let Some(arg) = args.next() {
        if arg == "--json" {
            json = true;
            continue;
        }
        if probe {
            return Err("probe takes only one input".into());
        }
        if arg == "--y4m" && y4m.is_none() {
            y4m = Some(args.next().ok_or("missing Y4M path")?);
        } else if arg == "--framemd5" && framemd5.is_none() {
            framemd5 = Some(args.next().ok_or("missing framemd5 path")?);
        } else if arg == "--wav" && wav.is_none() {
            wav = Some(args.next().ok_or("missing WAV path")?);
        } else if arg == "--max-output-bytes" && max_output_bytes.is_none() {
            let value = args.next().ok_or("missing output byte cap")?;
            let limit: u64 = value
                .to_str()
                .ok_or("INVALID_OUTPUT_LIMIT")?
                .parse()
                .map_err(|_| "INVALID_OUTPUT_LIMIT: expected a positive integer")?;
            if limit == 0 {
                return Err("INVALID_OUTPUT_LIMIT: expected a positive integer".into());
            }
            max_output_bytes = Some(limit);
        } else {
            return Err(
                "usage: av decode INPUT [--y4m OUT.y4m] [--framemd5 OUT.txt] [--wav OUT.wav] [--max-output-bytes N]"
                    .into(),
            );
        }
    }
    let input_path = Path::new(&input);
    if probe && (input_path.is_dir() || input_path.extension().is_some_and(|ext| ext == "vfl")) {
        return print_probe(av::render::probe_vfl(input_path)?);
    }
    let decoded_command = |path: &Path, needs_video: bool| {
        let mut argv = vec![
            OsString::from("av"),
            OsString::from(if probe { "probe" } else { "decode" }),
            path.as_os_str().to_owned(),
        ];
        argv.extend(flags.iter().cloned());
        if !probe && needs_video && y4m.is_none() && framemd5.is_none() {
            argv.extend([
                OsString::from("--y4m"),
                input_path.with_extension("y4m").into_os_string(),
            ]);
        }
        crate::hint::command(argv)
    };
    let transcode = |reason| {
        crate::hint::refuse(
            reason,
            crate::hint::video(input_path, |path| decoded_command(path, true)),
        )
    };
    let mut file = File::open(&input)?;
    let mut bytes = Vec::new();
    (&mut file).take(12).read_to_end(&mut bytes)?;
    #[cfg(feature = "image-png")]
    {
        let mut prefix = bytes.clone();
        (&mut file).take(244).read_to_end(&mut prefix)?;
        if let Some(format) = crate::still::Format::sniff(&prefix) {
            if !probe {
                return crate::hint::refuse(
                    "decode takes audio or video. Use probe to inspect an image.",
                    crate::hint::command([
                        std::ffi::OsStr::new("av"),
                        std::ffi::OsStr::new("probe"),
                        &input,
                    ]),
                );
            }
            if !format.enabled() {
                return crate::hint::refuse(
                    format!("{} support is disabled in this av build", format.name()),
                    crate::hint::image(input_path, |path| decoded_command(path, false)),
                );
            }
            let picture = crate::still::decode(format, &crate::still::read(input_path)?)?;
            return print_probe(picture.probe(format));
        }
        use std::io::{Seek, SeekFrom};
        file.seek(SeekFrom::Start(bytes.len() as u64))?;
    }
    let container = Container::sniff(&bytes);
    let is_mp4 = container == Some(Container::Mp4);
    if probe && bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        return print_probe(probe_wav(Path::new(&input))?);
    }
    if !is_mp4 && audio_file::Source::sniff(&bytes) {
        let remaining = INPUT_LIMIT + 1 - bytes.len() as u64;
        file.take(remaining).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > INPUT_LIMIT {
            return Err("INPUT_LIMIT: audio input exceeds 256 MiB".into());
        }
        let source = match audio_file::Source::open(&bytes) {
            Err(error) if error.is::<audio_file::OggOpus>() => {
                let wav = Path::new(&input).with_extension("wav");
                return crate::hint::refuse(
                    error.to_string(),
                    format!(
                        "ffmpeg -i {} {}",
                        crate::hint::ffmpeg_path(input_path),
                        crate::hint::ffmpeg_path(&wav)
                    ),
                );
            }
            result => result?.ok_or("invalid audio input")?,
        };
        if y4m.is_some() || framemd5.is_some() {
            return wav_only(&input, wav.as_deref(), max_output_bytes, json);
        }
        if probe {
            return print_probe(source.probe()?);
        }
        let wav = wav.as_deref().map(Path::new);
        if let Some(wav) = wav
            && lexical_path(wav)? == lexical_path(Path::new(&input))?
        {
            return Err("OUTPUT_PATH_CONFLICT: input and output paths must differ".into());
        }
        return decode_audio(
            &source,
            wav,
            max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES),
        );
    }
    if container.is_none() {
        return transcode(hint::UNSUPPORTED_CONTAINER);
    }
    if probe && !is_mp4 {
        let remaining = INPUT_LIMIT + 1 - bytes.len() as u64;
        file.take(remaining).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > INPUT_LIMIT {
            return Err("INPUT_LIMIT: WebM input exceeds 256 MiB".into());
        }
        return probe_webm(&Demuxer::new(&bytes)?);
    }
    let mut source = if is_mp4 {
        let source = hint::mp4_rewrite(mp4::Source::open(&file), input_path, |path| {
            decoded_command(path, wav.is_none())
        })?;
        if source.has_hevc() {
            return transcode(crate::hint::HEVC);
        }
        if probe {
            return print_probe(probe_mp4(&source)?);
        }
        Source::Mp4(source)
    } else {
        Source::Webm(media_play::Source::from_reader(BufReader::new(file))?)
    };
    let audio_webm = if let Source::Webm(source) = &source {
        let facts = source.track_facts()?;
        facts.tracks.iter().all(|t| t.kind != 1) && facts.tracks.iter().any(|t| t.codec == "A_OPUS")
    } else {
        false
    };
    let audio_mp4 = matches!(&source, Source::Mp4(d) if d.is_audio_only());
    let wants_video = y4m.is_some() || framemd5.is_some();
    if (audio_webm || audio_mp4) && (wants_video || wav.is_none()) {
        if let Source::Mp4(source) = &source {
            let default_wav = input_path.with_extension("wav");
            hint::mp4_rewrite(source.check_audio_edits(), input_path, |path| {
                wav_command(
                    path.as_os_str(),
                    wav.as_deref().unwrap_or(default_wav.as_os_str()),
                    max_output_bytes,
                    json,
                )
            })?;
        }
        return wav_only(&input, wav.as_deref(), max_output_bytes, json);
    }
    if !wants_video && (!(is_mp4 || audio_webm) || wav.is_none()) {
        return crate::hint::refuse(
            "VIDEO_OUTPUT_REQUIRED: --y4m or --framemd5 is required",
            decoded_command(input_path, true),
        );
    }
    let edit_result = |result: Result<()>| -> Result<()> {
        hint::mp4_rewrite(result, input_path, |path| decoded_command(path, false))
    };
    let input_path = lexical_path(input_path)?;
    let paths: Vec<_> = [&y4m, &framemd5, &wav]
        .into_iter()
        .flatten()
        .map(|p| lexical_path(Path::new(p)))
        .collect::<io::Result<_>>()?;
    for (i, path) in paths.iter().enumerate() {
        if *path == input_path || paths[..i].contains(path) {
            return Err("OUTPUT_PATH_CONFLICT: input and output paths must differ".into());
        }
    }
    let (inferred_rate, frame_duration, max_frames) = if wants_video {
        match source.video_info() {
            Err(error) if error.is::<VideoInputError>() => {
                return transcode(hint::UNSUPPORTED_VIDEO);
            }
            other => other?,
        }
    } else {
        (None, None, 0)
    };
    let mut budget = OutputBudget {
        limit: max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES),
        used: 0,
    };
    let mut output = y4m
        .as_ref()
        .map(|p| Pending::new(Path::new(p)))
        .transpose()?;
    let mut md5_output = framemd5
        .as_ref()
        .map(|p| Pending::new(Path::new(p)))
        .transpose()?;
    let mut wav_output = wav
        .as_ref()
        .map(|path| Pending::new(Path::new(path)))
        .transpose()?;
    let mut video = output.as_mut().map(|p| BufWriter::new(&mut p.file));
    let mut hashes = md5_output.as_mut().map(|p| BufWriter::new(&mut p.file));
    let mut size = None;
    let mut frames = 0u64;
    let mut emit = |f: media_av1::DecodedFrame, budget: &mut OutputBudget| {
        (|| -> Result<()> {
            let next = frames.checked_add(1).ok_or("FRAME_COUNT_LIMIT_EXCEEDED")?;
            if next > max_frames {
                return Err("FRAME_COUNT_LIMIT_EXCEEDED: container duration and frame rate".into());
            }
            let frame_bytes = f
                .planes
                .iter()
                .try_fold(0u64, |n, p| n.checked_add(p.len() as u64))
                .ok_or("OUTPUT_LIMIT_EXCEEDED: frame size overflow")?;
            if video.is_some()
                && next
                    .checked_mul(frame_bytes)
                    .is_none_or(|n| n > budget.limit)
            {
                return Err("OUTPUT_LIMIT_EXCEEDED: frames times frame bytes".into());
            }
            let mut header = String::new();
            if size.is_none() {
                // VFR timing is preserved in per-frame XPTS tags (nanoseconds).
                let rate = header_rate(inferred_rate, frame_duration);
                header = format!(
                    "YUV4MPEG2 W{} H{} F{} Ip A1:1 C420jpeg\n",
                    f.width, f.height, rate
                );
                size = Some((f.width, f.height));
            }
            if size != Some((f.width, f.height)) {
                return Err("Y4M size changed".into());
            }
            let tag = format!("FRAME XPTS={}\n", f.timestamp_ns);
            if let Some(video) = &mut video {
                budget.charge(
                    frame_bytes
                        .checked_add((header.len() + tag.len()) as u64)
                        .ok_or("OUTPUT_LIMIT_EXCEEDED")?,
                )?;
                video.write_all(header.as_bytes())?;
                video.write_all(tag.as_bytes())?;
                for plane in &f.planes {
                    video.write_all(plane)?;
                }
            }
            if let Some(hashes) = &mut hashes {
                let mut text = String::new();
                if frames == 0 {
                    text = format!("#av-framemd5 v1 W{} H{} yuv420p\n", f.width, f.height);
                }
                let mut digest = Md5::new();
                for plane in &f.planes {
                    digest.update(plane);
                }
                text.push_str(&format!(
                    "{} {:x} {} {}\n",
                    frames,
                    digest.finalize(),
                    frame_bytes,
                    f.timestamp_ns
                ));
                budget.charge(text.len() as u64)?;
                hashes.write_all(text.as_bytes())?;
            }
            frames = next;
            Ok(())
        })()
    };
    if wants_video {
        edit_result(source.video(&mut budget, &mut emit))?;
        if frames == 0 {
            return Err("NO_VIDEO_FRAMES: stream emitted no video frames".into());
        }
    }
    if let Some(video) = &mut video {
        video.flush()?;
    }
    if let Some(hashes) = &mut hashes {
        hashes.flush()?;
    }
    drop(video);
    drop(hashes);
    if let Some(wav) = &mut wav_output {
        match &mut source {
            Source::Webm(source) => {
                let decoder = source.opus_decoder()?;
                source.rewind();
                write_webm_wav(&mut wav.file, &mut budget, decoder, |emit| {
                    while let Some(packet) = source.next_packet()? {
                        emit(packet.as_packet())?;
                    }
                    Ok(())
                })?;
            }
            Source::Mp4(source) => edit_result(write_mp4_wav(source, &mut wav.file, &mut budget))?,
        }
    }
    let receipt = serde_json::to_string(
        &json!({"published":true,"frames":frames,"output_bytes":budget.used,
            "framemd5":framemd5.is_some(), "framemd5_lines":if framemd5.is_some() { frames } else { 0 }}),
    )?;
    if let Some(output) = &mut output {
        output.publish()?;
    }
    if let Some(output) = &mut md5_output {
        output.publish()?;
    }
    if let Some(wav) = &mut wav_output {
        wav.publish()?;
    }
    if let Some(wav) = &mut wav_output {
        wav.commit();
    }
    if let Some(output) = &mut output {
        output.commit();
    }
    if let Some(output) = &mut md5_output {
        output.commit();
    }
    if let Err(e) = receipt_line(&receipt)
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        let _ =
            media_audio::cli::diagnostic(format_args!("published but receipt not written: {e}"));
        return Ok(4);
    }
    Ok(0)
}

fn decode_audio(source: &audio_file::Source<'_>, wav: Option<&Path>, limit: u64) -> Result<u8> {
    let mut budget = OutputBudget { limit, used: 0 };
    let spec = source.wav_spec();
    let stride = u64::from(spec.channels) * u64::from(spec.bits_per_sample / 8);
    if wav.is_some() {
        budget.limit = budget.limit.min(u64::from(u32::MAX) - 1);
        charge_wav_header(spec, &mut budget)?;
        if source
            .frames()
            .is_some_and(|frames| frames.saturating_mul(stride) > budget.limit - budget.used)
        {
            return Err("OUTPUT_LIMIT_EXCEEDED: WAV size".into());
        }
    }
    let mut pending = wav.map(Pending::new).transpose()?;
    let mut buffered = pending.as_mut().map(|p| BufWriter::new(&mut p.file));
    let mut writer = buffered
        .as_mut()
        .map(|w| hound::WavWriter::new(w, spec))
        .transpose()?;
    let mut samples = 0;
    let packets = source.decode(|block| {
        samples += block.frames();
        if let Some(writer) = &mut writer {
            budget.charge(block.frames() as u64 * stride)?;
            match block {
                Samples::Float(planes) => {
                    audio_file::interleave(planes, |v| Ok(writer.write_sample(v)?))?
                }
                Samples::Int(planes) => audio_file::interleave(planes, |v| {
                    Ok(writer.write_sample(v << source.wav_shift())?)
                })?,
            }
        }
        Ok(())
    })?;
    if let Some(writer) = writer.take() {
        writer.finalize()?;
    }
    drop(writer);
    if let Some(buffered) = &mut buffered {
        buffered.flush()?;
    }
    drop(buffered);
    if let Some(pending) = &mut pending {
        pending.publish()?;
        pending.commit();
    }
    let receipt = json!({"published":wav.is_some(),"frames":0,"output_bytes":budget.used,
        "framemd5":false,"framemd5_lines":0,"sample_count":samples,"packets":packets});
    if let Err(e) = receipt_line(&serde_json::to_string(&receipt)?)
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        let _ = media_audio::cli::diagnostic(format_args!("decode receipt not written: {e}"));
        return Ok(4);
    }
    Ok(0)
}

enum Source<'a> {
    Webm(media_play::Source),
    Mp4(mp4::Source<'a>),
}

impl Source<'_> {
    fn video_info(&mut self) -> Result<(Option<f64>, Option<u64>, u64)> {
        match self {
            Self::Mp4(source) => source.video_info(),
            Self::Webm(source) => {
                let facts = source.track_facts()?;
                let track = facts
                    .tracks
                    .iter()
                    .find(|t| t.codec == "V_AV1")
                    .ok_or(VideoInputError::NoAv1)?;
                let (number, default_ns) = (track.number, track.default_duration_ns);
                let (scale_ns, duration) = (facts.scale_ns, facts.duration);
                let mut timing = Vec::new();
                if default_ns == 0 {
                    // The Y4M header and frame ceiling depend on the complete
                    // timing series. Retain only the selected track's timing.
                    while let Some(packet) = source.next_packet()? {
                        if packet.track != number {
                            continue;
                        }
                        if timing.len() as u64 >= MAX_PICTURES {
                            return Err(media_webm::Error::Invalid("packet limit").into());
                        }
                        timing.push((packet.timestamp, packet.duration));
                    }
                    source.rewind();
                }
                video_timing(default_ns, scale_ns, duration, timing.iter().copied())
            }
        }
    }

    fn video(
        &mut self,
        budget: &mut OutputBudget,
        mut emit: impl FnMut(media_av1::DecodedFrame, &mut OutputBudget) -> Result<()>,
    ) -> Result<()> {
        match self {
            Self::Mp4(source) => {
                source.video(budget, |budget| Some(budget.limit - budget.used), emit)
            }
            Self::Webm(source) => {
                let mut decoder = source.video_decoder(4)?;
                let mut emit = |frame| emit(frame, budget);
                while let Some(packet) = source.next_packet()? {
                    decoder.submit(packet.as_packet(), &mut emit)?;
                }
                decoder.finish(emit)
            }
        }
    }
}

fn probe_webm(d: &Demuxer<'_>) -> Result<u8> {
    let mut tracks = Vec::new();
    for t in &d.tracks {
        tracks.push(json!({
            "number": t.number, "codec":t.codec, "width":t.width, "height":t.height,
            "fps": if t.kind == 1 { probe_video_rate(t.default_duration_ns, d.scale_ns,
                d.packets().iter().filter(|p| p.track == t.number)) } else { None },
            "sample_rate": t.sample_rate, "channels":t.channels,
            "packets": d.packets().iter().filter(|p| p.track == t.number).count()
        }));
    }
    let mut frames = 0;
    if let Some(t) = d.tracks.iter().find(|t| t.codec == "V_AV1") {
        let mut decoder = media_av1::Decoder::new(1, 500_000)?;
        for p in d.packets().iter().filter(|p| p.track == t.number) {
            decoder.submit(p.data, 0, |_| {
                frames += 1;
                Ok(())
            })?;
        }
        decoder.finish(|_| {
            frames += 1;
            Ok(())
        })?;
    }
    let duration = d.duration.map(|v| v * d.scale_ns as f64 / 1e9).or_else(|| {
        d.packets()
            .iter()
            .map(|p| {
                (p.timestamp as f64 + p.duration.unwrap_or(0) as f64) * d.scale_ns as f64 / 1e9
            })
            .reduce(f64::max)
    });
    let receipt = json!({"duration":duration, "tracks":tracks,
        "chapters":d.chapters.iter().map(|c| json!({"t":c.start_ns as f64 / 1e9,"title":c.title})).collect::<Vec<_>>(),
        "frames":frames, "packets":d.packets().len(),
        "keyframes":d.packets().iter().filter(|p| p.key_frame && d.tracks.iter().any(|t| t.number == p.track && t.kind == 1)).count(), "cues":d.cues.len()});
    print_probe(receipt)
}

fn print_probe(receipt: serde_json::Value) -> Result<u8> {
    match receipt_line(&serde_json::to_string(&receipt)?) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(0),
    }
}

fn probe_wav(path: &Path) -> Result<serde_json::Value> {
    // Reuse the audio reader's RIFF validation and supported sample formats.
    // In particular, never send RIFF lengths through the EBML parser.
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path)?;
    if file.metadata()?.len() > 256 * 1024 * 1024 {
        return Err("PROBE_INPUT_LIMIT: WAV input exceeds 256 MiB".into());
    }
    let audio = media_audio::Audio::read_wav(&mut file)?;
    file.seek(SeekFrom::Start(0))?;
    let spec = hound::WavReader::new(io::BufReader::new(file))?.spec();
    Ok(json!({
        "format": "RIFF WAV",
        "chapters": [],
        "duration": audio.frames() as f64 / f64::from(audio.rate()),
        "frames": audio.frames(),
        "tracks": [{"number": 1, "codec": if spec.sample_format == hound::SampleFormat::Float {
            format!("PCM_F{}LE", spec.bits_per_sample)
        } else { format!("PCM_S{}LE", spec.bits_per_sample) },
            "sample_rate": audio.rate(), "channels": audio.channels(),
            "bits_per_sample": spec.bits_per_sample}]
    }))
}

// Compare lexical aliases without resolving symlinks or requiring outputs to exist.
fn lexical_path(path: &Path) -> io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut normal = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other.as_os_str()),
        }
    }
    Ok(normal)
}

fn header_rate(rate: Option<f64>, duration: Option<u64>) -> String {
    if let Some(rate) = rate {
        if (rate - rate.round()).abs() < 0.00001 {
            return format!("{}:1", rate.round() as u64);
        }
        let numerator = (rate * 1001.0).round();
        if (rate - numerator / 1001.0).abs() < 0.00001 {
            return format!("{}:1001", numerator as u64);
        }
        // Exact uniform intervals and DefaultDuration need not be standard grids.
        return format!("1000000000:{}", (1e9 / rate).round() as u64);
    }
    format!(
        "1000000000:{}",
        duration.filter(|n| *n > 0).unwrap_or(1_000_000_000)
    )
}

fn wav_only(
    input: &std::ffi::OsStr,
    wav: Option<&std::ffi::OsStr>,
    limit: Option<u64>,
    json: bool,
) -> Result<u8> {
    let default_output = Path::new(input).with_extension("wav");
    let wav = wav.unwrap_or_else(|| default_output.as_os_str());
    crate::hint::refuse(hint::WAV_ONLY, wav_command(input, wav, limit, json))
}

fn wav_command(input: &OsStr, wav: &OsStr, limit: Option<u64>, json: bool) -> String {
    let mut argv = vec![
        "av".into(),
        "decode".into(),
        input.to_owned(),
        "--wav".into(),
        wav.to_owned(),
    ];
    if let Some(limit) = limit {
        argv.extend(["--max-output-bytes".into(), limit.to_string().into()]);
    }
    if json {
        argv.push("--json".into());
    }
    crate::hint::command(argv)
}

fn write_mp4_wav(
    source: &mp4::Source<'_>,
    output: &mut File,
    budget: &mut OutputBudget,
) -> Result<()> {
    let mut buffered = BufWriter::new(output);
    {
        let mut writer: Option<hound::WavWriter<&mut BufWriter<&mut File>>> = None;
        let mut slot = Some(&mut buffered);
        source.audio(
            &mut (budget, &mut writer),
            |plan, (budget, writer)| {
                let spec = hound::WavSpec {
                    channels: plan.channels.try_into()?,
                    sample_rate: plan.sample_rate,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                };
                charge_wav_header(spec, budget)?;
                let payload = (plan.audio_frames as u64)
                    .checked_add(plan.silence_frames as u64)
                    .and_then(|n| n.checked_mul(plan.channels as u64 * 4))
                    .filter(|bytes| *bytes <= u64::from(u32::MAX) - 128)
                    .ok_or("OUTPUT_LIMIT_EXCEEDED: float WAV size")?;
                budget.charge(payload)?;
                let mut wav_writer = hound::WavWriter::new(slot.take().expect("WAV output"), spec)?;
                for _ in 0..plan.silence_frames {
                    for _ in 0..plan.channels {
                        wav_writer.write_sample(0.0f32)?;
                    }
                }
                **writer = Some(wav_writer);
                Ok(())
            },
            |pcm, start, n, (_, writer)| {
                let wav_writer = writer.as_mut().expect("WAV writer initialized");
                for frame in start..start + n {
                    for plane in pcm {
                        wav_writer.write_sample(plane[frame])?;
                    }
                }
                Ok(())
            },
        )?;
        if let Some(wav_writer) = writer.take() {
            wav_writer.finalize()?;
        }
    }
    buffered.flush()?;
    Ok(())
}

fn probe_mp4(source: &mp4::Source<'_>) -> Result<serde_json::Value> {
    let movie = source.movie();
    let mut tracks = Vec::new();
    let mut frames = 0;
    let mut packets = 0;
    let mut keyframes = 0;
    for track in &movie.tracks {
        if !matches!(track.kind, TrackKind::Video | TrackKind::Audio) {
            continue;
        }
        let is_video = track.kind == TrackKind::Video;
        let samples = track.samples.len();
        packets += samples;
        if is_video {
            frames += samples;
            keyframes += track.samples.iter().filter(|sample| sample.is_sync).count();
        }
        let entry = track.entries.first();
        let codec = entry.map(|entry| match entry.codec {
            CodecConfig::Avc(_) => "V_MPEG4/ISO/AVC".into(),
            CodecConfig::Aac(_) => "A_AAC".into(),
            _ => String::from_utf8_lossy(&entry.format.0).into_owned(),
        });
        let audio = entry.and_then(|entry| entry.audio.as_ref());
        let sample_ticks: u64 = track.samples.iter().map(|s| u64::from(s.duration)).sum();
        let fps = (is_video && sample_ticks != 0 && track.timescale != 0)
            .then(|| samples as f64 * f64::from(track.timescale) / sample_ticks as f64);
        tracks.push(json!({
            "number": track.id, "codec": codec, "width": track.width, "height": track.height,
            "fps": fps, "sample_rate": audio.map(|a| a.sample_rate),
            "channels": audio.map(|a| a.channels), "packets": samples
        }));
    }
    let timescale = f64::from(movie.timescale);
    let chapters: Vec<_> = movie
        .read_chapters(source.file())?
        .iter()
        .map(|chapter| json!({"t": chapter.start as f64 / timescale, "title": chapter.title}))
        .collect();
    Ok(json!({
        "container": "mp4", "duration": movie.duration as f64 / timescale,
        "tracks": tracks, "chapters": chapters, "frames": frames,
        "packets": packets, "keyframes": keyframes, "cues": 0
    }))
}

fn receipt_line(receipt: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{receipt}").and_then(|()| out.flush())
}

type PacketTiming = (i64, Option<u64>);

fn video_timing(
    default_ns: u64,
    scale_ns: u64,
    duration: Option<f64>,
    packets: impl Iterator<Item = PacketTiming> + Clone,
) -> Result<(Option<f64>, Option<u64>, u64)> {
    let interval = video_duration(default_ns, scale_ns, packets.clone())?;
    let rate = rate_from_timing(default_ns, scale_ns, packets.clone(), || {});
    let limit = duration_frame_limit(default_ns, scale_ns, duration, interval, packets)?;
    Ok((rate, interval, limit))
}

fn duration_frame_limit(
    default_ns: u64,
    scale_ns: u64,
    duration: Option<f64>,
    interval: Option<u64>,
    packets: impl Iterator<Item = PacketTiming>,
) -> Result<u64> {
    if let (Some(duration), Some(interval)) = (duration, interval) {
        if default_ns == 0 {
            // A single packet delta does not establish the frame rate of VFR.
            // Only infer a count ceiling when every declared duration/delta agrees.
            let mut previous = None;
            for (timestamp, duration) in packets {
                if let Some(ticks) = duration {
                    let ns = ticks.checked_mul(scale_ns).ok_or("TIMESTAMP_OVERFLOW")?;
                    if ns != interval {
                        return Ok(MAX_PICTURES);
                    }
                }
                if let Some(last) = previous {
                    let ticks = timestamp.checked_sub(last).ok_or("TIMESTAMP_OVERFLOW")?;
                    let Ok(ticks) = u64::try_from(ticks) else {
                        return Ok(MAX_PICTURES);
                    };
                    let ns = ticks.checked_mul(scale_ns).ok_or("TIMESTAMP_OVERFLOW")?;
                    if ns != interval {
                        return Ok(MAX_PICTURES);
                    }
                }
                previous = Some(timestamp);
            }
        }
        let frames = (duration * scale_ns as f64 / interval as f64).ceil();
        if !frames.is_finite() {
            return Err("TIMESTAMP_OVERFLOW: container duration".into());
        }
        return Ok((frames as u64)
            .saturating_add(FRAME_MARGIN)
            .min(MAX_PICTURES));
    }
    // Without Segment Duration or a nominal frame interval there is no
    // independent duration/rate bound. The byte budget and 500k ceiling remain.
    Ok(MAX_PICTURES)
}

/// Probe timing only; Segment Duration and decoded frame count are independent.
/// DefaultDuration wins, then an exact uniform tick interval (>= 3 packets).
/// Otherwise test endpoint-plausible N Hz and N*1000/1001 Hz grids in the
/// inclusive 1..=1000 fps range. Preflight both windows before scanning any
/// grid: more than 64 candidate slots in total (before deduplication) gives
/// unknown. DefaultDuration and exact uniform timing need no candidate search
/// and retain their full range. With P container packets, work is O(C*P), C <= 64,
/// plus O(P) preflight passes, and O(1) extra space. P is already bounded by
/// Demuxer's 256 MiB input / 128 MiB index limits.
/// Test every remaining grid,
/// returning a rate only for one match. Fractional fps is returned as f64
/// (e.g. 30000/1001), not rounded to 29.97 or a neighbouring integer.
/// A grid needs residual spread strictly below one TimestampScale tick and
/// consistent block durations. Symmetric +/- half-tick rounding is deliberately
/// rejected at equality: conservative unknown, never a relaxed extra match.
///
/// Horizon: periods P and Q accumulate one tick T of relative drift after
/// ceil(T/abs(P-Q)) intervals. With unknown quantisation phase, a sufficient
/// phase-independent distinguishing horizon is ceil(2*T/abs(P-Q)) + 1 frames;
/// before that, enumerate both hypotheses rather than trusting the average.
/// For N vs N*1000/1001, abs(P-Q)=1e9/(1000*N) ns: at T=1 ms, 30 vs
/// 30000/1001 needs 61 frames for this bound. Actual grids can separate sooner.
fn probe_video_rate<'a>(
    default_ns: u64,
    scale_ns: u64,
    packets: impl Iterator<Item = &'a media_webm::Packet<'a>> + Clone,
) -> Option<f64> {
    probe_video_rate_with_work(default_ns, scale_ns, packets, || {})
}

// The observer lets tests assert the actual number of grid scans, independent
// of machine speed. The no-op production observer is optimised away.
fn probe_video_rate_with_work<'a>(
    default_ns: u64,
    scale_ns: u64,
    packets: impl Iterator<Item = &'a media_webm::Packet<'a>> + Clone,
    tested_candidate: impl FnMut(),
) -> Option<f64> {
    rate_from_timing(
        default_ns,
        scale_ns,
        packets.map(|p| (p.timestamp, p.duration)),
        tested_candidate,
    )
}

fn rate_from_timing(
    default_ns: u64,
    scale_ns: u64,
    packets: impl Iterator<Item = PacketTiming> + Clone,
    mut tested_candidate: impl FnMut(),
) -> Option<f64> {
    if default_ns > 0 {
        return Some(1e9 / default_ns as f64);
    }
    let count = packets.clone().count();
    if count < 3 || scale_ns == 0 {
        return None;
    }
    let first = packets.clone().next()?.0;
    let delta = i128::from(packets.clone().nth(1)?.0) - i128::from(first);
    if delta <= 0 {
        return None;
    }
    let mut uniform = true;
    let mut previous = first;
    for (i, (timestamp, _)) in packets.clone().enumerate() {
        if i > 0 && timestamp <= previous {
            return None;
        }
        previous = timestamp;
        uniform &= i128::from(timestamp) - i128::from(first) == i as i128 * delta;
    }
    if uniform {
        if packets
            .clone()
            .any(|(_, duration)| duration.is_some_and(|d| i128::from(d) != delta))
        {
            return None;
        }
        return Some(1e9 / delta.checked_mul(i128::from(scale_ns))? as f64);
    }

    let tick = i128::from(scale_ns);
    let span = (i128::from(previous) - i128::from(first)).checked_mul(tick)?;
    let mut windows = [(1, 1, 0, -1), (1000, 1001, 0, -1)];
    let mut candidates = 0;
    for (multiplier, denominator, lower, upper) in &mut windows {
        let period_numerator = 1_000_000_000 * *denominator;
        let elapsed = (count - 1) as i128 * period_numerator;
        // Endpoint residual must be strictly within one tick. These open
        // bounds enumerate every plausible N, not just the rounded mean.
        let lower_divisor = span.checked_add(tick)?.checked_mul(*multiplier)?;
        let upper_divisor = span.checked_sub(tick)?.checked_mul(*multiplier)?;
        // 1 <= N*multiplier/denominator <= MAX_PROBE_RATE, exactly.
        *lower = (elapsed / lower_divisor + 1).max((*denominator + *multiplier - 1) / *multiplier);
        *upper = ((elapsed - 1) / upper_divisor).min(MAX_PROBE_RATE * *denominator / *multiplier);
        candidates += (*upper - *lower + 1).max(0);
        if candidates > MAX_PROBE_CANDIDATES {
            return None;
        }
    }
    let mut matched = None;
    for (multiplier, denominator, lower, upper) in windows {
        let period_numerator = 1_000_000_000 * denominator;
        for n in lower..=upper {
            // 1001*k * 1000/1001 duplicates integer 1000*k, already tested.
            if denominator == 1001 && n % 1001 == 0 {
                continue;
            }
            tested_candidate();
            let numerator = n * multiplier;
            let quantum = tick.checked_mul(numerator)?;
            let (mut low, mut high) = (0, 0);
            let mut fits = true;
            for (i, (timestamp, duration)) in packets.clone().enumerate() {
                let elapsed = (i128::from(timestamp) - i128::from(first)).checked_mul(quantum)?;
                let residual = elapsed.checked_sub(i as i128 * period_numerator)?;
                low = low.min(residual);
                high = high.max(residual);
                if high.checked_sub(low)? >= quantum {
                    fits = false;
                    break;
                }
                if let Some(duration) = duration {
                    let residual = i128::from(duration).checked_mul(quantum)? - period_numerator;
                    if residual.checked_abs()? >= quantum {
                        fits = false;
                        break;
                    }
                }
            }
            if fits {
                if matched.is_some() {
                    return None;
                }
                matched = Some(numerator as f64 / denominator as f64);
            }
        }
    }
    matched
}

// Decode keeps its independent interval and duration/count ceiling.
fn video_duration(
    default_ns: u64,
    scale_ns: u64,
    packets: impl Iterator<Item = PacketTiming>,
) -> Result<Option<u64>> {
    if default_ns > 0 {
        return Ok(Some(default_ns));
    }
    let mut previous = None;
    for (timestamp, duration) in packets {
        if let Some(duration) = duration.filter(|n| *n > 0) {
            return Ok(Some(
                duration.checked_mul(scale_ns).ok_or("TIMESTAMP_OVERFLOW")?,
            ));
        }
        if let Some(last) = previous
            && timestamp > last
        {
            let delta = timestamp
                .checked_sub(last)
                .ok_or("TIMESTAMP_OVERFLOW: packet delta")?;
            let delta = delta
                .checked_abs()
                .ok_or("TIMESTAMP_OVERFLOW: packet delta")? as u64;
            return Ok(Some(
                delta.checked_mul(scale_ns).ok_or("TIMESTAMP_OVERFLOW")?,
            ));
        }
        previous = Some(timestamp);
    }
    Ok(None)
}

fn write_webm_wav(
    output: &mut File,
    budget: &mut OutputBudget,
    mut decoder: media_play::OpusDecoder,
    visit: impl FnOnce(&mut dyn FnMut(media_play::Packet<'_>) -> Result<()>) -> Result<()>,
) -> Result<()> {
    let spec = hound::WavSpec {
        channels: decoder.channels() as u16,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    charge_wav_header(spec, budget)?;
    let mut buffered = BufWriter::new(output);
    let mut writer = hound::WavWriter::new(&mut buffered, spec)?;
    visit(&mut |packet| {
        decoder.submit(packet, |samples| {
            budget.charge(
                (samples.len() as u64)
                    .checked_mul(4)
                    .ok_or("OUTPUT_LIMIT_EXCEEDED")?,
            )?;
            for sample in samples {
                writer.write_sample(*sample)?;
            }
            Ok(())
        })
    })?;
    writer.finalize()?;
    buffered.flush()?;
    Ok(())
}

fn charge_wav_header(spec: hound::WavSpec, budget: &mut OutputBudget) -> Result<()> {
    // Ask hound for its exact float-WAV header size, including extensions.
    let mut header = Cursor::new(Vec::new());
    hound::WavWriter::new(&mut header, spec)?.finalize()?;
    budget.charge(header.get_ref().len() as u64)
}

#[cfg(feature = "image-png")]
pub fn visit_video(
    path: &Path,
    mut emit: impl FnMut(media_av1::DecodedFrame) -> Result<()>,
) -> Result<()> {
    let mut file = File::open(path)?;
    let mut prefix = [0; 12];
    file.read_exact(&mut prefix)?;
    if &prefix[4..8] == b"ftyp" {
        if file.metadata()?.len() > INPUT_LIMIT {
            return Err("MP4 exceeds the 256 MiB input limit".into());
        }
        let source = mp4::Source::open(&file)?;
        if source.has_hevc() {
            return Err(VideoInputError::Hevc.into());
        }
        source.video_info()?;
        return source.video(
            &mut (),
            |_| Some(DEFAULT_MAX_OUTPUT_BYTES),
            |frame, _| emit(frame),
        );
    }
    if !prefix.starts_with(b"\x1a\x45\xdf\xa3") {
        return Err(VideoInputError::Container.into());
    }
    let mut bytes = prefix.to_vec();
    file.take(INPUT_LIMIT + 1 - prefix.len() as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > INPUT_LIMIT {
        return Err("INPUT_LIMIT: WebM input exceeds 256 MiB".into());
    }
    let demuxer = Demuxer::new(&bytes)?;
    let track = demuxer
        .tracks
        .iter()
        .find(|t| t.codec == "V_AV1")
        .ok_or(VideoInputError::NoAv1)?;
    let timing = demuxer
        .packets()
        .iter()
        .filter(|p| p.track == track.number)
        .map(|p| (p.timestamp, p.duration));
    let (_, _, limit) = video_timing(
        track.default_duration_ns,
        demuxer.scale_ns,
        demuxer.duration,
        timing,
    )?;
    let mut count = 0;
    let mut decoder = VideoDecoder::new(track.number, demuxer.scale_ns, 4)?;
    let mut emit = |frame| {
        count += 1;
        if count > limit {
            return Err("video frame limit exceeded".into());
        }
        emit(frame)
    };
    for packet in demuxer.packets() {
        decoder.submit(packet.clone(), &mut emit)?;
    }
    decoder.finish(emit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_opus::{Channels, Encoder as _, OpusEncoder};
    use std::{io::Cursor, process::Command};

    fn audio(d: &Demuxer<'_>, output: &mut File, budget: &mut OutputBudget) -> Result<()> {
        let track = d
            .tracks
            .iter()
            .find(|t| t.codec == "A_OPUS")
            .ok_or("no Opus track")?;
        let decoder = media_play::OpusDecoder::new(track.number, track.codec_private)?;
        write_webm_wav(output, budget, decoder, |emit| {
            for packet in d.packets() {
                emit(packet.clone())?;
            }
            Ok(())
        })
    }

    fn timing_packets(timestamps: &[i64], duration: Option<u64>) -> Vec<media_webm::Packet<'_>> {
        timestamps
            .iter()
            .map(|&timestamp| media_webm::Packet {
                track: 1,
                timestamp,
                key_frame: false,
                data: &[],
                duration,
                discard_padding_ns: 0,
            })
            .collect()
    }

    #[test]
    fn probe_cfr30_quantised_timestamps() {
        // Both truncating and rounding muxers; offset must not affect the rate.
        for rounding in [0, 15] {
            let timestamps: Vec<_> = (0..18_247)
                .map(|i| 700 + (i * 1000 + rounding) / 30)
                .collect();
            for duration in [None, Some(33)] {
                let packets = timing_packets(&timestamps, duration);
                assert_eq!(probe_video_rate(0, 1_000_000, packets.iter()), Some(30.0));
            }
        }
    }

    #[test]
    fn probe_declared_default_interval() {
        let packets = timing_packets(&[0], None);
        assert_eq!(
            probe_video_rate(40_000_000, 1_000_000, packets.iter()),
            Some(25.0)
        );
        assert_eq!(
            probe_video_rate(33_366_667, 1_000_000, packets.iter()),
            Some(1e9 / 33_366_667.0)
        );
    }

    #[test]
    fn probe_insufficient_or_irregular_timing_is_unknown() {
        for timestamps in [
            &[][..],
            &[0],
            &[0, 33],
            &[0, 33, 100, 133, 200],
            // Average is 30 fps, but the interior timestamp breaks the grid.
            &[0, 20, 80, 100],
            // Same 33/34 delta histogram as CFR30, with accumulated drift.
            &[0, 33, 66, 99, 133, 167, 200],
            &[0, 33, 33, 100],
            &[0, 67, 33, 100],
        ] {
            let packets = timing_packets(timestamps, None);
            assert_eq!(
                probe_video_rate(0, 1_000_000, packets.iter()),
                None,
                "{timestamps:?}"
            );
        }
        let packets = timing_packets(&[0, 40, 80, 120], Some(20));
        assert_eq!(probe_video_rate(0, 1_000_000, packets.iter()), None);
    }

    #[test]
    fn probe_exact_fractional_tick_interval() {
        let packets = timing_packets(
            &[0, 33, 66, 99, 132, 165, 198, 231, 264, 297, 330, 363, 396],
            Some(33),
        );
        assert_eq!(
            probe_video_rate(0, 1_000_000, packets.iter()),
            Some(1e9 / 33_000_000.0)
        );
    }

    #[test]
    fn probe_exact_short_interval_precedes_neighbouring_grids() {
        let packets = timing_packets(&[0, 33, 66], Some(33));
        assert_eq!(
            probe_video_rate(0, 1_000_000, packets.iter()),
            Some(1e9 / 33_000_000.0)
        );
    }

    #[test]
    fn probe_ambiguous_neighbours_are_unknown() {
        let packets = timing_packets(&[0, 17, 33], None);
        assert_eq!(probe_video_rate(0, 1_000_000, packets.iter()), None);
        let packets = timing_packets(
            &[0, 33, 66, 100, 133, 166, 200, 233, 266, 300, 333],
            Some(33),
        );
        assert_eq!(probe_video_rate(0, 1_000_000, packets.iter()), None);
        for rounding in [0, 15_000] {
            // Seven frames are ambiguous for either quantisation phase;
            // rounded timestamps can distinguish the grids sooner than floor.
            for (count, expected) in [(7, None), (301, Some(30_000.0 / 1001.0))] {
                let timestamps: Vec<_> = (0..count)
                    .map(|i| (i * 1_001_000 + rounding) / 30_000)
                    .collect();
                let packets = timing_packets(&timestamps, Some(33));
                assert_eq!(probe_video_rate(0, 1_000_000, packets.iter()), expected);
            }
        }
        let timestamps: Vec<_> = (0..301).map(|i| i * 1000 / 30).collect();
        let packets = timing_packets(&timestamps, None);
        assert_eq!(probe_video_rate(0, 1_000_000, packets.iter()), Some(30.0));
    }

    #[test]
    fn probe_symmetric_half_tick_rounding_is_conservatively_unknown() {
        // Ties to even creates both -0.5 and +0.5 tick residuals for 16 Hz.
        let timestamps: Vec<_> = (0..161)
            .map(|i| i / 4 * 250 + [0, 62, 125, 188][(i % 4) as usize])
            .collect();
        let packets = timing_packets(&timestamps, None);
        assert_eq!(probe_video_rate(0, 1_000_000, packets.iter()), None);
    }

    #[test]
    fn probe_candidate_search_has_a_preflight_budget() {
        for (scale, timestamps) in [
            // Formerly hundreds of millions of endpoint-plausible rates.
            (1, [0, 1, 3]),
            // Hundreds of candidates remain even inside the plausible range.
            (1, [0, 1_000_000, 3_000_000]),
            (1_000_000, [0, 1, 3]),
        ] {
            let packets = timing_packets(&timestamps, None);
            let mut tested = 0;
            assert_eq!(
                probe_video_rate_with_work(0, scale, packets.iter(), || tested += 1),
                None
            );
            assert_eq!(
                tested, 0,
                "over-budget/out-of-range input must not scan grids"
            );
        }
        let timestamps: Vec<_> = (0..301).map(|i| i * 1000 / 30).collect();
        let packets = timing_packets(&timestamps, None);
        let mut tested = 0;
        assert_eq!(
            probe_video_rate_with_work(0, 1_000_000, packets.iter(), || tested += 1),
            Some(30.0)
        );
        assert!(tested > 0 && tested <= MAX_PROBE_CANDIDATES);
    }

    fn ffmpeg_available() -> bool {
        if let Err(error) = Command::new("ffmpeg").arg("-version").output() {
            assert_ne!(
                std::env::var("MIX_TEST_REQUIRE_FFMPEG").as_deref(),
                Ok("1"),
                "ffmpeg oracle required by MIX_TEST_REQUIRE_FFMPEG=1: {error}"
            );
            eprintln!("ffmpeg oracle test skipped: {error}");
            return false;
        }
        true
    }

    fn ff(args: &[&str]) -> Vec<u8> {
        let o = Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        o.stdout
    }
    #[test]
    fn framemd5_dav1d_oracle_and_transactional_outputs() {
        if !ffmpeg_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("changing.webm");
        ff(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x48:rate=30",
            "-frames:v",
            "90",
            "-c:v",
            "libaom-av1",
            "-cpu-used",
            "8",
            input.to_str().unwrap(),
        ]);
        let y4m = dir.path().join("out.y4m");
        let hashes = dir.path().join("out.txt");
        let invoke = |flags: &[&str]| {
            run(
                false,
                std::iter::once(input.clone().into_os_string())
                    .chain(flags.iter().map(OsString::from)),
            )
        };
        assert!(
            invoke(&[])
                .unwrap_err()
                .to_string()
                .contains("VIDEO_OUTPUT_REQUIRED")
        );
        assert!(
            invoke(&[
                "--y4m",
                hashes.to_str().unwrap(),
                "--framemd5",
                hashes.to_str().unwrap()
            ])
            .unwrap_err()
            .to_string()
            .contains("OUTPUT_PATH_CONFLICT")
        );
        let h = hashes.to_str().unwrap();
        let y = y4m.to_str().unwrap();
        invoke(&["--y4m", y, "--framemd5", h]).unwrap();
        let text = std::fs::read_to_string(&hashes).unwrap();
        let encoded = std::fs::read(&input).unwrap();
        let demux = Demuxer::new(&encoded).unwrap();
        assert_eq!(text.lines().next(), Some("#av-framemd5 v1 W64 H48 yuv420p"));
        let ours: Vec<_> = text
            .lines()
            .skip(1)
            .enumerate()
            .map(|(i, l)| {
                let columns: Vec<_> = l.split_whitespace().collect();
                assert_eq!(columns.len(), 4);
                assert_eq!(columns[0], i.to_string());
                assert_eq!(columns[2], "4608");
                assert_eq!(
                    columns[3].parse::<i64>().unwrap(),
                    demux.packets()[i].timestamp * demux.scale_ns as i64
                );
                columns[1]
            })
            .collect();
        let oracle = ff(&[
            "-c:v",
            "libdav1d",
            "-i",
            input.to_str().unwrap(),
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-f",
            "framemd5",
            "-",
        ]);
        let oracle = String::from_utf8(oracle).unwrap();
        let reference: Vec<_> = oracle
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .map(|l| l.rsplit(',').next().unwrap().trim())
            .collect();
        assert_eq!(ours.len(), 90);
        assert!(ours.windows(2).any(|p| p[0] != p[1]));
        assert_eq!(ours, reference);
        let raw = std::fs::read(&y4m).unwrap();
        let mut at = raw.iter().position(|b| *b == b'\n').unwrap() + 1;
        assert!(std::str::from_utf8(&raw[..at]).unwrap().contains(" F30:1 "));
        for digest in &ours {
            at += raw[at..].iter().position(|b| *b == b'\n').unwrap() + 1;
            assert_eq!(*digest, format!("{:x}", Md5::digest(&raw[at..at + 4608])));
            at += 4608;
        }
        assert_eq!(at, raw.len());
        std::fs::remove_file(&y4m).unwrap();
        std::fs::remove_file(&hashes).unwrap();
        invoke(&["--framemd5", h, "--max-output-bytes", "10000"]).unwrap();
        assert_eq!(std::fs::read_to_string(&hashes).unwrap(), text);
        std::fs::remove_file(&hashes).unwrap();
        let wav = dir.path().join("out.wav");
        for flags in [
            vec!["--y4m", y, "--framemd5", h, "--max-output-bytes", "10000"],
            vec!["--framemd5", h, "--max-output-bytes", "100"],
            vec!["--y4m", y, "--framemd5", h, "--wav", wav.to_str().unwrap()],
        ] {
            assert!(invoke(&flags).is_err());
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn framemd5_odd_dimensions_dav1d_oracle() {
        if !ffmpeg_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("odd.webm");
        ff(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=33x17:rate=30,format=yuv420p",
            "-frames:v",
            "30",
            "-c:v",
            "libaom-av1",
            "-cpu-used",
            "8",
            input.to_str().unwrap(),
        ]);
        let hashes = dir.path().join("out.txt");
        run(
            false,
            [input.as_os_str(), "--framemd5".as_ref(), hashes.as_os_str()]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap();
        let text = std::fs::read_to_string(&hashes).unwrap();
        assert_eq!(text.lines().next(), Some("#av-framemd5 v1 W33 H17 yuv420p"));
        let ours: Vec<_> = text
            .lines()
            .skip(1)
            .map(|l| {
                let columns: Vec<_> = l.split_whitespace().collect();
                assert_eq!(columns[2], (33 * 17 + 2 * 17 * 9).to_string());
                columns[1]
            })
            .collect();
        let oracle = ff(&[
            "-c:v",
            "libdav1d",
            "-i",
            input.to_str().unwrap(),
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-f",
            "framemd5",
            "-",
        ]);
        let oracle = String::from_utf8(oracle).unwrap();
        let reference: Vec<_> = oracle
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .map(|l| l.rsplit(',').next().unwrap().trim())
            .collect();
        assert_eq!(ours.len(), 30);
        assert!(ours.windows(2).any(|p| p[0] != p[1]));
        assert_eq!(ours, reference);
    }

    #[test]
    fn unsupported_pixel_formats_have_named_transactional_refusals() {
        if !ffmpeg_available() {
            return;
        }
        for format in ["yuv420p10le", "yuv444p"] {
            let dir = tempfile::tempdir().unwrap();
            let input = dir.path().join("unsupported.webm");
            ff(&[
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc=size=32x32:rate=30,format={format}"),
                "-frames:v",
                "1",
                "-c:v",
                "libaom-av1",
                "-cpu-used",
                "8",
                input.to_str().unwrap(),
            ]);
            let hashes = dir.path().join("out.txt");
            let y4m = dir.path().join("out.y4m");
            let error = run(
                false,
                [
                    input.as_os_str(),
                    "--framemd5".as_ref(),
                    hashes.as_os_str(),
                    "--y4m".as_ref(),
                    y4m.as_os_str(),
                ]
                .into_iter()
                .map(OsString::from),
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("UNSUPPORTED_AV1_SEQUENCE"),
                "{format}: {error}"
            );
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn y4m_rate_grids_and_vfr_fallback() {
        assert_eq!(header_rate(Some(30.0), Some(33_000_000)), "30:1");
        assert_eq!(header_rate(Some(30000.0 / 1001.0), None), "30000:1001");
        assert_eq!(header_rate(Some(25.0), None), "25:1");
        assert_eq!(header_rate(None, Some(33_000_000)), "1000000000:33000000");
        assert_eq!(header_rate(None, Some(0)), "1000000000:1000000000");
        assert_eq!(header_rate(None, None), "1000000000:1000000000");
    }
    #[test]
    fn opus_sample_count_and_pcm_oracle() {
        if !ffmpeg_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        for channels in [Channels::Mono, Channels::Stereo] {
            let mut enc = OpusEncoder::new(channels, 96000).unwrap();
            let head = enc.head().clone();
            let mut w = media_webm::Writer::audio(
                Cursor::new(Vec::new()),
                media_webm::Opus {
                    channels: head.channels,
                    pre_skip: head.pre_skip,
                    input_sample_rate: 48000,
                },
            )
            .unwrap();
            for i in 0..10 {
                let pcm: Vec<_> = (0..960)
                    .flat_map(|j| {
                        let sample =
                            ((i * 960 + j) as f32 * std::f32::consts::TAU * 440.0 / 48000.0).sin()
                                * 0.1;
                        vec![sample; channels.count()]
                    })
                    .collect();
                let p = enc.encode(&pcm).unwrap();
                w.opus_packet(i * 20, &p.data, 0).unwrap();
            }
            if let Some(p) = enc.finish().unwrap() {
                w.opus_packet(200, &p.data, p.discard_padding).unwrap();
            }
            let own = w.finish().unwrap().into_inner();
            let path = dir.path().join("ff.webm");
            ff(&[
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=0.200354167",
                "-ac",
                &channels.count().to_string(),
                "-c:a",
                "libopus",
                path.to_str().unwrap(),
            ]);
            let foreign = std::fs::read(&path).unwrap();
            for (label, bytes) in [("own", own), ("ffmpeg", foreign)] {
                let input = dir.path().join("input.webm");
                std::fs::write(&input, &bytes).unwrap();
                let wav = dir.path().join("out.wav");
                audio(
                    &Demuxer::new(&bytes).unwrap(),
                    &mut File::create(&wav).unwrap(),
                    &mut OutputBudget {
                        limit: DEFAULT_MAX_OUTPUT_BYTES,
                        used: 0,
                    },
                )
                .unwrap();
                let ours: Vec<f32> = hound::WavReader::open(wav)
                    .unwrap()
                    .samples()
                    .map(|s| s.unwrap())
                    .collect();
                let reference = ff(&[
                    "-c:a",
                    "libopus",
                    "-i",
                    input.to_str().unwrap(),
                    "-f",
                    "f32le",
                    "-",
                ]);
                let reference: Vec<f32> = reference
                    .chunks_exact(4)
                    .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                    .collect();
                assert_eq!(ours.len(), reference.len(), "{label} sample count");
                let rms = (ours
                    .iter()
                    .zip(&reference)
                    .map(|(a, b)| f64::from(a - b).powi(2))
                    .sum::<f64>()
                    / ours.len() as f64)
                    .sqrt();
                assert!(rms <= 0.001, "{label} RMS {rms}");
                println!(
                    "OPUS {label} channels={} samples={} RMS_dBFS={:.2}",
                    channels.count(),
                    ours.len() / channels.count(),
                    20.0 * rms.log10()
                );
            }
        }
    }
}
