// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::json;
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use viu::{bundle::Bundle, runtime::Runtime, view::SceneView};

fn draw(view: &mut SceneView, ctx: &egui::Context, width: f32, height: f32) {
    draw_capture(view, ctx, width, height, true);
}
fn draw_capture(view: &mut SceneView, ctx: &egui::Context, width: f32, height: f32, capture: bool) {
    if capture {
        view.request_widget_rectangles();
    }
    paint(view, ctx, width, height, Vec::new()).drop_without_applying_deltas();
}

fn paint(
    view: &mut SceneView,
    ctx: &egui::Context,
    width: f32,
    height: f32,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, height),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            view.show(ui);
        },
    )
}

fn check_galley(output: &egui::FullOutput, part: &serde_json::Value, label: &str) {
    let text = output.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Text(t) if t.galley.text() == label => Some(t),
        _ => None,
    });
    let t = text.unwrap_or_else(|| panic!("missing galley for {label}"));
    let r = t.galley.rect.translate(t.pos.to_vec2());
    assert_eq!(
        part["text_rect"],
        json!({"x":r.left(),"y":r.top(),"w":r.width(),"h":r.height()})
    );
    assert_eq!(
        part["text_size"],
        t.galley.job.sections[0].format.font_id.size
    );
}

#[test]
fn parts_are_opt_in_and_use_painted_galleys() {
    let source = format!(
        "---\nscene: 1\nname: test\ncitizen: test\n---\n```mix\n{}\n```\n",
        json!({
            "root":{"widget":"section","titles":["Inbox"],"children":["save","entry","tabs","tools"]},
            "entry":{"widget":"control","definition":{"id":"entry","kind":"field","label":"","initial":"Subject"}},
            "save":{"widget":"button","label":"Save"},
            "tools":{"widget":"control","definition":{"id":"tools","kind":"command-bar","label":"","properties":{"hostable":false},"initial":[
                {"id":"reply","label":"Reply","icon":"mail","enabled":true},
                {"id":"next","label":"Next","enabled":true}]}},
            "tabs":{"widget":"control","definition":{"id":"tabs","kind":"tabs","label":"","initial":"all","properties":{"choices":["all","new"]}}}
        })
    );
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &toolkit::Theme::embedded());
    viu::icons::install(&ctx);
    for _ in 0..3 {
        view.request_widget_parts();
        draw_capture(&mut view, &ctx, 720., 500., false);
    }
    view.request_widget_parts();
    let output = paint(&mut view, &ctx, 720., 500., Vec::new());
    let plain = view.widget_rectangles(&json!({})).unwrap();
    assert_eq!(
        plain,
        view.widget_rectangles(&json!({"parts":false})).unwrap()
    );
    assert!(
        plain
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v.get("parts").is_none())
    );
    let query = |id: &str| {
        view.widget_rectangles(&json!({"parts":true,"ids":[id]}))
            .unwrap()[0]["parts"]
            .clone()
    };
    let header = query("root");
    assert_eq!(header[0]["part"], "header");
    check_galley(&output, &header[0], "Inbox");
    let button = query("save");
    check_galley(&output, &button[0], "Save");
    let tools = query("tools");
    assert_eq!(tools[0]["part"], "reply");
    assert!(tools[0]["icon_rect"].is_object(), "{tools}");
    assert_eq!(query("tabs")[0]["selected"], true);
    check_galley(&output, &query("entry")[0], "Subject");
    output.drop_without_applying_deltas();
    draw(&mut view, &ctx, 720., 500.);
    assert_eq!(
        plain,
        view.widget_rectangles(&json!({"parts":true})).unwrap()
    );
}

#[test]
fn a_side_list_reports_its_header_and_content() {
    let source = scene(json!({
        "root":{"widget":"section","frame":"sidebar","titles":["Places"],"children":["save"]},
        "save":{"widget":"button","label":"Save"}
    }));
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &toolkit::Theme::embedded());
    viu::icons::install(&ctx);
    for _ in 0..3 {
        view.request_widget_parts();
        draw_capture(&mut view, &ctx, 300., 500., false);
    }
    view.request_widget_parts();
    let output = paint(&mut view, &ctx, 300., 500., Vec::new());
    let parts = view
        .widget_rectangles(&json!({"parts":true,"ids":["root"]}))
        .unwrap()[0]["parts"]
        .clone();
    assert_eq!(parts[0]["part"], "header", "{parts}");
    check_galley(&output, &parts[0], "Places");
    assert_eq!(parts[1]["part"], "content", "{parts}");
    output.drop_without_applying_deltas();
}

#[test]
fn status_notice_keeps_its_origin_without_a_connection_mark() {
    let origin = |icon: Option<&str>| {
        let source = scene(json!({
            "root":{"widget":"control","definition":{"id":"root","kind":"status-line","label":"",
                "initial":{"left":"","right":[]},"properties":{}}}
        }));
        let status = json!({"left":"Ready","right":[],"icon":icon,"reserve_icon":true});
        let mut view = SceneView::with_model(&source, json!({"values":{"root":status}})).unwrap();
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        viu::icons::install(&ctx);
        let output = paint(&mut view, &ctx, 720., 100., Vec::new());
        let x = output.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Ready" => Some(t.pos.x),
            _ => None,
        });
        output.drop_without_applying_deltas();
        x.expect("painted notice")
    };
    assert_eq!(origin(None), origin(Some("plug")));
    assert_eq!(origin(None), origin(Some("unplug")));
}

