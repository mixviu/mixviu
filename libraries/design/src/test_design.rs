// SPDX-License-Identifier: MIT OR Apache-2.0
//! Isolated revision-2 specimen copied from #356. Normal compilation and the
//! shipped interpretation revision are unchanged even with this feature enabled.
pub fn window_border(ring: [f64; 4], card_surface: [f64; 4]) -> [f64; 4] {
    use crate::colour_model::derivation::{linear_srgb_to_oklch, oklch_to_linear_srgb};
    let rgba = |v: [f64; 4]| crate::LinearRgba {
        red: v[0],
        green: v[1],
        blue: v[2],
        alpha: v[3],
    };
    let (l, c, h) = linear_srgb_to_oklch(rgba(ring));
    let (card_surface_l, _, _) = linear_srgb_to_oklch(rgba(card_surface));
    let v = oklch_to_linear_srgb(l * 0.8 + card_surface_l * 0.2, c * 0.5, h, 1.0)
        .expect("resolved ring is a finite in-gamut colour");
    [v.red, v.green, v.blue, v.alpha]
}
