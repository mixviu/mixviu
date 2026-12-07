// SPDX-License-Identifier: MIT OR Apache-2.0
//! One pre-wiring audit of every non-selection role, including the actual
//! #483 panel maths. Legacy misses are evidence; exhausted walks are errors.
use super::*;
use crate::colour_model::derivation::{linear_srgb_to_oklch, oklch_to_linear_srgb};

type AuditRow<'a> = (
    &'a str,
    &'a str,
    LinearRgba,
    f64,
    Vec<LinearRgba>,
    Vec<Role>,
);

fn hex(c: LinearRgba) -> String {
    let [r, g, b, a] = c.to_srgba8();
    format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
}

fn minimum(c: LinearRgba, backgrounds: &[LinearRgba]) -> f64 {
    backgrounds
        .iter()
        .map(|bg| ratio(c, *bg))
        .fold(f64::INFINITY, f64::min)
}

#[test]
fn every_non_selection_role_before_wiring() {
    let doc = crate::parse_design_source(
        crate::SourceIdentity::new("s2-all-role-audit"),
        crate::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    let mut exhausted = Vec::new();
    for scheme in [
        crate::Scheme::Ocean,
        crate::Scheme::Crimson,
        crate::Scheme::Stone,
        crate::Scheme::Forest,
        crate::Scheme::Sunset,
        crate::Scheme::Mono,
    ] {
        for mode in [Mode::Light, Mode::Dark] {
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
                let c = &d.colours;
                let scale = Scale::authored(c);
                let (_, bg, fg) = crate::surface::shared(c, mode);
                let accent = crate::resolved_accent_of(d).unwrap().to_linear().rendered();
                let over = hover(bg, fg);
                let raised = gamma(bg, fg, 0.06);
                let soft = gamma(bg, accent, 0.12);
                let surfaces = [bg, raised, over, soft];
                let status = |source| {
                    (0..=100)
                        .map(|i| gamma(source, fg, i as f32 / 100.0))
                        .find(|v| minimum(*v, &surfaces) >= 4.5)
                        .unwrap_or(fg)
                };
                let muted = [0.25, 0.2, 0.15, 0.1, 0.05]
                    .into_iter()
                    .map(|t| gamma(fg, bg, t))
                    .find(|v| minimum(*v, &surfaces) >= 4.5)
                    .unwrap_or(fg);
                let high = contrast == Contrast::High;
                for strength in crate::scale::STRENGTHS {
                    let resolved = Roles::resolve(d, mode, contrast, strength, accent).unwrap();
                    let tinted = scale.tinted(strength);
                    let surface = tinted.neutral[0];
                    // Hover/pressed use shipped arithmetic and have no new floor.
                    // Keep the old ink input here: repairing ink cannot move hover.
                    let hover = hover(surface, fg);
                    let soft_after = gamma(surface, accent, 0.12);
                    let ink_backgrounds = [surface, hover, soft_after];
                    let mut rows: Vec<AuditRow<'_>> = Vec::new();
                    let neutral = |start| {
                        (start..11)
                            .map(|i| Role::at(&tinted.neutral, i))
                            .collect::<Vec<_>>()
                    };
                    let accent_ramp = |start| {
                        (start..11)
                            .map(|i| Role::at(&tinted.accent, i))
                            .collect::<Vec<_>>()
                    };
                    rows.push((
                        "ink",
                        "panel.foreground",
                        fg,
                        7.0,
                        vec![surface],
                        if high {
                            vec![terminal(mode)]
                        } else {
                            neutral(10)
                        },
                    ));
                    for (name, source, start, floor) in [
                        ("ink.muted", muted, 7, if high { 7.0 } else { 4.5 }),
                        (
                            "ink.faint",
                            c.pairs["muted"].rendered_foreground,
                            6,
                            if high { 4.5 } else { 3.0 },
                        ),
                    ] {
                        let mut ramp = neutral(start);
                        if high {
                            ramp.push(terminal(mode));
                        }
                        rows.push((
                            name,
                            if name == "ink.muted" {
                                "panel.muted"
                            } else {
                                "pair.muted.foreground"
                            },
                            source,
                            floor,
                            vec![surface],
                            ramp,
                        ));
                    }
                    rows.push((
                        "border",
                        "panel.border",
                        c.non_text["border"].value,
                        if high { 3.0 } else { 1.3 },
                        vec![surface],
                        neutral(3),
                    ));
                    for (name, source, start) in [
                        ("accent", status(accent), 5),
                        ("accent.hover", c.primitives["palette.accent.hover"], 6),
                        ("focus", c.non_text["ring"].value, 5),
                    ] {
                        rows.push((
                            name,
                            if name == "accent" {
                                "panel.accent"
                            } else if name == "focus" {
                                "non_text.ring"
                            } else {
                                "palette.accent.hover"
                            },
                            source,
                            3.0,
                            vec![surface],
                            accent_ramp(start),
                        ));
                    }
                    for name in ["accent.ink", "link"] {
                        let mut ramp = accent_ramp(5);
                        if high {
                            ramp.push(terminal(mode));
                        }
                        rows.push((
                            name,
                            "panel.accent",
                            status(accent),
                            if high { 7.0 } else { 4.5 },
                            ink_backgrounds.to_vec(),
                            ramp,
                        ));
                    }
                    let knockout = c.pairs["primary"].rendered_foreground;
                    let accent_after = accent_ramp(5)
                        .into_iter()
                        .find(|r| ratio(surface, r.colour) >= 3.0)
                        .unwrap();
                    rows.push((
                        "on.accent",
                        "pair.primary.foreground",
                        knockout,
                        4.5,
                        vec![accent_after.colour],
                        vec![
                            terminal(mode),
                            terminal(if mode == Mode::Dark {
                                Mode::Light
                            } else {
                                Mode::Dark
                            }),
                        ],
                    ));
                    for name in ["danger", "warning", "success"] {
                        let seed = c.primitives[&format!("status.{name}")];
                        let source = if name == "success" {
                            seed
                        } else {
                            d.chrome
                                .as_ref()
                                .and_then(|chrome| chrome.get(name))
                                .unwrap_or(if name == "danger" {
                                    c.pairs["destructive"].rendered_surface
                                } else {
                                    fg
                                })
                        };
                        let ramp = vec![resolved.values[name]];\n
                        let (l, ch, h) = linear_srgb_to_oklch(seed);
                        let end = if mode == Mode::Dark { 1.0 } else { 0.0 };
                        let ramp = (5..11)
                            .map(|i| {
                                let t = f64::from(STEPS[i] - 500) / 450.0;
                                Role {
                                    colour: oklch_to_linear_srgb(
                                        l + (end - l) * t,
                                        ch * (1.0 - t),
                                        h,
                                        1.0,
                                    )
                                    .unwrap(),
                                    step: Some(STEPS[i]),
                                }
                            })
                            .collect();
                        rows.push((
                            name,
                            "panel.status",
                            status(source),
                            if high { 7.0 } else { 4.5 },
                            vec![surface, gamma(surface, fg, 0.06), hover, soft_after, resolved.selection.fill.colour, resolved.selection.hover.colour],
                            ramp,
                        ));
                    }
                    for (name, origin, before, floor, backgrounds, ramp) in rows {
                        let before_ratio = minimum(before, &backgrounds);
                        let candidate = ramp
                            .iter()
                            .find(|r| minimum(r.colour, &backgrounds) >= floor);
                        let needs_walk = before_ratio < floor
                            || (name == "ink" && high && before != terminal(mode).colour);
                        let needs_walk = needs_walk || ["danger", "warning", "success"].contains(&name);
                        let after = if needs_walk {
                            candidate.copied()
                        } else {
                            Some(Role {
                                colour: before,
                                step: None,
                            })
                        };
                        println!(
                            "ROLE_AUDIT {scheme:?} {mode:?} {contrast:?} strength={strength} role={name} origin={origin} before={} before_ratio={before_ratio:.6} floor={floor} changed={needs_walk} after={} after_ratio={:.6} step={:?} ramp_max={:.6}",
                            hex(before),
                            after.map_or("NONE".into(), |r| hex(r.colour)),
                            after.map_or(0.0, |r| minimum(r.colour, &backgrounds)),
                            after.and_then(|r| r.step),
                            ramp.iter()
                                .map(|r| minimum(r.colour, &backgrounds))
                                .fold(0.0, f64::max)
                        );
                        if after.is_none() {
                            exhausted.push(format!(
                                "{scheme:?} {mode:?} {contrast:?} strength={strength} {name}"
                            ));
                        }
                    }
                    for (name, value) in [
                        ("surface", bg),
                        ("hover", over),
                        ("pressed", pressed(d)),
                        ("accent.soft", soft),
                        ("shadow", c.primitives["chrome.shade.shadow"]),
                        ("scrim", c.primitives["chrome.shade.scrim"]),
                        ("hover.border", bg),
                    ] {
                        println!(
                            "ROLE_NO_FLOOR {scheme:?} {mode:?} {contrast:?} strength={strength} role={name} before={}",
                            hex(value)
                        );
                    }
                    for (i, v) in tinted.neutral.iter().enumerate() {
                        let lum = |v: LinearRgba| {
                            let v = v.rendered();
                            0.2126 * v.red + 0.7152 * v.green + 0.0722 * v.blue
                        };
                        assert!(
                            if mode == Mode::Dark {
                                lum(surface) <= lum(*v)
                            } else {
                                lum(surface) >= lum(*v)
                            },
                            "surface is not extreme"
                        );
                        println!(
                            "SURFACE_STEP {scheme:?} {mode:?} {contrast:?} strength={strength} step={} colour={} surface_ratio={:.6}",
                            STEPS[i],
                            hex(*v),
                            ratio(surface, *v)
                        );
                    }
                }
            }
        }
    }
    assert!(
        exhausted.is_empty(),
        "roles exhaust their permitted ramp:\n{}",
        exhausted.join("\n")
    );
}
