//! Shared AV1/Opus demux/decode. Open reads container metadata only; timing
//! scans are explicit. Video and audio pulls use independent file cursors.
pub mod timing;
pub use media_av1::DecodedFrame;
use media_opus::{Channels, Decoder as _, OpusDecoder};
use media_webm::{Demuxer, Packet, Reader, Track};
use std::{
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    thread::{self, JoinHandle},
};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Input = Reader<BufReader<File>>;
fn open(path: &Path) -> Result<Input> {
    Ok(Reader::open(BufReader::new(File::open(path)?))?)
}
fn ns(ticks: i64, scale: u64) -> Result<i64> {
    Ok((i128::from(ticks) * i128::from(scale))
        .try_into()
        .map_err(|_| "TIMESTAMP_OVERFLOW")?)
}
pub struct TimingScan {
    pub scale_ns: u64,
    pub duration: Option<f64>,
    pub cues: usize,
    packets: Vec<Packet<'static>>,
}
impl TimingScan {
    pub fn packets(&self) -> &[Packet<'static>] {
        &self.packets
    }
}
pub struct AudioBlock {
    pub pcm: Vec<f32>,
    pub timestamp_ns: i64,
    /// Per-channel sample position relative to the first retained sample.
    pub start_sample: i64,
}
/// Shared packet policy, also used by the CLI's existing in-memory oracle.
pub struct AudioDecoder {
    decoder: OpusDecoder,
    pub channels: usize,
    skip: usize,
    pre_skip: i64,
    gain: f32,
    origin_ns: i64,
    delay: u64,
    position: Option<i64>,
}
impl AudioDecoder {
    pub fn new(t: &Track<'_>, scale: u64, origin: i64, from_start: bool) -> Result<Self> {
        let h = t.codec_private;
        if h.len() != 19 || &h[..8] != b"OpusHead" || h[8] > 15 || h[18] != 0 {
            return Err("unsupported OpusHead".into());
        }
        let channels = match h[9] {
            1 => Channels::Mono,
            2 => Channels::Stereo,
            _ => return Err("unsupported Opus channels".into()),
        };
        let pre_skip = u16::from_le_bytes([h[10], h[11]]);
        Ok(Self {
            decoder: OpusDecoder::new(channels)?,
            channels: channels.count(),
            skip: if from_start { usize::from(pre_skip) } else { 0 },
            pre_skip: i64::from(pre_skip),
            gain: 10f32.powf(i16::from_le_bytes([h[16], h[17]]) as f32 / (256.0 * 20.0)),
            origin_ns: ns(origin, scale)?,
            delay: t.codec_delay_ns,
            position: None,
        })
    }
    pub fn decode(&mut self, p: &Packet<'_>, scale: u64) -> Result<AudioBlock> {
        let pcm = self.decoder.decode(Some(p.data))?.pcm;
        let absolute_padding = p
            .discard_padding_ns
            .checked_abs()
            .ok_or("TIMESTAMP_OVERFLOW: discard padding")?;
        let padding = ((absolute_padding as u128 * 48_000 + 500_000_000) / 1_000_000_000) as usize;
        let len = pcm.len() / self.channels;
        if padding > len {
            return Err("Opus discard padding exceeds packet".into());
        }
        let start_pad = if p.discard_padding_ns < 0 { padding } else { 0 };
        let end_pad = if p.discard_padding_ns > 0 { padding } else { 0 };
        let skipped = self.skip.min(len - start_pad - end_pad);
        self.skip -= skipped;
        // Opus packet lengths are multiples of 120 samples. Recover the clock
        // phase from <=1 ms container quantisation after a cue seek. Coarser
        // containers are decoded from origin by Session::seek.
        let position = match self.position {
            Some(v) => v,
            None => i64::try_from(
                ((i128::from(ns(p.timestamp, scale)?) - i128::from(self.origin_ns)) * 48_000
                    + 60_000_000_000)
                    / 120_000_000_000
                    * 120,
            )?,
        };
        self.position = Some(
            position
                .checked_add(len as i64)
                .ok_or("TIMESTAMP_OVERFLOW")?,
        );
        let start = position
            .checked_add((start_pad + skipped) as i64)
            .ok_or("TIMESTAMP_OVERFLOW")?;
        let timestamp = i128::from(self.origin_ns) + i128::from(start) * 1_000_000_000 / 48_000
            - i128::from(self.delay);
        Ok(AudioBlock {
            pcm: pcm[(start_pad + skipped) * self.channels..(len - end_pad) * self.channels]
                .iter()
                .map(|s| *s * self.gain)
                .collect(),
            timestamp_ns: timestamp.try_into().map_err(|_| "TIMESTAMP_OVERFLOW")?,
            start_sample: start - self.pre_skip,
        })
    }
    fn trim(&self, block: &mut AudioBlock, target: i64) -> Result<()> {
        let numerator =
            (i128::from(target) - i128::from(self.origin_ns) + i128::from(self.delay)) * 48_000;
        let target_sample =
            (numerator + 999_999_999).div_euclid(1_000_000_000) - i128::from(self.pre_skip);
        let skip = (target_sample - i128::from(block.start_sample))
            .max(0)
            .min((block.pcm.len() / self.channels) as i128) as usize;
        block.pcm.drain(..skip * self.channels);
        block.start_sample += skip as i64;
        block.timestamp_ns = (i128::from(self.origin_ns)
            + (i128::from(block.start_sample) + i128::from(self.pre_skip)) * 1_000_000_000
                / 48_000
            - i128::from(self.delay))
        .try_into()?;
        Ok(())
    }
}
struct VideoPull {
    receiver: Option<Receiver<std::result::Result<DecodedFrame, String>>>,
    worker: Option<JoinHandle<()>>,
}
impl Drop for VideoPull {
    fn drop(&mut self) {
        self.receiver.take();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
/// Owned I420 and interleaved f32 PCM. Each track may be pulled independently.
/// A one-frame channel bounds video memory even when one packet repeats frames.
pub struct Session {
    path: PathBuf,
    source: Input,
    video: Option<u64>,
    audio: Option<u64>,
    pull: Option<VideoPull>,
    decoder: Option<AudioDecoder>,
    origin: Option<i64>,
    target: Option<i64>,
    from_start: bool,
    fps: Option<f64>,
    timestamps: Vec<Packet<'static>>,
}
impl Session {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let source = open(path.as_ref())?;
        let meta = source.metadata()?;
        let video = meta.tracks.iter().find(|t| t.codec == "V_AV1");
        let fps = video
            .filter(|t| t.default_duration_ns > 0)
            .map(|t| 1e9 / t.default_duration_ns as f64);
        let (video, audio) = (
            video.map(|t| t.number),
            meta.tracks
                .iter()
                .find(|t| t.codec == "A_OPUS")
                .map(|t| t.number),
        );
        drop(meta);
        Ok(Self {
            path: path.as_ref().to_owned(),
            source,
            video,
            audio,
            pull: None,
            decoder: None,
            origin: None,
            target: None,
            from_start: true,
            fps,
            timestamps: Vec::new(),
        })
    }
    pub fn metadata(&self) -> Result<Demuxer<'_>> {
        Ok(self.source.metadata()?)
    }
    pub fn fps(&self) -> Option<f64> {
        self.fps
    }
    /// Explicit full scan, retaining packet timing only, never payloads.
    pub fn scan_timing(&self) -> Result<TimingScan> {
        let mut r = open(&self.path)?;
        let mut packets = Vec::new();
        while let Some(p) = r.next_packet()? {
            if packets.len() >= 500_000 {
                return Err("packet limit".into());
            }
            packets.push(Packet {
                track: p.track,
                timestamp: p.timestamp,
                key_frame: p.key_frame,
                data: &[],
                duration: p.duration,
                discard_padding_ns: p.discard_padding_ns,
            });
        }
        let m = r.metadata()?;
        Ok(TimingScan {
            scale_ns: m.scale_ns,
            duration: m.duration,
            cues: m.cues.len(),
            packets,
        })
    }
    pub fn next_video(&mut self) -> Result<Option<DecodedFrame>> {
        let Some(track) = self.video else {
            return Ok(None);
        };
        if self.pull.is_none() {
            let (sender, receiver) = mpsc::sync_channel(1);
            let (path, target) = (self.path.clone(), self.target);
            let worker = thread::spawn(move || {
                let result = (|| -> Result<()> {
                    let mut r = open(&path)?;
                    let scale = r.metadata()?.scale_ns;
                    if let Some(target) = target {
                        r.seek(target as u64 / scale)?;
                    }
                    let mut d = media_av1::Decoder::new(4, 500_000)?;
                    let emit = |f: DecodedFrame| {
                        if target.is_none_or(|t| f.timestamp_ns >= t) {
                            sender
                                .send(Ok(f))
                                .map_err(|_| media_av1::Error("video consumer closed".into()))?;
                        }
                        Ok(())
                    };
                    while let Some(p) = r.next_packet()? {
                        if p.track == track {
                            d.submit(&p.data, ns(p.timestamp, scale)?, &emit)?;
                        }
                    }
                    d.finish(&emit)?;
                    Ok(())
                })();
                if let Err(e) = result {
                    let _ = sender.send(Err(e.to_string()));
                }
            });
            self.pull = Some(VideoPull {
                receiver: Some(receiver),
                worker: Some(worker),
            });
        }
        match self
            .pull
            .as_ref()
            .unwrap()
            .receiver
            .as_ref()
            .unwrap()
            .recv()
        {
            Ok(Ok(f)) => {
                let m = self.metadata()?;
                if self.timestamps.len() < 301 {
                    let (scale, default) = (
                        m.scale_ns,
                        m.tracks
                            .iter()
                            .find(|t| t.number == track)
                            .unwrap()
                            .default_duration_ns,
                    );
                    drop(m);
                    self.timestamps.push(Packet {
                        track,
                        timestamp: (i128::from(f.timestamp_ns) / i128::from(scale)).try_into()?,
                        key_frame: false,
                        data: &[],
                        duration: None,
                        discard_padding_ns: 0,
                    });
                    self.fps = timing::probe_video_rate(default, scale, self.timestamps.iter());
                }
                Ok(Some(f))
            }
            Ok(Err(e)) => Err(e.into()),
            Err(_) => {
                if let Some(worker) = self.pull.as_mut().unwrap().worker.take() {
                    worker.join().map_err(|_| "video decoder panicked")?;
                }
                Ok(None)
            }
        }
    }
    pub fn next_audio(&mut self) -> Result<Option<AudioBlock>> {
        let Some(track) = self.audio else {
            return Ok(None);
        };
        while let Some(p) = self.source.next_packet()? {
            if p.track != track {
                continue;
            }
            let origin = *self.origin.get_or_insert(p.timestamp);
            let m = self.source.metadata()?;
            if self.decoder.is_none() {
                self.decoder = Some(AudioDecoder::new(
                    m.tracks.iter().find(|t| t.number == track).unwrap(),
                    m.scale_ns,
                    origin,
                    self.from_start,
                )?);
            }
            let decoder = self.decoder.as_mut().unwrap();
            let mut block = decoder.decode(&p.as_packet(), m.scale_ns)?;
            if let Some(target) = self.target {
                decoder.trim(&mut block, target)?;
            }
            if !block.pcm.is_empty() {
                return Ok(Some(block));
            }
        }
        Ok(None)
    }
    /// Decode from a video keyframe and from the audio cue preceding preroll.
    /// Only output at/after target is returned. Seeks reset both decoder states.
    pub fn seek(&mut self, target_ns: i64) -> Result<()> {
        if target_ns < 0 {
            return Err("negative seek time".into());
        }
        self.pull.take();
        if self.origin.is_none() && self.audio.is_some() {
            self.next_audio()?;
        }
        let m = self.source.metadata()?;
        let scale = m.scale_ns;
        let preroll = m
            .tracks
            .iter()
            .find(|t| Some(t.number) == self.audio)
            .map_or(0, |t| t.seek_pre_roll_ns.max(80_000_000));
        drop(m);
        self.source.rewind();
        self.from_start = true;
        if scale <= 1_000_000 {
            self.from_start = self
                .source
                .seek_cluster((target_ns as u64).saturating_sub(preroll) / scale)?
                .is_none_or(|t| t == 0);
        }
        self.decoder = None;
        self.target = Some(target_ns);
        self.timestamps.clear();
        Ok(())
    }
}
