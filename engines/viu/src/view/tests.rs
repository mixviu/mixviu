// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The scene view through a real (headless) egui runtime: one pass lays a
//! scene out at a surface size, and the tests read back the rectangles the
//! scene was drawn and hit-tested at.

use std::sync::{Arc, Mutex};

use serde_json::json;
use ui::UiRuntime;
use ui::input::{Input, key};

use super::*;
use design::InteractionState;

fn button_key(node: &Node, state: InteractionState) -> design::ButtonCellKey {
    toolkit::button::SceneButton::parse(|key| node.ports.get(key)).key(state)
}
use crate::templates::PreparedLists;

#[test]
fn settings_tiles_pointer_clicks_keep_the_control_route_inside_viewport() {
    let source = include_str!("../../../../share/scenes/settings/scene.mix");
    let mut native = SceneUi::new(content(source, None, false));
    let ctx = egui::Context::default();
    native.setup(&ctx);
    for name in ["ocean", "crimson", "stone", "forest", "sunset", "mono"] {
        let id = format!("scheme_{name}");
        let mut pos = egui::Pos2::ZERO;
        let mut events = Vec::new();
        for frame in 0..4 {
            let mut raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(440., 900.),
                )),
                ..Default::default()
            };
            raw.events.push(egui::Event::PointerMoved(pos));
            if frame > 1 {
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    pressed: frame == 2,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            ctx.run_ui(raw, |ui| {
                let mut messages = Vec::new();
                native.show(ui, &mut messages);
                events.extend(
                    messages
                        .iter()
                        .filter_map(event_of)
                        .map(|(t, c, b)| (t.to_owned(), c.to_owned(), b)),
                );
            })
            .drop_without_applying_deltas();
            pos = native
                .layout
                .placed
                .iter()
                .find(|p| p.id == id)
                .expect("tile laid out")
                .rect
                .center();
        }
        assert_eq!(events.len(), 1, "{name}: {events:?}");
        assert_eq!(events[0].0, "scene-quoin-settings");
        assert_eq!(events[0].1, "shell.settings.scheme");
        assert_eq!(events[0].2["node"], id);
        // The tiles are plain rows of the page, not cells of a list.
        assert!(events[0].2["item"].is_null(), "{name}: {events:?}");
    }
}

#[test]
fn scene_button_input_and_access_in_both_hosts() {
    use egui::{Event, Key, PointerButton, RawInput};
    let key = |key, pressed| Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Default::default(),
    };
    for density in [0.85, 1.0, 1.2] {
        let mut desktop = settings::Desktop::default();
        desktop.ui.density = density;
        desktop.ui.text_scale = 1.5;
        let look =
            Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap());
        for app in [false, true] {
            for (enabled, early, selected) in [
                (true, false, true),
                (true, true, false),
                (false, true, true),
            ] {
                let source = format!(
                    "---\nscene: 1\nname: choice\ncitizen: test\n---\n```mix\nroot: {{widget:button,label:Apply,icon:check,selected:{selected},button_style:pill,width:80,enabled:{enabled},activate_on_press:{early},on_click:apply,on_context:more,outline:\"#ff00ff\",outline_offset:2}}\n```\n"
                );
                let mut panel = SceneUi::with_look(content(&source, None, false), look.clone());
                let mut view = viu::view::SceneView::new(&source).unwrap();
                let ctx = egui::Context::default();
                ctx.enable_accesskit();
                panel.setup(&ctx);
                let mut frame = |events| {
                    let mut out = Vec::new();
                    let mut rect = egui::Rect::NOTHING;
                    let raw = RawInput {
                        events,
                        ..Default::default()
                    };
                    let mut output = ctx.run_ui(raw, |ui| {
                        if app {
                            out.extend(view.show(ui).into_iter().map(|e| (e.command, e.body)));
                            rect = view.geometry["root"];
                        } else {
                            let mut messages = Vec::new();
                            panel.show(ui, &mut messages);
                            out.extend(
                                messages
                                    .iter()
                                    .filter_map(event_of)
                                    .map(|(_, c, b)| (c.to_owned(), b)),
                            );
                            rect = panel.layout.nodes["root"];
                        }
                    });
                    let access = output.platform_output.accesskit_update.take().unwrap();
                    let (access_id, node) = access
                        .nodes
                        .iter()
                        .find(|(_, n)| {
                            n.role() == egui::accesskit::Role::Button && n.label() == Some("Apply")
                        })
                        .unwrap();
                    assert_eq!(node.is_selected(), Some(selected));
                    assert_eq!(node.is_disabled(), !enabled);
                    let access_id = *access_id;
                    output.drop_without_applying_deltas();
                    (rect, out, access_id)
                };
                let (rect, _, access_id) = frame(vec![]);
                assert_eq!(rect.width(), 80.);
                frame(vec![key(Key::Tab, true)]);
                frame(vec![key(Key::Tab, false)]);
                for k in [Key::Enter, Key::Space] {
                    let outside = rect.right_bottom() + egui::vec2(100., 100.);
                    let mut events = frame(vec![
                        key(k, true),
                        Event::PointerButton {
                            pos: outside,
                            button: PointerButton::Primary,
                            pressed: false,
                            modifiers: Default::default(),
                        },
                    ])
                    .1;
                    events.extend(frame(vec![key(k, false)]).1);
                    assert_eq!(events.len(), usize::from(enabled), "{app} {density} {k:?}");
                    if enabled {
                        assert_eq!(events[0].0, "apply");
                    }
                }
                let events = frame(vec![
                    Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                        action: egui::accesskit::Action::Click,
                        target_tree: egui::accesskit::TreeId::ROOT,
                        target_node: access_id,
                        data: None,
                    }),
                    Event::PointerButton {
                        pos: rect.right_bottom() + egui::vec2(100., 100.),
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: Default::default(),
                    },
                ])
                .1;
                assert_eq!(events.len(), usize::from(enabled));
                let pos = rect.center();
                frame(vec![Event::PointerMoved(pos)]);
                for button in [PointerButton::Primary, PointerButton::Secondary] {
                    let primary = button == PointerButton::Primary;
                    for pressed in [true, false] {
                        let (hit, events, _) = frame(vec![Event::PointerButton {
                            pos,
                            button,
                            pressed,
                            modifiers: Default::default(),
                        }]);
                        assert_eq!(hit, rect);
                        let expect = enabled && pressed == (early && primary);
                        assert_eq!(
                            events.len(),
                            usize::from(expect),
                            "{app} {density} {button:?} {pressed}"
                        );
                        if expect {
                            assert_eq!(events[0].0, if primary { "apply" } else { "more" });
                            assert_eq!(events[0].1["activation"] == "pointer", primary && early);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn scene_button_context_only_inherits_the_list_click() {
    check_scene_button_list_route(egui::PointerButton::Primary, "choose", "root");
}

#[test]
fn scene_button_empty_menu_preserves_the_context_action() {
    check_scene_button_list_route(egui::PointerButton::Secondary, "more", "action");
}

fn check_scene_button_list_route(button: egui::PointerButton, command: &str, node: &str) {
    use egui::{Event, PointerButton, RawInput};
    let source = "---\nscene: 1\nname: choice\ncitizen: test\n---\n```mix\nroot:{widget:list,rows:[{id:one,cells:[]}],row:item,row_height:30,scroll:false,on_click:choose,on_context:list_menu}\nitem:{widget:row,children:[action]}\naction:{widget:button,label:More,on_context:more,context_menu:[]}\n```\n";
    for app in [false, true] {
        let mut panel = SceneUi::new(content(source, None, false));
        let mut view = viu::view::SceneView::new(source).unwrap();
        let ctx = egui::Context::default();
        panel.setup(&ctx);
        let mut frame = |events| {
            let mut out = Vec::new();
            let mut hit = egui::Rect::NOTHING;
            ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    if app {
                        out.extend(view.show(ui).into_iter().map(|e| (e.command, e.body)));
                        hit = view.geometry["one#action"];
                    } else {
                        let mut messages = Vec::new();
                        panel.show(ui, &mut messages);
                        out.extend(
                            messages
                                .iter()
                                .filter_map(event_of)
                                .map(|(_, c, b)| (c.to_owned(), b)),
                        );
                        hit = panel
                            .layout
                            .placed
                            .iter()
                            .find(|p| p.id == "action")
                            .unwrap()
                            .rect;
                    }
                },
            )
            .drop_without_applying_deltas();
            (hit, out)
        };
        let hit = frame(vec![]).0;
        let pos = hit.center();
        frame(vec![Event::PointerMoved(pos)]);
        let pointer = |pressed| Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Default::default(),
        };
        assert!(frame(vec![pointer(true)]).1.is_empty());
        let (_, out) = frame(vec![pointer(false)]);
        assert_eq!(out.len(), 1, "{app}: {out:?}");
        assert_eq!(out[0].0, command);
        assert_eq!(out[0].1["node"], node);
        assert_eq!(out[0].1["item"]["id"], "one");
    }
}

#[test]
fn scene_button_fits_authored_icon_and_wrapped_label_in_both_hosts() {
    let source = "---\nscene: 1\nname: choice\ncitizen: test\n---\n```mix\nroot:{widget:column,children:[glyph,caption]}\nglyph:{widget:button,label:Apply,icon:check,icon_size:64,width:12,height:16}\ncaption:{widget:button,label:\"Open another report\",width:45,height:16}\n```\n";
    for scale in [1., 3.] {
        let mut desktop = settings::Desktop::default();
        desktop.ui.text_scale = scale;
        let look =
            Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap());
        for app in [false, true] {
            let mut panel = SceneUi::with_look(content(source, None, false), look.clone());
            let mut view = viu::view::SceneView::new(source).unwrap();
            let ctx = egui::Context::default();
            panel.setup(&ctx);
            for _ in 0..2 {
                let output = ctx.run_ui(Default::default(), |ui| {
                    let (icon, label) = if app {
                        view.show(ui);
                        (view.geometry["glyph"], view.geometry["caption"])
                    } else {
                        panel.show(ui, &mut Vec::new());
                        (panel.layout.nodes["glyph"], panel.layout.nodes["caption"])
                    };
                    assert!(
                        icon.width() >= 64. && icon.height() >= 64.,
                        "{app} {icon:?}"
                    );
                    assert!(
                        label.height() > 16. && label.top() >= icon.bottom(),
                        "{app} {label:?}"
                    );
                });
                assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == "Open another report"
                        && text.galley.rows.len() > 1)));
                output.drop_without_applying_deltas();
            }
        }
    }
}

#[test]
fn list_row_press_routes_once_in_both_renderers() {
    let source = "---\nscene: 1\nname: press\ncitizen: test\n---\n```mix\nroot:{widget:\"column\",children:[\"list\"]}\nlist:{widget:\"list\",rows:[{id:\"one\",cells:[\"One\"]}],row:\"item\",row_height:28,on_click:\"choose\"}\nitem:{widget:\"row\",activate_on_press:true,children:[\"text\"]}\ntext:{widget:\"text\",text:\"{cells[0]}\"}\n```\n";
    for library in [false, true] {
        let mut native = SceneUi::new(content(source, None, false));
        let mut view = viu::view::SceneView::new(source).unwrap();
        let ctx = egui::Context::default();
        native.setup(&ctx);
        let mut pos = egui::Pos2::ZERO;
        for frame in 0..4 {
            let mut raw = egui::RawInput {
                time: Some(frame as f64),
                ..Default::default()
            };
            raw.events.push(egui::Event::PointerMoved(pos));
            if frame > 1 {
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    pressed: frame == 2,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut events = Vec::new();
            ctx.run_ui(raw, |ui| {
                if library {
                    events.extend(view.show(ui).into_iter().map(|e| (e.command, e.body)));
                } else {
                    let mut messages = Vec::new();
                    native.show(ui, &mut messages);
                    let routes = messages.iter().filter_map(event_of);
                    events.extend(routes.map(|(_, c, b)| (c.to_owned(), b)));
                }
            })
            .drop_without_applying_deltas();
            if frame < 2 {
                pos = if library {
                    view.geometry["one#item"]
                } else {
                    native.layout.instances["list"]["one"]
                }
                .center();
            }
            assert_eq!(events.len(), usize::from(frame == 2), "library={library}");
            if frame == 2 {
                assert_eq!(events[0].0, "choose");
                assert_eq!(events[0].1["item"]["id"], "one");
                assert_eq!(events[0].1["activation"], "pointer");
            }
        }
    }
}

#[test]
fn furniture_static_offset_and_subtree_opacity_snap_when_disabled() {
    for reduced in [false, true] {
        let source = |offset, opacity| {
            format!(
                "---\nscene: 1\nname: motion\ncitizen: test\n---\n```mix\nroot: {{widget: \"column\", opacity: {opacity}, motion: {reduced}, offset: [{offset},0], children: [\"b\"]}}\nb: {{widget: \"button\", label: \"Offset\", on_click: \"activate\"}}\n```\n"
            )
        };
        let mut scene = SceneUi::new(content(&source(20, 0.5), None, false));
        let mut reference = SceneUi::new(content(&source(0, 1.), None, false));
        let ctx = egui::Context::default();
        let reference_ctx = egui::Context::default();
        scene.setup(&ctx);
        reference.setup(&reference_ctx);
        if reduced {
            ctx.global_style_mut(|s| s.animation_time = 0.);
        }
        let raw = |t| egui::RawInput {
            time: Some(t),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(300., 300.),
            )),
            ..Default::default()
        };
        ctx.run_ui(raw(0.), |ui| scene.show(ui, &mut Vec::new()))
            .drop_without_applying_deltas();
        reference_ctx
            .run_ui(raw(0.), |ui| reference.show(ui, &mut Vec::new()))
            .drop_without_applying_deltas();
        assert!(
            (scene.layout.nodes["b"].left() - reference.layout.nodes["b"].left() - 20.).abs()
                < 0.01
        );
        let mut out = ctx.run_ui(raw(0.1), |ui| scene.show(ui, &mut Vec::new()));
        assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text=="Offset" && t.fallback_color.a()<=128)));
        out.textures_delta.clear();
        let target = scene.layout.nodes["b"].center();
        let mut emitted = Vec::new();
        for pressed in [true, false] {
            let mut raw = raw(0.2);
            raw.events = vec![
                egui::Event::PointerMoved(target),
                egui::Event::PointerButton {
                    pos: target,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ];
            ctx.run_ui(raw, |ui| scene.show(ui, &mut emitted))
                .drop_without_applying_deltas();
        }
        assert!(emitted.iter().any(|m| matches!(m, SceneMessage::Click(_))));
    }
}

#[test]
fn furniture_up_takes_clicks_at_the_presented_rectangle() {
    let source = "---\nscene: 1\nname: motion\ncitizen: test\n---\n```mix\nroot: {widget: \"button\", label: \"Motion\", enter: \"up\", exit: \"fade\", on_click: \"activate\"}\n```\n";
    let mut scene = SceneUi::new(content(source, None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    let raw = |t| egui::RawInput {
        time: Some(t),
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(200., 200.),
        )),
        ..Default::default()
    };
    for t in [0., 0.03] {
        ctx.run_ui(raw(t), |ui| scene.show(ui, &mut Vec::new()))
            .drop_without_applying_deltas();
    }
    let target = scene.layout.nodes["root"].center();
    let mut emitted = Vec::new();
    for pressed in [true, false] {
        let mut raw = raw(0.03);
        raw.events = vec![
            egui::Event::PointerMoved(target),
            egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            },
        ];
        ctx.run_ui(raw, |ui| scene.show(ui, &mut emitted))
            .drop_without_applying_deltas();
    }
    assert!(emitted.iter().any(|m| matches!(m, SceneMessage::Click(_))));
    scene.update(SceneMessage::Replace(content(
        &source.replace("label: \"Motion\"", "label: \"Motion\", hidden: true"),
        None,
        false,
    )));
    emitted.clear();
    ctx.run_ui(raw(0.04), |ui| scene.show(ui, &mut emitted))
        .drop_without_applying_deltas();
    assert!(!emitted.iter().any(|m| matches!(m, SceneMessage::Click(_))));
}

pub(super) fn content(source: &str, frame: Option<Frame>, dialog: bool) -> Arc<Content> {
    let tree = scene::resolve(&scene::parse(source).unwrap()).unwrap();
    let lists = crate::templates::validate_templates(&tree).unwrap();
    Arc::new(Content {
        tree,
        lists,
        revision: 1,
        frame,
        dialog,
    })
}

#[test]
fn installed_scene_look_lives_until_the_next_install() {
    let source = "---\nscene: 1\nname: identity\ncitizen: test\n---\n```mix\nroot: {widget: text, text: \"Ready\"}\n```\n";
    let look = crate::appearance::fixture("dark", 1.0);
    let installed = Arc::downgrade(&look);
    let mut view = SceneUi::with_look(content(source, None, false), look);
    let ctx = egui::Context::default();
    view.setup(&ctx);
    view.apply_appearance(crate::appearance::fixture("light", 1.0));
    view.apply_appearance(crate::appearance::fixture("dark", 1.5));
    assert!(installed.upgrade().is_some());
    ctx.run_ui(Default::default(), |ui| view.show(ui, &mut Vec::new()))
        .drop_without_applying_deltas();
    assert!(installed.upgrade().is_none());
}

#[test]
fn atlas_rebuild_expires_galleys_even_when_fill_increases() {
    let ctx = egui::Context::default();
    let text = text::Text::default();
    let font = egui::FontId::proportional(16.);
    let ink = egui::Color32::WHITE;
    let draw = |max_texture_side, other_glyphs| {
        let mut galley = None;
        let mut fill = 0.;
        let raw = egui::RawInput {
            max_texture_side: Some(max_texture_side),
            ..Default::default()
        };
        ctx.run_ui(raw, |_| {
            if other_glyphs {
                ctx.fonts_mut(|fonts| fonts.layout_no_wrap("WWW".into(), font.clone(), ink));
            }
            fill = ctx.fonts(|fonts| fonts.font_atlas_fill_ratio());
            text.begin(&ctx, false);
            galley = Some(text.layout(&ctx, "Atlas", font.clone(), ink, f32::INFINITY));
        })
        .drop_without_applying_deltas();
        (galley.unwrap(), fill)
    };
    let (old, _) = draw(2048, false);
    let (same, fill) = draw(2048, false);
    assert!(Arc::ptr_eq(&old, &same));
    let (new, new_fill) = draw(1024, true);
    assert!(new_fill > fill, "{new_fill} <= {fill}");
    assert!(!Arc::ptr_eq(&old, &new));
    assert_eq!(new.job.text, "Atlas");
}

#[test]
fn settled_panel_does_no_theme_comparison_role_resolution_or_text_layout() {
    let source = "---\nscene: 1\nname: settled\ncitizen: test\n---\n```mix\nroot: {widget: column, children: [label, action], background: \"panel.background\"}\nlabel: {widget: text, text: \"Ready\", color: \"panel.foreground\"}\naction: {widget: button, label: \"Open\", on_click: \"open\"}\n```\n";
    let ctx = egui::Context::default();
    work::take();
    let mut view = SceneUi::new(content(source, None, false));
    view.setup(&ctx);
    let theme = view.theme();
    let background = paint::scene_colour(&theme, "panel.background").unwrap();
    let foreground = paint::scene_colour(&theme, "panel.foreground").unwrap();
    let mut draw = || {
        let out = ctx.run_ui(Default::default(), |ui| view.show(ui, &mut Vec::new()));
        let root = view.layout.nodes["root"];
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.rect == root && r.fill == background)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Text(t) if t.galley.job.text == "Ready"
                && t.galley.job.sections[0].format.color == foreground
                && t.galley.size().x > 0.)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Text(t) if t.galley.job.text == "Open")));
        out.drop_without_applying_deltas();
    };
    for _ in 0..3 {
        draw();
    }
    let [_, roles, layouts, scenes] = work::take();
    assert!(roles > 0 && layouts > 0 && scenes > 0);
    for _ in 0..60 {
        draw();
    }
    assert_eq!(work::take(), [0, 0, 0, 0]);
}

#[test]
fn prepared_text_follows_width_scale_and_replacement() {
    let source = "---\nscene: 1\nname: lines\ncitizen: test\n---\n```mix\nroot: {widget: column, children: [line, note], fill: true}\nline: {widget: text, text: \"One two three four five\", elide: true}\nnote: {widget: text, text: \"One two three four five\", wrap: true}\n```\n";
    let ctx = egui::Context::default();
    let mut view = SceneUi::new(content(source, None, false));
    view.setup(&ctx);
    let draw = |view: &mut SceneUi, width, scale| {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 300.),
            )),
            ..Default::default()
        };
        raw.viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);
        work::take();
        let out = ctx.run_ui(raw, |ui| view.show(ui, &mut Vec::new()));
        let drawn = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((t.galley.job.text.clone(), t.galley.size().x)),
                _ => None,
            })
            .collect::<Vec<_>>();
        out.drop_without_applying_deltas();
        assert!(!drawn.is_empty());
        assert!(drawn.iter().all(|(_, w)| *w > 0. && *w <= width));
        (work::take()[2], drawn)
    };
    for _ in 0..3 {
        draw(&mut view, 300., 1.);
    }
    let (work, wide) = draw(&mut view, 300., 1.);
    assert_eq!(work, 0);
    assert_eq!(wide.len(), 2);
    assert!(wide.iter().all(|(s, _)| s == "One two three four five"));
    let (work, narrow) = draw(&mut view, 80., 1.);
    assert!(work > 0);
    assert!(narrow.len() > wide.len());
    assert!(narrow[0].0.ends_with('…'));
    assert_eq!(draw(&mut view, 80., 1.), (0, narrow));
    let (work, scaled) = draw(&mut view, 80., 1.5);
    assert!(work > 0);
    assert!(scaled[0].0.starts_with("One"));
    assert_eq!(draw(&mut view, 80., 1.5), (0, scaled));
    let next = content(&source.replace("One", "Six"), None, false);
    view.update(SceneMessage::Replace(next));
    let (work, replaced) = draw(&mut view, 80., 1.5);
    assert!(work > 0);
    assert!(replaced[0].0.starts_with("Six"));
    assert_eq!(draw(&mut view, 80., 1.5), (0, replaced));

    // Mutate the same instance at the same width and scale, without Replace.
    Arc::make_mut(&mut view.content).tree.nodes["line"].ports["text"] = json!("New");
    let (_, updated) = draw(&mut view, 80., 1.5);
    assert_eq!(updated[0].0, "New");
}

#[test]
fn prepared_lines_follow_policy_and_expire_when_unused() {
    let source = "---\nscene: 1\nname: lines\ncitizen: test\n---\n```mix\nroot: {widget: column, children: [note], fill: true}\nnote: {widget: text, text: \"First\\nSecond\\nThird\", wrap: true, max_lines: 3}\n```\n";
    let mut view = SceneUi::new(content(source, None, false));
    let ctx = egui::Context::default();
    view.setup(&ctx);
    let draw = |view: &mut SceneUi| {
        let out = ctx.run_ui(Default::default(), |ui| view.show(ui, &mut Vec::new()));
        let lines = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        out.drop_without_applying_deltas();
        lines
    };
    draw(&mut view);
    assert_eq!(draw(&mut view), ["First", "Second", "Third"]);
    Arc::make_mut(&mut view.content).tree.nodes["note"].ports["max_lines"] = json!(1);
    let limited = draw(&mut view);
    assert_eq!(limited.len(), 1);
    assert!(limited[0].ends_with('…'));
    let ports = &mut Arc::make_mut(&mut view.content).tree.nodes["note"].ports;
    ports.insert("wrap".to_owned(), json!(false));
    ports.insert("elide".to_owned(), json!(true));
    assert_eq!(draw(&mut view), ["First\nSecond\nThird"]);
    Arc::make_mut(&mut view.content).tree.nodes["note"].ports["elide"] = json!(false);
    draw(&mut view);
    draw(&mut view);
    assert_eq!(view.text.line_count(), 0);
}

#[test]
fn idle_frames_repeat_neither_length_resolution_nor_image_requests() {
    use crate::images::REQUESTS;
    let source = "---\nscene: 1\nname: revisions\ncitizen: test\n---\n```mix\nroot: {widget: column, children: [entry, glyph], padding: \"design.space_sm\"}\nentry: {widget: field, value: \"draft\"}\nglyph: {widget: image, src: \"icon:bell\", w: 20, h: 20}\n```\n";
    REQUESTS.set(0);
    let mut view = SceneUi::with_look(
        content(source, None, false),
        crate::appearance::fixture("dark", 1.0),
    );
    assert_eq!((view.resolutions, REQUESTS.get()), (1, 1));
    let key = crate::images::key("glyph", None);
    let asset = |view: &SceneUi| match &view.images[&key] {
        crate::images::Asset::Svg(svg) => svg.id,
        _ => panic!("expected catalogue icon"),
    };
    let first = asset(&view);
    let mut next = content(&source.replace("icon:bell", "icon:check"), None, false);
    Arc::make_mut(&mut next).revision = 2;
    view.update(SceneMessage::Replace(next.clone()));
    assert_ne!(first, asset(&view));
    assert_eq!((view.resolutions, REQUESTS.get()), (2, 2));
    view.apply_appearance(crate::appearance::fixture("light", 1.0));
    assert_eq!((view.resolutions, REQUESTS.get()), (2, 3));
    view.apply_appearance(crate::appearance::fixture("light", 1.5));
    assert_eq!((view.resolutions, REQUESTS.get()), (3, 4));
    view.edits.insert("/root/entry".into(), "local".into());
    let good = view.content.clone();
    let mut bad = (*next).clone();
    bad.revision += 1;
    bad.tree.nodes["entry"].ports["value"] = json!("override");
    bad.tree.nodes["root"].ports["padding"] = json!("design.missing_size");
    view.update(SceneMessage::Replace(Arc::new(bad)));
    assert!(Arc::ptr_eq(&good, &view.content));
    assert!(Arc::ptr_eq(&next, &view.authored));
    assert_eq!(view.edits["/root/entry"], "local");
    let ctx = egui::Context::default();
    view.setup(&ctx);
    for _ in 0..60 {
        ctx.run_ui(Default::default(), |ui| view.show(ui, &mut Vec::new()))
            .drop_without_applying_deltas();
    }
    assert!(view.layout.nodes.contains_key("entry"));
    assert_eq!((view.resolutions, REQUESTS.get()), (3, 4));
}

