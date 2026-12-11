// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Export data and the retained COSMIC derivation. The semantic colour
//! projection's frozen twelve-context oracle lives in `s7_tests`.

use super::*;
use crate::geometry::{Density, Roundness};
use crate::{AccentChoice, Contrast, EMBEDDED_DEFAULT_SOURCE, Scheme, Swatch, parse_design_source};

fn document() -> DesignSourceDocument {
    parse_design_source(
        crate::SourceIdentity::new("embedded"),
        EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap()
}

fn palette_of(context: DesignContext) -> Palette {
    let document = document();
    palette(
        &document,
        &context,
        &Geometry::default(),
        &FrostedGlass::default(),
    )
    .unwrap()
}

#[test]
fn derived_palette_is_the_derivation_itself() {
    let palette = palette_of(DesignContext {
        scheme: Scheme::Mixos,
        ..DesignContext::default()
    });
    for mode in [&palette.dark, &palette.light] {
        assert_eq!(mode.parity, "exact");
        assert_eq!(
            mode.cosmic.theme,
            derive(
                &mode.cosmic.builder,
                Mode::from_name(mode.mode).unwrap(),
                Contrast::Normal,
                &Default::default()
            )
        );
        assert_eq!(mode.accent, mode.cosmic.theme.accent.base);
        assert_eq!(mode.swatches.len(), 9);
        assert!(mode.flat.values().all(|colour| colour.alpha >= 1.0 - 1e-9));
    }
    assert_eq!(palette.dark.accent.to_hex(), "#63D0DFFF");
    assert_eq!(palette.light.accent.to_hex(), "#00525AFF");
}

#[test]
fn authored_palette_is_closest_and_reports_the_axis_accent() {
    let palette = palette_of(DesignContext {
        scheme: Scheme::Studio,
        accent: AccentChoice::Swatch(Swatch::Green),
        ..DesignContext::default()
    });
    assert_eq!(palette.dark.parity, "closest");
    assert_eq!(palette.dark.accent.to_hex(), "#92CF9CFF");
    assert_eq!(palette.light.accent.to_hex(), "#185529FF");
    assert_eq!(palette.dark.swatches["green"].to_hex(), "#92CF9CFF");
    // COSMIC retains its own derived containers; exporter aliases now read
    // semantic roles, rather than feeding those aliases back into the builder.
    assert_eq!(
        palette.dark.cosmic.builder.bg_color,
        Some(palette.dark.cosmic.theme.background.base)
    );
}

#[test]
fn theme_palette_carries_all_32_colours_by_name() {
    let palette = palette_of(DesignContext {
        scheme: Scheme::Mixos,
        ..DesignContext::default()
    });
    let json = serde_json::to_value(&palette).unwrap();
    for mode in ["dark", "light"] {
        let colours = json[mode]["cosmic"]["theme"]["palette"]
            .as_object()
            .unwrap();
        assert_eq!(colours.len(), 33, "{mode}: kind plus 32 colours");
        assert!(!colours.contains_key("neutral"));
        for k in 0..=10 {
            assert!(colours[&format!("neutral_{k}")].is_string(), "{mode} {k}");
        }
    }
    let dark = &json["dark"]["cosmic"]["theme"]["palette"];
    assert_eq!(dark["neutral_0"], "#000000FF");
    assert_eq!(dark["neutral_5"], "#636363FF");
    assert_eq!(
        json["light"]["cosmic"]["theme"]["palette"]["neutral_0"],
        "#FFFFFFFF"
    );
}

#[test]
fn flat_composites_translucent_roles_over_their_surface() {
    let roles = BTreeMap::from([
        ("chrome".into(), SrgbColour::from_hex("#000000").unwrap()),
        ("card".into(), SrgbColour::from_hex("#ffffff").unwrap()),
        (
            "accent_soft".into(),
            SrgbColour::from_hex("#ff000080").unwrap(),
        ),
    ]);
    let opaque = flat(&roles);
    assert_eq!(opaque["chrome"].to_hex(), "#000000FF");
    assert_eq!(opaque["accent_soft"].to_hex(), "#FF7F7FFF");
}

#[test]
fn geometry_reaches_the_cosmic_values() {
    let document = document();
    let square = desktop_palette(
        &document,
        &DesignContext {
            scheme: Scheme::Mono,
            contrast: Contrast::High,
            ..DesignContext::default()
        },
        &Geometry {
            roundness: Roundness::Square,
            density: Density::Compact,
        },
        &FrostedGlass::default(),
    )
    .unwrap();
    assert_eq!(square.cosmic.corner_radii.radius_xl, [0.0; 4]);
    assert_eq!(square.cosmic.spacing.space_m, 16);
    assert_eq!(square.contrast, "high");
    assert!(square.cosmic.theme.is_high_contrast);
}

#[test]
fn high_contrast_exports_follow_semantic_role_floors_and_keep_gtkqt_floors() {
    let document = document();
    for scheme in Scheme::REVISION_ONE {
        for mode in Mode::ALL {
            let high = desktop_palette(
                &document,
                &DesignContext {
                    scheme,
                    mode,
                    contrast: Contrast::High,
                    ..Default::default()
                },
                &Default::default(),
                &Default::default(),
            )
            .unwrap();
            for (name, floor) in [
                ("text", 7.0),
                ("text_dim", 7.0),
                ("text_faint", 4.5),
                ("icon", 7.0),
            ] {
                let got = crate::roles::ratio(
                    high.flat[name].to_linear(),
                    high.flat["chrome"].to_linear(),
                );
                assert!(got >= floor, "{scheme:?}/{mode:?} {name}/surface: {got}");
            }
            // The S7a selected-ink ruling explicitly retains two anchors
            // that cannot reach 7.0. They remain readable above 4.5.
            let selected_floor =
                if mode == Mode::Dark && matches!(scheme, Scheme::Stone | Scheme::Mono) {
                    4.5
                } else {
                    7.0
                };
            assert!(
                crate::roles::ratio(
                    high.flat["accent_text"].to_linear(),
                    high.flat["accent_soft"].to_linear()
                ) >= selected_floor
            );
            let ratio = |fg: SrgbColour, bg: SrgbColour| {
                crate::roles::ratio(fg.to_linear(), bg.to_linear())
            };
            for (fg, bg) in [
                ("window_fg_color", "window_bg_color"),
                ("view_fg_color", "view_bg_color"),
                ("card_fg_color", "card_bg_color"),
            ] {
                assert!(ratio(high.toolkit.gtk[fg], high.toolkit.gtk[bg]) >= 7.0);
            }
            for group in [
                high.toolkit.qt.active,
                high.toolkit.qt.inactive,
                high.toolkit.qt.disabled,
            ] {
                for (fg, bg) in [(0, 10), (6, 9), (8, 1), (13, 12), (19, 18), (20, 9)] {
                    assert!(ratio(group[fg], group[bg]) >= 7.0);
                }
            }
        }
    }
}
