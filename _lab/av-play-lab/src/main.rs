// SPDX-License-Identifier: MIT OR Apache-2.0
//! Throwaway player helper lab for video playback measurements (never lands).

use media_play::{DecodedFrame, OpusDecoder, OwnedPacket, Source, VideoDecoder};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::env;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const SHM_MAGIC: u64 = 0x4156_504c_4159_4c42;
const HEADER_SIZE: usize = 4096;
const NUM_SLOTS: usize = 3;

const SLOT_FREE: u32 = 0;
const SLOT_WRITING: u32 = 1;
const SLOT_READY: u32 = 2;
const SLOT_READING: u32 = 3;

#[repr(C)]
struct SlotMeta {
    state: AtomicU32,
    width: AtomicU32,
    height: AtomicU32,
    _pad: u32,
    pts_ns: AtomicI64,
    bytes: AtomicU64,
    copy_in_ns: AtomicU64,
    frame_index: AtomicU64,
}

#[repr(C)]
struct ShmHeader {
    magic: AtomicU64,
    slot_stride: AtomicU64,
    width: AtomicU32,
    height: AtomicU32,
    rate: AtomicU32,
    _pad: u32,
    pos_ns: AtomicI64,
    pos_mono_ns: AtomicI64,
    pos_seq: AtomicU64,
    slots: [SlotMeta; NUM_SLOTS],
}

struct ShmRegion {
    ptr: *mut u8,
    len: usize,
    slot_stride: usize,
    path: PathBuf,
    unlink_on_drop: bool,
}

unsafe impl Send for ShmRegion {}
unsafe impl Sync for ShmRegion {}

impl ShmRegion {
    fn create(path: &Path, max_slot_bytes: usize) -> Result<Self, Box<dyn std::error::Error>> {
        let slot_stride = align_up(max_slot_bytes.max(4096), 4096);
        let len = HEADER_SIZE + NUM_SLOTS * slot_stride;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        file.set_len(len as u64)?;
        let ptr = mmap_file(&file, len)?;
        let region = Self {
            ptr,
            len,
            slot_stride,
            path: path.to_path_buf(),
            unlink_on_drop: true,
        };
        let hdr = region.header();
        hdr.magic.store(SHM_MAGIC, Ordering::Release);
        hdr.slot_stride.store(slot_stride as u64, Ordering::Release);
        for slot in &hdr.slots {
            slot.state.store(SLOT_FREE, Ordering::Release);
        }
        Ok(region)
    }

    fn open(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let len = file.metadata()?.len() as usize;
        if len < HEADER_SIZE {
            return Err("shm file smaller than header".into());
        }
        let ptr = mmap_file(&file, len)?;
        let mut region = Self {
            ptr,
            len,
            slot_stride: 0,
            path: path.to_path_buf(),
            unlink_on_drop: false,
        };
        let hdr = region.header();
        if hdr.magic.load(Ordering::Acquire) != SHM_MAGIC {
            return Err("bad shm magic".into());
        }
        let slot_stride = hdr.slot_stride.load(Ordering::Acquire) as usize;
        if HEADER_SIZE + NUM_SLOTS * slot_stride > len {
            return Err("shm file truncated".into());
        }
        region.slot_stride = slot_stride;
        Ok(region)
    }

    fn header(&self) -> &ShmHeader {
        // SAFETY: HEADER_SIZE >= size_of::<ShmHeader>() and ptr is page-aligned.
        unsafe { &*(self.ptr as *const ShmHeader) }
    }

    fn slot_slice(&self, idx: usize) -> &[u8] {
        assert!(idx < NUM_SLOTS);
        let offset = HEADER_SIZE + idx * self.slot_stride;
        // SAFETY: bounds checked on open/create; caller enforces slot state protocol.
        unsafe { std::slice::from_raw_parts(self.ptr.add(offset), self.slot_stride) }
    }

    #[allow(clippy::mut_from_ref)]
    unsafe fn slot_slice_mut(&self, idx: usize) -> &mut [u8] {
        assert!(idx < NUM_SLOTS);
        let offset = HEADER_SIZE + idx * self.slot_stride;
        unsafe { std::slice::from_raw_parts_mut(self.ptr.add(offset), self.slot_stride) }
    }

    fn update_position(&self, pos_ns: i64, mono_ns: i64, playing: bool) {
        let hdr = self.header();
        hdr.pos_seq.fetch_add(1, Ordering::AcqRel);
        hdr.pos_ns.store(pos_ns, Ordering::Release);
        hdr.pos_mono_ns.store(mono_ns, Ordering::Release);
        hdr.rate.store(u32::from(playing), Ordering::Release);
        hdr.pos_seq.fetch_add(1, Ordering::Release);
    }
}

impl Drop for ShmRegion {
    fn drop(&mut self) {
        // SAFETY: ptr/len came from successful mmap.
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
        }
        if self.unlink_on_drop {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn mmap_file(file: &File, len: usize) -> Result<*mut u8, Box<dyn std::error::Error>> {
    let ptr = unsafe {
        libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(format!("mmap failed: {}", std::io::Error::last_os_error()).into());
    }
    Ok(ptr.cast::<u8>())
}

fn align_up(v: usize, align: usize) -> usize {
    (v + align - 1) & !(align - 1)
}

fn mono_ns() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
}

#[derive(Clone, Copy, Debug)]
struct ProcStats {
    utime_s: f64,
    stime_s: f64,
    rss_kib: u64,
    hwm_kib: u64,
}

fn read_proc_stats() -> ProcStats {
    let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    let mut utime_s = 0.0;
    let mut stime_s = 0.0;
    if let Ok(stat) = std::fs::read_to_string("/proc/self/stat")
        && let Some(end_comm) = stat.rfind(')')
    {
        let fields: Vec<&str> = stat[end_comm + 2..].split_whitespace().collect();
        // After ") ", index 0 is state (field 3), utime is field 14 -> index 11, stime is field 15 -> index 12.
        if fields.len() > 12 {
            utime_s = fields[11].parse::<u64>().unwrap_or(0) as f64 / clk_tck;
            stime_s = fields[12].parse::<u64>().unwrap_or(0) as f64 / clk_tck;
        }
    }
    let mut rss_kib = 0;
    let mut hwm_kib = 0;
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                rss_kib = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("VmHWM:") {
                hwm_kib = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            }
        }
    }
    ProcStats {
        utime_s,
        stime_s,
        rss_kib,
        hwm_kib,
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("av-play-lab error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!(
            "usage:\n  av-play-lab probe <FILE.webm> [--decode-changes]\n  av-play-lab helper <FILE.webm> --shm <PATH> [--threads N] [--max-frame-delay N] [--gain F] [--clock-log PATH] [--no-sound]\n  av-play-lab viu <FILE.webm> [--play-secs S] [--seek-targets ms1,ms2,...] [--threads N] [--max-frame-delay N] [--gain F] [--clock-log PATH] [--no-sound] [--pause-test]"
        );
        std::process::exit(2);
    }
    match args[1].as_str() {
        "probe" => cmd_probe(&args[2..]),
        "helper" => cmd_helper(&args[2..]),
        "viu" => cmd_viu(&args[2..]),
        other => Err(format!("unknown subcommand: {other}").into()),
    }
}

