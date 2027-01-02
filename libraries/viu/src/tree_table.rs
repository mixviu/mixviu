// SPDX-License-Identifier: MIT OR Apache-2.0
//! Renderer-neutral virtual tree/table. Rows, selection, commands and sorting
//! belong to the application; this control only draws and emits intents.
use crate::widgets::{Intent, Widget};
use egui::{Align2, FontId, Id, Rect, Sense, TextStyle, Ui, Vec2, pos2, vec2};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use toolkit::tooltip::TooltipResponse;

fn table_rows(value: &Value) -> &[Value] {
    value["rows"].as_array().map(Vec::as_slice).unwrap_or(&[])
}

#[derive(Default)]
struct FontSnapshot {
    definitions: Option<egui::FontDefinitions>,
    generation: u64,
}

// Compare family/name maps and FontData Arc identities first. Only replaced
// FontData values need egui's index/tweak/blob equality; snapshot only on change.
fn font_generation(ui: &Ui) -> u64 {
    let snapshot = ui.data_mut(|data| {
        data.get_temp_mut_or_default::<std::sync::Arc<std::sync::Mutex<FontSnapshot>>>(Id::unique(
            "tree-table-font-snapshot",
        ))
        .clone()
    });
    let mut snapshot = snapshot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ui.fonts(|fonts| {
        let current = fonts.definitions();
        let mut same_pointers = true;
        let unchanged = snapshot.definitions.as_ref().is_some_and(|previous| {
            previous.families == current.families
                && previous.font_data.len() == current.font_data.len()
                && previous.font_data.iter().all(|(name, before)| {
                    current.font_data.get(name).is_some_and(|after| {
                        // Retaining the old Arc also makes Arc::make_mut tweaks
                        // detach, so pointer equality cannot hide an in-place edit.
                        std::sync::Arc::ptr_eq(before, after) || {
                            same_pointers = false;
                            #[cfg(test)]
                            FONT_DATA_COMPARISONS.set(FONT_DATA_COMPARISONS.get() + 1);
                            before.as_ref() == after.as_ref()
                        }
                    })
                })
        });
        if !unchanged || !same_pointers {
            #[cfg(test)]
            FONT_DEFINITION_CLONES.set(FONT_DEFINITION_CLONES.get() + 1);
            snapshot.definitions = Some(current.clone());
            if !unchanged {
                snapshot.generation += 1;
            }
        }
        snapshot.generation
    })
}

struct MeasurementKey {
    column: Value,
    fonts: Vec<FontId>,
    generation: u64,
    scale: f32,
    density: Option<f64>,
    variants: u8,
}

struct MeasurementInputs<'a> {
    column: &'a Value,
    fonts: &'a [FontId],
    generation: u64,
    scale: f32,
    density: Option<f64>,
    variants: u8,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct SampleStyle {
    font: usize,
    markers: usize,
}

#[derive(Default)]
struct ColumnMeasurements {
    key: Option<MeasurementKey>,
    baseline: f32,
    rows: Vec<(String, SampleStyle, f32)>,
}

impl ColumnMeasurements {
    fn update<'a>(
        &mut self,
        input: MeasurementInputs<'_>,
        fixed: impl Iterator<Item = &'a str>,
        rows: impl Iterator<Item = &'a str>,
        mut measure: impl FnMut(&str, bool) -> f32,
    ) -> f32 {
        self.update_styled(
            input,
            fixed.map(|text| (text, SampleStyle::default())),
            rows.map(|text| (text, SampleStyle::default())),
            |text, _, fixed| measure(text, fixed),
        )
    }

    fn update_styled<'a>(
        &mut self,
        input: MeasurementInputs<'_>,
        fixed: impl Iterator<Item = (&'a str, SampleStyle)>,
        rows: impl Iterator<Item = (&'a str, SampleStyle)>,
        mut measure: impl FnMut(&str, SampleStyle, bool) -> f32,
    ) -> f32 {
        if !self.key.as_ref().is_some_and(|key| {
            key.generation == input.generation
                && key.scale == input.scale
                && key.density == input.density
                && key.variants == input.variants
                && key.fonts == input.fonts
                && &key.column == input.column
        }) {
            self.baseline = fixed
                .map(|(text, style)| measure(text, style, true))
                .fold(0.0, f32::max);
            self.rows.clear();
            #[cfg(test)]
            COLUMN_KEY_CLONES.set(COLUMN_KEY_CLONES.get() + 1);
            self.key = Some(MeasurementKey {
                column: input.column.clone(),
                fonts: input.fonts.to_vec(),
                generation: input.generation,
                scale: input.scale,
                density: input.density,
                variants: input.variants,
            });
        }
        let mut count = 0;
        let mut width = self.baseline;
        for (index, (text, style)) in rows.enumerate() {
            if let Some((previous, previous_style, measured)) = self.rows.get_mut(index) {
                if previous != text || *previous_style != style {
                    *measured = measure(text, style, false);
                    text.clone_into(previous);
                    *previous_style = style;
                }
                width = width.max(*measured);
            } else {
                let measured = measure(text, style, false);
                self.rows.push((text.to_owned(), style, measured));
                width = width.max(measured);
            }
            count += 1;
        }
        self.rows.truncate(count);
        // Release historical peaks below one quarter utilisation; keep twice
        // the live length (at least 64 slots) to avoid churn on small streams.
        if self.rows.capacity() > 64 && count < self.rows.capacity() / 4 {
            self.rows.shrink_to(count.saturating_mul(2).max(64));
        }
        width
    }
}

// egui temp storage clones on read. Share the row snapshots rather than cloning
// the entire table each frame. The lock is held only during this column update.
fn column_cache(ui: &Ui, id: Id) -> std::sync::Arc<std::sync::Mutex<ColumnMeasurements>> {
    ui.data_mut(|data| {
        data.get_temp_mut_or_default::<std::sync::Arc<std::sync::Mutex<ColumnMeasurements>>>(id)
            .clone()
    })
}

