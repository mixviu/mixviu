// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared text hues, scale roles and the paired selection solve.
//! The fixed text hue table defines danger, warning and success, including
//! Mono. Status roles project those hues onto their own multi-surface floors.
use crate::scale::{STEPS, Scale};
use crate::{Contrast, LinearRgba, Mode, contrast_ratio};
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[cfg(test)]
#[path = "roles_contrast_tests.rs"]
mod contrast_tests;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Role {
    pub colour: LinearRgba,
    /// None denotes a value solved outside the eleven-step ramps.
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

/// A read-side requirement, measured on the quantised colours we draw.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairKind {
    Contrast,
    LightnessDelta,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct ContrastPair {
    pub foreground: &'static str,
    pub background: &'static str,
    pub floor: f64,
    pub high_floor: f64,
    pub kind: PairKind,
}

impl ContrastPair {
    pub const fn contrast(
        foreground: &'static str,
        background: &'static str,
        floor: f64,
        high_floor: f64,
    ) -> Self {
        Self {
            foreground,
            background,
            floor,
            high_floor,
            kind: PairKind::Contrast,
        }
    }

    pub const fn delta(foreground: &'static str, background: &'static str, floor: f64) -> Self {
        Self {
            foreground,
            background,
            floor,
            high_floor: floor,
            kind: PairKind::LightnessDelta,
        }
    }

    pub fn floor_at(self, contrast: Contrast) -> f64 {
        if contrast == Contrast::High {
            self.high_floor
        } else {
            self.floor
        }
    }

