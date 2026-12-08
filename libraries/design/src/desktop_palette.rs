// SPDX-License-Identifier: MIT OR Apache-2.0
//! Live family corrections, separate from immutable historical source bytes.
use crate::colour_model::derivation::{gamut_map_oklch, linear_srgb_to_oklch};
use crate::{LinearRgba, Scheme};

/// Crimson is red; Sunset is orange. Retain lightness and accent chroma,
/// with a visible neutral tint on dim displays rather than a near-grey step.
pub fn family_colour(scheme: Scheme, colour: LinearRgba, neutral: bool) -> LinearRgba {
    let hue = match scheme {
        Scheme::Crimson => 350.0,
        Scheme::Sunset => 35.0,
        _ => return colour,
    };
    let (l, c, _) = linear_srgb_to_oklch(colour);
    let l = if neutral { l.min(0.915) } else { l };
    let c = if neutral { c.max(0.055) } else { c };
    let [red, green, blue] = gamut_map_oklch(l, c, hue, 64);
    LinearRgba {
        red,
        green,
        blue,
        alpha: colour.alpha,
    }
}

/// Strong neutral label ink, chosen against the actual quantised tile fill.
pub fn tile_ink(fill: LinearRgba) -> LinearRgba {
    let dark = crate::roles::from_bytes([0, 0, 0, 255]);
    let light = crate::roles::from_bytes([255, 255, 255, 255]);
    if crate::roles::ratio(dark, fill) >= crate::roles::ratio(light, fill) {
        dark
    } else {
        light
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn print_live_family_colours() {
        let document = crate::parse_design_source(
            crate::SourceIdentity::new("family-colour-pin"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        for scheme in [Scheme::Crimson, Scheme::Sunset] {
            for mode in [crate::Mode::Light, crate::Mode::Dark] {
                let crate::DesignCompileResult::Success(authored) = crate::compile_design_context(
                    &document,
                    crate::DesignContext {
                        scheme,
                        mode,
                        ..Default::default()
                    },
                ) else {
                    panic!("authored family");
                };
                let primitives = &authored.candidate.dictionary().colours.primitives;
                let background = if mode == crate::Mode::Dark {
                    "palette.background.elevated"
                } else {
                    "palette.background.2"
                };
                for (role, neutral) in [("palette.accent.default", false), (background, true)] {
                    println!(
                        "{scheme:?} {mode:?} {role}: {:?}",
                        family_colour(scheme, primitives[role], neutral).to_srgba8()
                    );
                }
            }
        }
    }

    #[test]
    fn red_and_orange_remain_distinct_and_tiles_have_accessible_ink() {
        for neutral in [true, false] {
            let input = crate::roles::from_bytes([150, 90, 70, 255]);
            let red = family_colour(Scheme::Crimson, input, neutral);
            let orange = family_colour(Scheme::Sunset, input, neutral);
            let (_, rc, rh) = linear_srgb_to_oklch(red);
            let (_, _, oh) = linear_srgb_to_oklch(orange);
            assert!((rh - 350.0).abs() < 0.01);
            assert!((oh - 35.0).abs() < 0.01);
            assert!(rc >= 0.055);
        }
        for step in 0..=255 {
            let fill = crate::roles::from_bytes([step, step, step, 255]);
            assert!(crate::roles::ratio(tile_ink(fill), fill) >= 4.5);
        }
    }
}
