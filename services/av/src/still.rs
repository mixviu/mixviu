#[cfg(feature = "image-avif")]
mod avif_metadata;

#[cfg(feature = "image-gif")]
pub mod gif_image;
mod image;
#[cfg(feature = "image-jpeg")]
mod jpeg;
mod orientation;
mod png_image;
mod rgb_profiles;

use image::{ChannelLayout, SampleType};
pub use image::{Cicp, Image, luma_weights};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub use media_av1::avif::{MAX_BYTES, MAX_PIXELS, MAX_SIDE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Avif,
    Webp,
    Gif,
}

impl Format {
    pub fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "avif" => Some(Self::Avif),
            "webp" => Some(Self::Webp),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }

    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(b"\xff\xd8\xff") && !jpeg_ls(bytes) {
            Some(Self::Jpeg)
        } else if bytes.get(..4) == Some(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
            Some(Self::Webp)
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some(Self::Gif)
        } else if media_av1::avif::avif_brand(bytes) {
            Some(Self::Avif)
        } else {
            None
        }
    }

    pub fn enabled(self) -> bool {
        match self {
            Self::Png => true,
            Self::Jpeg => cfg!(feature = "image-jpeg"),
            Self::Avif => cfg!(feature = "image-avif"),
            Self::Webp => cfg!(feature = "image-webp"),
            Self::Gif => cfg!(feature = "image-gif"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Avif => "avif",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }
}

fn jpeg_ls(bytes: &[u8]) -> bool {
    let mut at = 2;
    while let Some([0xff, marker]) = bytes.get(at..).and_then(|s| s.first_chunk::<2>()).copied() {
        match marker {
            0xf7 => return true,
            0x00 | 0xc0..=0xcf | 0xd9..=0xdc | 0xde..=0xdf => return false,
            0xff => at += 1,
            0x01 | 0xd0..=0xd7 => at += 2,
            _ => {
                let Some([hi, lo]) = bytes
                    .get(at + 2..)
                    .and_then(|s| s.first_chunk::<2>())
                    .copied()
                else {
                    return false;
                };
                at += 2 + usize::from(u16::from_be_bytes([hi, lo]));
            }
        }
    }
    false
}

pub fn read(path: &Path) -> Result<Vec<u8>> {
    const MAX_INPUT: u64 = 64 * 1024 * 1024;
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_INPUT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            format!("the image input is longer than {MAX_INPUT} bytes"),
        )
        .into());
    }
    Ok(bytes)
}

pub fn check_size(width: u32, height: u32) -> Result<()> {
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err("image dimensions exceed av's 7680-side or 33-megapixel limit".into());
    }
    Ok(())
}

pub fn rgba(width: u32, height: u32, pixels: Vec<u8>) -> Result<Image> {
    Image::from_u8(width, height, ChannelLayout::Rgba, pixels)
}

pub struct Picture {
    pub image: Image,
    pub depth: u8,
    pub frames: u32,
}

impl Picture {
    pub fn probe(&self, format: Format) -> Value {
        let image = &self.image;
        json!({
            "format": format.name(), "width": image.width(), "height": image.height(),
            "bit_depth": self.depth, "alpha": image.layout.has_alpha(),
            "colour_profile": if image.icc.is_some() { "icc" }
                else if image.cicp.is_some() { "cicp" } else { "unspecified" },
            "icc_bytes": image.icc.as_ref().map(Vec::len),
            "exif": image.meta.exif.is_some(), "xmp": image.meta.xmp.is_some(),
            "frames": self.frames, "animated": self.frames > 1,
        })
    }
}

pub fn decode(format: Format, bytes: &[u8]) -> Result<Picture> {
    match format {
        Format::Png => png_image::decode(bytes),
        #[cfg(feature = "image-jpeg")]
        Format::Jpeg => jpeg::decode(bytes),
        #[cfg(feature = "image-avif")]
        Format::Avif => {
            let (image, depth) = decode_avif(bytes)?;
            Ok(Picture {
                image,
                depth,
                frames: 1,
            })
        }
        #[cfg(feature = "image-webp")]
        Format::Webp => webp(bytes),
        #[cfg(feature = "image-gif")]
        Format::Gif => gif_image::decode(bytes),
        #[allow(unreachable_patterns)]
        _ => Err("image family disabled in this av build".into()),
    }
}

