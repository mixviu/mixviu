// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::view::tests::content;

// Exercise the hidden controls too, including both sides of the editor's fork.
fn scenes(scale: f64, mut check: impl FnMut(&str, &SceneUi, egui::FullOutput)) {
    let look = crate::appearance::fixture("dark", scale);
    for name in [
        "toast",
        "notes",
        "volume",
        "calendar",
        "workspace-rename",
        "network",
        "editor",
        "installed",
        "fork",
    ] {
        let dir = match name {
            "installed" | "fork" => "editor",
            _ => name,
        };
        let source = std::fs::read_to_string(format!(
            "{}/../../share/scenes/{dir}/scene.mix",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let header = |key: &str| {
            let row = source.lines().find(|s| s.starts_with(key)).unwrap();
            let value: Value = serde_json::from_str(&row[key.len()..]).unwrap();
            (row, value)
        };
        let (_, window) = header("window:");
        let (row, mut model) = header("model:");
        let actions = json!({"shown":[true,true,true,true],"labels":["OK","Later","Open","Stop"]});
        match name {
            "toast" => {
                model["shown"] = actions["shown"].clone();
                model["labels"] = actions["labels"].clone();
                model["summary"] = json!("Ready");
            }
            "notes" => {
                let mut note = actions;
                note["id"] = json!("one");
                note["cells"] = json!(["App", "Ready", ""]);
                model["rows"] = json!([note]);
                model["empty"] = json!(false);
                model["count"] = json!(1);
            }
            "volume" => {
                model["has_out"] = json!(true);
                model["has_in"] = json!(true);
                model["stream"]["shown"] = json!(true);
            }
            "network" => {
                for key in ["shown", "is_wifi", "has_undo"] {
                    model["edit"][key] = json!(true);
                }
            }
            "workspace-rename" => {
                model["cancel"] = json!("Cancel");
                model["save"] = json!("Save");
            }
            "editor" => {
                model["tpl"]["shown"] = json!(true);
                model["tpl"]["can_install"] = json!(true);
            }
            "installed" | "fork" => {
                model["view"] = json!("installed");
                model["selected"]["shown"] = json!(true);
                model["selected"]["has_behaviour"] = json!(true);
                model["selected"]["is_fork"] = json!(name == "fork");
            }
            _ => {}
        }
        let source = source.replace(row, &format!("model: {model}"));
        let mut scene = SceneUi::with_look(content(&source, None, false), look.clone());
        let ctx = egui::Context::default();
        scene.setup(&ctx);
        let size = vec2(
            window["w"].as_f64().unwrap() as f32,
            window["h"].as_f64().unwrap_or(864.) as f32,
        );
        let mut frame = || {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                ui.style_mut().animation_time = 0.0;
                scene.show(ui, &mut Vec::new());
            })
        };
        frame().drop_without_applying_deltas();
        let output = frame();
        check(name, &scene, output);
    }
}

#[test]
fn shell_button_default_geometry() {
    use sha2::{Digest, Sha256};
    scenes(1., |name, scene, output| {
        let mut hash = Sha256::new();
        for item in &scene.layout().placed {
            let r = item.rect;
            for v in [r.left(), r.top(), r.right(), r.bottom()] {
                hash.update(v.to_le_bytes());
            }
            if node_of(scene, item).unwrap().family == "button" {
                println!("{name} {} {r:?}", item.id);
            }
        }
        for shape in output.shapes {
            if let egui::Shape::Text(t) = shape.shape {
                hash.update(t.pos.x.to_le_bytes());
                hash.update(t.pos.y.to_le_bytes());
            }
        }
        println!("{name} {:x}", hash.finalize());
    });
}

#[test]
fn shell_button_labels_fit() {
    for scale in [1., 1.5, 2., 3., 0.5] {
        scenes(scale, |name, scene, output| {
            let placed = &scene.layout().placed;
            let mut seen = 0;
            for (i, item) in placed.iter().enumerate() {
                for other in &placed[..i] {
                    assert!(
                        item.parent != other.parent || !item.rect.intersect(other.rect).is_positive(),
                        "{name} {scale} {item:?} overlaps {other:?}"
                    );
                }
                let node = node_of(scene, item).unwrap();
                if node.family != "button" {
                    continue;
                }
                let icon = toolkit::Icon::from_name(port_text(node, "icon"));
                let label = crate::view::button_label(node, icon);
                if label.is_empty() {
                    continue;
                }
                seen += 1;
                let case = format!("{name} {scale} {label} {:?}", item.rect);
                let (text, clip) = output.shapes.iter().find_map(|s| {
                    let egui::Shape::Text(t) = &s.shape else {
                        return None;
                    };
                    (t.galley.job.text == label && item.rect.contains(t.pos + t.galley.size() * 0.5))
                        .then_some((t, s.clip_rect))
                }).unwrap_or_else(|| panic!("{case} missing"));
                let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                assert!(item.rect.contains_rect(ink), "{case} ink {ink:?}");
                assert!(clip.contains_rect(ink), "{case} ink {ink:?} clip {clip:?}");
                let size = if port_text(node, "button_style") == "panel" {
                    scene.text_styles().ui.size
                } else {
                    button_tokens::LABEL_SIZE * scale as f32
                };
                assert_eq!(text.galley.job.sections[0].format.font_id.size, size, "{case}");
            }
            assert!(seen > 0, "{name}");
        });
    }
}
