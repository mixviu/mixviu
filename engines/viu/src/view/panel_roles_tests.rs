// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[test]
fn recalibrated_house_panel_colours() {
    // S7 PR1 pins the intended panel change to the retained house colours.
    // Columns: muted, faint, hover, pressed, border, strong border, separator,
    // selected collection fill (opaque, after the quantised wash composition).
    let expected = [
        [
            "#032935", "#50717b", "#cce2ea", "#d2e6ec", "#a7bfc7", "#799098", "#b2ced7", "#b2dce7",
        ],
        [
            "#b3c4c9", "#879ba1", "#425a62", "#576d73", "#51666d", "#657b82", "#364f57", "#1e4e5b",
        ],
        [
            "#321a18", "#75585d", "#d1adbd", "#edcddb", "#c7a2b0", "#997785", "#d5afbd", "#ecadcf",
        ],
        [
            "#cdbcba", "#a69093", "#6a4b5a", "#7a5f6c", "#745966", "#896d7a", "#5e414d", "#632547",
        ],
        [
            "#2c221b", "#766a61", "#eadbd0", "#ecdfd5", "#c6b7ac", "#97887e", "#d5c5ba", "#e1cec0",
        ],
        [
            "#c6bfba", "#9e958c", "#635244", "#746659", "#6d5f53", "#827467", "#57483b", "#584738",
        ],
        [
            "#0a2c14", "#55745d", "#d0e4d3", "#d5e7d8", "#aac1ae", "#7c9280", "#b7d0bb", "#bbdec2",
        ],
        [
            "#b8c4ba", "#8d9b8f", "#495b4d", "#5e6d61", "#57675b", "#6b7b6e", "#3e5042", "#2e4d35",
        ],
        [
            "#4d1e04", "#775548", "#cfada4", "#ebcdc5", "#c3a29a", "#997971", "#d5b0a6", "#efbbad",
        ],
        [
            "#cfbcb3", "#a89088", "#6d4c44", "#7d6059", "#765a52", "#8c6e66", "#614239", "#673629",
        ],
        [
            "#252525", "#6c6c6c", "#dedede", "#e2e2e2", "#bababa", "#8c8c8c", "#c9c9c9", "#c9c9c9",
        ],
        [
            "#c0c0c0", "#979797", "#565656", "#696969", "#626262", "#777777", "#4b4b4b", "#4e4e4e",
        ],
    ];
    // Dark muted ink was brightened by the contrast repair approved on 2026-12-13.
    let repaired_dark_muted = [
        "#c9dadf", "#e0cfcd", "#dad4cf", "#cfdbd0", "#e3d0c7", "#d6d6d6",
    ];
    for (scheme_index, scheme) in design::Scheme::REVISION_ONE.into_iter().enumerate() {
        for (mode_index, mode) in [design::Mode::Light, design::Mode::Dark]
            .into_iter()
            .enumerate()
        {
            let theme = toolkit::Theme::for_context(design::DesignContext {
                scheme,
                mode,
                style: Some(design::Style::Adwaita),
                ..Default::default()
            });
            for (index, name) in [
                "muted",
                "faint",
                "hover",
                "pressed",
                "border",
                "border.strong",
                "separator",
                "selected",
            ]
            .into_iter()
            .enumerate()
            {
                let actual = if name == "selected" {
                    let roles = roles(&theme, design::scale::DEFAULT_STRENGTH).unwrap();
                    linear(roles.colour(name).unwrap())
                } else {
                    scene_colour(&theme, &format!("panel.{name}")).unwrap()
                };
                let mut expected =
                    design::SrgbColour::from_hex(expected[scheme_index * 2 + mode_index][index])
                        .unwrap();
                let fitted: serde_json::Value = serde_json::from_str(include_str!(
                    "../../../../libraries/design/tests/fixtures/day2-export-changes.json"
                ))
                .unwrap();
                let export = match name {
                    "muted" => "text_dim",
                    "faint" => "text_faint",
                    "selected" => "row_selected",
                    "border" => "card_border",
                    "border.strong" => "field_border",
                    other => other,
                };
                let context = format!("{}/{}", scheme.name(), mode.name());
                if let Some(change) = fitted[&context].get(format!("/flat/{export}")) {
                    assert_eq!(
                        expected.to_srgba8(),
                        design::Colour8::from_hex(change[0].as_str().unwrap())
                            .unwrap()
                            .0
                    );
                    expected = design::SrgbColour::from_hex(change[1].as_str().unwrap()).unwrap();
                }
                if mode == design::Mode::Dark && name == "muted" {
                    expected =
                        design::SrgbColour::from_hex(repaired_dark_muted[scheme_index]).unwrap();
                }
                assert_eq!(
                    actual.to_array(),
                    expected.to_srgba8(),
                    "{scheme:?}/{mode:?} panel.{name}"
                );
            }
        }
    }
}