#[test]
fn length_tokens_relayout_live_density_but_not_colour() {
    let source = "---\nscene: 1\nname: length-test\ncitizen: test\nwindow: {\"h\":\"design.title_bar_height\"}\n---\n```mix\nroot: {widget: column, children: [list], padding: \"design.space_sm\"}\nlist: {widget: list, rows: [{id: one, cells: []}], row: item, row_height: \"design.control\"}\nitem: {widget: row, children: [], height: \"design.control\", padding: \"design.space_sm\"}\n```\n";
    let look = |density, mode: &str| {
        let mut desktop = settings::Desktop::default();
        desktop.ui.density = density;
        desktop.appearance.mode = mode.into();
        Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap())
    };
    let mut rt = UiRuntime::headless(
        SceneUi::with_look(content(source, None, false), look(1.0, "dark")),
        (300, 200),
        1.0,
    );
    rt.tick();
    let original = rt.program.layout.clone();
    let height = rt.program.content.tree.window.as_ref().unwrap()["h"].clone();
    rt.program.apply_appearance(look(1.2, "dark"));
    rt.tick();
    let dense = rt.program.layout.clone();
    assert_ne!(original.nodes["list"], dense.nodes["list"]);
    assert_ne!(
        height,
        rt.program.content.tree.window.as_ref().unwrap()["h"]
    );
    let list = &rt.program.content.lists["list"].instances["one"]["item"];
    assert_eq!(
        list.ports["height"],
        rt.program.content.tree.nodes["list"].ports["row_height"]
    );
    rt.program.apply_appearance(look(1.2, "light"));
    rt.tick();
    for (id, node) in &dense.nodes {
        assert_eq!(*node, rt.program.layout.nodes[id], "{id}");
    }
}

#[test]
fn shipped_scenes_at_density_steps() {
    let catalogue = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../share/scenes");
    let mut paths: Vec<_> = std::fs::read_dir(catalogue)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("scene.mix"))
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    let look = |density| {
        let mut desktop = settings::Desktop::default();
        desktop.ui.density = density;
        Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap())
    };
    let looks = [look(0.85), look(1.0), look(1.2)];
    for path in paths {
        let source = std::fs::read_to_string(&path).unwrap();
        let shell = content(&source, None, false);
        let window = shell.tree.window.as_ref();
        let kind = window.and_then(|w| w["kind"].as_str());
        let length = |port, available| {
            window
                .and_then(|w| w.get(port))
                .and_then(|value| {
                    value
                        .as_f64()
                        .or_else(|| viu::lengths::defaults().token(value))
                })
                .filter(|value| *value > 0.0)
                .map_or(available, |value| value.ceil() as u32)
        };
        let viewport = (length("w", 1280), length("h", 720));
        let bound = egui::pos2(viewport.0 as f32, viewport.1 as f32);
        let mut overflows = Vec::new();
        for appearance in &looks {
            let app = SceneUi::with_look(shell.clone(), appearance.clone());
            let mut rt = UiRuntime::headless(app, viewport, 1.0);
            rt.tick();
            let outside = rt
                .program
                .layout()
                .nodes
                .iter()
                .filter(|(_, rect)| rect.max.x > bound.x + 1.0 || rect.max.y > bound.y + 1.0)
                .map(|(id, _)| id.clone())
                .collect::<std::collections::BTreeSet<_>>();
            overflows.push(outside);
        }
        for (index, density) in [(0, "compact"), (2, "spacious")] {
            let extra: Vec<_> = overflows[index].difference(&overflows[1]).collect();
            if !extra.is_empty() {
                println!(
                    "{} {kind:?} {density} exceeds {viewport:?}: {extra:?}",
                    shell.tree.name
                );
            }
        }
    }
}

#[test]
fn fallback_only_image_reference_prepares_and_places_the_colour_brand() {
    let source = "---\nscene: 1\nname: panel\ncitizen: test\n---\n```mix\nroot: {widget: \"row\", children: [\"launcher_text\"]}\nlauncher_text: {widget: \"text\", text: \"Apps\"}\nlauncher_icon: {widget: \"image\", src: \"brand:cyclops\", w: 28, h: 28}\n```\n";
    let rt = runtime(source, (200, 52));
    assert!(
        rt.program
            .images
            .contains_key(&crate::images::key("launcher_icon", None))
    );
    assert!(rt.program.layout().nodes.contains_key("launcher_icon"));
    assert!(!rt.program.layout().nodes.contains_key("launcher_text"));
}

#[test]
fn hidden_fallback_node_stays_hidden_even_when_its_image_is_prepared() {
    let source = "---\nscene: 1\nname: panel\ncitizen: test\n---\n```mix\nroot: {widget: \"row\", children: [\"launcher_text\"]}\nlauncher_text: {widget: \"text\", text: \"Apps\"}\nlauncher_icon: {widget: \"image\", src: \"brand:cyclops\", w: 28, h: 28}\n```\n";
    let mut scene = SceneUi::new(content(source, None, false));
    assert!(
        scene
            .images
            .contains_key(&crate::images::key("launcher_icon", None))
    );
    // Deliberately retain the prepared image: visibility must be enforced by
    // layout even when an asset was prepared independently or by an older view.
    scene.content = content(
        &source.replace("text: \"Apps\"", "text: \"Apps\", hidden: true"),
        None,
        false,
    );
    let mut rt = UiRuntime::headless(scene, (200, 52), 1.0);
    rt.tick();
    assert!(!rt.program.layout().nodes.contains_key("launcher_text"));
    assert!(!rt.program.layout().nodes.contains_key("launcher_icon"));
}

fn runtime(source: &str, size: (u32, u32)) -> UiRuntime<SceneUi> {
    let mut rt = UiRuntime::headless(SceneUi::new(content(source, None, false)), size, 1.0);
    rt.tick();
    rt
}

#[test]
fn shared_fields_reserve_their_painted_height_at_each_text_scale() {
    let source = "---\nscene: 1\nname: fields\ncitizen: test\n---\n```mix\n\
root: {widget:\"column\", children:[\"single\",\"multi\",\"next\"]}\n\
single: {widget:\"field\", value:\"\", placeholder:\"Name\"}\n\
multi: {widget:\"field\", rows:3, value:\"one\\ntwo\\nthree\"}\n\
next: {widget:\"text\", text:\"Next row\"}\n```\n";
    for (scale, single, multi) in [(1.0, 32.0, 64.0), (1.25, 32.0, 68.0), (1.5, 32.0, 80.0)] {
        let mut scene = SceneUi::new(content(source, None, false));
        scene.apply_appearance(crate::appearance::fixture("dark", scale));
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        let mut output = ctx.run_ui(Default::default(), |ui| scene.show(ui, &mut Vec::new()));
        // Left in place, it would turn a failed assertion into an abort.
        output.textures_delta.clear();
        for (id, height, next) in [("single", single, "multi"), ("multi", multi, "next")] {
            let reserved = scene.layout.nodes[id];
            assert_eq!(reserved.height(), height, "{id} at {scale}");
            // The window's own fill starts at the same corner and is painted first.
            let painted = output
                .shapes
                .iter()
                .rev()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect)
                        if rect.rect.min == reserved.min && rect.fill != Color32::TRANSPARENT =>
                    {
                        Some(rect.rect)
                    }
                    _ => None,
                })
                .expect("field fill was painted");
            assert_eq!(painted, reserved, "{id} at {scale}");
            assert!(painted.bottom() <= scene.layout.nodes[next].top());
        }
    }
}

#[test]
fn disabled_scene_field_rejects_focus_and_edits_in_both_renderers() {
    let source = "---\nscene: 1\nname: fields\ncitizen: test\n---\n```mix\n\
root: {widget:\"column\", children:[\"disabled\",\"enabled\"]}\n\
disabled: {widget:\"field\", value:\"Off\", enabled:false, on_change:\"change\"}\n\
enabled: {widget:\"field\", value:\"On\", on_change:\"change\"}\n```\n";
    for library in [false, true] {
        let mut native = SceneUi::new(content(source, None, false));
        let mut view = viu::view::SceneView::new(source).unwrap();
        let ctx = egui::Context::default();
        native.setup(&ctx);
        let mut draw = |events| {
            let mut edited = false;
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    if library {
                        edited = view.show(ui).iter().any(|event| event.command == "change");
                    } else {
                        let mut events = Vec::new();
                        native.show(ui, &mut events);
                        edited = events
                            .iter()
                            .any(|event| matches!(event, SceneMessage::Input(..)));
                    }
                },
            )
            .drop_without_applying_deltas();
            let rects = if library {
                &view.geometry
            } else {
                &native.layout.nodes
            };
            (
                edited,
                rects["disabled"].center(),
                rects["enabled"].center(),
            )
        };
        let (_, disabled, enabled) = draw(vec![]);
        for (pos, can_edit) in [(disabled, false), (enabled, true)] {
            draw(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                draw(vec![egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            assert_eq!(ctx.memory(|memory| memory.focused().is_some()), can_edit);
            assert_eq!(draw(vec![egui::Event::Text("!".into())]).0, can_edit);
        }
        if library {
            assert!(view.request_focus("disabled").is_err());
        } else {
            assert!(!native.focus_field(&ctx, "disabled"));
        }
    }
}

fn padding_scene(family: &str, ports: serde_json::Value, child: serde_json::Value) -> String {
    let mut root = json!({"widget":family,"fill":true,"align":"stretch","children":["child"]});
    root.as_object_mut()
        .unwrap()
        .extend(ports.as_object().unwrap().clone());
    format!(
        "---\nscene: 1\nname: padding\ncitizen: test\n---\n```mix\n{}\n```\n",
        json!({"root":root,"child":child})
    )
}

#[test]
fn filled_field_grows_on_main_axis_and_stretches_with_parent_on_cross_axis() {
    for width in [320, 640] {
        let natural = runtime(
            &padding_scene(
                "column",
                json!({"padding":12}),
                json!({"widget":"field", "value":""}),
            ),
            (width, 200),
        );
        let natural_height = rect_of(&natural, "child").height();
        assert!(natural_height > 0.0 && natural_height < 176.0);
        for axis in ["column", "row"] {
            for fill in [None, Some(false), Some(true)] {
                let mut field = json!({"widget":"field", "value":""});
                if let Some(fill) = fill {
                    field["fill"] = json!(fill);
                }
                let source = padding_scene(axis, json!({"padding":12}), field);
                let rt = runtime(&source, (width, 200));
                let column = rect_of(&rt, "root");
                let field = rect_of(&rt, "child");
                let expected = if axis == "column" || fill == Some(true) {
                    column.width() - 24.0
                } else {
                    160.0
                };
                assert!(
                    (field.width() - expected).abs() < 0.1,
                    "{width}/{fill:?}: {field:?}"
                );
                let expected_height = if axis == "row" || fill == Some(true) {
                    column.height() - 24.0
                } else {
                    natural_height
                };
                assert!(
                    (field.height() - expected_height).abs() < 0.1,
                    "{axis}/{width}/{fill:?}: {field:?}"
                );
            }
        }
        // A search row shares its main-axis space with the submit button.
        let source = "---\nscene: 1\nname: search\ncitizen: test\n---\n```mix\nroot: {widget: \"row\", fill: true, align: \"stretch\", padding: 12, gap: 8, children: [\"child\", \"go\"]}\nchild: {widget: \"field\", value: \"\", fill: true}\ngo: {widget: \"button\", label: \"Go\"}\n```\n";
        let rt = runtime(source, (width, 200));
        let parent = rect_of(&rt, "root");
        let field = rect_of(&rt, "child");
        let button = rect_of(&rt, "go");
        assert!((field.width() - (parent.width() - 24.0 - 8.0 - button.width())).abs() < 0.1);
        assert!((field.height() - (parent.height() - 24.0)).abs() < 0.1);
    }
}

#[test]
fn axis_padding_shrinks_the_flex_content_box_and_sides_override_axes() {
    for family in ["column", "row"] {
        for (ports, [left, right, top, bottom]) in [
            (json!({"padding_x":10,"padding_y":4}), [10., 10., 4., 4.]),
            (json!({"padding":2,"padding_x":10}), [10., 10., 2., 2.]),
            (json!({"padding":2,"padding_y":4}), [2., 2., 4., 4.]),
            (
                json!({"padding":2,"padding_x":10,"padding_y":4,"padding_left":0,"padding_bottom":1}),
                [0., 10., 4., 1.],
            ),
            (
                json!({"padding":2,"padding_x":10,"padding_y":4,"padding_right":0,"padding_top":1}),
                [10., 0., 1., 4.],
            ),
        ] {
            let source = padding_scene(
                family,
                ports,
                json!({"widget":"column","fill":true,"children":[]}),
            );
            let rt = runtime(&source, (100, 60));
            let child = rect_of(&rt, "child");
            assert_eq!(child.min, egui::pos2(left, top), "{family}: {source}");
            assert_eq!(
                child.size(),
                egui::vec2(100. - left - right, 60. - top - bottom),
                "{family}: {source}"
            );
        }
    }
}

#[test]
fn axis_padding_places_content_in_both_renderers_including_scroll_columns() {
    for family in ["column", "row"] {
        for scroll in [false, true] {
            if scroll && family != "column" {
                continue;
            }
            let source = padding_scene(
                family,
                json!({"padding":2,"padding_x":10,"padding_y":4,"padding_left":0,"scroll":scroll}),
                json!({"widget":"text","text":"X"}),
            );
            for geometry in layout_in_both_renderers(&source, 100) {
                let root = geometry["root"];
                let child = geometry["child"];
                assert_eq!(child.left() - root.left(), 0., "{family} scroll={scroll}");
                assert_eq!(child.top() - root.top(), 4., "{family} scroll={scroll}");
            }
        }
    }
}

#[test]
fn scroll_column_axis_padding_includes_the_trailing_inset_in_content_height() {
    let source = padding_scene(
        "column",
        json!({"scroll":true,"padding_x":10,"padding_y":4}),
        json!({"widget":"column","height":140,"shrink":0,"children":[]}),
    );
    let rt = runtime(&source, (100, 60));
    let scroll = &rt.program.layout.lists["root"];
    assert_eq!(
        rect_of(&rt, "child"),
        egui::Rect::from_min_size(
            egui::pos2(10., 4.),
            egui::vec2(scroll.viewport.width() - 20., 140.),
        )
    );
    assert_eq!(scroll.content_height, 148.);
    assert_eq!(scroll.max_scroll(), 88.);
}

#[test]
fn design_axis_padding_resolves_before_layout_in_both_renderers() {
    let ctx = egui::Context::default();
    let inset = toolkit::chrome::Chrome::of(&ctx).metrics.bars.tool_margin;
    assert!(inset > 0.);
    let token = padding_scene(
        "column",
        json!({"scroll":true,"padding_x":"design.tool_margin","padding_y":"design.tool_margin"}),
        json!({"widget":"text","text":"X"}),
    );
    let resolved = SceneUi::new(content(&token, None, false));
    for axis in ["padding_x", "padding_y"] {
        assert!(scene::is_length_port(axis));
        assert_eq!(
            resolved.content.tree.nodes["root"].ports[axis],
            json!(inset)
        );
    }
    let numeric = padding_scene(
        "column",
        json!({"scroll":true,"padding_x":inset,"padding_y":inset}),
        json!({"widget":"text","text":"X"}),
    );
    for (token, numeric) in layout_in_both_renderers(&token, 100)
        .into_iter()
        .zip(layout_in_both_renderers(&numeric, 100))
    {
        assert_eq!(token["child"], numeric["child"]);
        assert_eq!(
            token["child"].min - token["root"].min,
            egui::vec2(inset, inset)
        );
    }
}

#[test]
fn fixed_height_reduces_axis_padding_after_measuring_nested_padding() {
    let source = "---\nscene: 1\nname: padding\ncitizen: test\n---\n```mix\nroot:{widget:\"row\",height:30,padding_x:10,padding_y:10,children:[\"nested\"]}\nnested:{widget:\"column\",padding_y:4,children:[\"child\"]}\nchild:{widget:\"text\",text:\"X\",line_height:10}\n```\n";
    let rt = runtime(source, (100, 60));
    assert_eq!(rect_of(&rt, "nested").top(), 6.);
    assert_eq!(rect_of(&rt, "child").min, egui::pos2(10., 10.));
    assert_eq!(rect_of(&rt, "nested").height(), 18.);
}

fn responsive_grid_source(columns: serde_json::Value, count: usize) -> String {
    let mut nodes = serde_json::Map::new();
    let children: Vec<_> = (0..count).map(|i| format!("tile-{i}")).collect();
    nodes.insert(
        "root".into(),
        json!({"widget":"column","children":["tiles"]}),
    );
    nodes.insert("tiles".into(), json!({"widget":"grid","columns":columns,"min_column_width":200,"column_gap":12,"row_gap":3,"shrink":0,"children":children}));
    for (i, id) in children.iter().enumerate() {
        // A taller second tile makes each following row start at the
        // tallest preceding cell, rather than at the first cell's height.
        nodes.insert(
            id.clone(),
            json!({"widget":"column","height":if i == 1 {70} else {40},"shrink":0,"children":[]}),
        );
    }
    format!(
        "---\nscene: 1\nname: responsive-grid\ncitizen: test\n---\n```mix\n{}\n```\n",
        json!(nodes)
    )
}

mod kept_layout;
mod pixels;
use pixels::layout_in_both_renderers;

#[test]
fn the_volume_popup_and_prefs_lay_out_the_shared_scene_alike() {
    // The popup draws this scene with the engine, Prefs with the library.
    let source = include_str!("../../../../share/scenes/volume/scene.mix");
    let model = include_str!("../../../../services/sound/tests/volume-model.json").trim();
    let old = source.lines().find(|l| l.starts_with("model: ")).unwrap();
    let source = source.replacen(old, &format!("model: {model}"), 1);
    let rects = layout_in_both_renderers(&source, 400);
    let (popup, prefs) = (&rects[0], &rects[1]);
    let doc = scene::parse(&source).unwrap();
    let mut wrong = Vec::new();
    for (id, a) in popup.iter().filter(|(id, _)| *id != "root") {
        let b = prefs[id];
        // The renderers measure text differently, so it only has to fit. The
        // popup keeps 6 px at the right for its scroll bar.
        if b.right() > 385.
            || doc.nodes[id].widget != "text"
                && ((a.left() - b.left()).abs() > 8.
                    || (a.right() - b.right()).abs() > 8.
                    || (a.height() - b.height()).abs() > 2.)
        {
            wrong.push(format!("{id}: popup {a:?}, prefs {b:?}"));
        }
    }
    // Every list row keeps to its card and its authored height.
    let rows = || prefs.iter().filter(|(id, _)| id.ends_with("_row"));
    assert_eq!(rows().count(), 6);
    for (id, b) in rows() {
        let height = if id.ends_with("vs_row") { 48. } else { 36. };
        if (b.height() - height).abs() > 2. || b.left() != 16. || (b.right() - 384.).abs() > 1. {
            wrong.push(format!("{id}: prefs {b:?}"));
        }
        // The device or app name sits in the middle of its card.
        let (item, row) = id.split_once("#").unwrap();
        let name = match row {
            "vs_row" => "vs_col",
            "vi_row" => "vi_dname",
            _ => "vo_dname",
        };
        let name = prefs[&format!("{item}#{name}")];
        if (name.center().y - b.center().y).abs() > 2. {
            wrong.push(format!("{id}: prefs {b:?}, name {name:?}"));
        }
    }
    // The layout fixture above uses egui defaults in Prefs. Install the
    // popup theme there too before comparing intrinsic label widths.
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let mut popup = SceneUi::new(content(&source, None, false));
    let mut prefs = viu::view::SceneView::new(&source).unwrap();
    let tree = scene::resolve(&doc).unwrap();
    let mut hosts = Vec::new();
    for app in [false, true] {
        let ctx = egui::Context::default();
        popup.setup(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400., 800.),
            )),
            ..Default::default()
        };
        let mut boxes = BTreeMap::new();
        let mut shapes = Vec::new();
        for time in [0., 0.5, 1.] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    ..input.clone()
                },
                |ui| {
                    boxes = if app {
                        prefs.show(ui);
                        prefs.geometry.clone()
                    } else {
                        popup.show(ui, &mut Vec::new());
                        popup.layout.nodes.clone()
                    };
                },
            );
            shapes = std::mem::take(&mut output.shapes);
            output.drop_without_applying_deltas();
        }
        hosts.push((boxes, shapes));
    }
    let theme = popup.theme();
    let selected_fill =
        toolkit::style::colour(toolkit::style::roles(&theme).control_selection().fill);
    for (stem, selected) in [("vo", false), ("vi", true), ("vs", false)] {
        let id = format!("{stem}_mute");
        assert_eq!(doc.nodes[&id].widget, "button");
        assert_eq!(tree.nodes[&id].ports["selected"], selected);
        let label = tree.nodes[&id].ports["label"].as_str().unwrap();
        let mut samples = hosts.iter().map(|(boxes, shapes)| {
            let button = boxes[&id];
            let row = boxes[&format!("{stem}_btns")];
            let face = shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.rect == button && r.fill != Color32::TRANSPARENT => {
                        Some(r.fill)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{id}: missing button face at {button:?}"));
            let ink = shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t)
                        if t.galley.job.text == label && button.contains(t.pos) =>
                    {
                        Some(egui::Rect::from_min_size(t.pos, t.galley.size()))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{id}: missing label at {button:?}"));
            assert!(button.contains_rect(ink));
            assert!((ink.center() - button.center()).abs().max_elem() <= 1.);
            (
                button.translate(-row.center().to_vec2()),
                ink.translate(-button.min.to_vec2()),
                face,
            )
        });
        let (popup, popup_ink, popup_face) = samples.next().unwrap();
        let (prefs, prefs_ink, prefs_face) = samples.next().unwrap();
        assert!(
            (popup.size() - prefs.size()).abs().max_elem() <= 1.,
            "{id}: {popup:?} {prefs:?}"
        );
        assert!(
            (popup.center() - prefs.center()).abs().max_elem() <= 8.,
            "{id}: {popup:?} {prefs:?}"
        );
        assert!(
            (popup_ink.min - prefs_ink.min).abs().max_elem() <= 1.,
            "{id}: {popup_ink:?} {prefs_ink:?}"
        );
        assert!((popup_ink.size() - prefs_ink.size()).abs().max_elem() <= 1.);
        assert_eq!(popup_face, prefs_face, "{id}");
        if selected {
            assert_eq!(popup_face, selected_fill, "{id}");
        } else {
            assert_ne!(popup_face, selected_fill, "{id}");
        }
    }
}

#[test]
fn auto_grid_fills_each_row_and_narrowing_adds_rows() {
    let source = responsive_grid_source(json!("auto"), 7);
    for (width, columns) in [
        (900, 4),
        (836, 4),
        (835, 3),
        (624, 3),
        (412, 2),
        (200, 1),
        (199, 1),
    ] {
        for rects in layout_in_both_renderers(&source, width) {
            let origin = rects["tile-0"].min;
            let cell_width =
                ((width as f32 - 12. * (columns - 1) as f32) / columns as f32).max(200.);
            let mut y = origin.y;
            for row in (0..7).collect::<Vec<_>>().chunks(columns) {
                for (column, i) in row.iter().enumerate() {
                    let rect = rects[&format!("tile-{i}")];
                    assert!(
                        (rect.left() - origin.x - column as f32 * (cell_width + 12.)).abs() <= 1.,
                        "width={width}: {rect:?}"
                    );
                    assert_eq!(rect.top(), y, "width={width}, tile={i}");
                }
                y += if row.contains(&1) { 70. } else { 40. } + 3.;
            }
            assert!((rects["tiles"].height() - (y - origin.y - 3.)).abs() <= 1.);
        }
    }
    // Auto tracks keep their shared width on an incomplete final row.
    for rects in layout_in_both_renderers(&source, 836) {
        assert_eq!(rects["tile-4"].left(), rects["tile-0"].left());
        assert_eq!(rects["tile-4"].top() - rects["tile-0"].top(), 73.);
        assert!((rects["tile-5"].left() - rects["tile-4"].left() - 212.).abs() <= 1.);
    }
    // Auto is not subject to the legacy numeric limit of sixteen tracks.
    for rects in layout_in_both_renderers(&responsive_grid_source(json!("auto"), 19), 3804) {
        assert_eq!(rects["tile-17"].top(), rects["tile-0"].top());
        assert!(rects["tile-18"].top() > rects["tile-0"].top());
    }
}

#[test]
fn numeric_grid_keeps_two_columns_and_its_minimum_width() {
    let source = responsive_grid_source(json!(2), 7);
    for width in [836, 412, 300] {
        for rects in layout_in_both_renderers(&source, width) {
            let first = rects["tile-0"];
            let second = rects["tile-1"];
            assert_eq!(first.top(), second.top());
            assert!(
                (second.left() - first.left() - ((width as f32 - 12.) / 2.).max(200.) - 12.).abs()
                    <= 1.
            );
            assert_eq!(rects["tile-2"].top() - first.top(), 73.);
            assert_eq!(rects["tiles"].height(), 199.);
        }
    }
}

#[test]
fn wrapping_rows_keep_child_widths_and_use_the_line_gap() {
    let source = r#"---
scene: 1
name: wrap-row
citizen: test
---
```mix
root: {widget: "column", children: ["row"]}
row: {widget: "row", wrap: true, gap: 10, row_gap: 7, children: ["a","b","c"]}
a: {widget: "button", label: "A", width: 100, height: 20}
b: {widget: "button", label: "B", width: 140, height: 20}
c: {widget: "button", label: "C", width: 80, height: 20}
```
"#;
    // Taffy owns engine rows; the library already has wrapped row layout.
    for (width, rows) in [(250, 2), (200, 3)] {
        let rt = runtime(source, (width, 300));
        let rects = &rt.program.layout.nodes;
        assert_eq!(rects["a"].width(), 100.);
        assert_eq!(rects["b"].width(), 140.);
        assert_eq!(rects["c"].width(), 80.);
        assert_eq!(
            rects["row"].height(),
            rows as f32 * 20. + (rows - 1) as f32 * 7.
        );
        assert_eq!(rects["c"].top() - rects["a"].top(), (rows - 1) as f32 * 27.);
        if rows == 2 {
            assert_eq!(rects["b"].left() - rects["a"].left(), 110.);
            assert_eq!(rects["b"].top(), rects["a"].top());
        }
    }
    let fallback = source.replace("row_gap: 7, ", "");
    let rt = runtime(&fallback, (250, 300));
    assert_eq!(
        rt.program.layout.nodes["c"].top() - rt.program.layout.nodes["a"].top(),
        30.
    );
    let no_wrap = source.replace("wrap: true", "wrap: false");
    let rt = runtime(&no_wrap, (250, 300));
    assert_eq!(
        rt.program.layout.nodes["c"].top(),
        rt.program.layout.nodes["a"].top()
    );
}

