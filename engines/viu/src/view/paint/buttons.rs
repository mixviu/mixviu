// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::view::tests::content;

// Exercise the hidden controls too, including both sides of the editor's fork.
fn scenes(scales: &[f32], mut check: impl FnMut(&str, f32, &SceneUi, egui::FullOutput)) {
    let base = crate::appearance::fixture("dark", 1.);
    let mut views = Vec::new();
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
        let content = content(&source, None, false);
        let size = vec2(
            window["w"].as_f64().unwrap() as f32,
            window["h"].as_f64().unwrap_or(864.) as f32,
        );
        for (i, &scale) in scales.iter().enumerate() {
            if views.len() == i {
                let mut look = (*base).clone();
                look.text_scale = scale;
                let mut scene = SceneUi::with_look(content.clone(), Arc::new(look));
                let ctx = egui::Context::default();
                scene.setup(&ctx);
                views.push((scene, ctx));
            } else {
                views[i].0.update(SceneMessage::Replace(content.clone()));
            }
            let (scene, ctx) = &mut views[i];
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                ui.style_mut().animation_time = 0.0;
                scene.show(ui, &mut Vec::new());
            });
            output.textures_delta.clear();
            check(name, scale, scene, output);
        }
    }
}

#[test]
fn shell_button_default_geometry() {
    use sha2::{Digest, Sha256};
    scenes(&[1.], |name, _, scene, output| {
        let mut hash = Sha256::new();
        for item in &scene.layout().placed {
            let r = item.rect;
            for v in [r.left(), r.top(), r.right(), r.bottom()] {
                hash.update(v.to_le_bytes());
            }
        }
        for shape in output.shapes {
            if let egui::Shape::Text(t) = shape.shape {
                hash.update(t.pos.x.to_le_bytes());
                hash.update(t.pos.y.to_le_bytes());
            }
        }
        // All placed edges and painted text origins on 0d34a36f0, in draw order.
        let expected = match name {
            "toast" => "31ec0d71b66b79330040c258e1954c2005c8d3fcb4a8c402256728ce474f12a3",
            "notes" => "fbc610ecdf3d606ce800acd6407fda8234909eced873d2d83af30bedd1fb6b2a",
            "volume" => "9226836fdf6b1918bef3751201fa24c31abc2271d46d786b8fe192dd487a9cce",
            "calendar" => "8c29582f932fcb8331b21a3a894eba4f36706c8fabd4e267cd1fe7430f038d08",
            "workspace-rename" => "a863f0c9b03653e32bdb7df8493fe7363e46a9b44730c0d41b2042d4d450f4d9",
            "network" => "803b1dc3a4c4988599189346e1a28bdbcc2d118159838fe84701f2c5a92a25a8",
            "editor" => "b94acb040c983ad50a0d718abe635046a7904910ec8fdad47fc62fcaeeb5ef9d",
            "installed" => "bb3b0ec4a499edabf5f01dc4819c77553572c7738a6bc9fe7fdfb7023d517da4",
            "fork" => "6222a27e46dc52396324e7ac62c87f91ed678e3deba03f9b63d6687555094568",
            _ => unreachable!(),
        };
        assert_eq!(format!("{:x}", hash.finalize()), expected, "{name}");
    });
}

#[test]
fn shell_button_labels_fit() {
    let mut failures = Vec::new();
        scenes(&[1., 1.5, 2., 3., 0.5], |name, scale, scene, output| {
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
                let Some((text, clip)) = output.shapes.iter().find_map(|s| {
                    let egui::Shape::Text(t) = &s.shape else {
                        return None;
                    };
                    (t.galley.job.text == label && item.rect.contains(t.pos + t.galley.size() * 0.5))
                        .then_some((t, s.clip_rect))
                }) else {
                    failures.push(format!("{case} missing"));
                    continue;
                };
                let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                if !item.rect.contains_rect(ink) || !clip.contains_rect(ink) {
                    failures.push(format!("{case} ink {ink:?} clip {clip:?}"));
                }
                let size = if port_text(node, "button_style") == "panel" {
                    scene.text_styles().ui.size
                } else {
                    button_tokens::LABEL_SIZE * scale
                };
                assert_eq!(text.galley.job.sections[0].format.font_id.size, size, "{case}");
            }
            let expected = match name {
                "toast" | "notes" | "network" => 4,
                "volume" => 6,
                "calendar" => 1,
                "workspace-rename" | "editor" => 2,
                "installed" | "fork" => 11,
                _ => unreachable!(),
            };
            assert_eq!(seen, expected, "{name} at {scale}");
        });
    assert!(failures.is_empty(), "{failures:#?}");
}
