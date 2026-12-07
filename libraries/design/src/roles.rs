// SPDX-License-Identifier: MIT OR Apache-2.0
//! Semantic roles. Floor walks measure the quantised output and retain a
//! scale step; the panel compatibility projection below owns its old maths.
use std::collections::BTreeMap;
use crate::{Contrast, LinearRgba, Mode, contrast_ratio};
use crate::scale::Scale;

#[derive(Clone, Debug)]
pub struct Roles(pub BTreeMap<&'static str, LinearRgba>);

pub fn ratio(a: LinearRgba, b: LinearRgba) -> f64 {
    contrast_ratio(a.rendered(), b.rendered())
}

fn walk(ramp: &[LinearRgba; 11], start: usize, surfaces: &[LinearRgba], floor: f64) -> LinearRgba {
    *ramp[start..].iter().find(|ink| surfaces.iter().all(|bg| ratio(**ink, *bg) >= floor))
        .expect("authored ramp must clear the role floor")
}

impl Roles {
    pub fn resolve(scale: &Scale, mode: Mode, contrast: Contrast) -> Self {
        let high = contrast == Contrast::High;
        let (n, a) = (&scale.neutral, &scale.accent);
        let surface = n[0];
        let ink = if high { if mode == Mode::Dark { LinearRgba::WHITE } else { LinearRgba::BLACK } }
            else { walk(n, 10, &[surface], 7.0) };
        let muted = walk(n, 7, &[surface], if high { 7.0 } else { 4.5 });
        let faint = walk(n, 6, &[surface], if high { 4.5 } else { 3.0 });
        let border = walk(n, 3, &[surface], if high { 3.0 } else { 1.3 });
        let accent = walk(a, 5, &[surface], 3.0);
        let accent_hover = walk(a, 6, &[surface], 3.0);
        let selected = walk(a, 2, &[surface], 1.2);
        let selected_hover = walk(a, 3, &[surface], 1.2);
        let link = walk(a, 5, &[surface, n[1], a[1]], if high { 7.0 } else { 4.5 });
        let selected_ink = walk(a, 5, &[selected, selected_hover], if high { 7.0 } else { 4.5 });
        let on_accent = if ratio(accent, LinearRgba::BLACK) >= ratio(accent, LinearRgba::WHITE) {
            LinearRgba::BLACK
        } else { LinearRgba::WHITE };
        let selected_border = walk(a, 5, &[surface], 3.0);
        Self(BTreeMap::from([
            ("surface",surface), ("ink",ink), ("ink.muted",muted), ("ink.faint",faint),
            ("hover",n[1]), ("pressed",n[2]), ("border",border),
            ("accent",accent), ("accent.hover",accent_hover), ("accent.soft",a[1]),
            ("accent.ink",link), ("link",link), ("selected",selected),
            ("selected.hover",selected_hover), ("selected.ink",selected_ink),
            ("selected.border",selected_border), ("hover.border",border),
            ("on.accent",on_accent), ("focus",accent),
        ]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_offered_context_has_a_selected_ink_step() {
        let doc = crate::parse_design_source(crate::SourceIdentity::new("role-probe"), crate::EMBEDDED_DEFAULT_SOURCE).unwrap();
        let mut failures = Vec::new();
        for scheme in [crate::Scheme::Ocean, crate::Scheme::Crimson, crate::Scheme::Stone,
            crate::Scheme::Forest, crate::Scheme::Sunset, crate::Scheme::Mono] {
            for mode in [Mode::Light, Mode::Dark] {
                let crate::DesignCompileResult::Success(compiled) = crate::compile_design(&doc,
                    crate::DesignContext { scheme, mode, ..Default::default() }) else { panic!("compile"); };
                let authored = Scale::authored(&compiled.candidate.dictionary().colours);
                for strength in crate::scale::STRENGTHS {
                    let scale = authored.tinted(strength);
                    let selected = walk(&scale.accent, 2, &[scale.neutral[0]], 1.2);
                    let hovered = walk(&scale.accent, 3, &[scale.neutral[0]], 1.2);
                    let best = scale.accent[5..].iter().map(|ink|
                        ratio(*ink, selected).min(ratio(*ink, hovered)))
                        .fold(0.0_f64, f64::max);
                    for (contrast, floor) in [(Contrast::Normal, 4.5), (Contrast::High, 7.0)] {
                        if best < floor {
                            failures.push(format!("{scheme:?} {mode:?} {contrast:?} strength={strength}: selected={:?}, selected.hover={:?}, best selected.ink={best:.4}:1, required={floor}:1",
                                selected.to_srgba8(), hovered.to_srgba8()));
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "role table has no eligible accent step:\n{}", failures.join("\n"));
    }
}
