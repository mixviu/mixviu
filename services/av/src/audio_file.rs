use craft_audio::{flac, vorbis};
use craft_media::ogg;
use media_audio::{Audio, WavFormat, pending::Pending, timeline::CodecOutput};
use media_opus::{Channels, Decoder as _, FRAME_SAMPLES, OpusDecoder};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{BufWriter, Write},
};

mod mp3;
mod tags;

type Result<T> = media_audio::timeline::Result<T>;

/// An Ogg Opus file av cannot read, and why.
#[derive(Debug)]
pub(super) struct OggOpus(&'static str);

impl std::fmt::Display for OggOpus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Ogg Opus {} is unsupported. Convert it with ffmpeg.",
            self.0
        )
    }
}

impl std::error::Error for OggOpus {}

/// The fields of a mono or stereo `OpusHead` (RFC 7845 section 5.1, mapping
/// family 0) that decoding needs.
pub(super) struct OpusInfo {
    pub(super) channels: Channels,
    pub(super) pre_skip: u16,
    /// Linear output gain.
    pub(super) gain: f32,
}

impl OpusInfo {
    pub(super) fn parse(h: &[u8]) -> Result<Self> {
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
pub(super) type Tags = BTreeMap<String, String>;
pub(super) const TAG_FLAGS: &[&str] = &["--title", "--artist", "--album", "--date", "--comment"];
pub(super) const FLAGS: &[&str] = &[
    "--mp3-kbps",
    "--mp3-vbr",
    "--flac-level",
    "--bits",
    "--vorbis-quality",
];

pub(super) fn option_extension(flag: &str) -> Option<&'static str> {
    match flag {
        "--mp3-kbps" | "--mp3-vbr" => Some("mp3"),
        "--flac-level" | "--bits" => Some("flac"),
        "--vorbis-quality" => Some("ogg"),
        _ => None,
    }
}

pub(super) enum Options {
    Mp3 { kbps: u32, vbr: Option<u8> },
    Flac { level: u8, bits: u8 },
    Vorbis { quality: f32 },
    Opus,
}

impl Options {
    pub(super) fn parse(
        ext: Option<&str>,
        flags: &[(String, OsString)],
    ) -> Result<Option<(Self, Tags)>> {
        let mut tags = Tags::new();
        for (flag, value) in flags {
            if TAG_FLAGS.contains(&flag.as_str()) {
                let value = value
                    .to_str()
                    .filter(|v| v.len() <= 64 * 1024)
                    .ok_or("tag must be valid UTF-8 and at most 64 KiB")?;
                tags.insert(flag[2..].into(), value.into());
            }
        }
        let options = match ext {
            Some("mp3") => {
                let kbps = select(
                    flags,
                    "--mp3-kbps",
                    320,
                    |n| craft_audio::mp3::bitrates(48_000).contains(&n),
                    "an MPEG-1 Layer III bitrate (32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256 or 320)",
                )?;
                let vbr = flags
                    .iter()
                    .any(|(key, _)| key == "--mp3-vbr")
                    .then(|| select(flags, "--mp3-vbr", 0, |n| n <= 9, "an integer from 0 to 9"))
                    .transpose()?;
                if vbr.is_some() && flags.iter().any(|(key, _)| key == "--mp3-kbps") {
                    return Err("--mp3-kbps and --mp3-vbr are mutually exclusive".into());
                }
                Self::Mp3 { kbps, vbr }
            }
            Some("flac") => Self::Flac {
                level: select(
                    flags,
                    "--flac-level",
                    5,
                    |n| n <= 8,
                    "an integer from 0 to 8",
                )?,
                bits: select(flags, "--bits", 24, |n| matches!(n, 16 | 24), "16 or 24")?,
            },
            Some("ogg") => Self::Vorbis {
                quality: select(
                    flags,
                    "--vorbis-quality",
                    6.0,
                    |q| (-1.0..=10.0).contains(&q),
                    "a number from -1 to 10",
                )?,
            },
            Some("opus") => Self::Opus,
            _ => return Ok(None),
        };
        Ok(Some((options, tags)))
    }

