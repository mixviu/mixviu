// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[test]
fn live_length_changes_invalidate_measurement_nodes_and_cached_rows() {
    let mut view = SceneView::new("---\nscene: 1\nname: lengths\ncitizen: test\n---\n```mix\nroot: {widget: column, children: [list], padding: \"design.space_sm\", padding_x: \"design.tool_margin\", padding_y: \"design.tool_margin\"}\nlist: {widget: list, rows: [{id: one, cells: []}], row: item, row_height: \"design.field_height\"}\nitem: {widget: row, children: [], height: \"design.field_height\"}\n```\n").unwrap();
    let ctx = egui::Context::default();
    let mut previous = None;
    for (density, mode) in [
        (1.0, design::Mode::Dark),
        (1.2, design::Mode::Dark),
        (1.2, design::Mode::Light),
    ] {
        let theme = toolkit::Theme::embedded()
            .with_choice(&toolkit::theme::Choice {
                mode: Some(mode),
                ..Default::default()
            })
            .unwrap()
            .with_ui(settings::model::CommonUi {
                density,
                ..Default::default()
            });
        crate::appearance::install_theme(&ctx, &theme).unwrap();
        ctx.run_ui(Default::default(), |ui| {
            view.show(ui);
        })
        .drop_without_applying_deltas();
        let cached = view.measurement_nodes.as_ref().unwrap();
        for axis in ["padding_x", "padding_y"] {
            assert_eq!(
                cached.1["root"].ports[axis],
                json!(theme.style().tool_margin)
            );
            assert_eq!(view.tree.nodes["root"].ports[axis], "design.tool_margin");
        }
        assert_eq!(
            cached.1["list"].ports["row_height"],
            json!(theme.style().field_height)
        );
        assert_eq!(
            cached.2["list"].instances["one"]["item"].ports["height"],
            json!(theme.style().field_height)
        );
        let current = cached.1.clone();
        if let Some((last, last_density)) = previous {
            assert_eq!(
                std::sync::Arc::ptr_eq(&last, &current),
                last_density == density
            );
        }
        previous = Some((current, density));
    }
}

#[test]
fn design_tokens_resolve_in_nested_ports_and_control_definitions() {
    let source = r#"---
scene: 1
name: nested-lengths
citizen: test
---
```mix
root: {
  widget: "dock",
  children: ["side", "body"],
  placements: {
    side: {edge: "left", size: 80, min_size: "design.dialog_min_width", panel: true},
    body: {edge: "fill"}
  }
}
side: {
  widget: "column",
  background: "#ff0000",
  background_inset: ["design.space_sm", "design.space_md", "design.space_sm", "design.space_md"],
  children: ["side_label"]
}
side_label: {
  widget: "control",
  definition: {id: "side_label", kind: "label", label: "", initial: "design.space_md", properties: {size: "design.text_heading"}}
}
body: {
  widget: "column",
  children: ["path_field", "subject_label", "dialog"]
}
path_field: {
  widget: "control",
  definition: {id: "path_field", kind: "field", label: "", initial: "/home/user/design.space_md", properties: {width: "design.dialog_min_width"}}
}
subject_label: {
  widget: "control",
  definition: {id: "subject_label", kind: "label", label: "", initial: "Re: design.space_md", properties: {}}
}
dialog: {
  widget: "control",
  definition: {
    id: "dialog",
    kind: "dialog-form",
    label: "",
    initial: {open: true, title: "design.space_lg", body: "design.space_md", width: "design.dialog_min_width", choices: [{id: "ok", label: "OK", enabled: true}]},
    properties: {style: "gold"}
  }
}
```
"#;
    let mut view = SceneView::new(source).expect("nested design tokens should validate");
    let ctx = egui::Context::default();
    crate::appearance::install(&ctx);
    let mut output = egui::FullOutput::default();
    for _ in 0..3 {
        output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 540.0),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        );
        output.textures_delta.clear();
    }
    let style = toolkit::chrome::Chrome::of(&ctx).style;
    let min_width = style.dialog_min_width as f32;
    let side = view.geometry["side"];
    assert!(
        side.width() >= min_width - 1.0,
        "placements.*.min_size should widen side panel to {min_width}, got {side:?}"
    );
    let path_field = view.geometry["path_field"];
    assert!(
        (path_field.width() - min_width).abs() < 4.0,
        "control definition.properties.width should size field to {min_width}, got {path_field:?}"
    );
    let red = egui::Color32::from_rgb(0xff, 0x00, 0x00);
    let inset_rect = output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.fill == red => Some(r.rect),
            _ => None,
        })
        .expect("inset red rect drawn");
    assert!(
        (inset_rect.left() - side.left() - style.space_md as f32).abs() < 1.0
            && (side.right() - inset_rect.right() - style.space_md as f32).abs() < 1.0
            && (inset_rect.top() - side.top() - style.space_sm as f32).abs() < 1.0
            && (side.bottom() - inset_rect.bottom() - style.space_sm as f32).abs() < 1.0,
        "background_inset tokens did not inset {inset_rect:?} inside {side:?}"
    );
    // Data that looks like a design.* size name must never be rewritten.
    let drawn_text: Vec<String> = output
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
            _ => None,
        })
        .collect();
    for literal in [
        "design.space_md",
        "/home/user/design.space_md",
        "Re: design.space_md",
        "design.space_lg",
    ] {
        assert!(
            drawn_text.iter().any(|t| t.contains(literal)),
            "expected untouched literal {literal:?} in {drawn_text:?}"
        );
    }
    // Unknown token on a control size key names the control, key and nearest valid token.
    let bad = source.replace(
        "width: \"design.dialog_min_width\"",
        "width: \"design.space_mdd\"",
    );
    let err = SceneView::new(&bad)
        .err()
        .expect("unknown control token refused");
    assert!(
        err.contains("path_field") && err.contains("width") && err.contains("space_md"),
        "expected control, key and nearest valid name in: {err}"
    );
}

