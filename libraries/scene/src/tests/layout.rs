// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The flex layout vocabulary: described ports, legacy conflicts and
//! model-bound constraints.

use crate::*;
use serde_json::json;

fn document(body: &str) -> SceneDocument {
    parse(&format!(
        "---\nscene: 1\nname: layout\ncitizen: test\n---\n```mix\n{body}\n```\n"
    ))
    .unwrap()
}

fn responsive_error(body: &str, code: &str, hint: &str) {
    let doc = document(body);
    let diagnostics = lint(&doc);
    assert!(
        diagnostics.iter().any(|d| {
            d.code == code && d.severity == Severity::Error && d.message.contains(hint)
        }),
        "{diagnostics:?}"
    );
    assert!(resolve(&doc).is_err());
}

#[test]
fn text_fit_and_row_fit_have_distinct_types() {
    let doc = document(
        r#"root: {widget: "row", min_width: 100, max_width: 100, children: ["time"], fit: ["time"]}
time: {widget: "text", text: "12:00", fit: {min: 13, max: 17}}"#,
    );
    let tree = resolve(&doc).unwrap();
    assert!(tree.nodes["root"].ports["fit"].is_array());
    assert!(tree.nodes["time"].ports["fit"].is_object());
    assert!(!tree.nodes["time"].ports.contains_key("size"));
}

#[test]
fn text_fit_rejects_size() {
    responsive_error(
        r#"root: {widget: "text", text: "x", width: 60, size: 18, fit: {min: 13, max: 17}}"#,
        "text-fit-size",
        "Remove size",
    );
}

#[test]
fn text_fit_rejects_wrap() {
    responsive_error(
        r#"root: {widget: "text", text: "x", width: 60, wrap: true, fit: {min: 13, max: 17}}"#,
        "text-fit-wrap",
        "Remove wrap",
    );
}

#[test]
fn text_fit_requires_a_definite_axis() {
    responsive_error(
        r#"root: {widget: "row", children: ["time"]}
time: {widget: "text", text: "x", fit: {min: 13, max: 17}}"#,
        "text-fit-box",
        "fixed width or height",
    );
}