#[cfg(test)]
thread_local! {
    static SAMPLE_LAYOUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static UNCACHED_SAMPLES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static WIDTH_LAYOUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FONT_DEFINITION_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FONT_DATA_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static COLUMN_KEY_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn number(v: &Value, key: &str, default: f32) -> f32 {
    v[key].as_f64().unwrap_or(default as f64) as f32
}
/// A cell's padding on both sides, at the wider of the two densities: a table
/// may choose its own density, which is not known here.
fn cell_room(ui: &Ui) -> f32 {
    let style = toolkit::chrome::Chrome::of(ui.ctx()).style;
    2.0 * style.space_md.max(style.space_md) as f32
}

fn sample_width(ui: &Ui, id: &str, column: &Value, rows: &[Value], index: usize) -> Option<f32> {
    let samples = match column["samples"].as_array() {
        Some(samples) => samples.as_slice(),
        None if column["fraction"].is_number() && column["align"] == "right" => &[],
        None => return None,
    };
    let body = TextStyle::Body.resolve(ui.style());
    let strong = toolkit::fonts::bound(ui.ctx(), toolkit::fonts::medium(body.size));
    #[cfg(test)]
    if UNCACHED_SAMPLES.get() {
        return Some(measure_sample_width(
            ui, column, samples, rows, index, &body, &strong,
        ));
    }
    let fonts = [body, strong];
    let key = MeasurementInputs {
        column,
        fonts: &fonts,
        generation: font_generation(ui),
        scale: ui.ctx().pixels_per_point(),
        density: None,
        variants: 0,
    };
    let cache_id = Id::unique((ui.ctx().viewport_id(), id, index, "sample-width"));
    let width = column_cache(ui, cache_id)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .update(
            key,
            std::iter::once(text(column, "label")).chain(samples.iter().filter_map(Value::as_str)),
            rows.iter()
                .map(|row| row["cells"][index].as_str().unwrap_or("")),
            |text, _| {
                fonts
                    .iter()
                    .map(|font| {
                        #[cfg(test)]
                        SAMPLE_LAYOUTS.set(SAMPLE_LAYOUTS.get() + 1);
                        ui.painter()
                            .layout_no_wrap(text.into(), font.clone(), ui.visuals().text_color())
                            .size()
                            .x
                    })
                    .fold(0.0, f32::max)
            },
        );
    Some(width + cell_room(ui))
}

#[cfg(test)]
fn measure_sample_width(
    ui: &Ui,
    column: &Value,
    samples: &[Value],
    rows: &[Value],
    index: usize,
    body: &FontId,
    strong: &FontId,
) -> f32 {
    let width = std::iter::once(text(column, "label"))
        .chain(samples.iter().filter_map(Value::as_str))
        .chain(rows.iter().filter_map(|row| row["cells"][index].as_str()))
        .map(|text| {
            [body.clone(), strong.clone()]
                .into_iter()
                .map(|font| {
                    #[cfg(test)]
                    SAMPLE_LAYOUTS.set(SAMPLE_LAYOUTS.get() + 1);
                    ui.painter()
                        .layout_no_wrap(text.into(), font, ui.visuals().text_color())
                        .size()
                        .x
                })
                .fold(0.0, f32::max)
        })
        .fold(0.0, f32::max);
    width + cell_room(ui)
}
fn native_table_state(value: &Value) -> Result<toolkit::datatable::TableState, String> {
    if value.is_null() {
        return Ok(Default::default());
    }
    if !value.is_object() {
        return Err("table state must be an object".into());
    }
    let mut value = value.clone();
    for key in ["page", "page_size", "focus"] {
        if let Some(number) = value.get(key).filter(|n| !n.is_null()) {
            let number = crate::widgets::whole(number)
                .ok_or_else(|| format!("table {key} must be a whole number"))?;
            if key == "page_size" && (number == 0 || number > u32::MAX as u64) {
                return Err("invalid table page size".into());
            }
            value[key] = json!(number);
        }
    }
    serde_json::from_value(value).map_err(|e| format!("invalid table state: {e}"))
}

#[cfg(test)]
mod two_line_tests;

#[cfg(test)]
mod focus_ring_tests {
    use super::*;

    #[test]
    fn filtered_sidebar_outline_scrolls_at_the_pane_edge() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        let rows: Vec<_> = (0..60)
            .map(|i| json!({"key":i.to_string(),"cells":["Item"]}))
            .collect();
        let value = json!({"key":"items","rows":rows,"columns":[{"id":"name","label":""}]});
        for saved in [true, false] {
            let mut widget = Widget::new("items", "tree-table", "", json!({}));
            widget.properties = json!({"style":"outline"});
            if saved {
                widget.properties["saved_scroll"] = json!("items");
            }
            let mut edge = 0.;
            for pass in 0..4 {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(300., 260.))),
                        time: Some(f64::from(pass) + if saved { 0. } else { 4. }),
                        ..Default::default()
                    },
                    |ui| {
                        edge = ui.available_rect_before_wrap().right();
                        crate::settings_browser::sidebar_section(
                            ui,
                            "items",
                            false,
                            Some("Items"),
                            |ui| {
                                ui.label("Filter");
                                draw(ui, &widget, &value, &mut BTreeMap::new(), &mut Vec::new());
                            },
                        );
                    },
                );
                output.textures_delta.clear();
                if pass == 3 {
                    let right = output
                        .shapes
                        .iter()
                        .filter_map(|s| match &s.shape {
                            egui::Shape::Rect(r)
                                if r.rect.height() > r.rect.width() && r.rect.width() > 0. =>
                            {
                                Some(r.rect.right())
                            }
                            _ => None,
                        })
                        .fold(0.0, f32::max);
                    assert!(
                        (edge - right).abs() <= 0.5,
                        "saved {saved} edge {edge} bar {right}"
                    );
                }
            }
        }
    }

    #[test]
    fn gold_renderer_samples_with_one_font_per_cell() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        let value = json!({
            "key":"dates",
            "columns":[{"id":"date","label":"Date","samples":["28/05/2025"]}],
            "rows":[{"key":"meeting","cells":["Tomorrow 18:57"],"weak_cells":[true]}]
        });
        let widget = Widget::new("sampled-dates", "tree-table", "", json!({}));
        SAMPLE_LAYOUTS.set(0);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_gold(ui, &widget, &value, &mut Vec::new());
        })
        .drop_without_applying_deltas();
        assert_eq!(SAMPLE_LAYOUTS.get(), 3);
    }

    #[test]
    fn gold_samples_match_the_painted_cell_and_header_fonts() {
        use toolkit::{collection, datatable};

        for (scale, text_scale) in [(1.0, 1.0), (1.0, 1.5), (2.5, 1.0), (2.5, 1.5)] {
            let ctx = egui::Context::default();
            toolkit::install(
                &ctx,
                &toolkit::Theme::embedded().with_ui(toolkit::ui_scale::CommonUi {
                    text_scale,
                    ..Default::default()
                }),
            );
            ctx.set_pixels_per_point(scale);
            ctx.run_ui(egui::RawInput::default(), |ui| {
                for density in [datatable::Density::Compact, datatable::Density::Comfortable] {
                    let metrics = datatable::metrics(ui, density);
                    for weak in [false, true] {
                        for strong in [false, true] {
                            let column = json!({"id":"date","label":"Date","samples":["28/05/2025"]});
                            let rows = [
                                json!({"cells":["Tomorrow 18:57"],"weak_cells":[weak],"strong":strong,"markers":[["clock"]]}),
                                json!({"cells":["28/05/2025"],"weak":weak,"strong":strong})
                            ];
                            let width = gold_sample_width(ui, "dates", &column, &rows, 0, density);
                            let measure = |text: &str, font: FontId| {
                                ui.painter().layout_no_wrap(text.into(), font, ui.visuals().text_color()).size().x
                            };
                            let font = datatable::cell_font(ui, metrics, weak, strong);
                            let expected = (measure("Tomorrow 18:57", font.clone()) + datatable::cell_insets(metrics, 1))
                                .max(measure("28/05/2025", font) + datatable::cell_insets(metrics, 0))
                                .max(measure("Date", collection::font(ui, metrics.header)) + collection::header_insets(metrics, true));
                            assert_eq!(width, expected.ceil(), "{scale}/{density:?}/{weak}/{strong}");
                        }
                    }
                }
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn gold_draws_plain_column_labels_including_empty_headers() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        let mut widget = Widget::new("emails-ahead", "tree-table", "Ahead", json!({}));
        widget.properties["style"] = json!("gold");
        let value = json!({
            "key": "emails-ahead",
            "columns": [
                {"id":"subject","label":""},
                {"id":"from","label":""},
                {"id":"date","label":"","samples":["Today 14:00"]}
            ],
            "rows": (0..6).map(|i| json!({
                "key": format!("event-{i}"),"depth":0,"branch":false,"expanded":false,
                "selected":false,"focused":false,"cells":["Planning","Office","Today 14:00"]
            })).collect::<Vec<_>>()
        });
        validate(&value).unwrap();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            draw(ui, &widget, &value, &mut BTreeMap::new(), &mut Vec::new());
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn gold_inline_fields_use_the_cell_byte_limit() {
        let mut value = json!({
            "key":"messages","columns":[{"id":"title","label":"Title"}],
            "rows":[{"key":"now","divider":"Now"},{"key":"more","action":"ahead","label":"More"}]
        });
        let props = json!({"style":"gold"});
        for (row, field) in [(0, "divider"), (1, "action"), (1, "label")] {
            value["rows"][row][field] = json!("é".repeat(2048));
            validate_style(&value, &props).unwrap();
            value["rows"][row][field] = json!("é".repeat(2049));
            assert!(validate_style(&value, &props).is_err(), "{field}");
            value["rows"][row][field] = json!("short");
        }
    }

    #[test]
    fn gold_inline_labels_elide_in_a_narrow_table() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        let mut widget = Widget::new("messages", "tree-table", "", json!({}));
        widget.properties = json!({"style":"gold","pager":false});
        let divider = "Upcoming events and held email".repeat(8);
        let action = "Load more upcoming events and held email".repeat(8);
        let value = json!({
            "key":"messages",
            "columns":[{"id":"title","label":"Title","width":120}],
            "rows":[{"key":"now","divider":divider},{"key":"more","action":"ahead","label":action}]
        });
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(160., 160.))),
                ..Default::default()
            },
            |ui| {
                draw(ui, &widget, &value, &mut BTreeMap::new(), &mut Vec::new());
            },
        );
        out.textures_delta.clear();
        for label in [&divider, &action] {
            let painted = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text.as_str() == label.as_str() => {
                    Some(text)
                }
                _ => None,
            });
            assert!(
                painted.is_some_and(|text| text.galley.elided),
                "inline label was not drawn elided: {label}"
            );
        }
    }

    #[test]
    fn gold_gives_unsized_mail_columns_room_for_their_heads() {
        let ctx = egui::Context::default();
        let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
            text_scale: 1.5,
            ..Default::default()
        });
        toolkit::install(&ctx, &theme);
        let mut widget = Widget::new("mail", "tree-table", "Mail", json!({}));
        widget.properties["style"] = json!("gold");
        let value = json!({
            "key":"mail",
            "columns":[
                {"id":"subject","label":"Subject","fraction":0.15,"min_width":60},
                {"id":"from","label":"From","remainder":true,"min_width":45},
                {"id":"date","label":"Date","samples":["28/05/2025"],"align":"right"}
            ],
            "state":{"sort":{"column":"date","order":"descending"}},
            "rows":[{"key":"1","cells":["Planning","Office","Today"]}]
        });
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(360., 180.))),
                ..Default::default()
            },
            |ui| {
                draw(ui, &widget, &value, &mut BTreeMap::new(), &mut Vec::new());
            },
        );
        for label in ["Subject", "From", "Date"] {
            assert!(
                output.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(t)
                    if t.galley.text() == label && !t.galley.elided)
                }),
                "missing full {label} header"
            );
        }
        output.textures_delta.clear();
    }

    #[test]
    fn gold_mail_heads_fit_when_date_samples_are_wider_than_their_column_budget() {
        let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
            text_scale: 2.0,
            ..Default::default()
        });
        let mut widget = Widget::new("mail", "tree-table", "Mail", json!({}));
        widget.properties["style"] = json!("gold");
        for rows in [json!([]), json!([{"key":"1","cells":["A","B","Today"]}])] {
            let ctx = egui::Context::default();
            toolkit::install(&ctx, &theme);
            let value = json!({
                "key":"mail",
                "columns":[
                    {"id":"subject","label":"Subject","fraction":0.55,"min_width":60},
                    {"id":"from","label":"From","remainder":true,"min_width":60},
                    {"id":"date","label":"Date","samples":["Wednesday 28 May 2025 23:58"],"align":"right"}
                ],
                "state":{"sort":{"column":"date","order":"descending"}},
                "rows":rows
            });
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(360., 180.))),
                    ..Default::default()
                },
                |ui| {
                    draw(ui, &widget, &value, &mut BTreeMap::new(), &mut Vec::new());
                },
            );
            output.textures_delta.clear();
            let labels = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some((
                        text.galley.text(),
                        text.galley.elided,
                        shape.clip_rect.width(),
                        text.galley.size().x,
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>();
            for label in ["Subject", "From", "Date"] {
                assert!(output.shapes.iter().any(|shape| matches!(
                    &shape.shape, egui::Shape::Text(text)
                    if text.galley.text() == label && !text.galley.elided
                        && shape.clip_rect.expand(0.5).contains_rect(text.visual_bounding_rect())
                )), "missing full {label} header with {rows}: {labels:?}");
            }
        }
    }

    #[test]
    fn authored_numeric_widths_follow_large_text_with_room_in_the_remainder() {
        let value = json!({
            "key":"processes",
            "columns":[
                {"id":"pid","label":"PID","width":70,"min_width":50,"align":"right"},
                {"id":"cpu","label":"CPU","width":70,"min_width":50,"align":"right"},
                {"id":"memory","label":"Memory","width":90,"min_width":60,"align":"right"},
                {"id":"rate","label":"Rate","fraction":0.05,"min_width":20,"align":"right"},
                {"id":"command","label":"Command line","remainder":true,"min_width":120}
            ],
            "sort":"cpu",
            "state":{"sort":{"column":"cpu","order":"descending"}},
            "rows":[{"key":"1","cells":["625823","12.3%","103 MiB","123 MiB/s","sample"]}]
        });
        let mut widget = Widget::new("processes", "tree-table", "Processes", json!({}));
        for style in ["gold", "grid"] {
            widget.properties["style"] = json!(style);
            let ctx = egui::Context::default();
            for text_scale in [1.0, 1.5, 2.0] {
                let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
                    text_scale,
                    ..Default::default()
                });
                toolkit::install(&ctx, &theme);
                let mut geometry = BTreeMap::new();
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1000., 200.))),
                        ..Default::default()
                    },
                    |ui| {
                        draw(ui, &widget, &value, &mut geometry, &mut Vec::new());
                    },
                );
                output.textures_delta.clear();
                let labels = output
                    .shapes
                    .iter()
                    .filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) => Some((
                            text.galley.text(),
                            text.galley.elided,
                            shape.clip_rect.width(),
                        )),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                let width = |column: &str, heading: &str| {
                    geometry
                        .get(&format!("processes.column.{column}"))
                        .map_or_else(
                            || {
                                labels
                                    .iter()
                                    .find(|(label, _, _)| *label == heading)
                                    .unwrap()
                                    .2
                            },
                            |rect| rect.width(),
                        )
                };
                let scale = text_scale as f32;
                assert!(width("command", "Command line") > 120. * scale);
                for (column, heading, base) in [
                    ("pid", "PID", 70.),
                    ("cpu", "CPU", 70.),
                    ("memory", "Memory", 90.),
                ] {
                    assert!(
                        (width(column, heading) - base * scale).abs() <= 0.5,
                        "{style} {text_scale}× {heading}"
                    );
                }
                for expected in ["625823", "CPU", "12.3%", "103 MiB", "123 MiB/s"] {
                    assert!(
                        labels
                            .iter()
                            .any(|&(label, elided, _)| label == expected && !elided),
                        "{style} {text_scale}× {expected}: {labels:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn monitor_keeps_every_scaled_column_inside_the_default_window() {
        scaled_app_columns(
            "monitor",
            980.,
            r#"$core=require("core.mix")
$s=$core.initial()
$s.processes=[{pid:62582,name:"Sample process",user:"user",cpu:12.3,memory:108003328,read_bps:300,cmdline:"sample --run"}]
$model=$core.project($s)"#,
        );
    }

    #[test]
    fn a_narrow_cell_gives_up_its_padding_before_its_text() {
        let cell = |width| Rect::from_min_size(egui::pos2(100., 0.), vec2(width, 30.));
        let text = |width, letter| cell_text(cell(width), 16., 16., letter);
        // Room for all: the padding on both sides and the indent.
        assert_eq!(text(100., 14.).x_range(), egui::Rangef::new(132., 184.));
        // Large text in a narrow cell, as in Monitor at 3× and 500 points.
        for width in [28., 42., 60.] {
            let room = text(width, 40.);
            assert!(
                room.width() >= 40_f32.min(width) - 0.01,
                "{width}: {room:?}"
            );
            assert!(cell(width).contains_rect(room), "{width}: {room:?}");
        }
        // A child stays to the right of its parent while there is room.
        let parent = cell_text(cell(63.), 16., 0., 44.);
        let child = cell_text(cell(63.), 16., 16., 44.);
        assert!(child.left() >= parent.left() + 7., "{parent:?} {child:?}");
        assert!(child.width() >= 44., "{child:?}");
    }

    #[test]
    fn monitor_keeps_every_scaled_column_of_its_connections() {
        // The page beside the chooser in the default window, and in a narrow one.
        for width in [700., 500.] {
            scaled_app_columns(
                "monitor",
                width,
                r#"$core=require("core.mix")
$page=require("performance.mix")
$s=$core.initial()
$s.snapshot={tcp:{}}
$s.connections={rows:[{local:"192.0.2.1",local_port:50542,remote:"192.0.2.112",remote_port:38112,state:"established",rx_bps:0,tx_bps:0,rtt_us:5300,retransmits:0,user:"user"}]}
$blocks=filter($page.tcp($s),fn($b)=$b.kind=="table")
$model={table:{id:"tcp-connections",properties:{style:"grid",vscroll:false,auto_shrink:true,read_only:true,resizable:false,row_padding:4},initial:$blocks[0].table}}"#,
            );
        }
    }

    #[test]
    fn bustap_keeps_every_scaled_column_inside_the_default_window() {
        scaled_app_columns(
            "bustap",
            1180.,
            r#"$core=require("core.mix")
$view=require("view.mix")
$model=$view.project($core.initial(),[{key:"1",cells:["09:41","RX","example","shell","shell.scene.patch","request","0","broker_handled","12","2048"]}])"#,
        );
    }

    fn scaled_app_columns(app: &str, width: f32, source: &str) {
        use crate::runtime::{Program, Runtime};
        use std::{
            sync::{Arc, mpsc},
            time::Duration,
        };

        let (ready, rx) = mpsc::channel();
        let mut runtime = Runtime::new(
            8,
            Arc::new(move || {
                let _ = ready.send(());
            }),
            None,
        );
        runtime
            .load(Program {
                path: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../apps")
                    .join(app)
                    .join("app.mix"),
                source: format!(
                    "{source}\nsend \"viu-local\" \"scenes.model\" body={{generation:viu_context().generation,value:$model}}"
                ),
                scene: app.into(),
                citizen: app.into(),
            })
            .unwrap();
        rx.recv_timeout(Duration::from_secs(15)).unwrap();
        let done = runtime.try_completion().unwrap();
        assert!(done.error.is_none(), "{app}: {:?}", done.error);
        let model = done.model.unwrap();
        let table = &model["table"];
        let id = table["id"].as_str().unwrap();
        let mut widget = Widget::new(id, "tree-table", "", json!({}));
        widget.properties = table["properties"].clone();
        let value = &table["initial"];
        let ctx = egui::Context::default();
        let connections = id == "tcp-connections";
        let scales: &[f64] = if app == "bustap" {
            &[0.5, 1.0, 1.5, 2.0, 3.0]
        } else if connections {
            &[1.0, 1.5, 2.0, 3.0]
        } else {
            &[1.0, 1.5, 2.0]
        };
        for &text_scale in scales {
            let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
                text_scale,
                ..Default::default()
            });
            toolkit::install(&ctx, &theme);
            let mut geometry = BTreeMap::new();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 240.))),
                    ..Default::default()
                },
                |ui| {
                    draw(ui, &widget, value, &mut geometry, &mut Vec::new());
                },
            );
            output.textures_delta.clear();
            let columns = value["columns"].as_array().unwrap();
            let rect = |column: &Value| geometry[&format!("{id}.column.{}", text(column, "id"))];
            if text_scale == 1.0 && !connections {
                // Default header rectangles, including the measured vocabulary.
                let baseline: &[(f32, f32)] = if app == "monitor" {
                    &[
                        (0., 240.),
                        (248., 318.),
                        (326., 426.),
                        (434., 504.),
                        (512., 602.),
                        (610., 700.),
                        (708., 974.),
                    ]
                } else {
                    &[
                        (0., 112.),
                        (120., 196.),
                        (204., 304.),
                        (312., 412.),
                        (420., 768.),
                        (776., 846.),
                        (854., 894.),
                        (902., 1028.),
                        (1036., 1096.),
                        (1104., 1174.),
                    ]
                };
                assert_eq!(columns.len(), baseline.len());
                for (column, &(left, right)) in columns.iter().zip(baseline) {
                    let bounds = rect(column);
                    let expected = Rect::from_min_max(egui::pos2(left, 0.), egui::pos2(right, 30.));
                    assert!(
                        (bounds.min - expected.min).length() <= 0.5
                            && (bounds.max - expected.max).length() <= 0.5,
                        "{app} {}: {bounds:?}, expected {expected:?}",
                        column["id"]
                    );
                }
            }
            for column in columns {
                let bounds = rect(column);
                assert!(
                    bounds.is_positive() && bounds.right() <= width + 0.5,
                    "{app} {text_scale}× {}: {bounds:?} in {width}",
                    column["id"]
                );
                // Room for the padding and a first letter or an ellipsis.
                let least = if width < 700. { 32. } else { 40. };
                assert!(
                    !connections || bounds.width() >= least,
                    "{app} {text_scale}× {}: {bounds:?} shows nothing",
                    column["id"]
                );
                if column["remainder"] == true {
                    let minimum = number(column, "min_width", 0.) * text_scale as f32;
                    assert!(
                        bounds.width() >= minimum - 0.5,
                        "{app} {text_scale}×: {bounds:?}, minimum {minimum}"
                    );
                }
            }
            let expected: &[&str] = if connections {
                &[]
            } else if app == "monitor" && text_scale == 1.5 {
                &["62582", "12.3", "103 MiB"]
            } else if app == "bustap" {
                &["shell.scene.patch", "request", "broker_handled"]
            } else {
                &[]
            };
            for label in expected {
                assert!(
                    output.shapes.iter().any(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else {
                            return false;
                        };
                        let ink = text.visual_bounding_rect();
                        let clip = shape.clip_rect.expand(0.5);
                        text.galley.text() == *label
                            && !text.galley.elided
                            && ink.left() >= clip.left()
                            && ink.right() <= clip.right()
                    }),
                    "{app} {text_scale}×: {label} was elided"
                );
            }
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn gold_retains_saved_widths_at_each_text_scale() {
        let mut widget = Widget::new("mail", "tree-table", "Mail", json!({}));
        widget.properties["style"] = json!("gold");
        let ctx = egui::Context::default();
        let value = json!({
            "key":"mail",
            "columns":[
                {"id":"date","label":"Date","samples":["Wednesday 28 May 2025"],"min_width":80},
                {"id":"size","label":"Size","resizable":true,"width":90,"min_width":60},
                {"id":"subject","label":"Subject","fraction":0.55,"min_width":80},
                {"id":"from","label":"From","remainder":true,"min_width":60}
            ],
            "state":{"widths":{"date":180,"size":143,"subject":201,"from":157}},
            "rows":[]
        });
        for text_scale in [1.0, 1.5, 2.0, 3.0] {
            let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
                text_scale,
                ..Default::default()
            });
            toolkit::install(&ctx, &theme);
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1000., 180.))),
                    ..Default::default()
                },
                |ui| {
                    draw(ui, &widget, &value, &mut BTreeMap::new(), &mut Vec::new());
                },
            );
            output.textures_delta.clear();
            let widths = ["Date", "Size", "Subject", "From"].map(|label| {
                output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => {
                        Some(shape.clip_rect.width())
                    }
                    _ => None,
                })
            });
            assert_eq!(
                widths,
                [Some(180.), Some(143.), Some(201.), Some(157.)],
                "{text_scale}×"
            );
        }
    }

    #[test]
    fn gold_rows_validate_navigate_and_expose_inline_controls() {
        use egui_kittest::kittest::{NodeT, Queryable};

        let item = |key: &str| {
            json!({
                "key":key,"cells":[key],"depth":0,"branch":false,"expanded":false,
                "selected":false,"focused":false
            })
        };
        let value = json!({
            "key":"messages","columns":[{"id":"title","label":"Title","remainder":true}],
            "rows":[{"key":"more","action":"show-ahead","label":"More ahead"},item("ahead"),
                {"key":"now","divider":"Now"},item("past")],
            "state":{"selection":["ahead"],"focus":1},"near_end":true
        });
        let props = json!({"style":"gold","pager":false});
        validate_style(&value, &props).unwrap();
        assert!(validate(&value).is_err());
        let mut mixed = value.clone();
        mixed["rows"][2]["cells"] = json!(["mixed"]);
        assert!(
            validate_style(&mixed, &props)
                .unwrap_err()
                .contains("{key, divider}")
        );
        mixed = value.clone();
        mixed["state"]["selection"] = json!(["more"]);
        assert!(validate_style(&mixed, &props).is_err());
        assert!(
            admit(
                &value,
                &props,
                "table",
                &json!({"event":"action","id":"show-ahead"})
            )
            .is_ok()
        );
        assert!(
            admit(
                &value,
                &props,
                "table",
                &json!({"event":"action","id":"now"})
            )
            .is_err()
        );

        let mut widget = Widget::new("messages", "tree-table", "", json!({}));
        widget.properties = props;
        let mut harness = egui_kittest::Harness::builder()
            .with_size(vec2(500.0, 220.0))
            .build_ui_state(
                move |ui, state: &mut Option<(Value, Vec<Intent>)>| {
                    if let Some((value, intents)) = state {
                        draw(ui, &widget, value, &mut BTreeMap::new(), intents);
                    }
                },
                None,
            );
        crate::appearance::install(&harness.ctx);
        *harness.state_mut() = Some((value, Vec::new()));
        harness.run_steps(3);
        let now = harness.get_by_label("Now");
        assert_eq!(now.accesskit_node().role(), egui::Role::Splitter);
        assert_eq!(
            harness.get_by_label("More ahead").accesskit_node().role(),
            egui::Role::Button
        );
        let intents = &mut harness.state_mut().as_mut().unwrap().1;
        assert_eq!(
            intents
                .iter()
                .filter(|intent| intent.value["event"] == "near-end")
                .count(),
            1
        );
        intents.clear();
        toolkit::datatable::focus(&harness.ctx, "messages");

        let press = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        harness.event(press(egui::Key::ArrowDown, egui::Modifiers::SHIFT));
        harness.run();
        let intents = &mut harness.state_mut().as_mut().unwrap().1;
        assert!(
            intents
                .iter()
                .any(|intent| intent.value["keys"] == json!(["ahead", "past"]))
        );
        intents.clear();
        harness.event(press(egui::Key::ArrowDown, egui::Modifiers::NONE));
        harness.run();
        let intents = &mut harness.state_mut().as_mut().unwrap().1;
        assert!(intents.iter().any(|intent| intent.value["key"] == "past"));
        intents.clear();
        harness.event(press(egui::Key::Home, egui::Modifiers::NONE));
        harness.run();
        harness.event(press(egui::Key::Enter, egui::Modifiers::NONE));
        harness.run();
        let intents = &harness.state_mut().as_mut().unwrap().1;
        assert!(
            intents
                .iter()
                .any(|intent| intent.value == json!({"event":"action","id":"show-ahead"}))
        );
        assert!(
            !intents
                .iter()
                .any(|intent| intent.value["event"] == "select")
        );
    }

    #[test]
    fn ring_marks_the_cursor_except_on_a_lone_selected_row() {
        // Active table, focused unselected row: the ring is the only cue.
        // The selection check must not run unless it decides the answer.
        fn unused() -> bool {
            panic!("selection checked needlessly")
        }
        assert!(focus_ring_shown(true, true, false, unused));
        // The focused row is the whole selection: its fill is enough.
        assert!(!focus_ring_shown(true, true, true, || true));
        // Focused row inside a multi-row selection: the ring marks the cursor.
        assert!(focus_ring_shown(true, true, true, || false));
        // Inactive tables and unfocused rows never draw it.
        assert!(!focus_ring_shown(false, true, true, unused));
        assert!(!focus_ring_shown(true, false, true, unused));
    }

    #[test]
    fn lone_selection_uses_the_fill_predicate() {
        let rows = vec![
            json!({"key":"a","selected":true}),
            json!({"key":"b","selected":true}),
            json!({"key":"c"}),
        ];
        assert!(!lone_selection(&json!({}), &rows));
        assert!(lone_selection(&json!({"selected_keys":["c"]}), &rows));
        assert!(!lone_selection(&json!({"selected_keys":null}), &rows));
        // A key with no current row (filtered out or stale) is not counted.
        assert!(lone_selection(
            &json!({"selected_keys":["a","gone"]}),
            &rows
        ));
        assert!(!lone_selection(&json!({"selected_keys":["a","b"]}), &rows));
        // Value equality, not JSON text: -0.0 and 0.0 are the same key.
        // Mixed key types take the exact fallback; a string never matches a
        // number key.
        assert!(lone_selection(&json!({"selected_keys":["a",7]}), &rows));
        assert!(!lone_selection(
            &json!({"selected_keys":["1"]}),
            &[json!({"key":1})]
        ));
        let zero = vec![json!({"key":0.0})];
        assert!(lone_selection(&json!({"selected_keys":[-0.0]}), &zero));
    }
}

