use super::*;
use std::collections::BTreeMap;

#[test]
fn s7_decor_colours_equal_the_oracle_except_named_role_moves() {
    let parse = |text: &str| {
        text.lines()
            .map(|line| {
                let (key, value) = line.rsplit_once(',').unwrap();
                (key.to_owned(), value.to_owned())
            })
            .collect::<BTreeMap<_, _>>()
    };
    let before = parse(include_str!("../tests/fixtures/s7-decor-before.csv"));
    let changes = parse(include_str!("../tests/fixtures/s7-decor-changes.csv"));
    let fitted = parse(include_str!("../tests/fixtures/day2-decor-changes.csv"));
    // Mark approved the post-walk muted-ink repair on 2026-12-13. Preserve
    // the historical oracles and account for every affected caption alias.
    let repaired = parse(include_str!(
        "../tests/fixtures/contrast-repair-decor-changes.csv"
    ));
    assert_eq!(before.len(), 6 * 2 * 3 * 45);
    let mut differences = vec![];
    let mut floors = vec![];
    let mut checked = 0;
    let mut accepted = 0;
    let mut fitted_checked = 0;
    let mut repaired_checked = 0;
    for scheme in design::Scheme::REVISION_ONE {
        for mode in design::Mode::ALL {
            let theme = theme::theme::Theme::for_context(DesignContext {
                scheme,
                mode,
                style: Some(design::Style::Adwaita),
                ..Default::default()
            });
            let roles = roles(&theme);
            for style in ChromeStyle::ALL {
                let chrome = ChromeTheme::from_read(
                    style,
                    theme.dictionary(),
                    &roles,
                    DecoFontFamily::SystemUi,
                    DecoFontWeight(400),
                    14.0,
                );
                for (name, colour) in inventory(&chrome) {
                    let key = format!("{},{},{style:?},{name}", scheme.name(), mode.name());
                    let [r, g, b, a] = rgba8(colour);
                    let mut after = format!("{r:02X}{g:02X}{b:02X}{a:02X}");
                    if let Some(change) = repaired.get(&key) {
                        let (previous, expected) = change.split_once("->").unwrap();
                        assert_eq!(after, expected, "{key} contrast repair");
                        after = previous.to_owned();
                        repaired_checked += 1;
                    }
                    if let Some(change) = fitted.get(&key) {
                        let (previous, expected) = change.split_once("->").unwrap();
                        assert_eq!(after, expected, "{key} fitted");
                        after = previous.to_owned();
                        fitted_checked += 1;
                    }
                    let old = &before[&key];
                    if old != &after {
                        let pair = format!("{old}->{after}");
                        if changes.get(&key) != Some(&pair) {
                            differences.push(format!("DECOR_CHANGE {key},{pair}"));
                        } else {
                            accepted += 1;
                        }
                    } else {
                        assert!(!changes.contains_key(&key), "stale change {key}");
                    }
                    checked += 1;
                }
                let p = chrome.palette;
                for (name, button) in [
                    ("close", &chrome.deco.buttons.close),
                    ("minimize", &chrome.deco.buttons.minimize),
                    ("maximize", &chrome.deco.buttons.maximize),
                ] {
                    let base = roles.colour("surface").unwrap();
                    for (state, fill, glyph) in [
                        ("idle", button.fill_idle, button.glyph),
                        ("hover", button.fill_hover, button.glyph_hover),
                        ("pressed", button.fill_pressed, button.glyph_hover),
                    ] {
                        // The renderer composites the overlay in gamma space.
                        let opaque = |c: Srgba| {
                            design::SrgbColour {
                                red: c.r as f64,
                                green: c.g as f64,
                                blue: c.b as f64,
                                alpha: 1.0,
                            }
                            .to_linear()
                        };
                        let bg = design::roles::gamma(base, opaque(fill), fill.a);
                        let ratio = design::roles::ratio(opaque(glyph), bg);
                        // Caption glyphs are graphical controls (3:1), not
                        // prose. Muted menu-title ink on a pressed accent
                        // overlay can fall below the text floor. Palette
                        // text below still requires 4.5:1.
                        if ratio < 3.0 {
                            floors.push(format!(
                                "{scheme:?}/{mode:?}/{style:?}/{name}/{state}: {:?}/{:?} {ratio}",
                                rgba8(glyph),
                                bg.to_srgba8()
                            ));
                        }
                    }
                }
                for (name, pair) in [
                    ("base", p.base),
                    ("secondary", p.secondary),
                    ("primary", p.primary),
                    ("destructive", p.destructive),
                    ("muted", p.muted),
                ] {
                    let linear = |c| {
                        let [r, g, b, a] = rgba8(c);
                        design::SrgbColour {
                            red: r as f64 / 255.0,
                            green: g as f64 / 255.0,
                            blue: b as f64 / 255.0,
                            alpha: a as f64 / 255.0,
                        }
                        .to_linear()
                    };
                    let ratio = design::roles::ratio(linear(pair.foreground), linear(pair.surface));
                    if ratio < 4.5 {
                        floors.push(format!(
                            "{scheme:?}/{mode:?}/{style:?} {name}: {:?}/{:?} {ratio}",
                            rgba8(pair.foreground),
                            rgba8(pair.surface)
                        ));
                    }
                }
                assert_eq!(
                    chrome.deco.colors.titlebar_focused,
                    srgba(roles.colour("surface").unwrap())
                );
                assert_eq!(
                    chrome.deco.colors.titlebar_unfocused,
                    chrome.deco.colors.titlebar_focused
                );
            }
        }
    }
    assert_eq!(checked, before.len());
    assert_eq!(
        repaired_checked,
        repaired.len(),
        "every repaired field is exercised"
    );
    assert_eq!(
        fitted_checked,
        fitted.len(),
        "every fitted field is exercised"
    );
    assert!(differences.is_empty(), "{}", differences.join("\n"));
    assert_eq!(
        accepted,
        changes.len(),
        "every named old/new pair is exercised"
    );
    assert!(floors.is_empty(), "DECOR_FLOORS\n{}", floors.join("\n"));
}