    fn receipt(&self) -> Value {
        match self {
            Self::Mp3 { vbr: Some(q), .. } => json!({"codec":"mp3", "encode":{"mp3_vbr":q}}),
            Self::Mp3 { kbps, vbr: None } => json!({"codec":"mp3", "encode":{"mp3_kbps":kbps}}),
            Self::Flac { level, bits } => {
                json!({"codec":"flac", "bit_exact":true, "encode":{"flac_level":level,"bits":bits}})
            }
            Self::Vorbis { quality } => {
                json!({"codec":"vorbis", "encode":{"vorbis_quality":quality}})
            }
            Self::Opus => json!({"codec":"opus", "encode":{
                "opus_kbps":media_audio::timeline::OPUS_BITRATE / 1000
            }}),
        }
    }

    fn encode(&self, audio: &Audio, tags: &Tags) -> Result<CodecOutput<Vec<u8>>> {
        let channels = audio.channels() as usize;
        let mut pcm = vec![Vec::with_capacity(audio.frames()); channels];
        for frame in audio.samples().chunks_exact(channels) {
            for (plane, sample) in pcm.iter_mut().zip(frame) {
                plane.push(*sample as f32);
            }
        }
        let planar: Vec<_> = pcm.iter().map(Vec::as_slice).collect();
        let data = match *self {
            Self::Mp3 { kbps, vbr } => mp3::encode(audio.rate(), &planar, kbps, vbr, tags)?,
            Self::Flac { level, bits } => {
                let mut cfg =
                    flac::EncoderConfig::new(audio.rate(), audio.channels().try_into()?, bits);
                cfg.level = level;
                let mut enc = flac::Encoder::new(cfg)?;
                let comments: Vec<_> = tags
                    .iter()
                    .map(|(k, v)| format!("{}={v}", k.to_ascii_uppercase()))
                    .collect();
                let mut bytes =
                    enc.header(&comments.iter().map(String::as_str).collect::<Vec<_>>());
                let quantized: Vec<Vec<i32>> = pcm
                    .iter()
                    .map(|plane| {
                        let scale = 1_i32 << (bits - 1);
                        plane
                            .iter()
                            .map(|&v| {
                                ((f64::from(v) * f64::from(scale)).round() as i32)
                                    .clamp(-scale, scale - 1)
                            })
                            .collect()
                    })
                    .collect();
                bytes.extend(enc.encode(&quantized.iter().map(Vec::as_slice).collect::<Vec<_>>())?);
                bytes.extend(enc.finish());
                let offset = flac::STREAMINFO_OFFSET as usize;
                bytes[offset..offset + 34].copy_from_slice(&enc.streaminfo());
                bytes
            }
            Self::Vorbis { quality } => {
                let mut enc = vorbis::encoder::Encoder::new(vorbis::encoder::EncoderConfig::new(
                    audio.rate(),
                    channels,
                    quality,
                ))?;
                let mut writer = ogg::PageWriter::new(1);
                let mut bytes = writer.header(&enc.identification());
                let comments: Vec<_> = tags.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                bytes.extend(writer.header(&ogg::vorbis_comment("av", &comments)));
                bytes.extend(writer.header(&enc.setup()));
                for (packet, granule) in enc.encode(&planar)?.into_iter().chain(enc.finish()?) {
                    bytes.extend(writer.packet(&packet, granule));
                }
                bytes.extend(writer.finish(Some(audio.frames().try_into()?)));
                bytes
            }
            Self::Opus => {
                let (head, packets) = media_audio::timeline::encode_opus(audio)?;
                let mut writer = ogg::PageWriter::new(1);
                let mut bytes = writer.header(&head.bytes());
                let comments: Vec<_> = tags.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                bytes.extend(writer.header(&ogg::opus_tags("av", &comments)));
                // Granule positions count decoded samples, the pre-skip
                // included. The last one ends the stream at the exact length.
                let mut end = 0;
                for packet in &packets {
                    end += FRAME_SAMPLES as i64;
                    bytes.extend(writer.packet(&packet.data, end));
                }
                let end = i64::from(head.pre_skip) + i64::try_from(audio.frames())?;
                bytes.extend(writer.finish(Some(end)));
                bytes
            }
        };
        let source = Source::open(&data)?.ok_or("encoded audio has an unknown format")?;
        let mut samples = Vec::new();
        samples.try_reserve_exact(audio.samples().len())?;
        let floor = 1_i64 << source.info.bits.unwrap_or(1).saturating_sub(1);
        let packets = source.decode(|block| {
            if block.frames() > (audio.samples().len() - samples.len()) / channels {
                return Err("encoded audio exceeded the timeline length".into());
            }
            match block {
                Samples::Float(planes) => interleave(planes, |v| {
                    samples.push(f64::from(v));
                    Ok(())
                }),
                Samples::Int(planes) => interleave(planes, |v| {
                    samples.push(f64::from(v) / floor as f64);
                    Ok(())
                }),
            }
        })?;
        if samples.len() != audio.samples().len() {
            return Err("encoded audio is shorter than the timeline".into());
        }
        let meter = Audio::new(audio.rate(), audio.channels(), samples)?.measure()?;
        Ok(CodecOutput {
            bytes: data.len() as u64,
            packet_count: packets,
            data,
            meter,
        })
    }
}

fn select<T>(
    flags: &[(String, OsString)],
    name: &str,
    default: T,
    valid: impl FnOnce(T) -> bool,
    expected: &str,
) -> Result<T>
where
    T: Copy + std::str::FromStr,
{
    match flags.iter().find(|(key, _)| key == name) {
        None => Ok(default),
        Some((_, value)) => value
            .to_str()
            .and_then(|v| v.parse::<T>().ok())
            .filter(|v| valid(*v))
            .ok_or_else(|| format!("{name}: expected {expected}").into()),
    }
}

pub(super) fn render(
    args: impl Iterator<Item = OsString>,
    options: Options,
    tags: Tags,
) -> Result<u8> {
    media_audio::cli::run_with(args, |timeline, base, out, wav, progress| {
        let (pcm, bytes, receipt) =
            media_audio::timeline::prepare_with_codec(timeline, base, |pcm| {
                options.encode(pcm, &tags)
            })?;
        progress.event("audio", "end", json!({"audio_pass":receipt.codec_passes}));
        progress.event("mux", "start", json!({}));
        if !receipt.refused {
            let mut output = Pending::new(out)?;
            let mut wav = wav.map(Pending::new).transpose()?;
            output.file.write_all(&bytes)?;
            if let Some(wav) = &mut wav {
                let mut buffer = BufWriter::new(&mut wav.file);
                pcm.write_wav(&mut buffer, WavFormat::Float32)?;
                buffer.flush()?;
            }
            output.publish()?;
            if let Some(wav) = &mut wav {
                wav.publish()?;
                wav.commit();
            }
            output.commit();
        }
        Ok((receipt, Some(options.receipt())))
    })
}

struct Info {
    container: &'static str,
    codec: &'static str,
    rate: u32,
    channels: u16,
    frames: Option<u64>,
    packets: Option<usize>,
    bitrate: Option<u64>,
    bits: Option<u8>,
    tags: Tags,
}

pub(super) struct Source<'a> {
    info: Info,
    format: Format<'a>,
}