#[cfg(any(feature = "image-webp", feature = "image-gif"))]
pub fn from_web_pixels(width: u32, height: u32, pixels: Vec<u8>, alpha: bool) -> Result<Image> {
    let layout = if alpha {
        ChannelLayout::Rgba
    } else {
        ChannelLayout::Rgb
    };
    Image::from_u8(width, height, layout, pixels)
}

#[cfg(feature = "image-webp")]
fn webp(bytes: &[u8]) -> Result<Picture> {
    let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes))?;
    decoder.set_memory_limit(MAX_BYTES);
    let (width, height) = decoder.dimensions();
    check_size(width, height)?;
    let mut pixels = vec![0; decoder.output_buffer_size().ok_or("WebP size overflow")?];
    decoder.read_image(&mut pixels)?;
    let mut image = from_web_pixels(width, height, pixels, decoder.has_alpha())?;
    image.icc = decoder.icc_profile()?;
    image.meta.exif = decoder.exif_metadata()?.map(webp_exif);
    image.meta.xmp = decoder
        .xmp_metadata()?
        .and_then(|xmp| String::from_utf8(xmp).ok());
    image.upright(true);
    Ok(Picture {
        image,
        depth: 8,
        frames: decoder.num_frames().max(1),
    })
}

#[cfg(feature = "image-webp")]
pub fn webp_exif(bytes: Vec<u8>) -> Vec<u8> {
    match bytes.strip_prefix(b"Exif\0\0") {
        Some(payload) => payload.to_vec(),
        None => bytes,
    }
}

pub fn fit(width: u32, height: u32, cap: u32) -> (u32, u32) {
    let long = width.max(height);
    if long <= cap {
        return (width, height);
    }
    let scale = |side| {
        ((u64::from(side) * u64::from(cap) + u64::from(long) / 2) / u64::from(long)).max(1) as u32
    };
    (scale(width), scale(height))
}

fn replace_pixels(image: &mut Image, width: u32, height: u32, pixels: Vec<u8>) -> Result<()> {
    let mut new = rgba(width, height, pixels)?;
    new.icc = image.icc.take();
    new.cicp = image.cicp.take();
    new.meta = std::mem::take(&mut image.meta);
    *image = new;
    Ok(())
}

pub fn resize(image: &mut Image, (width, height): (u32, u32)) -> Result<()> {
    check_size(width, height)?;
    if (width, height) != (image.width(), image.height()) {
        let mut bgra = image.to_rgba8();
        for [r, g, b, a] in bgra.as_chunks_mut::<4>().0 {
            let alpha = u16::from(*a);
            let associate = |c| ((u16::from(c) * alpha + 127) / 255) as u8;
            (*r, *g, *b) = (associate(*b), associate(*g), associate(*r));
        }
        let pixels = media_frame::Bgra::new(image.width() as usize, image.height() as usize, bgra)?
            .resample(width as usize, height as usize)?;
        let mut rgba = pixels.pixels().to_vec();
        for [b, g, r, a] in rgba.as_chunks_mut::<4>().0 {
            let alpha = u16::from(*a);
            let straight = |c| ((u16::from(c) * 255 + alpha / 2) / alpha.max(1)).min(255) as u8;
            (*b, *g, *r) = (straight(*r), straight(*g), straight(*b));
        }
        replace_pixels(image, width, height, rgba)?;
    }
    Ok(())
}