#[test]
fn wrapping_footer_stays_on_one_line_at_exact_fit() {
    // Regression case from craft-libs crates/ui-contract/src/layout/body.rs@fb54776be.
    const GAP: f32 = 8.0;
    let source = format!(
        r#"---
scene: 1
name: export-footer
citizen: test
---
```mix
root: {{widget: "column", align: "stretch", children: ["footer"]}}
footer: {{widget: "row", wrap: true, gap: {GAP}, justify: "end", children: ["cancel", "export"]}}
cancel: {{widget: "button", label: "Cancel"}}
export: {{widget: "button", label: "Export", tone: "primary"}}
```
"#
    );
    for font_size in [None, Some(settings::model::FONT_SIZE_MAX)] {
        let mut desktop = settings::Desktop::default();
        desktop.appearance.font_size = font_size;
        let look =
            Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap());
        for scale in [1.25, 1.5, 2.0] {
            let mut scene = SceneUi::with_look(content(&source, None, true), look.clone());
            let ctx = egui::Context::default();
            scene.setup(&ctx);
            ctx.set_pixels_per_point(scale);
            let mut layout_at = |width| {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 100.0),
                    )),
                    ..Default::default()
                };
                ctx.run_ui(raw, |ui| scene.show(ui, &mut Vec::new()))
                    .drop_without_applying_deltas();
                assert_eq!(ctx.pixels_per_point(), scale);
                let rects = &scene.layout.nodes;
                (rects["footer"], rects["cancel"], rects["export"])
            };
            let (_, measured_cancel, measured_export) = layout_at(480.0);
            let width = measured_cancel.width() + GAP + measured_export.width();
            let (footer, cancel, export) = layout_at(width);
            let case = format!("scale {scale}, UI font {font_size:?}, row width {width}");
            assert_eq!(footer.width(), width, "{case}");
            assert_eq!(cancel.top(), footer.top(), "{case}: Cancel");
            assert_eq!(export.top(), footer.top(), "{case}: Export");
            assert_eq!(cancel.width() + GAP + export.width(), width, "{case}");
        }
    }
}

#[test]
fn narrowing_an_auto_grid_shows_the_bar_only_on_overflow() {
    let source = responsive_grid_source(json!("auto"), 7).replace(
        "\"root\":{",
        "\"root\":{\"scroll\":true,\"min_height\":140,\"max_height\":140,\"shrink\":0,",
    );
    let mut scene = SceneUi::new(content(&source, None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    let tokens = scene.theme().style();
    let scroll = toolkit::style::scroll_style(&tokens);
    let gutter = scroll.allocated_width();
    let colour = colour(scene.palette().base.foreground)
        .gamma_multiply(tokens.scroll_handle_alpha_rest as f32);
    for (content_width, overflowing) in [(836., false), (412., true), (836., false)] {
        let width = content_width + gutter;
        let mut messages = Vec::new();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 300.),
                )),
                ..Default::default()
            },
            |ui| scene.show(ui, &mut messages),
        );
        output.textures_delta.clear();
        assert!(
            messages.is_empty(),
            "resize and wrapping send no state changes"
        );
        let bars = output.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == colour && r.rect.width() == tokens.scroll_width_hot as f32)).count();
        assert_eq!(bars, usize::from(overflowing));
        let pane = &scene.layout.lists["root"];
        assert_eq!(pane.rect.width(), width);
        assert_eq!(pane.content_height > pane.rect.height(), overflowing);
        assert_eq!(
            scene.layout.nodes["tiles"].width(),
            content_width,
            "the gutter stays allocated even when the bar is hidden"
        );
        output.drop_without_applying_deltas();
    }
}

#[test]
fn interface_font_reaches_authored_panel_text_layout_and_scene_frame_titles() {
    let source = "---\nscene: 1\nname: fonts\ncitizen: test\n---\n```mix\nroot: {widget: \"column\", children: [\"body\", \"clock\", \"mono\"]}\nbody: {widget: \"text\", text: \"Body\"}\nclock: {widget: \"text\", text: \"Clock\", size: 19, bold: true}\nmono: {widget: \"text\", text: \"Mono\", size: 13, mono: true}\n```";
    for size in [None, Some(18.0)] {
        let mut desktop = settings::Desktop::default();
        desktop.appearance.font_size = size;
        desktop.appearance.font_weight = size.map(|_| 300);
        let look =
            Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap());
        let ratio = look.theme.interface_size_scale();
        let mut scene = SceneUi::with_look(
            content(
                source,
                Some(Frame {
                    title: "Frame".into(),
                }),
                true,
            ),
            look.clone(),
        );
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..2 {
            let mut output = ctx.run_ui(Default::default(), |ui| scene.show(ui, &mut Vec::new()));
            output.textures_delta.clear();
            for shape in output.shapes {
                if let egui::Shape::Text(text) = shape.shape {
                    let label = text.galley.job.text.as_str();
                    let font = &text.galley.job.sections[0].format.font_id;
                    let expected = match label {
                        // The scene schema supplies 13 px when omitted.
                        "Body" => 13.0 * ratio,
                        "Clock" => 19.0 * ratio,
                        "Mono" => 13.0,
                        "Frame" => {
                            let title = design::active_typography(
                                Some(look.theme.typography()),
                                design::TypographyRole::UiDisplay,
                            );
                            if size.is_some() {
                                assert_eq!(
                                    font.family,
                                    egui::FontFamily::Name(toolkit::fonts::HEADING.into())
                                );
                            }
                            title.font_size as f32 * ratio
                        }
                        _ => continue,
                    };
                    assert!((font.size - expected).abs() < 0.001, "{label}: {font:?}");
                    seen.insert(label.to_owned());
                }
            }
        }
        assert_eq!(seen.len(), 4, "{seen:?}");
        let styles = scene.text_styles();
        assert!((styles.ui.size(Some(19.0)) - 19.0 * ratio).abs() < 0.001);
        assert_eq!(styles.mono.size(Some(13.0)), 13.0);
    }
}

fn clock_source(bottom: bool, fit: bool, time: &str) -> String {
    let (bar, pill, padding, min, max) = if bottom {
        (52, 40, 8, 15, 19)
    } else {
        (36, 28, 6, 13, 17)
    };
    let sizing = if fit {
        format!("fit: {{min: {min}, max: {max}}}")
    } else {
        format!("size: {max}")
    };
    let child = if bottom { "clock_col" } else { "time" };
    let optional = if fit { ", optional: true" } else { "" };
    let details = if bottom {
        format!(
            r#"
clock_col: {{widget: "column", align: "center", children: ["time", "date"]}}
date: {{widget: "text", size: 11, text: "Sun 27 Dec"{optional}}}
"#
        )
    } else {
        String::new()
    };
    format!(
        r#"---
scene: 1
name: clock-fit
citizen: test
---
```mix
root: {{widget: "row", height: {bar}, align: "center", padding: 4, children: ["clock"]}}
clock: {{widget: "row", height: {pill}, align: "center", justify: "center", padding: {padding}, children: ["{child}"]}}
time: {{widget: "text", bold: true, text: "{time}", {sizing}}}
{details}
```
"#
    )
}

fn clock_frame(
    scene: &mut SceneUi,
    bar: f32,
    readback: &mut readback::Readback,
) -> Vec<(String, f32, egui::Rect)> {
    bar_frame(scene, egui::vec2(360., bar), readback)
}

fn bar_frame(
    scene: &mut SceneUi,
    bar: egui::Vec2,
    readback: &mut readback::Readback,
) -> Vec<(String, f32, egui::Rect)> {
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, bar)),
            ..Default::default()
        },
        |ui| {
            let mut messages = Vec::new();
            scene.show_with_readback(ui, &mut messages, Some(readback));
            assert!(messages.iter().all(|m| event_of(m).is_none()));
        },
    );
    readback.complete(scene.content());
    output.textures_delta.clear();
    output
        .shapes
        .into_iter()
        .filter_map(|shape| {
            let egui::Shape::Text(text) = shape.shape else {
                return None;
            };
            Some((
                text.galley.job.text.clone(),
                text.galley.job.sections.first()?.format.font_id.size,
                text.visual_bounding_rect(),
            ))
        })
        .collect()
}

#[test]
fn scene_text_steps_paint_like_authored_numbers() {
    let draw = |size: &str, look: &Arc<crate::appearance::Look>| {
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
        let mut scene = SceneUi::with_look(content(&source, None, false), look.clone());
        let painted = bar_frame(
            &mut scene,
            egui::vec2(360., 220.),
            &mut readback::Readback::default(),
        );
        assert_eq!(painted.len(), 3, "{painted:?}");
        assert_eq!(painted[0].0, "Sample");
        assert_eq!(painted[1].0, "Mono");
        assert_eq!(painted[2].0, "Row");
        (
            [
                scene.layout.nodes["sample"],
                scene.layout.nodes["code"],
                scene.layout.nodes["list"],
            ],
            painted,
        )
    };

    for font_size in [None, Some(18.0)] {
        let look_at = |scale| {
            let mut desktop = settings::Desktop::default();
            desktop.ui.text_scale = scale;
            desktop.appearance.font_size = font_size;
            Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap())
        };
        let look_one = look_at(1.0);
        let look_big = look_at(1.5);
        for (step, size) in [
            ("caption", "11.5"),
            ("small", "12"),
            ("label", "13"),
            ("title", "14"),
            ("subheading", "16"),
            ("heading", "18"),
            ("display", "24"),
        ] {
            let token = format!(r#""design.text_{step}""#);
            let one_token = draw(&token, &look_one);
            let one_literal = draw(size, &look_one);
            assert_eq!(
                one_token, one_literal,
                "{step} scale=1.0 font={font_size:?}"
            );
            let big_token = draw(&token, &look_big);
            let big_literal = draw(size, &look_big);
            assert_eq!(
                big_token, big_literal,
                "{step} scale=1.5 font={font_size:?}"
            );
            for i in 0..3 {
                assert!(
                    big_token.1[i].1 > one_token.1[i].1,
                    "{step} item {i} did not grow at 1.5 ({} <= {})",
                    big_token.1[i].1,
                    one_token.1[i].1
                );
            }
        }
    }
}

#[test]
fn fitted_clocks_keep_their_text_in_both_bars() {
    for (scale, interface, bottom_size, top_size) in [
        (1., None, 19., 17.),
        (1.25, None, 19., 21.),
        (1.5, None, 28., 23.),
        (2., None, 33., 23.),
        (3., None, 33., 23.),
        (3., Some(18.), 33., 23.),
    ] {
        let mut desktop = settings::Desktop::default();
        desktop.ui.text_scale = scale;
        desktop.appearance.font_size = interface;
        let look =
            Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap());
        for (bottom, bar, expected_time) in [(true, 52., bottom_size), (false, 36., top_size)] {
            let source = clock_source(bottom, true, "9:59");
            let mut scene = SceneUi::with_look(content(&source, None, false), look.clone());
            let mut readback = readback::Readback::default();
            let text = clock_frame(&mut scene, bar, &mut readback);
            let rects = &scene.layout.nodes;
            let time = text.iter().find(|(label, ..)| label == "9:59").unwrap();
            assert_eq!(
                time.1, expected_time,
                "bottom={bottom}, scale={scale}, font={interface:?}"
            );
            assert!(rects["root"].contains_rect(rects["clock"]));
            let show_date = bottom && scale <= 1.25;
            assert_eq!(rects.contains_key("date"), show_date);
            assert_eq!(
                text.iter().any(|(label, ..)| label == "Sun 27 Dec"),
                show_date
            );
            if bottom {
                let (nodes, _) = readback.reply(egui::emath::TSTransform::IDENTITY, None);
                assert_eq!(nodes["date"]["hidden"] == json!(true), !show_date);
            }
            for (label, size, painted) in text {
                let id = if label == "9:59" { "time" } else { "date" };
                if id == "date" {
                    assert_eq!(size, 11. * scale as f32);
                }
                let rect = rects[id];
                assert!(rects["clock"].contains_rect(rect), "{id}: {rect:?}");
                // Taffy snaps rectangle edges while egui can place a galley
                // at a fractional origin.
                assert!(
                    rect.expand(0.5).contains_rect(painted),
                    "{label} {size}: {painted:?} outside {rect:?}"
                );
            }
            if scale == 1. {
                let original = clock_source(bottom, false, "9:59");
                let mut original =
                    SceneUi::with_look(content(&original, None, false), look.clone());
                clock_frame(&mut original, bar, &mut readback::Readback::default());
                assert_eq!(*rects, original.layout.nodes);
                let changed = clock_source(bottom, true, "10:00");
                scene.update(SceneMessage::Replace(content(&changed, None, false)));
                let changed = clock_frame(&mut scene, bar, &mut readback::Readback::default());
                assert!(
                    changed
                        .iter()
                        .any(|(label, size, _)| label == "10:00" && *size == expected_time)
                );
            }
        }
    }
}

fn shipped_bar(bottom: bool) -> Arc<Content> {
    let source = if bottom {
        include_str!("../../../../share/scenes/panel/scene.mix")
    } else {
        include_str!("../../../../share/scenes/topbar/scene.mix")
    };
    let mut document = scene::parse(source).unwrap();
    let model = document.model.as_mut().unwrap();
    model["clock"]["time"] = json!("9:59");
    if bottom {
        model["clock"]["date"] = json!("Sun 27 Dec");
        model["notes"]["has_count"] = json!(true);
        model["notes"]["count"] = json!("42");
    } else {
        for name in ["apps", "term", "files", "shot", "settings"] {
            model[name]["has_icon"] = json!(false);
        }
        for name in ["restart", "poweroff"] {
            model[name]["show_label"] = json!(true);
        }
    }
    let tree = scene::resolve(&document).unwrap();
    let lists = crate::templates::validate_templates(&tree).unwrap();
    Arc::new(Content {
        tree,
        lists,
        revision: 1,
        frame: None,
        dialog: false,
    })
}

#[test]
fn workspace_label_keeps_the_clock_on_the_panel() {
    let source = include_str!("../../../../share/scenes/panel/scene.mix");
    let name = "A workspace with an exceptionally long name ".repeat(6);
    let mut scene = scene::parse(source).unwrap();
    let model = scene.model.as_mut().unwrap();
    model["workspaces"] = json!([{
        "id": "work", "index": 1, "label": name, "current": true,
        "color": "panel.foreground", "tip": {"title": name}
    }]);
    model["clock"]["time"] = json!("9:59");
    let tree = scene::resolve(&scene).unwrap();
    let lists = crate::templates::validate_templates(&tree).unwrap();
    let mut view = SceneUi::with_look(
        Arc::new(Content {
            tree,
            lists,
            revision: 1,
            frame: None,
            dialog: false,
        }),
        crate::appearance::fixture("dark", 2.0),
    );
    let text = bar_frame(
        &mut view,
        egui::vec2(640., 100.),
        &mut readback::Readback::default(),
    );
    assert!(view.layout.nodes["clock"].right() <= 640.);
    let label = text
        .iter()
        .find(|(label, ..)| label.starts_with("A ") && label.ends_with('…'))
        .unwrap();
    assert!(label.0.ends_with('…'), "{label:?}");
}

#[test]
fn calendar_days_use_body_size_and_fit_their_cells() {
    let source = include_str!("../../../../share/scenes/calendar/scene.mix");
    let mut document = scene::parse(source).unwrap();
    let model = document.model.as_mut().unwrap();
    model["cells"]["d_0_0"]["text"] = json!("28");
    model["weekdays"]["c0"] = json!("Mon");
    let full = "Wednesday 28 September — ".repeat(7);
    model["full"] = json!(&full);
    let tree = scene::resolve(&document).unwrap();
    let lists = crate::templates::validate_templates(&tree).unwrap();
    let content = Arc::new(Content {
        tree,
        lists,
        revision: 1,
        frame: None,
        dialog: false,
    });
    for scale in [1.0, 1.5, 2.0] {
        let look = crate::appearance::body_size_fixture(scale);
        let wanted = look.length_style.body_size as f32;
        let mut view = SceneUi::with_look(content.clone(), look);
        let text = bar_frame(
            &mut view,
            egui::vec2(360., 700.),
            &mut readback::Readback::default(),
        );
        let (_, size, ink) = text.iter().find(|(label, ..)| label == "28").unwrap();
        assert_eq!(*size, wanted);
        assert!(view.layout.nodes["d_0_0"].expand(0.5).contains_rect(*ink));
        let weekday_cell = view.layout.nodes["wh_0"];
        let mut weekday: Vec<_> = text
            .iter()
            .filter(|(_, _, ink)| weekday_cell.contains(ink.center()))
            .collect();
        weekday.sort_by(|a, b| a.2.top().total_cmp(&b.2.top()));
        let label: String = weekday.iter().map(|line| line.0.as_str()).collect();
        assert_eq!(label, "Mon", "{scale}×: {weekday:?} in {weekday_cell:?}");
        for line in weekday {
            assert!(weekday_cell.expand(0.5).contains_rect(line.2));
            assert!(!line.2.intersect(*ink).is_positive());
        }
        let date = text
            .iter()
            .find(|(label, ..)| label.starts_with("Wednesday"))
            .unwrap();
        assert!(
            date.0 == full || date.0.ends_with('…'),
            "{scale}×: {date:?}"
        );
        assert!(
            view.layout.nodes["root"].contains_rect(date.2),
            "{scale}×: {date:?}"
        );
    }
}

#[test]
fn calendar_navigation_stays_on_one_line_inside_the_page_at_large_text() {
    let source = include_str!("../../../../share/scenes/calendar/scene.mix");
    let mut document = scene::parse(source).unwrap();
    document.model.as_mut().unwrap()["title"] = json!("September 2027");
    let tree = scene::resolve(&document).unwrap();
    let lists = crate::templates::validate_templates(&tree).unwrap();
    let content = Arc::new(Content {
        tree,
        lists,
        revision: 1,
        frame: None,
        dialog: false,
    });
    for scale in [1.0, 1.5, 2.0, 2.5, 3.0] {
        let look = crate::appearance::body_size_fixture(scale);
        let mut view = SceneUi::with_look(content.clone(), look);
        let text = bar_frame(
            &mut view,
            egui::vec2(360., 700.),
            &mut readback::Readback::default(),
        );
        let today = view.layout.nodes["cal_today"];
        let (_, size, ink) = text
            .iter()
            .find(|(label, ..)| label == "Today")
            .unwrap_or_else(|| panic!("{scale}×: Today is missing: {text:?}"));
        assert!(ink.height() < 1.5 * size, "{scale}×: two lines in {ink:?}");
        assert!(
            today.expand(0.5).contains_rect(*ink),
            "{scale}×: {ink:?} in {today:?}"
        );
        let page = view.layout.nodes["root"];
        let mut left = view.layout.nodes["cal_title"].right();
        for id in ["cal_prev", "cal_today", "cal_next"] {
            let rect = view.layout.nodes[id];
            assert!(
                rect.left() >= left - 0.5,
                "{scale}×: {id} {rect:?} after {left}"
            );
            assert!(
                rect.right() <= page.right() + 0.5,
                "{scale}×: {id} {rect:?} in {page:?}"
            );
            left = rect.right();
        }
    }
}

#[test]
fn launcher_tabs_and_update_all_stay_inside_at_large_text() {
    let source = include_str!("../../../../share/scenes/launcher/scene.mix");
    let mut document = scene::parse(source).unwrap();
    let model = document.model.as_mut().unwrap();
    model["tab"] = json!("craft");
    model["update_all"] = json!("Update all (12)");
    let tree = scene::resolve(&document).unwrap();
    let lists = crate::templates::validate_templates(&tree).unwrap();
    let content = Arc::new(Content {
        tree,
        lists,
        revision: 1,
        frame: None,
        dialog: false,
    });
    for scale in [1.0, 1.5, 2.0, 3.0] {
        let look = crate::appearance::body_size_fixture(scale);
        let mut view = SceneUi::with_look(content.clone(), look);
        bar_frame(
            &mut view,
            egui::vec2(440., 700.),
            &mut readback::Readback::default(),
        );
        let nodes = &view.layout.nodes;
        let row = nodes["tabs"];
        for id in ["tab_mixviu", "tab_craft", "tab_other", "update_all"] {
            assert!(
                row.expand(0.5).contains_rect(nodes[id]),
                "{scale}×: {id} {:?} in {row:?}",
                nodes[id]
            );
        }
        if scale == 1.0 {
            let (tab, update) = (nodes["tab_other"], nodes["update_all"]);
            assert!((tab.center().y - update.center().y).abs() <= 0.5);
            assert!((update.right() - row.right()).abs() <= 0.5);
        }
    }
}

#[test]
fn shipped_bars_keep_large_text_inside() {
    for (density, scale, interface) in [
        (1., 1., None),
        (1.2, 1.25, None),
        (0.85, 1.5, None),
        (1., 2., None),
        (0.85, 3., None),
        (1., 3., Some(18.)),
    ] {
        let mut desktop = settings::Desktop::default();
        desktop.ui.density = density;
        desktop.ui.text_scale = scale;
        desktop.appearance.font_size = interface;
        let look =
            Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap());
        for bottom in [true, false] {
            let case =
                format!("bottom={bottom}, density={density}, scale={scale}, font={interface:?}");
            let content = shipped_bar(bottom);
            let mut window = content.tree.window.clone().unwrap();
            viu::lengths::Lengths::new(&look.length_style)
                .window(&mut window)
                .unwrap();
            let bar = egui::vec2(1920., window["h"].as_f64().unwrap() as f32);
            let mut scene = SceneUi::with_look(content.clone(), look.clone());
            let text = bar_frame(&mut scene, bar, &mut readback::Readback::default());
            let rects = &scene.layout.nodes;
            let time = text.iter().find(|(label, ..)| label == "9:59").unwrap();
            let (minimum, normal) = if bottom { (15., 18.) } else { (13., 17.) };
            let authored_max = if bottom { 19. } else { 17. };
            let style = scene.text_styles().ui;
            let limit = authored_max * style.scale;
            let scaled_minimum = minimum * style.scale;
            let clock_height = rects["clock"].height()
                - if bottom {
                    0.
                } else {
                    2. * look.length_style.space_snug as f32
                };
            let caption = look.length_style.text_caption as f32 * style.scale;
            // The date gives way when it and the minimum time line do not
            // fit. Only the height constraint can shrink the time further.
            let show_date =
                bottom && clock_height + 0.5 >= style.line(scaled_minimum) + style.line(caption);
            let time_height = clock_height - if show_date { style.line(caption) } else { 0. };
            let floor = if style.line(scaled_minimum) <= time_height + 0.5 {
                scaled_minimum
            } else if style.line_height.is_none() {
                (time_height / 1.2).floor() - 1.0
            } else {
                minimum
            };
            assert!(
                time.1 >= floor && time.1 <= limit.ceil(),
                "{case}: {time:?}"
            );
            assert!(rects["clock"].expand(0.5).contains_rect(time.2), "{case}");
            assert!(rects["root"].contains_rect(rects["clock"]), "{case}");
            assert!(rects["clock"].contains_rect(rects["clock_time"]), "{case}");
            if bottom {
                let badge = text.iter().find(|(label, ..)| label == "42").unwrap();
                assert_eq!(badge.1, caption, "{case}: badge");
                assert_eq!(rects.contains_key("clock_date"), show_date, "{case}: date");
                if let Some(date) = rects.get("clock_date") {
                    assert!(rects["clock"].contains_rect(*date), "{case}");
                    let date = text
                        .iter()
                        .find(|(label, ..)| label == "Sun 27 Dec")
                        .unwrap();
                    assert_eq!(date.1, caption, "{case}: date");
                }
                if scale == 2.0 {
                    let mut roomy = SceneUi::with_look(content.clone(), look.clone());
                    let labels = bar_frame(
                        &mut roomy,
                        egui::vec2(bar.x, 120.),
                        &mut readback::Readback::default(),
                    );
                    let date = labels
                        .iter()
                        .find(|(label, ..)| label == "Sun 27 Dec")
                        .unwrap();
                    assert_eq!(date.1, caption, "{case}: date in a taller panel");
                    assert!(roomy.layout.nodes["clock"].contains_rect(date.2), "{case}");
                }
                if scale == 1.0 {
                    assert!(rects.contains_key("clock_date"), "{case}");
                    assert!(
                        text.iter().any(|(label, ..)| label == "Sun 27 Dec"),
                        "{case}"
                    );
                }
            } else {
                for (button, label) in [
                    ("apps_btn", "apps_t"),
                    ("term_btn", "term_t"),
                    ("files_btn", "files_t"),
                    ("shot_btn", "shot_t"),
                    ("settings_btn", "settings_t"),
                    ("pw_restart", "pw_restart_t"),
                    ("pw_off", "pw_off_t"),
                ] {
                    let (button, rect) = (rects[button], rects[label]);
                    assert!(button.top() > rects["root"].top());
                    assert!(button.bottom() < rects["root"].bottom());
                    assert!(
                        button.y_range().min <= rect.top() && rect.bottom() <= button.y_range().max,
                        "{case}: {label} {rect:?} in {button:?}"
                    );
                }
            }
            if scale == 1.0 {
                assert_eq!(time.1, normal, "{case}");
                let mut authored = content;
                let clock = Arc::make_mut(&mut authored)
                    .tree
                    .nodes
                    .get_mut("clock_time")
                    .unwrap();
                clock.ports.remove("fit");
                clock.ports.insert("size".into(), json!(normal));
                let mut before = SceneUi::with_look(authored, look.clone());
                bar_frame(&mut before, bar, &mut readback::Readback::default());
                for id in ["clock", "clock_time", "clock_date"] {
                    assert_eq!(rects.get(id), before.layout.nodes.get(id), "{case}: {id}");
                }
            }
        }
    }
}