enum Format<'a> {
    Mp3(mp3::Stream<'a>),
    Flac {
        bytes: &'a [u8],
        stream: flac::StreamInfo,
    },
    Vorbis {
        bytes: &'a [u8],
        file: ogg::OggFile,
        index: usize,
        timing: ogg::VorbisTiming,
    },
    Opus {
        bytes: &'a [u8],
        file: ogg::OggFile,
        index: usize,
        timing: ogg::OpusTiming,
        head: OpusInfo,
    },
}

pub(super) enum Samples<'a> {
    Float(&'a [Vec<f32>]),
    Int(&'a [Vec<i32>]),
}

impl Samples<'_> {
    pub(super) fn frames(&self) -> usize {
        match self {
            Self::Float(planes) => planes.first().map_or(0, Vec::len),
            Self::Int(planes) => planes.first().map_or(0, Vec::len),
        }
    }
}

fn plane_len<T>(planes: &[Vec<T>]) -> Result<usize> {
    let len = planes.first().ok_or("audio: missing channel planes")?.len();
    if planes.iter().any(|plane| plane.len() != len) {
        return Err("audio: unequal channel plane lengths".into());
    }
    Ok(len)
}

pub(super) fn interleave<T: Copy>(
    planes: &[Vec<T>],
    mut emit: impl FnMut(T) -> Result<()>,
) -> Result<()> {
    for i in 0..plane_len(planes)? {
        for plane in planes {
            emit(plane[i])?;
        }
    }
    Ok(())
}

