// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded native scene nodes embedded in a settings-browser page.
use crate::{view::SceneView, widgets::Intent};
use serde_json::{Value, json};
use std::{cell::RefCell, collections::HashMap};

thread_local! {
    static VIEWS: RefCell<HashMap<egui::Id, (String, SceneView)>> = RefCell::new(HashMap::new());
}

pub(crate) fn validate(row: &Value) -> Result<(), String> {
    let source = row["source"]
        .as_str()
        .ok_or("fragment needs scene source")?;
    if source.len() > 65536 || !row["model"].is_object() {
        return Err("fragment source/model budget".into());
    }
    let doc = scene::parse(source).map_err(|e| scene::format_diagnostics(&e))?;
    // No recursive rich controls, external surfaces or executable imports.
    if doc.nodes.len() > 128
        || doc.nodes.values().any(|n| {
            !["row", "column", "text", "spacer", "list", "button"].contains(&n.widget.as_str())
        })
    {
        return Err("fragment requires bounded native nodes".into());
    }
    let height = row["height"].as_f64().ok_or("fragment needs height")?;
    if !(1.0..=4096.0).contains(&height) {
        return Err("fragment height budget".into());
    }
    Ok(())
}

pub(crate) fn draw(ui: &mut egui::Ui, id: &str, row: &Value, events: &mut Vec<Intent>) {
    let result = VIEWS.with(|views| -> Result<(), String> {
        let mut views = views.borrow_mut();
        let key = ui.scope_id().with((id, row["id"].as_str()));
        let source = row["source"].as_str().ok_or("fragment source missing")?;
        if views.get(&key).is_none_or(|(old, _)| old != source) {
            validate(row)?;
            if views.len() >= 16 {
                views.clear();
            }
            views.insert(
                key,
                (
                    source.into(),
                    SceneView::with_model(source, row["model"].clone())?,
                ),
            );
        }
        let (_, view) = views.get_mut(&key).unwrap();
        view.apply_model(row["model"].clone())?;
        let height = row["height"].as_f64().unwrap_or(1.0).clamp(1.0, 4096.0) as f32;
        ui.allocate_ui(egui::vec2(ui.available_width().min(400.0), height), |ui| {
            ui.add_enabled_ui(row["blocked"].is_null(), |ui| {
                for event in view.show(ui) {
                    events.push(Intent {
                        id: id.into(),
                        action: "fragment".into(),
                        value: json!({"row":row["id"],"command":event.command,"body":event.body}),
                    });
                }
            });
        });
        Ok(())
    });
    if let Err(error) = result {
        ui.colored_label(egui::Color32::RED, error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SOURCE: &str = include_str!("../../../share/scenes/volume/scene.mix");
    fn row() -> Value {
        json!({"id":"volume","title":"","kind":"scene-fragment","source":SOURCE,
            "model":serde_json::from_str::<Value>(include_str!("../../../services/sound/tests/volume-model.json")).unwrap(),
            "height":1000,"commands":["vol_out_up"],"shown":true,"blocked":null})
    }
    #[test]
    fn shared_volume_renders_and_routes_native_events() {
        let row = row();
        validate(&row).unwrap();
        let page = json!({"title":"Sound","pages":[],"sections":[{"rows":[row]}]});
        crate::settings_browser::validate(&page).unwrap();
        assert!(
            crate::settings_browser::admit(
                &page,
                "fragment",
                &json!({"row":"volume","command":"vol_out_up","body":{}})
            )
            .is_ok()
        );
        assert!(
            crate::settings_browser::admit(
                &page,
                "fragment",
                &json!({"row":"volume","command":"arbitrary","body":{}})
            )
            .is_err()
        );
        let ctx = egui::Context::default();
        let theme = toolkit::Theme::embedded();
        crate::appearance::install_theme(&ctx, &theme).unwrap();
        let [r, g, b, a] = toolkit::style::roles(&theme)
            .panel("raised")
            .unwrap()
            .to_srgba8();
        let card = egui::Color32::from_rgba_unmultiplied(r, g, b, a);
        let mut events = Vec::new();
        // Until the enter motion is over; then the cards have the colour the
        // popup gives them.
        let mut cards = 0;
        for second in 0..3 {
            let input = egui::RawInput {
                time: Some(f64::from(second)),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                draw(ui, "browser", &row, &mut events);
            });
            output.textures_delta.clear();
            cards = output
                .shapes
                .iter()
                .filter(|s| match &s.shape {
                    egui::Shape::Rect(r) => r.fill == card && r.rect.width() > 300.,
                    _ => false,
                })
                .count();
        }
        assert!(cards >= 3, "{cards} cards in {card:?}");
        VIEWS.with(|views| {
            let views = views.borrow();
            let (_, view) = views.values().next().unwrap();
            assert_eq!(view.model(), &row["model"]);
            for node in ["vo_up", "vi_up", "vs_up"] {
                assert!(view.geometry.keys().any(|key| key.contains(node)), "{node}");
            }
        });
        let mut invalid = row;
        invalid["height"] = json!(5000);
        assert!(validate(&invalid).is_err());
    }
}