#[test]
fn fitted_clock_uses_the_design_line_height() {
    let design = design::EMBEDDED_DEFAULT_SOURCE.replace(
        "logical_px: 14.667, weight: 400",
        "logical_px: 14.667, weight: 400, line_height: 25",
    );
    let theme = Arc::new(Theme::from_source("clock-fit-test", &design).unwrap());
    let source = clock_source(false, true, "9:59");
    let mut scene = SceneUi::with_theme(content(&source, None, false), theme);
    assert_eq!(scene.text_styles().ui.line_height, Some(25.));
    let text = clock_frame(&mut scene, 36., &mut readback::Readback::default());
    assert!(
        text.iter()
            .any(|(label, size, _)| label == "9:59" && *size == 17.)
    );
    assert_eq!(scene.layout.nodes["time"].height(), 25.);
}

#[test]
fn fitted_sizes_are_kept_only_once_the_new_fonts_are_in_use() {
    let look = |weight| {
        let mut desktop = settings::Desktop::default();
        desktop.appearance.font_weight = Some(weight);
        Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap())
    };
    let source = clock_source(true, true, "9:59");
    let mut scene = SceneUi::with_look(content(&source, None, false), look(400));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    let kept_after_a_pass = |scene: &mut SceneUi| {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(360., 52.),
                )),
                ..Default::default()
            },
            |ui| scene.show(ui, &mut Vec::new()),
        );
        output.textures_delta.clear();
        scene
            .responsive_layouts
            .borrow()
            .iter()
            .any(Option::is_some)
    };
    assert!(!kept_after_a_pass(&mut scene));
    assert!(kept_after_a_pass(&mut scene));
    // `show` installs the new look inside the pass.
    scene.apply_appearance(look(700));
    assert!(!kept_after_a_pass(&mut scene));
    assert!(kept_after_a_pass(&mut scene));
}

fn row_scene(width: u32, nodes: &str) -> SceneUi {
    let source = format!(
        "---\nscene: 1\nname: fit-row\ncitizen: test\n---\n```mix\nroot: {{widget: \"row\", min_width: {width}, max_width: {width}, gap: 10, children: [\"time\", \"date\"]}}\n{nodes}\n```\n"
    );
    SceneUi::new(content(&source, None, false))
}

#[test]
fn a_fitted_text_in_a_fixed_box_leaves_room_for_the_optional_child() {
    // 50 + 10 + 50 fits 120: the long text elides inside its own 50.
    let mut scene = row_scene(
        120,
        r#"time: {widget: "text", width: 50, shrink: 0, elide: true, fit: {min: 20, max: 40}, text: "WWWWWWWW"}
date: {widget: "text", width: 50, shrink: 0, optional: true, size: 11, text: "Sun"}"#,
    );
    clock_frame(&mut scene, 60., &mut readback::Readback::default());
    assert_eq!(scene.layout.nodes["time"].width(), 50.);
    assert!(scene.layout.nodes.contains_key("date"));
}

#[test]
fn an_optional_box_goes_when_the_fitted_text_inside_it_is_squeezed() {
    let nodes = |text: &str| {
        format!(
            r#"time: {{widget: "text", width: 30, shrink: 0, size: 11, text: "9:59"}}
date: {{widget: "row", optional: true, children: ["inner"]}}
inner: {{widget: "text", fit: {{min: 20, max: 24}}, text: "{text}"}}"#
        )
    };
    for (text, shown) in [("W", true), ("WWWWWWWW", false)] {
        let mut scene = row_scene(100, &nodes(text));
        clock_frame(&mut scene, 60., &mut readback::Readback::default());
        assert_eq!(scene.layout.nodes.contains_key("date"), shown, "{text}");
    }
}

#[test]
fn an_optional_box_goes_when_children_that_cannot_shrink_spill_out_of_it() {
    // The date has 60 of the 100: 45 fits, 105 does not.
    for (width, shown) in [(20, true), (50, false)] {
        let mut scene = row_scene(
            100,
            &format!(
                r#"time: {{widget: "text", width: 30, shrink: 0, size: 11, text: "9:59"}}
date: {{widget: "row", optional: true, gap: 2, children: ["a", "b", "f"]}}
a: {{widget: "text", width: {width}, shrink: 0, size: 11, text: "A"}}
b: {{widget: "text", width: {width}, shrink: 0, size: 11, text: "B"}}
f: {{widget: "text", width: 1, shrink: 0, fit: {{min: 10, max: 20}}, text: "x"}}"#
            ),
        );
        clock_frame(&mut scene, 60., &mut readback::Readback::default());
        assert_eq!(scene.layout.nodes.contains_key("date"), shown, "{width}");
    }
}

#[test]
fn spare_room_between_children_does_not_count_against_an_optional_box() {
    // The date needs 50 + 30 and has 80, but its first child is only 20 wide.
    let mut scene = row_scene(
        120,
        r#"time: {widget: "text", width: 20, shrink: 0, size: 11, text: "9"}
date: {widget: "row", optional: true, justify: "between", min_width: 80, children: ["p", "q"]}
p: {widget: "row", basis: 20, min_width: 0, children: ["a", "b"]}
a: {widget: "text", width: 30, shrink: 0, size: 11, text: "A"}
b: {widget: "text", width: 20, shrink: 0, size: 11, text: "B"}
q: {widget: "text", width: 30, shrink: 0, size: 11, text: "Q"}"#,
    );
    clock_frame(&mut scene, 60., &mut readback::Readback::default());
    assert!(scene.layout.nodes.contains_key("date"));
}

#[test]
fn an_optional_box_goes_when_the_layout_leaves_its_children_too_little_room() {
    // The time keeps part of its `basis`, so the squeezed date gets less than
    // the 30 its child paints. Without `min_width: 0` the date keeps its 30.
    let nodes = |date: &str| {
        format!(
            r#"time: {{widget: "row", basis: 80, children: ["a"]}}
a: {{widget: "text", width: 50, shrink: 0, size: 11, text: "A"}}
date: {{widget: "row", {date}children: ["d"]}}
d: {{widget: "text", width: 30, shrink: 0, size: 11, text: "D"}}"#
        )
    };
    let laid_out = |date: &str| {
        let mut scene = row_scene(110, &nodes(date));
        clock_frame(&mut scene, 60., &mut readback::Readback::default());
        scene
    };
    let kept = laid_out("min_width: 0, ");
    let (root, child) = (kept.layout.nodes["root"], kept.layout.nodes["d"]);
    assert!(child.right() > root.right() + 1., "{child:?} in {root:?}");
    // A maximum that never binds changes nothing; one below the need caps it.
    for (max, shown) in [
        ("", false),
        ("max_width: 60, ", false),
        ("max_width: 20, ", true),
    ] {
        let squeezed = laid_out(&format!("optional: true, min_width: 0, {max}"));
        assert_eq!(squeezed.layout.nodes.contains_key("date"), shown, "{max}");
    }
    let whole = laid_out("optional: true, ");
    assert!(whole.layout.nodes.contains_key("date"));
}

#[test]
fn an_optional_line_stays_beside_a_pane_that_scrolls() {
    // The pane's lines need 120. It gets about 75 of the 90, and only a pane
    // that does not scroll counts at more, up to its maximum of 80.
    for (scroll, shown) in [(true, true), (false, false)] {
        let source = format!(
            r#"---
scene: 1
name: scroll-optional
citizen: test
---
```mix
root: {{widget: "column", min_height: 90, max_height: 90, children: ["pane", "hint"]}}
pane: {{widget: "column", scroll: {scroll}, min_height: 0, max_height: 80, children: ["a", "b", "c"]}}
a: {{widget: "text", min_height: 40, max_height: 40, shrink: 0, size: 11, text: "A"}}
b: {{widget: "text", min_height: 40, max_height: 40, shrink: 0, size: 11, text: "B"}}
c: {{widget: "text", min_height: 40, max_height: 40, shrink: 0, size: 11, text: "C"}}
hint: {{widget: "text", optional: true, shrink: 0, size: 11, text: "Hint"}}
```
"#
        );
        let mut scene = SceneUi::new(content(&source, None, false));
        clock_frame(&mut scene, 90., &mut readback::Readback::default());
        let nodes = &scene.layout.nodes;
        assert_eq!(nodes.contains_key("hint"), shown, "{nodes:?}");
    }
}

#[test]
fn an_optional_line_stays_beside_a_list_that_scrolls() {
    for (scroll, shown) in [(true, true), (false, false)] {
        let source = format!(
            r#"---
scene: 1
name: list-optional
citizen: test
---
```mix
root: {{widget: "column", min_height: 90, max_height: 90, children: ["pane", "hint"]}}
pane: {{widget: "list", scroll: {scroll}, min_height: 0, max_height: 80, row_height: 40, row: "item", rows: [{{id: "a", cells: []}}, {{id: "b", cells: []}}, {{id: "c", cells: []}}]}}
item: {{widget: "text", size: 11, text: "= $item.id"}}
hint: {{widget: "text", optional: true, shrink: 0, size: 11, text: "Hint"}}
```
"#
        );
        let mut scene = SceneUi::new(content(&source, None, false));
        clock_frame(&mut scene, 90., &mut readback::Readback::default());
        let nodes = &scene.layout.nodes;
        assert_eq!(nodes.contains_key("hint"), shown, "{nodes:?}");
        if scroll {
            assert_eq!(scene.layout.lists["pane"].content_height, 120.);
        }
    }
}

#[test]
fn width_never_takes_fitted_text_below_a_fractional_floor() {
    let mut desktop = settings::Desktop::default();
    desktop.ui.text_scale = 1.25;
    let look =
        Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap());
    let mut seen = std::collections::BTreeSet::new();
    for width in 30..110 {
        let source = format!(
            "---\nscene: 1\nname: fit-floor\ncitizen: test\n---\n```mix\nroot: {{widget: \"row\", children: [\"time\"]}}\ntime: {{widget: \"text\", width: {width}, shrink: 0, fit: {{min: 15, max: 20}}, text: \"10:00:00\"}}\n```\n"
        );
        let mut scene = SceneUi::with_look(content(&source, None, false), look.clone());
        let text = clock_frame(&mut scene, 60., &mut readback::Readback::default());
        let size = text[0].1;
        assert!(
            size == 18.75 || (size >= 19. && size.fract() == 0.),
            "width {width}: {size}"
        );
        seen.insert((size * 100.) as u32);
    }
    // The widths reach from the floor to the scaled maximum.
    assert!(seen.contains(&1875) && seen.contains(&2500), "{seen:?}");
}

#[test]
fn a_fixed_width_can_fit_a_line_and_a_row_can_omit_its_optional_child() {
    let source = r#"---
scene: 1
name: fit-width
citizen: test
---
```mix
root: {widget: "row", min_width: 100, max_width: 100, gap: 10, children: ["time", "date"]}
time: {widget: "text", width: 50, shrink: 0, fit: {min: 10, max: 24}, text: "10:00"}
date: {widget: "text", width: 50, shrink: 0, optional: true, size: 11, text: "Sun 27 Dec"}
```
"#;
    let mut scene = SceneUi::new(content(source, None, false));
    let text = clock_frame(&mut scene, 40., &mut readback::Readback::default());
    assert_eq!(text.len(), 1);
    assert_eq!(text[0].0, "10:00");
    assert!((10. ..24.).contains(&text[0].1));
    assert_eq!(scene.layout.nodes["time"].width(), 50.);
    assert!(!scene.layout.nodes.contains_key("date"));
}

fn rect_of(rt: &UiRuntime<SceneUi>, id: &str) -> egui::Rect {
    *rt.program
        .layout()
        .nodes
        .get(id)
        .unwrap_or_else(|| panic!("node {id} not drawn"))
}

fn row_of(rt: &UiRuntime<SceneUi>, list: &str, item: &str) -> egui::Rect {
    rt.program.layout().instances[list][item]
}

fn long_toast() -> String {
    let source = include_str!("../../../../share/scenes/toast/scene.mix");
    source
        .replace(
            "\"summary\":\"\"",
            &format!("\"summary\":\"{}\"", "W".repeat(120)),
        )
        .replace("\"app\":\"\"", &format!("\"app\":\"{}\"", "W".repeat(120)))
        .replace(
            "\"shown\":[false,false,false,false]",
            "\"shown\":[true,false,false,false]",
        )
        .replace(
            "\"labels\":[\"\",\"\",\"\",\"\"]",
            "\"labels\":[\"Got it\",\"\",\"\",\"\"]",
        )
}

#[test]
fn toast_content_has_exact_bottom_padding_and_square_close() {
    let svg = crate::images::Svg {
        id: 0,
        bytes: toolkit::icons::source(toolkit::Icon::X, 1.5)
            .into_bytes()
            .into(),
        symbolic: true,
        catalogue: None,
    };
    let glyph = crate::images::rasterise(&svg, 16, 16).unwrap();
    let mut min = egui::pos2(16.0, 16.0);
    let mut max = egui::Pos2::ZERO;
    for (i, pixel) in glyph.pixels.iter().enumerate() {
        if pixel.a() > 0 {
            min.x = min.x.min((i % 16) as f32);
            min.y = min.y.min((i / 16) as f32);
            max.x = max.x.max((i % 16 + 1) as f32);
            max.y = max.y.max((i / 16 + 1) as f32);
        }
    }
    assert!((egui::Rect::from_min_max(min, max).center() - egui::pos2(8.0, 8.0)).length() <= 1.0);
    for mode in ["light", "dark"] {
        let look = crate::appearance::fixture(mode, 1.0);
        let tree = scene::resolve(
            &scene::parse(include_str!("../../../../share/scenes/toast/scene.mix")).unwrap(),
        )
        .unwrap();
        for state in [
            InteractionState::Resting,
            InteractionState::Hovered,
            InteractionState::Pressed,
        ] {
            let pair = &look
                .theme
                .design()
                .tables()
                .button
                .cell(button_key(&tree.nodes["t_close"], state))
                .pair;
            assert!(
                design::contrast_ratio(pair.surface, pair.foreground) >= 3.0,
                "{mode} {state:?}"
            );
        }
    }
    for lines in [1, 2, 3] {
        let body = ["one", "two", "three"][..lines].join("\n");
        let model = json!({
            "app":"Example", "summary":"Notice",
            "body":body,
            "labels":["OK","","",""], "shown":[true,false,false,false]
        });
        let original = include_str!("../../../../share/scenes/toast/scene.mix");
        let old_model = original.lines().find(|s| s.starts_with("model: ")).unwrap();
        let source = original.replace(old_model, &format!("model: {model}"));
        let padding = toolkit::Theme::embedded().style().space_md as f32;
        // The shared line boxes, gaps and collection insets.
        let height = 2 * padding as usize + 24 + 6 + 20 + 6 + 18 * lines + 6 + 24;
        let rt = runtime(&source, (360, height as u32));
        let action = rect_of(&rt, "t_actions");
        assert!(
            (height as f32 - action.bottom() - padding).abs() <= 1.0,
            "lines={lines} height={height} action={action:?}"
        );
        let close = rect_of(&rt, "t_close");
        assert_eq!(close.size(), egui::vec2(24.0, 24.0));
        assert_eq!(rect_of(&rt, "head").center().y, close.center().y);
    }
}

#[test]
fn wrapped_text_bounds_lines_and_grows_nested_parents() {
    for axis in ["row", "column"] {
        for fill in [false, true] {
            let source = format!(
                "---\nscene: 1\nname: wrap\ncitizen: test\n---\n```mix\nroot: {{widget: \"row\", children: [\"outer\"]}}\nouter: {{widget: \"column\", children: [\"inner\", \"button\"]}}\ninner: {{widget: \"{axis}\", children: [\"title\"]}}\ntitle: {{widget: \"text\", text: \"{}\", size: 14, wrap: true, max_lines: 3, fill: {fill}}}\nbutton: {{widget: \"button\", label: \"Got it\"}}\n```",
                "Wide title ".repeat(30)
            );
            let rt = runtime(&source, (180, 300));
            let title = rect_of(&rt, "title");
            assert!(title.width() <= 180.0, "{axis}/{fill}: {title:?}");
            assert!(
                (title.height() - 50.4).abs() < 1.0,
                "{axis}/{fill}: {title:?}"
            );
            assert!(rect_of(&rt, "inner").height() >= title.height());
            assert!(rect_of(&rt, "button").top() >= title.bottom());
            assert!(rect_of(&rt, "outer").width() <= 180.0);
        }
    }
    let measure = |s: &str| s.chars().count() as f32 * 10.0;
    let lines = flex::wrap_text("one two three four five six", 70.0, 2, &measure);
    assert_eq!(lines.len(), 2);
    assert!(lines[1].ends_with('…'));
    assert!(lines.iter().all(|line| measure(line) <= 70.0));
    assert_eq!(flex::wrap_text("short", 70.0, 3, &measure), ["short"]);
    assert!(
        flex::wrap_text(&"W".repeat(120), 70.0, 3, &measure)
            .iter()
            .all(|line| measure(line) <= 70.0)
    );
}

#[test]
fn long_toast_keeps_controls_visible_and_clickable() {
    for fill in [true, false] {
        let source = if fill {
            long_toast()
        } else {
            long_toast().replace("\"fill\":true,\"size\":14", "\"size\":14")
        };
        let mut rt = runtime(&source, (360, 132));
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 132.0));
        for id in [
            "card",
            "head",
            "t_sum",
            "t_app",
            "t_actions",
            "t_close",
            "b0",
        ] {
            let rect = rect_of(&rt, id);
            assert!(bounds.contains_rect(rect), "{id}: {rect:?}");
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        rt.set_message_handler(move |message: &SceneMessage| {
            if let Some((_, handler, _)) = event_of(message) {
                sink.lock().unwrap().push(handler.to_owned());
            }
        });
        // The card itself is a target too, and its controls keep their clicks.
        for id in ["t_close", "b0", "t_sum", "t_app"] {
            let at = rect_of(&rt, id).center();
            rt.queue_input(Input::PointerMoved { x: at.x, y: at.y });
            rt.tick();
            for pressed in [true, false] {
                rt.queue_input(Input::Button {
                    code: 0x110,
                    pressed,
                });
                rt.tick();
            }
        }
        assert_eq!(
            *seen.lock().unwrap(),
            ["toast.dismiss", "toast.press0", "toast.open", "toast.open"]
        );
    }
}

#[test]
fn notification_card_buttons_fit_and_keep_their_item_routes() {
    let row = json!({"id":"42", "cells":["App", "Question", "Long body with paragraphs.\n".repeat(30)],
        "shown":[true,true,true,true], "labels":["First","Second","Third","Confirm: Fourth"],
        "question":true, "history":false});
    let source = include_str!("../../../../share/scenes/notes/scene.mix")
        .replace("\"empty\":true", "\"empty\":false")
        .replace("\"rows\":[]", &format!("\"rows\":[{row}]"));
    for width in [260, 380] {
        let mut rt = runtime(&source, (width, 700));
        let card = row_of(&rt, "n_list", "42");
        for id in [
            "n_body",
            "n_button0",
            "n_button1",
            "n_button2",
            "n_button3",
            "n_dismiss",
        ] {
            let rect = text_in_row(&rt, "n_list", "42", id);
            assert!(
                card.contains_rect(rect),
                "{width}: {id} {rect:?} outside {card:?}"
            );
            assert!(rect.is_positive(), "{id}: {rect:?}");
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        rt.set_message_handler(move |message: &SceneMessage| {
            if let Some((_, handler, body)) = event_of(message) {
                sink.lock().unwrap().push((handler.to_owned(), body));
            }
        });
        for (id, handler) in [
            ("n_button0", "notes.press0"),
            ("n_button1", "notes.press1"),
            ("n_button2", "notes.press2"),
            ("n_button3", "notes.press3"),
            ("n_dismiss", "note_close"),
            ("n_body", "note_body"),
        ] {
            let at = text_in_row(&rt, "n_list", "42", id).center();
            rt.queue_input(Input::PointerMoved { x: at.x, y: at.y });
            rt.tick();
            for pressed in [true, false] {
                rt.queue_input(Input::Button {
                    code: 0x110,
                    pressed,
                });
                rt.tick();
            }
            let events = seen.lock().unwrap();
            let event = events.last().expect("click routed");
            assert_eq!(event.0, handler);
            assert_eq!(event.1["item"]["id"], "42");
        }
        assert_eq!(seen.lock().unwrap().len(), 6);
    }
}

#[test]
#[ignore = "offscreen snapshot requires a wgpu adapter; layout and pointer tests run headless"]
fn long_toast_offscreen() {
    let mut scene = SceneUi::new(content(&long_toast(), None, false));
    let mut setup = false;
    let mut harness = egui_kittest::Harness::builder()
        .with_size(egui::vec2(360.0, 132.0))
        .wgpu()
        .build_ui(move |ui| {
            if !setup {
                scene.setup(ui.ctx());
                setup = true;
                ui.ctx().request_repaint();
                return;
            }
            scene.show(ui, &mut Vec::new());
            for (id, size, bold) in [("t_sum", 14.0, true), ("t_app", 11.0, false)] {
                let text = paint::elide_end(
                    ui,
                    &"W".repeat(120),
                    &paint::font(size, false, bold),
                    scene.layout.nodes[id].width(),
                );
                assert!(text.ends_with('…'), "{id}: {text}");
            }
        });
    harness.run();
    let image = harness.render().unwrap();
    if let Some(path) = std::env::var_os("TOAST_SNAPSHOT") {
        image.save(path).unwrap();
    }
}

#[test]
#[ignore = "offscreen snapshot requires a wgpu adapter; layout and pointer tests run headless"]
fn guarded_toast_offscreen() {
    let source = long_toast().replace(
        "\"body\":\"\"",
        "\"body\":\"First body line\\nSecond body line\\nThird body line\"",
    );
    let mut scene = SceneUi::new(content(&source, None, false));
    let mut setup = false;
    let mut harness = egui_kittest::Harness::builder()
        .with_size(egui::vec2(360.0, 154.0))
        .wgpu()
        .build_ui(move |ui| {
            if !setup {
                scene.setup(ui.ctx());
                setup = true;
                ui.ctx().request_repaint();
                return;
            }
            scene.show(ui, &mut Vec::new());
        });
    harness.run();
    let image = harness.render().unwrap();
    if let Some(path) = std::env::var_os("TOAST_GUARD_SNAPSHOT") {
        image.save(path).unwrap();
    }
}

#[test]
fn fitting_and_empty_elided_text_are_unchanged() {
    let mut harness = egui_kittest::Harness::builder().build_ui(|ui| {
        let font = paint::font(14.0, false, false);
        assert_eq!(paint::elide_end(ui, "short", &font, 220.0), "short");
        assert_eq!(paint::elide_end(ui, "", &font, 0.0), "");
        let long = paint::elide_end(ui, &"W".repeat(120), &font, 220.0);
        assert!(long.ends_with('…'));
        let width = ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(long, font, egui::Color32::WHITE)
                .size()
                .x
        });
        assert!(width <= 220.0);
    });
    harness.run();
}

#[test]
fn crowded_button_and_icon_columns_keep_their_content_minimums() {
    let source = "---\nscene: 1\nname: crowd\ncitizen: test\n---\n```mix\nroot: {widget: \"row\", children: [\"a\", \"b\"]}\na: {widget: \"column\", children: [\"button\"]}\nb: {widget: \"column\", children: [\"icon\"]}\nbutton: {widget: \"button\", label: \"A long button\"}\nicon: {widget: \"image\", src: \"\", w: 32, h: 32}\n```";
    let rt = runtime(source, (60, 100));
    assert!(rect_of(&rt, "icon").left() >= rect_of(&rt, "button").right());
    assert!(rect_of(&rt, "a").width() >= rect_of(&rt, "button").width());
}

#[test]
fn toast_app_respects_its_explicit_cap_and_parent_width() {
    for width in [180, 360, 800] {
        let rt = runtime(&long_toast(), (width, 154));
        let app = rect_of(&rt, "t_app");
        assert!(app.width() <= 220.0, "{width}: {app:?}");
        assert!(app.right() <= width as f32, "{width}: {app:?}");
    }
}

#[test]
fn mono_wrapping_uses_the_same_line_pitch_as_paint() {
    let source = "---\nscene: 1\nname: mono\ncitizen: test\n---\n```mix\nroot: {widget: \"column\", children: [\"title\"]}\ntitle: {widget: \"text\", mono: true, wrap: true, max_lines: 3, text: \"one two three four five six seven eight nine ten\"}\n```";
    let rt = runtime(source, (60, 300));
    let styles = rt.program.text_styles();
    assert!((rect_of(&rt, "title").height() - 3.0 * styles.line(true, 13.0)).abs() < 1.0);
}

fn launcher_fixture() -> String {
    include_str!("../../../../share/scenes/launcher/scene.mix").replace(
        "\"rows\":[]",
        &format!(
            "\"rows\":[{{\"id\":\"example.desktop\",\"cells\":[\"{}\",\"Text editor\",\"\"]}}]",
            "Example application ".repeat(12)
        ),
    )
}

