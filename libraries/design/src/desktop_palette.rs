// SPDX-License-Identifier: MIT OR Apache-2.0
//! Live family corrections, separate from immutable historical source bytes.
use crate::colour_model::derivation::{gamut_map_oklch, linear_srgb_to_oklch};
use crate::{LinearRgba, Scheme};

/// Crimson is rose-magenta (350° family, approved by Mark 2026-12-09);
/// Sunset is orange. Retain lightness and accent chroma,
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
    fn live_family_colours_keep_approved_bytes() {
        let document = crate::parse_design_source(
            crate::SourceIdentity::new("family-colour-pin"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        // Pin the accent and neutral anchor consumed by desktop_tint::seeds.
        // These are the corrected live colours, not the historical source bytes.
        for (scheme, mode, accent, background_rgb) in [
            (
                Scheme::Crimson,
                crate::Mode::Light,
                [174, 17, 115, 255],
                [255, 214, 232, 255],
            ),
            (
                Scheme::Crimson,
                crate::Mode::Dark,
                [229, 51, 156, 255],
                [77, 44, 60, 255],
            ),
            (
                Scheme::Sunset,
                crate::Mode::Light,
                [164, 61, 35, 255],
                [255, 217, 207, 255],
            ),
            (
                Scheme::Sunset,
                crate::Mode::Dark,
                [238, 130, 102, 255],
                [80, 45, 36, 255],
            ),
        ] {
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
            for (role, neutral, expected) in [
                ("palette.accent.default", false, accent),
                (background, true, background_rgb),
            ] {
                assert_eq!(
                    family_colour(scheme, primitives[role], neutral).to_srgba8(),
                    expected,
                    "{scheme:?} {mode:?} {role}"
                );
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