#[test]
fn status_and_gold_table_report_painted_parts() {
    let source = scene(json!({
        "root":{"widget":"dock","children":["status","table"],"placements":{"status":{"edge":"bottom","size":"design.status_height"},"table":{"edge":"fill"}}},
        "status":{"widget":"control","definition":{"id":"status","kind":"status-line","label":"","initial":{"left":"Ready","right":["OK"]},"properties":{}}},
        "table":{"widget":"control","definition":{"id":"table","kind":"tree-table","label":"",
            "initial":{"key":"m","columns":[{"id":"name","label":"Name","width":180}],"rows":[
                {"key":"message","depth":0,"selected":false,"focused":false,"branch":true,"expanded":false,"cells":["Hello"],"markers":[["chevron-right","mail"]]},
                {"key":"bare","depth":0,"selected":false,"focused":false,"branch":true,"expanded":false,"cells":["Bare"]}
            ]},"properties":{"style":"gold","pager":false}}}
    }));
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &toolkit::Theme::embedded());
    viu::icons::install(&ctx);
    for _ in 0..3 {
        view.request_widget_parts();
        draw_capture(&mut view, &ctx, 720., 500., false);
    }
    view.request_widget_parts();
    let output = paint(&mut view, &ctx, 720., 500., Vec::new());
    let status = view
        .widget_rectangles(&json!({"parts":true,"ids":["status"]}))
        .unwrap();
    assert_eq!(
        status[0]["parts"].as_array().map(Vec::len),
        Some(2),
        "{status}"
    );
    let table = view
        .widget_rectangles(&json!({"parts":true,"ids":["table"]}))
        .unwrap();
    let parts = table[0]["parts"].as_array().unwrap();
    let names = parts
        .iter()
        .map(|p| p["part"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "header",
            "message",
            "disclosure",
            "icon",
            "label",
            "bare",
            "label"
        ],
        "{table}"
    );
    assert_eq!(parts[1]["rect"]["w"], 180.0);
    assert_eq!(parts[2]["rect"], parts[2]["icon_rect"]);
    assert!(parts[2]["rect"]["x"].as_f64() > parts[3]["rect"]["x"].as_f64());
    check_galley(&output, &parts[0], "Name");
    check_galley(&output, &parts[4], "Hello");
    check_galley(&output, &parts[6], "Bare");
    output.drop_without_applying_deltas();
}

#[test]
fn overflowing_commands_are_clipped_without_shrinking_visible_parts() {
    let items = (0..20)
        .map(|n| json!({"id":format!("c{n}"),"label":"Command","enabled":true}))
        .collect::<Vec<_>>();
    let source = scene(json!({
        "root":{"widget":"control","definition":{"id":"root","kind":"command-bar","label":"",
            "initial":items,"properties":{"hostable":false}}}
    }));
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &toolkit::Theme::embedded());
    for _ in 0..3 {
        view.request_widget_parts();
        draw_capture(&mut view, &ctx, 160., 80., false);
    }
    let reply = view.widget_rectangles(&json!({"parts":true})).unwrap();
    let parts = reply[0]["parts"].as_array().unwrap();
    assert_eq!(reply[0]["gap_size"], "space_md");
    assert_eq!(parts[0]["part"], "c0");
    assert!(parts.len() < 20);
    assert!(
        parts
            .iter()
            .all(|p| p["rect"]["x"].as_f64().unwrap() < 160.)
    );
}

#[test]
fn outline_reports_visible_rows_and_caps_a_tall_viewport() {
    let rows = (0..200)
        .map(|i| {
            json!({
                "key":format!("folder-{i}"),"depth":0,"selected":i==0,"focused":false,
                "branch":true,"expanded":false,"icon":"mail","cells":["Inbox"],"count":3
            })
        })
        .collect::<Vec<_>>();
    let source = format!(
        "---\nscene: 1\nname: test\ncitizen: test\n---\n```mix\n{}\n```\n",
        json!({
            "root":{"widget":"control","definition":{"id":"root","kind":"tree-table","label":"",
            "initial":{"key":"folders","columns":[{"id":"name","label":""}],"rows":rows},
            "properties":{"style":"outline","row_layout":"sides"}}}
        })
    );
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &toolkit::Theme::embedded());
    viu::icons::install(&ctx);
    for height in [180., 7200.] {
        for _ in 0..3 {
            view.request_widget_parts();
            draw_capture(&mut view, &ctx, 460., height, false);
        }
        let reply = view.widget_rectangles(&json!({"parts":true})).unwrap();
        let parts = reply[0]["parts"].as_array().unwrap();
        assert_eq!(parts[0]["part"], "folder-0");
        assert_eq!(parts[0]["selected"], true);
        for (i, role) in ["disclosure", "icon", "label", "count"].iter().enumerate() {
            assert_eq!(parts[i + 1]["part"], *role);
        }
        let n = parts.iter().filter(|p| p["selected"].is_boolean()).count();
        if height < 200. {
            assert!(n > 0 && n < 12);
        } else {
            assert_eq!(n, 128);
        }
        assert_eq!(reply[0]["truncated"], height > 200.);
        if height < 200. {
            let events = vec![
                egui::Event::PointerMoved(egui::pos2(40., 80.)),
                egui::Event::MouseWheel {
                    source: egui::MouseWheelSource::Unknown,
                    phase: egui::TouchPhase::Move,
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0., -900.),
                    modifiers: Default::default(),
                },
            ];
            paint(&mut view, &ctx, 460., height, events).drop_without_applying_deltas();
            for _ in 0..20 {
                draw(&mut view, &ctx, 460., height);
            }
            view.request_widget_parts();
            draw_capture(&mut view, &ctx, 460., height, false);
            let scrolled = view.widget_rectangles(&json!({"parts":true})).unwrap();
            let visible = scrolled[0]["parts"].as_array().unwrap();
            assert!(visible.iter().any(|p| p["part"] == "disclosure"));
            for p in visible {
                assert_ne!(p["part"], "folder-0");
                let r = &p["rect"];
                let top = r["y"].as_f64().unwrap();
                assert!(top < 180. && top + r["h"].as_f64().unwrap() > 0., "{p}");
            }
        }
    }
}

