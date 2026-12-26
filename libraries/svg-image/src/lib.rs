// SPDX-License-Identifier: MIT OR Apache-2.0
//! The bounded, self-contained SVG profile used by viu and av.

mod raster;
#[cfg(all(feature = "text", not(target_os = "linux")))]
compile_error!("svg-image's text feature requires Linux");
#[cfg(all(feature = "text", target_os = "linux"))]
mod shaping;
#[cfg(all(feature = "text", target_os = "linux"))]
mod text;
#[cfg(all(feature = "text", target_os = "linux"))]
pub use text::{Fonts, MAX_FONT_FILES};

use resvg::{tiny_skia, usvg, usvg::roxmltree};
use std::{io::Read, sync::Mutex};

pub const MAX_BYTES: usize = 1024 * 1024;
pub const TEXT_NEEDS_FONTS: &str = "SVG text needs explicit font files";
pub const MAX_NODES: usize = 4096;
const MAX_DEPTH: usize = 128;
// The CSS parser behind usvg takes time that grows with the square of each
// style sheet or attribute. An image may cost as much as one block this long;
// the many short attributes that drawing programs write cost next to nothing.
const MAX_STYLE_BLOCK: usize = 64 * 1024;
const STYLE_TOO_LONG: &str = "SVG styles take too long to read. \
     Split long style sheets into short ones, or use attributes such as fill.";
pub const MAX_PIXELS: u64 = 8 * 1024 * 1024;
pub const MAX_SIDE: u32 = 8192;
// The embedded raster limit used by viu's raster_decode.
const MAX_EMBEDDED_SIDE: u32 = 16_384;

pub struct Svg {
    tree: usvg::Tree,
    pub has_text: bool,
}

#[derive(Clone)]
pub enum Text {
    Refuse,
    #[cfg(all(feature = "text", target_os = "linux"))]
    Fonts(Fonts),
    Ignore,
}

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

fn validate_xml(doc: &roxmltree::Document<'_>, text: &Text) -> Result<bool, String> {
    let mut count = 0;
    let mut has_text = false;
    let mut style_cost = 0;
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
                "text" if matches!(text, Text::Refuse) => {
                    return Err(TEXT_NEEDS_FONTS.into());
                }
                "text" => has_text = true,
                "use" | "filter" | "marker" | "script" | "foreignObject" => {
                    return Err(
                        "SVG use/filter/marker/script/foreignObject is outside the bounded profile"
                            .into(),
                    );
                }
                _ => {}
            }
            // The two places usvg takes CSS from, read as it reads them.
            let is_css = node.has_tag_name("style")
                && matches!(node.attribute("type"), None | Some("text/css"));
            let sheet = is_css.then(|| node.text()).flatten();
            for css in [sheet, node.attribute("style")].into_iter().flatten() {
                style_cost += (css.len() as u64).pow(2);
                if style_cost > (MAX_STYLE_BLOCK as u64).pow(2) {
                    return Err(STYLE_TOO_LONG.into());
                }
            }
            for attr in node.attributes() {
                let value = attr.value();
                references(value)?;
                if attr.name() == "href" && !value.starts_with('#') {
                    if !value.starts_with("data:") {
                        return Err(
                            "SVG external href is refused. Embed the image in the SVG first."
                                .into(),
                        );
                    }
                    // usvg skips malformed data URIs before calling the resolver.
                    if data_url::DataUrl::process(value)
                        .ok()
                        .and_then(|uri| uri.decode(|_| Ok::<_, ()>(())).ok())
                        .is_none()
                    {
                        return Err("SVG embedded image has an invalid data URI".into());
                    }
                }
            }
        } else if node.is_text() {
            references(node.text().unwrap_or_default())?;
        }
    }
    Ok(has_text)
}

pub fn check_size((width, height): (u32, u32)) -> Result<(), String> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err("SVG raster target side limit exceeded".into());
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("SVG raster target pixel limit exceeded".into());
    }
    Ok(())
}

impl Svg {
    pub fn read(reader: impl Read) -> Result<Self, String> {
        Self::read_with_text(reader, Text::Refuse)
    }

    pub fn read_with_text(reader: impl Read, text: Text) -> Result<Self, String> {
        let mut bytes = Vec::new();
        reader
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        Self::parse(&bytes, text, |_| Ok(()))
    }