fn cmd_probe(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut path: Option<String> = None;
    let mut decode_changes = false;
    let mut threads: u8 = 4;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--decode-changes" => decode_changes = true,
            "--threads" => {
                i += 1;
                threads = args.get(i).ok_or("--threads value")?.parse()?;
            }
            s if !s.starts_with("--") && path.is_none() => path = Some(s.to_string()),
            other => return Err(format!("unknown arg: {other}").into()),
        }
        i += 1;
    }
    let path = path.ok_or("probe: missing FILE.webm")?;
    let mut source = Source::open(&path)?;
    let cues = source.cues()?;
    let (scale_ns, duration_ms, video_track, audio_track, width, height, default_dur_ns, channels) = {
        let facts = source.track_facts()?;
        let v = facts
            .tracks
            .iter()
            .find(|t| t.codec == "V_AV1")
            .ok_or("no V_AV1 track")?;
        let a = facts.tracks.iter().find(|t| t.codec == "A_OPUS");
        let dur_ms = facts
            .duration
            .map(|d| d * facts.scale_ns as f64 / 1_000_000.0);
        (
            facts.scale_ns,
            dur_ms,
            v.number,
            a.map(|t| t.number),
            v.width,
            v.height,
            v.default_duration_ns,
            a.map(|t| t.channels).unwrap_or(0),
        )
    };

    let mut video_packets = 0u64;
    let mut audio_packets = 0u64;
    let mut keyframes: Vec<(u64, f64)> = Vec::new();
    let mut prev_v_ns: Option<i64> = None;
    let mut gaps: Vec<(f64, f64, f64)> = Vec::new(); // (gap_ms, from_ms, to_ms)
    let mut last_v_ns = 0i64;
    let mut last_a_ns = 0i64;

    let mut vdec = if decode_changes {
        Some(source.video_decoder(threads)?)
    } else {
        None
    };
    let mut prev_frame: Option<Arc<DecodedFrame>> = None;
    let mut changed_count = 0u64;
    let mut unchanged_count = 0u64;
    let mut hold_runs: Vec<(f64, f64, u64)> = Vec::new(); // (start_ms, end_ms, unchanged_frames)
    let mut cur_hold_start_ms: Option<f64> = None;
    let mut cur_hold_last_ms = 0.0f64;
    let mut cur_hold_len = 0u64;

    while let Some(pkt) = source.next_packet()? {
        let ts_ns = pkt.timestamp * scale_ns as i64;
        if pkt.track == video_track {
            let ts_ms = ts_ns as f64 / 1_000_000.0;
            if pkt.key_frame {
                keyframes.push((video_packets, ts_ms));
            }
            if let Some(prev) = prev_v_ns {
                let gap_ms = (ts_ns - prev) as f64 / 1_000_000.0;
                if gap_ms > 40.0 {
                    gaps.push((gap_ms, prev as f64 / 1_000_000.0, ts_ms));
                }
            }
            prev_v_ns = Some(ts_ns);
            last_v_ns = ts_ns;
            video_packets += 1;

            if let Some(dec) = &mut vdec {
                dec.submit_changes(pkt.as_packet(), &mut prev_frame, |pts_ns, changed| {
                    let p_ms = pts_ns as f64 / 1_000_000.0;
                    if changed.is_some() {
                        changed_count += 1;
                        if let Some(start) = cur_hold_start_ms.take() {
                            if cur_hold_len >= 15 {
                                hold_runs.push((start, cur_hold_last_ms, cur_hold_len));
                            }
                            cur_hold_len = 0;
                        }
                    } else {
                        unchanged_count += 1;
                        if cur_hold_start_ms.is_none() {
                            cur_hold_start_ms = Some(p_ms);
                        }
                        cur_hold_last_ms = p_ms;
                        cur_hold_len += 1;
                    }
                    Ok(())
                })?;
            }
        } else if Some(pkt.track) == audio_track {
            audio_packets += 1;
            last_a_ns = ts_ns;
        }
    }
    if let Some(dec) = &mut vdec {
        dec.finish_changes(&mut prev_frame, |pts_ns, changed| {
            let p_ms = pts_ns as f64 / 1_000_000.0;
            if changed.is_some() {
                changed_count += 1;
                if let Some(start) = cur_hold_start_ms.take() {
                    if cur_hold_len >= 15 {
                        hold_runs.push((start, cur_hold_last_ms, cur_hold_len));
                    }
                    cur_hold_len = 0;
                }
            } else {
                unchanged_count += 1;
                if cur_hold_start_ms.is_none() {
                    cur_hold_start_ms = Some(p_ms);
                }
                cur_hold_last_ms = p_ms;
                cur_hold_len += 1;
            }
            Ok(())
        })?;
        if let Some(start) = cur_hold_start_ms.take()
            && cur_hold_len >= 15
        {
            hold_runs.push((start, cur_hold_last_ms, cur_hold_len));
        }
    }
    gaps.sort_by(|a, b| b.0.total_cmp(&a.0));
    hold_runs.sort_by(|a, b| b.2.cmp(&a.2));

    let out = json!({
        "file": path,
        "width": width,
        "height": height,
        "scale_ns": scale_ns,
        "default_duration_ns": default_dur_ns,
        "duration_ms": duration_ms,
        "audio_channels": channels,
        "video_packets": video_packets,
        "audio_packets": audio_packets,
        "last_video_ms": last_v_ns as f64 / 1_000_000.0,
        "last_audio_ms": last_a_ns as f64 / 1_000_000.0,
        "cues_ms": cues.iter().map(|(ns, _)| *ns as f64 / 1_000_000.0).collect::<Vec<_>>(),
        "keyframes": keyframes.iter().map(|(idx, ms)| json!({"packet_index": idx, "ms": ms})).collect::<Vec<_>>(),
        "packet_gaps_over_40ms": gaps.iter().take(15).map(|(g, a, b)| json!({"gap_ms": g, "from_ms": a, "to_ms": b})).collect::<Vec<_>>(),
        "decoded_changes": if decode_changes {
            json!({
                "changed": changed_count,
                "unchanged": unchanged_count,
                "top_hold_runs": hold_runs.iter().take(15).map(|(s, e, n)| json!({"start_ms": s, "end_ms": e, "duration_ms": e - s, "unchanged_frames": n})).collect::<Vec<_>>(),
            })
        } else {
            Value::Null
        }
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

enum Control {
    Play,
    Pause,
    Seek { target_ms: f64, mode: SeekMode },
    Gain(f32),
    Quit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SeekMode {
    Auto,
    Exact,
    Keyframe,
}

struct DecodedPic {
    pts_ns: i64,
    frame: Option<Arc<DecodedFrame>>,
}

struct HelperOpts {
    file: PathBuf,
    shm: PathBuf,
    threads: u8,
    max_frame_delay: u8,
    gain: f32,
    clock_log: Option<PathBuf>,
    no_sound: bool,
}

fn parse_helper_opts(args: &[String]) -> Result<HelperOpts, Box<dyn std::error::Error>> {
    let mut file: Option<PathBuf> = None;
    let mut shm: Option<PathBuf> = None;
    let mut threads: u8 = 4;
    let mut max_frame_delay: u8 = 1;
    let mut gain: f32 = 0.05;
    let mut clock_log: Option<PathBuf> = None;
    let mut no_sound = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--shm" => {
                i += 1;
                shm = Some(PathBuf::from(args.get(i).ok_or("--shm value")?));
            }
            "--threads" => {
                i += 1;
                threads = args.get(i).ok_or("--threads value")?.parse()?;
            }
            "--max-frame-delay" => {
                i += 1;
                max_frame_delay = args.get(i).ok_or("--max-frame-delay value")?.parse()?;
            }
            "--gain" => {
                i += 1;
                gain = args.get(i).ok_or("--gain value")?.parse()?;
            }
            "--clock-log" => {
                i += 1;
                clock_log = Some(PathBuf::from(args.get(i).ok_or("--clock-log value")?));
            }
            "--no-sound" => no_sound = true,
            s if !s.starts_with("--") && file.is_none() => file = Some(PathBuf::from(s)),
            other => return Err(format!("unknown helper arg: {other}").into()),
        }
        i += 1;
    }
    Ok(HelperOpts {
        file: file.ok_or("helper: missing FILE.webm")?,
        shm: shm.ok_or("helper: missing --shm PATH")?,
        threads,
        max_frame_delay,
        gain: gain.clamp(0.0, 1.0),
        clock_log,
        no_sound,
    })
}

