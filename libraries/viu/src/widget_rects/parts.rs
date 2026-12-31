// SPDX-License-Identifier: MIT OR Apache-2.0
//! Read the shapes appended by one scene node, before the layer is drained.
//! Keep only geometry. In particular, never copy field or row text to the Bus.
use crate::widgets::{Widget, Widgets};
use egui::{Rect, Shape, Ui};
use serde_json::{Value, json};
use std::{cell::RefCell, collections::BTreeMap};

const LIMIT: usize = 128;

#[derive(Default)]
pub(crate) struct TableRows(RefCell<BTreeMap<usize, (Rect, bool)>>);

impl TableRows {
    pub fn cell(&self, index: usize, rect: Rect, clip: Rect, selected: bool) {
        if rect.intersect(clip).is_positive() {
            let mut rows = self.0.borrow_mut();
            if rows.len() <= LIMIT {
                let row = rows.entry(index).or_insert((Rect::NOTHING, selected));
                row.0 = row.0.union(rect);
            }
        }
    }
}

#[derive(Clone, Debug)]
struct Part {
    name: String,
    rect: Rect,
    text: Option<(Rect, f32)>,
    icon: Option<Rect>,
    selected: Option<bool>,
    row: bool,
}

impl Part {
    fn new(name: &str, rect: Rect) -> Self {
        Self {
            name: name.into(),
            rect,
            text: None,
            icon: None,
            selected: None,
            row: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Parts {
    items: Vec<Part>,
    rows: usize,
    pub zoom: f32,
}

impl Parts {
    pub fn captions(&mut self, ui: &Ui, geometry: &BTreeMap<String, Rect>) {
        // The toolkit strokes each glyph in a square centred on its hit target.
        let size = toolkit::chrome::Chrome::of(ui.ctx()).metrics.caption_glyph;
        for (key, &rect) in geometry {
            if let Some(name) = key.strip_prefix("window.caption.") {
                let mut part = Part::new(name, rect);
                part.icon = Some(Rect::from_center_size(
                    rect.center(),
                    egui::Vec2::splat(size),
                ));
                self.items.push(part);
            }
        }
    }

    pub fn append(&self, value: &mut Value) {
        let z = self.zoom;
        let rect = |r: Rect| json!({"x":r.left()*z,"y":r.top()*z,"w":r.width()*z,"h":r.height()*z});
        if matches!(value["kind"].as_str(), Some("tree-table" | "list")) {
            value["truncated"] = json!(self.rows > LIMIT);
        }
        if self.items.is_empty() {
            return;
        }
        value["parts"] = Value::Array(
            self.items
                .iter()
                .map(|p| {
                    let mut v = json!({"part":p.name,"rect":rect(p.rect)});
                    if let Some((r, size)) = p.text {
                        v["text_rect"] = rect(r);
                        v["text_size"] = json!(size * z);
                    }
                    if let Some(icon) = p.icon {
                        v["icon_rect"] = rect(icon);
                    }
                    if let Some(selected) = p.selected {
                        v["selected"] = json!(selected);
                    }
                    v
                })
                .collect(),
        );
    }
}

#[derive(Default)]
struct Paint {
    texts: Vec<(Rect, f32, Rect)>,
    icons: Vec<Rect>,
    bars: Vec<Rect>,
}

impl Paint {
    fn read(&mut self, shape: &Shape, clip: Rect) {
        match shape {
            Shape::Vec(shapes) => {
                for s in shapes {
                    self.read(s, clip);
                }
            }
            Shape::Text(t) => {
                let r = t.galley.rect.translate(t.pos.to_vec2());
                if r.intersect(clip).is_positive()
                    && let Some(s) = t.galley.job.sections.first()
                {
                    self.texts.push((r, s.format.font_id.size, clip));
                }
            }
            Shape::Rect(r) if r.brush.is_some() => self.icons.push(r.rect),
            Shape::Rect(r)
                if r.rect.width() >= 2.0
                    && r.rect.height() > 2.0 * r.rect.width()
                    && r.fill != egui::Color32::TRANSPARENT =>
            {
                self.bars.push(r.rect)
            }
            _ => {}
        }
    }

    fn fill(&self, part: &mut Part) {
        let contains = |r: Rect| part.rect.contains(r.center());
        if let Some(&(r, size, _)) = self
            .texts
            .iter()
            .find(|(r, _, clip)| contains(r.intersect(*clip)))
        {
            part.text = Some((r, size));
        }
        part.icon = self.icons.iter().copied().find(|r| contains(*r));
    }
}

#[derive(Default)]
pub(crate) struct Capture {
    start: usize,
    parts: Parts,
    kind: String,
    menu: Vec<String>,
    counted: bool,
    gold: bool,
}

impl Capture {
    pub fn start(ui: &Ui) -> Self {
        Self {
            start: ui
                .ctx()
                .graphics_mut(|g| g.entry(ui.layer_id()).next_idx().0),
            ..Self::default()
        }
    }

    pub fn add(&mut self, name: &str, rect: Rect, selected: Option<bool>) {
        let mut part = Part::new(name, rect);
        part.selected = selected;
        self.parts.items.push(part);
    }

    pub fn item(&mut self, item: &Value, rect: Rect) {
        self.add(
            item["id"].as_str().unwrap_or("button"),
            rect,
            item["checked"].as_bool(),
        );
    }

    pub fn row(&mut self, name: &str, rect: Rect, clip: Rect, selected: Option<bool>) -> bool {
        if !rect.intersect(clip).is_positive() {
            return false;
        }
        self.parts.rows += 1;
        if self.parts.rows > LIMIT {
            return false;
        }
        let mut row = Part::new(name, rect);
        row.row = true;
        row.selected = selected;
        self.parts.items.push(row);
        true
    }

    pub fn control(&mut self, ui: &Ui, widget: &Widget, model: &Value, widgets: &mut Widgets) {
        let id = &widget.id;
        let value = model["values"].get(id).unwrap_or(&widget.initial);
        let props = &widget.properties;
        let geometry = &widgets.geometry;
        self.kind.clone_from(&widget.kind);
        match widget.kind.as_str() {
            "button" | "field" | "label" => {
                if let Some(&r) = geometry.get(id) {
                    self.add(
                        props["role"].as_str().unwrap_or(&widget.kind),
                        r,
                        props["selected"].as_bool(),
                    );
                }
            }
            "command-bar" | "menubar" => {
                let menu = widget.kind == "menubar";
                let prefix = if menu { "menu" } else { "command" };
                let mut previous: Option<Rect> = None;
                let mut divider = false;
                for item in value.as_array().into_iter().flatten() {
                    if item["separator"] == true {
                        divider = true;
                        continue;
                    }
                    let name = item["id"].as_str().unwrap_or(prefix);
                    if let Some(&rect) = geometry.get(&format!("{id}.{prefix}.{name}")) {
                        if divider && let Some(before) = previous {
                            self.add(
                                "separator",
                                Rect::from_min_max(
                                    egui::pos2(before.right().min(rect.right()), rect.top()),
                                    egui::pos2(before.left().max(rect.left()), rect.bottom()),
                                ),
                                None,
                            );
                        }
                        divider = false;
                        previous = Some(rect);
                        self.item(item, rect);
                    } else if menu {
                        self.menu.push(name.to_owned());
                    }
                }
                if let Some(&r) = geometry.get(&format!("{id}.toggle")) {
                    self.add("toggle", r, None);
                }
            }
            "tabs" => {
                for name in props["choices"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if let Some(&rect) = geometry.get(&format!("{id}.{name}")) {
                        self.add(name, rect, Some(value == name));
                    }
                }
            }
            "tree-table" => {
                self.gold = props["style"] == "gold";
                self.counted = props["style"] == "outline" && props["row_layout"] == "sides";
                let rows = value["rows"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                if let Some(cells) = widgets.table_rows.take() {
                    for (index, (r, selected)) in cells.0.into_inner() {
                        let row = &rows[index];
                        self.row(
                            row["key"].as_str().unwrap_or("row"),
                            r,
                            ui.clip_rect(),
                            Some(selected),
                        );
                    }
                    return;
                }
                for col in value["columns"].as_array().into_iter().flatten() {
                    if let Some(name) = col["id"].as_str()
                        && let Some(&r) = geometry.get(&format!("{id}.column.{name}"))
                    {
                        self.add("header", r, None);
                    }
                }
                let clip = geometry
                    .get(&format!("{id}.background"))
                    .copied()
                    .unwrap_or(Rect::EVERYTHING)
                    .intersect(ui.clip_rect());
                for (index, row) in rows.iter().enumerate() {
                    let key = row["key"].as_str().unwrap_or("row");
                    if let Some(&r) = geometry.get(&format!("{id}.key.{key}")) {
                        let selected = if props["style"] == "outline" && !self.counted {
                            row["selected"] == true
                        } else {
                            crate::tree_table::selected(value, row)
                        };
                        if self.row(key, r, clip, Some(selected)) && row["branch"] == true {
                            let suffix = if props["style"] == "outline" {
                                key.into()
                            } else {
                                index.to_string()
                            };
                            if let Some(&r) = geometry.get(&format!("{id}.expand.{suffix}")) {
                                self.add("disclosure", r, None);
                            }
                        }
                        if self.parts.rows > LIMIT {
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub fn finish(mut self, ui: &Ui, rect: Rect, family: &str) -> Parts {
        if self.kind.is_empty() {
            self.kind = family.into();
        }
        let kind = self.kind.as_str();
        if self.parts.items.is_empty()
            && self.menu.is_empty()
            && !matches!(
                kind,
                "button" | "field" | "status-line" | "band" | "tree-table" | "list"
            )
        {
            return self.parts;
        }
        let mut paint = Paint::default();
        ui.ctx().graphics(|g| {
            if let Some(list) = g.get(ui.layer_id()) {
                for shape in list.all_entries().skip(self.start) {
                    paint.read(&shape.shape, shape.clip_rect);
                }
            }
        });
        paint
            .texts
            .sort_by(|a, b| a.0.left().total_cmp(&b.0.left()));
        let items = &mut self.parts.items;
        if matches!(kind, "button" | "field") && items.is_empty() {
            items.push(Part::new(kind, rect));
        }
        if self.gold {
            // DataTable paints header labels with painter_at(whole_cell).
            let top = self
                .parts
                .items
                .iter()
                .filter(|p| p.row)
                .map(|p| p.rect.top())
                .fold(f32::INFINITY, f32::min);
            for &(r, _, clip) in &paint.texts {
                if clip.top() < top && clip.contains(r.center()) && clip.height() < rect.height() {
                    self.parts.items.push(Part::new("header", clip));
                }
            }
        }
        let items = &mut self.parts.items;
        if kind == "menubar" && items.is_empty() {
            let metrics = toolkit::chrome::Chrome::of(ui.ctx()).metrics;
            for (name, (r, _, _)) in self.menu.iter().zip(&paint.texts) {
                let size = egui::vec2(
                    r.width() + 2.0 * metrics.menu_title_padding.x,
                    metrics.menu_title_height,
                );
                items.push(Part::new(name, Rect::from_center_size(r.center(), size)));
            }
            for &r in &paint.icons {
                items.push(Part::new("icon", r));
            }
        }
        if kind == "status-line" {
            for &(r, _, _) in &paint.texts {
                items.push(Part::new("field", r));
            }
            for &r in &paint.icons {
                items.push(Part::new("icon", r));
            }
        }
        let list = matches!(kind, "tree-table" | "list");
        let scroll = &ui.spacing().scroll;
        if list
            && let Some(&bar) = paint
                .bars
                .iter()
                .filter(|b| {
                    rect.contains(b.center())
                        && b.width() <= scroll.bar_width + 1.0
                        && b.width() >= scroll.floating_width.min(scroll.bar_width) - 1.0
                })
                .max_by(|a, b| a.height().total_cmp(&b.height()))
        {
            items.push(Part::new("scrollbar", bar));
        }
        let mut expanded = Vec::new();
        let action_header = kind == "section" && items.iter().any(|p| p.name == "menu");
        for mut p in std::mem::take(items) {
            if p.row {
                let row = p.rect;
                expanded.push(p);
                for &r in paint.icons.iter().filter(|r| row.contains(r.center())) {
                    let mut icon = Part::new("icon", r);
                    icon.icon = Some(r);
                    expanded.push(icon);
                }
                let texts = paint
                    .texts
                    .iter()
                    .filter(|(r, _, clip)| row.contains(r.intersect(*clip).center()))
                    .collect::<Vec<_>>();
                for (i, &&(r, size, _)) in texts.iter().enumerate() {
                    let name = if self.counted && texts.len() > 1 && i + 1 == texts.len() {
                        "count"
                    } else if i == 0 {
                        "label"
                    } else {
                        "cell"
                    };
                    let mut text = Part::new(name, r);
                    text.text = Some((r, size));
                    expanded.push(text);
                }
            } else {
                if !matches!(p.name.as_str(), "separator" | "content" | "scrollbar")
                    && !(action_header && p.name == "header")
                {
                    paint.fill(&mut p);
                }
                expanded.push(p);
            }
        }
        self.parts.items = expanded;
        self.parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captions_follow_the_painted_order_and_zoom() {
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        ctx.run_ui(Default::default(), |ui| {
            let area = Rect::from_min_size(egui::pos2(20., 5.), egui::vec2(120., 36.));
            for left in [true, false] {
                let (_, geometry) = crate::window_frame::caption_controls(ui, area, left, "window");
                let mut parts = Parts {
                    zoom: 1.5,
                    ..Default::default()
                };
                parts.captions(ui, &geometry);
                let mut value = json!({"kind":"band"});
                parts.append(&mut value);
                let items = value["parts"].as_array().unwrap();
                assert_eq!(items.len(), 3);
                let close = items.iter().find(|p| p["part"] == "close").unwrap();
                let x = if left { 30. } else { 150. };
                assert_eq!(close["rect"]["x"], x);
                let icon = &close["icon_rect"];
                let centre = icon["x"].as_f64().unwrap() + icon["w"].as_f64().unwrap() / 2.;
                assert!((centre - x - 30.).abs() < 0.001);
            }
        })
        .drop_without_applying_deltas();
    }
}