    pub fn measure(self, foreground: LinearRgba, background: LinearRgba) -> f64 {
        match self.kind {
            PairKind::Contrast => ratio(foreground, background),
            PairKind::LightnessDelta => {
                use crate::colour_model::derivation::linear_srgb_to_oklch;
                (linear_srgb_to_oklch(foreground.rendered()).0
                    - linear_srgb_to_oklch(background.rendered()).0)
                    .abs()
            }
        }
    }
}

/// Shared by the repair pass, desktop floor tests and Colours inspector.
/// Fill steps use two OKLCH L
/// points (0..1), not a WCAG ratio near black. S7 round 3 status inks are
/// checked on surface and hover; muted hover has its own repaired role.
pub const PAIRS: &[ContrastPair] = &[
    ContrastPair::contrast("ink", "surface", 7.0, 7.0),
    ContrastPair::contrast("ink.muted", "surface", 4.5, 7.0),
    ContrastPair::contrast("ink.faint", "surface", 4.5, 4.5),
    ContrastPair::contrast("border.strong", "surface", 3.0, 3.0),
    ContrastPair::contrast("hover.ink.muted", "hover", 4.5, 4.5),
    ContrastPair::contrast("selected.ink", "selected", 4.5, 7.0),
    ContrastPair::contrast("danger", "surface", 4.5, 7.0),
    ContrastPair::contrast("danger", "hover", 4.5, 7.0),
    ContrastPair::contrast("danger.mark", "surface", 3.0, 3.0),
    ContrastPair::contrast("warning", "surface", 4.5, 7.0),
    ContrastPair::contrast("warning", "hover", 4.5, 7.0),
    ContrastPair::contrast("success", "surface", 4.5, 7.0),
    ContrastPair::contrast("success", "hover", 4.5, 7.0),
    ContrastPair::contrast("accent", "surface", 3.0, 3.0),
    ContrastPair::contrast("accent.hover", "surface", 3.0, 3.0),
    ContrastPair::contrast("focus", "surface", 3.0, 3.0),
    ContrastPair::contrast("accent.ink", "surface", 4.5, 7.0),
    ContrastPair::contrast("accent.ink", "hover", 4.5, 7.0),
    ContrastPair::contrast("link", "surface", 4.5, 7.0),
    ContrastPair::contrast("link", "hover", 4.5, 7.0),
    ContrastPair::contrast("on.accent", "accent", 4.5, 4.5),
    ContrastPair::contrast("icon", "surface", 4.5, 7.0),
    ContrastPair::contrast("icon", "hover", 3.0, 3.0),
    ContrastPair::contrast("highlight.ink", "highlight", 4.5, 7.0),
    // Muted menu ink owes the same floor as other readable muted text.
    ContrastPair::contrast("ink.muted", "highlight", 4.5, 4.5),
    ContrastPair::contrast("ink", "control", 4.5, 7.0),
    ContrastPair::delta("hover", "surface", 0.02),
    ContrastPair::delta("raised", "surface", 0.02),
    ContrastPair::delta("selected", "surface", 0.02),
];

#[path = "roles_detail.rs"]
mod detail;
pub use detail::{PairResult, PaletteDetail, RoleDetail};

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
pub struct SelectionDiagnostic {
    pub code: &'static str,
    pub mode: Mode,
    pub contrast: Contrast,
    pub surface_fill_ratio: f64,
    pub hover_step_ratio: f64,
    pub ink_ratio: f64,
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
    /// Only custom sources without a style family may miss selection floors.
    pub diagnostic: Option<SelectionDiagnostic>,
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

pub(crate) fn mul_byte(channel: u8, alpha: u8) -> u8 {
    ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8
}

pub(crate) fn premultiplied(colour: LinearRgba) -> [u8; 4] {
    let [r, g, b, a] = colour.to_srgba8();
    [mul_byte(r, a), mul_byte(g, a), mul_byte(b, a), a]
}

/// Composite a premultiplied sRGBA8 colour onto an opaque backdrop.
pub(crate) fn over_opaque(top: [u8; 4], bottom: LinearRgba) -> LinearRgba {
    let bg = bottom.to_srgba8();
    let channel = |i: usize| top[i].saturating_add(mul_byte(bg[i], 255 - top[3]));
    from_bytes([channel(0), channel(1), channel(2), 255])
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

/// Pinned pair-control pressed maths. Unlike ecolor's gamma lerp this
/// renderer uses x + (y - x) * t; preserve its inputs and rounding too.
pub fn pressed(d: &crate::ResolvedDictionary) -> LinearRgba {
    let pair = &d.colours.pairs["secondary"];
    let a = pair.rendered_surface.to_srgba8();
    let b = pair.rendered_foreground.to_srgba8();
    let t = d.style.map_or(0.16, |s| s.pair_active_mix) as f32;
    from_bytes(std::array::from_fn(|i| {
        (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round() as u8
    }))
}

fn fixed(colour: LinearRgba) -> Role {
    Role { colour, step: None }
}

/// Frozen #483 pixels for the gallery's before/after swatches. This is a
/// reference projection, never a second source of live scene colours.
pub fn shipped_panel(
    d: &crate::ResolvedDictionary,
    mode: Mode,
    accent: LinearRgba,
) -> BTreeMap<&'static str, LinearRgba> {
    let (_, bg, fg) = crate::surface::shared(&d.colours, mode);
    let over = hover(bg, fg);
    let raised = gamma(bg, fg, 0.06);
    let soft = gamma(bg, accent, 0.12);
    let surfaces = [bg, raised, over, soft];
    let status = |source| {
        (0..=100)
            .map(|i| gamma(source, fg, i as f32 / 100.0))
            .find(|c| surfaces.iter().all(|bg| ratio(*c, *bg) >= 4.5))
            .unwrap_or(fg)
    };
    let muted = [0.25, 0.2, 0.15, 0.1, 0.05]
        .into_iter()
        .map(|t| gamma(fg, bg, t))
        .find(|c| surfaces.iter().all(|bg| ratio(*c, *bg) >= 4.5))
        .unwrap_or(fg);
    let mut selected = None;
    'tint: for step in if mode == Mode::Light { 200 } else { 350 }..=1000 {
        for adjustment in 0..=100 {
            let candidate = gamma(accent, fg, adjustment as f32 / 100.0);
            let tint = step as f32 / 1000.0;
            let fill = gamma(bg, candidate, tint);
            if ratio(bg, fill) >= 1.2
                && ratio(bg, fill) > ratio(bg, over)
                && ratio(over, fill) >= 1.1
            {
                let initial = gamma(bg, candidate, (tint + 0.04).min(1.0));
                let hover = (0..=100)
                    .map(|i| gamma(initial, fg, i as f32 / 100.0))
                    .find(|c| ratio(bg, *c) > ratio(bg, fill))
                    .unwrap_or(fg);
                selected = Some((fill, hover));
                break 'tint;
            }
        }
    }
    let (fill, selected_hover) = selected.expect("shipped selection search reaches ink");
    let selected_ink = (0..=100)
        .map(|i| gamma(accent, fg, i as f32 / 100.0))
        .find(|c| {
            [fill, selected_hover]
                .iter()
                .all(|bg| ratio(*c, *bg) >= 4.5)
        })
        .unwrap_or(fg);
    let mut values = BTreeMap::from([
        ("background", bg),
        ("foreground", fg),
        ("muted", muted),
        ("border", d.colours.non_text["border"].value),
        ("accent", status(accent)),
        ("link", status(accent)),
        ("selected", fill),
        ("selected-hover", selected_hover),
        ("selected-foreground", selected_ink),
        (
            "selected-border",
            LinearRgba {
                alpha: 0.0,
                ..LinearRgba::BLACK
            },
        ),
    ]);
    for name in ["danger", "warning", "success"] {
        let source = if name == "success" {
            d.colours.primitives["status.success"]
        } else {
            d.chrome
                .as_ref()
                .and_then(|c| c.get(name))
                .unwrap_or(if name == "danger" {
                    d.colours.pairs["destructive"].rendered_surface
                } else {
                    fg
                })
        };
        values.insert(name, status(source));
    }
    values
}

fn walk(
    ramp: &[LinearRgba; 11],
    start: usize,
    backgrounds: &[LinearRgba],
    floor: f64,
    end: Option<Role>,
) -> Result<Role, &'static str> {
    (start..11)
        .map(|i| Role::at(ramp, i))
        .chain(end)
        .find(|r| backgrounds.iter().all(|bg| ratio(r.colour, *bg) >= floor))
        .or_else(|| {
            let colour = ensure_contrast(ramp[start], backgrounds, floor);
            backgrounds
                .iter()
                .all(|bg| ratio(colour, *bg) >= floor)
                .then(|| fixed(colour))
        })
        .ok_or("role exhausted its ramp before meeting its floor")
}

/// Safety net after the authored ramp is exhausted. Preserve OKLCH hue and
/// chroma subject to gamut mapping, measuring every candidate as drawn bytes.
/// Adapted from craft-libs; see provenance/craft-contrast.md.
// Adapted from craft-libs crates/theme/src/contrast.rs @2d21b372f
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
fn ensure_contrast(source: LinearRgba, backgrounds: &[LinearRgba], floor: f64) -> LinearRgba {
    repair_lightness(source, |colour| {
        backgrounds
            .iter()
            .map(|bg| ratio(colour, *bg) / floor)
            .fold(f64::INFINITY, f64::min)
    })
}

/// Normalised score: every required floor passes at one or above.
pub(crate) fn repair_lightness(
    source: LinearRgba,
    score: impl Fn(LinearRgba) -> f64,
) -> LinearRgba {
    repair_lightness_at_alpha(source, 1.0, score)
}

fn repair_lightness_at_alpha(
    source: LinearRgba,
    alpha: f64,
    score: impl Fn(LinearRgba) -> f64,
) -> LinearRgba {
    use crate::colour_model::derivation::{linear_srgb_to_oklch, oklch_to_linear_srgb};
    if score(source) >= 1.0 {
        return source;
    }
    let (lightness, chroma, hue) = linear_srgb_to_oklch(source);
    let at = |l| oklch_to_linear_srgb(l, chroma, hue, alpha).expect("finite ramp colour");
    let mut best: Option<(f64, LinearRgba)> = None;
    for target in [0.0, 1.0] {
        // Keep a passing endpoint despite sRGB8 quantisation at the boundary.
        let (mut failing, mut passing) = (lightness, target);
        if score(at(target)) < 1.0 {
            // Opposing constraints can leave a legal interior band while
            // both extremes fail. Find a passing bracket before bisection.
            let Some(step) = (1..=256).find(|step| {
                score(at(
                    lightness + (target - lightness) * f64::from(*step) / 256.0
                )) >= 1.0
            }) else {
                continue;
            };
            failing = lightness + (target - lightness) * f64::from(step - 1) / 256.0;
            passing = lightness + (target - lightness) * f64::from(step) / 256.0;
        }
        for _ in 0..40 {
            let mid = (failing + passing) * 0.5;
            if score(at(mid)) >= 1.0 {
                passing = mid;
            } else {
                failing = mid;
            }
        }
        let distance = (passing - lightness).abs();
        if best.is_none_or(|(old_distance, _)| distance < old_distance) {
            best = Some((distance, at(passing)));
        }
    }
    best.map(|(_, colour)| colour).unwrap_or_else(|| {
        let white = LinearRgba {
            alpha,
            ..LinearRgba::WHITE
        };
        let black = LinearRgba {
            alpha,
            ..LinearRgba::BLACK
        };
        if score(white) >= score(black) {
            white
        } else {
            black
        }
    })
}

type Measure<'a> = dyn Fn(&ContrastPair, &dyn Fn(&str) -> LinearRgba) -> f64 + 'a;

/// What one run of the floor pass covers. The compiler runs it over [`PAIRS`]
/// with every role free to move; [`crate::tuned`] runs the same pass over the
/// colours a follower draws, moving only the tuned ones.
pub(crate) struct Repair<'a> {
    pub pairs: &'a [ContrastPair],
    pub measure: &'a Measure<'a>,
    /// A movable backdrop can affect a pair without being one of its ends.
    pub backdrop: &'a dyn Fn(&ContrastPair, &str, LinearRgba) -> bool,
    pub movable: &'a dyn Fn(&str) -> bool,
    /// Keep a foreground move only when it meets all its floors. Without it
    /// the closest miss is kept for the fill pass to finish.
    pub passing_only: bool,
}