impl<'a> Source<'a> {
    pub(super) fn sniff(bytes: &[u8]) -> bool {
        bytes.starts_with(b"fLaC")
            || bytes.starts_with(b"OggS")
            || bytes.starts_with(b"ID3")
            || mp3::sniff(bytes)
    }

    pub(super) fn open(bytes: &'a [u8]) -> Result<Option<Self>> {
        if !Self::sniff(bytes) {
            return Ok(None);
        }
        let (bytes, id3) = tags::read_id3(bytes)?;
        if let Some(bytes) = bytes.strip_prefix(b"fLaC") {
            let (stream, mut tags, bytes) = tags::read_flac(bytes)?;
            let bytes = tags::strip_trailing_metadata(bytes, &mut tags)?;
            if stream.sample_rate == 0 {
                return Err("FLAC: zero sample rate".into());
            }
            let info = Info {
                container: "flac",
                codec: "A_FLAC",
                rate: stream.sample_rate,
                channels: u16::from(stream.channels),
                frames: (stream.total_samples != 0).then_some(stream.total_samples),
                packets: None,
                bitrate: None,
                bits: Some(stream.bits_per_sample),
                tags,
            };
            return Ok(Some(Self {
                info,
                format: Format::Flac { bytes, stream },
            }));
        }
        if bytes.starts_with(b"OggS") {
            let file = ogg::open(bytes)?;
            let index = match file.stream_of(ogg::Codec::Vorbis) {
                Some(index) => index,
                None => {
                    let index = file
                        .stream_of(ogg::Codec::Opus)
                        .ok_or("Ogg: no Vorbis or Opus stream")?;
                    return Self::open_opus(bytes, file, index).map(Some);
                }
            };
            let stream = &file.streams[index];
            if !stream.saw_eos {
                return Err("Ogg: truncated Vorbis stream (missing end page)".into());
            }
            let [id, comments, ..] = stream.headers.as_slice() else {
                return Err("Ogg: missing Vorbis headers".into());
            };
            let id = ogg::VorbisInfo::parse(id)
                .filter(|i| i.sample_rate > 0 && i.channels > 0)
                .ok_or("Ogg: invalid Vorbis identification")?;
            let timing = ogg::VorbisTiming::of(stream).ok_or("Ogg: invalid Vorbis timing")?;
            let frames = u64::try_from(timing.total)?;
            let payload: u64 = stream.packets.iter().map(|p| u64::from(p.size)).sum();
            let bitrate = (payload * 8 * u64::from(id.sample_rate)).checked_div(frames);
            let info = Info {
                container: "ogg",
                codec: "A_VORBIS",
                rate: id.sample_rate,
                channels: u16::from(id.channels),
                frames: Some(frames),
                packets: Some(stream.packets.len()),
                bitrate,
                bits: None,
                tags: tags::read_comments(
                    comments
                        .strip_prefix(b"\x03vorbis")
                        .ok_or("Ogg: invalid comment packet")?,
                )?,
            };
            return Ok(Some(Self {
                info,
                format: Format::Vorbis {
                    bytes,
                    file,
                    index,
                    timing,
                },
            }));
        }
        let (info, stream) = mp3::Stream::open(bytes, id3)?;
        Ok(Some(Self {
            info,
            format: Format::Mp3(stream),
        }))
    }

