use super::{OutputBudget, Result, charge_wav_header};
use craft_audio::aac;
use craft_media::bitstream::unescape_rbsp;
use craft_media::isobmff::{self, CodecConfig, Mp4File, Track, TrackKind};
use craft_video::h264::decode::{Decoder, params::Sps};
use media_av1::DecodedFrame;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{BufWriter, Write},
};
mod preflight;
pub(super) use preflight::EntryLimit;

fn open(file: &File) -> Result<Mp4File> {
    let len = file.metadata()?.len();
    if len > super::INPUT_LIMIT {
        return Err("INPUT_LIMIT: MP4 input exceeds 256 MiB".into());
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
pub(super) struct UnsupportedEdit(&'static str);

impl std::fmt::Display for UnsupportedEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MP4: unsupported {} edit list", self.0)
    }
}

impl std::error::Error for UnsupportedEdit {}

#[derive(Debug)]
pub(super) struct NegativeVideoTimestamp;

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

fn check_sps(nal: &[u8], remaining: u64) -> Result<()> {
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
    if width * height * 3 / 2 > remaining {
        return Err("OUTPUT_LIMIT_EXCEEDED: decode-memory admission requires one AVC frame to fit the remaining output budget".into());
    }
    Ok(())
}

pub(super) struct Source<'a> {
    file: &'a File,
    movie: Mp4File,
}

impl<'a> Source<'a> {
    pub(super) fn open(file: &'a File) -> Result<Self> {
        let movie = open(file)?;
        Ok(Self { file, movie })
    }

    pub(super) fn has_hevc(&self) -> bool {
        self.movie
            .tracks
            .iter()
            .flat_map(|t| &t.entries)
            .any(|entry| matches!(&entry.format.0, b"hvc1" | b"hev1" | b"dvh1" | b"dvhe"))
    }

    pub(super) fn is_audio_only(&self) -> bool {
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
            return Err(super::VideoInputError::NoAvc.into());
        }
        Err("MP4: no AAC track".into())
    }

    fn avc(&self) -> Result<(usize, &Track, &isobmff::AvcConfig)> {
        self.track(TrackKind::Video, |codec| match codec {
            CodecConfig::Avc(config) => Some(config),
            _ => None,
        })
    }

    pub(super) fn video_info(&self) -> Result<(Option<f64>, Option<u64>, u64)> {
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

    pub(super) fn video(
        &self,
        budget: &mut OutputBudget,
        mut emit: impl FnMut(DecodedFrame, &mut OutputBudget) -> Result<()>,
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
            check_sps(nal, budget.limit - budget.used)?;
        }
        let mut decoder = Decoder::with_threads(4);
        decoder.configure_avcc(&config.to_bytes())?;
        let mut count = 0;
        let mut emit_pictures = |pictures: Vec<craft_video::h264::decode::Picture>,
                                 budget: &mut OutputBudget|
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
                    check_sps(nal, budget.limit - budget.used)?;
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

    pub(super) fn check_audio_edits(&self) -> Result<()> {
        let (_, track, _) = self.aac()?;
        edits(track, "AAC")?;
        Ok(())
    }

    pub(super) fn audio(&self, output: &mut File, budget: &mut OutputBudget) -> Result<()> {
        let (index, track, config) = self.aac()?;
        let mut decoder = aac::Decoder::new(&config.asc)?;
        let rate = decoder.sample_rate();
        let channels = decoder.channels();
        let spec = hound::WavSpec {
            channels: channels.try_into()?,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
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
        charge_wav_header(spec, budget)?;
        let payload = (frames as u64)
            .checked_add(silence as u64)
            .and_then(|n| n.checked_mul(channels as u64 * 4))
            .filter(|bytes| *bytes <= u64::from(u32::MAX) - 128)
            .ok_or("OUTPUT_LIMIT_EXCEEDED: float WAV size")?;
        budget.charge(payload)?;
        let mut remaining = frames;
        let mut buffered = BufWriter::new(output);
        let mut writer = hound::WavWriter::new(&mut buffered, spec)?;
        for _ in 0..silence {
            for _ in 0..channels {
                writer.write_sample(0.0f32)?;
            }
        }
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
            for frame in start..start + n {
                for plane in &pcm {
                    writer.write_sample(plane[frame])?;
                }
            }
            remaining -= n;
        }
        if remaining != 0 {
            return Err("MP4: AAC track is shorter than its declared duration".into());
        }
        writer.finalize()?;
        buffered.flush()?;
        Ok(())
    }
}

pub(super) fn probe(source: &Source<'_>) -> Result<Value> {
    let movie = &source.movie;
    let mut tracks = Vec::new();
    let mut frames = 0;
    let mut packets = 0;
    let mut keyframes = 0;
    for track in &movie.tracks {
        if !matches!(track.kind, TrackKind::Video | TrackKind::Audio) {
            continue;
        }
        let is_video = track.kind == TrackKind::Video;
        let samples = track.samples.len();
        packets += samples;
        if is_video {
            frames += samples;
            keyframes += track.samples.iter().filter(|sample| sample.is_sync).count();
        }
        let entry = track.entries.first();
        let codec = entry.map(|entry| match entry.codec {
            CodecConfig::Avc(_) => "V_MPEG4/ISO/AVC".into(),
            CodecConfig::Aac(_) => "A_AAC".into(),
            _ => String::from_utf8_lossy(&entry.format.0).into_owned(),
        });
        let audio = entry.and_then(|entry| entry.audio.as_ref());
        let sample_ticks: u64 = track.samples.iter().map(|s| u64::from(s.duration)).sum();
        let fps = (is_video && sample_ticks != 0 && track.timescale != 0)
            .then(|| samples as f64 * f64::from(track.timescale) / sample_ticks as f64);
        tracks.push(json!({
            "number": track.id, "codec": codec, "width": track.width, "height": track.height,
            "fps": fps, "sample_rate": audio.map(|a| a.sample_rate),
            "channels": audio.map(|a| a.channels), "packets": samples
        }));
    }
    let timescale = f64::from(movie.timescale);
    let chapters: Vec<_> = movie
        .read_chapters(source.file)?
        .iter()
        .map(|chapter| json!({"t": chapter.start as f64 / timescale, "title": chapter.title}))
        .collect();
    Ok(json!({
        "container": "mp4", "duration": movie.duration as f64 / timescale,
        "tracks": tracks, "chapters": chapters, "frames": frames,
        "packets": packets, "keyframes": keyframes, "cues": 0
    }))
}
