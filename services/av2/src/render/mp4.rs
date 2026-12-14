use super::{
    CHUNK_BYTES_LIMIT, Chunk, Input, Result, ScaleStats, SpoolPacket, Timeline, VideoResult,
    compose, fade_end, frame, programme_gain, programme_picture, read_packet, refuse,
};
use craft_audio::aac;
use craft_media::isobmff::{
    AvcConfig, Brand, Chapter, Edit, Mp4Writer, SampleEntry, TrackConfig, WriteSample,
    WriterOptions,
};
use craft_video::h264::{
    Encoder, EncoderConfig, PacketFormat, Preset, Profile, RateControl, YuvFrame,
};
use media_audio::{Audio, progress::Progress, timeline::CodecOutput};
use std::{
    fs::File,
    io::{Read, Write},
};

const AUDIO_RATE: u32 = 48_000;
const AUDIO_CHANNELS: usize = 2;
const AUDIO_BITRATE: u32 = 384_000;

pub(super) fn gop_frames(fps: u32) -> u32 {
    2 * fps
}

pub(super) fn chunk(
    t: &Timeline,
    directories: &[Input],
    start: u64,
    end: u64,
    progress: &Progress,
) -> Result<Chunk> {
    let v = &t.video;
    let mut cfg = EncoderConfig::new(v.width as u32, v.height as u32, v.fps, 1);
    cfg.profile = Profile::High;
    cfg.preset = Preset::Speed;
    cfg.rate = RateControl::Crf(18.0);
    cfg.keyint = gop_frames(v.fps);
    cfg.bframes = 2;
    cfg.scenecut = false;
    cfg.format = PacketFormat::LengthPrefixed;
    cfg.threads = t.encode.threads;
    let mut encoder = Encoder::new(cfg)?;
    let config = encoder.avcc();
    let mut scaling = ScaleStats::default();
    let mut fade_index = v.crossfades.partition_point(|f| fade_end(f) <= start);
    let mut sources: Vec<_> = (0..v.segments.len()).map(|_| None).collect();
    let mut picture = None;
    let mut packets = Vec::new();
    let mut bytes = 0;
    let mut collect = |output: Vec<craft_video::h264::Packet>| -> Result<()> {
        progress.frames(0, output.len() as u64);
        for packet in output {
            bytes += packet.data.len();
            if bytes > CHUNK_BYTES_LIMIT {
                return refuse("render: chunk_bytes_limit");
            }
            packets.push(SpoolPacket {
                pts: u64::try_from(packet.pts)?,
                key_frame: packet.keyframe,
                data: packet.data,
            });
        }
        Ok(())
    };
    let total = frame(t.duration_s);
    for k in start..end {
        let (bgra, repeat) = compose(
            v,
            directories,
            &mut sources,
            &mut fade_index,
            k,
            &mut scaling,
        )?;
        if picture.is_none() || !repeat || programme_gain(v, k, total).is_some() {
            picture = Some(programme_picture(v, &bgra, k, total));
        }
        let yuv = picture.as_ref().ok_or("missing_h264_picture")?;
        let input = YuvFrame {
            y: &yuv.y,
            u: &yuv.u,
            v: &yuv.v,
            y_stride: v.width,
            uv_stride: v.width / 2,
        };
        collect(encoder.encode(&input, i64::try_from(k)?)?)?;
        progress.frames(1, 0);
    }
    collect(encoder.flush())?;
    let encoded = packets.len();
    if encoded as u64 != end - start {
        return refuse("encoder_packet_count");
    }
    Ok(Chunk {
        packets,
        config,
        encoded,
        scaling,
    })
}

pub(super) struct Aac {
    config: Vec<u8>,
    priming: u32,
    samples: usize,
    packets: Vec<Vec<u8>>,
}

impl Aac {
    pub(super) fn encode_checked(audio: &Audio) -> Result<CodecOutput<Self>> {
        let mut encoder = aac::Encoder::new(aac::EncoderConfig::cbr(
            AUDIO_RATE,
            AUDIO_CHANNELS,
            AUDIO_BITRATE,
        ))?;
        let mut left = [0.0; aac::FRAME_LEN];
        let mut right = [0.0; aac::FRAME_LEN];
        let mut packets = Vec::new();
        for samples in audio.samples().chunks(aac::FRAME_LEN * AUDIO_CHANNELS) {
            for (i, pair) in samples.chunks_exact(AUDIO_CHANNELS).enumerate() {
                left[i] = pair[0] as f32;
                right[i] = pair[1] as f32;
            }
            let len = samples.len() / AUDIO_CHANNELS;
            packets.extend(encoder.encode(&[&left[..len], &right[..len]]));
        }
        packets.extend(encoder.flush());
        let data = Self {
            config: encoder.audio_specific_config(),
            priming: encoder.priming_samples(),
            samples: audio.frames(),
            packets,
        };
        Ok(CodecOutput {
            packet_count: data.packets.len(),
            bytes: data.packets.iter().map(|p| p.len() as u64).sum(),
            meter: data.reconstruct()?.measure()?,
            data,
        })
    }

