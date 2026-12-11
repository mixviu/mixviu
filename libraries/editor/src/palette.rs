// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! The editor's colours, from the MixViu theme.
//!
//! Text areas tint the shared scheme surface toward its accent. Other roles start
//! from toolkit chrome colours and are made legible against that surface.
//!
//! Syntax aliases design::roles text hues, shared with ANSI defaults.
//! Keywords retain the accent; comments use muted ink. The local 3:1 repair
//! remains for those roles, while the six solved hues already reach 5.5:1.

use design::{LinearRgba, contrast_ratio};
use editor_model::highlight::HlClass;
use egui::{Color32, Rgba};
/// The owner supplies resolved theme roles, keeping the editor independent
/// of the shell which embeds it.
pub trait Theme {
    fn editor_colour(&self, role: &str) -> Color32;
    /// Native themes override this with `design::surface::shared`. The
    /// default supports small role-only adapters and external embedders.
    fn surface_pair(&self) -> (Color32, Color32) {
        (self.editor_colour("field"), self.editor_colour("text"))
    }
}

impl<T: Theme + ?Sized> Theme for std::sync::Arc<T> {
    fn surface_pair(&self) -> (Color32, Color32) {
        self.as_ref().surface_pair()
    }
    fn editor_colour(&self, role: &str) -> Color32 {
        self.as_ref().editor_colour(role)
    }
}

/// Highlight classes, [`HlClass::Plain`] to [`HlClass::Invalid`].
pub const HL_CLASSES: usize = HlClass::Invalid as usize + 1;

/// Minimum contrast of every highlight colour against the background.
pub const MIN_HL_CONTRAST: f64 = 3.0;

/// Mark's 2026-12-11 ruling: Term and Ced text areas carry a slight scheme
/// accent tint, mixed in gamma space so it remains visible on a dim monitor.
pub const TEXT_AREA_TINT: f32 = 0.06;

/// How strongly tints (selection, find matches, other origins) cover the
/// background.
const SELECTION_ALPHA: f32 = 0.45;
pub(crate) const MATCH_ALPHA: f32 = 0.22;
pub(crate) const REMOTE_ALPHA: f32 = 0.18;
/// How far the current-line band moves from the background toward the
/// `hover` row: a hint of where the caret is, not a second selection.
const CURRENT_LINE_MIX: f32 = 0.35;

#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    pub ansi: [[u8; 3]; 16],
    pub background: Color32,
    pub text: Color32,
    pub gutter_text: Color32,
    pub current_line: Color32,
    pub selection: Color32,
    pub caret: Color32,
    /// Lines in the gutter: the separator and the current line number.
    pub separator: Color32,
    /// Other people's carets and changes.
    pub human_other: Color32,
    /// Agents' carets and changes.
    pub agent: Color32,
    pub error: Color32,
    pub warning: Color32,
    pub note: Color32,
    pub highlight: [Color32; HL_CLASSES],
}

/// The roles a highlight class can take, before the legibility pull.
struct Roles {
    text: Color32,
    dim: Color32,
    accent: Color32,
    accent_hover: Color32,
    blue: Color32,
    cyan: Color32,
    magenta: Color32,
    success: Color32,
    warning: Color32,
    danger: Color32,
}

impl Palette {
    pub fn hl(&self, class: HlClass) -> Color32 {
        self.highlight[class as usize]
    }

    /// The editor colours of `theme`.
    pub fn from_theme(theme: &(impl Theme + ?Sized)) -> Self {
        let (surface, text) = theme.surface_pair();
        let background = surface.lerp_to_gamma(theme.editor_colour("accent"), TEXT_AREA_TINT);
        Self::on_background(theme, background, text)
    }

    fn on_background(theme: &(impl Theme + ?Sized), background: Color32, text: Color32) -> Self {
        let get = |role| theme.editor_colour(role);
        let srgb = |c: Color32| {
            design::SrgbColour::from_hex(&format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b()))
                .unwrap()
        };
        let hues = design::roles::text_hues(srgb(background));
        let colour = |i: usize| {
            let [r, g, b, _] = hues.normal[i].to_srgba8();
            Color32::from_rgb(r, g, b)
        };
        // The hue schemes read their roles back from egui's visuals, where
        // dim text can equal text; the design's muted foreground then serves.
        let dim = if get("text_dim") == get("text") {
            get("palette.foreground.muted")
        } else {
            get("text_dim")
        };
        let roles = Roles {
            text,
            dim,
            accent: get("accent"),
            accent_hover: get("palette.accent.hover"),
            success: colour(1),
            warning: colour(2),
            danger: colour(0),
            blue: colour(3),
            magenta: colour(4),
            cyan: colour(5),
        };
        let mut highlight = [text; HL_CLASSES];
        for (slot, class) in highlight.iter_mut().zip(ALL_CLASSES) {
            *slot = legible(class_role(&roles, class), text, background);
        }
        Self {
            ansi: hues.ansi(srgb(background)),
            background,
            text,
            gutter_text: legible(get("text_faint"), text, background),
            current_line: visible(
                background.lerp_to_gamma(get("hover"), CURRENT_LINE_MIX),
                text,
                background,
            ),
            selection: visible(selection(get("selection"), get("accent")), text, background),
            caret: text,
            separator: visible(get("separator"), text, background),
            human_other: get("accent"),
            agent: get("warning"),
            error: colour(0),
            warning: colour(2),
            note: legible(get("text_dim"), text, background),
            highlight,
        }
    }
}

