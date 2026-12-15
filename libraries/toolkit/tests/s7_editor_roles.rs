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
    let fitted = parse(include_str!("fixtures/day2-editor-changes.csv"));
    let repaired: serde_json::Value = serde_json::from_str(include_str!(
        "../../design/tests/fixtures/contrast-repair-approved.json"
    ))
    .unwrap();
    let muted_highlights = [
        editor::HlClass::Comment,
        editor::HlClass::Punctuation,
        editor::HlClass::Meta,
    ]
    .map(|class| format!("highlight.{}", class as usize));
    let mut fitted_checked = 0;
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
            let repaired_muted =
                repaired[format!("{}/{}", scheme.name(), mode.name())].get("/flat/text_dim");
            assert_eq!(
                palette.background,
                editor::palette::text_area_background(
                    toolkit::style::colour(roles.colour("surface").unwrap()),
                    toolkit::style::colour(roles.colour("accent").unwrap()),
                )
            );
            for (name, c) in inventory(&palette) {
                let key = format!("{},{},{name}", scheme.name(), mode.name());
                let [r, g, b, a] = c.to_array();
                let mut after = format!("{r:02X}{g:02X}{b:02X}{a:02X}");
                if let Some(change) = repaired_muted
                    && (name == "note" || muted_highlights.contains(&name))
                {
                    // Mark approved this shared muted-ink repair on 2026-12-13.
                    let previous = change[0].as_str().unwrap().trim_start_matches('#');
                    let current = change[1].as_str().unwrap().trim_start_matches('#');
                    assert_eq!(after, current, "contrast repair {key}");
                    after = previous.to_owned();
                }
                if let Some(change) = fitted.get(&key) {
                    assert!(!name.starts_with("ansi."));
                    let (previous, current) = change.split_once("->").unwrap();
                    assert_eq!(after, current, "day-2 {key}");
                    after = previous.to_owned();
                    fitted_checked += 1;
                }
                let old = &before[&key];
                if old != &after {
                    // Main's #616 Round 2 replaces the earlier 6% tint with
                    // hue-only near-black/white. Its background-derived slots
                    // and S7's semantic ink moves are named old/new exceptions.
                    assert!(
                        !matches!(name.as_str(), "text" | "caret" | "human_other"),
                        "unruled {key}: {old}->{after}"
                    );
                    let pair = format!("{old}->{after}");
                    if changes.get(&key) == Some(&pair) {
                        accepted += 1;
                    } else {
                        differences.push(format!("EDITOR_CHANGE {key},{pair}"));
                    }
                } else {
                    if changes.contains_key(&key) {
                        differences.push(format!("EDITOR_STALE {key}"));
                    }
                }
                checked += 1;
            }
        }
    }
    assert_eq!(checked, before.len());
    assert!(differences.is_empty(), "{}", differences.join("\n"));
    assert_eq!(accepted, changes.len());
    assert_eq!(fitted_checked, fitted.len());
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
