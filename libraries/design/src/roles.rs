// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared text roles. The six fixed hues also define danger, warning and
//! success; Mono deliberately retains them. S2's scale/role resolver builds
//! on this module rather than introducing another terminal palette.
use crate::colour_model::derivation::gamut_map_oklch;
use crate::{SrgbColour, contrast_ratio};

pub const HUE_NAMES: [&str; 6] = ["red", "green", "yellow", "blue", "magenta", "cyan"];
const ANGLES: [f64; 6] = [25.0, 145.0, 85.0, 260.0, 325.0, 200.0];

#[derive(Clone, Debug, PartialEq)]
pub struct TextHues {
    pub normal: [SrgbColour; 6],
    pub bright: [SrgbColour; 6],
}

/// Solve on quantised opaque output, moving OKLCH lightness away from the
/// surface. Chroma 0.12 keeps blue, magenta and cyan separate from the accent.
/// Bright uses the same hue at 7:1, a step towards ink in either mode.
pub fn text_hues(surface: SrgbColour) -> TextHues {
    let solve = |hue, floor| {
        let dark = contrast_ratio(
            surface.to_linear(),
            SrgbColour::from_hex("#ffffff").unwrap().to_linear(),
        ) > contrast_ratio(
            surface.to_linear(),
            SrgbColour::from_hex("#000000").unwrap().to_linear(),
        );
        let at = |step: usize| {
            let l = if dark {
                step as f64 / 1000.0
            } else {
                1.0 - step as f64 / 1000.0
            };
            let rgb = gamut_map_oklch(l, 0.12, hue, 24);
            let c = SrgbColour::from_linear(crate::LinearRgba {
                red: rgb[0],
                green: rgb[1],
                blue: rgb[2],
                alpha: 1.0,
            });
            let [r, g, b, _] = c.to_srgba8();
            SrgbColour::from_hex(&format!("#{r:02x}{g:02x}{b:02x}")).unwrap()
        };
        // Search integer lightness steps, testing the actual sRGB8 value.
        let (mut lo, mut hi) = (0, 1000);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if contrast_ratio(at(mid).to_linear(), surface.to_linear()) >= floor {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        // Custom mid-grey surfaces may not support 7:1; keep the strongest
        // available colour. The twelve supported surfaces pass both floors.
        at(hi)
    };
    TextHues {
        normal: ANGLES.map(|h| solve(h, 5.5)),
        bright: ANGLES.map(|h| solve(h, 7.0)),
    }
}

impl TextHues {
    pub fn danger(&self) -> SrgbColour {
        self.normal[0]
    }
    pub fn success(&self) -> SrgbColour {
        self.normal[1]
    }
    pub fn warning(&self) -> SrgbColour {
        self.normal[2]
    }
    /// ANSI 0/7/8/15 are surface-step/muted/faint/ink, not literal black/white.
    pub fn ansi(
        &self,
        surface_step: SrgbColour,
        muted: SrgbColour,
        faint: SrgbColour,
        ink: SrgbColour,
    ) -> [[u8; 3]; 16] {
        let mut slots = [ink; 16];
        slots[0] = surface_step;
        slots[7] = muted;
        slots[8] = faint;
        slots[15] = ink;
        slots[1..7].copy_from_slice(&self.normal);
        slots[9..15].copy_from_slice(&self.bright);
        slots.map(|c| {
            let [r, g, b, _] = c.to_srgba8();
            [r, g, b]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colour_model::derivation::linear_srgb_to_oklch;
    use crate::{DesignCompileResult, DesignContext, Mode, Scheme, SourceIdentity};

    #[test]
    fn all_twelve_text_palettes() {
        let source = crate::parse_design_source(
            SourceIdentity::new("text-hues"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        for scheme in [
            Scheme::Ocean,
            Scheme::Crimson,
            Scheme::Stone,
            Scheme::Forest,
            Scheme::Sunset,
            Scheme::Mono,
        ] {
            for mode in [Mode::Light, Mode::Dark] {
                let DesignCompileResult::Success(result) = crate::compile_design_context(
                    &source,
                    DesignContext {
                        scheme,
                        mode,
                        ..Default::default()
                    },
                ) else {
                    panic!("compile")
                };
                let bg = SrgbColour::from_linear(
                    result.candidate.dictionary().colours.primitives["palette.background.1"],
                );
                let hues = text_hues(bg);
                for (colours, floor) in [(&hues.normal, 5.5), (&hues.bright, 7.0)] {
                    for (i, c) in colours.iter().enumerate() {
                        let ratio = contrast_ratio(c.to_linear(), bg.to_linear());
                        println!(
                            "{} {} {} {} {:.3}",
                            scheme.name(),
                            mode.name(),
                            HUE_NAMES[i],
                            c.to_hex(),
                            ratio
                        );
                        assert!(ratio >= floor);
                        // Euclidean OKLab distance, including lightness. 0.06
                        // is the minimum separation, measured after sRGB8.
                        let lab = |c: SrgbColour| {
                            let (l, ch, h) = linear_srgb_to_oklch(c.to_linear());
                            [l, ch * h.to_radians().cos(), ch * h.to_radians().sin()]
                        };
                        for other in &colours[..i] {
                            let a = lab(*c);
                            let b = lab(*other);
                            let distance =
                                (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f64>().sqrt();
                            assert!(distance >= 0.06, "{scheme:?} {mode:?} {i}: {distance}");
                        }
                    }
                }
            }
        }
    }
}