#[test]
fn selected_row_paints_an_outline_only_in_high_contrast() {
    fn has_border(shape: &egui::Shape, colour: Color32) -> bool {
        match shape {
            egui::Shape::Rect(rect) => rect.stroke.width == 1.0 && rect.stroke.color == colour,
            egui::Shape::Vec(shapes) => shapes.iter().any(|s| has_border(s, colour)),
            _ => false,
        }
    }
    let source = "---\nscene: 1\nname: selected-border\ncitizen: test\n---\n```mix\nroot:{widget:\"column\",children:[\"selected\"]}\nselected:{widget:\"row\",height:40,min_width:120,max_width:120,background:\"panel.selected\",hover:\"panel.hover\",children:[]}\n```\n";
    for (mode, contrast) in [
        (design::Mode::Light, design::Contrast::Normal),
        (design::Mode::Dark, design::Contrast::High),
    ] {
        let theme = Arc::new(toolkit::Theme::for_context(design::DesignContext {
            scheme: design::Scheme::Mono,
            mode,
            contrast,
            ..Default::default()
        }));
        let mut scene = super::super::SceneUi::with_theme(
            super::super::tests::content(source, None, false),
            theme.clone(),
        );
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        let mut pointer = pos2(300.0, 200.0);
        for frame in 0..3 {
            let output = ctx.run_ui(
                egui::RawInput {
                    time: Some(frame as f64),
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0))),
                    events: vec![egui::Event::PointerMoved(pointer)],
                    ..Default::default()
                },
                |ui| scene.show(ui, &mut Vec::new()),
            );
            let name = if frame == 2 {
                "panel.selected-hover-border"
            } else {
                "panel.selected-border"
            };
            assert_eq!(
                output
                    .shapes
                    .iter()
                    .any(|s| has_border(&s.shape, scene_colour(&theme, name).unwrap())),
                contrast == design::Contrast::High,
                "{mode:?} {contrast:?} frame={frame}"
            );
            if frame == 1 {
                pointer = scene
                    .layout
                    .placed
                    .iter()
                    .find(|p| p.id == "selected")
                    .unwrap()
                    .rect
                    .center();
            }
            output.drop_without_applying_deltas();
        }
    }
}

