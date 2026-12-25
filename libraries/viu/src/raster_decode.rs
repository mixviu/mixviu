// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Decoding one wallpaper image. The controller runs this on its one decode
//! worker, never on the UI or compositor thread.
//!
//! One file is opened once, with `O_NONBLOCK` so a FIFO can never block the
//! worker. The handle is checked (a regular file, within [`MAX_FILE_BYTES`]),
//! read through a `take` that refuses anything past the limit, and the
//! resulting bytes are the only input: the format, the header's dimensions and
//! the pixels all come from those bytes, never from a second open by path.
//! Limits are applied before any pixel is allocated: the decoder's own limits
//! (`image::Limits`), and the header's dimensions against [`MAX_SIDE`] and
//! [`MAX_PIXELS`].
//!
//! Per decode, the most memory is: the compressed bytes ([`MAX_FILE_BYTES`]),
//! the decoder's allocations ([`MAX_ALLOC_BYTES`]), and the kept RGBA, at most
//! [`MAX_PIXELS`] × 4 bytes (128 MiB) before the downscale. The downscale brings
//! the kept image to [`TARGET_SIDE`] on the longest side (56.25 MiB at most).
//! These are separate budgets: conversion can overlap the decoder's image, the
//! EXIF turn of a tagged photo briefly holds a second RGBA buffer (another
//! 128 MiB at [`MAX_PIXELS`]; none when untagged), and resizing can overlap
//! the 128 MiB RGBA buffer. Resident images are accounted separately by the
//! controller; this is not a process RSS cap.

use image::{ImageDecoder, ImageFormat, ImageReader, RgbaImage, imageops::FilterType};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Compressed input larger than this is refused.
pub const MAX_FILES: usize = 4096;
pub const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// The longest side a decoded image may have.
pub const MAX_SIDE: u32 = 16_384;
/// Pixels a decoded image may have (32 Mpx: 128 MiB of RGBA).
pub const MAX_PIXELS: u64 = 32 * 1024 * 1024;
/// Allocation the decoder may make in all, intermediates included.
pub const MAX_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
/// Extended XMP pieces a JPEG may have. The decoder sorts and scans all it has
/// so far after every marker, so its time grows with the square of their
/// number. A full piece is 64 KiB, so [`MAX_FILE_BYTES`] holds about 512.
const MAX_XMP_PIECES: usize = 1024;
const XMP_PIECE: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
/// The longest side kept: the texture target, larger images are downscaled.
pub const TARGET_SIDE: u32 = 3840;

/// A decoded wallpaper: RGBA, downscaled to the texture target.
#[derive(Debug, Clone)]
pub struct Decoded {
    /// The size of `rgba`, upright (EXIF orientation applied); downscaled by
    /// [`decode_bytes`], full resolution from [`decode_original`].
    pub size: [u32; 2],
    /// The full-resolution upright size, not the file's stored size.
    pub original_size: [u32; 2],
    pub rgba: RgbaImage,
}

impl Decoded {
    /// Bytes of RGBA this image holds.
    pub fn bytes(&self) -> u64 {
        u64::from(self.size[0]) * u64::from(self.size[1]) * 4
    }
}

/// The decoder's limits: the image's dimensions and its allocation.
fn limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC_BYTES);
    limits
}

/// Read `path` once: one opened handle, checked as a regular file, at most
/// [`MAX_FILE_BYTES`]. A FIFO or device is refused on the handle, after an
/// `O_NONBLOCK` open that cannot block.
pub fn read_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let shown = path.display();
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("{shown}: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("{shown}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{shown} is not a regular file"));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{shown} is {} bytes; the limit is {MAX_FILE_BYTES}",
            meta.len()
        ));
    }
    let mut bytes = Vec::with_capacity(meta.size().min(MAX_FILE_BYTES) as usize);
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{shown}: {e}"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("{shown} grew past the {MAX_FILE_BYTES} byte limit"));
    }
    Ok(bytes)
}

/// The dimensions a decode may allocate for.
pub fn check_dimensions(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("an empty image".into());
    }
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(format!(
            "{width} × {height} is over the {MAX_SIDE}-pixel side limit"
        ));
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!(
            "{width} × {height} is over the {MAX_PIXELS}-pixel limit"
        ));
    }
    Ok(())
}

/// Refuse a JPEG with more than [`MAX_XMP_PIECES`]; other data passes. Call it
/// before giving a file to `image`, which parses them even for the dimensions.
/// Every piece holds [`XMP_PIECE`], so counting that anywhere in the file finds
/// them all, however loosely the decoder reads markers. `file` is left where
/// it was, refused or not.
pub(crate) fn check_jpeg(file: &mut (impl BufRead + Seek)) -> Result<(), String> {
    let error = |e: std::io::Error| e.to_string();
    let start = file.stream_position().map_err(error)?;
    let mut magic = [0; 2];
    let few = match file.read_exact(&mut magic) {
        Ok(()) if magic == *b"\xff\xd8" => few_xmp_pieces(file).map_err(error)?,
        // Another format, or too short to be any.
        _ => true,
    };
    file.seek(SeekFrom::Start(start)).map_err(error)?;
    if few {
        return Ok(());
    }
    Err(format!(
        "this JPEG's metadata is in more than {MAX_XMP_PIECES} parts, too many to open; save a copy without its metadata (XMP) and open that"
    ))
}

