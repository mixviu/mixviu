// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::{Value, json};
use viu::{
    view::SceneView,
    widgets::{Widget, Widgets},
};

fn table(n: usize) -> Value {
    json!({"key":"container","revision":1,"active":true,"columns":[{"id":"name","label":"Name"},{"id":"size","label":"Size","align":"right"},{"id":"modified","label":"Modified","align":"right"}],"sort":"name","ascending":true,"rows":(0..n).map(|i|json!({"key":format!("item-{i}"),"cells":[format!("Item {i}"),format!("{i} KiB"),"2026-10-11 09:30"],"depth":0,"branch":i==0,"expanded":false,"selected":false,"focused":false,"icon":if i==0{"folder"}else{"file"}})).collect::<Vec<_>>(),"context":[{"id":"inspect","label":"Inspect","enabled":true},{"id":"disabled","label":"Disabled","enabled":false}],"background_context":[]})
}
fn frame(
    ctx: &egui::Context,
    widgets: &mut Widgets,
    w: &Widget,
    mut events: Vec<egui::Event>,
) -> Vec<viu::widgets::Intent> {
    let modifiers = events
        .iter()
        .find_map(|e| {
            if let egui::Event::PointerButton { modifiers, .. } = e {
                Some(*modifiers)
            } else {
                None
            }
        })
        .unwrap_or_default();
    events.insert(0, egui::Event::ModifiersChanged(modifiers));
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(700.0, 400.0),
        )),
        events,
        ..Default::default()
    };
    let mut intents = Vec::new();
    let mut out = ctx.run_ui(input, |ui| {
        widgets.begin_frame();
        intents = widgets.widget(ui, w, &json!({}));
        widgets.finish_frame().unwrap();
    });
    out.textures_delta.clear();
    intents
}

#[test]
fn data_authored_menus_share_native_model_and_keyboard_activation() {
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    let widget = Widget::new("commands", "menubar", "", json!([
        {"id":"file","label":"File","enabled":true,"children":[
            {"id":"runtime.command-42","label":"Run owned command","enabled":true,"shortcut":"Ctrl+R","shortcut_binding":"F2"},
            {"separator":true},
            {"id":"disabled","label":"Refused command","enabled":false}
        ]}
    ])).with_properties(json!({"native_menu":true}));
    let mut widgets = Widgets::default();
    for _ in 0..2 {
        frame(&ctx, &mut widgets, &widget, vec![]);
    }
    let model = toolkit::menu::model(&ctx);
    assert_eq!(model[0].title, "File");
    assert_eq!(
        model[0].entries[0].row().unwrap().shortcut.as_deref(),
        Some("F2")
    );
    assert_eq!(
        model[0].entries[0].row().unwrap().id.as_deref(),
        Some("runtime.command-42")
    );
    assert!(!model[0].entries[2].row().unwrap().enabled);
    toolkit::menu::open_path(&ctx, &["File".into()]).unwrap();
    let key = |key| egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    frame(&ctx, &mut widgets, &widget, vec![key(egui::Key::ArrowDown)]);
    let intents = frame(&ctx, &mut widgets, &widget, vec![key(egui::Key::Enter)]);
    assert!(
        intents.iter().any(|i| i.id == "commands"
            && i.action == "command"
            && i.value["command"] == "runtime.command-42"),
        "{intents:?}"
    );
    assert!(!toolkit::menu::is_open(&ctx));
}

#[test]
fn browser_actions_are_admitted_through_the_public_widget_boundary() {
    let widget = Widget::new(
        "browser",
        "settings-browser",
        "",
        json!({
            "title":"Settings","pages":[{"id":"page","title":"Page"}],
            "sections":[{"rows":[{"id":"toggle","title":"Enabled","kind":"toggle","value":false}]}]
        }),
    );
    assert!(
        widget
            .admit(&json!({}), "edit", &json!({"row":"toggle","value":true}))
            .is_ok()
    );
    assert!(
        widget
            .admit(&json!({}), "navigate", &json!({"page":"page"}))
            .is_ok()
    );
    assert!(
        widget
            .admit(&json!({}), "edit", &json!({"row":"missing","value":true}))
            .is_err()
    );
    assert!(
        widget
            .admit(&json!({}), "edit", &json!({"row":"toggle","value":"true"}))
            .is_err()
    );
}

#[test]
fn settings_browser_scene_lays_out_page_text_at_the_live_scale() {
    let long_choice = "A long display name ".repeat(20);
    let pending_title = "A pending settings change ".repeat(10);
    let pending_description = "Review this change before continuing. ".repeat(10);
    let browser = Widget::new(
        "browser",
        "settings-browser",
        "",
        json!({
            "title": "Appearance",
            "pages": [],
            "pending": {"title": pending_title, "description": pending_description},
            "children": [{"id": "details", "title": "Details"}],
            "sections": [
                {"title": "Colours", "rows": [
                    {
                        "id": "contrast", "title": "Contrast", "kind": "choice",
                        "presentation": "dropdown", "description": "Stronger outlines",
                        "value": "normal", "choices": [{"value": "normal", "label": "Normal"}]
                    },
                    {
                        "id": "mode", "title": "Mode", "kind": "choice",
                        "presentation": "segmented", "value": "auto",
                        "choices": [
                            {"value": "auto", "label": "Auto"},
                            {"value": "manual", "label": long_choice}
                        ]
                    }
                ]},
                {"native_plain": true, "rows": [{
                    "id": "displays", "title": "Displays", "kind": "display-picker",
                    "value": "built-in",
                    "choices": [
                        {"value": "built-in", "label": "Built-in display"},
                        {"value": "external", "label": long_choice}
                    ]
                }]},
                {"plain": true, "rows": [
                    {
                        "id": "pick", "title": "Pick a display", "kind": "pick-list", "value": "external",
                        "choices": [{"value": "external", "label": long_choice}]
                    },
                    {
                        "id": "append", "title": "Add a display", "kind": "append-list", "value": [],
                        "primary_count": 1, "add_label": "Add",
                        "choices": [{"value": ["external", "profile"], "label": long_choice}]
                    }
                ]}
            ],
            "drawer": {"title": "Advanced", "sections": []}
        }),
    );
    let source = format!(
        "---\nscene: 1\nname: settings\ncitizen: test\n---\n```mix\n{}\n```\n",
        json!({"root":{"widget":"column","children":["browser"]},"browser":{"widget":"control","definition":browser.encode()}})
    );
    let mut view = SceneView::new(&source).unwrap();
    let ctx = egui::Context::default();
    let labels = [
        "Appearance",
        "Colours",
        "Contrast",
        "Stronger outlines",
        "Normal",
        "Built-in display",
        "Advanced",
    ];
    let mut heights_at = |text_scale| {
        let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
            text_scale,
            ..Default::default()
        });
        viu::appearance::install_theme(&ctx, &theme).unwrap();
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400.0, 1100.0),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        );
        let heights = labels.map(|label| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => {
                        Some(text.galley.size().y)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing laid-out label {label}"))
        });
        let long_labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == long_choice => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(long_labels.len(), 4);
        for (label, id) in long_labels.iter().zip([
            "browser.row.mode.choice.1",
            "browser.row.displays.choice.1",
            "browser.row.pick.choice.0",
        ]) {
            let slot = view.geometry[id];
            let bounds = egui::Rect::from_min_size(label.pos, label.galley.size());
            assert!(label.galley.elided && slot.contains_rect(bounds), "{id}");
        }
        let append = long_labels[3];
        let button = view.geometry["browser.row.append.choice.0"];
        assert!(append.galley.elided && append.pos.x + append.galley.size().x < button.left());

        let child = view.geometry["browser.child.details"];
        for label in [&pending_title, &pending_description] {
            let laid_out = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if &text.galley.job.text == label => Some(text),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing pending label at {text_scale}"));
            assert!(laid_out.galley.rows.len() > 1);
            assert!(laid_out.pos.y + laid_out.galley.size().y <= child.top());
        }
        output.drop_without_applying_deltas();
        (heights, view.geometry["browser.row.contrast"].height())
    };
    let (baseline, baseline_slot) = heights_at(1.0);
    for scale in [1.25_f64, 1.5] {
        let (larger, larger_slot) = heights_at(scale);
        // The slot adds a two-point label gap and eight points of frame padding.
        let expected_slot = ((baseline[2] + baseline[3]) * scale as f32 + 2.0).max(32.0) + 8.0;
        assert!(
            (larger_slot - expected_slot).abs() <= 4.0 && larger_slot > baseline_slot,
            "slot at {scale}: {baseline_slot} -> {larger_slot}, expected {expected_slot}"
        );
        for ((label, baseline), larger) in labels.into_iter().zip(baseline).zip(larger) {
            // egui rounds line heights to the pixel grid.
            assert!(
                (larger - baseline * scale as f32).abs() <= 2.0 && larger > baseline,
                "{label} at {scale}: {baseline} -> {larger}"
            );
        }
    }
    assert_eq!(heights_at(1.0), (baseline, baseline_slot));
}