fn emit_json(v: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn write_frame_to_shm(
    shm: &ShmRegion,
    frame: &DecodedFrame,
    pts_ns: i64,
    frame_index: u64,
) -> Option<(usize, u64, usize)> {
    let hdr = shm.header();
    let y_len = frame.planes[0].len();
    let u_len = frame.planes[1].len();
    let v_len = frame.planes[2].len();
    let total = y_len + u_len + v_len;
    if total > shm.slot_stride {
        return None;
    }
    for s in 0..NUM_SLOTS {
        if hdr.slots[s]
            .state
            .compare_exchange(
                SLOT_FREE,
                SLOT_WRITING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            let t0 = Instant::now();
            // SAFETY: we hold exclusive SLOT_WRITING ownership of slot s.
            let dst = unsafe { shm.slot_slice_mut(s) };
            dst[..y_len].copy_from_slice(&frame.planes[0]);
            dst[y_len..y_len + u_len].copy_from_slice(&frame.planes[1]);
            dst[y_len + u_len..total].copy_from_slice(&frame.planes[2]);
            let copy_ns = t0.elapsed().as_nanos() as u64;
            hdr.slots[s]
                .width
                .store(frame.width as u32, Ordering::Relaxed);
            hdr.slots[s]
                .height
                .store(frame.height as u32, Ordering::Relaxed);
            hdr.slots[s].pts_ns.store(pts_ns, Ordering::Relaxed);
            hdr.slots[s].bytes.store(total as u64, Ordering::Relaxed);
            hdr.slots[s]
                .copy_in_ns
                .store(copy_ns, Ordering::Relaxed);
            hdr.slots[s]
                .frame_index
                .store(frame_index, Ordering::Relaxed);
            hdr.slots[s].state.store(SLOT_READY, Ordering::Release);
            return Some((s, copy_ns, total));
        }
    }
    None
}

fn cmd_helper(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let start_wall = Instant::now();
    let opts = parse_helper_opts(args)?;
    let shm = Arc::new(ShmRegion::open(&opts.shm)?);
    let mut source = Source::open(&opts.file)?;

    let (
        scale_ns,
        duration_ns,
        video_track,
        audio_track,
        width,
        height,
        frame_period_ns,
        audio_channels,
        video_codec_private,
        audio_codec_private,
    ) = {
        let facts = source.track_facts()?;
        let v = facts
            .tracks
            .iter()
            .find(|t| t.codec == "V_AV1")
            .ok_or("no V_AV1 track")?;
        let a = facts.tracks.iter().find(|t| t.codec == "A_OPUS");
        let dur_ns = facts
            .duration
            .map(|d| (d * facts.scale_ns as f64) as i64)
            .unwrap_or(0);
        let period = if v.default_duration_ns > 0 {
            v.default_duration_ns as i64
        } else {
            33_333_333
        };
        let v_obus = v.codec_private.get(4..).unwrap_or(&[]).to_vec();
        let a_priv = a.map(|t| t.codec_private.to_vec()).unwrap_or_default();
        (
            facts.scale_ns,
            dur_ns,
            v.number,
            a.map(|t| t.number),
            v.width as u32,
            v.height as u32,
            period,
            a.map(|t| t.channels as usize).unwrap_or(0),
            v_obus,
            a_priv,
        )
    };
    shm.header().width.store(width, Ordering::Release);
    shm.header().height.store(height, Ordering::Release);

    // Spawn stdin reader thread; `release <slot>` frees the shm slot immediately.
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<Control>();
    let shm_for_stdin = shm.clone();
    thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else {
                break;
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.split_whitespace();
            match parts.next() {
                Some("release") => {
                    if let Some(s) = parts.next().and_then(|v| v.parse::<usize>().ok())
                        && s < NUM_SLOTS
                    {
                        shm_for_stdin.header().slots[s]
                            .state
                            .store(SLOT_FREE, Ordering::Release);
                    }
                }
                Some("play") => {
                    let _ = ctrl_tx.send(Control::Play);
                }
                Some("pause") => {
                    let _ = ctrl_tx.send(Control::Pause);
                }
                Some("seek") => {
                    if let Some(ms) = parts.next().and_then(|v| v.parse::<f64>().ok()) {
                        let mode = match parts.next() {
                            Some("keyframe") => SeekMode::Keyframe,
                            Some("exact") => SeekMode::Exact,
                            _ => SeekMode::Auto,
                        };
                        let _ = ctrl_tx.send(Control::Seek {
                            target_ms: ms,
                            mode,
                        });
                    }
                }
                Some("gain") => {
                    if let Some(g) = parts.next().and_then(|v| v.parse::<f32>().ok()) {
                        let _ = ctrl_tx.send(Control::Gain(g.clamp(0.0, 1.0)));
                    }
                }
                Some("quit") | Some("close") => {
                    let _ = ctrl_tx.send(Control::Quit);
                    break;
                }
                _ => {}
            }
        }
        // Standard input closed: end the helper (ruling 1).
        let _ = ctrl_tx.send(Control::Quit);
    });

    // Open media-out if audio track exists and PipeWire is reachable.
    let mut sound_status = "none";
    let mut audio_out: Option<media_out::Output> = None;
    let mut opus: Option<OpusDecoder> = None;
    if let Some(a_track) = audio_track
        && !opts.no_sound
    {
        let probe_t0 = Instant::now();
        let reachable = media_out::reachable();
        let probe_ms = probe_t0.elapsed().as_secs_f64() * 1000.0;
        if !reachable {
            sound_status = "unavailable";
            emit_json(&json!({
                "event": "sound",
                "status": "unavailable",
                "probe_ms": probe_ms,
                "reason": "PipeWire socket unreachable"
            }));
        } else {
            let open_t0 = Instant::now();
            // 500 ms ring buffer (24,000 frames at 48 kHz) to absorb 256 ms PipeWire buffers.
            match media_out::Output::open(48_000, audio_channels, 24_000) {
                Ok(out) => {
                    let open_ms = open_t0.elapsed().as_secs_f64() * 1000.0;
                    sound_status = "ok";
                    audio_out = Some(out);
                    opus = Some(OpusDecoder::new(a_track, &audio_codec_private)?);
                    emit_json(&json!({
                        "event": "sound",
                        "status": "ok",
                        "probe_ms": probe_ms,
                        "open_ms": open_ms
                    }));
                }
                Err(e) => {
                    sound_status = "unavailable";
                    emit_json(&json!({
                        "event": "sound",
                        "status": "unavailable",
                        "probe_ms": probe_ms,
                        "reason": e.to_string()
                    }));
                }
            }
        }
    } else {
        emit_json(&json!({"event": "sound", "status": "none"}));
    }

    let mut clock_log = match &opts.clock_log {
        Some(p) => {
            let mut w = BufWriter::new(File::create(p)?);
            writeln!(
                w,
                "wall_ms,mono_ns,clock_pos_ms,audio_pos_now_ms,drift_vs_wall_ms,pos_frames,epoch,epoch_origin,latency_frames,pw_ts_ns,mono_minus_pw_ms,underrun_frames,valid"
            )?;
            Some(w)
        }
        None => None,
    };

    let mut vdec = VideoDecoder::new_with_delay(
        video_track,
        scale_ns,
        opts.threads,
        opts.max_frame_delay,
    )?;
    let mut prev_frame: Option<Arc<DecodedFrame>> = None;
    let mut video_q: VecDeque<OwnedPacket> = VecDeque::new();
    let mut audio_q: VecDeque<OwnedPacket> = VecDeque::new();
    let mut decoded_q: VecDeque<DecodedPic> = VecDeque::new();
    let mut pcm_q: VecDeque<f32> = VecDeque::new();
    let mut source_eof = false;
    let mut decoder_finished = false;

    let mut target_gain = opts.gain;
    let mut current_gain = opts.gain;

    // Demux + decode first picture before emitting `ready`.
    while decoded_q.is_empty() && !decoder_finished {
        if video_q.is_empty() && !source_eof {
            match source.next_packet()? {
                Some(pkt) => {
                    if pkt.track == video_track {
                        video_q.push_back(pkt);
                    } else if Some(pkt.track) == audio_track && audio_out.is_some() {
                        audio_q.push_back(pkt);
                    }
                }
                None => source_eof = true,
            }
        }
        if let Some(pkt) = video_q.pop_front() {
            vdec.submit_changes(pkt.as_packet(), &mut prev_frame, |pts_ns, frame| {
                decoded_q.push_back(DecodedPic { pts_ns, frame });
                Ok(())
            })?;
        } else if source_eof && !decoder_finished {
            vdec.finish_changes(&mut prev_frame, |pts_ns, frame| {
                decoded_q.push_back(DecodedPic { pts_ns, frame });
                Ok(())
            })?;
            decoder_finished = true;
        }
    }

    emit_json(&json!({
        "event": "ready",
        "width": width,
        "height": height,
        "duration_ms": duration_ns as f64 / 1_000_000.0,
        "has_sound": audio_track.is_some(),
        "sound": sound_status,
        "threads": opts.threads,
        "max_frame_delay": opts.max_frame_delay,
        "gain": target_gain,
    }));

    // Playback state and counters.
    let mut playing = false;
    let mut anchor_pos_ns: i64 = 0;
    let mut anchor_mono_ns: i64 = mono_ns();
    let mut play_wall_start: Option<Instant> = None;
    let mut play_start_pos_ns: i64 = 0;
    let mut last_shm_pos_ns: i64 = i64::MIN;

    let mut current_epoch: u64 = 0;
    let mut epoch_target_ns: i64 = 0;
    let mut clock_seeded = false;
    let mut last_pw_ts_ns: i64 = 0;
    let mut last_pw_change = Instant::now();
    let mut audio_lost = false;
    let mut last_log_instant = Instant::now();

    let mut frames_presented = 0u64;
    let mut frames_written_shm = 0u64;
    let mut frames_unchanged = 0u64;
    let mut frames_late_16ms = 0u64;
    let mut frames_late_33ms = 0u64;
    let mut frames_dropped_late = 0u64;
    let mut frames_dropped_no_slot = 0u64;
    let mut stalls_500ms = 0u64;
    let mut max_late_ms = 0.0f64;
    let mut clock_readings = 0u64;
    let mut clock_jumps = 0u64;
    let mut pw_intervals_over_250ms = 0u64;
    let mut pw_intervals_ns: Vec<u64> = Vec::new();
    let mut max_drift_vs_wall_ms = 0.0f64;
    let mut final_drift_vs_wall_ms = 0.0f64;
    let mut first_valid_clock_ms: Option<f64> = None;
    let mut frame_index = 0u64;

    let apply_gain = |samples: &[f32], cur: &mut f32, target: f32, ch: usize, out: &mut VecDeque<f32>| {
        // 10 ms linear ramp at 48 kHz = 480 frames.
        let step = 1.0f32 / 480.0;
        for frame in samples.chunks_exact(ch) {
            if (*cur - target).abs() <= step {
                *cur = target;
            } else if *cur < target {
                *cur += step;
            } else {
                *cur -= step;
            }
            for &s in frame {
                out.push_back(s * *cur);
            }
        }
    };

    let pump_audio = |source: &mut Source,
                      source_eof: &mut bool,
                      video_q: &mut VecDeque<OwnedPacket>,
                      audio_q: &mut VecDeque<OwnedPacket>,
                      pcm_q: &mut VecDeque<f32>,
                      opus: &mut Option<OpusDecoder>,
                      audio_out: &mut Option<media_out::Output>,
                      cur_gain: &mut f32,
                      tgt_gain: f32,
                      audio_lost: &mut bool|
     -> Result<usize, Box<dyn std::error::Error>> {
        let (Some(out), Some(op)) = (audio_out.as_mut(), opus.as_mut()) else {
            return Ok(0);
        };
        if *audio_lost {
            return Ok(0);
        }
        let ch = op.channels();
        let mut total_written = 0usize;
        let mut buf = Vec::new();
        loop {
            while pcm_q.len() < ch * 2048 {
                if audio_q.is_empty() && !*source_eof {
                    // Don't demux indefinitely if audio track ended early.
                    let mut guard = 0;
                    while audio_q.is_empty() && !*source_eof && guard < 128 {
                        guard += 1;
                        match source.next_packet()? {
                            Some(pkt) => {
                                if pkt.track == video_track {
                                    video_q.push_back(pkt);
                                } else if Some(pkt.track) == audio_track {
                                    audio_q.push_back(pkt);
                                }
                            }
                            None => *source_eof = true,
                        }
                    }
                }
                let Some(pkt) = audio_q.pop_front() else {
                    break;
                };
                op.submit(pkt.as_packet(), |samples| {
                    apply_gain(samples, cur_gain, tgt_gain, ch, pcm_q);
                    Ok(())
                })?;
            }
            if pcm_q.is_empty() {
                break;
            }
            buf.clear();
            let take = pcm_q.len().min(ch * 2048);
            buf.extend(pcm_q.iter().take(take).copied());
            match out.write(&buf) {
                Ok(0) => break,
                Ok(frames) => {
                    pcm_q.drain(..frames * ch);
                    total_written += frames;
                }
                Err(e) => {
                    *audio_lost = true;
                    emit_json(&json!({"event": "sound", "status": "lost", "reason": e.to_string()}));
                    break;
                }
            }
        }
        Ok(total_written)
    };

    'main: loop {
        // 1. Drain control commands.
        while let Ok(cmd) = ctrl_rx.try_recv() {
            match cmd {
                Control::Quit => break 'main,
                Control::Gain(g) => target_gain = g,
                Control::Pause => {
                    if playing {
                        let now = mono_ns();
                        anchor_pos_ns += now - anchor_mono_ns;
                        anchor_mono_ns = now;
                        playing = false;
                        if let Some(out) = audio_out.as_mut()
                            && !audio_lost
                        {
                            let _ = out.pause();
                        }
                        shm.update_position(anchor_pos_ns, now, false);
                        emit_json(&json!({
                            "event": "state",
                            "state": "paused",
                            "pos_ms": anchor_pos_ns as f64 / 1_000_000.0
                        }));
                    }
                }
                Control::Play => {
                    if !playing {
                        if let Some(out) = audio_out.as_mut()
                            && !audio_lost
                        {
                            // Prefill at least 200 ms (ring capacity is 300 ms).
                            let _ = pump_audio(
                                &mut source,
                                &mut source_eof,
                                &mut video_q,
                                &mut audio_q,
                                &mut pcm_q,
                                &mut opus,
                                &mut audio_out,
                                &mut current_gain,
                                target_gain,
                                &mut audio_lost,
                            )?;
                            if let Some(out) = audio_out.as_mut()
                                && !audio_lost
                            {
                                out.resume()?;
                                let wait_t0 = Instant::now();
                                // Hold first picture until first valid reading (ruling 4).
                                while wait_t0.elapsed() < Duration::from_millis(1000) {
                                    let c = out.clock();
                                    if c.valid && c.epoch == current_epoch {
                                        let now = mono_ns();
                                        let heard = c.position_frames.saturating_sub(c.epoch_origin);
                                        let audio_pos = epoch_target_ns
                                            + (heard as i128 * 1_000_000_000 / 48_000) as i64
                                            + (now - c.timestamp_ns);
                                        anchor_pos_ns = audio_pos;
                                        anchor_mono_ns = now;
                                        clock_seeded = true;
                                        last_pw_ts_ns = c.timestamp_ns;
                                        last_pw_change = Instant::now();
                                        first_valid_clock_ms =
                                            Some(wait_t0.elapsed().as_secs_f64() * 1000.0);
                                        break;
                                    }
                                    thread::sleep(Duration::from_millis(2));
                                }
                            }
                        } else {
                            let now = mono_ns();
                            anchor_mono_ns = now;
                        }
                        playing = true;
                        play_wall_start = Some(Instant::now());
                        play_start_pos_ns = anchor_pos_ns;
                        shm.update_position(anchor_pos_ns, anchor_mono_ns, true);
                        emit_json(&json!({
                            "event": "state",
                            "state": "playing",
                            "pos_ms": anchor_pos_ns as f64 / 1_000_000.0,
                            "first_valid_clock_ms": first_valid_clock_ms
                        }));
                    }
                }
                Control::Seek { target_ms, mode } => {
                    let seek_t0 = Instant::now();
                    let target_ns = (target_ms.max(0.0) * 1_000_000.0) as u64;
                    let was_playing = playing;
                    playing = false;
                    if let Some(out) = audio_out.as_mut()
                        && !audio_lost
                    {
                        let _ = out.flush();
                        current_epoch = out.clock().epoch;
                    }
                    video_q.clear();
                    audio_q.clear();
                    decoded_q.clear();
                    pcm_q.clear();
                    source_eof = false;
                    decoder_finished = false;
                    clock_seeded = false;
                    prev_frame = None;

                    let cue_ns = source.seek_keyframe(target_ns)?;
                    let seek_index_ms = seek_t0.elapsed().as_secs_f64() * 1000.0;
                    vdec = VideoDecoder::new_with_delay(
                        video_track,
                        scale_ns,
                        opts.threads,
                        opts.max_frame_delay,
                    )?;
                    if cue_ns.is_some_and(|ns| ns > 0) && !video_codec_private.is_empty() {
                        vdec.configure(&video_codec_private)?;
                    }
                    if let Some(a_track) = audio_track
                        && audio_out.is_some()
                    {
                        opus = Some(OpusDecoder::new(a_track, &audio_codec_private)?);
                    }

                    struct SeekAcc {
                        first_pic_ms: Option<f64>,
                        first_pic_pts_ms: Option<f64>,
                        first_pic_shm_written: bool,
                        last_pic_pts_ns: Option<i64>,
                        last_changed_frame: Option<Arc<DecodedFrame>>,
                        last_changed_pts_ns: Option<i64>,
                        frames_decoded: u64,
                    }
                    let mut acc = SeekAcc {
                        first_pic_ms: None,
                        first_pic_pts_ms: None,
                        first_pic_shm_written: false,
                        last_pic_pts_ns: None,
                        last_changed_frame: None,
                        last_changed_pts_ns: None,
                        frames_decoded: 0,
                    };
                    let mut seek_packets_fed = 0u64;
                    let mut seek_audio_pkts: VecDeque<OwnedPacket> = VecDeque::new();
                    let mut needed_finish = false;
                    let mut exact_hit = true;
                    let mut stashed_future_video: Option<OwnedPacket> = None;

                    let on_seek_frame = |acc: &mut SeekAcc,
                                         frame_index: &mut u64,
                                         pts_ns: i64,
                                         frame: Option<Arc<DecodedFrame>>|
                     -> media_play::Result<()> {
                        acc.frames_decoded += 1;
                        if acc.first_pic_ms.is_none() {
                            acc.first_pic_ms = Some(seek_t0.elapsed().as_secs_f64() * 1000.0);
                            acc.first_pic_pts_ms = Some(pts_ns as f64 / 1_000_000.0);
                            if let Some(f) = &frame
                                && let Some((slot, copy_ns, bytes)) =
                                    write_frame_to_shm(&shm, f, pts_ns, *frame_index)
                            {
                                *frame_index += 1;
                                acc.first_pic_shm_written = true;
                                emit_json(&json!({
                                    "event": "frame",
                                    "kind": "seek_keyframe",
                                    "slot": slot,
                                    "pts_ms": pts_ns as f64 / 1_000_000.0,
                                    "copy_in_ns": copy_ns,
                                    "bytes": bytes
                                }));
                            }
                        }
                        if pts_ns <= target_ns as i64 {
                            acc.last_pic_pts_ns = Some(pts_ns);
                            if let Some(f) = frame {
                                acc.last_changed_frame = Some(f);
                                acc.last_changed_pts_ns = Some(pts_ns);
                            }
                        }
                        Ok(())
                    };

                    loop {
                        let Some(pkt) = source.next_packet()? else {
                            source_eof = true;
                            break;
                        };
                        let pkt_ns = pkt.timestamp * scale_ns as i64;
                        if Some(pkt.track) == audio_track && audio_out.is_some() {
                            if pkt_ns <= target_ns as i64 {
                                seek_audio_pkts.push_back(pkt);
                                // Keep last ~500 ms of audio packets for Opus preroll.
                                while seek_audio_pkts.len() > 30 {
                                    seek_audio_pkts.pop_front();
                                }
                            } else {
                                audio_q.push_back(pkt);
                            }
                            continue;
                        }
                        if pkt.track != video_track {
                            continue;
                        }
                        if pkt_ns > target_ns as i64 {
                            stashed_future_video = Some(pkt);
                            break;
                        }
                        seek_packets_fed += 1;
                        vdec.submit_changes(pkt.as_packet(), &mut prev_frame, |pts, f| {
                            on_seek_frame(&mut acc, &mut frame_index, pts, f)
                        })?;
                        if mode == SeekMode::Keyframe && acc.first_pic_ms.is_some() {
                            exact_hit = false;
                            break;
                        }
                        if mode == SeekMode::Auto
                            && acc.first_pic_ms.is_some()
                            && seek_t0.elapsed() > Duration::from_secs(4)
                        {
                            exact_hit = false;
                            break;
                        }
                    }

                    // Drain buffered pictures if delay != 1 or EOF or keyframe mode didn't emit yet.
                    if opts.max_frame_delay != 1 || source_eof || acc.last_pic_pts_ns.is_none() {
                        needed_finish = true;
                        vdec.finish_changes(&mut prev_frame, |pts, f| {
                            on_seek_frame(&mut acc, &mut frame_index, pts, f)
                        })?;
                        decoder_finished = true;
                    }
                    if let Some(pkt) = stashed_future_video {
                        video_q.push_back(pkt);
                    }

                    // Write exact picture to shm if its pixels differ from the keyframe.
                    let exact_pts_ms = acc
                        .last_pic_pts_ns
                        .map(|n| n as f64 / 1_000_000.0)
                        .or(acc.first_pic_pts_ms);
                    if let Some(f) = acc.last_changed_frame.take() {
                        let changed_ms = acc.last_changed_pts_ns.map(|n| n as f64 / 1_000_000.0);
                        let same_as_kf =
                            acc.first_pic_shm_written && acc.first_pic_pts_ms == changed_ms;
                        if !same_as_kf
                            && let Some((slot, copy_ns, bytes)) = write_frame_to_shm(
                                &shm,
                                &f,
                                acc.last_pic_pts_ns.unwrap_or(0),
                                frame_index,
                            )
                        {
                            frame_index += 1;
                            emit_json(&json!({
                                "event": "frame",
                                "kind": "seek_exact",
                                "slot": slot,
                                "pts_ms": exact_pts_ms.unwrap_or(0.0),
                                "copy_in_ns": copy_ns,
                                "bytes": bytes
                            }));
                        }
                    }
                    let first_pic_ms = acc.first_pic_ms;
                    let first_pic_pts_ms = acc.first_pic_pts_ms;
                    let seek_frames_decoded = acc.frames_decoded;

                    // Audio preroll after seek (ruling 5).
                    let mut preroll_ms = 0.0f64;
                    if let Some(op) = opus.as_mut() {
                        let ch = op.channels();
                        let mut first_pkt_ns: Option<i64> = None;
                        let mut decoded_samples = 0usize;
                        for pkt in seek_audio_pkts.drain(..) {
                            let pkt_ns = pkt.timestamp * scale_ns as i64;
                            if first_pkt_ns.is_none() {
                                first_pkt_ns = Some(pkt_ns);
                            }
                            op.submit(pkt.as_packet(), |samples| {
                                let start_ns = first_pkt_ns.unwrap_or(pkt_ns)
                                    + (decoded_samples as i128 * 1_000_000_000 / 48_000) as i64;
                                let frames = samples.len() / ch;
                                decoded_samples += frames;
                                let end_ns = start_ns
                                    + (frames as i128 * 1_000_000_000 / 48_000) as i64;
                                if end_ns > target_ns as i64 {
                                    let drop_frames = if start_ns < target_ns as i64 {
                                        (((target_ns as i64 - start_ns) as i128 * 48_000)
                                            / 1_000_000_000)
                                            as usize
                                    } else {
                                        0
                                    }
                                    .min(frames);
                                    let keep = &samples[drop_frames * ch..];
                                    apply_gain(
                                        keep,
                                        &mut current_gain,
                                        target_gain,
                                        ch,
                                        &mut pcm_q,
                                    );
                                }
                                Ok(())
                            })?;
                        }
                        if let Some(first_ns) = first_pkt_ns {
                            preroll_ms =
                                ((target_ns as i64 - first_ns).max(0) as f64) / 1_000_000.0;
                            if preroll_ms < 80.0 {
                                // 20 ms fade-in over first 960 frames.
                                let fade_frames = 960usize.min(pcm_q.len() / ch);
                                for f in 0..fade_frames {
                                    let ramp = f as f32 / 960.0;
                                    for c in 0..ch {
                                        pcm_q[f * ch + c] *= ramp;
                                    }
                                }
                            }
                        }
                    }

                    let exact_total_ms = seek_t0.elapsed().as_secs_f64() * 1000.0;
                    let landed_ns = if exact_hit {
                        target_ns as i64
                    } else {
                        cue_ns.unwrap_or(0) as i64
                    };
                    anchor_pos_ns = landed_ns;
                    anchor_mono_ns = mono_ns();
                    epoch_target_ns = landed_ns;
                    shm.update_position(anchor_pos_ns, anchor_mono_ns, false);

                    emit_json(&json!({
                        "event": "seeked",
                        "target_ms": target_ms,
                        "cue_ms": cue_ns.map(|n| n as f64 / 1_000_000.0),
                        "exact": exact_hit,
                        "seek_index_ms": seek_index_ms,
                        "first_picture_ms": first_pic_ms,
                        "first_picture_pts_ms": first_pic_pts_ms,
                        "exact_picture_ms": exact_total_ms,
                        "exact_picture_pts_ms": exact_pts_ms,
                        "frames_decoded": seek_frames_decoded,
                        "packets_fed": seek_packets_fed,
                        "needed_finish": needed_finish,
                        "preroll_ms": preroll_ms,
                        "threads": opts.threads,
                        "max_frame_delay": opts.max_frame_delay
                    }));

                    if was_playing {
                        playing = true;
                        if let Some(out) = audio_out.as_mut()
                            && !audio_lost
                        {
                            let _ = pump_audio(
                                &mut source,
                                &mut source_eof,
                                &mut video_q,
                                &mut audio_q,
                                &mut pcm_q,
                                &mut opus,
                                &mut audio_out,
                                &mut current_gain,
                                target_gain,
                                &mut audio_lost,
                            )?;
                            if let Some(out) = audio_out.as_mut() {
                                let _ = out.resume();
                            }
                        }
                    }
                }
            }
        }

        if !playing {
            thread::sleep(Duration::from_millis(2));
            continue;
        }

        // 2. Keep audio ring topped up.
        let _ = pump_audio(
            &mut source,
            &mut source_eof,
            &mut video_q,
            &mut audio_q,
            &mut pcm_q,
            &mut opus,
            &mut audio_out,
            &mut current_gain,
            target_gain,
            &mut audio_lost,
        )?;

        // 3. Update clock from media-out and log.
        let now = mono_ns();
        let mut cur_pos_ns = anchor_pos_ns + (now - anchor_mono_ns);
        if let Some(out) = audio_out.as_ref()
            && !audio_lost
        {
            let c = out.clock();
            if c.valid && c.epoch == current_epoch {
                let heard = c.position_frames.saturating_sub(c.epoch_origin);
                let audio_pos_at_ts =
                    epoch_target_ns + (heard as i128 * 1_000_000_000 / 48_000) as i64;
                let audio_pos_now = audio_pos_at_ts + (now - c.timestamp_ns);
                let wall_elapsed_ms = play_wall_start
                    .map(|s| s.elapsed().as_secs_f64() * 1000.0)
                    .unwrap_or(0.0);
                let wall_expected_ms =
                    play_start_pos_ns as f64 / 1_000_000.0 + wall_elapsed_ms;

                if c.timestamp_ns != last_pw_ts_ns {
                    if last_pw_ts_ns > 0 && c.timestamp_ns > last_pw_ts_ns {
                        let dt = (c.timestamp_ns - last_pw_ts_ns) as u64;
                        pw_intervals_ns.push(dt);
                        if dt > 250_000_000 {
                            pw_intervals_over_250ms += 1;
                        }
                    }
                    last_pw_ts_ns = c.timestamp_ns;
                    last_pw_change = Instant::now();
                    clock_readings += 1;

                    let err = audio_pos_now - cur_pos_ns;
                    if !clock_seeded || err.abs() > 50_000_000 {
                        anchor_pos_ns = audio_pos_now;
                        anchor_mono_ns = now;
                        clock_seeded = true;
                        clock_jumps += 1;
                    } else if err.abs() > 1_000_000 {
                        anchor_pos_ns += err / 8;
                    }
                    cur_pos_ns = anchor_pos_ns + (now - anchor_mono_ns);

                    let drift_ms = cur_pos_ns as f64 / 1_000_000.0 - wall_expected_ms;
                    if drift_ms.abs() > max_drift_vs_wall_ms.abs() {
                        max_drift_vs_wall_ms = drift_ms;
                    }
                    final_drift_vs_wall_ms = drift_ms;

                    if let Some(log) = clock_log.as_mut() {
                        let _ = writeln!(
                            log,
                            "{:.3},{},{:.3},{:.3},{:.3},{},{},{},{},{},{:.3},{},{}",
                            wall_elapsed_ms,
                            now,
                            cur_pos_ns as f64 / 1_000_000.0,
                            audio_pos_now as f64 / 1_000_000.0,
                            drift_ms,
                            c.position_frames,
                            c.epoch,
                            c.epoch_origin,
                            c.latency_frames,
                            c.timestamp_ns,
                            (now - c.timestamp_ns) as f64 / 1_000_000.0,
                            c.underrun_frames,
                            c.valid
                        );
                    }
                } else if last_pw_change.elapsed() > Duration::from_millis(1500) {
                    audio_lost = true;
                    emit_json(&json!({
                        "event": "sound",
                        "status": "lost",
                        "reason": "media-out clock readings stopped for >1500ms"
                    }));
                }
            }
        } else if let Some(log) = clock_log.as_mut()
            && last_log_instant.elapsed() >= Duration::from_millis(50)
        {
            last_log_instant = Instant::now();
            let wall_elapsed_ms = play_wall_start
                .map(|s| s.elapsed().as_secs_f64() * 1000.0)
                .unwrap_or(0.0);
            let wall_expected_ms = play_start_pos_ns as f64 / 1_000_000.0 + wall_elapsed_ms;
            let drift_ms = cur_pos_ns as f64 / 1_000_000.0 - wall_expected_ms;
            let _ = writeln!(
                log,
                "{:.3},{},{:.3},0.000,{:.3},0,0,0,0,0,0.000,0,false",
                wall_elapsed_ms,
                now,
                cur_pos_ns as f64 / 1_000_000.0,
                drift_ms
            );
        }

        if (cur_pos_ns - last_shm_pos_ns).abs() >= 20_000_000 {
            shm.update_position(cur_pos_ns, now, true);
            last_shm_pos_ns = cur_pos_ns;
        }

        // 4. Decode ahead up to 2 pictures (without over-buffering audio on long holds).
        if decoded_q.len() < 2 && !decoder_finished {
            if video_q.is_empty() && !source_eof {
                // Only pull packets if audio queue isn't already > 500 ms ahead.
                let audio_far_ahead = audio_q.back().is_some_and(|p| {
                    p.timestamp * scale_ns as i64 > cur_pos_ns + 500_000_000
                });
                if !audio_far_ahead {
                    let mut steps = 0;
                    while video_q.is_empty() && !source_eof && steps < 64 {
                        steps += 1;
                        match source.next_packet()? {
                            Some(pkt) => {
                                if pkt.track == video_track {
                                    video_q.push_back(pkt);
                                } else if Some(pkt.track) == audio_track && audio_out.is_some() {
                                    audio_q.push_back(pkt);
                                }
                            }
                            None => source_eof = true,
                        }
                    }
                }
            }
            if let Some(pkt) = video_q.pop_front() {
                vdec.submit_changes(pkt.as_packet(), &mut prev_frame, |pts_ns, frame| {
                    decoded_q.push_back(DecodedPic { pts_ns, frame });
                    Ok(())
                })?;
                // Top up audio immediately after a video decode.
                let _ = pump_audio(
                    &mut source,
                    &mut source_eof,
                    &mut video_q,
                    &mut audio_q,
                    &mut pcm_q,
                    &mut opus,
                    &mut audio_out,
                    &mut current_gain,
                    target_gain,
                    &mut audio_lost,
                )?;
            } else if source_eof && !decoder_finished {
                vdec.finish_changes(&mut prev_frame, |pts_ns, frame| {
                    decoded_q.push_back(DecodedPic { pts_ns, frame });
                    Ok(())
                })?;
                decoder_finished = true;
            }
        }

        // 5. Present due picture(s).
        let now2 = mono_ns();
        let pos2 = anchor_pos_ns + (now2 - anchor_mono_ns);
        if let Some(front) = decoded_q.front() {
            if front.pts_ns <= pos2 {
                let pic = decoded_q.pop_front().unwrap();
                let late_ns = pos2 - pic.pts_ns;
                let late_ms = late_ns as f64 / 1_000_000.0;
                if late_ms > max_late_ms {
                    max_late_ms = late_ms;
                }
                if late_ns > 16_666_667 {
                    frames_late_16ms += 1;
                }
                if late_ns > frame_period_ns {
                    frames_late_33ms += 1;
                }

                // Ruling 4: >500 ms behind -> pause sound, catch up, resume.
                if late_ns > 500_000_000 && audio_out.is_some() && !audio_lost {
                    stalls_500ms += 1;
                    if let Some(out) = audio_out.as_mut() {
                        let _ = out.pause();
                    }
                    // Catch up anchor to current picture and resume.
                    anchor_pos_ns = pic.pts_ns;
                    anchor_mono_ns = now2;
                    if let Some(out) = audio_out.as_mut() {
                        let _ = out.resume();
                    }
                }

                // Skip displaying this picture if a newer decoded picture is ALREADY due.
                let superseded = decoded_q.front().is_some_and(|next| next.pts_ns <= pos2);
                if superseded {
                    frames_dropped_late += 1;
                } else {
                    frames_presented += 1;
                    match pic.frame {
                        Some(f) => {
                            if let Some((slot, copy_ns, bytes)) =
                                write_frame_to_shm(&shm, &f, pic.pts_ns, frame_index)
                            {
                                frame_index += 1;
                                frames_written_shm += 1;
                                emit_json(&json!({
                                    "event": "frame",
                                    "slot": slot,
                                    "pts_ms": pic.pts_ns as f64 / 1_000_000.0,
                                    "copy_in_ns": copy_ns,
                                    "late_ms": late_ms,
                                    "bytes": bytes
                                }));
                            } else {
                                frames_dropped_no_slot += 1;
                            }
                        }
                        None => {
                            frames_unchanged += 1;
                        }
                    }
                }
                continue;
            } else {
                // Sleep briefly until picture is due (capped to 4 ms so audio & clock stay tight).
                let wait_ns = (front.pts_ns - pos2).min(4_000_000);
                if wait_ns > 200_000 {
                    thread::sleep(Duration::from_nanos(wait_ns as u64));
                }
                continue;
            }
        }

        // 6. Check end of playback (clock reached duration, ruling 4).
        if decoder_finished && decoded_q.is_empty() {
            if duration_ns == 0 || pos2 >= duration_ns {
                playing = false;
                if let Some(out) = audio_out.as_mut()
                    && !audio_lost
                {
                    let _ = out.pause();
                }
                emit_json(&json!({
                    "event": "ended",
                    "pos_ms": pos2 as f64 / 1_000_000.0,
                    "duration_ms": duration_ns as f64 / 1_000_000.0
                }));
            } else {
                thread::sleep(Duration::from_millis(4));
            }
        } else {
            thread::sleep(Duration::from_millis(2));
        }
    }

    let underrun_frames = audio_out
        .as_ref()
        .map(|o| o.clock().underrun_frames)
        .unwrap_or(0);
    if let Some(out) = audio_out.take() {
        let _ = out.close();
    }
    if let Some(mut log) = clock_log {
        let _ = log.flush();
    }
    let stats = read_proc_stats();
    let wall_s = start_wall.elapsed().as_secs_f64();
    emit_json(&json!({
        "event": "helper_summary",
        "wall_s": wall_s,
        "cpu_user_s": stats.utime_s,
        "cpu_sys_s": stats.stime_s,
        "cpu_pct": if wall_s > 0.0 { (stats.utime_s + stats.stime_s) / wall_s * 100.0 } else { 0.0 },
        "rss_mib": stats.rss_kib as f64 / 1024.0,
        "peak_rss_mib": stats.hwm_kib as f64 / 1024.0,
        "frames_presented": frames_presented,
        "frames_written_shm": frames_written_shm,
        "frames_unchanged": frames_unchanged,
        "frames_late_16ms": frames_late_16ms,
        "frames_late_33ms": frames_late_33ms,
        "frames_dropped_late": frames_dropped_late,
        "frames_dropped_no_slot": frames_dropped_no_slot,
        "stalls_500ms": stalls_500ms,
        "max_late_ms": max_late_ms,
        "sound_status": if audio_lost { "lost" } else { sound_status },
        "underrun_frames": underrun_frames,
        "clock_readings": clock_readings,
        "clock_jumps": clock_jumps,
        "pw_intervals_over_250ms": pw_intervals_over_250ms,
        "pw_interval_ms": percentile_stats(&mut pw_intervals_ns),
        "max_drift_vs_wall_ms": max_drift_vs_wall_ms,
        "final_drift_vs_wall_ms": final_drift_vs_wall_ms,
        "first_valid_clock_ms": first_valid_clock_ms
    }));
    Ok(())
}

