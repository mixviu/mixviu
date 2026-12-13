// SPDX-License-Identifier: MIT OR Apache-2.0
//! The one page/editor/furniture surface, selected from the compiled scheme.
use crate::{LinearRgba, Mode, ResolvedColours, contrast_ratio};

/// Return the palette role, rendered background and AA foreground. Ties use
/// role-name order so aliases select deterministically. White is excluded in
/// light mode after quantisation, exactly as the renderer sees it.
pub fn shared(colours: &ResolvedColours, mode: Mode) -> (&str, LinearRgba, LinearRgba) {
    // The live projection declares its resting surface explicitly. A bright
    // control-pair lift must not replace that tint with a near-white surface.
    // Historical sources have no marker and retain the original selection.
    if colours.primitives.contains_key("desktop.control.ink") {
        let background = colours.primitives["palette.background.1"].rendered();
        let foreground = readable(
            background,
            colours.primitives["palette.foreground.default"].rendered(),
        );
        return ("base", background, foreground);
    }
    let luminance = |c: LinearRgba| 0.2126 * c.red + 0.7152 * c.green + 0.0722 * c.blue;
    let (role, pair) = colours
        .pairs
        .iter()
        .filter(|(_, p)| mode == Mode::Dark || p.rendered_surface.to_srgba8() != [255; 4])
        .min_by(|(_, a), (_, b)| {
            let order = luminance(a.rendered_surface.rendered())
                .total_cmp(&luminance(b.rendered_surface.rendered()));
            if mode == Mode::Dark {
                order
            } else {
                order.reverse()
            }
        })
        .expect("compiled scheme has a non-white surface");
    let background = pair.rendered_surface.rendered();
    let foreground = readable(background, pair.rendered_foreground.rendered());
    (role, background, foreground)
}

pub fn readable(background: LinearRgba, foreground: LinearRgba) -> LinearRgba {
    if contrast_ratio(background, foreground) >= 4.5 {
        foreground
    } else if contrast_ratio(background, LinearRgba::BLACK)
        >= contrast_ratio(background, LinearRgba::WHITE)
    {
        LinearRgba::BLACK
    } else {
        LinearRgba::WHITE
    }
}

/// A persistent control edge on the shared window surface. Preserve the
/// authored border where visible; otherwise walk towards readable ink. Test
/// quantised output, since a nominal floor can disappear during sRGB rounding.
pub fn control_border(colours: &ResolvedColours, mode: Mode) -> LinearRgba {
    let (_, bg, ink) = shared(colours, mode);
    let border = colours.non_text["border"].value.rendered();
    let a = border.to_srgba8();
    let b = ink.to_srgba8();
    (0..=1000)
        .map(|step| {
            let t = step as f64 / 1000.0;
            let [red, green, blue] = std::array::from_fn(|i| {
                ((1.0 - t) * f64::from(a[i]) + t * f64::from(b[i])).round() as u8
            });
            crate::SrgbColour {
                red: f64::from(red) / 255.0,
                green: f64::from(green) / 255.0,
                blue: f64::from(blue) / 255.0,
                alpha: 1.0,
            }
            .to_linear()
        })
        .find(|edge| contrast_ratio(bg, edge.rendered()) >= 1.5)
        .unwrap_or(ink)
}
