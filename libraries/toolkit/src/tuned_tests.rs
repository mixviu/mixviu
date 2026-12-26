// SPDX-License-Identifier: MIT OR Apache-2.0
//! The pair floors on what a tuned theme draws (`design::tuned`).

use super::*;
use crate::chrome::Chrome;
use design::family::style::StyleColour;
use design::roles::{from_bytes, ratio};
use design::{Contrast, DesignContext, LinearRgba, Mode, Scheme, StyleValueSource};
use egui::Color32;

fn contexts() -> impl Iterator<Item = DesignContext> {
    Scheme::REVISION_ONE.into_iter().flat_map(|scheme| {
        Mode::ALL.into_iter().flat_map(move |mode| {
            [Contrast::Normal, Contrast::High]
                .into_iter()
                .map(move |contrast| DesignContext {
                    scheme,
                    mode,
                    contrast,
                    ..Default::default()
                })
        })
    })
}

fn tuned(theme: &Theme, chrome: &[(&str, Color32)], style: &[(&str, StyleValueSource)]) -> Theme {
    let mut overlay = Overlay::default();
    for (role, colour) in chrome {
        overlay.chrome.insert(
            (*role).to_owned(),
            StyleColour(colour.to_srgba_unmultiplied()),
        );
    }
    for (name, value) in style {
        overlay.style.insert((*name).to_owned(), value.clone());
    }
    theme.clone().with_overlay(overlay).unwrap()
}

/// A drawn colour over an opaque background, as egui blends it.
fn drawn(ink: Color32, background: Color32) -> Color32 {
    background.blend(ink)
}

fn linear(colour: Color32) -> LinearRgba {
    from_bytes(colour.to_array())
}

fn contrast_of(ink: Color32, background: Color32) -> f64 {
    ratio(linear(drawn(ink, background)), linear(background))
}

fn floor(foreground: &str, background: &str, contrast: Contrast) -> f64 {
    design::roles::PAIRS
        .iter()
        .find(|p| p.foreground == foreground && p.background == background)
        .unwrap()
        .floor_at(contrast)
}

