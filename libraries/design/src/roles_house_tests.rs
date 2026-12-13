// SPDX-License-Identifier: MIT OR Apache-2.0
//! Frozen before colours from the toolkit and viu S7a preflight samplers.
use super::*;
use crate::{DesignCompileResult, DesignContext, Scheme, SourceIdentity, Style};

fn status_change(scheme: Scheme, name: &str) -> (&'static str, &'static str) {
    let (warning, danger) = match scheme {
        Scheme::Ocean => ("#f4c0ab", "#f4bebc"),
        Scheme::Crimson => ("#feb79b", "#feb5b1"),
        Scheme::Stone => ("#fbbb9f", "#fbb9b4"),
        Scheme::Forest => ("#f6c0a4", "#f6bfb7"),
        Scheme::Sunset => ("#ffb799", "#ffb5ae"),
        Scheme::Mono => ("#f9bea6", "#f9bcb8"),
        _ => unreachable!(),
    };
    if name == "warning" {
        ("#ffa37d", warning)
    } else {
        ("#ffa09a", danger)
    }
}

#[test]
fn s7_status_ink_preserves_passing_values_and_first_step_on_both_surfaces() {
    let doc = crate::parse_design_source(
        SourceIdentity::new("s7-status-floor"),
        crate::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    for scheme in Scheme::REVISION_ONE {
        for mode in Mode::ALL {
            for contrast in Contrast::ALL {
                let DesignCompileResult::Success(compiled) = crate::compile_desktop_context(
                    &doc,
                    DesignContext {
                        scheme,
                        mode,
                        contrast,
                        ..Default::default()
                    },
                ) else {
                    panic!("compile {scheme:?}/{mode:?}/{contrast:?}")
                };
                let d = compiled.candidate.dictionary();
                let accent = crate::resolved_accent_of(d).unwrap().to_linear();
                let roles =
                    Roles::resolve(d, mode, contrast, crate::scale::DEFAULT_STRENGTH, accent)
                        .unwrap();
                for name in ["warning", "danger"] {
                    let today = d.chrome.as_ref().unwrap().get(name).unwrap();
                    let passes = |c| {
                        PAIRS
                            .iter()
                            .filter(|pair| pair.foreground == name)
                            .all(|pair| {
                                pair.measure(c, roles.colour(pair.background).unwrap())
                                    >= pair.floor_at(contrast)
                            })
                    };
                    let expected = (0..=100)
                        .map(|step| gamma(today, roles.colour("ink").unwrap(), step as f32 / 100.0))
                        .find(|c| passes(*c))
                        .unwrap();
                    let actual = roles.colour(name).unwrap();
                    assert_eq!(actual.to_srgba8(), expected.to_srgba8());
                    assert!(passes(actual));
                    if passes(today) {
                        assert_eq!(actual.to_srgba8(), today.to_srgba8());
                    }
                    if contrast == Contrast::Normal && actual.to_srgba8() != today.to_srgba8() {
                        assert_eq!(mode, Mode::Dark);
                        let (old, new) = status_change(scheme, name);
                        assert_eq!(
                            today.to_srgba8(),
                            crate::Colour8::from_hex(old).unwrap().0,
                            "{scheme:?}/{mode:?}/{name} before"
                        );
                        assert_eq!(
                            actual.to_srgba8(),
                            crate::Colour8::from_hex(new).unwrap().0,
                            "{scheme:?}/{mode:?}/{name} after"
                        );
                    }
                }
            }
        }
    }
}

// Columns: text_dim, text_faint, hover, pressed, card_border, field_border,
// separator, row_selected. The selection column is a translucent wash;
// equality is checked after compositing it on the shared surface.
const BEFORE: [[&str; 8]; 12] = [
    [
        "#032935",
        "#50717b",
        "#cce2ea",
        "#d2e6ec",
        "#a7bfc7",
        "#799098",
        "#b2ced7",
        "#006e8733",
    ],
    [
        "#b3c4c9",
        "#879ba1",
        "#425a62",
        "#576d73",
        "#51666d",
        "#657b82",
        "#364f57",
        "#3cbee133",
    ],
    [
        "#2b1312",
        "#75585d",
        "#d1adbd",
        "#edcddb",
        "#c7a2b0",
        "#997785",
        "#d5afbd",
        "#a00a6933",
    ],
    [
        "#cdbcba",
        "#a69093",
        "#6a4b5a",
        "#7a5f6c",
        "#745966",
        "#896d7a",
        "#5e414d",
        "#e6329b33",
    ],
    [
        "#2c221b",
        "#766a61",
        "#eadbd0",
        "#ecdfd5",
        "#c6b7ac",
        "#97887e",
        "#d5c5ba",
        "#69503733",
    ],
    [
        "#c6bfba",
        "#9e958c",
        "#635244",
        "#746659",
        "#6d5f53",
        "#827467",
        "#57483b",
        "#cdb9aa33",
    ],
    [
        "#0a2c14",
        "#55745d",
        "#d0e4d3",
        "#d5e7d8",
        "#aac1ae",
        "#7c9280",
        "#b7d0bb",
        "#1e733733",
    ],
    [
        "#b8c4ba",
        "#8d9b8f",
        "#495b4d",
        "#5e6d61",
        "#57675b",
        "#6b7b6e",
        "#3e5042",
        "#64b47833",
    ],
    [
        "#2e0d00",
        "#775548",
        "#cfada4",
        "#ebcdc5",
        "#c3a29a",
        "#997971",
        "#d5b0a6",
        "#af412333",
    ],
    [
        "#cfbcb3",
        "#a89088",
        "#6d4c44",
        "#7d6059",
        "#765a52",
        "#8c6e66",
        "#614239",
        "#f0826433",
    ],
    [
        "#252525",
        "#6c6c6c",
        "#dedede",
        "#e2e2e2",
        "#bababa",
        "#8c8c8c",
        "#c9c9c9",
        "#23232333",
    ],
    [
        "#c0c0c0",
        "#979797",
        "#565656",
        "#696969",
        "#626262",
        "#777777",
        "#4b4b4b",
        "#cdcdcd33",
    ],
];

// Round 2's normal-contrast exceptions to the frozen before colours.
// List every clamp explicitly so another context cannot silently change.
const MUTED_CLAMPS: &[(Scheme, Mode, &str, &str)] = &[
    (Scheme::Crimson, Mode::Light, "#2b1312", "#321a18"),
    (Scheme::Sunset, Mode::Light, "#2e0d00", "#4d1e04"),
];

#[test]
fn s7_selected_ink_recalibration_preserves_drawn_floor() {
    let doc = crate::parse_design_source(
        SourceIdentity::new("s7-selected-floor"),
        crate::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    let mut failures = Vec::new();
    for scheme in Scheme::REVISION_ONE {
        for mode in Mode::ALL {
            for contrast in [Contrast::Normal, Contrast::High] {
                let DesignCompileResult::Success(compiled) = crate::compile_desktop_context(
                    &doc,
                    DesignContext {
                        scheme,
                        mode,
                        contrast,
                        style: Some(Style::Adwaita),
                        ..Default::default()
                    },
                ) else {
                    panic!("compile {scheme:?}/{mode:?}/{contrast:?}")
                };
                let d = compiled.candidate.dictionary();
                let accent = crate::resolved_accent_of(d).unwrap().to_linear();
                let roles = Roles::resolve_with_override(
                    d,
                    mode,
                    contrast,
                    crate::scale::DEFAULT_STRENGTH,
                    accent,
                    Some(accent),
                )
                .unwrap();
                // Compile the retained derivation separately for each contrast;
                // normal-mode snapshots are not high-contrast before oracles.
                let today = d.chrome.as_ref().unwrap().get("accent_text").unwrap();
                let anchor = roles.selection.ink.colour;
                let fill = roles.colour("selected").unwrap();
                let ink = roles.colour("selected.ink").unwrap();
                let floor = PAIRS
                    .iter()
                    .find(|pair| pair.foreground == "selected.ink" && pair.background == "selected")
                    .unwrap()
                    .floor_at(contrast);
                let actual = ratio(ink, fill);
                let first = (0..=100)
                    .map(|step| gamma(today, anchor, step as f32 / 100.0))
                    .find(|c| ratio(*c, fill) >= floor)
                    .unwrap_or(anchor);
                if ratio(first, fill) >= floor {
                    assert_eq!(ink.to_srgba8(), first.to_srgba8());
                } else {
                    // Mark approved continuous repair beyond the retained
                    // Stone/Mono selection anchor on 2026-12-13.
                    assert!(actual >= floor);
                }
                if ratio(today, fill) >= floor {
                    assert_eq!(ink.to_srgba8(), today.to_srgba8());
                } else if ratio(anchor, fill) >= floor {
                    assert!(actual <= ratio(anchor, fill) + 0.005);
                }
                println!(
                    "S7_SELECTED_INK_FLOOR {scheme:?}/{mode:?}/{contrast:?} today={:?} ink={:?} anchor={:?} drawn_selected={:?} ratio={actual:.9}",
                    today.to_srgba8(),
                    ink.to_srgba8(),
                    anchor.to_srgba8(),
                    fill.to_srgba8()
                );
                if actual < floor {
                    failures.push(format!("{scheme:?}/{mode:?}/{contrast:?} selected.ink={:?} drawn_selected={:?}: {actual:.9} < {floor}", ink.to_srgba8(), fill.to_srgba8()));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn s7_toolkit_and_viu_before_colours_equal_recalibrated_roles() {
    // Mark approved these post-walk contrast changes on 2026-12-13.
    let repaired: serde_json::Value = serde_json::from_str(include_str!(
        "../tests/fixtures/contrast-repair-approved.json"
    )).unwrap();
    let fitted: serde_json::Value =
        serde_json::from_str(include_str!("../tests/fixtures/day2-export-changes.json")).unwrap();
    let doc = crate::parse_design_source(
        SourceIdentity::new("s7-house-equality"),
        crate::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    let mut differences = Vec::new();
    for (scheme_index, scheme) in Scheme::REVISION_ONE.into_iter().enumerate() {
        for (mode_index, mode) in [Mode::Light, Mode::Dark].into_iter().enumerate() {
            let DesignCompileResult::Success(compiled) = crate::compile_desktop_context(
                &doc,
                DesignContext {
                    scheme,
                    mode,
                    style: Some(Style::Adwaita),
                    ..Default::default()
                },
            ) else {
                panic!("compile {scheme:?}/{mode:?}")
            };
            let d = compiled.candidate.dictionary();
            assert!(crate::desktop_tint::is_projected(d));
            let accent = crate::resolved_accent_of(d).unwrap().to_linear();
            let roles = Roles::resolve_with_override(
                d,
                mode,
                Contrast::Normal,
                crate::scale::DEFAULT_STRENGTH,
                accent,
                Some(accent),
            )
            .unwrap();
            let (_, surface, ink) = crate::surface::shared(&d.colours, mode);
            let before = BEFORE[scheme_index * 2 + mode_index]
                .map(|hex| crate::SrgbColour::from_hex(hex).unwrap());
            // The six toolkit surface slots and both viu surface slots were
            // already equal; retain them alongside every recalibrated slot.
            let mut samples = vec![
                (
                    "chrome/canvas/card/field/dock/tab_strip; surface.background",
                    "surface",
                    surface,
                ),
                ("text; surface.foreground", "ink", ink),
            ];
            for (name, light, dark) in [
                ("danger", "#890418ff", "#ffa09aff"),
                ("warning", "#792c00ff", "#ffa37dff"),
                ("shadow", "#00000014", "#00000052"),
                ("scrim", "#0000006e", "#0000006e"),
            ] {
                let expected = if mode == Mode::Light { light } else { dark };
                samples.push((
                    name,
                    name,
                    crate::SrgbColour::from_hex(expected).unwrap().to_linear(),
                ));
            }
            // Fourth ruling: preserve the six passing contexts and pin the
            // first passing gamma step in the six repaired contexts.
            let selected_ink = [
                "#00657b", "#4ec4e4", "#960c62", "#ffb8d9", "#6a4f39", "#cdbaab", "#1a6a34",
                "#81c290", "#000000", "#f29982", "#222222", "#cecece",
            ][scheme_index * 2 + mode_index];
            samples.push((
                "selection text (fourth ruling)",
                "selected.ink",
                crate::SrgbColour::from_hex(selected_ink)
                    .unwrap()
                    .to_linear(),
            ));
            for (index, (legacy, role)) in [
                ("text_dim", "ink.muted"),
                ("text_faint", "ink.faint"),
                ("hover", "hover"),
                ("pressed", "pressed"),
                ("card_border", "border"),
                ("field_border/control.border", "border.strong"),
                ("separator", "separator"),
            ]
            .into_iter()
            .enumerate()
            {
                let mut expected = before[index].to_linear();
                if role == "ink.muted"
                    && let Some((_, _, old, new)) = MUTED_CLAMPS
                        .iter()
                        .find(|(s, m, _, _)| *s == scheme && *m == mode)
                {
                    assert_eq!(before[index], crate::SrgbColour::from_hex(old).unwrap());
                    expected = crate::SrgbColour::from_hex(new).unwrap().to_linear();
                    assert_eq!(expected.to_srgba8(), ink.to_srgba8());
                    println!("HOUSE_MUTED_CLAMP {scheme:?}/{mode:?} {old} -> {new}");
                }
                samples.push((legacy, role, expected));
            }
            // Frozen preflight washes are unmultiplied Color32 readbacks.
            // Reproduce Color32's quantised premultiply, then blend the two
            // premultiplied byte colours. The readback permits one LSB loss.
            let wash = before[7].to_srgba8();
            let bg = surface.to_srgba8();
            let mut selected = [0; 4];
            for i in 0..3 {
                let top = (f64::from(wash[i]) * f64::from(wash[3]) / 255.0).round();
                let bottom = (f64::from(bg[i]) * f64::from(255 - wash[3]) / 255.0).round();
                selected[i] = (top + bottom).min(255.0) as u8;
            }
            selected[3] = 255;
            samples.push((
                "row_selected over surface",
                "selected",
                from_bytes(selected),
            ));
            for (legacy, role, expected) in samples {
                let actual = roles.colour(role).unwrap().to_srgba8();
                let mut expected = expected.to_srgba8();
                if mode == Mode::Dark && matches!(role, "warning" | "danger") {
                    let (old, new) = status_change(scheme, role);
                    assert_eq!(expected, crate::Colour8::from_hex(old).unwrap().0);
                    expected = crate::Colour8::from_hex(new).unwrap().0;
                }
                let tolerance = u8::from(role == "selected");
                let export = match role {
                    "ink.muted" => "text_dim",
                    "ink.faint" => "text_faint",
                    "selected.ink" => "accent_text",
                    "selected" => "row_selected",
                    _ => role,
                };
                let key = format!("{}/{}", scheme.name(), mode.name());
                let pointer = format!("/flat/{export}");
                if let Some(change) = fitted[&key].get(&pointer) {
                    let old = crate::Colour8::from_hex(change[0].as_str().unwrap())
                        .unwrap()
                        .0;
                    assert!(
                        expected
                            .iter()
                            .zip(old)
                            .all(|(a, b)| a.abs_diff(b) <= tolerance)
                    );
                    expected = crate::Colour8::from_hex(change[1].as_str().unwrap())
                        .unwrap()
                        .0;
                }
                if let Some(change) = repaired[&key].get(&pointer) {
                    assert_eq!(expected, crate::Colour8::from_hex(change[0].as_str().unwrap()).unwrap().0);
                    expected = crate::Colour8::from_hex(change[1].as_str().unwrap()).unwrap().0;
                }
                if actual
                    .iter()
                    .zip(expected)
                    .any(|(a, b)| a.abs_diff(b) > tolerance)
                {
                    differences.push(format!(
                        "{scheme:?}/{mode:?} {legacy} -> {role}: {expected:?} -> {actual:?}"
                    ));
                }
                println!(
                    "HOUSE_ROLE {scheme:?}/{mode:?} {role} before={expected:?} after={actual:?}"
                );
            }
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

#[test]
fn projected_house_roles_keep_text_hierarchy_and_control_floor() {
    let doc = crate::parse_design_source(
        SourceIdentity::new("s7-house-floors"),
        crate::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    let mut failures = Vec::new();
    for scheme in Scheme::REVISION_ONE {
        for mode in Mode::ALL {
            for contrast in [Contrast::Normal, Contrast::High] {
                let DesignCompileResult::Success(compiled) = crate::compile_desktop_context(
                    &doc,
                    DesignContext {
                        scheme,
                        mode,
                        contrast,
                        style: Some(Style::Adwaita),
                        ..Default::default()
                    },
                ) else {
                    panic!("compile {scheme:?}/{mode:?}/{contrast:?}")
                };
                let d = compiled.candidate.dictionary();
                let accent = crate::resolved_accent_of(d).unwrap().to_linear();
                for strength in crate::scale::STRENGTHS {
                    let roles = Roles::resolve_with_override(
                        d,
                        mode,
                        contrast,
                        strength,
                        accent,
                        Some(accent),
                    )
                    .unwrap();
                    let c = |name| roles.colour(name).unwrap().rendered();
                    let ratios =
                        ["ink", "ink.muted", "ink.faint"].map(|name| ratio(c(name), c("surface")));
                    let context = format!("{scheme:?}/{mode:?}/{contrast:?} strength={strength}");
                    let epsilon = 0.005;
                    for (index, name) in ["ink >= muted", "muted >= faint"].into_iter().enumerate()
                    {
                        if ratios[index] + epsilon < ratios[index + 1] {
                            failures.push(format!("{context}: {name}: {ratios:?}"));
                        }
                    }
                    for pair in PAIRS.iter().filter(|pair| {
                        pair.background == "surface"
                            && [
                                "ink",
                                "ink.muted",
                                "ink.faint",
                                "danger",
                                "warning",
                                "border.strong",
                            ]
                            .contains(&pair.foreground)
                    }) {
                        let name = pair.foreground;
                        let actual = pair.measure(c(name), c(pair.background));
                        let floor = pair.floor_at(contrast);
                        if actual < floor {
                            failures.push(format!("{context}: {name} {actual:.9} < {floor}"));
                        }
                    }
                    if c("hover").to_srgba8() == c("surface").to_srgba8() {
                        failures.push(format!("{context}: hover equals surface"));
                    }
                    let hover_muted = roles.colour("hover.ink.muted").unwrap();
                    let muted = roles.colour("ink.muted").unwrap();
                    let hover_ratio = ratio(hover_muted, c("hover"));
                    if hover_ratio < 4.5 || hover_ratio > ratio(c("ink"), c("hover")) {
                        failures.push(format!(
                            "{context}: hover muted outside 4.5..ink: {hover_ratio:.9}"
                        ));
                    }
                    if ratio(muted, c("hover")) >= 4.5 {
                        if hover_muted != muted {
                            failures
                                .push(format!("{context}: already legible hover muted changed"));
                        }
                    } else {
                        let first = (0..=100)
                            .map(|step| {
                                gamma(muted, roles.colour("ink").unwrap(), step as f32 / 100.0)
                            })
                            .find(|colour| ratio(*colour, c("hover")) >= 4.5);
                        if first != Some(hover_muted) {
                            failures.push(format!(
                                "{context}: hover muted skipped its first passing step"
                            ));
                        }
                    }
                    println!("HOUSE_FLOORS {context}: {ratios:?}");
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