// Measure the actual composited band, including translucent selections.
fn visible(candidate: Color32, text: Color32, background: Color32) -> Color32 {
    let drawn = Color32::from_rgb(
        candidate.r().saturating_add(
            (background.r() as f32 * (1.0 - candidate.a() as f32 / 255.0)).round() as u8,
        ),
        candidate.g().saturating_add(
            (background.g() as f32 * (1.0 - candidate.a() as f32 / 255.0)).round() as u8,
        ),
        candidate.b().saturating_add(
            (background.b() as f32 * (1.0 - candidate.a() as f32 / 255.0)).round() as u8,
        ),
    );
    if contrast(drawn, background) >= 1.1 && contrast(text, drawn) >= MIN_HL_CONTRAST {
        return candidate;
    }
    for step in 1..=20 {
        let band = background.lerp_to_gamma(text, step as f32 / 100.0);
        if contrast(band, background) >= 1.1 {
            return band;
        }
    }
    background.lerp_to_gamma(text, 0.2)
}

/// The selection under coloured text: a scheme that selects with its soft
/// accent keeps it; the full accent is faded so the text stays legible.
fn selection(scheme: Color32, accent: Color32) -> Color32 {
    if scheme == accent {
        scheme.gamma_multiply(SELECTION_ALPHA)
    } else {
        scheme
    }
}

fn class_role(r: &Roles, class: HlClass) -> Color32 {
    match class {
        HlClass::Plain | HlClass::Variable | HlClass::Operator => r.text,
        HlClass::Comment | HlClass::Punctuation | HlClass::Meta => r.dim,
        HlClass::Keyword | HlClass::Heading => r.accent,
        HlClass::Type => r.cyan,
        HlClass::Function => r.blue,
        HlClass::Link => r.accent_hover,
        HlClass::String | HlClass::Inserted => r.success,
        HlClass::Number => r.warning,
        HlClass::Constant => r.magenta,
        HlClass::Deleted | HlClass::Invalid => r.danger,
    }
}

/// Every [`HlClass`], in discriminant order.
const ALL_CLASSES: [HlClass; HL_CLASSES] = [
    HlClass::Plain,
    HlClass::Comment,
    HlClass::Keyword,
    HlClass::String,
    HlClass::Number,
    HlClass::Constant,
    HlClass::Type,
    HlClass::Function,
    HlClass::Variable,
    HlClass::Operator,
    HlClass::Punctuation,
    HlClass::Meta,
    HlClass::Inserted,
    HlClass::Deleted,
    HlClass::Heading,
    HlClass::Link,
    HlClass::Invalid,
];

fn linear(c: Color32) -> LinearRgba {
    let l = Rgba::from(c.to_opaque());
    LinearRgba {
        red: f64::from(l.r()),
        green: f64::from(l.g()),
        blue: f64::from(l.b()),
        alpha: 1.0,
    }
}

/// The contrast ratio of two colours as drawn (opaque).
pub fn contrast(a: Color32, b: Color32) -> f64 {
    contrast_ratio(linear(a), linear(b))
}