#[test]
fn hovered_rows_paint_muted_descendants_with_hover_ink() {
    fn text_colour(shape: &egui::Shape, label: &str) -> Option<Color32> {
        match shape {
            egui::Shape::Text(text) if text.galley.job.text == label => {
                Some(text.galley.job.sections[0].format.color)
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| text_colour(s, label)),
            _ => None,
        }
    }
    let source = r#"---
scene: 1
name: hover-muted
citizen: test
---
```mix
root:{widget:"column",children:["list","outside"]}
list:{widget:"list",rows:[{id:"example",cells:["Example"]}],row:"row",row_height:60,on_click:"pick"}
row:{widget:"row",height:60,min_width:160,max_width:160,background:"panel.background",hover:"panel.hover",children:["nested"]}
nested:{widget:"column",children:["muted","body"]}
muted:{widget:"text",text:"Muted",color:"panel.muted"}
body:{widget:"text",text:"Body",color:"panel.foreground"}
outside:{widget:"text",text:"Outside",color:"panel.muted"}
```
"#;
    for scheme in design::Scheme::REVISION_ONE {
        for mode in design::Mode::ALL {
            let theme = Arc::new(toolkit::Theme::for_context(design::DesignContext {
                scheme,
                mode,
                ..Default::default()
            }));
            let mut scene = super::super::SceneUi::with_theme(
                super::super::tests::content(source, None, false),
                theme.clone(),
            );
            let ctx = egui::Context::default();
            scene.setup(&ctx);
            let away = pos2(300.0, 200.0);
            let mut pointer = away;
            for frame in 0..4 {
                let output = ctx.run_ui(
                    egui::RawInput {
                        time: Some(frame as f64),
                        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0))),
                        events: vec![egui::Event::PointerMoved(pointer)],
                        ..Default::default()
                    },
                    |ui| scene.show(ui, &mut Vec::new()),
                );
                for (label, role) in [
                    (
                        "Muted",
                        if frame == 2 {
                            "panel.hover.ink.muted"
                        } else {
                            "panel.muted"
                        },
                    ),
                    ("Body", "panel.foreground"),
                    ("Outside", "panel.muted"),
                ] {
                    assert_eq!(
                        output
                            .shapes
                            .iter()
                            .find_map(|s| text_colour(&s.shape, label)),
                        scene_colour(&theme, role),
                        "{scheme:?}/{mode:?} frame={frame} {label}"
                    );
                }
                pointer = if frame == 1 {
                    scene
                        .layout
                        .placed
                        .iter()
                        .find(|p| p.id == "muted")
                        .unwrap()
                        .rect
                        .center()
                } else {
                    away
                };
                output.drop_without_applying_deltas();
            }
        }
    }
}

#[test]
fn s8_form_preserves_every_house_panel_role_in_twelve_contexts() {
    let mut differences = Vec::new();
    let fitted: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/day2-panel-changes.json")).unwrap();
    let mut fitted_checked = 0;
    let before = design::parse_design_source(
        design::SourceIdentity::new("frozen-house-panel"),
        include_str!(
            "../../../../services/settingsd/tests/fixtures/2026-12-11-before-610-scroll.theme.conf.mix"
        ),
    )
    .unwrap();
    for scheme in design::Scheme::REVISION_ONE {
        for mode in design::Mode::ALL {
            // S8 replaces the retired Plain/raw-source pixel oracle with the
            // independent house source also used by design's S8 token oracle.
            // #610's quiet scroll tokens do not change these panel colours.
            let context = design::desktop_tint::context(
                &before,
                design::DesignContext {
                    scheme,
                    mode,
                    style: Some(design::Style::Adwaita),
                    ..Default::default()
                },
            );
            let resolved = match design::compile_desktop_context(&before, context.clone()) {
                design::DesignCompileResult::Success(s) => s.candidate,
                design::DesignCompileResult::Fatal(f) => panic!("{:?}", f.diagnostics),
            };
            let dictionary = resolved.dictionary();
            let after = toolkit::Theme::for_context(design::DesignContext {
                scheme,
                mode,
                style: None,
                ..Default::default()
            });
            let accent = design::accent_for(dictionary, dictionary.style.unwrap().widgets).unwrap();
            let expected = design::roles::Roles::resolve_with_override(
                dictionary,
                mode,
                context.contrast,
                0.0,
                design::roles::from_bytes(accent.to_srgba8()),
                context
                    .accent
                    .resolve(mode)
                    .map(|c| design::roles::from_bytes(c.to_srgba8())),
            )
            .unwrap();
            let actual = roles(&after, 0.0).unwrap();
            assert_eq!(
                actual.values.keys().collect::<Vec<_>>(),
                expected.values.keys().collect::<Vec<_>>()
            );
            for (name, value) in &expected.values {
                let alias = match *name {
                    "accent" => "accent-fill",
                    "accent.hover" => "accent-hover",
                    "accent.soft" => "accent-soft",
                    "accent.ink" => "accent",
                    other => other,
                };
                let new = if *name == "selected" {
                    linear(actual.colour(name).unwrap())
                } else {
                    scene_colour(&after, &format!("panel.{alias}")).unwrap()
                }
                .to_array();
                let mut old = linear(value.colour).to_array();
                let context_name = format!("{}/{}", scheme.name(), mode.name());
                if let Some(change) = fitted[&context_name].get(*name) {
                    assert_eq!(
                        serde_json::json!(old),
                        change[0],
                        "previous {context_name} {name}"
                    );
                    old = serde_json::from_value(change[1].clone()).unwrap();
                    fitted_checked += 1;
                }
                if new != old {
                    differences.push(format!(
                        "DAY2_PANEL {}",
                        serde_json::json!({
                            "context":format!("{}/{}",scheme.name(),mode.name()),
                            "role":name,"old":old,"new":new
                        })
                    ));
                }
            }
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
    assert_eq!(
        fitted_checked,
        fitted
            .as_object()
            .unwrap()
            .values()
            .map(|v| v.as_object().unwrap().len())
            .sum::<usize>()
    );
}

#[test]
fn s8_selection_follows_selected_roles_with_explicit_accent() {
    // S6/S8 ruling: selected fill and ink come from their resolved roles.
    // An accent override is not an instruction to recolour every selection.
    for scheme in design::Scheme::REVISION_ONE {
        for mode in design::Mode::ALL {
            let make = |name| {
                toolkit::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    accent: design::AccentChoice::from_name(name).unwrap(),
                    ..Default::default()
                })
            };
            let blue = make("#3584e4");
            let red = make("#e43535");
            // The house context normalises accent inputs to the scheme tint.
            for theme in [&blue, &red] {
                let expected = roles(theme, design::scale::DEFAULT_STRENGTH).unwrap();
                for (alias, colour) in [
                    ("selected", expected.control_selection().fill),
                    ("selected-hover", expected.control_selection().hover),
                    ("selected-foreground", expected.control_selection().ink),
                    ("selected-border", expected.values["selected.border"].colour),
                    (
                        "selected-hover-border",
                        expected.values["selected.hover.border"].colour,
                    ),
                ] {
                    assert_eq!(
                        scene_colour(theme, &format!("panel.{alias}")),
                        Some(linear(colour)),
                        "{scheme:?}/{mode:?} {alias} accent={:?}",
                        theme.context().accent
                    );
                }
            }
        }
    }
}