#[cfg(test)]
mod numeric_state_tests {
    use super::*;

    #[test]
    fn tree_table_context_requires_explicit_enablement() {
        use egui_kittest::kittest::{NodeT, Queryable};

        let value = json!({
            "columns": [{"id": "name", "label": "Name"}],
            "rows": [{"key": "file", "cells": ["File row"]}],
            "context": [
                {"id": "omitted", "label": "Missing enabled"},
                {"id": "disabled", "label": "Explicitly disabled", "enabled": false},
                {"id": "invalid", "label": "String enabled", "enabled": "true"},
                {"id": "enabled", "label": "Explicitly enabled", "enabled": true}
            ]
        });
        let widget = Widget::new("file-table", "tree-table", "", json!({}));
        let mut harness = egui_kittest::Harness::builder()
            .with_size(vec2(500.0, 300.0))
            .build_ui_state(
                move |ui, ready: &mut bool| {
                    if *ready {
                        draw(ui, &widget, &value, &mut BTreeMap::new(), &mut Vec::new());
                    }
                },
                false,
            );
        toolkit::install(&harness.ctx, &toolkit::Theme::embedded());
        *harness.state_mut() = true;
        harness.run_steps(3);
        let pos = harness.get_by_label("File row").rect().center();
        harness.event(egui::Event::PointerMoved(pos));
        for pressed in [true, false] {
            harness.event(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Secondary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            harness.run();
        }
        for label in ["Missing enabled", "Explicitly disabled", "String enabled"] {
            assert!(
                harness.get_by_label(label).accesskit_node().is_disabled(),
                "{label}"
            );
        }
        assert!(
            !harness
                .get_by_label("Explicitly enabled")
                .accesskit_node()
                .is_disabled()
        );
    }

    #[test]
    fn collection_review_outline_label_can_be_mono_and_bold() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for row in [
                json!({"cells":["Regular mono"],"mono":true}),
                json!({"cells":["Bold mono"],"mono":true,"bold":true}),
                json!({"cells":["Strong mono"],"mono":true,"strong":true}),
            ] {
                paint_outline_row(ui, &row, false, OutlineRow::Tree);
            }
        });
        for (label, face) in [
            ("Regular mono", FontId::monospace(12.0).family),
            ("Bold mono", toolkit::fonts::mono_medium(12.0).family),
            ("Strong mono", toolkit::fonts::mono_medium(12.0).family),
        ] {
            assert!(
                out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == label
                        && text.galley.job.sections[0].format.font_id.family == face
                )),
                "{label}"
            );
        }
        out.drop_without_applying_deltas();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.fonts(|fonts| {
                let family = toolkit::fonts::mono_medium(12.0).family;
                assert_eq!(
                    fonts.definitions().families[&family][0],
                    ::fonts::mono_face(500).0
                );
            });
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn collection_review_busy_table_does_not_paint_empty_text() {
        let ctx = egui::Context::default();
        let widget = Widget::new("files", "tree-table", "", json!({}));
        for busy in [true, false] {
            let value = json!({"columns":[{"id":"name","label":"Name"}],
                "rows":[],"empty":"Test empty message","busy":busy});
            let out = ctx.run_ui(egui::RawInput::default(), |ui| {
                draw(ui, &widget, &value, &mut BTreeMap::new(), &mut Vec::new());
            });
            let painted = out.shapes.iter().any(|shape| {
                matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.job.text == "Test empty message")
            });
            assert_eq!(painted, !busy);
            out.drop_without_applying_deltas();
        }
    }

    #[test]
    fn external_paths_are_all_or_nothing_and_independent_of_local_keys() {
        let mut rows = [
            json!({"key":"a","drag_paths":["/one", "/two"]}),
            json!({"key":"b","drag_paths":["file:///three%FF"]}),
        ];
        let all = drag_rows("files", &rows[0], rows.iter());
        assert_eq!(all.paths, ["/one", "/two", "file:///three%FF"]);
        for refusal in [Value::Null, json!([])] {
            rows[1]["drag_paths"] = refusal;
            let drag = drag_rows("files", &rows[0], rows.iter());
            assert!(drag.paths.is_empty());
            assert_eq!(drag.keys, ["a", "b"]);
        }
    }

    #[test]
    fn collection_review_drop_outline_uses_menu_highlight_ink() {
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        let chrome = toolkit::chrome::Chrome::of(&ctx);
        let expected = chrome.palette.menu_highlight_text;
        let widget = Widget::new("files", "tree-table", "", json!({}));
        let value = json!({
            "columns":[{"id":"name","label":"Name"}],
            "rows":[{"key":"folder","cells":["Folder"],"branch":true}]
        });
        let mut geometry = BTreeMap::new();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            draw(ui, &widget, &value, &mut geometry, &mut Vec::new());
        })
        .drop_without_applying_deltas();
        let row = geometry["files.key.folder"];
        let input = egui::RawInput {
            events: vec![egui::Event::PointerMoved(row.center())],
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| {
            egui::DragAndDrop::set_payload(
                ui.ctx(),
                DragRows {
                    source: "other-pane".into(),
                    keys: vec!["file".into()],
                    paths: Vec::new(),
                    label: "File".into(),
                },
            );
            draw(ui, &widget, &value, &mut geometry, &mut Vec::new());
        });
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Rect(shape) if shape.rect == row.shrink(1.0)
                && shape.stroke.color == expected)));
        out.drop_without_applying_deltas();
    }

    #[test]
    fn collection_review_column_cache_remeasures_after_density_change() {
        let ctx = egui::Context::default();
        let value = json!({"columns":[{"label":"Name"},{"label":"Metadata column"}],
            "rows":[{"cells":["Name","Sample metadata"]}]});
        let mut compact = 0.0;
        for (density, expect_layout) in [(1.0, true), (1.0, false), (1.2, true), (1.2, false)] {
            if toolkit::ui_scale::of(&ctx).density != density || compact == 0.0 {
                toolkit::install(
                    &ctx,
                    &toolkit::Theme::embedded().with_ui(toolkit::ui_scale::CommonUi {
                        density,
                        ..Default::default()
                    }),
                );
            }
            ctx.run_ui(egui::RawInput::default(), |ui| {
                WIDTH_LAYOUTS.set(0);
                let width = widths(ui, "files", &value, 1.0)[1];
                assert_eq!(WIDTH_LAYOUTS.get(), if expect_layout { 3 } else { 0 });
                if density == 1.0 {
                    compact = width;
                } else {
                    assert!(width > compact);
                }
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn scroll_body_is_a_labelled_table_in_the_drive_tree() {
        for title in [None, Some("Files")] {
            let value = json!({"columns":[{"label":"Name"}],"rows":[{"key":"a","cells":["A"]}]});
            let mut widget = Widget::new("file-table", "tree-table", "", json!({}));
            if let Some(title) = title {
                widget.properties["title"] = json!(title);
            }
            let mut harness = egui_kittest::Harness::new_ui(move |ui| {
                crate::appearance::install(ui.ctx());
                draw(ui, &widget, &value, &mut BTreeMap::new(), &mut Vec::new());
            });
            toolkit::drive::install(&harness.ctx, "test");
            harness.run_steps(2);
            let answer =
                toolkit::drive::request(&harness.ctx, 1, "ui.tree", &json!({"role":"Table"}))
                    .unwrap();
            assert_eq!(answer.rc, 0);
            let nodes = answer.body["nodes"].as_array().unwrap();
            assert_eq!(nodes.len(), 1, "{}", answer.body);
            assert_eq!(nodes[0]["label"], title.unwrap_or("file-table"));
            assert!(nodes[0]["rect"].is_array());
        }
    }

    #[test]
    fn wide_table_steady_frames_clone_no_font_definitions_or_column_keys() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        let columns = (0..12)
            .map(|i| json!({"label":format!("Column {i}"), "samples":["sample"]}))
            .collect::<Vec<_>>();
        let rows = (0..2000)
            .map(|i| json!({"cells":(0..12).map(|j| format!("Cell {i}:{j}")).collect::<Vec<_>>()}))
            .collect::<Vec<_>>();
        let value = json!({"columns":columns,"rows":rows});
        for frame in 0..20 {
            FONT_DEFINITION_CLONES.set(0);
            FONT_DATA_COMPARISONS.set(0);
            COLUMN_KEY_CLONES.set(0);
            WIDTH_LAYOUTS.set(0);
            SAMPLE_LAYOUTS.set(0);
            ctx.run_ui(egui::RawInput::default(), |ui| {
                widths(ui, "wide", &value, 1.0);
                for (index, column) in value["columns"].as_array().unwrap().iter().enumerate() {
                    sample_width(ui, "wide", column, table_rows(&value), index);
                }
            })
            .drop_without_applying_deltas();
            if frame > 0 {
                assert_eq!(FONT_DEFINITION_CLONES.get(), 0);
                assert_eq!(FONT_DATA_COMPARISONS.get(), 0);
                assert_eq!(COLUMN_KEY_CLONES.get(), 0);
                assert_eq!(WIDTH_LAYOUTS.get(), 0);
                assert_eq!(SAMPLE_LAYOUTS.get(), 0);
            } else {
                assert_eq!(FONT_DEFINITION_CLONES.get(), 1);
                assert_eq!(COLUMN_KEY_CLONES.get(), 24);
            }
        }
    }

    #[test]
    fn streaming_columns_measure_only_changed_cells_and_match_full_layout() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        let column = json!({"label":"Metadata", "samples":["sample"]});
        let mut value = json!({"columns":[column.clone(), column.clone()], "rows":
            (0..2000).map(|i| json!({"cells":[format!("Name {i}"),format!("Value {i}")]})).collect::<Vec<_>>()});
        for frame in 0..50 {
            match frame {
                21..=40 => value["rows"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"cells":["new",format!("Append {frame}")]})),
                41 => {
                    value["rows"][17]["cells"][1] =
                        json!("The widest cell, removed on the next frame")
                }
                42 => {
                    value["rows"].as_array_mut().unwrap().remove(17);
                }
                43 => {
                    value["rows"].as_array_mut().unwrap().truncate(10);
                }
                44 => ctx.set_pixels_per_point(2.5),
                45 => ctx.all_styles_mut(|style| {
                    style
                        .text_styles
                        .insert(TextStyle::Body, FontId::monospace(22.0));
                }),
                46 => value["columns"][1]["label"] = json!("A wider header"),
                47 => {
                    let mut definitions = egui::FontDefinitions::default();
                    for data in definitions.font_data.values_mut() {
                        std::sync::Arc::make_mut(data).tweak.scale = 1.25;
                    }
                    ctx.set_fonts(definitions);
                }
                48 => {
                    let rows = value["rows"].as_array_mut().unwrap();
                    let last = rows.len() - 1;
                    rows.swap(0, last);
                }
                _ => {}
            }
            SAMPLE_LAYOUTS.set(0);
            WIDTH_LAYOUTS.set(0);
            ctx.run_ui(egui::RawInput::default(), |ui| {
                if frame == 49 {
                    ui.spacing_mut().item_spacing.x += 7.0;
                }
                let rows = table_rows(&value);
                let column = &value["columns"][1];
                let sampled = sample_width(ui, "stream", column, rows, 1).unwrap();
                let measured = widths(ui, "stream", &value, 0.85);
                let sample_count = SAMPLE_LAYOUTS.get();
                let width_count = WIDTH_LAYOUTS.get();
                match frame {
                    1..=20 | 43 | 49 => {
                        assert_eq!(sample_count, 0, "frame {frame}");
                        assert_eq!(width_count, 0, "frame {frame}");
                    }
                    21..=41 => {
                        assert_eq!(sample_count, 2, "frame {frame}");
                        assert_eq!(width_count, 1, "frame {frame}");
                    }
                    0 | 44..=47 => {
                        assert!(sample_count > 0, "frame {frame}");
                        assert!(width_count > 0, "frame {frame}");
                    }
                    42 => {
                        // Removing index 17 shifts only the 2,002 following cells.
                        assert_eq!(sample_count, 4004);
                        assert_eq!(width_count, 2002);
                    }
                    48 => {
                        // A sort moving two rows must not measure all ten rows.
                        assert_eq!(sample_count, 4);
                        assert_eq!(width_count, 2);
                    }
                    _ => {}
                }
                if frame == 43 {
                    let id =
                        Id::unique((ui.ctx().viewport_id(), "stream", 1_usize, "column-widths"));
                    assert!(column_cache(ui, id).lock().unwrap().rows.capacity() <= 64);
                }
                let body = TextStyle::Body.resolve(ui.style());
                let strong = toolkit::fonts::bound(ui.ctx(), toolkit::fonts::medium(body.size));
                assert_eq!(
                    sampled,
                    measure_sample_width(
                        ui,
                        column,
                        column["samples"].as_array().unwrap(),
                        rows,
                        1,
                        &body,
                        &strong
                    )
                );
                let metrics = toolkit::collection::metrics(ui);
                let header = toolkit::collection::font(ui, metrics.header);
                let metadata = toolkit::collection::font(ui, metrics.caption * 0.85);
                for (index, column) in value["columns"].as_array().unwrap().iter().enumerate() {
                    let mut full = ui
                        .painter()
                        .layout_no_wrap(
                            text(column, "label").into(),
                            header.clone(),
                            ui.visuals().text_color(),
                        )
                        .size()
                        .x
                        + 2.0 * metrics.pad
                        + metrics.sort_icon
                        + metrics.sort_gap;
                    if index > 0 {
                        for row in rows {
                            full = full.max(
                                ui.painter()
                                    .layout_no_wrap(
                                        row["cells"][index].as_str().unwrap().into(),
                                        metadata.clone(),
                                        ui.visuals().text_color(),
                                    )
                                    .size()
                                    .x
                                    + 2.0 * metrics.pad,
                            );
                        }
                    }
                    assert_eq!(
                        measured[index],
                        full.ceil().max(number(column, "min_width", 40.0)),
                        "frame {frame}"
                    );
                }
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn sampled_columns_cache_layout_and_invalidate_on_render_inputs() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        let mut value = json!({"key":"cache-test","columns":[{"id":"date","label":"Date","samples":["Wed 23:58"]}],"rows":[{"key":"a","cells":["13:51"]}]});
        for stage in 0..7 {
            if stage == 2 {
                value["rows"][0]["cells"][0] = json!("A much wider value");
            }
            if stage == 3 {
                value["columns"][0]["samples"] = json!(["An even wider sample value"]);
            }
            if stage == 4 {
                ctx.set_pixels_per_point(2.5);
            }
            if stage == 5 {
                ctx.style_mut_of(egui::Theme::Dark, |style| {
                    style
                        .text_styles
                        .insert(TextStyle::Body, FontId::monospace(24.0));
                });
            }
            if stage == 6 {
                let mut definitions = egui::FontDefinitions::default();
                definitions.families.insert(
                    egui::FontFamily::Name("medium".into()),
                    definitions.families[&egui::FontFamily::Proportional].clone(),
                );
                ctx.set_fonts(definitions);
            }
            SAMPLE_LAYOUTS.set(0);
            ctx.run_ui(egui::RawInput::default(), |ui| {
                sample_width(
                    ui,
                    "cache-test",
                    &value["columns"][0],
                    table_rows(&value),
                    0,
                );
            })
            .drop_without_applying_deltas();
            if stage == 1 {
                assert_eq!(SAMPLE_LAYOUTS.get(), 0);
            } else {
                assert!(SAMPLE_LAYOUTS.get() > 0, "stage {stage}");
            }
        }
    }

    #[test]
    fn table_renderers_tolerate_missing_or_malformed_rows() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        for rows in [None, Some(json!(null)), Some(json!("bad")), Some(json!({}))] {
            for sampled in [false, true] {
                let mut value = json!({"key":"empty","columns":[{"id":"date","label":"Date"}]});
                if sampled {
                    value["columns"][0]["samples"] = json!(["13:51"]);
                }
                if let Some(rows) = &rows {
                    value["rows"] = rows.clone();
                }
                // Admission still refuses malformed scenes; direct rendering is defensive too.
                assert!(validate(&value).is_err());
                ctx.run_ui(egui::RawInput::default(), |ui| {
                    let widget = Widget::new("empty", "tree-table", "", value.clone());
                    draw_gold(ui, &widget, &value, &mut Vec::new());
                    draw_grid(ui, &widget, &value, &mut BTreeMap::new(), &mut Vec::new());
                })
                .drop_without_applying_deltas();
            }
        }
    }

    #[test]
    fn sampled_table_steady_frame_measurement() {
        // Same full native table draw, with the pre-cache measurement path as
        // baseline. No GPU/presentation or application publication is included.
        for count in [500, 2000] {
            for scale in [1.0, 2.5] {
                let rows = (0..count).map(|i| json!({"key":format!("r{i}"),"cells":[format!("Message {i:04}"),format!("Sender {i:04}"),format!("{:02}/09/2025",i%30+1)],"strong":i%2==0})).collect::<Vec<_>>();
                let value = json!({"key":"bench","rows":rows,"columns":[
                    {"id":"subject","label":"Subject","samples":["Message 2000"]},
                    {"id":"from","label":"From","samples":["Sender 2000"]},
                    {"id":"date","label":"Date","samples":["Wed 23:58"]}]});
                let widget = Widget::new("bench", "tree-table", "", value.clone());
                for uncached in [true, false] {
                    let ctx = egui::Context::default();
                    crate::appearance::install(&ctx);
                    ctx.set_pixels_per_point(scale);
                    UNCACHED_SAMPLES.set(uncached);
                    let mut times = Vec::new();
                    let mut steady_layouts = 0;
                    for frame in 0..24 {
                        SAMPLE_LAYOUTS.set(0);
                        let began = std::time::Instant::now();
                        ctx.run_ui(
                            egui::RawInput {
                                screen_rect: Some(Rect::from_min_size(
                                    egui::Pos2::ZERO,
                                    vec2(3840.0 / scale, 2160.0 / scale),
                                )),
                                ..Default::default()
                            },
                            |ui| {
                                draw_gold(ui, &widget, &value, &mut Vec::new());
                            },
                        )
                        .drop_without_applying_deltas();
                        if frame >= 3 {
                            times.push(began.elapsed().as_secs_f64() * 1000.0);
                            steady_layouts += SAMPLE_LAYOUTS.get();
                        }
                    }
                    if uncached {
                        assert!(steady_layouts >= 21 * count * 3);
                    } else {
                        assert_eq!(steady_layouts, 0);
                    }
                    times.sort_by(f64::total_cmp);
                    eprintln!(
                        "sampled table rows={count} scale={scale} uncached={uncached}: median_ms={:.3} p95_ms={:.3} measured_layouts={steady_layouts}",
                        times[10], times[19]
                    );
                    UNCACHED_SAMPLES.set(false);
                }
            }
        }
    }

    #[test]
    fn email_date_measurement_fits_current_rows_at_desktop_scales() {
        for scale in [1.0, 2.5] {
            let ctx = egui::Context::default();
            crate::appearance::install(&ctx);
            ctx.set_pixels_per_point(scale);
            let column =
                json!({"label":"Date","samples":["23:58","Wed 23:58","28 May","28/05/2025"]});
            let rows = [
                "3 Nov",
                "28 Oct",
                "13:51",
                "Wed 23:59",
                "30/09/2025",
                "A wider formatted date",
            ]
            .map(|date| json!({"cells":[date]}));
            ctx.run_ui(egui::RawInput::default(), |ui| {
                let width = sample_width(ui, "email", &column, &rows, 0).unwrap();
                let body = TextStyle::Body.resolve(ui.style());
                for font in [
                    body.clone(),
                    toolkit::fonts::bound(ui.ctx(), toolkit::fonts::medium(body.size)),
                ] {
                    for row in &rows {
                        let galley = ui.painter().layout_no_wrap(
                            row["cells"][0].as_str().unwrap().into(),
                            font.clone(),
                            ui.visuals().text_color(),
                        );
                        // Table cells inset their padding on each side.
                        let style = toolkit::chrome::Chrome::of(ui.ctx()).style;
                        let metrics = design::collection::Metrics::of(&style);
                        assert!(galley.size().x <= width - 2.0 * metrics.pad);
                    }
                }
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn scene_numbers_preserve_selection_page_and_focus() {
        let state = native_table_state(&json!({
            "page": 2.0, "page_size": 100.0, "focus": 3.0,
            "selection": ["message-4"], "sort": {"column":"date", "order":"descending"}
        }))
        .unwrap();
        assert_eq!(state.page, 2);
        assert_eq!(state.page_size, 100);
        assert_eq!(state.focus, Some(3));
        assert_eq!(state.selection, ["message-4"]);
        assert!(state.sort.is_some());
        for invalid in [
            json!({"page":1.5}),
            json!({"page_size":0.0}),
            json!({"focus":-1.0}),
        ] {
            assert!(native_table_state(&invalid).is_err());
        }
    }
}
fn emit(events: &mut Vec<Intent>, id: &str, action: &str, value: Value) {
    events.push(Intent {
        id: id.into(),
        action: action.into(),
        value,
    });
}

pub fn validate(value: &Value) -> Result<(), String> {
    validate_table(value, false)
}

pub fn validate_style(value: &Value, properties: &Value) -> Result<(), String> {
    let gold = properties["style"] == "gold";
    validate_table(value, gold)?;
    if !properties["two_line"].is_null()
        && (!gold || two_line(properties, value["columns"].as_array().unwrap()).is_none())
    {
        return Err("two_line needs three distinct gold column ids [left, right, below]".into());
    }
    Ok(())
}

fn two_line(properties: &Value, columns: &[Value]) -> Option<toolkit::datatable::TwoLine> {
    let [left, right, below] = properties["two_line"].as_array()?.as_slice() else {
        return None;
    };
    if columns.len() != 3 || left == right || left == below || right == below {
        return None;
    }
    let key = |id: &Value| {
        columns
            .iter()
            .position(|c| c["id"] == *id)
            .map(|i| COLUMN_KEYS[i])
    };
    Some(toolkit::datatable::TwoLine {
        left: key(left)?,
        right: key(right)?,
        below: key(below)?,
    })
}

fn validate_table(value: &Value, gold: bool) -> Result<(), String> {
    if text(value, "key").is_empty() {
        return Err("tree-table requires a container key".into());
    }
    let rows = value["rows"].as_array().ok_or("tree-table requires rows")?;
    let columns = value["columns"]
        .as_array()
        .filter(|c| !c.is_empty() && c.len() <= 16)
        .ok_or("tree-table requires 1..16 columns")?;
    let mut keys = BTreeSet::new();
    let state = native_table_state(&value["state"])?;
    let mut items = BTreeSet::new();
    for field in ["start_key", "anchor_key", "after_divider"] {
        if gold
            && value.get(field).is_some()
            && !value[field].is_null()
            && !value[field].is_string()
        {
            return Err(format!("table {field} must be text"));
        }
    }
    if gold && !value["near_end"].is_null() && !value["near_end"].is_boolean() {
        return Err("table near_end must be bool".into());
    }
    if !value["total"].is_null() && crate::widgets::whole(&value["total"]).is_none() {
        return Err("table total must be a whole number".into());
    }
    let mut column_keys = BTreeSet::new();
    for column in columns {
        if let Some(fixed) = column.get("fixed_samples")
            && (!fixed.is_boolean() || (fixed == true && (gold || !column["samples"].is_array())))
        {
            return Err("fixed_samples requires grid column samples".into());
        }
        if let Some(samples) = column.get("samples")
            && samples.as_array().is_none_or(|samples| {
                samples.len() > 64
                    || samples
                        .iter()
                        .any(|s| s.as_str().is_none_or(|s| s.len() > 4096))
            })
        {
            return Err("invalid column measurement samples".into());
        }
        if !column["fraction"].is_null()
            && column["fraction"]
                .as_f64()
                .is_none_or(|n| !n.is_finite() || n <= 0.0 || n > 1.0)
        {
            return Err("invalid column width fraction".into());
        }
        if text(column, "id").is_empty()
            || !column_keys.insert(text(column, "id"))
            || !column["label"].is_string()
        {
            return Err("invalid tree-table column".into());
        }
    }
    for row in rows {
        if text(row, "key").is_empty() || !keys.insert(text(row, "key")) {
            return Err("tree-table requires unique non-empty row keys".into());
        }
        if row.get("divider").is_some() || row.get("action").is_some() {
            let divider = row["divider"]
                .as_str()
                .is_some_and(|label| !label.is_empty() && label.len() <= 4096)
                && row.as_object().is_some_and(|row| row.len() == 2);
            let action = row["action"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id.len() <= 4096)
                && row["label"]
                    .as_str()
                    .is_some_and(|label| !label.is_empty() && label.len() <= 4096)
                && row.as_object().is_some_and(|row| row.len() == 3);
            if !gold || !(divider || action) {
                return Err("use an item with cells, or in a Gold table use {key, divider} or {key, action, label}".into());
            }
            continue;
        }
        items.insert(text(row, "key"));
        let cells = row["cells"]
            .as_array()
            .ok_or("tree-table row requires cells")?;
        crate::drag_paths::validate(row.get("drag_paths"))?;
        if cells.len() != columns.len()
            || cells
                .iter()
                .any(|c| c.as_str().is_none_or(|s| s.len() > 4096))
        {
            return Err("tree-table cell/column mismatch".into());
        }
        if row["depth"]
            .as_f64()
            .is_none_or(|d| !d.is_finite() || !(0.0..=256.0).contains(&d) || d.fract() != 0.0)
        {
            return Err("invalid tree-table depth".into());
        }
        if !row["branch"].is_boolean()
            || !row["selected"].is_boolean()
            || !row["focused"].is_boolean()
            || !row["expanded"].is_boolean()
        {
            return Err("tree-table flags must be bool".into());
        }
        if let Some(icon) = row["icon"].as_str()
            && crate::icons::Icon::from_name(icon).is_none()
        {
            return Err("unknown tree-table icon".into());
        }
    }
    if let Some(selected) = value.get("selected_keys") {
        let selected = selected
            .as_array()
            .ok_or("selected_keys must be an array")?;
        let mut seen = BTreeSet::new();
        for key in selected {
            let key = key.as_str().ok_or("selection key must be text")?;
            if !items.contains(key) || !seen.insert(key) {
                return Err("unknown or duplicate selection key".into());
            }
        }
    }
    if gold
        && (state
            .selection
            .iter()
            .any(|key| keys.contains(key.as_str()) && !items.contains(key.as_str()))
            || state
                .focus
                .and_then(|row| rows.get(row))
                .is_some_and(|row| row.get("divider").is_some()))
    {
        return Err("select item keys and focus an item or an action row".into());
    }
    if let Some(focused) = value.get("focused_key")
        && !focused.is_null()
        && focused.as_str().is_none_or(|key| {
            !keys.contains(key)
                || rows
                    .iter()
                    .any(|row| text(row, "key") == key && row.get("divider").is_some())
        })
    {
        return Err("unknown focus key".into());
    }
    Ok(())
}

/// Whether exactly one row in the list would be painted as selected (rows
/// scrolled out of view count too), with the same equality as `selected`, so
/// stale or filtered-out keys never count; it stops at the second match. The
/// caller runs it only for a focused selected row in the active table. When
/// every selected key is a string, a borrowed set makes each row O(1): a
/// string `Value` never equals a non-string one, so this is exactly
/// `selected`. Other keys fall back to `selected` row by row.
fn lone_selection(value: &Value, rows: &[Value]) -> bool {
    let keys = value.get("selected_keys").and_then(Value::as_array);
    let strings: Option<std::collections::HashSet<&str>> =
        keys.and_then(|keys| keys.iter().map(Value::as_str).collect());
    let matches = |row: &&Value| match &strings {
        Some(set) => row["key"].as_str().is_some_and(|key| set.contains(key)),
        None => selected(value, row),
    };
    rows.iter().filter(matches).take(2).count() == 1
}

/// Whether the keyboard focus ring is drawn on a row. Only the active table
/// shows it. A row that is the whole selection is already marked by its fill
/// (Mark, 2026-12-19: the ring there was overkill), but inside a multi-row
/// selection the ring is the only cue for the cursor row. Paint only: the row
/// still reports focus to accessibility.
fn focus_ring_shown(
    active: bool,
    focused: bool,
    is_selected: bool,
    lone: impl FnOnce() -> bool,
) -> bool {
    active && focused && !(is_selected && lone())
}

pub(crate) fn selected(value: &Value, row: &Value) -> bool {
    value
        .get("selected_keys")
        .map_or(row["selected"] == true, |keys| {
            keys.as_array()
                .is_some_and(|keys| keys.contains(&row["key"]))
        })
}

fn focused(value: &Value, row: &Value) -> bool {
    value
        .get("focused_key")
        .map_or(row["focused"] == true, |key| key == &row["key"])
}

pub fn validate_properties(properties: &Value) -> Result<(), String> {
    for key in ["height", "row_height", "name_min", "metadata_scale"] {
        if let Some(value) = properties.get(key)
            && value.as_f64().is_none_or(|v| {
                !v.is_finite()
                    || v < 0.0
                    || (["row_height", "metadata_scale"].contains(&key) && v == 0.0)
            })
        {
            return Err(format!("invalid tree-table {key}"));
        }
    }
    Ok(())
}

pub fn admit(
    value: &Value,
    properties: &Value,
    action: &str,
    payload: &Value,
) -> Result<(), String> {
    validate_style(value, properties)?;
    if ["ctrl", "shift"]
        .iter()
        .any(|key| payload.get(*key).is_some_and(|v| !v.is_boolean()))
    {
        return Err("selection modifiers must be bool".into());
    }
    let row = || {
        value["rows"]
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|r| r["key"] == payload["key"] && r.get("cells").is_some())
            })
            .ok_or("unknown row")
    };
    match action {
        "table" => match payload["event"].as_str() {
            Some("action")
                if properties["style"] == "gold"
                    && payload["id"].is_string()
                    && table_rows(value)
                        .iter()
                        .any(|row| row["action"] == payload["id"]) => {}
            Some("near-end") if properties["style"] == "gold" && value["near_end"] == true => {}
            Some("action" | "near-end") | None => return Err("invalid native table event".into()),
            Some(_) => {}
        },
        "select" | "activate" | "context" => {
            row()?;
        }
        "expand" => {
            if row()?["branch"] != true {
                return Err("row is not expandable".into());
            }
        }
        "sort" => {
            if !value["columns"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c["id"] == payload["column"]))
            {
                return Err("unknown column".into());
            }
        }
        "navigate" => {
            if ![
                "ArrowUp",
                "ArrowDown",
                "Home",
                "End",
                "ArrowLeft",
                "ArrowRight",
            ]
            .contains(&text(payload, "key"))
            {
                return Err("unknown navigation key".into());
            }
        }
        "drop" => {
            if !payload["source"].is_string()
                || !payload["destination"].is_string()
                || payload["keys"]
                    .as_array()
                    .is_none_or(|a| a.is_empty() || a.iter().any(|v| !v.is_string()))
            {
                return Err("invalid drop payload".into());
            }
        }
        "command" => {
            if payload["key"].is_string() {
                row()?;
            }
            if !value["context"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(value["background_context"].as_array().into_iter().flatten())
                .any(|c| c["id"] == payload["command"] && c["enabled"] == true)
            {
                return Err("disabled or unknown context command".into());
            }
        }
        "activate-pane" => {}
        _ => return Err("unsupported tree-table action".into()),
    }
    Ok(())
}

fn widths(ui: &Ui, id: &str, value: &Value, metadata_scale: f32) -> Vec<f32> {
    let columns = value["columns"].as_array().expect("validated columns");
    let rows = table_rows(value);
    let metrics = toolkit::collection::metrics(ui);
    let scale = toolkit::ui_scale::of(ui.ctx());
    let density = scale.density;
    let text_scale = scale.text_scale as f32;
    let body = toolkit::collection::font(ui, metrics.caption * metadata_scale);
    let small = toolkit::collection::font(ui, metrics.header);
    let generation = font_generation(ui);
    let fonts = [body.clone(), small.clone()];
    // Metadata cells are measured with every digit as the font's widest
    // digit, so a column keeps one width whatever dates or sizes a folder
    // holds and the columns beside it do not shift (Mark, 2026-12-20).
    let mut widest_digit: Option<char> = None;
    let mut widths = Vec::with_capacity(columns.len());
    for (i, column) in columns.iter().enumerate() {
        let key = MeasurementInputs {
            column,
            fonts: &fonts,
            generation,
            scale: ui.ctx().pixels_per_point(),
            density: Some(density),
            variants: 0,
        };
        let cache_id = Id::unique((ui.ctx().viewport_id(), id, i, "column-widths"));
        let label = text(column, "label");
        // The fixed header uses Small; row metadata uses the scaled Body font.
        let width = column_cache(ui, cache_id)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .update(
                key,
                std::iter::once(label),
                rows.iter()
                    .filter(|_| i != 0)
                    .map(|row| row["cells"][i].as_str().unwrap_or("")),
                |text, header| {
                    let font = if header { &small } else { &body };
                    let layout = |text: String| {
                        ui.painter()
                            .layout_no_wrap(text, font.clone(), ui.visuals().text_color())
                            .size()
                            .x
                    };
                    let text = if header {
                        text.to_owned()
                    } else {
                        let digit = *widest_digit.get_or_insert_with(|| {
                            ('0'..='9')
                                .max_by(|a, b| {
                                    layout(a.to_string()).total_cmp(&layout(b.to_string()))
                                })
                                .unwrap_or('0')
                        });
                        text.chars()
                            .map(|c| if c.is_ascii_digit() { digit } else { c })
                            .collect()
                    };
                    #[cfg(test)]
                    WIDTH_LAYOUTS.set(WIDTH_LAYOUTS.get() + 1);
                    layout(text)
                        + if header {
                            2.0 * metrics.pad + metrics.sort_icon + metrics.sort_gap
                        } else {
                            2.0 * metrics.pad
                        }
                },
            );
        widths.push(
            width
                .ceil()
                .max(number(column, "min_width", 40.0) * text_scale),
        );
    }
    widths
}

#[derive(Clone)]
struct DragRows {
    source: String,
    keys: Vec<String>,
    paths: Vec<String>,
    label: String,
}

/// What the rows being dragged offer other applications.
pub(crate) fn dragged_paths(ctx: &egui::Context) -> Option<Vec<String>> {
    egui::DragAndDrop::payload::<DragRows>(ctx).map(|rows| rows.paths.clone())
}

fn drag_rows<'a>(id: &str, row: &Value, items: impl Iterator<Item = &'a Value>) -> DragRows {
    let mut keys = Vec::new();
    let mut paths = Vec::new();
    let mut allowed = true;
    for item in items {
        keys.push(text_value(item, "key").to_owned());
        if let Some(list) = crate::drag_paths::of(item) {
            paths.extend(list);
        } else {
            allowed = false;
        }
    }
    DragRows {
        source: id.into(),
        keys,
        paths: if allowed { paths } else { Vec::new() },
        label: row["cells"][0].as_str().unwrap_or("").into(),
    }
}
fn drop_target(
    ui: &Ui,
    response: &egui::Response,
    destination: &str,
    id: &str,
    events: &mut Vec<Intent>,
) {
    if let Some(payload) = response.dnd_release_payload::<DragRows>() {
        {
            emit(
                events,
                id,
                "drop",
                json!({"source":payload.source,"keys":payload.keys,"destination":destination,"ctrl":ui.input(|i|i.modifiers.ctrl||i.modifiers.command),"shift":ui.input(|i|i.modifiers.shift)}),
            );
        }
    }
}
fn icon(ui: &Ui, name: &str, rect: Rect, colour: egui::Color32) {
    if let Some(icon) = crate::icons::Icon::from_name(name) {
        crate::icons::image_of(ui.ctx(), icon, rect.height(), colour).paint_at(ui, rect);
    }
}
fn context(
    ui: &mut Ui,
    response: &egui::Response,
    items: &Value,
    key: &Value,
    id: &str,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) {
    if !response.secondary_clicked() && !toolkit::menu::context_is_open(ui.ctx(), response.id) {
        return;
    }
    let entries = crate::native_menu::context_entries_with_enabled(items, None, |item| {
        item["enabled"] == true
    });
    let picked = toolkit::menu::context(ui, response, &entries);
    for (command, rect) in toolkit::menu::context_rows(ui.ctx(), response.id) {
        geometry.insert(format!("{id}.context.{command}"), rect);
    }
    if let Some(command) = picked {
        emit(events, id, "command", json!({"command":command,"key":key}));
    }
}

/// Identify list focus from the previous pass before drawing widgets that
/// turn Enter into a click. Headers and disclosure buttons stay out.
pub(crate) fn begin_shortcut_frame(ctx: &egui::Context) -> bool {
    let key = shortcut_focus_id(ctx);
    let focused = ctx.memory(|m| m.focused());
    ctx.data_mut(|d| {
        let ids = d.get_temp_mut_or_default::<Vec<Id>>(key);
        let list_focused = focused.is_some_and(|id| ids.contains(&id));
        ids.clear();
        list_focused
    })
}

fn shortcut_focus_id(ctx: &egui::Context) -> Id {
    Id::unique(("viu-tree-table-focus", ctx.viewport_id()))
}

pub(crate) fn draw(
    ui: &mut Ui,
    widget: &Widget,
    value: &Value,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) -> egui::Response {
    if widget.properties["style"] == "outline" && widget.properties["row_layout"] != "sides" {
        return draw_outline(ui, widget, value, geometry, events);
    }
    if widget.properties["style"] == "gold" {
        return draw_gold(ui, widget, value, events);
    }
    if widget.properties["style"] == "outline" {
        return draw_counted_outline(ui, widget, value, geometry, events);
    }
    if widget.properties["style"] == "sides" {
        return ui
            .scope(|ui| {
                let id = &widget.id;
                if value["busy"] == true {
                    ui.weak(value["loading"].as_str().unwrap_or("Loading…"));
                }
                let scroll = egui::ScrollArea::vertical()
                    .id_salt((id, "sides"))
                    .auto_shrink(false);
                toolkit::pane_scroll::show(ui, scroll, |ui| {
                    let rows = table_rows(value);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for row in rows {
                        let key = text(row, "key");
                        ui.push_id(key, |ui| {
                            let (response, _) =
                                paint_outline_row(ui, row, selected(value, row), OutlineRow::Sides);
                            geometry.insert(format!("{id}.key.{key}"), response.rect);
                            if response.clicked() {
                                emit(events, id, "select", json!({"key":key}));
                            }
                        });
                    }
                    if value["busy"] != true {
                        outline_empty(ui, value, rows.is_empty(), "No items");
                    }
                });
            })
            .response;
    }

    if widget.properties["style"] == "grid" {
        return draw_grid(ui, widget, value, geometry, events);
    }
    let id = &widget.id;
    let rows = table_rows(value);
    let columns = value["columns"].as_array().expect("validated columns");
    let metadata_scale = number(&widget.properties, "metadata_scale", 1.0);
    let mut measured = widths(ui, id, value, metadata_scale);
    let available = ui.available_width();
    // Keep the scroll bar's lane whether or not the rows overflow, so the
    // columns never jump left when a long folder opens (Mark, 2026-12-20).
    // A floating bar overlays the rows and allocates nothing.
    let content = (available - ui.spacing().scroll.allocated_width()).max(20.0);
    let name_min = number(&widget.properties, "name_min", 140.0);
    let mut visible = columns.len();
    while visible > 1 && measured[1..visible].iter().sum::<f32>() + name_min > content {
        visible -= 1;
    }
    measured[0] = (content - measured[1..visible].iter().sum::<f32>()).max(20.0);
    let compact =
        ui.ctx().content_rect().height() < number(&widget.properties, "compact_below_height", 0.0);
    let reserve = if !compact && widget.properties["reserve_bottom_style"] == "small" {
        ui.text_style_height(&TextStyle::Small)
            + number(&widget.properties, "reserve_bottom_padding", 0.0)
    } else {
        0.0
    };
    let height = number(
        &widget.properties,
        "height",
        ui.available_height() - reserve,
    )
    .max(32.0);
    use toolkit::collection;
    let metrics = collection::metrics(ui);
    let row_h = number(
        &widget.properties,
        "row_height",
        collection::height(ui, metrics),
    );
    let focus_key = shortcut_focus_id(ui.ctx());
    let mut focus_ids = ui.ctx().data_mut(|d| d.remove_temp::<Vec<Id>>(focus_key));
    let result=ui.allocate_ui(vec2(available,height),|ui| {
        ui.set_min_size(vec2(available,height));
        ui.spacing_mut().item_spacing.y = 0.0;
        let header_h=if compact {0.0} else {collection::height(ui, metrics)};
        if !compact {
        let (header,_)=ui.allocate_exact_size(vec2(available,header_h),Sense::hover());
        let mut x=header.left();
        for i in 0..visible {
            let column=&columns[i];
            let cell=Rect::from_min_size(pos2(x,header.top()),vec2(measured[i],header_h));x+=measured[i];
            let response=ui.interact(cell,Id::unique((ui.ctx().viewport_id(),id,"column",i)),Sense::click());
            response.widget_info(||egui::WidgetInfo::labeled(egui::Role::Button,true,text(column,"label")));
            geometry.insert(format!("{id}.column.{}",text(column,"id")),cell);
            let descending = (value["sort"] == column["id"]).then(|| value["ascending"] != true);
            collection::header(ui, &response, text(column,"label"), text(column,"align")=="right", descending, metrics);
            if response.clicked(){emit(events,id,"sort",json!({"column":column["id"]}));}
        }
        }
        let list_h=(height-header_h).max(row_h);
        let body=Rect::from_min_size(ui.cursor().min,vec2(available,list_h));
        let background=ui.interact(body,Id::unique((ui.ctx().viewport_id(),id,"background")),Sense::click());
        if let Some(ids) = &mut focus_ids { ids.push(background.id); }
        geometry.insert(format!("{id}.background"),body);
        if background.clicked(){background.request_focus();emit(events,id,"activate-pane",Value::Null);}
        context(ui,&background,&value["background_context"],&Value::Null,id,geometry,events);
        let active=value["active"]==true;
        // One table of a pair says so: its selection steps back.
        let inactive=value["active"]==false;
        egui::ScrollArea::vertical().id_salt((id,"rows")).auto_shrink([false,false]).max_height(list_h).show_rows(ui,row_h,rows.len(),|ui,range|{
            ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
                node.set_role(egui::accesskit::Role::Table);
                node.set_label(widget.properties["title"].as_str().unwrap_or(id));
                node.set_bounds(egui::accesskit::Rect {
                    x0: body.left() as f64, y0: body.top() as f64,
                    x1: body.right() as f64, y1: body.bottom() as f64,
                });
            });
            if rows[range.clone()].iter().any(|row|row["drag_paths"].is_array()) {
                crate::drag_paths::declare(ui.ctx());
            }
            for index in range {
                let row=&rows[index];
                let key=text(row,"key");
                let (rect,response)=ui.allocate_exact_size(vec2(ui.available_width().min(content),row_h),Sense::click_and_drag());
                if let Some(ids) = &mut focus_ids { ids.push(response.id); }
                geometry.insert(format!("{id}.row.{index}"),rect);
                geometry.insert(format!("{id}.key.{key}"),rect);
                response.widget_info(||egui::WidgetInfo::selected(egui::Role::Button,true,selected(value,row),row["cells"][0].as_str().unwrap_or("")));
                let is_selected=selected(value,row);
                let lit=is_selected&&!inactive;
                let colour=collection::row_ink(ui, lit, false);
                let secondary=collection::row_ink(ui, lit, true);
                let painter=ui.painter_at(rect);
                if is_selected&&inactive {
                    collection::row_surface_inactive(ui, rect);
                } else {
                    collection::row_surface(ui, rect, is_selected, response.hovered());
                }
                if row["branch"]==true && response.dnd_hover_payload::<DragRows>().is_some_and(|drag|drag.source!=*id) {
                    let ink = toolkit::chrome::Chrome::of(ui.ctx()).palette.menu_highlight_text;
                    painter.rect_stroke(rect.shrink(1.0),2.0,egui::Stroke::new(1.5,ink),egui::StrokeKind::Inside);
                }
                if focus_ring_shown(active,focused(value,row),is_selected,||lone_selection(value,rows)){
                    collection::row_focus(ui, rect);
                }
                let mut tx=rect.left()+metrics.pad+number(row,"depth",0.0)*metrics.icon;
                let chevron=Rect::from_center_size(pos2(tx+metrics.icon/2.0,rect.center().y),Vec2::splat(metrics.icon));
                let mut toggled=false;
                if row["branch"]==true {
                    let toggle=ui.interact(chevron,Id::unique((ui.ctx().viewport_id(),id,key,"expand")),Sense::click());
                    toggle.widget_info(||egui::WidgetInfo::labeled(egui::Role::Button,true,format!("{} {}",if row["expanded"]==true{"Collapse"}else{"Expand"},row["cells"][0].as_str().unwrap_or(""))));
                    geometry.insert(format!("{id}.expand.{index}"),chevron);
                    collection::disclosure(ui, chevron, row["expanded"] == true, secondary);
                    if toggle.clicked(){emit(events,id,"expand",json!({"key":key}));toggled=true;}
                }
                tx+=metrics.icon;
                let icon_rect=Rect::from_center_size(pos2(tx+metrics.icon/2.0,rect.center().y),Vec2::splat(metrics.icon));
                icon(ui,text(row,"icon"),icon_rect,secondary);
                tx+=metrics.icon+metrics.gap;
                for i in 0..visible {
                    // The scroll area's row may snap its available width.
                    // Anchor metadata to that final rect, as native panels do.
                    let right=rect.right()-measured[i+1..visible].iter().sum::<f32>();
                    let cx=if i==0 {rect.left()} else {right-measured[i]};
                    let cell=Rect::from_min_max(pos2(cx,rect.top()),pos2(right,rect.bottom()));
                    let font=if i == 0 { collection::body_font(ui) } else { collection::font(ui, metrics.caption * metadata_scale) };
                    let text=row["cells"][i].as_str().unwrap_or("");
                    if i==0 {
                        let width=(right-tx-metrics.pad).max(0.0);
                        let text=crate::elide::fit(ui,text,&font,width);
                        painter.with_clip_rect(cell.intersect(ui.clip_rect())).text(pos2(tx,rect.center().y),Align2::LEFT_CENTER,text,font,colour);
                    } else {
                        let right_align=text_value(&columns[i],"align")=="right";
                        painter.with_clip_rect(cell.intersect(ui.clip_rect())).text(pos2(if right_align{right-metrics.pad}else{cx+metrics.pad},rect.center().y),if right_align{Align2::RIGHT_CENTER}else{Align2::LEFT_CENTER},text,font,secondary);
                    }
                }
                let modifiers=ui.input(|i|i.modifiers);
                if !toggled&&response.clicked(){response.request_focus();emit(events,id,"select",json!({"key":key,"ctrl":modifiers.ctrl||modifiers.command,"shift":modifiers.shift}));}
                if !toggled&&response.double_clicked(){emit(events,id,"activate",json!({"key":key}));}
                if response.secondary_clicked(){emit(events,id,"context",json!({"key":key}));}
                if response.drag_started(){
                    let drag=if is_selected{drag_rows(id,row,rows.iter().filter(|r|selected(value,r)))}else{drag_rows(id,row,std::iter::once(row))};
                    response.dnd_set_drag_payload(drag);
                }
                if row["branch"]==true {drop_target(ui,&response,key,id,events);}
                context(ui,&response,&value["context"],&row["key"],id,geometry,events);
            }
        });
        if rows.is_empty() && value["busy"] != true {
            collection::empty(ui, body, value["empty"].as_str().unwrap_or("No items"), metrics);
        }
        drop_target(ui,&background,text(value,"key"),id,events);
    });
    if let Some(ids) = focus_ids {
        ui.ctx().data_mut(|d| d.insert_temp(focus_key, ids));
    }
    if let Some(payload) = egui::DragAndDrop::payload::<DragRows>(ui.ctx())
        && let Some(pos) = ui.ctx().pointer_hover_pos()
    {
        egui::Area::new(Id::unique((ui.ctx().viewport_id(), id, "drag-label")))
            .order(egui::Order::Tooltip)
            .fixed_pos(pos + vec2(12.0, 12.0))
            .interactable(false)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(&payload.label);
                });
            });
    }
    result.response
}

