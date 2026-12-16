// Adapted from craft-libs crates/cms/src/builtin.rs @1076f1a27c8b07c367d4f53dac715e18b1a8203a
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)

use craft_cms::{Curve, Intent, Profile, curve::srgb_trc, math};

use super::Result;

/// Construct only the RGB profiles av needs. The general built-in selector
/// references the embedded CMYK press profiles, even for RGB callers.
pub fn profile(primaries: u16, transfer: u16, linear: bool) -> Result<Profile> {
    let (name, [r, g, b]) = match primaries {
        1 => ("BT.709", [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]]),
        9 => (
            "Rec. ITU-R BT.2020",
            [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]],
        ),
        12 => (
            "Display P3",
            [[0.680, 0.320], [0.265, 0.690], [0.150, 0.060]],
        ),
        _ => return Err(unsupported(primaries, transfer)),
    };
    let transfer = if linear { 8 } else { transfer };
    let (curve, label) = match transfer {
        8 => (Curve::Gamma(1.0), "linear"),
        13 => (srgb_trc(), "sRGB curve"),
        1 | 6 | 14 | 15 => {
            let a = 1.099;
            (
                Curve::Parametric {
                    kind: 3,
                    p: [
                        1.0 / 0.45,
                        1.0 / a,
                        (a - 1.0) / a,
                        1.0 / 4.5,
                        0.081,
                        0.0,
                        0.0,
                    ],
                },
                "BT.709 curve",
            )
        }
        4 => (Curve::Gamma(2.2), "gamma 2.2"),
        5 => (Curve::Gamma(2.8), "gamma 2.8"),
        _ => return Err(unsupported(primaries, transfer)),
    };
    let white = math::xy_to_xyz(math::D65_XY);
    let matrix = math::rgb_to_xyz_matrix(r, g, b, white).ok_or("invalid RGB primaries")?;
    let mut profile =
        Profile::from_source_matrix(white, matrix, [curve.clone(), curve.clone(), curve])?;
    profile.white_point = math::d50_quantized();
    profile.rendering_intent = Intent::Perceptual;
    profile.copyright = craft_cms::builtin::COPYRIGHT.into();
    profile.description = match (primaries, transfer) {
        (1, 13) => "sRGB IEC61966-2.1".into(),
        (1, 8) => "Linear sRGB (PhotoCraft)".into(),
        (12, 13) => "Display P3".into(),
        (9, 1 | 6 | 14 | 15) => "Rec. ITU-R BT.2020 (PhotoCraft)".into(),
        _ => format!("{name} {label} (PhotoCraft)"),
    };
    Ok(profile.with_encoded_bytes())
}

fn unsupported(primaries: u16, transfer: u16) -> Box<dyn std::error::Error> {
    format!("no RGB profile for CICP primaries {primaries} and transfer {transfer}").into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_profiles_match_craft_cms() {
        for primaries in [1, 9, 12] {
            for transfer in [1, 4, 5, 6, 8, 13, 14, 15, 16, 18] {
                let linear = matches!(transfer, 16 | 18);
                let expected = craft_cms::builtin::cicp_rgb(primaries, transfer, linear).unwrap();
                let actual = profile(primaries, transfer, linear).unwrap();
                assert!(actual.same_bytes(&expected), "CICP {primaries}/{transfer}");
            }
        }
    }
}