#[test]
fn two_app_scenes_report_scene_ids_and_resize_geometry() {
    for app in ["gallery", "prefs"] {
        let bundle = Bundle::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../apps")
                .join(app),
            &[],
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        let mut runtime = Runtime::new(
            8,
            Arc::new(move || {
                let _ = tx.send(());
            }),
            None,
        );
        runtime.load(bundle.program).unwrap();
        rx.recv_timeout(Duration::from_secs(15)).unwrap();
        let done = runtime.try_completion().unwrap();
        assert!(done.error.is_none(), "{:?}", done.error);
        let mut view = viu::gold_frame::mount(&bundle.scene, done.model.unwrap()).unwrap();
        let ctx = egui::Context::default();
        viu::icons::install(&ctx);
        assert_eq!(view.widget_rectangles(&json!({})).unwrap(), json!([]));
        let mut widths = Vec::new();
        for width in [1040., 1400.] {
            for _ in 0..3 {
                draw(&mut view, &ctx, width, 680.);
            }
            let rows = view.widget_rectangles(&json!({})).unwrap();
            let rows = rows.as_array().unwrap();
            assert!(!rows.is_empty(), "{app}");
            for row in rows {
                let id = row["id"].as_str().unwrap();
                let rect = view.geometry[id];
                assert_eq!(
                    row["rect"],
                    json!({"x":rect.left(),"y":rect.top(),"w":rect.width(),"h":rect.height()}),
                    "{app}/{id}"
                );
            }
            widths.push(view.geometry["gold-header"].width());
            let filtered = view
                .widget_rectangles(&json!({"ids":["gold-header"]}))
                .unwrap();
            assert_eq!(filtered.as_array().unwrap().len(), 1);
        }
        assert!(widths[1] > widths[0], "{app}: {widths:?}");
    }
}

fn mounted_app(app: &str) -> SceneView {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps");
    let bundle = Bundle::load(&root.join(app), &[]).unwrap();
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    runtime.load(bundle.program).unwrap();
    rx.recv_timeout(Duration::from_secs(15)).unwrap();
    let done = runtime.try_completion().unwrap();
    assert!(done.error.is_none(), "{:?}", done.error);
    viu::gold_frame::mount(&bundle.scene, done.model.unwrap()).unwrap()
}

fn published_parts_at(
    view: &mut SceneView,
    ctx: &egui::Context,
    w: f32,
    h: f32,
) -> serde_json::Value {
    for _ in 0..4 {
        view.request_widget_parts();
        draw_capture(view, ctx, w, h, false);
    }
    view.widget_rectangles(&json!({"parts":true,"visible_only":true}))
        .unwrap()
}

#[test]
fn screenshot_rail_fits_at_normal_size_and_leaves_room_for_the_bar() {
    let mut view = mounted_app("screenshot");
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &toolkit::Theme::embedded());
    viu::icons::install(&ctx);
    draw(&mut view, &ctx, 1300., 850.);
    ctx.global_style_mut(|style| style.animation_time = 0.0);
    for height in [850., 420.] {
        let rows = published_parts_at(&mut view, &ctx, 1300., height);
        let row = |id: &str| {
            rows.as_array()
                .unwrap()
                .iter()
                .find(|w| w["id"] == id)
                .unwrap()
        };
        let tools = row("tools")["parts"].as_array().unwrap();
        assert_eq!(row("tools")["gap_size"], "space_xs");
        let last = tools.last().unwrap();
        assert_eq!(last["part"], "edit.delete_selected");
        let rail = row("tool-scroll");
        let viewport = &rail["scroll"]["viewport"];
        let bottom = |r: &serde_json::Value| r["y"].as_f64().unwrap() + r["h"].as_f64().unwrap();
        if height == 850. {
            assert!(
                bottom(&last["rect"]) <= bottom(viewport) + 0.5,
                "{rail} {last}"
            );
            assert!(rail["parts"].is_null(), "{rail}");
            // Each separator fills the gap between the tools around it.
            let mut separators = 0;
            for around in tools.windows(3).filter(|w| w[1]["part"] == "separator") {
                separators += 1;
                let gap = &around[1]["rect"];
                let top = |r: &serde_json::Value| r["y"].as_f64().unwrap();
                assert!(
                    (top(gap) - bottom(&around[0]["rect"])).abs() <= 0.5,
                    "{around:?}"
                );
                assert!(
                    (bottom(gap) - top(&around[2]["rect"])).abs() <= 0.5,
                    "{around:?}"
                );
            }
            assert!(separators > 0, "{tools:?}");
        } else {
            assert!(bottom(&last["rect"]) > bottom(viewport), "{rail} {last}");
            let bar_x = rail["parts"][0]["rect"]["x"]
                .as_f64()
                .unwrap_or_else(|| panic!("Missing bar in {rail}"));
            assert_eq!(rail["parts"][0]["part"], "scrollbar");
            for tool in tools.iter().filter(|t| t["part"] != "separator") {
                let right =
                    tool["rect"]["x"].as_f64().unwrap() + tool["rect"]["w"].as_f64().unwrap();
                assert!(right <= bar_x + 0.5, "{tool} {rail}");
            }
        }
    }
}

#[test]
fn look_walk_workshop_uses_the_sidebar_and_centres_its_traffic_actions() {
    let source = include_str!("../../../apps/workshop/scene.mix");
    let document = scene::parse(source).unwrap();
    let services = &document.nodes["services"];
    assert_eq!(services.widget, "section");
    assert_eq!(services.ports["frame"], "sidebar");
    let mut view = mounted_app("workshop");
    let ctx = egui::Context::default();
    viu::icons::install(&ctx);
    let rows = published_parts_at(&mut view, &ctx, 1100., 760.);
    let row = |id: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|w| w["id"] == id)
            .unwrap()
    };
    assert_eq!(
        row("tools")["row_children"],
        json!(["services-toggle", "traffic-toggle", "traffic-side"])
    );
    let switch = view.geometry["services-toggle"];
    let toggle = view.geometry["traffic-toggle"];
    let side = view.geometry["traffic-side"];
    let services = view.geometry["services"];
    let inspector = view.geometry["inspector"];
    assert!(
        (services.top() - inspector.top()).abs() <= 0.5,
        "{services:?} {inspector:?}"
    );
    let slot = &row("root")["parts"][0];
    assert_eq!(slot["part"], "sidebar-slot/services");
    assert_eq!(slot["rect"]["y"], row("services")["rect"]["y"]);
    assert!(
        (toggle.center().y - side.center().y).abs() <= 0.5,
        "{toggle:?} {side:?}"
    );
    assert!(switch.left() >= services.right());
    assert!((switch.center().y - toggle.center().y).abs() <= 0.5);
    // Compare the card to the footer. The inspector includes its dock margin.
    let margin = f32::from(toolkit::bars::dock_frame(&ctx).inner_margin.bottom);
    let footer = view.geometry["gold-status"];
    assert!(
        (footer.top() - services.bottom() - margin).abs() <= 0.5,
        "{services:?} {footer:?} {margin}"
    );
}