#[test]
fn text_fit_rejects_invalid_ranges() {
    for range in ["[]", "{min: 5}", "{min: 0, max: 7}", "{min: 8, max: 7}"] {
        responsive_error(
            &format!(r#"root: {{widget: "text", text: "x", width: 60, fit: {range}}}"#),
            "text-fit-range",
            "Use {min, max}",
        );
    }
}

#[test]
fn optional_requires_a_row_or_column_parent() {
    responsive_error(
        r#"root: {widget: "grid", min_width: 100, max_width: 100, children: ["date"]}
date: {widget: "text", text: "x", optional: true}"#,
        "optional-parent",
        "Move the child",
    );
}

const SCROLLING_COLUMN: &str = r#"root: {widget: "column", height: 90, scroll: true, children: ["a", "b", "hint"]}
a: {widget: "text", height: 50, shrink: 0, size: 11, text: "A"}
b: {widget: "text", height: 50, shrink: 0, size: 11, text: "B"}
hint: {widget: "text", optional: true, shrink: 0, size: 11, text: "Hint"}"#;

#[test]
fn optional_rejects_a_scrolling_column() {
    responsive_error(
        SCROLLING_COLUMN,
        "optional-scroll",
        "Remove scroll from root or optional from hint",
    );
}

#[test]
fn optional_rejects_bound_scroll() {
    responsive_error(
        &SCROLLING_COLUMN.replace("scroll: true", r#"scroll: "= $model.scroll""#),
        "optional-scroll",
        "Remove scroll from root or optional from hint",
    );
}

#[test]
fn a_bound_optional_child_is_refused_in_a_scrolling_column_too() {
    responsive_error(
        &SCROLLING_COLUMN.replace("optional: true", r#"optional: "= $model.tight""#),
        "optional-scroll",
        "Remove scroll from root or optional from hint",
    );
}

#[test]
fn scroll_and_optional_work_separately() {
    for body in [
        SCROLLING_COLUMN.replace("scroll: true, ", ""),
        SCROLLING_COLUMN.replace("optional: true, ", ""),
        SCROLLING_COLUMN.replace("scroll: true", "scroll: false"),
    ] {
        resolve(&document(&body)).unwrap();
    }
}

#[test]
fn an_optional_child_can_itself_scroll() {
    let doc = document(
        r#"root: {widget: "column", height: 90, children: ["pane"]}
pane: {widget: "column", optional: true, scroll: true, children: ["a"]}
a: {widget: "text", text: "A"}"#,
    );
    resolve(&doc).unwrap();
}

#[test]
fn scroll_on_a_row_does_not_scroll_its_main_axis() {
    let doc = document(
        r#"root: {widget: "row", min_width: 90, max_width: 90, scroll: true, children: ["hint"]}
hint: {widget: "text", optional: true, text: "Hint"}"#,
    );
    resolve(&doc).unwrap();
}

#[test]
fn optional_parent_needs_a_definite_main_axis() {
    responsive_error(
        r#"root: {widget: "row", height: 30, children: ["date"]}
date: {widget: "text", text: "x", optional: true}"#,
        "optional-content-size",
        "definite width",
    );
}

#[test]
fn only_one_child_can_be_optional() {
    responsive_error(
        r#"root: {widget: "column", height: 40, children: ["a", "b"]}
a: {widget: "text", text: "x", optional: true}
b: {widget: "text", text: "y", optional: true}"#,
        "optional-count",
        "Keep optional on a single child",
    );
}

#[test]
fn optional_conflicts_with_fill_or_grow() {
    for sizing in ["fill: true", "grow: 1", "height: \"fill\""] {
        responsive_error(
            &format!(
                r#"root: {{widget: "column", height: 40, children: ["date"]}}
date: {{widget: "text", text: "x", optional: true, {sizing}}}"#
            ),
            "optional-grow",
            "Remove the fill or grow",
        );
    }
}

#[test]
fn field_fill_is_optional_boolean_and_conflicts_with_explicit_width() {
    let port = describe("field")
        .unwrap()
        .into_iter()
        .find(|p| p.path == "fill")
        .unwrap();
    assert_eq!(port.ty, "bool");
    assert_eq!(port.default, Some(json!(false)));
    for fill in ["", ", fill: false", ", fill: true"] {
        let doc = document(&format!(r#"root: {{widget: "field", value: ""{fill}}}"#));
        assert!(!lint(&doc).iter().any(|d| d.severity == Severity::Error));
        assert_eq!(
            resolve(&doc).unwrap().nodes["root"].ports["fill"],
            json!(fill.ends_with("true"))
        );
    }
    for fill in ["false", "true"] {
        for width in ["240", r#""= $model.w""#] {
            let mut doc = document(&format!(
                r#"root: {{widget: "field", value: "", fill: {fill}, width: {width}}}"#
            ));
            doc.model = Some(json!({"w": 240}));
            assert!(doc.nodes["root"].ports.contains_key("width"));
            assert!(lint(&doc).iter().any(|d| d.code == "layout-conflict"));
            assert!(resolve(&doc).is_err());
        }
    }
    let doc = document(r#"root: {widget: "field", value: "", fill: "true"}"#);
    assert!(lint(&doc).iter().any(|d| d.code == "port-type"));
}

#[test]
fn input_aliases_resolve_with_the_sensitive_field_contract() {
    for family in ["input", "text_input"] {
        assert!(
            describe(family)
                .unwrap()
                .iter()
                .any(|port| port.path == "value" && port.sensitive)
        );
        let doc = document(&format!(
            r#"root: {{widget: "{family}", value: "", rows: 3, enabled: false, invalid: true}}"#
        ));
        let tree = resolve(&doc).unwrap();
        let node = &tree.nodes["root"];
        assert_eq!(node.family, "field");
        assert_eq!(node.ports["rows"].as_f64(), Some(3.0));
        assert_eq!(node.ports["enabled"], json!(false));
        assert_eq!(node.ports["invalid"], json!(true));
    }
}

#[test]
fn axis_padding_accepts_lengths_and_design_tokens_without_inserting_side_defaults() {
    for family in ["row", "column"] {
        for value in [
            json!(10.5),
            json!("design.tool_margin"),
            json!("design.bar_inset"),
            json!("design.bar_padding_y"),
        ] {
            let doc = document(&format!(
                r#"root: {{widget: "{family}", padding: 2, padding_x: {value}, padding_y: {value}, padding_left: 0, children: []}}"#
            ));
            assert!(!lint(&doc).iter().any(|d| d.severity == Severity::Error));
            let tree = resolve(&doc).unwrap();
            let ports = &tree.nodes["root"].ports;
            assert_eq!(ports["padding_x"], value);
            assert_eq!(ports["padding_y"], value);
            assert_eq!(ports["padding_left"], json!(0.));
            assert!(!ports.contains_key("padding_right"));
            assert!(!ports.contains_key("padding_top"));
            assert!(!ports.contains_key("padding_bottom"));
        }
    }
}

#[test]
fn grid_columns_accept_numbers_and_auto_in_literals_and_bindings() {
    let columns = describe("grid")
        .unwrap()
        .into_iter()
        .find(|p| p.path == "columns")
        .unwrap();
    assert_eq!(columns.ty, "number|string");
    assert_eq!(columns.enum_values, Some(vec!["auto".into()]));
    for value in [json!(1), json!(2), json!(16), json!("auto")] {
        let doc = document(&format!(
            r#"root: {{widget: "grid", columns: {value}, children: []}}"#
        ));
        assert!(
            !lint(&doc).iter().any(|d| d.severity == Severity::Error),
            "{value}"
        );
        resolve(&doc).unwrap();
    }
    for value in [
        json!(0),
        json!(17),
        json!(1.5),
        json!("AUTO"),
        json!("2"),
        json!("bogus"),
        json!(true),
        json!([]),
    ] {
        let doc = document(&format!(
            r#"root: {{widget: "grid", columns: {value}, children: []}}"#
        ));
        assert!(
            lint(&doc).iter().any(|d| d.severity == Severity::Error),
            "{value}"
        );
        assert!(resolve(&doc).is_err(), "{value}");
    }
    let mut doc = document(r#"root: {widget: "grid", columns: "= $model.columns", children: []}"#);
    doc.model = Some(json!({"columns":"auto"}));
    let tree = resolve(&doc).unwrap();
    assert_eq!(tree.nodes["root"].ports["columns"], json!("auto"));
    let bindings = bindings::compile(&doc).unwrap();
    let next = bindings::reevaluate(&tree, &bindings, "model.columns", &json!(2)).unwrap();
    assert!(next.diagnostics.is_empty());
    assert_eq!(next.tree.nodes["root"].ports["columns"], json!(2.));
    let invalid =
        bindings::reevaluate(&next.tree, &bindings, "model.columns", &json!("bogus")).unwrap();
    assert!(invalid.diagnostics.iter().any(|d| d.code == "binding-type"));
    assert_eq!(invalid.tree.nodes["root"].ports["columns"], json!(2.));
}

#[test]
fn row_wrap_is_an_optional_boolean_defaulting_to_false() {
    let doc = document(r#"root: {widget: "row", children: []}"#);
    assert_eq!(
        resolve(&doc).unwrap().nodes["root"].ports["wrap"],
        json!(false)
    );
    resolve(&document(
        r#"root: {widget: "row", wrap: true, row_gap: 7, children: []}"#,
    ))
    .unwrap();
    assert!(
        resolve(&document(
            r#"root: {widget: "row", wrap: "true", children: []}"#
        ))
        .is_err()
    );
}

#[test]
fn describe_advertises_exact_layout_vocabulary_without_new_defaults() {
    let common = [
        "align_self",
        "grow",
        "shrink",
        "basis",
        "min_width",
        "max_width",
        "min_height",
        "max_height",
    ];
    let containers = [
        "justify",
        "row_gap",
        "column_gap",
        "padding_top",
        "padding_right",
        "padding_bottom",
        "padding_left",
    ];
    for family in [
        "row", "column", "text", "field", "button", "toggle", "list", "image", "spacer",
    ] {
        let ports = describe(family).unwrap();
        for port in common {
            let description = ports.iter().find(|p| p.path == port).unwrap();
            assert!(
                description.default.is_none(),
                "new ports must not alter canonical legacy scenes"
            );
        }
        for port in containers {
            assert_eq!(
                ports.iter().any(|p| p.path == port),
                matches!(family, "row" | "column")
            );
        }
        // The hover tip: an optional object on the interactive families.
        let tooltip = ports.iter().find(|p| p.path == "tooltip");
        assert_eq!(
            tooltip.is_some(),
            matches!(family, "row" | "column" | "button"),
            "{family}"
        );
        assert!(tooltip.is_none_or(|p| p.default.is_none()));
        assert_eq!(
            ports
                .iter()
                .find(|p| p.path == "align_self")
                .unwrap()
                .enum_values,
            Some(
                ["auto", "start", "center", "end", "stretch"]
                    .map(str::to_owned)
                    .to_vec()
            )
        );
    }
    let row = describe("row").unwrap();
    assert_eq!(
        row.iter()
            .find(|p| p.path == "justify")
            .unwrap()
            .enum_values,
        Some(
            ["start", "center", "end", "between", "around", "evenly"]
                .map(str::to_owned)
                .to_vec()
        )
    );
    assert!(
        !describe("window")
            .unwrap()
            .iter()
            .any(|p| common.contains(&p.path.as_str()))
    );
}

#[test]
fn column_surface_ports_match_the_existing_frame_renderer_without_new_defaults() {
    let ports = describe("column").unwrap();
    for name in ["height", "radius", "background"] {
        assert!(
            ports
                .iter()
                .find(|p| p.path == name)
                .unwrap()
                .default
                .is_none()
        );
    }
    let scene = document(
        r#"{root:{widget:"column",background:"design.dock",padding:8,height:120,radius:2,children:[]}}"#,
    );
    assert!(!lint(&scene).iter().any(|d| d.severity == Severity::Error));
    let bad = document(r#"{root:{widget:"column",background:1,children:[]}}"#);
    assert!(lint(&bad).iter().any(|d| d.severity == Severity::Error));
}

#[test]
fn legacy_and_explicit_conflicts_fail_loudly() {
    for body in [
        r#"root: {widget: "text", text: "x", fill: true, grow: 1}"#,
        r#"root: {widget: "text", text: "x", fill: false, shrink: 0}"#,
        r#"root: {widget: "text", text: "x", fill: true, basis: 40}"#,
        r#"root: {widget: "row", children: [], height: 40, grow: 1}"#,
        r#"root: {widget: "spacer", size: 40, basis: 20}"#,
        r#"root: {widget: "spacer", size: 40, shrink: 1}"#,
        r#"root: {widget: "text", text: "x", min_width: 80, max_width: 40}"#,
        r#"root: {widget: "text", text: "x", min_height: 80, max_height: 40}"#,
        "root: {widget: \"list\", rows: [], row: \"t\", row_height: 20, max_rows: 2, max_height: 80}\nt: {widget: \"row\", children: []}",
    ] {
        let doc = document(body);
        assert!(
            lint(&doc).iter().any(|d| d.code == "layout-conflict"),
            "{body}"
        );
        assert!(resolve(&doc).is_err(), "{body}");
    }
    // Existing legacy combinations retain their old meaning, including the
    // renderer's fixed-height-row exception to fill.
    for body in [
        r#"root: {widget: "row", children: [], fill: true, height: 40}"#,
        r#"root: {widget: "text", text: "x", fill: true, align_self: "end"}"#,
        r#"root: {widget: "row", children: [], padding: 4, padding_left: 8, gap: 4, column_gap: 12}"#,
    ] {
        resolve(&document(body)).unwrap();
    }
}

#[test]
fn new_ports_reject_bad_enums_types_and_negative_values() {
    for (ports, code) in [
        ("justify: \"space-between\"", "enum-value"),
        ("align_self: \"baseline\"", "enum-value"),
        ("grow: -1", "port-min"),
        ("cross_align: \"diagonal\"", "enum-value"),
        ("shrink: -1", "port-min"),
        ("basis: \"auto\"", "port-type"),
        ("min_width: -1", "port-min"),
        ("max_height: -1", "port-min"),
        ("row_gap: -1", "port-min"),
        ("padding_left: -1", "port-min"),
        ("justify_content: \"center\"", "unknown-port"),
    ] {
        let doc = document(&format!("root: {{widget: \"row\", children: [], {ports}}}"));
        assert!(lint(&doc).iter().any(|d| d.code == code), "{ports}");
    }
}

#[test]
fn layout_lengths_and_weights_have_finite_ceilings() {
    for body in [
        r#"root:{widget:"spacer",size:1e300}"#,
        r#"root:{widget:"column",padding_x:1e300,children:[]}"#,
        r#"root:{widget:"column",padding_y:1e300,children:[]}"#,
        r#"root:{widget:"column",outline_width:1e300,children:[]}"#,
        r#"root:{widget:"column",padding_top:1e300,children:[]}"#,
        r#"root:{widget:"text",text:"x",letter_spacing:1e300}"#,
        r#"root:{widget:"text",text:"x",line_height:1e300}"#,
        r#"root:{widget:"text",text:"x",basis:1e300}"#,
        r#"root:{widget:"text",text:"x",shrink:1e300}"#,
        r#"root:{widget:"text",text:"x",grow:1e300}"#,
        r#"root:{widget:"column",justify:"unsupported",children:[]}"#,
        r#"root:{widget:"column",width:1e300,children:[]}"#,
        r#"root:{widget:"column",min_width:1e300,children:[]}"#,
        r#"root:{widget:"column",max_width:1e300,children:[]}"#,
        r#"root:{widget:"grid",column_gap:1e300,min_column_width:1e300,children:[]}"#,
        r#"root:{widget:"column",background_inset:[0,-1,0,0],children:[]}"#,
    ] {
        assert!(resolve(&document(body)).is_err(), "{body}");
    }
    resolve(&document(
        r#"root:{widget:"column",background_inset:[1,2,3,4],children:[]}"#,
    ))
    .unwrap();
}

#[test]
fn model_bound_constraints_are_checked_transactionally() {
    let mut doc =
        document(r#"root: {widget: "text", text: "x", min_width: "= $model.low", max_width: 80}"#);
    doc.model = Some(json!({"low": 40}));
    let tree = resolve(&doc).unwrap();
    let bindings = bindings::compile(&doc).unwrap();
    let errors = bindings::reevaluate(&tree, &bindings, "model.low", &json!(100)).unwrap_err();
    assert!(errors.iter().any(|d| d.code == "layout-conflict"));
    assert_eq!(tree.nodes["root"].ports["min_width"], json!(40.0));
    doc.model = Some(json!({"low": 100}));
    assert!(
        resolve(&doc)
            .unwrap_err()
            .iter()
            .any(|d| d.code == "layout-conflict")
    );
}

#[test]
fn template_bound_constraints_are_checked_after_item_evaluation() {
    let doc = document(
        r#"
root: {widget: "list", rows: [{id: "one", cells: ["x"]}], row: "label", row_height: 24}
label: {widget: "text", text: "x", min_width: "= $item.minimum", max_width: 80}
"#,
    );
    let tree = resolve(&doc).unwrap();
    let bindings = bindings::compile(&doc).unwrap();
    let error = bindings::template_instantiate(
        "label",
        &tree.nodes["label"],
        &bindings,
        &json!({}),
        &json!({"minimum":100}),
    )
    .unwrap_err();
    assert_eq!(error.code, "layout-conflict");
}