/// Complete post-walk floor pass.
/// Group all constraints for a foreground so one fix honours every background.
fn repair_pairs(
    values: &mut BTreeMap<&'static str, Role>,
    contrast: Contrast,
) -> Result<(), &'static str> {
    Repair {
        pairs: PAIRS,
        measure: &|pair, colour| pair.measure(colour(pair.foreground), colour(pair.background)),
        backdrop: &|_, _, _| false,
        movable: &|_| true,
        passing_only: false,
    }
    .run(values, contrast)
}

impl Repair<'_> {
    pub(crate) fn run(
        &self,
        values: &mut BTreeMap<&'static str, Role>,
        contrast: Contrast,
    ) -> Result<(), &'static str> {
        let Self {
            pairs,
            measure,
            backdrop,
            movable,
            passing_only,
        } = *self;
        let lightness = |source: LinearRgba, score: &dyn Fn(LinearRgba) -> f64| {
            if passing_only && source.alpha < 1.0 {
                let repaired = repair_lightness_at_alpha(source, source.alpha, score);
                if score(repaired) >= 1.0 {
                    return repaired;
                }
            }
            repair_lightness(source, score)
        };
        let mut seen = std::collections::BTreeSet::new();
        for pair in pairs {
            if !seen.insert(pair.foreground) || !movable(pair.foreground) {
                continue;
            }
            let requirements: Vec<_> = pairs
                .iter()
                .filter(|p| p.foreground == pair.foreground)
                .collect();
            let source = values[pair.foreground].colour;
            let score = |colour| {
                let candidate = |name: &str| {
                    if name == pair.foreground {
                        colour
                    } else {
                        values[name].colour
                    }
                };
                requirements
                    .iter()
                    .map(|p| measure(p, &candidate) / p.floor_at(contrast))
                    .fold(f64::INFINITY, f64::min)
            };
            let repaired = lightness(source, &score);
            if repaired != source && (!passing_only || score(repaired) >= 1.0) {
                values.insert(pair.foreground, fixed(repaired));
            }
        }
        // Some fills cannot support the requested ink floor even at black/white.
        // Move that fill only after foreground repair, checking every incoming
        // and outgoing requirement so a later repair cannot undo a passing pair.
        for _ in 0..pairs.len() {
            let mut changed = false;
            for pair in pairs {
                if measure(pair, &|name| values[name].colour) >= pair.floor_at(contrast) {
                    continue;
                }
                for name in [pair.background, pair.foreground] {
                    if !movable(name) {
                        continue;
                    }
                    let source = values[name].colour;
                    let current = |key: &str| values[key].colour;
                    let requirements: Vec<_> = pairs
                        .iter()
                        .filter_map(|p| {
                            let floor = p.floor_at(contrast);
                            if p.foreground == name || p.background == name {
                                Some((p, floor))
                            } else if backdrop(p, name, current(p.background)) {
                                // A backdrop move must preserve passing rows and
                                // must not worsen a child that already fails.
                                let minimum = floor.min(measure(p, &current));
                                (minimum > 0.0).then_some((p, minimum))
                            } else {
                                None
                            }
                        })
                        .collect();
                    let score = |colour| {
                        let candidate = |key: &str| {
                            if key == name {
                                colour
                            } else {
                                values[key].colour
                            }
                        };
                        requirements
                            .iter()
                            .map(|(pair, minimum)| measure(pair, &candidate) / minimum)
                            .fold(f64::INFINITY, f64::min)
                    };
                    let repaired = lightness(source, &score);
                    if score(repaired) >= 1.0 && repaired != source {
                        values.insert(name, fixed(repaired));
                        changed = true;
                        break;
                    }
                }
            }
            if pairs
                .iter()
                .all(|p| measure(p, &|name| values[name].colour) >= p.floor_at(contrast))
            {
                return Ok(());
            }
            if !changed {
                break;
            }
        }
        Err("role pair repair cannot meet every floor")
    }
}

