// SPDX-License-Identifier: MIT OR Apache-2.0
//! The live desktop's six colour families feed the retained tint derivation.
//! Historical design compilation and authored sources keep their own colours.
use crate::colour_model::derivation::{gamut_map_oklch, linear_srgb_to_oklch};
use crate::derive::{DerivedTheme, Seeds};
use crate::{
    DesignContext, DesignV1Source, LinearRgba, Mode, ResolvedDictionary, Scheme, SrgbColour,
};

pub fn is_family(scheme: Scheme) -> bool {
    matches!(
        scheme,
        Scheme::Ocean
            | Scheme::Crimson
            | Scheme::Stone
            | Scheme::Forest
            | Scheme::Sunset
            | Scheme::Mono
    )
}

/// Carry the four derived inputs on the internal context, so existing
/// direct derivation readers (including Preferences) share the same seeds.
pub fn context(
    document: &crate::DesignSourceDocument,
    mut context: DesignContext,
) -> DesignContext {
    context.scheme = context.scheme.current();
    if is_family(context.scheme) {
        let baseline = crate::compile_design_context(document, context.clone());
        if let crate::DesignCompileResult::Success(compiled) = baseline {
            let family = seeds(
                compiled.candidate.dictionary(),
                context.mode,
                context.scheme,
            );
            (context.accent, context.tints) = crate::seeds::tint_batch(&family);
        }
    }
    context
}

/// Retain the family's neutral hue, accent and text seeds. The dark neutral
/// anchor occupies the legacy swatches' visible lightness/chroma band rather
/// than the almost-black authored endpoint. Mono remains achromatic.
pub fn seeds(dictionary: &ResolvedDictionary, mode: Mode, scheme: Scheme) -> Seeds {
    let p = &dictionary.colours.primitives;
    let neutral = crate::desktop_palette::family_colour(
        scheme,
        p[if mode == Mode::Dark {
            "palette.background.elevated"
        } else {
            "palette.background.2"
        }],
        true,
    );
    let accent = crate::desktop_palette::family_colour(scheme, p["palette.accent.default"], false);
    let (l, c, h) = linear_srgb_to_oklch(neutral);
    // Interpolate the dark neutral ramp at the legacy #203040 swatch's
    // lightness band. Its elevated anchor alone is too light for the
    // high-contrast transient-ink floors.
    let l = if mode == Mode::Dark { 0.30 } else { l };
    let (_, accent_chroma, _) = linear_srgb_to_oklch(accent);
    let chroma = if accent_chroma < 0.00001 {
        0.0
    } else {
        c.max(0.036)
    };
    let [red, green, blue] = gamut_map_oklch(l, chroma, h, 64);
    let background = SrgbColour::from_linear(LinearRgba {
        red,
        green,
        blue,
        alpha: 1.0,
    });
    Seeds {
        bg_color: Some(background),
        // Derive the container from the same neutral ramp, as an auto
        // container did after a window swatch click.
        primary_container_bg: None,
        neutral_tint: Some(SrgbColour::from_linear(accent)),
        text_tint: Some(SrgbColour::from_linear(p["palette.foreground.default"])),
        accent: Some(SrgbColour::from_linear(accent)),
        ..Seeds::default()
    }
}

pub fn theme(dictionary: &ResolvedDictionary, context: &DesignContext) -> DerivedTheme {
    crate::derive::derive(
        &seeds(dictionary, context.mode, context.scheme),
        context.mode,
        context.contrast,
        &Default::default(),
    )
}

fn floor(colour: SrgbColour, backgrounds: &[SrgbColour], minimum: f64) -> SrgbColour {
    let clears = |c: SrgbColour| {
        backgrounds.iter().all(|bg| {
            crate::contrast_ratio(c.to_linear().rendered(), bg.to_linear().rendered()) >= minimum
        })
    };
    if clears(colour) {
        return colour;
    }
    let (l, c, h) = linear_srgb_to_oklch(colour.to_linear());
    (1..=1000)
        .flat_map(|i| [l + f64::from(i) / 1000.0, l - f64::from(i) / 1000.0])
        .filter(|l| (0.0..=1.0).contains(l))
        .map(|l| {
            let [red, green, blue] = gamut_map_oklch(l, c, h, 64);
            SrgbColour::from_linear(LinearRgba {
                red,
                green,
                blue,
                alpha: 1.0,
            })
        })
        .chain([
            SrgbColour::from_linear(LinearRgba::BLACK),
            SrgbColour::from_linear(LinearRgba::WHITE),
        ])
        .find(|c| clears(*c))
        .expect("a neutral ramp reaches its contrast floor")
}

pub fn is_projected(dictionary: &ResolvedDictionary) -> bool {
    // This primitive is emitted only by the live compiler, never persisted.
    dictionary
        .colours
        .primitives
        .contains_key("desktop.control.ink")
}

