// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! `settings.palette` (key space v2 §5.2): the desktop look's palette per
//! mode, from `design::palette`, tagged with the record's identity.
use serde_json::{Value, json};
use settings::*;
use settingsd::{authority::Authority, service::dispatch, store::Store};
use std::collections::BTreeMap;

fn binding() -> Binding {
    Binding {
        instance: "fixture".into(),
        profile: "default".into(),
    }
}

fn authority(dir: &std::path::Path, values: registry::Values) -> Authority {
    let (store, data) = Store::create(dir, binding(), values).unwrap();
    Authority::new(store, data).unwrap()
}

fn palette(authority: &mut Authority, body: Value) -> Result<Value, Value> {
    dispatch(authority, "settings.palette", &body.to_string())
}

#[test]
fn both_modes_by_default_one_when_asked_tagged_with_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path(), registry::Values::new());
    let both = palette(&mut state, json!({"binding": binding()})).unwrap();
    assert_eq!(both["status"], "current");
    assert_eq!(both["incarnation"], json!(state.accepted.incarnation));
    assert_eq!(both["revision"], json!(state.accepted.revision));
    for mode in ["dark", "light"] {
        let one = &both["palette"][mode];
        assert_eq!(one["mode"], mode);
        assert_eq!(one["scheme"], "mono", "a new profile starts on Mono");
        // Mono uses the authored DCS family; COSMIC export is the closest map.
        assert_eq!(one["parity"], "closest");
        assert_eq!(one["roles"].as_object().unwrap().len(), 31);
        assert_eq!(one["swatches"].as_object().unwrap().len(), 9);
        assert!(one["cosmic"]["theme"].is_object());
        assert!(one["accent"].is_string());
    }
    let light = palette(&mut state, json!({"binding": binding(), "mode": "light"})).unwrap();
    let modes: Vec<&String> = light["palette"].as_object().unwrap().keys().collect();
    assert_eq!(modes, ["light"]);
    assert_eq!(light["palette"]["light"], both["palette"]["light"]);
}

#[test]
fn it_follows_the_authored_look() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(
        dir.path(),
        registry::Values::from([
            ("appearance.scheme".into(), json!("forest")),
            ("appearance.contrast".into(), json!("high")),
        ]),
    );
    let answer = palette(&mut state, json!({"binding": binding(), "mode": "dark"})).unwrap();
    let dark = &answer["palette"]["dark"];
    assert_eq!(dark["scheme"], "forest");
    assert_eq!(dark["contrast"], "high");
    assert_eq!(dark["parity"], "closest");

    // A change moves the answer's revision with it.
    let before = answer["revision"].clone();
    state
        .apply(ApplyRequest {
            binding: binding(),
            expected_incarnation: state.accepted.incarnation.clone(),
            expected_revision: state.accepted.revision,
            operation_id: "accent".into(),
            changes: BTreeMap::from([("appearance.contrast".into(), json!("normal"))]),
            reset: vec![],
            request_digest: None,
        })
        .unwrap();
    let after = palette(&mut state, json!({"binding": binding(), "mode": "dark"})).unwrap();
    assert_ne!(after["revision"], before);
    assert_eq!(after["palette"]["dark"]["contrast"], "normal");
}

/// Live exports use the family's accent seed, as native painting does under
/// ruling 11. The historical sealed interpretation remains authenticated;
/// each current mode still carries all 31 flattened roles.
#[test]
fn the_live_accent_follows_the_family_and_keeps_the_sealed_interpretation() {
    let key = registry::keys()
        .iter()
        .find(|key| key.path == "appearance.scheme")
        .unwrap();
    let registry::Kind::Enum(schemes) = &key.kind else {
        panic!("scheme choices must be an enum");
    };
    for scheme in *schemes {
        for mode in ["dark", "light"] {
            let values = settingsd::store::canonical(registry::Values::from([
                ("appearance.scheme".into(), json!(scheme)),
                ("appearance.mode".into(), json!(mode)),
            ]));
            let dir = tempfile::tempdir().unwrap();
            let mut state = authority(dir.path(), values.clone());
            let desktop = state.snapshot.effective["desktop"].clone();
            let accent = desktop.accent.expect("sealed accent");
            assert_eq!(
                settings::resolve::accents_of(&state.snapshot.effective)["desktop"],
                accent
            );
            let answer = palette(&mut state, json!({"binding": binding()})).unwrap();
            let document = design::parse_design_source(
                design::SourceIdentity::new("export-family-input"),
                design::EMBEDDED_DEFAULT_SOURCE,
            )
            .unwrap();
            let context = design::DesignContext {
                scheme: design::Scheme::from_name(scheme).unwrap(),
                mode: design::Mode::from_name(mode).unwrap(),
                ..Default::default()
            };
            let design::DesignCompileResult::Success(authored) =
                design::compile_design_context(&document, context.clone())
            else {
                panic!("authored family")
            };
            let painted: design::SrgbColour =
                serde_json::from_value(answer["palette"][desktop.mode.as_str()]["accent"].clone())
                    .unwrap();
            assert_eq!(
                painted.to_srgba8(),
                design::desktop_palette::family_colour(
                    context.scheme,
                    authored.candidate.dictionary().colours.primitives["palette.accent.default"],
                    false,
                )
                .to_srgba8(),
                "{values:?}"
            );
            for each in ["dark", "light"] {
                let flat = answer["palette"][each]["flat"].as_object().unwrap();
                assert_eq!(flat.len(), 31, "{each}: every role flattened");
            }
        }
    }
}

