// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[test]
fn same_inner_id_routes_to_its_own_parent_in_both_hosts() {
    let source = r#"---
scene: 1
name: nested
citizen: test
---
```mix
root: {widget:list, rows:[{id:a, entries:[{id:open,name:Alpha}]},{id:b, entries:[{id:open,name:Beta}]}], row:group, row_height:48, scroll:false}
group: {widget:column, children:[actions], motion:false}
actions: {widget:list, rows:"= $item.entries", row:tile, row_height:32, on_click:pick, scroll:false}
tile: {widget:row, children:[caption], height:32, motion:false}
caption: {widget:text, text:"= $item.name"}
```
"#;
    for app in [false, true] {
        let (mut panel, ctx) = settle(source);
        let mut inline = viu::view::SceneView::new(source).unwrap();
        let mut target = egui::Pos2::ZERO;
        for frame in 0..5 {
            let mut raw = egui::RawInput {
                // Release on the next frame, within egui's click interval.
                time: Some(10. + frame as f64 / 60.),
                ..Default::default()
            };
            if frame >= 2 {
                raw.events.push(egui::Event::PointerMoved(target));
            }
            if frame >= 3 {
                raw.events.push(egui::Event::PointerButton {
                    pos: target,
                    pressed: frame == 3,
                    button: egui::PointerButton::Primary,
                    modifiers: Default::default(),
                });
            }
            let mut events = Vec::new();
            let out = ctx.run_ui(raw, |ui| {
                if app {
                    events.extend(inline.show(ui).into_iter().map(|event| event.body));
                } else {
                    let mut emitted = Vec::new();
                    panel.show(ui, &mut emitted);
                    events.extend(emitted.iter().filter_map(event_of).map(|(_, _, body)| body));
                }
            });
            let (pos, galley) = painted(&out, "Beta");
            target = pos + galley.size() / 2.;
            assert!(target.y > painted(&out, "Alpha").0.y);
            out.drop_without_applying_deltas();
            assert_eq!(
                events.len(),
                usize::from(frame == 4),
                "app={app} frame={frame} pos={target:?} cells={:?} events={events:?}",
                panel.layout.instances
            );
            if frame == 4 {
                assert_eq!(events[0]["node"], "actions");
                assert_eq!(events[0]["item"]["id"], "open");
                assert_eq!(events[0]["item"]["name"], "Beta");
                assert_eq!(events[0]["ancestors"], json!([{"list":"root","item":"b"}]));
            }
        }
    }
}

#[test]
fn horizontal_cells_share_gaps_caps_and_rounding_in_both_hosts() {
    for count in [3, 20, 30] {
        let items = (0..count)
            .map(|i| {
                let cap = if i < 2 { 8 + i * 2 } else { 400 };
                format!(r#"{{id:"r{i}",cap:{cap}}}"#)
            })
            .collect::<Vec<_>>()
            .join(",");
        let source = format!(
            r#"---
scene: 1
name: segments
citizen: test
---
```mix
root: {{widget:list, flow:horizontal, gap:2, row_height:18, row:tile, rows:[{items}], on_click:pick}}
tile: {{widget:row, children:[], min_width:4, max_width:"= $item.cap", grow:1, basis:4, min_height:18, max_height:18, motion:false}}
```
"#
        );
        let (mut panel, panel_ctx) = settle(&source);
        work::take();
        frame(&mut panel, &panel_ctx, 400., 1.).drop_without_applying_deltas();
        let [_, _, text, layouts] = work::take();
        assert_eq!((text, layouts), (0, 0));
        let mut inline = viu::view::SceneView::new(&source).unwrap();
        let ctx = egui::Context::default();
        for _ in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400., 240.),
                    )),
                    ..Default::default()
                },
                |ui| {
                    inline.show(ui);
                },
            )
            .drop_without_applying_deltas();
        }
        let mut edge = 0.;
        for i in 0..count {
            let cell = panel.layout.instances["root"][&format!("r{i}")];
            let app = inline.geometry[&format!("r{i}#tile")];
            assert_eq!((cell.left(), cell.width()), (app.left(), app.width()));
            assert_eq!(cell.left(), edge);
            if i < 2 {
                assert_eq!(cell.width(), 8. + i as f32 * 2.);
            }
            edge = cell.right() + 2.;
        }
        assert_eq!(edge - 2., 400.);
    }
}

const LABEL: &str = r#"---
scene: 1
name: label
citizen: test
model: {"label":"Short"}
---
```mix
root: {widget: row, children: [label, extra], gap: "design.space_sm"}
label: {widget: text, text: "= $model.label"}
extra: {widget: text, text: "Extra", hidden: true}
```
"#;