pub fn colour_refusal(image: &Image, format: Format, resizing: bool) -> Option<&'static str> {
    let writes_rgb = format != Format::Png || resizing;
    #[cfg(feature = "image-jpeg")]
    if image.layout == ChannelLayout::Cmyk && image.icc.is_some() {
        return Some("A CMYK profile cannot describe the RGB output");
    }
    if writes_rgb
        && matches!(image.layout, ChannelLayout::Gray | ChannelLayout::GrayA)
        && image.icc.is_some()
    {
        return Some("A greyscale profile cannot describe the RGB output");
    }
    if image.sample == SampleType::F32
        || image.cicp.is_some_and(|c| {
            (writes_rgb && c.is_hdr())
                || (format != Format::Png
                    && (format == Format::Avif || image.icc.is_none())
                    && (!matches!(c.primaries, 1 | 2) || !matches!(c.transfer, 2 | 13)))
        })
    {
        return Some("This output cannot preserve the input colour description");
    }
    None
}

#[cfg(all(test, feature = "image-jpeg"))]
#[test]
fn cmyk_profile_is_refused_for_every_rgb_output_until_converted() {
    let mut image = Image::from_u8(1, 1, ChannelLayout::Cmyk, vec![20, 110, 200, 5]).unwrap();
    image.icc = Some(craft_cms::builtin::COATED_CMYK_ICC.to_vec());
    let formats = [
        Format::Png,
        Format::Jpeg,
        Format::Webp,
        Format::Gif,
        Format::Avif,
    ];
    for format in formats {
        assert!(colour_refusal(&image, format, false).is_some());
    }
    srgb(&mut image).unwrap();
    assert_eq!(image.layout, ChannelLayout::Rgba);
    assert!(image.icc.is_none());
    for format in formats {
        assert!(colour_refusal(&image, format, false).is_none());
    }
}

pub fn srgb(image: &mut Image) -> Result<()> {
    if image.icc.is_some() || image.cicp.is_some() {
        let pixels = image.to_srgb()?;
        replace_pixels(image, image.width(), image.height(), pixels)?;
    }
    image.icc = None;
    image.cicp = None;
    Ok(())
}

pub fn encode(
    out: &mut impl Write,
    image: &Image,
    format: Format,
    quality: u8,
    lossless: bool,
) -> Result<()> {
    let (width, height) = (image.width(), image.height());
    let _ = (width, height, quality, lossless);
    if format == Format::Png {
        return png_image::encode(out, image);
    }
    #[cfg(any(
        feature = "image-jpeg",
        feature = "image-avif",
        feature = "image-webp",
        feature = "image-gif"
    ))]
    let pixels = image.to_rgba8();
    #[cfg(any(feature = "image-avif", feature = "image-webp"))]
    let has_alpha = pixels.chunks_exact(4).any(|p| p[3] != 255);
    match format {
        Format::Png => unreachable!(),
        #[cfg(feature = "image-jpeg")]
        Format::Jpeg => {
            let segments = jpeg::segments(image)?;
            // Composite transparency on white for JPEG.
            let rgb: Vec<_> = pixels
                .chunks_exact(4)
                .flat_map(|p| {
                    let a = u16::from(p[3]);
                    [p[0], p[1], p[2]]
                        .map(|c| ((u16::from(c) * a + 255 * (255 - a) + 127) / 255) as u8)
                })
                .collect();
            out.write_all(&craft_jpeg::encode_baseline_low_memory(
                &rgb,
                width as usize,
                height as usize,
                3,
                quality.max(1),
                craft_jpeg::ChromaSubsampling::S420,
                &segments,
            )?)?;
        }
        #[cfg(feature = "image-avif")]
        Format::Avif => out.write_all(&avif(image, &pixels, has_alpha, quality)?)?,
        #[cfg(feature = "image-webp")]
        Format::Webp if lossless => {
            let mut enc = image_webp::WebPEncoder::new(out);
            enc.set_icc_profile(image.icc.clone().unwrap_or_default());
            enc.set_exif_metadata(image.meta.exif.clone().unwrap_or_default());
            enc.set_xmp_metadata(image.meta.xmp.clone().unwrap_or_default().into_bytes());
            enc.encode(&pixels, width, height, image_webp::ColorType::Rgba8)?;
        }
        #[cfg(feature = "image-webp")]
        Format::Webp => {
            use craft_video::vp8::{Vp8Params, encode_rgba};
            let vp8 = encode_rgba(
                &pixels,
                width,
                height,
                &Vp8Params {
                    quality,
                    loop_filter: None,
                },
            )?;
            let alpha: Option<Vec<_>> =
                has_alpha.then(|| pixels.chunks_exact(4).map(|p| p[3]).collect());
            let bytes = craft_webp::still(
                width,
                height,
                &vp8.data,
                &craft_webp::Extras {
                    alpha: alpha.as_deref(),
                    icc: image.icc.as_deref(),
                    exif: image.meta.exif.as_deref(),
                    xmp: image.meta.xmp.as_deref().map(str::as_bytes),
                },
            )?;
            out.write_all(&bytes)?;
        }
        #[cfg(feature = "image-gif")]
        Format::Gif => {
            let bytes = craft_gif::write::animation(
                width,
                height,
                &[craft_gif::write::RgbaFrame {
                    pixels: &pixels,
                    delay_cs: 0,
                }],
                craft_gif::write::Options {
                    speed: 1 + i32::from(100 - quality) * 29 / 100,
                    ..Default::default()
                },
            )?;
            if let Some(icc) = &image.icc {
                // The application extension follows the logical screen and global colour table.
                let end = 13
                    + if bytes[10] & 0x80 != 0 {
                        3 * (2 << (bytes[10] & 7))
                    } else {
                        0
                    };
                out.write_all(&bytes[..end])?;
                out.write_all(b"\x21\xff\x0bICCRGBG1012")?;
                for block in icc.chunks(255) {
                    out.write_all(&[block.len() as u8])?;
                    out.write_all(block)?;
                }
                out.write_all(&[0])?;
                out.write_all(&bytes[end..])?;
            } else {
                out.write_all(&bytes)?;
            }
        }
        #[allow(unreachable_patterns)]
        _ => return Err("image family disabled in this av build".into()),
    }
    #[allow(unreachable_code)]
    Ok(())
}