#[test]
fn it_refuses_another_binding_and_an_unknown_mode() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path(), registry::Values::new());
    let other = json!({"binding": {"instance": "other", "profile": "default"}});
    assert_eq!(
        palette(&mut state, other).unwrap_err()["status"],
        "wrong_target"
    );
    let bad = json!({"binding": binding(), "mode": "auto"});
    assert_eq!(
        palette(&mut state, bad).unwrap_err()["status"],
        "validation_failed"
    );
    // A read: listed in the manifest beside the other reads.
    assert!(
        settingsd::service::COMMANDS.contains(&"settings.palette"),
        "served"
    );
}

#[test]
fn detail_is_read_only_cached_separately_and_invalidated_with_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path(), registry::Values::new());
    let before = state.accepted.clone();
    let plain = palette(&mut state, json!({"binding":binding(),"mode":"dark"})).unwrap();
    let detailed = palette(
        &mut state,
        json!({"binding":binding(),"mode":"dark","detail":true}),
    )
    .unwrap();
    let detail = &detailed["palette"]["dark"]["detail"];
    assert!(detail["roles"].as_object().unwrap().len() >= 28);
    assert_eq!(
        detail["pairs"].as_array().unwrap().len(),
        design::roles::PAIRS.len()
    );
    assert!(!detail["duplicates"].as_array().unwrap().is_empty());
    for role in detail["roles"].as_object().unwrap().values() {
        assert_eq!(role["origin"], "derived");
        assert_eq!(role["oklch"].as_array().unwrap().len(), 3);
        assert!(role["alpha"].as_f64().unwrap() <= 1.0);
        assert!(design::Colour8::from_hex(role["hex"].as_str().unwrap()).is_some());
    }
    let mut without_detail = detailed.clone();
    without_detail["palette"]["dark"]
        .as_object_mut()
        .unwrap()
        .remove("detail");
    assert_eq!(
        without_detail, plain,
        "detail must preserve every existing field"
    );
    assert_eq!(
        palette(&mut state, json!({"binding":binding(),"mode":"dark"})).unwrap(),
        plain
    );
    assert_eq!(state.accepted.revision, before.revision);
    assert_eq!(state.accepted.values, before.values);
    assert_eq!(state.accepted.incarnation, before.incarnation);
    assert_eq!(
        palette(
            &mut state,
            json!({"binding":binding(),"mode":"auto","detail":true})
        )
        .unwrap_err()["status"],
        "validation_failed"
    );
    assert_eq!(
        palette(
            &mut state,
            json!({"binding":{"instance":"other","profile":"default"},"detail":true})
        )
        .unwrap_err()["status"],
        "wrong_target"
    );
    assert_eq!(
        palette(&mut state, json!({"binding":binding(),"detail":"yes"})).unwrap_err()["status"],
        "validation_failed"
    );
    state
        .apply(ApplyRequest {
            binding: binding(),
            expected_incarnation: state.accepted.incarnation.clone(),
            expected_revision: state.accepted.revision,
            operation_id: "detail-contrast".into(),
            changes: BTreeMap::from([("appearance.contrast".into(), json!("high"))]),
            reset: vec![],
            request_digest: None,
        })
        .unwrap();
    let after = palette(&mut state, json!({"binding":binding(),"detail":true})).unwrap();
    assert_ne!(after["revision"], detailed["revision"]);
    for mode in ["dark", "light"] {
        assert_eq!(after["palette"][mode]["contrast"], "high");
        let pairs = after["palette"][mode]["detail"]["pairs"]
            .as_array()
            .unwrap();
        assert_eq!(
            pairs
                .iter()
                .find(|p| p["foreground"] == "selected.ink")
                .unwrap()["floor"],
            7.0
        );
    }
}