fn draw(scene: &mut SceneUi, ctx: &egui::Context, width: f32, scale: f32) -> usize {
    frame(scene, ctx, width, scale).drop_without_applying_deltas();
    work::SCENE_LAYOUTS.take()
}

fn frame(scene: &mut SceneUi, ctx: &egui::Context, width: f32, scale: f32) -> egui::FullOutput {
    let mut raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 240.),
        )),
        ..Default::default()
    };
    raw.viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .native_pixels_per_point = Some(scale);
    work::SCENE_LAYOUTS.set(0);
    ctx.run_ui(raw, |ui| scene.show(ui, &mut Vec::new()))
}

fn painted(out: &egui::FullOutput, label: &str) -> (egui::Pos2, Arc<egui::Galley>) {
    out.shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.job.text == label => Some((t.pos, t.galley.clone())),
            _ => None,
        })
        .unwrap()
}

fn settle(source: &str) -> (SceneUi, egui::Context) {
    let mut scene = SceneUi::new(content(source, None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    for _ in 0..3 {
        draw(&mut scene, &ctx, 400., 1.);
    }
    assert_eq!(draw(&mut scene, &ctx, 400., 1.), 0);
    (scene, ctx)
}

#[test]
fn replacement_binding_and_visibility_expire_the_previous_geometry() {
    let (mut scene, ctx) = settle(LABEL);
    let width = scene.layout.nodes["label"].width();
    assert!(!scene.layout.nodes.contains_key("extra"));
    let replace = |scene: &mut SceneUi, source: &str| {
        scene.update(SceneMessage::Replace(content(source, None, false)));
        assert_eq!(draw(scene, &ctx, 400., 1.), 1);
        assert_eq!(draw(scene, &ctx, 400., 1.), 0);
    };
    // A different document, then only a binding, at the same revision.
    let next = LABEL.replace("name: label", "name: next");
    replace(&mut scene, &next);
    replace(&mut scene, &next.replace("Short", "A much longer label"));
    assert!(scene.layout.nodes["label"].width() > width);
    Arc::make_mut(&mut scene.content).tree.nodes["extra"].ports["hidden"] = json!(false);
    assert_eq!(draw(&mut scene, &ctx, 400., 1.), 1);
    assert!(scene.layout.nodes.contains_key("extra"));
}

#[test]
fn resolved_picture_can_disappear_and_return_without_a_new_revision() {
    let (mut scene, ctx) = settle(
        r#"---
scene: 1
name: panel
citizen: test
---
```mix
root: {widget: row, children: [launcher_text]}
launcher_text: {widget: text, text: "Apps"}
launcher_icon: {widget: image, src: "brand:cyclops", w: 28, h: 28}
```
"#,
    );
    let resolved = scene.images.clone();
    assert!(scene.layout.nodes.contains_key("launcher_icon"));
    for (images, present) in [(Default::default(), false), (resolved, true)] {
        scene.set_images(images);
        assert_eq!(draw(&mut scene, &ctx, 400., 1.), 1);
        assert_eq!(scene.layout.nodes.contains_key("launcher_icon"), present);
        assert_eq!(scene.layout.nodes.contains_key("launcher_text"), !present);
        assert_eq!(draw(&mut scene, &ctx, 400., 1.), 0);
    }
}

#[test]
fn fit_and_paint_keep_separate_results_across_an_unchanged_refresh() {
    let (mut scene, ctx) = settle(LABEL);
    for expected in [1, 0, 0] {
        assert!(scene.refresh(Some(scene.authored.clone()), None));
        work::SCENE_LAYOUTS.set(0);
        ctx.run_ui(Default::default(), |_| {
            let fit = scene.fit_layout(&ctx, 320.);
            assert!(fit.nodes["label"].is_positive());
        })
        .drop_without_applying_deltas();
        assert_eq!(work::SCENE_LAYOUTS.take(), expected);
        assert_eq!(draw(&mut scene, &ctx, 400., 1.), 0);
    }
}

#[test]
fn width_and_monitor_scale_expire_layout_independently() {
    let (mut scene, ctx) = settle(LABEL);
    for (width, scale) in [(680., 1.), (680., 1.5), (400., 1.5)] {
        let output = frame(&mut scene, &ctx, width, scale);
        assert_eq!(work::SCENE_LAYOUTS.take(), 1);
        assert_eq!(scene.layout.nodes["root"].width(), width);
        let (_, galley) = painted(&output, "Short");
        assert_eq!(galley.pixels_per_point, scale);
        assert!((scene.layout.nodes["label"].width() - galley.size().x).abs() < 1.);
        output.drop_without_applying_deltas();
        assert_eq!(draw(&mut scene, &ctx, width, scale), 0);
    }
}

#[test]
fn text_scale_density_and_font_installation_each_expire_layout() {
    let (mut scene, ctx) = settle(&LABEL.replace("hidden: true", "hidden: false"));
    let mut metrics = Vec::new();
    for (scale, density, weight) in [
        (1., 1., 400),
        (1.5, 1., 400),
        (1.5, 1.2, 400),
        (1.5, 1.2, 700),
    ] {
        let mut desktop = settings::Desktop::default();
        desktop.ui.text_scale = scale;
        desktop.ui.density = density;
        desktop.appearance.font_weight = Some(weight);
        let look = crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap();
        scene.apply_appearance(Arc::new(look));
        assert!(draw(&mut scene, &ctx, 400., 1.) > 0);
        // Fonts installed inside show bind on the next pass.
        draw(&mut scene, &ctx, 400., 1.);
        let output = frame(&mut scene, &ctx, 400., 1.);
        assert_eq!(work::SCENE_LAYOUTS.take(), 0);
        let (_, galley) = painted(&output, "Short");
        let label = scene.layout.nodes["label"];
        assert!((label.width() - galley.size().x).abs() < 1.);
        metrics.push((
            galley.size().x,
            scene.layout.nodes["extra"].left() - label.right(),
        ));
        output.drop_without_applying_deltas();
    }
    assert!(metrics[1].0 > metrics[0].0);
    assert!(metrics[2].1 > metrics[1].1);
    assert_ne!(metrics[3].0, metrics[2].0);
    // A font replacement outside SceneUi changes neither look nor scale.
    ctx.set_fonts(egui::FontDefinitions::default());
    assert_eq!(draw(&mut scene, &ctx, 400., 1.), 1);
    assert_eq!(draw(&mut scene, &ctx, 400., 1.), 0);
}

#[test]
fn scrolling_moves_open_list_cells_without_solving_again() {
    let mut scene = SceneUi::new(content(&volume_list_source(12, true), None, false));
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    for _ in 0..3 {
        edge_pass(&mut scene, &ctx, 600., vec![]).drop_without_applying_deltas();
    }
    let area = scene.layout.lists["v_outs"].rect;
    let before = edge_pass(&mut scene, &ctx, 600., vec![]);
    let y = painted(&before, "Device 3").0.y;
    before.drop_without_applying_deltas();
    work::SCENE_LAYOUTS.set(0);
    let after = edge_pass(&mut scene, &ctx, 600., wheel_at(area.center(), 32.));
    assert_eq!(work::SCENE_LAYOUTS.take(), 0);
    let offset = scene.scrolled("v_outs");
    assert!(offset > 0.);
    assert!((painted(&after, "Device 3").0.y - (y - offset)).abs() < 1.);
    after.drop_without_applying_deltas();
}

#[test]
fn held_thumb_tracks_changed_rows_and_settles_across_scale_changes() {
    let (mut scene, ctx) = settle(&volume_list_source(20, true));
    edge_pass(&mut scene, &ctx, 600., vec![]).drop_without_applying_deltas();
    let area = &scene.layout.lists["v_outs"];
    let start = super::super::paint::scroll_bar(
        area.rect,
        area.content_height,
        0.,
        &scene.panel.scroll,
        (true, false),
    )
    .thumb
    .center();
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: Default::default(),
    };
    let pass = |scene: &mut SceneUi, events| {
        edge_pass(scene, &ctx, 600., events).drop_without_applying_deltas();
    };
    pass(&mut scene, vec![egui::Event::PointerMoved(start)]);
    pass(&mut scene, vec![button(start, true)]);
    let at = start + egui::vec2(0., 25.);
    pass(&mut scene, vec![egui::Event::PointerMoved(at)]);
    assert!(scene.scrolled("v_outs") > 0.);
    for count in [500, 12] {
        scene.update(SceneMessage::Replace(content(
            &volume_list_source(count, true),
            None,
            false,
        )));
        pass(&mut scene, vec![egui::Event::PointerMoved(at)]);
        assert_eq!(scene.layout.instances["v_outs"].len(), count);
        let area = &scene.layout.lists["v_outs"];
        assert!(scene.scrolled("v_outs") > 0.);
        assert!(scene.scrolled("v_outs") <= area.max_scroll());
    }
    pass(&mut scene, vec![button(at, false)]);
    let mut desktop = settings::Desktop::default();
    desktop.ui.text_scale = 1.5;
    desktop.ui.density = 1.2;
    let look = crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap();
    scene.apply_appearance(Arc::new(look));
    for _ in 0..4 {
        pass(&mut scene, vec![]);
    }
    assert!(scene.scrolled("v_outs") > 0.);
    work::take();
    pass(&mut scene, vec![]);
    let [_, _, text, layouts] = work::take();
    assert_eq!((text, layouts), (0, 0));
}

#[test]
fn taller_than_view_cell_has_one_visible_hit_and_scrollable_remainder() {
    let source = volume_list_source(1, true).replace(
        "row_height: 36",
        "row_height: 720, max_height: 120, on_context:menu",
    );
    let (mut scene, ctx) = settle(&source);
    edge_pass(&mut scene, &ctx, 240., vec![]).drop_without_applying_deltas();
    let area = scene.layout.lists["v_outs"].clone();
    assert!(area.max_scroll() >= 600.);
    edge_pass(
        &mut scene,
        &ctx,
        240.,
        wheel_at(area.viewport.center(), 64.),
    )
    .drop_without_applying_deltas();
    assert!(scene.scrolled("v_outs") > 0.);
    let row = scene.layout.placed.iter().find(|p| p.cell).unwrap();
    let (rect, clip) = row.scrolled(&scene.layout, &scene.scroll, area.viewport);
    assert_eq!(
        (viu::list_cells::Cell { rect, clip }).visible(),
        area.viewport
    );
    for button in [egui::PointerButton::Primary, egui::PointerButton::Secondary] {
        assert_eq!(
            panel_click(&mut scene, &ctx, area.viewport.center(), button).len(),
            1
        );
        assert!(
            panel_click(
                &mut scene,
                &ctx,
                area.viewport.center_bottom() + egui::vec2(0., 8.),
                button
            )
            .is_empty()
        );
    }
}

fn panel_click(
    scene: &mut SceneUi,
    ctx: &egui::Context,
    pos: egui::Pos2,
    button: egui::PointerButton,
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    for pressed in [None, None, Some(true), Some(false)] {
        let mut events = vec![egui::Event::PointerMoved(pos)];
        if let Some(pressed) = pressed {
            events.push(egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Default::default(),
            });
        }
        ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400., 240.),
                )),
                ..Default::default()
            },
            |ui| {
                let mut messages = Vec::new();
                scene.show(ui, &mut messages);
                out.extend(
                    messages
                        .iter()
                        .filter_map(event_of)
                        .map(|(_, _, body)| body),
                );
            },
        )
        .drop_without_applying_deltas();
    }
    out
}

