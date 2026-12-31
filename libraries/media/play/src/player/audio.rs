// SPDX-License-Identifier: MIT OR Apache-2.0
use super::{SECOND, SoundReading, SoundSink, video::is_truncated};
use crate::{AudioDecoder, Result, Source};
use std::io::{Read, Seek};

const CHUNK: usize = 1024;

fn ns_to_frames(ns: u64, rate: u32) -> u64 {
    (u128::from(ns) * u128::from(rate) / u128::from(SECOND)) as u64
}

pub(super) struct Audio<R> {
    source: Source<R>,
    decoder: Option<AudioDecoder>,
    track: u64,
    delay: u64,
    scale_ns: u64,
    pub sample_rate: u32,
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
    pub fn new(mut source: Source<R>) -> Result<Self> {
        let (track, delay, scale_ns) = {
            let facts = source.track_facts()?;
            let track = facts
                .tracks
                .into_iter()
                .find(|track| track.kind == 2 && matches!(track.codec, "A_OPUS" | "A_AAC"))
                .ok_or("no supported audio track")?;
            (track.number, track.codec_delay_ns, facts.scale_ns)
        };
        source.select_track(track);
        let probe = source.audio_decoder()?;
        let sample_rate = probe.sample_rate();
        let channels = probe.channels();
        Ok(Self {
            track,
            delay,
            scale_ns,
            sample_rate,
            channels,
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
        let mut decoder = self.source.audio_decoder()?;
        if found && keyframe > 0 {
            decoder.clear_pre_skip();
        }
        self.decoder = Some(decoder);
        self.origin_ns = at;
        self.origin = ns_to_frames(at, self.sample_rate);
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
        self.ramp_remaining = (self.sample_rate / 100).max(1) as u16;
    }

    fn prefill_frames(&self) -> u64 {
        u64::from(self.sample_rate) / 5
    }

    fn preroll_frames(&self) -> u64 {
        u64::from(self.sample_rate) * 80 / 1000
    }

    fn fade_frames(&self) -> u64 {
        (u64::from(self.sample_rate) * 20 / 1000).max(1)
    }

    /// An independent demux cursor lets audio prefill and recover without
    /// queueing full-size pictures or discarding video decoder references.
    pub fn pump(&mut self, sink: &mut impl SoundSink, reading: SoundReading) -> Result<bool> {
        let heard = if self.running && reading.valid {
            reading.frames
        } else {
            0
        };
        let limit = self
            .origin
            .saturating_add(heard)
            .saturating_add(self.prefill_frames());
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
            self.decoder
                .as_mut()
                .ok_or("audio decoder is not primed")?
                .submit_presentation(
                    packet.as_packet(),
                    self.scale_ns,
                    self.delay,
                    |start_frame, pcm| {
                        self.pending_start = start_frame;
                        self.preroll_start.get_or_insert(self.pending_start);
                        self.pending.extend_from_slice(pcm);
                        Ok(())
                    },
                )?;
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
                .decoder
                .as_ref()
                .is_none_or(AudioDecoder::needs_opus_fade)
            && self
                .preroll_start
                .is_none_or(|start| self.origin.saturating_sub(start) < self.preroll_frames());
        let fade_len = self.fade_frames() as f32;
        let gain_step = if self.ramp_remaining == 0 {
            0.0
        } else {
            (self.gain_target - self.gain) / f32::from(self.ramp_remaining)
        };
        let mut output = vec![0.0; frames * self.channels];
        for frame in 0..frames {
            let mut gain =
                self.gain + gain_step * f32::from((frame as u16 + 1).min(self.ramp_remaining));
            if fade {
                gain *= ((self.cursor - self.origin + frame as u64) as f32 / fade_len).min(1.0);
            }
            for channel in 0..self.channels {
                let index = frame * self.channels + channel;
                output[index] = samples.get(index).copied().unwrap_or(0.0) * gain;
            }
        }
        let accepted = sink.write(&output)?;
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
