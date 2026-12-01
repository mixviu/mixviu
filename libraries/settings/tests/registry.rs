// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! The generated `settings.describe` against its golden: one key per line.
//! A change to a key's kind, default, class, page or label shows here as a
//! one-line diff. To accept a change, replace the golden with the text this
//! test prints between the markers.

const GOLDEN: &str = include_str!("registry_describe.golden");

#[test]
fn page_order_is_bounded_unique_and_retains_uninstalled_identifiers() {
    use serde_json::json;
    use settings::registry::{Values, apply};
    for pages in [
        json!(["bad page"]),
        json!([""]),
        json!(vec!["page"; 33]),
        json!(["same", "same"]),
    ] {
        assert!(
            apply(
                &Values::new(),
                &Values::from([("shell.panels.bottom.pages".into(), pages)]),
                &[]
            )
            .is_err()
        );
    }
    let values = Values::from([
        (
            "shell.panels.top.pages".into(),
            json!(["scene-uninstalled"]),
        ),
        (
            "shell.panels.bottom.pages".into(),
            json!(["scene-uninstalled"]),
        ),
    ]);
    assert!(apply(&Values::new(), &values, &[]).is_err());
    let values = Values::from([(
        "shell.panels.bottom.pages".into(),
        json!(["scene-uninstalled", "settings.appearance"]),
    )]);
    assert_eq!(apply(&Values::new(), &values, &[]).unwrap(), values);
}

#[test]
fn decorations_defaults_follow_registry() {
    let value = settings::registry::effective(&Default::default(), "window.decorations").unwrap();
    assert_eq!(value, design::RequestedDecorations::default().name());
    // Prefs takes its defaults from settings.describe (#357), so the
    // registry default above is the one Prefs shows; describe-test.mix
    // covers that path.
}

#[test]
fn describe_matches_the_golden() {
    let described = settings::registry::describe(None);
    let lines: Vec<String> = described["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| serde_json::to_string(key).unwrap())
        .collect();
    let actual = lines.join("\n") + "\n";
    if actual != GOLDEN {
        println!("--- registry_describe.golden ---\n{actual}--- end ---");
        let expected: Vec<&str> = GOLDEN.lines().collect();
        for (n, line) in lines.iter().enumerate() {
            if expected.get(n) != Some(&line.as_str()) {
                panic!(
                    "line {}: expected {:?}\n actual {line}",
                    n + 1,
                    expected.get(n)
                );
            }
        }
        panic!(
            "the golden has {} lines, describe {}",
            expected.len(),
            lines.len()
        );
    }
}
