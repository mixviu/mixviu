// SPDX-License-Identifier: MIT OR Apache-2.0
//! Pick lists and text boxes carry the label that their scene gives them, for
//! assistive technology and for `ui.tree`.
use egui::accesskit::Role;
use egui_kittest::{Harness, kittest::Queryable};
use serde_json::{Value, json};
use viu::widgets::{Widget, Widgets};

/// The name and the value of the one control of `role` in `widget`.
fn control(
    kind: &str,
    label: &str,
    value: &str,
    properties: Value,
    role: Role,
) -> (Option<String>, Option<String>) {
    let widget = Widget::new("control", kind, label, json!(value)).with_properties(properties);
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
    (node.label(), node.value())
}

#[test]
fn a_pick_list_has_its_label_and_keeps_its_choice() {
    for native in [false, true] {
        let (name, value) = control(
            "combo",
            "Node",
            "This node",
            json!({"choices":["This node","Other"],"width":150,"native":native}),
            Role::ComboBox,
        );
        assert_eq!(name.as_deref(), Some("Node"), "native {native}");
        assert_eq!(value.as_deref(), Some("This node"), "native {native}");
    }
}

#[test]
fn an_editor_has_its_label() {
    for properties in [
        json!({"rows":3,"plain":true}),
        json!({"rows":3,"plain":true,"placeholder":"Ask the agent"}),
        json!({"rows":3,"plain":true,"max_rows":6}),
        json!({"rows":3,"read_only":true}),
    ] {
        let (name, value) = control(
            "editor",
            "Reply",
            "Draft",
            properties.clone(),
            Role::MultilineTextInput,
        );
        assert_eq!(name.as_deref(), Some("Reply"), "{properties}");
        assert_eq!(value.as_deref(), Some("Draft"), "{properties}");
    }
}

#[test]
fn a_field_takes_its_explicit_name_then_its_hint_then_its_label() {
    for (label, properties, expected) in [
        ("Label", json!({}), Some("Label")),
        ("Label", json!({"placeholder":"Hint"}), Some("Hint")),
        (
            "Label",
            json!({"placeholder":"Hint","accessible_name":"Name"}),
            Some("Name"),
        ),
        (
            "Label",
            json!({"placeholder":"Hint","field_style":"legacy"}),
            Some("Label"),
        ),
        ("", json!({}), None),
    ] {
        let (name, _) = control("field", label, "", properties.clone(), Role::TextInput);
        assert_eq!(name.as_deref(), expected, "{label:?} {properties}");
    }
}
