// SPDX-License-Identifier: MIT OR Apache-2.0
//! Scale roles and the paired selection solve (Fable, 2026-12-07).
use crate::scale::{STEPS, Scale};
use crate::{Contrast, LinearRgba, Mode, contrast_ratio};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Role {
    pub colour: LinearRgba,
    /// None denotes the explicit high-contrast black/white terminal.
    pub step: Option<u16>,
}

impl Role {
    fn at(ramp: &[LinearRgba; 11], index: usize) -> Self {
        Self {
            colour: ramp[index],
            step: Some(STEPS[index]),
        }
    }
}

/// Contrast on composited, quantised output. All scale steps are opaque.
pub fn ratio(a: LinearRgba, b: LinearRgba) -> f64 {
    contrast_ratio(a.rendered(), b.rendered())
}

fn terminal(mode: Mode) -> Role {
    Role {
        colour: if mode == Mode::Dark {
            LinearRgba::WHITE
        } else {
            LinearRgba::BLACK
        },
        step: None,
    }
}

fn ink_walk(scale: &Scale, mode: Mode, contrast: Contrast, fills: &[LinearRgba]) -> Option<Role> {
    let floor = if contrast == Contrast::High { 7.0 } else { 4.5 };
    (5..11)
        .map(|i| Role::at(&scale.accent, i))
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
    pub relation: &'static str,
}

fn fill_floors(surface: LinearRgba, selected: LinearRgba) -> bool {
    ratio(surface, selected) >= 1.2
}

