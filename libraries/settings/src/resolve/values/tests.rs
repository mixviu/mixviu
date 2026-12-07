// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use serde_json::json;

#[test]
fn current_six_colours_resolve_with_the_house_form_and_their_own_accent() {
    for scheme in ["ocean", "crimson", "stone", "forest", "sunset", "mono"] {
        for mode in ["dark", "light"] {
            let values = registry::apply(
                &Values::new(),
                &Values::from([
                    ("appearance.scheme".into(), json!(scheme)),
                    ("appearance.mode".into(), json!(mode)),
                ]),
                &[],
            )
            .unwrap();
            let effective = resolve(&values, design::EMBEDDED_DEFAULT_SOURCE).unwrap();
            let desktop = &effective["desktop"];
            assert_eq!(desktop.scheme, scheme);
            assert_eq!(desktop.mode, mode);
            assert_eq!(desktop.style.as_deref(), Some("adwaita"));
            let doc = parsed(design::EMBEDDED_DEFAULT_SOURCE).unwrap();
            let design::DesignCompileResult::Success(result) = design::compile_design(
                &doc,
                design::DesignContext {
                    scheme: design::Scheme::from_name(scheme).unwrap(),
                    mode: design::Mode::from_name(mode).unwrap(),
                    style: Some(design::Style::Adwaita),
                    ..Default::default()
                },
            ) else {
                panic!("the house form must compile")
            };
            assert_eq!(desktop.accent, design::resolved_accent(&result.candidate));
        }
    }
}

#[test]
fn current_defaults_are_mono_and_retired_inputs_are_refused() {
    assert_eq!(
        resolve(&Values::new(), design::EMBEDDED_DEFAULT_SOURCE).unwrap()["desktop"].scheme,
        "mono"
    );
    for key in registry::theming::REMOVED {
        assert!(
            resolve(
                &Values::from([((*key).into(), json!("old"))]),
                design::EMBEDDED_DEFAULT_SOURCE
            )
            .is_err(),
            "{key}"
        );
    }
}
