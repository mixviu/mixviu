//! Owned, tightly packed video and still picture output from the pure Rust rav1d decoder.
use crate::Error;
use rav1d::include::dav1d::{
    data::Dav1dData,
    dav1d::{Dav1dContext, Dav1dSettings},
    picture::Dav1dPicture,
};
use rav1d::*;
use std::{ptr::NonNull, sync::Arc};

#[derive(Debug)]
pub struct DecodedFrame {
    pub width: usize,
    pub height: usize,
    /// Caller supplied nanoseconds, preserved through frame reordering/repeats.
    pub timestamp_ns: i64,
    pub planes: [Vec<u8>; 3],
    /// ITU-T H.273 colour description for the decoded samples.
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}
/// Stateful bounded decoder. Stream output through the callback: a single input
/// may contain many temporal units without retaining all their decoded pixels.
pub struct Decoder {
    ctx: Option<Dav1dContext>,
    frames: u64,
    limit: u64,
    closed: bool,
    still_side: Option<u32>,
}
fn check(code: i32) -> Result<(), Error> {
    if code < 0 {
        Err(Error(format!("rav1d error {code}")))
    } else {
        Ok(())
    }
}
struct Data(Dav1dData);
impl Drop for Data {
    fn drop(&mut self) {
        // SAFETY: this owns a data reference created by dav1d_data_create.
        unsafe { dav1d_data_unref(Some(NonNull::from(&mut self.0))) }
    }
}
struct Picture(Dav1dPicture);
impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: the picture reference was returned by get_picture, or is empty.
        unsafe { dav1d_picture_unref(Some(NonNull::from(&mut self.0))) }
    }
}
impl Decoder {
    pub fn new(threads: u8, max_frames: u64) -> Result<Self, Error> {
        Self::open(threads, 1, max_frames, None, 8192 * 4320)
    }

    pub fn new_with_delay(
        threads: u8,
        max_frame_delay: u8,
        max_frames: u64,
    ) -> Result<Self, Error> {
        Self::open(threads, max_frame_delay, max_frames, None, 8192 * 4320)
    }

    fn open(
        threads: u8,
        max_frame_delay: u8,
        max_frames: u64,
        still_side: Option<u32>,
        max_pixels: u32,
    ) -> Result<Self, Error> {
        if threads == 0 || threads > 64 || max_frames == 0 {
            return Err(Error("invalid decoder threads or frame limit".into()));
        }
        let mut settings = std::mem::MaybeUninit::<Dav1dSettings>::uninit();
        // SAFETY: default_settings initialises the complete settings object.
        let mut settings = unsafe {
            dav1d_default_settings(NonNull::from(&mut settings).cast());
            settings.assume_init()
        };
        settings.n_threads = threads.into();
        settings.max_frame_delay = max_frame_delay.into();
        settings.frame_size_limit = max_pixels;
        settings.strict_std_compliance = 1;
        // SAFETY: the pinned Dav1dLogger is two nullable pointer Options;
        // all-zero sets both cookie and callback to None, disabling stderr logs.
        settings.logger = unsafe { std::mem::zeroed() };
        let mut ctx = None;
        // SAFETY: both outputs are valid and settings retains its default allocator.
        check(
            unsafe {
                dav1d_open(
                    Some(NonNull::from(&mut ctx)),
                    Some(NonNull::from(&mut settings)),
                )
            }
            .0,
        )?;
        Ok(Self {
            ctx,
            frames: 0,
            limit: max_frames,
            closed: false,
            still_side,
        })
    }
    pub fn submit(
        &mut self,
        bytes: &[u8],
        timestamp_ns: i64,
        mut emit: impl FnMut(DecodedFrame) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.submit_pictures(bytes, timestamp_ns, &mut |p| emit(video_frame(p)?))
    }

