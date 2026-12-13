// SPDX-License-Identifier: MIT OR Apache-2.0
//! Frozen exporter output from the S7 discovery probe before projection.
use super::*;
use crate::{Scheme, Style};

#[test]
fn s7_export_projection_preserves_keys_and_names_every_look_change() {
    let before: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/s7-export-before.json")).unwrap();
    let changes: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/s7-export-changes.json")).unwrap();
    let fitted: serde_json::Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/day2-export-changes.json"
    ))
    .unwrap();
    // Mark approved the post-walk contrast repair on 2026-12-13.
    let repaired: serde_json::Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/contrast-repair-approved.json"
    ))
    .unwrap();
    let document = crate::parse_design_source(
        crate::SourceIdentity::new("embedded"),
        crate::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    for scheme in Scheme::REVISION_ONE {
        for mode in Mode::ALL {
            let key = format!("{}/{}", scheme.name(), mode.name());
            let after = desktop_palette(
                &document,
                &DesignContext {
                    scheme,
                    mode,
                    style: Some(Style::Adwaita),
                    ..Default::default()
                },
                &Default::default(),
                &Default::default(),
            )
            .unwrap();
            let after = serde_json::to_value(after).unwrap();
            // Keep the S7 discovery specimen immutable. The separate day-2
            // ledger pins only the listed fitted-primitive consequences.
            let mut after = after;
            if let Some(entries) = repaired[&key].as_object() {
                for (pointer, values) in entries {
                    let actual = after.pointer_mut(pointer).expect("repaired export field");
                    assert_eq!(*actual, values[1], "{key}{pointer} contrast repair");
                    *actual = values[0].clone();
                }
            }
            if let Some(entries) = fitted[&key].as_object() {
                for (pointer, values) in entries {
                    let actual = after.pointer_mut(pointer).expect("fitted export field");
                    assert_eq!(*actual, values[1], "{key}{pointer} fitted");
                    *actual = values[0].clone();
                }
            }
            // These exporters still use the same retained COSMIC derivation.
            assert_eq!(before[&key]["toolkit"], after["toolkit"], "{key} GTK/Qt");
            let old = before[&key]["flat"].as_object().unwrap();
            let new = after["flat"].as_object().unwrap();
            assert_eq!(
                old.keys().collect::<Vec<_>>(),
                new.keys().collect::<Vec<_>>(),
                "{key} keys"
            );
            let mut seen = 0;
            for (name, today) in old {
                let change = &changes[&key][name];
                if change.is_null() {
                    assert_eq!(today, &new[name], "{key}/{name}");
                } else {
                    // One surface: canvas/card; drawn selection: row/soft;
                    // S7a rulings: faint repair, muted clamps, selection ink,
                    // primary ink. No other export changes are accepted.
                    assert!(
                        matches!(
                            name.as_str(),
                            "canvas"
                                | "card"
                                | "row_selected"
                                | "accent_soft"
                                | "text_faint"
                                | "text_dim"
                                | "accent_text"
                                | "primary_text"
                                | "warning"
                                | "danger"
                                | "caption_close"
                        ),
                        "unruled {key}/{name}"
                    );
                    assert_eq!(today, &change[0], "{key}/{name} old");
                    assert_eq!(&new[name], &change[1], "{key}/{name} new");
                    seen += 1;
                }
            }
            assert_eq!(seen, changes[&key].as_object().unwrap().len());
        }
    }
}
