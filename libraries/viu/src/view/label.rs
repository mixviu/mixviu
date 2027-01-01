// SPDX-License-Identifier: MIT OR Apache-2.0
//! Scene labels. Inline placement delegates wrapping and selection to egui.
//! Placed labels use the solver’s line boxes and bounded word wrapping.
use super::*;
use crate::flex::{
    self, Placed, TextStyle, TextStyles, flag,
    text::{LineMode, Text, plain, shape},
};
use egui::{Align, Align2, FontId, Painter, Rect, Ui, pos2};
use std::sync::Arc;

enum Probe {
    Width,
    Baseline,
    Paint(f32),
}

struct Label<'a> {
    node: &'a Node,
    size: f32,
    mode: Option<LineMode>,
    align: Align,
}

impl<'a> Label<'a> {
    fn new(node: &'a Node, size: f32) -> Self {
        let align = match text(node, "align") {
            "center" => Align::Center,
            "right" => Align::Max,
            _ => Align::Min,
        };
        Self {
            node,
            size,
            mode: LineMode::of(node),
            align,
        }
    }

    fn inline(ui: &Ui, node: &'a Node) -> Self {
        let scale = toolkit::ui_scale::of(ui.ctx()).text_scale as f32;
        Self::new(node, num(node, "size").unwrap_or(13.) * scale)
    }

    fn measure(&self, ui: &Ui, number: Option<&str>, probe: Probe) -> Arc<egui::Galley> {
        record_measurement_work();
        let runs = measurement_runs(self.node, matches!(probe, Probe::Baseline), number);
        self.layout(ui, &runs, Color32::WHITE, probe)
    }

    fn layout(&self, ui: &Ui, runs: &Value, ink: Color32, probe: Probe) -> Arc<egui::Galley> {
        let node = self.node;
        let bold = flag(node, "bold");
        let mono = flag(node, "mono");
        let mut job = if ["spans", "font", "mono_font"]
            .iter()
            .any(|key| node.ports.contains_key(*key))
        {
            crate::spans::job(
                ui,
                runs,
                self.size,
                mono,
                bold,
                ink,
                (
                    node.ports.get("font").and_then(Value::as_str),
                    num(node, "weight").unwrap_or(if bold { 700. } else { 400. }),
                    node.ports.get("mono_font").and_then(Value::as_str),
                ),
            )
        } else {
            let font = toolkit::fonts::bound(ui.ctx(), flex::font(self.size, mono, bold));
            plain(
                runs[0]["text"].as_str().unwrap_or_default(),
                font,
                ink,
                f32::INFINITY,
            )
        };
        for section in &mut job.sections {
            if !matches!(probe, Probe::Baseline) {
                section.format.extra_letter_spacing = num(node, "letter_spacing").unwrap_or(0.);
            }
            if !matches!(probe, Probe::Width) {
                section.format.line_height = line_height(node);
            }
        }
        if let Probe::Paint(width) = probe {
            job.halign = self.align;
            if self.mode.is_some() {
                job.wrap.max_width = width;
            }
            if self.mode == Some(LineMode::Elide) {
                job.wrap.max_rows = 1;
                job.wrap.break_anywhere = true;
                job.wrap.overflow_character = Some('…');
            }
        }
        shape(ui.ctx(), job)
    }

    fn paint(&self, ui: &mut Ui, ink: Color32, target: Target<'_>) {
        let wrap = matches!(self.mode, Some(LineMode::Wrap(_)));
        match target {
            Target::Inline { galley, width } => {
                // Label owns inline allocation, selection and the accessible name.
                let label = egui::Label::new(galley);
                let label = if wrap { label.wrap() } else { label.extend() };
                if flag(self.node, "fill") {
                    ui.add_sized(egui::vec2(width, 0.), label);
                } else {
                    ui.add(label);
                }
            }
            Target::Placed {
                painter,
                cache,
                item,
                rect,
                style,
            } => {
                let value = text(self.node, "text");
                let value = if item.fitted_size.is_some() {
                    flex::first_line(value)
                } else {
                    value
                };
                let font = flex::font(self.size, flag(self.node, "mono"), flag(self.node, "bold"));
                let width = rect.width();
                let lines = self.mode.map(|mode| {
                    cache.lines(&item.key, value, &font, width, mode, || match mode {
                        LineMode::Elide => vec![elide_end(ui, value, &font, width)],
                        LineMode::Wrap(limit) => {
                            flex::wrap_text(value, width, limit, &|s| line_width(ui, s, &font))
                        }
                    })
                });
                let x = match self.align {
                    Align::Center => rect.center().x,
                    Align::Max => rect.right(),
                    Align::Min => rect.left(),
                };
                let height =
                    wrap.then(|| line_height(self.node).unwrap_or_else(|| style.line(self.size)));
                let draw = |i: usize, line: &str| {
                    let y = if let Some(height) = height {
                        rect.top() + (i as f32 + 0.5) * height
                    } else {
                        rect.center().y
                    };
                    cache.draw(
                        painter,
                        pos2(x, y),
                        Align2([self.align, Align::Center]),
                        line,
                        font.clone(),
                        ink,
                    );
                };
                if let Some(lines) = lines {
                    for (i, line) in lines.iter().enumerate() {
                        draw(i, line);
                    }
                } else {
                    draw(0, value);
                }
            }
        }
    }
}

