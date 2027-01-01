// SPDX-License-Identifier: MIT OR Apache-2.0
use super::Facts;
use crate::{DecodedFrame, Result, Source, VideoDecoder, decoder::timestamp_ns, hint};
use std::{
    collections::VecDeque,
    io::{Read, Seek},
    sync::Arc,
};

/// What the pictures before the one on screen may take: 32 different ones in
/// 4K, about a second, and 129 in HD.
pub(super) const KEPT_BYTES: usize = 384 << 20;
pub(super) const KEPT_PICTURES: usize = 600;

#[derive(Clone)]
pub(super) struct Picture {
    pub pts: u64,
    pub pixels: Arc<DecodedFrame>,
}

/// The pictures straight before the one on screen, oldest first. Only a whole
/// pass from a key picture can give an earlier one, so a pass leaves these.
#[derive(Default)]
pub(super) struct Kept(VecDeque<Picture>);

impl Kept {
    /// Of pictures with one time the last is the one a seek lands on, so a
    /// step takes them as one.
    pub fn push(&mut self, picture: Picture) {
        self.keep_before(picture.pts);
        self.0.push_back(picture);
        while self.0.len() > KEPT_PICTURES || self.bytes() > KEPT_BYTES {
            self.0.pop_front();
        }
    }

    /// Leave only pictures of an earlier time than `pts`.
    pub fn keep_before(&mut self, pts: u64) {
        while self.0.back().is_some_and(|last| last.pts >= pts) {
            self.0.pop_back();
        }
    }