/// Where a cell's text goes. In a cell that is too narrow the padding yields
/// first, then the indent, and the room for one letter last.
fn cell_text(cell: Rect, pad: f32, indent: f32, letter: f32) -> Rect {
    let spare = (cell.width() - letter).max(0.0);
    let indent = indent.min(spare);
    let mut rect = cell.shrink2(vec2(pad.min((spare - indent) / 2.0), 0.0));
    rect.min.x += indent;
    rect
}

/// Resizable, striped native table. Column sizing and cell semantics are
/// supplied by Mix; this renderer has no resource or application knowledge.
fn draw_grid(
    ui: &mut Ui,
    widget: &Widget,
    value: &Value,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) -> egui::Response {
    use egui_extras::TableBuilder;
    use toolkit::collection;
    use toolkit::datatable::{self, Align, TableState, Width};
    let id = &widget.id;
    let metrics = collection::metrics(ui);
    let text_scale = toolkit::ui_scale::of(ui.ctx()).text_scale as f32;
    let rows = table_rows(value);
    let columns = value["columns"].as_array().expect("validated columns");
    let height = widget.properties["row_padding"].as_f64().map_or_else(
        || collection::height(ui, metrics),
        |padding| ui.text_style_height(&TextStyle::Body) + (padding as f32).clamp(0.0, 32.0),
    );
    ui.scope(|ui| {
        let read_only = widget.properties["read_only"] == true;
        let letter = TextStyle::Body.resolve(ui.style()).size;
        ui.spacing_mut().item_spacing.y = 0.0;
        if widget.properties["frame"] == "dock" {
            let scroll = &mut ui.spacing_mut().scroll;
            scroll.bar_outer_margin = 0.0;
            if scroll.floating {
                scroll.floating_allocated_width = scroll
                    .floating_allocated_width
                    .max(scroll.bar_width + scroll.bar_inner_margin);
            }
        }
        let palette = toolkit::chrome::Chrome::of(ui.ctx()).palette;
        ui.visuals_mut().selection.bg_fill = palette.menu_highlight;
        ui.visuals_mut().selection.stroke.color = palette.menu_highlight_text;
        let vscroll = widget.properties["vscroll"] != false;
        let gap = ui.spacing().item_spacing.x;
        let mut available = ui.available_width();
        if vscroll {
            available -= ui.spacing().scroll.allocated_width();
        }
        let available = available.max(1.0);
        let sizes = columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let min = number(column, "min_width", 50.0) * text_scale;
                // A closed vocabulary is independent of the current page.
                // Reserve it before sharing out the remaining width.
                let fixed = column["fixed_samples"] == true;
                let measured = sample_width(ui, id, column, if fixed { &[] } else { rows }, index)
                    .unwrap_or(0.0);
                let width = if fixed {
                    Width::Fixed(measured.ceil())
                } else if column["samples"].is_array() {
                    Width::Preferred {
                        initial: measured,
                        min,
                    }
                } else if column["remainder"] == true {
                    Width::Remainder { min }
                } else if let Some(fraction) = column["fraction"].as_f64() {
                    Width::Share {
                        share: (fraction as f32).max(measured / available),
                        min,
                    }
                } else {
                    Width::Resizable {
                        initial: (number(column, "width", 90.0) * text_scale).max(min),
                        min,
                    }
                };
                datatable::Column::new(COLUMN_KEYS[index], "")
                    .width(width)
                    .align(if column["align"] == "right" {
                        Align::End
                    } else {
                        Align::Start
                    })
            })
            .collect::<Vec<_>>();
        let state_id = ui.scope_id().with(egui::IdSalt::new(id));
        let saved_widths = state_id.with("dragged-widths");
        let mut state = TableState {
            widths: ui.data(|d| d.get_temp(saved_widths)).unwrap_or_default(),
            ..Default::default()
        };
        // The table normally compresses even fixed columns below their minimum
        // in a narrow pane. Fit the other columns in the space the words leave.
        let mut fitted = datatable::column_widths(&sizes, &state, available, gap);
        if sizes
            .iter()
            .zip(&fitted)
            .any(|(c, w)| matches!(c.width, Width::Fixed(size) if size > *w))
        {
            let mut room = available;
            let mut flexible = Vec::new();
            for column in &sizes {
                if let Width::Fixed(width) = column.width {
                    room -= width + gap;
                } else {
                    flexible.push(column.clone());
                }
            }
            if room > gap * flexible.len() as f32 {
                let mut widths = datatable::column_widths(&flexible, &state, room, gap).into_iter();
                for (column, width) in sizes.iter().zip(&mut fitted) {
                    *width = match column.width {
                        Width::Fixed(size) => size,
                        _ => widths.next().unwrap(),
                    };
                }
            }
        }
        let handles = (0..columns.len())
            .map(|index| {
                ui.ctx()
                    .read_response(state_id.with("resize_column").with(index))
            })
            .collect::<Vec<_>>();
        let held = handles.iter().flatten().any(|handle| {
            handle.is_pointer_button_down_on() || handle.drag_stopped() || handle.double_clicked()
        });
        let place = !held
            && !ui.is_sizing_pass()
            && ui.data_mut(|d| {
                let key = state_id.with("fitted-columns");
                let previous = d.get_temp::<Vec<f32>>(key);
                d.insert_temp(key, fitted.clone());
                previous.as_ref() != Some(&fitted)
            });
        let resizable = widget.properties["resizable"] != false;
        let header_height = collection::height(ui, metrics);
        let mut table = TableBuilder::new(ui)
            .id_salt(id)
            .auto_shrink([widget.properties["auto_shrink"] == true; 2])
            .vscroll(vscroll)
            .stick_to_bottom(widget.properties["stick_to_bottom"] == true)
            .striped(true)
            .resizable(resizable)
            .sense(if read_only {
                Sense::hover()
            } else {
                Sense::click()
            })
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
        for (column, width) in sizes.iter().zip(fitted) {
            table = table.column(datatable::fitted_column(
                column.width,
                width,
                resizable && !place && matches!(column.width, Width::Resizable { .. }),
            ));
        }
        table
            .header(header_height, |mut header| {
                for (i, column) in columns.iter().enumerate() {
                    header.col(|ui| {
                        let rect = ui.max_rect();
                        let sortable = !read_only && column["sortable"] != false;
                        let response = ui.interact(
                            rect,
                            ui.scope_id().with("header"),
                            if sortable {
                                Sense::click()
                            } else {
                                Sense::hover()
                            },
                        );
                        let label = text(column, "label");
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, sortable, label)
                        });
                        let response = if let Some(tip) = column["tooltip"].as_str() {
                            response.with_tooltip(tip)
                        } else {
                            response
                        };
                        let descending =
                            (value["sort"] == column["id"]).then(|| value["reverse"] != true);
                        collection::header(
                            ui,
                            &response,
                            label,
                            column["align"] == "right",
                            descending,
                            metrics,
                        );
                        geometry.insert(format!("{id}.column.{}", text(column, "id")), rect);
                        if sortable && response.clicked() {
                            emit(events, id, "sort", json!({"column":column["id"]}));
                        }
                    });
                }
            })
            .body(|body| {
                for (index, handle) in handles.iter().enumerate() {
                    if handle
                        .as_ref()
                        .is_some_and(|handle| handle.drag_stopped() || handle.double_clicked())
                    {
                        state
                            .widths
                            .insert(COLUMN_KEYS[index].into(), body.widths()[index]);
                    }
                }
                body.rows(height, rows.len(), |mut row| {
                    let data = &rows[row.index()];
                    let key = text(data, "key");
                    let selected = selected(value, data);
                    row.set_selected(selected);
                    for (i, column) in columns.iter().enumerate() {
                        let (_, response) = row.col(|ui| {
                            let indent = if i == 0 {
                                number(data, "depth", 0.0) * metrics.icon
                            } else if column["leading_gap"] == true {
                                metrics.gap
                            } else {
                                0.0
                            };
                            let rect = cell_text(ui.max_rect(), metrics.pad, indent, letter);
                            let weak = column["weak"] == true;
                            let ink = if !selected && data["tone"] == "danger" {
                                palette.danger
                            } else {
                                collection::row_ink(ui, selected, weak)
                            };
                            collection::label(
                                ui,
                                rect,
                                data["cells"][i].as_str().unwrap_or(""),
                                if weak {
                                    collection::font(ui, metrics.caption)
                                } else {
                                    collection::body_font(ui)
                                },
                                ink,
                                column["align"] == "right",
                            );
                            ui.allocate_space(ui.max_rect().size());
                        });
                        if let Some(tip) = data["tooltips"][i].as_str() {
                            response.with_tooltip(tip);
                        }
                    }
                    let response = row.response();
                    geometry.insert(format!("{id}.key.{key}"), response.rect);
                    if !read_only && response.clicked() {
                        emit(events, id, "select", json!({"key":key}));
                    }
                });
            });
        ui.data_mut(|d| d.insert_temp(saved_widths, state.widths));
    })
    .response
}
fn text_value<'a>(v: &'a Value, key: &str) -> &'a str {
    text(v, key)
}

