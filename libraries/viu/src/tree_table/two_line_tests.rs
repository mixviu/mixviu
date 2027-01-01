// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

const SUBJECT: &str = "Revised plans for the community garden working bee and barbecue";
const NAME: &str = "Alexandra Montgomery and the volunteers";
const DATE: &str = "28/05/2025";

fn messages() -> (Widget, Value) {
    let mut widget = Widget::new("messages", "tree-table", "", json!({}));
    widget.properties = json!({"style":"gold","pager":false,"two_line":["from","date","subject"]});
    let mut rows = vec![
        json!({"key":"event","cells":["Planning meeting","Library","Today 14:00"],
            "markers":[["calendar","repeat"],[],[]],"weak_cells":[false,true,true]}),
        json!({"key":"now","divider":"Now"}),
        json!({"key":"mail","cells":[SUBJECT,NAME,DATE],"strong":true,"markers":[["paperclip","flag"],[],[]]}),
        json!({"key":"chat","cells":["See you there","Riley","Wed 23:58"],"markers":[["message-square"],[],[]],"weak_cells":[false,false,true]}),
    ];
    for i in 4..1000 {
        rows.push(json!({"key":i.to_string(),"cells":[format!("Notes from session {i}"),"Jess Nguyen","28 May"],"weak_cells":[false,false,true]}));
    }
    for row in &mut rows {
        if row["cells"].is_array() {
            row["depth"] = json!(0);
            for field in ["branch", "expanded", "selected", "focused"] {
                row[field] = json!(false);
            }
        }
    }
    let value = json!({
        "key":"inbox","columns":[
            {"id":"subject","label":"Subject","fraction":0.55,"min_width":60},
            {"id":"from","label":"From","remainder":true,"min_width":60},
            {"id":"date","label":"Date","samples":["23:58","Wed 23:58","28 May",DATE],"align":"right"}
        ],
        "rows":rows,"state":{"sort":{"column":"date","order":"descending"},"selection":["chat"],"focus":3}
    });
    validate_style(&value, &widget.properties).unwrap();
    (widget, value)
}

fn theme(scale: f64) -> toolkit::Theme {
    toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
        text_scale: scale,
        ..Default::default()
    })
}

#[test]
fn switch_keeps_dates_whole_and_lays_out_only_visible_rows() {
    let (widget, value) = messages();
    for scale in [1.0, 1.5] {
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &theme(scale));
        for width in [300., 420., 560., 800., 300.] {
            let stacked = width <= 420. || (scale == 1.5 && width == 560.);
            for pass in 0..2 {
                SAMPLE_LAYOUTS.set(0);
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 360.))),
                        ..Default::default()
                    },
                    |ui| {
                        draw_gold(ui, &widget, &value, &mut Vec::new());
                    },
                );
                let texts: Vec<_> = out
                    .shapes
                    .iter()
                    .filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) => Some((t, shape.clip_rect)),
                        _ => None,
                    })
                    .collect();
                let find = |s: &str| texts.iter().copied().find(|(t, _)| t.galley.text() == s);
                let (date, clip) = find(DATE).unwrap();
                let (name, _) = find(NAME).unwrap();
                let (subject, _) = find(SUBJECT).unwrap();
                assert_eq!(find("Subject").is_none(), stacked, "{width} {scale}");
                assert_eq!(subject.pos.y > name.pos.y + 5., stacked);
                assert!(find("Now").is_some() && find("See you there").is_some());
                assert!(
                    !date.galley.elided
                        && clip.expand(1.).contains_rect(date.visual_bounding_rect())
                );
                if stacked {
                    let (next, _) = find("Riley").unwrap();
                    let middle = |t: &egui::epaint::TextShape| t.visual_bounding_rect().center().y;
                    let within = subject.pos.y - name.pos.y;
                    let between = next.pos.y - subject.pos.y;
                    assert!(between >= within + 6., "{within} {between} at {scale}");
                    let size = |t: &egui::epaint::TextShape| {
                        t.galley.job.sections[0].format.font_id.size
                    };
                    let (weak_date, _) = find("Today 14:00").unwrap();
                    let (weak_name, _) = find("Library").unwrap();
                    assert_eq!(size(date), size(weak_date), "one size for times");
                    assert_eq!(size(name), size(weak_name), "one size for names");
                    assert!((middle(date) - middle(name)).abs() < 2.);
                }
                if width == 300. {
                    assert!(name.galley.elided && subject.galley.elided);
                }
                let count = texts
                    .iter()
                    .filter(|(t, _)| t.galley.text().starts_with("Notes from session"))
                    .count();
                assert!((1..=12).contains(&count), "{count} extra rows painted");
                if stacked || pass == 1 {
                    assert_eq!(SAMPLE_LAYOUTS.get(), 0);
                }
                out.textures_delta.clear();
            }
        }
    }
}

#[test]
fn reflow_and_new_mail_keep_the_first_visible_message() {
    let (widget, mut value) = messages();
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &theme(1.));
    value["start_key"] = json!("500");
    for width in [800., 300., 300., 560.] {
        for _ in 0..2 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 360.))),
                    ..Default::default()
                },
                |ui| {
                    draw_gold(ui, &widget, &value, &mut Vec::new());
                },
            );
            let first = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t)
                    if t.galley.text().starts_with("Notes from session")
                        && shape.clip_rect.contains(t.visual_bounding_rect().center()) =>
                {
                    Some(t.galley.text())
                }
                _ => None,
            });
            assert_eq!(first, Some("Notes from session 500"), "{width}");
            out.textures_delta.clear();
        }
        value["start_key"] = Value::Null;
        let rows = value["rows"].as_array_mut().unwrap();
        let last = rows.pop().unwrap();
        rows.insert(2, last);
    }
}

#[test]
#[ignore = "offscreen renderer, set TABLE_PICTURES to the destination directory"]
fn two_line_pictures() {
    let path = std::path::PathBuf::from(std::env::var_os("TABLE_PICTURES").unwrap());
    std::fs::create_dir_all(&path).unwrap();
    for scale in [1.0, 1.5] {
        for width in [300, 420, 560, 800] {
            let (widget, value) = messages();
            let size = vec2(width as f32, 360.);
            let mut harness = egui_kittest::Harness::builder()
                .with_size(size)
                .wgpu()
                .build_ui(move |ui| {
                    let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    child.set_clip_rect(rect);
                    draw_gold(&mut child, &widget, &value, &mut Vec::new());
                });
            toolkit::install(&harness.ctx, &theme(scale));
            harness.run();
            harness
                .render()
                .unwrap()
                .save(path.join(format!("list-{width}-{scale}.png")))
                .unwrap();
        }
    }
}
