// SPDX-License-Identifier: MIT OR Apache-2.0
//! The bounded SVG profile from libraries/viu/src/svg_image.rs.

use resvg::{tiny_skia, usvg, usvg::roxmltree};
use std::{
    collections::HashSet,
    io::Read,
    sync::atomic::{AtomicBool, Ordering},
};

pub const MAX_BYTES: u64 = 1024 * 1024;
const MAX_NODES: usize = 4096;
const MAX_DEPTH: usize = 128;
const MAX_PIXELS: u64 = 8 * 1024 * 1024;
const MAX_SIDE: u32 = 8192;
// The embedded raster limit used by viu's raster_decode.
const MAX_EMBEDDED_SIDE: u32 = 16_384;

pub struct Svg(usvg::Tree);

fn references(s: &str) -> Result<(), String> {
    let lower = s.to_ascii_lowercase();
    if s.contains('\\') || lower.contains("@import") {
        return Err("SVG external/CSS references are refused".into());
    }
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

fn validate_xml(doc: &roxmltree::Document<'_>) -> Result<(), String> {
    let mut count = 0;
    for node in doc.descendants() {
        if node.is_element() {
            count += 1;
            if count > MAX_NODES {
                return Err("SVG node limit exceeded".into());
            }
            if node.ancestors().take(MAX_DEPTH + 2).count() > MAX_DEPTH + 1 {
                return Err("SVG depth limit exceeded".into());
            }
            match node.tag_name().name() {
                "text" => {
                    return Err(
                        "SVG text is unsupported. To export it, convert text to paths first."
                            .into(),
                    );
                }
                "use" | "filter" | "marker" | "script" | "foreignObject" => {
                    return Err(
                        "SVG use/filter/marker/script/foreignObject is outside the bounded profile"
                            .into(),
                    );
                }
                _ => {}
            }
            for attr in node.attributes() {
                let value = attr.value();
                references(value)?;
                if attr.name() == "href" && !value.starts_with('#') && !value.starts_with("data:") {
                    return Err(
                        "SVG external href is refused. Embed the image in the SVG first.".into(),
                    );
                }
            }
        } else if node.is_text() {
            references(node.text().unwrap_or_default())?;
        }
    }
    Ok(())
}

fn embedded_pixels(
    group: &usvg::Group,
    seen: &mut HashSet<*const usvg::Group>,
    total: &mut u64,
) -> Result<(), String> {
    if !seen.insert(group) {
        return Ok(());
    }
    for node in group.children() {
        match node {
            usvg::Node::Group(group) => embedded_pixels(group, seen, total)?,
            usvg::Node::Image(image) => {
                let size = image.size().to_int_size();
                if size.width() > MAX_EMBEDDED_SIDE || size.height() > MAX_EMBEDDED_SIDE {
                    return Err("SVG embedded image over side limit".into());
                }
                *total += u64::from(size.width()) * u64::from(size.height());
                if *total > MAX_PIXELS {
                    return Err("SVG embedded image over pixel budget".into());
                }
            }
            _ => {}
        }
        let mut result = Ok(());
        node.subroots(|root| {
            if result.is_ok() {
                result = embedded_pixels(root, seen, total);
            }
        });
        result?;
    }
    Ok(())
}

pub(crate) fn check_size((width, height): (u32, u32)) -> Result<(), String> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err("SVG output side limit exceeded".into());
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("SVG output pixel limit exceeded".into());
    }
    Ok(())
}

impl Svg {
    pub fn read(reader: impl Read) -> Result<Self, String> {
        let mut bytes = Vec::new();
        reader
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err("SVG input exceeds 1 MiB limit".into());
        }
        let source = std::str::from_utf8(&bytes).map_err(|_| "SVG must be UTF-8")?;
        if source.contains("<!DOCTYPE") {
            return Err("SVG DTD/entities are refused".into());
        }
        let doc = roxmltree::Document::parse(source).map_err(|e| format!("SVG XML: {e}"))?;
        validate_xml(&doc)?;

