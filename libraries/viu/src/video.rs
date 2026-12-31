// SPDX-License-Identifier: MIT OR Apache-2.0
//! One finite AV1 stream and presentation clock per selected path. Only
//! changed pictures cross the bounded queue. The presenter never waits on
//! the decoder to do the next keyframe, including across a rewind.
mod gpu;
pub mod play;
#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "test-support"))]
pub use gpu::{VideoQuad, turned_size, video_quad};
use crate::raster_fit::Fit;
use media_av1::{DecodedFrame as Frame, Decoder};
use std::{
    collections::{HashMap, VecDeque},
    fs::OpenOptions,
    io::BufReader,
    os::unix::fs::OpenOptionsExt,
    sync::{Arc, Condvar, LazyLock, Mutex, Weak},
    thread,
    time::{Duration, Instant},
};

const LEAD: Duration = Duration::from_millis(200);
const LIMIT: usize = 6;
static SOURCES: LazyLock<Mutex<HashMap<String, Weak<Source>>>> = LazyLock::new(Default::default);

#[derive(Default)]
struct State {
    outputs: Vec<(egui::Context, bool)>,
    epoch: Option<Instant>,
    paused: Option<Instant>,
    queue: VecDeque<(Duration, Duration, Arc<Frame>)>,
    current: Option<Arc<Frame>>,
    error: Option<String>,
    cancelled: bool,
}

impl State {
    fn update_visibility(&mut self, now: Instant) {
        if self.outputs.iter().any(|(_, v)| *v) {
            if let Some(at) = self.paused.take()
                && let Some(start) = &mut self.epoch
            {
                *start += now - at;
            }
        } else {
            self.paused.get_or_insert(now);
        }
    }

    fn visible(&self) -> Vec<egui::Context> {
        self.outputs
            .iter()
            .filter(|(_, v)| *v)
            .map(|(ctx, _)| ctx.clone())
            .collect()
    }

    fn advance(&mut self, now: Duration) -> bool {
        let mut newest = None;
        while self.queue.front().is_some_and(|(at, ..)| *at <= now) {
            newest = self.queue.pop_front();
        }
        let Some((at, interval, frame)) = newest else {
            return false;
        };
        // Coalesce first. A short scheduling delay shouldn't slow the film,
        // but a decoder stall mustn't turn into a burst of catch-up frames.
        let late = now - at;
        if late > interval * 2
            && let Some(epoch) = &mut self.epoch
        {
            *epoch += late;
        }
        self.current = Some(frame);
        true
    }
}

#[derive(Default)]
struct Stream {
    state: Mutex<State>,
    event: Condvar,
}

fn wake(outputs: Vec<egui::Context>) {
    for ctx in outputs {
        ctx.request_repaint();
    }
}

impl Stream {
    fn run_decoder(
        &self,
        file: &str,
        decode: impl FnOnce(&str, &Stream) -> Result<(), Box<dyn std::error::Error>>,
    ) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode(file, self)));
        let reason = match result {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e.to_string(),
            Err(_) => "video decoder panicked".into(),
        };
        self.fail(format!("{file}: {reason}. Showing poster"));
    }

    fn fail(&self, message: String) {
        let mut s = self.state.lock().unwrap();
        // Keep the original refusal when ready() subsequently reports "stopped".
        if s.error.is_some() || s.cancelled {
            return;
        }
        s.error = Some(message);
        s.current = None;
        s.queue.clear();
        let outputs = s.visible();
        drop(s);
        self.event.notify_all();
        wake(outputs);
    }

    // No timeout while paused. Check before reading each packet and
    // again inside the decoder's callback (a packet may yield many frames).
    fn ready(&self, at: Duration) -> Result<(), media_av1::Error> {
        let mut s = self.state.lock().unwrap();
        loop {
            if s.cancelled || s.error.is_some() {
                return Err(media_av1::Error("stopped".into()));
            }
            if s.paused.is_some() || s.queue.len() >= LIMIT {
                s = self.event.wait(s).unwrap();
            } else if let Some(wait) = s
                .epoch
                .and_then(|start| at.checked_sub(start.elapsed() + LEAD))
            {
                s = self.event.wait_timeout(s, wait).unwrap().0;
            } else {
                return Ok(());
            }
        }
    }

    fn present(&self) {
        let mut s = self.state.lock().unwrap();
        while !s.cancelled && s.error.is_none() {
            if s.paused.is_some() || s.queue.is_empty() {
                s = self.event.wait(s).unwrap();
                continue;
            }
            let elapsed = s.epoch.get_or_insert_with(Instant::now).elapsed();
            if s.advance(elapsed) {
                let outputs = s.visible();
                drop(s);
                self.event.notify_all();
                wake(outputs);
                s = self.state.lock().unwrap();
            } else {
                let wait = s.queue[0].0 - elapsed;
                s = self.event.wait_timeout(s, wait).unwrap().0;
            }
        }
    }
}

