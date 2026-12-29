// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use std::collections::BTreeSet;

#[test]
fn scene_keys_and_scoped_labels_round_trip_in_reading_order() {
    let ctx = Context::default();
    install(&ctx, "fixture");
    for _ in 0..3 {
        ctx.run_ui(RawInput::default(), |ui| {
            ui.label("OK");
            for (i, key) in ["save", "export", "repeated", "repeated"]
                .into_iter()
                .enumerate()
            {
                ui.push_id(i, |ui| {
                    ui.ctx().accesskit_node_builder(ui.unique_id(), |n| {
                        n.set_author_id(key);
                        if key == "save" {
                            n.set_label("Save controls");
                        }
                    });
                    let _ = ui.button("OK");
                    let _ = ui.button("OK");
                });
            }
            ui.label("repeated");
        })
        .drop_without_applying_deltas();
    }
    let answer = request(&ctx, 1, "ui.tree", &json!({})).unwrap();
    assert!(
        answer.body["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["key"] == "save")
    );
    ctx.with_plugin(|drive: &mut Drive| {
        let Job::Click { target, .. } =
            click(&json!({"label":"OK","within":"save","index":1})).unwrap()
        else {
            panic!()
        };
        let (id, _) = drive.find(&target).unwrap();
        let all = answer.body["nodes"].as_array().unwrap();
        let oks: Vec<_> = all
            .iter()
            .filter(|n| n["label"] == "OK" && n["role"] == "Button")
            .collect();
        assert_eq!(node_id(id), oks[1]["id"].as_str().unwrap());
        let Job::Click { target, .. } = click(&json!({"id":id.0})).unwrap() else {
            panic!()
        };
        assert_eq!(drive.find(&target).unwrap().0, id);

        let Job::Click { target, .. } = click(&json!({"label":"OK","index":2})).unwrap() else {
            panic!()
        };
        assert_eq!(
            node_id(drive.find(&target).unwrap().0),
            oks[2]["id"].as_str().unwrap()
        );
        assert_eq!(oks.len(), 8);
        let Job::Click { target, .. } = click(&json!({"label":"OK","index":8})).unwrap() else {
            panic!()
        };
        assert_eq!(
            drive.find(&target).err().as_deref(),
            Some("index 8 of 8 matches")
        );

        let Job::Click { target, .. } =
            click(&json!({"label":"OK","within":"Save controls","index":1})).unwrap()
        else {
            panic!()
        };
        assert_eq!(drive.find(&target).unwrap().0, id);
        for (within, index, expected) in [
            ("save", 2, "index 2 of 2 matches"),
            ("repeated", 0, "2 nodes match Key"),
        ] {
            let Job::Click { target, .. } =
                click(&json!({"label":"OK","within":within,"index":index})).unwrap()
            else {
                panic!()
            };
            let error = drive.find(&target).err().unwrap();
            assert!(error.starts_with(expected), "{error}");
        }
        assert!(drive.find(&Target::Label("OK".into())).is_err());
        assert_eq!(
            drive.find(&Target::Label("ok".into())).err().as_deref(),
            Some("no node matches Label(\"ok\")")
        );
        assert!(click(&json!({"key":"save", "index":-1})).is_err());
    });
}

#[test]
fn a_box_answers_to_the_caption_that_names_it() {
    let ctx = Context::default();
    install(&ctx, "fixture");
    for _ in 0..3 {
        ctx.run_ui(RawInput::default(), |ui| {
            crate::header_form::row(ui, "Subject", 80.0, |ui, caption| {
                let mut text = "Lunch".to_owned();
                crate::header_form::text(
                    ui,
                    ui.id().with("subject"),
                    caption,
                    &mut text,
                    "",
                    200.0,
                );
            });
            crate::header_form::row(ui, "", 0.0, |ui, caption| {
                let mut text = "ann@example.org".to_owned();
                crate::header_form::text(ui, ui.id().with("to"), caption, &mut text, "To", 200.0);
            });
            // A value shown as plain text keeps its own words, so the caption
            // stays the one match for its name.
            crate::header_form::row(ui, "From", 80.0, |ui, caption| {
                ui.label("me@example.org").labelled_by(caption);
            });
        })
        .drop_without_applying_deltas();
    }
    let named = |id, label: &str| {
        let args = json!({"label":label,"exact":true});
        let answer = request(&ctx, id, "ui.tree", &args).unwrap();
        let nodes = answer.body["nodes"].as_array().unwrap().iter();
        nodes
            .map(|n| {
                assert_eq!(n["label"], label);
                (n["role"].clone(), n["value"].clone())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        named(3, "To"),
        [(json!("TextInput"), json!("ann@example.org"))]
    );
    assert_eq!(
        named(1, "Subject"),
        [
            (json!("Label"), json!("Subject")),
            (json!("TextInput"), json!("Lunch"))
        ]
    );
    assert_eq!(named(2, "From"), [(json!("Label"), json!("From"))]);
    ctx.with_plugin(|drive: &mut Drive| {
        // A click by name lands in the box, not on the caption.
        for args in [
            json!({"label":"Subject"}),
            json!({"label":"Subject","index":0}),
        ] {
            let Job::Click { target, .. } = click(&args).unwrap() else {
                panic!()
            };
            assert_eq!(drive.find(&target).unwrap().1.role(), Role::TextInput);
        }
        let from = drive.find(&Target::Label("From".into())).unwrap();
        assert_eq!(from.1.role(), Role::Label);
    });
}

pub(super) fn spec_list(marker: &str) -> Vec<String> {
    let doc = include_str!("../../../../docs/ui-drive-contract.md");
    let list = doc
        .split(marker)
        .nth(1)
        .unwrap()
        .split("```json\n")
        .nth(1)
        .unwrap();
    serde_json::from_str(list.split("\n```").next().unwrap()).unwrap()
}

#[test]
fn bus_keys_accept_the_spec_and_name_invalid_arguments() {
    for name in spec_list("<!-- key-names -->") {
        assert!(key(&json!({"key":name})).is_ok(), "{name:?}");
    }
    let ctx = Context::default();
    install(&ctx, "fixture");
    let answer = request(&ctx, 1, "ui.key", &json!({"key":"Unnamed"})).unwrap();
    assert_eq!(answer.body["error_code"], "ARGUMENT");
    assert!(answer.body.to_string().contains("Unnamed"));
    for modifier in ["ctrl", "command", "shift", "alt"] {
        assert!(key(&json!({"key":"A", "modifiers":[modifier]})).is_ok());
    }
}

#[test]
fn alt_space_is_refused_with_the_command_that_works() {
    let ask = |fullscreen: Option<bool>, args: Value| {
        let ctx = Context::default();
        install(&ctx, "fixture");
        let mut input = RawInput::default();
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .fullscreen = fullscreen;
        ctx.run_ui(input, |_| {}).drop_without_applying_deltas();
        let answer = request(&ctx, 1, "ui.key", &args);
        (answer, pending(&ctx))
    };
    for key in ["Space", " "] {
        let (answer, queued) = ask(Some(false), json!({"key":key,"modifiers":["alt"]}));
        let answer = answer.expect("refused at once");
        assert_ne!(answer.rc, 0);
        assert_eq!(answer.body["error_code"], "COMPOSITOR_KEY");
        assert!(!answer.body["message"].as_str().unwrap().is_empty());
        let hint = answer.body["hint"].as_str().unwrap();
        assert!(hint.contains("comp.window.menu {id, generation}"), "{hint}");
        assert!(!queued, "nothing may reach the app");
    }
    // Fullscreen, or a host with no window state: the key is the app's.
    for fullscreen in [Some(true), None] {
        let (answer, queued) = ask(fullscreen, json!({"key":"Space","modifiers":["alt"]}));
        assert!(answer.is_none() && queued, "{fullscreen:?}");
    }
    for args in [
        json!({"key":"Space"}),
        json!({"key":"Space","modifiers":["ctrl"]}),
        json!({"key":"Space","modifiers":["alt","shift"]}),
        json!({"key":"Enter","modifiers":["alt"]}),
    ] {
        let (answer, queued) = ask(Some(false), args.clone());
        assert!(answer.is_none() && queued, "{args}");
    }
}

#[test]
fn fixture_window_pins_tree_schema_and_roles() {
    let ctx = Context::default();
    install(&ctx, "fixture");
    let mut text = String::from("hello");
    let mut checked = true;
    let mut number = 0.5;
    for _ in 0..3 {
        ctx.run_ui(
            RawInput {
                screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0))),
                ..Default::default()
            },
            |ui| {
                ui.label("Greeting");
                let _ = ui.button("Go");
                ui.checkbox(&mut checked, "Check");
                let _ = ui.radio(true, "Radio");
                ui.text_edit_singleline(&mut text);
                ui.add(egui::Slider::new(&mut number, 0.0..=1.0));
            },
        )
        .drop_without_applying_deltas();
    }
    let answer = request(&ctx, 1, "ui.tree", &json!({})).unwrap();
    assert_eq!(answer.rc, 0);
    fn fields(v: &Value) -> BTreeSet<&str> {
        v.as_object().unwrap().keys().map(String::as_str).collect()
    }
    assert_eq!(
        fields(&answer.body),
        BTreeSet::from(["root", "focus", "nodes"])
    );
    for field in ["root", "focus"] {
        let id = answer
            .body
            .get(field)
            .expect("tree id field must be present");
        assert!(
            id.is_null() || id.as_str().is_some_and(|id| id.parse::<u64>().is_ok()),
            "{field} must be a decimal u64 string or null: {id}"
        );
    }
    let nodes = answer.body["nodes"].as_array().unwrap();
    let mut roles = BTreeSet::new();
    for node in nodes {
        assert_eq!(
            fields(node),
            BTreeSet::from([
                "id",
                "key",
                "role",
                "label",
                "value",
                "placeholder",
                "rect",
                "enabled",
                "focused",
                "selected",
                "checked",
                "children",
                "depth",
            ])
        );
        assert!(node["id"].as_str().unwrap().parse::<u64>().is_ok());
        assert!(node["enabled"].is_boolean() && node["focused"].is_boolean());
        assert!(node["selected"].is_null() || node["selected"].is_boolean());
        for field in ["label", "value", "placeholder"] {
            assert!(node[field].is_null() || node[field].is_string());
        }
        assert!(
            node["checked"].is_null()
                || ["true", "false", "mixed"].contains(&node["checked"].as_str().unwrap())
        );
        assert!(
            node["rect"].is_null()
                || (node["rect"].as_array().unwrap().len() == 4
                    && node["rect"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(Value::is_number))
        );
        assert!(
            node["children"]
                .as_array()
                .unwrap()
                .iter()
                .all(Value::is_string)
        );
        assert!(node["depth"].is_u64());
        roles.insert(node["role"].as_str().unwrap());
    }
    assert_eq!(
        roles,
        BTreeSet::from([
            "Window",
            "Label",
            "Button",
            "CheckBox",
            "GenericContainer",
            "RadioButton",
            "TextInput",
            "Slider",
            "SpinButton",
            "TextRun",
        ])
    );
}
