// Adapted from craft-libs crates/image-codecs/src/codecs/png.rs @1076f1a27c8b07c367d4f53dac715e18b1a8203a
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

use std::io::{Cursor, Write};

use super::image::{ChannelLayout, Cicp, Metadata, SampleType, check_buffer};
use super::{Image, MAX_BYTES, Picture, Result, check_size};

const XMP: &str = "XML:com.adobe.xmp";

pub fn decode(bytes: &[u8]) -> Result<Picture> {
    let limits = png::Limits { bytes: MAX_BYTES };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), limits);
    decoder.set_transformations(png::Transformations::EXPAND);
    let info = decoder.read_header_info()?;
    check_size(info.width, info.height)?;
    let stored =
        (u64::from(info.width) * u64::from(info.height) * info.bits_per_pixel() as u64).div_ceil(8);
    let capacity = idat_bytes(bytes) * 1032 + (1 << 20);
    if stored > capacity {
        return Err("PNG image data is too short for the declared dimensions".into());
    }
    let depth = info.bit_depth as u8;
    let mut reader = decoder.read_info()?;
    let info = reader.info();
    let frames = info.animation_control.map_or(1, |a| a.num_frames);
    let (width, height) = info
        .frame_control
        .map_or_else(|| info.size(), |f| (f.width, f.height));
    let interlaced = info.interlaced;
    let (colour, bits) = reader.output_color_type();
    let layout = match colour {
        png::ColorType::Grayscale => ChannelLayout::Gray,
        png::ColorType::GrayscaleAlpha => ChannelLayout::GrayA,
        png::ColorType::Rgb => ChannelLayout::Rgb,
        png::ColorType::Rgba => ChannelLayout::Rgba,
        png::ColorType::Indexed => return Err("PNG palette was not expanded".into()),
    };
    let sample = if bits == png::BitDepth::Sixteen {
        SampleType::U16
    } else {
        SampleType::U8
    };
    let size = check_buffer(width, height, layout, sample)?;
    let mut pixels = Vec::new();
    if interlaced {
        let size = reader
            .output_buffer_size()
            .filter(|&n| n <= MAX_BYTES)
            .ok_or("PNG output exceeds av's allocation limit")?;
        if size as u64 > capacity {
            let mut validator =
                png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: MAX_BYTES });
            validator.set_ignore_text_chunk(true);
            let mut validator = validator.read_info()?;
            while validator.next_interlaced_row()?.is_some() {}
        }
        pixels.try_reserve_exact(size)?;
        pixels.resize(size, 0);
        let frame = reader.next_frame(&mut pixels)?;
        pixels.truncate(frame.buffer_size());
    } else {
        let stride = size / height as usize;
        for end in (stride..=size).step_by(stride) {
            pixels.try_reserve(stride)?;
            pixels.resize(end, 0);
            reader
                .read_row(&mut pixels[end - stride..end])?
                .ok_or("PNG image data ended early")?;
        }
        reader.read_row(&mut [])?;
    }
    // Read ancillary chunks after IDAT. For APNG only the first image is decoded.
    if let Err(error @ png::DecodingError::LimitsExceeded) = reader.finish() {
        return Err(error.into());
    }
    if sample == SampleType::U16 && cfg!(target_endian = "little") {
        for word in pixels.as_chunks_mut::<2>().0 {
            word.swap(0, 1);
        }
    }
    let info = reader.info();
    let mut image = Image::new(width, height, layout, sample, pixels)?;
    image.icc = info.icc_profile.as_deref().map(<[u8]>::to_vec);
    image.cicp = info.coding_independent_code_points.map(|c| Cicp {
        primaries: c.color_primaries.into(),
        transfer: c.transfer_function.into(),
        #[cfg(feature = "image-avif")]
        matrix: c.matrix_coefficients.into(),
        full_range: c.is_video_full_range_image,
    });
    image.meta = Metadata {
        exif: info.exif_metadata.as_deref().map(<[u8]>::to_vec),
        pixel_dims: info
            .pixel_dims
            .filter(|d| d.unit == png::Unit::Meter && d.xppu > 0 && d.yppu > 0),
        light: info.content_light_level,
        ..Metadata::default()
    };
    read_text(info, &mut image.meta)?;
    image.upright(true);
    Ok(Picture {
        image,
        depth,
        frames,
    })
}

fn read_text(info: &png::Info<'_>, meta: &mut Metadata) -> Result<()> {
    let mut remaining = MAX_BYTES;
    for chunk in &info.uncompressed_latin1_text {
        store_text(meta, &mut remaining, &chunk.keyword, chunk.text.clone())?;
    }
    for chunk in &info.compressed_latin1_text {
        let mut chunk = chunk.clone();
        chunk.decompress_text_with_limit(remaining)?;
        store_text(meta, &mut remaining, &chunk.keyword, chunk.get_text()?)?;
    }
    for chunk in &info.utf8_text {
        let mut chunk = chunk.clone();
        chunk.decompress_text_with_limit(remaining)?;
        store_text(meta, &mut remaining, &chunk.keyword, chunk.get_text()?)?;
    }
    Ok(())
}

