// SPDX-License-Identifier: MIT OR Apache-2.0
//! Scale roles and the paired selection solve (Fable, 2026-12-07).
use crate::{Contrast, LinearRgba, Mode, contrast_ratio};
use crate::scale::{Scale, STEPS};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Role {
    pub colour: LinearRgba,
    /// None denotes the explicit high-contrast black/white terminal.
    pub step: Option<u16>,
}

impl Role {
    fn at(ramp: &[LinearRgba; 11], index: usize) -> Self {
        Self { colour: ramp[index], step: Some(STEPS[index]) }
    }
}

/// Contrast on composited, quantised output. All scale steps are opaque.
pub fn ratio(a: LinearRgba, b: LinearRgba) -> f64 {
    contrast_ratio(a.rendered(), b.rendered())
}

fn terminal(mode: Mode) -> Role {
    Role { colour: if mode == Mode::Dark { LinearRgba::WHITE } else { LinearRgba::BLACK }, step: None }
}

fn ink_walk(scale: &Scale, mode: Mode, contrast: Contrast, fills: &[LinearRgba]) -> Option<Role> {
    let floor = if contrast == Contrast::High { 7.0 } else { 4.5 };
    (5..11).map(|i| Role::at(&scale.accent, i))
        .chain((contrast == Contrast::High).then(|| terminal(mode)))
        .find(|ink| fills.iter().all(|fill| ratio(ink.colour, *fill) >= floor))
}

#[derive(Clone, Copy, Debug)]
pub struct Selection {
    pub fill: Role,
    pub hover: Role,
    pub ink: Role,
    pub border: Role,
    /// On selected hover, step 6 changes the border to the ink value.
    pub hover_border: Role,
    pub fallback: bool,
}

fn fill_floors(surface: LinearRgba, hover: LinearRgba, selected: LinearRgba) -> bool {
    ratio(surface, selected) >= 1.2
        && ratio(surface, selected) > ratio(surface, hover)
        && ratio(hover, selected) >= 1.1
}

