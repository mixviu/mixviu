use super::{
    CHUNK_BYTES_LIMIT, Chunk, Input, Result, SpoolPacket, Timeline, VideoResult, frame,
    read_packet, refuse, visit_pictures,
};
use craft_audio::aac;
use craft_media::isobmff::{
    AvcConfig, Brand, Chapter, Edit, Mp4Writer, SampleEntry, TrackConfig, WriteSample,
    WriterOptions,
};
use craft_video::h264::{
    ColorConfig, Encoder, EncoderConfig, PacketFormat, Preset, Profile, RateControl, YuvFrame,
};
use media_audio::{Audio, WavFormat, pending::Pending, progress::Progress, timeline::CodecOutput};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs::File,
    io::{Read, Write},
};

const AUDIO_RATE: u32 = 48_000;
const AUDIO_CHANNELS: usize = 2;

#[derive(Clone, Copy)]
pub struct Mp4Options {
    crf: u8,
    profile: Profile,
    keyint_s: f64,
    bframes: u8,
    pub(super) aac_kbps: u32,
}

impl Default for Mp4Options {
    fn default() -> Self {
        Self {
            crf: 18,
            profile: Profile::High,
            keyint_s: 2.0,
            bframes: 2,
            aac_kbps: 384,
        }
    }
}

impl Mp4Options {
    pub const FLAGS: &[&str] = &[
        "--h264-crf",
        "--h264-profile",
        "--keyint-s",
        "--bframes",
        "--aac-kbps",
    ];

    pub fn parse(args: &[(String, OsString)]) -> Result<Self> {
        let mut options = Self::default();
        let mut explicit_bframes = false;
        for (flag, value) in args {
            let value = value.to_str().unwrap_or_default();
            let number = || value.parse::<u32>().ok();
            match flag.as_str() {
                "--h264-crf" => {
                    options.crf = number()
                        .filter(|n| *n <= 51)
                        .ok_or("--h264-crf: expected an integer from 0 to 51")?
                        as u8
                }
                "--h264-profile" => {
                    options.profile = match value {
                        "baseline" => Profile::Baseline,
                        "main" => Profile::Main,
                        "high" => Profile::High,
                        _ => return Err("--h264-profile: expected baseline, main or high".into()),
                    }
                }
                "--keyint-s" => {
                    options.keyint_s = value
                        .parse::<f64>()
                        .ok()
                        .filter(|s| (1.0 / 30.0..=10800.0).contains(s))
                        .ok_or("--keyint-s: expected seconds from 1/30 to 10800")?
                }
                "--bframes" => {
                    options.bframes = number()
                        .filter(|n| *n <= 4)
                        .ok_or("--bframes: expected an integer from 0 to 4")?
                        as u8;
                    explicit_bframes = true;
                }
                "--aac-kbps" => {
                    options.aac_kbps = number()
                        .filter(|n| (64..=512).contains(n))
                        .ok_or("--aac-kbps: expected an integer from 64 to 512")?
                }
                _ => return Err(format!("unknown MP4 option: {flag}").into()),
            }
        }
        if options.profile == Profile::Baseline {
            if explicit_bframes && options.bframes != 0 {
                return Err("--bframes: baseline requires zero B-frames".into());
            }
            options.bframes = 0;
        }
        if options.bframes == 4 {
            return Err("--bframes: the pinned H.264 encoder supports at most 3".into());
        }
        Ok(options)
    }

    pub(super) fn for_timeline(mut self, t: &Timeline) -> Self {
        // A held reference decoded ahead of B-frames would advance DTS by
        // the whole hold before those earlier pictures could be displayed.
        if t.encode.hold_identical {
            self.bframes = 0;
        }
        self
    }

    pub(super) fn gop_frames(self, fps: u32) -> u32 {
        ((self.keyint_s * f64::from(fps)).round() as u32).max(1)
    }

    pub(super) fn keyint_fits(self, fps: u32) -> bool {
        fps > 0 && self.keyint_s >= 1.0 / f64::from(fps)
    }