const STATIC_GAP: &str = r#"---
scene: 1
name: static-gap
citizen: test
---
```mix
root: {widget:row, children:[box], on_click:outer, motion:false}
box: {widget:column, children:[actions]}
actions: {widget:list, rows:[{id:a},{id:b}], row:tile, row_height:32, gap:16, on_click:inner}
tile: {widget:text, text:Go}
```
"#;

#[test]
fn static_row_list_gap_does_not_activate_the_parent() {
    let (mut scene, ctx) = settle(STATIC_GAP);
    let first = scene.layout.instances["actions"]["a"];
    let primary = egui::PointerButton::Primary;
    let hit = panel_click(&mut scene, &ctx, first.center(), primary);
    assert_eq!(hit[0]["node"], "actions");
    let gap = first.center_bottom() + egui::vec2(0., 8.);
    assert!(scene.layout.nodes["root"].contains(gap));
    assert!(panel_click(&mut scene, &ctx, gap, primary).is_empty());
}

#[test]
fn static_row_list_gap_in_app_preserves_child_priority() {
    let ctx = egui::Context::default();
    let mut view = viu::view::SceneView::new(STATIC_GAP).unwrap();
    let mut pass = |events| {
        let mut commands = Vec::new();
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                commands.extend(view.show(ui).into_iter().map(|event| event.command));
            },
        )
        .drop_without_applying_deltas();
        (view.geometry["a#tile"], commands)
    };
    pass(vec![]);
    let first = pass(vec![]).0;
    for (pos, expected) in [
        (first.center(), vec!["inner"]),
        (first.center_bottom() + egui::vec2(0., 8.), vec![]),
    ] {
        let press = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Default::default(),
        };
        pass(vec![egui::Event::PointerMoved(pos)]);
        pass(vec![press(true)]);
        assert_eq!(pass(vec![press(false)]).1, expected);
    }
}

