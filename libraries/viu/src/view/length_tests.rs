// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[test]
fn nested_control_length_names_resolve_and_report_typos() {
    let cases = [
        (
            "block-list",
            "/initial/0/space",
            json!({"initial":[{"kind":"text","space":0}]}),
        ),
        (
            "block-list",
            "/initial/0/body_max_width",
            json!({"initial":[{"kind":"collapse","body_max_width":0}]}),
        ),
        (
            "cell-grid",
            "/initial/0/0/max_width",
            json!({"initial":[[{"collapse":"Some text","max_width":0}]]}),
        ),
        (
            "canvas",
            "/properties/shapes/0/radius",
            json!({"properties":{"shapes":[{"kind":"circle","radius":0}]}}),
        ),
        (
            "composition",
            "/initial/nodes/0/bottom",
            json!({"initial":{"nodes":[{"kind":"space","bottom":0}]}}),
        ),
        (
            "composition",
            "/initial/nodes/0/height_available_minus",
            json!({"initial":{"nodes":[{"kind":"plot","height_available_minus":0}]}}),
        ),
        (
            "composition",
            "/initial/nodes/0/series/0/radius",
            json!({"initial":{"nodes":[{"kind":"plot","series":[{"kind":"points","radius":0}]}]}}),
        ),
        (
            "settings-browser",
            "/initial/sections/0/rows/0/grid/chip/width",
            json!({"initial":{"sections":[{"rows":[{"kind":"choice","presentation":"colour-grid","grid":{"chip":{"width":0}}}]}]}}),
        ),
        (
            "settings-browser",
            "/initial/sections/0/rows/0/grid/item/padding",
            json!({"initial":{"sections":[{"rows":[{"kind":"choice","presentation":"colour-grid","grid":{"item":{"padding":0}}}]}]}}),
        ),
        (
            "settings-browser",
            "/initial/sections/0/rows/0/grid/layout/gap",
            json!({"initial":{"sections":[{"rows":[{"kind":"choice","presentation":"colour-grid","grid":{"layout":{"gap":0}}}]}]}}),
        ),
    ];
    let lengths = crate::lengths::defaults();
    let mut failures = Vec::new();
    for (kind, pointer, mut definition) in cases {
        definition["kind"] = json!(kind);
        definition["label"] = json!("design.space_mdd");
        *definition.pointer_mut(pointer).unwrap() = json!("design.space_md");
        lengths.definition("size-test", 1, &mut definition).unwrap();
        if definition.pointer(pointer).and_then(Value::as_f64)
            != lengths.token(&json!("design.space_md"))
        {
            failures.push(format!("{kind}{pointer} did not resolve"));
        }
        assert_eq!(definition["label"], "design.space_mdd");
        *definition.pointer_mut(pointer).unwrap() = json!("design.space_mdd");
        let result = lengths.definition("size-test", 1, &mut definition);
        if !result.is_err_and(|error| {
            error.message.contains("size-test")
                && error.message.contains(pointer.rsplit('/').next().unwrap())
                && error.message.contains("nearest: design.space_md")
        }) {
            failures.push(format!("{kind}{pointer} did not diagnose the typo"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn whole_pixel_icon_sizes_round_tokens_against_live_style() {
    let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
        density: 0.85,
        ..Default::default()
    });
    let lengths = crate::lengths::Lengths::new(&theme.style());
    for (size, valid) in [
        (json!("design.icon_button"), true),
        (json!("design.space_md"), false),
        (json!(23.8), false),
    ] {
        let mut definition = json!({"id":"icon","kind":"icon","label":"","initial":{
            "name":"plus","size":size,"colour":[0,0,0],"enabled":true,"selected":false
        }});
        lengths.definition("icon", 1, &mut definition).unwrap();
        if valid {
            assert_eq!(definition["initial"]["size"].as_f64(), Some(28.0));
        }
        assert_eq!(Widget::decode(&definition).is_ok(), valid, "{definition}");
    }
}

#[test]
fn compact_dopus_location_rows_retain_the_live_minimum() {
    let source = include_str!("../../../../apps/dopus/scene.mix");
    let doc = scene::parse(source).unwrap();
    let style = toolkit::Theme::embedded()
        .with_ui(settings::model::CommonUi {
            density: 0.85,
            ..Default::default()
        })
        .style();
    let lengths = crate::lengths::Lengths::new(&style);
    for row in ["left-location-row", "right-location-row"] {
        for port in ["height", "max_height"] {
            let actual = lengths.token(&doc.nodes[row].ports[port]).unwrap();
            assert_eq!(actual, style.pane_header, "{row}.{port}");
            assert!(actual >= style.control.max(style.control_small + style.space_sm));
        }
    }
}

#[test]
fn live_length_changes_invalidate_measurement_nodes_and_cached_rows() {
    let mut view = SceneView::new("---\nscene: 1\nname: lengths\ncitizen: test\n---\n```mix\nroot: {widget: column, children: [list], padding: \"design.space_sm\", padding_x: \"design.tool_margin\", padding_y: \"design.tool_margin\"}\nlist: {widget: list, rows: [{id: one, cells: []}], row: item, row_height: \"design.control\"}\nitem: {widget: row, children: [], height: \"design.control\"}\n```\n").unwrap();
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
            json!(theme.style().control)
        );
        assert_eq!(
            cached.2["list"].instances["one"]["item"].ports["height"],
            json!(theme.style().control)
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
fn scene_view_text_steps_paint_like_authored_numbers() {
    let draw = |size: &str, theme: &toolkit::Theme| {
        let source = format!(
            r#"---
scene: 1
name: text-size
citizen: test
---
```mix
root: {{widget: column, children: [sample, code, list]}}
sample: {{widget: text, text: "Sample", size: {size}, height: 52, line_height: 48}}
code: {{widget: text, text: "Mono", size: {size}, mono: true}}
list: {{widget: list, rows: [{{id: one, cells: ["Row"]}}], row: item, row_height: 48}}
item: {{widget: row, children: [row_text]}}
row_text: {{widget: text, text: "{{cells[0]}}", size: {size}}}
```
"#
        );
        let mut view = SceneView::new(&source).unwrap();
        let ctx = egui::Context::default();
        crate::appearance::install_theme(&ctx, theme).unwrap();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(360., 220.),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        );
        output.textures_delta.clear();
        let painted: Vec<_> = output
            .shapes
            .into_iter()
            .filter_map(|shape| {
                let egui::Shape::Text(text) = shape.shape else {
                    return None;
                };
                let font = text.galley.job.sections.first()?.format.font_id.clone();
                Some((
                    text.galley.job.text.clone(),
                    font,
                    text.visual_bounding_rect(),
                ))
            })
            .collect();
        assert_eq!(painted.len(), 3, "{painted:?}");
        assert_eq!(painted[0].0, "Sample");
        assert_eq!(painted[1].0, "Mono");
        assert_eq!(painted[1].1.family, egui::FontFamily::Monospace);
        assert_eq!(painted[2].0, "Row");
        (view.geometry, painted)
    };

    for font_size in [None, Some(18.0)] {
        let overlay = toolkit::theme::Overlay::from_appearance(&settings::model::Appearance {
            font_size,
            ..Default::default()
        });
        let theme_at = |text_scale| {
            toolkit::Theme::embedded()
                .with_overlay(overlay.clone())
                .unwrap()
                .with_ui(settings::model::CommonUi {
                    text_scale,
                    ..Default::default()
                })
        };
        let theme_one = theme_at(1.0);
        let theme_big = theme_at(1.5);
        for (step, number) in [
            ("caption", "11.5"),
            ("small", "12"),
            ("label", "13"),
            ("title", "14"),
            ("subheading", "16"),
            ("heading", "18"),
            ("display", "24"),
        ] {
            let token = format!(r#""design.text_{step}""#);
            let one_token = draw(&token, &theme_one);
            let one_literal = draw(number, &theme_one);
            assert_eq!(
                one_token, one_literal,
                "{step} scale=1.0 font={font_size:?}"
            );
            let big_token = draw(&token, &theme_big);
            let big_literal = draw(number, &theme_big);
            assert_eq!(
                big_token, big_literal,
                "{step} scale=1.5 font={font_size:?}"
            );
            for i in 0..3 {
                assert!(
                    big_token.1[i].1.size > one_token.1[i].1.size,
                    "{step} item {i} did not grow at 1.5 ({} <= {})",
                    big_token.1[i].1.size,
                    one_token.1[i].1.size
                );
            }
        }
    }
}

#[test]
fn design_tokens_resolve_in_nested_ports_and_control_definitions() {
    let source = r##"---
scene: 1
name: nested-lengths
citizen: test
---
```mix
root: {
  widget: "dock",
  children: ["side", "body"],
  placements: {
    side: {edge: "left", size: 80, min_size: "design.dialog_min_width", max_fraction: 0.8, panel: true},
    body: {edge: "fill"}
  }
}
side: {
  widget: "column",
  background: "#ff0000",
  fill: true,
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
"##;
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
    let resolved = &view.measurement_nodes.as_ref().unwrap().1;
    assert_eq!(
        resolved["root"].ports["placements"]["side"]["min_size"],
        json!(style.dialog_min_width)
    );
    assert!(
        side.width() >= min_width - 24.0,
        "side panel content bounds: {side:?}"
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

#[test]
fn dopus_and_chooser_use_form_tokens_without_viu_metrics() {
    let lengths = crate::lengths::defaults();
    for (name, expected) in [
        ("design.control", 32.0),
        ("design.space_roomy", 12.0),
        ("design.space_sm", 4.0),
    ] {
        assert_eq!(
            lengths.token(&json!(name)),
            Some(expected),
            "missing or wrong form metric {name}"
        );
    }
    let ctx = egui::Context::default();
    crate::appearance::install(&ctx);
    let chooser_source = include_str!("../../../../apps/dopus/chooser.scene.mix");
    let chooser_model = json!({
        "values": {"form": {"open": false, "title": "", "body": "", "field": null, "choices": []}},
        "option_rows": 0,
        "save_hidden": false,
        "filter": null,
        "footer": [
            {"id": "cancel", "kind": "button", "label": "Cancel", "initial": "", "properties": {"text": "Cancel"}},
            {"id": "accept", "kind": "button", "label": "Save", "initial": "", "properties": {"text": "Save", "style": "primary"}}
        ],
        "places_toggle": {"id": "places-toggle", "kind": "button", "label": "Places", "initial": "", "properties": {"style": "icon", "icon": "panel-left"}},
        "up": {"id": "up", "kind": "button", "label": "Up", "initial": "", "properties": {"style": "icon", "icon": "arrow-up"}},
        "places_hidden": true,
        "places_background": "design.sidebar",
        "places_control": {"id": "places", "kind": "navigation-list", "label": "Places", "initial": {"rows": []}, "properties": {}}
    });
    let mut chooser = SceneView::with_model(chooser_source, chooser_model)
        .expect("chooser scene should resolve without __viu_metrics");
    for _ in 0..3 {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(615.0, 450.0),
                )),
                ..Default::default()
            },
            |ui| {
                chooser.show(ui);
            },
        )
        .drop_without_applying_deltas();
    }
    let controls = chooser.geometry["controls-pane"];
    let name_row = chooser.geometry["name-row"];
    let loc_row = chooser.geometry["location-row"];
    let places_toggle = chooser.geometry["places-toggle"];
    assert!(
        (name_row.left() - controls.left() - 12.0).abs() < 1.0,
        "controls-pane horizontal padding should come from dialog_padding_x (12): controls={controls:?} name_row={name_row:?}"
    );
    assert!(
        (places_toggle.top() - loc_row.top() - 4.0).abs() < 1.0,
        "location-row top padding should come from dialog_field_gap (4): loc_row={loc_row:?} toggle={places_toggle:?}"
    );
    let dopus_source = include_str!("../../../../apps/dopus/scene.mix");
    let dopus_model = json!({
        "active": 0,
        "split": 0.5,
        "viewer_hidden": true,
        "places_hidden": true,
        "places_background": "design.sidebar",
        "places_control": {"id": "places", "kind": "navigation-list", "label": "Places", "initial": {"rows": []}, "properties": {}},
        "places_toggle": {"id": "places-toggle", "kind": "button", "label": "Places", "initial": "", "properties": {"style": "icon", "icon": "panel-left"}},
        "properties_toggle": {"id": "properties-toggle", "kind": "button", "label": "Properties", "initial": "", "properties": {"style": "icon", "icon": "panel-right"}},
        "properties_hidden": true,
        "properties_control": {"id": "properties", "kind": "property-grid", "label": "Properties", "initial": [], "properties": {}},
        "location_controls": {
            "left": {"id": "left-location", "kind": "field", "label": "Left", "initial": "/home/user", "properties": {}},
            "right": {"id": "right-location", "kind": "field", "label": "Right", "initial": "/home/user", "properties": {}}
        },
        "layout": {
            "form": {"edge": "top", "size": 0},
            "places-pane": {"edge": "left", "size": 170, "panel": true},
            "properties-pane": {"edge": "right", "size": 220, "panel": true},
            "center-pane": {"edge": "fill"}
        }
    });
    let mut dopus = SceneView::with_model(dopus_source, dopus_model)
        .expect("dopus scene should resolve without __viu_metrics");
    for _ in 0..3 {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1040.0, 680.0),
                )),
                ..Default::default()
            },
            |ui| {
                dopus.show(ui);
            },
        )
        .drop_without_applying_deltas();
    }
    let left_loc = dopus.geometry["left-location-row"];
    let header = toolkit::chrome::Chrome::of(&ctx).style.pane_header as f32;
    assert!(
        (left_loc.height() - header).abs() < 1.0,
        "left-location-row height should come from pane_header ({header}): {left_loc:?}"
    );
}