        let rejected = AtomicBool::new(false);
        let options = usvg::Options {
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_string: Box::new(|_, _| None),
                // Accept only raster signatures so embedded SVG cannot bypass the XML profile.
                resolve_data: Box::new(|_, bytes, _| {
                    let kind = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                        usvg::ImageKind::PNG
                    } else if bytes.starts_with(b"\xff\xd8\xff") {
                        usvg::ImageKind::JPEG
                    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
                        usvg::ImageKind::GIF
                    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
                        usvg::ImageKind::WEBP
                    } else {
                        rejected.store(true, Ordering::Relaxed);
                        return None;
                    };
                    Some(kind(bytes))
                }),
            },
            ..Default::default()
        };
        let tree = usvg::Tree::from_xmltree(&doc, &options).map_err(|e| format!("SVG: {e}"))?;
        if rejected.load(Ordering::Relaxed) {
            return Err("SVG embedded image must be PNG, JPEG, GIF or WebP".into());
        }
        embedded_pixels(tree.root(), &mut HashSet::new(), &mut 0)?;
        let svg = Self(tree);
        check_size(svg.size())?;
        Ok(svg)
    }

    pub fn size(&self) -> (u32, u32) {
        let size = self.0.size().to_int_size();
        (size.width(), size.height())
    }

    pub fn render(&self, (width, height): (u32, u32)) -> Result<Vec<u8>, String> {
        check_size((width, height))?;
        let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or("SVG allocation refused")?;
        let size = self.0.size();
        let scale = tiny_skia::Transform::from_scale(
            width as f32 / size.width(),
            height as f32 / size.height(),
        );
        resvg::render(&self.0, scale, &mut pixmap.as_mut());
        let mut rgba = pixmap.take();
        for p in rgba.chunks_exact_mut(4) {
            let alpha = u32::from(p[3]);
            if alpha != 0 && alpha != 255 {
                for channel in &mut p[..3] {
                    *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
                }
            }
        }
        Ok(rgba)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svg_error(body: &str) -> String {
        let source = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'>{body}</svg>"
        );
        Svg::read(source.as_bytes()).err().expect("SVG must be refused")
    }

    #[test]
    fn svg_refuses_oversize_embedded_png_header() {
        // IHDR declares 65535×65535. There is no compressed pixel data.
        let png = "%89PNG%0D%0A%1A%0A%00%00%00%0DIHDR%00%00%FF%FF%00%00%FF%FF%01%00%00%00%00%00%00%00%00";
        assert_eq!(
            svg_error(&format!("<image width='0' href='data:image/png,{png}'/>")),
            "SVG embedded image header exceeds side limit"
        );
    }

    #[test]
    fn svg_refuses_missing_raster_dimensions() {
        assert_eq!(
            svg_error("<image href='data:image/png,%89PNG%0D%0A%1A%0A'/>"),
            "SVG embedded image dimensions could not be read"
        );
    }

    #[test]
    fn svg_refuses_over_budget_embedded_rasters() {
        // Each IHDR declares 3072×1536, under the budget on its own.
        let png = "%89PNG%0D%0A%1A%0A%00%00%00%0DIHDR%00%00%0C%00%00%00%06%00%01%00%00%00%00%00%00%00%00";
        let image = format!("<image href='data:image/png,{png}'/>");
        assert_eq!(
            svg_error(&image.repeat(2)),
            "SVG embedded image over pixel budget"
        );
    }

    #[test]
    fn svg_refuses_non_raster_data() {
        assert_eq!(
            svg_error("<image href='data:image/svg+xml,%3Csvg%2F%3E'/>"),
            "SVG embedded image must be PNG, JPEG, GIF or WebP"
        );
    }

    #[test]
    fn svg_refuses_too_many_nodes_and_too_much_nesting() {
        assert_eq!(svg_error(&"<rect/>".repeat(4096)), "SVG node limit exceeded");
        assert_eq!(
            svg_error(&format!("{}{}", "<g>".repeat(128), "</g>".repeat(128))),
            "SVG depth limit exceeded"
        );
    }
}