/// The selected colour uses S2's raised surface and independent selection
/// border. Historical custom sources retain their existing panel projection.
pub fn grid_treatment(
    dictionary: &ResolvedDictionary,
    context: &DesignContext,
) -> (LinearRgba, LinearRgba) {
    let mode = context.mode;
    if is_projected(dictionary) {
        let accent = context
            .accent
            .resolve(mode)
            .or_else(|| crate::resolved_accent_of(dictionary))
            .expect("desktop family accent")
            .to_linear();
        let roles = crate::roles::Roles::resolve_with_override(
            dictionary,
            mode,
            context.contrast,
            crate::scale::DEFAULT_STRENGTH,
            accent,
            Some(accent),
        )
        .expect("validated desktop family selection roles");
        return (
            roles.colour("raised").unwrap(),
            roles.selection.border.colour,
        );
    }
    let (_, background, foreground) = crate::surface::shared(&dictionary.colours, mode);
    let gamma = |a: LinearRgba, b: LinearRgba, t: f32| {
        let (a, b) = (a.to_srgba8(), b.to_srgba8());
        crate::Colour8(std::array::from_fn(|i| {
            ((1.0 - t) * f32::from(a[i]) + t * f32::from(b[i])).round() as u8
        }))
        .srgb()
        .to_linear()
    };
    let selected = dictionary.colours.pairs["primary"].rendered_surface;
    let raised = gamma(background, foreground, 0.06);
    let hover = gamma(background, foreground, 0.16);
    let soft = gamma(background, selected, 0.12);
    let accent = (0..=100)
        .map(|i| gamma(selected, foreground, i as f32 / 100.0))
        .find(|ink| {
            [background, raised, hover, soft]
                .into_iter()
                .all(|bg| crate::contrast_ratio(ink.rendered(), bg.rendered()) >= 4.5)
        })
        .unwrap_or(foreground);
    (raised, accent)
}

pub(crate) const DANGER_MARK_SEED: &str = "desktop.danger.mark";