#[test]
fn every_scheme_keeps_resolvable_panel_aliases() {
    for scheme in design::Scheme::ALL {
        for mode in design::Mode::ALL {
            let theme = toolkit::Theme::for_context(design::DesignContext {
                scheme,
                mode,
                ..Default::default()
            });
            for name in [
                "background",
                "raised",
                "foreground",
                "muted",
                "border",
                "accent",
                "accent-soft",
                "hover",
                "selected",
                "selected-hover",
                "selected-foreground",
                "selected-border",
                "selected-hover-border",
                "link",
                "focus",
                "danger",
                "danger.mark",
                "warning",
                "success",
            ] {
                assert!(
                    scene_colour(&theme, &format!("panel.{name}")).is_some(),
                    "{scheme:?} {mode:?} {name}"
                );
            }
        }
    }
}

const FURNITURE: &[&str] = &[
    include_str!("../../../../share/scenes/panel/scene.mix"),
    include_str!("../../../../share/scenes/topbar/scene.mix"),
    include_str!("../../../../share/scenes/toast/scene.mix"),
    include_str!("../../../../share/scenes/launcher/scene.mix"),
    include_str!("../../../../share/scenes/notes/scene.mix"),
    include_str!("../../../../share/scenes/network/scene.mix"),
    include_str!("../../../../share/scenes/volume/scene.mix"),
    include_str!("../../../../share/scenes/calendar/scene.mix"),
    include_str!("../../../../share/scenes/settings/scene.mix"),
    include_str!("../../../../share/scenes/workspace-rename/scene.mix"),
];