enum Target<'a> {
    Inline {
        galley: Arc<egui::Galley>,
        width: f32,
    },
    Placed {
        painter: &'a Painter,
        rect: Rect,
        cache: &'a Text,
        item: &'a Placed,
        style: TextStyle,
    },
}

pub(crate) fn line_height(node: &Node) -> Option<f32> {
    num(node, "line_height").map(|v| v.clamp(0.1, 4096.))
}

pub(super) fn inline(
    ui: &mut Ui,
    node: &Node,
    id: String,
    palette: u64,
    numbers: &mut crate::numbers::Numbers,
    painted: &mut PaintedGalleys,
) {
    let label = Label::inline(ui, node);
    let ink = node_colour(ui.ctx(), node).unwrap_or_else(|| {
        if flag(node, "bold") {
            ui.visuals().strong_text_color()
        } else {
            ui.visuals().text_color()
        }
    });
    let number = rendered_number(ui, node, numbers);
    let width = num(node, "max_width")
        .unwrap_or(ui.available_width())
        .min(ui.available_width())
        .max(0.);
    let key = natural_size_key(node).with((
        "paint",
        if label.mode.is_some() {
            width.to_bits()
        } else {
            0
        },
        palette,
        ui.pixels_per_point().to_bits(),
        font_state_key(ui),
        ink.to_array(),
        number.as_deref(),
    ));
    let galley = painted.get(&id, key).unwrap_or_else(|| {
        record_measurement_work();
        let plain = json!([{"text":number.as_deref().unwrap_or_else(||text(node,"text"))}]);
        let runs = node.ports.get("spans").unwrap_or(&plain);
        let galley = label.layout(ui, runs, ink, Probe::Paint(width));
        painted.put(id, key, galley.clone());
        galley
    });
    label.paint(ui, ink, Target::Inline { galley, width });
}

#[allow(clippy::too_many_arguments)]
pub fn paint_at(
    ui: &mut Ui,
    painter: &Painter,
    cache: &Text,
    node: &Node,
    item: &Placed,
    rect: Rect,
    styles: TextStyles,
    ink: Color32,
) {
    if item.fitted_size == Some(0.) {
        return;
    }
    let style = if flag(node, "mono") {
        styles.mono
    } else {
        styles.ui
    };
    let size = item.fitted_size.unwrap_or_else(|| style.node_size(node));
    let clipped = item.fitted_size.map(|_| painter.with_clip_rect(rect));
    let painter = clipped.as_ref().unwrap_or(painter);
    Label::new(node, size).paint(
        ui,
        ink,
        Target::Placed {
            painter,
            rect,
            cache,
            item,
            style,
        },
    );
}

fn line_width(ui: &Ui, value: &str, font: &FontId) -> f32 {
    shape(
        ui.ctx(),
        plain(value, font.clone(), Color32::WHITE, f32::INFINITY),
    )
    .size()
    .x
}

pub(super) fn rendered_number(
    ui: &egui::Ui,
    node: &Node,
    numbers: &mut crate::numbers::Numbers,
) -> Option<String> {
    node.ports.get("number").map(|spec| {
        // Use the stable, list-scoped identity, independent of the animation sample.
        let identity = node
            .ports
            .get("__measure_identity")
            .and_then(Value::as_u64)
            .unwrap_or(node as *const Node as usize as u64);
        numbers.text(
            ui,
            &identity.to_string(),
            spec,
            node.ports.get("motion") != Some(&Value::Bool(false)),
        )
    })
}

pub(super) fn text_baseline(
    ui: &egui::Ui,
    node: &Node,
    numbers: &mut crate::numbers::Numbers,
) -> f32 {
    let number = rendered_number(ui, node, numbers);
    let cache = natural_size_key(node).with((
        "baseline",
        number.as_deref(),
        ui.pixels_per_point().to_bits(),
        font_state_key(ui),
    ));
    if let Some(v) = measure_get::<f32>(ui, cache) {
        return v;
    }
    let g = Label::inline(ui, node).measure(ui, number.as_deref(), Probe::Baseline);
    let value = g
        .rows
        .first()
        .and_then(|r| r.glyphs.first().map(|glyph| r.pos.y + glyph.pos.y))
        .unwrap_or(0.);
    measure_put(ui, cache, value);
    value
}

