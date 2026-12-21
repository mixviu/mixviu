// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{MAX_EMBEDDED_SIDE, MAX_PIXELS};
use resvg::usvg::ImageKind;
use std::sync::Arc;

type Size = (u32, u32);
type Kind = fn(Arc<Vec<u8>>) -> ImageKind;
const HEADER: &str = "SVG embedded image dimensions could not be read";

pub(super) fn admit(bytes: &[u8], total: u64) -> Result<(Kind, u64), &'static str> {
    let (kind, size): (Kind, Size) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        (ImageKind::PNG, png_size(bytes).ok_or(HEADER)?)
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        (ImageKind::JPEG, jpeg_size(bytes).ok_or(HEADER)?)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        (ImageKind::GIF, gif_size(bytes)?)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        (ImageKind::WEBP, webp_size(bytes)?)
    } else {
        return Err("SVG embedded image must be PNG, JPEG, GIF or WebP");
    };
    let total = total + pixels(size)?;
    if total > MAX_PIXELS {
        return Err("SVG embedded image over pixel budget");
    }
    Ok((kind, total))
}

fn pixels((width, height): Size) -> Result<u64, &'static str> {
    if width == 0 || height == 0 {
        return Err(HEADER);
    }
    if width > MAX_EMBEDDED_SIDE || height > MAX_EMBEDDED_SIDE {
        return Err("SVG embedded image header exceeds side limit");
    }
    let count = u64::from(width) * u64::from(height);
    if count > MAX_PIXELS {
        return Err("SVG embedded image over pixel budget");
    }
    Ok(count)
}

fn png_size(bytes: &[u8]) -> Option<Size> {
    let ihdr = bytes.get(8..33)?;
    if !ihdr.starts_with(b"\0\0\0\x0dIHDR") {
        return None;
    }
    let width = u32::from_be_bytes(ihdr[8..12].try_into().ok()?);
    let height = u32::from_be_bytes(ihdr[12..16].try_into().ok()?);
    Some((width, height))
}

fn jpeg_size(bytes: &[u8]) -> Option<Size> {
    // Read the SOF with the same parser that will decode the image. Apply the
    // SVG limit ourselves so oversized headers get a distinct error.
    let options = zune_jpeg::zune_core::options::DecoderOptions::default()
        .set_max_width(usize::from(u16::MAX))
        .set_max_height(usize::from(u16::MAX));
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(bytes, options);
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    Some((u32::from(info.width), u32::from(info.height)))
}

fn gif_size(bytes: &[u8]) -> Result<Size, &'static str> {
    let [w0, w1, h0, h1, ..] = bytes.get(6..13).ok_or(HEADER)? else {
        return Err(HEADER);
    };
    let size = (
        u32::from(u16::from_le_bytes([*w0, *w1])),
        u32::from(u16::from_le_bytes([*h0, *h1])),
    );
    pixels(size)?;
    // resvg decodes the first frame. Its GIF decoder does not require that
    // frame to fit the logical screen unless this option is switched on.
    let mut options = gif::DecodeOptions::new();
    options.check_frame_consistency(true);
    options.skip_frame_decoding(true);
    let mut decoder = options.read_info(bytes).map_err(|_| HEADER)?;
    decoder
        .next_frame_info()
        .map_err(|_| HEADER)?
        .ok_or(HEADER)?;
    Ok(size)
}

fn le24(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}

fn vp8_size(tag: &[u8], data: &[u8]) -> Option<Size> {
    match tag {
        b"VP8 " if data.get(3..6) == Some(b"\x9d\x01\x2a") && data[0] & 1 == 0 => {
            let width = u16::from_le_bytes(data.get(6..8)?.try_into().ok()?);
            let height = u16::from_le_bytes(data.get(8..10)?.try_into().ok()?);
            Some((u32::from(width & 0x3fff), u32::from(height & 0x3fff)))
        }
        b"VP8L" if data.first() == Some(&0x2f) => {
            let header = u32::from_le_bytes(data.get(1..5)?.try_into().ok()?);
            (header >> 29 == 0).then_some(((header & 0x3fff) + 1, ((header >> 14) & 0x3fff) + 1))
        }
        _ => None,
    }
}

fn webp_chunk<'a>(bytes: &mut &'a [u8]) -> Option<([u8; 4], &'a [u8])> {
    let tag = bytes.get(..4)?.try_into().ok()?;
    let len = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize;
    let data = bytes.get(8..)?.get(..len)?;
    *bytes = bytes.get(8..)?.get(len.checked_add(len % 2)?..)?;
    Some((tag, data))
}

fn webp_size(bytes: &[u8]) -> Result<Size, &'static str> {
    let riff_size = u32::from_le_bytes(bytes[4..8].try_into().map_err(|_| HEADER)?) as usize;
    if riff_size != bytes.len() - 8 {
        return Err(HEADER);
    }
    let mut chunks = &bytes[12..];
    let (tag, data) = webp_chunk(&mut chunks).ok_or(HEADER)?;
    if &tag != b"VP8X" {
        return vp8_size(&tag, data).ok_or(HEADER);
    }
    if data.len() != 10 {
        return Err(HEADER);
    }
    let size = (le24(&data[4..7]) + 1, le24(&data[7..10]) + 1);
    pixels(size)?;

    // VP8 decoding allocates from its bitstream dimensions before checking
    // them against the extended canvas or animation frame descriptor.
    let mut has_image = false;
    while !chunks.is_empty() {
        let (tag, data) = webp_chunk(&mut chunks).ok_or(HEADER)?;
        match &tag {
            b"VP8 " | b"VP8L" => {
                check_webp_image(&tag, data, size)?;
                has_image = true;
            }
            b"ANMF" => {
                let (header, mut frame) = data.split_at_checked(16).ok_or(HEADER)?;
                let pos = (2 * le24(&header[..3]), 2 * le24(&header[3..6]));
                let frame_size = (le24(&header[6..9]) + 1, le24(&header[9..12]) + 1);
                if pos.0 + frame_size.0 > size.0 || pos.1 + frame_size.1 > size.1 {
                    return Err(HEADER);
                }
                let (mut tag, mut data) = webp_chunk(&mut frame).ok_or(HEADER)?;
                if &tag == b"ALPH" {
                    (tag, data) = webp_chunk(&mut frame).ok_or(HEADER)?;
                }
                check_webp_image(&tag, data, frame_size)?;
                has_image = true;
            }
            _ => {}
        }
    }
    has_image.then_some(size).ok_or(HEADER)
}

fn check_webp_image(tag: &[u8], data: &[u8], expected: Size) -> Result<(), &'static str> {
    let size = vp8_size(tag, data).ok_or(HEADER)?;
    pixels(size)?;
    (size == expected).then_some(()).ok_or(HEADER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_extended_webp_checks_canvas_and_bitstream_dimensions() {
        // A VP8X canvas and a matching VP8 frame header, without pixel data.
        let mut bytes = *b"RIFF\x28\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\x07\0\0\x03\0\0VP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a\x08\0\x04\0";
        assert_eq!(webp_size(&bytes), Ok((8, 4)));
        bytes[44..48].copy_from_slice(&[0xff, 0x3f, 0xff, 0x3f]);
        assert_eq!(
            webp_size(&bytes),
            Err("SVG embedded image over pixel budget")
        );
        bytes[26] = 1;
        assert_eq!(
            webp_size(&bytes),
            Err("SVG embedded image header exceeds side limit")
        );
    }
}
