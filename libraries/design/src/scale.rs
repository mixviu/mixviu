// SPDX-License-Identifier: MIT OR Apache-2.0
//! Exact authored ramps and the neutral tint projection. Steps count away
//! from the resting surface in both modes.
use crate::colour_model::derivation::{linear_srgb_to_oklch, oklch_to_linear_srgb};
use crate::{LinearRgba, ResolvedColours};

pub const STEPS: [u16; 11] = [50, 100, 200, 300, 400, 500, 600, 700, 800, 900, 950];
pub const DEFAULT_STRENGTH: f64 = 0.035;
pub const STRENGTHS: [f64; 3] = [0.0, DEFAULT_STRENGTH, 0.07];
pub const NEUTRAL_ANCHORS: [(usize, &str); 8] = [
    (0, "palette.background.1"),
    (1, "palette.background.2"),
    (2, "palette.background.3"),
    (3, "palette.background.muted"),
    (4, "palette.background.elevated"),
    (6, "palette.foreground.muted"),
    (7, "palette.foreground.quiet"),
    (10, "palette.foreground.default"),
];

#[derive(Clone, Debug)]
pub struct Scale {
    pub neutral: [LinearRgba; 11],
    pub accent: [LinearRgba; 11],
}

fn interpolate(a: LinearRgba, b: LinearRgba, t: f64, hue: f64) -> LinearRgba {
    let (al, ac, _) = linear_srgb_to_oklch(a);
    let (bl, bc, _) = linear_srgb_to_oklch(b);
    oklch_to_linear_srgb(al + (bl - al) * t, ac + (bc - ac) * t, hue, 1.0)
        .expect("finite interpolated anchors")
}

impl Scale {
    /// Legacy forms can name a secondary pair as their extreme surface.
    /// Keep their shared page/editor endpoints when projecting panel roles;
    /// the six authored S2 schemes already have these exact endpoints.
    pub(crate) fn with_shared_surface(mut self, surface: LinearRgba, ink: LinearRgba) -> Self {
        if self.neutral[0].to_srgba8() == surface.to_srgba8()
            && self.neutral[10].to_srgba8() == ink.to_srgba8()
        {
            return self;
        }
        self.neutral[0] = surface;
        self.neutral[10] = ink;
        let hue = linear_srgb_to_oklch(self.accent[5]).2;
        for i in 8..10 {
            self.neutral[i] =
                interpolate(self.neutral[7], ink, f64::from(STEPS[i] - 700) / 250.0, hue);
        }
        for i in 0..5 {
            self.accent[i] = interpolate(
                surface,
                self.accent[5],
                f64::from(STEPS[i] - 50) / 450.0,
                hue,
            );
        }
        for i in 7..11 {
            self.accent[i] =
                interpolate(self.accent[6], ink, f64::from(STEPS[i] - 600) / 350.0, hue);
        }
        self
    }
    /// Explicit accent overrides remain supported until the S6 migration.
    pub fn with_accent(mut self, accent: LinearRgba) -> Self {
        let hue = linear_srgb_to_oklch(accent).2;
        self.accent[5] = accent;
        self.accent[6] = interpolate(accent, self.neutral[10], 0.15, hue);
        for (i, step) in STEPS.iter().enumerate().take(5) {
            self.accent[i] =
                interpolate(self.neutral[0], accent, f64::from(*step - 50) / 450.0, hue);
        }
        for (i, step) in STEPS.iter().enumerate().skip(7) {
            self.accent[i] = interpolate(
                self.accent[6],
                self.neutral[10],
                f64::from(*step - 600) / 350.0,
                hue,
            );
        }
        self
    }
    /// Anchor pins apply before tinting; a zero-strength projection is exact.
    pub fn authored(colours: &ResolvedColours) -> Self {
        let p = &colours.primitives;
        let hue = linear_srgb_to_oklch(p["palette.accent.default"]).2;
        let mut neutral = [LinearRgba::BLACK; 11];
        for (index, name) in NEUTRAL_ANCHORS {
            neutral[index] = p[name];
        }
        for pair in NEUTRAL_ANCHORS.windows(2) {
            let (a, b) = (pair[0].0, pair[1].0);
            for i in a + 1..b {
                neutral[i] = interpolate(
                    neutral[a],
                    neutral[b],
                    f64::from(STEPS[i] - STEPS[a]) / f64::from(STEPS[b] - STEPS[a]),
                    hue,
                );
            }
        }
        let mut accent = [LinearRgba::BLACK; 11];
        accent[5] = p["palette.accent.default"];
        accent[6] = p["palette.accent.hover"];
        for i in 0..5 {
            accent[i] = interpolate(neutral[0], accent[5], f64::from(STEPS[i] - 50) / 450.0, hue);
        }
        for i in 7..11 {
            accent[i] = interpolate(
                accent[6],
                neutral[10],
                f64::from(STEPS[i] - 600) / 350.0,
                hue,
            );
        }
        Self { neutral, accent }
    }

    pub fn tinted(&self, strength: f64) -> Self {
        assert!(
            STRENGTHS.contains(&strength),
            "only evidenced strengths are offered"
        );
        let (_, chroma, hue) = linear_srgb_to_oklch(self.accent[5]);
        if strength == 0.0 || chroma < 0.00001 {
            return self.clone();
        }
        let mut output = self.clone();
        output.neutral = self.neutral.map(|anchor| {
            let (l, c, _) = linear_srgb_to_oklch(anchor);
            oklch_to_linear_srgb(l, c + strength * 4.0 * l * (1.0 - l), hue, 1.0)
                .expect("finite tinted anchor")
        });
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn anchors_are_exact_in_every_authored_context() {
        let doc = crate::parse_design_source(
            crate::SourceIdentity::new("scale-test"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        for scheme in [
            crate::Scheme::Ocean,
            crate::Scheme::Crimson,
            crate::Scheme::Stone,
            crate::Scheme::Forest,
            crate::Scheme::Sunset,
            crate::Scheme::Mono,
        ] {
            for mode in [crate::Mode::Light, crate::Mode::Dark] {
                let crate::DesignCompileResult::Success(compiled) = crate::compile_design(
                    &doc,
                    crate::DesignContext {
                        scheme,
                        mode,
                        ..Default::default()
                    },
                ) else {
                    panic!("compile");
                };
                let colours = &compiled.candidate.dictionary().colours;
                let scale = Scale::authored(colours);
                for (index, name) in NEUTRAL_ANCHORS {
                    assert_eq!(
                        scale.neutral[index], colours.primitives[name],
                        "{scheme:?} {mode:?} {name}"
                    );
                }
                assert_eq!(
                    scale.accent[5],
                    colours.primitives["palette.accent.default"]
                );
                assert_eq!(scale.accent[6], colours.primitives["palette.accent.hover"]);
                assert_eq!(scale.tinted(0.0).neutral, scale.neutral);
                if scheme == crate::Scheme::Mono {
                    for strength in STRENGTHS {
                        assert_eq!(scale.tinted(strength).neutral, scale.neutral);
                    }
                }
            }
        }
    }
}