fn few_xmp_pieces(file: &mut impl Read) -> std::io::Result<bool> {
    let mut buf = vec![0; 64 * 1024];
    let (mut kept, mut pieces) = (0, 0);
    loop {
        let read = file.read(&mut buf[kept..])?;
        if read == 0 {
            return Ok(true);
        }
        let len = kept + read;
        pieces += buf[..len]
            .windows(XMP_PIECE.len())
            .filter(|w| w[0] == XMP_PIECE[0] && *w == XMP_PIECE)
            .count();
        if pieces > MAX_XMP_PIECES {
            return Ok(false);
        }
        // The next name can start in this read and end in the next one.
        kept = len.min(XMP_PIECE.len() - 1);
        buf.copy_within(len - kept..len, 0);
    }
}

/// Decode an image under the limits, downscaled to the texture target.
/// `shown` names the source in errors and can supply the AVIF extension.
pub fn decode_bytes(bytes: &[u8], shown: &str) -> Result<Decoded, String> {
    decode_original(bytes, shown).map(|mut decoded| {
        decoded.rgba = downscale(decoded.rgba);
        decoded.size = [decoded.rgba.width(), decoded.rgba.height()];
        decoded
    })
}

/// Bounded full-resolution decode for inspecting original pixels.
pub fn decode_original(bytes: &[u8], shown: &str) -> Result<Decoded, String> {
    decode_original_with_path(bytes, shown, Some(Path::new(shown)))
}

pub(crate) fn decode_original_with_path(
    bytes: &[u8],
    shown: &str,
    path: Option<&Path>,
) -> Result<Decoded, String> {
    if crate::svg_image::looks_like(bytes) {
        let svg = crate::svg_image::Svg::parse(bytes)?;
        return Ok(Decoded {
            size: svg.size,
            original_size: svg.size,
            rgba: svg.render(svg.size)?,
        });
    }
    if raster_format(bytes, path) == Some(ImageFormat::Avif) {
        let rgba = decode_avif(bytes, MAX_PIXELS, path).map_err(|e| format!("{shown}: {e}"))?;
        let size = [rgba.width(), rgba.height()];
        return Ok(Decoded {
            size,
            original_size: size,
            rgba,
        });
    }
    let format = match image::guess_format(bytes) {
        Ok(
            format @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif),
        ) => format,
        Ok(other) => {
            return Err(format!(
                "{shown} is {other:?}, not PNG, JPEG, WebP, GIF or AVIF"
            ));
        }
        Err(_) => {
            return Err(format!(
                "{shown} is not a PNG, JPEG, WebP, GIF or AVIF image"
            ));
        }
    };
    check_jpeg(&mut Cursor::new(bytes)).map_err(|e| format!("{shown}: {e}"))?;
    // The header first: the dimensions are checked before any pixel buffer.
    let mut header = ImageReader::with_format(Cursor::new(bytes), format);
    header.limits(limits());
    let (width, height) =
        guard_decode(|| header.into_dimensions()).map_err(|e| format!("{shown}: header: {e}"))?;
    check_dimensions(width, height).map_err(|e| format!("{shown}: {e}"))?;
    let mut reader = ImageReader::with_format(BufReader::new(Cursor::new(bytes)), format);
    reader.limits(limits());
    let image = guard_decode(|| reader.into_decoder())
        .and_then(decode_upright)
        .map_err(|e| format!("{shown}: decode: {e}"))?;
    let stored = image.stored_size();
    if stored != (width, height) {
        return Err(format!("{shown}: the header and the pixels disagree"));
    }
    let rgba = image.upright().into_rgba8();
    // Reported upright: a portrait phone photo is taller than it is wide.
    Ok(Decoded {
        size: [rgba.width(), rgba.height()],
        original_size: [rgba.width(), rgba.height()],
        rgba,
    })
}

pub(crate) fn is_avif(bytes: &[u8], path: &Path) -> bool {
    raster_format(bytes, Some(path)) == Some(ImageFormat::Avif)
}

pub(crate) fn raster_format(bytes: &[u8], path: Option<&Path>) -> Option<ImageFormat> {
    if media_av1::avif::avif_brand(bytes) {
        return Some(ImageFormat::Avif);
    }
    image::guess_format(bytes).ok().or_else(|| {
        path.and_then(Path::extension)
            .and_then(ImageFormat::from_extension)
    })
}

fn check_display_colour(cicp: media_av1::avif::Cicp, path: Option<&Path>) -> Result<(), String> {
    let description = match (cicp.primaries, cicp.transfer) {
        (_, 16) => "PQ HDR AVIF".into(),
        (_, 18) => "HLG HDR AVIF".into(),
        (9 | 12, _) => "wide-gamut AVIF".into(),
        (1 | 2, 1 | 2 | 13) => return Ok(()),
        (primaries, transfer) => {
            format!("AVIF with CICP primaries {primaries} and transfer {transfer}")
        }
    };
    let input = path.and_then(Path::to_str).unwrap_or("input.avif");
    let input = if !input.starts_with('-')
        && input
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
    {
        input.to_owned()
    } else {
        let prefix = if input.starts_with('-') { "./" } else { "" };
        format!("'{prefix}{}'", input.replace('\'', "'\\''"))
    };
    Err(format!(
        "viu cannot display {description}. To convert to an sRGB PNG, run `av convert {input} output.png --srgb`."
    ))
}