#[test]
fn furniture_colour_ports_and_expression_literals_are_semantic() {
    fn role(value: &Value) {
        let Some(value) = value.as_str() else { return };
        if value.starts_with("= ") {
            for quote in ['\'', '"'] {
                for literal in value.split(quote).skip(1).step_by(2) {
                    assert!(
                        literal.starts_with("panel.") || literal == "#00000000",
                        "{value}"
                    );
                }
            }
        } else {
            assert!(
                value.starts_with("panel.") || value == "#00000000",
                "{value}"
            );
        }
    }
    for source in FURNITURE {
        let doc = scene::parse(source).unwrap();
        assert_eq!(
            doc.nodes["root"].ports["background"],
            if doc.name == "toast" {
                "panel.raised"
            } else {
                "panel.background"
            },
            "{}",
            doc.name
        );
        for node in doc.nodes.values() {
            for (port, value) in &node.ports {
                if [
                    "background",
                    "hover",
                    "color",
                    "border",
                    "fill_color",
                    "stroke",
                ]
                .contains(&port.as_str())
                {
                    role(value);
                }
            }
        }
        // Includes the initial models, not only static ports.
        for word in source.split('"').chain(source.split('\'')) {
            if word.starts_with('#') && word.chars().skip(1).all(|c| c.is_ascii_hexdigit()) {
                assert_eq!(word, "#00000000");
            }
        }
    }
    let models = include_str!("../../../../share/scenes/lib/models.mix");
    for word in models.split('"') {
        if word.starts_with('#') {
            assert_eq!(word, "#00000000");
        }
    }
}

