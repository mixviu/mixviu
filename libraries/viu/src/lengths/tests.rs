// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[test]
fn widget_sizes_at_each_density() {
    use design::{ButtonSize, collection::Metrics, family::button::ButtonGeometry};
    for (density, row) in [(0.85, 24.), (1.0, 24.), (1.2, 30.)] {
        let theme = toolkit::Theme::embedded().with_ui(toolkit::ui_scale::CommonUi {
            density,
            ..Default::default()
        });
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &theme);
        ctx.run_ui(Default::default(), |ui| {
            use toolkit::datatable::{Density, row_height};
            assert_eq!(toolkit::collection::metrics(ui).row, row);
            assert_eq!(row_height(ui, Density::Compact), 24.);
            assert_eq!(row_height(ui, Density::Comfortable), 30.);
        })
        .drop_without_applying_deltas();
        let style = theme.style();
        let lengths = Lengths::new(&style);
        for (name, value) in [
            ("panel_card_inset", 16.),
            ("panel_card_gap", 6.),
            ("panel_section_gap", 10.),
            ("panel_inline_gap", 8.),
            ("panel_action_size", 28.),
            ("panel_action_radius", 6.),
            ("notification_radius", 4.),
            ("notification_line_height", 18.),
            ("notification_summary_height", 20.),
            ("notes_pager_height", 30.),
            ("notes_pager_label", 12.),
            ("calendar_column_min", 38.),
            ("calendar_week_height", 48.),
        ] {
            assert_eq!(lengths.0[name], value, "{name} at {density}");
        }
        for (m, expected) in [
            (
                Metrics::compact(&style),
                [24., 10., 16., 4., 12., 10.5, 11.5, 12., 6.],
            ),
            (
                Metrics::comfortable(&style),
                [30., 12., 18., 6., 13., 11.5, 12.5, 14., 8.],
            ),
        ] {
            let actual = [
                m.row,
                m.pad,
                m.icon,
                m.gap,
                m.body,
                m.caption,
                m.header,
                m.sort_icon,
                m.sort_gap,
            ];
            assert_eq!(actual, expected);
        }
        assert_eq!(style.collection_radius, 6.);
        assert_eq!(design::text_field::FORM_LABEL_GAP, 12.);
        for (size, expected) in [
            (ButtonSize::Sm, [24., 14., 12.]),
            (ButtonSize::Md, [30., 18., 14.]),
            (ButtonSize::Lg, [30., 18., 14.]),
        ] {
            let g = ButtonGeometry::for_size(&style, size);
            assert_eq!([g.height, g.icon, g.glyph], expected);
        }
        for (name, expected) in [
            ("button_label_size", 12.5),
            ("button_control_padding", 8.),
            ("button_icon_gap", 6.),
            ("dialog_choice_gap", 6.),
            ("button_icon_radius", 6.),
            ("button_border_width", 1.),
            ("focus_ring", 2.),
            ("dialog_button_height", 30.),
            ("dialog_button_min", 84.),
            ("panel_button_padding_x", 20.),
            ("panel_button_padding_y", 8.),
            ("panel_button_icon", 16.),
            ("panel_button_travel", 1.),
            ("field_text_height", 24.),
            ("field_clear_height", 20.),
            ("field_text_radius", 3.),
            ("field_text_padding_x", 6.),
            ("field_text_size", 12.),
            ("field_line_height", 16.),
            ("field_text_padding_y", 4.),
            ("field_border_width", 1.),
            ("field_caret_width", 2.),
            ("field_icon_gap", 4.),
            ("field_search_icon", 16.),
            ("field_clear_icon", 10.),
            ("field_clear_inset", 2.),
            ("tooltip_size", 11.5),
            ("tooltip_line_height", 16.),
            ("tooltip_padding_x", 6.),
            ("tooltip_min_height", 24.),
            ("tooltip_radius", 4.),
            ("tooltip_border_width", 1.),
            ("tooltip_rich_gap", 4.),
            ("tooltip_preview_width", 240.),
            ("tooltip_preview_height", 150.),
            ("tooltip_shadow_margin", 12.),
            ("tooltip_menu_side_room", 120.),
        ] {
            assert_eq!(lengths.0[name], expected, "{name} at {density}");
        }
    }
}