fn store_text(
    meta: &mut Metadata,
    remaining: &mut usize,
    keyword: &str,
    text: String,
) -> Result<()> {
    *remaining = remaining
        .checked_sub(keyword.len() + text.len())
        .ok_or("PNG text exceeds av's metadata limit")?;
    if keyword == XMP {
        meta.xmp = Some(text);
    } else {
        meta.text.push((keyword.to_owned(), text));
    }
    Ok(())
}

fn idat_bytes(b: &[u8]) -> u64 {
    let (mut p, mut total, mut in_run) = (8usize, 0u64, false);
    while let (Some(len), Some(kind)) = (
        b.get(p..p.saturating_add(4)),
        b.get(p.saturating_add(4)..p.saturating_add(8)),
    ) {
        let len = u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize;
        let data = p.saturating_add(8);
        if kind == b"IDAT" {
            in_run = true;
            total = total.saturating_add(len.min(b.len().saturating_sub(data)) as u64);
        } else if in_run {
            break;
        }
        p = data.saturating_add(len).saturating_add(4);
    }
    total
}
pub fn encode(out: &mut impl Write, image: &Image) -> Result<()> {
    use std::borrow::Cow;
    let mut info = png::Info::with_size(image.width(), image.height());
    info.color_type = match image.layout {
        ChannelLayout::Gray => png::ColorType::Grayscale,
        ChannelLayout::GrayA => png::ColorType::GrayscaleAlpha,
        ChannelLayout::Rgb => png::ColorType::Rgb,
        ChannelLayout::Rgba => png::ColorType::Rgba,
        #[cfg(feature = "image-jpeg")]
        ChannelLayout::Cmyk => png::ColorType::Rgba,
    };
    let pixels: Cow<'_, [u8]> = match image.sample {
        SampleType::U16 => {
            info.bit_depth = png::BitDepth::Sixteen;
            if cfg!(target_endian = "little") {
                Cow::Owned(
                    image
                        .pixels
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .flat_map(|[lo, hi]| [*hi, *lo])
                        .collect(),
                )
            } else {
                Cow::Borrowed(&image.pixels)
            }
        }
        SampleType::F32 => {
            info.bit_depth = png::BitDepth::Sixteen;
            Cow::Owned(
                image
                    .pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|word| {
                        let value = f32::from_ne_bytes(*word);
                        ((value.clamp(0.0, 1.0) * 65535.0).round() as u16).to_be_bytes()
                    })
                    .collect(),
            )
        }
        SampleType::U8 => Cow::Borrowed(&image.pixels),
    };
    #[cfg(feature = "image-jpeg")]
    let pixels = if image.layout == ChannelLayout::Cmyk {
        info.bit_depth = png::BitDepth::Eight;
        // An ICC profile for CMYK cannot describe RGB samples.
        Cow::Owned(image.to_rgba8())
    } else {
        info.icc_profile = image.icc.as_deref().map(Cow::Borrowed);
        pixels
    };
    #[cfg(not(feature = "image-jpeg"))]
    {
        info.icc_profile = image.icc.as_deref().map(Cow::Borrowed);
    }
    info.exif_metadata = image.meta.exif.as_deref().map(Cow::Borrowed);
    info.pixel_dims = image.meta.pixel_dims;
    let mut enc = png::Encoder::with_info(out, info)?;
    enc.set_compression(png::Compression::Balanced);
    for (key, value) in &image.meta.text {
        if value.chars().all(|c| (c as u32) <= 255) {
            enc.add_text_chunk(key.clone(), value.clone())?;
        } else {
            enc.add_itxt_chunk(key.clone(), value.clone())?;
        }
    }
    if let Some(xmp) = &image.meta.xmp {
        enc.add_itxt_chunk(XMP.into(), xmp.clone())?;
    }
    let mut writer = enc.write_header()?;
    if let Some(cicp) = image.cicp {
        writer.write_chunk(
            png::chunk::cICP,
            &[
                cicp.primaries.try_into()?,
                cicp.transfer.try_into()?,
                0,
                u8::from(cicp.full_range),
            ],
        )?;
    }
    if let Some(light) = image.meta.light {
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&light.max_content_light_level.to_be_bytes());
        bytes[4..].copy_from_slice(&light.max_frame_average_light_level.to_be_bytes());
        writer.write_chunk(png::chunk::cLLI, &bytes)?;
    }
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    Ok(())
}