#[test]
fn tab_skips_context_only_rows_but_secondary_still_opens_the_menu() {
    let source = r#"---
scene: 1
name: context-only
citizen: test
---
```mix
root: {widget:list, row:tile, rows:[{id:one},{id:two}], on_context:menu, scroll:false, row_height:48}
tile: {widget:row, children:[child], min_width:240, height:48, motion:false}
child: {widget:button, label:Go, on_click:go}
```
"#;
    check_row_keys(source, "go", "child", true);
}

#[test]
fn tab_reaches_the_row_that_owns_the_action_in_both_hosts() {
    for root in [false, true] {
        let template = if root {
            "tile: {widget:row, children:[label], on_click:pick, height:40}"
        } else {
            "tile: {widget:column, children:[inner]}\ninner: {widget:row, children:[label], on_click:pick, height:40}"
        };
        let source = r#"---
scene: 1
name: own-action
citizen: test
---
```mix
root: {widget:list, row:tile, rows:[{id:one},{id:two}], scroll:false, row_height:48}
TEMPLATE
label: {widget:text, text:Pick}
```
"#
        .replace("TEMPLATE", template);
        check_row_keys(&source, "pick", if root { "tile" } else { "inner" }, false);
    }
}

type RowEvents = Vec<(String, serde_json::Value)>;