#[test]
fn plain_sections_draw_buttons_and_notes_as_themselves() {
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    let widget = Widget::new(
        "browser",
        "settings-browser",
        "",
        json!({
            "title":"Wallpaper","pages":[],"sections":[{"native_plain":true,"rows":[
                {"id":"slides","title":"Slideshow","kind":"buttons","choices":[
                    {"value":"items","label":"Choose items","enabled":true},
                    {"value":"folder","label":"Play folder","enabled":false}
                ]},
                {"id":"missing","title":"","kind":"info","value":"Two files are missing."}
            ]}]
        }),
    );
    let mut widgets = Widgets::default();
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 400.0),
            )),
            ..Default::default()
        },
        |ui| {
            widgets.begin_frame();
            widgets.widget(ui, &widget, &json!({}));
            widgets.finish_frame().unwrap();
        },
    );
    output.textures_delta.clear();
    for label in [
        "Slideshow",
        "Choose items",
        "Play folder",
        "Two files are missing.",
    ] {
        assert!(
            output.shapes.iter().any(|shape| matches!(
                &shape.shape,
                egui::Shape::Text(text) if text.galley.job.text == label
            )),
            "{label} is not on screen"
        );
    }
    let mut click = |index: usize| {
        let pos = widgets.geometry[&format!("browser.row.slides.choice.{index}")].center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut intents = Vec::new();
        for event in [egui::Event::PointerMoved(pos), button(true), button(false)] {
            intents.extend(frame(&ctx, &mut widgets, &widget, vec![event]));
        }
        intents.retain(|intent| intent.action == "edit");
        intents
    };
    let chosen = click(0);
    assert_eq!(chosen.len(), 1, "{chosen:?}");
    assert_eq!(chosen[0].value, json!({"row":"slides","value":"items"}));
    assert!(click(1).is_empty(), "a disabled button answered a click");
}

#[test]
fn passive_numeric_redraws_never_publish_rounded_or_clamped_settings() {
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    let widget = Widget::new(
        "browser",
        "settings-browser",
        "",
        json!({
            "title":"Text","pages":[],"settings":{},"sections":[{"plain":true,"rows":[
                {"id":"size","title":"Font size","kind":"number","inline":true,"value":14.6666666667,"min":4,"max":72,"places":1,"slider":true},
                {"id":"scrollback","title":"Scrollback","kind":"number","inline":true,"value":1000,"min":0,"max":100000}
            ]}]
        }),
    );
    let mut widgets = Widgets::default();
    for _ in 0..6 {
        let events = frame(&ctx, &mut widgets, &widget, vec![]);
        assert!(
            !events.iter().any(|e| e.action == "edit"),
            "passive redraw wrote settings: {events:?}"
        );
    }
}

#[test]
fn scene_container_gaps_do_not_change_the_shared_controls_internal_spacing() {
    let ctx = egui::Context::default();
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.spacing.item_spacing.y = 9.0;
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_style_of(egui::Theme::Dark, style);
    let widget = Widget::new("items", "tree-table", "", table(2))
        .with_properties(json!({"height":200,"row_height":20}));
    let mut direct = Widgets::default();
    frame(&ctx, &mut direct, &widget, vec![]);
    let direct_step = direct.geometry["items.row.1"].min.y - direct.geometry["items.row.0"].min.y;
    let source = format!(
        "---\nscene: 1\nname: spacing\ncitizen: test\n---\n```mix\n{}\n```\n",
        json!({"root":{"widget":"column","gap":0,"children":["items"]},"items":{"widget":"control","definition":widget.encode()}})
    );
    let mut view = SceneView::new(&source).unwrap();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        view.show(ui);
    });
    output.textures_delta.clear();
    let scene_step = view.geometry["items.row.1"].min.y - view.geometry["items.row.0"].min.y;
    assert_eq!(scene_step, direct_step);
}

#[test]
fn tree_table_virtualises_and_preserves_native_selection_modifiers() {
    let ctx = egui::Context::default();
    let mut widgets = Widgets::default();
    let w =
        Widget::new("items", "tree-table", "", table(3000)).with_properties(json!({"height":320}));
    frame(&ctx, &mut widgets, &w, vec![]);
    assert!(
        widgets
            .geometry
            .keys()
            .filter(|k| k.starts_with("items.row."))
            .count()
            < 30
    );
    assert!(!widgets.geometry.contains_key("items.row.2999"));
    let p = widgets.geometry["items.row.1"].center();
    frame(&ctx, &mut widgets, &w, vec![egui::Event::PointerMoved(p)]);
    let modifiers = egui::Modifiers {
        ctrl: true,
        shift: true,
        ..Default::default()
    };
    let intents = frame(
        &ctx,
        &mut widgets,
        &w,
        [true, false]
            .into_iter()
            .map(|pressed| egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers,
            })
            .collect(),
    );
    assert!(
        intents.iter().any(|i| i.action == "select"
            && i.value["key"] == "item-1"
            && i.value["ctrl"] == true
            && i.value["shift"] == true),
        "{intents:?}"
    );
}

