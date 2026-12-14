#[cfg(feature = "image-avif")]
mod avif_metadata;

use craft_image_codecs::{ChannelLayout, DecodeOptions, EncodeOptions, Image, Limits};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{Cursor, Write},
    path::Path,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const MAX_PIXELS: u64 = 7680 * 4320;
pub const MAX_SIDE: u32 = 7680;
pub const MAX_BYTES: usize = 256 * 1024 * 1024;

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
        use craft_image_codecs::Format as Codec;
        match craft_image_codecs::detect(bytes)? {
            Codec::Png => Some(Self::Png),
            Codec::Jpeg => Some(Self::Jpeg),
            Codec::Avif => Some(Self::Avif),
            Codec::WebP => Some(Self::Webp),
            Codec::Gif => Some(Self::Gif),
            _ => None,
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

pub fn read(path: &Path) -> Result<Vec<u8>> {
    Ok(craft_image_codecs::read_bounded(
        File::open(path)?,
        64 * 1024 * 1024,
    )?)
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

fn limits() -> Limits {
    Limits::new(MAX_SIDE, MAX_SIDE, MAX_PIXELS, MAX_BYTES as u64)
}

pub fn rgba(width: u32, height: u32, pixels: Vec<u8>) -> Result<Image> {
    Ok(Image::from_u8(width, height, ChannelLayout::Rgba, pixels)?)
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
            "bit_depth": self.depth, "alpha": image.layout().has_alpha(),
            "colour_profile": if image.icc.is_some() { "icc" }
                else if image.cicp.is_some() { "cicp" } else { "unspecified" },
            "icc_bytes": image.icc.as_ref().map(Vec::len),
            "exif": image.meta.exif.is_some(), "xmp": image.meta.xmp.is_some(),
            "frames": self.frames, "animated": self.frames > 1,
        })
    }
}

pub fn decode(format: Format, bytes: &[u8]) -> Result<Picture> {
    let opts = DecodeOptions {
        limits: limits(),
        ..Default::default()
    };
    use craft_image_codecs::Format as Codec;
    let (image, depth, frames) = match format {
        Format::Png => {
            let header = png::Decoder::new(Cursor::new(bytes)).read_info()?;
            let info = header.info();
            let frames = info
                .animation_control
                .map_or(1, |animation| animation.num_frames);
            (
                craft_image_codecs::decode_as_with(Codec::Png, bytes, &opts)?,
                info.bit_depth as u8,
                frames,
            )
        }
        #[cfg(feature = "image-jpeg")]
        Format::Jpeg => {
            let depth = craft_jpeg::frame(bytes)
                .ok_or("JPEG has no frame header")?
                .precision;
            (
                craft_image_codecs::decode_as_with(Codec::Jpeg, bytes, &opts)?,
                depth,
                1,
            )
        }
        #[cfg(feature = "image-avif")]
        Format::Avif => {
            let (image, depth) = craft_image_codecs::decode_avif_with_depth(bytes, &opts)?;
            (image, depth, 1)
        }
        #[cfg(feature = "image-webp")]
        Format::Webp => return webp(bytes),
        #[cfg(feature = "image-gif")]
        Format::Gif => {
            let info = craft_gif::scan(bytes, 100_001).ok_or("invalid GIF header")?;
            if !info.complete {
                return Err("GIF is truncated or has too many frames".into());
            }
            let (width, height) = (u32::from(info.width), u32::from(info.height));
            check_size(width, height)?;
            let first = craft_gif::frames::read_frames(bytes, &gif_limits(1))?
                .frames
                .into_iter()
                .next()
                .ok_or("GIF has no complete frame")?;
            let alpha = info.frames.iter().any(|frame| frame.transparent.is_some());
            let mut image = if alpha {
                rgba(width, height, first.rgba)?
            } else {
                from_web_pixels(
                    width,
                    height,
                    first
                        .rgba
                        .chunks_exact(4)
                        .flat_map(|p| [p[0], p[1], p[2]])
                        .collect(),
                    false,
                )?
            };
            image.icc = craft_gif::frames::icc_profile(bytes);
            let depth = if bytes[10] & 0x80 != 0 {
                (bytes[10] & 7) + 1
            } else {
                (bytes[info.frames[0].offset + 9] & 7) + 1
            };
            (image, depth, info.frames.len().try_into()?)
        }
        #[allow(unreachable_patterns)]
        _ => return Err("image family disabled in this av build".into()),
    };
    Ok(Picture {
        image,
        depth,
        frames,
    })
}

#[cfg(feature = "image-gif")]
pub fn gif_limits(max_frames: usize) -> craft_gif::frames::FrameLimits {
    let mut limits = craft_gif::frames::FrameLimits::default();
    limits.max_frames = max_frames;
    limits.max_bytes = MAX_BYTES as u64;
    limits.max_canvas_bytes = MAX_PIXELS * 4;
    limits.max_decode_bytes = Some(MAX_BYTES as u64);
    limits
}

#[cfg(any(feature = "image-webp", feature = "image-gif"))]
pub fn from_web_pixels(width: u32, height: u32, pixels: Vec<u8>, alpha: bool) -> Result<Image> {
    let layout = if alpha {
        ChannelLayout::Rgba
    } else {
        ChannelLayout::Rgb
    };
    Ok(Image::from_u8(width, height, layout, pixels)?)
}

#[cfg(feature = "image-webp")]
fn webp(bytes: &[u8]) -> Result<Picture> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes))?;
    decoder.set_memory_limit(MAX_BYTES);
    let (width, height) = decoder.dimensions();
    check_size(width, height)?;
    let mut pixels = vec![0; decoder.output_buffer_size().ok_or("WebP size overflow")?];
    decoder.read_image(&mut pixels)?;
    let mut image = from_web_pixels(width, height, pixels, decoder.has_alpha())?;
    image.icc = decoder.icc_profile()?;
    image.meta.exif = decoder
        .exif_metadata()?
        .map(|bytes| match bytes.strip_prefix(b"Exif\0\0") {
            Some(payload) => payload.to_vec(),
            None => bytes,
        });
    image.meta.xmp = decoder.xmp_metadata()?.map(String::from_utf8).transpose()?;
    Ok(Picture {
        image,
        depth: 8,
        frames: decoder.num_frames().max(1),
    })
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
        let pixels = media_frame::Bgra::new(
            image.width() as usize,
            image.height() as usize,
            image.to_rgba8(),
        )?
        .resample(width as usize, height as usize)?;
        replace_pixels(image, width, height, pixels.pixels().to_vec())?;
    }
    Ok(())
}

pub fn srgb(image: &mut Image) -> Result<()> {
    if image.icc.is_some() || image.cicp.is_some() {
        let pixels = image.to_display_rgba8(
            craft_cms::builtin::srgb(),
            craft_cms::TransformOptions::default(),
            &limits(),
        )?;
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
        return Ok(craft_image_codecs::encode_to(
            out,
            image,
            craft_image_codecs::Format::Png,
            &EncodeOptions {
                embed_icc: true,
                embed_metadata: true,
                ..Default::default()
            },
        )?);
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
            use craft_image_codecs::raw_metadata::{JpegMetadata, jpeg_segments};
            let segments = jpeg_segments(JpegMetadata {
                icc: image.icc.as_deref(),
                exif: image.meta.exif.as_deref(),
                xmp: image.meta.xmp.as_deref(),
                ppi: None,
            })?;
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
