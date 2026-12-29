// SPDX-License-Identifier: MIT OR Apache-2.0

#[test]
fn fixed_icon_bar_anchors_the_standard_macro_menu_to_its_button() {
    let source = r#"---
scene: 1
name: anchored-toolbar
citizen: toolbar
---
```mix
{root:{widget:"control",definition:{id:"root",kind:"command-bar",label:"",initial:[{id:"help.macros",label:"Macros",enabled:true,icon:"scroll-text"}],properties:{style:"gold"}}}}
```
"#;
    let mut view = viu::view::SceneView::new(source).unwrap();
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1040.0, 38.0),
            )),
            ..Default::default()
        },
        |ui| {
            view.show(ui);
        },
    )
    .drop_without_applying_deltas();
    let anchor = ctx.data(|d| {
        d.get_temp::<egui::Rect>(egui::Id::unique((egui::ViewportId::ROOT, "macro-anchor")))
    });
    assert_eq!(anchor, Some(view.geometry["root.command.help.macros"]));
}

/// The icons of a client-side title bar are for the pointer, as its menus and
/// captions are. With a server title bar the strip is part of the content.
#[test]
fn tab_stops_on_the_icon_bar_only_outside_a_client_title_bar() {
    let source = r#"---
scene: 1
name: icon-bar
citizen: toolbar
---
```mix
{root:{widget:"control",definition:{id:"root",kind:"command-bar",label:"",initial:[{id:"sidebar",label:"Sidebar",enabled:true,icon:"panel-left"},{id:"search",label:"Search",enabled:true,icon:"search"}],properties:{style:"gold"}}}}
```
"#;
    for client in [true, false] {
        let mut view = viu::view::SceneView::new(source).unwrap();
        let ctx = egui::Context::default();
        viu::appearance::install(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("viu-window-client"), client));
        let mut stops = std::collections::BTreeSet::new();
        for frame in 0..8 {
            let events = if frame % 2 == 1 {
                vec![egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }]
            } else {
                vec![]
            };
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1040.0, 38.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            )
            .drop_without_applying_deltas();
            stops.extend(ctx.memory(|m| m.focused()).map(|id| format!("{id:?}")));
        }
        assert!(view.geometry.contains_key("root.command.sidebar"));
        let expected = if client { 0 } else { 2 };
        assert_eq!(stops.len(), expected, "client {client}: {stops:?}");
    }
}

#[test]
fn toolbar_reserves_end_actions_and_omits_whole_optional_groups() {
    let source = r#"---
scene: 1
name: toolbar
citizen: toolbar
---
```mix
{root:{widget:"row",packing:"toolbar",end:"save",fit:["width"],children:["take","width","save"]},
take:{widget:"control",definition:{id:"take",kind:"command-bar",label:"",initial:[{id:"take",label:"Take screenshot",enabled:true,primary:true}],properties:{style:"gold",hostable:false}}},
width:{widget:"control",definition:{id:"width",kind:"combo",label:"Width",initial:"medium",properties:{native:true,choices:["medium","extra"],choice_labels:{medium:"Medium",extra:"Extra wide choice"},measure_choices:true,width:96}}},
save:{widget:"control",definition:{id:"save",kind:"command-bar",label:"",initial:[{id:"save",label:"Save",enabled:true}],properties:{style:"gold",hostable:false,reverse:true}}}}
```
"#;
    let mut view = viu::view::SceneView::new(source).unwrap();
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    for (width, visible) in [(800.0, true), (250.0, false), (800.0, true)] {
        for _ in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 80.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            )
            .drop_without_applying_deltas();
        }
        assert_eq!(view.geometry.contains_key("width"), visible);
        assert!(
            view.geometry["take.command.take"].right() < view.geometry["save.command.save"].left()
        );
        if visible {
            assert!(view.geometry["width"].right() < view.geometry["save.command.save"].left());
        }
    }
    assert!(
        viu::view::SceneView::new(&source.replace("fit:[\"width\"]", "fit:[\"take\"]")).is_err()
    );
}

#[test]
fn section_actions_drop_their_labels_before_they_reach_the_panel_menu() {
    let source = r#"---
scene: 1
name: section-actions
citizen: section-actions
---
```mix
{root:{widget:"section",frame:"plain",titles:["Reader"],actions:[{id:"reply",label:"Reply",icon:"reply"},{id:"forward",label:"Forward",icon:"forward"},{separator:true},{id:"delete",label:"Delete",icon:"trash"},{id:"unseen",label:"An action without a known icon is not drawn",icon:"no-such-icon"}],on_action:"probe.action",children:["body"]},
body:{widget:"text",text:"Body"}}
```
"#;
    let mut view = viu::view::SceneView::new(source).unwrap();
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    ctx.enable_accesskit();
    // Down through the width where the labels stop fitting, then wide again.
    let sweep = (18..=60).rev().chain([60]).map(|step| step as f32 * 10.0);
    let mut forms = Vec::new();
    for width in sweep {
        let mut last = None;
        for _ in 0..3 {
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 80.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            );
            let texts: Vec<String> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            let nodes = output
                .platform_output
                .accesskit_update
                .as_ref()
                .expect("accessibility tree")
                .nodes
                .iter()
                .filter_map(|(_, node)| Some((node.label()?.to_owned(), node.bounds()?)))
                .collect::<Vec<_>>();
            output.drop_without_applying_deltas();
            last = Some((texts, nodes));
        }
        let (texts, nodes) = last.unwrap();
        let labelled = texts.iter().any(|t| t == "Delete");
        assert_eq!(texts.iter().any(|t| t == "Reply"), labelled, "{width}");
        if forms.last() != Some(&labelled) {
            forms.push(labelled);
        }
        let bounds = |name: &str| {
            nodes
                .iter()
                .find(|(label, _)| label == name)
                .unwrap_or_else(|| panic!("{name} at {width}: {nodes:?}"))
                .1
        };
        let menu = toolkit::strings::own("panel-menu");
        assert!(bounds("Reply").x1 <= bounds("Forward").x0, "{width}");
        assert!(bounds("Delete").x1 <= bounds(&menu).x0, "{width}");
    }
    assert_eq!(forms, [true, false, true]);
}

#[test]
fn gold_bars_preserve_authored_item_order() {
    for (layout, properties) in [
        ("plain", serde_json::json!({"style":"gold"})),
        (
            "inline",
            serde_json::json!({"style":"gold","hostable":false}),
        ),
        (
            "vertical",
            serde_json::json!({"style":"gold","hostable":false,"vertical":true}),
        ),
        (
            "reverse",
            serde_json::json!({"style":"gold","hostable":false,"reverse":true}),
        ),
    ] {
        let scene = serde_json::json!({"root":{"widget":"control","definition":{
            "id":"root","kind":"command-bar","label":"","properties":properties,
            "initial":[{"id":"first","label":"First","enabled":true,"icon":"panel-left"},
                       {"id":"second","label":"Second","enabled":true,"icon":"panel-right"}]
        }}});
        let mut view = viu::view::SceneView::new(&format!(
            "---\nscene: 1\nname: order\ncitizen: order\n---\n```mix\n{scene}\n```\n"
        ))
        .unwrap();
        let ctx = egui::Context::default();
        viu::appearance::install(&ctx);
        for _ in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 400.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            )
            .drop_without_applying_deltas();
        }
        let first = view.geometry["root.command.first"];
        let second = view.geometry["root.command.second"];
        match layout {
            "vertical" => assert!(first.bottom() < second.top()),
            "reverse" => assert!(first.left() > second.right()),
            _ => assert!(first.right() < second.left()),
        }
    }
}
