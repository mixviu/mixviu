// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Optimized post-capture re-encode via an ffmpeg subprocess.
//!
//! The live capture writes a near-lossless hardware-encoded temp (huge, instant,
//! smooth). The *optimized* output is a **software** CRF re-encode of that temp —
//! much smaller, but software CRF can't run live (libaom/SVT-AV1/x265 don't keep
//! up at 4K), so it runs here as a background `ffmpeg` job after recording stops.
//!
//! Fully decoupled from the render path: ffmpeg runs as a subprocess, a reader
//! thread parses its `-progress` stream into a 0–1 fraction, and the capture
//! state machine polls [`ReencodeJob::poll`] (non-blocking) to drive the save
//! dialog's progress bar. If anything fails the caller falls back to saving the
//! lossless temp (so a recording is never lost).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};

use slots::library::process::child::hygiene::command;
use slots::library::process::child::spawn as child_spawn;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;

use super::save::{SaveResult, partial_file_path, remove_saved_source, save_recording};

/// Optimized output codec → software encoder + container. Mirrors the user's
/// reference presets (AV1 via SVT-AV1, H.265/H.264 via x265/x264). `libx264`/
/// `libx265` may be absent on a stripped ffmpeg build (then the spawn fails and
/// the caller falls back / tries the next codec).
#[derive(Clone, Copy, Debug)]
pub enum OptimizedCodec {
    Av1,
    H265,
    H264,
}

impl OptimizedCodec {
    fn encode_args(self) -> &'static [&'static str] {
        match self {
            // SVT-AV1 is far faster than libaom at similar quality (~2× realtime
            // at 4K on a modern CPU). preset 8 / crf 32 = good size/quality.
            OptimizedCodec::Av1 => &[
                "-c:v",
                "libsvtav1",
                "-preset",
                "8",
                "-crf",
                "32",
                "-g",
                "120",
            ],
            OptimizedCodec::H265 => &["-c:v", "libx265", "-preset", "medium", "-crf", "28"],
            OptimizedCodec::H264 => &["-c:v", "libx264", "-preset", "medium", "-crf", "28"],
        }
    }

    /// Container extension. AV1 → webm (its natural container); H.26x → mp4.
    pub fn ext(self) -> &'static str {
        match self {
            OptimizedCodec::Av1 => "webm",
            OptimizedCodec::H265 | OptimizedCodec::H264 => "mp4",
        }
    }
}

/// Progress/terminal state of a running re-encode.
pub enum ReencodeStatus {
    /// Still encoding; `0.0..=1.0` (best-effort — may stay 0 if duration probing
    /// failed).
    Running(f32),
    /// Finished; the optimized file is at this path.
    Done(PathBuf),
    /// ffmpeg failed / produced nothing. Caller should fall back to the temp.
    Failed,
}

/// A background ffmpeg re-encode. Poll it (non-blocking) until `Done`/`Failed`.
pub struct ReencodeJob {
    child: Option<Child>,
    join: Option<JoinHandle<()>>,
    /// Progress as `out_time_us` scaled to 0..=1_000_000 (fixed-point), shared
    /// with the reader thread.
    progress_ppm: Arc<AtomicU32>,
    output: PathBuf,
    finished: bool,
}

impl ReencodeJob {
    /// Spawn an ffmpeg re-encode of `input` → `output` with `codec`'s preset.
    /// Returns `None` if ffmpeg can't be spawned (caller falls back).
    pub fn spawn(
        input: &Path,
        output: PathBuf,
        codec: OptimizedCodec,
        cfr: bool,
        format: &str,
        render_node: &str,
    ) -> Option<ReencodeJob> {
        let total_us = probe_duration_us(input).unwrap_or(0);

        let mut cmd = command("ffmpeg");
        cmd.args([
            "-y",
            "-loglevel",
            "error",
            "-nostats",
            "-progress",
            "pipe:1",
        ])
        .args(input_decode_args(input, render_node))
        .arg("-i")
        .arg(input)
        .args(codec.encode_args())
        .args(cfr_args(input, cfr))
        .args(["-f", format])
        .arg(&output)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

        let job =
            Self::start_with_progress(&mut cmd, output, total_us, std::thread::Builder::new())?;
        info!("reencode: started {codec:?} → {}", job.output.display());
        Some(job)
    }