#[test]
fn look_walk_gallery_labels_fit_the_form_at_large_text_scale() {
    let mut view = mounted_app("gallery");
    let ctx = egui::Context::default();
    let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
        text_scale: 1.5,
        ..Default::default()
    });
    toolkit::install(&ctx, &theme);
    viu::icons::install(&ctx);
    let rows = published_parts_at(&mut view, &ctx, 1250., 1600.);
    let output = paint(&mut view, &ctx, 1250., 1600., Vec::new());
    let size = theme.style().body_size as f32;
    for (id, label) in [
        ("button", "Press me"),
        ("combo", "Alpha"),
        ("toolbar.copy", "Copy"),
        ("toolbar.save", "Save"),
        ("toolbar.trash", "Trash"),
    ] {
        let bounds = view.geometry[id];
        assert!(
            output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == label
                    && !t.galley.elided && t.galley.job.sections[0].format.font_id.size == size
                    && bounds.intersect(shape.clip_rect).expand(0.5)
                        .contains_rect(t.galley.rect.translate(t.pos.to_vec2())))
            }),
            "{id} has no full label at {size} px"
        );
    }
    for id in ["button", "combo", "toolbar"] {
        let entry = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["id"] == id)
            .unwrap();
        assert!(
            entry["parts"].as_array().is_some_and(
                |parts| !parts.is_empty() && parts.iter().all(|p| p["text_size"] == size)
            ),
            "{entry}"
        );
    }
    output.drop_without_applying_deltas();
}

#[test]
fn gallery_uses_one_heading_size_and_one_form_control_height() {
    let mut view = mounted_app("gallery");
    let ctx = egui::Context::default();
    viu::icons::install(&ctx);
    let rows = published_parts_at(&mut view, &ctx, 1250., 1600.);
    let row = |id: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|w| w["id"] == id)
            .unwrap()
    };
    assert_eq!(
        row("label-heading")["parts"][0]["text_size"],
        row("button-heading")["parts"][0]["text_size"]
    );
    let height = toolkit::chrome::Chrome::of(&ctx).style.control as f32;
    for id in [
        "button",
        "combo",
        "menu",
        "dialog",
        "toolbar.copy",
        "toolbar.save",
        "toolbar.trash",
    ] {
        let rect = view.geometry[id];
        assert!(
            (rect.height() - height).abs() <= 0.5,
            "{id}: {rect:?}, expected {height}"
        );
    }
}

#[test]
fn narrow_scrolling_form_wraps_choices_and_reserves_the_scroll_track() {
    let source = format!(
        "---\nscene: 1\nname: choices\ncitizen: test\n---\n```mix\n{}\n```\n",
        json!({
            "root":{"widget":"column","fill":true,"scroll":true,"children":["form","space"]},
            "form":{"widget":"column","children":["field","tabs","radio","push"]},
            "field":{"widget":"field","value":"Input","fill":true},
            "tabs":{"widget":"control","definition":{"id":"tabs","kind":"tabs","label":"Pages","initial":"Alpha","properties":{"choices":["Alpha","Beta","Gamma","Extraordinarily long tab name"]}}},
            "radio":{"widget":"control","definition":{"id":"radio","kind":"radio","label":"Choices","initial":"Alpha","properties":{"choices":["Alpha","Beta","Gamma","Extraordinarily long radio name"]}}},
            "push":{"widget":"button","label":"Save the selected changes"},
            "space":{"widget":"spacer","size":500}
        })
    );
    let base = toolkit::Theme::embedded();
    for scale in [1.5, 3.0] {
        let theme = base.clone().with_ui(settings::model::CommonUi {
            text_scale: scale,
            density: 0.85,
            ..Default::default()
        });
        let mut view = SceneView::new(&source).unwrap();
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &theme);
        let parts = published_parts_at(&mut view, &ctx, 235., 700.);
        let entry = |id: &str| {
            parts
                .as_array()
                .unwrap()
                .iter()
                .find(|w| w["id"] == id)
                .unwrap()
        };
        let scrollbar = entry("root")["parts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["part"] == "scrollbar")
            .unwrap()["rect"]["x"]
            .as_f64()
            .unwrap() as f32;
        for id in [
            "field",
            "push",
            "tabs.Gamma",
            "radio.Gamma",
            "tabs.Extraordinarily long tab name",
            "radio.Extraordinarily long radio name",
        ] {
            let bounds = view.geometry[id];
            assert!(
                bounds.right() <= scrollbar + 0.5,
                "{id}: {bounds:?}, bar at {scrollbar}"
            );
        }
        for id in ["field", "tabs", "radio"] {
            let labels = entry(id)["parts"].as_array().unwrap();
            assert!(!labels.is_empty());
            assert!(
                labels.iter().all(|p| {
                    p["text_size"]
                        .as_f64()
                        .is_some_and(|size| (size - base.style().body_size * scale).abs() < 0.01)
                }),
                "{id}: {labels:?}"
            );
        }
    }
}