/// The complete S2 projection. Shipped normal-contrast panel values that
/// already pass retain their arithmetic; r6 authorises failed roles to walk.
/// Hover and pressed always keep their original ink input, even in high
/// contrast: repairing body ink must not change these transient fills.
#[derive(Clone, Debug)]
pub struct Roles {
    pub tint_controls: crate::role_tint::Controls,
    pub tint_held: std::collections::BTreeSet<&'static str>,
    pub scale: Scale,
    pub values: BTreeMap<&'static str, Role>,
    pub selection: Selection,
    control_selection: OnceLock<ControlSelection>,
    /// Status projections whose shared-hue ramp could not clear all surfaces.
    pub status_fallbacks: Vec<&'static str>,
}

/// A persistent control highlight: the selected fill, kept wherever it stands
/// clear of the page, with the stronger of black and white as its ink.
#[derive(Clone, Copy, Debug)]
pub struct ControlSelection {
    pub fill: LinearRgba,
    pub hover: LinearRgba,
    pub ink: LinearRgba,
}

impl ControlSelection {
    /// The fill's contrast with the page. A dark page leaves no room for this
    /// step below it, so its highlight is always the lighter one: a darker fill
    /// disappears on a dimmed monitor.
    pub const STEP: f64 = 1.8;
    pub const INK: f64 = 7.0;

    /// Keep the highlight when its label already matches the neighbouring
    /// labels. Otherwise solve from the same hue with their contrast floor.
    pub fn beside(self, ink: LinearRgba, surface: LinearRgba) -> Self {
        let floor = Self::INK.max(ratio(ink, surface));
        if ratio(self.ink, self.fill) >= floor && ratio(self.fill, surface) >= Self::STEP {
            self
        } else {
            Self::new(self.fill, surface, floor)
        }
    }

    fn new(seed: LinearRgba, surface: LinearRgba, floor: f64) -> Self {
        let score = |fill, ink| (ratio(fill, surface) / Self::STEP).min(ratio(fill, ink) / floor);
        let (fill, ink, pole) = [
            (LinearRgba::BLACK, LinearRgba::WHITE),
            (LinearRgba::WHITE, LinearRgba::BLACK),
        ]
        .map(|(ink, pole)| {
            let fill = repair_lightness(seed, |fill| score(fill, ink));
            (fill, ink, pole)
        })
        .into_iter()
        .filter(|(fill, ink, _)| score(*fill, *ink) >= 1.0)
        .min_by(|(a, ..), (b, ..)| ratio(seed, *a).total_cmp(&ratio(seed, *b)))
        .unwrap_or_else(|| {
            if ratio(surface, LinearRgba::WHITE) > ratio(surface, LinearRgba::BLACK) {
                (LinearRgba::WHITE, LinearRgba::BLACK, LinearRgba::WHITE)
            } else {
                (LinearRgba::BLACK, LinearRgba::WHITE, LinearRgba::BLACK)
            }
        });
        Self {
            fill,
            hover: gamma(fill, pole, 0.04),
            ink,
        }
    }
}