    fn start_with_progress(
        cmd: &mut std::process::Command,
        output: PathBuf,
        total_us: i64,
        builder: std::thread::Builder,
    ) -> Option<Self> {
        // Start the reader first so a thread shortage cannot orphan ffmpeg.
        let (tx, rx) = std::sync::mpsc::channel::<std::process::ChildStdout>();
        let progress_ppm = Arc::new(AtomicU32::new(0));
        let shared = progress_ppm.clone();
        let read_progress = move || {
            let Ok(stdout) = rx.recv() else { return };
            // ffmpeg `-progress` emits `key=value` lines; `out_time_us=<n>`
            // marks how far in the input it has consumed.
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(v) = line.strip_prefix("out_time_us=")
                    && total_us > 0
                    && let Ok(us) = v.trim().parse::<i64>()
                {
                    let ppm = ((us.max(0) as i128 * 1_000_000) / total_us as i128)
                        .clamp(0, 1_000_000) as u32;
                    shared.store(ppm, Ordering::Relaxed);
                }
            }
        };
        let join = builder
            .name("viud-progress".into())
            .spawn(read_progress)
            .map_err(|e| warn!("reencode: cannot start progress reader ({e}), use lossless save"))
            .ok()?;
        let mut child = child_spawn::spawn_awaited(cmd)
            .map_err(|e| warn!("reencode: ffmpeg spawn failed: {e}"))
            .ok()?;
        if !child
            .stdout
            .take()
            .is_some_and(|stdout| tx.send(stdout).is_ok())
        {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        Some(ReencodeJob {
            child: Some(child),
            join: Some(join),
            progress_ppm,
            output,
            finished: false,
        })
    }

    /// Non-blocking progress / completion check. Drive this from the per-frame
    /// hook to update the save dialog's progress bar.
    pub fn poll(&mut self) -> ReencodeStatus {
        if self.finished {
            return ReencodeStatus::Failed;
        }
        let Some(child) = self.child.as_mut() else {
            return ReencodeStatus::Failed;
        };
        match child.try_wait() {
            Ok(None) => {
                let f = self.progress_ppm.load(Ordering::Relaxed) as f32 / 1_000_000.0;
                ReencodeStatus::Running(f)
            }
            Ok(Some(status)) => {
                self.finished = true;
                self.child = None;
                if let Some(j) = self.join.take() {
                    let _ = j.join();
                }
                let ok = status.success()
                    && std::fs::metadata(&self.output)
                        .map(|m| m.len() > 0)
                        .unwrap_or(false);
                if ok {
                    info!("reencode: done → {}", self.output.display());
                    ReencodeStatus::Done(std::mem::take(&mut self.output))
                } else {
                    warn!("reencode: ffmpeg failed (status={status:?})");
                    let _ = std::fs::remove_file(&self.output);
                    ReencodeStatus::Failed
                }
            }
            Err(e) => {
                warn!("reencode: try_wait error: {e}");
                self.finished = true;
                ReencodeStatus::Failed
            }
        }
    }

    /// Kill the job and return its partial output path for cleanup.
    pub fn cancel(mut self) -> PathBuf {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        let _ = std::fs::remove_file(&self.output);
        self.output
    }
}

/// Unique in-progress filename beside `target` ending in `.viud-encoding.tmp`. The real media
/// extension is withheld until the encode finishes (the file is renamed to
/// `target` on success), so a half-written file never looks like a playable one.
/// Because the name has no media extension, the muxer is forced with `-f`
/// ([`ffmpeg_format`]).
pub fn partial_path(target: &Path) -> PathBuf {
    partial_file_path(target, "encoding")
}

/// The ffmpeg muxer name to force for `target`'s extension (since the partial
/// output is written to a generic `.tmp` path ffmpeg can't infer the format from).
pub fn ffmpeg_format(target: &Path) -> &'static str {
    match target.extension().and_then(|e| e.to_str()) {
        Some("webm") => "webm",
        _ => "mp4",
    }
}

/// Auto-mode (`background_encoder="ffmpeg"`) background re-encode, fire-and-forget.
/// Encodes `temp` → a `.viud-encoding` partial next to `target`, then renames it to
/// `target` on success. On any failure, falls back to saving the lossless `temp`
/// as `target` (a recording is never lost). Returns immediately; runs on its own
/// thread, so no progress bar / state-machine polling is involved.
pub fn reencode_detached(
    temp: PathBuf,
    target: PathBuf,
    codec: OptimizedCodec,
    cfr: bool,
    render_node: String,
    complete: impl Fn(SaveResult) + Clone + Send + 'static,
) {
    let builder = std::thread::Builder::new();
    start_detached(temp, target, codec, cfr, render_node, builder, complete);
}

fn start_detached(
    temp: PathBuf,
    target: PathBuf,
    codec: OptimizedCodec,
    cfr: bool,
    render_node: String,
    builder: std::thread::Builder,
    complete: impl Fn(SaveResult) + Clone + Send + 'static,
) {
    let fallback = (temp.clone(), target.clone());
    let encode_complete = complete.clone();
    let encode = move || {
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let partial = partial_path(&target);
        let fmt = ffmpeg_format(&target);
        if run_blocking(&temp, &partial, codec, cfr, fmt, &render_node)
            && publish_reencode(&temp, &partial, &target).is_ok()
        {
            encode_complete(Ok(target));
        } else {
            let _ = std::fs::remove_file(&partial);
            warn!("reencode(auto) failed, saving the original recording");
            save_recording(temp, target, encode_complete);
        }
    };
    if let Err(e) = builder.name("viud-reencode".into()).spawn(encode) {
        warn!("Cannot start re-encode ({e}), saving the original recording");
        let (temp, target) = fallback;
        save_recording(temp, target, complete);
    }
}