#[test]
fn large_gallery_dialog_trigger_stays_clear_of_the_scrollbar() {
    let source = scene(json!({
        "root":{"widget":"column","fill":true,"scroll":true,"children":["dialog","space"]},
        "dialog":{"widget":"control","definition":{"id":"dialog","kind":"dialog","label":"Confirmation dialog",
            "initial":false,"properties":{"text":"Open confirmation…","title":"Confirmation","body":"Continue?"}}},
        "space":{"widget":"spacer","size":500}
    }));
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
        text_scale: 1.5,
        ..Default::default()
    });
    toolkit::install(&ctx, &theme);
    viu::icons::install(&ctx);
    let parts = published_parts_at(&mut view, &ctx, 182., 260.);
    let widgets = parts.as_array().unwrap();
    let widget = |id: &str| widgets.iter().find(|w| w["id"] == id).unwrap();
    let track = widget("root")["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["part"] == "scrollbar")
        .unwrap();
    let trigger = view.geometry["dialog"];
    let left = track["rect"]["x"].as_f64().unwrap() as f32;
    assert!(
        trigger.right() <= left + 0.5,
        "{trigger:?}, track starts at {left}"
    );
    let dialog = widget("dialog");
    let text = &dialog["parts"][0]["text_rect"];
    let end = text["x"].as_f64().unwrap() + text["w"].as_f64().unwrap();
    assert!(end <= f64::from(trigger.right()) + 0.5, "{dialog}");
}

#[test]
fn large_title_menu_fits_its_text_without_growing_the_band() {
    let mut view = mounted_app("gallery");
    let ctx = egui::Context::default();
    let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
        text_scale: 1.5,
        ..Default::default()
    });
    toolkit::install(&ctx, &theme);
    viu::icons::install(&ctx);
    let parts = published_parts_at(&mut view, &ctx, 1000., 750.);
    let menu = parts
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == "gold-menu")
        .unwrap();
    let band = view.allocated_region("gold-menu").unwrap();
    assert_eq!(band.height(), 38.);
    let titles = menu["parts"].as_array().unwrap();
    for title in titles.iter().filter(|p| p["text_rect"].is_object()) {
        let top = |r: &serde_json::Value| r["y"].as_f64().unwrap();
        let end = |r: &serde_json::Value| top(r) + r["h"].as_f64().unwrap();
        let (rect, text) = (&title["rect"], &title["text_rect"]);
        assert!(
            top(text) + 0.5 >= top(rect) && end(text) <= end(rect) + 0.5,
            "{title}"
        );
    }
    assert!(titles.iter().any(|p| p["text_rect"].is_object()));
}

#[test]
fn compound_list_reports_captions_as_secondary() {
    let source = "---\nscene: 1\nname: rows\ncitizen: test\n---\n```mix\nroot: {widget:column, motion:false, children:[list]}\nlist: {widget:list, row:entry, rows:[{id:one, cells:[]}], row_height:24}\nentry: {widget:row, children:[name,detail]}\nname: {widget:text, text:\"Primary\"}\ndetail: {widget:text, size:\"design.text_caption\", text:\"Details\"}\n```\n";
    let mut view = SceneView::new(source).unwrap();
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &toolkit::Theme::embedded());
    let parts = published_parts_at(&mut view, &ctx, 350., 160.);
    let parts = parts
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == "list")
        .unwrap()["parts"]
        .as_array()
        .unwrap();
    let cells: Vec<_> = parts
        .iter()
        .filter(|p| p["text_size"].is_number())
        .collect();
    assert_eq!(cells.len(), 2, "{parts:?}");
    assert_ne!(cells[0]["secondary"], true);
    assert_eq!(cells[1]["secondary"], true);
}

#[test]
fn widget_and_clip_geometry_share_the_scroll_viewport_zoom() {
    let source = "---\nscene: 1\nname: zoom\ncitizen: test\n---\n```mix\nroot:{widget:column,scroll:true,fill:true,children:[box]}\nbox:{widget:column,padding:8,children:[save]}\nsave:{widget:button,label:Save}\n```\n";
    for zoom in [0.5, 2.0] {
        let mut view = SceneView::new(source).unwrap();
        let ctx = egui::Context::default();
        ctx.set_zoom_factor(zoom);
        let parts = published_parts_at(&mut view, &ctx, 300., 220.);
        let rows = parts.as_array().unwrap();
        let scroll = rows.iter().find(|w| w["id"] == "root").unwrap();
        let button = rows.iter().find(|w| w["id"] == "save").unwrap();
        assert_eq!(scroll["scroll"]["children"], json!(["box"]));
        assert_eq!(button["zoom"], zoom);
        let right =
            |rect: &serde_json::Value| rect["x"].as_f64().unwrap() + rect["w"].as_f64().unwrap();
        assert!(right(&button["rect"]) <= right(&button["clip_rect"]));
        let gutter = right(&scroll["scroll"]["viewport"]) - right(&button["clip_rect"]);
        assert!((0.0..=40.0 * f64::from(zoom)).contains(&gutter), "{parts}");
    }
}

#[test]
fn scrolling_scene_uses_its_painted_background_for_the_fade() {
    let source = "---\nscene: 1\nname: fade\ncitizen: test\n---\n```mix\nroot:{widget:column,background:\"#112d46\",fill:true,scroll:true,children:[space]}\nspace:{widget:spacer,size:600}\n```\n";
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &toolkit::Theme::embedded());
    ctx.global_style_mut(|style| {
        style.spacing.scroll.fade.strength = 1.0;
        style.spacing.scroll.fade.size = 12.0;
    });
    let mut view = SceneView::new(source).unwrap();
    let output = paint(&mut view, &ctx, 300., 180., Vec::new());
    let fill = egui::Color32::from_rgb(17, 45, 70);
    assert!(output.shapes.iter().any(|shape| {
        matches!(&shape.shape, egui::Shape::Mesh(mesh) if mesh.vertices.iter().any(|vertex| vertex.color == fill))
    }));
    output.drop_without_applying_deltas();
}

