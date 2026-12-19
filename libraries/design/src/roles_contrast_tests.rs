// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::{DesignCompileResult, DesignContext, Scheme, SourceIdentity};

fn document() -> crate::DesignSourceDocument {
    crate::parse_design_source(
        SourceIdentity::new("contrast-test"),
        crate::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap()
}

#[test]
fn shipped_roles_golden() {
    use crate::colour_model::derivation::linear_srgb_to_oklch;
    use sha2::{Digest, Sha256};
    let doc = document();
    let mut digest = Sha256::new();
    for scheme in [
        Scheme::Ocean,
        Scheme::Crimson,
        Scheme::Stone,
        Scheme::Forest,
        Scheme::Sunset,
        Scheme::Mono,
    ] {
        for mode in [Mode::Light, Mode::Dark] {
            for contrast in [Contrast::Normal, Contrast::High] {
                for desktop in [false, true] {
                    let context = DesignContext {
                        scheme,
                        mode,
                        contrast,
                        ..Default::default()
                    };
                    let result = if desktop {
                        crate::compile_desktop_context(&doc, context)
                    } else {
                        crate::compile_design(&doc, context)
                    };
                    let DesignCompileResult::Success(compiled) = result else {
                        panic!("{result:?}")
                    };
                    let d = compiled.candidate.dictionary();
                    let accent = crate::resolved_accent_of(d).unwrap().to_linear();
                    for strength in crate::scale::STRENGTHS {
                        let roles = Roles::resolve(d, mode, contrast, strength, accent).unwrap();
                        let mark = roles.panel("danger.mark").unwrap();
                        let surface = roles.panel("background").unwrap();
                        let context = format!(
                            "{scheme:?}/{mode:?}/{contrast:?} desktop={desktop} strength={strength}"
                        );
                        assert!(ratio(mark, surface) >= 3.0, "{context}");
                        if mode == Mode::Dark {
                            let chroma =
                                |colour: LinearRgba| linear_srgb_to_oklch(colour.rendered()).1;
                            let danger = roles.panel("danger").unwrap();
                            assert!(
                                chroma(mark) >= chroma(danger) + 0.025 && chroma(mark) >= 0.15,
                                "{context}: {mark:?} vs {danger:?}"
                            );
                        }
                        for (name, role) in &roles.values {
                            // Keep the existing role bytes pinned independently of the new mark.
                            if *name == "danger.mark" {
                                continue;
                            }
                            digest.update(name.as_bytes());
                            digest.update(role.colour.to_srgba8());
                        }
                        for ramp in [roles.scale.neutral, roles.scale.accent] {
                            for colour in ramp {
                                digest.update(colour.to_srgba8());
                            }
                        }
                        for role in [
                            roles.selection.fill,
                            roles.selection.hover,
                            roles.selection.ink,
                            roles.selection.border,
                            roles.selection.hover_border,
                        ] {
                            digest.update(role.colour.to_srgba8());
                        }
                    }
                }
            }
        }
    }
    // Mark approved the post-walk repair and its shipped colour changes on
    // 2026-12-13. Covers the existing role/ramp/selection bytes across both compilation
    // paths, modes, contrasts and offered strengths for all six schemes.
    assert_eq!(
        format!("{:x}", digest.finalize()),
        "26172e85d083e70a85cfc33b56a5a2bdade17c35891f11dcea5c17577134b0c3"
    );
}

#[test]
fn exhausted_ramp_repairs_lightness_on_every_background() {
    use crate::colour_model::derivation::{linear_srgb_to_oklch, oklch_to_linear_srgb};
    for hue in (0..360).step_by(15) {
        for chroma in [0.0, 0.04, 0.12, 0.2] {
            let source = oklch_to_linear_srgb(0.6, chroma, f64::from(hue), 1.0).unwrap();
            for backgrounds in [
                [LinearRgba::WHITE, from_bytes([240, 240, 240, 255])],
                [LinearRgba::BLACK, from_bytes([20, 20, 20, 255])],
            ] {
                for floor in [3.0, 4.5, 7.0] {
                    let role = walk(&[source; 11], 5, &backgrounds, floor, None).unwrap();
                    for bg in backgrounds {
                        assert!(ratio(role.colour, bg) >= floor);
                    }
                    if backgrounds.iter().all(|bg| ratio(source, *bg) >= floor) {
                        assert_eq!(role.colour, source);
                    } else {
                        assert_eq!(role.step, None);
                        let (_, old_c, old_h) = linear_srgb_to_oklch(source);
                        let (_, new_c, new_h) = linear_srgb_to_oklch(role.colour);
                        if old_c == 0.0 {
                            assert_eq!((new_c, new_h), (0.0, 0.0));
                        } else {
                            // Gamut mapping can reduce C, but must retain hue.
                            assert!(new_c <= old_c + 1e-6);
                            assert!((new_h - old_h).abs() < 0.001);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn impossible_multi_surface_floor_still_reports_failure() {
    let ramp = [from_bytes([128, 128, 128, 255]); 11];
    assert!(walk(&ramp, 5, &[LinearRgba::BLACK, LinearRgba::WHITE], 7.0, None).is_err());
    let bg = from_bytes([128, 128, 128, 255]);
    let repaired = ensure_contrast(ramp[0], &[bg], 21.0);
    assert_eq!(repaired, LinearRgba::BLACK);
}

#[test]
fn greys_and_near_greys_have_no_hue() {
    use crate::colour_model::derivation::linear_srgb_to_oklch;
    for byte in 0..=255 {
        let grey = from_bytes([byte, byte, byte, 255]);
        assert_eq!(linear_srgb_to_oklch(grey).1, 0.0);
        assert_eq!(linear_srgb_to_oklch(grey).2, 0.0);
    }
    let near_grey = LinearRgba {
        red: 0.5 + 1e-8,
        green: 0.5,
        blue: 0.5,
        alpha: 1.0,
    };
    assert_eq!(
        (
            linear_srgb_to_oklch(near_grey).1,
            linear_srgb_to_oklch(near_grey).2
        ),
        (0.0, 0.0)
    );
    assert!(linear_srgb_to_oklch(from_bytes([255, 0, 0, 255])).1 > 0.2);
}

#[test]
fn unauthored_base_hue_chroma_sweep_meets_every_role_pair() {
    for hue in (0..360).step_by(15) {
        for chroma in [0.0, 0.04, 0.12, 0.2, 0.4] {
            for mode in [Mode::Light, Mode::Dark] {
                let mut doc = document();
                let palette = doc.v1.palette.as_mut().unwrap();
                palette.bases.insert(
                    "sweep".into(),
                    crate::palette_recipe::BaseColour {
                        name: "Sweep".into(),
                        h: f64::from(hue),
                        c: chroma,
                    },
                );
                let colours = palette.generate("sweep", mode.name()).unwrap();
                for block in &mut doc.v1.modifiers {
                    if block
                        .when
                        .get(&crate::ModifierAxis::Scheme)
                        .map(String::as_str)
                        == Some("forest")
                        && block
                            .when
                            .get(&crate::ModifierAxis::Mode)
                            .map(String::as_str)
                            == Some(mode.name())
                    {
                        block.primitives.colors.extend(colours.clone());
                    }
                }
                for contrast in [Contrast::Normal, Contrast::High] {
                    let result = crate::compile_desktop_context(
                        &doc,
                        DesignContext {
                            scheme: Scheme::Forest,
                            mode,
                            contrast,
                            ..Default::default()
                        },
                    );
                    let DesignCompileResult::Success(compiled) = result else {
                        panic!("h={hue} c={chroma} {mode:?} {contrast:?}: {result:?}")
                    };
                    let d = compiled.candidate.dictionary();
                    let accent = d.colours.primitives["palette.accent.default"];
                    let roles =
                        Roles::resolve(d, mode, contrast, crate::scale::DEFAULT_STRENGTH, accent)
                            .unwrap_or_else(|error| {
                                panic!("h={hue} c={chroma} {mode:?} {contrast:?}: {error}")
                            });
                    for pair in PAIRS {
                        let actual = pair.measure(
                            roles.values[pair.foreground].colour,
                            roles.values[pair.background].colour,
                        );
                        assert!(
                            actual >= pair.floor_at(contrast),
                            "h={hue} c={chroma} {mode:?} {contrast:?} {}/{}: {actual} < {}",
                            pair.foreground,
                            pair.background,
                            pair.floor_at(contrast)
                        );
                    }
                }
            }
        }
    }
}
