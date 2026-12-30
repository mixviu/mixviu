// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Every scene under `apps/` passes the check that the app host makes when it
//! opens one. `mix lint` reads a scene as data only, so a port that a widget
//! does not have was first seen as "Could not open application" on a desk.
//! The scenes under `share/scenes` have the same test in `engines/viu`.
//!
//! No model is needed: a port bound to one is checked by name here, and by
//! value when the app runs.

use scene::{Diagnostic, Severity};
use std::path::{Path, PathBuf};

fn errors(source: &str) -> Vec<Diagnostic> {
    match scene::parse(source) {
        Ok(document) => scene::lint(&document)
            .into_iter()
            .filter(|d| d.severity == Severity::Error)
            .collect(),
        Err(diagnostics) => diagnostics,
    }
}

/// The `.mix` files under `directory` that start with a scene's headers.
fn scenes(directory: &Path, found: &mut Vec<(PathBuf, String)>) {
    let entries = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", directory.display()));
    for entry in entries {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            scenes(&path, found);
        } else if path.extension().is_some_and(|e| e == "mix") {
            let source = std::fs::read_to_string(&path).unwrap();
            let is_scene = source.strip_prefix("---\n").is_some_and(|rest| {
                rest.lines()
                    .take_while(|line| *line != "---")
                    .any(|line| line.starts_with("scene:"))
            });
            if is_scene {
                found.push((path, source));
            }
        }
    }
}

#[test]
fn every_app_scene_passes_the_check_of_the_app_host() {
    let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps");
    let mut found = Vec::new();
    scenes(&apps, &mut found);
    for app in ["bustap", "dopus", "email", "prefs", "term"] {
        let path = apps.join(app).join("scene.mix");
        assert!(
            found.iter().any(|(p, _)| *p == path),
            "{} was not found as a scene",
            path.display()
        );
    }
    let failures: Vec<String> = found
        .iter()
        .filter_map(|(path, source)| {
            let errors = errors(source);
            (!errors.is_empty()).then(|| {
                format!(
                    "{}: {}",
                    path.strip_prefix(&apps).unwrap().display(),
                    scene::format_diagnostics(&errors)
                )
            })
        })
        .collect();
    assert!(
        failures.is_empty(),
        "these app scenes would not open:\n{}",
        failures.join("\n")
    );
}

/// The fault that this test is for, with its definition bound as in an app.
#[test]
fn a_port_that_a_bound_control_does_not_have_is_an_error() {
    let scene = |ports: &str| {
        format!(
            "---\nscene: 1\nname: probe\ncitizen: probe\n---\n```mix\nroot: {{widget: \"control\", definition: \"= $model.counts\"{ports}}}\n```\n"
        )
    };
    assert_eq!(errors(&scene("")), []);
    let refused = errors(&scene(", fill: \"dock\""));
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].code, "unknown-port");
    assert_eq!(refused[0].message, "unknown port fill on root");
}