fn expected_length(name: &str, value: f64) -> f64 {
    if name.starts_with("row") || name.starts_with("control") || name == "pane_footer" {
        design::geometry::even(value)
    } else {
        value
    }
}

#[test]
fn shared_scene_lengths_follow_density_only_for_layout() {
    use design::geometry::{Density, Geometry, apply};
    let style = toolkit::Theme::embedded().raw_style();
    for (density, factor) in Density::ALL.into_iter().zip([0.85, 1.0, 1.2]) {
        let lengths = Lengths::new(&apply(
            style,
            &Geometry {
                density,
                ..Default::default()
            },
        ));
        for (name, base) in [
            ("space_snug", 6.0),
            ("space_roomy", 12.0),
            ("row", 28.0),
            ("row_tall", 36.0),
            ("row_double", 44.0),
            ("control", 28.0),
            ("control_small", 24.0),
            ("pane_footer", 30.0),
            ("section_gap", 16.0),
            ("control_row_height", 28.0),
            ("dialog_padding_x", 12.0),
            ("dialog_field_gap", 4.0),
        ] {
            assert_eq!(lengths.0[name], expected_length(name, base * factor), "{name} {density:?}");
        }
        for (name, base) in [("pane_header", 44.0), ("pane_control", 32.0)] {
            assert_eq!(lengths.0[name], (base * factor / 2.0).round() * 2.0);
        }
        assert_eq!(lengths.0["pane_inset"], (8.0 * factor).round());
        for (name, size) in [
            ("text_caption", 11.0),
            ("text_small", 12.0),
            ("text_label", 13.0),
            ("text_title", 14.0),
            ("text_subheading", 16.0),
            ("text_heading", 18.0),
            ("text_display", 24.0),
            ("icon_small", 16.0),
            ("icon_medium", 24.0),
            ("icon_large", 32.0),
        ] {
            assert_eq!(lengths.0[name], size, "{name} {density:?}");
        }
    }
}

#[test]
fn live_theme_style_scales_only_layout_names_at_continuous_density() {
    let base_style = toolkit::Theme::embedded().raw_style();
    let overlay = toolkit::theme::Overlay::from_appearance(&settings::model::Appearance {
        font_size: Some(18.0),
        ..Default::default()
    });
    for density in [0.9, 1.1] {
        let theme = toolkit::Theme::embedded()
            .with_overlay(overlay.clone())
            .unwrap()
            .with_ui(settings::model::CommonUi {
                density,
                text_scale: 1.5,
                ..Default::default()
            });
        assert_ne!(theme.interface_size_scale(), 1.0);
        let style = theme.style();
        assert_ne!(style.body_size, base_style.body_size);
        let lengths = Lengths::new(&style);
        for (name, base) in [
            ("space_snug", 6.0),
            ("space_roomy", 12.0),
            ("row", 28.0),
            ("row_tall", 36.0),
            ("row_double", 44.0),
            ("control", 28.0),
            ("control_small", 24.0),
            ("pane_footer", 30.0),
            ("section_gap", 16.0),
        ] {
            assert_eq!(lengths.0[name], expected_length(name, base * density), "{name} {density}");
        }
        for (name, base) in [("pane_header", 44.0), ("pane_control", 32.0)] {
            assert_eq!(
                lengths.0[name],
                (base * density / 2.0).round() * 2.0,
                "{name} {density}"
            );
        }
        assert_eq!(lengths.0["pane_inset"], (8.0 * density).round());
        for (name, size) in [
            ("text_caption", 11.0),
            ("text_small", 12.0),
            ("text_label", 13.0),
            ("text_title", 14.0),
            ("text_subheading", 16.0),
            ("text_heading", 18.0),
            ("text_display", 24.0),
            ("icon_small", 16.0),
            ("icon_medium", 24.0),
            ("icon_large", 32.0),
        ] {
            assert_eq!(lengths.0[name], size, "{name} {density}");
        }
    }
}