fn measurement_runs(node: &Node, first_line: bool, number: Option<&str>) -> Value {
    let mut left = 4096;
    let mut out = Vec::new();
    if let Some(runs) = node.ports.get("spans").and_then(Value::as_array) {
        for run in runs.iter().take(64) {
            let source = run["text"].as_str().unwrap_or("");
            let text: String = source
                .chars()
                .take(left)
                .take_while(|c| !first_line || *c != '\n')
                .collect();
            left -= text.chars().count();
            let mut bounded = serde_json::Map::new();
            for key in ["bold", "mono", "role", "color", "highlight", "strike"] {
                if let Some(v) = run.get(key) {
                    bounded.insert(key.into(), v.clone());
                }
            }
            bounded.insert("text".into(), json!(text));
            out.push(Value::Object(bounded));
            if left == 0 || first_line && source.as_bytes().iter().take(4096).any(|c| *c == b'\n') {
                break;
            }
        }
    } else {
        let text: String = number
            .unwrap_or_else(|| text(node, "text"))
            .chars()
            .take(4096)
            .take_while(|c| !first_line || *c != '\n')
            .collect();
        out.push(json!({"text":text}));
    }
    Value::Array(out)
}
/// Keep the start of a line and end it with an ellipsis within its layout box.
pub fn elide_end(ui: &Ui, text: &str, font: &FontId, width: f32) -> String {
    let fits = |s: &str| line_width(ui, s, font) <= width;
    if fits(text) {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut keep = chars.len();
    while keep > 0 {
        keep -= 1;
        let candidate: String = chars[..keep].iter().chain(std::iter::once(&'…')).collect();
        if fits(&candidate) {
            return candidate;
        }
    }
    if fits("…") {
        "…".into()
    } else {
        String::new()
    }
}

pub(super) fn widths(ui: &Ui, node: &Node, number: Option<&str>) -> (f32, f32) {
    let galley = Label::inline(ui, node).measure(ui, number, Probe::Width);
    let natural = galley.size().x;
    let mut minimum = 0.0_f32;
    let mut start = None;
    let mut seen = 0;
    'rows: for row in &galley.rows {
        for glyph in &row.glyphs {
            seen += 1;
            if seen > 4096 {
                minimum = natural;
                break 'rows;
            }
            if glyph.chr.is_whitespace() {
                start = None;
            } else {
                let begin = *start.get_or_insert(glyph.pos.x);
                minimum = minimum.max(glyph.max_x() - begin);
            }
        }
        start = None;
    }
    (natural, minimum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_spans_keep_their_face_scale_and_accessible_row_name() {
        let source = r#"---
scene: 1
name: multilingual
citizen: test
---
```mix
root: {widget: row, on_click: "select", children: [label]}
label: {widget: text, text: "fallback", size: 14, font: "Noto Sans", spans: [{text: "Καλή "}, {text: "μέρα"}]}
```
"#;
        for text_scale in [1.5, 3.] {
            let mut view = SceneView::new(source).unwrap();
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
                text_scale,
                ..Default::default()
            });
            crate::appearance::install_theme(&ctx, &theme).unwrap();
            crate::fonts::install_with_font_directory(
                &ctx,
                400,
                600,
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../share/fonts")
                    .as_path(),
            );
            let mut measured = (0., 0.);
            let mut draw = || {
                ctx.run_ui(Default::default(), |ui| {
                    view.show(ui);
                    let label = &view.tree.nodes["label"];
                    measured = (
                        widths(ui, label, None).0,
                        text_baseline(ui, label, &mut view.numbers),
                    );
                })
            };
            draw().drop_without_applying_deltas();
            let output = draw();
            let painted = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.job.text == "Καλή μέρα" => {
                        Some(&t.galley)
                    }
                    _ => None,
                })
                .unwrap();
            let row = &painted.rows[0];
            assert_eq!(measured.0, painted.size().x);
            assert_eq!(measured.1, row.pos.y + row.glyphs[0].pos.y);
            let tree = output.platform_output.accesskit_update.as_ref().unwrap();
            assert!(
                tree.nodes
                    .iter()
                    .any(|(_, n)| n.label() == Some("Καλή μέρα")
                        && n.role() == egui::accesskit::Role::Button)
            );
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.job.text == "Καλή μέρα" && t.galley.job.sections.iter().all(|s|
                    s.format.font_id == FontId::new(14. * text_scale as f32,
                        toolkit::fonts::optional::family("Noto Sans", 400.)))))
            );
            output.drop_without_applying_deltas();
        }
    }
}
