use std::collections::BTreeMap;
use toolkit::Theme;

#[test]
fn s7_editor_and_ansi_are_equal_except_named_semantic_ink_moves() {
    let parse = |text: &str| {
        text.lines()
            .map(|line| {
                let (k, v) = line.rsplit_once(',').unwrap();
                (k.to_owned(), v.to_owned())
            })
            .collect::<BTreeMap<_, _>>()
    };
    let before = parse(include_str!("fixtures/s7-editor-before.csv"));
    let changes = parse(include_str!("fixtures/s7-editor-changes.csv"));
    assert_eq!(before.len(), 6 * 2 * 45);
    let mut differences = vec![];
    let mut accepted = 0;
    let mut checked = 0;
    for scheme in design::Scheme::REVISION_ONE {
        for mode in design::Mode::ALL {
            let theme = Theme::for_context(design::DesignContext {
                scheme,
                mode,
                style: Some(design::Style::Adwaita),
                ..Default::default()
            });
            let palette = editor::Palette::from_theme(&theme);
            let roles = toolkit::style::roles(&theme);
            assert_eq!(
                palette.background,
                toolkit::style::colour(roles.colour("surface").unwrap()).lerp_to_gamma(
                    toolkit::style::colour(roles.colour("accent").unwrap()),
                    editor::palette::TEXT_AREA_TINT
                )
            );
            for (name, c) in inventory(&palette) {
                let key = format!("{},{},{name}", scheme.name(), mode.name());
                let [r, g, b, a] = c.to_array();
                let after = format!("{r:02X}{g:02X}{b:02X}{a:02X}");
                let old = &before[&key];
                if old != &after {
                    // Background, default text and all sixteen ANSI defaults
                    // stay exact, including the independently ruled 6% tint.
                    assert!(
                        matches!(
                            name.as_str(),
                            "note"
                                | "agent"
                                | "highlight.1"
                                | "highlight.10"
                                | "highlight.11"
                                | "highlight.15"
                        ),
                        "unruled {key}: {old}->{after}"
                    );
                    let pair = format!("{old}->{after}");
                    if changes.get(&key) == Some(&pair) {
                        accepted += 1;
                    } else {
                        differences.push(format!("EDITOR_CHANGE {key},{pair}"));
                    }
                } else {
                    assert!(!changes.contains_key(&key), "stale {key}");
                }
                checked += 1;
            }
        }
    }
    assert_eq!(checked, before.len());
    assert_eq!(accepted, changes.len());
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

fn inventory(p: &editor::Palette) -> Vec<(String, egui::Color32)> {
    let mut out = vec![];
    for (name, c) in [
        ("background", p.background),
        ("text", p.text),
        ("gutter_text", p.gutter_text),
        ("current_line", p.current_line),
        ("selection", p.selection),
        ("caret", p.caret),
        ("separator", p.separator),
        ("human_other", p.human_other),
        ("agent", p.agent),
        ("error", p.error),
        ("warning", p.warning),
        ("note", p.note),
    ] {
        out.push((name.into(), c));
    }
    for (i, c) in p.highlight.iter().enumerate() {
        out.push((format!("highlight.{i}"), *c));
    }
    for (i, c) in p.ansi.iter().enumerate() {
        out.push((
            format!("ansi.{i}"),
            egui::Color32::from_rgb(c[0], c[1], c[2]),
        ));
    }
    out
}