#[test]
fn desktop_card_panels_share_spacing_and_lay_out_in_the_inset_viewport() {
    let launcher_rows = ["first", "second"].map(|id| {
        json!({
            "id": id, "open": false, "remove": false, "tip": "", "update": "",
            "cells": [id, "Application", "", "", "craft", "panel.foreground", "",
                      "panel.raised", "", ""],
        })
    });
    let notes_rows = ["first", "second"].map(|id| {
        json!({
            "id": id, "cells": ["App", id, "Message"],
            "shown": [false, false, false, false], "labels": ["", "", "", ""],
        })
    });
    let viewport = egui::Rect::from_min_max(egui::pos2(1.0, 24.0), egui::pos2(400.0, 195.0));
    for (source, rows, list, scroll, header, header_children) in [
        (
            include_str!("../../../../share/scenes/launcher/scene.mix"),
            json!(launcher_rows),
            "list",
            "list_box",
            "head",
            ["head_t", "head_n"],
        ),
        (
            include_str!("../../../../share/scenes/notes/scene.mix"),
            json!(notes_rows),
            "n_list",
            "root",
            "nh",
            ["nh_t", "nh_clear"],
        ),
    ] {
        let source = source
            .replace("\"empty\":true", "\"empty\":false")
            .replace("\"rows\":[]", &format!("\"rows\":{rows}"));
        let mut scene = SceneUi::new(content(&source, None, false));
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        ctx.run_ui(Default::default(), |ui| {
            let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(viewport));
            inner.set_clip_rect(viewport);
            scene.show(&mut inner, &mut Vec::new());
        })
        .drop_without_applying_deltas();

        let inset = 16.0;
        let heading = scene.layout.nodes[header];
        assert_eq!(heading.top(), viewport.top() + inset);
        assert_eq!(heading.left(), viewport.left() + inset);
        for id in header_children {
            assert!(viewport.contains_rect(scene.layout.nodes[id]), "{id}");
        }
        let first = scene.layout.instances[list]["first"];
        let second = scene.layout.instances[list]["second"];
        let area = &scene.layout.lists[scroll];
        let style = toolkit::style::scroll_style(&scene.theme().style());
        assert!(area.max_scroll() > 0.0);
        assert_eq!(first.left(), viewport.left() + inset);
        assert_eq!(second.top() - first.bottom(), 6.0);
        assert_eq!(area.viewport.right() - first.right(), inset);
        assert_eq!(
            area.rect.right() - area.viewport.right(),
            style.allocated_width()
        );
        assert_eq!(area.rect.right(), viewport.right());
    }
}

fn editor_fixture() -> String {
    include_str!("../../../../share/scenes/editor/scene.mix").replace(
        "\"templates\":[]",
        &format!("\"templates\":[{{\"id\":\"example\",\"background\":\"#00000000\",\"cells\":[\"{}\",\"A template description\",\"bottom\",\"Installed\"]}}]", "Example template ".repeat(12)),
    )
}

#[test]
fn panel_lists_fit_body_and_caption_text_at_large_sizes() {
    let mut launcher = scene::parse(&launcher_fixture()).unwrap();
    launcher.model.as_mut().unwrap()["rows"][0]["cells"][0] = json!("Example app");
    let mut volume =
        scene::parse(include_str!("../../../../share/scenes/volume/scene.mix")).unwrap();
    let model = volume.model.as_mut().unwrap();
    model["has_streams"] = json!(true);
    model["streams"] = json!([{"id":"one","name":"Music","sub":"Playing","level_text":"90%"}]);
    let mut network =
        scene::parse(include_str!("../../../../share/scenes/network/scene.mix")).unwrap();
    let model = network.model.as_mut().unwrap();
    model["empty"] = json!(false);
    model["rows"] = json!([{"id":"one","display_name":"Ethernet","sub":"Connected","address_lines":[],"has_detail":false,"editable":false}]);
    for (doc, list, row, primary, detail) in [
        (
            launcher,
            "list",
            "example.desktop",
            "Example app",
            "Text editor",
        ),
        (volume, "v_streams", "one", "Music", "Playing"),
        (network, "n_list", "one", "Ethernet", "Connected"),
    ] {
        let tree = scene::resolve(&doc).unwrap();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        let content = Arc::new(Content {
            tree,
            lists,
            revision: 1,
            frame: None,
            dialog: false,
        });
        for scale in [1.0, 1.5, 2.0] {
            let look = crate::appearance::body_size_fixture(scale);
            let body = look.length_style.body_size as f32;
            let caption = look.length_style.text_caption as f32 * scale as f32;
            let mut view = SceneUi::with_look(content.clone(), look);
            let text = bar_frame(
                &mut view,
                egui::vec2(440., 700.),
                &mut readback::Readback::default(),
            );
            let rect = view.layout.instances[list][row];
            for (label, size) in [(primary, body), (detail, caption)] {
                let (_, actual, ink) = text.iter().find(|(text, ..)| text == label).unwrap();
                assert!((*actual - size).abs() < 0.01, "{label}: {actual} != {size}");
                assert!(
                    rect.expand(0.5).contains_rect(*ink),
                    "{scale}× {label}: {ink:?} outside {rect:?}"
                );
            }
        }
    }
}

#[test]
fn shipped_launcher_and_editor_keep_long_list_text_inside_their_rows() {
    for (source, size, list, item, title) in [
        (
            launcher_fixture(),
            (440, 700),
            "list",
            "example.desktop",
            "app_name",
        ),
        (
            editor_fixture(),
            (880, 620),
            "templates",
            "example",
            "tpl_row_title",
        ),
    ] {
        let rt = runtime(&source, size);
        let row = row_of(&rt, list, item);
        let text = text_in_row(&rt, list, item, title);
        assert!(row.contains_rect(text), "{title}: {text:?} outside {row:?}");
        assert!(row.right() <= size.0 as f32, "{list}: {row:?}");
    }
}

#[test]
#[ignore = "offscreen snapshot requires a wgpu adapter; scene layout assertions run headless"]
fn launcher_and_editor_offscreen() {
    for (source, size, variable) in [
        (
            launcher_fixture(),
            egui::vec2(440.0, 700.0),
            "LAUNCHER_SNAPSHOT",
        ),
        (
            editor_fixture(),
            egui::vec2(880.0, 620.0),
            "EDITOR_SNAPSHOT",
        ),
    ] {
        let mut scene = SceneUi::new(content(&source, None, false));
        let mut setup = false;
        let mut harness = egui_kittest::Harness::builder()
            .with_size(size)
            .wgpu()
            .build_ui(move |ui| {
                if !setup {
                    scene.setup(ui.ctx());
                    setup = true;
                    ui.ctx().request_repaint();
                    return;
                }
                scene.show(ui, &mut Vec::new());
            });
        harness.run();
        let image = harness.render().unwrap();
        if let Some(path) = std::env::var_os(variable) {
            image.save(path).unwrap();
        }
    }
}

#[test]
#[ignore = "offscreen snapshot requires a wgpu adapter; crowded panel assertions run headless"]
fn crowded_panel_offscreen() {
    let mut scene = SceneUi::new(content(
        include_str!("../../tests/fixtures/panel-render.scene.mix"),
        None,
        false,
    ));
    let mut setup = false;
    let mut harness = egui_kittest::Harness::builder()
        .with_size(egui::vec2(450.0, 52.0))
        .wgpu()
        .build_ui(move |ui| {
            if !setup {
                scene.setup(ui.ctx());
                setup = true;
                ui.ctx().request_repaint();
                return;
            }
            scene.show(ui, &mut Vec::new());
        });
    harness.run();
    let image = harness.render().unwrap();
    if let Some(path) = std::env::var_os("PANEL_SNAPSHOT") {
        image.save(path).unwrap();
    }
}

/// The placed text node `id` inside list `list`'s row `item`.
fn text_in_row(rt: &UiRuntime<SceneUi>, list: &str, item: &str, id: &str) -> egui::Rect {
    rt.program
        .layout()
        .placed
        .iter()
        .find(|placed| {
            placed.id == id
                && placed.source
                    == flex::Source::Row {
                        list: list.into(),
                        item: item.into(),
                    }
        })
        .map(|placed| placed.rect)
        .unwrap_or_else(|| panic!("{list}/{item}/{id} not drawn"))
}

#[test]
fn theme_switch_same_stroke_refreshes_all_open_scenes() {
    // A theme selection changes the winning file without changing scene content.
    // Use a local link instead of mutating process-wide XDG settings in tests.
    let root = tempfile::tempdir().unwrap();
    let selected = root.path().join("selected.svg");
    let first = root.path().join("first.svg");
    let second = root.path().join("second.svg");
    for (path, colour) in [(&first, "red"), (&second, "blue")] {
        std::fs::write(path, format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><rect width="20" height="20" fill="{colour}"/></svg>"#)).unwrap();
    }
    std::os::unix::fs::symlink(&first, &selected).unwrap();
    let source = format!(
        "---\nscene: 1\nname: theme\ncitizen: test\n---\n```mix\nroot: {{widget: \"image\", src: {}, w: 20, h: 20}}\n```\n",
        serde_json::to_string(&selected).unwrap()
    );
    let mut scenes: Vec<_> = (0..2)
        .map(|_| SceneUi::new(content(&source, None, true)))
        .collect();
    let look = crate::appearance::fixture("light", 1.0);
    for scene in &mut scenes {
        scene.apply_appearance(look.clone());
    }
    std::fs::remove_file(&selected).unwrap();
    std::os::unix::fs::symlink(&second, &selected).unwrap();
    for scene in &mut scenes {
        scene.apply_appearance(look.clone());
        let crate::images::Asset::Svg(svg) = &scene.images[&crate::images::key("root", None)]
        else {
            panic!("SVG")
        };
        assert!(String::from_utf8_lossy(&svg.bytes).contains("blue"));
    }
}

#[test]
fn shipped_panel_uploads_resolved_icon_stroke_at_fractional_output_scale() {
    use crate::images::{Asset, key};
    use egui::{Rect, vec2};
    let source = include_str!("../../../../share/scenes/panel/scene.mix");
    let icons = [
        ("st_notes_i", toolkit::Icon::Bell),
        ("st_net_i", toolkit::Icon::EthernetPort),
        ("st_settings_i", toolkit::Icon::Settings),
    ];
    for stroke in [None, Some(2.5)] {
        let mut desktop = settings::Desktop::default();
        desktop.appearance.scheme = "crimson".into();
        desktop.appearance.mode = "dark".into();
        desktop.appearance.icon_stroke = stroke;
        let look =
            Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap());
        let resolved = toolkit::icons::stroke_width(&look.theme);
        assert_eq!(resolved, stroke.unwrap_or(1.5) as f32);
        let mut document = scene::parse(source).unwrap();
        let model = document.model.as_mut().unwrap();
        model["network"]["icon"] = json!("icon:ethernet-port");
        model["tray_empty"] = json!(false);
        model["tray"] = json!([{"id":"bell", "cells":[], "has_icon":true, "icon":"icon:bell"}]);
        let tree = scene::resolve(&document).unwrap();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        let mut scene = SceneUi::with_look(
            Arc::new(Content {
                tree,
                lists,
                revision: 1,
                frame: None,
                dialog: false,
            }),
            look,
        );
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(2.5);
        scene.setup(&ctx);
        let mut uploaded = BTreeMap::new();
        for _ in 0..2 {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1536.0, 52.0))),
                    ..Default::default()
                },
                |ui| scene.show(ui, &mut Vec::new()),
            );
            assert_eq!(ctx.pixels_per_point(), 2.5);
            for (id, deltas) in &output.textures_delta.set {
                for delta in deltas {
                    let egui::ImageData::Color(image) = &delta.image;
                    uploaded.insert(*id, image.clone());
                }
            }
            output.textures_delta.clear();
        }
        for (id, icon) in icons
            .into_iter()
            .chain([("tray_icon", toolkit::Icon::Bell)])
        {
            let placed = scene.layout.placed.iter().find(|p| p.id == id).unwrap();
            assert_eq!(placed.rect.size(), vec2(24.0, 24.0), "{id}");
            let image_key = if id == "tray_icon" {
                ("tray".into(), "bell".into(), id.into())
            } else {
                key(id, None)
            };
            let Asset::Svg(svg) = &scene.images[&image_key] else {
                panic!("{id}: SVG")
            };
            assert_eq!(
                &*svg.bytes,
                toolkit::icons::source(icon, resolved).as_bytes(),
                "{id}"
            );
            let texture = &scene.textures[&(svg.id, 60, 60, 24.0_f32.to_bits())];
            let actual = &uploaded[&texture.id()];
            let reference = crate::images::Svg {
                id: 0,
                bytes: viu::icons::source_sized(icon, resolved, 24.0)
                    .into_bytes()
                    .into(),
                symbolic: true,
                catalogue: None,
            };
            assert_eq!(
                **actual,
                crate::images::rasterise(&reference, 60, 60).unwrap(),
                "{id}"
            );
            let heavy = crate::images::Svg {
                bytes: toolkit::icons::source(icon, if resolved == 1.5 { 2.0 } else { 1.5 })
                    .into_bytes()
                    .into(),
                ..reference
            };
            assert_ne!(
                **actual,
                crate::images::rasterise(&heavy, 60, 60).unwrap(),
                "{id}: wrong weight"
            );
            println!("PANEL_STROKE {id} resolved={resolved} logical=24 physical=60 scale=2.5");
        }
    }
}

#[test]
fn topbar_and_panel_upload_equal_physical_line_widths() {
    // Measure coverage perpendicular to isolated straight edges, away from
    // corners/intersections: bell's baseline (y=17), ethernet's left (x=2).
    // Alpha integration includes antialiasing instead of counting faint pixels.
    let line_width = |image: &egui::ColorImage, edge: f32| -> f32 {
        let size = image.size[0];
        let centre = edge * size as f32 / 24.0;
        let radius = (size as f32 / 12.0).ceil() as usize + 2;
        let y = centre.round() as usize;
        // The bell's centre column also intersects its clapper below the
        // baseline; sample at viewBox x=8 to isolate the straight line.
        let x = if edge == 17.0 { size / 3 } else { size / 2 };
        (y.saturating_sub(radius)..=(y + radius).min(size - 1))
            .map(|coordinate| {
                let index = if edge == 17.0 {
                    coordinate * size + x
                } else {
                    (size / 2) * size + coordinate
                };
                f32::from(image.pixels[index].a()) / 255.0
            })
            .sum()
    };
    let samples = [
        (toolkit::Icon::Bell, 17.0),
        (toolkit::Icon::EthernetPort, 2.0),
    ];
    for scale in [1.0, 1.25, 2.5] {
        for stroke in [1.5, 2.5] {
            let mut widths = Vec::new();
            // Give both scenes the same catalogue icons so we can measure
            // the same straight edges at their different authored sizes.
            for (source, side, images) in [
                (
                    include_str!("../../../../share/scenes/topbar/scene.mix"),
                    16.0,
                    [("restart", "pw_restart_i"), ("poweroff", "pw_off_i")],
                ),
                (
                    include_str!("../../../../share/scenes/panel/scene.mix"),
                    24.0,
                    [("notes", "st_notes_i"), ("network", "st_net_i")],
                ),
            ] {
                let mut desktop = settings::Desktop::default();
                desktop.appearance.icon_stroke = Some(stroke);
                let look = Arc::new(
                    crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap(),
                );
                let mut document = scene::parse(source).unwrap();
                let model = document.model.as_mut().unwrap();
                for ((role, _), (icon, _)) in images.into_iter().zip(samples) {
                    model[role]["icon"] = json!(format!("icon:{}", icon.name()));
                    model[role]["has_icon"] = json!(true);
                }
                let tree = scene::resolve(&document).unwrap();
                let lists = crate::templates::validate_templates(&tree).unwrap();
                let mut scene = SceneUi::with_look(
                    Arc::new(Content {
                        tree,
                        lists,
                        revision: 1,
                        frame: None,
                        dialog: false,
                    }),
                    look,
                );
                let ctx = egui::Context::default();
                ctx.set_pixels_per_point(scale);
                scene.setup(&ctx);
                let mut uploaded = BTreeMap::new();
                for _ in 0..2 {
                    let mut output = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(1536.0, 52.0),
                            )),
                            ..Default::default()
                        },
                        |ui| scene.show(ui, &mut Vec::new()),
                    );
                    assert_eq!(ctx.pixels_per_point(), scale);
                    for (id, deltas) in &output.textures_delta.set {
                        for delta in deltas {
                            let egui::ImageData::Color(image) = &delta.image;
                            uploaded.insert(*id, image.clone());
                        }
                    }
                    output.textures_delta.clear();
                }
                let mut measured = Vec::new();
                for ((_, id), (icon, edge)) in images.into_iter().zip(samples) {
                    let placed = scene.layout.placed.iter().find(|p| p.id == id).unwrap();
                    assert_eq!(placed.rect.size(), egui::Vec2::splat(side));
                    let crate::images::Asset::Svg(svg) =
                        &scene.images[&crate::images::key(id, None)]
                    else {
                        panic!("SVG")
                    };
                    let physical = (side * scale).ceil() as u32;
                    let texture = &scene.textures[&(svg.id, physical, physical, side.to_bits())];
                    let image = &uploaded[&texture.id()];
                    let width = line_width(image, edge);
                    assert!(width > 0.5, "must measure a painted line");
                    // Original 16 pt appearance: stroke * 16 / 24 logical px.
                    let expected = stroke as f32 * 16.0 / 24.0 * scale;
                    assert!(
                        (width - expected).abs() <= 1.0,
                        "{id} side={side} scale={scale} stroke={stroke}: {width}, expected {expected}"
                    );
                    println!(
                        "MEASURED_STROKE {id} logical={side} scale={scale} stroke={stroke} physical_width={width:.3}"
                    );
                    if scale == 2.5 && stroke == 1.5 && side == 24.0 {
                        let old = crate::images::Svg {
                            id: 0,
                            bytes: toolkit::icons::source(icon, 1.5).into_bytes().into(),
                            symbolic: true,
                            catalogue: None,
                        };
                        let old = crate::images::rasterise(&old, physical, physical).unwrap();
                        assert!(
                            line_width(&old, edge) - width > 1.0,
                            "must reject the old size-scaled stroke"
                        );
                    }
                    measured.push(width);
                }
                widths.push(measured);
            }
            for (top, panel) in widths[0].iter().zip(&widths[1]) {
                assert!(
                    (top - panel).abs() <= 1.0,
                    "scale={scale} stroke={stroke}: top={top}, panel={panel}"
                );
            }
        }
    }
}

#[test]
fn stroke_refresh_replaces_images_and_releases_old_textures_only_when_changed() {
    crate::images::with_isolated_embedded_cache(|| {
        let mut ui = SceneUi::new(content(
            "---\nscene: 1\nname: stroke\ncitizen: test\n---\n```mix\nroot: {widget: \"image\", src: \"icon:bell\", w: 20, h: 20}\n```\n",
            None,
            true,
        ));
        let id = |ui: &SceneUi| match &ui.images[&crate::images::key("root", None)] {
            crate::images::Asset::Svg(svg) => svg.id,
            _ => panic!("SVG"),
        };
        let before = id(&ui);
        let ctx = egui::Context::default();
        ui.textures.insert(
            (before, 20, 20, 20.0_f32.to_bits()),
            ctx.load_texture(
                "old",
                egui::ColorImage::new([1, 1], vec![Color32::WHITE]),
                Default::default(),
            ),
        );
        ui.apply_appearance(crate::appearance::fixture("light", 1.0));
        assert_eq!(before, id(&ui));
        assert_eq!(ui.textures.len(), 1);
        let mut desktop = settings::Desktop::default();
        desktop.appearance.icon_stroke = Some(2.5);
        let look =
            Arc::new(crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap());
        ui.apply_appearance(look.clone());
        assert_ne!(before, id(&ui));
        assert!(ui.textures.is_empty());
        let after = id(&ui);
        // A different scene can evict the shared cache's current stroke variant.
        let competing_content = ui.authored.clone();
        std::thread::spawn(move || {
            let mut other = SceneUi::new(competing_content);
            other.apply_appearance(crate::appearance::fixture("light", 1.0));
        })
        .join()
        .unwrap();
        ui.apply_appearance(look);
        assert_eq!(after, id(&ui));
    });
}

#[test]
fn appearance_keeps_content_local_edits_and_toggles_and_updates_the_page() {
    let mut ui = SceneUi::new(content(
        "---\nscene: 1\nname: settings\ncitizen: test\n---\n```mix\nroot: {widget: \"column\", children: [\"entry\", \"enabled\", \"save\"]}\nentry: {widget: \"field\", value: \"authored\"}\nenabled: {widget: \"toggle\", label: \"Enabled\", value: false}\nsave: {widget: \"button\", label: \"Save\", tone: \"primary\"}\n```\n",
        None,
        true,
    ));
    let content = Arc::clone(&ui.content);
    let route = Arc::new(Route::new(
        &content.tree,
        "entry",
        &content.tree.nodes["entry"],
    ));
    ui::UiProgram::update(
        &mut ui,
        SceneMessage::Input(
            Arc::clone(&route),
            "/root/entry".into(),
            "unsaved edit".into(),
        ),
    );
    ui::UiProgram::update(
        &mut ui,
        SceneMessage::Toggle(route, "/root/enabled".into(), true),
    );
    ui.apply_appearance(crate::appearance::fixture("light", 1.0));
    let light = ui.page();
    ui::UiProgram::update(
        &mut ui,
        SceneMessage::Appearance(crate::appearance::fixture("dark", 1.5)),
    );
    assert!(Arc::ptr_eq(&content, &ui.content));
    assert_eq!(ui.edits["/root/entry"], "unsaved edit");
    assert!(ui.toggles["/root/enabled"]);
    assert_ne!(ui.page(), light);
    assert!(
        ui.text_styles().ui.size > TEXT_SIZE,
        "text scale 1.5 applies"
    );
}

#[test]
fn panel_has_square_pager_two_clock_lines_and_full_task_hit_targets() {
    let rt = runtime(
        include_str!("../../tests/fixtures/panel-render.scene.mix"),
        (1536, 52),
    );
    for id in ["1", "2", "3", "4"] {
        let cell = row_of(&rt, "pager", id);
        assert!(
            (cell.width() - cell.height()).abs() < 0.1,
            "pager {id}: {cell:?}"
        );
        assert!((cell.height() - 40.0).abs() < 0.1, "pager {id}: {cell:?}");
    }
    let time = rect_of(&rt, "clock_time");
    let date = rect_of(&rt, "clock_date");
    assert!(
        time.height() >= 22.0 && date.height() >= 13.0,
        "clock: {time:?}, {date:?}"
    );
    assert!(
        date.top() >= time.bottom() - 0.1 && date.bottom() <= 48.0,
        "clock: {time:?}, {date:?}"
    );
    let task = row_of(&rt, "tasks", "task");
    assert!(
        task.width() >= 214.0 && task.height() >= 40.0,
        "task: {task:?}"
    );
}

/// A panel too narrow for its tasks shrinks them (their titles elide) and
/// keeps everything on the edge, instead of pushing the right end off it.
#[test]
fn a_crowded_panel_shrinks_its_tasks_and_stays_on_screen() {
    let width = 450.0;
    let rt = runtime(
        include_str!("../../tests/fixtures/panel-render.scene.mix"),
        (width as u32, 52),
    );
    let task = row_of(&rt, "tasks", "task");
    assert!(task.width() < 214.0, "the task gave way: {task:?}");
    // Every drawn rectangle, the task cells and their contents included.
    for placed in &rt.program.layout().placed {
        assert!(
            placed.rect.right() <= width + 0.5,
            "{} runs off the edge: {:?}",
            placed.key,
            placed.rect
        );
    }
    assert_eq!(
        rect_of(&rt, "clock").right(),
        width - 4.0,
        "clock ends at the padding"
    );
}

/// Crowding never shrinks a cell below its instance's floor: square
/// fixed-height cells and equal width bounds keep their width, and cells
/// never overlap.
#[test]
fn crowded_horizontal_cells_keep_their_floors_and_never_overlap() {
    let source = |template: &str| {
        format!(
            "---\nscene: 1\nname: crowd\ncitizen: c\n---\n```mix\nroot: {{widget: \"row\", children: [\"list\"]}}\nlist: {{widget: \"list\", flow: \"horizontal\", row: \"cell\", row_height: 30, gap: 4, rows: [{{id: \"a\", cells: [\"1\"]}}, {{id: \"b\", cells: [\"2\"]}}, {{id: \"c\", cells: [\"3\"]}}, {{id: \"d\", cells: [\"4\"]}}]}}\ncell: {template}\nlabel: {{widget: \"text\", text: \"{{0}}\"}}\n```\n"
        )
    };
    for (template, floor) in [
        (
            "{widget: \"row\", height: 30, justify: \"center\", padding: 8, children: [\"label\"]}",
            30.0,
        ),
        (
            "{widget: \"row\", min_width: 60, max_width: 60, children: [\"label\"]}",
            60.0,
        ),
    ] {
        let rt = runtime(&source(template), (80, 40));
        let mut cells: Vec<egui::Rect> = ["a", "b", "c", "d"]
            .iter()
            .map(|id| row_of(&rt, "list", id))
            .collect();
        cells.sort_by(|x, y| x.left().total_cmp(&y.left()));
        for cell in &cells {
            assert!(cell.width() >= floor - 0.5, "{template}: {cell:?}");
        }
        for pair in cells.windows(2) {
            assert!(
                pair[1].left() >= pair[0].right() - 0.5,
                "{template}: overlap {pair:?}"
            );
        }
    }
    // A square floor above the row's maximum is held to the maximum,
    // crowded or not.
    let bounded =
        "{widget: \"row\", height: 30, justify: \"center\", max_width: 20, children: [\"label\"]}";
    for surface in [80, 400] {
        let rt = runtime(&source(bounded), (surface, 40));
        for id in ["a", "b", "c", "d"] {
            let cell = row_of(&rt, "list", id);
            assert!(cell.width() <= 20.5, "{surface}: {id} {cell:?}");
        }
    }
}

#[test]
fn wrapping_list_keeps_tile_floors_and_gaps_on_both_axes() {
    let source = "---\nscene: 1\nname: wrap\ncitizen: c\n---\n```mix\nroot: {widget: \"column\", children: [\"tiles\"]}\ntiles: {widget: \"list\", flow: \"wrap\", scroll: false, fill: true, gap: 8, row: \"tile\", row_height: 30, rows: [{id: \"a\", cells: []}, {id: \"b\", cells: []}, {id: \"c\", cells: []}, {id: \"d\", cells: []}]}\ntile: {widget: \"image\", src: \"icon:copy\", w: 30, h: 30}\n```\n";
    let narrow = runtime(source, (80, 200));
    let wide = runtime(source, (200, 200));
    let a = row_of(&narrow, "tiles", "a");
    let b = row_of(&narrow, "tiles", "b");
    let c = row_of(&narrow, "tiles", "c");
    assert_eq!(a.size(), egui::vec2(30., 30.));
    assert_eq!(b.left() - a.right(), 8.);
    assert_eq!(c.top() - a.bottom(), 8.);
    for id in ["a", "b", "c", "d"] {
        assert!(row_of(&narrow, "tiles", id).right() <= 80.);
        assert_eq!(
            row_of(&wide, "tiles", id).top(),
            row_of(&wide, "tiles", "a").top()
        );
    }
}