pub(crate) fn decode_avif(
    bytes: &[u8],
    max_pixels: u64,
    path: Option<&Path>,
) -> Result<RgbaImage, String> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("AVIF exceeds the {MAX_FILE_BYTES}-byte limit"));
    }
    let check = |cicp| check_display_colour(cicp, path);
    let picture = media_av1::avif::decode_with_colour_check(bytes, max_pixels, &|cicp| {
        check(cicp).map_err(Into::into)
    })
    .map_err(|e| e.to_string())?;
    check(picture.cicp)?;
    // viu ignores embedded ICC profiles. Like av, it uses the container's
    // orientation, which the shared decoder has already applied.
    let quantize = |value: u16| ((u32::from(value) + 128) / 257) as u8;
    let mut rgba = Vec::with_capacity(picture.samples.len() / picture.channels * 4);
    for pixel in picture.samples.chunks_exact(picture.channels) {
        rgba.extend(pixel.iter().copied().map(quantize));
        if picture.channels == 3 {
            rgba.push(255);
        }
    }
    RgbaImage::from_raw(picture.width, picture.height, rgba)
        .ok_or("invalid AVIF pixel buffer".into())
}

pub(crate) fn read_avif(
    reader: &mut impl BufRead,
    path: &Path,
    max_pixels: u64,
) -> Result<Option<RgbaImage>, String> {
    if !is_avif(reader.fill_buf().map_err(|e| e.to_string())?, path) {
        return Ok(None);
    }
    decode_avif_reader(reader, max_pixels, path).map(Some)
}

fn decode_avif_reader(
    reader: impl Read,
    max_pixels: u64,
    path: &Path,
) -> Result<RgbaImage, String> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    decode_avif(&bytes, max_pixels, Some(path))
}

/// Open a raster file, preferring the format detected from its contents.
pub fn open_raster(path: &Path, max_pixels: u64) -> Result<RgbaImage, String> {
    let mut reader = BufReader::new(std::fs::File::open(path).map_err(|e| e.to_string())?);
    let format = raster_format(reader.fill_buf().map_err(|e| e.to_string())?, Some(path))
        .ok_or("unsupported image format")?;
    if format == ImageFormat::Avif {
        return decode_avif_reader(reader, max_pixels, path);
    }
    check_jpeg(&mut reader)?;
    let reader = ImageReader::with_format(reader, format);
    Ok(decode_bounded_upright(reader, limits(), max_pixels)?.into_rgba8())
}

pub(crate) fn decode_bounded_upright(
    mut reader: ImageReader<impl BufRead + std::io::Seek>,
    mut limits: image::Limits,
    max_pixels: u64,
) -> Result<image::DynamicImage, String> {
    reader.limits(limits.clone());
    let decoder = guard_decode(|| {
        let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
        let (width, height) = decoder.dimensions();
        if u64::from(width) * u64::from(height) > max_pixels {
            return Err(format!(
                "{width} × {height} is over the {max_pixels}-pixel limit"
            ));
        }
        // Mirror ImageReader::decode's reservation before allocating the output.
        limits
            .reserve(decoder.total_bytes())
            .map_err(|e| e.to_string())?;
        decoder.set_limits(limits).map_err(|e| e.to_string())?;
        Ok(decoder)
    })?;
    Ok(decode_upright(decoder)?.upright())
}

/// A codec can panic on malformed input, even while reading metadata. Only
/// guard per-file work whose partially decoded state is discarded on unwind.
pub(crate) fn guard_decode<T, E: std::fmt::Display>(
    decode: impl FnOnce() -> Result<T, E>,
) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode))
        .map_err(|_| "could not decode this image")?
        .map_err(|e| e.to_string())
}

/// A decoded image and the EXIF orientation it was stored with.
pub(crate) struct Oriented {
    /// The pixels as stored in the file, before the orientation is applied.
    stored: image::DynamicImage,
    orientation: image::metadata::Orientation,
}

impl Oriented {
    /// Width and height as stored in the file (what the header says).
    pub fn stored_size(&self) -> (u32, u32) {
        (self.stored.width(), self.stored.height())
    }

    /// The image as the camera meant it to be seen.
    pub fn upright(mut self) -> image::DynamicImage {
        self.stored.apply_orientation(self.orientation);
        self.stored
    }
}

/// Decode with the reader's limits and keep the EXIF orientation (JPEG, PNG
/// `eXIf`, WebP), so phone photos are not shown on their side. A missing or
/// unreadable tag means upright, as does a PNG `eXIf` after the first `IDAT`
/// (the decoder reads only the chunks before the pixels).
pub(crate) fn decode_upright(mut decoder: impl ImageDecoder) -> Result<Oriented, String> {
    guard_decode(|| {
        let mut orientation = decoder
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        // Some cameras store the tag as LONG, which image 0.25 ignores: read the
        // EXIF block ourselves, normalised to SHORT (the first tag wins).
        if let Ok(Some(mut exif)) = decoder.exif_metadata() {
            crate::image_view::normalise_orientation_long(&mut exif);
            orientation = image::metadata::Orientation::from_exif_chunk(&exif)
                .unwrap_or(image::metadata::Orientation::NoTransforms);
        }
        image::DynamicImage::from_decoder(decoder).map(|stored| Oriented {
            stored,
            orientation,
        })
    })
}