#[test]
fn tree_table_admission_is_based_on_current_row_and_column_identity() {
    let w = Widget::new("renamed", "tree-table", "", table(3));
    assert!(
        w.admit(&json!({}), "activate", &json!({"key":"item-2"}))
            .is_ok()
    );
    assert!(
        w.admit(&json!({}), "activate", &json!({"key":"item-99"}))
            .is_err()
    );
    assert!(
        w.admit(&json!({}), "expand", &json!({"key":"item-2"}))
            .is_err()
    );
    assert!(
        w.admit(&json!({}), "sort", &json!({"column":"modified"}))
            .is_ok()
    );
    assert!(
        w.admit(&json!({}), "sort", &json!({"column":"unknown"}))
            .is_err()
    );
    assert!(
        w.admit(&json!({}), "command", &json!({"command":"disabled"}))
            .is_err()
    );
    let mut bad = table(3);
    bad["rows"][1]["key"] = json!("item-0");
    assert!(w.validate(&bad).is_err());
    for selection in [json!(["absent"]), json!(["item-0", "item-0"]), json!(false)] {
        let mut bad = table(3);
        bad["selected_keys"] = selection;
        assert!(w.validate(&bad).is_err());
    }
    let mut bad = table(3);
    bad["focused_key"] = json!("absent");
    assert!(w.validate(&bad).is_err());
}

#[test]
fn native_drag_to_a_folder_in_the_same_table_reaches_the_folder_before_background() {
    let ctx = egui::Context::default();
    let mut widgets = Widgets::default();
    let mut value = table(3);
    value["rows"][1]["drag_paths"] = json!(["/one"]);
    value["rows"][2]["drag_paths"] = json!(["/two"]);
    value["selected_keys"] = json!(["item-1", "item-2"]);
    value["focused_key"] = json!("item-1");
    let w = Widget::new("items", "tree-table", "", value).with_properties(json!({"height":320}));
    frame(&ctx, &mut widgets, &w, vec![]);
    let start = widgets.geometry["items.row.1"].center();
    let end = widgets.geometry["items.row.0"].center();
    frame(
        &ctx,
        &mut widgets,
        &w,
        vec![egui::Event::PointerMoved(start)],
    );
    frame(
        &ctx,
        &mut widgets,
        &w,
        vec![egui::Event::PointerButton {
            pos: start,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    frame(
        &ctx,
        &mut widgets,
        &w,
        vec![egui::Event::PointerMoved(start + egui::vec2(12.0, 0.0))],
    );
    frame(&ctx, &mut widgets, &w, vec![egui::Event::PointerMoved(end)]);
    let events = frame(
        &ctx,
        &mut widgets,
        &w,
        vec![egui::Event::PointerButton {
            pos: end,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(
        events.iter().any(|e| e.action == "drop"
            && e.value["destination"] == "item-0"
            && e.value["keys"] == json!(["item-1", "item-2"])),
        "{events:?}"
    );
    assert_eq!(events.iter().filter(|e| e.action == "drop").count(), 1);
}

#[test]
fn menus_and_forms_refuse_disabled_and_stale_choices() {
    let bar = Widget::new(
        "commands",
        "command-bar",
        "",
        json!([{"id":"go","label":"Go","enabled":false,"icon":"play"}]),
    );
    assert!(
        bar.admit(&json!({}), "command", &json!({"command":"go"}))
            .is_err()
    );
    let form = Widget::new(
        "prompt",
        "dialog-form",
        "",
        json!({"open":false,"title":"Name","body":"","field":"name","choices":[{"id":"ok","label":"OK","enabled":true}]}),
    );
    assert!(
        form.admit(&json!({}), "answer", &json!({"choice":"ok"}))
            .is_err()
    );
    let mut invalid = bar.initial.clone();
    invalid[0]["icon"] = json!("absent");
    assert!(bar.validate(&invalid).is_err());
    let open = Widget::new(
        "prompt",
        "dialog-form",
        "",
        json!({"open":true,"instance":2,"title":"Delete","body":"Pinned selection","field":null,"choices":[{"id":"ok","label":"Delete","enabled":true}]}),
    );
    for payload in [json!({"choice":"ok"}), json!({"choice":"ok","instance":1})] {
        assert!(open.admit(&json!({}), "answer", &payload).is_err());
    }
    assert!(
        open.admit(&json!({}), "answer", &json!({"choice":"ok","instance":2}))
            .is_ok()
    );
    let nested = Widget::new(
        "commands",
        "command-bar",
        "",
        json!([{"id":"parent","label":"Parent","enabled":false,"children":[{"id":"child","label":"Child","enabled":true}]}]),
    );
    assert!(
        nested
            .admit(&json!({}), "command", &json!({"command":"child"}))
            .is_err()
    );
}

fn scene(nodes: Value) -> String {
    format!("---\nscene: 1\nname: layout\ncitizen: test\n---\n```mix\n{nodes}\n```\n")
}
#[test]
fn dock_and_split_validate_bounds_and_expose_live_divider_geometry() {
    let nodes = json!({"root":{"widget":"dock","children":["heading","body"],"placements":{"heading":{"edge":"top","size":30},"body":{"edge":"fill"}}},"heading":{"widget":"text","text":"Header"},"body":{"widget":"split","children":["a","b"],"ratio":0.5,"on_change":"layout.change"},"a":{"widget":"text","text":"Left"},"b":{"widget":"text","text":"Right"}});
    let mut view = SceneView::new(&scene(nodes.clone())).unwrap();
    let ctx = egui::Context::default();
    let mut out = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 500.0),
            )),
            ..Default::default()
        },
        |ui| {
            view.show(ui);
        },
    );
    out.textures_delta.clear();
    assert!(view.geometry["a"].center().x < view.geometry["body.divider"].center().x);
    assert!(view.geometry["b"].center().x > view.geometry["body.divider"].center().x);
    assert!(view.admit_intent("body", "set", &json!(0.5)).is_ok());
    assert!(view.admit_intent("body", "set", &json!(1.5)).is_err());
    assert!(
        view.admit_intent("heading", "set", &json!("policy"))
            .is_err()
    );
    let mut bad = nodes.clone();
    bad["body"]["minimum"] = json!(0.9);
    bad["body"]["maximum"] = json!(0.1);
    assert!(SceneView::new(&scene(bad)).is_err());
    let mut bad = nodes;
    bad["root"]["placements"]["heading"]["edge"] = json!("fill");
    assert!(SceneView::new(&scene(bad)).is_err());
}

#[test]
fn a_split_divider_keeps_the_pressed_point_under_the_pointer() {
    for (axis, across) in [("horizontal", 800.0), ("vertical", 400.0)] {
        let source = scene(
            json!({"root":{"widget":"split","axis":axis,"children":["a","b"],"ratio":0.5,"on_change":"layout.change"},"a":{"widget":"text","text":"First"},"b":{"widget":"text","text":"Second"}}),
        );
        let mut view = SceneView::new(&source).unwrap();
        let ctx = egui::Context::default();
        let mut frame = |events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 400.0),
                )),
                events,
                ..Default::default()
            };
            let mut observed = Vec::new();
            let mut out = ctx.run_ui(input, |ui| observed = view.show(ui));
            out.textures_delta.clear();
            (observed, view.geometry["root.divider"])
        };
        let (_, grip) = frame(Vec::new());
        let start = grip.center();
        let to = |by: f32| {
            egui::Event::PointerMoved(if axis == "horizontal" {
                start + egui::vec2(by, 0.0)
            } else {
                start + egui::vec2(0.0, by)
            })
        };
        frame(vec![
            to(0.0),
            egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        // The scene keeps its old ratio, as when an app is slow to answer.
        for by in [40.0_f32, 60.0] {
            let (observed, _) = frame(vec![to(by)]);
            assert_eq!(observed.len(), 1, "{axis}");
            let ratio = observed[0].body["value"].as_f64().unwrap();
            let room = across - 6.0;
            let moved = ratio * room - (room * 0.5_f64).round();
            let wanted = f64::from(by);
            assert!(
                (moved - wanted).abs() < 0.01,
                "{axis} moved {moved} points, not {wanted}"
            );
            // An app answers each ratio with a new frame. Held still, the
            // divider must not turn that frame into another event.
            let (observed, _) = frame(Vec::new());
            assert!(observed.is_empty(), "{axis} sent {observed:?} again");
        }
    }
}