impl Roles {
    pub fn resolve(
        d: &crate::ResolvedDictionary,
        mode: Mode,
        contrast: Contrast,
        strength: f64,
        accent: LinearRgba,
    ) -> Result<Self, &'static str> {
        Self::resolve_with_override(d, mode, contrast, strength, accent, None)
    }

    pub fn resolve_with_override(
        d: &crate::ResolvedDictionary,
        mode: Mode,
        contrast: Contrast,
        strength: f64,
        accent: LinearRgba,
        override_accent: Option<LinearRgba>,
    ) -> Result<Self, &'static str> {
        let (_, shared_surface, shared_ink) = crate::surface::shared(&d.colours, mode);
        let authored = Scale::authored(&d.colours).with_shared_surface(shared_surface, shared_ink);
        // S6 has already applied the measured family tint through the retained
        // derivation. Solve its roles without adding S2's tint a second time.
        let projected = crate::desktop_tint::is_projected(d);
        let chrome = if projected {
            Some(
                d.chrome
                    .as_ref()
                    .ok_or("desktop projection omitted chrome")?,
            )
        } else {
            None
        };
        let chrome_colour = |name| {
            chrome
                .and_then(|c| c.get(name))
                .ok_or("desktop projection omitted a retained chrome role")
        };
        let strength = if projected { 0.0 } else { strength };
        let scale = override_accent
            .map_or_else(|| authored.clone(), |a| authored.clone().with_accent(a))
            .tinted(strength);
        let surface = scale.neutral[0];
        let original_ink = scale.neutral[10].rendered();
        let high = contrast == Contrast::High;
        let ink = if high {
            terminal(mode)
        } else {
            walk(&scale.neutral, 10, &[surface], 7.0, None)?
        };
        let over = if projected {
            chrome_colour("hover")?
        } else {
            hover(surface, original_ink)
        };
        let pressed = if projected {
            chrome_colour("pressed")?
        } else {
            pressed(d)
        };
        let raised = gamma(surface, original_ink, 0.06);
        let soft = gamma(surface, accent, 0.12);
        let surfaces = [surface, raised, over, soft];
        let status = |source| {
            (0..=100)
                .map(|i| gamma(source, original_ink, i as f32 / 100.0))
                .find(|c| surfaces.iter().all(|bg| ratio(*c, *bg) >= 4.5))
                .unwrap_or(original_ink)
        };
        let old_muted = [0.25, 0.2, 0.15, 0.1, 0.05]
            .into_iter()
            .map(|t| gamma(original_ink, surface, t))
            .find(|c| surfaces.iter().all(|bg| ratio(*c, *bg) >= 4.5))
            .unwrap_or(original_ink);
        let repair =
            |old: LinearRgba, ramp: &[LinearRgba; 11], start, bgs: &[LinearRgba], floor, end| {
                if bgs.iter().all(|bg| ratio(old, *bg) >= floor) {
                    Ok(fixed(old))
                } else {
                    walk(ramp, start, bgs, floor, end)
                }
            };
        let muted = if projected {
            let retained = chrome_colour("text_dim")?;
            // Body ink is the ceiling, including the Crimson light case
            // where the retained dim colour is darker than body ink.
            fixed(if ratio(retained, surface) > ratio(ink.colour, surface) {
                ink.colour
            } else {
                retained
            })
        } else {
            repair(
                old_muted,
                &scale.neutral,
                7,
                &[surface],
                if high { 7.0 } else { 4.5 },
                high.then(|| terminal(mode)),
            )?
        };
        // Muted row text keeps its resting colour until the hover surface
        // needs more contrast. Use the same quantised gamma walk as status.
        let hover_muted = if ratio(muted.colour, over) >= 4.5 {
            muted
        } else {
            fixed(
                (0..=100)
                    .map(|step| gamma(muted.colour, ink.colour, step as f32 / 100.0))
                    .find(|colour| ratio(*colour, over) >= 4.5)
                    .ok_or("hover muted ink exhausted before meeting its floor")?,
            )
        };
        let faint = if projected {
            // Match toolkit::style::legible_on's drawn sRGB8 colour: ten
            // gamma-space steps towards the shared body ink, with a 4.5 floor.
            let retained = chrome_colour("text_faint")?;
            fixed(
                (0..=10)
                    .map(|step| gamma(retained, original_ink, step as f32 / 10.0))
                    .find(|colour| ratio(*colour, surface) >= 4.5)
                    .unwrap_or(original_ink),
            )
        } else {
            walk(
                &scale.neutral,
                6,
                &[surface],
                if high { 4.5 } else { 3.0 },
                high.then(|| terminal(mode)),
            )?
        };
        // A coarse S2 ramp can jump past the preserved muted value.
        let faint = if !projected && ratio(faint.colour, surface) > ratio(muted.colour, surface) {
            muted
        } else {
            faint
        };
        let border = if projected {
            fixed(chrome_colour("card_border")?)
        } else {
            walk(
                &scale.neutral,
                3,
                &[surface],
                if high { 3.0 } else { 1.3 },
                None,
            )?
        };
        let strong_border = if projected {
            fixed(chrome_colour("field_border")?)
        } else {
            walk(&scale.neutral, 3, &[surface], 3.0, None)?
        };
        let separator = if projected {
            fixed(chrome_colour("separator")?)
        } else {
            border
        };
        let primary = walk(&scale.accent, 5, &[surface], 3.0, None)?;
        let primary_hover = walk(&scale.accent, 6, &[surface], 3.0, None)?;
        let accent_ink = repair(
            status(accent),
            &scale.accent,
            5,
            &[surface, over, soft],
            if high { 7.0 } else { 4.5 },
            high.then(|| terminal(mode)),
        )?;
        // Link is a new panel alias: its scale step gives it a cue distinct
        // from body ink even where legacy accent ink had collapsed to it.
        let link = walk(
            &scale.accent,
            5,
            &[surface, over, soft],
            if high { 7.0 } else { 4.5 },
            high.then(|| terminal(mode)),
        )?;
        let knockout = if ratio(primary.colour, LinearRgba::BLACK)
            >= ratio(primary.colour, LinearRgba::WHITE)
        {
            fixed(LinearRgba::BLACK)
        } else {
            fixed(LinearRgba::WHITE)
        };
        let selected = selection_with_policy(&scale, mode, contrast, over, d.style.is_none())?;
        // The resting desktop selection is the retained wash on the shared
        // surface. Keep S2's paired hover/ink/border solve for panel states.
        let selected_fill = if projected {
            // Color32 quantises the wash, premultiplies its gamma channels,
            // then blends over the quantised surface. Preserve both rounding
            // steps rather than quantising a floating-point composite once.
            let wash = premultiplied(chrome_colour("row_selected")?);
            fixed(over_opaque(wash, surface))
        } else {
            selected.fill
        };
        // The house selection keeps today's accent-tinted ink wherever it
        // clears the drawn fill. Repair towards the existing solved accent
        // ink, taking the first quantised 1/100 gamma step that passes.
        let selected_ink = if projected {
            let today = chrome_colour("accent_text")?;
            let anchor = selected.ink.colour;
            let floor = if high { 7.0 } else { 4.5 };
            fixed(
                (0..=100)
                    .map(|step| gamma(today, anchor, step as f32 / 100.0))
                    .find(|colour| ratio(*colour, selected_fill.colour) >= floor)
                    .unwrap_or(anchor),
            )
        } else {
            selected.ink
        };
        // Consumer roles retain the house look. Repair icon ink here, once,
        // using the same ten gamma steps the old paint adapters used.
        let icon = if projected {
            let today = chrome_colour("icon")?;
            fixed(
                (0..=10)
                    .map(|step| gamma(today, original_ink, step as f32 / 10.0))
                    .find(|c| ratio(*c, surface) >= if high { 7.0 } else { 4.5 })
                    .unwrap_or(original_ink),
            )
        } else {
            ink
        };
        let highlight = if projected {
            fixed(chrome_colour("menu_highlight")?)
        } else {
            fixed(over)
        };
        let highlight_ink = if projected {
            fixed(chrome_colour("menu_highlight_text")?)
        } else {
            ink
        };
        let highlight_ink =
            if ratio(highlight_ink.colour, highlight.colour) >= if high { 7.0 } else { 4.5 } {
                highlight_ink
            } else {
                terminal(mode)
            };
        let control = fixed(if projected {
            chrome_colour("field")?
        } else {
            d.colours
                .pairs
                .get("secondary")
                .map_or(surface, |p| p.rendered_surface)
        });
        let mut values = BTreeMap::from([
            ("surface", Role::at(&scale.neutral, 0)),
            ("ink", ink),
            ("ink.muted", muted),
            ("hover.ink.muted", hover_muted),
            ("ink.faint", faint),
            ("icon", icon),
            ("highlight", highlight),
            ("highlight.ink", highlight_ink),
            ("control", control),
            ("hover", fixed(over)),
            ("pressed", fixed(pressed)),
            ("raised", fixed(raised)),
            ("border", border),
            ("border.strong", strong_border),
            ("separator", separator),
            ("accent", primary),
            ("accent.hover", primary_hover),
            ("accent.soft", fixed(soft)),
            ("accent.ink", accent_ink),
            ("link", link),
            ("on.accent", knockout),
            ("focus", primary),
            (
                "danger.mark",
                // The pair repair walks lightness only if the fill misses 3:1.
                fixed(if projected {
                    d.colours.primitives[crate::desktop_tint::DANGER_MARK_SEED]
                } else {
                    d.colours.pairs["destructive"].rendered_surface
                }),
            ),
            ("selected", selected_fill),
            ("selected.hover", selected.hover),
            ("selected.ink", selected_ink),
            ("selected.border", selected.border),
            ("selected.hover.border", selected.hover_border),
            (
                "hover.border",
                fixed(LinearRgba {
                    alpha: 0.0,
                    ..LinearRgba::BLACK
                }),
            ),
        ]);
        let status_surfaces = [
            surface,
            raised,
            over,
            soft,
            selected_fill.colour,
            selected.hover.colour,
        ];
        let mut status_fallbacks = Vec::new();
        for (name, hue) in [("danger", 0), ("warning", 2), ("success", 1)] {
            // Keep today's status ink wherever it passes on both shared
            // surfaces. Otherwise take the first quantised 1/100 gamma step
            // towards body ink that meets the text floor (S7 round 3).
            if projected && name != "success" {
                let today = chrome_colour(name)?;
                let floor = if high { 7.0 } else { 4.5 };
                let colour = (0..=100)
                    .map(|step| gamma(today, ink.colour, step as f32 / 100.0))
                    .find(|colour| {
                        [surface, over]
                            .iter()
                            .all(|bg| ratio(*colour, *bg) >= floor)
                    })
                    .ok_or("retained desktop status ink cannot meet both surface floors")?;
                values.insert(name, fixed(colour));
                continue;
            }
            let floor = if high { 7.0 } else { 4.5 };
            let solved = (0..=1000)
                .map(|step| fixed(text_hue_at(hue, mode == Mode::Dark, step).to_linear()))
                .find(|role| {
                    status_surfaces
                        .iter()
                        .all(|bg| ratio(role.colour, *bg) >= floor)
                });
            let role = match solved {
                Some(role) => role,
                None => {
                    status_fallbacks.push(name);
                    if !high {
                        return Err("normal status hue ramp exhausted");
                    }
                    ink
                }
            };
            values.insert(name, role);
        }
        for (name, key) in [
            ("shadow", "chrome.shade.shadow"),
            ("scrim", "chrome.shade.scrim"),
        ] {
            values.insert(
                name,
                fixed(if projected {
                    chrome_colour(name)?
                } else {
                    d.colours.primitives[key]
                }),
            );
        }
        // Tint starts from the readable canonical roles, then the same pair
        // contract checks its result. A tint must not repair an unrelated fill.
        repair_pairs(&mut values, contrast)?;
        let tint_held = match d.role_tint {
            Some(recipe) => recipe.apply(&mut values, contrast)?,
            None => Default::default(),
        };
        repair_pairs(&mut values, contrast)?;
        Ok(Self {
            tint_controls: d.role_tint.map_or(Default::default(), |r| r.controls),
            tint_held,
            scale,
            values,
            selection: selected,
            control_selection: OnceLock::new(),
            status_fallbacks,
        })
    }

    pub fn colour(&self, name: &str) -> Option<LinearRgba> {
        self.values.get(name).map(|r| r.colour)
    }

    /// Resolve the selected control faces when a scene needs them.
    pub fn control_selection(&self) -> ControlSelection {
        *self.control_selection.get_or_init(|| {
            ControlSelection::new(
                self.values["selected"].colour,
                self.values["surface"].colour,
                ControlSelection::INK,
            )
        })
    }

    /// Every native window outline shares the panel edge's border role.
    /// Inactive windows keep one quarter of its sRGB step from the surface.
    pub fn window_outline(&self, focused: bool) -> Option<LinearRgba> {
        let border = self.colour("border")?;
        Some(if focused {
            border
        } else {
            gamma(self.colour("surface")?, border, 0.25)
        })
    }

    /// Renderer vocabulary is a pure lookup; no paint adapter mixes colours.
    pub fn panel(&self, name: &str) -> Option<LinearRgba> {
        match name {
            "selected" => return Some(self.control_selection().fill),
            "selected-hover" => return Some(self.control_selection().hover),
            "selected-foreground" => return Some(self.control_selection().ink),
            _ => {}
        }
        self.colour(match name {
            "background" => "surface",
            "foreground" => "ink",
            "muted" => "ink.muted",
            "faint" => "ink.faint",
            "accent" => "accent.ink",
            "accent-fill" => "accent",
            "accent-hover" => "accent.hover",
            "accent-soft" => "accent.soft",
            "highlight-foreground" => "highlight.ink",
            "selected-border" => "selected.border",
            "selected-hover-border" => "selected.hover.border",
            "hover-border" => "hover.border",
            "on-accent" => "on.accent",
            other => other,
        })
    }
}

