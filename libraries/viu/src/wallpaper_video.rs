// SPDX-License-Identifier: MIT OR Apache-2.0
//! Lab only: local AV1 playback with a one-frame handoff to the wallpaper fill.
use egui::{Color32, ColorImage, ImageData};
use media_av1::{DecodedFrame, Decoder, Error};
use media_webm::Reader;
use std::{
    fs::{File, OpenOptions},
    io::BufReader,
    os::unix::fs::OpenOptionsExt,
    sync::{Arc, Condvar, Mutex, Weak},
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
struct Snapshot {
    serial: u64,
    frame: Option<Arc<ColorImage>>,
    error: Option<String>,
}

#[derive(Default)]
struct State {
    snapshot: Snapshot,
    paused: bool,
    stopped: bool,
}

#[derive(Default)]
struct Control {
    state: Mutex<State>,
    changed: Condvar,
}

pub(crate) struct Source(Arc<Control>);

fn control_id() -> egui::Id {
    egui::Id::unique("lab-wallpaper-video-control")
}

pub(crate) fn set_visible(ctx: &egui::Context, visible: bool) {
    let control = ctx.data(|d| d.get_temp::<Weak<Control>>(control_id()));
    if let Some(control) = control.and_then(|weak| weak.upgrade()) {
        control.state.lock().unwrap().paused = !visible;
        control.changed.notify_one();
    }
}

impl Source {
    pub(crate) fn start(ctx: &egui::Context, path: String) -> Self {
        let control = Arc::new(Control::default());
        ctx.data_mut(|d| d.insert_temp(control_id(), Arc::downgrade(&control)));
        let worker = Arc::clone(&control);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            if let Err(error) = play(&path, &ctx, &worker)
                && !worker.state.lock().unwrap().stopped
            {
                let message = format!("backdrop: cannot play {path}: {error}; using poster");
                eprintln!("{message}");
                worker.state.lock().unwrap().snapshot = Snapshot {
                    error: Some(message),
                    ..Snapshot::default()
                };
                ctx.request_repaint();
            }
        });
        Self(control)
    }

    pub(crate) fn image(&self) -> Result<Option<(u64, ImageData)>, String> {
        let snapshot = self.0.state.lock().unwrap().snapshot.clone();
        if let Some(error) = snapshot.error {
            return Err(error);
        }
        Ok(snapshot.frame.map(|frame| (snapshot.serial, ImageData::Color(frame))))
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().stopped = true;
        self.0.changed.notify_one();
    }
}

/// Block without polling. Shift deadlines by time spent paused.
fn wait(control: &Control, at: &mut Instant) -> Result<(), Error> {
    let mut state = control.state.lock().unwrap();
    loop {
        if state.stopped {
            return Err(Error("stopped".into()));
        }
        if state.paused {
            let since = Instant::now();
            state = control.changed.wait_while(state, |s| s.paused && !s.stopped).unwrap();
            *at += since.elapsed();
        } else {
            let remaining = at.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(());
            }
            state = control.changed.wait_timeout(state, remaining).unwrap().0;
        }
    }
}

fn play(path: &str, ctx: &egui::Context, control: &Control) -> Result<(), Error> {
    let mut clip = Clip::open(path)?;
    let mut start = Instant::now();
    let mut previous = None;
    loop {
        let mut first_pts = None;
        let mut last_offset = Duration::ZERO;
        clip.walk(|frame| {
            let first = *first_pts.get_or_insert(frame.timestamp_ns);
            let offset = frame.timestamp_ns.saturating_sub(first);
            let offset = Duration::from_nanos(offset.clamp(0, 10_800_000_000_000) as u64);
            last_offset = last_offset.max(offset);
            let changed = previous.as_ref().is_none_or(|old| !same(old, &frame));
            let image = if changed { Some(rgb(&frame, 1)?) } else { None };
            previous = Some(frame);
            let mut at = start + last_offset;
            let original = at;
            wait(control, &mut at)?;
            start += at.saturating_duration_since(original);
            if let Some(image) = image {
                let mut state = control.state.lock().unwrap();
                state.snapshot.serial += 1;
                state.snapshot.frame = Some(Arc::new(image));
                drop(state);
                ctx.request_repaint();
            }
            Ok(())
        })?;
        if first_pts.is_none() {
            return Err(Error("WebM has no decoded AV1 pictures".into()));
        }
        start += last_offset + clip.interval;
    }
}

pub struct Clip {
    reader: Reader<BufReader<File>>,
    track: u64,
    scale: i64,
    pub interval: Duration,
}