fn percentile_stats(samples_ns: &mut [u64]) -> Value {
    if samples_ns.is_empty() {
        return json!({"count": 0});
    }
    samples_ns.sort_unstable();
    let n = samples_ns.len();
    let sum: u128 = samples_ns.iter().map(|&x| x as u128).sum();
    let to_ms = |ns: u64| ns as f64 / 1_000_000.0;
    let pct = |p: f64| -> f64 {
        let idx = ((p / 100.0) * (n.saturating_sub(1)) as f64).round() as usize;
        to_ms(samples_ns[idx.min(n - 1)])
    };
    json!({
        "count": n,
        "min_ms": to_ms(samples_ns[0]),
        "mean_ms": (sum as f64 / n as f64) / 1_000_000.0,
        "p50_ms": pct(50.0),
        "p95_ms": pct(95.0),
        "p99_ms": pct(99.0),
        "max_ms": to_ms(samples_ns[n - 1]),
    })
}

fn cmd_viu(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let start_wall = Instant::now();
    let mut file: Option<PathBuf> = None;
    let mut play_secs: f64 = 0.0;
    let mut seek_targets: Vec<f64> = Vec::new();
    let mut threads: u8 = 4;
    let mut max_frame_delay: u8 = 1;
    let mut gain: f32 = 0.05;
    let mut clock_log: Option<PathBuf> = None;
    let mut no_sound = false;
    let mut pause_test = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--play-secs" => {
                i += 1;
                play_secs = args.get(i).ok_or("--play-secs value")?.parse()?;
            }
            "--seek-targets" => {
                i += 1;
                let list = args.get(i).ok_or("--seek-targets value")?;
                for part in list.split(',') {
                    if !part.trim().is_empty() {
                        seek_targets.push(part.trim().parse()?);
                    }
                }
            }
            "--threads" => {
                i += 1;
                threads = args.get(i).ok_or("--threads value")?.parse()?;
            }
            "--max-frame-delay" => {
                i += 1;
                max_frame_delay = args.get(i).ok_or("--max-frame-delay value")?.parse()?;
            }
            "--gain" => {
                i += 1;
                gain = args.get(i).ok_or("--gain value")?.parse()?;
            }
            "--clock-log" => {
                i += 1;
                clock_log = Some(PathBuf::from(args.get(i).ok_or("--clock-log value")?));
            }
            "--no-sound" => no_sound = true,
            "--pause-test" => pause_test = true,
            s if !s.starts_with("--") && file.is_none() => file = Some(PathBuf::from(s)),
            other => return Err(format!("unknown viu arg: {other}").into()),
        }
        i += 1;
    }
    let file = file.ok_or("viu: missing FILE.webm")?;

    // Inspect video dimensions to size the 3-slot shm file accurately.
    let (w, h) = {
        let src = Source::open(&file)?;
        let facts = src.track_facts()?;
        let v = facts
            .tracks
            .iter()
            .find(|t| t.codec == "V_AV1")
            .ok_or("no V_AV1 track")?;
        (v.width as usize, v.height as usize)
    };
    let slot_bytes = w * h + 2 * w.div_ceil(2) * h.div_ceil(2);
    let shm_path = PathBuf::from(format!("/dev/shm/av-play-lab-{}.shm", std::process::id()));
    let shm = ShmRegion::create(&shm_path, slot_bytes)?;

    let exe = env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("helper")
        .arg(&file)
        .arg("--shm")
        .arg(&shm_path)
        .arg("--threads")
        .arg(threads.to_string())
        .arg("--max-frame-delay")
        .arg(max_frame_delay.to_string())
        .arg("--gain")
        .arg(format!("{gain}"));
    if let Some(log) = &clock_log {
        cmd.arg("--clock-log").arg(log);
    }
    if no_sound {
        cmd.arg("--no-sound");
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());

    let mut child = cmd.spawn()?;
    let child_stdin = Arc::new(std::sync::Mutex::new(BufWriter::new(
        child.stdin.take().unwrap(),
    )));
    let child_stdout = BufReader::new(child.stdout.take().unwrap());

    let mut upload_buf = vec![0u8; slot_bytes];
    let mut copy_in_ns: Vec<u64> = Vec::new();
    let mut copy_out_ns: Vec<u64> = Vec::new();
    let mut frame_bytes_seen: usize = 0;
    let mut checksum_acc: u8 = 0;
    let mut seek_results: Vec<Value> = Vec::new();
    let mut helper_summary: Value = Value::Null;
    let mut sound_events: Vec<Value> = Vec::new();
    let mut ready_event: Value = Value::Null;

    let mut play_started = false;
    let mut seek_idx = 0usize;
    let mut quit_sent = false;

    let send_line = |w: &Arc<std::sync::Mutex<BufWriter<std::process::ChildStdin>>>,
                     s: &str|
     -> std::io::Result<()> {
        let mut guard = w.lock().unwrap();
        writeln!(guard, "{s}")?;
        guard.flush()
    };

    let start_play_timer = |w: Arc<std::sync::Mutex<BufWriter<std::process::ChildStdin>>>,
                            secs: f64,
                            do_pause: bool| {
        thread::spawn(move || {
            let t0 = Instant::now();
            if do_pause && secs > 5.0 {
                thread::sleep(Duration::from_secs(3));
                if let Ok(mut g) = w.lock() {
                    let _ = writeln!(g, "pause");
                    let _ = g.flush();
                }
                thread::sleep(Duration::from_millis(500));
                if let Ok(mut g) = w.lock() {
                    let _ = writeln!(g, "play");
                    let _ = g.flush();
                }
            }
            let target = Duration::from_secs_f64(secs);
            if let Some(rem) = target.checked_sub(t0.elapsed()) {
                thread::sleep(rem);
            }
            if let Ok(mut g) = w.lock() {
                let _ = writeln!(g, "quit");
                let _ = g.flush();
            }
        });
    };

    for line in child_stdout.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let ev: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => {
                eprintln!("non-json helper line: {line}");
                continue;
            }
        };
        match ev.get("event").and_then(|v| v.as_str()) {
            Some("sound") => sound_events.push(ev),
            Some("ready") => {
                ready_event = ev;
                if !seek_targets.is_empty() {
                    send_line(
                        &child_stdin,
                        &format!("seek {} exact", seek_targets[0]),
                    )?;
                } else if play_secs > 0.0 {
                    send_line(&child_stdin, "play")?;
                    play_started = true;
                    start_play_timer(child_stdin.clone(), play_secs, pause_test);
                } else {
                    send_line(&child_stdin, "quit")?;
                    quit_sent = true;
                }
            }
            Some("frame") => {
                if let Some(slot) = ev.get("slot").and_then(|v| v.as_u64()).map(|v| v as usize)
                    && slot < NUM_SLOTS
                {
                    let hdr = shm.header();
                    let bytes = hdr.slots[slot].bytes.load(Ordering::Acquire) as usize;
                    let cin = hdr.slots[slot].copy_in_ns.load(Ordering::Acquire);
                    hdr.slots[slot].state.store(SLOT_READING, Ordering::Release);
                    let t0 = Instant::now();
                    let src = &shm.slot_slice(slot)[..bytes];
                    if upload_buf.len() < bytes {
                        upload_buf.resize(bytes, 0);
                    }
                    upload_buf[..bytes].copy_from_slice(src);
                    std::hint::black_box(&upload_buf[..bytes]);
                    let cout = t0.elapsed().as_nanos() as u64;
                    if bytes > 0 {
                        checksum_acc ^=
                            upload_buf[0] ^ upload_buf[bytes / 2] ^ upload_buf[bytes - 1];
                    }
                    frame_bytes_seen = bytes;
                    copy_in_ns.push(cin);
                    copy_out_ns.push(cout);
                    let _ = send_line(&child_stdin, &format!("release {slot}"));
                }
            }
            Some("seeked") => {
                seek_results.push(ev);
                seek_idx += 1;
                if seek_idx < seek_targets.len() {
                    send_line(
                        &child_stdin,
                        &format!("seek {} exact", seek_targets[seek_idx]),
                    )?;
                } else if play_secs > 0.0 && !play_started {
                    send_line(&child_stdin, "play")?;
                    play_started = true;
                    start_play_timer(child_stdin.clone(), play_secs, pause_test);
                } else if !quit_sent {
                    send_line(&child_stdin, "quit")?;
                    quit_sent = true;
                }
            }
            Some("ended") => {
                if !quit_sent {
                    let _ = send_line(&child_stdin, "quit");
                    quit_sent = true;
                }
            }
            Some("helper_summary") => {
                helper_summary = ev;
            }
            _ => {}
        }
    }

    let status = child.wait()?;
    let stats = read_proc_stats();
    let wall_s = start_wall.elapsed().as_secs_f64();

    let report = json!({
        "file": file.display().to_string(),
        "shm_total_bytes": shm.len,
        "frame_bytes": frame_bytes_seen,
        "checksum_acc": checksum_acc,
        "helper_exit": status.code(),
        "ready": ready_event,
        "sound_events": sound_events,
        "copy_in": percentile_stats(&mut copy_in_ns),
        "copy_out": percentile_stats(&mut copy_out_ns),
        "seeks": seek_results,
        "helper": helper_summary,
        "viu": {
            "wall_s": wall_s,
            "cpu_user_s": stats.utime_s,
            "cpu_sys_s": stats.stime_s,
            "cpu_pct": if wall_s > 0.0 { (stats.utime_s + stats.stime_s) / wall_s * 100.0 } else { 0.0 },
            "rss_mib": stats.rss_kib as f64 / 1024.0,
            "peak_rss_mib": stats.hwm_kib as f64 / 1024.0
        }
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