// Fixed internal column keys keep toolkit's static catalogue contract without
// interning or leaking application-authored strings. Mix sees its original ids.
const COLUMN_KEYS: [&str; 16] = [
    "c0", "c1", "c2", "c3", "c4", "c5", "c6", "c7", "c8", "c9", "c10", "c11", "c12", "c13", "c14",
    "c15",
];
fn gold_markers(row: &Value, index: usize) -> impl Iterator<Item = crate::icons::Icon> + '_ {
    row["markers"][index]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|marker| marker.as_str().and_then(crate::icons::Icon::from_name))
}

fn gold_sample_width(
    ui: &Ui,
    id: &str,
    column: &Value,
    rows: &[Value],
    index: usize,
    density: toolkit::datatable::Density,
) -> f32 {
    use toolkit::{collection, datatable};
    let samples = column["samples"].as_array().into_iter().flatten();
    let metrics = datatable::metrics(ui, density);
    let fonts = [
        datatable::cell_font(ui, metrics, false, false),
        datatable::cell_font(ui, metrics, true, false),
        datatable::cell_font(ui, metrics, false, true),
        datatable::cell_font(ui, metrics, true, true),
        collection::font(ui, metrics.header),
    ];
    let cells = rows.iter().filter_map(|row| {
        let text = row["cells"][index].as_str()?;
        let weak = row["weak"] == true || row["weak_cells"][index] == true;
        let font = usize::from(weak) + 2 * usize::from(row["strong"] == true);
        Some((
            text,
            SampleStyle {
                font,
                markers: gold_markers(row, index).count(),
            },
        ))
    });
    let variants = cells
        .clone()
        .fold(0u8, |mask, (_, style)| mask | (1 << style.font))
        .max(1);
    let header = (
        text(column, "label"),
        SampleStyle {
            font: 4,
            markers: 0,
        },
    );
    let fixed =
        std::iter::once(header).chain((0..4).filter(|font| variants & (1 << font) != 0).flat_map(
            |font| {
                samples
                    .clone()
                    .filter_map(Value::as_str)
                    .map(move |text| (text, SampleStyle { font, markers: 0 }))
            },
        ));
    let key = MeasurementInputs {
        column,
        fonts: &fonts,
        generation: font_generation(ui),
        scale: ui.ctx().pixels_per_point(),
        density: Some(f64::from(metrics.body)),
        variants,
    };
    let measure = |text: &str, style: SampleStyle, _| {
        #[cfg(test)]
        SAMPLE_LAYOUTS.set(SAMPLE_LAYOUTS.get() + 1);
        let width = ui
            .painter()
            .layout_no_wrap(
                text.into(),
                fonts[style.font].clone(),
                ui.visuals().text_color(),
            )
            .size()
            .x;
        width
            + if style.font == 4 {
                collection::header_insets(metrics, column["sortable"] != false)
            } else {
                datatable::cell_insets(metrics, style.markers)
            }
    };
    #[cfg(test)]
    if UNCACHED_SAMPLES.get() {
        return fixed
            .chain(cells)
            .map(|(text, style)| measure(text, style, false))
            .fold(0.0, f32::max)
            .ceil();
    }
    let cache = column_cache(
        ui,
        Id::unique((ui.ctx().viewport_id(), id, index, "gold-sample-width")),
    );
    let width = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .update_styled(key, fixed, cells, measure);
    width.ceil()
}