#[cfg(feature = "image-avif")]
fn decode_avif(bytes: &[u8]) -> Result<(Image, u8)> {
    use image::{Metadata, check_buffer};
    let media_av1::avif::Picture {
        width: w,
        height: h,
        channels,
        samples,
        depth: bits,
        cicp,
        mut icc,
        exif,
        xmp,
    } = media_av1::avif::decode(bytes, MAX_PIXELS)?;
    let layout = if channels == 4 {
        ChannelLayout::Rgba
    } else {
        ChannelLayout::Rgb
    };
    let mut cicp = Cicp {
        primaries: cicp.primaries,
        transfer: cicp.transfer,
        matrix: cicp.matrix,
        full_range: cicp.full_range,
    };
    let (sample, pixels) = if cicp.is_hdr() {
        check_buffer(w, h, layout, SampleType::F32)?;
        let mut pixels = Vec::with_capacity(samples.len() * 4);
        for pixel in samples.chunks_exact(channels) {
            let rgb = [pixel[0], pixel[1], pixel[2]].map(|v| f32::from(v) / 65535.0);
            let rgb = if bits == 8 {
                rgb.map(|v| (v * 255.0).round() / 255.0)
            } else {
                rgb
            };
            pixels.extend(cicp.linear_rgb(rgb).into_iter().flat_map(f32::to_ne_bytes));
            if channels == 4 {
                let alpha = f32::from(pixel[3]) / 65535.0;
                let alpha = if bits == 8 {
                    (alpha * 255.0).round() / 255.0
                } else {
                    alpha
                };
                pixels.extend(alpha.to_ne_bytes());
            }
        }
        cicp = Cicp {
            transfer: 8,
            matrix: 0,
            full_range: true,
            ..cicp
        };
        icc = None;
        (SampleType::F32, pixels)
    } else if bits > 8 {
        (
            SampleType::U16,
            samples.into_iter().flat_map(u16::to_ne_bytes).collect(),
        )
    } else {
        (
            SampleType::U8,
            samples
                .into_iter()
                .map(|v| ((u32::from(v) + 128) / 257) as u8)
                .collect(),
        )
    };
    let mut image = Image::new(w, h, layout, sample, pixels)?;
    image.icc = icc;
    image.cicp = Some(cicp);
    image.meta = Metadata {
        exif,
        xmp,
        ..Metadata::default()
    };
    image.upright(false);
    Ok((image, bits))
}

