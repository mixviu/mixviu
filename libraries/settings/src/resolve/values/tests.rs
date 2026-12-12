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
            assert_eq!(
                Look::of(&values).appearance.style.as_deref(),
                Some("mixviu")
            );
            let doc = parsed(design::EMBEDDED_DEFAULT_SOURCE).unwrap();
            let design::DesignCompileResult::Success(result) = design::compile_design(
                &doc,
                design::DesignContext {
                    scheme: design::Scheme::from_name(scheme).unwrap(),
                    mode: design::Mode::from_name(mode).unwrap(),
                    style: Some(design::form::Form::Mixviu.style()),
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
#[test]
fn live_palette_uses_family_tints_without_rewriting_custom_sources() {
    let source = crate::EMBEDDED_DEFAULT_SOURCE;
    for mode in [super::Mode::Dark, super::Mode::Light] {
        let mut backgrounds = std::collections::BTreeSet::new();
        for scheme in ["ocean", "crimson", "stone", "forest", "sunset", "mono"] {
            let mut values = crate::registry::Values::new();
            if scheme != "mono" {
                values.insert("appearance.scheme".into(), scheme.into());
            }
            if mode == super::Mode::Light {
                values.insert("appearance.mode".into(), "light".into());
            }
            let current = super::palette(&values, source, Some(mode)).unwrap();
            let rendered = &current[mode.name()];
            assert_eq!(
                rendered["roles"]["chrome"],
                rendered["cosmic"]["builder"]["bg_color"]
            );
            assert!(backgrounds.insert(rendered["roles"]["chrome"].as_str().unwrap().to_owned()));
            values.insert("appearance.source".into(), source.into());
            let custom = super::palette(&values, source, Some(mode)).unwrap();
            assert_ne!(
                current[mode.name()]["roles"]["chrome"],
                custom[mode.name()]["roles"]["chrome"]
            );
            assert_eq!(values["appearance.source"], source);
        }
    }
}