/// `shrink`, `basis` and `align_self` act as their flexbox names say.
#[test]
fn shrink_basis_and_align_self_follow_flexbox() {
    let source = "---\nscene: 1\nname: items\ncitizen: c\n---\n```mix\nroot: {widget: \"row\", height: 40, children: [\"keep\", \"give\", \"low\"]}\nkeep: {widget: \"column\", basis: 80, shrink: 0, min_width: 0, children: []}\ngive: {widget: \"column\", basis: 80, min_width: 0, children: []}\nlow: {widget: \"column\", min_width: 10, max_width: 10, min_height: 10, max_height: 10, align_self: \"end\", children: []}\n```\n";
    let rt = runtime(source, (120, 40));
    assert_eq!(
        rect_of(&rt, "keep").width(),
        80.0,
        "shrink 0 keeps its basis"
    );
    assert!(rect_of(&rt, "give").width() < 80.0, "the other gives way");
    assert_eq!(rect_of(&rt, "low").bottom(), 40.0, "align_self end");
}

#[test]
fn panel_pager_digits_sit_at_the_centre_of_their_hit_targets() {
    let rt = runtime(
        include_str!("../../tests/fixtures/panel-render.scene.mix"),
        (1536, 52),
    );
    let template = rt.program.content.tree.nodes["pager"]
        .ports
        .get("row")
        .and_then(serde_json::Value::as_str)
        .unwrap()
        .to_owned();
    for id in ["1", "2", "3", "4"] {
        let cell = row_of(&rt, "pager", id);
        // The digit: the row instance's text node.
        let instance = &rt.program.content.lists["pager"].instances[id];
        let text_id = instance
            .iter()
            .find(|(_, node)| node.family == "text")
            .map(|(id, _)| id.clone())
            .unwrap_or_else(|| panic!("pager row {id} ({template}) has no text"));
        let digit = text_in_row(&rt, "pager", id, &text_id);
        assert!(
            (digit.center().x - cell.center().x).abs() < 0.6,
            "pager {id}: digit={digit:?}, cell={cell:?}"
        );
        assert!(
            (digit.center().y - cell.center().y).abs() < 0.6,
            "pager {id}: digit={digit:?}, cell={cell:?}"
        );
        assert!(digit.left() >= cell.left() - 0.1 && digit.right() <= cell.right() + 0.1);
    }
}

#[test]
fn bounded_centred_groups_keep_their_gaps_and_centre_their_content() {
    let source = "---\nscene: 1\nname: centred\ncitizen: test\nwindow: {\"kind\":\"edge\",\"edge\":\"bottom\",\"h\":220}\n---\n```mix\nroot: {widget: \"column\", fill: true, children: [\"r\", \"c\"]}\nr: {widget: \"row\", height: 30, min_width: 60, max_width: 80, padding: 4, gap: 6, justify: \"center\", align: \"center\", children: [\"a\", \"b\"]}\nc: {widget: \"column\", min_width: 60, max_width: 60, min_height: 60, max_height: 80, padding: 4, gap: 6, justify: \"center\", align: \"center\", children: [\"cc\", \"dd\"]}\na: {widget: \"text\", text: \"1\", size: 10}\nb: {widget: \"text\", text: \"2\", size: 10}\ncc: {widget: \"text\", text: \"1\", size: 10}\ndd: {widget: \"text\", text: \"2\", size: 10}\n```\n";
    for width in [120, 200] {
        let rt = runtime(source, (width, 220));
        let row = rect_of(&rt, "r");
        let column = rect_of(&rt, "c");
        let [a, b, c, d] = ["a", "b", "cc", "dd"].map(|id| rect_of(&rt, id));
        assert!(
            ((a.left() + b.right()) / 2.0 - row.center().x).abs() < 0.1,
            "row={row:?}, a={a:?}, b={b:?}"
        );
        assert!(
            ((c.top() + d.bottom()) / 2.0 - column.center().y).abs() < 0.1,
            "column={column:?}, c={c:?}, d={d:?}"
        );
        assert!((b.left() - a.right() - 6.0).abs() < 0.1);
        assert!((d.top() - c.bottom() - 6.0).abs() < 0.1);
        // min_width holds against the short content; min = max fixes the column.
        // Flexbox (taffy, as Quoin): a fit-content row inside its bounds.
        assert!(
            row.width() >= 60.0 - 0.1 && row.width() <= 80.0 + 0.1,
            "row={row:?}"
        );
        assert!(
            (column.width() - 60.0).abs() < 0.1 && (column.height() - 60.0).abs() < 0.1,
            "column={column:?}"
        );
        assert!(a.left() >= row.left() && b.right() <= row.right());
    }
}

#[test]
fn autofocus_targets_the_field_and_typing_emits_filter() {
    let source = include_str!("../../../../share/scenes/launcher/scene.mix");
    let mut rt = runtime(source, (360, 600));
    assert_eq!(autofocus(&rt.program.content.tree), Some("search"));
    let ctx = rt.context().clone();
    assert!(rt.program.focus_field(&ctx, "search"));
    assert!(!rt.program.focus_field(&ctx, "missing"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    rt.set_message_handler(move |message: &SceneMessage| {
        if let Some((_, handler, body)) = event_of(message) {
            sink.lock().unwrap().push((handler.to_owned(), body));
        }
    });
    rt.tick();
    rt.queue_input(Input::Focused(true));
    rt.queue_input(key(41, 0x0066, Some("f"), true, false));
    rt.queue_input(key(41, 0x0066, Some("f"), false, false));
    for _ in 0..3 {
        rt.tick();
    }
    let seen = seen.lock().unwrap();
    assert!(
        seen.iter()
            .any(|(handler, body)| handler == "filter" && body["value"] == json!("f")),
        "{seen:?}"
    );
}

#[test]
fn calendar_today_and_launcher_search_paint_their_control_faces() {
    let calendar = include_str!("../../../../share/scenes/calendar/scene.mix");
    let mut scene = SceneUi::new(content(calendar, None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    let frame = edge_pass(&mut scene, &ctx, 800.0, vec![]);
    let today = scene.layout.nodes["cal_today"];
    assert!(
        frame
            .shapes
            .iter()
            .any(|s| matches!(&s.shape, egui::Shape::Rect(r)
        if r.rect.contains(today.center()) && (r.rect.size() - today.size()).length() <= 1.0
            && r.corner_radius.nw > 0 && r.fill != Color32::TRANSPARENT))
    );
    frame.drop_without_applying_deltas();

    let launcher = include_str!("../../../../share/scenes/launcher/scene.mix");
    let mut scene = SceneUi::new(content(launcher, None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    ctx.global_style_mut(|style| style.animation_time = 0.0);
    let frame = edge_pass(&mut scene, &ctx, 800.0, vec![]);
    let search = scene.layout.nodes["search"];
    let well = toolkit::chrome::Chrome::of(&ctx).palette.well();
    let fills: Vec<_> = frame
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.rect.contains(search.center()) => Some((r.rect, r.fill)),
            _ => None,
        })
        .collect();
    frame.drop_without_applying_deltas();
    assert!(
        fills
            .iter()
            .any(|(rect, fill)| rect.width() >= search.width() - 1.0 && *fill == well),
        "{search:?}, expected {well:?}, painted {fills:?}"
    );
}

/// A right click on a list row emits the list's `on_context` with the row
/// item; a left click still emits `on_click`. A row with no `on_context`
/// sends nothing on a right click.
#[test]
fn a_right_click_on_a_row_emits_the_lists_context_event_with_its_item() {
    let source = "---\nscene: 1\nname: pager\ncitizen: test\nwindow: {\"kind\":\"edge\",\"edge\":\"bottom\",\"h\":40}\n---\n```mix\nroot: {widget: \"row\", children: [\"pager\"]}\npager: {widget: \"list\", flow: \"horizontal\", rows: [{id: \"ws_1\", cells: [], index: 1}, {id: \"ws_2\", cells: [], index: 2}], row: \"ws_btn\", row_height: 30, on_click: \"ws\", on_context: \"ws_rename\"}\nws_btn: {widget: \"row\", height: 30, min_width: 30, children: [\"ws_label\"]}\nws_label: {widget: \"text\", text: \"= $item.id\"}\n```\n";
    let mut rt = runtime(source, (300, 40));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    rt.set_message_handler(move |message: &SceneMessage| {
        if let Some((_, handler, body)) = event_of(message) {
            sink.lock().unwrap().push((handler.to_owned(), body));
        }
    });
    let second = row_of(&rt, "pager", "ws_2").center();
    rt.queue_input(Input::PointerMoved {
        x: second.x,
        y: second.y,
    });
    rt.tick();
    // BTN_RIGHT (0x111), then BTN_LEFT (0x110).
    for code in [0x111, 0x110] {
        rt.queue_input(Input::Button {
            code,
            pressed: true,
        });
        rt.tick();
        rt.queue_input(Input::Button {
            code,
            pressed: false,
        });
        rt.tick();
    }
    let seen = seen.lock().unwrap();
    let context: Vec<_> = seen.iter().filter(|(h, _)| h == "ws_rename").collect();
    assert_eq!(context.len(), 1, "{seen:?}");
    assert_eq!(context[0].1["kind"], "context");
    assert_eq!(context[0].1["item"]["index"].as_f64(), Some(2.0));
    assert_eq!(context[0].1["node"], "pager");
    assert_eq!(
        seen.iter().filter(|(h, _)| h == "ws").count(),
        1,
        "the left click still clicks: {seen:?}"
    );
}

/// A button's own `on_context` answers a right click; a button without one
/// sends nothing on a right click.
#[test]
fn a_right_click_on_a_button_emits_its_context_event() {
    let source = "---\nscene: 1\nname: buttons\ncitizen: test\nwindow: {\"kind\":\"edge\",\"edge\":\"bottom\",\"h\":40}\n---\n```mix\nroot: {widget: \"row\", children: [\"a\", \"b\"]}\na: {widget: \"button\", label: \"A\", width: 80, on_click: \"a.click\", on_context: \"a.menu\"}\nb: {widget: \"button\", label: \"B\", width: 80, on_click: \"b.click\"}\n```\n";
    let mut rt = runtime(source, (300, 40));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    rt.set_message_handler(move |message: &SceneMessage| {
        if let Some((_, handler, body)) = event_of(message) {
            sink.lock().unwrap().push((handler.to_owned(), body));
        }
    });
    for id in ["a", "b"] {
        let at = rect_of(&rt, id).center();
        rt.queue_input(Input::PointerMoved { x: at.x, y: at.y });
        rt.tick();
        for pressed in [true, false] {
            rt.queue_input(Input::Button {
                code: 0x111,
                pressed,
            });
            rt.tick();
        }
    }
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.iter().map(|(h, _)| h.as_str()).collect::<Vec<_>>(),
        ["a.menu"],
        "only A has a context handler, and a right click is not a click: {seen:?}"
    );
    assert_eq!(seen[0].1["kind"], "context");
}

#[test]
fn calendar_columns_fill_the_inner_width_at_each_panel_size() {
    let source = include_str!("../../../../share/scenes/calendar/scene.mix");
    for (width, marker_size) in [(338, 32), (480, 46)] {
        let mut model: serde_json::Value = serde_json::from_str(include_str!(
            "../../../viud/tests/fixtures/scenes/calendar-leap.model.json"
        ))
        .unwrap();
        model["marker_size"] = json!(marker_size);
        let model_line = source
            .lines()
            .find(|line| line.starts_with("model: "))
            .unwrap();
        let source = source.replacen(model_line, &format!("model: {model}"), 1);
        let rt = runtime(&source, (width, 700));
        let root = rect_of(&rt, "root");
        assert_eq!(root.width(), width as f32);
        let left = root.left() + 16.0;
        let gutter = toolkit::style::scroll_style(&rt.program.theme().style()).allocated_width();
        let right = root.right() - 16.0 - gutter;
        let column_width = (right - left - 6.0 * 4.0) / 7.0;
        for col in 0..7 {
            let header = rect_of(&rt, &format!("wh_{col}"));
            let expected_left = left + col as f32 * (column_width + 4.0);
            assert!((header.left() - expected_left).abs() < 1.0, "{header:?}");
            assert!((header.width() - column_width).abs() < 1.0, "{header:?}");
            for week in 0..6 {
                let id = format!("d_{week}_{col}");
                let cell = rect_of(&rt, &id);
                let marker = rect_of(&rt, &format!("{id}_mark"));
                assert!((cell.left() - header.left()).abs() < 0.1, "{id}");
                assert!((cell.right() - header.right()).abs() < 0.1, "{id}");
                assert_eq!(cell.height(), 48.0, "{id}");
                assert!((marker.center() - cell.center()).length() < 1.0, "{id}");
                assert_eq!(marker.size(), egui::Vec2::splat(marker_size as f32), "{id}");
            }
        }
    }
}

#[test]
fn every_calendar_node_has_visible_non_zero_bounds_including_the_footer() {
    for (width, height) in [(360, 600), (380, 812), (360, 600)] {
        let rt = runtime(
            include_str!("../../tests/fixtures/calendar.scene.mix"),
            (width, height),
        );
        for id in rt.program.content.tree.nodes.keys() {
            let bounds = rect_of(&rt, id);
            assert!(
                bounds.width() > 0.0 && bounds.height() > 0.0,
                "{id}: {bounds:?} at {width}x{height}"
            );
            assert!(
                bounds.left() >= 0.0
                    && bounds.top() >= 0.0
                    && bounds.right() <= width as f32 + 0.1
                    && bounds.bottom() <= height as f32 + 0.1,
                "calendar node {id} outside viewport: {bounds:?} at {width}x{height}"
            );
        }
        let footer = rect_of(&rt, "cal_open");
        let fill = rect_of(&rt, "cal_fill");
        let last_week = rect_of(&rt, "wk_5");
        assert!(last_week.bottom() <= fill.top() + 0.1);
        assert!(fill.bottom() <= footer.top() + 0.1);
        assert!(
            (footer.bottom() - (height as f32 - 18.0)).abs() < 0.6,
            "footer must stay above the bottom padding: {footer:?}"
        );
    }
}

#[test]
fn scene_buttons_take_their_design_cell_for_every_tone_and_state() {
    let theme = embedded(true);
    let tree = scene::resolve(&scene::parse("---\nscene: 1\nname: buttons\ncitizen: c\n---\n```mix\nroot: {widget: \"row\", children: [\"plain\", \"primary\", \"danger\"]}\nplain: {widget: \"button\", label: \"P\"}\nprimary: {widget: \"button\", label: \"P\", tone: \"primary\"}\ndanger: {widget: \"button\", label: \"D\", tone: \"danger\"}\n```\n").unwrap()).unwrap();
    let tables = theme.design().tables();
    let cell = |id: &str, state| {
        tables
            .button
            .cell(button_key(&tree.nodes[id], state))
            .pair
            .surface
    };
    for state in [
        InteractionState::Resting,
        InteractionState::Hovered,
        InteractionState::Pressed,
    ] {
        assert_ne!(cell("plain", state), cell("primary", state), "{state:?}");
        assert_ne!(cell("primary", state), cell("danger", state), "{state:?}");
    }
    assert_ne!(
        cell("primary", InteractionState::Resting),
        cell("primary", InteractionState::Hovered)
    );
}

#[test]
fn scene_colours_parse_as_quoin_parses_them() {
    assert_eq!(hex("#fff"), Some(Color32::from_rgb(255, 255, 255)));
    assert_eq!(hex("#20242d"), Some(Color32::from_rgb(0x20, 0x24, 0x2d)));
    assert_eq!(
        hex("#00000080").map(|c| c.to_srgba_unmultiplied()[3]),
        Some(128)
    );
    for bad in ["", "fff", "#ff", "#gggggg", "#ffffffff0", "#ééé"] {
        assert_eq!(hex(bad), None, "{bad}");
    }
    assert_eq!(hex_of(Color32::from_rgb(0x20, 0x23, 0x26)), "#202326ff");
}

#[test]
fn events_carry_the_quoin_payload_and_only_bound_handlers_fire() {
    let tree = scene::resolve(&scene::parse(scene::fixtures::CONFORMANCE).unwrap()).unwrap();
    let button = Arc::new(Route::new(&tree, "button", &tree.nodes["button"]));
    let click = SceneMessage::Click(Arc::clone(&button));
    let (citizen, handler, body) = event_of(&click).unwrap();
    assert_eq!((citizen, handler), ("conformance-citizen", "go"));
    assert_eq!(
        body,
        json!({"scene":"conformance","node":"button","kind":"click"})
    );
    assert!(event_of(&SceneMessage::Toggle(button, "k".into(), true)).is_none());
    let field = Arc::new(Route::new(&tree, "field", &tree.nodes["field"]));
    let submit = SceneMessage::Submit(Arc::clone(&field), "typed".into());
    let (_, handler, body) = event_of(&submit).unwrap();
    assert_eq!((handler, body["value"].as_str()), ("submit", Some("typed")));
    let mut row = Route::new(&tree, "list", &tree.nodes["list"]);
    row.item = Some(json!({"id":"1","cells":["one"]}));
    let row_click = SceneMessage::Click(Arc::new(row));
    let (_, handler, body) = event_of(&row_click).unwrap();
    assert_eq!(handler, "select");
    assert_eq!(
        body,
        json!({"scene":"conformance","node":"list","kind":"click","item":{"id":"1","cells":["one"]}})
    );
}

#[test]
fn edges_draw_on_the_dark_panel_pair_and_dialogs_on_the_base_pair() {
    let source = scene::fixtures::CONFORMANCE;
    let edge = SceneUi::new(content(source, None, false));
    let dialog = SceneUi::new(content(source, Some(Frame { title: "t".into() }), true));
    let dark = crate::appearance::page(&embedded(false), true);
    assert_eq!(
        edge.page(),
        colour(dark.base.surface),
        "edge: the shared scheme surface"
    );
    assert_eq!(
        dialog.page(),
        colour(crate::appearance::page(&embedded(true), true).base.surface)
    );
    assert_eq!(hex(&hex_of(edge.page())), Some(edge.page()));
}

#[test]
fn escape_routes_to_the_dialog_or_the_edge() {
    for (dialog, expected) in [(true, "close"), (false, "edge")] {
        let source = scene::fixtures::CONFORMANCE;
        let mut rt =
            UiRuntime::headless(SceneUi::new(content(source, None, dialog)), (400, 300), 1.0);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        rt.set_message_handler(move |message: &SceneMessage| {
            let name = match message {
                SceneMessage::Close => "close",
                SceneMessage::EscapeEdge => "edge",
                _ => return,
            };
            sink.lock().unwrap().push(name);
        });
        rt.tick();
        rt.queue_input(key(9, 0xff1b, None, true, false));
        rt.tick();
        assert_eq!(*seen.lock().unwrap(), vec![expected], "dialog={dialog}");
    }
}

#[test]
fn escape_after_clock_click_closes_calendar_and_keeps_topbar() {
    use crate::runtime::escape_fixture::Bar;

    let mut bar = Bar::new(edges::PanelInput::Pin);
    bar.click_clock();
    assert_eq!(bar.snapshot("right").target_fraction, 1.0);
    let before = bar.snapshot("top");
    assert_eq!(bar.escape(), vec![close_calendar()]);
    bar.calendar_hold(false);
    assert_eq!(bar.snapshot("right").target_fraction, 0.0);
    assert!(bar.escape().is_empty());
    assert_eq!(bar.snapshot("top"), before);
}

fn close_calendar() -> (String, String, serde_json::Value) {
    close_scene("calendar")
}

fn close_scene(name: &str) -> (String, String, serde_json::Value) {
    (
        crate::dev_loop::scenes_service(),
        "scenes.close".into(),
        json!({"name":name}),
    )
}

#[test]
fn escape_closes_the_bars_context_menu_before_its_held_popup() {
    use crate::runtime::escape_fixture::Bar;

    let mut bar = Bar::new(edges::PanelInput::Pin);
    bar.click_clock();
    bar.open_apps_menu();
    assert!(bar.menu_open());
    let before = bar.snapshot("top");
    assert!(bar.escape().is_empty());
    assert!(!bar.menu_open());
    assert_eq!(bar.snapshot("right").target_fraction, 1.0);
    assert_eq!(bar.escape(), vec![close_calendar()]);
    bar.calendar_hold(false);
    assert_eq!(bar.snapshot("right").target_fraction, 0.0);
    assert_eq!(bar.snapshot("top"), before);
}

#[test]
fn escape_on_a_bar_leaves_a_popup_on_another_output_open() {
    use crate::runtime::escape_fixture::Bar;

    let mut bar = Bar::with_calendar(edges::PanelInput::Pin, "top", "other", "right");
    bar.hold("o_test", "left", "scene-launcher", true);
    bar.hold("o_other", "right", "scene-calendar", true);
    let bar_before = bar.snapshot("top");
    let popup_before = bar.snapshot_on("other", "right");
    assert_eq!(popup_before.target_fraction, 1.0);
    // The other output's popup is newer; the bar still closes its own.
    assert_eq!(bar.escape(), vec![close_scene("launcher")]);
    bar.hold("o_test", "left", "scene-launcher", false);
    assert!(bar.escape().is_empty());
    assert_eq!(bar.snapshot("top"), bar_before);
    assert_eq!(bar.snapshot_on("other", "right"), popup_before);
}

#[test]
fn escape_on_a_side_panel_closes_the_popup_it_holds() {
    use crate::runtime::escape_fixture::Bar;
    use edges::{PanelInput, PanelMode};

    for (input, mode, shown) in [
        (PanelInput::Pin, PanelMode::Hidden, 0.0),
        (PanelInput::Dock, PanelMode::Docked, 1.0),
    ] {
        let mut panel = Bar::with_calendar(input, "right", "test", "right");
        panel.calendar_hold(true);
        assert_eq!(panel.escape(), vec![close_calendar()]);
        panel.calendar_hold(false);
        let after = panel.snapshot("right");
        assert_eq!((after.mode, after.target_fraction), (mode, shown));
    }
}

#[test]
fn escape_closes_a_popup_held_on_the_bar_and_restores_its_page() {
    use crate::runtime::escape_fixture::Bar;
    use edges::{PanelInput, PanelMode};

    for (input, mode) in [
        (PanelInput::Pin, PanelMode::Pinned),
        (PanelInput::Dock, PanelMode::Docked),
    ] {
        let mut bar = Bar::with_calendar(input, "top", "test", "top");
        assert_eq!(bar.page("top").as_deref(), Some("scene-topbar"));
        bar.hold("o_test", "top", "scene-calendar", true);
        assert_eq!(bar.page("top").as_deref(), Some("scene-calendar"));
        assert_eq!(bar.escape(), vec![close_calendar()]);
        bar.hold("o_test", "top", "scene-calendar", false);
        let after = bar.snapshot("top");
        assert_eq!(after.mode, mode);
        assert_eq!(after.target_fraction, 1.0);
        assert_eq!(bar.page("top").as_deref(), Some("scene-topbar"));
    }
}

#[test]
fn escape_on_a_bar_closes_the_most_recent_popup_on_its_output() {
    use crate::runtime::escape_fixture::Bar;

    let mut bar = Bar::new(edges::PanelInput::Pin);
    bar.hold("o_test", "left", "scene-launcher", true);
    bar.calendar_hold(true);
    // Retrying the older hold does not reopen it.
    bar.hold("o_test", "left", "scene-launcher", true);
    assert_eq!(bar.snapshot("left").target_fraction, 1.0);
    assert_eq!(bar.snapshot("right").target_fraction, 1.0);
    assert_eq!(bar.escape(), vec![close_calendar()]);
    bar.calendar_hold(false);
    assert_eq!(bar.snapshot("right").target_fraction, 0.0);
    assert_eq!(bar.snapshot("left").target_fraction, 1.0);
}

#[test]
fn escape_on_persistent_bar_with_nothing_open_does_nothing() {
    use crate::runtime::escape_fixture::Bar;
    use edges::PanelInput;

    for input in [PanelInput::Dock, PanelInput::Pin] {
        let mut bar = Bar::new(input);
        let before = bar.snapshot("top");
        assert_eq!(before.target_fraction, 1.0);
        assert!(bar.escape().is_empty());
        assert_eq!(bar.snapshot("top"), before, "{input:?}");
    }
}

#[test]
fn escape_hides_a_persistent_right_panel_without_a_hold() {
    use crate::runtime::escape_fixture::Bar;
    use edges::{PanelInput, PanelMode};

    for (input, mode) in [
        (PanelInput::Pin, PanelMode::Pinned),
        (PanelInput::Dock, PanelMode::Docked),
    ] {
        let mut panel = Bar::with_calendar(input, "right", "test", "right");
        assert_eq!(panel.snapshot("right").mode, mode);
        assert!(panel.escape().is_empty());
        let after = panel.snapshot("right");
        assert_eq!(after.mode, PanelMode::Hidden);
        assert_eq!(after.target_fraction, 0.0);
    }
}

#[test]
fn escape_hides_revealed_edge_until_the_holder_releases() {
    use crate::runtime::escape_fixture::Bar;
    use edges::PanelInput::{HolderConceal, HolderReveal};

    let mut bar = Bar::new(HolderReveal);
    assert_eq!(bar.snapshot("top").target_fraction, 1.0);
    assert!(bar.escape().is_empty());
    assert_eq!(bar.snapshot("top").target_fraction, 0.0);
    bar.top_input(HolderReveal);
    assert_eq!(bar.snapshot("top").target_fraction, 0.0);
    bar.top_input(HolderConceal);
    bar.top_input(HolderReveal);
    assert_eq!(bar.snapshot("top").target_fraction, 1.0);
}

#[test]
fn spacers_and_explicit_lengths_keep_their_sizes() {
    let rt = runtime(
        "---\nscene: 1\nname: sizes\ncitizen: c\n---\n```mix\nroot: {widget: \"row\", children: [\"fixed\", \"gap\", \"box\", \"grow\", \"tail\"]}\nfixed: {widget: \"text\", text: \"x\", width: 50}\ngap: {widget: \"spacer\", size: 12}\nbox: {widget: \"image\", src: \"\", w: 40, h: 30}\ngrow: {widget: \"spacer\"}\ntail: {widget: \"text\", text: \"end\"}\n```\n",
        (400, 100),
    );
    assert_eq!(rect_of(&rt, "fixed").width(), 50.0);
    let gap = rect_of(&rt, "gap");
    assert_eq!((gap.width(), gap.height()), (12.0, 12.0));
    let boxed = rect_of(&rt, "box");
    assert_eq!((boxed.width(), boxed.height()), (40.0, 30.0));
    assert!(
        rect_of(&rt, "grow").width() > 200.0,
        "an unsized spacer takes the rest"
    );
    assert!(
        (rect_of(&rt, "tail").right() - 400.0).abs() < 0.6,
        "pushed to the end"
    );
}

#[test]
fn autofocus_only_lands_on_a_reachable_visible_field() {
    let hidden = content(
        "---\nscene: 1\nname: lists\ncitizen: c\nwindow: {\"kind\":\"edge\",\"edge\":\"left\",\"autofocus\":\"search\"}\n---\n```mix\nroot: {widget: \"column\", children: [\"wrap\"]}\nwrap: {widget: \"column\", hidden: true, children: [\"search\"]}\nsearch: {widget: \"field\", value: \"\"}\n```\n",
        None,
        false,
    );
    assert_eq!(autofocus(&hidden.tree), None);
    let not_a_field = content(
        "---\nscene: 1\nname: lists\ncitizen: c\nwindow: {\"kind\":\"edge\",\"edge\":\"left\",\"autofocus\":\"search\"}\n---\n```mix\nroot: {widget: \"column\", children: [\"search\"]}\nsearch: {widget: \"text\", text: \"x\"}\n```\n",
        None,
        false,
    );
    assert_eq!(autofocus(&not_a_field.tree), None);
}

#[test]
fn a_list_shows_at_most_max_rows_before_it_scrolls() {
    let rows: Vec<String> = (0..12)
        .map(|i| format!("{{id: \"r{i}\", cells: [\"row {i}\"]}}"))
        .collect();
    let source = format!(
        "---\nscene: 1\nname: lists\ncitizen: c\n---\n```mix\nroot: {{widget: \"column\", children: [\"list\"]}}\nlist: {{widget: \"list\", row: \"item\", row_height: 20, max_rows: 5, rows: [{}]}}\nitem: {{widget: \"row\", children: [\"label\"]}}\nlabel: {{widget: \"text\", text: \"{{0}}\"}}\n```\n",
        rows.join(", ")
    );
    let rt = runtime(&source, (300, 600));
    let list = rect_of(&rt, "list");
    assert_eq!(list.height(), 100.0, "five rows of twenty");
    let boxed = &rt.program.layout().lists["list"];
    assert!(
        boxed.content_height >= 240.0,
        "twelve rows to scroll through: {}",
        boxed.content_height
    );
    assert_eq!(row_of(&rt, "list", "r0").height(), 20.0);
    assert!(
        row_of(&rt, "list", "r11").top() > list.bottom(),
        "past the box, until scrolled"
    );
}

#[test]
fn gallery_colours_expands_every_real_role_into_the_page_scroll() {
    use std::{sync::mpsc, time::Duration};
    use viu::runtime::{Program, Runtime};

    let document = design::parse_design_source(
        design::SourceIdentity::new("gallery-colours-test"),
        design::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    let palette = design::palette::detail_palette(
        &document,
        &design::DesignContext::default(),
        &design::geometry::Geometry::default(),
        &design::derive::FrostedGlass::default(),
        true,
    )
    .unwrap();
    let detail = palette.detail.unwrap();
    assert!(detail.roles.len() >= 28);
    let (tx, rx) = mpsc::channel();
    let mut controller = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    let completed = |controller: &Runtime| {
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let result = controller.try_completion().unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        result
    };
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/gallery");
    controller
        .load(viu::bundle::Bundle::load(&root, &[]).unwrap().program)
        .unwrap();
    completed(&controller);
    controller.event("gallery.state".into(), json!({})).unwrap();
    let mut model = completed(&controller).reply.unwrap().body;
    // Exercise the real Mix presentation policy, including duplicate ordering
    // and the many pair badges on surface, rather than synthetic one-row data.
    controller.load(Program {
        path: root.join("colours-render-probe.mix"),
        scene: "colours-test".into(), citizen: "colours-test".into(),
        source: "$c=require(\"colours.mix\")\non probe\nreply(0,json_encode($c.rows($event.args)))\nend\n".into(),
    }).unwrap();
    completed(&controller);
    controller
        .event("probe".into(), serde_json::to_value(&detail).unwrap())
        .unwrap();
    let rows = completed(&controller).reply.unwrap().body;
    assert_eq!(rows.as_array().unwrap().len(), detail.roles.len());
    let last_name = rows.as_array().unwrap().last().unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    model["values"]["motion-pages"] = json!("Colours");
    model["colours"]["rows"] = rows;
    let mut doc = scene::parse(include_str!("../../../../apps/gallery/scene.mix")).unwrap();
    doc.model = Some(model);
    let tree = scene::resolve(&doc).unwrap();
    let lists = crate::templates::validate_templates(&tree).unwrap();
    let mut native = SceneUi::new(Arc::new(Content {
        tree,
        lists,
        revision: 1,
        frame: None,
        dialog: false,
    }));
    let ctx = egui::Context::default();
    native.setup(&ctx);
    let mut painted_last = false;
    for frame in 0..5 {
        let output = ctx.run_ui(
            egui::RawInput {
                time: Some(frame as f64),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000., 900.),
                )),
                ..Default::default()
            },
            |ui| {
                native.show(ui, &mut Vec::new());
            },
        );
        let list = native
            .layout
            .lists
            .get("root")
            .expect("Gallery page must scroll");
        assert!(!native.layout.lists.contains_key("colours-list"));
        assert!(list.max_scroll() > 0.);
        let last = native.layout.placed.iter().find(|p| {
            p.id == "colours-name" && matches!(&p.source, flex::Source::Row { list, item } if list == "colours-list" && item == &last_name)
        }).expect("last real role is laid out");
        let (rect, clip) =
            last.scrolled(&native.layout, &native.scroll, native.layout.nodes["root"]);
        if frame > 1 {
            assert!(
                clip.contains_rect(rect),
                "last role must be visible after scrolling: {rect:?} in {clip:?}"
            );
            painted_last |= output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text().starts_with(&last_name) && shape.clip_rect.contains_rect(rect))
            });
        }
        native.scroll.insert("root".into(), list.max_scroll());
        output.drop_without_applying_deltas();
    }
    assert!(
        painted_last,
        "last canonical role must actually be painted inside its clip"
    );
}