fn draw_gold(
    ui: &mut Ui,
    widget: &Widget,
    value: &Value,
    events: &mut Vec<Intent>,
) -> egui::Response {
    gold_rows(ui, widget, value, events, None)
}

pub(crate) fn gold_rows(
    ui: &mut Ui,
    widget: &Widget,
    value: &Value,
    events: &mut Vec<Intent>,
    capture: Option<&crate::widget_rects::TableRows>,
) -> egui::Response {
    use toolkit::collection;
    use toolkit::datatable::{
        Align, Cell, Column, DataTable, Everything, Order, Pick, RowForm, RowStyle, Rows,
        SelectionMode, TableEvent, TableState, Total, Width,
    };
    struct Model<'a> {
        rows: &'a [Value],
        capture: Option<&'a crate::widget_rects::TableRows>,
        state: &'a TableState,
    }
    impl Rows for Model<'_> {
        fn custom(&self, ui: &mut Ui, row: usize, column: &str) -> bool {
            if let Some(capture) = self.capture {
                // Gold has no implicit expander. Only a branch marker that
                // paint_cell actually draws can be a disclosure.
                let data = &self.rows[row];
                let index = COLUMN_KEYS.iter().position(|key| *key == column).unwrap();
                let markers = (data["branch"] == true)
                    .then(|| data["markers"][index].as_array())
                    .flatten();
                capture.cell(
                    row,
                    ui.max_rect(),
                    ui.clip_rect(),
                    self.state.is_selected(text(data, "key")),
                    data["weak"] == true || data["weak_cells"][index] == true,
                    markers.map(Vec::as_slice).unwrap_or_default(),
                );
            }
            false
        }
        fn len(&self) -> usize {
            self.rows.len()
        }
        fn key(&self, row: usize) -> String {
            text(&self.rows[row], "key").into()
        }
        fn form(&self, row: usize) -> RowForm<'_> {
            let row = &self.rows[row];
            if let Some(label) = row["divider"].as_str() {
                RowForm::Divider(label)
            } else if let Some(id) = row["action"].as_str() {
                RowForm::Action {
                    id,
                    label: text(row, "label"),
                }
            } else {
                RowForm::Item
            }
        }
        fn cell(&self, row: usize, column: &str) -> Cell {
            let index = COLUMN_KEYS.iter().position(|key| *key == column).unwrap();
            let data = &self.rows[row];
            let mut cell = Cell::new(data["cells"][index].as_str().unwrap_or(""))
                .weak(data["weak_cells"][index] == true);
            for icon in gold_markers(data, index) {
                cell = cell.icon(icon);
            }
            cell
        }
        fn style(&self, row: usize) -> RowStyle {
            RowStyle {
                strong: self.rows[row]["strong"] == true,
                weak: self.rows[row]["weak"] == true,
            }
        }
    }
    let authored = value["columns"].as_array().unwrap();
    let mut state: TableState = native_table_state(&value["state"]).expect("validated table state");
    let metrics = toolkit::datatable::metrics(ui, state.density);
    let text_scale = toolkit::ui_scale::of(ui.ctx()).text_scale as f32;
    let visible = |column: &Value| !state.hidden.iter().any(|key| key == text(column, "id"));
    let visible_count = authored.iter().filter(|column| visible(column)).count();
    let layout = two_line(&widget.properties, authored);
    // A stacked table only lays out visible cells. No column samples or
    // headings are needed until the three columns return.
    let stacked = layout.is_some() && visible_count == 3 && toolkit::datatable::TwoLine::narrow(ui);
    let preferred = authored
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let minimum = number(column, "min_width", 40.0) * text_scale;
            let resizable = column["resizable"] == true;
            let fraction = column["fraction"].is_number();
            let flexible = fraction || column["remainder"] == true || resizable;
            let has_samples = column["samples"].is_array();
            let saved = (flexible || has_samples)
                .then(|| state.widths.get(text(column, "id")).copied())
                .flatten();
            let measured = if !stacked
                && saved.is_none()
                && (has_samples || fraction && column["align"] == "right")
            {
                gold_sample_width(
                    ui,
                    &widget.id,
                    column,
                    table_rows(value),
                    index,
                    state.density,
                )
            } else {
                0.0
            };
            let sampled = (has_samples && saved.is_none()).then_some(measured);
            let minimum = saved.map_or(minimum, |width| minimum.min(width));
            let header = if !stacked && (flexible || sampled.is_some()) && saved.is_none() {
                let sorted = state
                    .sort
                    .as_ref()
                    .is_some_and(|sort| sort.column == text(column, "id"));
                let header = minimum.max(collection::header_width(
                    ui,
                    text(column, "label"),
                    metrics,
                    sorted,
                ));
                // Keep automatic numeric shares readable before allocating the remainder.
                if has_samples {
                    header
                } else {
                    header.max(measured)
                }
            } else {
                minimum
            };
            let shown = visible(column) || visible_count == 0 && index == 0;
            (sampled, saved, minimum, header, shown)
        })
        .collect::<Vec<_>>();
    let budget = ui.available_width()
        - ui.spacing().item_spacing.x * visible_count.saturating_sub(1) as f32
        - ui.spacing().scroll.allocated_width();
    let (minimum_total, header_total, sample_total) = preferred
        .iter()
        .filter(|(_, _, _, _, shown)| *shown)
        .fold((0.0, 0.0, 0.0), |(min, head, full), entry| {
            let (sampled, _, minimum, header, _) = *entry;
            (
                min + minimum,
                head + header,
                full + sampled.unwrap_or(0.0).max(header),
            )
        });
    let header_space = header_total - minimum_total;
    let header_share = if header_space > 0.0 {
        ((budget - minimum_total) / header_space).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let sample_space = sample_total - header_total;
    let sample_share = if sample_space > 0.0 {
        ((budget - header_total) / sample_space).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let columns = authored
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let (sampled, saved, minimum, header, _) = preferred[index];
            let min = minimum + (header - minimum) * header_share;
            let width = if let Some(initial) =
                saved.filter(|_| column["samples"].is_array() || column["remainder"] == true)
            {
                Width::Resizable { initial, min }
            } else if let Some(width) = sampled {
                // Keep room for headings before spending surplus width on
                // longer cells, even when there are no rows on the page.
                Width::Preferred {
                    initial: min + (width - min).max(0.0) * sample_share,
                    min,
                }
            } else if column["remainder"] == true {
                Width::Remainder { min }
            } else if let Some(share) = column["fraction"].as_f64() {
                Width::Share {
                    share: share as f32,
                    min,
                }
            } else if column["resizable"] == true {
                Width::Resizable {
                    initial: number(column, "width", 90.0) * text_scale,
                    min,
                }
            } else {
                Width::Preferred {
                    initial: number(column, "width", 90.0) * text_scale,
                    min,
                }
            };
            let mut result = Column::new(COLUMN_KEYS[index], COLUMN_KEYS[index])
                .width(width)
                .align(if column["align"] == "right" {
                    Align::End
                } else {
                    Align::Start
                });
            if column["sortable"] != false {
                result = result.sortable(Order::Ascending);
            }
            result
        })
        .collect::<Vec<_>>();
    let external = |key: &str| {
        authored
            .iter()
            .position(|c| text(c, "id") == key)
            .map(|i| COLUMN_KEYS[i].to_owned())
    };
    if let Some(sort) = &mut state.sort {
        if let Some(key) = external(&sort.column) {
            sort.column = key;
        } else {
            state.sort = None;
        }
    }
    state.widths = state
        .widths
        .into_iter()
        .filter_map(|(k, v)| external(&k).map(|k| (k, v)))
        .collect();
    state.hidden = state
        .hidden
        .into_iter()
        .filter_map(|k| external(&k))
        .collect();
    let original = |key: &str| {
        COLUMN_KEYS
            .iter()
            .position(|k| *k == key)
            .map(|i| text(&authored[i], "id").to_owned())
            .unwrap_or_default()
    };
    let rows = Model {
        rows: table_rows(value),
        capture,
        state: &state,
    };
    let label = |key: &str| {
        COLUMN_KEYS
            .iter()
            .position(|column| *column == key)
            .and_then(|index| authored.get(index))
            .map(|column| text(column, "label"))
            .unwrap_or_default()
            .to_owned()
    };
    ui.scope(|ui| {
        if value["cancel_pending"] == true
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            emit(events, &widget.id, "table", json!({"event":"cancel"}));
        }
        let count = rows.rows.iter().filter(|row| row.get("cells").is_some()).count();
        let mut table=DataTable::new(&widget.id,&columns,&state).column_labels(&label).keeps_tab(true)
            .selection(if widget.properties["multi"]==false{SelectionMode::Single}else{SelectionMode::Multi})
            .total(Total::Known(crate::widgets::whole(&value["total"]).unwrap_or(count as u64)))
            .pager(widget.properties["pager"]!=false).empty_text(value["empty"].as_str().unwrap_or("No items"));
        table = table.viewport(text(value, "key"), value["start_key"].as_str(), value["near_end"] == true)
            .scroll_anchor(value["anchor_key"].as_str());
        if let Some(layout) = layout {
            table = table.two_line(layout);
        }
        if let Some(text) = value["after_divider"].as_str() {
            table = table.empty_tail(text);
        }
        if let Some(link)=value["select_everything"].as_str(){ table=table.select_everything(Everything{link:link.into(),done:value["everything_done"].as_str().map(Into::into)}); }
        if let Some(count) = crate::widgets::whole(&value["selected_count"]) { table = table.selected_count(Some(count)); }
        for event in table.show(ui,&rows) {
            let payload=match event {
                TableEvent::SortChanged(sort)=>json!({"event":"sort","sort":sort.map(|s|json!({"column":original(&s.column),"order":s.order}))}),
                TableEvent::PageChanged(page)=>json!({"event":"page","page":page}),
                TableEvent::PageSizeChanged(size)=>json!({"event":"page_size","size":size}),
                TableEvent::Selected{key,pick,..}=>json!({"event":"select","key":key,"toggle":pick==Pick::Toggle}),
                TableEvent::Activated{key,..}=>json!({"event":"activate","key":key}),
                TableEvent::ColumnResized{column,width}=>json!({"event":"width","column":original(&column),"width":width}),
                TableEvent::ColumnShown{column,visible}=>json!({"event":"visible","column":original(&column),"visible":visible}),
                TableEvent::DensityChanged(density)=>json!({"event":"density","density":density}),
                TableEvent::ContextMenu{key,..}=>json!({"event":"context","key":key}),
                TableEvent::DragStarted{keys}=>json!({"event":"drag","keys":keys}),
                TableEvent::SelectionChanged{keys,focus}=>json!({"event":"selection","keys":keys,"focus":focus}),
                TableEvent::SelectEverything=>json!({"event":"everything"}),
                TableEvent::Action{id}=>json!({"event":"action","id":id}),
                TableEvent::NearEnd=>json!({"event":"near-end"}),
            };
            emit(events,&widget.id,"table",payload);
        }
    }).response
}