mod presses;
mod row_hits;

fn row_pass(
    source: &str,
    app: bool,
    ctx: &egui::Context,
) -> impl FnMut(Vec<egui::Event>) -> (egui::FullOutput, RowEvents) {
    row_pass_with_overlay(source, app, ctx, |_| {})
}

fn row_pass_with_overlay(
    source: &str,
    app: bool,
    ctx: &egui::Context,
    overlay: impl Fn(&egui::Context),
) -> impl FnMut(Vec<egui::Event>) -> (egui::FullOutput, RowEvents) {
    let mut scene = SceneUi::new(content(source, None, false));
    scene.setup(ctx);
    let mut view = viu::view::SceneView::new(source).unwrap();
    move |events| {
        let mut commands = Vec::new();
        let raw = egui::RawInput {
            events,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400., 240.),
            )),
            ..Default::default()
        };
        let out = ctx.run_ui(raw, |ui| {
            if app {
                commands.extend(
                    view.show(ui)
                        .into_iter()
                        .map(|event| (event.command, event.body)),
                );
            } else {
                let mut emit = Vec::new();
                scene.show(ui, &mut emit);
                for message in &emit {
                    if let SceneMessage::Menu(route, _, entries) = message {
                        // The panel passes this route to the window menu.
                        let command = entries[0].row().unwrap().id.as_deref().unwrap();
                        commands.push((
                            command.to_owned(),
                            json!({"node":route.node,"item":route.item}),
                        ));
                    } else if let Some((_, command, body)) = event_of(message) {
                        commands.push((command.to_owned(), body));
                    }
                }
            }
            overlay(ui.ctx());
        });
        (out, commands)
    }
}

const CARD: &str = r#"---
scene: 1
name: card
citizen: test
---
```mix
root: {widget:column, children:[outer]}
outer: {widget:row, children:[title,inner], on_click:card, gap:20, height:44, motion:false}
title: {widget:text, text:Card}
inner: {widget:row, children:[label], on_click:close, motion:false}
label: {widget:text, text:Close}
```
"#;

fn label_centre(out: &egui::FullOutput, label: &str) -> egui::Pos2 {
    let (pos, text) = painted(out, label);
    pos + text.size() / 2.
}

fn primary(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    }
}

#[test]
fn card_click_reaches_each_action_in_both_hosts() {
    for app in [false, true] {
        let ctx = egui::Context::default();
        let mut frame = row_pass(CARD, app, &ctx);
        frame(vec![]).0.drop_without_applying_deltas();
        for (label, command, node) in [("Close", "close", "inner"), ("Card", "card", "outer")] {
            let (out, _) = frame(vec![]);
            let pos = label_centre(&out, label);
            out.drop_without_applying_deltas();
            frame(vec![egui::Event::PointerMoved(pos)])
                .0
                .drop_without_applying_deltas();
            let mut events = Vec::new();
            for pressed in [true, false] {
                let (out, emitted) = frame(vec![primary(pos, pressed)]);
                out.drop_without_applying_deltas();
                events.extend(emitted);
            }
            assert_eq!(events.len(), 1, "app={app} label={label} {events:?}");
            assert_eq!(events[0].0, command, "app={app} label={label}");
            assert_eq!(events[0].1["node"], node);
        }
    }
}

