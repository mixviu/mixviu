// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use viu::{
    bundle::Bundle,
    runtime::{Completion, Runtime},
};

fn done(runtime: &Runtime, wakes: &mpsc::Receiver<()>) -> Completion {
    wakes.recv_timeout(Duration::from_secs(10)).unwrap();
    let result = runtime.try_completion().unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    result
}
fn gallery() -> (Runtime, mpsc::Receiver<()>) {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/gallery"),
        &[],
    )
    .unwrap();
    assert_eq!(bundle.manifest.service, "gallery");
    assert_eq!(bundle.manifest.app(), "gallery");
    assert_eq!(bundle.manifest.app_id.as_deref(), Some("mix.gallery"));
    assert_eq!(bundle.manifest.window_app_id, bundle.manifest.app_id);
    assert_eq!(bundle.manifest.frame.as_deref(), Some("gold"));
    for command in [
        "app.describe",
        "gallery.describe",
        "gallery.actions",
        "gallery.execute",
    ] {
        assert!(bundle.manifest.commands.iter().any(|c| c == command));
    }
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    runtime.load(bundle.program).unwrap();
    assert_eq!(done(&runtime, &rx).model.unwrap()["serial"], 0);
    (runtime, rx)
}
fn call(
    runtime: &mut Runtime,
    wakes: &mpsc::Receiver<()>,
    command: &str,
    args: Value,
) -> Completion {
    runtime.event(command.into(), args).unwrap();
    done(runtime, wakes)
}
#[test]
fn motion_page_resolves_and_renders_from_the_real_mix_model() {
    let (mut runtime, wakes) = gallery();
    let model = call(
        &mut runtime,
        &wakes,
        "gallery.execute",
        json!({"id":"motion.page.show"}),
    )
    .model
    .unwrap();
    let source = include_str!("../../../apps/gallery/scene.mix");
    let mut view = viu::view::SceneView::with_model(source, model).unwrap();
    let ctx = egui::Context::default();
    for t in [0., 0.2, 1.] {
        ctx.run_ui(
            egui::RawInput {
                time: Some(t),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000., 1800.),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        )
        .drop_without_applying_deltas();
    }
    assert!(view.geometry.contains_key("motion-menu"));
    assert!(view.geometry.contains_key("motion-tabs"));
    let changed = call(
        &mut runtime,
        &wakes,
        "gallery.motion",
        json!({"node":"motion-row-toggle"}),
    )
    .model
    .unwrap();
    view.apply_model(changed).unwrap();
}

#[test]
fn icons_page_renders_the_live_catalogue_as_wrapping_themed_buttons() {
    let (mut runtime, wakes) = gallery();
    let actions = call(&mut runtime, &wakes, "gallery.actions", json!({}))
        .reply
        .unwrap()
        .body;
    for id in [
        "motion.page.widgets",
        "motion.page.show",
        "colours.page.show",
        "icons.page.show",
    ] {
        assert!(
            actions["actions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["id"] == id)
        );
    }
    let opened = call(
        &mut runtime,
        &wakes,
        "gallery.execute",
        json!({"id":"icons.page.show"}),
    );
    assert_eq!(opened.reply.unwrap().rc, 0);
    let model = opened.model.unwrap();
    assert_eq!(model["values"]["motion-pages"], "Icons");
    assert_eq!(model["icons"]["count"], icons::Icon::ALL.len());
    let rows = model["icons"]["rows"].as_array().unwrap();
    let mut names: Vec<_> = icons::Icon::ALL.iter().map(|icon| icon.name()).collect();
    names.sort_unstable();
    assert_eq!(
        rows.iter()
            .map(|row| row["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        names
    );
    assert_eq!(
        model["icons"]["heading"],
        format!("Icons · {} in the shared catalogue", names.len())
    );
    let mut document = scene::parse(include_str!("../../../apps/gallery/scene.mix")).unwrap();
    document.model = Some(model.clone());
    let tree = scene::resolve(&document).unwrap();
    let prepared = viu::templates::validate_templates(&tree).unwrap();
    for name in &names {
        let definition =
            &prepared["icons-grid"].instances[*name]["icons-button"].ports["definition"];
        assert_eq!(definition["properties"]["icon"], *name);
        assert_eq!(
            rows.iter().find(|row| row["name"] == *name).unwrap()["tooltip"],
            *name
        );
        assert_eq!(definition["label"], *name);
        assert_eq!(definition["properties"]["style"], "icon");
    }
    let mut heights = Vec::new();
    for width in [340., 740.] {
        let mut view = viu::view::SceneView::with_model(
            include_str!("../../../apps/gallery/scene.mix"),
            model.clone(),
        )
        .unwrap();
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        for frame in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    time: Some(frame as f64),
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 820.),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            )
            .drop_without_applying_deltas();
        }
        let mut previous = egui::Rect::NOTHING;
        let mut lines = 0;
        for name in &names {
            let tile = view.geometry[&format!("{name}#icons-tile")];
            assert!(tile.is_positive(), "missing {name}: {tile:?}");
            assert!(
                tile.right() <= width,
                "tile outside viewport: {name}: {tile:?}"
            );
            if tile.top() > previous.top() + 1. {
                lines += 1;
            }
            previous = tile;
        }
        assert!(lines > 1, "the catalogue must wrap");
        heights.push(view.geometry["icons-grid"].height());
    }
    assert!(
        heights[0] > heights[1],
        "narrow windows need more tile rows: {heights:?}"
    );
}

