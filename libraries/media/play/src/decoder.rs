use crate::{DecodedFrame, Result};
use media_opus::{Channels, Decoder as _};
use media_webm::Packet;
use std::sync::Arc;

pub const MAX_PICTURES: u64 = 500_000;

/// Selects one AV1 track. Decoded picture timestamps are in nanoseconds.
pub struct VideoDecoder {
    track: u64,
    scale_ns: u64,
    decoder: media_av1::Decoder,
}

impl VideoDecoder {
    pub fn new(track: u64, scale_ns: u64, threads: u8) -> Result<Self> {
        Self::new_with_delay(track, scale_ns, threads, 1)
    }

    pub fn new_with_delay(
        track: u64,
        scale_ns: u64,
        threads: u8,
        max_frame_delay: u8,
    ) -> Result<Self> {
        Ok(Self {
            track,
            scale_ns,
            decoder: media_av1::Decoder::new_with_delay(threads, max_frame_delay, MAX_PICTURES)?,
        })
    }

    /// Submit a packet, ignoring packets for other tracks.
    pub fn submit(
        &mut self,
        packet: Packet<'_>,
        emit: impl FnMut(DecodedFrame) -> Result<()>,
    ) -> Result<()> {
        if packet.track != self.track {
            return Ok(());
        }
        let ns = (i128::from(packet.timestamp) * i128::from(self.scale_ns))
            .try_into()
            .map_err(|_| "TIMESTAMP_OVERFLOW")?;
        with_output(emit, |emit| self.decoder.submit(packet.data, ns, emit))
    }

    pub fn submit_changes(
        &mut self,
        packet: Packet<'_>,
        previous: &mut Option<Arc<DecodedFrame>>,
        mut emit: impl FnMut(i64, Option<Arc<DecodedFrame>>) -> Result<()>,
    ) -> Result<()> {
        if packet.track != self.track {
            return Ok(());
        }
        let ns = (i128::from(packet.timestamp) * i128::from(self.scale_ns))
            .try_into()
            .map_err(|_| "TIMESTAMP_OVERFLOW")?;
        let mut callback_error = None;
        let result = self
            .decoder
            .submit_changes(packet.data, ns, previous, |ts, frame| {
                emit(ts, frame).map_err(|error| {
                    callback_error = Some(error);
                    media_av1::Error("video output callback stopped".into())
                })
            });
        callback_error.map_or_else(|| result.map_err(Into::into), Err)
    }

    pub fn finish(&mut self, emit: impl FnMut(DecodedFrame) -> Result<()>) -> Result<()> {
        with_output(emit, |emit| self.decoder.finish(emit))
    }

    pub fn finish_changes(
        &mut self,
        previous: &mut Option<Arc<DecodedFrame>>,
        mut emit: impl FnMut(i64, Option<Arc<DecodedFrame>>) -> Result<()>,
    ) -> Result<()> {
        let mut callback_error = None;
        let result = self.decoder.finish_changes(previous, |ts, frame| {
            emit(ts, frame).map_err(|error| {
                callback_error = Some(error);
                media_av1::Error("video output callback stopped".into())
            })
        });
        callback_error.map_or_else(|| result.map_err(Into::into), Err)
    }

    pub fn configure(&mut self, obus: &[u8]) -> Result<()> {
        self.decoder.submit(obus, 0, |_| {
            Err(media_av1::Error(
                "unexpected picture in AV1 configuration".into(),
            ))
        })?;
        Ok(())
    }
}

fn with_output(
    mut emit: impl FnMut(DecodedFrame) -> Result<()>,
    decode: impl FnOnce(
        &mut dyn FnMut(DecodedFrame) -> std::result::Result<(), media_av1::Error>,
    ) -> std::result::Result<(), media_av1::Error>,
) -> Result<()> {
    let mut callback_error = None;
    let result = decode(&mut |frame| {
        emit(frame).map_err(|error| {
            callback_error = Some(error);
            media_av1::Error("video output callback stopped".into())
        })
    });
    callback_error.map_or_else(|| result.map_err(Into::into), Err)
}

/// Fields of a mono or stereo OpusHead (mapping family 0).
pub struct OpusInfo {
    pub channels: Channels,
    pub pre_skip: u16,
    /// Linear output gain.
    pub gain: f32,
}

impl OpusInfo {
    pub fn parse(h: &[u8]) -> Result<Self> {
        // A later minor version may append fields.
        if h.len() < 19 || &h[..8] != b"OpusHead" || h[8] > 15 || h[18] != 0 {
            return Err("unsupported OpusHead".into());
        }
        let channels = match h[9] {
            1 => Channels::Mono,
            2 => Channels::Stereo,
            _ => return Err("unsupported Opus channels".into()),
        };
        Ok(Self {
            channels,
            pre_skip: u16::from_le_bytes([h[10], h[11]]),
            gain: 10f32.powf(f32::from(i16::from_le_bytes([h[16], h[17]])) / (256.0 * 20.0)),
        })
    }
}

/// Selects one Opus track. Output is interleaved 48 kHz float PCM.
pub struct OpusDecoder {
    track: u64,
    channels: usize,
    skip: usize,
    gain: f32,
    decoder: media_opus::OpusDecoder,
}

impl OpusDecoder {
    pub fn new(track: u64, codec_private: &[u8]) -> Result<Self> {
        let head = OpusInfo::parse(codec_private)?;
        Ok(Self {
            track,
            channels: head.channels.count(),
            skip: usize::from(head.pre_skip),
            gain: head.gain,
            decoder: media_opus::OpusDecoder::new(head.channels)?,
        })
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Decode one packet, applying discard padding, pre-skip and gain.
    pub fn submit(
        &mut self,
        packet: Packet<'_>,
        emit: impl FnOnce(&[f32]) -> Result<()>,
    ) -> Result<()> {
        if packet.track != self.track {
            return Ok(());
        }
        let mut pcm = self.decoder.decode(Some(packet.data))?.pcm;
        let absolute_padding = packet
            .discard_padding_ns
            .checked_abs()
            .ok_or("TIMESTAMP_OVERFLOW: discard padding")?;
        let padding = ((absolute_padding as u128 * 48_000 + 500_000_000) / 1_000_000_000) as usize;
        let n = self.channels;
        let len = pcm.len() / n;
        if padding > len {
            return Err("Opus discard padding exceeds packet".into());
        }
        let start_pad = if packet.discard_padding_ns < 0 {
            padding
        } else {
            0
        };
        let end_pad = if packet.discard_padding_ns > 0 {
            padding
        } else {
            0
        };
        let skipped = self.skip.min(len - start_pad - end_pad);
        self.skip -= skipped;
        let samples = &mut pcm[(start_pad + skipped) * n..(len - end_pad) * n];
        for sample in &mut *samples {
            *sample *= self.gain;
        }
        emit(samples)
    }
}
