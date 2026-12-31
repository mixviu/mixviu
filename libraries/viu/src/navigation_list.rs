// SPDX-License-Identifier: MIT OR Apache-2.0
//! A bounded navigation rail. The Mix owner supplies selection and destinations.
use egui::{Sense, Vec2, vec2};
use serde_json::{Value, json};
use toolkit::collection;
use toolkit::tooltip::TooltipResponse;

pub fn validate(value: &Value) -> Result<(), String> {
    if value["rows"].as_array().is_some_and(|rows| {
        rows.len() <= 4096
            && rows.iter().all(|row| {
                row["key"].is_string()
                    && row["cells"][0].is_string()
                    && row["selected"].is_boolean()
                    && row["icon"]
                        .as_str()
                        .and_then(crate::icons::Icon::from_name)
                        .is_some()
            })
    }) {
        Ok(())
    } else {
        Err("navigation-list requires bounded keyed icon/text rows".into())
    }
}

pub fn admit(model: &Value, value: &Value) -> Result<(), String> {
    if model["enabled"] == false {
        return Err("DISABLED".into());
    }
    if let Some(key) = value["key"].as_str()
        && model["rows"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["key"] == key))
    {
        Ok(())
    } else {
        Err("unknown navigation row".into())
    }
}

pub fn draw(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    value: &Value,
    events: &mut Vec<crate::widgets::Intent>,
) -> egui::Response {
    *ui.spacing_mut() = ui.ctx().global_style().spacing.clone();
    ui.vertical(|ui| {
        if value["heading"] == "heading" && !label.is_empty() {
            ui.heading(label);
        } else if !label.is_empty() {
            toolkit::panel::section_label(ui, label);
        }
        let metrics = collection::sidebar_metrics(ui);
        let panel =
            crate::appearance::colour(ui.ctx(), "sidebar").unwrap_or(ui.visuals().panel_fill);
        ui.add_enabled_ui(value["enabled"] != false, |ui| {
            toolkit::pane_scroll::show(
                ui,
                egui::ScrollArea::vertical().auto_shrink(false),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for row in value["rows"].as_array().unwrap() {
                        ui.push_id(row["key"].as_str().unwrap(), |ui| {
                            let icon = crate::icons::Icon::from_name(row["icon"].as_str().unwrap())
                                .unwrap();
                            let selected = row["selected"] == true;
                            let label = row["cells"][0].as_str().unwrap();
                            let (rect, response) = ui.allocate_exact_size(
                                vec2(
                                    ui.available_width(),
                                    collection::height(ui, collection::metrics(ui)),
                                ),
                                Sense::click(),
                            );
                            response.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::Role::Button,
                                    ui.is_enabled(),
                                    selected,
                                    label,
                                )
                            });
                            let response =
                                response.with_tooltip(row["path"].as_str().unwrap_or(""));
                            collection::row_surface(ui, rect, selected, response.hovered());
                            let mut content = collection::sidebar_content(rect, metrics);
                            let icon_rect = egui::Rect::from_center_size(
                                content.left_center() + vec2(metrics.icon / 2.0, 0.0),
                                Vec2::splat(metrics.icon),
                            );
                            crate::icons::image_of(
                                ui.ctx(),
                                icon,
                                metrics.icon,
                                collection::sidebar_icon(ui, panel, selected),
                            )
                            .paint_at(ui, icon_rect);
                            content.min.x = (icon_rect.right() + metrics.gap).min(content.right());
                            collection::label(
                                ui,
                                content,
                                label,
                                collection::row_font(ui, metrics.body, selected),
                                collection::row_ink(ui, selected, false),
                                false,
                            );
                            if response.has_focus() {
                                collection::row_focus(ui, rect);
                            }
                            if response.clicked() {
                                events.push(crate::widgets::Intent {
                                    id: id.into(),
                                    action: "select".into(),
                                    value: json!({"key":row["key"]}),
                                });
                            }
                        });
                    }
                },
            );
        });
    })
    .response
}
