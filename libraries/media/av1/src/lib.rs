//! AV1 video and AVIF still images.

pub mod avif;
mod decoder;
#[cfg(feature = "encode")]
mod encoder;
pub mod reference;
pub use decoder::{DecodedFrame, Decoder, StillPicture, decode_still};
#[cfg(feature = "encode")]
pub use encoder::{Encoder, Packet, Prepared, Settings, Target};

#[derive(Debug)]
pub struct Error(pub String);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}

