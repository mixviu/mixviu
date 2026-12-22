// Adapted from craft-libs crates/image-codecs/src/codecs/avif_decode.rs @1076f1a27c8b07c367d4f53dac715e18b1a8203a
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

use std::{
    collections::HashSet,
    panic::{AssertUnwindSafe, catch_unwind},
};

#[cfg(not(panic = "unwind"))]
compile_error!("AVIF decoding requires panic = \"unwind\" for decoder panic containment");

// Adapted from craft-libs crates/image-codecs/src/format.rs @1076f1a27c8b07c367d4f53dac715e18b1a8203a
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

pub fn avif_brand(bytes: &[u8]) -> bool {
    let Some(header) = bytes.first_chunk::<12>().filter(|h| &h[4..8] == b"ftyp") else {
        return false;
    };
    let size = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
    bytes[8..size.clamp(12, bytes.len())]
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .any(|(i, brand)| i != 1 && matches!(brand, b"avif" | b"avis"))
}

pub const MAX_PIXELS: u64 = 7680 * 4320;
pub const MAX_SIDE: u32 = 7680;
pub const MAX_BYTES: usize = 256 * 1024 * 1024;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type ColourCheck<'a> = &'a dyn Fn(Cicp) -> Result<()>;

/// ISO/IEC 23091-2 colour description of the reconstructed picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cicp {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}

impl Cicp {
    pub fn is_hdr(self) -> bool {
        matches!(self.transfer, 16 | 18)
    }

    /// Linearise HDR RGB samples relative to the 203 cd/m² reference white.
    pub fn linear_rgb(self, rgb: [f32; 3]) -> [f32; 3] {
        const WHITE: f32 = 203.0;
        if self.transfer == 16 {
            return rgb.map(|v| pq_eotf(v.clamp(0.0, 1.0)) * (10_000.0 / WHITE));
        }
        let scene = rgb.map(|v| hlg_inverse_oetf(v.clamp(0.0, 1.0)));
        let [r, g, b] = luma_weights(self.primaries);
        let gain = (r * scene[0] + g * scene[1] + b * scene[2])
            .max(0.0)
            .powf(0.2);
        scene.map(|v| v * gain * (1000.0 / WHITE))
    }
}

// Transfer functions adapted from craft-libs crates/color/src/lib.rs
// at 1076f1a27c8b07c367d4f53dac715e18b1a8203a (MIT OR Apache-2.0).
fn pq_eotf(e: f32) -> f32 {
    let (m1, m2) = (0.159_301_76_f32, 78.84375_f32);
    let (c1, c2, c3) = (0.835_937_5_f32, 18.851_563_f32, 18.6875_f32);
    let p = e.max(0.0).powf(1.0 / m2);
    ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1)
}

fn hlg_inverse_oetf(e: f32) -> f32 {
    let (a, b, c) = (0.178_832_77_f32, 0.284_668_92_f32, 0.559_910_7_f32);
    if e <= 0.5 {
        e * e / 3.0
    } else {
        (((e - c) / a).exp() + b) / 12.0
    }
}

pub fn luma_weights(primaries: u16) -> [f32; 3] {
    match primaries {
        1 | 2 => [0.2126, 0.7152, 0.0722],
        12 => [0.2290, 0.6917, 0.0793],
        _ => [0.2627, 0.6780, 0.0593],
    }
}

/// A primary AVIF image in RGB or RGBA order, with samples normalised
/// to 0..=65535 and the container transforms already applied.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub channels: usize,
    pub samples: Vec<u16>,
    pub depth: u8,
    pub cicp: Cicp,
    pub icc: Option<Vec<u8>>,
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<String>,
}

fn check_buffer(width: u32, height: u32, channels: usize) -> Result<()> {
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err("image dimensions exceed the 7680-side or 33-megapixel limit".into());
    }
    if width as usize * height as usize * channels * size_of::<u16>() > MAX_BYTES {
        return Err("image exceeds the 256 MiB allocation limit".into());
    }
    Ok(())
}

/// Deepest box nesting followed (meta → iprp → ipco → property is 4).
const MAX_DEPTH: u32 = 8;
/// Most boxes, items, properties, associations or extents accepted: far above real files.
const MAX_ITEMS: usize = 1 << 16;
const MAX_GRID_TILES: usize = 4096;
const GRID_PIXEL_FACTOR: u64 = 4;
/// The `auxC` types of an alpha plane (AVIF and the older HEVC-in-HEIF spelling).
const ALPHA_URNS: [&[u8]; 2] = [
    b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha",
    b"urn:mpeg:hevc:2015:auxid:1",
];

fn bad(message: impl std::fmt::Display) -> Box<dyn std::error::Error> {
    format!("malformed AVIF: {message}").into()
}

fn unsupported(message: impl std::fmt::Display) -> Box<dyn std::error::Error> {
    format!("unsupported AVIF: {message}").into()
}

/// A big-endian reader over a byte slice that never panics.
struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Rd { b, p: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.p.checked_add(n).ok_or_else(|| bad("box overflows"))?;
        let s = self
            .b
            .get(self.p..end)
            .ok_or_else(|| bad("box truncated"))?;
        self.p = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?.first().copied().unwrap_or(0))
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(self.uint(2)? as u16)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(self.uint(4)? as u32)
    }
    /// An unsigned big-endian number of `n` (0 to 8) bytes.
    fn uint(&mut self, n: usize) -> Result<u64> {
        if n > 8 {
            return Err(bad("field too wide"));
        }
        Ok(self
            .take(n)?
            .iter()
            .fold(0u64, |a, &x| (a << 8) | u64::from(x)))
    }
    /// A full box's version, its flags skipped.
    fn version(&mut self) -> Result<u8> {
        let v = self.u8()?;
        self.take(3)?;
        Ok(v)
    }
    /// An item ID: 16 bits in version 0 boxes, 32 bits otherwise.
    fn id(&mut self, wide: bool) -> Result<u32> {
        if wide {
            self.u32()
        } else {
            self.u16().map(u32::from)
        }
    }
    fn cstr(&mut self) -> Result<&'a [u8]> {
        let rest = self.rest();
        let n = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
        let s = self.take(n)?;
        if self.p < self.b.len() {
            self.p += 1;
        }
        Ok(s)
    }
    fn rest(&self) -> &'a [u8] {
        self.b.get(self.p..).unwrap_or(&[])
    }
}