    fn open_opus(bytes: &'a [u8], file: ogg::OggFile, index: usize) -> Result<Self> {
        let opus = |s: &&ogg::Stream| s.codec == ogg::Codec::Opus;
        if file.streams.iter().filter(opus).count() > 1 {
            return Err(OggOpus("with more than one stream").into());
        }
        let stream = &file.streams[index];
        let [head, comments, ..] = stream.headers.as_slice() else {
            return Err("Ogg: missing Opus headers".into());
        };
        if head.get(18).is_some_and(|&family| family != 0) {
            return Err(OggOpus("with a channel mapping (usually surround sound)").into());
        }
        let head = OpusInfo::parse(head)?;
        let tags = tags::read_comments(
            comments
                .strip_prefix(b"OpusTags")
                .ok_or("Ogg: invalid comment packet")?,
        )?;
        if !stream.saw_eos {
            return Err("Ogg: truncated Opus stream (missing end page)".into());
        }
        let timing = ogg::OpusTiming::of(stream, u32::from(head.pre_skip));
        let frames = u64::try_from(timing.total)?;
        let payload: u64 = stream.packets.iter().map(|p| u64::from(p.size)).sum();
        let info = Info {
            container: "ogg",
            codec: "A_OPUS",
            rate: media_opus::SAMPLE_RATE,
            channels: head.channels.count() as u16,
            frames: Some(frames),
            packets: Some(stream.packets.len()),
            bitrate: (payload * 8 * u64::from(media_opus::SAMPLE_RATE)).checked_div(frames),
            bits: None,
            tags,
        };
        Ok(Self {
            info,
            format: Format::Opus {
                bytes,
                file,
                index,
                timing,
                head,
            },
        })
    }

    pub(super) fn probe(&self) -> Result<Value> {
        let i = &self.info;
        let mut frames = i.frames;
        let mut packets = i.packets;
        if frames.is_none() {
            let mut count = 0;
            packets = Some(self.decode(|block| {
                count += block.frames() as u64;
                Ok(())
            })?);
            frames = Some(count);
        }
        Ok(json!({
            "container":i.container, "duration":frames.map(|n| n as f64 / f64::from(i.rate)),
            "tracks":[{"number":1,"codec":i.codec,"width":null,"height":null,"fps":null,
                "sample_rate":i.rate,"channels":i.channels,"packets":packets,
                "bitrate":i.bitrate,"bits_per_sample":i.bits}],
            "tags":i.tags, "chapters":[], "frames":0,"packets":packets,"keyframes":0,"cues":0
        }))
    }

    pub(super) fn frames(&self) -> Option<u64> {
        self.info.frames
    }

    pub(super) fn wav_spec(&self) -> hound::WavSpec {
        hound::WavSpec {
            channels: self.info.channels,
            sample_rate: self.info.rate,
            bits_per_sample: self
                .info
                .bits
                .map_or(32, |bits| u16::from(bits).div_ceil(8) * 8),
            sample_format: if self.info.bits.is_some() {
                hound::SampleFormat::Int
            } else {
                hound::SampleFormat::Float
            },
        }
    }

    pub(super) fn wav_shift(&self) -> u32 {
        self.info.bits.map_or(0, |bits| {
            u32::from(self.wav_spec().bits_per_sample - u16::from(bits))
        })
    }