#[test]
fn command_bar_takes_its_own_height_in_content_sized_row() {
    let source = r#"---
scene: 1
name: command-bar-height
citizen: test
---
```mix
root: {widget: "column", children: ["header", "below"], gap: 4}
header: {widget: "row", cross_align: "center", children: ["bar", "title"], gap: 8}
bar: {
  widget: "control",
  definition: {
    id: "bar",
    kind: "command-bar",
    label: "Pane",
    initial: [{id: "toggle", label: "Toggle", icon: "panel-left", enabled: true}],
    properties: {hostable: false, style: "gold"}
  }
}
title: {widget: "text", text: "Messages"}
below: {widget: "text", text: "Body"}
```
"#;
    let mut view = SceneView::new(source).unwrap();
    let ctx = egui::Context::default();
    crate::appearance::install(&ctx);
    for _ in 0..3 {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 500.0),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        )
        .drop_without_applying_deltas();
    }
    let bar = view.geometry["bar"];
    let header = view.geometry["header"];
    let below = view.geometry["below"];
    let icon = toolkit::button::icon_button_of(&ctx);
    assert!(
        (bar.height() - icon).abs() <= 4.0,
        "command-bar should take its own height (~{icon}), got {bar:?}"
    );
    assert!(
        header.height() <= icon + 8.0,
        "content-sized row should stay near button height, got {header:?}"
    );
    assert!(
        below.top() < 80.0,
        "sibling below header should not be pushed down to bottom: {below:?}"
    );
}

#[test]
fn control_honours_grow_and_fill_directly_in_row() {
    for (row_extra, sizing) in [
        ("cross_align: \"center\", ", "fill: true"),
        ("cross_align: \"center\", ", "grow: 1"),
        ("", "fill: true"),
        ("", "grow: 1"),
    ] {
        let source = format!(
            r#"---
scene: 1
name: control-row-flex
citizen: test
---
```mix
root: {{widget: "row", fill: true, {row_extra}gap: 8, children: ["left", "mid", "right"]}}
left: {{widget: "control", definition: {{id: "left", kind: "button", label: "Left", initial: "", properties: {{text: "L"}}}}}}
mid: {{widget: "control", {sizing}, definition: {{id: "mid", kind: "field", label: "Path", initial: "/tmp", properties: {{}}}}}}
right: {{widget: "control", definition: {{id: "right", kind: "button", label: "Right", initial: "", properties: {{text: "R"}}}}}}
```
"#
        );
        let mut view = SceneView::new(&source).unwrap_or_else(|e| panic!("{sizing}: {e}"));
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        for _ in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(500.0, 120.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            )
            .drop_without_applying_deltas();
        }
        let left = view.geometry["left"];
        let mid = view.geometry["mid"];
        let right = view.geometry["right"];
        assert!(
            mid.width() > 300.0,
            "{row_extra}{sizing}: control in row should fill middle space, got {mid:?}"
        );
        assert!(
            left.right() <= mid.left() + 0.5 && mid.right() <= right.left() + 0.5,
            "{row_extra}{sizing}: controls should not overlap: left={left:?} mid={mid:?} right={right:?}"
        );
        assert!(
            right.right() <= 500.5 && right.right() > 450.0,
            "{row_extra}{sizing}: trailing button should sit at right edge: {right:?}"
        );
    }
}