#[test]
fn furniture_ink_is_readable_on_every_shared_surface() {
    let mut failures = Vec::new();
    for scheme in design::Scheme::ALL {
        for mode in [design::Mode::Light, design::Mode::Dark] {
            let theme = toolkit::Theme::for_context(design::DesignContext {
                scheme,
                mode,
                ..Default::default()
            });
            for preview in design::Scheme::ALL {
                let role = format!("panel.accent.{}", preview.name());
                assert!(scene_colour(&theme, &role).is_some(), "{role}");
            }
            for source in FURNITURE
                .iter()
                .copied()
                .chain([include_str!("../../../../share/scenes/lib/models.mix")])
            {
                for role in source
                    .split(['"', '\''])
                    .map(|s| s.trim_end_matches('\\'))
                    .filter(|s| {
                        s.starts_with("panel.")
                            && !matches!(*s, "panel.accent." | "panel.accent-ink.")
                    })
                {
                    assert!(
                        scene_colour(&theme, role).is_some(),
                        "{scheme:?} {mode:?} {role}"
                    );
                }
            }
            for surface in [
                "panel.background",
                "panel.raised",
                "panel.hover",
                "panel.accent-soft",
            ] {
                let bg = scene_colour(&theme, surface).unwrap();
                assert_eq!(bg.a(), 255);
                if mode == design::Mode::Light {
                    assert_ne!(bg, Color32::WHITE);
                }
                for ink in [
                    "panel.foreground",
                    "panel.muted",
                    "panel.accent",
                    "panel.warning",
                    "panel.danger",
                    "panel.success",
                ] {
                    let ink = if surface == "panel.hover" && ink == "panel.muted" {
                        "panel.hover.ink.muted"
                    } else {
                        ink
                    };
                    let fg = scene_colour(&theme, ink).unwrap();
                    let ratio = reference::contrast(bg, fg);
                    if ratio < 4.5 {
                        failures.push(format!(
                            "{scheme:?}/{mode:?} {surface} {:?} {ink} {:?}: {ratio:.9} < 4.5",
                            bg.to_array(),
                            fg.to_array()
                        ));
                    }
                }
                if surface == "panel.hover" {
                    let muted = scene_colour(&theme, "panel.muted").unwrap();
                    let hover_muted = scene_colour(&theme, "panel.hover.ink.muted").unwrap();
                    let ink = scene_colour(&theme, "panel.foreground").unwrap();
                    let hover_ratio = reference::contrast(bg, hover_muted);
                    let resting_ratio = reference::contrast(bg, muted);
                    if hover_ratio > reference::contrast(bg, ink) {
                        failures.push(format!("{scheme:?}/{mode:?}: hover muted exceeds ink"));
                    }
                    if resting_ratio >= 4.5 && hover_ratio > resting_ratio {
                        failures.push(format!(
                            "{scheme:?}/{mode:?}: legible muted gains contrast on hover"
                        ));
                    }
                }
            }
            assert_ne!(
                scene_colour(&theme, "panel.raised"),
                scene_colour(&theme, "panel.hover")
            );
            let bytes =
                |name| design::roles::from_bytes(scene_colour(&theme, name).unwrap().to_array());
            assert!(design::roles::ratio(bytes("panel.background"), bytes("panel.border")) >= 1.3);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn scheme_preview_matches_live_accent() {
    for mode in [design::Mode::Light, design::Mode::Dark] {
        let theme = toolkit::Theme::for_context(design::DesignContext {
            scheme: design::Scheme::Ocean,
            mode,
            ..Default::default()
        });
        let [r, g, b, _] = theme.accent().unwrap().to_srgba8();
        assert_eq!(
            scene_colour(&theme, "panel.accent.ocean"),
            Some(Color32::from_rgb(r, g, b))
        );
        assert_eq!(
            scene_colour(&theme, "panel.accent.ocean.#123456"),
            scene_colour(&theme, "panel.accent.ocean")
        );
    }
}

#[test]
fn every_tile_has_its_own_fill_and_strong_neutral_ink() {
    for mode in [design::Mode::Light, design::Mode::Dark] {
        let theme = toolkit::Theme::for_context(design::DesignContext {
            scheme: design::Scheme::Ocean,
            mode,
            ..Default::default()
        });
        for scheme in design::Scheme::ALL {
            let fill = scene_colour(&theme, &format!("panel.accent.{}", scheme.name())).unwrap();
            let ink = scene_colour(&theme, &format!("panel.accent-ink.{}", scheme.name())).unwrap();
            let ratio = design::roles::ratio(
                design::roles::from_bytes(ink.to_array()),
                design::roles::from_bytes(fill.to_array()),
            );
            assert!(ratio >= 4.5, "{scheme:?} {mode:?}: {ratio}");
            assert!(ink == Color32::BLACK || ink == Color32::WHITE);
            println!("TILE {scheme:?} {mode:?} fill={fill:?} ink={ink:?} contrast={ratio:.6}");
        }
    }
}

#[test]
fn unknown_scheme_preview_uses_snapshot_accent() {
    let theme = toolkit::Theme::embedded();
    assert_eq!(
        scene_colour(&theme, "panel.accent.future-scheme.#123456"),
        Some(Color32::from_rgb(0x12, 0x34, 0x56))
    );
    assert_eq!(scene_colour(&theme, "panel.accent.future-scheme"), None);
}

#[test]
fn panel_keeps_its_surface_while_editor_has_the_intended_hue_only_extreme() {
    for scheme in design::Scheme::ALL {
        for mode in [design::Mode::Light, design::Mode::Dark] {
            let theme = toolkit::Theme::for_context(design::DesignContext {
                scheme,
                mode,
                ..Default::default()
            });
            let palette = editor::Palette::from_theme(&theme);
            let (role, bg, _) = design::surface::shared(&theme.dictionary().colours, mode);
            assert_eq!(
                roles(&theme, 0.0).unwrap().panel("background").map(linear),
                Some(linear(bg)),
                "{scheme:?} {mode:?} background"
            );
            assert_eq!(
                roles(&theme, 0.0).unwrap().panel("foreground").map(linear),
                Some(palette.text),
                "{scheme:?} {mode:?} foreground"
            );
            assert_eq!(
                palette.background,
                editor::palette::text_area_background(
                    linear(bg),
                    editor::palette::Theme::editor_colour(&theme, "accent"),
                )
            );
            assert!(reference::contrast(palette.background, palette.text) >= 4.5);
            assert!(reference::contrast(palette.background, palette.current_line) >= 1.1);
            let luminance =
                |c: design::LinearRgba| 0.2126 * c.red + 0.7152 * c.green + 0.0722 * c.blue;
            if theme
                .dictionary()
                .colours
                .primitives
                .contains_key("desktop.control.ink")
            {
                assert_eq!(
                    bg.to_srgba8(),
                    theme.dictionary().colours.primitives["palette.background.1"].to_srgba8()
                );
            } else {
                for pair in theme.dictionary().colours.pairs.values() {
                    let other = pair.rendered_surface.rendered();
                    if mode == design::Mode::Dark {
                        assert!(luminance(bg) <= luminance(other) + 1e-6);
                    } else if other.to_srgba8() != [255; 4] {
                        assert!(luminance(bg) + 1e-6 >= luminance(other));
                    }
                }
            }
            println!(
                "SHARED_SURFACE {scheme:?} {mode:?}: {role} {:?}",
                bg.to_srgba8()
            );
        }
    }
}