    pub fn pop(&mut self) -> Option<Picture> {
        self.0.pop_back()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Pictures that stand still share their pixels and count once.
    fn bytes(&self) -> usize {
        let mut last = None;
        self.0
            .iter()
            .filter(|picture| {
                let pixels = Arc::as_ptr(&picture.pixels);
                last.replace(pixels) != Some(pixels)
            })
            .map(|picture| picture.pixels.planes.iter().map(Vec::len).sum::<usize>())
            .sum()
    }
}

pub(super) struct Video<R> {
    pub source: Source<R>,
    pub pending: Option<Picture>,
    /// After `pending`: pictures a step back has returned. They are only
    /// there while `pending` is.
    ahead: VecDeque<Picture>,
    pub eof: Option<u64>,
    pub truncated: bool,
    decoder: VideoDecoder,
    reference: Option<Arc<DecodedFrame>>,
    last_packet: Option<i64>,
    last_picture: Option<u64>,
    last_end: u64,
    last_interval: u64,
    threads: u8,
}

impl<R: Read + Seek> Video<R> {
    pub fn new(source: Source<R>) -> Result<Self> {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4) as u8);
        Ok(Self {
            decoder: source.video_decoder(threads)?,
            source,
            pending: None,
            ahead: VecDeque::new(),
            eof: None,
            truncated: false,
            reference: None,
            last_packet: None,
            last_picture: None,
            last_end: 0,
            last_interval: 0,
            threads,
        })
    }

    pub fn take(&mut self) -> Option<Picture> {
        let next = self.ahead.pop_front();
        std::mem::replace(&mut self.pending, next)
    }

    /// Make `picture` the next one again.
    pub fn put_back(&mut self, picture: Picture) {
        if let Some(next) = self.pending.replace(picture) {
            self.ahead.push_front(next);
        }
    }

    pub fn restart(&mut self, target: u64) -> Result<()> {
        self.source.seek_keyframe(target)?;
        self.reset()
    }

    pub fn rewind(&mut self) -> Result<()> {
        self.source.rewind();
        self.reset()
    }

    fn reset(&mut self) -> Result<()> {
        self.decoder = self.source.video_decoder(self.threads)?;
        self.pending = None;
        self.ahead.clear();
        self.reference = None;
        self.eof = None;
        self.truncated = false;
        self.last_packet = None;
        self.last_picture = None;
        self.last_end = 0;
        self.last_interval = 0;
        Ok(())
    }

    /// Decode at most one block of the video track. The blocks of other tracks
    /// before it are passed over, a bounded number each time: a still picture
    /// can have minutes of sound behind it.
    pub fn pump(&mut self, facts: &Facts) -> Result<()> {
        for _ in 0..512 {
            if !self.pump_block(facts)? {
                break;
            }
        }
        Ok(())
    }

    /// True if the block belonged to another track.
    fn pump_block(&mut self, facts: &Facts) -> Result<bool> {
        if self.eof.is_some() || self.pending.is_some() {
            return Ok(false);
        }
        match self.source.next_packet() {
            Ok(Some(packet)) => {
                if packet.track != facts.video_track {
                    return Ok(true);
                }
                let pts = timestamp_ns(packet.timestamp, facts.scale_ns)?;
                if pts < 0 || self.last_packet.is_some_and(|last| pts < last) {
                    return Err("video timestamps went backwards or before zero".into());
                }
                let pts_ns = pts as u64;
                if let Some(last) = self.last_packet {
                    self.last_interval = pts_ns - last as u64;
                }
                self.last_packet = Some(pts);
                let duration = match packet.duration {
                    Some(ticks) => ticks
                        .checked_mul(facts.scale_ns)
                        .ok_or("duration overflow")?,
                    None => facts.frame_ns.unwrap_or(self.last_interval),
                };
                self.last_end = self.last_end.max(pts_ns.saturating_add(duration));
                self.decoder.submit_changes(
                    packet.as_packet(),
                    &mut self.reference,
                    |pts, pixels| {
                        push_picture(
                            facts,
                            &mut self.last_picture,
                            &mut self.pending,
                            pts,
                            pixels,
                        )
                    },
                )?;
            }
            result => {
                self.truncated = match result {
                    Err(error) if is_truncated(&*error) => true,
                    Err(error) => return Err(error),
                    Ok(_) => false,
                };
                self.decoder.finish(|frame| {
                    let pts = frame.timestamp_ns;
                    let frame = match self.reference.as_ref() {
                        Some(previous) if same_picture(previous, &frame) => previous.clone(),
                        _ => Arc::new(frame),
                    };
                    push_picture(facts, &mut self.last_picture, &mut self.pending, pts, frame)
                })?;
                self.eof = Some(if self.truncated {
                    self.last_end
                } else {
                    facts.duration_ns.unwrap_or(self.last_end)
                });
            }
        }
        Ok(false)
    }
}

fn push_picture(
    facts: &Facts,
    last: &mut Option<u64>,
    pending: &mut Option<Picture>,
    pts: i64,
    pixels: Arc<DecodedFrame>,
) -> Result<()> {
    if (pixels.width, pixels.height) != (facts.width as usize, facts.height as usize) {
        return Err("video picture size changed during playback or differs from its track".into());
    }
    if matches!(pixels.transfer, 16 | 18) {
        return Err(hint::VideoInputError::Hdr.into());
    }
    let pts = u64::try_from(pts).map_err(|_| "video timestamp before zero")?;
    if last.is_some_and(|last| pts < last) {
        return Err("decoded video timestamps went backwards".into());
    }
    *last = Some(pts);
    *pending = Some(Picture { pts, pixels });
    Ok(())
}

pub(super) fn same_picture(left: &DecodedFrame, right: &DecodedFrame) -> bool {
    left.width == right.width
        && left.height == right.height
        && left.primaries == right.primaries
        && left.transfer == right.transfer
        && left.matrix == right.matrix
        && left.full_range == right.full_range
        && left.planes == right.planes
}

pub(super) fn is_truncated(error: &(dyn std::error::Error + 'static)) -> bool {
    matches!(
        error.downcast_ref::<media_webm::Error>(),
        Some(media_webm::Error::Truncated)
    )
}