/// The four selection roles are solved together; the border is independent
/// and is never allowed to soften with the fill. No normal-contrast fallback.
pub fn selection(scale: &Scale, mode: Mode, contrast: Contrast, hover: LinearRgba) -> Result<Selection, &'static str> {
    let surface = scale.neutral[0];
    let mut solution = None;
    for index in (0..=2).rev() {
        let fill = Role::at(&scale.accent, index);
        let over = Role::at(&scale.accent, index + 1);
        if !fill_floors(surface, hover, fill.colour) || ratio(fill.colour, over.colour) < 1.1 { break; }
        if let Some(ink) = ink_walk(scale, mode, contrast, &[fill.colour, over.colour]) {
            solution = Some((fill, over, ink, false));
            break;
        }
    }
    if solution.is_none() && contrast == Contrast::High {
        for index in (0..=2).rev() {
            let fill = Role::at(&scale.accent, index);
            if !fill_floors(surface, hover, fill.colour) { break; }
            if let Some(ink) = ink_walk(scale, mode, contrast, &[fill.colour]) {
                solution = Some((fill, fill, ink, true));
                break;
            }
        }
    }
    let (fill, over, ink, fallback) = solution.ok_or("no selection pair meets fill and ink floors")?;
    let border = (5..11).map(|i| Role::at(&scale.accent, i))
        .find(|border| ratio(surface, border.colour) >= 3.0)
        .ok_or("no selected.border step meets 3:1")?;
    Ok(Selection { fill, hover: over, ink, border,
        hover_border: if fallback { terminal(mode) } else { border }, fallback })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn none_hover_preserves_panel_reference() {
        // #483 eaadb1cd4, CBC 20261207-101519-60763ab9-a1:
        // PANEL_HOVER Mono Light #d4d4d4; Mono Dark #292929.
        // Hover is not one of the four selection-role identity exemptions.
        let doc = crate::parse_design_source(crate::SourceIdentity::new("panel-reference"), crate::EMBEDDED_DEFAULT_SOURCE).unwrap();
        let mut failures = Vec::new();
        for (mode, reference) in [(Mode::Light, [212,212,212,255]), (Mode::Dark, [41,41,41,255])] {
            let crate::DesignCompileResult::Success(compiled) = crate::compile_design(&doc,
                crate::DesignContext { scheme: crate::Scheme::Mono, mode, ..Default::default() }) else { panic!("compile"); };
            let scale = Scale::authored(&compiled.candidate.dictionary().colours).tinted(0.0);
            let hover = scale.neutral[1].to_srgba8();
            if hover != reference { failures.push(format!("Mono {mode:?}: pinned neutral 100 = {hover:?}, #483 hover = {reference:?}")); }
            // Strength none must retain that hover, since only the selection
            // roles are exempt. Check the paired solve against it as well.
            let s = f64::from(reference[0]) / 255.0;
            let channel = if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) };
            let fixed_hover = LinearRgba { red: channel, green: channel, blue: channel, alpha: 1.0 };
            if let Err(error) = selection(&scale, mode, Contrast::Normal, fixed_hover) {
                failures.push(format!("Mono {mode:?} Normal strength=0 with required #483 hover: {error}"));
            }
        }
        assert!(failures.is_empty(), "none pixel identity contradicts hover = neutral 100:\n{}", failures.join("\n"));
    }
    #[test]
    fn selection_floor_table() {
        let doc = crate::parse_design_source(crate::SourceIdentity::new("selection-floor"), crate::EMBEDDED_DEFAULT_SOURCE).unwrap();
        let mut failures = Vec::new();
        for scheme in [crate::Scheme::Ocean, crate::Scheme::Crimson, crate::Scheme::Stone,
            crate::Scheme::Forest, crate::Scheme::Sunset, crate::Scheme::Mono] {
            for mode in [Mode::Light, Mode::Dark] {
                let crate::DesignCompileResult::Success(compiled) = crate::compile_design(&doc,
                    crate::DesignContext { scheme, mode, ..Default::default() }) else { panic!("compile"); };
                let authored = Scale::authored(&compiled.candidate.dictionary().colours);
                for strength in crate::scale::STRENGTHS {
                    let scale = authored.tinted(strength);
                    for contrast in [Contrast::Normal, Contrast::High] {
                        match selection(&scale, mode, contrast, scale.neutral[1]) {
                            Ok(s) => {
                                let fill = ratio(scale.neutral[0], s.fill.colour);
                                let hover = ratio(scale.neutral[1], s.fill.colour);
                                let delta = ratio(s.fill.colour, s.hover.colour);
                                let ink = ratio(s.ink.colour, s.fill.colour).min(ratio(s.ink.colour, s.hover.colour));
                                let border = ratio(scale.neutral[0], s.border.colour);
                                assert!(fill >= 1.2 && hover >= 1.1 && border >= 3.0);
                                assert!(ink >= if contrast == Contrast::High { 7.0 } else { 4.5 });
                                assert!(delta >= 1.1 || (s.fallback && contrast == Contrast::High));
                                assert_eq!(s.hover_border.colour, if s.fallback { terminal(mode).colour } else { s.border.colour });
                                println!("SELECTION_FLOOR {scheme:?} {mode:?} {contrast:?} strength={strength} selected={:?} selected.hover={:?} selected.ink={:?} selected.border={:?} surface={fill:.6} hover={hover:.6} delta={delta:.6} ink={ink:.6} border={border:.6} fallback={} near_floor={}",s.fill.step,s.hover.step,s.ink.step,s.border.step,s.fallback,fill <= 1.26 || hover <= 1.155 || (!s.fallback && delta <= 1.155));
                            }
                            Err(error) => {
                                let candidates: Vec<_> = (0..=2).rev().map(|i| (STEPS[i], ratio(scale.neutral[0],scale.accent[i]), ratio(scale.neutral[1],scale.accent[i]),ratio(scale.accent[i],scale.accent[i+1]))).collect();
                                failures.push(format!("{scheme:?} {mode:?} {contrast:?} strength={strength}: {error}; candidates(step,surface,hover,delta)={candidates:?}"));
                            }
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "selection solve failed:\n{}", failures.join("\n"));
    }
}