#[derive(Debug, Default)]
pub struct DecodeStats {
    pub packets: usize,
    pub keyframes: usize,
    pub adjacent_equal_packets: usize,
    pub decode: Duration,
    pub slowest_packet: Duration,
}

impl Clip {
    pub fn open(path: &str) -> Result<Self, Error> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| Error(e.to_string()))?;
        if !file.metadata().map_err(|e| Error(e.to_string()))?.is_file() {
            return Err(Error("video wallpaper must be a regular file".into()));
        }
        let reader = Reader::open(BufReader::new(file)).map_err(|e| Error(e.to_string()))?;
        let metadata = reader.metadata().map_err(|e| Error(e.to_string()))?;
        let track = metadata.tracks.iter().find(|t| t.codec == "V_AV1")
            .ok_or_else(|| Error("WebM has no AV1 video track".into()))?;
        let scale = i64::try_from(metadata.scale_ns).map_err(|e| Error(e.to_string()))?;
        let interval = if track.default_duration_ns == 0 {
            Duration::from_nanos(33_333_333)
        } else {
            Duration::from_nanos(track.default_duration_ns.min(1_000_000_000))
        };
        let track = track.number;
        Ok(Self { reader, track, scale, interval })
    }

    pub fn walk(&mut self, mut emit: impl FnMut(DecodedFrame) -> Result<(), Error>) -> Result<DecodeStats, Error> {
        let mut stats = DecodeStats::default();
        let mut previous_packet: Option<Vec<u8>> = None;
        let mut decoder = Decoder::new(4, 324_000)?;
        self.reader.rewind();
        while let Some(packet) = self.reader.next_packet().map_err(|e| Error(e.to_string()))? {
            if packet.track != self.track {
                continue;
            }
            stats.packets += 1;
            stats.keyframes += usize::from(packet.key_frame);
            stats.adjacent_equal_packets += usize::from(previous_packet.as_ref() == Some(&packet.data));
            let at = Instant::now();
            let mut callback_time = Duration::ZERO;
            decoder.submit(&packet.data, packet.timestamp.saturating_mul(self.scale), |frame| {
                let at = Instant::now();
                let result = emit(frame);
                callback_time += at.elapsed();
                result
            })?;
            let decode = at.elapsed().saturating_sub(callback_time);
            stats.decode += decode;
            stats.slowest_packet = stats.slowest_packet.max(decode);
            previous_packet = Some(packet.data);
        }
        decoder.finish(emit)?;
        Ok(stats)
    }
}

pub fn same(a: &DecodedFrame, b: &DecodedFrame) -> bool {
    a.width == b.width && a.height == b.height && a.matrix == b.matrix
        && a.full_range == b.full_range && a.primaries == b.primaries
        && a.transfer == b.transfer && a.planes == b.planes
}

/// SDR lab conversion. The reduction is a nearest sample to measure upload cost.
pub fn rgb(frame: &DecodedFrame, step: usize) -> Result<ColorImage, Error> {
    let (kr, kb) = match frame.matrix {
        1 | 2 => (0.2126_f32, 0.0722_f32),
        5 | 6 => (0.299, 0.114),
        matrix => return Err(Error(format!("unsupported lab colour matrix {matrix}"))),
    };
    let kg = 1.0 - kr - kb;
    let (black, ys, cs) = if frame.full_range {
        (0.0, 1.0, 1.0)
    } else {
        (16.0, 255.0 / 219.0, 255.0 / 224.0)
    };
    let (w, h) = (frame.width, frame.height);
    let (dw, dh) = (w.div_ceil(step), h.div_ceil(step));
    let cw = w.div_ceil(2);
    let [y, u, v] = &frame.planes;
    let mut pixels = Vec::with_capacity(dw * dh);
    let channel = |c: f32| c.round().clamp(0.0, 255.0) as u8;
    for row in (0..h).step_by(step) {
        for col in (0..w).step_by(step) {
            let i = (row / 2) * cw + col / 2;
            let luma = (f32::from(y[row * w + col]) - black) * ys;
            let r = (f32::from(v[i]) - 128.0) * cs * (2.0 * (1.0 - kr));
            let b = (f32::from(u[i]) - 128.0) * cs * (2.0 * (1.0 - kb));
            pixels.push(Color32::from_rgb(
                channel(luma + r),
                channel(luma - (kr * r + kb * b) / kg),
                channel(luma + b),
            ));
        }
    }
    Ok(ColorImage::new([dw, dh], pixels))
}
