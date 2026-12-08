// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared text roles. The six fixed hues also define danger, warning and
//! success; Mono deliberately retains them. S2's scale/role resolver builds
//! on this module rather than introducing another terminal palette.
use crate::colour_model::derivation::gamut_map_oklch;
use crate::{SrgbColour, contrast_ratio};

pub const HUE_NAMES: [&str; 6] = ["red", "green", "yellow", "blue", "magenta", "cyan"];
const ANGLES: [f64; 6] = [25.0, 145.0, 85.0, 260.0, 325.0, 200.0];

/// `term.prompt`: strong selected accent, at least 4.5:1 on the text surface.
/// Solve to 5.5:1 on sRGB8 output, retaining the accent hue and chroma while
/// moving lightness towards the stronger endpoint. Mono stays neutral.
pub fn term_prompt(accent: SrgbColour, surface: SrgbColour) -> SrgbColour {
    use crate::colour_model::derivation::linear_srgb_to_oklch;
    let (l, c, h) = linear_srgb_to_oklch(accent.to_linear());
    let endpoint = if crate::colour_model::relative_luminance(surface.to_linear()) < 0.18 {
        1.0
    } else {
        0.0
    };
    let mut solved = accent;
    for step in 0..=1000 {
        let lightness = l + (endpoint - l) * step as f64 / 1000.0;
        let rgb = gamut_map_oklch(lightness, c, h, 24);
        let colour = SrgbColour::from_linear(crate::LinearRgba {
            red: rgb[0],
            green: rgb[1],
            blue: rgb[2],
            alpha: 1.0,
        });
        let [r, g, b, _] = colour.to_srgba8();
        solved = SrgbColour::from_hex(&format!("#{r:02x}{g:02x}{b:02x}")).unwrap();
        if contrast_ratio(solved.to_linear(), surface.to_linear()) >= 5.5 {
            break;
        }
    }
    solved
}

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
    /// Conventional ANSI neutrals, independent of default ink/surface:
    /// 0 black, 8 mid-grey, 7 white, 15 bright white, in both modes.
    /// Floors (light/dark): 0 = 4.5/1.6, 8 = 3/3, 7 = 1.6/4.5,
    /// 15 = 1.3/7. Dark bright white is full white, the brightest text.
    pub fn ansi(&self, surface: SrgbColour) -> [[u8; 3]; 16] {
        let grey = |byte: u8| SrgbColour {
            red: f64::from(byte) / 255.0,
            green: f64::from(byte) / 255.0,
            blue: f64::from(byte) / 255.0,
            alpha: 1.0,
        };
        let contrast = |c: SrgbColour| contrast_ratio(c.to_linear(), surface.to_linear());
        let dark = contrast(grey(255)) > contrast(grey(0));
        // Walk quantised neutral steps only within each conventional range.
        // Supported scheme surfaces satisfy the floors before the endpoint.
        let solve = |start: u8, end: u8, floor| {
            let mut byte = start;
            while contrast(grey(byte)) < floor && byte != end {
                byte = if end > byte { byte + 1 } else { byte - 1 };
            }
            grey(byte)
        };
        let mut slots = [grey(255); 16];
        slots[0] = solve(32, if dark { 127 } else { 0 }, if dark { 1.6 } else { 4.5 });
        slots[8] = solve(128, if dark { 190 } else { 64 }, 3.0);
        slots[7] = solve(
            190,
            if dark { 255 } else { 128 },
            if dark { 4.5 } else { 1.6 },
        );
        slots[15] = solve(255, 190, if dark { 7.0 } else { 1.3 });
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
                let accent = crate::resolved_accent(&result.candidate).unwrap();
                let (_, prompt_surface, _) =
                    crate::surface::shared(&result.candidate.dictionary().colours, mode);
                let prompt_surface = SrgbColour::from_linear(prompt_surface);
                let prompt = term_prompt(accent, prompt_surface);
                let ratio = contrast_ratio(prompt.to_linear(), prompt_surface.to_linear());
                println!(
                    "TERM_PROMPT {} {} {} {} {ratio:.3}",
                    scheme.name(),
                    mode.name(),
                    prompt.to_hex(),
                    prompt_surface.to_hex()
                );
                assert!(ratio >= 4.5, "{scheme:?} {mode:?}: prompt {ratio}");
                let hues = text_hues(bg);
                let ansi = hues.ansi(bg);
                let grey = |slot: usize| {
                    let [r, g, b] = ansi[slot];
                    assert_eq!(r, g);
                    assert_eq!(g, b);
                    SrgbColour::from_hex(&format!("#{r:02x}{g:02x}{b:02x}")).unwrap()
                };
                for (slot, floor) in if mode == Mode::Light {
                    [(0, 4.5), (8, 3.0), (7, 1.6), (15, 1.3)]
                } else {
                    [(0, 1.6), (8, 3.0), (7, 4.5), (15, 7.0)]
                } {
                    let colour = grey(slot);
                    let ratio = contrast_ratio(colour.to_linear(), bg.to_linear());
                    println!(
                        "ANSI_NEUTRAL {} {} {slot} {} {ratio:.3}",
                        scheme.name(),
                        mode.name(),
                        colour.to_hex()
                    );
                    assert!(ratio >= floor, "{scheme:?} {mode:?} ANSI {slot}: {ratio}");
                }
                // Conventional meanings must not flip with mode. Floors alone
                // could pass with an inverted black/white palette.
                assert!(ansi[0][0] < ansi[8][0]);
                assert!(ansi[8][0] < ansi[7][0]);
                assert!(ansi[7][0] < ansi[15][0]);
                assert!(ansi[0][0] < 128 && ansi[7][0] >= 190 && ansi[15][0] >= 190);
                if mode == Mode::Dark {
                    assert_eq!(ansi[15], [255; 3]);
                }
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