#[test]
fn text_steps_use_explicit_list_for_design_size_flag() {
    let mut lengths = defaults().clone();
    lengths.0.insert("text_custom".into(), 15.0);
    let resolve = |token: &str| {
        let mut node = Node {
            family: "text".into(),
            ports: [("size".into(), json!(token))].into_iter().collect(),
            line: 1,
            is_template: false,
        };
        lengths.node("sample", &mut node).unwrap();
        node.ports.get("__design_size").cloned()
    };
    for name in AUTHORED_TEXT_STEPS {
        assert_eq!(resolve(&format!("design.{name}")), None, "{name}");
    }
    assert_eq!(resolve("design.notes_pager_label"), None);
    assert_eq!(resolve("design.body_size"), Some(json!(true)));
    assert_eq!(resolve("design.text_custom"), Some(json!(true)));
}

#[test]
fn every_scalar_length_port_accepts_and_resolves_a_token() {
    let lengths = defaults();
    let mut checked = 0;
    for family in [
        "window", "column", "row", "text", "button", "field", "list", "image", "drawing", "spacer",
        "grid", "dock", "band", "split", "panes", "control", "section", "content", "sides",
        "toggle",
    ] {
        for port in scene::describe(family).unwrap() {
            if !scene::is_length_port(&port.path) {
                continue;
            }
            assert_eq!(port.ty, "length", "{family}.{}", port.path);
            let mut node = Node {
                family: family.into(),
                ports: [(port.path.clone(), json!("design.space_md"))]
                    .into_iter()
                    .collect(),
                line: 9,
                is_template: false,
            };
            assert!(
                scene::validate_lengths("sample", &node).is_empty(),
                "{family}.{}",
                port.path
            );
            lengths.node("sample", &mut node).unwrap();
            assert_eq!(node.ports[&port.path], json!(lengths.0["space_md"]));
            checked += 1;
        }
    }
    assert!(checked >= 180, "{checked}");
}

#[test]
fn unknown_nonnumeric_and_out_of_range_tokens_are_validation_errors() {
    for token in [
        "design.no_such_length",
        "design.widgets",
        "design.icon_mask",
    ] {
        let source = format!(
            "---\nscene: 1\nname: token-test\ncitizen: test\n---\n```mix\nroot: {{widget: column, children: [], gap: \"{token}\"}}\n```\n"
        );
        let error = crate::view::SceneView::new(&source).err().expect("refused");
        assert!(
            error.contains("root.gap") && error.contains(token),
            "{error}"
        );
    }
    let source = "---\nscene: 1\nname: token-test\ncitizen: test\n---\n```mix\nroot: {widget: column, children: [], padding: \"design.dock_width\"}\n```\n";
    let mut lengths = defaults().clone();
    lengths.0.insert("dock_width".into(), 2000.);
    let mut tree = scene::resolve(&scene::parse(source).unwrap()).unwrap();
    assert!(lengths.scene(&mut tree).is_err());
}

#[test]
fn bindings_and_cached_list_instances_resolve_after_evaluation() {
    let source = "---\nscene: 1\nname: token-test\ncitizen: test\nmodel: {\"height\":\"design.field_height\"}\nwindow: {\"kind\":\"edge\",\"h\":\"design.title_bar_height\"}\n---\n```mix\nroot: {widget: list, rows: [{id: one, cells: [], length: \"design.space_md\"}], row: template, row_height: \"= $model.height\"}\ntemplate: {widget: spacer, size: \"= $item.length\"}\n```\n";
    let tree = scene::resolve(&scene::parse(source).unwrap()).unwrap();
    let mut lists = crate::templates::validate_templates(&tree).unwrap();
    let mut resolved = tree.clone();
    defaults().scene(&mut resolved).unwrap();
    assert_eq!(
        resolved.window.unwrap()["h"],
        json!(defaults().0["title_bar_height"])
    );
    assert_eq!(
        resolved.nodes["root"].ports["row_height"],
        json!(defaults().0["field_height"])
    );
    let node = lists
        .get_mut("root")
        .unwrap()
        .instances
        .get_mut("one")
        .unwrap()
        .get_mut("template")
        .unwrap();
    defaults().node("template", node).unwrap();
    assert_eq!(node.ports["size"], json!(defaults().0["space_md"]));
    assert_eq!(tree.window.unwrap()["h"], "design.title_bar_height");
    for (old, new, port) in [
        ("design.space_md", "design.unknown", "template.size"),
        ("design.title_bar_height", "design.unknown", "window.h"),
    ] {
        let invalid = source.replace(old, new);
        let error = crate::view::SceneView::new(&invalid)
            .err()
            .expect("refused");
        assert!(error.contains(port), "{error}");
    }
}