#[test]
fn dock_resize_native_events_and_admission_share_the_declared_fraction_bounds() {
    let source = scene(
        json!({"root":{"widget":"dock","on_change":"layout.change","children":["side","body"],"placements":{"side":{"edge":"left","fraction":0.2,"resizable":true,"min_fraction":0.1,"max_fraction":0.3},"body":{"edge":"fill"}}},"side":{"widget":"text","text":"Sidebar"},"body":{"widget":"text","text":"Body"}}),
    );
    let mut view = SceneView::new(&source).unwrap();
    for value in [0.1, 0.2, 0.3] {
        assert!(
            view.admit_intent("root", "set", &json!({"child":"side","fraction":value}))
                .is_ok()
        );
    }
    for value in [0.09, 0.31, 0.7] {
        assert!(
            view.admit_intent("root", "set", &json!({"child":"side","fraction":value}))
                .is_err()
        );
    }
    let ctx = egui::Context::default();
    let raw = |events| egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(800.0, 400.0),
        )),
        events,
        ..Default::default()
    };
    let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
        view.show(ui);
    });
    out.textures_delta.clear();
    let start = view.geometry["side.divider"].center();
    let mut out = ctx.run_ui(
        raw(vec![
            egui::Event::PointerMoved(start),
            egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]),
        |ui| {
            view.show(ui);
        },
    );
    out.textures_delta.clear();
    let mut observed = Vec::new();
    let mut out = ctx.run_ui(
        raw(vec![egui::Event::PointerMoved(egui::pos2(790.0, start.y))]),
        |ui| {
            observed = view.show(ui);
        },
    );
    out.textures_delta.clear();
    assert_eq!(observed.len(), 1);
    let value = &observed[0].body["value"];
    assert!((value["fraction"].as_f64().unwrap() - 0.3).abs() < 1e-6);
    assert!(view.admit_intent("root", "set", value).is_ok());
}

/// Two panes tell which one is active by their content alone. In high contrast
/// the active one has an outline too.
#[test]
fn the_focused_dock_has_an_outline_in_high_contrast_only() {
    let outlines = |contrast, focused: bool| {
        let source = json!({"root":{"widget":"dock","focused":focused,"children":["body"],"placements":{"body":{"edge":"fill"}}},"body":{"widget":"text","text":"Body"}});
        let mut view = SceneView::new(&scene(source)).unwrap();
        let ctx = egui::Context::default();
        toolkit::install(
            &ctx,
            &toolkit::Theme::for_context(design::DesignContext {
                contrast,
                ..Default::default()
            }),
        );
        let mut found = 0;
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                view.show(ui);
            });
            out.textures_delta.clear();
            found = out
                .shapes
                .iter()
                .filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if !r.stroke.is_empty()))
                .count();
        }
        found
    };
    use design::Contrast::{High, Normal};
    assert_eq!(outlines(High, true), 1);
    assert_eq!(outlines(High, false), 0);
    assert_eq!(outlines(Normal, true), 0);
}

/// Only the side edges of a panel have a least size; elsewhere it is refused.
#[test]
fn a_least_size_is_refused_where_it_does_nothing() {
    for (edge, panel, allowed) in [
        ("left", true, true),
        ("right", true, true),
        ("top", true, false),
        ("left", false, false),
    ] {
        let source = json!({"root":{"widget":"dock","children":["side","body"],"placements":{"side":{"edge":edge,"fraction":0.2,"panel":panel,"min_size":140},"body":{"edge":"fill"}}},"side":{"widget":"text","text":"Side"},"body":{"widget":"text","text":"Body"}});
        let refused = SceneView::new(&scene(source)).err();
        assert_eq!(refused.is_none(), allowed, "{edge} {panel}: {refused:?}");
        assert!(refused.is_none_or(|e| e.contains("min_size")));
    }
}

#[test]
fn a_panel_under_its_least_size_is_shown_wider_and_not_reported() {
    let source = json!({"root":{"widget":"dock","on_change":"layout.change","children":["side","body"],"placements":{"side":{"edge":"left","fraction":0.12,"resizable":true,"panel":true,"min_fraction":0.1,"max_fraction":0.3,"min_size":140},"body":{"edge":"fill","panel":true}}},"side":{"widget":"dock","children":["label"],"placements":{"label":{"edge":"fill"}}},"label":{"widget":"text","text":"Label"},"body":{"widget":"text","text":"Body"}});
    let mut view = SceneView::new(&scene(source)).unwrap();
    let ctx = egui::Context::default();
    let mut frame = |events| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 400.0),
            )),
            events,
            ..Default::default()
        };
        let mut observed = Vec::new();
        let mut out = ctx.run_ui(input, |ui| observed = view.show(ui));
        out.textures_delta.clear();
        observed
    };
    for _ in 0..4 {
        assert!(frame(Vec::new()).is_empty(), "a held width is not a resize");
    }
    let at = |x: f32| egui::pos2(x, 200.0);
    let press = |x: f32| egui::Event::PointerButton {
        pos: at(x),
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    };
    // The edge is at 140 points, not at the saved 96, so a drag starts there.
    frame(vec![egui::Event::PointerMoved(at(140.0))]);
    frame(vec![press(140.0)]);
    let mut sent = frame(vec![egui::Event::PointerMoved(at(200.0))]);
    sent.extend(frame(Vec::new()));
    let last = sent.last().expect("a drag past the least size is reported");
    let fraction = last.body["value"]["fraction"].as_f64().unwrap();
    assert!((fraction - 0.25).abs() < 0.01, "sent {fraction}");
}