fn publish_reencode(temp: &Path, partial: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::rename(partial, target)?;
    if let Err(error) = remove_saved_source(temp, target) {
        warn!("cannot remove original recording {}: {error}", temp.display());
    }
    Ok(())
}

#[test]
fn recording_save_detached_encode_keeps_its_own_target() {
    let root = partial_file_path(&std::env::temp_dir().join("recording"), "encode-test");
    std::fs::create_dir(&root).unwrap();
    let temp = root.join("original.mp4");
    std::fs::write(&temp, b"original").unwrap();
    let partial = partial_path(&temp);
    std::fs::write(&partial, b"encoded").unwrap();
    publish_reencode(&temp, &partial, &temp).unwrap();
    let saved = std::fs::read(&temp);
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(saved.unwrap(), b"encoded");
}

#[test]
fn recording_save_detached_encode_retires_a_distinct_hard_link() {
    let root = partial_file_path(&std::env::temp_dir().join("recording"), "encode-test");
    std::fs::create_dir(&root).unwrap();
    let temp = root.join("original.mp4");
    let target = root.join("target.mp4");
    std::fs::write(&temp, b"original").unwrap();
    std::fs::hard_link(&temp, &target).unwrap();
    let partial = partial_path(&target);
    std::fs::write(&partial, b"encoded").unwrap();
    publish_reencode(&temp, &partial, &target).unwrap();
    assert!(!temp.exists());
    assert_eq!(std::fs::read(&target).unwrap(), b"encoded");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn recording_save_encode_partial_is_left_for_cleanup_on_failure_or_cancel() {
    let root = partial_file_path(&std::env::temp_dir().join("recording"), "encode-test");
    std::fs::create_dir(&root).unwrap();
    for check_failure in [true, false] {
        let partial = partial_path(&root.join("target.mp4"));
        std::fs::write(&partial, b"part of a recording").unwrap();
        let mut cmd = command("false");
        cmd.stdout(Stdio::piped());
        let mut job = ReencodeJob::start_with_progress(
            &mut cmd,
            partial.clone(),
            0,
            std::thread::Builder::new(),
        )
        .unwrap();
        if check_failure {
            job.child.as_mut().unwrap().wait().unwrap();
            assert!(matches!(job.poll(), ReencodeStatus::Failed));
            assert!(partial.is_file());
        }
        assert_eq!(job.cancel(), partial);
        assert!(partial.is_file());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(target_pointer_width = "64")]
fn progress_thread_start_declines_job_before_child() {
    let builder = std::thread::Builder::new().stack_size(1 << 60);
    let mut cmd = command("true");
    cmd.stdout(Stdio::piped());
    assert!(ReencodeJob::start_with_progress(&mut cmd, PathBuf::new(), 0, builder).is_none());
}

#[test]
#[cfg(target_pointer_width = "64")]
fn detached_thread_start_saves_lossless() {
    let root = std::env::temp_dir().join(format!("viud-reencode-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let temp = root.join("input");
    let target = root.join("output");
    std::fs::write(&temp, b"original").unwrap();
    let builder = std::thread::Builder::new().stack_size(1 << 60);
    let codec = OptimizedCodec::H264;
    let (tx, rx) = std::sync::mpsc::channel();
    start_detached(
        temp,
        target.clone(),
        codec,
        false,
        String::new(),
        builder,
        move |result| {
            tx.send(result).unwrap();
        },
    );
    assert_eq!(
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .unwrap(),
        target
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    std::fs::remove_dir_all(root).unwrap();
}

/// Spawn ffmpeg and block until exit; `true` on success with non-empty output.
fn run_blocking(
    input: &Path,
    output: &Path,
    codec: OptimizedCodec,
    cfr: bool,
    format: &str,
    render_node: &str,
) -> bool {
    let mut cmd = command("ffmpeg");
    cmd.args(["-y", "-loglevel", "error"])
        .args(input_decode_args(input, render_node))
        .arg("-i")
        .arg(input)
        .args(codec.encode_args())
        .args(cfr_args(input, cfr))
        .args(["-f", format])
        .arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let status = child_spawn::status(&mut cmd);
    matches!(status, Ok(s) if s.success())
        && std::fs::metadata(output)
            .map(|m| m.len() > 0)
            .unwrap_or(false)
}

/// ffmpeg output options forcing constant frame rate at a snapped target rate
/// (empty when CFR isn't requested). `-fps_mode cfr -r N` re-times frames
/// (dup/drop) into a steady rate that VFR-averse editors/players accept.
fn cfr_args(input: &Path, cfr: bool) -> Vec<String> {
    if !cfr {
        return Vec::new();
    }
    let target = snap_fps(probe_avg_fps(input).unwrap_or(60.0));
    vec![
        "-fps_mode".into(),
        "cfr".into(),
        "-r".into(),
        target.to_string(),
    ]
}

/// Snap a measured average fps to the nearest standard rate when within ±5,
/// otherwise to the nearest multiple of 5 (so e.g. 57 → 60, 43 → 45).
fn snap_fps(avg: f64) -> u32 {
    const STD: [u32; 7] = [24, 25, 30, 50, 60, 90, 120];
    let (best, dist) = STD
        .iter()
        .map(|&s| (s, (avg - s as f64).abs()))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    if dist <= 5.0 {
        best
    } else {
        ((avg / 5.0).round() as u32).max(1) * 5
    }
}

/// Probe a file's average frame rate via `ffprobe`. `None` if unavailable.
fn probe_avg_fps(input: &Path) -> Option<f64> {
    let mut cmd = command("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=avg_frame_rate",
        "-of",
        "default=nw=1:nk=1",
    ])
    .arg(input);
    let out = child_spawn::output(&mut cmd).ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let (n, d) = s.trim().split_once('/')?;
    let n: f64 = n.trim().parse().ok()?;
    let d: f64 = d.trim().parse().ok()?;
    if d == 0.0 { None } else { Some(n / d) }
}

/// Decode-side input args for the re-encode. Some ffmpeg builds (notably
/// Fedora's `ffmpeg-free`) ship without patent-encumbered **software** decoders
/// (H.264/HEVC), so re-encoding a hardware-H.264/HEVC capture would fail at the
/// *decode* step with "Decoder not found". When the input's codec has no software
/// decoder available, fall back to **VAAPI hardware decode** (`-hwaccel vaapi`),
/// which decodes on the GPU driver and auto-downloads to system memory for the
/// software encoder. Empty (plain software decode) otherwise — notably AV1/VP9
/// captures, whose decoders are royalty-free and present everywhere. Best-effort:
/// if VAAPI also can't decode, ffmpeg errors and the caller saves the lossless temp.
fn input_decode_args(input: &Path, render_node: &str) -> Vec<String> {
    // Only the patent-encumbered codecs (H.264/HEVC) can be missing a *software*
    // decoder on a stripped ffmpeg. AV1/VP9/etc. (and thus the NVIDIA AV1 capture
    // path) always decode in software, so skip the probe entirely — the common
    // path stays a plain software re-encode with no added work.
    let Some(codec) = probe_codec_name(input) else {
        return Vec::new();
    };
    if !matches!(codec.as_str(), "h264" | "hevc" | "h265") || software_decoder_available(&codec) {
        return Vec::new();
    }
    info!("reencode: no software '{codec}' decoder — using VAAPI hwdecode for input");
    // Pin the same render node the capture/VAAPI encoder uses, so a dual-GPU box
    // (e.g. Intel iGPU + NVIDIA) decodes on the GPU that actually owns the frames
    // rather than ffmpeg's default pick.
    vec![
        "-hwaccel".into(),
        "vaapi".into(),
        "-hwaccel_device".into(),
        render_node.to_string(),
    ]
}

/// The input stream's codec name (e.g. `h264`, `hevc`, `av1`) via `ffprobe`.
fn probe_codec_name(input: &Path) -> Option<String> {
    let mut cmd = command("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=codec_name",
        "-of",
        "default=nw=1:nk=1",
    ])
    .arg(input);
    let out = child_spawn::output(&mut cmd).ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Whether the local ffmpeg has a software decoder for `codec`. Parses
/// `ffmpeg -decoders` (each row is `flags <name> <description>`, so the decoder
/// token is surrounded by spaces). Defaults to `true` if the probe itself fails
/// (can't tell → assume software decode and let ffmpeg try).
fn software_decoder_available(codec: &str) -> bool {
    let mut cmd = command("ffmpeg");
    cmd.args(["-hide_banner", "-decoders"]);
    let Ok(out) = child_spawn::output(&mut cmd) else {
        return true;
    };
    let needle = format!(" {codec} ");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.contains(&needle))
}

/// Probe a media file's duration in microseconds via `ffprobe`. `None` if
/// unavailable (progress then stays best-effort 0).
fn probe_duration_us(input: &Path) -> Option<i64> {
    let mut cmd = command("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "format=duration",
        "-of",
        "default=nw=1:nk=1",
    ])
    .arg(input);
    let out = child_spawn::output(&mut cmd).ok()?;
    let secs: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    Some((secs * 1_000_000.0) as i64)
}
