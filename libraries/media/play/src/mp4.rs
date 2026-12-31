use crate::{
    AacDecoder, DecodedFrame, OwnedPacket, Result, Track, TrackFacts, VideoDecoder,
    hint::VideoInputError,
};
use craft_audio::aac;
use craft_media::bitstream::unescape_rbsp;
use craft_media::isobmff::{
    self, ByteSource, CodecConfig, Mp4File, ReadSeekSource, Track as IsoTrack, TrackKind,
};
use craft_video::h264::decode::{
    Decoder,
    params::{Pps, Sps},
};
use std::{
    fs::File,
    io::{Read, Seek},
};

mod preflight;
pub use preflight::{EntryLimit, MAX_SAMPLES};

pub const INPUT_LIMIT: u64 = 256 * 1024 * 1024;
pub const PLAYBACK_INPUT_LIMIT: u64 = 4 * 1024 * 1024 * 1024;
pub const PLAYBACK_SAMPLE_LIMIT: u32 = 64 * 1024 * 1024;
const MAX_DISPLAY_SIDE: u32 = 16_384;

#[derive(Debug)]
pub struct Truncated;

impl std::fmt::Display for Truncated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MP4: truncated media data")
    }
}

impl std::error::Error for Truncated {}

fn open_source<S: ByteSource>(source: &S, input_limit: u64, partial: bool) -> Result<Mp4File> {
    let len = source.len();
    if len > input_limit {
        return Err(format!(
            "INPUT_LIMIT: MP4 input exceeds {} MiB",
            input_limit / (1024 * 1024)
        )
        .into());
    }
    let preflight = preflight::check(source, len, partial)?;
    let movie = isobmff::open(source)?;
    if movie.timescale == 0 {
        return Err("MP4: zero movie timescale".into());
    }
    // Check every sample, including chapter data and tracks probe only counts.
    // In partial playback mode, samples inside a truncated top-level mdat are
    // bounded by that mdat's declared extent and yield Truncated when read.
    let bound = if partial {
        preflight.truncated_mdat_end.unwrap_or(len)
    } else {
        len
    };
    if movie
        .tracks
        .iter()
        .flat_map(|t| &t.samples)
        .any(|s| s.offset > bound || u64::from(s.size) > bound - s.offset)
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
pub(crate) fn edits<'a>(
    track: &'a IsoTrack,
    kind: &'static str,
) -> Result<(u64, Option<&'a isobmff::Edit>)> {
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

pub(crate) fn check_video_edits(movie: &Mp4File, track: &IsoTrack) -> Result<()> {
    if let (_, Some(edit)) = edits(track, "AVC")? {
        // A composition shift is supported. Cutting pictures out of a
        // video segment would require decoding and discarding preroll.
        let start = i128::from(edit.media_time);
        let scale = i128::from(movie.timescale);
        let duration =
            (i128::from(edit.segment_duration) * i128::from(track.timescale) + scale / 2) / scale;
        if track.samples.iter().any(|s| {
            let pts = i128::from(s.pts);
            pts < start || pts + i128::from(s.duration) > start + duration
        }) {
            return Err(UnsupportedEdit("AVC trimming").into());
        }
    }
    Ok(())
}

pub(crate) fn check_sps(nal: &[u8], remaining: Option<u64>) -> Result<()> {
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

pub(crate) fn check_inband_sps(data: &[u8], length_size: u8, remaining: Option<u64>) -> Result<()> {
    let n = usize::from(length_size);
    let mut rest = data;
    while !rest.is_empty() {
        let prefix = rest.get(..n).ok_or("MP4: truncated AVC NAL length")?;
        let len = prefix
            .iter()
            .fold(0usize, |v, &b| (v << 8) | usize::from(b));
        let (nal, tail) = rest[n..]
            .split_at_checked(len)
            .ok_or("MP4: truncated AVC NAL")?;
        if nal.first().is_some_and(|header| header & 31 == 7) {
            check_sps(nal, remaining)?;
        }
        rest = tail;
    }
    Ok(())
}

pub struct AacPlan {
    pub sample_rate: u32,
    pub channels: usize,
    pub silence_frames: usize,
    pub skip_frames: usize,
    pub audio_frames: usize,
}

pub(crate) fn aac_plan(
    movie: &Mp4File,
    track: &IsoTrack,
    rate: u32,
    channels: usize,
) -> Result<AacPlan> {
    let rescale = |ticks: u64, timescale: u32| -> Result<usize> {
        let scale = u128::from(timescale);
        Ok(((u128::from(ticks) * u128::from(rate) + scale / 2) / scale).try_into()?)
    };
    let (gap, edit) = edits(track, "AAC")?;
    let (skip_frames, audio_frames) = match edit {
        None => (0, rescale(track.duration, track.timescale)?),
        Some(edit) => (
            rescale(edit.media_time as u64, track.timescale)?,
            rescale(edit.segment_duration, movie.timescale)?,
        ),
    };
    let silence_frames = rescale(gap, movie.timescale)?;
    Ok(AacPlan {
        sample_rate: rate,
        channels,
        silence_frames,
        skip_frames,
        audio_frames,
    })
}

fn has_hevc_tracks(movie: &Mp4File) -> bool {
    movie
        .tracks
        .iter()
        .flat_map(|t| &t.entries)
        .any(|entry| matches!(&entry.format.0, b"hvc1" | b"hev1" | b"dvh1" | b"dvhe"))
}

fn find_track<'b, C>(
    movie: &'b Mp4File,
    kind: TrackKind,
    config: impl Fn(&'b CodecConfig) -> Option<&'b C>,
) -> Result<(usize, &'b IsoTrack, &'b C)> {
    for (index, track) in movie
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

fn video_sample_pts_ns(track: &IsoTrack, sample: &isobmff::Sample) -> Result<i64> {
    let pts = i128::from(sample.pts) + i128::from(track.edit_offset);
    if pts < 0 {
        return Err(NegativeVideoTimestamp.into());
    }
    (pts * 1_000_000_000 / i128::from(track.timescale))
        .try_into()
        .map_err(|_| "TIMESTAMP_OVERFLOW".into())
}

fn audio_sample_pts_ns(track: &IsoTrack, sample: &isobmff::Sample) -> Result<i64> {
    (i128::from(sample.pts) * 1_000_000_000 / i128::from(track.timescale))
        .try_into()
        .map_err(|_| "TIMESTAMP_OVERFLOW".into())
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
        let movie = open_source(&file, input_limit, false)?;
        Ok(Self { file, movie })
    }

    pub fn movie(&self) -> &Mp4File {
        &self.movie
    }

    pub fn file(&self) -> &'a File {
        self.file
    }

    pub fn has_hevc(&self) -> bool {
        has_hevc_tracks(&self.movie)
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

    fn avc(&self) -> Result<(usize, &IsoTrack, &isobmff::AvcConfig)> {
        find_track(&self.movie, TrackKind::Video, |codec| match codec {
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
        check_video_edits(&self.movie, track)?;
        for nal in &config.sps {
            check_sps(nal, remaining(budget))?;
        }
        let mut decoder = Decoder::with_threads(4);
        decoder.configure_avcc(&config.to_bytes())?;
        let mut count = 0;
        let mut emit_pictures =
            |pictures: Vec<craft_video::h264::decode::Picture>, budget: &mut B| -> Result<()> {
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
            let ns = video_sample_pts_ns(track, sample)?;
            let data = self.movie.read_sample(self.file, index, i)?;
            // avc3 and some avc1 streams can replace parameter sets in-band.
            check_inband_sps(&data, config.length_size, remaining(budget))?;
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

    fn aac(&self) -> Result<(usize, &IsoTrack, &isobmff::AacConfig)> {
        find_track(&self.movie, TrackKind::Audio, |codec| match codec {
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
        // The audio edit removes encoder priming and padded tail. Decode
        // priming packets first so the AAC overlap window is reconstructed.
        let plan = aac_plan(&self.movie, track, rate, channels)?;
        let mut skip = plan.skip_frames;
        let mut remaining = plan.audio_frames;
        on_plan(plan, state)?;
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

fn active_sps(config: &isobmff::AvcConfig) -> Option<Sps> {
    let mut spss: [Option<Sps>; 32] = std::array::from_fn(|_| None);
    let mut first_id = None;
    for nal in &config.sps {
        if nal.len() > u16::MAX as usize || nal.first().is_none_or(|header| header & 31 != 7) {
            continue;
        }
        if let Ok(sps) = Sps::parse(&unescape_rbsp(&nal[1..])) {
            let id = sps.id as usize;
            if first_id.is_none() {
                first_id = Some(id);
            }
            spss[id] = Some(sps);
        }
    }
    for nal in &config.pps {
        if nal.len() > u16::MAX as usize || nal.first().is_none_or(|header| header & 31 != 8) {
            continue;
        }
        if let Ok(pps) = Pps::parse(&unescape_rbsp(&nal[1..]), &spss)
            && let Some(sps) = spss.get(pps.sps_id as usize).and_then(Option::as_ref)
        {
            return Some(sps.clone());
        }
    }
    first_id.and_then(|id| spss[id].clone())
}

fn sensible_display(coded_w: u32, coded_h: u32, w: u32, h: u32) -> bool {
    if w == 0 || h == 0 || w > MAX_DISPLAY_SIDE || h > MAX_DISPLAY_SIDE {
        return false;
    }
    let (cw, ch, w, h) = (
        u64::from(coded_w),
        u64::from(coded_h),
        u64::from(w),
        u64::from(h),
    );
    w * 4 >= cw
        && w <= cw * 4
        && h * 4 >= ch
        && h <= ch * 4
        && w * ch <= 4 * h * cw
        && h * cw <= 4 * w * ch
}

fn display_shape(
    coded_w: u32,
    coded_h: u32,
    tkhd_w: u32,
    tkhd_h: u32,
    sps_sar: Option<(u16, u16)>,
) -> (u32, u32) {
    if sensible_display(coded_w, coded_h, tkhd_w, tkhd_h) {
        return (tkhd_w, tkhd_h);
    }
    if let Some((sar_w, sar_h)) = sps_sar
        && sar_w > 0
        && sar_h > 0
        && sar_w != sar_h
    {
        let dw =
            (u64::from(coded_w) * u64::from(sar_w) + u64::from(sar_h) / 2) / u64::from(sar_h);
        if let Ok(dw) = u32::try_from(dw)
            && sensible_display(coded_w, coded_h, dw, coded_h)
        {
            return (dw, coded_h);
        }
    }
    (coded_w, coded_h)
}

fn track_rotation(track: &IsoTrack) -> u8 {
    if track.matrix[2] != 0 || track.matrix[5] != 0 {
        return 0;
    }
    track.display_rotation().unwrap_or(0)
}

struct TrackMeta {
    movie_index: usize,
    number: u64,
    kind: u64,
    codec: String,
    codec_private: Vec<u8>,
    width: u64,
    height: u64,
    display_width: u32,
    display_height: u32,
    rotation: u8,
    default_duration_ns: u64,
    sample_rate: f64,
    channels: u64,
}

/// Incremental MP4 reader used by `media_play::Source`. Reads only box headers
/// and movie tables on open, then reads one sample at a time on demand.
pub(crate) struct Mp4Reader<R> {
    source: ReadSeekSource<R>,
    movie: Mp4File,
    tracks: Vec<TrackMeta>,
    cursors: Vec<usize>,
    selected: Option<u64>,
}

impl<R: Read + Seek> Mp4Reader<R> {
    pub(crate) fn open(reader: R, input_limit: u64) -> Result<Self> {
        let source = ReadSeekSource::new(reader)?;
        let movie = open_source(&source, input_limit, true)?;
        if let Some(oversize) = movie
            .tracks
            .iter()
            .flat_map(|t| &t.samples)
            .find(|s| s.size > PLAYBACK_SAMPLE_LIMIT)
        {
            return Err(format!(
                "MP4: sample size {} bytes exceeds the {} MiB playback limit",
                oversize.size,
                PLAYBACK_SAMPLE_LIMIT / (1024 * 1024)
            )
            .into());
        }
        let mut tracks = Vec::new();
        for (movie_index, track) in movie.tracks.iter().enumerate() {
            let kind = match track.kind {
                TrackKind::Video => 1,
                TrackKind::Audio => 2,
                _ => continue,
            };
            let entry = track.entries.first();
            let (codec, codec_private) = match entry {
                Some(entry) if matches!(&entry.format.0, b"hvc1" | b"hev1" | b"dvh1" | b"dvhe") => {
                    ("V_MPEGH/ISO/HEVC".to_owned(), Vec::new())
                }
                Some(entry) => match &entry.codec {
                    CodecConfig::Avc(config) => ("V_MPEG4/ISO/AVC".to_owned(), config.to_bytes()),
                    CodecConfig::Aac(config) => ("A_AAC".to_owned(), config.asc.clone()),
                    _ => (
                        String::from_utf8_lossy(&entry.format.0).into_owned(),
                        Vec::new(),
                    ),
                },
                None => (String::new(), Vec::new()),
            };
            let default_duration_ns = if track.timescale > 0 {
                track
                    .samples
                    .first()
                    .map(|s| s.duration)
                    .filter(|&d| d > 0)
                    .map_or(0, |d| {
                        u64::from(d) * 1_000_000_000 / u64::from(track.timescale)
                    })
            } else {
                0
            };
            let (sample_rate, channels) = if kind == 2 {
                if let Some(entry) = entry
                    && let CodecConfig::Aac(config) = &entry.codec
                    && let Some((_, rate, ch)) = isobmff::parse_asc(&config.asc)
                {
                    (f64::from(rate), u64::from(ch))
                } else if let Some(audio) = entry.and_then(|e| e.audio.as_ref()) {
                    (audio.sample_rate, u64::from(audio.channels))
                } else {
                    (0.0, 0)
                }
            } else {
                (0.0, 0)
            };
            let (width, height, display_width, display_height, rotation) = if kind == 1 {
                if let Some(CodecConfig::Avc(config)) = entry.map(|e| &e.codec) {
                    if let Some(sps) = active_sps(config) {
                        let (_, _, coded_w, coded_h) = sps.crop_rect();
                        let (dw, dh) = display_shape(
                            coded_w,
                            coded_h,
                            track.width,
                            track.height,
                            sps.vui.as_ref().map(|v| v.sar),
                        );
                        (
                            u64::from(coded_w),
                            u64::from(coded_h),
                            dw,
                            dh,
                            track_rotation(track),
                        )
                    } else {
                        (0, 0, 0, 0, 0)
                    }
                } else {
                    let video = entry.and_then(|e| e.video.as_ref());
                    let w = if track.width > 0 {
                        track.width
                    } else {
                        video.map_or(0, |v| u32::from(v.width))
                    };
                    let h = if track.height > 0 {
                        track.height
                    } else {
                        video.map_or(0, |v| u32::from(v.height))
                    };
                    (u64::from(w), u64::from(h), w, h, 0)
                }
            } else {
                (0, 0, 0, 0, 0)
            };
            tracks.push(TrackMeta {
                movie_index,
                number: u64::from(track.id),
                kind,
                codec,
                codec_private,
                width,
                height,
                display_width,
                display_height,
                rotation,
                default_duration_ns,
                sample_rate,
                channels,
            });
        }
        let cursors = vec![0; tracks.len()];
        Ok(Self {
            source,
            movie,
            tracks,
            cursors,
            selected: None,
        })
    }

    pub(crate) fn has_hevc(&self) -> bool {
        has_hevc_tracks(&self.movie)
    }

    pub(crate) fn video_display(
        &self,
        track_number: u64,
        coded_w: u32,
        coded_h: u32,
    ) -> (u32, u32, u8) {
        self.tracks
            .iter()
            .find(|t| t.number == track_number && t.display_width > 0 && t.display_height > 0)
            .map_or((coded_w, coded_h, 0), |t| {
                (t.display_width, t.display_height, t.rotation)
            })
    }

    pub(crate) fn select_track(&mut self, track_number: u64) {
        self.selected = Some(track_number);
    }

    pub(crate) fn track_facts(&self) -> TrackFacts<'_> {
        let tracks = self
            .tracks
            .iter()
            .map(|t| Track {
                number: t.number,
                kind: t.kind,
                codec: &t.codec,
                codec_private: &t.codec_private,
                codec_delay_ns: 0,
                seek_pre_roll_ns: 0,
                width: t.width,
                height: t.height,
                default_duration_ns: t.default_duration_ns,
                sample_rate: t.sample_rate,
                channels: t.channels,
            })
            .collect();
        let duration_ns = (self.movie.duration > 0).then(|| {
            (u128::from(self.movie.duration) * 1_000_000_000 / u128::from(self.movie.timescale))
                as f64
        });
        TrackFacts {
            tracks,
            scale_ns: 1,
            duration: duration_ns,
        }
    }

    pub(crate) fn rewind(&mut self) {
        self.cursors.fill(0);
    }

    pub(crate) fn next_packet(&mut self) -> Result<Option<OwnedPacket>> {
        let mut best: Option<(usize, u64)> = None;
        for (i, meta) in self.tracks.iter().enumerate() {
            if self.selected.is_some_and(|want| meta.number != want) {
                continue;
            }
            let track = &self.movie.tracks[meta.movie_index];
            let cursor = self.cursors[i];
            let Some(sample) = track.samples.get(cursor) else {
                continue;
            };
            if best.is_none_or(|(_, offset)| sample.offset < offset) {
                best = Some((i, sample.offset));
            }
        }
        let Some((i, _)) = best else {
            return Ok(None);
        };
        let meta = &self.tracks[i];
        let track = &self.movie.tracks[meta.movie_index];
        if track.timescale == 0 {
            return Err("MP4: zero track timescale".into());
        }
        let sample_index = self.cursors[i];
        let sample = &track.samples[sample_index];
        let file_len = self.source.len();
        if sample.offset > file_len || u64::from(sample.size) > file_len - sample.offset {
            return Err(Truncated.into());
        }
        let (timestamp, duration) = if meta.kind == 1 {
            let pts = video_sample_pts_ns(track, sample)?;
            let end_pts = i128::from(sample.pts)
                + i128::from(track.edit_offset)
                + i128::from(sample.duration);
            let end_ns: i64 = (end_pts * 1_000_000_000 / i128::from(track.timescale))
                .try_into()
                .map_err(|_| "TIMESTAMP_OVERFLOW")?;
            (pts, end_ns.saturating_sub(pts).max(0) as u64)
        } else {
            let pts = audio_sample_pts_ns(track, sample)?;
            let dur = u64::from(sample.duration) * 1_000_000_000 / u64::from(track.timescale);
            (pts, dur)
        };
        let data = self
            .movie
            .read_sample(&self.source, meta.movie_index, sample_index)?;
        self.cursors[i] += 1;
        Ok(Some(OwnedPacket {
            track: meta.number,
            timestamp,
            key_frame: sample.is_sync,
            data,
            duration: Some(duration),
            discard_padding_ns: 0,
        }))
    }

    pub(crate) fn seek_keyframe(&mut self, target_ns: u64) -> Result<Option<u64>> {
        if self.has_hevc() {
            return Err(VideoInputError::Hevc.into());
        }
        let (movie_index, track, _) =
            find_track(&self.movie, TrackKind::Video, |codec| match codec {
                CodecConfig::Avc(config) => Some(config),
                _ => None,
            })?;
        check_video_edits(&self.movie, track)?;
        let meta_index = self
            .tracks
            .iter()
            .position(|t| t.movie_index == movie_index)
            .ok_or(VideoInputError::NoAvc)?;
        let mut chosen: Option<(usize, u64)> = None;
        for (idx, sample) in track.samples.iter().enumerate() {
            if !sample.is_sync {
                continue;
            }
            let pts = u64::try_from(video_sample_pts_ns(track, sample)?)
                .map_err(|_| NegativeVideoTimestamp)?;
            if pts <= target_ns && chosen.is_none_or(|(_, best)| pts >= best) {
                chosen = Some((idx, pts));
            }
        }
        let Some((sample_idx, pts_ns)) = chosen else {
            self.rewind();
            return Ok(None);
        };
        let offset = track.samples[sample_idx].offset;
        self.cursors[meta_index] = sample_idx;
        for (i, meta) in self.tracks.iter().enumerate() {
            if i == meta_index {
                continue;
            }
            let other = &self.movie.tracks[meta.movie_index];
            self.cursors[i] = other.samples.partition_point(|s| s.offset < offset);
        }
        Ok(Some(pts_ns))
    }

    pub(crate) fn seek_audio(&mut self, target_ns: u64) -> Result<bool> {
        let (movie_index, track, config) =
            find_track(&self.movie, TrackKind::Audio, |codec| match codec {
                CodecConfig::Aac(config) => Some(config),
                _ => None,
            })?;
        let decoder = aac::Decoder::new(&config.asc)?;
        let plan = aac_plan(
            &self.movie,
            track,
            decoder.sample_rate(),
            decoder.channels(),
        )?;
        let meta_index = self
            .tracks
            .iter()
            .position(|t| t.movie_index == movie_index)
            .ok_or("MP4: no AAC track")?;
        let target_frame =
            (u128::from(target_ns) * u128::from(plan.sample_rate) / 1_000_000_000) as i128;
        let silence = plan.silence_frames as i128;
        let skip = plan.skip_frames as i128;
        let scale = i128::from(track.timescale);
        let rate = i128::from(plan.sample_rate);
        let sample_pres = |sample: &isobmff::Sample| -> i128 {
            let media_frame = (i128::from(sample.pts) * rate + scale / 2) / scale;
            silence + media_frame - skip
        };
        // Find the last sample whose presentation start is <= target_frame,
        // then step back one packet so the AAC MDCT overlap is reconstructed.
        let count_le = track
            .samples
            .partition_point(|sample| sample_pres(sample) <= target_frame);
        let at = count_le.saturating_sub(1);
        let preroll = at.saturating_sub(1);
        for (i, meta) in self.tracks.iter().enumerate() {
            self.cursors[i] = if i == meta_index {
                preroll
            } else {
                self.movie.tracks[meta.movie_index].samples.len()
            };
        }
        Ok(true)
    }

    pub(crate) fn video_decoder(&self, threads: u8) -> Result<VideoDecoder> {
        if self.has_hevc() {
            return Err(VideoInputError::Hevc.into());
        }
        let (_, track, config) = find_track(&self.movie, TrackKind::Video, |codec| match codec {
            CodecConfig::Avc(config) => Some(config),
            _ => None,
        })?;
        check_video_edits(&self.movie, track)?;
        VideoDecoder::new_avc(u64::from(track.id), 1, &config.to_bytes(), threads)
    }

    pub(crate) fn aac_decoder(&self) -> Result<AacDecoder> {
        let (_, track, config) = find_track(&self.movie, TrackKind::Audio, |codec| match codec {
            CodecConfig::Aac(config) => Some(config),
            _ => None,
        })?;
        let decoder = aac::Decoder::new(&config.asc)?;
        let plan = aac_plan(
            &self.movie,
            track,
            decoder.sample_rate(),
            decoder.channels(),
        )?;
        Ok(AacDecoder::new(u64::from(track.id), decoder, plan))
    }

    pub(crate) fn check_playback_edits(&self) -> Result<()> {
        if self.has_hevc() {
            return Err(VideoInputError::Hevc.into());
        }
        let (_, video_track, config) =
            find_track(&self.movie, TrackKind::Video, |codec| match codec {
                CodecConfig::Avc(config) => Some(config),
                _ => None,
            })?;
        check_video_edits(&self.movie, video_track)?;
        if config.sps.is_empty() {
            return Err("MP4: missing AVC sequence parameter set".into());
        }
        for nal in &config.sps {
            check_sps(nal, None)?;
        }
        if self.movie.tracks.iter().any(|t| t.kind == TrackKind::Audio) {
            let (_, audio_track, _) =
                find_track(&self.movie, TrackKind::Audio, |codec| match codec {
                    CodecConfig::Aac(config) => Some(config),
                    _ => None,
                })
                .map_err(|_| -> Box<dyn std::error::Error> { VideoInputError::NoAac.into() })?;
            edits(audio_track, "AAC")?;
        }
        Ok(())
    }
}