/// Read and decode the file at `path` (see [`read_bounded`], [`decode_bytes`]).
pub fn load(path: &Path) -> Result<Decoded, String> {
    let bytes = read_bounded(path)?;
    decode_bytes(&bytes, &path.display().to_string())
}

/// Deck assets are pinned at open. Check the opened file, not just a lexical
/// path, so symlinks and concurrent renames cannot escape the deck directory.
pub fn load_deck(path: &Path, deck: &Path) -> Result<Decoded, String> {
    use std::os::fd::AsRawFd;
    let base = deck
        .parent()
        .ok_or("deck directory required")?
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| e.to_string())?;
    let fd = std::path::PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
    let actual = fd.canonicalize().map_err(|e| e.to_string())?;
    if !actual.starts_with(&base) {
        return Err("image outside deck directory".into());
    }
    let bytes = read_bounded(&fd)?;
    if !is_avif(&bytes, &actual)
        && !matches!(
            image::guess_format(&bytes),
            Ok(ImageFormat::Png | ImageFormat::Jpeg)
        )
    {
        return Err("deck image must be PNG, JPEG or AVIF".into());
    }
    decode_bytes(&bytes, &actual.to_string_lossy())
}

/// Discover a bounded, non-recursive slideshow source on the decode worker.
/// The cap counts all entries, including skipped files, to bound traversal.
pub fn list_folder(path: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut paths = Vec::new();
    for (i, entry) in entries.enumerate() {
        if i >= MAX_FILES {
            return Err(format!(
                "{}: more than {} directory entries",
                path.display(),
                MAX_FILES
            ));
        }
        let entry = entry.map_err(|e| format!("{}: {e}", path.display()))?;
        if !entry
            .file_type()
            .map_err(|e| format!("{}: {e}", entry.path().display()))?
            .is_file()
        {
            continue;
        }
        let file = entry.path();
        // The document and Bus use UTF-8 paths; skip unrepresentable entries.
        if file.to_str().is_none() {
            continue;
        }
        let supported = file
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "avif"
                )
            });
        if supported {
            paths.push(file);
        }
    }
    paths.sort();
    if paths.is_empty() {
        return Err(format!(
            "{}: no PNG, JPEG, WebP, GIF, SVG or AVIF images",
            path.display()
        ));
    }
    Ok(paths)
}

