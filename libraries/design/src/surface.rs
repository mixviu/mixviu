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