/// The child boxes of `b`: (type, payload).
fn boxes(b: &[u8]) -> Result<Vec<([u8; 4], &[u8])>> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p < b.len() {
        let mut r = Rd::new(b.get(p..).unwrap_or(&[]));
        if r.b.len() < 8 {
            break; // trailing padding
        }
        let size32 = r.u32()?;
        let t = r.take(4)?;
        let ty = [t[0], t[1], t[2], t[3]];
        let (hdr, size) = match size32 {
            0 => (8usize, r.b.len() as u64),
            1 => (16, r.uint(8)?),
            s => (8, u64::from(s)),
        };
        let size = usize::try_from(size).map_err(|_| bad("box too large"))?;
        if size < hdr || size > r.b.len() {
            return Err(bad(format!(
                "box {} has a bad size",
                String::from_utf8_lossy(&ty)
            )));
        }
        out.push((ty, r.b.get(hdr..size).unwrap_or(&[])));
        if out.len() > MAX_ITEMS {
            return Err(bad("too many boxes"));
        }
        p = p.checked_add(size).ok_or_else(|| bad("box overflows"))?;
    }
    Ok(out)
}

#[derive(Clone, Debug, Default)]
struct Extent {
    offset: u64,
    length: u64,
}

#[derive(Clone, Debug, Default)]
struct Loc {
    method: u8,
    base: u64,
    extents: Vec<Extent>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Transform {
    /// Clean aperture: width, height, horizontal and vertical offset of the centre.
    Clap { w: f64, h: f64, dx: f64, dy: f64 },
    /// Anticlockwise rotation by `n` × 90°.
    Rot(u8),
    /// Mirror, as HEIF amendment 2, libheif and libavif read it: 0 = top and bottom exchanged,
    /// 1 = left and right exchanged.
    Mir(u8),
}

#[derive(Clone, Debug)]
enum Prop {
    Av1c(Vec<u8>),
    Nclx(Cicp),
    Icc(Vec<u8>),
    Ispe(u32, u32),
    AuxC(Vec<u8>),
    T(Transform),
    Other,
}

struct Item {
    id: u32,
    kind: [u8; 4],
    /// `mime` items: the content type.
    content_type: Option<Vec<u8>>,
}

#[derive(Default)]
struct Container<'a> {
    file: &'a [u8],
    primary: u32,
    items: Vec<Item>,
    locs: Vec<(u32, Loc)>,
    idat: &'a [u8],
    props: Vec<Prop>,
    /// item → 1-based property indices, in order.
    assoc: Vec<(u32, Vec<usize>)>,
    /// (type, from, to…)
    refs: Vec<([u8; 4], u32, Vec<u32>)>,
    /// `iloc` extents read so far, across all items (capped at [`MAX_ITEMS`]).
    extents: usize,
}

fn parse(file: &[u8]) -> Result<Container<'_>> {
    let top = boxes(file)?;
    let meta = top
        .iter()
        .find(|(t, _)| t == b"meta")
        .map(|(_, b)| *b)
        .ok_or_else(|| {
            if top.iter().any(|(t, _)| t == b"moov") {
                unsupported("AVIF image sequences (animated AVIF) aren't read")
            } else {
                bad("no meta box")
            }
        })?;
    let mut c = Container {
        file,
        ..Default::default()
    };
    let meta = meta.get(4..).ok_or_else(|| bad("meta box truncated"))?;
    for (t, b) in boxes(meta)? {
        let mut r = Rd::new(b);
        match &t {
            b"pitm" => {
                let v = r.version()?;
                c.primary = r.id(v != 0)?;
            }
            b"iloc" => parse_iloc(&mut r, &mut c)?,
            b"iinf" => parse_iinf(&mut r, &mut c)?,
            b"iref" => parse_iref(&mut r, &mut c)?,
            b"idat" => c.idat = b,
            b"iprp" => parse_iprp(b, &mut c, 0)?,
            _ => {}
        }
    }
    if c.primary == 0 {
        return Err(bad("no primary item"));
    }
    Ok(c)
}

fn parse_iinf(r: &mut Rd, c: &mut Container) -> Result<()> {
    let v = r.version()?;
    let _count = r.id(v != 0)?;
    for (t, b) in boxes(r.rest())? {
        if &t != b"infe" {
            continue;
        }
        let mut r = Rd::new(b);
        let v = r.version()?;
        if v < 2 {
            continue;
        }
        let id = r.id(v != 2)?;
        r.u16()?; // protection index
        let kind = r.take(4)?;
        let kind = [kind[0], kind[1], kind[2], kind[3]];
        let _name = r.cstr()?;
        let content_type = (&kind == b"mime")
            .then(|| r.cstr().ok().map(<[u8]>::to_vec))
            .flatten();
        c.items.push(Item {
            id,
            kind,
            content_type,
        });
        if c.items.len() > MAX_ITEMS {
            return Err(bad("too many items"));
        }
    }
    Ok(())
}

fn parse_iref(r: &mut Rd, c: &mut Container) -> Result<()> {
    let v = r.version()?;
    for (t, b) in boxes(r.rest())? {
        let mut r = Rd::new(b);
        let from = r.id(v != 0)?;
        let n = r.u16()?;
        let mut to = Vec::with_capacity(usize::from(n).min(r.rest().len() / 2 + 1));
        for _ in 0..n {
            to.push(r.id(v != 0)?);
        }
        c.refs.push((t, from, to));
        if c.refs.len() > MAX_ITEMS {
            return Err(bad("too many item references"));
        }
    }
    Ok(())
}

fn parse_iloc(r: &mut Rd, c: &mut Container) -> Result<()> {
    let v = r.version()?;
    if v > 2 {
        return Err(unsupported("iloc version"));
    }
    let a = r.u8()?;
    let b = r.u8()?;
    let (off_size, len_size, base_size) = (
        usize::from(a >> 4),
        usize::from(a & 15),
        usize::from(b >> 4),
    );
    let index_size = if v >= 1 { usize::from(b & 15) } else { 0 };
    let count = if v < 2 { u32::from(r.u16()?) } else { r.u32()? };
    for _ in 0..count {
        let id = r.id(v >= 2)?;
        let method = if v >= 1 { (r.u16()? & 15) as u8 } else { 0 };
        r.u16()?; // data reference index
        let base = r.uint(base_size)?;
        let n = r.u16()?;
        let mut extents = Vec::with_capacity(usize::from(n).min(64));
        for _ in 0..n {
            r.uint(index_size)?;
            let offset = r.uint(off_size)?;
            let length = r.uint(len_size)?;
            extents.push(Extent { offset, length });
            // Zero-width offset and length fields read no bytes, so the file size alone doesn't
            // bound this.
            c.extents += 1;
            if c.extents > MAX_ITEMS {
                return Err(bad("too many item extents"));
            }
        }
        c.locs.push((
            id,
            Loc {
                method,
                base,
                extents,
            },
        ));
        if c.locs.len() > MAX_ITEMS {
            return Err(bad("too many items"));
        }
    }
    Ok(())
}

fn parse_iprp(b: &[u8], c: &mut Container, depth: u32) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(bad("boxes nested too deep"));
    }
    for (t, b) in boxes(b)? {
        match &t {
            b"ipco" => {
                for (t, b) in boxes(b)? {
                    c.props.push(parse_prop(&t, b)?);
                    if c.props.len() > MAX_ITEMS {
                        return Err(bad("too many properties"));
                    }
                }
            }
            b"ipma" => parse_ipma(b, c)?,
            _ => {}
        }
    }
    Ok(())
}