#[test]
fn card_hover_crosses_child_without_leaving_in_both_hosts() {
    let source = CARD
        .replace(
            "widget:column, children:[outer]",
            "widget:list, row:outer, rows:[{id:one}], row_height:44, scroll:false, on_click:pick",
        )
        .replace("on_click:card", "on_hover:arrive, on_leave:depart");
    let mut visits = Vec::new();
    for app in [false, true] {
        let ctx = egui::Context::default();
        let mut frame = row_pass(&source, app, &ctx);
        frame(vec![]).0.drop_without_applying_deltas();
        let (out, _) = frame(vec![]);
        let title = label_centre(&out, "Card");
        let inner = label_centre(&out, "Close");
        out.drop_without_applying_deltas();
        let mut commands = Vec::new();
        for pos in [title, inner, title, egui::pos2(250., 190.)] {
            let (out, events) = frame(vec![egui::Event::PointerMoved(pos)]);
            out.drop_without_applying_deltas();
            commands.push(
                events
                    .into_iter()
                    .map(|(cmd, _)| cmd)
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        visits.push(commands);
    }
    assert_eq!(visits, [["arrive", "", "", "depart"]; 2]);
}

fn copy_row_text(app: bool, condition: &str) -> Option<String> {
    let source = r#"---
scene: 1
name: selection
citizen: test
---
```mix
root: {widget:column, children:[rows,host]}
host: {widget:dock, children:[header], placements:{header:{edge:fill}}}
header: {widget:column, window_slot:extra, children:[]}
rows: {widget:list, row:tile, rows:[{id:one}], row_height:44, scroll:false}
tile: {widget:row, children:[title,part], height:44, motion:false}
title: {widget:text, text:Selectable}
part: {widget:row, children:[action]CONDITION}
action: {widget:row, children:[], on_click:open}
```
"#
    .replace("CONDITION", condition);
    let source = if condition.is_empty() {
        source.replace(", on_click:open", "")
    } else {
        source
    };
    copy_selection(&source, app)
}

fn copy_selection(source: &str, app: bool) -> Option<String> {
    let ctx = egui::Context::default();
    let mut frame = row_pass(source, app, &ctx);
    frame(vec![]).0.drop_without_applying_deltas();
    let (out, _) = frame(vec![]);
    let (pos, text) = painted(&out, "Selectable");
    let rect = egui::Rect::from_min_size(pos, text.size());
    out.drop_without_applying_deltas();
    let start = rect.left_center() + egui::vec2(1., 0.);
    let end = rect.right_center() - egui::vec2(1., 0.);
    for event in [
        egui::Event::PointerMoved(start),
        primary(start, true),
        egui::Event::PointerMoved(end),
        primary(end, false),
    ] {
        frame(vec![event]).0.drop_without_applying_deltas();
    }
    let (out, _) = frame(vec![egui::Event::Copy]);
    let copied = out
        .platform_output
        .commands
        .iter()
        .find_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        });
    out.drop_without_applying_deltas();
    copied
}

fn check_row_selection(condition: &str) {
    for app in [false, true] {
        let plain = copy_row_text(app, "");
        // Shell labels are painted galleys. Only inline labels support selection.
        assert_eq!(plain.as_deref(), app.then_some("Selectable"));
        assert_eq!(copy_row_text(app, condition), plain, "app={app}");
    }
}

#[test]
fn card_hidden_action_preserves_plain_selection() {
    check_row_selection(", hidden:true");
}

#[test]
fn card_unmounted_action_preserves_plain_selection() {
    check_row_selection(", slot_only:extra");
}

