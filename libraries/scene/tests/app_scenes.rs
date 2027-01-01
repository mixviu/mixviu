// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Every scene under `apps/` parses and resolves, as it must before the app host
//! can open it. `mix lint` reads a scene as data only, so a port that a widget
//! does not have was first seen as "Could not open application" on a desk.
//! The scenes under `share/scenes` have the same test in `engines/viu`.
//!
//! No model is needed: a port bound to one is checked by name here, and by
//! value when the app runs. The host's own checks of controls, templates and the
//! size of the model need a running app and are not made here.

use scene::{Diagnostic, Severity};
use std::path::{Path, PathBuf};

fn errors(source: &str) -> Vec<Diagnostic> {
    match scene::parse(source) {
        Ok(document) => scene::resolve(&document)
            .err()
            .unwrap_or_default()
            .into_iter()
            .filter(|d| d.severity == Severity::Error)
            .collect(),
        Err(diagnostics) => diagnostics,
    }
}

/// The scenes under `directory`: a file with a scene's name, whatever is in it, so
/// that a damaged header is a failure and not a scene less, and any other `.mix`
/// file that starts as one.
fn scenes(directory: &Path, found: &mut Vec<(PathBuf, String)>) {
    let entries = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", directory.display()));
    for entry in entries {
        let entry = entry.unwrap();
        let path = entry.path();
        // Of the entry itself, so a link is neither.
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            scenes(&path, found);
        } else if kind.is_file() && path.extension().is_some_and(|e| e == "mix") {
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes = std::fs::read(&path)
                .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
            if name == "scene.mix" || name.ends_with(".scene.mix") || bytes.starts_with(b"---\n") {
                let source = String::from_utf8(bytes)
                    .unwrap_or_else(|error| panic!("{} is not text: {error}", path.display()));
                found.push((path, source));
            }
        }
    }
}

#[test]
fn every_app_scene_parses_and_resolves() {
    let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps");
    let mut found = Vec::new();
    scenes(&apps, &mut found);
    // The composer's name is not a scene's, so only its first line makes it one.
    for name in [
        "bustap/scene.mix",
        "dopus/scene.mix",
        "email/scene.mix",
        "email/composer-scene.mix",
        "prefs/scene.mix",
        "term/scene.mix",
    ] {
        let path = apps.join(name);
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
    let refused = errors(&scene(", edge: \"dock\""));
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].code, "unknown-port");
    assert_eq!(refused[0].message, "unknown port edge on root");
}

/// Two faults that a look at the authored nodes alone does not show.
#[test]
fn a_damaged_header_and_a_conflict_in_bound_values_are_errors() {
    let scene = |header: &str| {
        format!(
            "---\n{header}\nname: probe\ncitizen: probe\nmodel: {{\"low\": 100}}\n---\n```mix\nroot: {{widget: \"text\", text: \"x\", min_width: \"= $model.low\", max_width: 80}}\n```\n"
        )
    };
    let refused = errors(&scene("scene: 1"));
    assert!(
        refused.iter().any(|d| d.code == "layout-conflict"),
        "{refused:?}"
    );
    let refused = errors(&scene("scne: 1"));
    assert!(
        refused.iter().any(|d| d.code == "missing-header"),
        "{refused:?}"
    );
}
