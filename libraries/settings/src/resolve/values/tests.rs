// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use serde_json::json;

#[test]
fn layout_sizes_report_the_tuned_caption_at_the_current_text_scale() {
    let values = registry::apply(
        &Values::new(),
        &Values::from([
            ("accessibility.text_scale".into(), json!(2.0)),
            ("tune.style.text_caption".into(), json!(12.0)),
        ]),
        &[],
    )
    .unwrap();
    let resolved = sizes(
        &values,
        design::EMBEDDED_DEFAULT_SOURCE,
        &["text_caption".to_owned()],
    )
    .unwrap();
    assert_eq!(resolved["text_caption"], 24.0);
}

#[test]
fn caption_and_body_sizes_follow_the_interface_size_alike() {
    let at = |size: Option<f64>| {
        let mut wanted = Values::new();
        if let Some(size) = size {
            wanted.insert("appearance.font_size".into(), json!(size));
        }
        let values = registry::apply(&Values::new(), &wanted, &[]).unwrap();
        let names = ["text_caption".to_owned(), "body_size".to_owned()];
        let sizes = sizes(&values, design::EMBEDDED_DEFAULT_SOURCE, &names).unwrap();
        (sizes["text_caption"], sizes["body_size"])
    };
    let (caption, body) = at(None);
    let (large_caption, large_body) = at(Some(18.0));
    assert!(large_body > body);
    assert!((large_caption / caption - large_body / body).abs() < 1e-6);
}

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

#[test]
fn detail_preserves_all_exporter_bytes_in_every_desktop_context() {
    for scheme in ["ocean", "crimson", "stone", "forest", "sunset", "mono"] {
        for contrast in ["normal", "high"] {
            let values = registry::apply(
                &Values::new(),
                &Values::from([
                    ("appearance.scheme".into(), json!(scheme)),
                    ("appearance.contrast".into(), json!(contrast)),
                ]),
                &[],
            )
            .unwrap();
            let plain = palette(&values, crate::EMBEDDED_DEFAULT_SOURCE, None).unwrap();
            let mut detailed =
                palette_with_detail(&values, crate::EMBEDDED_DEFAULT_SOURCE, None, true).unwrap();
            for mode in ["dark", "light"] {
                let detail = detailed[mode]
                    .as_object_mut()
                    .unwrap()
                    .remove("detail")
                    .unwrap();
                assert_eq!(
                    design::Colour8::from_hex(detail["roles"]["surface"]["hex"].as_str().unwrap())
                        .unwrap()
                        .0,
                    design::Colour8::from_hex(plain[mode]["roles"]["chrome"].as_str().unwrap())
                        .unwrap()
                        .0
                );
                assert_eq!(
                    detail["pairs"].as_array().unwrap().len(),
                    design::roles::PAIRS.len()
                );
            }
            assert_eq!(
                detailed, plain,
                "{scheme}/{contrast}: inspection changed an exporter field"
            );
        }
    }
}
