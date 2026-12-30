// SPDX-License-Identifier: MIT OR Apache-2.0
//! Pick lists and text boxes carry the label that their scene gives them, for
//! assistive technology and for `ui.tree`.
use egui::accesskit::Role;
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
use serde_json::{Value, json};
use viu::widgets::{Widget, Widgets};

/// The name, the value and the placeholder of the one control of `role`.
fn control(
    kind: &str,
    label: &str,
    value: &str,
    properties: &Value,
    role: Role,
) -> [Option<String>; 3] {
    let widget =
        Widget::new("control", kind, label, json!(value)).with_properties(properties.clone());
    let mut h = Harness::builder()
        .with_size(egui::vec2(700.0, 400.0))
        // One case has no name on purpose.
        .with_accessibility_check(false)
        .with_context_setup(|ctx| {
            viu::appearance::install_theme(ctx, &toolkit::Theme::embedded()).unwrap();
        })
        .build_ui_state(
            move |ui, widgets: &mut Widgets| {
                widgets.begin_frame();
                widgets.widget(ui, &widget, &json!({}));
                widgets.finish_frame().unwrap();
            },
            Widgets::default(),
        );
    h.run_steps(3);
    let node = h.get_by_role(role);
    let node = node.accesskit_node();
    [
        node.label(),
        node.value(),
        node.placeholder().map(|text| text.to_string()),
    ]
}

#[test]
fn a_pick_list_has_its_label_and_keeps_its_choice() {
    for native in [false, true] {
        let properties = json!({"choices":["This node","Other"],"width":150,"native":native});
        let [name, value, _] = control("combo", "Node", "This node", &properties, Role::ComboBox);
        assert_eq!(name.as_deref(), Some("Node"), "native {native}");
        assert_eq!(value.as_deref(), Some("This node"), "native {native}");
    }
}

#[test]
fn an_editor_has_its_label_and_keeps_its_text_and_placeholder() {
    for (properties, expected) in [
        (json!({"rows":3,"plain":true}), "Reply"),
        (json!({"rows":3,"plain":true,"max_rows":6}), "Reply"),
        (json!({"rows":3,"accessible_name":"Answer"}), "Answer"),
        (json!({"rows":3,"read_only":true}), "Reply"),
        (
            json!({"rows":3,"read_only":true,"accessible_name":"Answer"}),
            "Answer",
        ),
    ] {
        let [name, value, _] = control(
            "editor",
            "Reply",
            "Draft",
            &properties,
            Role::MultilineTextInput,
        );
        assert_eq!(name.as_deref(), Some(expected), "{properties}");
        assert_eq!(value.as_deref(), Some("Draft"), "{properties}");
    }
    // AccessKit gives a placeholder only while the box is empty.
    let properties = json!({"rows":3,"plain":true,"placeholder":"Ask the agent"});
    for (text, hint) in [("", Some("Ask the agent")), ("Draft", None)] {
        let [name, _, placeholder] = control(
            "editor",
            "Reply",
            text,
            &properties,
            Role::MultilineTextInput,
        );
        assert_eq!(name.as_deref(), Some("Reply"), "{text:?}");
        assert_eq!(placeholder.as_deref(), hint, "{text:?}");
    }
}

#[test]
fn a_field_takes_its_explicit_name_then_its_hint_then_its_label() {
    for (kind, role) in [
        ("field", Role::TextInput),
        ("multiline", Role::MultilineTextInput),
    ] {
        for (label, properties, expected) in [
            ("Label", json!({}), Some("Label")),
            ("Label", json!({"placeholder":"Hint"}), Some("Hint")),
            (
                "Label",
                json!({"placeholder":"Hint","accessible_name":"Name"}),
                Some("Name"),
            ),
            ("", json!({}), None),
        ] {
            let [name, ..] = control(kind, label, "", &properties, role);
            assert_eq!(name.as_deref(), expected, "{kind} {label:?} {properties}");
        }
    }
    for (properties, expected) in [
        (
            json!({"placeholder":"Hint","field_style":"legacy"}),
            "Label",
        ),
        (json!({"placeholder":"Hint","elide":"middle"}), "Hint"),
        (json!({"elide":"middle"}), "Label"),
    ] {
        let [name, value, _] = control("field", "Label", "Text", &properties, Role::TextInput);
        assert_eq!(name.as_deref(), Some(expected), "{properties}");
        assert_eq!(value.as_deref(), Some("Text"), "{properties}");
    }
}