/// The four selection roles are solved together; the border is independent
/// and is never allowed to soften with the fill. No normal-contrast fallback.
pub fn selection(
    scale: &Scale,
    mode: Mode,
    contrast: Contrast,
    hover: LinearRgba,
) -> Result<Selection, &'static str> {
    selection_with_policy(scale, mode, contrast, hover, false)
}

fn selection_with_policy(
    scale: &Scale,
    mode: Mode,
    contrast: Contrast,
    hover: LinearRgba,
    custom_source: bool,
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
    // An unauthored base can exhaust all three fill/ink candidates. Repair
    // their lightness continuously before rejecting the selection solve.
    if solution.is_none() {
        let floor = if contrast == Contrast::High { 7.0 } else { 4.5 };
        for ink in [
            terminal(mode),
            terminal(if mode == Mode::Dark {
                Mode::Light
            } else {
                Mode::Dark
            }),
        ] {
            let score = |fill| (ratio(surface, fill) / 1.2).min(ratio(ink.colour, fill) / floor);
            let fill = repair_lightness(scale.accent[2], score);
            if score(fill) < 1.0 {
                continue;
            }
            let over_score = |over| {
                (ratio(fill, over) / 1.1)
                    .min(ratio(ink.colour, over) / floor)
                    .min(ratio(surface, over) / (ratio(surface, fill) + 1e-6))
            };
            let over = repair_lightness(scale.accent[3], over_score);
            if over_score(over) >= 1.0 {
                solution = Some((fixed(fill), fixed(over), ink, false));
                break;
            }
            if contrast == Contrast::High {
                solution = Some((fixed(fill), fixed(fill), ink, true));
                break;
            }
        }
    }
    // Free-form sources are outside the shipped look contract. Retain the
    // existing three candidate pairs, choose the greatest fill separation
    // (then hover separation), and expose the missed floors to the caller.
    // The public strict solve and every source with a style family still fail.
    let mut diagnostic = None;
    if solution.is_none() && custom_source {
        let index = (0..=2)
            .max_by(|a, b| {
                ratio(surface, scale.accent[*a])
                    .total_cmp(&ratio(surface, scale.accent[*b]))
                    .then_with(|| {
                        ratio(scale.accent[*a], scale.accent[*a + 1])
                            .total_cmp(&ratio(scale.accent[*b], scale.accent[*b + 1]))
                    })
            })
            .expect("three selection candidates");
        let fill = Role::at(&scale.accent, index);
        let over = Role::at(&scale.accent, index + 1);
        let ink = terminal(mode);
        diagnostic = Some(SelectionDiagnostic {
            code: "custom-selection-floor-fallback",
            mode,
            contrast,
            surface_fill_ratio: ratio(surface, fill.colour),
            hover_step_ratio: ratio(fill.colour, over.colour),
            ink_ratio: ratio(ink.colour, fill.colour).min(ratio(ink.colour, over.colour)),
        });
        solution = Some((fill, over, ink, true));
    }
    let (fill, over, ink, fallback) =
        solution.ok_or("no selection pair meets fill and ink floors")?;
    let border = (5..11)
        .map(|i| Role::at(&scale.accent, i))
        .find(|border| ratio(surface, border.colour) >= 3.0 && ratio(hover, border.colour) >= 3.0)
        .or_else(|| {
            let colour = ensure_contrast(scale.accent[5], &[surface, hover], 3.0);
            (ratio(surface, colour) >= 3.0 && ratio(hover, colour) >= 3.0).then(|| fixed(colour))
        })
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
        diagnostic,
    })
}