#[test]
fn shipped_panel_actions_are_named_shared_buttons_and_activate_with_the_keyboard() {
    use egui_kittest::{Harness, kittest::Queryable};
    for (scene, actions) in [
        (
            include_str!("../../../share/scenes/calendar/scene.mix"),
            &[("cal_today", "Today", "cal_today")][..],
        ),
        (
            include_str!("../../../share/scenes/notes/scene.mix"),
            &[
                ("nh_clear", "Clear all", "notes_clear"),
                ("n_newer", "Newer", "notes_newer"),
                ("n_older", "Older", "notes_older"),
            ][..],
        ),
    ] {
        let mut model = scene::parse(scene).unwrap().model.unwrap();
        if actions.len() > 1 {
            model["newer"] = json!(true);
            model["older"] = json!(true);
        }
        let view = SceneView::with_model(scene, model).unwrap();
        let mut h = Harness::builder()
            .with_size(egui::vec2(480.0, 700.0))
            .with_accessibility_check(false)
            .with_context_setup(|ctx| toolkit::install(ctx, &toolkit::Theme::embedded()))
            .build_ui_state(
                |ui, (view, events): &mut (SceneView, Vec<viu::view::Event>)| {
                    view.request_widget_rectangles();
                    events.extend(view.show(ui));
                },
                (view, Vec::new()),
            );
        for &(id, label, command) in actions {
            h.run_steps(3);
            let rects = h.state().0.widget_rectangles(&json!({"ids":[id]})).unwrap();
            assert_eq!(rects[0]["kind"], "button", "{label}");
            let at = h
                .get_by_role_and_label(egui::accesskit::Role::Button, label)
                .rect();
            h.hover_at(at.center());
            h.get_by_role_and_label(egui::accesskit::Role::Button, label)
                .focus();
            h.run_steps(2);
            assert!(
                h.get_by_role_and_label(egui::accesskit::Role::Button, label)
                    .is_focused()
            );
            let focus_width = toolkit::chrome::Chrome::of(&h.ctx).style.focus_ring as f32;
            assert!(
                h.output().shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Rect(r)
                        if r.rect.contains(at.center())
                            && (r.rect.size() - at.size()).length() <= 1.0
                            && r.corner_radius.nw > 0
                            && r.stroke.width == focus_width
                            && r.stroke_kind == egui::StrokeKind::Middle)
                }),
                "{label} has no rounded focus ring when hovered"
            );
            h.state_mut().1.clear();
            h.key_press(egui::Key::Enter);
            h.run_steps(2);
            assert_eq!(
                h.state()
                    .1
                    .iter()
                    .filter(|event| event.command == command)
                    .count(),
                1,
                "{label}"
            );
        }
    }
}

#[test]
fn launcher_search_keeps_its_accessible_name_and_submits_after_typing() {
    use egui_kittest::{Harness, kittest::Queryable};
    let search = include_str!("../../../share/scenes/launcher/scene.mix")
        .lines()
        .find(|line| line.starts_with("search: "))
        .unwrap();
    let source = format!(
        "---\nscene: 1\nname: search\ncitizen: test\nmodel: {{\"query\":\"\"}}\n---\n```mix\nroot: {{widget:column,children:[search]}}\n{search}\n```\n"
    );
    let view = SceneView::new(&source).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(440.0, 700.0))
        .with_accessibility_check(false)
        .with_context_setup(|ctx| toolkit::install(ctx, &toolkit::Theme::embedded()))
        .build_ui_state(
            |ui, (view, events): &mut (SceneView, Vec<viu::view::Event>)| {
                events.extend(view.show(ui))
            },
            (view, Vec::new()),
        );
    h.run_steps(3);
    h.get_by_label("Search…").focus();
    h.run_steps(2);
    h.event(egui::Event::Text("editor".into()));
    h.run_steps(2);
    assert!(h.get_by_label("Search…").is_focused());
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    assert!(
        h.state()
            .1
            .iter()
            .any(|event| event.command == "launch_first" && event.body["value"] == "editor")
    );
}

#[test]
fn clipping_hidden_nodes_and_filter_validation() {
    let source = format!(
        "---\nscene: 1\nname: test\ncitizen: test\n---\n```mix\n{}\n```\n",
        json!({
            "root":{"widget":"column","children":["on","space","off","hidden"],"scroll":true},
            "on":{"widget":"button","label":"Initially visible"},
            "space":{"widget":"spacer","size":800},
            "off":{"widget":"button","label":"Off screen"},
            "hidden":{"widget":"button","label":"Hidden","hidden":true}
        })
    );
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    for _ in 0..3 {
        draw(&mut view, &ctx, 400., 200.);
    }
    assert_eq!(
        view.widget_rectangles(&json!({"ids":["off"]}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        view.widget_rectangles(&json!({"ids":["off"],"visible_only":true}))
            .unwrap(),
        json!([])
    );
    assert_eq!(
        view.widget_rectangles(&json!({"ids":["hidden"]})).unwrap(),
        json!([])
    );
    for args in [
        json!([]),
        json!({"ids":false}),
        json!({"kinds":[2]}),
        json!({"visible_only":1}),
        json!({"parts":"true"}),
    ] {
        assert!(view.widget_rectangles(&args).is_err());
    }
    assert_eq!(
        view.widget_rectangles(&json!({"ids":["on"],"visible_only":true}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400., 200.),
            )),
            events: vec![
                egui::Event::PointerMoved(egui::pos2(30., 40.)),
                egui::Event::MouseWheel {
                    source: egui::MouseWheelSource::Unknown,
                    phase: egui::TouchPhase::Move,
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0., -900.),
                    modifiers: Default::default(),
                },
            ],
            ..Default::default()
        },
        |ui| {
            view.show(ui);
        },
    )
    .drop_without_applying_deltas();
    for _ in 0..30 {
        draw(&mut view, &ctx, 400., 200.);
    }
    assert_eq!(
        view.widget_rectangles(&json!({"ids":["on"],"visible_only":true}))
            .unwrap(),
        json!([])
    );
}

#[test]
fn rectangle_frame_cost() {
    let mut nodes = serde_json::Map::new();
    let ids: Vec<_> = (0..100).map(|i| format!("button-{i}")).collect();
    nodes.insert("root".into(), json!({"widget":"column","children":ids}));
    for id in ids {
        nodes.insert(id, json!({"widget":"button","label":"Bench"}));
    }
    let source = format!(
        "---\nscene: 1\nname: bench\ncitizen: bench\n---\n```mix\n{}\n```\n",
        json!(nodes)
    );
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    for _ in 0..20 {
        draw(&mut view, &ctx, 800., 600.);
    }
    for queried in [false, true] {
        let start = Instant::now();
        for _ in 0..500 {
            draw_capture(&mut view, &ctx, 800., 600., queried);
            if queried {
                std::hint::black_box(view.widget_rectangles(&json!({})).unwrap());
            }
        }
        println!(
            "widget_rectangles 100 buttons pending={queried} us/frame={:.3}",
            start.elapsed().as_secs_f64() * 1e6 / 500.
        );
    }
}

