use crate::{DecodedFrame, Result};
#[cfg(feature = "mp4")]
use craft_audio::aac;
#[cfg(feature = "mp4")]
use craft_media::isobmff::AvcConfig;
use media_opus::{Channels, Decoder as _};
use media_webm::Packet;
use std::sync::Arc;

pub const MAX_PICTURES: u64 = 500_000;

/// Selects one AV1 or H.264 track. Decoded picture timestamps are in nanoseconds.
pub struct VideoDecoder {
    track: u64,
    scale_ns: u64,
    codec: VideoCodec,
}

enum VideoCodec {
    Av1(media_av1::Decoder),
    #[cfg(feature = "mp4")]
    Avc {
        decoder: craft_video::h264::decode::Decoder,
        length_size: u8,
        emitted: u64,
    },
}

impl VideoDecoder {
    pub fn new(track: u64, scale_ns: u64, threads: u8) -> Result<Self> {
        Ok(Self {
            track,
            scale_ns,
            codec: VideoCodec::Av1(media_av1::Decoder::new(threads, MAX_PICTURES)?),
        })
    }

    #[cfg(feature = "mp4")]
    pub fn new_avc(track: u64, scale_ns: u64, avcc: &[u8], threads: u8) -> Result<Self> {
        let config = AvcConfig::parse(avcc)?;
        for nal in &config.sps {
            crate::mp4::check_sps(nal, None)?;
        }
        let mut decoder =
            craft_video::h264::decode::Decoder::with_threads(usize::from(threads.max(1)));
        decoder.configure_avcc(avcc)?;
        Ok(Self {
            track,
            scale_ns,
            codec: VideoCodec::Avc {
                decoder,
                length_size: config.length_size,
                emitted: 0,
            },
        })
    }

    /// Submit a packet, ignoring packets for other tracks.
    pub fn submit(
        &mut self,
        packet: Packet<'_>,
        mut emit: impl FnMut(DecodedFrame) -> Result<()>,
    ) -> Result<()> {
        if packet.track != self.track {
            return Ok(());
        }
        let ns = timestamp_ns(packet.timestamp, self.scale_ns)?;
        match &mut self.codec {
            VideoCodec::Av1(decoder) => {
                with_output(emit, |emit| decoder.submit(packet.data, ns, emit))
            }
            #[cfg(feature = "mp4")]
            VideoCodec::Avc {
                decoder,
                length_size,
                emitted,
            } => {
                crate::mp4::check_inband_sps(packet.data, *length_size, None)?;
                let pictures = decoder.decode(packet.data, ns)?;
                emit_avc_pictures(pictures, emitted, &mut emit)
            }
        }
    }

    pub(crate) fn submit_changes(
        &mut self,
        packet: Packet<'_>,
        previous: &mut Option<Arc<DecodedFrame>>,
        mut emit: impl FnMut(i64, Arc<DecodedFrame>) -> Result<()>,
    ) -> Result<()> {
        if packet.track != self.track {
            return Ok(());
        }
        let ns = timestamp_ns(packet.timestamp, self.scale_ns)?;
        match &mut self.codec {
            VideoCodec::Av1(decoder) => {
                let mut callback_error = None;
                let mut current = previous.clone();
                let result = decoder.submit_changes(packet.data, ns, previous, |pts, frame| {
                    if let Some(frame) = frame {
                        current = Some(frame);
                    }
                    let frame = current.as_ref().expect("first frame must be new");
                    emit(pts, frame.clone()).map_err(|error| {
                        callback_error = Some(error);
                        media_av1::Error("video output callback stopped".into())
                    })
                });
                callback_error.map_or_else(|| result.map_err(Into::into), Err)
            }
            #[cfg(feature = "mp4")]
            VideoCodec::Avc {
                decoder,
                length_size,
                emitted,
            } => {
                crate::mp4::check_inband_sps(packet.data, *length_size, None)?;
                let pictures = decoder.decode(packet.data, ns)?;
                emit_avc_pictures(pictures, emitted, &mut |frame| {
                    let pts = frame.timestamp_ns;
                    let shared = match previous.as_ref() {
                        Some(last) if same_picture(last, &frame) => last.clone(),
                        _ => {
                            let arc = Arc::new(frame);
                            *previous = Some(arc.clone());
                            arc
                        }
                    };
                    emit(pts, shared)
                })
            }
        }
    }

