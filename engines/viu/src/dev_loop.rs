// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::Value;
use std::collections::BTreeMap;
use toolkit::tooltip::TooltipResponse;

pub fn errors(body: &Value) -> BTreeMap<String, String> {
    body["scenes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let name = row["name"].as_str()?;
            let diagnostic = row
                .get("load_diagnostic")
                .filter(|d| !d.is_null())
                .or_else(|| row.get("diagnostic").filter(|d| !d.is_null()))?;
            let first = diagnostic
                .pointer("/context/upstream/diagnostics/0")
                .or_else(|| diagnostic.pointer("/context/problems/0"))
                .unwrap_or(diagnostic);
            let message = first["message"].as_str().unwrap_or("Revision refused");
            Some((
                name.into(),
                format!(
                    "⚠ {}: {}",
                    first["code"]
                        .as_str()
                        .or_else(|| first["error_code"].as_str())
                        .unwrap_or("scene"),
                    compact_text(message)
                ),
            ))
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct Diagnostics {
    rows: BTreeMap<String, serde_json::Map<String, Value>>,
    instance: Value,
    revision: u64,
}

impl Diagnostics {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn reset_needed(&self, body: &Value) -> bool {
        !self.instance.is_null() && self.instance != body["instance"]
    }

    pub(crate) fn apply(&mut self, body: &Value) {
        if self.instance == body["instance"]
            && body["revision"]
                .as_u64()
                .is_some_and(|revision| revision <= self.revision)
        {
            return;
        }
        self.instance = body["instance"].clone();
        self.revision = body["revision"].as_u64().unwrap_or_default();
        for name in body["removed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            self.rows.remove(name);
        }
        for row in body["scenes"].as_array().into_iter().flatten() {
            let Some(name) = row["name"].as_str() else {
                continue;
            };
            let diagnostics = self.rows.entry(name.into()).or_default();
            for key in ["load_diagnostic", "diagnostic"] {
                if let Some(value) = row.get(key) {
                    diagnostics.insert(key.into(), value.clone());
                }
            }
            if diagnostics.values().all(Value::is_null) {
                self.rows.remove(name);
            } else {
                diagnostics.insert("name".into(), Value::String(name.into()));
            }
        }
    }

    pub(crate) fn errors(&self) -> BTreeMap<String, String> {
        errors(&serde_json::json!({"scenes": self.rows.values().collect::<Vec<_>>() }))
    }
}

pub fn scenes_service() -> String {
    std::env::var("SCENES_SERVICE").unwrap_or_else(|_| "scenes".into())
}

fn compact_text(message: &str) -> String {
    message
        .split_whitespace()
        .map(|word| {
            if let Some(start) = word.find('/') {
                format!(
                    "{}…/{}",
                    &word[..start],
                    word.rsplit('/').next().unwrap_or_default()
                )
            } else {
                word.into()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Painted after content, with a separate hit target. Last-good layout stays intact.
///
/// A long message wraps, so the strip grows away from `edge`. Pages use
/// [`egui::Align::Max`] (the foot), which keeps their heading readable; toasts
/// use the top, because their buttons are at the foot.
pub fn error_strip(ui: &mut egui::Ui, message: &str, edge: egui::Align) -> bool {
    let area = ui.max_rect();
    let pivot = egui::Align2([egui::Align::Min, edge]);
    let size = egui::vec2(
        area.width(),
        toolkit::chrome::Chrome::of(ui.ctx()).style.control_small as f32,
    );
    let message = compact_text(message);
    let text: String = message.chars().take(240).collect();
    egui::Area::new(ui.scope_id().with("revision-error"))
        .order(egui::Order::Foreground)
        .pivot(pivot)
        .fixed_pos(pivot.pos_in_rect(&area))
        .show(ui.ctx(), |ui| {
            ui.add_sized(
                size,
                egui::Button::new(
                    egui::RichText::new(text)
                        .size(12.0)
                        .color(egui::Color32::WHITE),
                )
                .fill(egui::Color32::from_rgb(100, 30, 20)),
            )
            .with_tooltip(&message)
            .clicked()
        })
        .inner
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Where the strip lands on a surface of this size, once laid out.
    fn strip_rect(surface: egui::Vec2, edge: egui::Align, message: &str) -> egui::Rect {
        let ctx = egui::Context::default();
        let mut id = None;
        for _ in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, surface)),
                    ..Default::default()
                },
                |ui| {
                    id = Some(ui.scope_id().with("revision-error"));
                    error_strip(ui, message, edge);
                },
            )
            .drop_without_applying_deltas();
        }
        ctx.memory(|m| m.area_rect(id.unwrap())).unwrap()
    }

    #[test]
    fn a_long_message_grows_up_from_the_foot_and_leaves_the_heading() {
        let long = "missing comma after this map entry ".repeat(6);
        let page = egui::vec2(360.0, 600.0);
        let short = strip_rect(page, egui::Align::Max, "short");
        let wrapped = strip_rect(page, egui::Align::Max, &long);
        assert!(wrapped.height() > short.height(), "{wrapped:?} {short:?}");
        for rect in [short, wrapped] {
            assert!((rect.bottom() - page.y).abs() <= 1.0, "{rect:?}");
            assert!(rect.top() > page.y / 2.0, "{rect:?}");
        }
        // A toast keeps its strip at the top, clear of its buttons.
        assert!(strip_rect(page, egui::Align::Min, &long).top() <= 1.0);
        // On a thin bar the strip stays on the surface.
        let bar = strip_rect(egui::vec2(1536.0, 32.0), egui::Align::Max, "short");
        assert!(bar.top() >= 0.0 && bar.bottom() <= 33.0, "{bar:?}");
    }
    use serde_json::json;

    pub(crate) fn test_mix() -> std::path::PathBuf {
        crate::test_binaries::binary("mix", env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn refusal_uses_first_problem_and_a_successful_snapshot_clears_it() {
        let errors = errors(
            &json!({"scenes":[{"name":"panel","diagnostic":{"message":"host refused"},"problems":[{"code":"mix-parse","message":"expected map"}]}]}),
        );
        assert!(errors["panel"].contains("host refused"));
        assert!(super::errors(&json!({"scenes":[{"name":"panel","diagnostic":null}]})).is_empty());
    }

    #[test]
    fn refused_lib_publication_draws_strip_over_last_good_surface() {
        let temp = tempfile::tempdir().unwrap();
        let notice = temp.path().join("notice.json");
        let output = std::process::Command::new(test_mix())
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../viud/tests/scenes_test.mix"
            ))
            .env("P1_SURFACE_NOTICE", &notice)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let body: Value = serde_json::from_slice(&std::fs::read(notice).unwrap()).unwrap();
        let mut body = body;
        let row = body["scenes"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|r| r["name"] == "alpha")
            .unwrap();
        row["problems"] = json!([{"message":"unrelated lint warning"}]);
        let errors = errors(&body);
        assert!(errors["alpha"].contains("broken"));
        assert!(!errors["alpha"].contains("unrelated lint"));
        let ctx = egui::Context::default();
        let mut store = crate::store::SceneStore::default();
        let source = "---\nscene: 1\nname: alpha\ncitizen: alpha\n---\n```mix\nroot: {widget: text, text: 'last good'}\n```\n";
        store
            .request(crate::SceneCommand::Load, source, &Value::Null)
            .unwrap();
        let entry = store.scene("alpha").unwrap();
        let revision = entry.revision();
        let mut view = crate::view::SceneUi::new(std::sync::Arc::new(crate::view::Content {
            tree: entry.tree().clone(),
            lists: entry.prepared().clone(),
            revision,
            frame: None,
            dialog: false,
        }));
        view.setup(&ctx);
        for pass in 0..3 {
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(512.0, 128.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui, &mut Vec::new());
                    error_strip(ui, &errors["alpha"], egui::Align::Max);
                },
            );
            assert!(!output.shapes.is_empty());
            if pass == 2 {
                assert!(format!("{:?}", output.shapes).contains("broken"));
            }
            output.drop_without_applying_deltas();
        }
        assert_eq!(view.revision(), revision);
        assert_eq!(
            compact_text("refused /home/private/projects/scene.mix:7"),
            "refused …/scene.mix:7"
        );
        assert!(!errors["alpha"].contains("open Scene Editor"));
    }
}
