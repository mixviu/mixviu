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

#[test]
fn title_band_tab_order_preserves_pointer_and_menu_commands() {
    use egui::{Event, Key, Modifiers};
    use egui_kittest::{Harness, kittest::Queryable};

    let source = r#"---
scene: 1
name: title-band
citizen: toolbar
---
```mix
{root:{widget:"dock",children:["band","content"],placements:{band:{edge:"top",size:38},content:{edge:"fill"}}},
band:{widget:"band",children:["menu","title-actions"],groups:{
  menu:{preferred:300,minimum:300,align:"left",order:0},
  "title-actions":{preferred:120,minimum:120,align:"right",order:1}}},
menu:{widget:"control",on_intent:"probe.menu",definition:{id:"menu",kind:"menubar",label:"",properties:{style:"gold",header_icon:"monitor"},initial:[
  {id:"file",label:"File",enabled:true,children:[{id:"file.open",label:"Open",enabled:true}]},
  {id:"view",label:"View",enabled:true,children:[{id:"view.refresh",label:"Refresh",enabled:true}]}]}},
"title-actions":{widget:"control",on_intent:"probe.icon",definition:{id:"title-actions",kind:"command-bar",label:"",properties:{style:"gold"},initial:[
  {id:"sidebar",label:"Title sidebar",enabled:true,icon:"panel-left"},
  {id:"search",label:"Title search",enabled:true,icon:"search"}]}},
content:{widget:"control",definition:{id:"content",kind:"command-bar",label:"",properties:{style:"gold"},initial:[
  {id:"first",label:"Content first",enabled:true,icon:"panel-left"},
  {id:"second",label:"Content second",enabled:true,icon:"panel-right"}]}}}
```
"#;

    for client in [true, false] {
        let mut h = Harness::builder()
            .with_size(egui::vec2(1040.0, 160.0))
            .with_context_setup(move |ctx| {
                viu::appearance::install(ctx);
                ctx.data_mut(|d| d.insert_temp(egui::Id::unique("viu-window-client"), client));
            })
            .build_ui_state(
                |ui, (view, events): &mut (viu::view::SceneView, Vec<viu::view::Event>)| {
                    events.extend(view.show(ui));
                },
                (viu::view::SceneView::new(source).unwrap(), Vec::new()),
            );
        h.run();
        let mut expected = vec!["Content first", "Content second"];
        if client {
            h.get_by_label("Window menu");
        } else {
            expected.extend(["File", "View", "Title sidebar", "Title search"]);
        }

        if client {
            h.get_by_label("Title sidebar").click();
            h.run();
            assert!(h.state().1.iter().any(|event| {
                event.command == "probe.icon" && event.body["value"]["command"] == "sidebar"
            }));
            h.event(Event::ModifiersChanged(Modifiers::ALT));
            h.run_steps(1);
            h.event(Event::ModifiersChanged(Modifiers::NONE));
            h.run();
            assert_eq!(toolkit::menu::current(&h.ctx).unwrap().menu, "File");
            for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
                for _ in 0..8 {
                    h.key_press_modifiers(modifiers, Key::Tab);
                    h.run();
                    assert!(!h.get_by_label("Open").is_focused(), "{modifiers:?}");
                }
            }
            h.key_press(Key::ArrowRight);
            h.run();
            assert_eq!(toolkit::menu::current(&h.ctx).unwrap().menu, "View");
            h.key_press(Key::ArrowDown);
            h.run();
            h.key_press(Key::Enter);
            h.run();
            assert!(h.state().1.iter().any(|event| {
                event.command == "probe.menu" && event.body["value"]["command"] == "view.refresh"
            }));
            assert!(!toolkit::menu::is_open(&h.ctx));
        }

        for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
            let mut seen = std::collections::BTreeSet::new();
            for _ in 0..16 {
                h.key_press_modifiers(modifiers, Key::Tab);
                h.run();
                if h.ctx.memory(|m| m.focused()).is_some() {
                    let focused = expected
                        .iter()
                        .copied()
                        .find(|label| h.get_by_label(label).is_focused());
                    seen.insert(focused);
                }
            }
            assert_eq!(
                seen,
                expected.iter().copied().map(Some).collect(),
                "client={client}, modifiers={modifiers:?}"
            );
        }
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
fn command_gaps_follow_groups_at_every_density_and_text_scale() {
    let source = r#"---
scene: 1
name: tools
citizen: tools
---
```mix
{root:{widget:"control",definition:{id:"root",kind:"command-bar",label:"",
properties:{style:"gold",hostable:false},initial:[
  {id:"a",label:"Reply",enabled:true},{id:"b",label:"Chat",enabled:false},
  {id:"c",label:"Reply All",enabled:true},{separator:true},
  {id:"d",label:"Forward",enabled:true},{id:"e",label:"Delete",enabled:true}
]}}}
```
"#;
    for density in toolkit::ui_scale::DENSITY_STEPS {
        for text_scale in [1.0, 1.5] {
            let theme = toolkit::Theme::embedded().with_ui(toolkit::ui_scale::CommonUi {
                density,
                text_scale,
                ..Default::default()
            });
            let ctx = egui::Context::default();
            viu::appearance::install_theme(&ctx, &theme).unwrap();
            let mut view = viu::view::SceneView::new(source).unwrap();
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000., 100.),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            )
            .drop_without_applying_deltas();
            let style = &toolkit::chrome::Chrome::of(&ctx).style;
            let gap = style.item_spacing_x.round() as f32;
            let group = gap + style.divider_slot.round() as f32;
            let buttons =
                ["a", "b", "c", "d", "e"].map(|id| view.geometry[&format!("root.command.{id}")]);
            for (pair, expected) in buttons.windows(2).zip([gap, gap, group, gap]) {
                assert_eq!(pair[1].left() - pair[0].right(), expected, "{pair:?}");
            }
        }
    }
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