    pub fn finish(&mut self, mut emit: impl FnMut(DecodedFrame) -> Result<()>) -> Result<()> {
        match &mut self.codec {
            VideoCodec::Av1(decoder) => with_output(emit, |emit| decoder.finish(emit)),
            #[cfg(feature = "mp4")]
            VideoCodec::Avc {
                decoder, emitted, ..
            } => {
                let pictures = decoder.flush();
                emit_avc_pictures(pictures, emitted, &mut emit)?;
                if let Some(error) = decoder.take_error() {
                    return Err(error.into());
                }
                Ok(())
            }
        }
    }

    pub(crate) fn configure(&mut self, obus: &[u8]) -> Result<()> {
        if let VideoCodec::Av1(decoder) = &mut self.codec {
            decoder.submit(obus, 0, |_| {
                Err(media_av1::Error(
                    "unexpected picture in AV1 configuration".into(),
                ))
            })?;
        }
        Ok(())
    }
}

#[cfg(feature = "mp4")]
fn emit_avc_pictures(
    pictures: Vec<craft_video::h264::decode::Picture>,
    emitted: &mut u64,
    emit: &mut impl FnMut(DecodedFrame) -> Result<()>,
) -> Result<()> {
    for picture in pictures {
        *emitted = emitted
            .checked_add(1)
            .filter(|&count| count <= MAX_PICTURES)
            .ok_or("FRAME_COUNT_LIMIT_EXCEEDED: AVC pictures exceed 500,000")?;
        emit(DecodedFrame {
            width: picture.width as usize,
            height: picture.height as usize,
            timestamp_ns: picture.pts,
            planes: [picture.y, picture.u, picture.v],
            primaries: u16::from(picture.color.primaries),
            transfer: u16::from(picture.color.transfer),
            matrix: u16::from(picture.color.matrix),
            full_range: picture.color.full_range,
        })?;
    }
    Ok(())
}

pub(crate) fn same_picture(left: &DecodedFrame, right: &DecodedFrame) -> bool {
    left.width == right.width
        && left.height == right.height
        && left.primaries == right.primaries
        && left.transfer == right.transfer
        && left.matrix == right.matrix
        && left.full_range == right.full_range
        && left.planes == right.planes
}

pub(crate) fn timestamp_ns(ticks: i64, scale_ns: u64) -> Result<i64> {
    (i128::from(ticks) * i128::from(scale_ns))
        .try_into()
        .map_err(|_| "TIMESTAMP_OVERFLOW".into())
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

    pub(crate) fn clear_pre_skip(&mut self) {
        self.skip = 0;
    }

    /// Decode one packet, applying discard padding, pre-skip and gain.
    pub fn submit(
        &mut self,
        packet: Packet<'_>,
        emit: impl FnOnce(&[f32]) -> Result<()>,
    ) -> Result<()> {
        self.submit_timed(packet, |_, samples| emit(samples))
    }

    pub(crate) fn submit_timed(
        &mut self,
        packet: Packet<'_>,
        emit: impl FnOnce(usize, &[f32]) -> Result<()>,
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
        emit(start_pad + skipped, samples)
    }
}

/// Selects one AAC-LC track. Output is interleaved float PCM at the track's rate.
#[cfg(feature = "mp4")]
pub struct AacDecoder {
    track: u64,
    decoder: aac::Decoder,
    sample_rate: u32,
    channels: usize,
    silence_frames: u64,
    skip_frames: u64,
    audio_frames: u64,
    interleaved: Vec<f32>,
}

