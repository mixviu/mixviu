#[cfg(feature = "mp4")]
use crate::mp4::{Mp4Reader, PLAYBACK_INPUT_LIMIT};
use crate::{
    AudioDecoder, DecodedFrame, OpusDecoder, OwnedPacket, Result, Track, VideoDecoder, hint,
};
use media_webm::Reader;
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Webm,
    Mp4,
}

impl Container {
    pub fn sniff(prefix: &[u8]) -> Option<Self> {
        if prefix.get(4..8) == Some(b"ftyp") {
            Some(Self::Mp4)
        } else if prefix.starts_with(b"\x1a\x45\xdf\xa3") {
            Some(Self::Webm)
        } else {
            None
        }
    }
}

pub struct TrackFacts<'a> {
    pub tracks: Vec<Track<'a>>,
    pub scale_ns: u64,
    /// Segment duration in container ticks, when declared.
    pub duration: Option<f64>,
}

enum Inner<R> {
    Webm(Reader<R>),
    #[cfg(feature = "mp4")]
    Mp4(Mp4Reader<R>),
}

/// Opens by header contents. Packet timestamps and durations are in container
/// ticks (nanoseconds with `scale_ns == 1` for MP4). Seek targets and decoded
/// picture timestamps are in nanoseconds.
pub struct Source<R = BufReader<File>> {
    inner: Inner<R>,
}

impl Source {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::from_reader(BufReader::new(File::open(path)?))
    }
}

impl<R: Read + Seek> Source<R> {
    pub fn from_reader(mut reader: R) -> Result<Self> {
        reader.seek(SeekFrom::Start(0))?;
        let mut prefix = Vec::with_capacity(12);
        (&mut reader).take(12).read_to_end(&mut prefix)?;
        match Container::sniff(&prefix) {
            Some(Container::Webm) => Ok(Self {
                inner: Inner::Webm(Reader::open_partial(reader)?),
            }),
            #[cfg(feature = "mp4")]
            Some(Container::Mp4) => Ok(Self {
                inner: Inner::Mp4(Mp4Reader::open(reader, PLAYBACK_INPUT_LIMIT)?),
            }),
            #[cfg(not(feature = "mp4"))]
            Some(Container::Mp4) => Err("MP4 support is not built in".into()),
            None => Err(hint::UNSUPPORTED_CONTAINER.into()),
        }
    }

    pub fn container(&self) -> Container {
        match &self.inner {
            Inner::Webm(_) => Container::Webm,
            #[cfg(feature = "mp4")]
            Inner::Mp4(_) => Container::Mp4,
        }
    }

    pub(crate) fn has_hevc(&self) -> bool {
        match &self.inner {
            Inner::Webm(_) => false,
            #[cfg(feature = "mp4")]
            Inner::Mp4(mp4) => mp4.has_hevc(),
        }
    }

    pub(crate) fn check_playback_edits(&self) -> Result<()> {
        match &self.inner {
            Inner::Webm(_) => Ok(()),
            #[cfg(feature = "mp4")]
            Inner::Mp4(mp4) => mp4.check_playback_edits(),
        }
    }

    pub(crate) fn video_display(
        &self,
        track_number: u64,
        coded_width: u32,
        coded_height: u32,
    ) -> (u32, u32, u8) {
        match &self.inner {
            Inner::Webm(_) => (coded_width, coded_height, 0),
            #[cfg(feature = "mp4")]
            Inner::Mp4(mp4) => mp4.video_display(track_number, coded_width, coded_height),
        }
    }

    pub(crate) fn select_track(&mut self, track_number: u64) {
        #[cfg(feature = "mp4")]
        if let Inner::Mp4(mp4) = &mut self.inner {
            mp4.select_track(track_number);
        }
        #[cfg(not(feature = "mp4"))]
        let _ = track_number;
    }

