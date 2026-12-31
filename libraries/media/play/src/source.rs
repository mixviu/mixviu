use crate::{DecodedFrame, OpusDecoder, OwnedPacket, Result, Track, VideoDecoder, hint};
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

/// Opens by header contents. Packet timestamps and durations are in container
/// ticks. Seek targets and decoded picture timestamps are in nanoseconds.
pub struct Source<R = BufReader<File>> {
    webm: Reader<R>,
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
                webm: Reader::open_partial(reader)?,
            }),
            Some(Container::Mp4) => Err("MP4 support is not built in".into()),
            None => Err(hint::UNSUPPORTED_CONTAINER.into()),
        }
    }

    pub fn track_facts(&self) -> Result<TrackFacts<'_>> {
        let meta = self.webm.metadata()?;
        Ok(TrackFacts {
            tracks: meta.tracks,
            scale_ns: meta.scale_ns,
            duration: meta.duration,
        })
    }

    pub fn next_packet(&mut self) -> Result<Option<OwnedPacket>> {
        Ok(self.webm.next_packet()?)
    }

    pub fn rewind(&mut self) {
        self.webm.rewind();
    }

    /// Position at the video cue at or before the target. If no cue matches,
    /// rewind and return None.
    pub fn seek_keyframe(&mut self, target_ns: u64) -> Result<Option<u64>> {
        let scale_ns = self.webm.metadata()?.scale_ns;
        let cue = self.webm.seek(target_ns / scale_ns)?;
        if cue.is_none() {
            self.rewind();
        }
        Ok(cue.map(|ticks| ticks * scale_ns))
    }

    pub fn video_decoder(&self, threads: u8) -> Result<VideoDecoder> {
        self.video_decoder_with_delay(threads, 1)
    }

    pub fn video_decoder_with_delay(
        &self,
        threads: u8,
        max_frame_delay: u8,
    ) -> Result<VideoDecoder> {
        let facts = self.track_facts()?;
        let track = facts
            .tracks
            .iter()
            .find(|t| t.codec == "V_AV1")
            .ok_or(hint::VideoInputError::NoAv1)?;
        VideoDecoder::new_with_delay(track.number, facts.scale_ns, threads, max_frame_delay)
    }

    pub fn cues(&mut self) -> Result<Vec<(u64, u64)>> {
        let _ = self.webm.seek(0)?;
        self.webm.rewind();
        let meta = self.webm.metadata()?;
        let scale_ns = meta.scale_ns;
        Ok(meta
            .cues
            .iter()
            .map(|c| (c.timestamp.saturating_mul(scale_ns), c.cluster_position))
            .collect())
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

    /// Decode the picture shown at the target, including inside a long hold.
    /// The search starts afresh on each call and consumes packets through the
    /// first video packet after the target, if present.
    pub fn seek_picture(&mut self, target_ns: u64, threads: u8) -> Result<Option<DecodedFrame>> {
        let cue = self.seek_keyframe(target_ns)?;
        let facts = self.track_facts()?;
        let track = facts
            .tracks
            .iter()
            .find(|t| t.codec == "V_AV1")
            .ok_or(hint::VideoInputError::NoAv1)?;
        let track_number = track.number;
        let scale_ns = facts.scale_ns;
        let mut decoder = VideoDecoder::new(track_number, scale_ns, threads)?;
        if cue.is_some_and(|ns| ns > 0)
            && let Some(obus) = track
                .codec_private
                .get(4..)
                .filter(|bytes| !bytes.is_empty())
        {
            decoder.configure(obus)?;
        }
        let mut previous = None;
        let mut last = None;
        let target = i128::from(target_ns);
        let mut emit = |frame: DecodedFrame| {
            if i128::from(frame.timestamp_ns) <= target {
                last = Some(frame);
            }
            Ok(())
        };
        while let Some(packet) = self.next_packet()? {
            if packet.track != track_number {
                continue;
            }
            if previous.is_some_and(|t| packet.timestamp < t) {
                return Err("video timestamps went backwards".into());
            }
            if i128::from(packet.timestamp) * i128::from(scale_ns) > target {
                break;
            }
            previous = Some(packet.timestamp);
            decoder.submit(packet.as_packet(), &mut emit)?;
        }
        decoder.finish(&mut emit)?;
        Ok(last)
    }
}
