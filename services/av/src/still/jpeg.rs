// Adapted from craft-libs crates/image-codecs/src/codecs/jpeg.rs @1076f1a27c8b07c367d4f53dac715e18b1a8203a
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

use super::image::{ChannelLayout, Metadata, SampleType};
use super::{Image, MAX_BYTES, MAX_PIXELS, Picture, Result, check_size};

const EXIF: &[u8] = b"Exif\0\0";
const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const ICC: &[u8] = b"ICC_PROFILE\0";

pub fn decode(bytes: &[u8]) -> Result<Picture> {
    let frame = craft_jpeg::frame(bytes).ok_or("JPEG has no frame header")?;
    let mut meta = Metadata::default();
    let mut icc = Vec::new();
    let mut adobe = None;
    let mut adobe_marker = false;
    let mut size = None;
    let mut at = 2;
    while let Some([0xff, marker, hi, lo]) =
        bytes.get(at..).and_then(|s| s.first_chunk::<4>()).copied()
    {
        match marker {
            0xff => {
                at += 1;
                continue;
            }
            0x01 | 0xd0..=0xd8 => {
                at += 2;
                continue;
            }
            0xd9 | 0xda => break,
            _ => {}
        }
        let len = usize::from(u16::from_be_bytes([hi, lo]));
        let Some(segment) = bytes.get(at + 4..at + 2 + len) else {
            break;
        };
        match marker {
            0xe0 if segment.starts_with(b"JFIF\0")
                && segment.len() >= 12
                && meta.pixel_dims.is_none() =>
            {
                let [xh, xl, yh, yl] = segment[8..12].try_into()?;
                let x = u16::from_be_bytes([xh, xl]);
                let y = u16::from_be_bytes([yh, yl]);
                let scale = match segment[7] {
                    1 => 1.0 / 0.0254,
                    2 => 100.0,
                    _ => 0.0,
                };
                if x > 0 && y > 0 && scale > 0.0 {
                    meta.pixel_dims = Some(png::PixelDimensions {
                        xppu: (f32::from(x) * scale).round() as u32,
                        yppu: (f32::from(y) * scale).round() as u32,
                        unit: png::Unit::Meter,
                    });
                }
            }
            0xe1 => {
                if let Some(exif) = segment.strip_prefix(EXIF).filter(|_| meta.exif.is_none()) {
                    meta.exif = Some(exif.to_vec());
                }
                if let Some(xmp) = segment.strip_prefix(XMP).filter(|_| meta.xmp.is_none()) {
                    meta.xmp = std::str::from_utf8(xmp)
                        .ok()
                        .map(|s| s.trim_end_matches('\0').to_owned());
                }
            }
            0xe2 => {
                if let Some([part, total, payload @ ..]) = segment.strip_prefix(ICC) {
                    icc.push((*part, *total, payload));
                }
            }
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) && size.is_none() => {
                if let Some([_, hh, hl, wh, wl, ..]) = segment.get(..5) {
                    size = Some((
                        u32::from(u16::from_be_bytes([*wh, *wl])),
                        u32::from(u16::from_be_bytes([*hh, *hl])),
                    ));
                }
            }
            0xee if segment.starts_with(b"Adobe") => {
                adobe_marker = true;
                adobe = segment.get(11).copied();
            }
            _ => {}
        }
        at += 2 + len;
    }
    let (width, height) = size.ok_or("JPEG has no frame dimensions")?;
    check_size(width, height)?;
    let (complete, scanned) = scan_bytes(bytes);
    if scanned == 0
        || ((!complete || frame.marker < 0xc9)
            && u64::from(width) * u64::from(height) / 2048 > scanned)
    {
        return Err("JPEG scan data is too short for the frame it declares".into());
    }
    let mut limits = craft_jpeg::Limits::default();
    limits.max_pixels = MAX_PIXELS;
    limits.max_alloc = MAX_BYTES as u64;
    let decoded = craft_jpeg::decode(bytes, &limits, adobe)?;
    let layout = match decoded.components {
        1 => ChannelLayout::Gray,
        3 => ChannelLayout::Rgb,
        4 => ChannelLayout::Cmyk,
        _ => return Err("unsupported JPEG component count".into()),
    };
    let invert = layout == ChannelLayout::Cmyk && !adobe_marker;
    let (sample, pixels) = match decoded.samples {
        craft_jpeg::Samples::U8(mut pixels) => {
            if invert {
                pixels.iter_mut().for_each(|v| *v = !*v);
            }
            (SampleType::U8, pixels)
        }
        craft_jpeg::Samples::U16(pixels) => (
            SampleType::U16,
            pixels
                .into_iter()
                .flat_map(|v| (if invert { !v } else { v }).to_ne_bytes())
                .collect(),
        ),
    };
    let mut image = Image::new(decoded.width, decoded.height, layout, sample, pixels)?;
    icc.sort_by_key(|p| p.0);
    if let Some(&(_, total, _)) = icc.first()
        && (icc.len() == 1
            || (icc.len() == usize::from(total)
                && icc
                    .iter()
                    .enumerate()
                    .all(|(i, &(part, n, _))| usize::from(part) == i + 1 && total == n)))
    {
        image.icc = Some(
            icc.into_iter()
                .flat_map(|(_, _, bytes)| bytes.iter().copied())
                .collect(),
        );
    }
    image.meta = meta;
    image.upright(true);
    Ok(Picture {
        image,
        depth: frame.precision,
        frames: 1,
    })
}