fn parse_ipma(b: &[u8], c: &mut Container) -> Result<()> {
    let mut r = Rd::new(b);
    let v = r.u8()?;
    let flags = r.take(3)?;
    let wide = flags.get(2).is_some_and(|f| f & 1 != 0);
    let n = r.u32()?;
    for _ in 0..n {
        let id = r.id(v != 0)?;
        let k = r.u8()?;
        let mut list = Vec::with_capacity(usize::from(k));
        for _ in 0..k {
            let idx = if wide {
                usize::from(r.u16()? & 0x7fff)
            } else {
                usize::from(r.u8()? & 0x7f)
            };
            list.push(idx);
        }
        c.assoc.push((id, list));
        if c.assoc.len() > MAX_ITEMS {
            return Err(bad("too many property associations"));
        }
    }
    Ok(())
}

fn parse_prop(t: &[u8; 4], b: &[u8]) -> Result<Prop> {
    let mut r = Rd::new(b);
    Ok(match t {
        b"av1C" => Prop::Av1c(b.get(4..).unwrap_or(&[]).to_vec()),
        b"colr" => match r.take(4)? {
            b"nclx" => Prop::Nclx(Cicp {
                primaries: r.u16()?,
                transfer: r.u16()?,
                matrix: r.u16()?,
                full_range: r.u8()? & 0x80 != 0,
            }),
            b"prof" | b"rICC" => Prop::Icc(r.rest().to_vec()),
            _ => Prop::Other,
        },
        b"ispe" => {
            r.version()?;
            Prop::Ispe(r.u32()?, r.u32()?)
        }
        b"auxC" => {
            r.version()?;
            Prop::AuxC(r.cstr()?.to_vec())
        }
        b"irot" => Prop::T(Transform::Rot(r.u8()? & 3)),
        b"imir" => Prop::T(Transform::Mir(r.u8()? & 1)),
        b"clap" => {
            // Width and height are unsigned fractions; the centre offsets have signed numerators
            // (and unsigned denominators), as libavif and libheif read them.
            let mut q = |signed: bool| -> Result<f64> {
                let raw = r.u32()?;
                let n = if signed {
                    f64::from(raw as i32)
                } else {
                    f64::from(raw)
                };
                let d = r.u32()?;
                if d == 0 {
                    return Err(bad("clap with a zero denominator"));
                }
                Ok(n / f64::from(d))
            };
            let (w, h, dx, dy) = (q(false)?, q(false)?, q(true)?, q(true)?);
            Prop::T(Transform::Clap { w, h, dx, dy })
        }
        _ => Prop::Other,
    })
}

impl Container<'_> {
    fn item_type(&self, id: u32) -> Option<[u8; 4]> {
        self.items.iter().find(|t| t.id == id).map(|t| t.kind)
    }
    fn props_of(&self, id: u32) -> impl Iterator<Item = &Prop> {
        self.assoc
            .iter()
            .filter(move |a| a.0 == id)
            .flat_map(|a| a.1.iter())
            .filter_map(|&i| i.checked_sub(1).and_then(|i| self.props.get(i)))
    }
    fn data(&self, id: u32) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.visit_data(id, |chunk| out.extend_from_slice(chunk))?;
        Ok(out)
    }
    /// Visit the validated extents and return their concatenated length.
    fn visit_data(&self, id: u32, mut visit: impl FnMut(&[u8])) -> Result<u64> {
        let loc = self
            .locs
            .iter()
            .find(|l| l.0 == id)
            .map(|l| &l.1)
            .ok_or_else(|| bad(format!("item {id} has no location")))?;
        let src = match loc.method {
            0 => self.file,
            1 => self.idat,
            _ => return Err(unsupported("item data by reference to another item")),
        };
        let mut bytes = 0u64;
        for e in &loc.extents {
            let start = loc
                .base
                .checked_add(e.offset)
                .ok_or_else(|| bad("item offset overflows"))?;
            let start = usize::try_from(start).map_err(|_| bad("item offset out of range"))?;
            let end = if e.length == 0 {
                src.len()
            } else {
                usize::try_from(e.length)
                    .ok()
                    .and_then(|l| start.checked_add(l))
                    .ok_or_else(|| bad("item length overflows"))?
            };
            let chunk = src
                .get(start..end)
                .ok_or_else(|| bad("item data runs past the end of the file"))?;
            // Every byte comes from the file, so a real item is never larger than it; repeated or
            // overlapping extents that add up to more are refused before they allocate.
            bytes = bytes
                .checked_add(chunk.len() as u64)
                .filter(|&bytes| bytes <= self.file.len() as u64)
                .ok_or_else(|| bad("item data is larger than the file"))?;
            visit(chunk);
        }
        Ok(bytes)
    }
    fn refs_from(&self, kind: [u8; 4], from: u32) -> impl Iterator<Item = u32> {
        self.refs
            .iter()
            .filter(move |r| r.0 == kind && r.1 == from)
            .flat_map(|r| r.2.iter().copied())
    }
    /// Items with a `kind` reference to `to`.
    fn refs_to(&self, kind: &[u8; 4], to: u32) -> impl Iterator<Item = u32> {
        self.refs
            .iter()
            .filter(move |r| &r.0 == kind && r.2.contains(&to))
            .map(|r| r.1)
    }
    fn ispe(&self, id: u32) -> Option<(u32, u32)> {
        self.props_of(id).find_map(|p| {
            if let Prop::Ispe(w, h) = p {
                Some((*w, *h))
            } else {
                None
            }
        })
    }
    fn av1_config(&self, id: u32) -> &[u8] {
        self.props_of(id)
            .find_map(|p| match p {
                Prop::Av1c(config) => Some(config.as_slice()),
                _ => None,
            })
            .unwrap_or_default()
    }
    /// The item's transformative properties in association order. HEIF allows each of `clap`,
    /// `irot` and `imir` at most once per item; a file that associates one more often (repeated
    /// `ipma` entries could otherwise ask for a quarter of a million full-image rotations) is
    /// refused before any pixels are touched.
    fn transforms(&self, id: u32) -> Result<Vec<Transform>> {
        // Three is the most a valid item has, so a fourth is already a repeat.
        let ts: Vec<Transform> = self
            .props_of(id)
            .filter_map(|p| if let Prop::T(t) = p { Some(*t) } else { None })
            .take(4)
            .collect();
        for (i, t) in ts.iter().enumerate() {
            if ts[..i]
                .iter()
                .any(|u| std::mem::discriminant(u) == std::mem::discriminant(t))
            {
                return Err(bad(
                    "an image item has a transformative property (clap, irot or imir) more than once",
                ));
            }
        }
        Ok(ts)
    }
    fn nclx(&self, id: u32) -> Option<Cicp> {
        self.props_of(id).find_map(|p| {
            if let Prop::Nclx(n) = p {
                Some(*n)
            } else {
                None
            }
        })
    }
    fn icc(&self, id: u32) -> Option<Vec<u8>> {
        self.props_of(id).find_map(|p| {
            if let Prop::Icc(b) = p {
                Some(b.clone())
            } else {
                None
            }
        })
    }
    /// The primary item's alpha plane: an auxiliary image (`auxl`) whose `auxC` says alpha.
    fn alpha_item(&self) -> Option<u32> {
        self.refs_to(b"auxl", self.primary).find(|&id| {
            matches!(self.item_type(id), Some(t) if &t == b"av01" || &t == b"grid")
                && self
                    .props_of(id)
                    .any(|p| matches!(p, Prop::AuxC(urn) if ALPHA_URNS.contains(&urn.as_slice())))
        })
    }
    /// The primary item's colour is premultiplied by its alpha (`prem` from colour to alpha).
    fn premultiplied(&self, alpha: u32) -> bool {
        self.refs_from(*b"prem", self.primary).any(|id| id == alpha)
    }
    /// The first item of a metadata kind that describes (`cdsc`) the primary item.
    fn metadata_item(&self, is: impl Fn(&Item) -> bool) -> Option<u32> {
        let described: Vec<u32> = self.refs_to(b"cdsc", self.primary).collect();
        self.items
            .iter()
            .filter(|i| is(i))
            .map(|i| i.id)
            .find(|id| described.contains(id))
    }
}