#[derive(Default)]
struct Timeline {
    base: Duration,
    first: Option<i64>,
    last: Duration,
    interval: Duration,
    adjacent: Option<Arc<Frame>>,
}

impl Timeline {
    fn picture(&mut self, stream: &Stream, frame: Frame) -> Result<(), media_av1::Error> {
        let pts = frame.timestamp_ns;
        // Decoder drain emits owned pictures, including possible repeats.
        let repeat = self.adjacent.as_ref().is_some_and(|p| {
            p.width == frame.width
                && p.height == frame.height
                && p.matrix == frame.matrix
                && p.primaries == frame.primaries
                && p.transfer == frame.transfer
                && p.full_range == frame.full_range
                && p.planes == frame.planes
        });
        self.changed(stream, pts, (!repeat).then(|| Arc::new(frame)))
    }

    fn changed(
        &mut self,
        stream: &Stream,
        timestamp_ns: i64,
        frame: Option<Arc<Frame>>,
    ) -> Result<(), media_av1::Error> {
        let first = *self.first.get_or_insert(timestamp_ns);
        if timestamp_ns < first {
            return Err(media_av1::Error("backwards presentation time".into()));
        }
        let pts = Duration::from_nanos(timestamp_ns.abs_diff(first));
        if pts < self.last {
            return Err(media_av1::Error("backwards presentation time".into()));
        }
        if pts > self.last {
            self.interval = pts - self.last;
        }
        self.last = pts;
        let at = self.base + pts;
        stream.ready(at)?;
        let Some(frame) = frame else { return Ok(()) };
        let mut s = stream.state.lock().unwrap();
        if s.cancelled || s.error.is_some() {
            return Err(media_av1::Error("stopped".into()));
        }
        self.adjacent = Some(frame.clone());
        let interval = if self.interval.is_zero() {
            Duration::from_millis(33)
        } else {
            self.interval
        };
        s.queue.push_back((at, interval, frame));
        drop(s);
        stream.event.notify_all();
        Ok(())
    }

    fn rewind(
        &mut self,
        duration: Option<Duration>,
        default: Duration,
    ) -> Result<(), media_av1::Error> {
        if self.first.take().is_none() {
            return Err(media_av1::Error("no decoded pictures".into()));
        }
        let tail = duration.filter(|d| !d.is_zero()).unwrap_or_else(|| {
            if !self.interval.is_zero() {
                self.interval
            } else if !default.is_zero() {
                default
            } else {
                Duration::from_millis(33)
            }
        });
        self.base += self.last + tail.max(Duration::from_millis(1));
        self.last = Duration::ZERO;
        self.interval = tail;
        Ok(())
    }
}

type Reader = media_webm::Reader<BufReader<std::fs::File>>;

pub(crate) fn open_webm(path: &str) -> Result<Reader, Box<dyn std::error::Error>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err("expected a regular file".into());
    }
    Ok(media_webm::Reader::open(BufReader::new(file))?)
}

fn decode(path: &str, stream: &Stream) -> Result<(), Box<dyn std::error::Error>> {
    stream.ready(Duration::ZERO)?;
    let mut reader = open_webm(path)?;
    let meta = reader.metadata()?;
    let track = meta
        .tracks
        .iter()
        .find(|t| t.kind == 1 && t.codec == "V_AV1")
        .ok_or("no AV1 video track")?;
    let number = track.number;
    let scale = i64::try_from(meta.scale_ns)?;
    let default = Duration::from_nanos(track.default_duration_ns);
    let header = track.codec_private.get(4..).unwrap_or_default().to_vec();
    let mut time = Timeline {
        interval: default,
        ..Default::default()
    };
    let mut decoder = Decoder::new(4, u64::MAX)?;
    loop {
        stream.ready(time.base)?;
        let mut first = true;
        let mut duration = None;
        loop {
            stream.ready(time.base + time.last)?;
            let Some(mut packet) = reader.next_packet()? else {
                break;
            };
            if packet.track != number {
                continue;
            }
            if first {
                if !packet.key_frame {
                    return Err("missing opening keyframe".into());
                }
                if !header.is_empty() {
                    packet.data.splice(..0, header.iter().copied());
                }
                first = false;
            }
            let pts = packet
                .timestamp
                .checked_mul(scale)
                .ok_or("invalid timestamp")?;
            duration = packet
                .duration
                .and_then(|ticks| ticks.checked_mul(scale as u64))
                .map(Duration::from_nanos);
            let mut previous = time.adjacent.clone();
            decoder.submit_changes(&packet.data, pts, &mut previous, |ts, frame| {
                time.changed(stream, ts, frame)
            })?;
        }
        decoder.finish_loop(|f| time.picture(stream, f))?;
        time.rewind(duration, default)?;
        reader.rewind();
    }
}

