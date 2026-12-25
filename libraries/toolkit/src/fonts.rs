// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The embedded faces and how the theme's typography selects them.
//!
//! Weight is a design token: each typography role names a weight, and the
//! face installed for it is the static Inter instance of that weight
//! ([`inter_face`]). Changing the design's weights (for example to the light
//! profile, 300) changes the faces with no code change. epaint 0.37 supports
//! variable axes; using them is deferred to font pipeline slice 5.
//!
//! Families installed on the context:
//!
//! | family | face |
//! |---|---|
//! | `Proportional` | Inter at the `ui` role's weight |
//! | [`MEDIUM`] | Inter at the `ui` weight + 100 (emphasis, selected rows) |
//! | [`HEADING`] | Inter at the `ui_display` role's weight |
//! | `Monospace` | JetBrains Mono |
//! | `mono-medium` | JetBrains Mono Medium |
//!
//! Each named family falls back to the proportional stack, so a missing glyph
//! still renders through egui's own fallbacks.

use crate::theme::Theme;
use egui::{FontData, FontDefinitions, FontFamily, FontId};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
pub mod optional;

/// The named family for emphasised body text.
pub const MEDIUM: &str = "medium";
const MONO_MEDIUM: &str = "mono-medium";

/// The named family for headings.
pub const HEADING: &str = "heading";

pub use theme::fonts::{CHROME_WEIGHT, INTER_WEIGHTS, inter_face, mono_face, weights};
/// The font definitions for `theme`.
pub fn definitions(theme: &Theme) -> FontDefinitions {
    definitions_from(theme, &optional::directory()).0
}

fn definitions_from(theme: &Theme, dir: &Path) -> (FontDefinitions, bool) {
    let ui = theme::fonts::resolve(theme, theme::fonts::Role::Body, 1.0).weight;
    let display = theme::fonts::resolve(theme, theme::fonts::Role::Heading, 1.0).weight;
    let mut fonts = FontDefinitions::default();
    let mut add = |(name, bytes): (&'static str, &'static [u8])| {
        fonts
            .font_data
            .insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
        name.to_owned()
    };
    let body = add(inter_face(ui));
    let medium = add(inter_face(ui.saturating_add(100)));
    let heading = add(inter_face(display));
    let mono = add(mono_face());

    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, body);
    // The display sanitiser uses U+FFFD. Inter and the default UI fallbacks
    // lack it; the already bundled monospace face supplies that glyph.
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .push(mono.clone());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, mono);
    register_mono_medium(&mut fonts);
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    for (family, primary) in [(MEDIUM, medium), (HEADING, heading)] {
        let mut stack = vec![primary];
        stack.extend(fallback.iter().cloned());
        fonts
            .families
            .insert(FontFamily::Name(family.into()), stack);
    }
    if optional::register(&mut fonts, dir).is_err() {
        return (fonts, false);
    }
    // Optional families are chosen by the design's existing typography roles.
    for (role, target, weight) in [
        (design::TypographyRole::Ui, FontFamily::Proportional, ui),
        (
            design::TypographyRole::Ui,
            FontFamily::Name(MEDIUM.into()),
            ui.saturating_add(100),
        ),
        (
            design::TypographyRole::UiDisplay,
            FontFamily::Name(HEADING.into()),
            display,
        ),
        (design::TypographyRole::Mono, FontFamily::Monospace, 400),
        (
            design::TypographyRole::Mono,
            FontFamily::Name(MONO_MEDIUM.into()),
            500,
        ),
    ] {
        let record = design::active_typography(Some(theme.typography()), role);
        let name = if role == design::TypographyRole::Mono {
            theme.overlay().mono.as_deref()
        } else {
            theme.overlay().family.as_deref()
        }
        .unwrap_or(&record.family);
        let selected = optional::family(name, f32::from(weight));
        if let Some(stack) = fonts.families.get(&selected).cloned() {
            fonts.families.insert(target, stack);
        }
    }
    (fonts, true)
}

/// Select an optional font bundle for this context before installing a theme.
#[doc(hidden)]
pub fn set_optional_directory(ctx: &egui::Context, dir: PathBuf) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("toolkit.optional-font-directory"), dir));
}

fn incomplete_optional() -> egui::Id {
    egui::Id::unique("toolkit.optional-font-incomplete")
}

/// Install `theme`'s fonts on `ctx`.
pub fn install(ctx: &egui::Context, theme: &Theme) {
    let dir = ctx
        .data(|d| d.get_temp::<PathBuf>(egui::Id::unique("toolkit.optional-font-directory")))
        .unwrap_or_else(optional::directory);
    let (fonts, complete) = definitions_from(theme, &dir);
    ctx.set_fonts(fonts);
    ctx.data_mut(|d| d.insert_temp(incomplete_optional(), !complete));
}

/// Retry the font install if the theme's last install left the bundle incomplete.
pub fn retry_optional(ctx: &egui::Context, theme: &Theme) {
    if ctx.data(|d| d.get_temp::<bool>(incomplete_optional())) == Some(true) {
        install(ctx, theme);
    }
}

/// Emphasised body text at `size`.
pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MEDIUM.into()))
}

/// Emphasised monospace text at `size`.
pub fn mono_medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MONO_MEDIUM.into()))
}