/// The size of an image item (`av01` or `grid`) before its transforms.
fn item_size(c: &Container, id: u32) -> Result<(u32, u32)> {
    let kind = c
        .item_type(id)
        .ok_or_else(|| bad("an image item is not described"))?;
    let (w, h) = match (c.ispe(id), &kind) {
        (_, b"grid") => grid_header(&c.data(id)?)?.2,
        (Some(s), b"av01") => s,
        (None, b"av01") => return Err(bad("an AV1 image item has no size (ispe)")),
        _ => return Err(unsupported("the image item is not an AV1 image or a grid")),
    };
    if w == 0 || h == 0 {
        return Err(bad("zero dimension"));
    }
    Ok((w, h))
}

/// (rows, columns, output size) of a `grid` item.
fn grid_header(d: &[u8]) -> Result<(u32, u32, (u32, u32))> {
    let mut r = Rd::new(d);
    r.u8()?; // version
    let flags = r.u8()?;
    let rows = u32::from(r.u8()?) + 1;
    let cols = u32::from(r.u8()?) + 1;
    let n = if flags & 1 != 0 { 4 } else { 2 };
    let w = r.uint(n)? as u32;
    let h = r.uint(n)? as u32;
    Ok((rows, cols, (w, h)))
}

/// One decoded AV1 picture.
struct Pic {
    w: usize,
    h: usize,
    bits: u8,
    ssx: usize,
    ssy: usize,
    mono: bool,
    planes: [Vec<u16>; 3],
    cicp: Cicp,
}