fn fit_rows_source() -> String {
    format!(
        r#"---
scene: 1
name: fit-rows
citizen: test
---
```mix
root: {{widget: "column", scroll: true, children: ["list"]}}
list: {{widget: "list", scroll: false, row_fit: true, row_height: 24, gap: 5, max_rows: 1, row: "item", on_click: "choose", rows: [{{id: "short", cells: ["Short"]}}, {{id: "long", cells: ["{}"]}}, {{id: "hidden", cells: ["Hidden"]}}, {{id: "last", cells: ["Last"]}}]}}
item: {{widget: "column", fill: true, padding: 4, hidden: '= $item.id == "hidden"', children: ["label"]}}
label: {{widget: "text", text: "{{cells[0]}}", wrap: true, max_lines: 3, line_height: 18, fill: true}}
```
"#,
        "Many words to wrap at the actual row width. ".repeat(20)
    )
}

#[test]
fn fit_rows_measure_content_and_scroll_and_hit_test_at_fractional_scale() {
    for scale in [1.0, 2.5] {
        let source = fit_rows_source();
        let mut scene = SceneUi::new(content(&source, None, false));
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        ctx.set_pixels_per_point(scale);
        let raw = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(180., 80.),
            )),
            events,
            ..Default::default()
        };
        for _ in 0..2 {
            ctx.run_ui(raw(vec![]), |ui| scene.show(ui, &mut Vec::new()))
                .drop_without_applying_deltas();
        }
        assert_eq!(ctx.pixels_per_point(), scale);
        let rows = &scene.layout.instances["list"];
        let short = rows["short"];
        let long = rows["long"];
        let last = rows["last"];
        assert!(!rows.contains_key("hidden"));
        assert!((short.height() - 26.).abs() < 1.);
        assert!((long.height() - 62.).abs() < 1., "{scale}: {long:?}");
        assert_eq!(long.top(), short.bottom() + 5.);
        assert_eq!(last.top(), long.bottom() + 5.);
        assert_eq!(long.width(), scene.layout.lists["root"].viewport.width());
        assert_eq!(scene.layout.nodes["list"].bottom(), last.bottom());
        assert!(!scene.layout.lists.contains_key("list"));
        assert_eq!(scene.layout.lists["root"].content_height, last.bottom());
        let output = ctx.run_ui(raw(vec![]), |ui| scene.show(ui, &mut Vec::new()));
        assert!(
            output.shapes.iter().any(
                |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text.ends_with('…'))
            )
        );
        assert!(!ctx.tessellate(output.shapes, scale).is_empty());
        ctx.run_ui(raw(wheel_at(egui::pos2(90., 50.), 100.)), |ui| {
            scene.show(ui, &mut Vec::new())
        })
        .drop_without_applying_deltas();
        assert!(scene.scrolled("root") > 0.);
        let cell = scene
            .layout
            .placed
            .iter()
            .find(|p| {
                p.cell
                    && p.source
                        == (flex::Source::Row {
                            list: "list".into(),
                            item: "last".into(),
                        })
            })
            .unwrap();
        let (rect, clip) = cell.scrolled(&scene.layout, &scene.scroll, ctx.content_rect());
        let pos = rect.intersect(clip).center();
        let mut messages = Vec::new();
        for pressed in [true, false] {
            ctx.run_ui(
                raw(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        pressed,
                        button: egui::PointerButton::Primary,
                        modifiers: Default::default(),
                    },
                ]),
                |ui| scene.show(ui, &mut messages),
            )
            .drop_without_applying_deltas();
        }
        let events: Vec<_> = messages.iter().filter_map(event_of).collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].1, "choose");
        assert_eq!(events[0].2["item"]["id"], "last");
    }
}

#[test]
fn fit_rows_respect_minimum_and_resize_while_fixed_rows_stay_fixed() {
    let source = fit_rows_source().replace("max_lines: 3", "max_lines: 6");
    let narrow = runtime(&source, (180, 400));
    let wide = runtime(&source, (4000, 400));
    assert!(row_of(&narrow, "list", "long").height() > row_of(&wide, "list", "long").height());
    let minimum = runtime(
        &source.replace("row_height: 24", "row_height: 150"),
        (180, 800),
    );
    assert_eq!(row_of(&minimum, "list", "short").height(), 150.);
    for source in [
        source.replace("row_fit: true, ", ""),
        source.replace("row_fit: true", "row_fit: false"),
        source.replace("scroll: false", "scroll: true"),
    ] {
        let rt = runtime(&source, (180, 400));
        assert_eq!(row_of(&rt, "list", "short").height(), 24.);
        assert_eq!(row_of(&rt, "list", "long").height(), 24.);
    }
}

/// A scrolled list that shrinks keeps its surviving rows in view: the
/// offset is clamped to the new content on the next pass, without a wheel.
#[test]
fn a_shrunk_list_pulls_its_scroll_back_into_its_content() {
    let source = |count: usize| {
        let rows: Vec<String> = (0..count)
            .map(|i| format!("{{id: \"r{i}\", cells: [\"row {i}\"]}}"))
            .collect();
        format!(
            "---\nscene: 1\nname: lists\ncitizen: c\n---\n```mix\nroot: {{widget: \"column\", children: [\"list\"]}}\nlist: {{widget: \"list\", row: \"item\", row_height: 20, max_rows: 5, rows: [{}]}}\nitem: {{widget: \"row\", children: [\"label\"]}}\nlabel: {{widget: \"text\", text: \"{{0}}\"}}\n```\n",
            rows.join(", ")
        )
    };
    let mut rt = runtime(&source(12), (300, 600));
    rt.program.scroll.insert("list".into(), 140.0);
    rt.request_redraw();
    rt.tick();
    assert_eq!(rt.program.scrolled("list"), 140.0, "inside twelve rows");
    rt.queue_message(SceneMessage::Replace(content(&source(1), None, false)));
    rt.tick();
    assert_eq!(rt.program.scrolled("list"), 0.0, "one row cannot scroll");
    rt.program.scroll.insert("gone".into(), 10.0);
    rt.request_redraw();
    rt.tick();
    assert!(
        !rt.program.scroll.contains_key("gone"),
        "a list's offset leaves with it"
    );
}

fn scroll_column_source(height: f32) -> String {
    format!(
        r##"---
scene: 1
name: scroll-column
citizen: c
---
```mix
root: {{widget: "column", children: ["pane"]}}
pane: {{widget: "column", scroll: true, min_width: 120, max_width: 120, min_height: {height}, max_height: {height}, shrink: 0, children: ["first", "last"]}}
first: {{widget: "row", min_height: 80, max_height: 80, min_width: 120, max_width: 120, shrink: 0, align: "end", background: "#123456", on_click: "first", children: ["label"]}}
label: {{widget: "text", text: "First", width: 120, height: 20}}
last: {{widget: "row", min_height: 80, max_height: 80, min_width: 120, max_width: 120, shrink: 0, background: "#654321", on_click: "last", children: []}}
```
"##
    )
}

fn volume_content() -> Arc<Content> {
    // PR #609's edge scene, retained verbatim from 58858868321a.
    let mut doc = scene::parse(include_str!("../../tests/fixtures/volume.scene.mix")).unwrap();
    let model = doc.model.as_mut().unwrap();
    for key in [
        "has_in",
        "has_out",
        "has_inputs",
        "has_outputs",
        "has_streams",
    ] {
        model[key] = json!(true);
    }
    for key in ["inputs", "outputs", "streams"] {
        model[key] = json!((0..4).map(|i| json!({
            "id": format!("r{i}"), "cells": ["Device"], "name": format!("Device {i}"), "sub": "Stereo",
            "mark": "•", "level_text": "50%", "background": "panel.raised"
        })).collect::<Vec<_>>());
    }
    for key in ["inp", "out", "stream"] {
        model[key]["shown"] = json!(true);
        model[key]["name"] = json!("Device");
        model[key]["level_text"] = json!("50%");
        model[key]["bar"] =
            json!([{ "id": "b", "cells": [""], "w": 18, "background": "panel.accent" }]);
    }
    let tree = scene::resolve(&doc).unwrap();
    let lists = crate::templates::validate_templates(&tree).unwrap();
    Arc::new(Content {
        tree,
        lists,
        revision: 1,
        frame: None,
        dialog: false,
    })
}

fn volume_list_source(count: usize, scroll: bool) -> String {
    let rows = (0..count).map(|i| format!(r##"{{id: "r{i}", cells: ["Device"], name: "Device {i}", sub: "Stereo", mark: "•", background: "panel.raised"}}"##)).collect::<Vec<_>>().join(", ");
    format!(
        r##"---
scene: 1
name: volume-list
citizen: test
---
```mix
root: {{widget: "column", scroll: true, fill: true, children: ["v_outs"]}}
v_outs: {{shrink: 0, gap: 4, on_click: "vol_output_pick", scroll: {scroll}, row: "vo_row", row_height: 36, rows: [{rows}], widget: "list"}}
vo_row: {{align: "center", background: "= $item.background", children: ["vo_mark", "vo_dname", "vo_dsub"], gap: 8, height: 36, hover: "panel.hover", padding: 8, radius: 8, widget: "row"}}
vo_mark: {{widget: "text", text: "= $item.mark", size: 12}}
vo_dname: {{widget: "text", text: "= $item.name", size: 13, elide: true, fill: true}}
vo_dsub: {{widget: "text", text: "= $item.sub", size: 11}}
```
"##
    )
}

fn wheel_at(pos: egui::Pos2, delta: f32) -> Vec<egui::Event> {
    vec![
        egui::Event::PointerMoved(pos),
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -delta),
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Wheel,
            phase: egui::TouchPhase::Move,
        },
    ]
}

fn edge_pass(
    scene: &mut SceneUi,
    ctx: &egui::Context,
    height: f32,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    // Layer surfaces need not have keyboard focus to receive the wheel.
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, height),
            )),
            focused: false,
            events,
            ..Default::default()
        },
        |ui| {
            let (rect, _) = crate::panels::inner_edge("right", ui.max_rect());
            let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            inner.set_clip_rect(ui.clip_rect().intersect(rect));
            scene.show(&mut inner, &mut Vec::new());
        },
    )
}

#[test]
fn network_panel_scrolls_tall_editors_and_all_wifi_results_below_the_header() {
    let source = include_str!("../../../../share/scenes/network/scene.mix");
    for wifi in [false, true] {
        let mut doc = scene::parse(source).unwrap();
        let edit = &mut doc.model.as_mut().unwrap()["edit"];
        edit["shown"] = json!(true);
        edit["is_wg"] = json!(!wifi);
        edit["is_wifi"] = json!(wifi);
        if wifi {
            edit["has_networks"] = json!(true);
            edit["apply_label"] = json!("Connect");
            edit["networks"] = json!(
                (1..=30)
                    .map(|i| json!({
                        "id": format!("ssid_{i}"), "cells": [],
                        "ssid": format!("Network {i}"), "info": "open",
                        "background": "panel.raised",
                    }))
                    .collect::<Vec<_>>()
            );
        }
        let tree = scene::resolve(&doc).unwrap();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        let mut scene = SceneUi::new(Arc::new(Content {
            tree,
            lists,
            revision: 1,
            frame: None,
            dialog: false,
        }));
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        let height = 300.0;
        edge_pass(&mut scene, &ctx, height, vec![]).drop_without_applying_deltas();
        let header = scene.layout.nodes["nh"];
        let viewport = scene.layout.lists["n_cards"].viewport;
        assert!(scene.layout.lists["n_cards"].max_scroll() > 0.0);
        assert!(header.bottom() <= viewport.top());
        assert!(scene.layout.nodes["e_apply"].bottom() > viewport.bottom());
        if wifi {
            assert_eq!(scene.layout.instances["f_list"].len(), 30);
            assert!(!scene.layout.lists.contains_key("f_list"));
        } else {
            assert!(scene.layout.nodes["w_peer_t"].is_positive());
        }

        for _ in 0..6 {
            edge_pass(&mut scene, &ctx, height, wheel_at(viewport.center(), 900.0))
                .drop_without_applying_deltas();
        }
        let area = &scene.layout.lists["n_cards"];
        assert_eq!(scene.scrolled("n_cards"), area.max_scroll());
        let header_node = scene.layout.placed.iter().find(|p| p.id == "nh").unwrap();
        assert!(header_node.scroll_ancestors.is_empty());
        assert_eq!(header_node.rect, header);
        let apply = scene
            .layout
            .placed
            .iter()
            .find(|p| p.id == "e_apply")
            .unwrap();
        let (rect, clip) = apply.scrolled(&scene.layout, &scene.scroll, area.rect);
        assert!(clip.contains_rect(rect), "editor action must be reachable");
        if wifi {
            let last = scene
                .layout
                .placed
                .iter()
                .find(|p| {
                    p.cell
                        && matches!(&p.source, flex::Source::Row { list, item }
                            if list == "f_list" && item == "ssid_30")
                })
                .unwrap();
            let (rect, clip) = last.scrolled(&scene.layout, &scene.scroll, area.rect);
            assert!(
                clip.contains_rect(rect),
                "the 30th network must be reachable"
            );
        }
    }
}

#[test]
fn volume_edge_scrolls_the_whole_panel_over_cards_and_lists_without_focus() {
    for height in [640.0, 800.0] {
        for target in ["v_out", "v_outs", "v_in", "v_ins"] {
            let mut scene = SceneUi::new(volume_content());
            let ctx = egui::Context::default();
            scene.setup(&ctx);
            edge_pass(&mut scene, &ctx, height, vec![]).drop_without_applying_deltas();
            assert_eq!(scene.layout.lists.len(), 1, "only the root scrolls");
            let root = &scene.layout.lists["root"];
            assert_eq!(root.rect.height(), height);
            assert!(
                root.max_scroll() > 0.0,
                "the real scene extends below the edge"
            );
            let at = scene.layout.nodes[target].intersect(root.rect).center();
            let before = scene
                .layout
                .placed
                .iter()
                .find(|p| p.id == "v_stream")
                .unwrap()
                .rect
                .top();
            edge_pass(&mut scene, &ctx, height, wheel_at(at, 100.0)).drop_without_applying_deltas();
            let offset = scene.scrolled("root");
            assert!(offset > 0.0, "wheel over {target} at height {height}");
            for id in ["v_outs", "v_ins", "v_streams"] {
                assert_eq!(scene.scrolled(id), 0.0);
            }
            let last = scene
                .layout
                .placed
                .iter()
                .find(|p| p.id == "v_stream")
                .unwrap();
            let (rect, clip) =
                last.scrolled(&scene.layout, &scene.scroll, scene.layout.nodes["root"]);
            assert_eq!(rect.top(), before - offset);
            assert_eq!(clip, scene.layout.lists["root"].viewport);
            // A large wheel reaches the bottom, including its padding.
            let at = scene.layout.nodes["root"].center();
            for _ in 0..4 {
                edge_pass(&mut scene, &ctx, height, wheel_at(at, 400.0))
                    .drop_without_applying_deltas();
            }
            let last = scene
                .layout
                .placed
                .iter()
                .find(|p| p.id == "v_stream")
                .unwrap();
            let (rect, _) = last.scrolled(&scene.layout, &scene.scroll, scene.layout.nodes["root"]);
            assert!(
                rect.bottom() <= height,
                "the final card can be fully revealed: {rect:?}"
            );
        }
    }
}

#[test]
fn the_exact_four_row_volume_list_fits_and_draws_no_bar() {
    for scroll in [false, true] {
        let mut scene = SceneUi::new(content(&volume_list_source(4, scroll), None, false));
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        let output = edge_pass(&mut scene, &ctx, 800.0, vec![]);
        let list = scene.layout.nodes["v_outs"];
        assert_eq!(list.height(), 156.0, "four rows and three gaps");
        assert_eq!(
            scene.layout.instances["v_outs"]["r3"].bottom(),
            list.bottom()
        );
        assert!(scene.layout.lists.values().all(|a| a.max_scroll() == 0.0));
        let colour = colour(scene.palette().base.foreground)
            .gamma_multiply(scene.theme().style().scroll_handle_alpha_rest as f32);
        assert!(
            !output
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == colour))
        );
        output.drop_without_applying_deltas();
        edge_pass(&mut scene, &ctx, 800.0, wheel_at(list.center(), 100.0))
            .drop_without_applying_deltas();
        assert_eq!(scene.scrolled("root"), 0.0);
        assert_eq!(scene.scrolled("v_outs"), 0.0);
    }
}

#[test]
fn nine_expanded_volume_rows_scroll_with_their_column() {
    let mut scene = SceneUi::new(content(&volume_list_source(9, false), None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    edge_pass(&mut scene, &ctx, 200.0, vec![]).drop_without_applying_deltas();
    let list = scene.layout.nodes["v_outs"];
    assert_eq!(list.height(), 356.0, "max_rows does not cap scroll:false");
    assert!(!scene.layout.lists.contains_key("v_outs"));
    assert_eq!(scene.layout.lists["root"].content_height, 356.0);
    let at = egui::pos2(100.0, 100.0);
    edge_pass(&mut scene, &ctx, 200.0, wheel_at(at, 80.0)).drop_without_applying_deltas();
    assert_eq!(scene.scrolled("v_outs"), 0.0);
    assert!(scene.scrolled("root") > 0.0);
    let row = scene.layout.placed.iter().find(|p| p.cell).unwrap();
    assert_eq!(row.scroll_ancestors, ["root"]);
}

#[test]
fn scroll_overflow_below_one_logical_pixel_fits() {
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 11.25), egui::vec2(100.0, 100.0));
    for (overflow, expected) in [
        (0.0, 0.0),
        (0.001, 0.0),
        (0.999, 0.0),
        (1.0, 1.0),
        (1.25, 1.25),
    ] {
        let area = flex::ListBox {
            rect,
            viewport: rect,
            content_height: 100.0 + overflow,
        };
        assert_eq!(area.max_scroll(), expected);
    }
    for (source, id) in [
        (scroll_column_source(200.0), "pane"),
        (volume_list_source(4, true), "v_outs"),
    ] {
        let mut scene = SceneUi::new(content(&source, None, false));
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        ctx.run_ui(Default::default(), |ui| scene.show(ui, &mut Vec::new()))
            .drop_without_applying_deltas();
        let area = scene.layout.lists.get_mut(id).unwrap();
        area.content_height = area.rect.height() + 0.75;
        let pos = area.rect.center();
        scene.scroll.insert(id.into(), 0.5);
        let output = ctx.run_ui(
            egui::RawInput {
                events: wheel_at(pos, 30.0),
                ..Default::default()
            },
            |ui| paint::paint(&mut scene, ui, &mut Vec::new(), None),
        );
        assert_eq!(
            scene.scrolled(id),
            0.0,
            "{id}: measurement noise cannot scroll"
        );
        let ink = colour(scene.palette().base.foreground)
            .gamma_multiply(scene.theme().style().scroll_handle_alpha_rest as f32);
        assert!(
            !output
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == ink))
        );
        output.drop_without_applying_deltas();
    }
}