#[test]
fn a_resized_pane_reports_its_size_once() {
    // An egui panel shrinks to its contents, so the resized one holds a dock,
    // which fills its width.
    let side = |panel: bool| json!({"root":{"widget":"dock","on_change":"layout.change","children":["side","body"],"placements":{"side":{"edge":"left","fraction":0.2,"resizable":true,"panel":panel,"min_fraction":0.1,"max_fraction":0.3},"body":{"edge":"fill","panel":panel}}},"side":{"widget":"dock","children":["label"],"placements":{"label":{"edge":"fill"}}},"label":{"widget":"text","text":"Label"},"body":{"widget":"text","text":"Body"}});
    let panes = json!({"root":{"widget":"panes","on_change":"layout.change","children":["a","b","c"],"left_fraction":0.2,"right_fraction":0.4},"a":{"widget":"dock","children":["label"],"placements":{"label":{"edge":"fill"}}},"label":{"widget":"text","text":"Label"},"b":{"widget":"text","text":"B"},"c":{"widget":"text","text":"C"}});
    for (name, mut source, field) in [
        ("edge", side(false), "fraction"),
        ("panel", side(true), "fraction"),
        ("panes", panes, "left"),
    ] {
        let mut view = SceneView::new(&scene(source.clone())).unwrap();
        let ctx = egui::Context::default();
        let frame = |view: &mut SceneView, events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 400.0),
                )),
                events,
                ..Default::default()
            };
            let mut observed = Vec::new();
            let mut out = ctx.run_ui(input, |ui| observed = view.show(ui));
            out.textures_delta.clear();
            observed
        };
        let at = |x: f32| egui::pos2(x, 200.0);
        let button = |x: f32, pressed| egui::Event::PointerButton {
            pos: at(x),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for _ in 0..3 {
            frame(&mut view, Vec::new());
        }
        assert!(frame(&mut view, Vec::new()).is_empty(), "{name} is at rest");
        // The scene never changes, like an app that refuses the new size.
        frame(&mut view, vec![egui::Event::PointerMoved(at(160.0))]);
        frame(&mut view, vec![button(160.0, true)]);
        let mut sent = Vec::new();
        for x in [140.0, 100.0, 40.0] {
            sent.extend(frame(&mut view, vec![egui::Event::PointerMoved(at(x))]));
            sent.extend(frame(&mut view, Vec::new()));
        }
        assert!(!sent.is_empty(), "{name} was not resized");
        for event in &sent {
            let value = event.body["value"][field].as_f64().unwrap();
            if name != "panes" {
                assert!((0.1 - 1e-6..=0.3).contains(&value), "{name} sent {value}");
            }
        }
        for held in 0..3 {
            let again = frame(&mut view, Vec::new());
            assert!(again.is_empty(), "{name} held {held}: sent {again:?} again");
        }
        frame(&mut view, vec![button(40.0, false)]);
        frame(&mut view, Vec::new());
        for rest in 0..3 {
            let again = frame(&mut view, Vec::new());
            assert!(
                again.is_empty(),
                "{name} released {rest}: sent {again:?} again"
            );
        }
        // The app takes the size, then goes back to the one it had. A panel in
        // a dock keeps its own width, so the app must hear about that width
        // again. `panes` follow the scene instead.
        let before = source.clone();
        let last = sent.last().unwrap().body["value"].clone();
        if name == "panes" {
            source["root"]["left_fraction"] = last["left"].clone();
            source["root"]["right_fraction"] = last["right"].clone();
        } else {
            source["root"]["placements"]["side"]["fraction"] = last["fraction"].clone();
        }
        for (step, source, expected) in [
            ("taken", source, 0),
            ("put back", before, usize::from(name == "panel")),
        ] {
            view = SceneView::new(&scene(source)).unwrap();
            let heard: Vec<_> = (0..4).flat_map(|_| frame(&mut view, Vec::new())).collect();
            assert_eq!(heard.len(), expected, "{name} {step}: {heard:?}");
        }
    }
}

fn panes_source() -> Value {
    let mut source = json!({"root":{"widget":"panes","on_change":"layout.change","children":["a","b","c"],"left_fraction":0.2,"right_fraction":0.625}});
    for id in ["a", "b", "c"] {
        source[id] = json!({"widget":"dock","children":[format!("{id}-text")],"placements":{format!("{id}-text"):{"edge":"fill"}}});
        source[format!("{id}-text")] = json!({"widget":"text","text":"Text"});
    }
    source
}