/// The settings page backgrounds Prefs paints behind toolkit ink.
fn containers(theme: &Theme) -> [(&'static str, Color32); 3] {
    let derived = design::seeds::derived_theme(theme.context());
    let c = |colour: design::SrgbColour| crate::style::srgb(colour);
    [
        ("window", c(derived.background.base)),
        ("sidebar", c(derived.primary.base)),
        ("card", c(derived.background.component.base)),
    ]
}

fn surfaces(chrome: &Chrome) -> [Color32; 6] {
    let p = chrome.palette;
    [p.chrome, p.canvas, p.dock, p.card, p.tab_strip, p.field]
}

#[test]
fn an_ink_tune_equal_to_the_surface_draws_at_its_floor_in_every_context() {
    let mut worst: Vec<(String, f64)> = Vec::new();
    for context in contexts() {
        let base = Theme::for_context(context.clone());
        let compiled = Chrome::for_theme(&base).palette;
        let theme = tuned(&base, &[("text", compiled.chrome)], &[]);
        let visuals = crate::style::visuals(&theme);
        let text = visuals.override_text_color.unwrap();
        let chrome = Chrome::for_theme(&theme);
        let need = floor("ink", "surface", context.contrast);
        for surface in surfaces(&chrome) {
            let got = contrast_of(text, surface);
            assert!(got >= need, "{context:?}: {got} < {need}");
        }
        for (name, container) in containers(&theme) {
            let need = need.min(contrast_of(compiled.text, container));
            let got = contrast_of(text, container);
            assert!(got >= need, "{context:?} {name}: {got} < {need}");
        }
        let (_, sidebar) = containers(&theme)[1];
        worst.push((
            format!(
                "{:?}/{:?}/{:?}",
                context.scheme, context.mode, context.contrast
            ),
            contrast_of(text, sidebar),
        ));
        // Every widget state takes the same repaired ink.
        for state in [
            visuals.widgets.inactive,
            visuals.widgets.hovered,
            visuals.widgets.active,
            visuals.widgets.open,
        ] {
            assert_eq!(state.fg_stroke.color, text, "{context:?}");
        }
        // Weak text is the same ink faded, held to the faint floor.
        let weak = visuals.weak_text_color.unwrap();
        let surface = chrome.palette.chrome;
        let untuned = crate::style::visuals(&base).weak_text_color.unwrap();
        let need =
            floor("ink.faint", "surface", context.contrast).min(contrast_of(untuned, surface));
        let got = contrast_of(weak, surface);
        assert!(got >= need, "{context:?} weak: {got} < {need}");
    }
    for (context, ratio) in &worst {
        println!("TEXT_EQUALS_SURFACE sidebar {context} {ratio:.2}:1");
    }
}

#[test]
fn a_tune_that_meets_its_floors_is_byte_identical() {
    for context in contexts() {
        let base = Theme::for_context(context.clone());
        let plain = Chrome::for_theme(&base);
        let strongest = if context.mode == Mode::Dark {
            Color32::WHITE
        } else {
            Color32::BLACK
        };
        let p = plain.palette;
        for chrome in [
            vec![("text", p.text)],
            vec![("text", strongest)],
            vec![
                ("chrome", p.chrome),
                ("card", p.card),
                ("text", p.text),
                ("text_dim", p.text_dim),
                ("accent", p.accent),
                ("danger", p.danger),
                ("primary_bg", p.primary_bg),
                ("primary_text", p.primary_text),
            ],
        ] {
            let theme = tuned(&base, &chrome, &[]);
            let got = Chrome::for_theme(&theme);
            let expected = plain.palette.with_roles(&theme.overlay().chrome);
            assert_eq!(got.palette, expected, "{context:?} {chrome:?}");
            assert_eq!(got.style, theme.style(), "{context:?} {chrome:?}");
            assert_eq!(got.metrics, plain.metrics, "{context:?} {chrome:?}");
        }
        let raised = tuned(&base, &[], &[("weak_alpha", StyleValueSource::Number(0.8))]);
        assert_eq!(Chrome::for_theme(&raised).style, raised.style());
        assert_eq!(Chrome::for_theme(&raised).palette, plain.palette);
    }
}

#[test]
fn a_readable_text_colour_is_drawn_and_weak_text_follows_it() {
    let base = Theme::for_context(DesignContext {
        scheme: Scheme::Mono,
        mode: Mode::Dark,
        ..Default::default()
    });
    let yellow = Color32::from_rgb(0xff, 0xd7, 0x5f);
    let theme = tuned(&base, &[("text", yellow)], &[]);
    let chrome = Chrome::for_theme(&theme);
    let served = theme.tuned().unwrap().alphas.weak;
    assert_eq!(chrome.palette.text, yellow);
    assert_eq!(chrome.style.weak_alpha, served);
    assert!(served > Chrome::for_theme(&base).style.weak_alpha);
}

#[test]
fn without_a_tune_nothing_is_repaired() {
    let before = REPAIRS.get();
    for context in contexts() {
        let theme = Theme::for_context(context);
        assert!(theme.tuned().is_none());
        let _ = crate::style::style(&theme);
    }
    assert_eq!(REPAIRS.get(), before);
}

#[test]
fn a_translucent_card_is_measured_over_the_tuned_window() {
    let base = Theme::for_context(DesignContext {
        scheme: Scheme::Mono,
        mode: Mode::Dark,
        ..Default::default()
    });
    let theme = tuned(
        &base,
        &[
            ("chrome", Color32::from_gray(100)),
            ("card", Color32::from_rgba_unmultiplied(70, 70, 70, 128)),
        ],
        &[],
    );
    let roles = crate::style::roles(&theme);
    let alphas = design::tuned::Alphas::of(&theme.raw_style());
    let authored = Chrome::for_theme(&base)
        .palette
        .with_roles(&theme.overlay().chrome);
    let row = design::tuned::measure(
        &roles,
        theme.context(),
        &theme.overlay().chrome,
        alphas,
        alphas,
    )
    .into_iter()
    .find(|row| row.foreground == "ink" && row.background == "chrome.card")
    .unwrap();
    let contrasts = |text, card, window| {
        let on = |bg| contrast_of(text, drawn(card, bg));
        std::iter::once(window)
            .chain(containers(&theme).map(|(_, bg)| bg))
            .map(on)
            .fold(f64::INFINITY, f64::min)
    };
    let over_window = contrast_of(authored.text, drawn(authored.card, authored.chrome));
    assert_eq!(
        contrasts(authored.text, authored.card, authored.chrome),
        over_window
    );
    assert_eq!(row.ratio, over_window);

    let served = Chrome::for_theme(&theme).palette;
    let window = drawn(served.chrome, Chrome::for_theme(&base).palette.chrome);
    assert!(contrasts(served.text, served.card, window) >= row.floor);
}

#[test]
fn a_translucent_menu_highlight_is_measured_over_the_sidebar_and_menu_card() {
    let base = Theme::for_context(DesignContext {
        scheme: Scheme::Mono,
        mode: Mode::Dark,
        ..Default::default()
    });
    let plain = Chrome::for_theme(&base).palette;
    let [_, (_, sidebar), _] = containers(&base);
    let fill = Color32::from_rgba_unmultiplied(180, 180, 180, 90);

    // The Prefs sidebar and a toolkit command menu use the same selected
    // row colours. Make each of their backdrops the limiting case in turn.
    for card in [plain.card, Color32::from_gray(105)] {
        let theme = tuned(&base, &[("menu_highlight", fill), ("card", card)], &[]);
        let roles = crate::style::roles(&theme);
        let alphas = design::tuned::Alphas::of(&theme.raw_style());
        let authored = plain.with_roles(&theme.overlay().chrome);
        let row = design::tuned::measure(
            &roles,
            theme.context(),
            &theme.overlay().chrome,
            alphas,
            alphas,
        )
        .into_iter()
        .find(|row| row.foreground == "highlight.ink" && row.background == "chrome.menu_highlight")
        .unwrap();
        let contrast = |p: crate::chrome::Palette| {
            [p.chrome, sidebar, drawn(p.card, p.chrome)]
                .map(|bg| contrast_of(p.menu_highlight_text, drawn(p.menu_highlight, bg)))
        };
        let [window, on_sidebar, on_card] = contrast(authored);
        assert_ne!(
            window,
            on_sidebar.min(on_card),
            "the backdrop affects the floor"
        );
        assert_eq!(row.ratio, window.min(on_sidebar).min(on_card), "{card:?}");
        for ratio in contrast(Chrome::for_theme(&theme).palette) {
            assert!(ratio >= row.floor, "{ratio} < {}", row.floor);
        }
    }
}

#[test]
fn the_repair_runs_once_per_theme_change() {
    let base = Theme::embedded();
    let surface = Chrome::for_theme(&base).palette.chrome;
    let before = REPAIRS.get();
    let theme = tuned(&base, &[("text", surface)], &[]);
    let before_first_use = theme.clone();
    let ctx = egui::Context::default();
    crate::style::apply(&ctx, &theme);
    for _ in 0..3 {
        let _ = Chrome::for_theme(&theme);
        let _ = crate::style::visuals(&theme);
        let _ = crate::chrome::dark_base(&theme);
    }
    for _ in 0..5 {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label("frame");
            let _ = Chrome::of(ui.ctx());
        });
        output.textures_delta.clear();
    }
    // The installed theme's clones carry the answer with them.
    let _ = Chrome::for_theme(&theme.clone());
    let _ = Chrome::for_theme(&before_first_use);
    assert_eq!(REPAIRS.get(), before + 1);
    // A change builds a new theme, and that is repaired once more.
    let changed = tuned(&base, &[("text_dim", surface)], &[]);
    crate::style::apply(&ctx, &changed);
    let _ = Chrome::for_theme(&changed);
    assert_eq!(REPAIRS.get(), before + 2);
}