#[test]
fn icon_toolbar_wraps_so_every_button_shows_whole() {
    let (mut runtime, wakes) = gallery();
    let model = call(&mut runtime, &wakes, "gallery.state", json!({}))
        .reply
        .unwrap()
        .body;
    // The default window, and one so narrow that its only column is wider.
    for (width, lines) in [(740., 2), (410., 1)] {
        let mut view = viu::view::SceneView::with_model(
            include_str!("../../../apps/gallery/scene.mix"),
            model.clone(),
        )
        .unwrap();
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        let mut tops = Vec::new();
        for frame in 0..4 {
            let output = ctx.run_ui(
                egui::RawInput {
                    time: Some(frame as f64),
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 3000.),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            );
            tops = ["Copy", "Save", "Trash"]
                .iter()
                .filter_map(|name| {
                    output.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.text() == *name => {
                            let text = egui::Rect::from_min_size(t.pos, t.galley.size());
                            assert!(
                                frame < 3 || shape.clip_rect.contains_rect(text),
                                "{name} is cut off at {width}: {text:?} in {:?}",
                                shape.clip_rect
                            );
                            assert_eq!(t.galley.rows.len(), 1, "{name} is broken in two");
                            Some(text.top().round() as i32)
                        }
                        _ => None,
                    })
                })
                .collect();
            output.drop_without_applying_deltas();
        }
        assert_eq!(tops.len(), 3, "every button is drawn at {width}");
        tops.dedup();
        assert_eq!(tops.len(), lines, "lines of buttons at {width}: {tops:?}");
    }
}

#[test]
fn colours_page_accepts_resolved_rows_and_renders_swatches() {
    fn swatch(shape: &egui::Shape) -> bool {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().any(swatch),
            egui::Shape::Rect(rect) => {
                rect.fill == egui::Color32::from_rgb(238, 238, 238)
                    && (rect.rect.width() - 32.).abs() < 1.
                    && (rect.rect.height() - 32.).abs() < 1.
            }
            _ => false,
        }
    }
    fn paint_witness(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    paint_witness(shape, out);
                }
            }
            egui::Shape::Rect(rect) => out.push(format!("rect {:?} {:?}", rect.fill, rect.rect)),
            egui::Shape::Text(text) => out.push(format!("text {:?}", text.galley.text())),
            _ => {}
        }
    }
    let (mut runtime, wakes) = gallery();
    let mut model = call(&mut runtime, &wakes, "gallery.state", json!({}))
        .reply
        .unwrap()
        .body;
    model["values"]["motion-pages"] = json!("Colours");
    model["colours"]["rows"] = json!([{
        "id":"ink", "cells":[], "hex":"#eeeeeeff", "name":"ink   #eeeeeeff   derived",
        "lch":"L 0.9   C 0.01   H 20   α 1", "group":"Identical: ink, ink.muted",
        "badges":"ink / surface ratio 6.25 ≥ 7 FAIL", "failed":true
    }]);
    let mut view =
        viu::view::SceneView::with_model(include_str!("../../../apps/gallery/scene.mix"), model)
            .unwrap();
    let ctx = egui::Context::default();
    let mut painted_swatch = false;
    let mut witness = Vec::new();
    for t in [0., 0.2, 1., 2.] {
        let output = ctx.run_ui(
            egui::RawInput {
                time: Some(t),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000., 900.),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        );
        painted_swatch |= output.shapes.iter().any(|shape| swatch(&shape.shape));
        witness.clear();
        for shape in &output.shapes {
            paint_witness(&shape.shape, &mut witness);
        }
        output.drop_without_applying_deltas();
    }
    assert!(view.geometry.contains_key("colours-list"));
    assert!(
        painted_swatch,
        "resolved swatch pixels must be painted: {witness:?}; rows={:?}",
        view.model()["colours"]["rows"]
    );
}
#[test]
fn colours_tint_controls_fit_the_gallery_window() {
    let (mut runtime, wakes) = gallery();
    let mut model = call(&mut runtime, &wakes, "gallery.state", json!({}))
        .reply
        .unwrap()
        .body;
    model["values"]["motion-pages"] = json!("Colours");

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/gallery");
    let [width, height] = Bundle::load(&root, &[]).unwrap().manifest.size;
    let source = include_str!("../../../apps/gallery/scene.mix");
    for size in [egui::vec2(width, height), egui::vec2(740., 720.)] {
        let mut view = viu::view::SceneView::with_model(source, model.clone()).unwrap();
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        for frame in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    time: Some(frame as f64),
                    screen_rect: Some(window),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            )
            .drop_without_applying_deltas();
        }
        for id in [
            "colours-ink-wrap",
            "colours-border-wrap",
            "colours-ink",
            "colours-border",
            "colours-reset",
        ] {
            let rect = view.geometry[id];
            assert!(
                rect.is_positive() && window.contains_rect(rect),
                "{id} must fit in {window:?}, got {rect:?}"
            );
        }
    }
}