#[derive(Default)]
struct Source {
    stream: Arc<Stream>,
    textures: gpu::Cache,
}
impl Drop for Source {
    fn drop(&mut self) {
        self.stream.state.lock().unwrap().cancelled = true;
        self.stream.event.notify_all();
    }
}

pub(super) struct Player {
    pub path: String,
    source: Arc<Source>,
    ctx: egui::Context,
}

#[derive(Clone, Default)]
struct Output {
    hidden: bool,
    streams: Vec<Weak<Stream>>,
}
fn key() -> egui::Id {
    egui::Id::unique("viu-video-output")
}

pub(super) fn visibility(ctx: &egui::Context, visible: bool) {
    play::visibility(ctx, visible);
    let streams = ctx.data_mut(|data| {
        let out = data.get_temp_mut_or_default::<Output>(key());
        out.hidden = !visible;
        out.streams.clone()
    });
    for stream in streams.iter().filter_map(Weak::upgrade) {
        let mut s = stream.state.lock().unwrap();
        let mut resumed = false;
        for (output, active) in &mut s.outputs {
            if output == ctx {
                resumed |= visible && !*active;
                *active = visible;
            }
        }
        s.update_visibility(Instant::now());
        drop(s);
        stream.event.notify_all();
        if resumed {
            wake(vec![ctx.clone()]);
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let stream = &self.source.stream;
        let mut s = stream.state.lock().unwrap();
        if let Some(i) = s.outputs.iter().position(|(ctx, _)| ctx == &self.ctx) {
            s.outputs.swap_remove(i);
        }
        s.update_visibility(Instant::now());
        stream.event.notify_all();
    }
}

impl Player {
    pub fn new(path: &str, ctx: &egui::Context) -> Self {
        let mut sources = SOURCES.lock().unwrap();
        sources.retain(|_, source| source.strong_count() > 0);
        let existing = sources.get(path).and_then(Weak::upgrade);
        let start = existing.is_none();
        let source = existing.unwrap_or_default();
        let stream = &source.stream;
        let visible = ctx.data_mut(|data| {
            let out = data.get_temp_mut_or_default::<Output>(key());
            out.streams.retain(|s| s.strong_count() > 0);
            let weak = Arc::downgrade(stream);
            if !out.streams.iter().any(|s| s.ptr_eq(&weak)) {
                out.streams.push(weak);
            }
            !out.hidden
        });
        {
            let mut s = stream.state.lock().unwrap();
            s.outputs.push((ctx.clone(), visible));
            s.update_visibility(Instant::now());
        }
        stream.event.notify_all();
        if start {
            sources.insert(path.to_owned(), Arc::downgrade(&source));
            let clock = stream.clone();
            let worker = stream.clone();
            let file = path.to_owned();
            if let Err(e) = thread::Builder::new()
                .name("video-clock".into())
                .spawn(move || clock.present())
                .and_then(|_| {
                    thread::Builder::new()
                        .name("video-decode".into())
                        .spawn(move || worker.run_decoder(&file, decode))
                })
            {
                stream.fail(format!("{path}: {e}. Showing poster"));
            }
        }
        Self {
            path: path.into(),
            source,
            ctx: ctx.clone(),
        }
    }

    pub fn paint(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        fit: Fit,
        alpha: f32,
    ) -> Result<bool, String> {
        let s = self.source.stream.state.lock().unwrap();
        if let Some(error) = &s.error {
            return Err(error.clone());
        }
        let Some(frame) = s.current.clone() else {
            return Ok(false);
        };
        drop(s);
        let max = ui.input(|i| i.max_texture_side);
        if frame.width.max(frame.height) > max {
            let error = "Video exceeds texture size limit. Showing poster".to_owned();
            self.source.stream.fail(error.clone());
            return Err(error);
        }
        let colour = gpu::coefficients(&frame).map_err(|reason| {
            let error = format!("{reason}. Showing poster");
            self.source.stream.fail(error.clone());
            error
        })?;
        self.source.paint(ui, rect, fit, alpha, frame, colour);
        Ok(true)
    }
}