fn scan_bytes(b: &[u8]) -> (bool, u64) {
    // Where the bytes run out: inside the image data once a scan has held some.
    let cut = |scanned| (false, scanned);
    let mut i = 2; // past SOI
    let mut scanned = 0u64;
    loop {
        let Some(&byte) = b.get(i) else {
            return cut(scanned);
        };
        if byte != 0xFF {
            // Not where a marker should be: skip to the next one, as a lenient decoder does, so
            // segments after the stray bytes (padding among them) are still recognised. Stray
            // bytes are not scan data, so they never count (junk would buy budget as padding
            // did); with no marker left, the image data ends here.
            let Some(p) = b.get(i..).and_then(|s| s.iter().position(|&v| v == 0xff)) else {
                return cut(scanned);
            };
            i += p;
            continue;
        }
        let Some(&code) = b.get(i + 1) else {
            return cut(scanned);
        };
        match code {
            0xD9 => return (true, scanned),
            0xFF => i += 1,
            0x01 | 0xD0..=0xD8 => i += 2,
            _ => {
                let Some(len) = b
                    .get(i + 2..i + 4)
                    .and_then(|s| <[u8; 2]>::try_from(s).ok())
                    .map(u16::from_be_bytes)
                else {
                    return cut(scanned);
                };
                i = i.saturating_add(2 + usize::from(len));
                if code == 0xDA {
                    let start = i;
                    loop {
                        let Some(p) = b.get(i..).and_then(|s| s.iter().position(|&v| v == 0xff))
                        else {
                            // EOF inside this scan: everything from the scan start to the end
                            // of the file is scan data (inside a declared segment it may not
                            // be, so only count what remains).
                            return cut(
                                scanned + u64::try_from(b.len().saturating_sub(start)).unwrap_or(0)
                            );
                        };
                        i += p;
                        match b.get(i + 1) {
                            Some(0x00 | 0xD0..=0xD7) => i += 2,
                            Some(0xFF) => i += 1,
                            _ => break,
                        }
                    }
                    scanned += u64::try_from(i - start).unwrap_or(0);
                }
            }
        }
    }
}

// Adapted from craft-libs crates/image-codecs/src/raw_metadata.rs @1076f1a27c8b07c367d4f53dac715e18b1a8203a
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

pub fn segments(image: &Image) -> Result<Vec<(u8, Vec<u8>)>> {
    let mut segments = Vec::new();
    segments.push((0xe0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0".to_vec()));
    if let Some(exif) = image.meta.exif.as_deref() {
        if exif.len() > 65_527 {
            return Err("EXIF larger than one APP1 segment (64 KiB)".into());
        }
        segments.push((0xe1, [&b"Exif\0\0"[..], exif].concat()));
    }
    if let Some(xmp) = image.meta.xmp.as_deref() {
        segments.push((0xe1, jpeg_xmp(xmp)?));
    }
    if let Some(icc) = image.icc.as_deref() {
        let chunks: Vec<_> = icc.chunks(65_519).collect();
        if chunks.len() > 255 {
            return Err("ICC profile too large for JPEG".into());
        }
        for (i, chunk) in chunks.iter().enumerate() {
            segments.push((
                0xe2,
                [
                    &b"ICC_PROFILE\0"[..],
                    &[i as u8 + 1, chunks.len() as u8],
                    chunk,
                ]
                .concat(),
            ));
        }
    }
    Ok(segments)
}

/// Build a single standard XMP APP1 payload, rejecting extended-XMP-sized packets.
fn jpeg_xmp(xmp: &str) -> Result<Vec<u8>> {
    let payload = [&b"http://ns.adobe.com/xap/1.0/\0"[..], xmp.as_bytes()].concat();
    if payload.len() > 65_533 {
        return Err("XMP larger than one APP1 segment (extended XMP not supported)".into());
    }
    Ok(payload)
}
