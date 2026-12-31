// SPDX-License-Identifier: MIT OR Apache-2.0
use super::{Facts, SECOND};
use crate::{DecodedFrame, Result, Source, VideoDecoder, decoder::timestamp_ns};
use std::{
    io::{Read, Seek},
    sync::Arc,
    time::Instant,
};

#[derive(Clone)]
pub(super) struct Picture {
    pub pts: u64,
    pub pixels: Arc<DecodedFrame>,
}

pub(super) struct Video<R> {
    pub source: Source<R>,
    pub pending: Option<Picture>,
    pub eof: Option<u64>,
    pub truncated: bool,
    pub cost_ns: u64,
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
            eof: None,
            truncated: false,
            cost_ns: 0,
            reference: None,
            last_packet: None,
            last_picture: None,
            last_end: 0,
            last_interval: 0,
            threads,
        })
    }

    pub fn restart(&mut self, target: u64) -> Result<Option<u64>> {
        let cue = self.source.seek_keyframe(target)?;
        self.reset(cue)?;
        Ok(cue)
    }

    pub fn rewind(&mut self) -> Result<()> {
        self.source.rewind();
        self.reset(None)
    }

    fn reset(&mut self, cue: Option<u64>) -> Result<()> {
        self.decoder = self.source.video_decoder(self.threads)?;
        if cue.is_some_and(|ns| ns > 0)
            && let Some(track) = self
                .source
                .track_facts()?
                .tracks
                .into_iter()
                .find(|track| track.codec == "V_AV1")
            && let Some(obus) = track.codec_private.get(4..).filter(|data| !data.is_empty())
        {
            self.decoder.configure(obus)?;
        }
        self.pending = None;
        self.eof = None;
        self.truncated = false;
        self.last_packet = None;
        self.last_picture = None;
        self.last_end = 0;
        self.last_interval = 0;
        Ok(())
    }

    pub fn frame_interval(&self) -> Option<u64> {
        (self.last_interval > 0).then_some(self.last_interval)
    }

    /// Demux at most one block. Decode it only for the selected video track.
    pub fn pump(&mut self, facts: &Facts) -> Result<()> {
        if self.eof.is_some() || self.pending.is_some() {
            return Ok(());
        }
        match self.source.next_packet() {
            Ok(Some(packet)) => {
                if packet.track != facts.video_track {
                    return Ok(());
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
                let start = Instant::now();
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
                let cost = start.elapsed().as_nanos().min(u128::from(SECOND)) as u64;
                self.cost_ns = if self.cost_ns == 0 {
                    cost
                } else {
                    (self.cost_ns * 7 + cost) / 8
                };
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
        Ok(())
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
        return Err("PQ and HLG video require conversion to SDR".into());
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