#[test]
fn control_identity_comes_from_the_scene_and_enabled_from_the_control() {
    let source = format!(
        "---\nscene: 1\nname: test\ncitizen: test\n---\n```mix\n{}\n```\n",
        json!({
            "root":{"widget":"column","children":["scene-button"]},
            "scene-button":{"widget":"control","definition":{"id":"internal-button","kind":"button","label":"Save","initial":"","properties":{"enabled":false}}}
        })
    );
    assert!(
        SceneView::new(&source).is_err(),
        "control ids must match their scene node"
    );
    let source = source.replace("internal-button", "scene-button");
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    draw(&mut view, &ctx, 400., 200.);
    let rows = view
        .widget_rectangles(&json!({"kinds":["button"]}))
        .unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["id"], "scene-button");
    assert_eq!(rows[0]["enabled"], false);
    assert_eq!(
        view.widget_rectangles(&json!({"ids":["internal-button"]}))
            .unwrap(),
        json!([])
    );
}

#[test]
fn focus_readback_uses_the_scene_id() {
    let source = format!(
        "---\nscene: 1\nname: test\ncitizen: test\n---\n```mix\n{}\n```\n",
        json!({
            "root":{"widget":"column","children":["entry","other"]},
            "entry":{"widget":"control","definition":{"id":"entry","kind":"field","label":"Entry","initial":""}},
            "other":{"widget":"control","definition":{"id":"other","kind":"field","label":"Other","initial":""}}
        })
    );
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    draw(&mut view, &ctx, 400., 200.);
    for target in ["entry", "other", "entry"] {
        view.request_focus(target).unwrap();
        draw(&mut view, &ctx, 400., 200.);
        let rows = view.widget_rectangles(&json!({})).unwrap();
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.iter().filter(|r| r["id"] == target).count(), 1);
        for row in rows {
            assert_eq!(
                row["focused"],
                row["id"] == target,
                "focus on {target}: {row}"
            );
        }
    }
}

#[test]
fn app_zoom_is_converted_to_surface_logical_coordinates() {
    let source = format!(
        "---\nscene: 1\nname: test\ncitizen: test\n---\n```mix\n{}\n```\n",
        json!({
            "root":{"widget":"column","children":["button"]},
            "button":{"widget":"button","label":"Zoom"}
        })
    );
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    ctx.set_zoom_factor(1.5);
    for _ in 0..3 {
        draw(&mut view, &ctx, 600., 300.);
    }
    let row = view.widget_rectangles(&json!({"ids":["button"]})).unwrap();
    let rect = view.geometry["button"];
    assert_eq!(row[0]["rect"]["x"], json!(rect.left() * 1.5));
    assert_eq!(row[0]["rect"]["w"], json!(rect.width() * 1.5));
}

