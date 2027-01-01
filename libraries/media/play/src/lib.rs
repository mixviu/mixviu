//! Incremental video input and AV1/Opus decoding.
mod decoder;
pub mod hint;
pub mod player;
mod source;

pub use decoder::{MAX_PICTURES, OpusDecoder, OpusInfo, VideoDecoder};
pub use media_av1::DecodedFrame;
pub use media_webm::{OwnedPacket, Packet, Track};
pub use source::{Container, Source, TrackFacts};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
