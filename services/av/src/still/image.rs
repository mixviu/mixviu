// Image layout and sample model adapted from craft-libs crates/image-codecs/src/image.rs
// at 1076f1a27c8b07c367d4f53dac715e18b1a8203a.
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

use craft_cms::{ColorSpace, Profile, TransformOptions, cached};

use super::{MAX_BYTES, Result, check_size, orientation, rgb_profiles};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelLayout {
    Gray,
    GrayA,
    Rgb,
    Rgba,
    #[cfg(feature = "image-jpeg")]
    Cmyk,
}

impl ChannelLayout {
    pub fn channels(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::GrayA => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
            #[cfg(feature = "image-jpeg")]
            Self::Cmyk => 4,
        }
    }

    pub fn has_alpha(self) -> bool {
        matches!(self, Self::GrayA | Self::Rgba)
    }

    fn colour_space(self) -> ColorSpace {
        match self {
            Self::Gray | Self::GrayA => ColorSpace::Gray,
            Self::Rgb | Self::Rgba => ColorSpace::Rgb,
            #[cfg(feature = "image-jpeg")]
            Self::Cmyk => ColorSpace::Cmyk,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SampleType {
    U8,
    U16,
    F32,
}

impl SampleType {
    pub fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 => 2,
            Self::F32 => 4,
        }
    }

    fn normalized(self, sample: &[u8]) -> f32 {
        match self {
            Self::U8 => f32::from(sample[0]) / 255.0,
            Self::U16 => f32::from(u16::from_ne_bytes([sample[0], sample[1]])) / 65535.0,
            Self::F32 => f32::from_ne_bytes(sample.try_into().expect("four sample bytes")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cicp {
    pub primaries: u16,
    pub transfer: u16,
    #[cfg(feature = "image-avif")]
    pub matrix: u16,
    pub full_range: bool,
}

impl Cicp {
    fn primaries(self) -> u16 {
        if self.primaries == 2 {
            1
        } else {
            self.primaries
        }
    }

    pub fn is_hdr(self) -> bool {
        matches!(self.transfer, 16 | 18)
    }

    fn profile(self) -> Result<Profile> {
        let transfer = if self.transfer == 2 {
            13
        } else {
            self.transfer
        };
        rgb_profiles::profile(self.primaries(), transfer, self.is_hdr())
    }

    pub fn linear_rgb(self, rgb: [f32; 3]) -> [f32; 3] {
        let white = craft_color::REFERENCE_WHITE_NITS as f32;
        if self.transfer == 16 {
            return rgb.map(|v| {
                craft_color::pq_eotf(v.clamp(0.0, 1.0)) * (craft_color::PQ_PEAK_NITS as f32 / white)
            });
        }
        let scene = rgb.map(|v| craft_color::hlg_inverse_oetf(v.clamp(0.0, 1.0)));
        let [r, g, b] = luma_weights(self.primaries());
        let gain = (r * scene[0] + g * scene[1] + b * scene[2])
            .max(0.0)
            .powf(0.2);
        scene.map(|v| v * gain * (1000.0 / white))
    }
}

pub fn luma_weights(primaries: u16) -> [f32; 3] {
    match primaries {
        1 | 2 => [0.2126, 0.7152, 0.0722],
        12 => [0.2290, 0.6917, 0.0793],
        _ => [0.2627, 0.6780, 0.0593],
    }
}

#[derive(Default)]
pub struct Metadata {
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<String>,
    pub text: Vec<(String, String)>,
    pub pixel_dims: Option<png::PixelDimensions>,
    pub light: Option<png::ContentLightLevelInfo>,
}

pub struct Image {
    width: u32,
    height: u32,
    pub layout: ChannelLayout,
    pub sample: SampleType,
    pub pixels: Vec<u8>,
    pub icc: Option<Vec<u8>>,
    pub cicp: Option<Cicp>,
    pub meta: Metadata,
}

pub fn check_buffer(
    width: u32,
    height: u32,
    layout: ChannelLayout,
    sample: SampleType,
) -> Result<usize> {
    check_size(width, height)?;
    let bytes = width as usize * height as usize * layout.channels() * sample.bytes();
    if bytes > MAX_BYTES {
        return Err("image exceeds av's 256 MiB allocation limit".into());
    }
    Ok(bytes)
}

impl Image {
    pub fn new(
        width: u32,
        height: u32,
        layout: ChannelLayout,
        sample: SampleType,
        pixels: Vec<u8>,
    ) -> Result<Self> {
        if pixels.len() != check_buffer(width, height, layout, sample)? {
            return Err("wrong image buffer length".into());
        }
        Ok(Self {
            width,
            height,
            layout,
            sample,
            pixels,
            icc: None,
            cicp: None,
            meta: Metadata::default(),
        })
    }

    pub fn from_u8(
        width: u32,
        height: u32,
        layout: ChannelLayout,
        pixels: Vec<u8>,
    ) -> Result<Self> {
        Self::new(width, height, layout, SampleType::U8, pixels)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn to_rgba8(&self) -> Vec<u8> {
        let size = self.sample.bytes();
        self.pixels
            .chunks_exact(self.layout.channels() * size)
            .flat_map(|pixel| {
                let at = |i| self.sample.normalized(&pixel[i * size..(i + 1) * size]);
                let (rgb, alpha) = match self.layout {
                    ChannelLayout::Gray => ([at(0); 3], 1.0),
                    ChannelLayout::GrayA => ([at(0); 3], at(1)),
                    ChannelLayout::Rgb => ([at(0), at(1), at(2)], 1.0),
                    ChannelLayout::Rgba => ([at(0), at(1), at(2)], at(3)),
                    #[cfg(feature = "image-jpeg")]
                    ChannelLayout::Cmyk => (
                        [at(0), at(1), at(2)].map(|v| (1.0 - v) * (1.0 - at(3))),
                        1.0,
                    ),
                };
                [rgb[0], rgb[1], rgb[2], alpha].map(quantize)
            })
            .collect()
    }

    pub fn upright(&mut self, apply_exif: bool) {
        let orientation = self
            .meta
            .exif
            .as_deref()
            .map_or(1, orientation::exif_orientation);
        if apply_exif && orientation != 1 {
            let (w, h) = (self.width as usize, self.height as usize);
            let (ow, oh) = if orientation >= 5 { (h, w) } else { (w, h) };
            let stride = self.layout.channels() * self.sample.bytes();
            let mut pixels = Vec::with_capacity(self.pixels.len());
            for y in 0..oh {
                for x in 0..ow {
                    let (sx, sy) = match orientation {
                        2 => (w - 1 - x, y),
                        3 => (w - 1 - x, h - 1 - y),
                        4 => (x, h - 1 - y),
                        5 => (y, x),
                        6 => (y, h - 1 - x),
                        7 => (w - 1 - y, h - 1 - x),
                        8 => (w - 1 - y, x),
                        _ => (x, y),
                    };
                    let at = (sy * w + sx) * stride;
                    pixels.extend_from_slice(&self.pixels[at..at + stride]);
                }
            }
            self.width = ow as u32;
            self.height = oh as u32;
            self.pixels = pixels;
        }
        if let Some(exif) = &mut self.meta.exif
            && let std::borrow::Cow::Owned(upright) = orientation::upright_exif(exif)
        {
            *exif = upright;
        }
        if let Some(xmp) = &mut self.meta.xmp
            && let std::borrow::Cow::Owned(upright) = orientation::upright_xmp(xmp)
        {
            *xmp = upright;
        }
    }

    pub fn to_srgb(&self) -> Result<Vec<u8>> {
        let space = self.layout.colour_space();
        let hdr = self
            .cicp
            .filter(|c| self.icc.is_none() && c.is_hdr() && space == ColorSpace::Rgb);
        let profile = if let Some(icc) = &self.icc {
            Profile::parse(icc)?
        } else if let Some(cicp) = self.cicp.filter(|_| space == ColorSpace::Rgb) {
            cicp.profile()?
        } else {
            return Ok(self.to_rgba8());
        };
        if profile.color_space != space {
            return Err(format!(
                "embedded ICC profile is {:?}, the image is {:?}",
                profile.color_space, self.layout
            )
            .into());
        }
        let display = rgb_profiles::profile(1, 13, false)?;
        let transform = cached(&profile, &display, TransformOptions::default())?;
        let channels = self.layout.channels();
        let count = self.width as usize * self.height as usize;
        let mut result = vec![255; count * 4];
        if self.sample == SampleType::U8 && hdr.is_none() {
            transform.convert_u8(&self.pixels, channels, &mut result, 4, true)?;
            return Ok(result);
        }
        let size = self.sample.bytes();
        let mut src = Vec::new();
        let mut dst = Vec::new();
        for (input, output) in self
            .pixels
            .chunks(65536 * channels * size)
            .zip(result.chunks_mut(65536 * 4))
        {
            src.clear();
            src.extend(input.chunks_exact(size).map(|p| self.sample.normalized(p)));
            if let Some(cicp) = hdr {
                for pixel in src.chunks_exact_mut(channels) {
                    let rgb = cicp.linear_rgb([pixel[0], pixel[1], pixel[2]]);
                    pixel[..3].copy_from_slice(&rgb);
                }
            }
            dst.clear();
            dst.resize(output.len(), 1.0);
            transform.convert_f32(&src, channels, &mut dst, 4, true)?;
            for (out, &v) in output.iter_mut().zip(&dst) {
                *out = quantize(v);
            }
        }
        Ok(result)
    }
}

fn quantize(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}