#[test]
fn a_title_band_gives_text_buttons_the_width_they_are_drawn_at() {
    use egui_kittest::{Harness, kittest::Queryable};

    let source = r#"---
scene: 1
name: text-band
citizen: toolbar
---
```mix
{root:{widget:"dock",children:["band","content"],placements:{band:{edge:"top",size:38},content:{edge:"fill"}}},
band:{widget:"band",children:["actions"],groups:{actions:{preferred:"content",minimum:"content.minimum",align:"right",shrink:1,order:0}}},
actions:{widget:"control",on_intent:"probe.action",definition:{id:"actions",kind:"command-bar",label:"",properties:{style:"gold"},initial:[
  {id:"previous",label:"Previous",enabled:true},
  {id:"next",label:"Next",enabled:true,icon:"search",primary:true},
  {separator:true},
  {id:"fit",label:"Fit",enabled:true},
  {id:"actual",label:"1:1",enabled:true},
  {id:"zoom.in",label:"In",enabled:true},
  {id:"zoom.out",label:"Out",enabled:true},
  {id:"search",label:"Search",enabled:true,icon:"search"},
  {id:"fullscreen",label:"Fullscreen",enabled:true}]}},
content:{widget:"text",text:"Content"}}
```
"#;
    let mut h = Harness::builder()
        .with_size(egui::vec2(1040.0, 160.0))
        .with_context_setup(viu::appearance::install)
        .build_ui_state(
            |ui, (view, events): &mut (viu::view::SceneView, Vec<viu::view::Event>)| {
                events.extend(view.show(ui));
            },
            (viu::view::SceneView::new(source).unwrap(), Vec::new()),
        );
    h.run();
    for (label, id) in [
        ("Previous", "previous"),
        ("Next", "next"),
        ("Fit", "fit"),
        ("1:1", "actual"),
        ("In", "zoom.in"),
        ("Out", "zoom.out"),
        ("Search", "search"),
        ("Fullscreen", "fullscreen"),
    ] {
        h.state_mut().1.clear();
        // At its left end: a button that loses just an edge still takes a
        // click in its middle.
        let pos = h.get_by_label(label).rect().left_center() + egui::vec2(3.0, 0.0);
        h.event(egui::Event::PointerMoved(pos));
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.run();
        }
        assert!(
            h.state().1.iter().any(|event| {
                event.command == "probe.action" && event.body["value"]["command"] == id
            }),
            "{label} is cut off"
        );
    }
}
