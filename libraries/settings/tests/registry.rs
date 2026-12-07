// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! The generated `settings.describe` against its golden: one key per line.
//! A change to a key's kind, default, class, page or label shows here as a
//! one-line diff. To accept a change, replace the golden with the text this
//! test prints between the markers.

const GOLDEN: &str = include_str!("registry_describe.golden");

#[test]
fn shared_mono_size_default_range_description_and_compatibility_view() {
    use serde_json::json;
    use settings::{
        registry::{self, Values},
        view::{AppDomains, View},
    };
    assert_eq!(
        registry::effective(&Values::new(), "appearance.mono_size"),
        Some(json!(14.667))
    );
    let meta = registry::describe(Some("appearance"));
    let key = meta["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["path"] == "appearance.mono_size")
        .unwrap();
    assert!(key["used_when"].as_str().unwrap().contains("Term and Ced"));
    for size in [6.0, 16.67, 48.0] {
        let values = registry::apply(
            &Values::new(),
            &Values::from([("appearance.mono_size".into(), json!(size))]),
            &[],
        )
        .unwrap();
        assert_eq!(AppDomains::of(&values).terminal.font.size, size);
        assert_eq!(AppDomains::of(&values).ced.editor.font.size, size);
    }
    for bad in [json!(5.9), json!(48.1), json!("16.67"), json!(true)] {
        assert!(registry::check_value("appearance.mono_size", &bad).is_err());
    }
    assert!(
        registry::lookup("terminal.font.size").is_ok(),
        "legacy key remains readable"
    );
}

#[test]
fn narrow_form_is_validated_and_carried_by_the_live_look_topic() {
    use settings::{
        registry::{Values, apply},
        view::{Look, View},
    };
    assert_eq!(Look::of(&Values::new()).narrow_form, "drill_in");
    assert!(settings::topics::in_look("menu.narrow_form"));
    assert_eq!(
        settings::topics::prefix_of("menu.narrow_form"),
        Some("menu")
    );
    for form in ["drill_in", "accordion", "cascade"] {
        let changes = Values::from([("menu.narrow_form".into(), serde_json::json!(form))]);
        let values = apply(&Values::new(), &changes, &[]).unwrap();
        assert_eq!(Look::of(&values).narrow_form, form);
    }
    let changes = Values::from([("menu.narrow_form".into(), serde_json::json!("invalid"))]);
    assert!(apply(&Values::new(), &changes, &[]).is_err());
}

#[test]
fn side_records_use_whole_percentages_and_keep_common_defaults() {
    use serde_json::json;
    use settings::registry::{Values, apply, effective, lookup};
    for side in ["left", "right"] {
        let key = format!("shell.panels.{side}.width_pct");
        assert_eq!(effective(&Values::new(), &key), Some(json!(23)));
        let meta = settings::registry::describe_key(lookup(&key).unwrap().def);
        assert_eq!(
            (
                meta["min"].as_i64(),
                meta["max"].as_i64(),
                meta["step"].as_i64()
            ),
            (Some(5), Some(50), Some(1))
        );
        for pct in 5..=50 {
            assert!(
                apply(
                    &Values::new(),
                    &Values::from([(key.clone(), json!(pct))]),
                    &[]
                )
                .is_ok()
            );
        }
        for bad in [json!(4), json!(51), json!(5.5), json!("23"), json!(true)] {
            assert!(apply(&Values::new(), &Values::from([(key.clone(), bad)]), &[]).is_err());
        }
        assert_eq!(
            effective(&Values::new(), &format!("shell.panels.{side}.enabled")),
            Some(json!(false))
        );
        assert_eq!(
            effective(&Values::new(), &format!("shell.panels.{side}.edge")),
            Some(json!(side))
        );
        assert_eq!(
            effective(&Values::new(), &format!("shell.panels.{side}.pages")),
            Some(json!([]))
        );
        assert!(lookup(&format!("shell.panels.{side}.thickness")).is_err());
    }
}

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