/// Install the embedded Medium weight with the context's monospace fallbacks.
pub fn register_mono_medium(fonts: &mut FontDefinitions) {
    let (name, bytes) = ::fonts::mono_face(500);
    fonts
        .font_data
        .insert(name.into(), Arc::new(FontData::from_static(bytes)));
    let mut stack = fonts.families[&FontFamily::Monospace].clone();
    stack.insert(0, name.into());
    fonts
        .families
        .insert(FontFamily::Name(MONO_MEDIUM.into()), stack);
}

/// `font`, or the same size in the proportional family while `font`'s
/// family is not bound yet: fonts installed with [`install`] bind from the
/// next frame, and egui refuses an unbound family.
pub fn bound(ctx: &egui::Context, font: FontId) -> FontId {
    bound_or(ctx, font, FontFamily::Proportional)
}

/// Resolve against the context's loaded families, retaining the caller's
/// sans or mono role when a requested family is unavailable.
pub fn bound_or(ctx: &egui::Context, font: FontId, fallback: FontFamily) -> FontId {
    if ctx.fonts(|f| f.definitions().families.contains_key(&font.family)) {
        font
    } else {
        FontId::new(font.size, fallback)
    }
}

/// Heading text at `size`.
pub fn heading(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(HEADING.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_families_follow_theme_choices_without_changing_defaults() {
        let theme = Theme::embedded()
            .with_overlay(crate::theme::Overlay {
                family: Some("Liberation Sans".into()),
                mono: Some("Noto Sans Mono".into()),
                weight: Some(500),
                ..Default::default()
            })
            .unwrap();
        let fonts = definitions(&theme);
        assert_eq!(
            fonts.families[&FontFamily::Proportional][0],
            optional::FILES[0]
        );
        assert_eq!(
            fonts.families[&FontFamily::Name(MEDIUM.into())][0],
            optional::FILES[1]
        );
        assert_eq!(
            fonts.families[&FontFamily::Name(HEADING.into())][0],
            optional::FILES[1]
        );
        assert_eq!(
            fonts.families[&FontFamily::Monospace][0],
            optional::FILES[2]
        );
        assert_eq!(
            fonts.families[&FontFamily::Proportional][1],
            optional::FILES[3]
        );
    }

    #[test]
    fn offered_weights_install_distinct_faces_and_clamp_the_display_offset() {
        let mut faces = std::collections::BTreeSet::new();
        for &weight in INTER_WEIGHTS {
            let theme = Theme::embedded()
                .with_overlay(crate::theme::Overlay {
                    weight: Some(weight),
                    ..Default::default()
                })
                .unwrap();
            let fonts = definitions(&theme);
            assert!(faces.insert(fonts.families[&FontFamily::Proportional][0].clone()));
            assert_eq!(weights(&theme).1, (weight + 200).min(700));
        }
    }

    #[test]
    fn heavier_faces_rasterise_with_strictly_more_coverage() {
        let mut previous = 0;
        for &weight in INTER_WEIGHTS {
            let theme = Theme::embedded()
                .with_overlay(crate::theme::Overlay {
                    weight: Some(weight),
                    ..Default::default()
                })
                .unwrap();
            let ctx = egui::Context::default();
            install(&ctx, &theme);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.fonts_mut(|fonts| {
                    let _ = fonts.layout_no_wrap(
                        "MixViu Preferences Hamburgefonts 0123456789".into(),
                        FontId::proportional(24.0),
                        egui::Color32::WHITE,
                    );
                });
            });
            let coverage: u64 = output
                .textures_delta
                .set
                .values()
                .flatten()
                .map(|delta| {
                    let egui::ImageData::Color(image) = &delta.image;
                    image
                        .pixels
                        .iter()
                        .map(|pixel| u64::from(pixel.a()))
                        .sum::<u64>()
                })
                .sum();
            output.textures_delta.clear();
            eprintln!("Inter {weight}: atlas coverage {coverage}");
            assert!(
                coverage > previous,
                "weight {weight}: {coverage} <= {previous}"
            );
            previous = coverage;
        }
    }

    #[test]
    fn weights_select_their_static_faces() {
        assert_eq!(inter_face(300).0, "Inter-Light");
        assert_eq!(inter_face(400).0, "Inter-Regular");
        assert_eq!(inter_face(500).0, "Inter-Medium");
        assert_eq!(inter_face(600).0, "Inter-SemiBold");
        assert_eq!(inter_face(200).0, "Inter-Light");
        assert_eq!(inter_face(700).0, "Inter-Bold");
        assert_eq!(inter_face(900).0, "Inter-Bold");
    }

    #[test]
    fn the_shipped_design_installs_regular_body_and_semibold_headings() {
        let fonts = definitions(&Theme::embedded());
        assert_eq!(
            fonts.families[&FontFamily::Proportional][0],
            "Inter-Regular"
        );
        assert_eq!(
            fonts.families[&FontFamily::Name(MEDIUM.into())][0],
            "Inter-Medium"
        );
        assert_eq!(
            fonts.families[&FontFamily::Name(HEADING.into())][0],
            "Inter-SemiBold"
        );
        assert_eq!(
            fonts.families[&FontFamily::Monospace][0],
            "JetBrainsMono-Regular"
        );
    }
}
