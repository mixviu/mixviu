// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared semantic tint recipe. Zero retains the authored look exactly.
use crate::colour_model::derivation::{linear_srgb_to_oklch, oklch_to_linear_srgb};
use crate::roles::{Role, from_bytes, ratio};
use crate::{Contrast, DesignContext, DesignV1Source, LinearRgba, ResolvedColours};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum requested OKLCH chroma. The base chroma is a further cap.
pub const INK_CHROMA_MAX: f64 = 0.10;
pub const BORDER_CHROMA_MAX: f64 = 0.10;
type TintPlan<'a> = (&'static str, bool, &'a [(&'static str, f64)]);

/// An exact finite unit value, hashable as part of a compile context.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Amount(u64);
impl Amount {
    pub const ZERO: Self = Self(0);
    pub fn new(value: f64) -> Option<Self> {
        (value.is_finite() && (0.0..=1.0).contains(&value))
            .then(|| Self(if value == 0.0 { 0 } else { value.to_bits() }))
    }
    pub fn get(self) -> f64 {
        f64::from_bits(self.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Controls {
    pub ink: Amount,
    pub border: Amount,
}
impl Controls {
    pub const ZERO: Self = Self {
        ink: Amount::ZERO,
        border: Amount::ZERO,
    };
    pub fn new(ink: f64, border: f64) -> Option<Self> {
        Some(Self {
            ink: Amount::new(ink)?,
            border: Amount::new(border)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recipe {
    pub controls: Controls,
    pub hue: f64,
    pub base_chroma: f64,
}
impl Recipe {
    pub(crate) fn for_context(
        source: &DesignV1Source,
        context: &DesignContext,
        colours: &ResolvedColours,
    ) -> Option<Self> {
        if context.role_tints == Controls::ZERO {
            return None;
        }
        let (hue, base_chroma) = source
            .palette
            .as_ref()
            .and_then(|p| p.bases.get(context.scheme.current().name()))
            .map(|base| (base.h, base.c))
            .unwrap_or_else(|| {
                let (_, c, h) = linear_srgb_to_oklch(colours.primitives["palette.accent.default"]);
                (h, c)
            });
        Some(Self {
            controls: context.role_tints,
            hue,
            base_chroma,
        })
    }

    pub(crate) fn apply(
        self,
        values: &mut BTreeMap<&'static str, Role>,
        contrast: Contrast,
    ) -> Result<BTreeSet<&'static str>, &'static str> {
        let mut held = BTreeSet::new();
        let text_floor = if contrast == Contrast::High { 7.0 } else { 4.5 };
        let plans: &[TintPlan<'_>] = &[
            ("ink", true, &[("surface", 7.0), ("control", text_floor)]),
            (
                "ink.muted",
                true,
                &[("surface", text_floor), ("highlight", 4.5)],
            ),
            ("ink.faint", true, &[("surface", 4.5)]),
            ("hover.ink.muted", true, &[("hover", 4.5)]),
            ("icon", true, &[("surface", text_floor), ("hover", 3.0)]),
            ("border.strong", false, &[("surface", 3.0)]),
            ("border", false, &[("surface", 1.3)]),
            ("separator", false, &[("surface", 1.3)]),
        ];
        // Window outlines project the canonical border via Roles::window_outline.
        // Tint that shared role once; the retired window roles do not exist.
        for &(name, ink, pairs) in plans {
            let amount = if ink {
                self.controls.ink
            } else {
                self.controls.border
            }
            .get();
            if amount == 0.0 {
                continue;
            }
            let original = values[name].colour;
            let (l, c, _) = linear_srgb_to_oklch(original.rendered());
            let cap = self.base_chroma.min(if ink {
                INK_CHROMA_MAX
            } else {
                BORDER_CHROMA_MAX
            });
            let requested = if self.base_chroma == 0.0 {
                0.0
            } else {
                c + (cap - c) * amount
            };
            let surfaces: Vec<_> = pairs
                .iter()
                .map(|&(bg, floor)| (values[bg].colour, floor))
                .collect();
            let colour = solve(l, requested, self.hue, &surfaces)
                .ok_or("tint cannot satisfy its surface floors")?;
            let direct = from_bytes(
                oklch_to_linear_srgb(l, requested, self.hue, 1.0)
                    .unwrap()
                    .to_srgba8(),
            );
            let floor_held = surfaces
                .iter()
                .any(|&(bg, floor)| ratio(direct, bg) < floor);
            let (actual_l, actual_c, _) = linear_srgb_to_oklch(colour);
            if floor_held || (actual_l - l).abs() > 0.002 || actual_c + 0.002 < requested {
                held.insert(name);
            }
            values.insert(name, Role { colour, step: None });
        }
        Ok(held)
    }
}

/// Search lightness at fixed hue/chroma intent. Quantised output decides both
/// contrast and gamut retention. Prefer full chroma nearest the original L;
/// otherwise retain as much chroma as the floors and gamut allow.
fn solve(
    original_l: f64,
    chroma: f64,
    hue: f64,
    surfaces: &[(LinearRgba, f64)],
) -> Option<LinearRgba> {
    let mut best: Option<(LinearRgba, (bool, f64, f64), f64)> = None;
    let mut consider = |l: f64| {
        let colour = from_bytes(
            oklch_to_linear_srgb(l, chroma, hue, 1.0)
                .unwrap()
                .to_srgba8(),
        );
        if !surfaces
            .iter()
            .all(|&(bg, floor)| ratio(colour, bg) >= floor)
        {
            return best.as_ref().map(|b| b.2);
        }
        let (_, c, drawn_hue) = linear_srgb_to_oklch(colour);
        // Intent is checked on the bytes consumers draw, not just on the
        // floating-point input; pale colours can shift several degrees.
        if c > 1e-6 && ((drawn_hue - hue + 180.0).rem_euclid(360.0) - 180.0).abs() > 2.0 {
            return best.as_ref().map(|b| b.2);
        }
        let loss = (chroma - c).max(0.0);
        let full = loss <= 0.001;
        let score = (
            !full,
            if full { (l - original_l).abs() } else { loss },
            (l - original_l).abs(),
        );
        if best
            .as_ref()
            .is_none_or(|(_, previous, _)| score < *previous)
        {
            best = Some((colour, score, l));
        }
        best.as_ref().map(|b| b.2)
    };
    consider(original_l);
    let mut centre = None;
    for step in 0..=200 {
        centre = consider(f64::from(step) / 200.0);
    }
    let centre = centre?;
    for step in -50..=50 {
        consider((centre + f64::from(step) * 0.0001).clamp(0.0, 1.0));
    }
    best.map(|(colour, _, _)| colour)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DesignCompileResult, Mode, Scheme, SourceIdentity, Style};
    fn roles(
        scheme: Scheme,
        mode: Mode,
        contrast: Contrast,
        controls: Controls,
    ) -> crate::roles::Roles {
        let doc = crate::parse_design_source(
            SourceIdentity::new("tint-test"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        let context = DesignContext {
            scheme,
            mode,
            contrast,
            role_tints: controls,
            style: Some(Style::Adwaita),
            ..Default::default()
        };
        let compiled = crate::compile_desktop_context(&doc, context);
        let DesignCompileResult::Success(compiled) = compiled else {
            panic!("{compiled:?}");
        };
        let accent = crate::resolved_accent(&compiled.candidate)
            .unwrap()
            .to_linear();
        crate::roles::Roles::resolve(compiled.candidate.dictionary(), mode, contrast, 0.0, accent)
            .unwrap()
    }
    #[test]
    fn live_recipe_controls_retain_hue_and_floors_and_reset_exactly() {
        for scheme in Scheme::ALL {
            for mode in Mode::ALL {
                for contrast in Contrast::ALL {
                    let before = roles(scheme, mode, contrast, Controls::ZERO);
                    let hue = match scheme {
                        Scheme::Ocean => 220.0,
                        Scheme::Crimson => 25.0,
                        Scheme::Stone => 60.0,
                        Scheme::Forest => 150.0,
                        Scheme::Sunset => 45.0,
                        _ => 0.0,
                    };
                    for value in [0.5, 1.0] {
                        let after =
                            roles(scheme, mode, contrast, Controls::new(value, value).unwrap());
                        assert!(
                            ratio(
                                after.colour("ink").unwrap(),
                                after.colour("surface").unwrap()
                            ) >= 7.0
                        );
                        assert!(
                            ratio(
                                after.colour("border.strong").unwrap(),
                                after.colour("surface").unwrap()
                            ) >= 3.0
                        );
                        for name in ["ink", "border.strong"] {
                            let (_, c, h) = linear_srgb_to_oklch(after.colour(name).unwrap());
                            if scheme == Scheme::Mono {
                                assert!(c < 1e-6);
                                continue;
                            }
                            let (_, old_c, _) = linear_srgb_to_oklch(before.colour(name).unwrap());
                            assert!(
                                c > old_c + 0.002,
                                "{scheme:?}/{mode:?}/{contrast:?} {value} {name}: {old_c}->{c}"
                            );
                            assert!(
                                ((h - hue + 180.0).rem_euclid(360.0) - 180.0).abs() <= 2.0,
                                "{scheme:?} {name}: h={h}"
                            );
                        }
                        let detail = crate::roles::PaletteDetail::of(&after, contrast);
                        for name in &after.tint_held {
                            assert!(detail.roles[name].held);
                        }
                    }
                    assert_eq!(
                        roles(scheme, mode, contrast, Controls::ZERO).values,
                        before.values
                    );
                }
            }
        }
    }
    #[test]
    fn border_tint_writes_only_canonical_roles_and_drives_window_outlines() {
        for mode in Mode::ALL {
            for contrast in Contrast::ALL {
                let before = roles(Scheme::Ocean, mode, contrast, Controls::ZERO);
                for amount in [0.5, 1.0] {
                    let after = roles(
                        Scheme::Ocean,
                        mode,
                        contrast,
                        Controls::new(0.0, amount).unwrap(),
                    );
                    assert_eq!(
                        after.values.keys().collect::<Vec<_>>(),
                        before.values.keys().collect::<Vec<_>>()
                    );
                    let written: BTreeSet<_> = after
                        .values
                        .iter()
                        .filter_map(|(&name, role)| (before.values[&name] != *role).then_some(name))
                        .collect();
                    assert_eq!(
                        written,
                        BTreeSet::from(["border.strong", "border", "separator"])
                    );
                    assert!(
                        !after
                            .values
                            .keys()
                            .any(|name| name.starts_with("window.border"))
                    );
                    assert_eq!(after.window_outline(true), after.colour("border"));
                    assert_eq!(
                        after.window_outline(false),
                        Some(crate::roles::gamma(
                            after.colour("surface").unwrap(),
                            after.colour("border").unwrap(),
                            0.25,
                        ))
                    );
                    for focused in [true, false] {
                        assert_ne!(
                            after.window_outline(focused),
                            before.window_outline(focused)
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn ink_tint_writes_only_ink_roles() {
        for mode in Mode::ALL {
            for contrast in Contrast::ALL {
                let before = roles(Scheme::Ocean, mode, contrast, Controls::ZERO);
                for amount in [0.5, 1.0] {
                    let after = roles(
                        Scheme::Ocean,
                        mode,
                        contrast,
                        Controls::new(amount, 0.0).unwrap(),
                    );
                    assert_eq!(
                        after.values.keys().collect::<Vec<_>>(),
                        before.values.keys().collect::<Vec<_>>()
                    );
                    let written: BTreeSet<_> = after
                        .values
                        .iter()
                        .filter_map(|(&name, role)| (before.values[&name] != *role).then_some(name))
                        .collect();
                    assert_eq!(
                        written,
                        BTreeSet::from([
                            "ink",
                            "ink.muted",
                            "ink.faint",
                            "hover.ink.muted",
                            "icon"
                        ])
                    );
                    assert!(
                        !after
                            .values
                            .keys()
                            .any(|name| name.starts_with("window.border"))
                    );
                }
            }
        }
    }
    #[test]
    fn settings_amount_is_exact_and_refuses_invalid_values() {
        for value in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
            assert!(Amount::new(value).is_none());
        }
        assert_eq!(Amount::new(-0.0), Some(Amount::ZERO));
        for value in [0.0, 0.123456789, 1.0] {
            assert_eq!(Amount::new(value).unwrap().get(), value);
        }
    }
}
