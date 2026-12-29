// SPDX-License-Identifier: MIT OR Apache-2.0
//! Inline text uses the same layout engine as plain text. No timers or state.
use egui::{Color32, FontFamily, FontId, Stroke, TextFormat, text::LayoutJob};
use serde_json::Value;

pub(crate) fn job(
    ui: &egui::Ui,
    spans: &Value,
    size: f32,
    mono: bool,
    bold: bool,
    base: Color32,
    family: (Option<&str>, f32, Option<&str>),
) -> LayoutJob {
    let (name, weight, mono_name) = family;
    // A scene text size is in points at text scale 1; the installed text
    // scale (the app's override, else the desktop's) applies here, once, for
    // paint and measurement alike. `font_state` in view.rs keys the caches.
    let size = size * toolkit::ui_scale::of(ui.ctx()).text_scale as f32;
    let mut job = LayoutJob::default();
    for run in spans.as_array().into_iter().flatten() {
        let role = match run["role"].as_str().unwrap_or("text") {
            "keyword" | "bad" => "danger",
            "function" | "acc" => "accent",
            "string" | "ok" => "status.success",
            "value" | "warn" => "warning",
            "comment" | "mut" => "text_faint",
            _ => "text",
        };
        let color = run["color"]
            .as_str()
            .and_then(|s| {
                let rgb = u32::from_str_radix(s.strip_prefix('#')?, 16).ok()?;
                Some(Color32::from_rgb(
                    (rgb >> 16) as u8,
                    (rgb >> 8) as u8,
                    rgb as u8,
                ))
            })
            .or_else(|| {
                run["role"]
                    .as_str()
                    .and_then(|_| crate::appearance::colour(ui.ctx(), role))
            })
            .unwrap_or(base);
        let fallback = if mono || run["mono"] == true {
            FontFamily::Monospace
        } else {
            FontFamily::Proportional
        };
        let selected = if mono || run["mono"] == true {
            mono_name.or(if mono { name } else { None })
        } else {
            name
        };
        let bold = run["bold"].as_bool().unwrap_or(bold);
        let weight = run["bold"]
            .as_bool()
            .map_or(weight, |b| if b { 600. } else { 400. });
        let requested = if let Some(name) = selected {
            FontId::new(size, toolkit::fonts::optional::family(name, weight))
        } else if mono || run["mono"] == true {
            FontId::new(size, FontFamily::Monospace)
        } else if bold {
            toolkit::fonts::heading(size)
        } else {
            FontId::new(size, FontFamily::Proportional)
        };
        job.append(
            run["text"].as_str().unwrap_or(""),
            0.,
            TextFormat {
                font_id: toolkit::fonts::bound_or(ui.ctx(), requested, fallback),
                color,
                background: if run["highlight"] == true {
                    color.gamma_multiply(0.14)
                } else {
                    Color32::TRANSPARENT
                },
                strikethrough: if run["strike"] == true {
                    Stroke::new(1., color)
                } else {
                    Stroke::NONE
                },
                ..Default::default()
            },
        );
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deck_generated_constants_and_spans_preserve_literal_text() {
        // Run the actual deck generator, then viu's scene binding evaluator
        // and span painter. Do not duplicate the generator's quoting formula.
        let literals = [
            "= 'quoted' \\ path\n$x {x} ${model.secret}",
            "= '\\' .. $model.secret .. '\\'",
            "= trailing \\",
            "== escaped-looking",
            "=",
        ];
        let source = format!(
            "{}\n$out=[]\nfor $literal in {}\n\
             $deck=check_deck({{schema:\"deck.v1\",slides:[{{id:\"one\",steps:1,scene:{{root:{{widget:\"text\",text:$literal,spans:[{{text:$literal}}]}}}}}}]}})\n\
             push($out,scene_source($deck.slides[0]))\nend\nprint(json_encode($out))",
            include_str!("../../../apps/deck/core.mix"),
            serde_json::to_string(&literals)
                .unwrap()
                .replace('$', "\\$"),
        );
        // As in viu itself: a debug evaluator outgrows a test thread's stack.
        let output = std::thread::Builder::new()
            .stack_size(crate::runtime::EVALUATOR_STACK)
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(mix::run_capturing(&source))
                    .unwrap()
                    .1
            })
            .unwrap()
            .join()
            .unwrap();
        let scenes: Vec<String> = serde_json::from_str(output.trim()).unwrap();
        let ctx = egui::Context::default();
        for (source, literal) in scenes.iter().zip(literals) {
            let mut document = scene::parse(source).unwrap();
            document.model = Some(json!({"secret":"MUST NOT APPEAR"}));
            let bindings = scene::bindings::compile(&document).unwrap();
            assert!(bindings.bindings["root.text"].roots().is_empty());
            assert!(!bindings.bindings.contains_key("root.spans"));
            let tree = scene::resolve(&document).unwrap();
            let ports = &tree.nodes["root"].ports;
            assert_eq!(ports["text"], literal);
            assert_eq!(ports["spans"][0]["text"], literal);
            let out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let job = job(
                    ui,
                    &ports["spans"],
                    13.,
                    false,
                    false,
                    Color32::WHITE,
                    (None, 400., None),
                );
                assert_eq!(job.text, literal);
                ui.label(job);
            });
            assert!(out.shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Text(t) if t.galley.job.text == literal
            )));
            out.drop_without_applying_deltas();
        }
    }

    #[test]
    fn runtime_bound_families_fall_back_at_paint_without_optional_bundle() {
        let ctx = egui::Context::default();
        let absent = tempfile::tempdir().unwrap();
        crate::fonts::install_with_font_directory(&ctx, 400, 600, absent.path());
        let source = "---\nscene: 1\nname: fonts\ncitizen: test\n---\n```mix\n{root:{widget:\"text\",text:\"sans\",font:\"= $model.font\",mono_font:\"= $model.mono_font\"}}\n```\n";
        for (sans, mono) in [
            ("unknown", "unknown-mono"),
            ("Liberation Sans", "Noto Sans Mono"),
        ] {
            let mut document = scene::parse(source).unwrap();
            document.model = Some(json!({"font":sans,"mono_font":mono}));
            let resolved = scene::resolve(&document).unwrap();
            let ports = &resolved.nodes["root"].ports;
            let out = ctx.run_ui(egui::RawInput::default(), |ui| {
                for node_mono in [false, true] {
                    let job = job(
                        ui,
                        &json!([{"text":"sans"},{"text":"mono","mono":true}]),
                        24.,
                        node_mono,
                        false,
                        Color32::WHITE,
                        (ports["font"].as_str(), 400., ports["mono_font"].as_str()),
                    );
                    assert_eq!(
                        job.sections[0].format.font_id.family,
                        if node_mono {
                            FontFamily::Monospace
                        } else {
                            FontFamily::Proportional
                        }
                    );
                    assert_eq!(
                        job.sections.last().unwrap().format.font_id.family,
                        FontFamily::Monospace
                    );
                    ui.label(job);
                }
            });
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t) if t.galley.job.text == "sansmono")));
            out.drop_without_applying_deltas();
        }
    }
}