fn inventory(chrome: &ChromeTheme) -> Vec<(String, Srgba)> {
    let c = &chrome.deco.colors;
    let mut out = vec![];
    for (name, colour) in [
        ("titlebar_focused", c.titlebar_focused),
        ("titlebar_unfocused", c.titlebar_unfocused),
        ("titlebar_divider", c.titlebar_divider),
        ("title_text_focused", c.title_text_focused),
        ("title_text_unfocused", c.title_text_unfocused),
        ("border_focused", c.border_focused),
        ("border_unfocused", c.border_unfocused),
    ] {
        out.push((name.into(), colour));
    }
    for (name, b) in [
        ("close", &chrome.deco.buttons.close),
        ("minimize", &chrome.deco.buttons.minimize),
        ("maximize", &chrome.deco.buttons.maximize),
        ("menu", &chrome.deco.buttons.menu),
    ] {
        for (slot, colour) in [
            ("fill_idle", b.fill_idle),
            ("fill_hover", b.fill_hover),
            ("fill_pressed", b.fill_pressed),
            ("fill_unfocused", b.fill_unfocused),
            ("glyph", b.glyph),
            ("glyph_hover", b.glyph_hover),
        ] {
            out.push((format!("{name}.{slot}"), colour));
        }
    }
    let p = &chrome.palette;
    for (name, pair) in [
        ("base", p.base),
        ("secondary", p.secondary),
        ("primary", p.primary),
        ("destructive", p.destructive),
        ("muted", p.muted),
    ] {
        out.push((format!("palette.{name}.surface"), pair.surface));
        out.push((format!("palette.{name}.foreground"), pair.foreground));
    }
    for (name, c) in [
        ("border", p.border),
        ("ring", p.ring),
        ("outline_focused", p.outline_focused),
        ("outline_unfocused", p.outline_unfocused),
    ] {
        out.push((format!("palette.{name}"), c));
    }
    out
}