    /// Parse under the shared profile. A caller may also validate the raster
    /// payload using its existing decoder, after the headers pass the budget.
    pub fn parse(
        bytes: &[u8],
        text: Text,
        validate_raster: impl Fn(&[u8]) -> Result<(), String> + Sync,
    ) -> Result<Self, String> {
        if bytes.len() > MAX_BYTES {
            return Err("SVG input exceeds 1 MiB limit".into());
        }
        let source = std::str::from_utf8(bytes).map_err(|_| "SVG must be UTF-8")?;
        let doc = roxmltree::Document::parse(source).map_err(|e| match e {
            roxmltree::Error::DtdDetected => "SVG DTD/entities are refused".into(),
            e => format!("SVG XML: {e}"),
        })?;
        let has_text = validate_xml(&doc, &text)?;

        let budget = Mutex::new(Ok(0u64));
        let options = usvg::Options {
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_string: Box::new(|_, _| None),
                resolve_data: Box::new(|_, bytes, _| {
                    let mut budget = budget.lock().ok()?;
                    let total = *budget.as_ref().ok()?;
                    let image =
                        raster::admit(&bytes, total)
                            .map_err(String::from)
                            .and_then(|admitted| {
                                validate_raster(&bytes)?;
                                Ok(admitted)
                            });
                    match image {
                        Ok((kind, total)) => {
                            *budget = Ok(total);
                            Some(kind(bytes))
                        }
                        Err(e) => {
                            *budget = Err(e);
                            None
                        }
                    }
                }),
            },
            ..Default::default()
        };
        #[cfg(all(feature = "text", target_os = "linux"))]
        let font_error = Mutex::new(None);
        #[cfg(all(feature = "text", target_os = "linux"))]
        let options = match &text {
            Text::Fonts(fonts) => {
                fonts.validate(&doc)?;
                fonts.configure(options, &font_error)?
            }
            _ => options,
        };
        let tree = usvg::Tree::from_xmltree(&doc, &options);
        drop(options);
        #[cfg(all(feature = "text", target_os = "linux"))]
        if let Some(error) = font_error.into_inner().map_err(|e| e.to_string())? {
            return Err(error);
        }
        budget.into_inner().map_err(|e| e.to_string())??;
        let tree = tree.map_err(|e| match e {
            usvg::Error::InvalidSize => {
                "SVG intrinsic width and height must be positive and finite".into()
            }
            e => format!("SVG: {e}"),
        })?;
        #[cfg(all(feature = "text", target_os = "linux"))]
        if matches!(text, Text::Fonts(_)) {
            text::check_glyphs(tree.root())?;
        }
        Ok(Self { tree, has_text })
    }

    pub fn size(&self) -> (u32, u32) {
        let size = self.tree.size().to_int_size();
        (size.width(), size.height())
    }

    pub fn render(&self, (width, height): (u32, u32)) -> Result<Vec<u8>, String> {
        check_size((width, height))?;
        let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or("SVG allocation refused")?;
        let size = self.tree.size();
        let scale = tiny_skia::Transform::from_scale(
            width as f32 / size.width(),
            height as f32 / size.height(),
        );
        resvg::render(&self.tree, scale, &mut pixmap.as_mut());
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
    use super::Svg;

    #[test]
    fn default_text_refusal_is_consumer_neutral() {
        let source =
            b"<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'><text>x</text></svg>";
        assert_eq!(
            Svg::read(&source[..]).err().unwrap(),
            "SVG text needs explicit font files"
        );
    }

    /// An image with these style sheets and style attributes, by length.
    fn styled(sheets: &[usize], attributes: &[usize]) -> Result<(), String> {
        let mut source =
            "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'>".to_string();
        for len in sheets {
            source += &format!("<style>{}</style>", " ".repeat(*len));
        }
        for len in attributes {
            source += &format!("<path d='M0 0h9v9z' style='{}'/>", " ".repeat(*len));
        }
        source += "</svg>";
        Svg::read(source.as_bytes()).map(|_| ())
    }

    #[test]
    fn long_style_blocks_are_refused_before_they_are_parsed() {
        let max = super::MAX_STYLE_BLOCK;
        for (sheets, attributes) in [
            (vec![max], vec![]),
            (vec![], vec![max]),
            (vec![max / 2; 2], vec![max / 2; 2]),
        ] {
            assert_eq!(styled(&sheets, &attributes), Ok(()));
        }
        for (sheets, attributes) in [
            (vec![max + 1], vec![]),
            (vec![], vec![max + 1]),
            (vec![max / 2; 3], vec![max / 2; 2]),
        ] {
            assert_eq!(
                styled(&sheets, &attributes),
                Err(super::STYLE_TOO_LONG.into())
            );
        }
    }

    #[test]
    fn many_short_style_attributes_are_not_a_long_block() {
        // Drawing programs write one on every shape: 800 KB in all here.
        assert_eq!(styled(&[], &[400; 2000]), Ok(()));
    }

    #[test]
    fn a_style_element_that_is_not_css_costs_nothing() {
        let text = " ".repeat(super::MAX_STYLE_BLOCK + 1);
        for (kind, loads) in [("text/plain", true), ("text/css", false)] {
            let source = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'>\
                 <style type='{kind}'>{text}</style></svg>"
            );
            assert_eq!(Svg::read(source.as_bytes()).is_ok(), loads, "{kind}");
        }
    }

    #[test]
    fn refuses_non_positive_intrinsic_size() {
        for (width, height) in [("0", "0"), ("0", "16"), ("16", "-1"), ("0%", "100%")] {
            let source = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='{width}' height='{height}'/>"
            );
            let error = Svg::read(source.as_bytes())
                .err()
                .expect("non-positive intrinsic size must be refused");
            assert_eq!(
                error,
                "SVG intrinsic width and height must be positive and finite"
            );
        }
    }
}