    pub fn track_facts(&self) -> Result<TrackFacts<'_>> {
        match &self.inner {
            Inner::Webm(webm) => {
                let meta = webm.metadata()?;
                Ok(TrackFacts {
                    tracks: meta.tracks,
                    scale_ns: meta.scale_ns,
                    duration: meta.duration,
                })
            }
            #[cfg(feature = "mp4")]
            Inner::Mp4(mp4) => Ok(mp4.track_facts()),
        }
    }

    pub fn next_packet(&mut self) -> Result<Option<OwnedPacket>> {
        match &mut self.inner {
            Inner::Webm(webm) => Ok(webm.next_packet()?),
            #[cfg(feature = "mp4")]
            Inner::Mp4(mp4) => mp4.next_packet(),
        }
    }

    pub fn rewind(&mut self) {
        match &mut self.inner {
            Inner::Webm(webm) => webm.rewind(),
            #[cfg(feature = "mp4")]
            Inner::Mp4(mp4) => mp4.rewind(),
        }
    }

    /// Position at the video keyframe / sync sample at or before the target.
    /// If none matches, rewind and return None.
    pub fn seek_keyframe(&mut self, target_ns: u64) -> Result<Option<u64>> {
        match &mut self.inner {
            Inner::Webm(webm) => {
                let scale_ns = webm.metadata()?.scale_ns;
                let cue = webm.seek(target_ns / scale_ns)?;
                if cue.is_none() {
                    webm.rewind();
                }
                cue.map(|ticks| {
                    ticks
                        .checked_mul(scale_ns)
                        .ok_or("cue timestamp overflow".into())
                })
                .transpose()
            }
            #[cfg(feature = "mp4")]
            Inner::Mp4(mp4) => mp4.seek_keyframe(target_ns),
        }
    }

    pub(crate) fn seek_audio_cluster(&mut self, target_ns: u64) -> Result<bool> {
        match &mut self.inner {
            Inner::Webm(webm) => {
                let scale_ns = webm.metadata()?.scale_ns;
                let found = webm.seek_cluster(target_ns / scale_ns)?.is_some();
                if !found {
                    webm.rewind();
                }
                Ok(found)
            }
            #[cfg(feature = "mp4")]
            Inner::Mp4(mp4) => mp4.seek_audio(target_ns),
        }
    }

    pub fn video_decoder(&self, threads: u8) -> Result<VideoDecoder> {
        match &self.inner {
            Inner::Webm(_) => {
                let facts = self.track_facts()?;
                let track = facts
                    .tracks
                    .iter()
                    .find(|t| t.codec == "V_AV1")
                    .ok_or(hint::VideoInputError::NoAv1)?;
                let mut decoder = VideoDecoder::new(track.number, facts.scale_ns, threads)?;
                // A file may keep its Sequence Header here only. Without the marker of
                // an av1C record these bytes are something else: leave them alone.
                if track.codec_private.first() == Some(&0x81)
                    && let Some(obus) = track.codec_private.get(4..).filter(|b| !b.is_empty())
                {
                    decoder.configure(obus)?;
                }
                Ok(decoder)
            }
            #[cfg(feature = "mp4")]
            Inner::Mp4(mp4) => mp4.video_decoder(threads),
        }
    }

    pub fn opus_decoder(&self) -> Result<OpusDecoder> {
        let facts = self.track_facts()?;
        let track = facts
            .tracks
            .iter()
            .find(|t| t.codec == "A_OPUS")
            .ok_or("no Opus track")?;
        OpusDecoder::new(track.number, track.codec_private)
    }

    pub fn audio_decoder(&self) -> Result<AudioDecoder> {
        match &self.inner {
            Inner::Webm(_) => Ok(AudioDecoder::Opus(self.opus_decoder()?)),
            #[cfg(feature = "mp4")]
            Inner::Mp4(mp4) => Ok(AudioDecoder::Aac(mp4.aac_decoder()?)),
        }
    }

    /// Decode the picture shown at the target, including inside a long hold and
    /// across B-frame reordering. The search starts afresh on each call.
    pub fn seek_picture(&mut self, target_ns: u64, threads: u8) -> Result<Option<DecodedFrame>> {
        self.seek_keyframe(target_ns)?;
        let mut decoder = self.video_decoder(threads)?;
        let container = self.container();
        let facts = self.track_facts()?;
        let track = facts
            .tracks
            .iter()
            .find(|t| t.kind == 1 && matches!(t.codec, "V_AV1" | "V_MPEG4/ISO/AVC"))
            .ok_or(match container {
                Container::Webm => hint::VideoInputError::NoAv1,
                Container::Mp4 => hint::VideoInputError::NoAvc,
            })?;
        let track_number = track.number;
        let scale_ns = facts.scale_ns;
        let mut previous = None;
        let mut last = None;
        let mut passed = false;
        let target = i128::from(target_ns);
        while !passed && let Some(packet) = self.next_packet()? {
            if packet.track != track_number {
                continue;
            }
            if previous.is_none() && !packet.key_frame {
                return Err("seek did not start on a keyframe".into());
            }
            if container == Container::Webm {
                if previous.is_some_and(|t| packet.timestamp < t) {
                    return Err("video timestamps went backwards".into());
                }
                if i128::from(packet.timestamp) * i128::from(scale_ns) > target {
                    break;
                }
            }
            previous = Some(packet.timestamp);
            decoder.submit(packet.as_packet(), |frame| {
                if i128::from(frame.timestamp_ns) <= target {
                    last = Some(frame);
                } else {
                    passed = true;
                }
                Ok(())
            })?;
        }
        if !passed {
            decoder.finish(|frame| {
                if i128::from(frame.timestamp_ns) <= target {
                    last = Some(frame);
                }
                Ok(())
            })?;
        }
        Ok(last)
    }
}