#[test]
fn desk_snapshot_scroll_bars_are_solid_and_quiet_at_rest() {
    use settings::view::{Appearance, View};

    for mode in ["light", "dark"] {
        let mut desktop = settings::Desktop::default();
        desktop.appearance.mode = mode.into();
        let snapshot = crate::appearance::snapshot_of(desktop);
        let appearance = Appearance::of(&snapshot.values);
        assert!(appearance.source.is_none());
        assert_eq!(appearance.form, "mixviu");
        assert_eq!(snapshot.effective["desktop"].scheme, "mono");
        let look = Arc::new(crate::appearance::build(&snapshot).unwrap());
        let tokens = look.theme.style();
        assert_eq!(tokens.scroll_bars, design::family::style::ScrollBars::Solid);
        assert_eq!(tokens.scroll_handle_alpha_rest, 0.12);
        assert_eq!(tokens.scroll_track_alpha_rest, 0.03);
        let mut scene =
            SceneUi::with_look(content(&scroll_column_source(100.0), None, false), look);
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        let output = ctx.run_ui(
            egui::RawInput {
                events: vec![egui::Event::PointerGone],
                ..Default::default()
            },
            |ui| {
                // Solid is egui's floating bar with its width allocated
                // beside the content (egui paints non-floating bars opaque).
                let scroll = &ui.style().spacing.scroll;
                assert!(scroll.floating, "{mode}: opacities honoured");
                assert_eq!(
                    scroll.floating_allocated_width, scroll.bar_width,
                    "{mode}: solid bar keeps its own column"
                );
                scene.show(ui, &mut Vec::new());
            },
        );
        assert!(scene.layout.lists["pane"].max_scroll() > 0.0);
        let ink = colour(scene.palette().base.foreground);
        for alpha in [0.12, 0.03] {
            let expected = ink.gamma_multiply(alpha);
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                // Rounded like egui's own (floating) app bars, so panels and
                // apps match.
                if r.fill == expected && r.rect.width() == scene.theme().style().scroll_width_hot as f32)),
                "{mode}: quiet bar at rest, alpha={alpha}"
            );
        }
        let old_handle = ink.gamma_multiply(0.6);
        assert!(!output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.fill == old_handle && r.rect.width() == scene.theme().style().scroll_width_hot as f32)));
        output.drop_without_applying_deltas();
    }
}

#[test]
fn scene_scroll_bar_drag_tracks_total_travel_and_owns_row_presses() {
    let mut scene = SceneUi::new(content(&scroll_column_source(100.0), None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    let draw = |scene: &mut SceneUi, events| {
        let mut messages = Vec::new();
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                scene.show(ui, &mut messages);
            },
        )
        .drop_without_applying_deltas();
        messages
    };
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    draw(&mut scene, vec![]);
    let area = scene.layout.lists["pane"].clone();
    let style = toolkit::style::scroll_style(&scene.theme().style());
    let bar = super::paint::scroll_bar(area.rect, area.content_height, 0.0, &style, (true, false));
    let start = bar.thumb.center();
    draw(&mut scene, vec![egui::Event::PointerMoved(start)]);
    assert!(draw(&mut scene, vec![button(start, true)]).is_empty());
    let scale = area.max_scroll() / (area.rect.height() - bar.thumb.height());
    // Cross the click-to-drag threshold before the small movement frames.
    draw(
        &mut scene,
        vec![egui::Event::PointerMoved(start + egui::vec2(0.0, 8.0))],
    );
    for step in 1..=6 {
        let at = start + egui::vec2(0.0, 8.0 + step as f32 * 3.0);
        assert!(draw(&mut scene, vec![egui::Event::PointerMoved(at)]).is_empty());
        assert!(
            (scene.scrolled("pane") - (8.0 + step as f32 * 3.0) * scale).abs() < 0.01,
            "step={step} offset={} scale={scale}",
            scene.scrolled("pane")
        );
    }
    assert!(draw(&mut scene, vec![]).is_empty());
    assert!((scene.scrolled("pane") - 26.0 * scale).abs() < 0.01);
    assert!(
        draw(
            &mut scene,
            vec![button(start + egui::vec2(0.0, 26.0), false)]
        )
        .is_empty()
    );

    // A track click over the second row jumps without selecting that row.
    scene.scroll.insert("pane".into(), 0.0);
    draw(&mut scene, vec![]);
    let track = egui::pos2(start.x, area.rect.bottom() - 2.0);
    draw(&mut scene, vec![egui::Event::PointerMoved(track)]);
    assert!(draw(&mut scene, vec![button(track, true)]).is_empty());
    assert!(draw(&mut scene, vec![button(track, false)]).is_empty());
    assert_eq!(scene.scrolled("pane"), area.max_scroll());

    scene.scroll.insert("pane".into(), 0.0);
    draw(&mut scene, vec![]);
    let row = area.rect.min + egui::vec2(20.0, 20.0);
    draw(&mut scene, vec![egui::Event::PointerMoved(row)]);
    draw(&mut scene, vec![button(row, true)]);
    let messages = draw(&mut scene, vec![button(row, false)]);
    assert_eq!(messages.len(), 1);
    assert!(matches!(&messages[0], SceneMessage::Click(_)));
}

#[test]
fn scene_scroll_bars_follow_design_tokens_in_both_styles_and_all_states() {
    use design::StyleValueSource::{Name, Number};
    for mode in ["solid", "thin"] {
        let theme = Theme::embedded()
            .with_overlay(toolkit::theme::Overlay {
                style: BTreeMap::from([
                    ("scroll_bars".into(), Name(mode.into())),
                    ("scroll_width".into(), Number(5.0)),
                    ("scroll_width_hot".into(), Number(11.0)),
                    ("scroll_handle_min".into(), Number(17.0)),
                    ("scroll_handle_alpha_rest".into(), Number(0.13)),
                    ("scroll_handle_alpha_hot".into(), Number(0.23)),
                    ("scroll_handle_alpha_active".into(), Number(0.33)),
                    ("scroll_track_alpha_rest".into(), Number(0.04)),
                    ("scroll_track_alpha_hot".into(), Number(0.07)),
                    ("scroll_track_alpha_active".into(), Number(0.09)),
                ]),
                ..Default::default()
            })
            .unwrap();
        let mut scene = SceneUi::with_theme(
            content(&scroll_column_source(100.0), None, false),
            Arc::new(theme),
        );
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        let draw = |scene: &mut SceneUi, events| {
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| scene.show(ui, &mut Vec::new()),
            )
        };
        draw(&mut scene, vec![]).drop_without_applying_deltas();
        let rect = scene.layout.lists["pane"].rect;
        let at = egui::pos2(rect.right() - 2.0, rect.top() + 10.0);
        for (hot, active, handle, track) in [
            (false, false, 0.13, 0.04),
            (true, false, 0.23, 0.07),
            (true, true, 0.33, 0.09),
        ] {
            let mut events = if hot {
                vec![egui::Event::PointerMoved(at)]
            } else {
                vec![egui::Event::PointerGone]
            };
            if active {
                events.push(egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let output = draw(&mut scene, events);
            let ink = colour(scene.palette().base.foreground);
            let width = if mode == "thin" && !hot { 5.0 } else { 11.0 };
            let thumb = ink.gamma_multiply(handle);
            assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == thumb && r.rect.width() == width)), "{mode} hot={hot} active={active}");
            let track = ink.gamma_multiply(track);
            let drawn = output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == track && r.rect.width() == 11.0));
            assert_eq!(drawn, mode == "solid" || hot);
            output.drop_without_applying_deltas();
        }
    }
}

#[test]
fn a_scrolling_column_clamps_and_clips_its_descendants() {
    let mut scene = SceneUi::new(content(&scroll_column_source(100.0), None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    scene.scroll.insert("pane".into(), 1000.0);
    let raw = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(300., 300.),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_ui(raw(), |ui| scene.show(ui, &mut Vec::new()));
    output.textures_delta.clear();
    let area = &scene.layout.lists["pane"];
    let pane = area.rect;
    assert_eq!(pane.height(), 100.0, "the parent fixes the viewport");
    assert_eq!(scene.layout.lists["pane"].content_height, 160.0);
    assert_eq!(scene.scrolled("pane"), 60.0);
    let first = output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.fill == egui::Color32::from_rgb(0x12, 0x34, 0x56) => {
                Some((r.rect, s.clip_rect))
            }
            _ => None,
        })
        .expect("partly visible first section paints");
    assert_eq!(first.0.top(), pane.top() - 60.0);
    assert_eq!(first.1, area.viewport, "descendants clip at the gutter");
    let label = output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.job.text == "First" => Some((t.pos, s.clip_rect)),
            _ => None,
        })
        .expect("nested text paints with its section");
    assert!(label.0.y >= pane.top() && label.0.y < pane.top() + 20.0);
    assert_eq!(label.1, area.viewport);

    // The last section extends below the viewport but cannot take a click there.
    let pos = egui::pos2(pane.center().x, pane.bottom() + 10.0);
    for pressed in [true, false] {
        let mut input = raw();
        input.events = vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let mut messages = Vec::new();
        ctx.run_ui(input, |ui| scene.show(ui, &mut messages))
            .drop_without_applying_deltas();
        assert!(
            messages
                .iter()
                .all(|m| !matches!(m, SceneMessage::Click(_)))
        );
    }
    scene.scroll.insert("pane".into(), -100.0);
    ctx.run_ui(raw(), |ui| scene.show(ui, &mut Vec::new()))
        .drop_without_applying_deltas();
    assert_eq!(scene.scrolled("pane"), 0.0);
    scene.scroll.insert("pane".into(), 60.0);
    scene.content = content(&scroll_column_source(200.0), None, false);
    ctx.run_ui(raw(), |ui| scene.show(ui, &mut Vec::new()))
        .drop_without_applying_deltas();
    assert_eq!(
        scene.scrolled("pane"),
        0.0,
        "a grown viewport clamps without a wheel"
    );
}

#[test]
fn a_short_column_shows_no_bar_and_an_overflowing_column_does() {
    for height in [100.0, 200.0] {
        let mut scene = SceneUi::new(content(&scroll_column_source(height), None, false));
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        let tokens = scene.theme().style();
        let colour = colour(scene.palette().base.foreground)
            .gamma_multiply(tokens.scroll_handle_alpha_rest as f32);
        for offset in [0.0, 60.0] {
            scene.scroll.insert("pane".into(), offset);
            let mut output = ctx.run_ui(Default::default(), |ui| scene.show(ui, &mut Vec::new()));
            output.textures_delta.clear();
            let area = &scene.layout.lists["pane"];
            let scroll = toolkit::style::scroll_style(&tokens);
            assert_eq!(
                area.viewport.right(),
                area.rect.right() - scroll.bar_width - scroll.bar_outer_margin
            );
            let bars: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r)
                        if r.fill == colour && r.rect.width() == tokens.scroll_width_hot as f32 =>
                    {
                        Some(r)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(bars.len(), usize::from(height < 160.0));
            if let Some(bar) = bars.first() {
                let pane = scene.layout.lists["pane"].rect;
                assert_eq!(bar.rect.right(), pane.right());
                assert_eq!(bar.rect.height(), 62.5, "visible fraction of 100/160");
                assert_eq!(
                    bar.rect.top(),
                    pane.top() + if offset == 0.0 { 0.0 } else { 37.5 }
                );
            }
        }
    }
}

#[test]
fn a_nested_list_takes_the_wheel_only_when_it_overflows_its_own_box() {
    for count in [1, 8] {
        let rows = (0..count)
            .map(|i| format!("{{id: \"r{i}\", cells: [\"row\"]}}"))
            .collect::<Vec<_>>()
            .join(", ");
        let source = format!(
            r#"---
scene: 1
name: nested-scroll
citizen: c
---
```mix
root: {{widget: "column", scroll: true, min_height: 100, max_height: 100, min_width: 120, max_width: 120, shrink: 0, children: ["head", "list", "tail"]}}
head: {{widget: "row", min_height: 60, max_height: 60, shrink: 0, children: []}}
list: {{widget: "list", min_height: 40, max_height: 40, min_width: 120, max_width: 120, shrink: 0, row_height: 20, row: "item", rows: [{rows}]}}
item: {{widget: "row", children: ["label"]}}
label: {{widget: "text", text: "row"}}
tail: {{widget: "row", min_height: 120, max_height: 120, shrink: 0, children: []}}
```
"#
        );
        let mut scene = SceneUi::new(content(&source, None, false));
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        scene.scroll.insert("root".into(), 20.0);
        ctx.run_ui(Default::default(), |ui| scene.show(ui, &mut Vec::new()))
            .drop_without_applying_deltas();
        assert_eq!(
            scene.layout.lists["root"].content_height, 220.0,
            "nested overflow stays inside its list"
        );
        let pos = scene.layout.lists["list"].rect.center() - egui::vec2(0.0, 20.0);
        let input = egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -20.0),
                    modifiers: egui::Modifiers::NONE,
                    source: egui::MouseWheelSource::Wheel,
                    phase: egui::TouchPhase::Move,
                },
            ],
            ..Default::default()
        };
        ctx.run_ui(input, |ui| scene.show(ui, &mut Vec::new()))
            .drop_without_applying_deltas();
        if count == 1 {
            assert_eq!(scene.scrolled("list"), 0.0);
            assert!(
                scene.scrolled("root") > 20.0,
                "short list leaves wheel to its column"
            );
        } else {
            assert!(scene.scrolled("list") > 0.0);
            assert_eq!(
                scene.scrolled("root"),
                20.0,
                "one wheel scrolls only the inner area"
            );
        }
    }
}

#[test]
fn a_dialog_frame_reports_its_close_button_and_puts_the_page_below_the_title_bar() {
    let rt = {
        let mut rt = UiRuntime::headless(
            SceneUi::new(content(
                scene::fixtures::CONFORMANCE,
                Some(Frame {
                    title: "Title".into(),
                }),
                true,
            )),
            (720, 520),
            1.0,
        );
        rt.tick();
        rt
    };
    let layout = rt.program.layout();
    let close = layout.close.expect("a framed dialog has a close button");
    assert_eq!((close.width(), close.height()), (32.0, 32.0));
    assert!((close.right() - (720.0 - 8.0)).abs() < 0.1);
    assert!(layout.placed.iter().all(|node| node.rect.top() >= 38.0));
    assert!(rect_of(&rt, "root").top() >= 38.0);
    let _ = PreparedLists::new();
}

#[test]
fn native_topbar_press_hover_leave_and_visit_policy() {
    let mut rt = runtime(
        include_str!("../../../../share/scenes/topbar/scene.mix"),
        (1920, 36),
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    rt.set_message_handler(move |message: &SceneMessage| {
        if let Some((_, command, body)) = event_of(message) {
            sink.lock().unwrap().push((command.to_owned(), body));
        }
    });
    let apps = rect_of(&rt, "apps_btn").center();
    let clock = rect_of(&rt, "clock").center();
    for (at, pressed) in [
        (apps, None),
        (apps, Some(true)),
        (apps, Some(false)),
        (clock, None),
    ] {
        rt.queue_input(Input::PointerMoved { x: at.x, y: at.y });
        if let Some(pressed) = pressed {
            rt.queue_input(Input::Button {
                code: 0x110,
                pressed,
            });
        }
        rt.tick();
        if pressed == Some(true) {
            assert!(
                seen.lock()
                    .unwrap()
                    .iter()
                    .any(|(c, b)| c == "apps" && b["activation"] == "pointer")
            );
        }
    }
    let events = seen.lock().unwrap();
    assert_eq!(events.iter().filter(|(c, _)| c == "apps").count(), 1);
    for (command, node) in [
        ("popup_hover", "apps_btn"),
        ("popup_hover", "clock"),
        ("popup_leave", "apps_btn"),
    ] {
        assert!(
            events
                .iter()
                .any(|(c, b)| c == command && b["node"] == node),
            "{events:?}"
        );
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../share/scenes/lib/popup-menu-test.mix");
    let out = std::process::Command::new(crate::test_binaries::binary(
        "mix",
        env!("CARGO_MANIFEST_DIR"),
    ))
    .arg(path)
    .output()
    .unwrap();
    assert!(out.status.success(), "{out:?}");
}

/// Draw `scene` once on a 300 point square.
fn scroll_key_pass(scene: &mut SceneUi, ctx: &egui::Context) {
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(300.0, 300.0),
        )),
        ..Default::default()
    };
    ctx.run_ui(raw, |ui| scene.show(ui, &mut Vec::new()))
        .drop_without_applying_deltas();
}

#[test]
fn a_new_scroll_key_starts_the_column_at_its_top() {
    let source = |key: Option<&str>, last: &str| {
        let key = key.map_or(String::new(), |key| format!(" scroll_key: \"{key}\","));
        scroll_column_source(100.0)
            .replace("scroll: true,", &format!("scroll: true,{key}"))
            .replace("#654321", last)
    };
    let mut scene = SceneUi::new(content(&source(None, "#654321"), None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    scroll_key_pass(&mut scene, &ctx);
    for (key, left, why) in [
        (None, 40.0, "without a key it keeps its place"),
        (Some("a"), 0.0, "a first key starts at the top"),
        (Some("a"), 40.0, "the same key keeps its place"),
        (Some("b"), 0.0, "a new key starts at the top"),
        (None, 0.0, "so does a column that lost its key"),
    ] {
        scene.scroll.insert("pane".into(), 40.0);
        scene.update(SceneMessage::Replace(content(
            &source(key, "#222222"),
            None,
            false,
        )));
        scroll_key_pass(&mut scene, &ctx);
        assert_eq!(scene.scrolled("pane"), left, "{why}");
    }
}

#[test]
fn a_held_scroll_thumb_goes_on_from_the_top_after_a_new_scroll_key() {
    let keyed = |key: &str| {
        let source = scroll_column_source(100.0).replace(
            "scroll: true,",
            &format!("scroll: true, scroll_key: \"{key}\","),
        );
        content(&source, None, false)
    };
    let mut scene = SceneUi::new(keyed("a"));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    let draw = |scene: &mut SceneUi, events| {
        let raw = egui::RawInput {
            events,
            ..Default::default()
        };
        ctx.run_ui(raw, |ui| scene.show(ui, &mut Vec::new()))
            .drop_without_applying_deltas();
    };
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    draw(&mut scene, vec![]);
    let area = scene.layout.lists["pane"].clone();
    let style = toolkit::style::scroll_style(&scene.theme().style());
    let bar = super::paint::scroll_bar(area.rect, area.content_height, 0.0, &style, (true, false));
    let scale = area.max_scroll() / (area.rect.height() - bar.thumb.height());
    let at = |y: f32| bar.thumb.center() + egui::vec2(0.0, y);
    draw(&mut scene, vec![egui::Event::PointerMoved(at(0.0))]);
    draw(&mut scene, vec![button(at(0.0), true)]);
    for y in [8.0, 20.0] {
        draw(&mut scene, vec![egui::Event::PointerMoved(at(y))]);
    }
    assert!((scene.scrolled("pane") - 20.0 * scale).abs() < 0.01);

    scene.update(SceneMessage::Replace(keyed("b")));
    draw(&mut scene, vec![]);
    assert_eq!(
        scene.scrolled("pane"),
        0.0,
        "the new contents start at the top"
    );
    draw(&mut scene, vec![]);
    assert_eq!(
        scene.scrolled("pane"),
        0.0,
        "and stay there under a still hand"
    );
    draw(&mut scene, vec![egui::Event::PointerMoved(at(25.0))]);
    assert!((scene.scrolled("pane") - 5.0 * scale).abs() < 0.01);
    draw(&mut scene, vec![button(at(25.0), false)]);
    assert!((scene.scrolled("pane") - 5.0 * scale).abs() < 0.01);
}

#[test]
fn a_launcher_search_or_tab_starts_at_the_first_match() {
    let source = include_str!("../../../../share/scenes/launcher/scene.mix");
    let launcher = |tab: &str, query: &str, status: &str| {
        let mut doc = scene::parse(source).unwrap();
        let model = doc.model.as_mut().unwrap();
        model["empty"] = json!(false);
        model["tab"] = json!(tab);
        model["query"] = json!(query);
        model["status"] = json!(status);
        model["rows"] = json!(
            (1..=30)
                .map(|i| json!({
                    "id": format!("craft:{i}"), "open": false, "remove": false,
                    "tip": null, "update": "", "badge_color": "panel.foreground",
                    "cells": [format!("App {i}"), "", "", "", "craft",
                        "panel.foreground", "", "panel.background", "", ""],
                }))
                .collect::<Vec<_>>()
        );
        let tree = scene::resolve(&doc).unwrap();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        Arc::new(Content {
            tree,
            lists,
            revision: 1,
            frame: None,
            dialog: false,
        })
    };
    let mut scene = SceneUi::new(launcher("craft", "", ""));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    scroll_key_pass(&mut scene, &ctx);
    assert!(scene.layout.lists["list_box"].max_scroll() > 200.0);
    for (tab, query, status, left) in [
        ("craft", "", "Installing", 200.0),
        ("craft", "a", "", 0.0),
        ("craft", "a", "Installed", 200.0),
        ("other", "a", "", 0.0),
    ] {
        scene.scroll.insert("list_box".into(), 200.0);
        scene.update(SceneMessage::Replace(launcher(tab, query, status)));
        scroll_key_pass(&mut scene, &ctx);
        assert_eq!(
            scene.scrolled("list_box"),
            left,
            "{tab:?} {query:?} {status:?}"
        );
    }
}

#[test]
fn design_tokens_resolve_in_text_fit_and_background_inset() {
    let source = r##"---
scene: 1
name: fit-inset-tokens
citizen: test
---
```mix
root: {
  widget: "column",
  height: 120,
  fill: true,
  background: "#ff0000",
  background_inset: ["design.space_sm", "design.space_md", "design.space_sm", "design.space_md"],
  children: ["title"]
}
title: {
  widget: "text",
  text: "Fit token check",
  fit: {min: "design.text_caption", max: "design.text_display"}
}
```
"##;
    let mut scene = SceneUi::new(content(source, None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(240.0, 120.0),
            )),
            ..Default::default()
        },
        |ui| scene.show(ui, &mut Vec::new()),
    );
    output.textures_delta.clear();
    let root = scene.layout.nodes["root"];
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
        (inset_rect.left() - root.left() - 8.0).abs() < 1.0
            && (root.right() - inset_rect.right() - 8.0).abs() < 1.0
            && (inset_rect.top() - root.top() - 4.0).abs() < 1.0
            && (root.bottom() - inset_rect.bottom() - 4.0).abs() < 1.0,
        "expected (8,4,8,4) inset from {root:?}, got {inset_rect:?}"
    );
    assert!(
        scene.layout.nodes["title"].height() >= 11.0,
        "fitted text should render with resolved design.text_* bounds"
    );
    let reversed = source.replace(
        "min: \"design.text_caption\", max: \"design.text_display\"",
        "min: \"design.text_display\", max: \"design.text_caption\"",
    );
    let tree = scene::resolve(&scene::parse(&reversed).unwrap()).unwrap();
    assert!(viu::lengths::validate(&tree).is_err());
}

#[test]
fn field_without_width_stretches_in_column_and_keeps_160_in_content_parent() {
    let stretch_source = padding_scene(
        "column",
        json!({"padding": 12}),
        json!({"widget": "field", "value": ""}),
    );
    let rt = runtime(&stretch_source, (360, 200));
    let root = rect_of(&rt, "root");
    let field = rect_of(&rt, "child");
    assert!(
        (field.width() - (root.width() - 24.0)).abs() < 0.5,
        "field without width should stretch in column: root={root:?} field={field:?}"
    );
    assert!(
        field.height() < 60.0,
        "field without fill should keep natural single-line height: {field:?}"
    );
    let content_source = r#"---
scene: 1
name: content-field
citizen: test
---
```mix
root: {widget: "row", children: ["col", "row_field"]}
col: {widget: "column", children: ["col_field"]}
col_field: {widget: "field", value: ""}
row_field: {widget: "field", value: ""}
```
"#;
    let rt = runtime(content_source, (500, 200));
    assert!(
        (rect_of(&rt, "col_field").width() - 160.0).abs() < 0.5,
        "field in content-sized column should keep 160 px: {:?}",
        rect_of(&rt, "col_field")
    );
    assert!(
        (rect_of(&rt, "row_field").width() - 160.0).abs() < 0.5,
        "field in row should keep 160 px: {:?}",
        rect_of(&rt, "row_field")
    );
}

#[test]
fn row_fit_without_row_height_and_rows_without_cells() {
    let source = r#"---
scene: 1
name: fit-no-cells
citizen: test
---
```mix
root: {widget: "column", children: ["list"]}
list: {
  widget: "list",
  scroll: false,
  row_fit: true,
  gap: 4,
  row: "item",
  rows: [{id: "first", label: "One"}, {id: "second", label: "Two"}]
}
item: {widget: "row", height: 12, children: ["txt"]}
txt: {widget: "text", text: "= $item.label", size: 10, line_height: 12}
```
"#;
    let rt = runtime(source, (240, 200));
    let first = row_of(&rt, "list", "first");
    let second = row_of(&rt, "list", "second");
    assert!(
        (first.height() - 12.0).abs() < 0.5,
        "row_fit without row_height should fit 12 px row instead of 24 px default: {first:?}"
    );
    assert!(
        (second.top() - (first.bottom() + 4.0)).abs() < 0.5,
        "second row should follow immediately after 12 px first row + 4 px gap: first={first:?} second={second:?}"
    );
}

#[test]
fn enabling_row_fit_live_matches_loading_it_enabled() {
    let source = r#"---
scene: 1
name: live-fit
citizen: test
model: {"fit":false}
---
```mix
root: {widget: "column", children: ["list"]}
list: {widget: "list", scroll: false, row_fit: "= $model.fit", row: "item", rows: [{id: "first", cells: []}]}
item: {widget: "row", height: 10, children: []}
```
"#;
    let mut live = runtime(source, (240, 200));
    assert_eq!(row_of(&live, "list", "first").height(), 24.0);
    let tree = &live.program.authored.tree;
    let bindings = scene::bindings::BindingSet::from_resolved(tree);
    let edited = scene::bindings::reevaluate(tree, &bindings, "model.fit", &json!(true)).unwrap();
    let next = Arc::new(Content {
        lists: crate::templates::validate_templates(&edited.tree).unwrap(),
        tree: edited.tree,
        revision: 2,
        frame: None,
        dialog: false,
    });
    assert!(live.program.refresh(Some(next), None));
    live.tick();
    let loaded = runtime(&source.replace("\"fit\":false", "\"fit\":true"), (240, 200));
    assert_eq!(row_of(&loaded, "list", "first").height(), 10.0);
    assert_eq!(
        row_of(&live, "list", "first"),
        row_of(&loaded, "list", "first"),
    );
}
