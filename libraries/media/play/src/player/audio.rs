// SPDX-License-Identifier: MIT OR Apache-2.0
use super::{RATE, SECOND, SoundReading, SoundSink, video::is_truncated};
use crate::{OpusDecoder, Result, Source};
use std::io::{Read, Seek};

pub(super) const PREFILL: u64 = RATE / 5;
const PREROLL: u64 = RATE * 80 / 1000;
const FADE: u64 = RATE * 20 / 1000;
const RAMP: u16 = (RATE / 100) as u16;
const CHUNK: usize = 1024;

fn ns_to_frames(ns: u64) -> u64 {
    (u128::from(ns) * u128::from(RATE) / u128::from(SECOND)) as u64
}

pub(super) struct Audio<R> {
    source: Source<R>,
    decoder: Option<OpusDecoder>,
    track: u64,
    delay: u64,
    scale_ns: u64,
    pub channels: usize,
    pub origin_ns: u64,
    origin: u64,
    cursor: u64,
    pending: Vec<f32>,
    pending_start: u64,
    preroll_start: Option<u64>,
    eof: bool,
    pub running: bool,
    pub lost: bool,
    pub active: bool,
    gain: f32,
    gain_target: f32,
    ramp_remaining: u16,
}

impl<R: Read + Seek> Audio<R> {
    pub fn new(source: Source<R>) -> Result<Self> {
        let facts = source.track_facts()?;
        let track = facts
            .tracks
            .into_iter()
            .find(|track| track.codec == "A_OPUS")
            .ok_or("no Opus track")?;
        Ok(Self {
            track: track.number,
            delay: track.codec_delay_ns,
            scale_ns: facts.scale_ns,
            channels: crate::OpusInfo::parse(track.codec_private)?
                .channels
                .count(),
            source,
            decoder: None,
            origin_ns: 0,
            origin: 0,
            cursor: 0,
            pending: Vec::new(),
            pending_start: 0,
            preroll_start: None,
            eof: false,
            running: false,
            lost: false,
            active: false,
            gain: 1.0,
            gain_target: 1.0,
            ramp_remaining: 0,
        })
    }

    pub fn reset(&mut self, at: u64, keyframe: u64) -> Result<()> {
        let found = self.source.seek_audio_cluster(keyframe)?;
        let mut decoder = self.source.opus_decoder()?;
        if found && keyframe > 0 {
            decoder.clear_pre_skip();
        }
        self.decoder = Some(decoder);
        self.origin_ns = at;
        self.origin = ns_to_frames(at);
        self.cursor = self.origin;
        self.pending.clear();
        self.preroll_start = None;
        self.eof = false;
        self.running = false;
        self.lost = false;
        Ok(())
    }

    pub fn gain(&mut self, target: f32) {
        self.gain_target = target;
        self.ramp_remaining = RAMP;
    }

    /// An independent demux cursor lets audio prefill and recover without
    /// queueing full-size pictures or discarding video decoder references.
    pub fn pump(&mut self, sink: &mut impl SoundSink, reading: SoundReading) -> Result<bool> {
        let heard = if self.running && reading.valid {
            reading.frames
        } else {
            0
        };
        let limit = self.origin.saturating_add(heard).saturating_add(PREFILL);
        for _ in 0..12 {
            if self.cursor >= limit {
                return Ok(true);
            }
            let end = self.pending_start + (self.pending.len() / self.channels) as u64;
            if self.cursor < end && !self.pending.is_empty() || self.eof {
                if self.write(sink, limit, end)? == 0 {
                    return Ok(false);
                }
                continue;
            }
            self.pending.clear();
            let packet = match self.source.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => {
                    self.eof = true;
                    continue;
                }
                Err(error) if is_truncated(&*error) => {
                    self.eof = true;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if packet.track != self.track {
                continue;
            }
            let ns = crate::decoder::timestamp_ns(packet.timestamp, self.scale_ns)?;
            let base =
                (i128::from(ns) - i128::from(self.delay)) * i128::from(RATE) / i128::from(SECOND);
            self.decoder
                .as_mut()
                .ok_or("audio decoder is not primed")?
                .submit_timed(packet.as_packet(), |skip, pcm| {
                    let start = base + skip as i128;
                    let drop = usize::try_from((-start).max(0)).unwrap_or(usize::MAX);
                    let pcm = &pcm[drop.saturating_mul(self.channels).min(pcm.len())..];
                    if !pcm.is_empty() {
                        self.pending_start = start.max(0) as u64;
                        self.preroll_start.get_or_insert(self.pending_start);
                        self.pending.extend_from_slice(pcm);
                    }
                    Ok(())
                })?;
        }
        Ok(self.cursor >= limit)
    }

    fn write(&mut self, sink: &mut impl SoundSink, limit: u64, end: u64) -> Result<usize> {
        let samples = if self.pending.is_empty() || self.cursor < self.pending_start {
            &[][..]
        } else {
            let offset = (self.cursor - self.pending_start) as usize * self.channels;
            &self.pending[offset..]
        };
        let span = if !samples.is_empty() {
            end - self.cursor
        } else if !self.pending.is_empty() {
            self.pending_start - self.cursor
        } else {
            limit - self.cursor
        };
        let frames = span.min(limit - self.cursor).min(CHUNK as u64) as usize;
        let fade = self.origin > 0
            && self
                .preroll_start
                .is_none_or(|start| self.origin.saturating_sub(start) < PREROLL);
        let gain_step = if self.ramp_remaining == 0 {
            0.0
        } else {
            (self.gain_target - self.gain) / f32::from(self.ramp_remaining)
        };
        let mut output = [0.0; CHUNK * 2];
        for frame in 0..frames {
            let mut gain =
                self.gain + gain_step * f32::from((frame as u16 + 1).min(self.ramp_remaining));
            if fade {
                gain *= ((self.cursor - self.origin + frame as u64) as f32 / FADE as f32).min(1.0);
            }
            for channel in 0..self.channels {
                let index = frame * self.channels + channel;
                output[index] = samples.get(index).copied().unwrap_or(0.0) * gain;
            }
        }
        let accepted = sink.write(&output[..frames * self.channels])?;
        if accepted > frames {
            return Err("sound sink accepted more frames than offered".into());
        }
        let ramp = (accepted as u16).min(self.ramp_remaining);
        self.ramp_remaining -= ramp;
        self.gain += gain_step * f32::from(ramp);
        if self.ramp_remaining == 0 {
            self.gain = self.gain_target;
        }
        self.cursor += accepted as u64;
        Ok(accepted)
    }
}