    pub(super) fn decode(&self, mut emit: impl FnMut(Samples<'_>) -> Result<()>) -> Result<usize> {
        match &self.format {
            Format::Mp3(stream) => stream.decode(emit),
            Format::Flac { bytes, stream } => {
                let mut bytes = *bytes;
                let decoder = flac::Decoder::new(*stream);
                let mut count = 0;
                let mut frames = 0;
                while !tags::is_padding(bytes) {
                    let frame = decoder.decode_frame(bytes)?;
                    if frame.size == 0 {
                        return Err("FLAC: zero-size frame".into());
                    }
                    if frame.channels.len() != usize::from(stream.channels)
                        || frame.sample_rate != stream.sample_rate
                        || frame.bits_per_sample != stream.bits_per_sample
                        || plane_len(&frame.channels)? != frame.block_size
                    {
                        return Err("FLAC: frame format differs from STREAMINFO".into());
                    }
                    frames += frame.block_size as u64;
                    if stream.total_samples != 0 && frames > stream.total_samples {
                        return Err("FLAC: stream exceeds declared duration".into());
                    }
                    emit(Samples::Int(&frame.channels))?;
                    bytes = bytes.get(frame.size..).ok_or("FLAC: truncated frame")?;
                    count += 1;
                }
                if stream.total_samples != 0 && frames != stream.total_samples {
                    return Err("FLAC: stream is shorter than declared duration".into());
                }
                Ok(count)
            }
            Format::Vorbis {
                bytes,
                file,
                index,
                timing,
            } => {
                let stream = &file.streams[*index];
                let [id, comment, setup, ..] = stream.headers.as_slice() else {
                    return Err("Ogg: missing Vorbis headers".into());
                };
                if timing.starts.len() != stream.packets.len() {
                    return Err("Ogg: Vorbis timing count differs from packet count".into());
                }
                let mut decoder = vorbis::decoder::Decoder::new(id, comment, setup)?;
                let mut packet = Vec::new();
                let mut frames = 0;
                for i in 0..stream.packets.len() {
                    file.read_packet_into(*bytes, *index, i, &mut packet)?;
                    let mut pcm = decoder.decode_packet(&packet)?;
                    let pos = timing.starts[i].saturating_sub(timing.first);
                    if pcm.len() != usize::from(self.info.channels) {
                        return Err(
                            "Vorbis: decoded channel count differs from identification".into()
                        );
                    }
                    let len = plane_len(&pcm)?;
                    let start = usize::try_from(pos.saturating_neg()).unwrap_or(0).min(len);
                    let end = usize::try_from(timing.total.saturating_sub(pos))
                        .unwrap_or(0)
                        .min(len)
                        .max(start);
                    if start == end {
                        continue;
                    }
                    if pos.max(0) != frames {
                        return Err("Ogg: discontinuous Vorbis granules".into());
                    }
                    for plane in &mut pcm {
                        plane.truncate(end);
                        plane.drain(..start);
                    }
                    if let Some(order) = vorbis::wav_order(pcm.len()) {
                        pcm = order.iter().map(|&c| std::mem::take(&mut pcm[c])).collect();
                    }
                    emit(Samples::Float(&pcm))?;
                    frames += (end - start) as i64;
                }
                if frames != timing.total {
                    return Err("Ogg: decoded samples differ from Vorbis timing".into());
                }
                Ok(stream.packets.len())
            }
            Format::Opus {
                bytes,
                file,
                index,
                timing,
                head,
            } => {
                let count = file.streams[*index].packets.len();
                if timing.starts.len() != count || timing.durations.len() != count {
                    return Err("Ogg: Opus timing count differs from packet count".into());
                }
                let channels = head.channels.count();
                let mut decoder = OpusDecoder::new(head.channels)?;
                let mut packet = Vec::new();
                let mut planes = vec![Vec::new(); channels];
                let mut frames = 0;
                for i in 0..count {
                    file.read_packet_into(*bytes, *index, i, &mut packet)?;
                    let pcm = decoder.decode(Some(&packet))?.pcm;
                    let len = pcm.len() / channels;
                    if len != timing.durations[i] as usize {
                        return Err("Ogg: Opus packet length differs from its header".into());
                    }
                    // Negative before the end of the pre-skip.
                    let pos = timing.starts[i];
                    let start = usize::try_from(pos.saturating_neg()).unwrap_or(0).min(len);
                    let end = usize::try_from(timing.total.saturating_sub(pos))
                        .unwrap_or(0)
                        .min(len)
                        .max(start);
                    if start == end {
                        continue;
                    }
                    if pos.max(0) != frames {
                        return Err("Ogg: discontinuous Opus granules".into());
                    }
                    let kept = &pcm[start * channels..end * channels];
                    for (c, plane) in planes.iter_mut().enumerate() {
                        plane.clear();
                        plane.extend(kept.iter().skip(c).step_by(channels).map(|s| s * head.gain));
                    }
                    emit(Samples::Float(&planes))?;
                    frames += (end - start) as i64;
                }
                if frames != timing.total {
                    return Err("Ogg: decoded samples differ from Opus timing".into());
                }
                Ok(count)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaving_rejects_unequal_planes_before_emitting() {
        let error = interleave(&[vec![1, 2], vec![3]], |_| {
            panic!("invalid audio must not emit samples")
        })
        .unwrap_err();
        assert!(error.to_string().contains("unequal channel plane lengths"));
    }

    #[test]
    fn codecs_round_trip_short_timeline_lengths() {
        for frames in [1, 1151, 1152, 1153] {
            let timeline: media_audio::timeline::Timeline = serde_json::from_value(json!({
                "version": 1, "duration_s": f64::from(frames) / 48_000.0,
                "channels": 2, "sample_rate": 48_000, "sources": [],
                "master": {"integrated_lufs": -14.0, "true_peak_dbtp": -1.0}
            }))
            .unwrap();
            let audio = timeline.mix(std::path::Path::new(".")).unwrap();
            assert_eq!(audio.frames(), frames as usize);
            // The loudness gate needs 400 ms. Exercise each encoder on the
            // timeline mix directly, including the reconstruction sample check.
            for ext in ["mp3", "flac", "ogg", "opus"] {
                let (options, tags) = Options::parse(Some(ext), &[]).unwrap().unwrap();
                let encoded = options
                    .encode(&audio, &tags)
                    .unwrap_or_else(|error| panic!("{ext}/{frames}: {error}"));
                assert!(encoded.packet_count > 0);
                let source = Source::open(&encoded.data).unwrap().unwrap();
                assert_eq!(source.frames(), Some(frames as u64), "{ext}");
            }
        }
    }

    /// Mono and stereo, a header with appended bytes, the output gain on every
    /// channel, and a stream cut from a longer one.
    #[test]
    fn ogg_opus_header_fields_reach_the_samples() {
        use media_opus::{Encoder as _, OpusEncoder};

        for channels in [Channels::Mono, Channels::Stereo] {
            let n = channels.count();
            let mut encoder = OpusEncoder::new(channels, 128_000).unwrap();
            let head = encoder.head().clone();
            let packets: Vec<_> = (0..10)
                .map(|block| {
                    let mut pcm = Vec::with_capacity(FRAME_SAMPLES * n);
                    for i in 0..FRAME_SAMPLES {
                        let t = (block * FRAME_SAMPLES + i) as f32 / 48_000.0;
                        let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.25;
                        // The right channel is quieter, so a swap shows.
                        pcm.extend((0..n).map(|c| v / (c + 1) as f32));
                    }
                    encoder.encode(&pcm).unwrap()
                })
                .collect();
            let end = (packets.len() * FRAME_SAMPLES) as i64;
            let decode = |gain: i16, extra: &[u8], cut_at: i64| {
                let mut header = head.bytes().to_vec();
                header[16..18].copy_from_slice(&gain.to_le_bytes());
                header.extend_from_slice(extra);
                let mut writer = ogg::PageWriter::new(1);
                let mut bytes = writer.header(&header);
                bytes.extend(writer.header(&ogg::opus_tags("test", &[])));
                for (i, packet) in packets.iter().enumerate() {
                    let granule = cut_at + ((i + 1) * FRAME_SAMPLES) as i64;
                    bytes.extend(writer.packet(&packet.data, granule));
                }
                bytes.extend(writer.finish(Some(cut_at + end)));
                let source = Source::open(&bytes).unwrap().unwrap();
                assert_eq!(usize::from(source.info.channels), n);
                assert_eq!(
                    source.frames(),
                    Some((end - i64::from(head.pre_skip)) as u64)
                );
                let mut planes = vec![Vec::new(); n];
                source
                    .decode(|block| {
                        let Samples::Float(block) = block else {
                            panic!("Opus decodes to float")
                        };
                        for (plane, new) in planes.iter_mut().zip(block) {
                            plane.extend_from_slice(new);
                        }
                        Ok(())
                    })
                    .unwrap();
                planes
            };
            let plain = decode(0, &[], 0);
            // The first granule says where the cut was, not that sound is missing.
            for cut_at in [100, 48_000] {
                assert!(plain == decode(0, &[], cut_at), "cut at {cut_at}");
            }
            let peak = |plane: &[f32]| plane.iter().fold(0f32, |m, v| m.max(v.abs()));
            for (c, plane) in plain.iter().enumerate() {
                assert_eq!(plane.len() as i64, end - i64::from(head.pre_skip));
                let want = 0.25 / (c + 1) as f32;
                assert!((peak(plane) - want).abs() < 0.05, "{c}: {}", peak(plane));
            }
            // 6 dB in the header (Q7.8) and two bytes a reader must ignore.
            let loud = decode(6 * 256, &[0, 0], 0);
            let factor = 10f32.powf(6.0 / 20.0);
            for (plain, loud) in plain.iter().zip(&loud) {
                assert_eq!(plain.len(), loud.len());
                for (a, b) in plain.iter().zip(loud) {
                    assert!((a * factor - b).abs() < 1e-5, "{a} {b}");
                }
            }
        }
    }
}