#[cfg(test)]
thread_local! {
    static AV1_DECODE_CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Decodes the image item, keeping subsampled planes until colour reconstruction.
fn decode_av1(c: &Container, id: u32, max_pixels: u32) -> Result<Pic> {
    if c.item_type(id) != Some(*b"av01") {
        return Err(unsupported("an image tile is not an AV1 image"));
    }
    if let Some((w, h)) = c.ispe(id) {
        check_buffer(w, h, 3)?;
    }
    let data = c.data(id)?;
    let config = c.av1_config(id);
    #[cfg(test)]
    AV1_DECODE_CALLS.with(|calls| calls.set(calls.get() + 1));
    // Containment relies on panic = "unwind" in viu's release and release-fast profiles.
    let p = catch_unwind(AssertUnwindSafe(|| {
        crate::decode_still(config, &data, MAX_SIDE, max_pixels)
    }))
    .map_err(|_| bad("the AV1 decoder failed on this file"))??;
    check_buffer(p.width, p.height, 3)?;
    Ok(Pic {
        w: p.width as usize,
        h: p.height as usize,
        bits: p.depth,
        ssx: p.subsampling.0,
        ssy: p.subsampling.1,
        mono: p.monochrome,
        planes: p.planes,
        cicp: Cicp {
            primaries: p.primaries,
            transfer: p.transfer,
            matrix: p.matrix,
            full_range: p.full_range,
        },
    })
}

fn check_item_colour(c: &Container, id: u32, check: ColourCheck<'_>) -> Result<()> {
    if let Some(cicp) = c.nclx(id) {
        return check(cicp);
    }
    let data = c.data(id)?;
    catch_unwind(AssertUnwindSafe(|| -> Result<()> {
        for bytes in [c.av1_config(id), &data] {
            crate::decoder::visit_sequence_headers(bytes, |seq| {
                check(Cicp {
                    primaries: seq.pri as u16,
                    transfer: seq.trc as u16,
                    matrix: seq.mtrx as u16,
                    full_range: seq.color_range != 0,
                })
                .map_err(|e| crate::Error(e.to_string()))
            })?;
        }
        Ok(())
    }))
    .map_err(|_| bad("the AV1 decoder failed on this file"))?
}

/// Kr, Kb of an H.273 matrix code point; `None` = identity (GBR).
fn coefficients(matrix: u16, primaries: u16) -> Result<Option<(f32, f32)>> {
    Ok(match matrix {
        0 => None,
        1 => Some((0.2126, 0.0722)),
        4 => Some((0.30, 0.11)),
        7 => Some((0.212, 0.087)),
        // 9 is BT.2020 non-constant luminance; 10 (constant luminance) needs other equations and
        // is refused below.
        9 => Some((0.2627, 0.0593)),
        // Chromaticity-derived non-constant luminance; unspecified primaries are read as BT.709,
        // as `cicp::linearize` reads them for the HLG gain.
        12 => {
            let [kr, _, kb] = luma_weights(primaries);
            Some((kr, kb))
        }
        // 2 (unspecified: AVIF readers assume BT.601), 5, 6 (BT.601) and reserved values.
        2 | 5 | 6 | 3 | 15.. => Some((0.299, 0.114)),
        _ => {
            return Err(unsupported(format!(
                "matrix coefficients {matrix} (YCgCo, constant luminance or ICtCp)"
            )));
        }
    })
}

/// A chroma sample at luma position (x, y), bilinear between chroma sites centred on their
/// luma pairs.
#[inline]
fn chroma_at(
    plane: &[u16],
    cw: usize,
    ch: usize,
    ssx: usize,
    ssy: usize,
    x: usize,
    y: usize,
) -> f32 {
    let pos = |v: usize, ss: usize, n: usize| -> (usize, usize, f32) {
        if ss == 0 {
            return (v.min(n - 1), v.min(n - 1), 0.0);
        }
        let f = ((v as f32 + 0.5) / 2.0 - 0.5).max(0.0);
        let i = f as usize;
        (i.min(n - 1), (i + 1).min(n - 1), f - i as f32)
    };
    let (x0, x1, fx) = pos(x, ssx, cw);
    let (y0, y1, fy) = pos(y, ssy, ch);
    let s = |xx: usize, yy: usize| f32::from(plane.get(yy * cw + xx).copied().unwrap_or(0));
    let top = s(x0, y0) * (1.0 - fx) + s(x1, y0) * fx;
    let bot = s(x0, y1) * (1.0 - fx) + s(x1, y1) * fx;
    top * (1.0 - fy) + bot * fy
}

/// The sample scaling of a picture: luma offset and range, chroma range and midpoint.
struct Levels {
    yoff: f32,
    yrange: f32,
    crange: f32,
    mid: f32,
}

impl Levels {
    fn new(bits: u8, full_range: bool) -> Self {
        let max = ((1u32 << bits) - 1) as f32;
        let scale = f32::from(1u16 << (bits - 8).min(8));
        let (yoff, yrange, crange) = if full_range {
            (0.0, max, max)
        } else {
            (16.0 * scale, 219.0 * scale, 224.0 * scale)
        };
        Levels {
            yoff,
            yrange,
            crange,
            mid: f32::from(1u16 << (bits - 1).min(15)),
        }
    }
}

fn to_u16(v: f32) -> u16 {
    (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16
}

/// Where a decoded picture goes: an interleaved 16-bit canvas of `ch` channels.
struct Canvas {
    w: usize,
    h: usize,
    ch: usize,
    data: Vec<u16>,
}

impl Canvas {
    fn new(w: u32, h: u32, ch: usize) -> Result<Self> {
        check_buffer(w, h, ch)?;
        let (w, h) = (w as usize, h as usize);
        let len = w
            .checked_mul(h)
            .and_then(|n| n.checked_mul(ch))
            .ok_or_else(|| bad("image too large"))?;
        Ok(Canvas {
            w,
            h,
            ch,
            data: vec![0; len],
        })
    }

    /// The picture's YCbCr as non-linear R'G'B' into channels 0..3, its top-left at (x0, y0).
    fn put_colour(&mut self, p: &Pic, cicp: Cicp, x0: usize, y0: usize) -> Result<()> {
        let lv = Levels::new(p.bits, cicp.full_range);
        let k = coefficients(cicp.matrix, cicp.primaries)?;
        let (cw, chh) = ((p.w + p.ssx) >> p.ssx, (p.h + p.ssy) >> p.ssy);
        for y in 0..p.h.min(self.h.saturating_sub(y0)) {
            for x in 0..p.w.min(self.w.saturating_sub(x0)) {
                let luma = (f32::from(p.planes[0][y * p.w + x]) - lv.yoff) / lv.yrange;
                let (cb, cr) = if p.mono {
                    (lv.mid, lv.mid)
                } else {
                    (
                        chroma_at(&p.planes[1], cw, chh, p.ssx, p.ssy, x, y),
                        chroma_at(&p.planes[2], cw, chh, p.ssx, p.ssy, x, y),
                    )
                };
                let rgb = match k {
                    // Identity (GBR): Y = G, Cb = B, Cr = R, all three at the luma levels.
                    None => [(cr - lv.yoff) / lv.yrange, luma, (cb - lv.yoff) / lv.yrange],
                    Some((kr, kb)) => {
                        let (cb, cr) = ((cb - lv.mid) / lv.crange, (cr - lv.mid) / lv.crange);
                        let r = luma + 2.0 * (1.0 - kr) * cr;
                        let b = luma + 2.0 * (1.0 - kb) * cb;
                        [r, (luma - kr * r - kb * b) / (1.0 - kr - kb), b]
                    }
                };
                let o = ((y0 + y) * self.w + x0 + x) * self.ch;
                for (d, v) in self.data[o..o + 3].iter_mut().zip(rgb) {
                    *d = to_u16(v);
                }
            }
        }
        Ok(())
    }

    /// The picture's luma as alpha into channel 3, its top-left at (x0, y0).
    fn put_alpha(&mut self, p: &Pic, x0: usize, y0: usize) {
        let lv = Levels::new(p.bits, p.cicp.full_range);
        for y in 0..p.h.min(self.h.saturating_sub(y0)) {
            for x in 0..p.w.min(self.w.saturating_sub(x0)) {
                let a = (f32::from(p.planes[0][y * p.w + x]) - lv.yoff) / lv.yrange;
                self.data[((y0 + y) * self.w + x0 + x) * self.ch + 3] = to_u16(a);
            }
        }
    }
}

/// Decodes the image item `id` (one `av01` or a `grid` of them) into `canvas`, through `put`.
/// Returns the first picture's bit depth and colour description.
fn render(
    c: &Container,
    id: u32,
    canvas: &mut Canvas,
    put: &mut dyn FnMut(&mut Canvas, &Pic, usize, usize) -> Result<()>,
    colour_check: Option<ColourCheck<'_>>,
    max_pixels: u32,
) -> Result<(u8, Cicp)> {
    if c.item_type(id) != Some(*b"grid") {
        let mut p = decode_av1(c, id, max_pixels)?;
        p.cicp = c.nclx(id).unwrap_or(p.cicp);
        if (p.w, p.h) != (canvas.w, canvas.h) {
            return Err(bad("the AV1 picture's size differs from its item's"));
        }
        put(canvas, &p, 0, 0)?;
        return Ok((p.bits, p.cicp));
    }
    let (rows, cols, _) = grid_header(&c.data(id)?)?;
    // grid_header gives 1..=256 for each, but keep the bound local: compute
    // in u64 and refuse zero, so neither the cap nor `tiles[0]` below depends
    // on the header parser's ranges.
    let tile_count = u64::from(rows) * u64::from(cols);
    if tile_count == 0 {
        return Err(bad("grid has no tiles"));
    }
    if tile_count > MAX_GRID_TILES as u64 {
        return Err(bad(format!(
            "grid tile count exceeds the {MAX_GRID_TILES}-tile limit"
        )));
    }
    let tile_count = tile_count as usize;
    let tiles: Vec<_> = c.refs_from(*b"dimg", id).take(tile_count + 1).collect();
    if tiles.len() != tile_count {
        return Err(bad("grid tile count doesn't match its rows and columns"));
    }
    let mut seen = HashSet::with_capacity(tiles.len());
    for &tile in &tiles {
        if !seen.insert(tile) {
            return Err(bad(format!("grid dimg repeats tile item ID {tile}")));
        }
    }
    let (tile_w, tile_h) = item_size(c, tiles[0])?;
    check_buffer(tile_w, tile_h, 3)?;
    let (tw, th) = (tile_w as usize, tile_h as usize);
    let (rows, cols) = (rows as usize, cols as usize);
    if tw * cols < canvas.w || th * rows < canvas.h {
        return Err(bad("grid tiles don't cover the grid"));
    }
    if tw * (cols - 1) >= canvas.w || th * (rows - 1) >= canvas.h {
        return Err(bad(
            "grid tile overhang is allowed only in the last row and column",
        ));
    }
    let tile_pixels = u64::from(tile_w) * u64::from(tile_h);
    if tile_pixels > u64::from(max_pixels) {
        return Err(format!("image dimensions exceed the {max_pixels}-pixel limit").into());
    }
    if tile_pixels * tile_count as u64 > GRID_PIXEL_FACTOR * canvas.w as u64 * canvas.h as u64 {
        return Err(bad(
            "grid tiles exceed the decoded-pixel budget of four times the canvas area",
        ));
    }
    // Every tile must match the size used in the budget. Check the item sizes before
    // decoding and cap the decoder too, since the AV1 payload may disagree with ispe.
    let mut coded_bytes_left = c.file.len() as u64;
    for &tile in &tiles {
        if c.item_type(tile) != Some(*b"av01") {
            return Err(unsupported("an image tile is not an AV1 image"));
        }
        if c.ispe(tile) != Some((tile_w, tile_h)) {
            return Err(bad("grid tile item sizes (ispe) must match"));
        }
        // Charge every decode for its extent bytes and configuration OBUs, even when shared.
        coded_bytes_left = coded_bytes_left
            .checked_sub(c.visit_data(tile, |_| {})?)
            .and_then(|left| left.checked_sub(c.av1_config(tile).len() as u64))
            .ok_or_else(|| bad("grid tiles exceed the coded-byte budget of one file length"))?;
    }
    if let Some(check) = colour_check {
        for &tile in &tiles {
            check_item_colour(c, tile, check)?;
        }
    }
    let tile_pixels = u32::try_from(tile_pixels)?;
    let mut first = None;
    let grid_cicp = c.nclx(id);
    for (i, &t) in tiles.iter().enumerate() {
        let mut p = decode_av1(c, t, tile_pixels)?;
        if (p.w, p.h) != (tw, th) {
            return Err(bad(
                "grid tile AV1 picture size differs from its declared size (ispe)",
            ));
        }
        p.cicp = c.nclx(t).or(grid_cicp).unwrap_or(p.cicp);
        if grid_cicp.is_some_and(|colour| colour != p.cicp) {
            return Err(bad("grid tile colour description differs from the grid"));
        }
        let description = (p.bits, p.mono, p.cicp);
        if *first.get_or_insert(description) != description {
            return Err(bad(
                "grid tiles differ in bit depth, monochrome or colour description",
            ));
        }
        put(canvas, &p, (i % cols) * tw, (i / cols) * th)?;
    }
    first
        .map(|(bits, _, cicp)| (bits, cicp))
        .ok_or_else(|| bad("grid without tiles"))
}

/// Applies the container's transforms in order to an interleaved canvas.
fn apply_transforms(mut cv: Canvas, ts: &[Transform]) -> Canvas {
    for t in ts {
        cv = match *t {
            Transform::Clap { w, h, dx, dy } => clap(cv, w, h, dx, dy),
            Transform::Rot(n) => (0..n).fold(cv, |cv, _| rotate(cv)),
            Transform::Mir(axis) => mirror(cv, axis),
        };
    }
    cv
}

fn clap(cv: Canvas, cw: f64, chh: f64, dx: f64, dy: f64) -> Canvas {
    if !(cw >= 1.0
        && chh >= 1.0
        && cw.is_finite()
        && chh.is_finite()
        && dx.is_finite()
        && dy.is_finite())
    {
        return cv;
    }
    let (w, h, ch) = (cv.w, cv.h, cv.ch);
    let nw = (cw.round() as usize).clamp(1, w);
    let nh = (chh.round() as usize).clamp(1, h);
    // The centre of the aperture is the image centre plus the offset.
    let x0 = ((w as f64 - 1.0) / 2.0 + dx - (nw as f64 - 1.0) / 2.0)
        .round()
        .clamp(0.0, (w - nw) as f64) as usize;
    let y0 = ((h as f64 - 1.0) / 2.0 + dy - (nh as f64 - 1.0) / 2.0)
        .round()
        .clamp(0.0, (h - nh) as f64) as usize;
    let mut data = Vec::with_capacity(nw * nh * ch);
    for y in y0..y0 + nh {
        data.extend_from_slice(&cv.data[(y * w + x0) * ch..(y * w + x0 + nw) * ch]);
    }
    Canvas {
        w: nw,
        h: nh,
        ch,
        data,
    }
}

/// 90° anticlockwise: (x, y) → (y, w - 1 - x), the new size h × w.
fn rotate(cv: Canvas) -> Canvas {
    let (w, h, ch) = (cv.w, cv.h, cv.ch);
    let mut data = vec![0u16; cv.data.len()];
    for y in 0..h {
        for x in 0..w {
            let d = ((w - 1 - x) * h + y) * ch;
            let s = (y * w + x) * ch;
            data[d..d + ch].copy_from_slice(&cv.data[s..s + ch]);
        }
    }
    Canvas {
        w: h,
        h: w,
        ch,
        data,
    }
}

fn mirror(mut cv: Canvas, axis: u8) -> Canvas {
    let (w, h, ch) = (cv.w, cv.h, cv.ch);
    if axis == 0 {
        for y in 0..h / 2 {
            let (top, bottom) = cv.data.split_at_mut((h - 1 - y) * w * ch);
            top[y * w * ch..(y + 1) * w * ch].swap_with_slice(&mut bottom[..w * ch]);
        }
    } else {
        for row in cv.data.chunks_exact_mut(w * ch) {
            for x in 0..w / 2 {
                for c in 0..ch {
                    row.swap(x * ch + c, (w - 1 - x) * ch + c);
                }
            }
        }
    }
    cv
}

/// Straight colour from colour premultiplied by alpha.
fn unpremultiply(cv: &mut Canvas) {
    for px in cv.data.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        if a == 0 {
            continue;
        }
        for v in &mut px[..3] {
            *v = (u32::from(*v) * 65535 / a).min(65535) as u16;
        }
    }
}

/// The primary item's Exif (TIFF structure, its offset prefix dropped) and XMP.
fn read_metadata(c: &Container) -> (Option<Vec<u8>>, Option<String>) {
    let exif = c
        .metadata_item(|i| &i.kind == b"Exif")
        .and_then(|id| c.data(id).ok())
        .and_then(|d| {
            let offset = usize::try_from(u32::from_be_bytes(d.get(..4)?.try_into().ok()?)).ok()?;
            let tiff = d.get(4usize.checked_add(offset)?..)?;
            (tiff.starts_with(b"II*\0") || tiff.starts_with(b"MM\0*")).then(|| tiff.to_vec())
        });
    let xmp = c
        .metadata_item(|i| {
            &i.kind == b"mime" && i.content_type.as_deref() == Some(b"application/rdf+xml")
        })
        .and_then(|id| c.data(id).ok())
        .map(|d| {
            String::from_utf8_lossy(&d)
                .trim_end_matches('\0')
                .to_owned()
        });
    (exif, xmp)
}

/// Decodes the primary image, applying container transforms in association order.
pub fn decode(bytes: &[u8], max_pixels: u64) -> Result<Picture> {
    decode_impl(bytes, max_pixels, None)
}

/// Decode after checking the primary image's declared CICP and all colour grid
/// tiles. Each item's own nclx takes precedence over its AV1 sequence headers.
pub fn decode_with_colour_check(
    bytes: &[u8],
    max_pixels: u64,
    check: ColourCheck<'_>,
) -> Result<Picture> {
    decode_impl(bytes, max_pixels, Some(check))
}

fn decode_impl(
    bytes: &[u8],
    max_pixels: u64,
    colour_check: Option<ColourCheck<'_>>,
) -> Result<Picture> {
    let c = parse(bytes)?;
    let id = c.primary;
    let (w, h) = item_size(&c, id)?;
    let alpha = c.alpha_item();
    let transforms = c.transforms(id)?;
    // The alpha plane is composed in stored orientation and turned with the colour, which is right
    // when it has no transforms of its own (what encoders write) or the colour's. Others would put
    // transparency in the wrong place, so they are refused rather than ignored.
    if let Some(a) = alpha {
        if item_size(&c, a)? != (w, h) {
            return Err(bad("alpha item size differs from the primary image"));
        }
        let own = c.transforms(a)?;
        if !own.is_empty() && own != transforms {
            return Err(unsupported(
                "an alpha plane with transforms (clap, irot, imir) that differ from the image's",
            ));
        }
    }
    let channels = if alpha.is_some() { 4 } else { 3 };
    // The declared size, before any picture is decoded.
    if max_pixels < MAX_PIXELS && u64::from(w) * u64::from(h) > max_pixels {
        return Err(format!("image dimensions exceed the {max_pixels}-pixel limit").into());
    }
    let colour_check = match (colour_check, c.nclx(id)) {
        (Some(check), Some(cicp)) => {
            check(cicp)?;
            (c.item_type(id) == Some(*b"grid")).then_some(check)
        }
        (Some(check), None) if c.item_type(id) == Some(*b"av01") => {
            check_item_colour(&c, id, check)?;
            None
        }
        (check, _) => check,
    };
    let mut canvas = Canvas::new(w, h, channels)?;
    let pixel_limit = max_pixels.min(MAX_PIXELS) as u32;
    let (bits, cicp) = render(
        &c,
        id,
        &mut canvas,
        &mut |cv, p, x, y| cv.put_colour(p, p.cicp, x, y),
        colour_check,
        pixel_limit,
    )?;
    if let Some(a) = alpha {
        render(
            &c,
            a,
            &mut canvas,
            &mut |cv, p, x, y| {
                if !p.mono {
                    return Err(bad("alpha item is not monochrome"));
                }
                cv.put_alpha(p, x, y);
                Ok(())
            },
            None,
            pixel_limit,
        )?;
        if c.premultiplied(a) {
            unpremultiply(&mut canvas);
        }
    }
    canvas = apply_transforms(canvas, &transforms);
    let (w, h) = (canvas.w as u32, canvas.h as u32);
    let (exif, xmp) = read_metadata(&c);
    Ok(Picture {
        width: w,
        height: h,
        channels: canvas.ch,
        samples: canvas.data,
        depth: bits,
        cicp,
        icc: c.icc(id),
        exif,
        xmp,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_with_pq_header() -> Vec<u8> {
        let mut bytes = include_bytes!("../tests/fixtures/solid.avif").to_vec();
        // Change the sequence header's transfer from sRGB (13) to PQ (16).
        assert_eq!(&bytes[251..253], &[0x43, 0x41]);
        bytes[251..253].copy_from_slice(&[0x44, 0x01]);
        bytes
    }

    #[test]
    fn avif_refuses_sequence_header_colour_before_pixel_decode() {
        let bytes = solid_with_pq_header();
        assert_eq!(decode(&bytes, MAX_PIXELS).unwrap().cicp.transfer, 16);
        AV1_DECODE_CALLS.with(|calls| calls.set(0));
        let error = decode_with_colour_check(&bytes, MAX_PIXELS, &|cicp| {
            if cicp.is_hdr() {
                return Err("HDR refused".into());
            }
            Ok(())
        })
        .err()
        .unwrap();
        assert_eq!(error.to_string(), "HDR refused");
        assert_eq!(AV1_DECODE_CALLS.with(std::cell::Cell::get), 0);
    }

    fn grid_with_pq_tile(pq_nclx: bool) -> Vec<u8> {
        fn bmff_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let size = (8 + payload.len() as u32).to_be_bytes();
            [size.as_slice(), kind, payload].concat()
        }

        let solid = tile_payload();
        let pq = solid_with_pq_header();
        let pq_item = parse(&pq).unwrap();
        let pq_payload = pq_item.data(pq_item.primary).unwrap();
        let second_tile = if pq_nclx { &solid } else { &pq_payload };
        let grid_header = [0, 0, 0, 1, 0, 32, 0, 16];

        // Item IDs 1–3 are the grid, the sRGB tile and the PQ tile.
        let mut iinf = vec![0, 0, 0, 0, 0, 3];
        for (id, kind) in [(1, b"grid"), (2, b"av01"), (3, b"av01")] {
            let info = [&[2, 0, 0, 0, 0, id, 0, 0], kind.as_slice(), &[0]].concat();
            iinf.extend(bmff_box(b"infe", &info));
        }
        let mut idat = Vec::new();
        let mut iloc = vec![1, 0, 0, 0, 0x22, 0, 0, 3];
        for (id, data) in [
            (1, grid_header.as_slice()),
            (2, solid.as_slice()),
            (3, second_tile),
        ] {
            iloc.extend([0, id, 0, 1, 0, 0, 0, 1]);
            iloc.extend((idat.len() as u16).to_be_bytes());
            iloc.extend((data.len() as u16).to_be_bytes());
            idat.extend_from_slice(data);
        }

        let props = [
            bmff_box(b"ispe", &[0, 0, 0, 0, 0, 0, 0, 16, 0, 0, 0, 16]),
            bmff_box(b"colr", b"nclx\0\x01\0\x0d\0\x01\0"),
            bmff_box(b"colr", b"nclx\0\x01\0\x10\0\x01\0"),
        ];
        let mut ipma = vec![0, 0, 0, 0, 0, 0, 0, 3, 0, 1, 1, 2, 0, 2, 1, 1, 0, 3];
        ipma.extend(if pq_nclx {
            [2, 1, 3].as_slice()
        } else {
            &[1, 1]
        });
        let iprp = [bmff_box(b"ipco", &props.concat()), bmff_box(b"ipma", &ipma)].concat();
        let mut iref = vec![0; 4];
        iref.extend(bmff_box(b"dimg", &[0, 1, 0, 2, 0, 2, 0, 3]));
        let meta = [
            vec![0; 4],
            bmff_box(b"pitm", &[0, 0, 0, 0, 0, 1]),
            bmff_box(b"iinf", &iinf),
            bmff_box(b"iloc", &iloc),
            bmff_box(b"iref", &iref),
            bmff_box(b"iprp", &iprp),
            bmff_box(b"idat", &idat),
        ];
        [
            bmff_box(b"ftyp", b"avif\0\0\0\0avif"),
            bmff_box(b"meta", &meta.concat()),
        ]
        .concat()
    }

    #[test]
    fn grid_with_srgb_nclx_refuses_pq_tile_before_pixel_decode() {
        let refusal = "viu cannot display PQ HDR AVIF. To convert to an sRGB PNG, run `av convert input.avif output.png --srgb`.";
        for pq_nclx in [true, false] {
            let bytes = grid_with_pq_tile(pq_nclx);
            AV1_DECODE_CALLS.with(|calls| calls.set(0));
            let error = decode_with_colour_check(&bytes, MAX_PIXELS, &|cicp| {
                if cicp.transfer == 16 {
                    return Err(refusal.into());
                }
                Ok(())
            })
            .err()
            .unwrap();
            assert_eq!(error.to_string(), refusal, "tile has nclx: {pq_nclx}");
            assert_eq!(
                AV1_DECODE_CALLS.with(std::cell::Cell::get),
                0,
                "tile has nclx: {pq_nclx}"
            );
        }
    }

    fn render_grid(
        rows: u8,
        cols: u8,
        (w, h): (u16, u16),
        (tw, th): (u32, u32),
        tiles: &[u32],
        payloads: &[&[u8]],
    ) -> Result<Canvas> {
        let header = [
            [0, 0, rows - 1, cols - 1].as_slice(),
            &w.to_be_bytes(),
            &h.to_be_bytes(),
        ]
        .concat();
        let mut file = header.clone();
        let mut extents = Vec::new();
        for payload in payloads {
            extents.push(Extent {
                offset: file.len() as u64,
                length: payload.len() as u64,
            });
            file.extend_from_slice(payload);
        }
        let mut container = Container {
            file: &file,
            refs: vec![(*b"dimg", 1, tiles.to_vec())],
            props: vec![Prop::Ispe(tw, th)],
            items: vec![Item {
                id: 1,
                kind: *b"grid",
                content_type: None,
            }],
            locs: vec![(
                1,
                Loc {
                    extents: vec![Extent {
                        offset: 0,
                        length: header.len() as u64,
                    }],
                    ..Loc::default()
                },
            )],
            ..Container::default()
        };
        for (i, &id) in tiles.iter().enumerate() {
            container.items.push(Item {
                id,
                kind: *b"av01",
                content_type: None,
            });
            container.assoc.push((id, vec![1]));
            // One payload is shared. One per tile gives each tile its own extent.
            if let Some(extent) = extents.get(if extents.len() == 1 { 0 } else { i }) {
                container.locs.push((
                    id,
                    Loc {
                        extents: vec![extent.clone()],
                        ..Loc::default()
                    },
                ));
            }
        }
        let mut canvas = Canvas::new(w.into(), h.into(), 3)?;
        render(
            &container,
            1,
            &mut canvas,
            &mut |cv, p, x, y| cv.put_colour(p, p.cicp, x, y),
            None,
            MAX_PIXELS as u32,
        )?;
        Ok(canvas)
    }

    #[test]
    fn grid_refuses_more_than_4096_tiles() {
        let tiles: Vec<u32> = (2..2 + 65 * 64).collect();
        let error = render_grid(65, 64, (64, 65), (1, 1), &tiles, &[])
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "malformed AVIF: grid tile count exceeds the 4096-tile limit"
        );
    }

    #[test]
    fn grid_charges_shared_tile_extent_bytes_to_each_tile() {
        let error = render_grid(1, 2, (4, 2), (2, 2), &[2, 3], &[&[0; 16]])
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "malformed AVIF: grid tiles exceed the coded-byte budget of one file length"
        );
    }

    #[test]
    fn grid_refuses_duplicate_tile_ids_before_decoding() {
        let error = render_grid(1, 2, (4, 2), (2, 2), &[2, 2], &[])
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "malformed AVIF: grid dimg repeats tile item ID 2"
        );
    }

    #[test]
    fn grid_refuses_overhang_before_last_row_or_column() {
        for (rows, cols, canvas) in [(1, 2, (2, 2)), (2, 1, (2, 2))] {
            let error = render_grid(rows, cols, canvas, (2, 2), &[2, 3], &[])
                .err()
                .unwrap();
            assert_eq!(
                error.to_string(),
                "malformed AVIF: grid tile overhang is allowed only in the last row and column"
            );
        }
    }

    #[test]
    fn grid_refuses_uncovered_canvas() {
        let error = render_grid(1, 2, (5, 2), (2, 2), &[2, 3], &[])
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "malformed AVIF: grid tiles don't cover the grid"
        );
    }

    #[test]
    fn grid_refuses_pixel_budget_before_decoding() {
        let error = render_grid(1, 1, (1, 1), (3, 2), &[2], &[]).err().unwrap();
        assert_eq!(
            error.to_string(),
            "malformed AVIF: grid tiles exceed the decoded-pixel budget of four times the canvas area"
        );
    }

    fn tile_payload() -> Vec<u8> {
        let bytes = include_bytes!("../tests/fixtures/solid.avif");
        let c = parse(bytes).unwrap();
        c.data(c.primary).unwrap()
    }

    #[test]
    fn grid_refuses_a_decoded_tile_smaller_than_ispe() {
        let payload = tile_payload();
        let error = render_grid(1, 1, (32, 32), (32, 32), &[2], &[&payload])
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "malformed AVIF: grid tile AV1 picture size differs from its declared size (ispe)"
        );
    }

    #[test]
    fn grid_decodes_with_last_row_and_column_overhang() {
        let payload = tile_payload();
        let payloads = [payload.as_slice(); 4];
        let canvas = render_grid(2, 2, (23, 25), (16, 16), &[2, 3, 4, 5], &payloads).unwrap();
        assert_eq!((canvas.w, canvas.h), (23, 25));
        assert_eq!(canvas.data.len(), 23 * 25 * 3);
        assert!(canvas.data.iter().all(|&sample| sample > 0));
    }
}