#[test]
fn inner_row_click_and_space_agree_in_both_hosts() {
    let source = r#"---
scene: 1
name: row-actions
citizen: test
---
```mix
root: {widget:list, row:tile, rows:[{id:one}], scroll:false, row_height:48, on_click:pick, on_context:menu}
tile: {widget:row, children:[label,inner], height:48, gap:20, motion:false}
label: {widget:text, text:Item}
inner: {widget:row, children:[caption], on_click:details, on_hover:over, on_leave:away, motion:false EXTRA}
caption: {widget:text, text:Details}
```
"#;
    for app in [false, true] {
        for (extra, menu, owner) in [
            ("", "menu", "root"),
            (", on_context:options", "options", "inner"),
        ] {
            let source = source.replace(" EXTRA", extra);
            let ctx = egui::Context::default();
            let mut frame = row_pass(&source, app, &ctx);
            frame(vec![]).0.drop_without_applying_deltas();
            let (out, _) = frame(vec![]);
            let outer = label_centre(&out, "Item");
            let inner = label_centre(&out, "Details");
            out.drop_without_applying_deltas();
            let mut pass = |event| {
                let (out, events) = frame(event);
                out.drop_without_applying_deltas();
                events
            };
            let check = |events: RowEvents, command: &str, node: &str| {
                assert_eq!(
                    events.len(),
                    1,
                    "app={app} expected={command} got={events:?}"
                );
                assert_eq!(events[0].0, command, "app={app}");
                assert_eq!(events[0].1["node"], node);
                assert_eq!(events[0].1["item"]["id"], "one");
            };
            let key = |key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            };
            // Locate the inner stop by its bounds, independent of Tab order.
            for _ in 0..2 {
                pass(vec![key(egui::Key::Tab)]);
                pass(vec![]);
                let hit = ctx
                    .read_response(ctx.memory(|m| m.focused()).unwrap())
                    .unwrap();
                if hit.rect.contains(inner) && !hit.rect.contains(outer) {
                    break;
                }
            }
            check(pass(vec![key(egui::Key::Space)]), "details", "inner");
            let mut click = |pos, button| {
                let press = |pressed| egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: Default::default(),
                };
                let moved = pass(vec![egui::Event::PointerMoved(pos)]);
                let mut events = pass(vec![press(true)]);
                events.extend(pass(vec![press(false)]));
                (moved, events)
            };
            let (_, picked) = click(outer, egui::PointerButton::Primary);
            check(picked, "pick", "root");
            let (over, details) = click(inner, egui::PointerButton::Primary);
            check(details, "details", "inner");
            check(over, "over", "inner");
            let (_, context) = click(inner, egui::PointerButton::Secondary);
            check(context, menu, owner);
            check(
                pass(vec![egui::Event::PointerMoved(outer)]),
                "away",
                "inner",
            );
        }
    }
}

fn check_row_keys(source: &str, command: &str, owner: &str, menu: bool) {
    for app in [false, true] {
        let ctx = egui::Context::default();
        let mut frame = row_pass(source, app, &ctx);
        let mut pass = |events| {
            let (out, commands) = frame(events);
            out.drop_without_applying_deltas();
            commands
        };
        let key = |key, shift| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers {
                shift,
                ..Default::default()
            },
        };
        pass(vec![]);
        pass(vec![]);
        let focused = || ctx.memory(|m| m.focused());
        assert_eq!(focused(), None);
        let mut stops = Vec::new();
        for (shift, item) in [(false, "one"), (false, "two"), (true, "one")] {
            pass(vec![key(egui::Key::Tab, shift)]);
            pass(vec![]);
            stops.push(focused().unwrap_or_else(|| panic!("no focus app={app} owner={owner}")));
            let events = pass(vec![key(egui::Key::Enter, false)]);
            assert_eq!(events.len(), 1, "app={app} owner={owner} item={item}");
            assert_eq!(events[0].0, command);
            assert_eq!(events[0].1["node"], owner);
            assert_eq!(events[0].1["item"]["id"], item);
        }
        assert_ne!(stops[0], stops[1]);
        assert_eq!(stops[0], stops[2]);
        if !menu {
            continue;
        }
        let pos = egui::pos2(180., 15.);
        let click = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Secondary,
            modifiers: Default::default(),
        };
        pass(vec![egui::Event::PointerMoved(pos)]);
        pass(vec![click(true)]);
        let events = pass(vec![click(false)]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, "menu", "app={app}");
    }
}

#[test]
fn inner_gap_owns_click_and_wheel() {
    let source = r#"---
scene: 1
name: gaps
citizen: test
---
```mix
root: {widget:list, row:group, row_height:100, rows:[{id:first},{id:last}], max_height:140, on_click:outer}
group: {widget:column, children:[actions], motion:false}
actions: {widget:list, rows:[{id:a},{id:b},{id:c},{id:d}], row:tile, row_height:32, gap:16, max_height:90, on_click:inner}
tile: {widget:text, text:Go}
```
"#;
    let (mut scene, ctx) = settle(source);
    let key = viu::templates::nested_key("root", "first", "actions");
    let gap = scene.layout.instances[&key]["a"].center_bottom() + egui::vec2(0., 8.);
    let hits = panel_click(&mut scene, &ctx, gap, egui::PointerButton::Primary);
    let mut offsets = std::collections::BTreeMap::new();
    viu::list_cells::scroll(
        &scene.layout,
        &mut offsets,
        egui::Rect::EVERYTHING,
        Some(gap),
        -12.,
    );
    let scroll_id = scene
        .layout
        .placed
        .iter()
        .find(|p| p.id == "actions" && !p.cell)
        .unwrap()
        .scroll_id();
    assert_eq!(
        offsets.get(scroll_id),
        Some(&12.),
        "{gap:?} {:?} {hits:?}",
        scene.layout.lists
    );
    assert!(hits.is_empty(), "{hits:?}");
}