/// `image` scaled down so its longest side is at most [`TARGET_SIDE`].
fn downscale(rgba: RgbaImage) -> RgbaImage {
    let (width, height) = rgba.dimensions();
    let longest = width.max(height);
    if longest <= TARGET_SIDE {
        return rgba;
    }
    let scale = f64::from(TARGET_SIDE) / f64::from(longest);
    let side = |v: u32| ((f64::from(v) * scale).round() as u32).max(1);
    image::imageops::resize(&rgba, side(width), side(height), FilterType::Triangle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_panic_is_a_decode_error() {
        enum PanicsAt {
            Orientation,
            Exif,
            Pixels,
        }
        impl ImageDecoder for PanicsAt {
            fn dimensions(&self) -> (u32, u32) {
                (1, 1)
            }
            fn color_type(&self) -> image::ColorType {
                image::ColorType::Rgba8
            }
            fn orientation(&mut self) -> image::ImageResult<image::metadata::Orientation> {
                assert!(!matches!(self, Self::Orientation));
                Ok(image::metadata::Orientation::NoTransforms)
            }
            fn exif_metadata(&mut self) -> image::ImageResult<Option<Vec<u8>>> {
                assert!(!matches!(self, Self::Exif));
                Ok(None)
            }
            fn read_image(self, _: &mut [u8]) -> image::ImageResult<()> {
                panic!("pixel decode")
            }
            fn read_image_boxed(self: Box<Self>, buf: &mut [u8]) -> image::ImageResult<()> {
                (*self).read_image(buf)
            }
        }
        for decoder in [PanicsAt::Orientation, PanicsAt::Exif, PanicsAt::Pixels] {
            assert!(decode_upright(decoder).is_err());
        }
    }

    const SMALL_AVIF: &[u8] = include_bytes!("../../media/av1/tests/fixtures/solid.avif");

    fn avif_with_property(fixture: &[u8], kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        // Append a property to the fixture's ipco and associate it with
        // the primary item. The added bytes also move its iloc extent.
        let mut bytes = fixture.to_vec();
        let property_size = 8 + payload.len() as u32;
        let mut property = Vec::new();
        property.extend(property_size.to_be_bytes());
        property.extend(kind);
        property.extend(payload);
        let added = property_size + 1;
        for (at, delta) in [
            (24, added),
            (148, added),
            (156, property_size),
            (212, 1),
            (105, added),
        ] {
            let old = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
            bytes[at..at + 4].copy_from_slice(&(old + delta).to_be_bytes());
        }
        bytes[230] = 4;
        bytes.insert(234, 4);
        bytes.splice(212..212, property);
        bytes
    }

    fn avif_with_colour(primaries: u16, transfer: u16) -> Vec<u8> {
        let mut colour = Vec::from(b"nclx");
        colour.extend(primaries.to_be_bytes());
        colour.extend(transfer.to_be_bytes());
        colour.extend([0, 6, 0x80]);
        avif_with_property(SMALL_AVIF, b"colr", &colour)
    }

    #[test]
    fn avif_bt709_transfer_displays_as_srgb() {
        let srgb = decode_original(&avif_with_colour(1, 13), "srgb.avif").unwrap();
        let bt709 = decode_original(&avif_with_colour(1, 1), "bt709.avif").unwrap();
        assert_eq!(bt709.rgba, srgb.rgba);
    }

    #[test]
    fn avif_non_display_colour_is_refused_with_conversion_help() {
        for (primaries, transfer, description) in [
            (9, 16, "PQ HDR"),
            (9, 18, "HLG HDR"),
            (9, 13, "wide-gamut"),
            (12, 13, "wide-gamut"),
        ] {
            let bytes = avif_with_colour(primaries, transfer);
            let picture = media_av1::avif::decode(&bytes, MAX_PIXELS).unwrap();
            assert_eq!(
                (picture.cicp.primaries, picture.cicp.transfer),
                (primaries, transfer)
            );
            let error = decode_original(&bytes, "picture.avif").unwrap_err();
            assert!(error.contains(description), "{error}");
            assert!(error.contains("convert to an sRGB PNG"), "{error}");
            assert!(
                error.contains("`av convert picture.avif output.png --srgb`"),
                "{error}"
            );
        }
    }

    #[test]
    fn avif_container_colour_is_refused_without_a_decodable_frame() {
        let mut bytes = avif_with_colour(9, 16);
        // Damage the frame OBU while preserving the container and sequence header.
        bytes[254 + 20] = 0xff;
        assert!(media_av1::avif::decode(&bytes, MAX_PIXELS).is_err());
        let error = decode_original(&bytes, "pq.avif").unwrap_err();
        assert!(error.contains("PQ HDR AVIF"), "{error}");
    }

    #[test]
    fn avif_irot_is_applied_by_viu() {
        let fixture = include_bytes!("../../media/av1/tests/fixtures/solid-4k.avif");
        let rotated = avif_with_property(fixture, b"irot", &[1]);
        let dir = dir();
        let path = dir.path().join("rotated.avif");
        std::fs::write(&path, rotated).unwrap();
        let surface = crate::image_view::decode_surface(&path).unwrap();
        assert_eq!(surface.size, [2160, 3840]);
    }

    #[test]
    fn avif_errors_reach_surfaces_and_the_dopus_viewer_job() {
        use crate::runtime::{Program, Runtime, Services};
        use serde_json::json;
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        let (tx, rx) = mpsc::channel();
        let mut worker = Runtime::with_services(
            4,
            Arc::new(move || {
                let _ = tx.send(());
            }),
            None,
            Services {
                rasters: Some(crate::raster::Rasters::default()),
                ..Services::default()
            },
        );
        let job = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/dopus/viewer/job.mix");
        worker
            .load(Program {
                source: std::fs::read_to_string(&job).unwrap(),
                path: job,
                scene: "viewer-job".into(),
                citizen: "viewer".into(),
            })
            .unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(10)).unwrap();
        next();
        assert!(worker.try_completion().unwrap().error.is_none());

        let mut unsupported = SMALL_AVIF.to_vec();
        let item = unsupported.windows(4).position(|b| b == b"av01").unwrap();
        unsupported[item..item + 4].copy_from_slice(b"hvc1");
        let mut oversized = SMALL_AVIF.to_vec();
        let ispe = oversized.windows(4).position(|b| b == b"ispe").unwrap();
        oversized[ispe + 8..ispe + 12].copy_from_slice(&7680u32.to_be_bytes());
        oversized[ispe + 12..ispe + 16].copy_from_slice(&4321u32.to_be_bytes());

        let dir = dir();
        for (bytes, surface_error, viewer_error) in [
            (
                SMALL_AVIF[..24].to_vec(),
                "malformed AVIF",
                "malformed AVIF",
            ),
            (avif_with_colour(9, 16), "PQ HDR AVIF", "PQ HDR AVIF"),
            (unsupported, "unsupported AVIF", "unsupported AVIF"),
            (oversized, "16777216-pixel limit", "33-megapixel limit"),
        ] {
            let path = dir.path().join("picture.avif");
            std::fs::write(&path, bytes).unwrap();
            let surface = crate::image_view::decode_surface(&path).unwrap_err();
            assert!(surface.contains(surface_error), "{surface}");
            worker
                .event("job.run".into(), json!({"path":path,"paths":[path]}))
                .unwrap();
            next();
            let done = worker.try_completion().unwrap();
            assert!(done.error.is_none(), "{:?}", done.error);
            let reply = done.reply.unwrap();
            assert_eq!(reply.rc, 0, "{}", reply.body);
            assert!(reply.body["image"].is_null(), "{}", reply.body);
            assert!(
                reply.body["message"]
                    .as_str()
                    .unwrap()
                    .contains(viewer_error),
                "{}",
                reply.body
            );
        }
    }

    #[test]
    fn open_raster_sniffs_png_and_checks_dimensions_before_decoding() {
        let dir = dir();
        for name in ["extensionless", "wrong.jpg", "wrong.avif"] {
            let path = dir.path().join(name);
            std::fs::write(&path, thumbs::png::blank()).unwrap();
            assert_eq!(open_raster(&path, 1).unwrap().dimensions(), (1, 1));
        }
        let path = dir.path().join("oversized.png");
        std::fs::write(&path, png_header(1024, 1024)).unwrap();
        let error = open_raster(&path, 1_000_000).unwrap_err();
        assert!(error.contains("1000000-pixel limit"), "{error}");
    }

    #[test]
    fn surface_sniffs_png_over_a_wrong_or_missing_extension() {
        let dir = dir();
        for name in ["extensionless", "wrong.jpg", "wrong.avif"] {
            let path = dir.path().join(name);
            std::fs::write(&path, thumbs::png::blank()).unwrap();
            assert_eq!(
                crate::image_view::decode_surface(&path).unwrap().size,
                [1, 1]
            );
        }
    }

    #[test]
    fn surface_refuses_over_budget_png_before_decoding_pixels() {
        let dir = dir();
        let path = dir.path().join("oversized.png");
        std::fs::write(&path, png_header(4097, 4096)).unwrap();
        let error = crate::image_view::decode_surface(&path).unwrap_err();
        assert!(error.contains("16777216-pixel limit"), "{error}");
    }

    fn jpeg_with_xmp_pieces(pieces: usize) -> Vec<u8> {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&image::RgbImage::new(2, 3))
            .unwrap();
        let mut file = jpeg[..2].to_vec();
        // An 18-byte comment, so that one name straddles two 64 KiB reads.
        file.extend([0xff, 0xfe, 0, 16]);
        file.extend([b' '; 14]);
        for _ in 0..pieces {
            file.extend([0xff, 0xe1, 0, 77]);
            file.extend(XMP_PIECE);
            // An id, a total size that is never reached, and offset 0.
            file.extend([b'0'; 32]);
            file.extend([0xff; 4]);
            file.extend([0; 4]);
        }
        file.extend(&jpeg[2..]);
        file
    }

    #[test]
    fn a_jpeg_with_too_many_xmp_pieces_is_refused_before_decoding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pieces.jpg");
        for (pieces, allowed) in [(MAX_XMP_PIECES, true), (MAX_XMP_PIECES + 1, false)] {
            let bytes = jpeg_with_xmp_pieces(pieces);
            std::fs::write(&path, &bytes).unwrap();
            // One byte at a time, from a position that is not the start.
            let mut slow = BufReader::with_capacity(1, Cursor::new([&b"ab"[..], &bytes].concat()));
            slow.seek(SeekFrom::Start(2)).unwrap();
            assert_eq!(check_jpeg(&mut slow).is_ok(), allowed);
            assert_eq!(slow.stream_position().unwrap(), 2);
            let results = [
                ("bytes", decode_bytes(&bytes, "a").map(drop)),
                ("file", open_raster(&path, 128).map(drop)),
                (
                    "surface",
                    crate::image_view::decode_surface(&path).map(drop),
                ),
                (
                    "preview",
                    crate::media_preview::decode(&path, "image/jpeg").map(drop),
                ),
                (
                    "document",
                    crate::annotation::document::Document::open(&path).map(drop),
                ),
            ];
            for (entry, result) in results {
                if allowed {
                    assert_eq!(result, Ok(()), "{entry}");
                } else {
                    let error = result.expect_err(entry);
                    assert!(error.contains("without its metadata"), "{entry}: {error}");
                }
            }
        }
    }

    #[test]
    fn open_raster_applies_jpeg_exif_orientation_6() {
        let dir = dir();
        let path = dir.path().join("portrait.jpg");
        let pixels = RgbImage::from_fn(16, 8, |x, _| Rgb([x as u8 * 16, 0, 0]));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&pixels)
            .unwrap();
        std::fs::write(&path, &jpeg).unwrap();
        let plain = open_raster(&path, 128).unwrap();
        let mut tagged = jpeg[..2].to_vec();
        tagged.extend(b"\xff\xe1\x00\x22Exif\0\0");
        tagged.extend(EXIF_ORIENTATION_6);
        tagged.extend(&jpeg[2..]);
        std::fs::write(&path, tagged).unwrap();
        assert_eq!(
            open_raster(&path, 128).unwrap(),
            image::imageops::rotate90(&plain)
        );
    }

    #[test]
    fn thumbnail_pixel_decoder_only_accepts_generated_png_for_avif() {
        let dir = dir();
        let original = dir.path().join("original.avif");
        std::fs::write(&original, SMALL_AVIF).unwrap();
        assert!(crate::thumbnail::decode(&original).is_none());
        let cached = dir.path().join("cached.png");
        std::fs::write(&cached, thumbs::png::blank()).unwrap();
        assert_eq!(crate::thumbnail::decode(&cached).unwrap().size, [1, 1]);
    }

    #[test]
    fn avif_pixels_reach_wallpaper_and_viewer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallpaper");
        std::fs::write(&path, SMALL_AVIF).unwrap();
        let decoded = load(&path).unwrap();
        assert_eq!(decoded.size, [16, 16]);
        assert_eq!(decoded.original_size, [16, 16]);
        for (x, y) in [(0, 0), (8, 8), (15, 15)] {
            for (actual, expected) in decoded
                .rgba
                .get_pixel(x, y)
                .0
                .into_iter()
                .zip([80, 128, 176, 255])
            {
                assert!(
                    actual.abs_diff(expected) <= 3,
                    "pixel ({x}, {y}): {actual} vs {expected}"
                );
            }
        }
        let viewer = crate::image_view::decode_surface(&path).unwrap();
        assert_eq!(viewer.size, [16, 16]);
        assert_eq!(viewer.pixels[0].to_array(), decoded.rgba.get_pixel(0, 0).0);
        assert_eq!(
            crate::media_preview::decode(&path, "image/avif").unwrap(),
            viewer
        );
    }

    #[test]
    fn avif_4k_wallpaper_fits_the_av_pixel_budget() {
        let bytes = include_bytes!("../../media/av1/tests/fixtures/solid-4k.avif");
        let decoded = decode_bytes(bytes, "4K AVIF fixture").unwrap();
        assert_eq!(decoded.original_size, [3840, 2160]);
        assert_eq!(decoded.size, [3840, 2160]);
    }

    #[test]
    fn avif_malformed_and_over_budget_return_errors() {
        let malformed = decode_original(&SMALL_AVIF[..24], "malformed.avif").unwrap_err();
        assert!(malformed.contains("malformed AVIF"), "{malformed}");

        let mut oversized = SMALL_AVIF.to_vec();
        let ispe = oversized.windows(4).position(|b| b == b"ispe").unwrap();
        // Both sides are legal; together they exceed av's decoded-pixel limit.
        oversized[ispe + 8..ispe + 12].copy_from_slice(&7680u32.to_be_bytes());
        oversized[ispe + 12..ispe + 16].copy_from_slice(&4321u32.to_be_bytes());
        let error = decode_original(&oversized, "oversized.avif").unwrap_err();
        assert!(
            error.ends_with("image dimensions exceed the 7680-side or 33-megapixel limit"),
            "{error}"
        );
    }
    use image::{DynamicImage, Rgb, RgbImage, Rgba};

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    /// CRC-32 (IEEE, reflected), as PNG chunks carry it.
    fn crc32(parts: &[&[u8]]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for part in parts {
            for &byte in *part {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = if crc & 1 == 1 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
        }
        !crc
    }

    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
    }

    /// A PNG whose header claims `width` × `height` and carries no pixels.
    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA, no interlace
        chunk(&mut out, b"IHDR", &ihdr);
        // A valid empty zlib stream lets the PNG reader inspect IDAT and
        // report dimensions. Pixel decoding is never reached by these tests.
        chunk(
            &mut out,
            b"IDAT",
            &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01],
        );
        chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn a_png_and_a_jpeg_decode_to_their_size() {
        let dir = dir();
        let png = dir.path().join("a.png");
        RgbaImage::from_pixel(40, 20, Rgba([10, 20, 30, 255]))
            .save(&png)
            .unwrap();
        let jpeg = dir.path().join("b.jpg");
        DynamicImage::ImageRgb8(RgbImage::from_pixel(30, 30, Rgb([200, 100, 50])))
            .save_with_format(&jpeg, ImageFormat::Jpeg)
            .unwrap();
        assert_eq!(load(&png).unwrap().size, [40, 20]);
        assert_eq!(load(&jpeg).unwrap().size, [30, 30]);
        let webp = dir.path().join("c.webp");
        let pixels = RgbaImage::from_pixel(7, 5, Rgba([10, 20, 30, 123]));
        pixels.save_with_format(&webp, ImageFormat::WebP).unwrap();
        let decoded = load(&webp).unwrap();
        assert_eq!(decoded.size, [7, 5]);
        assert_eq!(decoded.rgba, pixels);
        assert!(list_folder(dir.path()).unwrap().contains(&webp));
    }

    #[test]
    fn the_exif_orientation_is_applied_and_reported_upright() {
        // 2 wide × 3 tall as stored, red top-left, tagged Orientation 6
        // (rotate 90° clockwise to view), as a portrait phone photo is.
        let mut stored = RgbaImage::from_pixel(2, 3, Rgba([0, 0, 255, 255]));
        stored.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        let mut png = Vec::new();
        stored
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        let mut tagged = png[..33].to_vec(); // signature + IHDR
        chunk(&mut tagged, b"eXIf", EXIF_ORIENTATION_6);
        tagged.extend_from_slice(&png[33..]);
        let decoded = decode_original(&tagged, "portrait").unwrap();
        assert_eq!(decoded.size, [3, 2]);
        assert_eq!(decoded.original_size, [3, 2]);
        assert_eq!(decoded.rgba.get_pixel(2, 0), &Rgba([255, 0, 0, 255]));
        // Untagged, the same pixels stay as stored.
        let plain = decode_original(&png, "plain").unwrap();
        assert_eq!(plain.size, [2, 3]);
        assert_eq!(plain.rgba, stored);
    }

    const EXIF_ORIENTATION_6: &[u8] = &[
        b'I', b'I', 42, 0, 8, 0, 0, 0, // TIFF header, IFD at 8
        1, 0, // one entry
        0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, // Orientation = 6
        0, 0, 0, 0, // no next IFD
    ];

    #[test]
    fn a_wide_image_is_downscaled_to_the_texture_target() {
        let dir = dir();
        let path = dir.path().join("wide.png");
        RgbaImage::new(4000, 10).save(&path).unwrap();
        let decoded = load(&path).unwrap();
        assert_eq!(decoded.size, [TARGET_SIDE, 10]);
        assert_eq!(decoded.original_size, [4000, 10]);
    }

    #[test]
    fn an_oversized_png_header_is_refused_before_any_pixel_buffer() {
        // Valid chunks, a header claiming 20000 × 20000 and no pixel data: the
        // dimension limit must answer, not the decoder.
        let dir = dir();
        let path = dir.path().join("huge.png");
        std::fs::write(&path, png_header(20_000, 20_000)).unwrap();
        // The image library's own dimension limit (`Image size exceeds limit`)
        // refuses this header first, and our side check would say the same.
        let error = load(&path).unwrap_err();
        assert!(error.contains("limit"), "{error}");
        // Just inside the side limit but over the pixel limit.
        let path = dir.path().join("wide.png");
        std::fs::write(&path, png_header(8_000, 8_000)).unwrap();
        let error = load(&path).unwrap_err();
        assert!(error.contains("pixel limit"), "{error}");
    }

    #[test]
    fn a_fifo_is_refused_without_blocking_the_worker() {
        use std::os::unix::ffi::OsStrExt;
        let dir = dir();
        let fifo = dir.path().join("pipe.png");
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        // No writer exists: a blocking open would hang this test.
        let error = load(&fifo).unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
    }

    #[test]
    fn refused_inputs_are_named() {
        let dir = dir();
        let corrupt = dir.path().join("corrupt.png");
        std::fs::write(&corrupt, b"not an image at all").unwrap();
        assert!(
            load(&corrupt)
                .unwrap_err()
                .contains("PNG, JPEG, WebP, GIF or AVIF")
        );
        assert!(load(&dir.path().join("missing.png")).is_err());
        let big = dir.path().join("big.png");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert!(load(&big).unwrap_err().contains("limit"));
        assert!(load(dir.path()).is_err(), "a directory is not an image");
    }

    #[test]
    fn dimensions_are_limited_before_allocation() {
        assert!(check_dimensions(0, 10).is_err());
        assert!(check_dimensions(MAX_SIDE + 1, 1).is_err());
        assert!(
            check_dimensions(8000, 8000).is_err(),
            "64 Mpx is over the pixel limit"
        );
        assert!(check_dimensions(8192, 4096).is_ok());
        assert!(check_dimensions(MAX_SIDE, 1).is_ok());
    }

    #[test]
    fn deck_admission_checks_format_and_dimensions_before_retaining() {
        let dir = dir();
        let deck = dir.path().join("deck.json");
        let png = dir.path().join("large.png");
        std::fs::write(&png, png_header(MAX_SIDE + 1, 1)).unwrap();
        assert!(load_deck(&png, &deck).is_err());
        let webp = dir.path().join("not-png.png");
        image::RgbaImage::new(2, 2)
            .save_with_format(&webp, ImageFormat::WebP)
            .unwrap();
        assert!(
            load_deck(&webp, &deck)
                .unwrap_err()
                .contains("PNG, JPEG or AVIF")
        );
        let jpeg = dir.path().join("shot.jpg");
        image::RgbImage::new(2, 3).save(&jpeg).unwrap();
        assert_eq!(
            load_deck(Path::new("shot.jpg"), &deck).unwrap().size,
            [2, 3]
        );
    }

    #[test]
    fn folder_discovery_is_sorted_non_recursive_and_skips_symlinks() {
        let dir = dir();
        for name in ["b.JPG", "a.png", "ignored.txt"] {
            std::fs::write(dir.path().join(name), b"fixture").unwrap();
        }
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(nested.join("c.png"), b"fixture").unwrap();
        std::os::unix::fs::symlink(dir.path().join("a.png"), dir.path().join("link.png")).unwrap();
        use std::os::unix::ffi::OsStringExt;
        let invalid = std::ffi::OsString::from_vec(b"\xff.png".to_vec());
        std::fs::write(dir.path().join(invalid), b"fixture").unwrap();
        assert_eq!(
            list_folder(dir.path()).unwrap(),
            vec![dir.path().join("a.png"), dir.path().join("b.JPG")]
        );
    }

    #[test]
    fn empty_missing_and_excessive_folders_are_refused() {
        let dir = dir();
        assert!(list_folder(dir.path()).is_err());
        assert!(list_folder(&dir.path().join("missing")).is_err());
        for i in 0..=MAX_FILES {
            std::fs::write(dir.path().join(format!("{i}.txt")), b"").unwrap();
        }
        assert!(
            list_folder(dir.path())
                .unwrap_err()
                .contains("directory entries")
        );
    }
}
