use super::{OutputBudget, Result, charge_wav_header};
use craft_audio::aac;
use craft_media::isobmff::{self, CodecConfig, Mp4File, Track, TrackKind};
use craft_video::h264::decode::Decoder;
use media_av1::DecodedFrame;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{BufWriter, Write},
};

pub(super) struct Source<'a> {
    file: &'a File,
    movie: Mp4File,
}

impl<'a> Source<'a> {
    pub(super) fn open(file: &'a File) -> Result<Self> {
        let movie = isobmff::open(file)?;
        if movie.timescale == 0 {
            return Err("MP4: zero movie timescale".into());
        }
        Ok(Self { file, movie })
    }

    pub(super) fn has_hevc(&self) -> bool {
        self.movie
            .tracks
            .iter()
            .flat_map(|t| &t.entries)
            .any(|entry| matches!(&entry.format.0, b"hvc1" | b"hev1" | b"dvh1" | b"dvhe"))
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
        Err(match kind {
            TrackKind::Video => "MP4: no H.264 track",
            _ => "MP4: no AAC track",
        }
        .into())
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
            return Err("FRAME_COUNT_LIMIT_EXCEEDED: MP4 video sample count".into());
        }
        let duration = track.samples.first().map(|s| s.duration).filter(|d| *d > 0);
        let rate = duration
            .filter(|d| track.samples.iter().all(|s| s.duration == *d))
            .map(|d| f64::from(track.timescale) / f64::from(d));
        let interval = duration.map(|d| u64::from(d) * 1_000_000_000 / u64::from(track.timescale));
        Ok((rate, interval, count))
    }

    pub(super) fn video(&self, mut emit: impl FnMut(DecodedFrame) -> Result<()>) -> Result<()> {
        let (index, track, config) = self.avc()?;
        let mut decoder = Decoder::with_threads(4);
        decoder.configure_avcc(&config.to_bytes())?;
        let mut count = 0;
        let mut emit_pictures = |pictures: Vec<craft_video::h264::decode::Picture>| -> Result<()> {
            for picture in pictures {
                emit(DecodedFrame {
                    width: picture.width as usize,
                    height: picture.height as usize,
                    timestamp_ns: picture.pts,
                    planes: [picture.y, picture.u, picture.v],
                })?;
                count += 1;
            }
            Ok(())
        };
        for (i, sample) in track.samples.iter().enumerate() {
            let pts = i128::from(sample.pts) + i128::from(track.edit_offset);
            let ns = (pts * 1_000_000_000 / i128::from(track.timescale))
                .try_into()
                .map_err(|_| "TIMESTAMP_OVERFLOW")?;
            let data = self.movie.read_sample(self.file, index, i)?;
            emit_pictures(decoder.decode(&data, ns)?)?;
        }
        emit_pictures(decoder.flush())?;
        if let Some(error) = decoder.take_error() {
            return Err(error.into());
        }
        if count != track.samples.len() {
            return Err("MP4: expected one 8-bit 4:2:0 picture per AVC sample".into());
        }
        Ok(())
    }

    pub(super) fn audio(&self, output: &mut File, budget: &mut OutputBudget) -> Result<()> {
        let (index, track, config) = self.track(TrackKind::Audio, |codec| match codec {
            CodecConfig::Aac(config) => Some(config),
            _ => None,
        })?;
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
        let (mut skip, frames) = match track.edits.as_slice() {
            [] => (0, rescale(track.duration, track.timescale)?),
            [edit] if edit.media_time >= 0 && edit.media_rate == 0x0001_0000 => (
                rescale(edit.media_time as u64, track.timescale)?,
                rescale(edit.segment_duration, self.movie.timescale)?,
            ),
            _ => return Err("MP4: unsupported AAC edit list".into()),
        };
        charge_wav_header(spec, budget)?;
        let payload = (frames as u64)
            .checked_mul(channels as u64 * 4)
            .filter(|bytes| *bytes <= u64::from(u32::MAX) - 128)
            .ok_or("OUTPUT_LIMIT_EXCEEDED: float WAV size")?;
        budget.charge(payload)?;
        let mut remaining = frames;
        let mut buffered = BufWriter::new(output);
        let mut writer = hound::WavWriter::new(&mut buffered, spec)?;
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

pub(super) fn probe(file: &File) -> super::Result<Value> {
    let movie = isobmff::open(file)?;
    if movie.timescale == 0 {
        return Err("MP4: zero movie timescale".into());
    }
    let mut tracks = Vec::new();
    let mut frames = 0;
    let mut packets = 0;
    let mut keyframes = 0;
    for track in &movie.tracks {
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
        .read_chapters(file)?
        .iter()
        .map(|chapter| json!({"t": chapter.start as f64 / timescale, "title": chapter.title}))
        .collect();
    Ok(json!({
        "container": "mp4", "duration": movie.duration as f64 / timescale,
        "tracks": tracks, "chapters": chapters, "frames": frames,
        "packets": packets, "keyframes": keyframes, "cues": 0
    }))
}

pub(super) fn hevc(file: &File) -> Result<bool> {
    Ok(Source::open(file)?.has_hevc())
}