    pub(super) fn receipt(self, video: bool) -> Value {
        if !video {
            return json!({"aac_kbps": self.aac_kbps});
        }
        let profile = match self.profile {
            Profile::Baseline => "baseline",
            Profile::Main => "main",
            Profile::High => "high",
            Profile::High10 => unreachable!("CLI offers 8-bit profiles"),
        };
        json!({"h264_crf":self.crf,"h264_profile":profile,
            "keyint_s":self.keyint_s,"bframes":self.bframes,"aac_kbps":self.aac_kbps})
    }
}

pub(super) fn chunk(
    t: &Timeline,
    directories: &[Input],
    start: u64,
    end: u64,
    progress: &Progress,
    options: Mp4Options,
) -> Result<Chunk> {
    let v = &t.video;
    let mut cfg = EncoderConfig::new(v.width as u32, v.height as u32, v.fps, 1);
    cfg.profile = options.profile;
    cfg.preset = Preset::Speed;
    cfg.rate = RateControl::Crf(f32::from(options.crf));
    cfg.color = ColorConfig {
        primaries: 1,
        transfer: 1,
        matrix: 1,
        full_range: false,
    };
    cfg.keyint = options.gop_frames(v.fps);
    cfg.bframes = options.bframes;
    cfg.scenecut = false;
    cfg.format = PacketFormat::LengthPrefixed;
    cfg.threads = t.encode.threads;
    let mut encoder = Encoder::new(cfg)?;
    let config = encoder.avcc();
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
    // craft-video requires a uniform input clock for B-frames. Keep its
    // presentation indices dense, then restore slot times after reordering.
    let mut slots = Vec::new();
    let scaling = visit_pictures(t, directories, start, end, progress, |k, yuv, _| {
        let input = YuvFrame {
            y: &yuv.y,
            u: &yuv.u,
            v: &yuv.v,
            y_stride: v.width,
            uv_stride: v.width / 2,
        };
        let index = start + slots.len() as u64;
        slots.push(k);
        collect(encoder.encode(&input, i64::try_from(index)?)?)?;
        Ok(())
    })?;
    collect(encoder.flush())?;
    let encoded = packets.len();
    if encoded != slots.len() {
        return refuse("encoder_packet_count");
    }
    for packet in &mut packets {
        let index = packet.pts.checked_sub(start).ok_or("invalid_h264_pts")?;
        packet.pts = *slots.get(index as usize).ok_or("invalid_h264_pts")?;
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
    pub(super) fn encode_checked(audio: &Audio, kbps: u32) -> Result<CodecOutput<Self>> {
        // Audio timeline validation and mixing produce 48 kHz stereo PCM.
        if (audio.rate(), audio.channels()) != (AUDIO_RATE, AUDIO_CHANNELS as u16) {
            return refuse("AAC: expected 48 kHz stereo PCM");
        }
        let mut encoder = aac::Encoder::new(aac::EncoderConfig::cbr(
            AUDIO_RATE,
            AUDIO_CHANNELS,
            kbps * 1000,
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

    fn track(&self) -> TrackConfig {
        let mut track = TrackConfig::new(
            SampleEntry::aac(self.config.clone(), AUDIO_CHANNELS as u32, AUDIO_RATE),
            AUDIO_RATE,
        );
        track.edits.push(Edit {
            segment_duration: self.samples as u64,
            media_time: i64::from(self.priming),
            media_rate: 0x0001_0000,
        });
        track.roll_distance = Some(-1);
        track
    }
}

fn aac_sample(data: &[u8]) -> WriteSample<'_> {
    WriteSample {
        data,
        duration: aac::FRAME_LEN as u32,
        composition_offset: 0,
        is_sync: true,
    }
}

pub fn audio_mp4(args: impl Iterator<Item = OsString>, options: Mp4Options) -> Result<u8> {
    media_audio::cli::run_with(args, |t, base, out, wav, progress| {
        let (pcm, aac, mut receipt) =
            media_audio::timeline::prepare_with_codec(t, base, |audio| {
                Aac::encode_checked(audio, options.aac_kbps)
            })?;
        progress.event("audio", "end", json!({"audio_pass":receipt.codec_passes}));
        progress.event("mux", "start", json!({}));
        if !receipt.refused {
            let mut output = Pending::new(out)?;
            let mut wav_output = wav.map(Pending::new).transpose()?;
            if let Some(wav) = &mut wav_output {
                let mut buffer = std::io::BufWriter::new(&mut wav.file);
                pcm.write_wav(&mut buffer, WavFormat::Float32)?;
                buffer.flush()?;
            }
            let mut opts = WriterOptions::new(Brand::Mp4);
            opts.movie_timescale = AUDIO_RATE;
            let mut writer = Mp4Writer::new(&mut output.file, opts)?;
            let track = writer.add_track(aac.track())?;
            for packet in &aac.packets {
                writer.write_sample(track, aac_sample(packet))?;
            }
            writer.finish_faststart()?.flush()?;
            receipt.bytes = output.file.metadata()?.len();
            output.publish()?;
            if let Some(wav) = &mut wav_output {
                wav.publish()?;
                wav.commit();
            }
            output.commit();
        }
        Ok((
            receipt,
            Some(json!({"codec":"aac","encode":options.receipt(false)})),
        ))
    })
}

pub(super) fn mux(
    file: File,
    spool: &mut impl Read,
    t: &Timeline,
    video: VideoResult,
    audio: Option<Aac>,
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
    let timescale = v.fps * video.ticks_per_slot;
    let mut track = TrackConfig::new(
        SampleEntry::avc(avc, v.width as u16, v.height as u16),
        timescale,
    );
    if video.composition_shift != 0 {
        track.edits.push(Edit {
            segment_duration: if video.ticks_per_slot == 1 {
                frame(t.duration_s) * u64::from(AUDIO_RATE) / u64::from(v.fps)
            } else {
                (t.duration_s * f64::from(AUDIO_RATE)).round() as u64
            },
            media_time: i64::try_from(video.composition_shift)?,
            media_rate: 0x0001_0000,
        });
    }
    let vid = writer.add_track(track)?;
    let aid = audio
        .as_ref()
        .map(|audio| writer.add_track(audio.track()))
        .transpose()?;
    let mut audio_packets = audio
        .iter()
        .flat_map(|audio| &audio.packets)
        .enumerate()
        .peekable();
    let mut keyframes = 0;
    let mut dts = 0;
    for _ in 0..video.packets {
        let max_audio_dts = dts * u64::from(AUDIO_RATE) / u64::from(timescale)
            + u64::from(audio.as_ref().map_or(0, |audio| audio.priming));
        while audio_packets
            .peek()
            .is_some_and(|(i, _)| (*i as u64) * aac::FRAME_LEN as u64 <= max_audio_dts)
        {
            let (_, data) = audio_packets.next().unwrap();
            writer.write_sample(aid.ok_or("missing AAC track")?, aac_sample(data.as_slice()))?;
        }
        let packet = read_packet(spool)?;
        let duration = video.duration(packet.pts);
        let pts = packet.pts * u64::from(video.ticks_per_slot);
        // Shift composition times uniformly so older readers get ctts v0.
        // The video edit removes the same shift from the presentation timeline.
        writer.write_sample(
            vid,
            WriteSample {
                data: &packet.data,
                duration,
                composition_offset: i32::try_from(
                    i64::try_from(pts + video.composition_shift)? - i64::try_from(dts)?,
                )?,
                is_sync: packet.key_frame,
            },
        )?;
        keyframes += usize::from(packet.key_frame);
        dts += u64::from(duration);
    }
    for (_, data) in audio_packets {
        writer.write_sample(aid.ok_or("missing AAC track")?, aac_sample(data.as_slice()))?;
    }
    writer.finish_faststart()?.flush()?;
    Ok(keyframes)
}