#[cfg(feature = "test-support")]
#[test]
fn headless_bus_sweep() {
    use viu::app_host::test_support::Harness;
    let broker = test_broker::Broker::start();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let client = Arc::new(
        rt.block_on(bus::SupervisedClient::connect_options("rect-sweep", &broker.url).connect())
            .unwrap(),
    );
    for app in ["gallery", "prefs", "term", "dopus"] {
        let mut bundle = viu::launch::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../apps")
                .join(app),
            &[
                "--headless".into(),
                "--noded-url".into(),
                broker.url.clone(),
            ],
        )
        .unwrap();
        bundle.manifest.bus_url = Some(broker.url.clone());
        bundle.launch = json!({"headless":true});
        let mut host = Harness::new(bundle);
        let c = client.clone();
        let task = rt.spawn(async move {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if let Ok((0, body, _)) = c
                    .call_with_headers_raw_within(
                        app,
                        &format!("{app}.widgets"),
                        &Default::default(),
                        "{}",
                        Duration::from_secs(2),
                    )
                    .await
                {
                    return serde_json::from_str::<serde_json::Value>(&body).unwrap();
                }
                assert!(Instant::now() < deadline, "{app} unavailable");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let deadline = Instant::now() + Duration::from_secs(25);
        while !task.is_finished() {
            host.pump();
            assert!(Instant::now() < deadline, "{app} Bus timeout");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            rt.block_on(task).unwrap(),
            json!([]),
            "{app}: no layout in headless mode"
        );
        println!("{app}.widgets: [] (headless, no laid-out frame)");
    }
}

#[cfg(feature = "test-support")]
fn bus_widget_query(
    catalogue: Option<(u8, serde_json::Value)>,
    args: serde_json::Value,
) -> (u8, serde_json::Value) {
    use viu::app_host::test_support::Harness;
    let broker = test_broker::Broker::start();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let comp = catalogue.as_ref().map(|_| {
        viu::native_bus::Endpoint::start(
            "comp".into(),
            broker.url.clone(),
            vec![bus::CommandDescriptor::new(
                "comp.windows.list",
                &[],
                "Test catalogue",
                true,
            )],
            "comp.quit".into(),
            Arc::new(|| {}),
        )
    });
    let client = Arc::new(
        rt.block_on(
            bus::SupervisedClient::connect_options("rect-populated", &broker.url).connect(),
        )
        .unwrap(),
    );
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/gallery");
    let bundle = viu::launch::load(
        &root,
        &[
            "--headless".into(),
            "--noded-url".into(),
            broker.url.clone(),
        ],
    )
    .unwrap();
    let mut host = Harness::new(bundle);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !host.ready() || comp.as_ref().is_some_and(|c| c.client().is_none()) {
        host.pump();
        assert!(
            Instant::now() < deadline,
            "host readiness: {}",
            host.error()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    host.windowed();
    for _ in 0..4 {
        host.draw();
    }
    let task = rt.spawn(async move {
        let (rc, body, _) = client
            .call_with_headers_raw_within(
                "gallery",
                "gallery.widgets",
                &Default::default(),
                &args.to_string(),
                Duration::from_secs(10),
            )
            .await
            .unwrap();
        (
            rc,
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        )
    });
    while !task.is_finished() {
        host.draw();
        host.pump();
        if let Some(comp) = &comp {
            while let Ok(request) = comp.requests.try_recv() {
                assert_eq!(request.command, "comp.windows.list");
                let _ = request.reply.send(catalogue.clone().unwrap());
            }
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    rt.block_on(task).unwrap()
}

#[cfg(feature = "test-support")]
#[test]
fn populated_bus_reply_has_a_compositor_window_fence() {
    let (rc, body) = bus_widget_query(
        Some((
            0,
            json!({"windows":[{"id":7,"generation":2,"pid":std::process::id()}]}),
        )),
        json!({"ids":["gold-header"],"visible_only":true}),
    );
    assert_eq!(rc, 0, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["id"], "gold-header");
    assert_eq!(body[0]["window"], json!({"id":7,"generation":2}));
    assert!(body[0]["rect"]["w"].as_f64().unwrap() > 0.);
    let (rc, band) = bus_widget_query(
        Some((
            0,
            json!({"windows":[{"id":7,"generation":2,"pid":std::process::id()}]}),
        )),
        json!({"ids":["gold-band"],"parts":true}),
    );
    assert_eq!(rc, 0, "{band}");
    assert!(
        band[0]["parts"]
            .as_array()
            .is_some_and(|parts| !parts.is_empty()),
        "{band}"
    );
}

#[cfg(feature = "test-support")]
#[test]
fn bus_refuses_missing_ambiguous_and_refused_compositor_and_bad_arguments() {
    let pid = std::process::id();
    for catalogue in [
        None,
        Some((10, json!({"error_code":"REFUSED"}))),
        Some((
            0,
            json!({"windows":[{"id":1,"generation":1,"pid":pid},{"id":2,"generation":1,"pid":pid}]}),
        )),
    ] {
        let (rc, body) = bus_widget_query(catalogue, json!({"ids":["gold-header"]}));
        assert_eq!(rc, 10, "{body}");
        assert_eq!(body["error_code"], "WINDOW_UNAVAILABLE");
    }
    for args in [json!({"id":"typo"}), json!({"ids":false}), json!([])] {
        let (rc, body) = bus_widget_query(None, args);
        assert_eq!(rc, 10, "{body}");
        assert_eq!(body["error_code"], "ARGUMENT");
    }
}

fn scene(nodes: serde_json::Value) -> String {
    format!("---\nscene: 1\nname: test\ncitizen: test\n---\n```mix\n{nodes}\n```\n")
}

#[test]
fn frame_app_id_collisions_are_refused_at_mount() {
    let app = scene(
        json!({"root":{"widget":"column","children":["shared"]},"shared":{"widget":"text","text":"App"}}),
    );
    let frame = scene(
        json!({"root":{"widget":"column","children":["gold-content","shared"]},"gold-content":{"widget":"column","children":[]},"shared":{"widget":"text","text":"Frame"}}),
    );
    assert!(
        SceneView::with_frame(&app, json!({}), &frame)
            .err()
            .unwrap()
            .contains("identities overlap")
    );
}

#[test]
fn repeated_template_instances_are_laid_out_but_omitted_from_reply() {
    let source = scene(json!({
        "root":{"widget":"column","children":["list"]},
        "list":{"widget":"list","row":"template","row_height":24,"rows":[{"id":"a","cells":["A"]},{"id":"b","cells":["B"]}]},
        "template":{"widget":"row","children":["cell"]},
        "cell":{"widget":"text","text":"{cells[0]}"}
    }));
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    draw(&mut view, &ctx, 400., 200.);
    assert!(view.geometry.contains_key("a#cell"));
    assert!(view.geometry.contains_key("b#cell"));
    let rows = view.widget_rectangles(&json!({})).unwrap();
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .all(|r| r["id"] == "root" || r["id"] == "list")
    );
    view.request_widget_parts();
    draw_capture(&mut view, &ctx, 400., 200., false);
    let list = view
        .widget_rectangles(&json!({"parts":true,"ids":["list"]}))
        .unwrap();
    assert_eq!(list[0]["parts"][0]["part"], "a", "{list}");
    assert_eq!(list[0]["truncated"], false);
}

#[test]
fn capture_latch_is_consumed_and_metadata_refreshes_each_query() {
    let source = scene(
        json!({"root":{"widget":"column","children":["label"]},"label":{"widget":"text","text":"= $model.caption"}}),
    );
    let mut view = SceneView::with_model(&source, json!({"caption":"Before"})).unwrap();
    let ctx = egui::Context::default();
    draw_capture(&mut view, &ctx, 400., 200., false);
    assert_eq!(view.widget_rectangles(&json!({})).unwrap(), json!([]));
    draw(&mut view, &ctx, 400., 200.);
    let before = view.widget_rectangles(&json!({"ids":["label"]})).unwrap();
    assert_eq!(before[0]["label"], "Before");
    view.apply_model(json!({"caption":"After"})).unwrap();
    draw_capture(&mut view, &ctx, 600., 200., false);
    assert_eq!(
        view.widget_rectangles(&json!({"ids":["label"]})).unwrap(),
        before
    );
    draw(&mut view, &ctx, 600., 200.);
    assert_eq!(
        view.widget_rectangles(&json!({"ids":["label"]})).unwrap()[0]["label"],
        "After"
    );
}

#[test]
fn authored_padding_has_a_hand_computed_surface_origin() {
    let source = scene(
        json!({"root":{"widget":"column","padding":12,"children":["gap"]},"gap":{"widget":"spacer","size":20}}),
    );
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    draw(&mut view, &ctx, 400., 200.);
    let row = view.widget_rectangles(&json!({"ids":["gap"]})).unwrap();
    assert_eq!(row.as_array().unwrap().len(), 1);
    assert_eq!(row[0]["rect"]["x"], json!(12.));
    assert_eq!(row[0]["rect"]["y"], json!(12.));
    assert_eq!(row[0]["rect"]["h"], json!(20.));
}