/// A theme-native navigation outline. The caller owns hierarchy, expansion,
/// cursor and selection; this draws only the rows the caller supplies.
fn draw_outline(
    ui: &mut Ui,
    widget: &Widget,
    value: &Value,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) -> egui::Response {
    let id = &widget.id;
    if widget.properties["reveal_row"]
        .as_str()
        .is_some_and(|key| !key.is_empty())
    {
        let marker = Id::unique((ui.ctx().viewport_id(), id, "reveal-scroll"));
        let serial = widget.properties["reveal_serial"].clone();
        let changed = ui.ctx().data_mut(|data| {
            if data.get_temp::<Value>(marker).as_ref() == Some(&serial) {
                false
            } else {
                data.insert_temp(marker, serial);
                true
            }
        });
        if changed && let Some(name) = widget.properties["saved_scroll"].as_str() {
            toolkit::saved::widgets::forget_scroll(ui.ctx(), name);
        }
    }
    let area = egui::ScrollArea::vertical()
        .id_salt((id, "outline"))
        .auto_shrink([false, false]);
    let mut draw = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let rows = table_rows(value);
        for row in rows {
            let key = text(row, "key");
            ui.push_id(key, |ui| {
                let (response, toggle) =
                    paint_outline_row(ui, row, row["selected"] == true, OutlineRow::Tree);
                let response = response.with_tooltip(text(row, "tooltip"));
                geometry.insert(format!("{id}.row.{key}"), response.rect);
                geometry.insert(format!("{id}.key.{key}"), response.rect);
                if let Some(toggle) = toggle {
                    geometry.insert(format!("{id}.expand.{key}"), toggle.rect);
                    if toggle.clicked() {
                        emit(
                            events,
                            id,
                            "expand",
                            json!({"key":key,"open":row["expanded"]!=true}),
                        );
                    }
                }
                if response.clicked() {
                    emit(events, id, "select", json!({"key":key}));
                }
                if widget.properties["reveal_row"] == key {
                    let marker = ui.scope_id().with((id, "revealed"));
                    let serial = widget.properties["reveal_serial"].clone();
                    let changed = ui.ctx().data_mut(|d| {
                        if d.get_temp::<Value>(marker).as_ref() == Some(&serial) {
                            return false;
                        }
                        d.insert_temp(marker, serial);
                        true
                    });
                    if changed {
                        response.scroll_to_me(Some(egui::Align::Center));
                    }
                }
            });
        }
        outline_empty(ui, value, rows.is_empty(), "No items");
    };
    let rect = if let Some(name) = widget.properties["saved_scroll"].as_str() {
        toolkit::saved::widgets::scroll(
            ui,
            name,
            None,
            widget.properties["scroll_ready"] != false,
            area,
            &mut draw,
        )
        .inner_rect
    } else {
        toolkit::pane_scroll::show(ui, area, &mut draw).inner_rect
    };
    ui.interact(rect, ui.scope_id().with((id, "outline")), Sense::hover())
}

