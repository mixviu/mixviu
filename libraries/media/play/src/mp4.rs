use crate::{DecodedFrame, Result, hint::VideoInputError};
use craft_audio::aac;
use craft_media::bitstream::unescape_rbsp;
use craft_media::isobmff::{self, CodecConfig, Mp4File, Track, TrackKind};
use craft_video::h264::decode::{Decoder, params::Sps};
use std::fs::File;

mod preflight;
pub use preflight::{EntryLimit, MAX_SAMPLES};

pub const INPUT_LIMIT: u64 = 256 * 1024 * 1024;

fn open(file: &File, input_limit: u64) -> Result<Mp4File> {
    let len = file.metadata()?.len();
    if len > input_limit {
        return Err(format!(
            "INPUT_LIMIT: MP4 input exceeds {} MiB",
            input_limit / (1024 * 1024)
        )
        .into());
    }
    preflight::check(file, len)?;
    let movie = isobmff::open(file)?;
    if movie.timescale == 0 {
        return Err("MP4: zero movie timescale".into());
    }
    // Check every sample, including chapter data and tracks probe only counts.
    if movie
        .tracks
        .iter()
        .flat_map(|t| &t.samples)
        .any(|s| s.offset > len || u64::from(s.size) > len - s.offset)
    {
        return Err("MP4: sample size or offset exceeds remaining input".into());
    }
    Ok(movie)
}

#[derive(Debug)]
pub struct UnsupportedEdit(pub &'static str);

impl std::fmt::Display for UnsupportedEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MP4: unsupported {} edit list", self.0)
    }
}

impl std::error::Error for UnsupportedEdit {}

#[derive(Debug)]
pub struct NegativeVideoTimestamp;

impl std::fmt::Display for NegativeVideoTimestamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MP4: negative AVC presentation timestamps are unsupported")
    }
}

impl std::error::Error for NegativeVideoTimestamp {}

// Accept one normal-speed media segment with an optional leading empty edit.
fn edits<'a>(track: &'a Track, kind: &'static str) -> Result<(u64, Option<&'a isobmff::Edit>)> {
    let media = |e: &isobmff::Edit| e.media_time >= 0 && e.media_rate == 0x0001_0000;
    match track.edits.as_slice() {
        [] => Ok((0, None)),
        [e] if media(e) => Ok((0, Some(e))),
        [gap, e] if gap.media_time == -1 && gap.media_rate == 0x0001_0000 && media(e) => {
            Ok((gap.segment_duration, Some(e)))
        }
        _ => Err(UnsupportedEdit(kind).into()),
    }
}

fn check_sps(nal: &[u8], remaining: Option<u64>) -> Result<()> {
    if nal.len() > u16::MAX as usize || nal.first().is_none_or(|header| header & 31 != 7) {
        return Err("MP4: invalid AVC sequence parameter set".into());
    }
    let sps = Sps::parse(&unescape_rbsp(&nal[1..]))?;
    if !sps.frame_mbs_only
        || sps.chroma_format_idc != 1
        || sps.bit_depth_luma != 8
        || sps.bit_depth_chroma != 8
    {
        return Err("MP4: expected progressive 8-bit 4:2:0 AVC".into());
    }
    // Use coded dimensions: the decoder allocates the macroblock grid before cropping.
    let width = u64::from(sps.width());
    let height = u64::from(sps.height());
    if width > 8192 || height > 8192 {
        return Err("MP4: AVC coded dimensions exceed 8192x8192".into());
    }
    if let Some(remaining) = remaining
        && width * height * 3 / 2 > remaining
    {
        return Err("OUTPUT_LIMIT_EXCEEDED: decode-memory admission requires one AVC frame to fit the remaining output budget".into());
    }
    Ok(())
}

pub struct AacPlan {
    pub sample_rate: u32,
    pub channels: usize,
    pub silence_frames: usize,
    pub audio_frames: usize,
}

pub struct Source<'a> {
    file: &'a File,
    movie: Mp4File,
}

impl<'a> Source<'a> {
    pub fn open(file: &'a File) -> Result<Self> {
        Self::open_with_limit(file, INPUT_LIMIT)
    }

    pub fn open_with_limit(file: &'a File, input_limit: u64) -> Result<Self> {
        let movie = open(file, input_limit)?;
        Ok(Self { file, movie })
    }