    fn reconstruct(&self) -> Result<Audio> {
        let mut decoder = aac::Decoder::new(&self.config)?;
        let mut pcm = Vec::new();
        pcm.try_reserve_exact(self.samples * AUDIO_CHANNELS)?;
        // Match the MP4 edit list: omit encoder priming and the padded tail.
        let mut skip = self.priming as usize;
        for packet in &self.packets {
            let channels = decoder.decode(packet)?;
            let [left, right] = channels.as_slice() else {
                return refuse("AAC: decoded channel count");
            };
            if left.len() != aac::FRAME_LEN || right.len() != left.len() {
                return refuse("AAC: decoded frame length");
            }
            let start = skip.min(left.len());
            skip -= start;
            let end = start + (left.len() - start).min(self.samples - pcm.len() / AUDIO_CHANNELS);
            for (&l, &r) in left[start..end].iter().zip(&right[start..end]) {
                pcm.extend([f64::from(l), f64::from(r)]);
            }
        }
        if pcm.len() != self.samples * AUDIO_CHANNELS {
            return refuse("AAC: decoded sample count");
        }
        Ok(Audio::new(AUDIO_RATE, AUDIO_CHANNELS as u16, pcm)?)
    }
}

pub(super) fn mux(
    file: File,
    spool: &mut impl Read,
    t: &Timeline,
    video: VideoResult,
    audio: Aac,
) -> Result<usize> {
    let mut opts = WriterOptions::new(Brand::Mp4);
    opts.movie_timescale = AUDIO_RATE;
    // The progressive writer emits both QuickTime text and Nero chpl chapters.
    opts.chapters = t
        .chapters
        .iter()
        .map(|chapter| Chapter {
            start: (chapter.t * f64::from(AUDIO_RATE)).round() as u64,
            title: chapter.title.clone(),
        })
        .collect();
    let mut writer = Mp4Writer::new(file, opts)?;
    let v = &t.video;
    let avc = AvcConfig::parse(&video.config)?;
    let vid = writer.add_track(TrackConfig::new(
        SampleEntry::avc(avc, v.width as u16, v.height as u16),
        v.fps,
    ))?;
    let mut track = TrackConfig::new(
        SampleEntry::aac(audio.config, AUDIO_CHANNELS as u32, AUDIO_RATE),
        AUDIO_RATE,
    );
    track.edits.push(Edit {
        segment_duration: audio.samples as u64,
        media_time: i64::from(audio.priming),
        media_rate: 0x0001_0000,
    });
    track.roll_distance = Some(-1);
    let aid = writer.add_track(track)?;

    let aac_sample = |data| WriteSample {
        data,
        duration: aac::FRAME_LEN as u32,
        composition_offset: 0,
        is_sync: true,
    };
    let mut audio_packets = audio.packets.iter().enumerate().peekable();
    let mut keyframes = 0;
    for dts in 0..video.packets {
        let max_audio_dts =
            dts * u64::from(AUDIO_RATE) / u64::from(v.fps) + u64::from(audio.priming);
        while audio_packets
            .peek()
            .is_some_and(|(i, _)| (*i as u64) * aac::FRAME_LEN as u64 <= max_audio_dts)
        {
            let (_, data) = audio_packets.next().unwrap();
            writer.write_sample(aid, aac_sample(data.as_slice()))?;
        }
        let packet = read_packet(spool)?;
        // Each GOP arrives in decode order. Rebase DTS to the sample index
        // and retain display order with a signed composition offset.
        writer.write_sample(
            vid,
            WriteSample {
                data: &packet.data,
                duration: 1,
                composition_offset: i32::try_from(
                    i64::try_from(packet.pts)? - i64::try_from(dts)?,
                )?,
                is_sync: packet.key_frame,
            },
        )?;
        keyframes += usize::from(packet.key_frame);
    }
    for (_, data) in audio_packets {
        writer.write_sample(aid, aac_sample(data.as_slice()))?;
    }
    writer.finish_faststart()?.flush()?;
    Ok(keyframes)
}