/// Every style tunable that fades or tints: the alpha range and the colour
/// tokens. A new one fails here until it is given a floor or listed as
/// having none.
#[test]
fn every_alpha_tunable_at_its_minimum_is_measured() {
    const HELD: [&str; 4] = [
        "icon_mask",
        "primary_hover_alpha",
        "primary_press_alpha",
        "weak_alpha",
    ];
    // No pair floor names what these draw.
    const UNHELD: [&str; 21] = [
        "close_pressed_alpha",
        "combo_chevron_alpha",
        "dark_luminance",
        "disabled_alpha",
        "pair_active_mix",
        "pair_hover_mix",
        "popup_shadow_alpha",
        "scroll_handle_alpha_active",
        "scroll_handle_alpha_hot",
        "scroll_handle_alpha_rest",
        "scroll_track_alpha_active",
        "scroll_track_alpha_hot",
        "scroll_track_alpha_rest",
        "slider_knob_pro_fill",
        "slider_knob_pro_ring",
        "slider_knob_studio_fill",
        "slider_shadow",
        "tabs_chevron_hover_alpha",
        "tabs_pro_hover_alpha",
        "tabs_studio_hover_alpha",
        "toggle_mark",
    ];
    let mut found = Vec::new();
    for tunable in design::tunables() {
        let Some(name) = tunable.name.strip_prefix("style.") else {
            continue;
        };
        let minimum = match (&tunable.range, tunable.kind) {
            (Some(design::TunableRange::Number { min, max, .. }), "colour") => {
                let byte = (min * 255.0).ceil() as u8;
                assert!(*max <= 1.0);
                StyleValueSource::Name(format!("#{byte:02x}{byte:02x}{byte:02x}{byte:02x}"))
            }
            (Some(design::TunableRange::Number { min, max, .. }), "number")
                if *min == 0.0 && *max == 1.0 =>
            {
                StyleValueSource::Number(*min)
            }
            _ => continue,
        };
        found.push(name.to_owned());
        // (context, floor, authored, served) with the least headroom.
        let mut worst: Option<(String, design::tuned::Held)> = None;
        for context in contexts() {
            let label = format!(
                "{:?}/{:?}/{:?}",
                context.scheme, context.mode, context.contrast
            );
            let base = Theme::for_context(context);
            let theme = tuned(&base, &[], &[(name, minimum.clone())]);
            let Some(repaired) = theme.tuned() else {
                assert!(UNHELD.contains(&name), "{name} {label}");
                assert_eq!(
                    Chrome::for_theme(&theme).palette,
                    Chrome::for_theme(&base).palette
                );
                assert_eq!(Chrome::for_theme(&theme).style, theme.style());
                continue;
            };
            assert!(HELD.contains(&name), "{name} {label}");
            // A context whose floors the minimum already meets holds nothing.
            for held in &repaired.held {
                assert!(held.served >= held.floor, "{name} {label} {held:?}");
                if worst
                    .as_ref()
                    .is_none_or(|(_, w)| held.authored / held.floor < w.authored / w.floor)
                {
                    worst = Some((label.clone(), *held));
                }
            }
        }
        match worst {
            Some((context, held)) => println!(
                "ALPHA {name} min: worst {context} {} on {} {:.2}:1 (floor {:.2}) served {:.2}:1",
                held.foreground, held.background, held.authored, held.floor, held.served
            ),
            None => {
                assert!(UNHELD.contains(&name), "{name}: its minimum held nothing");
                println!("ALPHA {name} min: no pair floor; drawn as authored");
            }
        }
    }
    found.sort_unstable();
    let mut listed: Vec<_> = HELD
        .iter()
        .chain(&UNHELD)
        .map(|n| (*n).to_owned())
        .collect();
    listed.sort_unstable();
    assert_eq!(found, listed);
    // The two without a floor that can hide something a person reads.
    let theme = Theme::embedded();
    let p = Chrome::for_theme(&theme).palette;
    for (name, alpha) in [("disabled_alpha", 0.0_f32), ("close_pressed_alpha", 0.0)] {
        let (ink, fill) = if name == "disabled_alpha" {
            (p.text.gamma_multiply(alpha), p.chrome)
        } else {
            (
                p.caption_close_text,
                drawn(p.caption_close.gamma_multiply(alpha), p.chrome),
            )
        };
        println!(
            "ALPHA {name} min, mono dark: {:.2}:1, no floor",
            contrast_of(ink, fill)
        );
    }
}