#[test]
fn pane_headers_align_painted_titles_buttons_icons_and_rows() {
    use egui::{Rect, Shape, Vec2, vec2};
    for (density, height, side, inset) in [
        (0.85, 38.0, 28.0, 7.0),
        (1.0, 44.0, 32.0, 8.0),
        (1.2, 52.0, 38.0, 10.0),
    ] {
        for text_scale in [1.0, 1.5] {
            let ctx = egui::Context::default();
            let theme = toolkit::Theme::embedded().with_ui(toolkit::ui_scale::CommonUi {
                density,
                text_scale,
                ..Default::default()
            });
            viu::appearance::install_theme(&ctx, &theme).unwrap();
            let style = &toolkit::chrome::Chrome::of(&ctx).style;
            let gap = style.item_spacing_x.round() as f32;
            let group = style.divider_slot.round() as f32;
            for controls in [false, true] {
                let mut nodes = panes_source();
                nodes["root"]["left_fraction"] = json!(0.33);
                nodes["root"]["right_fraction"] = json!(0.5);
                let panes = [("a", "sidebar"), ("b", "plain"), ("c", "dock")];
                for (id, frame) in panes {
                    let body = format!("{id}-text");
                    let toggle = format!("{id}-toggle");
                    nodes[id] = json!({"widget":"section","frame":frame,"focused":true,
                        "titles":[frame],"children":[body]});
                    nodes[&body]["text"] = json!(body);
                    if controls {
                        nodes[id]["leading"] = json!(toggle);
                        nodes[id]["children"] = json!([toggle, body]);
                        nodes[&toggle] = json!({"widget":"control","definition":{
                            "kind":"command-bar","id":toggle,"label":"Toggle",
                            "properties":{"style":"gold","hostable":false,"button_size":"toolbar"},
                            "initial":[{"id":"flip","icon":"panel-left","label":"Toggle","enabled":true}]
                        }});
                        if id == "c" {
                            nodes[id]["actions"] = json!([
                                {"id":"one","icon":"mail","label":"Reply"},
                                {"id":"two","icon":"mail","label":"Chat"},
                                {"id":"three","icon":"mail","label":"Reply All"},
                                {"separator":true},
                                {"id":"four","icon":"mail","label":"Delete"}
                            ]);
                        }
                    }
                }
                let mut view = SceneView::new(&scene(nodes)).unwrap();
                let mut render = || {
                    ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(
                                egui::Pos2::ZERO,
                                vec2(1800., 500.),
                            )),
                            ..Default::default()
                        },
                        |ui| {
                            view.show(ui);
                        },
                    )
                };
                render().drop_without_applying_deltas();
                let output = render();
                let text = |name: &str| {
                    output
                        .shapes
                        .iter()
                        .find_map(|s| match &s.shape {
                            Shape::Text(t) if t.galley.text() == name => {
                                Some(Rect::from_min_size(t.pos, t.galley.size()))
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("missing {name} at {density}/{text_scale}"))
                };
                let icons: Vec<_> = output
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        Shape::Rect(r) if r.brush.is_some() => Some(r.rect),
                        _ => None,
                    })
                    .collect();
                let top = view.geometry["a"].top();
                let centre = top + height / 2.0;
                for (id, frame) in panes {
                    let left = view.geometry[id].left() + inset;
                    let body = view.geometry[&format!("{id}-text")];
                    assert_eq!(view.geometry[id].top(), top);
                    assert_eq!(body.left_top(), egui::pos2(left, top + height));
                    if controls {
                        let button = view.geometry[&format!("{id}-toggle.command.flip")];
                        assert_eq!(button.size(), Vec2::splat(side));
                        assert_eq!(button.left_center(), egui::pos2(left, centre));
                        assert!(
                            icons.contains(&Rect::from_center_size(
                                button.center(),
                                Vec2::splat(16.0)
                            ))
                        );
                        if id == "c" {
                            let mut x = button.right() + gap;
                            for label in ["Reply", "Chat", "Reply All", "Delete"] {
                                if label == "Delete" {
                                    x += group;
                                }
                                let icon = Rect::from_min_size(
                                    egui::pos2(x, centre - 8.0),
                                    Vec2::splat(16.0),
                                );
                                assert!(icons.contains(&icon), "{label} {icon:?} in {icons:?}");
                                let label = text(label);
                                assert!((label.center().y - centre).abs() <= 0.5);
                                // Font advances are fractional. Compare the next icon
                                // with the pixel edge of the preceding label.
                                x = label.right().round() + gap;
                            }
                            continue;
                        }
                    }
                    let title = text(frame);
                    assert_eq!(title.left(), left + if controls { side + gap } else { 0.0 });
                    assert_eq!(title.top().fract(), 0.0);
                    assert!((title.center().y - centre).abs() <= 0.5);
                }
                output.drop_without_applying_deltas();
            }
        }
    }
}

fn scrolling_panes(rows: usize, chat: bool) -> SceneView {
    let folders: Vec<_> = (0..rows)
        .map(|n| json!({"key":format!("folder-{n}"),"cells":[format!("Folder {n}")],
            "icon":"folder","depth":0,"branch":false,"expanded":false,"selected":false,"focused":false,"count":2}))
        .collect();
    let lines: Vec<_> = (0..rows)
        .map(|n| json!({"id":format!("line-{n}"),"kind":"text","text":format!("Line {n}")}))
        .collect();
    let mut nodes = panes_source();
    nodes.as_object_mut().unwrap().remove("a-text");
    nodes.as_object_mut().unwrap().remove("b-text");
    nodes.as_object_mut().unwrap().remove("c-text");
    nodes["a"] = json!({"widget":"section","frame":"sidebar","titles":["Accounts"],
        "children":["folders"]});
    nodes["folders"] = json!({"widget":"control","definition":{
        "id":"folders","kind":"tree-table","label":"Accounts","initial":{
            "key":"folders","columns":[{"id":"name","label":""}],"rows":folders
        },"properties":{"style":"outline","row_layout":"sides","keyboard":true}
    }});
    nodes["b"] = json!({"widget":"section","titles":["Inbox"],"children":["messages"]});
    nodes["messages"] = json!({"widget":"control","definition":{
        "id":"messages","kind":"tree-table","label":"Messages","initial":{
            "key":"messages","columns":[{"id":"subject","label":"Subject","remainder":true}],
            "rows":folders
        },"properties":{"style":if chat {"sides"} else {"gold"},"pager":false}
    }});
    if chat {
        nodes["c"] =
            json!({"widget":"dock","children":["lines"],"placements":{"lines":{"edge":"fill"}}});
        nodes["lines"] = json!({"widget":"control","definition":{
            "id":"lines","kind":"block-list","label":"Chat lines","initial":lines,
            "properties":{"scroll_room":true}
        }});
    } else {
        nodes["c"] = json!({"widget":"section","titles":["Reader"],"children":["surface"]});
        nodes["surface"] =
            json!({"widget":"content","settings":{"padding":16},"children":["prose"]});
        nodes["prose"] = json!({"widget":"text","text":"Body text\n".repeat(rows)});
    }
    SceneView::new(&scene(nodes)).unwrap()
}

fn scroll_bars(
    h: &egui_kittest::Harness<'_, (SceneView, Vec<viu::view::Event>)>,
) -> Vec<egui::Rect> {
    use egui_kittest::kittest::Queryable;
    let mut bars: Vec<_> = h
        .query_all_by_role(egui::accesskit::Role::ScrollBar)
        .map(|node| node.rect())
        .collect();
    bars.sort_by(|a, b| a.left().total_cmp(&b.left()));
    bars
}

fn pane_scroll_harness(
    scale: f32,
    rows: usize,
    chat: bool,
) -> egui_kittest::Harness<'static, (SceneView, Vec<viu::view::Event>)> {
    let mut h = egui_kittest::Harness::builder()
        .with_size(egui::vec2(1000.0, 400.0))
        .with_pixels_per_point(scale)
        .with_context_setup(|ctx| {
            viu::appearance::install_theme(ctx, &toolkit::Theme::embedded()).unwrap();
        })
        .build_ui_state(
            |ui, (view, events)| {
                // The harness adds an outer margin. An app's pane host uses
                // the window content rect, as this child does.
                let rect = ui.ctx().content_rect();
                let mut window = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                window.set_clip_rect(rect);
                events.extend(view.show(&mut window));
            },
            (scrolling_panes(rows, chat), Vec::new()),
        );
    h.run_steps(4);
    h
}