    pub fn movie(&self) -> &Mp4File {
        &self.movie
    }

    pub fn file(&self) -> &'a File {
        self.file
    }

    pub fn has_hevc(&self) -> bool {
        self.movie
            .tracks
            .iter()
            .flat_map(|t| &t.entries)
            .any(|entry| matches!(&entry.format.0, b"hvc1" | b"hev1" | b"dvh1" | b"dvhe"))
    }

    pub fn is_audio_only(&self) -> bool {
        self.movie.tracks.iter().all(|t| t.kind != TrackKind::Video)
            && self.movie.tracks.iter().any(|t| {
                t.kind == TrackKind::Audio
                    && t.entries
                        .first()
                        .is_some_and(|entry| matches!(entry.codec, CodecConfig::Aac(_)))
            })
    }

    fn track<'b, C>(
        &'b self,
        kind: TrackKind,
        config: impl Fn(&'b CodecConfig) -> Option<&'b C>,
    ) -> Result<(usize, &'b Track, &'b C)> {
        for (index, track) in self
            .movie
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.kind == kind)
        {
            let Some(codec) = track.entries.first().and_then(|entry| config(&entry.codec)) else {
                continue;
            };
            if track.timescale == 0 || track.samples.iter().any(|s| s.description_index != 1) {
                return Err("MP4: zero track timescale or changing sample description".into());
            }
            return Ok((index, track, codec));
        }
        if kind == TrackKind::Video {
            return Err(VideoInputError::NoAvc.into());
        }
        Err("MP4: no AAC track".into())
    }

    fn avc(&self) -> Result<(usize, &Track, &isobmff::AvcConfig)> {
        self.track(TrackKind::Video, |codec| match codec {
            CodecConfig::Avc(config) => Some(config),
            _ => None,
        })
    }

    pub fn video_info(&self) -> Result<(Option<f64>, Option<u64>, u64)> {
        let (_, track, _) = self.avc()?;
        let count = track.samples.len() as u64;
        if count > 500_000 {
            return Err("FRAME_COUNT_LIMIT_EXCEEDED: MP4 video exceeds 500,000 samples".into());
        }
        let duration = track.samples.first().map(|s| s.duration).filter(|d| *d > 0);
        let rate = duration
            .filter(|d| track.samples.iter().all(|s| s.duration == *d))
            .map(|d| f64::from(track.timescale) / f64::from(d));
        let interval = duration.map(|d| u64::from(d) * 1_000_000_000 / u64::from(track.timescale));
        Ok((rate, interval, count))
    }

    pub fn video<B>(
        &self,
        budget: &mut B,
        mut remaining: impl FnMut(&B) -> Option<u64>,
        mut emit: impl FnMut(DecodedFrame, &mut B) -> Result<()>,
    ) -> Result<()> {
        let (index, track, config) = self.avc()?;
        if let (_, Some(edit)) = edits(track, "AVC")? {
            // A composition shift is supported. Cutting pictures out of a
            // video segment would require decoding and discarding preroll.
            let start = i128::from(edit.media_time);
            let scale = i128::from(self.movie.timescale);
            let duration = (i128::from(edit.segment_duration) * i128::from(track.timescale)
                + scale / 2)
                / scale;
            if track.samples.iter().any(|s| {
                let pts = i128::from(s.pts);
                pts < start || pts + i128::from(s.duration) > start + duration
            }) {
                return Err(UnsupportedEdit("AVC trimming").into());
            }
        }
        for nal in &config.sps {
            check_sps(nal, remaining(budget))?;
        }
        let mut decoder = Decoder::with_threads(4);
        decoder.configure_avcc(&config.to_bytes())?;
        let mut count = 0;
        let mut emit_pictures = |pictures: Vec<craft_video::h264::decode::Picture>,
                                 budget: &mut B|
         -> Result<()> {
            for picture in pictures {
                emit(
                    DecodedFrame {
                        width: picture.width as usize,
                        height: picture.height as usize,
                        timestamp_ns: picture.pts,
                        planes: [picture.y, picture.u, picture.v],
                        primaries: u16::from(picture.color.primaries),
                        transfer: u16::from(picture.color.transfer),
                        matrix: u16::from(picture.color.matrix),
                        full_range: picture.color.full_range,
                    },
                    budget,
                )?;
                count += 1;
            }
            Ok(())
        };
        for (i, sample) in track.samples.iter().enumerate() {
            // craft-media converts the leading empty edit into track ticks and
            // subtracts the first media edit's start time.
            let pts = i128::from(sample.pts) + i128::from(track.edit_offset);
            if pts < 0 {
                return Err(NegativeVideoTimestamp.into());
            }
            let ns = (pts * 1_000_000_000 / i128::from(track.timescale))
                .try_into()
                .map_err(|_| "TIMESTAMP_OVERFLOW")?;
            let data = self.movie.read_sample(self.file, index, i)?;
            // avc3 and some avc1 streams can replace parameter sets in-band.
            let n = usize::from(config.length_size);
            let mut rest = data.as_slice();
            while !rest.is_empty() {
                let prefix = rest.get(..n).ok_or("MP4: truncated AVC NAL length")?;
                let len = prefix
                    .iter()
                    .fold(0usize, |v, &b| (v << 8) | usize::from(b));
                let (nal, tail) = rest[n..]
                    .split_at_checked(len)
                    .ok_or("MP4: truncated AVC NAL")?;
                if nal.first().is_some_and(|header| header & 31 == 7) {
                    check_sps(nal, remaining(budget))?;
                }
                rest = tail;
            }
            emit_pictures(decoder.decode(&data, ns)?, budget)?;
        }
        emit_pictures(decoder.flush(), budget)?;
        if let Some(error) = decoder.take_error() {
            return Err(error.into());
        }
        if count != track.samples.len() {
            return Err("MP4: expected one 8-bit 4:2:0 picture per AVC sample".into());
        }
        Ok(())
    }

    fn aac(&self) -> Result<(usize, &Track, &isobmff::AacConfig)> {
        self.track(TrackKind::Audio, |codec| match codec {
            CodecConfig::Aac(config) => Some(config),
            _ => None,
        })
    }

    pub fn check_audio_edits(&self) -> Result<()> {
        let (_, track, _) = self.aac()?;
        edits(track, "AAC")?;
        Ok(())
    }

    pub fn audio<B>(
        &self,
        state: &mut B,
        on_plan: impl FnOnce(AacPlan, &mut B) -> Result<()>,
        mut on_pcm: impl FnMut(&[Vec<f32>], usize, usize, &mut B) -> Result<()>,
    ) -> Result<()> {
        let (index, track, config) = self.aac()?;
        let mut decoder = aac::Decoder::new(&config.asc)?;
        let rate = decoder.sample_rate();
        let channels = decoder.channels();
        let rescale = |ticks: u64, timescale: u32| -> Result<usize> {
            let scale = u128::from(timescale);
            Ok(((u128::from(ticks) * u128::from(rate) + scale / 2) / scale).try_into()?)
        };
        // The audio edit removes encoder priming and padded tail. Decode
        // priming packets first so the AAC overlap window is reconstructed.
        let (gap, edit) = edits(track, "AAC")?;
        let (mut skip, frames) = match edit {
            None => (0, rescale(track.duration, track.timescale)?),
            Some(edit) => (
                rescale(edit.media_time as u64, track.timescale)?,
                rescale(edit.segment_duration, self.movie.timescale)?,
            ),
        };
        let silence = rescale(gap, self.movie.timescale)?;
        on_plan(
            AacPlan {
                sample_rate: rate,
                channels,
                silence_frames: silence,
                audio_frames: frames,
            },
            state,
        )?;
        let mut remaining = frames;
        for i in 0..track.samples.len() {
            if remaining == 0 {
                break;
            }
            let data = self.movie.read_sample(self.file, index, i)?;
            let pcm = decoder.decode(&data)?;
            let len = pcm.first().map_or(0, Vec::len);
            if pcm.len() != channels || len == 0 || pcm.iter().any(|plane| plane.len() != len) {
                return Err("MP4: inconsistent AAC channel layout".into());
            }
            let start = skip.min(len);
            skip -= start;
            let n = (len - start).min(remaining);
            on_pcm(&pcm, start, n, state)?;
            remaining -= n;
        }
        if remaining != 0 {
            return Err("MP4: AAC track is shorter than its declared duration".into());
        }
        Ok(())
    }
}
