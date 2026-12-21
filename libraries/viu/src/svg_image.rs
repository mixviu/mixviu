// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded, self-contained SVGs. No filesystem resolver or text/font feature.
use resvg::usvg;
pub const MAX_BYTES: usize = 1024 * 1024;
pub const MAX_NODES: usize = 4096;
pub const MAX_PIXELS: u64 = 8 * 1024 * 1024;
pub const MAX_SIDE: u32 = 8192;
pub struct Svg {
    tree: usvg::Tree,
    pub text: bool,
    pub size: [u32; 2],
}
pub fn looks_like(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok_and(|s| {
        s.trim_start_matches('\u{feff}')
            .trim_start()
            .starts_with('<')
    })
}
fn references(s: &str) -> Result<(), String> {
    // CSS escapes/imports are deliberately outside this bounded SVG profile.
    if s.contains('\\') || s.to_ascii_lowercase().contains("@import") {
        return Err("SVG external/CSS references are refused".into());
    }
    let lower = s.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(i) = rest.find("url(") {
        rest = &rest[i + 4..];
        let end = rest.find(')').ok_or("SVG invalid URL")?;
        if !rest[..end]
            .trim()
            .trim_matches(['\'', '"'])
            .starts_with('#')
        {
            return Err("SVG external URL is refused".into());
        }
        rest = &rest[end + 1..];
    }
    Ok(())
}
impl Svg {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_BYTES {
            return Err("SVG input exceeds 1 MiB limit".into());
        }
        let source = std::str::from_utf8(bytes).map_err(|_| "SVG must be UTF-8")?;
        let mut reader = quick_xml::Reader::from_str(source);
        let mut count = 0;
        let mut depth = 0usize;
        let mut text = false;
        loop {
            use quick_xml::events::Event;
            let event = reader.read_event().map_err(|e| format!("SVG XML: {e}"))?;
            let empty = matches!(&event, Event::Empty(_));
            match event {
                Event::Start(e) | Event::Empty(e) => {
                    count += 1;
                    if count > MAX_NODES {
                        return Err("SVG node limit exceeded".into());
                    }
                    let name = e.local_name();
                    let name = name.as_ref();
                    text |= name == b"text";
                    // Avoid recursive use/marker expansion and expensive filter graphs.
                    if matches!(
                        name,
                        b"use" | b"filter" | b"marker" | b"script" | b"foreignObject"
                    ) {
                        return Err("SVG use/filter/marker/script/foreignObject is outside the bounded profile".into());
                    }
                    for a in e.attributes() {
                        let a = a.map_err(|e| e.to_string())?;
                        let v = a
                            .decoded_and_normalized_value(
                                quick_xml::XmlVersion::Implicit1_0,
                                reader.decoder(),
                            )
                            .map_err(|e| e.to_string())?;
                        references(&v)?;
                        if a.key.local_name().as_ref() == b"href"
                            && !v.starts_with('#')
                            && !v.starts_with("data:")
                        {
                            return Err("SVG external href is refused".into());
                        }
                    }
                    if !empty {
                        depth += 1;
                    }
                    if depth > 128 {
                        return Err("SVG depth limit exceeded".into());
                    }
                    // Empty tags do not contribute to nesting (computed below from source events).
                }
                Event::End(_) => {
                    depth = depth.saturating_sub(1);
                }
                Event::DocType(_) => return Err("SVG DTD/entities are refused".into()),
                Event::Text(e) => references(
                    &quick_xml::escape::unescape(&e.decode().map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?,
                )?,
                Event::CData(e) => references(&e.decode().map_err(|e| e.to_string())?)?,
                Event::Eof => break,
                _ => {}
            }
        }
        let mut options = usvg::Options::default();
        options.image_href_resolver.resolve_string = Box::new(|_, _| None);
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicU64, Ordering},
        };
        let rejected = Arc::new(AtomicBool::new(false));
        let failed = rejected.clone();
        let embedded_pixels = AtomicU64::new(0);
        // Embedded raster images use our existing dimension/decoder limits;
        // nested SVG documents are refused rather than escaping this parser budget.
        options.image_href_resolver.resolve_data = Box::new(move |_, bytes, _| {
            if failed.load(Ordering::Acquire) || looks_like(&bytes) {
                return None;
            }
            let decoded = match crate::raster_decode::decode_original_with_path(
                &bytes,
                "embedded SVG image",
                None,
            ) {
                Ok(decoded) => decoded,
                Err(_) => {
                    failed.store(true, Ordering::Release);
                    return None;
                }
            };
            let pixels = u64::from(decoded.size[0]) * u64::from(decoded.size[1]);
            if embedded_pixels
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    n.checked_add(pixels).filter(|n| *n <= MAX_PIXELS)
                })
                .is_err()
            {
                failed.store(true, Ordering::Release);
                return None;
            }
            if media_av1::avif::avif_brand(&bytes) {
                use image::ImageEncoder;
                let mut png = Vec::new();
                image::codecs::png::PngEncoder::new(&mut png)
                    .write_image(
                        decoded.rgba.as_raw(),
                        decoded.size[0],
                        decoded.size[1],
                        image::ExtendedColorType::Rgba8,
                    )
                    .ok()?;
                return Some(usvg::ImageKind::PNG(Arc::new(png)));
            }
            match image::guess_format(&bytes).ok()? {
                image::ImageFormat::Png => Some(usvg::ImageKind::PNG(bytes)),
                image::ImageFormat::Jpeg => Some(usvg::ImageKind::JPEG(bytes)),
                image::ImageFormat::Gif => Some(usvg::ImageKind::GIF(bytes)),
                image::ImageFormat::WebP => Some(usvg::ImageKind::WEBP(bytes)),
                _ => None,
            }
        });
        let tree = usvg::Tree::from_str(source, &options).map_err(|e| format!("SVG: {e}"))?;
        if rejected.load(Ordering::Acquire) {
            return Err("SVG embedded image invalid or over pixel budget".into());
        }
        let size = tree.size().to_int_size();
        let size = [size.width(), size.height()];
        check(size)?;
        Ok(Self { tree, text, size })
    }
    pub fn render(&self, size: [u32; 2]) -> Result<image::RgbaImage, String> {
        check(size)?;
        let mut pixmap =
            tiny_skia::Pixmap::new(size[0], size[1]).ok_or("SVG allocation refused")?;
        let scale = tiny_skia::Transform::from_scale(
            size[0] as f32 / self.tree.size().width(),
            size[1] as f32 / self.tree.size().height(),
        );
        resvg::render(&self.tree, scale, &mut pixmap.as_mut());
        // tiny-skia is premultiplied; image/raster textures use straight RGBA.
        let mut data = pixmap.take();
        for p in data.chunks_exact_mut(4) {
            if p[3] > 0 {
                for i in 0..3 {
                    p[i] = ((u32::from(p[i]) * 255 + u32::from(p[3]) / 2) / u32::from(p[3]))
                        .min(255) as u8;
                }
            }
        }
        image::RgbaImage::from_raw(size[0], size[1], data).ok_or("SVG pixel shape".into())
    }
}
/// Scale `size` down, keeping its aspect, until `render` accepts it. A zoomed
/// view asks for more pixels than the budget allows; it gets the largest
/// raster the budget permits and the texture is scaled up on screen, rather
/// than the picture being refused. A zero side becomes 1, since `render`
/// refuses an empty raster.
pub fn fit_budget(size: [u32; 2]) -> [u32; 2] {
    let [w, h] = [size[0].max(1) as f64, size[1].max(1) as f64];
    let side = f64::from(MAX_SIDE) / w.max(h);
    let area = (MAX_PIXELS as f64 / (w * h)).sqrt();
    let k = side.min(area).min(1.0);
    if k >= 1.0 {
        return [w as u32, h as u32];
    }
    [
        ((w * k).floor() as u32).max(1),
        ((h * k).floor() as u32).max(1),
    ]
}
fn check(size: [u32; 2]) -> Result<(), String> {
    crate::raster_decode::check_dimensions(size[0], size[1])?;
    if size[0] > MAX_SIDE || size[1] > MAX_SIDE {
        return Err("SVG output side limit exceeded".into());
    }
    if u64::from(size[0]) * u64::from(size[1]) > MAX_PIXELS {
        return Err("SVG output pixel limit exceeded".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn svg_limits_references_and_alpha() {
        let doc = |body: &str| {
            format!("<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'>{body}</svg>")
        };
        let svg = Svg::parse(
            doc("<rect width='16' height='16' fill='red' opacity='.5'/><text>x</text>").as_bytes(),
        )
        .unwrap();
        assert!(svg.text);
        let rgba = svg.render([128, 128]).unwrap();
        assert_eq!(rgba.get_pixel(64, 64).0, [255, 0, 0, 128]);
        assert!(svg.render([16000, 16000]).is_err());
        assert!(svg.render([16000, 1]).is_err());
        for size in [[5000, 5000], [16000, 1], [20000, 300], [3000, 2800]] {
            let fit = fit_budget(size);
            assert!(check(fit).is_ok(), "{size:?} -> {fit:?}");
            assert!(fit[0] <= size[0] && fit[1] <= size[1]);
        }
        assert_eq!(fit_budget([128, 64]), [128, 64]);
        assert_eq!(fit_budget([16000, 1]), [MAX_SIDE, 1]);
        assert_eq!(fit_budget([1, 20000]), [1, MAX_SIDE]);
        assert_eq!(fit_budget([0, 5]), [1, 5]);
        assert!(svg.render(fit_budget([16000, 1])).is_ok());
        let fit = fit_budget([5000, 5000]);
        assert!(fit[0] == fit[1] && fit[0] > 2800, "{fit:?}");
        assert!(svg.render(fit_budget([5000, 5000])).is_ok());
        for href in [
            "https://example.com/a.png",
            "/tmp/a.png",
            "file:///tmp/a.png",
            "&#102;ile:///tmp/a.png",
        ] {
            assert!(Svg::parse(doc(&format!("<image href='{href}'/>")).as_bytes()).is_err());
        }
        assert!(Svg::parse(doc(&"<rect/>".repeat(MAX_NODES)).as_bytes()).is_err());
        assert!(Svg::parse(&vec![b' '; MAX_BYTES + 1]).is_err());
        assert!(Svg::parse(b"<svg>").is_err());
        assert!(
            Svg::parse(doc("<style><![CDATA[rect{fill:url(file:///tmp/a)}]]></style>").as_bytes())
                .is_err()
        );
    }
}
#[cfg(test)]
#[path = "../../media/test_support/hammer.rs"]
mod hammer;

#[test]
fn svg_parser_hammer() {
    let seed = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4"><rect width="8" height="4" fill="#123456"/></svg>"##;
    assert!(Svg::parse(seed).is_ok());
    hammer::hammer("SVG", seed, |bytes| {
        let _ = Svg::parse(bytes);
    });
}
