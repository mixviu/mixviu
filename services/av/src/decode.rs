use md5::{Digest, Md5};
use media_audio::pending::Pending;
#[cfg(test)]
use media_opus::Channels;
use media_webm::Demuxer;
use serde_json::json;
use std::{
    ffi::OsString,
    fs::File,
    io::{self, BufWriter, Cursor, Read, Write},
    path::{Component, Path, PathBuf},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const DEFAULT_MAX_OUTPUT_BYTES: u64 = 64 * 1024 * 1024 * 1024;
use media_av::timing::{duration_frame_limit, probe_video_rate, probe_video_rate_with_work, video_duration, MAX_PROBE_CANDIDATES};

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
    let input = args.next().ok_or("expected WebM input")?;
    let mut y4m = None;
    let mut framemd5 = None;
    let mut wav = None;
    let mut max_output_bytes = None;
    while let Some(arg) = args.next() {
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
                "usage: av decode FILE.webm [--y4m OUT.y4m] [--framemd5 OUT.txt] [--wav OUT.wav] [--max-output-bytes N]"
                    .into(),
            );
        }
    }
    if probe {
        let mut file = File::open(&input)?;
        let mut magic = [0; 12];
        let n = file.read(&mut magic)?;
        if n == 12 && &magic[..4] == b"RIFF" && &magic[8..] == b"WAVE" {
            let receipt = probe_wav(Path::new(&input))?;
            match receipt_line(&serde_json::to_string(&receipt)?) {
                Err(e) if e.kind() != io::ErrorKind::BrokenPipe => return Err(e.into()),
                _ => return Ok(0),
            }
        }
    }
    let mut session = media_av::Session::open(&input)?;
    let scan = session.scan_timing()?;
    let d = session.metadata()?;
    if probe {
        let mut tracks = Vec::new();
        for t in &d.tracks {
            tracks.push(json!({
                "number": t.number, "codec":t.codec, "width":t.width, "height":t.height,
                "fps": if t.kind == 1 { probe_video_rate(t.default_duration_ns, d.scale_ns,
                    scan.packets().iter().filter(|p| p.track == t.number)) } else { None },
                "sample_rate": t.sample_rate, "channels":t.channels,
                "packets": scan.packets().iter().filter(|p| p.track == t.number).count()
            }));
        }
        let duration = scan.duration.map(|v| v * d.scale_ns as f64 / 1e9).or_else(|| {
            scan.packets()
                .iter()
                .map(|p| {
                    (p.timestamp as f64 + p.duration.unwrap_or(0) as f64) * d.scale_ns as f64 / 1e9
                })
                .reduce(f64::max)
        });
        let cues = scan.cues;
        let keyframes = scan.packets().iter().filter(|p| p.key_frame && d.tracks.iter().any(|t| t.number == p.track && t.kind == 1)).count();
        drop(d);
        let mut frames = 0;
        while session.next_video()?.is_some() { frames += 1; }
        let receipt = json!({"duration":duration, "tracks":tracks,
            "frames":frames, "packets":scan.packets().len(),
            "keyframes":keyframes, "cues":cues});
        match receipt_line(&serde_json::to_string(&receipt)?) {
            Err(e) if e.kind() != io::ErrorKind::BrokenPipe => return Err(e.into()),
            _ => return Ok(0),
        }
    }
    if y4m.is_none() && framemd5.is_none() {
        return Err("VIDEO_OUTPUT_REQUIRED: --y4m or --framemd5 is required".into());
    }
    let input_path = lexical_path(Path::new(&input))?;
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
    let t = d
        .tracks
        .iter()
        .find(|t| t.codec == "V_AV1")
        .ok_or("no AV1 track")?;
    let frame_duration = video_duration(&scan, t)?;
    let max_frames = duration_frame_limit(&scan, t, frame_duration)?;
    let inferred_rate = probe_video_rate(
        t.default_duration_ns,
        d.scale_ns,
        scan.packets().iter().filter(|p| p.track == t.number),
    );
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
    drop(d);
    let mut size = None;
    let mut frames = 0u64;
    let mut emit = |f: media_av1::DecodedFrame| {
        let write = (|| -> Result<()> {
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
        })();
        write.map_err(|e| media_av1::Error(e.to_string()))
    };
    while let Some(frame) = session.next_video()? { emit(frame)?; }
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
        })();
        write.map_err(|e| media_av1::Error(e.to_string()))
    };
    for p in scan.packets().iter().filter(|p| p.track == t.number) {
        let ns = (p.timestamp as i128 * d.scale_ns as i128)
            .try_into()
            .map_err(|_| "TIMESTAMP_OVERFLOW")?;
        decoder.submit(p.data, ns, &mut emit)?;
    }
    decoder.finish(&mut emit)?;
    if frames == 0 {
        return Err("NO_VIDEO_FRAMES: AV1 stream emitted no video frames".into());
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
        audio_stream(&mut session, &mut wav.file, &mut budget)?;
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

fn receipt_line(receipt: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{receipt}").and_then(|()| out.flush())
}

fn write_audio(n: usize, mut next: impl FnMut() -> Result<Option<media_av::AudioBlock>>, output: &mut File, budget: &mut OutputBudget) -> Result<()> {
    let spec = hound::WavSpec {
        channels: n as u16,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    // Ask hound for its exact float-WAV header size, including extensions.
    let mut header = Cursor::new(Vec::new());
    hound::WavWriter::new(&mut header, spec)?.finalize()?;
    budget.charge(header.get_ref().len() as u64)?;
    let mut buffered = BufWriter::new(output);
    let mut writer = hound::WavWriter::new(&mut buffered, spec)?;
    while let Some(block) = next()? {
        budget.charge((block.pcm.len() as u64).checked_mul(4).ok_or("OUTPUT_LIMIT_EXCEEDED")?)?;
        for sample in block.pcm { writer.write_sample(sample)?; }
    }
    writer.finalize()?;
    buffered.flush()?;
    Ok(())
}

fn audio_stream(session: &mut media_av::Session, output: &mut File, budget: &mut OutputBudget) -> Result<()> {
    let m = session.metadata()?;
    let t = m.tracks.iter().find(|t| t.codec == "A_OPUS").ok_or("no Opus track")?;
    let n = media_av::AudioDecoder::new(t, m.scale_ns, 0, true)?.channels;
    drop(m);
    write_audio(n, || session.next_audio(), output, budget)
}
#[cfg(test)]
fn audio(d: &Demuxer<'_>, output: &mut File, budget: &mut OutputBudget) -> Result<()> {
    let t = d.tracks.iter().find(|t| t.codec == "A_OPUS").ok_or("no Opus track")?;
    let mut packets = d.packets().iter().filter(|p| p.track == t.number).peekable();
    let origin = packets.peek().map_or(0, |p| p.timestamp);
    let mut decoder = media_av::AudioDecoder::new(t, d.scale_ns, origin, true)?;
    write_audio(decoder.channels, || packets.next().map(|p| decoder.decode(p, d.scale_ns)).transpose(), output, budget)
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_opus::{Encoder as _, OpusEncoder};
    use std::{io::Cursor, process::Command};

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
        if Command::new("ffmpeg").arg("-version").output().is_err() {
            assert_ne!(std::env::var("MIX_TEST_REQUIRE_FFMPEG").as_deref(), Ok("1"));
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