#[test]
fn pane_scrollbars_reach_the_edges_with_fixed_content_insets() {
    use egui_kittest::kittest::Queryable;
    for scale in [1.0, 2.5] {
        for chat in [false, true] {
            let mut h = pane_scroll_harness(scale, 48, chat);
            let bars = scroll_bars(&h);
            assert_eq!(bars.len(), 3, "scale {scale}, chat {chat}: {bars:?}");
            let geo = &h.state().0.geometry;
            let card = h
                .output()
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(r)
                        if r.rect.height() > 300.0
                            && r.corner_radius != egui::CornerRadius::ZERO =>
                    {
                        Some(r.rect)
                    }
                    _ => None,
                })
                .expect("the rounded Accounts card");
            let divider = h
                .query_all_by_role(egui::accesskit::Role::Splitter)
                .map(|node| node.rect().center().x)
                .fold(f32::NEG_INFINITY, f32::max);
            let right = h.ctx.content_rect().right();
            let tolerance = 0.5 / scale;
            assert!(
                (bars[0].right() - card.right()).abs() <= tolerance,
                "{bars:?} vs card {card:?}"
            );
            assert!(
                (bars[1].right() - divider).abs() <= tolerance,
                "{bars:?} vs divider {divider}"
            );
            assert!(
                (bars[2].right() - right).abs() <= tolerance,
                "{bars:?} vs right {right}"
            );
            let window = h.ctx.content_rect();
            let radius = toolkit::chrome::Chrome::of(&h.ctx).frame.radius;
            assert!(bars[2].top() >= window.top() + radius - tolerance);
            assert!(bars[2].bottom() <= window.bottom() - radius + tolerance);
            let folder = geo["folders.key.folder-0"];
            let body_key = if chat { "lines.line-0" } else { "prose" };
            let body = geo[body_key];
            assert!(folder.right() <= bars[0].left() + tolerance);
            assert!(body.right() <= bars[2].left() + tolerance);
            assert!(folder.left() > geo["root"].left() + 8.0);
            assert!(body.left() > divider);

            h.state_mut().0 = scrolling_panes(1, chat);
            h.run_steps(4);
            assert!(scroll_bars(&h).is_empty());
            let geo = &h.state().0.geometry;
            assert_eq!(geo["folders.key.folder-0"].x_range(), folder.x_range());
            assert_eq!(geo[body_key].x_range(), body.x_range());
        }
    }
}

#[test]
fn pane_divider_and_scrollbar_each_own_their_drag() {
    use egui_kittest::kittest::Queryable;
    for scale in [1.0, 2.5] {
        let mut h = pane_scroll_harness(scale, 48, false);
        let start_y = h.state().0.geometry["folders.key.folder-0"].top();
        let bar = scroll_bars(&h)[0];
        let divider_x = h
            .query_all_by_role(egui::accesskit::Role::Splitter)
            .map(|node| node.rect().center().x)
            .fold(f32::INFINITY, f32::min);
        let mut drag = |from: egui::Pos2, to: egui::Pos2| {
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            h.event(egui::Event::PointerMoved(from));
            h.run_steps(1);
            h.event(button(from, true));
            h.run_steps(1);
            h.event(egui::Event::PointerMoved(to));
            h.run_steps(2);
            h.event(button(to, false));
            h.run_steps(2);
            (
                h.state().0.geometry["folders.key.folder-0"].top(),
                h.state().1.len(),
            )
        };
        let from = egui::pos2(bar.center().x, bar.top() + 10.0);
        let (scrolled, resized) = drag(from, from + egui::vec2(0.0, 60.0));
        assert!(scrolled < start_y - 10.0);
        assert_eq!(resized, 0);
        let divider = egui::pos2(divider_x, from.y);
        let (after, resized) = drag(divider, divider + egui::vec2(50.0, 30.0));
        assert!(resized > 0, "the divider did not move at scale {scale}");
        assert_eq!(after, scrolled);
    }
}

fn panes_frame(
    ctx: &egui::Context,
    view: &mut SceneView,
    width: f32,
    events: Vec<egui::Event>,
) -> Vec<viu::view::Event> {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 400.0),
        )),
        events,
        ..Default::default()
    };
    let mut observed = Vec::new();
    let mut out = ctx.run_ui(input, |ui| observed = view.show(ui));
    out.textures_delta.clear();
    observed
}

/// Where the second and the third pane start, as shares of the window.
fn panes_start(view: &SceneView, width: f32) -> [f32; 2] {
    ["b", "c"].map(|id| view.geometry[id].left() / width)
}

fn point(x: f32) -> egui::Event {
    egui::Event::PointerMoved(egui::pos2(x, 200.0))
}