/// `candidate` if it reaches [`MIN_HL_CONTRAST`] on `background`; otherwise
/// the nearest mix toward `text` that does, and `text` as the last resort.
fn legible(candidate: Color32, text: Color32, background: Color32) -> Color32 {
    if contrast(candidate, background) >= MIN_HL_CONTRAST {
        return candidate;
    }
    for step in 1..10 {
        let mixed = candidate.lerp_to_gamma(text, step as f32 / 10.0);
        if contrast(mixed, background) >= MIN_HL_CONTRAST {
            return mixed;
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use design::{DesignContext, Mode, Scheme};
    use toolkit::Theme;

    // Unit tests compile this crate separately from toolkit's
    // normal dependency. Adapt its normal-build palette here.
    struct TestTheme(toolkit::Theme);
    impl super::Theme for TestTheme {
        fn surface_pair(&self) -> (Color32, Color32) {
            let (_, bg, fg) = design::surface::shared(&self.0.dictionary().colours, self.0.mode());
            (toolkit::style::colour(bg), toolkit::style::colour(fg))
        }
        fn editor_colour(&self, role: &str) -> Color32 {
            let c = toolkit::chrome::Chrome::for_theme(&self.0);
            if role == "selection" {
                return c.palette.selection(&c.style);
            }
            c.palette
                .get(role)
                .or_else(|| {
                    self.0
                        .dictionary()
                        .colours
                        .primitives
                        .get(role)
                        .map(|v| toolkit::style::colour(*v))
                })
                .unwrap_or(if role == "palette.accent.hover" {
                    c.palette.accent
                } else {
                    c.palette.text
                })
        }
    }

    #[test]
    fn only_text_area_derived_colours_change_with_the_intended_accent_tint() {
        for scheme in [
            Scheme::Mono,
            Scheme::Ocean,
            Scheme::Forest,
            Scheme::Sunset,
            Scheme::Crimson,
            Scheme::Stone,
        ] {
            for mode in [Mode::Light, Mode::Dark] {
                let theme = TestTheme(Theme::for_context(DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                }));
                let (surface, text) = super::Theme::surface_pair(&theme);
                let accent = super::Theme::editor_colour(&theme, "accent");
                let before = Palette::on_background(&theme, surface, text);
                let after = Palette::from_theme(&theme);
                assert_eq!(
                    after.background,
                    surface.lerp_to_gamma(accent, TEXT_AREA_TINT)
                );
                assert_ne!(after.background, surface, "{scheme:?} {mode:?}");
                // Each quantised channel moves toward, never away from, the
                // accent. Coloured accents therefore retain their hue direction.
                for ((base, tinted), target) in surface.to_array()[..3]
                    .iter()
                    .zip(after.background.to_array())
                    .zip(accent.to_array())
                {
                    let change = i16::from(tinted) - i16::from(*base);
                    let direction = i16::from(target) - i16::from(*base);
                    assert!(change == 0 || change.signum() == direction.signum());
                    assert!(change.abs() <= direction.abs());
                }
                assert!(contrast(after.text, after.background) >= 4.5);
                // All background-dependent colours intentionally follow the
                // tinted surface; every other emitted role stays byte-identical.
                assert_eq!(
                    after,
                    Palette {
                        ansi: after.ansi,
                        background: after.background,
                        gutter_text: after.gutter_text,
                        current_line: after.current_line,
                        selection: after.selection,
                        separator: after.separator,
                        error: after.error,
                        warning: after.warning,
                        note: after.note,
                        highlight: after.highlight,
                        ..before
                    }
                );
                println!(
                    "TEXT_AREA {} {} #{:02x}{:02x}{:02x} #{:02x}{:02x}{:02x}",
                    scheme.name(),
                    mode.name(),
                    surface.r(),
                    surface.g(),
                    surface.b(),
                    after.background.r(),
                    after.background.g(),
                    after.background.b()
                );
            }
        }
    }

    #[test]
    fn classes_are_in_discriminant_order() {
        for (i, c) in ALL_CLASSES.iter().enumerate() {
            assert_eq!(*c as usize, i);
        }
    }

    #[test]
    fn every_class_is_legible_and_keywords_stand_out_in_every_scheme() {
        let schemes = Scheme::ALL;
        for scheme in schemes {
            for mode in [Mode::Light, Mode::Dark] {
                let theme = Theme::for_context(DesignContext {
                    scheme,
                    mode,
                    ..DesignContext::default()
                });
                let p = Palette::from_theme(&TestTheme(theme));
                println!(
                    "TEXT_HUES {}",
                    serde_json::json!({"scheme": scheme.name(), "mode":mode.name(), "ansi":p.ansi, "keyword":[p.hl(HlClass::Keyword).r(),p.hl(HlClass::Keyword).g(),p.hl(HlClass::Keyword).b()], "surface":[p.background.r(),p.background.g(),p.background.b()], "ink":[p.text.r(),p.text.g(),p.text.b()]})
                );
                for (class, slot) in [
                    (HlClass::Deleted, 1),
                    (HlClass::String, 2),
                    (HlClass::Number, 3),
                    (HlClass::Function, 4),
                    (HlClass::Constant, 5),
                    (HlClass::Type, 6),
                ] {
                    let c = p.hl(class);
                    assert_eq!([c.r(), c.g(), c.b()], p.ansi[slot]);
                }
                for class in ALL_CLASSES {
                    let c = p.hl(class);
                    assert!(
                        contrast(c, p.background) >= MIN_HL_CONTRAST - 1e-6 || c == p.text,
                        "{scheme:?} {mode:?} {class:?}"
                    );
                }
                if scheme != Scheme::Mono {
                    assert_ne!(
                        p.hl(HlClass::Keyword),
                        p.text,
                        "{scheme:?} {mode:?}: keywords"
                    );
                    assert_ne!(
                        p.hl(HlClass::Comment),
                        p.text,
                        "{scheme:?} {mode:?}: comments"
                    );
                }
            }
        }
    }
}