#[test]
fn nested_images_are_prepared_on_first_visible_paint() {
    let source = r#"---
scene: 1
name: pictures
citizen: test
---
```mix
root: {widget:list, row:group, row_height:48, rows:[ROWS], max_height:224}
group: {widget:column, children:[actions], motion:false}
actions: {widget:list, rows:[{id:one}], row:tile, row_height:32, scroll:false}
tile: {widget:image, src:"icon:bell", w:20, h:20}
```
"#
    .replace(
        "ROWS",
        &(0..500)
            .map(|i| format!("{{id:r{i}}}"))
            .collect::<Vec<_>>()
            .join(","),
    );
    let (mut scene, ctx) = settle(&source);
    assert_eq!(scene.images.len(), 5);
    let ids = |scene: &SceneUi| {
        scene
            .images
            .iter()
            .map(|(key, asset)| {
                let crate::images::Asset::Svg(svg) = asset else {
                    panic!("expected bell")
                };
                (key.clone(), svg.id)
            })
            .collect::<Vec<_>>()
    };
    let first = ids(&scene);
    crate::images::REQUESTS.set(0);
    // The first five images remain visible until the sixth row enters.
    for offset in 0..16 {
        scene.scroll.insert("root".into(), offset as f32);
        draw(&mut scene, &ctx, 400., 1.);
        assert_eq!(ids(&scene), first, "offset={offset}");
        assert_eq!(crate::images::REQUESTS.get(), 0);
    }
    scene.scroll.insert("root".into(), 48. * 100.);
    draw(&mut scene, &ctx, 400., 1.);
    assert!(
        scene
            .images
            .keys()
            .any(|(list, _, _)| list == &viu::templates::nested_key("root", "r100", "actions"))
    );
    for start in (0..500).step_by(5) {
        scene.scroll.insert("root".into(), 48. * start as f32);
        draw(&mut scene, &ctx, 400., 1.);
        assert_eq!(scene.images.len(), 5, "start={start}");
    }
}

#[test]
fn row_picture_miss_does_not_mask_a_new_source_at_the_same_key() {
    let source = r#"---
scene: 1
name: new-icon
citizen: test
---
```mix
root: {widget:list, row:tile, rows:[{id:one}], row_height:48}
tile: {widget:image, src:"icon:no-such-icon", w:20, h:20}
```
"#;
    let (mut scene, ctx) = settle(source);
    assert_eq!(scene.missing_images.len(), 1);
    // Exercise paint's own stamp check without refresh clearing the table.
    scene.content = content(&source.replace("no-such-icon", "bell"), None, false);
    scene.missing_images.values_mut().next().unwrap().0 = 0.;
    crate::images::REQUESTS.set(0);
    draw(&mut scene, &ctx, 400., 1.);
    assert_eq!(crate::images::REQUESTS.get(), 1);
    assert!(scene.missing_images.is_empty());
    assert_eq!(scene.images.len(), 1);
}

#[test]
fn row_picture_retries_changed_file_without_a_revision() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("row.png");
    std::fs::write(&path, b"incomplete").unwrap();
    let source = r#"---
scene: 1
name: recovery
citizen: test
---
```mix
root: {widget:list, row:tile, rows:[{id:one},{id:two}], row_height:48, max_height:48}
tile: {widget:image, src:"file://FILE", w:20, h:20}
```
"#
    .replace("FILE", path.to_str().unwrap());
    let (mut scene, ctx) = settle(&source);
    assert!(scene.images.is_empty());
    assert_eq!(scene.missing_images.len(), 1);
    let pass = |scene: &mut SceneUi, time| {
        ctx.run_ui(
            egui::RawInput {
                time: Some(time),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400., 240.),
                )),
                ..Default::default()
            },
            |ui| scene.show(ui, &mut Vec::new()),
        )
        .drop_without_applying_deltas();
    };
    crate::images::REQUESTS.set(0);
    pass(&mut scene, 2.);
    assert_eq!(crate::images::REQUESTS.get(), 0);
    scene.scroll.insert("root".into(), 48.);
    pass(&mut scene, 3.);
    assert_eq!(scene.missing_images.len(), 1);
    std::fs::write(&path, include_bytes!("../../../tests/fixtures/icon.png")).unwrap();
    crate::images::REQUESTS.set(0);
    pass(&mut scene, 4.);
    assert_eq!(crate::images::REQUESTS.get(), 1);
    assert_eq!(scene.images.len(), 1);
    assert!(scene.missing_images.is_empty());
    crate::images::REQUESTS.set(0);
    pass(&mut scene, 6.);
    assert_eq!(crate::images::REQUESTS.get(), 0);
}