#[cfg(test)]
#[path = "roles_audit.rs"]
mod audit;

#[cfg(test)]
#[path = "roles_house_tests.rs"]
mod house_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_role_meets_its_floor_at_every_offered_strength() {
        let doc = crate::parse_design_source(
            crate::SourceIdentity::new("all-role-floors"),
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
            for mode in Mode::ALL {
                for contrast in [Contrast::Normal, Contrast::High] {
                    let crate::DesignCompileResult::Success(compiled) = crate::compile_design(
                        &doc,
                        crate::DesignContext {
                            scheme,
                            mode,
                            contrast,
                            ..Default::default()
                        },
                    ) else {
                        panic!("compile")
                    };
                    let d = compiled.candidate.dictionary();
                    let accent = from_bytes(crate::resolved_accent_of(d).unwrap().to_srgba8());
                    for strength in crate::scale::STRENGTHS {
                        let roles = Roles::resolve(d, mode, contrast, strength, accent)
                            .unwrap_or_else(|e| {
                                panic!("{scheme:?} {mode:?} {contrast:?} {strength}: {e}")
                            });
                        let c = |name| roles.values[name].colour;
                        assert_eq!(roles.window_outline(true), roles.panel("border"));
                        assert_eq!(
                            roles.window_outline(false),
                            Some(gamma(c("surface"), c("border"), 0.25))
                        );
                        assert!(!roles.values.contains_key("window.border"));
                        assert!(!roles.values.contains_key("window.border.inactive"));
                        let high = contrast == Contrast::High;
                        assert_eq!(c("surface"), roles.scale.neutral[0]);
                        if high {
                            assert_eq!(c("ink"), terminal(mode).colour);
                        }
                        for (name, floor) in [
                            ("ink", 7.0),
                            ("ink.muted", if high { 7.0 } else { 4.5 }),
                            ("ink.faint", if high { 4.5 } else { 3.0 }),
                            ("border", if high { 3.0 } else { 1.3 }),
                            ("accent", 3.0),
                            ("accent.hover", 3.0),
                            ("focus", 3.0),
                            ("danger", 4.5),
                            ("warning", 4.5),
                            ("success", 4.5),
                        ] {
                            assert!(
                                ratio(c(name), c("surface")) >= floor,
                                "{scheme:?} {mode:?} {contrast:?} {strength} {name}"
                            );
                        }
                        for name in ["accent.ink", "link"] {
                            for bg in ["surface", "hover", "accent.soft"] {
                                assert!(
                                    ratio(c(name), c(bg)) >= if high { 7.0 } else { 4.5 },
                                    "{scheme:?} {mode:?} {contrast:?} {strength} {name} on {bg}"
                                );
                            }
                        }
                        for (name, hue) in [("danger", 0), ("warning", 2), ("success", 1)] {
                            let backgrounds = [
                                "surface",
                                "raised",
                                "hover",
                                "accent.soft",
                                "selected",
                                "selected.hover",
                            ]
                            .map(c);
                            let floor = if high { 7.0 } else { 4.5 };
                            let fallback = roles.status_fallbacks.contains(&name);
                            if fallback {
                                assert!(high);
                                assert_eq!(c(name), c("ink"));
                            } else {
                                assert!(backgrounds.iter().all(|bg| ratio(c(name), *bg) >= floor));
                                // Assert the first quantised passing lightness, not just a passing endpoint.
                                let first = (0..=1000)
                                    .map(|i| text_hue_at(hue, mode == Mode::Dark, i).to_linear())
                                    .find(|ink| {
                                        backgrounds.iter().all(|bg| ratio(*ink, *bg) >= floor)
                                    })
                                    .unwrap();
                                assert_eq!(c(name), first);
                            }
                            println!(
                                "STATUS_PROJECTION {scheme:?} {mode:?} {contrast:?} strength={strength} role={name} after={:?} minimum={:.6} fallback={fallback}",
                                c(name).to_srgba8(),
                                backgrounds
                                    .iter()
                                    .map(|bg| ratio(c(name), *bg))
                                    .fold(f64::INFINITY, f64::min)
                            );
                        }
                        assert!([LinearRgba::BLACK, LinearRgba::WHITE].contains(&c("on.accent")));
                        assert!(ratio(c("on.accent"), c("accent")) >= 4.5);
                        assert_ne!(c("ink.muted").to_srgba8(), c("ink").to_srgba8());
                        assert_ne!(c("link").to_srgba8(), c("ink").to_srgba8());
                        assert_eq!(c("focus"), c("accent"));
                        assert!(
                            ratio(c("ink"), c("surface")) >= ratio(c("ink.muted"), c("surface"))
                        );
                        assert!(
                            ratio(c("ink.muted"), c("surface"))
                                >= ratio(c("ink.faint"), c("surface"))
                        );
                        let s = roles.selection;
                        assert!(ratio(c("surface"), s.fill.colour) >= 1.2);
                        assert!(
                            ratio(c("surface"), s.border.colour) >= 3.0
                                && ratio(c("hover"), s.border.colour) >= 3.0
                        );
                        assert!(ratio(s.ink.colour, s.fill.colour) >= if high { 7.0 } else { 4.5 });
                        assert!(
                            ratio(s.ink.colour, s.hover.colour) >= if high { 7.0 } else { 4.5 }
                        );
                        assert!(
                            ratio(s.fill.colour, s.hover.colour) >= 1.1 || (high && s.fallback)
                        );
                        if s.fallback {
                            assert!(high);
                            assert_eq!(s.fill.colour, s.hover.colour);
                            assert_eq!(s.hover_border.colour, terminal(mode).colour);
                        } else {
                            assert!(
                                ratio(c("surface"), s.hover.colour)
                                    > ratio(c("surface"), s.fill.colour)
                            );
                        }
                        assert!(["outranks", "differs", "border-only"].contains(&s.relation));
                        for (name, role) in &roles.values {
                            println!(
                                "ROLE_RESOLVED {scheme:?} {mode:?} {contrast:?} strength={strength} role={name} colour={:?} step={:?} surface_ratio={:.6}",
                                role.colour.to_srgba8(),
                                role.step,
                                ratio(role.colour, c("surface"))
                            );
                        }
                    }
                }
            }
        }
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

use crate::SrgbColour;
use crate::colour_model::derivation::gamut_map_oklch;

pub const HUE_NAMES: [&str; 6] = ["red", "green", "yellow", "blue", "magenta", "cyan"];
const ANGLES: [f64; 6] = [25.0, 145.0, 85.0, 260.0, 325.0, 200.0];
const TEXT_CHROMA: f64 = 0.12;

/// Shared hue/chroma authority; each consumer chooses its own lightness floor.
fn text_hue_at(hue: usize, dark: bool, step: usize) -> SrgbColour {
    let l = if dark {
        step as f64 / 1000.0
    } else {
        1.0 - step as f64 / 1000.0
    };
    let rgb = gamut_map_oklch(l, TEXT_CHROMA, ANGLES[hue], 24);
    let c = SrgbColour::from_linear(LinearRgba {
        red: rgb[0],
        green: rgb[1],
        blue: rgb[2],
        alpha: 1.0,
    });
    let [r, g, b, _] = c.to_srgba8();
    SrgbColour::from_hex(&format!("#{r:02x}{g:02x}{b:02x}")).unwrap()
}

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
        let at = |step: usize| text_hue_at(hue, dark, step);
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
        normal: std::array::from_fn(|h| solve(h, 5.5)),
        bright: std::array::from_fn(|h| solve(h, 7.0)),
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
mod text_hue_tests {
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