    /// Emit every timestamp, but only copy a picture if its visible samples
    /// or colour description changed. Keep the caller's reference across
    /// independent decoder runs (e.g. rewinding a looping source).
    pub fn submit_changes(
        &mut self,
        bytes: &[u8],
        timestamp_ns: i64,
        previous: &mut Option<Arc<DecodedFrame>>,
        mut emit: impl FnMut(i64, Option<Arc<DecodedFrame>>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.submit_pictures(bytes, timestamp_ns, &mut |p| {
            let changed = changed_frame(p, previous.as_deref())?.map(Arc::new);
            if let Some(frame) = &changed {
                *previous = Some(frame.clone());
            }
            emit(p.m.timestamp, changed)
        })
    }

    fn submit_pictures(
        &mut self,
        bytes: &[u8],
        timestamp_ns: i64,
        emit: &mut impl FnMut(&Dav1dPicture) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.closed || bytes.is_empty() || bytes.len() > 64 * 1024 * 1024 {
            return Err(Error("closed decoder, empty or oversized AV1 input".into()));
        }
        let result = (|| {
            validate_obus(bytes, self.still_side)?;
            let mut data = Data(Dav1dData::default());
            // SAFETY: data is valid writable storage; allocation size is bounded.
            let ptr = unsafe { dav1d_data_create(Some(NonNull::from(&mut data.0)), bytes.len()) };
            if ptr.is_null() {
                return Err(Error("rav1d allocation failed".into()));
            }
            // SAFETY: create returned a writable buffer of exactly bytes.len().
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
            data.0.m.timestamp = timestamp_ns;
            while data.0.sz != 0 {
                // SAFETY: context and owned input are live for the call.
                let code = unsafe { dav1d_send_data(self.ctx, Some(NonNull::from(&mut data.0))) }.0;
                if code != -libc::EAGAIN {
                    check(code)?;
                }
                let drained = self.drain(emit)?;
                if code == -libc::EAGAIN && drained == 0 {
                    return Err(Error("rav1d made no progress".into()));
                }
            }
            Ok(())
        })();
        if result.is_err() {
            self.closed = true;
        }
        result
    }
    pub fn finish(
        &mut self,
        mut emit: impl FnMut(DecodedFrame) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.closed {
            return Err(Error("decoder is closed".into()));
        }
        self.closed = true;
        self.drain(&mut |p| emit(video_frame(p)?)).map(|_| ())
    }
    pub fn finish_changes(
        &mut self,
        previous: &mut Option<Arc<DecodedFrame>>,
        mut emit: impl FnMut(i64, Option<Arc<DecodedFrame>>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.closed {
            return Err(Error("decoder is closed".into()));
        }
        self.closed = true;
        self.drain(&mut |p| {
            let changed = changed_frame(p, previous.as_deref())?.map(Arc::new);
            if let Some(frame) = &changed {
                *previous = Some(frame.clone());
            }
            emit(p.m.timestamp, changed)
        })
        .map(|_| ())
    }
    /// Drain a complete pass before resubmitting the same sequence from its
    /// opening keyframe. Keep rav1d's workers and the cumulative frame limit.
    pub fn finish_loop(
        &mut self,
        emit: impl FnMut(DecodedFrame) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.finish(emit)?;
        self.closed = false;
        Ok(())
    }
    fn drain(
        &mut self,
        emit: &mut impl FnMut(&Dav1dPicture) -> Result<(), Error>,
    ) -> Result<u64, Error> {
        let start = self.frames;
        loop {
            let mut p = Picture(Dav1dPicture::default());
            // SAFETY: context is live and p is an empty, writable picture.
            let code = unsafe { dav1d_get_picture(self.ctx, Some(NonNull::from(&mut p.0))) }.0;
            if code == -libc::EAGAIN {
                break;
            }
            check(code)?;
            let p = &p.0;
            if self.frames >= self.limit {
                return Err(Error("unsupported picture or frame limit exceeded".into()));
            }
            self.frames += 1;
            emit(p)?;
        }
        Ok(self.frames - start)
    }
}
fn video_frame(p: &Dav1dPicture) -> Result<DecodedFrame, Error> {
    Ok(changed_frame(p, None)?.expect("first picture always changes"))
}

fn changed_frame(
    p: &Dav1dPicture,
    previous: Option<&DecodedFrame>,
) -> Result<Option<DecodedFrame>, Error> {
    let (w, h) = (p.p.w as usize, p.p.h as usize);
    if p.p.bpc != 8 || p.p.layout != 1 {
        return Err(Error(
            "UNSUPPORTED_PIXEL_FORMAT: expected 8-bit I420".into(),
        ));
    }
    if w == 0 || h == 0 || w > 8192 || h > 4320 {
        return Err(Error("unsupported picture or frame limit exceeded".into()));
    }
    let seq = p
        .seq_hdr
        .ok_or_else(|| Error("missing AV1 sequence header".into()))?;
    // SAFETY: the live picture holds a reference to this header.
    let seq = unsafe { seq.as_ref() };
    let rows = |i: usize| -> Result<_, Error> {
        let (width, height) = if i == 0 {
            (w, h)
        } else {
            (w.div_ceil(2), h.div_ceil(2))
        };
        let stride = p.stride[usize::from(i != 0)];
        let ptr = p.data[i].ok_or_else(|| Error("missing plane".into()))?;
        if stride < width as isize {
            return Err(Error("invalid picture stride".into()));
        }
        Ok((
            width,
            height,
            (0..height).map(move |row| {
                // SAFETY: rav1d's default allocator owns positive-stride planes
                // with p.p dimensions. Picture stays referenced while copying.
                unsafe {
                    std::slice::from_raw_parts(
                        ptr.as_ptr().cast::<u8>().offset(row as isize * stride),
                        width,
                    )
                }
            }),
        ))
    };
    if let Some(prev) = previous
        && (prev.width, prev.height) == (w, h)
        && prev.matrix == seq.mtrx as u16
        && prev.primaries == seq.pri as u16
        && prev.transfer == seq.trc as u16
        && prev.full_range == (seq.color_range != 0)
    {
        let mut equal = true;
        for (i, plane) in prev.planes.iter().enumerate() {
            let (width, _, data) = rows(i)?;
            if !data.eq(plane.chunks(width)) {
                equal = false;
                break;
            }
        }
        if equal {
            return Ok(None);
        }
    }
    let mut planes = [Vec::new(), Vec::new(), Vec::new()];
    for (i, plane) in planes.iter_mut().enumerate() {
        let (width, height, data) = rows(i)?;
        plane.reserve_exact(width * height);
        for row in data {
            plane.extend_from_slice(row);
        }
    }
    Ok(Some(DecodedFrame {
        width: w,
        height: h,
        timestamp_ns: p.m.timestamp,
        planes,
        primaries: seq.pri as u16,
        transfer: seq.trc as u16,
        matrix: seq.mtrx as u16,
        full_range: seq.color_range != 0,
    }))
}

const STILL_PIXELS: u32 = 7680 * 4320;

pub struct StillPicture {
    pub width: u32,
    pub height: u32,
    pub depth: u8,
    pub monochrome: bool,
    pub subsampling: (usize, usize),
    pub planes: [Vec<u16>; 3],
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}

/// Decode one AV1 still, retaining native chroma sampling and bit depth.
pub fn decode_still(
    config: &[u8],
    data: &[u8],
    max_side: u32,
    max_pixels: u32,
) -> Result<StillPicture, Error> {
    if max_pixels == 0 {
        return Err(Error("invalid still pixel limit".into()));
    }
    let mut decoder = Decoder::open(1, 1, 1, Some(max_side), max_pixels.min(STILL_PIXELS))?;
    let mut picture = None;
    let mut emit = |p: &Dav1dPicture| {
        picture = Some(still_picture(p)?);
        Ok(())
    };
    if !config.is_empty() {
        decoder.submit_pictures(config, 0, &mut emit)?;
    }
    decoder.submit_pictures(data, 0, &mut emit)?;
    decoder.drain(&mut emit)?;
    picture.ok_or_else(|| Error("the AV1 data holds no picture".into()))
}

fn still_picture(p: &Dav1dPicture) -> Result<StillPicture, Error> {
    use rav1d::include::dav1d::headers::*;
    let (sx, sy) = match p.p.layout {
        DAV1D_PIXEL_LAYOUT_I400 | DAV1D_PIXEL_LAYOUT_I444 => (0, 0),
        DAV1D_PIXEL_LAYOUT_I420 => (1, 1),
        DAV1D_PIXEL_LAYOUT_I422 => (1, 0),
        _ => return Err(Error("invalid AV1 pixel layout".into())),
    };
    let mono = p.p.layout == DAV1D_PIXEL_LAYOUT_I400;
    let (w, h) = (p.p.w as usize, p.p.h as usize);
    let depth = p.p.bpc as u8;
    let sample_bytes = match depth {
        8 => 1,
        10 | 12 => 2,
        _ => return Err(Error("invalid AV1 bit depth".into())),
    };
    let mut planes = [Vec::new(), Vec::new(), Vec::new()];
    for (i, plane) in planes.iter_mut().enumerate().take(if mono { 1 } else { 3 }) {
        let (width, height) = if i == 0 {
            (w, h)
        } else {
            (w.div_ceil(1 << sx), h.div_ceil(1 << sy))
        };
        let row_bytes = width * sample_bytes;
        let stride = p.stride[usize::from(i != 0)];
        let ptr = p.data[i].ok_or_else(|| Error("missing plane".into()))?;
        if stride < row_bytes as isize {
            return Err(Error("invalid picture stride".into()));
        }
        plane.reserve_exact(width * height);
        for row in 0..height {
            // SAFETY: the referenced rav1d picture owns these positive-stride rows.
            let data = unsafe {
                std::slice::from_raw_parts(
                    ptr.as_ptr().cast::<u8>().offset(row as isize * stride),
                    row_bytes,
                )
            };
            if sample_bytes == 1 {
                plane.extend(data.iter().copied().map(u16::from));
            } else {
                plane.extend(
                    data.as_chunks::<2>()
                        .0
                        .iter()
                        .copied()
                        .map(u16::from_ne_bytes),
                );
            }
        }
    }
    let seq = p
        .seq_hdr
        .ok_or_else(|| Error("missing AV1 sequence header".into()))?;
    // SAFETY: the header is referenced by the live picture.
    let seq = unsafe { seq.as_ref() };
    Ok(StillPicture {
        width: w as u32,
        height: h as u32,
        depth,
        monochrome: mono,
        subsampling: (sx, sy),
        planes,
        primaries: seq.pri as u16,
        transfer: seq.trc as u16,
        matrix: seq.mtrx as u16,
        full_range: seq.color_range != 0,
    })
}
// Inspect every sequence header before rav1d can allocate reference pictures.
// Low-overhead OBU streams need explicit sizes, as in WebM temporal units.
fn validate_obus(bytes: &[u8], still_side: Option<u32>) -> Result<(), Error> {
    visit_sequence_headers(bytes, |seq| {
        let valid = seq.max_width > 0
            && seq.max_height > 0
            && if let Some(side) = still_side {
                seq.max_width as u32 <= side
                    && seq.max_height as u32 <= side
                    && (seq.max_width as u64) * (seq.max_height as u64) <= u64::from(STILL_PIXELS)
            } else {
                seq.max_width <= 8192 && seq.max_height <= 4320 && seq.hbd == 0 && seq.layout == 1
            };
        if !valid {
            let message = if still_side.is_some() {
                "UNSUPPORTED_AV1_SEQUENCE: exceeds still image limits"
            } else if seq.trc as u16 == 16 {
                "UNSUPPORTED_AV1_SEQUENCE: PQ transfer (16) outside 8-bit I420 limits"
            } else if seq.trc as u16 == 18 {
                "UNSUPPORTED_AV1_SEQUENCE: HLG transfer (18) outside 8-bit I420 limits"
            } else {
                "UNSUPPORTED_AV1_SEQUENCE: exceeds 8192x4320 8-bit I420 limits"
            };
            return Err(Error(message.into()));
        }
        Ok(())
    })
}

pub(super) fn visit_sequence_headers(
    bytes: &[u8],
    mut visit: impl FnMut(rav1d::include::dav1d::headers::Dav1dSequenceHeader) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut at = 0usize;
    while at < bytes.len() {
        let start = at;
        let header = bytes[at];
        at += 1;
        if header & 0x83 != 2 {
            return Err(Error("invalid or unsized OBU".into()));
        }
        if header & 4 != 0 {
            at = at
                .checked_add(1)
                .ok_or_else(|| Error("OBU overflow".into()))?;
        }
        let mut size = 0u64;
        let mut done = false;
        for shift in (0..56).step_by(7) {
            let byte = *bytes
                .get(at)
                .ok_or_else(|| Error("truncated OBU size".into()))?;
            at += 1;
            size |= u64::from(byte & 127) << shift;
            if byte & 128 == 0 {
                done = true;
                break;
            }
        }
        let end = at
            .checked_add(usize::try_from(size).map_err(|_| Error("OBU size".into()))?)
            .filter(|end| *end <= bytes.len());
        if !done || end.is_none() {
            return Err(Error("truncated OBU".into()));
        }
        at = end.ok_or_else(|| Error("OBU size".into()))?;
        if (header >> 3) & 15 == 1 {
            let mut seq = std::mem::MaybeUninit::<
                rav1d::include::dav1d::headers::Dav1dSequenceHeader,
            >::uninit();
            // SAFETY: parser reads this bounded OBU and initialises seq on success.
            let code = unsafe {
                dav1d_parse_sequence_header(
                    Some(NonNull::from(&mut seq).cast()),
                    NonNull::new(bytes[start..at].as_ptr().cast_mut()),
                    at - start,
                )
            }
            .0;
            check(code)?;
            // SAFETY: successful parse initialised seq.
            visit(unsafe { seq.assume_init() })?;
        }
    }
    Ok(())
}
impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: this uniquely owns the context and closes it exactly once.
        unsafe { dav1d_close(Some(NonNull::from(&mut self.ctx))) }
    }
}