#[test]
fn shipped_scene_length_ports_keep_their_previous_values() {
    // Pin existing aliases and the new collection lengths. Numeric lengths
    // pass through unchanged.
    fn before(value: &Value, style: &ResolvedStyle) -> Value {
        match value.as_str() {
            Some("design.tool_margin") => json!(style.tool_margin),
            Some("design.tool_bar") => json!(style.tool_bar),
            Some("design.body_size") => json!(style.body_size),
            Some("design.bar_inset") => json!(style.bars_bar_inset),
            Some("design.bar_padding_y") => json!(style.bar_padding_y),
            Some("design.small_size") => json!(style.small_size),
            Some("design.space_xl") => json!(style.space_xl),
            Some("design.space_lg") => json!(style.space_lg),
            Some("design.space_md") => json!(style.space_md),
            Some("design.space_sm") => json!(style.space_sm),
            Some("design.space_xs") => json!(2.0),
            Some("design.space_snug") => json!(6.0),
            Some("design.space_roomy") => json!(12.0),
            Some("design.text_caption") => json!(11.0),
            Some("design.text_small") => json!(12.0),
            Some("design.text_label") => json!(13.0),
            Some("design.text_title") => json!(14.0),
            Some("design.text_heading") => json!(18.0),
            Some("design.text_display") => json!(24.0),
            Some("design.icon_small") => json!(16.0),
            Some("design.icon_medium") => json!(24.0),
            Some("design.icon_large") => json!(32.0),
            Some("design.row") => json!(28.0),
            Some("design.row_tall") => json!(36.0),
            Some("design.row_double") => json!(44.0),
            Some("design.control_small") => json!(24.0),
            Some("design.control") => json!(28.0),
            Some("design.radius_xs") => json!(4.0),
            Some("design.radius_m") => json!(16.0),
            Some("design.radius_l") => json!(32.0),
            Some("design.radius_xl") => json!(160.0),
            Some("design.item_spacing_x") => json!(style.item_spacing_x),
            Some("design.item_spacing_y") => json!(style.item_spacing_y),
            Some("design.control_row_height") => json!(style.control_row_height),
            Some("design.dialog_padding_x") => json!(style.dialog_padding_x),
            Some("design.dialog_field_gap") => json!(style.dialog_field_gap),
            Some("design.radius_s") => json!(f64::from(style.radius_s)),
            Some("design.radius_sm") => json!(f64::from(style.radius_sm)),
            Some("design.radius_pill") => json!(f64::from(style.radius_pill)),
            Some("design.icon_button") => json!(style.icon_button),
            Some("design.spacing_none") => json!(0.0),
            Some("design.spacing_xxxs") => json!(4.0),
            Some("design.spacing_xs") => json!(12.0),
            Some("design.edge_gap") => json!(6.0),
            Some("design.interact") => json!(24.0),
            Some("design.panel_card_inset") => json!(16.0),
            Some("design.panel_card_gap") => json!(6.0),
            Some("design.panel_section_gap") => json!(10.0),
            Some("design.panel_inline_gap") => json!(8.0),
            Some("design.panel_action_size") => json!(28.0),
            Some("design.panel_action_radius") => json!(6.0),
            Some("design.notification_radius") => json!(4.0),
            Some("design.notification_summary_height") => json!(20.0),
            Some("design.notes_header_height") => json!(style.menu_row_height.round()),
            Some("design.notification_line_height") => json!(18.0),
            Some("design.notes_pager_height") => json!(30.0),
            Some("design.notes_pager_label") => json!(12.0),
            Some("design.calendar_column_min") => json!(38.0),
            Some("design.calendar_week_height") => json!(48.0),
            Some("design.menu_row_height") => json!(style.menu_row_height),
            Some("design.menu_radius") => json!(f64::from(style.menu_radius)),
            Some("design.menu_row_padding_x") => json!(style.menu_row_padding_x),
            Some("design.collection_row") => json!(24.0),
            Some("design.collection_padding") => json!(10.0),
            Some("design.collection_gap") => json!(4.0),
            Some("design.collection_radius") => json!(6.0),
            Some("design.collection_text") => json!(12.0),
            Some("design.collection_caption") => json!(10.5),
            _ => {
                assert!(
                    !value.as_str().is_some_and(|s| s.starts_with("design.")),
                    "new shipped token needs a pinned oracle: {value}"
                );
                value.clone()
            }
        }
    }
    fn visit(
        path: &std::path::Path,
        style: &ResolvedStyle,
        lengths: &Lengths,
        scenes: &mut usize,
        ports: &mut usize,
    ) {
        if path.is_dir() {
            for entry in std::fs::read_dir(path).unwrap() {
                visit(&entry.unwrap().path(), style, lengths, scenes, ports);
            }
            return;
        }
        if !matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("mix" | "json")
        ) {
            return;
        }
        if path
            .components()
            .any(|p| p.as_os_str().to_string_lossy().contains("test"))
        {
            return;
        }
        let source = std::fs::read_to_string(path).unwrap();
        if path.extension().is_some_and(|e| e == "json") {
            fn embedded(value: &Value, lengths: &Lengths, scenes: &mut usize, ports: &mut usize) {
                if let Some(nodes) = value.get("scene").and_then(Value::as_object)
                    && nodes.contains_key("root")
                {
                    for (id, raw) in nodes {
                        let Some(family) = raw["widget"].as_str() else {
                            continue;
                        };
                        let mut node = Node {
                            family: family.into(),
                            ports: raw
                                .as_object()
                                .unwrap()
                                .iter()
                                .filter(|(k, _)| k.as_str() != "widget")
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect(),
                            line: 1,
                            is_template: false,
                        };
                        let old = node.clone();
                        lengths.node(id, &mut node).unwrap();
                        for (port, value) in &old.ports {
                            if scene::is_length_port(port) {
                                assert!(
                                    value.is_number(),
                                    "unconverted JSON length oracle: {id}.{port}"
                                );
                                assert_eq!(&node.ports[port], value, "{id}.{port}");
                                *ports += 1;
                            }
                        }
                    }
                    *scenes += 1;
                }
                match value {
                    Value::Object(o) => {
                        for v in o.values() {
                            embedded(v, lengths, scenes, ports);
                        }
                    }
                    Value::Array(a) => {
                        for v in a {
                            embedded(v, lengths, scenes, ports);
                        }
                    }
                    _ => (),
                }
            }
            embedded(
                &serde_json::from_str::<Value>(&source).unwrap(),
                lengths,
                scenes,
                ports,
            );
            return;
        }
        if !source.starts_with("---\n") {
            return;
        }
        let doc = scene::parse(&source).unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
        let tree = scene::resolve(&doc).unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
        let mut resolved = tree.clone();
        lengths
            .scene(&mut resolved)
            .unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
        for (id, node) in &tree.nodes {
            for (port, value) in &node.ports {
                if scene::is_length_port(port) {
                    assert_eq!(
                        resolved.nodes[id].ports[port],
                        before(value, style),
                        "{} {id}.{port}",
                        path.display()
                    );
                    *ports += 1;
                }
            }
        }
        if let Some(window) = &tree.window {
            for port in ["w", "h"] {
                if let Some(value) = window.get(port) {
                    assert_eq!(
                        resolved.window.as_ref().unwrap()[port],
                        before(value, style),
                        "{} window.{port}",
                        path.display()
                    );
                    *ports += 1;
                }
            }
        }
        *scenes += 1;
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let style = toolkit::Theme::embedded().style();
    let mut scenes = 0;
    let mut ports = 0;
    for dir in ["share/scenes", "apps"] {
        visit(
            &root.join(dir),
            &style,
            &Lengths::new(&style),
            &mut scenes,
            &mut ports,
        );
    }
    assert!(
        scenes >= 20 && ports >= 1000,
        "{scenes} scenes, {ports} ports"
    );
}
