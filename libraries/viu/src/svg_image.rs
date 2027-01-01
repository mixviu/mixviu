// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded, self-contained SVGs. No filesystem resolver or text/font feature.
pub use svg_image::{MAX_BYTES, MAX_NODES, MAX_PIXELS, MAX_SIDE};
pub struct Svg {
    svg: svg_image::Svg,
    pub text: bool,
    pub size: [u32; 2],
    #[cfg(test)]
    pub before_render: std::sync::OnceLock<Box<dyn Fn([u32; 2]) + Send + Sync>>,
}
pub fn looks_like(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok_and(|s| {
        s.trim_start_matches('\u{feff}')
            .trim_start()
            .starts_with('<')
    })
}
impl Svg {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let svg = svg_image::Svg::parse(bytes, svg_image::Text::Ignore, |bytes| {
            crate::raster_decode::decode_original_with_path(bytes, "embedded SVG image", None)
                .map(|_| ())
        })?;
        let (width, height) = svg.size();
        let size = [width, height];
        check(size)?;
        Ok(Self {
            text: svg.has_text,
            svg,
            size,
            #[cfg(test)]
            before_render: Default::default(),
        })
    }

    pub fn render(&self, size: [u32; 2]) -> Result<image::RgbaImage, String> {
        #[cfg(test)]
        if let Some(before) = self.before_render.get() {
            before(size);
        }
        let data = self.svg.render((size[0], size[1]))?;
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
    svg_image::check_size((size[0], size[1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "manual release timing for the image viewer"]
    fn svg_redraw_cost() {
        use std::fmt::Write;
        use std::time::Instant;

        let mut doc = String::from(
            "<svg xmlns='http://www.w3.org/2000/svg' width='1280' height='720'>",
        );
        for row in 0..45 {
            for col in 0..80 {
                let x = col * 16 + 1;
                let y = row * 16 + 8;
                write!(
                    doc,
                    "<path d='M{x} {y}c3 -9 11 -9 14 0c-3 9 -11 9 -14 0z' fill='#3689ad'/>"
                )
                .unwrap();
            }
        }
        doc.push_str("</svg>");
        let svg = Svg::parse(doc.as_bytes()).unwrap();
        for size in [[2560, 1440], [3840, 2160]] {
            assert_eq!(fit_budget(size), size);
            let start = Instant::now();
            let rgba = svg.render(size).unwrap();
            let render = start.elapsed();
            let image = egui::ColorImage::from_rgba_unmultiplied(
                size.map(|n| n as usize),
                rgba.as_raw(),
            );
            std::hint::black_box(&image);
            let total = start.elapsed();
            eprintln!("{size:?} 3600 paths: render {render:?}, including ColorImage {total:?}");
        }
    }

    #[test]
    fn svg_text_is_ignored_and_still_reported() {
        let doc = b"<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'><text x='1' y='14'>x</text></svg>";
        let svg = Svg::parse(doc).unwrap();
        assert!(svg.text);
        assert!(
            svg.render(svg.size)
                .unwrap()
                .pixels()
                .all(|p| p.0 == [0; 4])
        );
    }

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