#[test]
fn colours_page_uses_the_viewport_and_scrolls_all_33_mixed_height_roles() {
    use viu::runtime::Program;

    let document = design::parse_design_source(
        design::SourceIdentity::new("gallery-colours-layout"),
        design::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    let palette = design::palette::detail_palette(
        &document,
        &design::DesignContext {
            scheme: design::Scheme::Crimson,
            mode: design::Mode::Dark,
            ..Default::default()
        },
        &design::geometry::Geometry::default(),
        &design::derive::FrostedGlass::default(),
        true,
    )
    .unwrap();
    let detail = palette.detail.unwrap();
    assert!(detail.roles.len() >= 33);
    let (mut runtime, wakes) = gallery();
    let model = call(&mut runtime, &wakes, "gallery.state", json!({}))
        .reply
        .unwrap()
        .body;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/gallery");
    runtime
        .load(Program {
            path: root.join("colours-layout-probe.mix"),
            scene: "colours-layout".into(),
            citizen: "colours-layout".into(),
            source: "$c=require(\"colours.mix\")\non probe\nreply(0,json_encode($c.rows($event.args)))\nend\n".into(),
        })
        .unwrap();
    done(&runtime, &wakes);
    let rows = call(
        &mut runtime,
        &wakes,
        "probe",
        serde_json::to_value(detail).unwrap(),
    )
    .reply
    .unwrap()
    .body;
    let rows = rows.as_array().unwrap();
    // Preserve the captured 33-row case as the canonical catalogue grows,
    // and exercise every current role as well.
    for count in [33, rows.len()] {
        let rows = &rows[..count];
        let mut model = model.clone();
        model["values"]["motion-pages"] = json!("Colours");
        model["colours"]["rows"] = json!(rows);
        model["colours"]["status"] = json!(format!(
            "crimson / dark / normal · {count} roles · read only"
        ));
        // This is the app host's SceneView, rather than the furniture renderer.
        let mut view = viu::view::SceneView::with_model(
            include_str!("../../../apps/gallery/scene.mix"),
            model,
        )
        .unwrap();
        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.animation_time = 0.);
        let size = egui::vec2(740., 720.); // The captured desk window at logical scale.
        let mut reached = std::collections::BTreeSet::new();
        let mut row_heights = std::collections::BTreeSet::new();
        for frame in 0..100 {
            let output = ctx.run_ui(
                egui::RawInput {
                    time: Some(frame as f64),
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    events: if frame < 3 {
                        Vec::new()
                    } else {
                        vec![
                            egui::Event::PointerMoved(egui::pos2(size.x / 2., size.y - 40.)),
                            egui::Event::MouseWheel {
                                unit: egui::MouseWheelUnit::Point,
                                delta: egui::vec2(0., -100.),
                                modifiers: Default::default(),
                                source: egui::MouseWheelSource::Wheel,
                                phase: egui::TouchPhase::Move,
                            },
                        ]
                    },
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            );
            if frame >= 2 {
                let list = view.geometry["colours-list"];
                assert!(
                    list.height() > size.y,
                    "multiline roles must expand into the page scroll, not a capped inner viewport: {list:?}"
                );
                let mut previous_top = f32::NEG_INFINITY;
                let mut previous_bottom = f32::NEG_INFINITY;
                for row in rows {
                    let id = row["id"].as_str().unwrap();
                    let rect = view.geometry[&format!("{id}#colours-row")];
                    assert!(
                        rect.top() > previous_top && rect.top() >= previous_bottom - 0.1,
                        "overlapping role {id}: {rect:?}"
                    );
                    previous_top = rect.top();
                    previous_bottom = rect.bottom();
                    row_heights.insert(rect.height().round() as i32);
                    let swatch = view.geometry[&format!("{id}#colours-swatch")];
                    let first = if row["group"] == "" { "name" } else { "group" };
                    let first = view.geometry[&format!("{id}#colours-{first}")];
                    assert!(
                        (first.top() - swatch.top()).abs() < 4.0,
                        "{id}: the first line starts beside its swatch: {first:?} {swatch:?}"
                    );
                    let last = view.geometry[&format!("{id}#colours-badges")];
                    assert!(
                        rect.bottom() - last.bottom() > 5.0,
                        "{id}: space before the next role: {last:?} in {rect:?}"
                    );
                    for part in ["group", "name", "lch", "badges"] {
                        let text = row[part].as_str().unwrap();
                        if part == "group" && text.is_empty() {
                            continue;
                        }
                        let field = view.geometry[&format!("{id}#colours-{part}")];
                        assert!(
                            rect.expand(0.1).contains_rect(field),
                            "{id}/{part} escapes its measured row: {field:?} in {rect:?}"
                        );
                        if !text.is_empty()
                        && output.shapes.iter().any(|shape| {
                            matches!(&shape.shape, egui::Shape::Text(t)
                                if t.galley.text() == text
                                && shape.clip_rect.contains_rect(egui::Rect::from_min_size(t.pos, t.galley.size())))
                        })
                    {
                        reached.insert((id.to_owned(), part));
                    }
                    }
                }
            }
            output.drop_without_applying_deltas();
            if rows.iter().all(|row| {
                ["group", "name", "lch", "badges"].iter().all(|part| {
                    row[part].as_str().unwrap().is_empty()
                        || reached.contains(&(row["id"].as_str().unwrap().to_owned(), *part))
                })
            }) {
                break;
            }
        }
        assert!(
            row_heights.len() >= 3,
            "exercise mixed measured heights: {row_heights:?}"
        );
        for row in rows {
            for part in ["group", "name", "lch", "badges"] {
                assert!(
                    row[part].as_str().unwrap().is_empty()
                        || reached.contains(&(row["id"].as_str().unwrap().to_owned(), part)),
                    "{} / {part} was never painted fully inside its clip after scrolling",
                    row["id"]
                );
            }
        }
    }
}

#[test]
fn gallery_discovery_uses_the_admission_table_and_shared_action_ids() {
    let (mut runtime, wakes) = gallery();
    let describe = call(&mut runtime, &wakes, "app.describe", json!({}))
        .reply
        .unwrap();
    assert_eq!(describe.rc, 0);
    assert_eq!(describe.body["contract"], "ctk-app-control.v0");
    assert_eq!(describe.body["app"], "gallery");
    assert_eq!(
        call(&mut runtime, &wakes, "gallery.describe", json!({}))
            .reply
            .unwrap()
            .body,
        describe.body
    );
    let actions = call(&mut runtime, &wakes, "gallery.actions", json!({}))
        .reply
        .unwrap()
        .body;
    assert_eq!(describe.body["widgets"].as_array().unwrap().len(), 26);
    for definition in describe.body["widgets"].as_array().unwrap() {
        let widget = viu::widgets::Widget::decode(definition).unwrap();
        assert_eq!(definition["actions"], json!(widget.actions()));
        for action in widget.actions() {
            let id = format!("{}.{}", widget.id, action);
            let entry = actions["actions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["id"] == id)
                .unwrap();
            assert_eq!(entry["enabled"], true);
            assert!(entry["label"].is_string());
            assert!(entry["keys"].is_array());
        }
    }
    let changed = call(
        &mut runtime,
        &wakes,
        "gallery.execute",
        json!({"id":"slider.set","value":72}),
    );
    assert_eq!(changed.reply.unwrap().rc, 0);
    assert_eq!(changed.model.unwrap()["values"]["slider"], 72);
    let reset = call(
        &mut runtime,
        &wakes,
        "gallery.execute",
        json!({"id":"reset"}),
    );
    assert_eq!(reset.reply.unwrap().rc, 0);
    assert_eq!(reset.model.unwrap()["values"]["slider"], 35);
}
#[test]
fn gallery_mode_actions_coexist_with_widget_control_and_frame_events() {
    let (mut runtime, wakes) = gallery();
    for mode in ["dark", "light", "session"] {
        let id = format!("view.mode.{mode}");
        let changed = call(&mut runtime, &wakes, "gallery.execute", json!({"id":id}));
        assert_eq!(changed.reply.unwrap().rc, 0);
        let expected = if mode == "session" {
            Value::Null
        } else {
            json!(mode)
        };
        assert_eq!(changed.model.unwrap()["theme_choice"]["mode"], expected);
        let actions = call(&mut runtime, &wakes, "gallery.actions", json!({}))
            .reply
            .unwrap()
            .body;
        let actions = actions["actions"].as_array().unwrap();
        assert!(actions.iter().any(|a| a["id"] == "slider.set"));
        assert!(actions.iter().any(|a| a["id"] == "reset"));
        assert_eq!(actions.iter().filter(|a| a["checked"] == true).count(), 1);
        assert!(
            actions
                .iter()
                .any(|a| a["id"] == id && a["checked"] == true)
        );
        assert!(actions.iter().all(|a| a["keys"].is_array()));
        call(
            &mut runtime,
            &wakes,
            "viu.theme.changed",
            json!({"mode":"dark"}),
        );
        let state = call(&mut runtime, &wakes, "gallery.state", json!({}))
            .reply
            .unwrap()
            .body;
        assert_eq!(state["theme"]["mode"], expected);
        assert_eq!(state["theme"]["effective"]["mode"], "dark");
    }
    let frame = call(
        &mut runtime,
        &wakes,
        "viu.frame.intent",
        json!({"value":{"command":"view.mode.light"}}),
    );
    assert_eq!(frame.model.unwrap()["theme_choice"]["mode"], "light");
    let close = call(&mut runtime, &wakes, "viu.frame.close", json!({}));
    assert_eq!(close.model.unwrap()["window_close"], true);
}

#[test]
fn colours_job_keeps_the_bus_failure_when_no_reply_arrives() {
    let (tx, wakes) = mpsc::channel();
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    runtime
        .load(viu::runtime::Program {
            path: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../apps/gallery/colours-job.mix"),
            source: include_str!("../../../apps/gallery/colours-job.mix").into(),
            scene: "colours-job-test".into(),
            citizen: "colours-job-test".into(),
        })
        .unwrap();
    done(&runtime, &wakes);
    let reply = call(
        &mut runtime,
        &wakes,
        "job.run",
        json!({"binding":{"instance":"fixture","profile":"default"},"detail":true}),
    )
    .reply
    .unwrap();
    assert_eq!(
        reply.rc, 10,
        "transport failure must reach the normal error path"
    );
    assert_ne!(reply.body["rc"], 0);
    let message = reply.body["message"].as_str().unwrap();
    assert!(message.starts_with("settings.palette rc "), "{message}");
    assert!(!message.contains("index"), "{message}");
}
#[test]
fn gallery_admission_refusals_are_typed_and_leave_state_unchanged() {
    let (mut runtime, wakes) = gallery();
    let before = call(&mut runtime, &wakes, "gallery.state", json!({}))
        .reply
        .unwrap()
        .body;
    for (args, code) in [
        (json!({"id":"collapse","action":"expand"}), "UNKNOWN_ACTION"),
        (
            json!({"id":"missing","action":"set","value":true}),
            "UNKNOWN_WIDGET",
        ),
        (
            json!({"id":"slider","action":"set","value":"bad"}),
            "ARGUMENT",
        ),
        (
            json!({"id":"tree","action":"expand","value":"bad"}),
            "ARGUMENT",
        ),
        (json!({"id":"missing"}), "UNKNOWN_ACTION"),
        (json!({"id":"view.mode.invalid"}), "UNKNOWN_ACTION"),
        (json!({}), "UNKNOWN_ACTION"),
        (json!(false), "ARGUMENT"),
    ] {
        let result = call(&mut runtime, &wakes, "gallery.execute", args);
        assert!(result.model.is_none());
        let reply = result.reply.unwrap();
        assert_ne!(reply.rc, 0);
        assert_eq!(reply.body["error_code"], code);
        assert!(
            reply.body["message"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert_eq!(
            call(&mut runtime, &wakes, "gallery.state", json!({}))
                .reply
                .unwrap()
                .body,
            before
        );
    }
    let changed = call(
        &mut runtime,
        &wakes,
        "gallery.execute",
        json!({"id":"collapse","action":"set","value":true}),
    );
    assert_eq!(changed.reply.unwrap().rc, 0);
    assert_eq!(changed.model.unwrap()["values"]["collapse"], true);
}
