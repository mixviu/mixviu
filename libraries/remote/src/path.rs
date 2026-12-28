// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::{ProviderError, Result};

/// A bound on decoded byte strings at the native boundary.
const MAX_BYTES: usize = 4096;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ByteString(Vec<u8>);

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum WireBytes<T> {
    Utf8(T),
    B64(T),
}

impl ByteString {
    pub fn new(bytes: Vec<u8>) -> Result<Self> {
        if bytes.len() > MAX_BYTES {
            return Err(ProviderError::Argument);
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Serialize for ByteString {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match std::str::from_utf8(&self.0) {
            Ok(text) => WireBytes::Utf8(text).serialize(serializer),
            Err(_) => WireBytes::B64(STANDARD.encode(&self.0)).serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ByteString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let bytes = match WireBytes::<String>::deserialize(deserializer)? {
            WireBytes::Utf8(text) => text.into_bytes(),
            WireBytes::B64(encoded) if encoded.len() <= MAX_BYTES.div_ceil(3) * 4 => STANDARD
                .decode(encoded)
                .map_err(|_| de::Error::custom("invalid padded standard Base64"))?,
            WireBytes::B64(_) => return Err(de::Error::custom("byte string is too long")),
        };
        Self::new(bytes).map_err(|_| de::Error::custom("byte string is too long"))
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "ByteString")]
pub struct BytePath(ByteString);

impl BytePath {
    pub fn new(bytes: Vec<u8>) -> Result<Self> {
        Self::try_from(ByteString::new(bytes)?).map_err(|_| ProviderError::Argument)
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl TryFrom<ByteString> for BytePath {
    type Error = &'static str;

    fn try_from(bytes: ByteString) -> std::result::Result<Self, Self::Error> {
        let path = bytes.as_bytes();
        let Some(relative) = path.strip_prefix(b"/") else {
            return Err("expected an absolute byte path");
        };
        if !relative.is_empty() && !relative.split(|&byte| byte == b'/').all(valid_segment) {
            return Err("invalid byte path segment");
        }
        Ok(Self(bytes))
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "ByteString")]
pub struct ByteName(ByteString);

impl ByteName {
    pub fn new(bytes: Vec<u8>) -> Result<Self> {
        Self::try_from(ByteString::new(bytes)?).map_err(|_| ProviderError::Argument)
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl TryFrom<ByteString> for ByteName {
    type Error = &'static str;

    fn try_from(bytes: ByteString) -> std::result::Result<Self, Self::Error> {
        if !valid_segment(bytes.as_bytes()) {
            return Err("expected a single byte name");
        }
        Ok(Self(bytes))
    }
}

fn valid_segment(segment: &[u8]) -> bool {
    !matches!(segment, b"" | b"." | b"..") && !segment.contains(&0) && !segment.contains(&b'/')
}