pub fn from_bytes(bytes: [u8; 4]) -> LinearRgba {
    let decode = |b: u8| {
        let s = f64::from(b) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    LinearRgba {
        red: decode(bytes[0]),
        green: decode(bytes[1]),
        blue: decode(bytes[2]),
        alpha: f64::from(bytes[3]) / 255.0,
    }
}

/// The shipped gamma-space, sRGB8 interpolation. Policy belongs here, not
/// in a paint adapter. Keep f32 arithmetic and quantisation order unchanged.
pub fn gamma(a: LinearRgba, b: LinearRgba, t: f32) -> LinearRgba {
    let (a, b) = (a.to_srgba8(), b.to_srgba8());
    from_bytes(std::array::from_fn(|i| {
        ((1.0 - t) * f32::from(a[i]) + t * f32::from(b[i])).round() as u8
    }))
}

/// Pinned #483 hover, including the 1.25:1 visibility floor.
pub fn hover(surface: LinearRgba, ink: LinearRgba) -> LinearRgba {
    (0..=100)
        .map(|i| gamma(surface, ink, 0.16 + i as f32 / 1000.0))
        .find(|fill| ratio(surface, *fill) >= 1.25)
        .unwrap_or_else(|| gamma(surface, ink, 0.16))
}

/// The four selection roles are solved together; the border is independent
/// and is never allowed to soften with the fill. No normal-contrast fallback.
pub fn selection(
    scale: &Scale,
    mode: Mode,
    contrast: Contrast,
    hover: LinearRgba,
) -> Result<Selection, &'static str> {
    let surface = scale.neutral[0];
    let mut solution = None;
    for index in (0..=2).rev() {
        let fill = Role::at(&scale.accent, index);
        let over = Role::at(&scale.accent, index + 1);
        if !fill_floors(surface, fill.colour)
            || ratio(fill.colour, over.colour) < 1.1
            || ratio(surface, over.colour) <= ratio(surface, fill.colour)
        {
            break;
        }
        if let Some(ink) = ink_walk(scale, mode, contrast, &[fill.colour, over.colour]) {
            solution = Some((fill, over, ink, false));
            break;
        }
    }
    if solution.is_none() && contrast == Contrast::High {
        for index in (0..=2).rev() {
            let fill = Role::at(&scale.accent, index);
            if !fill_floors(surface, fill.colour) {
                break;
            }
            if let Some(ink) = ink_walk(scale, mode, contrast, &[fill.colour]) {
                solution = Some((fill, fill, ink, true));
                break;
            }
        }
    }
    let (fill, over, ink, fallback) =
        solution.ok_or("no selection pair meets fill and ink floors")?;
    let border = (5..11)
        .map(|i| Role::at(&scale.accent, i))
        .find(|border| ratio(surface, border.colour) >= 3.0 && ratio(hover, border.colour) >= 3.0)
        .ok_or("no selected.border step meets 3:1 against surface and hover")?;
    let relation = if ratio(hover, fill.colour) < 1.1 {
        "border-only"
    } else if ratio(surface, fill.colour) > ratio(surface, hover) {
        "outranks"
    } else {
        "differs"
    };
    Ok(Selection {
        fill,
        hover: over,
        ink,
        border,
        hover_border: if fallback { terminal(mode) } else { border },
        fallback,
        relation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pinned_non_selection_border_meets_normal_floor() {
        // panel.border in #483 is the dictionary's non-text border. It is
        // covered by pixel identity (only the four selection roles differ).
        let doc = crate::parse_design_source(
            crate::SourceIdentity::new("panel-border-reference"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        let mut failures = Vec::new();
        for scheme in [
            crate::Scheme::Ocean,
            crate::Scheme::Crimson,
            crate::Scheme::Stone,
            crate::Scheme::Forest,
            crate::Scheme::Sunset,
            crate::Scheme::Mono,
        ] {
            for mode in [Mode::Light, Mode::Dark] {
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
                let (_, surface, _) = crate::surface::shared(colours, mode);
                let border = colours.non_text["border"].value;
                let measured = ratio(surface, border);
                println!(
                    "PINNED_BORDER {scheme:?} {mode:?} surface={:?} border={:?} ratio={measured:.6} floor=1.3",
                    surface.to_srgba8(),
                    border.to_srgba8()
                );
                if measured < 1.3 {
                    failures.push(format!("{scheme:?} {mode:?}: {measured:.6}:1"));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "strength-none border pixels cannot also meet the plan floor:\n{}",
            failures.join("\n")
        );
    }
    #[test]
    fn selection_floor_table() {
        let doc = crate::parse_design_source(
            crate::SourceIdentity::new("selection-floor"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        let mut failures = Vec::new();
        for scheme in [
            crate::Scheme::Ocean,
            crate::Scheme::Crimson,
            crate::Scheme::Stone,
            crate::Scheme::Forest,
            crate::Scheme::Sunset,
            crate::Scheme::Mono,
        ] {
            for mode in [Mode::Light, Mode::Dark] {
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
                let authored = Scale::authored(&compiled.candidate.dictionary().colours);
                for strength in crate::scale::STRENGTHS {
                    let scale = authored.tinted(strength);
                    let fixed_hover = hover(scale.neutral[0], scale.neutral[10]);
                    for contrast in [Contrast::Normal, Contrast::High] {
                        match selection(&scale, mode, contrast, fixed_hover) {
                            Ok(s) => {
                                let fill = ratio(scale.neutral[0], s.fill.colour);
                                let hover = ratio(fixed_hover, s.fill.colour);
                                let delta = ratio(s.fill.colour, s.hover.colour);
                                let ink = ratio(s.ink.colour, s.fill.colour)
                                    .min(ratio(s.ink.colour, s.hover.colour));
                                let border = ratio(scale.neutral[0], s.border.colour);
                                assert!(
                                    fill >= 1.2
                                        && border >= 3.0
                                        && ratio(fixed_hover, s.border.colour) >= 3.0
                                );
                                assert!(
                                    ["outranks", "differs", "border-only"].contains(&s.relation)
                                );
                                assert!(ink >= if contrast == Contrast::High { 7.0 } else { 4.5 });
                                assert!(delta >= 1.1 || (s.fallback && contrast == Contrast::High));
                                assert_eq!(
                                    s.hover_border.colour,
                                    if s.fallback {
                                        terminal(mode).colour
                                    } else {
                                        s.border.colour
                                    }
                                );
                                println!(
                                    "SELECTION_FLOOR {scheme:?} {mode:?} {contrast:?} strength={strength} selected={:?} selected.hover={:?} selected.ink={:?} selected.border={:?} surface={fill:.6} hover={hover:.6} delta={delta:.6} ink={ink:.6} border={border:.6} fallback={} relation={} border_hover={:.6} near_floor={}",
                                    s.fill.step,
                                    s.hover.step,
                                    s.ink.step,
                                    s.border.step,
                                    s.fallback,
                                    s.relation,
                                    ratio(fixed_hover, s.border.colour),
                                    fill <= 1.26 || (!s.fallback && delta <= 1.155)
                                );
                            }
                            Err(error) => {
                                let candidates: Vec<_> = (0..=2)
                                    .rev()
                                    .map(|i| {
                                        (
                                            STEPS[i],
                                            ratio(scale.neutral[0], scale.accent[i]),
                                            ratio(fixed_hover, scale.accent[i]),
                                            ratio(scale.accent[i], scale.accent[i + 1]),
                                        )
                                    })
                                    .collect();
                                failures.push(format!("{scheme:?} {mode:?} {contrast:?} strength={strength}: {error}; candidates(step,surface,hover,delta)={candidates:?}"));
                            }
                        }
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "selection solve failed:\n{}",
            failures.join("\n")
        );
    }
}