fn press(x: f32, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos: egui::pos2(x, 200.0),
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn pane_visibility_preserves_widths_and_routes_tab_and_dividers() {
    use egui_kittest::kittest::Queryable;
    let mut source = panes_source();
    for port in ["left_visible", "center_visible", "right_visible", "focus"] {
        source["root"][port] = json!(format!("= $model.{port}"));
    }
    source["root"]["keyboard"] = json!(true);
    let model = |left, center, right, focus| json!({"left_visible":left,"center_visible":center,"right_visible":right,"focus":focus});
    let mut h = egui_kittest::Harness::builder()
        .with_size(egui::vec2(1000.0, 400.0))
        .with_context_setup(|ctx| {
            viu::appearance::install_theme(ctx, &toolkit::Theme::embedded()).unwrap();
        })
        .build_ui_state(
            |ui, (view, events)| {
                let rect = ui.ctx().content_rect();
                let mut window = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                window.set_clip_rect(rect);
                events.extend(view.show(&mut window));
            },
            (
                SceneView::with_model(&scene(source), model(true, true, true, "left")).unwrap(),
                Vec::new(),
            ),
        );
    h.run_steps(4);
    let divider = h
        .query_all_by_role(egui::accesskit::Role::Splitter)
        .map(|node| node.rect().center().x)
        .fold(f32::INFINITY, f32::min);
    for event in [
        point(divider),
        press(divider, true),
        point(divider + 45.0),
        press(divider + 45.0, false),
    ] {
        h.event(event);
        h.run_steps(2);
    }
    assert!(
        h.state()
            .1
            .iter()
            .any(|e| e.body["value"]["left"].is_number())
    );
    let before = ["a", "b", "c"].map(|id| h.state().0.geometry[id]);
    let gap = before[1].left() - before[0].right();
    for (left, center, right, ids, from, to) in [
        (false, true, true, &["b", "c"][..], "center", "right"),
        (true, false, true, &["a", "c"][..], "left", "right"),
        (false, false, true, &["c"][..], "right", "right"),
        (false, false, false, &["b"][..], "center", "center"),
        (true, true, true, &["a", "b", "c"][..], "left", "center"),
    ] {
        h.state_mut()
            .0
            .apply_model(model(left, center, right, from))
            .unwrap();
        h.run_steps(3);
        let geo = &h.state().0.geometry;
        for id in ["a", "b", "c"] {
            assert_eq!(geo.contains_key(id), ids.contains(&id), "{ids:?}");
        }
        let panes: Vec<_> = ids.iter().map(|id| geo[*id]).collect();
        assert!((panes[0].left() - before[0].left()).abs() < 2.0);
        assert!((panes.last().unwrap().right() - before[2].right()).abs() < 2.0);
        for pair in panes.windows(2) {
            assert!((pair[1].left() - pair[0].right() - gap).abs() < 2.0);
        }
        assert_eq!(
            h.query_all_by_role(egui::accesskit::Role::Splitter).count(),
            ids.len() - 1
        );
        h.state_mut().1.clear();
        h.event(egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.run_steps(1);
        assert_eq!(
            h.state()
                .1
                .iter()
                .find_map(|e| e.body["value"]["focus"].as_str()),
            (from != to).then_some(to)
        );
    }
    for (id, rect) in ["a", "b", "c"].into_iter().zip(before) {
        assert!((h.state().0.geometry[id].width() - rect.width()).abs() < 2.0);
    }
}

#[test]
fn panes_keep_their_shares_when_the_window_changes() {
    let mut source = panes_source();
    let mut view = SceneView::new(&scene(source.clone())).unwrap();
    let ctx = egui::Context::default();
    let near = |got: [f32; 2], want: [f32; 2]| {
        assert!(
            (0..2).all(|i| (got[i] - want[i]).abs() < 0.03),
            "{got:?} is not {want:?}"
        );
    };
    let mut sent = Vec::new();
    for width in [1000.0, 1001.0, 2000.0, 1400.0] {
        for _ in 0..3 {
            sent.extend(panes_frame(&ctx, &mut view, width, Vec::new()));
        }
        near(panes_start(&view, width), [0.2, 0.5]);
    }
    assert!(sent.is_empty(), "nobody dragged anything: {sent:?}");

    // A drag is a new share, which holds in the next window size too.
    let mut dragged = Vec::new();
    for events in [
        vec![point(280.0)],
        vec![press(280.0, true)],
        vec![point(350.0)],
        vec![point(420.0)],
        vec![press(420.0, false)],
        vec![],
    ] {
        dragged.extend(panes_frame(&ctx, &mut view, 1400.0, events));
    }
    let left = dragged.last().expect("the drag is reported").body["value"]["left"]
        .as_f64()
        .unwrap();
    assert!((left - 0.3).abs() < 0.02, "{left}");
    panes_frame(&ctx, &mut view, 2000.0, Vec::new());
    panes_frame(&ctx, &mut view, 2000.0, Vec::new());
    assert!((panes_start(&view, 2000.0)[0] - 0.3).abs() < 0.03);

    // The scene can set a share at any time.
    source["root"]["left_fraction"] = json!(0.15);
    view = SceneView::new(&scene(source)).unwrap();
    panes_frame(&ctx, &mut view, 2000.0, Vec::new());
    panes_frame(&ctx, &mut view, 2000.0, Vec::new());
    assert!((panes_start(&view, 2000.0)[0] - 0.15).abs() < 0.03);
}

#[test]
fn panes_take_slow_drags_and_what_the_scene_says_meanwhile() {
    let mut source = panes_source();
    let mut view = SceneView::new(&scene(source.clone())).unwrap();
    let ctx = egui::Context::default();
    let settle = |view: &mut SceneView, width: f32| {
        for _ in 0..3 {
            panes_frame(&ctx, view, width, Vec::new());
        }
        panes_start(view, width)
    };
    settle(&mut view, 1400.0);
    // Less than half a point in each frame.
    let mut sent = panes_frame(&ctx, &mut view, 1400.0, vec![point(280.0)]);
    sent.extend(panes_frame(
        &ctx,
        &mut view,
        1400.0,
        vec![press(280.0, true)],
    ));
    for step in 1..=250 {
        let x = 280.0 + 0.4 * step as f32;
        sent.extend(panes_frame(&ctx, &mut view, 1400.0, vec![point(x)]));
    }
    sent.extend(panes_frame(
        &ctx,
        &mut view,
        1400.0,
        vec![press(380.0, false)],
    ));
    let value = &sent.last().expect("a slow drag is reported").body["value"];
    let left = value["left"].as_f64().unwrap() as f32;
    assert!((left - 380.0 / 1400.0).abs() < 0.01, "{left}");
    // An answer to an earlier report is not a new wish.
    let earlier = &sent[sent.len() / 2].body["value"];
    source["root"]["left_fraction"] = earlier["left"].clone();
    source["root"]["right_fraction"] = earlier["right"].clone();
    view = SceneView::new(&scene(source.clone())).unwrap();
    let start = settle(&mut view, 1400.0)[0];
    assert!((start - left).abs() < 0.02, "{start} is not {left}");

    // The scene sets a share while the button is down over something else.
    source["root"]["left_fraction"] = value["left"].clone();
    source["root"]["right_fraction"] = value["right"].clone();
    view = SceneView::new(&scene(source.clone())).unwrap();
    settle(&mut view, 1400.0);
    panes_frame(&ctx, &mut view, 1400.0, vec![point(1200.0)]);
    panes_frame(&ctx, &mut view, 1400.0, vec![press(1200.0, true)]);
    source["root"]["left_fraction"] = json!(0.15);
    source["root"]["right_fraction"] = json!(0.5);
    view = SceneView::new(&scene(source.clone())).unwrap();
    settle(&mut view, 1400.0);
    panes_frame(&ctx, &mut view, 1400.0, vec![press(1200.0, false)]);
    let [list, reader] = settle(&mut view, 1400.0);
    assert!((list - 0.15).abs() < 0.03 && (reader - 0.575).abs() < 0.03);

    // The last pane is away while the window grows.
    source["root"]["right_visible"] = json!(false);
    view = SceneView::new(&scene(source.clone())).unwrap();
    for width in [1400.0, 2000.0] {
        for _ in 0..3 {
            panes_frame(&ctx, &mut view, width, Vec::new());
        }
    }
    source["root"]["right_visible"] = json!(true);
    view = SceneView::new(&scene(source)).unwrap();
    let reader = settle(&mut view, 2000.0)[1];
    assert!((reader - 0.575).abs() < 0.03, "{reader}");
}

#[test]
fn a_drag_in_a_narrow_window_leaves_the_other_pane_its_share() {
    let mut source = panes_source();
    for (name, value) in [
        ("left_fraction", json!(0.5)),
        ("right_fraction", json!(0.5)),
        ("narrow_below", json!(900)),
        ("narrow_left_range", json!([0.12, 0.35])),
        ("narrow_right_range", json!([0.2, 0.7])),
    ] {
        source["root"][name] = value;
    }
    let mut view = SceneView::new(&scene(source)).unwrap();
    let ctx = egui::Context::default();
    let settle = |view: &mut SceneView, width: f32| {
        for _ in 0..3 {
            panes_frame(&ctx, view, width, Vec::new());
        }
        panes_start(view, width)
    };
    settle(&mut view, 1400.0);
    let [list, reader] = settle(&mut view, 800.0);
    assert!((list - 0.35).abs() < 0.03 && (reader - 0.675).abs() < 0.03);
    // The right divider, from 540 to 500 of 800 points.
    for events in [
        vec![point(540.0)],
        vec![press(540.0, true)],
        vec![point(520.0)],
        vec![point(500.0)],
        vec![press(500.0, false)],
    ] {
        let sent = panes_frame(&ctx, &mut view, 800.0, events);
        assert!(sent.is_empty(), "a narrow window reports nothing: {sent:?}");
    }
    let [list, reader] = settle(&mut view, 1400.0);
    assert!((list - 0.5).abs() < 0.03, "{list}");
    assert!((reader - 0.712).abs() < 0.03, "{reader}");
}
