// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! The editor's colours, from the MixViu theme.
//!
//! Text areas use the mode's extreme surface with the scheme accent's hue. Other roles start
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

/// Mark's 2026-12-11 Round 2 ruling: Term and Ced's true text surfaces are
/// almost black/white, with only the accent's hue, never its lightness.
pub const TEXT_AREA_L_DARK: f64 = 0.145;
pub const TEXT_AREA_L_LIGHT: f64 = 0.985;
pub const TEXT_AREA_CHROMA: f64 = 0.012;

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
        let background = text_area_background(surface, theme.editor_colour("accent"));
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

/// The text surface, independent of the accent's brightness. The shared
/// surface identifies the mode, including for role-only theme adapters.
pub fn text_area_background(surface: Color32, accent: Color32) -> Color32 {
    let lightness = if oklch(surface).0 < 0.5 {
        TEXT_AREA_L_DARK
    } else {
        TEXT_AREA_L_LIGHT
    };
    let (_, chroma, hue) = oklch(accent);
    // An sRGB grey acquires tiny numerical chroma in the OKLab transform.
    let chroma = if accent.r() == accent.g() && accent.g() == accent.b() {
        0.0
    } else {
        chroma.min(TEXT_AREA_CHROMA)
    };
    let rgb = |chroma: f64| {
        let a = chroma * hue.cos();
        let b = chroma * hue.sin();
        let l = (lightness + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
        let m = (lightness - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
        let s = (lightness - 0.089_484_177_5 * a - 1.291_485_548 * b).powi(3);
        [
            4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s,
            -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s,
            -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701 * s,
        ]
    };
    let in_gamut = |rgb: [f64; 3]| rgb.into_iter().all(|v| (0.0..=1.0).contains(&v));
    let mut channels = rgb(chroma);
    if !in_gamut(channels) {
        // Near white, reduce chroma to fit sRGB while holding hue and L.
        // Channel clipping would change the requested hue.
        let (mut low, mut high) = (0.0, chroma);
        channels = rgb(low);
        for _ in 0..24 {
            let mid = (low + high) * 0.5;
            let candidate = rgb(mid);
            if in_gamut(candidate) {
                low = mid;
                channels = candidate;
            } else {
                high = mid;
            }
        }
    }
    let [r, g, b, _] = LinearRgba {
        red: channels[0],
        green: channels[1],
        blue: channels[2],
        alpha: 1.0,
    }
    .to_srgba8();
    Color32::from_rgb(r, g, b)
}

// Standard OKLab matrices, matching design's internal colour transform.
// Keep the text-area policy here with its two consumers, Term and Ced.
fn oklch(colour: Color32) -> (f64, f64, f64) {
    let c = linear(colour);
    let l = (0.412_221_470_8 * c.red + 0.536_332_536_3 * c.green + 0.051_445_992_9 * c.blue).cbrt();
    let m = (0.211_903_498_2 * c.red + 0.680_699_545_1 * c.green + 0.107_396_956_6 * c.blue).cbrt();
    let s = (0.088_302_461_9 * c.red + 0.281_718_837_6 * c.green + 0.629_978_700_5 * c.blue).cbrt();
    let a = 1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s;
    let b = 0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s;
    (
        0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
        a.hypot(b),
        b.atan2(a),
    )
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
    fn only_text_area_derived_colours_change_with_the_intended_hue_only_extreme() {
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
                assert_eq!(after.background, text_area_background(surface, accent));
                assert_ne!(after.background, surface, "{scheme:?} {mode:?}");
                let (l, c, h) = oklch(after.background);
                let (surface_l, _, _) = oklch(surface);
                let (_, accent_c, accent_h) = oklch(accent);
                let expected_l = if mode == Mode::Dark {
                    assert!(l <= surface_l, "{scheme:?} dark must be darkest");
                    TEXT_AREA_L_DARK
                } else {
                    assert!(l >= surface_l, "{scheme:?} light must be lightest");
                    TEXT_AREA_L_LIGHT
                };
                // Tolerances cover 8-bit sRGB rounding at the dark endpoint.
                assert!((l - expected_l).abs() < 0.002, "{scheme:?} {mode:?} L={l}");
                assert!(c <= TEXT_AREA_CHROMA.min(accent_c) + 0.002);
                if scheme == Scheme::Mono {
                    assert_eq!(after.background.r(), after.background.g());
                    assert_eq!(after.background.g(), after.background.b());
                } else {
                    assert!(c > 0.003, "{scheme:?} {mode:?}: visible hue");
                    let delta = (h - accent_h).sin().atan2((h - accent_h).cos()).abs();
                    assert!(delta.to_degrees() < 12.0, "{scheme:?} {mode:?}: hue drift");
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
    fn hue_only_surface_caps_chroma_and_keeps_achromatic_accents_grey() {
        for (surface, expected) in [
            (Color32::from_gray(46), Color32::from_gray(10)),
            (Color32::from_gray(242), Color32::from_gray(250)),
        ] {
            assert_eq!(
                text_area_background(surface, Color32::from_gray(180)),
                expected
            );
            let accent = Color32::from_rgb(180, 181, 180);
            let background = text_area_background(surface, accent);
            assert!(oklch(background).1 < TEXT_AREA_CHROMA / 2.0);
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