fn outline_empty(ui: &mut Ui, value: &Value, empty: bool, fallback: &str) {
    if empty && value["busy"] != true {
        let text = value["empty"].as_str().unwrap_or(fallback);
        let metrics = toolkit::collection::metrics(ui);
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), metrics.row), Sense::hover());
        toolkit::collection::empty(ui, rect, text, metrics);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutlineRow {
    Sides,
    Tree,
    Counted,
}

fn paint_outline_row(
    ui: &mut Ui,
    row: &Value,
    selected: bool,
    kind: OutlineRow,
) -> (egui::Response, Option<egui::Response>) {
    let counted = kind == OutlineRow::Counted;
    use toolkit::collection;
    let metrics = collection::metrics(ui);
    let sidebar = if counted {
        crate::settings_browser::sidebar_look(ui)
    } else {
        None
    };
    let height = collection::height(ui, metrics);
    let metrics = if sidebar.is_some() {
        collection::sidebar_metrics(ui)
    } else {
        metrics
    };
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    let label = row["cells"][0].as_str().unwrap_or("");
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, label)
    });
    let mut content = if sidebar.is_some() {
        collection::sidebar_content(rect, metrics)
    } else {
        rect.shrink2(vec2(metrics.pad, 0.0))
    };
    let indent = (metrics.icon * number(row, "depth", 0.)).min(content.width());
    content.min.x += indent;
    let slot = |x| {
        Rect::from_min_size(
            pos2(x, rect.center().y - metrics.icon / 2.0),
            Vec2::splat(metrics.icon),
        )
    };
    let toggle = (kind != OutlineRow::Sides && row["branch"] == true).then(|| {
        let disclosure = slot(content.left()).intersect(content);
        let toggle = ui.interact(disclosure, response.id.with("expand"), Sense::click());
        let name = if counted {
            "disclosure_label"
        } else {
            "toggle_label"
        };
        toggle.accessible_name(text(row, name))
    });
    let hovered = response.hovered() || toggle.as_ref().is_some_and(egui::Response::hovered);
    let (ink, secondary, icon_ink) = if let Some(look) = sidebar {
        crate::settings_browser::sidebar_row_inks(ui, rect, look, selected, hovered)
    } else {
        collection::row_surface(ui, rect, selected, hovered);
        let secondary = collection::row_ink(ui, selected, true);
        (
            collection::row_ink(ui, selected, false),
            secondary,
            secondary,
        )
    };
    if let Some(toggle) = &toggle {
        collection::disclosure(ui, toggle.rect, row["expanded"] == true, secondary);
    }
    if kind != OutlineRow::Sides {
        content.min.x = (content.left() + metrics.icon).min(content.right());
    }
    if let Some(glyph) = crate::icons::Icon::from_name(text(row, "icon")) {
        let icon_rect = slot(content.left()).intersect(content);
        let ink = if row["error"] == true && counted && (!selected || sidebar.is_some()) {
            ui.visuals().error_fg_color
        } else {
            icon_ink
        };
        crate::icons::image_of(ui.ctx(), glyph, metrics.icon, ink).paint_at(ui, icon_rect);
        content.min.x = (content.left() + metrics.icon + metrics.gap).min(content.right());
    }
    let muted = row["weak"] == true;
    let mut font = if muted {
        collection::font(ui, metrics.caption)
    } else {
        collection::body_font(ui)
    };
    let mono = row["mono"] == true;
    if mono {
        font.family = TextStyle::Monospace.resolve(ui.style()).family;
    }
    // A counted outline is a sidebar (mail folders): its place is semibold.
    if row["bold"] == true || row["strong"] == true || (counted && selected) {
        font = toolkit::fonts::bound_or(
            ui.ctx(),
            if mono {
                toolkit::fonts::mono_medium(font.size)
            } else {
                toolkit::fonts::medium(font.size)
            },
            font.family,
        );
    }
    let tail = match kind {
        OutlineRow::Counted => crate::widgets::whole(&row["count"])
            .filter(|n| *n > 0)
            .map(|n| n.to_string()),
        OutlineRow::Sides => row["cells"][1].as_str().map(str::to_owned),
        OutlineRow::Tree => None,
    };
    if let Some(count) = tail {
        let caption = collection::font(ui, metrics.caption);
        let width = ui
            .painter()
            .layout_no_wrap(count.clone(), caption.clone(), secondary)
            .size()
            .x;
        let mut tail = content;
        tail.min.x = (tail.right() - width).max(tail.left());
        collection::label(ui, tail, &count, caption, secondary, true);
        content.max.x = (tail.left() - metrics.gap).max(content.left());
    }
    let ink = if row["error"] == true && !counted && !selected {
        ui.visuals().error_fg_color
    } else if muted {
        secondary
    } else {
        ink
    };
    collection::label(ui, content, label, font, ink, false);
    if response.has_focus() || toggle.as_ref().is_some_and(egui::Response::has_focus) {
        collection::row_focus(ui, rect);
    }
    (response, toggle)
}

fn draw_counted_outline(
    ui: &mut Ui,
    widget: &Widget,
    value: &Value,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) -> egui::Response {
    let id = &widget.id;
    let rows = table_rows(value);
    let keyboard = widget.properties["keyboard"] == true;
    let focus_id = Id::unique(id);
    if keyboard {
        let area = ui.available_rect_before_wrap();
        let back = ui.interact(area, focus_id, Sense::focusable_noninteractive());
        if ui.input(|i| i.pointer.primary_pressed()) && ui.rect_contains_pointer(area) {
            back.request_focus();
        }
        if ui.memory(|m| m.has_focus(focus_id)) {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    focus_id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        ..Default::default()
                    },
                )
            });
            for key in [
                egui::Key::ArrowUp,
                egui::Key::ArrowDown,
                egui::Key::ArrowLeft,
                egui::Key::ArrowRight,
            ] {
                if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key)) {
                    emit(events, id, "navigate", json!({"key":format!("{key:?}")}));
                }
            }
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
                && let Some(row) = rows
                    .iter()
                    .find(|r| focused(value, r))
                    .or_else(|| rows.iter().find(|r| selected(value, r)))
                    .or(rows.first())
            {
                emit(events, id, "select", json!({"key":row["key"]}));
            }
        }
    }
    ui.scope(|ui| {
        let scroll = egui::ScrollArea::vertical()
            .id_salt((id, "outline"))
            .auto_shrink(false);
        toolkit::pane_scroll::show(ui, scroll, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for row in rows {
                let key = text(row, "key");
                ui.push_id(key, |ui| {
                    let (response, toggle) =
                        paint_outline_row(ui, row, selected(value, row), OutlineRow::Counted);
                    geometry.insert(format!("{id}.key.{key}"), response.rect);
                    if let Some(toggle) = toggle {
                        geometry.insert(format!("{id}.expand.{key}"), toggle.rect);
                        if toggle.clicked() {
                            if keyboard {
                                ui.memory_mut(|m| m.request_focus(focus_id));
                            }
                            emit(events, id, "expand", json!({"key":key}));
                        }
                    }
                    if response.clicked() {
                        if keyboard {
                            ui.memory_mut(|m| m.request_focus(focus_id));
                        }
                        emit(events, id, "select", json!({"key":key}));
                    }
                    if focused(value, row) && (!keyboard || ui.memory(|m| m.has_focus(focus_id))) {
                        toolkit::collection::row_focus(ui, response.rect);
                    }
                });
            }
            outline_empty(ui, value, rows.is_empty(), "No items");
        });
    })
    .response
}