#[cfg(feature = "image-avif")]
fn avif(image: &Image, pixels: &[u8], has_alpha: bool, quality: u8) -> Result<Vec<u8>> {
    use avif_serialize::{Aviffy, constants as c};
    let (width, height) = (image.width(), image.height());
    let yuv: Vec<_> = pixels
        .chunks_exact(4)
        .map(|p| {
            let (r, g, b) = (f32::from(p[0]), f32::from(p[1]), f32::from(p[2]));
            let y = 0.299 * r + 0.587 * g + 0.114 * b;
            [y, (b - y) / 1.772 + 128.0, (r - y) / 1.402 + 128.0]
                .map(|v| v.round().clamp(0.0, 255.0) as u8)
        })
        .collect();
    let color = av1_image(width, height, false, quality, |i, p| yuv[i][p])?;
    let alpha = has_alpha
        .then(|| av1_image(width, height, true, 100, |i, _| pixels[i * 4 + 3]))
        .transpose()?;
    let mut container = Aviffy::new();
    container
        .set_chroma_subsampling((false, false))
        .set_seq_profile(1)
        .set_matrix_coefficients(c::MatrixCoefficients::Bt601)
        .set_transfer_characteristics(c::TransferCharacteristics::Srgb)
        .set_color_primaries(c::ColorPrimaries::Bt709)
        .set_full_color_range(true);
    if let Some(exif) = &image.meta.exif {
        container.set_exif(exif.clone());
    }
    avif_metadata::attach(
        container.to_vec(&color, alpha.as_deref(), width, height, 8),
        image.icc.as_deref(),
        image.meta.xmp.as_deref(),
    )
}

#[cfg(feature = "image-avif")]
fn av1_image(
    width: u32,
    height: u32,
    mono: bool,
    quality: u8,
    sample: impl Fn(usize, usize) -> u8,
) -> Result<Vec<u8>> {
    use rav1e::prelude::*;
    let mut settings = EncoderConfig::with_speed_preset(8);
    settings.width = width as usize;
    settings.height = height as usize;
    settings.still_picture = true;
    settings.time_base = Rational::new(1, 1);
    settings.chroma_sampling = if mono {
        ChromaSampling::Cs400
    } else {
        ChromaSampling::Cs444
    };
    settings.pixel_range = PixelRange::Full;
    if !mono {
        settings.color_description = Some(ColorDescription {
            color_primaries: ColorPrimaries::BT709,
            transfer_characteristics: TransferCharacteristics::SRGB,
            matrix_coefficients: MatrixCoefficients::BT601,
        });
    }
    settings.quantizer = 1 + usize::from(100 - quality) * 254 / 100;
    let mut ctx: Context<u8> = Config::new()
        .with_encoder_config(settings)
        .with_threads(1)
        .new_context()?;
    let mut frame = ctx.new_frame();
    for (plane_index, plane) in frame
        .planes
        .iter_mut()
        .enumerate()
        .take(if mono { 1 } else { 3 })
    {
        for (y, row) in plane
            .mut_slice(Default::default())
            .rows_iter_mut()
            .take(height as usize)
            .enumerate()
        {
            for (x, value) in row.iter_mut().take(width as usize).enumerate() {
                *value = sample(y * width as usize + x, plane_index);
            }
        }
    }
    ctx.send_frame(frame)?;
    ctx.flush();
    loop {
        match ctx.receive_packet() {
            Ok(packet) => return Ok(packet.data),
            Err(EncoderStatus::Encoded) => {}
            Err(error) => return Err(error.into()),
        }
    }
}
