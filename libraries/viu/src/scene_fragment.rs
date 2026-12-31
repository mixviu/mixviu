// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded native scene nodes embedded in a settings-browser page.
use crate::{view::SceneView, widgets::Intent};
use serde_json::{Value, json};
use std::{cell::RefCell, collections::HashMap};

const MAX_HEIGHT: f32 = 4096.0;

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
    if let Some(value) = row.get("height").filter(|v| !v.is_null()) {
        let height = value.as_f64().ok_or("fragment height budget")?;
        if !(1.0..=f64::from(MAX_HEIGHT)).contains(&height) {
            return Err("fragment height budget".into());
        }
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
        let width = ui.available_width().max(0.0);
        let explicit = row["height"].as_f64().map(|h| h as f32);
        let height_key = key.with(("fragment-height", source));
        let cached = ui.ctx().data(|d| d.get_temp::<f32>(height_key));
        let height = explicit
            .or(cached)
            .unwrap_or(MAX_HEIGHT)
            .clamp(1.0, MAX_HEIGHT);
        let origin = ui.available_rect_before_wrap().min;
        let bounds = egui::Rect::from_min_size(origin, egui::vec2(width, height));
        // The child always lays out against the same height constraint.
        // Its clipping and the space reserved in the parent use the measured height.
        let measure = egui::Rect::from_min_size(
            origin,
            egui::vec2(width, explicit.unwrap_or(MAX_HEIGHT).clamp(1.0, MAX_HEIGHT)),
        );
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt(key).max_rect(measure));
        child.set_clip_rect(ui.clip_rect().intersect(bounds));
        view.clear_measured_height();
        let shown = child.add_enabled_ui(row["blocked"].is_null(), |ui| {
            for event in view.show(ui) {
                events.push(Intent {
                    id: id.into(),
                    action: "fragment".into(),
                    value: json!({"row":row["id"],"command":event.command,"body":event.body}),
                });
            }
        });
        ui.allocate_rect(bounds, egui::Sense::hover());
        if explicit.is_none() {
            let measured = view
                .measured_height()
                .unwrap_or(shown.response.rect.height())
                .clamp(1.0, MAX_HEIGHT);
            if cached.is_none_or(|old| (old - measured).abs() > 0.5) {
                ui.ctx().data_mut(|d| d.insert_temp(height_key, measured));
                ui.ctx().request_discard("scene fragment height");
            }
        }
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

    #[test]
    fn omitted_fragment_height_settles_with_reserved_space() {
        let source = "---\nscene: 1\nname: reserve\ncitizen: test\n---\n```mix\nroot: {widget: column, padding: 0, children: [body]}\nbody: {widget: column, padding: 0, reserve_height: \"= $model.reserve\", children: []}\n```\n";
        let positions = fragment_positions(source);
        assert_eq!(positions[0], positions[1], "initial size: {positions:?}");
        assert_eq!(positions[2], positions[3], "changed size: {positions:?}");
    }

    #[test]
    fn tall_fragment_leaves_the_following_setting_within_its_budget() {
        let source = "---\nscene: 1\nname: tall\ncitizen: test\n---\n```mix\nroot: {widget: column, padding: 0, children: [body]}\nbody: {widget: row, padding: 0, height: 5000, children: []}\n```\n";
        for position in fragment_positions(source) {
            assert!(position <= 4096.0, "setting displaced by {position} px");
        }
    }

    fn fragment_positions(source: &str) -> [f32; 4] {
        let ctx = egui::Context::default();
        ctx.options_mut(|options| options.max_passes = 4.try_into().unwrap());
        crate::appearance::install(&ctx);
        let mut positions = [0.0; 4];
        for (frame, position) in positions.iter_mut().enumerate() {
            let (width, reserve) = if frame < 2 { (640.0, 1) } else { (520.0, 10) };
            let row = json!({"id":"fragment","source":source,"model":{"reserve":reserve}});
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 6000.0),
                )),
                ..Default::default()
            };
            let pass = ctx.cumulative_pass_nr();
            ctx.run_ui(input, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let top = ui.cursor().top();
                draw(ui, "browser-budget", &row, &mut Vec::new());
                *position = ui.label("After").rect.top() - top;
            })
            .drop_without_applying_deltas();
            assert!(ctx.cumulative_pass_nr() - pass <= 2, "frame {frame}");
        }
        positions
    }

    #[test]
    fn fragment_measures_own_height_and_uses_available_width() {
        let mut auto_row = row();
        auto_row.as_object_mut().unwrap().remove("height");
        validate(&auto_row).expect("fragment without height should validate");
        let ctx = egui::Context::default();
        let theme = toolkit::Theme::embedded();
        crate::appearance::install_theme(&ctx, &theme).unwrap();
        let [r, g, b, a] = toolkit::style::roles(&theme)
            .panel("raised")
            .unwrap()
            .to_srgba8();
        let card = egui::Color32::from_rgba_unmultiplied(r, g, b, a);
        let mut events = Vec::new();
        let mut after_top = 0.0_f32;
        let mut wide_cards = 0_usize;
        let mut card_bottom = 0.0_f32;
        for second in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 1200.0),
                )),
                time: Some(f64::from(second)),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                draw(ui, "browser-auto", &auto_row, &mut events);
                after_top = ui.label("After").rect.top();
            });
            output.textures_delta.clear();
            wide_cards = 0;
            card_bottom = 0.0;
            for s in &output.shapes {
                if let egui::Shape::Rect(rect) = &s.shape
                    && rect.fill == card
                    && rect.rect.width() > 550.0
                {
                    wide_cards += 1;
                    card_bottom = card_bottom.max(rect.rect.bottom());
                }
            }
        }
        assert!(
            wide_cards >= 3,
            "fragment should take the given 640 px width (not clamp to 400): {wide_cards}"
        );
        assert!(
            card_bottom > 200.0 && after_top >= card_bottom && after_top < card_bottom + 48.0,
            "fragment should measure its own height (card_bottom={card_bottom}, after_top={after_top})"
        );
        // Explicit height still works as today while keeping the given width.
        let mut explicit = row();
        explicit["height"] = json!(240);
        let mut explicit_after = 0.0_f32;
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 1200.0),
                )),
                time: Some(4.0),
                ..Default::default()
            },
            |ui| {
                let start = ui.cursor().top();
                draw(ui, "browser-explicit", &explicit, &mut events);
                explicit_after = ui.label("After").rect.top() - start;
            },
        );
        output.drop_without_applying_deltas();
        assert!(
            (explicit_after - 240.0).abs() < 12.0,
            "explicit height should stay honoured: {explicit_after}"
        );
    }
}