pub(crate) fn complete(
    source: &mut DesignV1Source,
    dictionary: &ResolvedDictionary,
    context: &DesignContext,
) {
    let t = theme(dictionary, context);
    // Keep the destructive fill before the desktop tint rebinds it to the
    // retained palette's light red.
    let destructive = dictionary.colours.pairs["destructive"].rendered_surface;
    source.primitives.colors.insert(
        DANGER_MARK_SEED.into(),
        crate::seeds::oklch(SrgbColour::from_linear(destructive)),
    );
    // The source carries derivations, not authored chrome palettes. Bind the
    // runtime primitives here so the retained tint (including icon,
    // menu-highlight, control and selected ink) still supplies the roles.
    crate::seeds::bind_roles(source);
    for (name, from) in crate::seeds::ROLE_MAP {
        source
            .primitives
            .colors
            .insert(format!("chrome.{name}"), crate::seeds::oklch(from.pick(&t)));
    }
    for (name, from) in crate::seeds::SEMANTIC_MAP {
        source
            .primitives
            .colors
            .insert(name.into(), crate::seeds::oklch(from.pick(&t)));
    }
    // The legacy swatch derivation had no surface-separation contract.
    // Keep its resting tint exact and walk only the secondary semantic
    // surfaces far enough to retain the compiler's existing 1.25:1 floor.
    for name in ["palette.background.muted", "palette.background.elevated"] {
        let original = if name.ends_with("muted") {
            t.background.component.base
        } else {
            t.secondary.base
        };
        source.primitives.colors.insert(
            name.into(),
            crate::seeds::oklch(floor(original, &[t.background.base], 1.25)),
        );
    }
    let ring = crate::seeds::ring_safe_accent(&t);
    source
        .primitives
        .colors
        .insert("palette.accent.default".into(), crate::seeds::oklch(ring));
    if let Ok(surface) = crate::colour_model::derivation::control_pair_surface(
        t.primary.component.base.to_linear(),
        ring.to_linear(),
        t.background.base.to_linear(),
    ) {
        let backgrounds = [
            t.background.base,
            t.primary.base,
            SrgbColour::from_linear(surface),
        ];
        let achievable = [LinearRgba::BLACK, LinearRgba::WHITE]
            .into_iter()
            .map(|ink| {
                backgrounds
                    .iter()
                    .map(|bg| crate::contrast_ratio(ink, bg.to_linear().rendered()))
                    .fold(f64::INFINITY, f64::min)
            })
            .fold(0.0, f64::max);
        let ink = floor(
            t.background.on,
            &backgrounds,
            7.0_f64.min(achievable - 0.01),
        );
        source
            .primitives
            .colors
            .insert("desktop.control.ink".into(), crate::seeds::oklch(ink));
        if let Some(crate::source::PairSource::Derived { derive }) =
            source.semantics.pairs.get_mut("accent")
        {
            derive.args[3] = crate::source::RecipeArgumentSource::Colour {
                value: "desktop.control.ink".into(),
            };
        }
    }
    let high = context.contrast == crate::Contrast::High;
    // S2's resting-role floors use its single surface. Transient fills
    // have their own paired ink solve in the renderer.
    let surfaces = [t.background.base];
    let terminal = SrgbColour::from_linear(if context.mode == Mode::Dark {
        LinearRgba::WHITE
    } else {
        LinearRgba::BLACK
    });
    let text = if high {
        terminal
    } else {
        // Keep the family's neutral-950 endpoint available to S2's
        // selection solver. The swatch derivation's body ink is an
        // intermediate step, not the end of that ramp.
        floor(
            SrgbColour::from_linear(dictionary.colours.primitives["palette.foreground.default"]),
            &surfaces,
            7.0,
        )
    };
    source.primitives.colors.insert(
        "palette.foreground.default".into(),
        crate::seeds::oklch(text),
    );
    let derived_role = |name: &str| {
        crate::seeds::ROLE_MAP
            .iter()
            .find(|(role, _)| *role == name)
            .expect("retained derivation role")
            .1
            .pick(&t)
    };
    for (name, colour, minimum) in [
        ("text", text, 7.0),
        (
            "text_dim",
            derived_role("text_dim"),
            if high { 7.0 } else { 4.5 },
        ),
        (
            "text_faint",
            crate::derive::primitives::over(derived_role("text_faint"), t.background.base),
            if high { 4.5 } else { 3.0 },
        ),
        ("icon", t.icon_button.on, if high { 7.0 } else { 4.5 }),
        (
            "accent_text",
            t.accent_text_colour(),
            if high { 7.0 } else { 4.5 },
        ),
        (
            "separator",
            t.background.divider,
            if high { 3.0 } else { 1.3 },
        ),
        ("field_border", t.primary.divider, 3.0),
        ("danger", t.destructive.base, if high { 7.0 } else { 4.5 }),
        ("warning", t.warning.base, if high { 7.0 } else { 4.5 }),
    ] {
        source.primitives.colors.insert(
            format!("chrome.{name}"),
            crate::seeds::oklch(floor(colour, &surfaces, minimum)),
        );
    }
    for name in ["border", "input"] {
        if let Some(role) = source.semantics.non_text.get_mut(name) {
            role.value = "chrome.field_border".into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_six_tints_compile_and_body_and_icon_keep_their_floors() {
        let doc = crate::parse_design_source(
            crate::SourceIdentity::new("desktop-tints"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        let mut failures = Vec::new();
        for mode in Mode::ALL {
            for contrast in [crate::Contrast::Normal, crate::Contrast::High] {
                for scheme in [
                    Scheme::Ocean,
                    Scheme::Crimson,
                    Scheme::Stone,
                    Scheme::Forest,
                    Scheme::Sunset,
                    Scheme::Mono,
                ] {
                    let context = DesignContext {
                        scheme,
                        mode,
                        contrast,
                        ..Default::default()
                    };
                    let live = super::context(&doc, context.clone());
                    let result = crate::compile_desktop_context(&doc, context);
                    let crate::DesignCompileResult::Success(compiled) = result else {
                        failures.push(format!("{scheme:?} {mode:?} {contrast:?}: {result:?}"));
                        continue;
                    };
                    let d = compiled.candidate.dictionary();
                    let (_, bg, fg) = crate::surface::shared(&d.colours, mode);
                    let accent = live.accent.resolve(mode).unwrap().to_linear();
                    let background_lch = linear_srgb_to_oklch(bg);
                    let accent_lch = linear_srgb_to_oklch(accent);
                    println!(
                        "FAMILY_OKLCH {scheme:?} {mode:?} {contrast:?} background={background_lch:?} accent={accent_lch:?}"
                    );
                    if matches!(scheme, Scheme::Crimson | Scheme::Sunset) {
                        let target = if scheme == Scheme::Crimson {
                            350.0
                        } else {
                            35.0
                        };
                        assert!(
                            (background_lch.2 - target).abs() < 3.0,
                            "visible family background hue"
                        );
                        assert!((accent_lch.2 - target).abs() < 3.0, "family accent hue");
                        assert!(background_lch.1 >= 0.04, "visible on a dim monitor");
                    }
                    for strength in crate::scale::STRENGTHS {
                        let accent = live.accent.resolve(mode).unwrap().to_linear();
                        let roles = crate::roles::Roles::resolve_with_override(
                            d,
                            mode,
                            contrast,
                            strength,
                            accent,
                            Some(accent),
                        )
                        .expect("desktop S2 roles");
                        assert_eq!(
                            roles.colour("surface").unwrap().to_srgba8(),
                            bg.to_srgba8(),
                            "the measured tint is applied once: {scheme:?} {mode:?} {contrast:?} strength={strength}"
                        );
                        assert!(
                            crate::contrast_ratio(
                                roles.selection.border.colour.rendered(),
                                bg.rendered()
                            ) >= 3.0
                        );
                        assert!(
                            crate::contrast_ratio(
                                roles.selection.ink.colour.rendered(),
                                roles.selection.fill.colour.rendered()
                            ) >= if contrast == crate::Contrast::High {
                                7.0
                            } else {
                                4.5
                            }
                        );
                        let high = contrast == crate::Contrast::High;
                        let c = |n| roles.colour(n).unwrap();
                        let ratio = |a, b| crate::roles::ratio(c(a), c(b));
                        for (role, minimum) in [
                            ("ink", 7.0),
                            ("ink.muted", if high { 7.0 } else { 4.5 }),
                            ("ink.faint", 4.5),
                            // Resting card borders retain the house look;
                            // field/control outlines own the 3:1 contract.
                            ("border", 1.3),
                            ("border.strong", 3.0),
                            ("focus", 3.0),
                            ("accent", 3.0),
                            ("accent.hover", 3.0),
                        ] {
                            assert!(
                                ratio(role, "surface") >= minimum,
                                "{scheme:?} {mode:?} {contrast:?} {role}"
                            );
                        }
                        for role in ["accent.ink", "link"] {
                            for surface in ["surface", "hover", "accent.soft"] {
                                assert!(
                                    ratio(role, surface) >= if high { 7.0 } else { 4.5 },
                                    "{scheme:?} {mode:?} {contrast:?} {role}/{surface}"
                                );
                            }
                        }
                        for role in ["danger", "warning", "success"] {
                            if role != "success" {
                                let floor = if high { 7.0 } else { 4.5 };
                                for surface in ["surface", "hover"] {
                                    assert!(
                                        ratio(role, surface) >= floor,
                                        "{scheme:?} {mode:?} {contrast:?} {role}/{surface}"
                                    );
                                }
                                let today = d.chrome.as_ref().unwrap().get(role).unwrap();
                                if ["surface", "hover"]
                                    .iter()
                                    .all(|bg| crate::roles::ratio(today, c(bg)) >= floor)
                                {
                                    assert_eq!(c(role).to_srgba8(), today.to_srgba8());
                                }
                                continue;
                            }
                            for surface in [
                                "surface",
                                "raised",
                                "hover",
                                "accent.soft",
                                "selected",
                                "selected.hover",
                            ] {
                                assert!(
                                    ratio(role, surface) >= if high { 7.0 } else { 4.5 },
                                    "{scheme:?} {mode:?} {contrast:?} {role}/{surface}"
                                );
                            }
                        }
                    }
                    let icon = d.chrome.as_ref().unwrap().get("icon").unwrap();
                    let ratio = |ink| crate::contrast_ratio(bg.rendered(), ink);
                    println!(
                        "DESKTOP_TINT {scheme:?} {mode:?} {contrast:?} surface={:?} ink={:?} icon={:?} body_ratio={:.6} icon_ratio={:.6}",
                        bg.to_srgba8(),
                        fg.to_srgba8(),
                        icon.to_srgba8(),
                        ratio(fg),
                        ratio(icon)
                    );
                    assert!(ratio(fg) >= 7.0, "body");
                    assert!(
                        ratio(icon)
                            >= if contrast == crate::Contrast::High {
                                7.0
                            } else {
                                4.5
                            },
                        "icon"
                    );
                    let chrome = d.chrome.as_ref().unwrap();
                    for (role, minimum) in [
                        ("text", 7.0),
                        (
                            "text_dim",
                            if contrast == crate::Contrast::High {
                                7.0
                            } else {
                                4.5
                            },
                        ),
                        (
                            "text_faint",
                            if contrast == crate::Contrast::High {
                                4.5
                            } else {
                                3.0
                            },
                        ),
                        (
                            "separator",
                            if contrast == crate::Contrast::High {
                                3.0
                            } else {
                                1.3
                            },
                        ),
                        ("accent", 3.0),
                        (
                            "accent_text",
                            if contrast == crate::Contrast::High {
                                7.0
                            } else {
                                4.5
                            },
                        ),
                        ("danger", 4.5),
                        ("warning", 4.5),
                    ] {
                        let actual = ratio(chrome.get(role).unwrap().rendered());
                        if actual < minimum {
                            failures.push(format!(
                                "{scheme:?} {mode:?} {contrast:?}: {role} {actual:.6} < {minimum}"
                            ));
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