#[cfg(feature = "mp4")]
impl AacDecoder {
    pub(crate) fn new(track: u64, decoder: aac::Decoder, plan: crate::mp4::AacPlan) -> Self {
        Self {
            track,
            decoder,
            sample_rate: plan.sample_rate,
            channels: plan.channels,
            silence_frames: plan.silence_frames as u64,
            skip_frames: plan.skip_frames as u64,
            audio_frames: plan.audio_frames as u64,
            interleaved: Vec::new(),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Decode one AAC packet, clipping to the edit list's presentation interval
    /// `[silence_frames, silence_frames + audio_frames)`.
    pub(crate) fn submit_presentation(
        &mut self,
        packet: Packet<'_>,
        emit: impl FnOnce(u64, &[f32]) -> Result<()>,
    ) -> Result<()> {
        if packet.track != self.track {
            return Ok(());
        }
        let pcm = self.decoder.decode(packet.data)?;
        let len = pcm.first().map_or(0, Vec::len);
        if pcm.len() != self.channels || len == 0 || pcm.iter().any(|plane| plane.len() != len) {
            return Err("MP4: inconsistent AAC channel layout".into());
        }
        let pts_ns = u64::try_from(packet.timestamp).map_err(|_| "MP4: negative AAC timestamp")?;
        let media_frame = ((u128::from(pts_ns) * u128::from(self.sample_rate) + 500_000_000)
            / 1_000_000_000) as i128;
        let silence = i128::from(self.silence_frames);
        let pres_start = silence + media_frame - i128::from(self.skip_frames);
        let clip_start = (silence - pres_start).clamp(0, len as i128) as usize;
        let clip_end =
            (silence + i128::from(self.audio_frames) - pres_start).clamp(0, len as i128) as usize;
        if clip_start >= clip_end {
            return Ok(());
        }
        let frames = clip_end - clip_start;
        self.interleaved.clear();
        self.interleaved.reserve(frames * self.channels);
        for frame in clip_start..clip_end {
            for plane in &pcm {
                self.interleaved.push(plane[frame]);
            }
        }
        let start_frame = (pres_start + clip_start as i128) as u64;
        emit(start_frame, &self.interleaved)
    }
}

/// Decodes either Opus (WebM) or AAC-LC (MP4) to interleaved float PCM.
pub enum AudioDecoder {
    Opus(OpusDecoder),
    #[cfg(feature = "mp4")]
    Aac(AacDecoder),
}

impl AudioDecoder {
    pub fn sample_rate(&self) -> u32 {
        match self {
            Self::Opus(_) => 48_000,
            #[cfg(feature = "mp4")]
            Self::Aac(decoder) => decoder.sample_rate(),
        }
    }

    pub fn channels(&self) -> usize {
        match self {
            Self::Opus(decoder) => decoder.channels(),
            #[cfg(feature = "mp4")]
            Self::Aac(decoder) => decoder.channels(),
        }
    }

    pub(crate) fn clear_pre_skip(&mut self) {
        if let Self::Opus(decoder) = self {
            decoder.clear_pre_skip();
        }
    }

    pub(crate) fn needs_opus_fade(&self) -> bool {
        matches!(self, Self::Opus(_))
    }

    pub(crate) fn submit_presentation(
        &mut self,
        packet: Packet<'_>,
        scale_ns: u64,
        delay_ns: u64,
        emit: impl FnOnce(u64, &[f32]) -> Result<()>,
    ) -> Result<()> {
        match self {
            Self::Opus(decoder) => {
                let channels = decoder.channels();
                let ns = timestamp_ns(packet.timestamp, scale_ns)?;
                let base = (i128::from(ns) - i128::from(delay_ns)) * 48_000 / 1_000_000_000;
                decoder.submit_timed(packet, |skip, pcm| {
                    let start = base + skip as i128;
                    let drop = usize::try_from((-start).max(0)).unwrap_or(usize::MAX);
                    let pcm = &pcm[drop.saturating_mul(channels).min(pcm.len())..];
                    if !pcm.is_empty() {
                        emit(start.max(0) as u64, pcm)?;
                    }
                    Ok(())
                })
            }
            #[cfg(feature = "mp4")]
            Self::Aac(decoder) => decoder.submit_presentation(packet, emit),
        }
    }
}
