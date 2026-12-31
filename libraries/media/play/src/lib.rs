//! Incremental video input and AV1/Opus (and optional MP4 H.264/AAC) decoding.
mod decoder;
pub mod hint;
#[cfg(feature = "mp4")]
pub mod mp4;
pub mod player;
mod source;

#[cfg(feature = "mp4")]
pub use decoder::AacDecoder;
pub use decoder::{AudioDecoder, MAX_PICTURES, OpusDecoder, OpusInfo, VideoDecoder};
pub use media_av1::DecodedFrame;
pub use media_webm::{OwnedPacket, Packet, Track};
pub use source::{Container, Source, TrackFacts};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
