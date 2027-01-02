// SPDX-License-Identifier: MIT OR Apache-2.0
//! Read the shapes appended by one scene node, before the layer is drained.
//! Keep only geometry. In particular, never copy field or row text to the Bus.
use crate::widgets::{Widget, Widgets};
use egui::{Rect, Shape, Ui};
use serde_json::{Value, json};
use std::{cell::RefCell, collections::BTreeMap};

const LIMIT: usize = 128;
const PART_LIMIT: usize = 1024;

#[derive(Clone, Copy, Debug)]
enum Disclosure {
    Toggle(Rect),
    // DataTable paints markers in model order, from the right of each cell.
    Marker(Rect, usize, usize),
}

struct TableRow {
    rect: Rect,
    selected: bool,
    disclosure: Option<Disclosure>,
    secondary_cells: Vec<Rect>,
}

#[derive(Default)]
pub(crate) struct TableRows(RefCell<BTreeMap<usize, TableRow>>);

impl TableRows {
    pub fn cell(
        &self,
        index: usize,
        rect: Rect,
        clip: Rect,
        selected: bool,
        secondary: bool,
        markers: &[Value],
    ) {
        if rect.intersect(clip).is_positive() {
            let mut rows = self.0.borrow_mut();
            if rows.len() > LIMIT && !rows.contains_key(&index) {
                return;
            }
            let row = rows.entry(index).or_insert(TableRow {
                rect: Rect::NOTHING,
                selected,
                disclosure: None,
                secondary_cells: Vec::new(),
            });
            row.rect = row.rect.union(rect);
            if secondary {
                row.secondary_cells.push(rect);
            }
            let icons = markers
                .iter()
                .filter_map(|v| crate::icons::Icon::from_name(v.as_str()?))
                .collect::<Vec<_>>();
            if let Some(n) = icons
                .iter()
                .position(|i| matches!(i.name(), "chevron-right" | "chevron-down"))
            {
                row.disclosure = Some(Disclosure::Marker(rect, n, icons.len()));
            }
        }
    }
}

#[derive(Clone, Debug)]
struct Part {
    name: String,
    rect: Rect,
    text: Option<(Rect, f32, Rect)>,
    icon: Option<Rect>,
    selected: Option<bool>,
    row: bool,
    disclosure: Option<Disclosure>,
    secondary: bool,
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
            disclosure: None,
            secondary: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Parts {
    items: Vec<Part>,
    rows: usize,
    gap_size: Option<&'static str>,
    bar_layout: Option<&'static str>,
    children: Vec<String>,
    row_align: Option<String>,
    row: bool,
    clickable: bool,
    scroll: Option<(Rect, f32, Vec<String>)>,
    pub zoom: f32,
}

impl Parts {
    pub fn captions(&mut self, ui: &Ui, geometry: &BTreeMap<String, Rect>) {
        // The toolkit strokes each glyph in a square centred on its hit target.
        let size = toolkit::chrome::Chrome::of(ui.ctx()).metrics.caption_glyph;
        let mut buttons = geometry.iter().collect::<Vec<_>>();
        buttons.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
        for (key, &rect) in buttons {
            if let Some(name) = key.strip_prefix("window.caption.")
                && rect.intersect(ui.clip_rect()).is_positive()
            {
                let mut part = Part::new(name, rect);
                let icon = Rect::from_center_size(rect.center(), egui::Vec2::splat(size));
                part.icon = icon.intersect(ui.clip_rect()).is_positive().then_some(icon);
                self.items.push(part);
            }
        }
    }

    pub fn append(&self, value: &mut Value, remaining: &mut usize) {
        let z = self.zoom;
        value["zoom"] = json!(z);
        let rect = |r: Rect| json!({"x":r.left()*z,"y":r.top()*z,"w":r.width()*z,"h":r.height()*z});
        let count = self.items.len().min(PART_LIMIT).min(*remaining);
        *remaining -= count;
        let truncated = count < self.items.len() || self.rows > LIMIT;
        if truncated || matches!(value["kind"].as_str(), Some("tree-table" | "list")) {
            value["truncated"] = json!(truncated);
        }
        if let Some(name) = self.gap_size {
            value["gap_size"] = json!(name);
        }
        if let Some(layout) = self.bar_layout {
            value["bar_layout"] = json!(layout);
        }
        if !self.children.is_empty() {
            value["children"] = json!(self.children);
            if self.row {
                value["row_children"] = json!(self.children);
            }
        }
        if let Some(align) = &self.row_align {
            value["row_align"] = json!(align);
        }
        if self.clickable {
            value["clickable"] = json!(true);
        }
        if let Some((viewport, offset, children)) = &self.scroll {
            value["scroll"] =
                json!({"viewport":rect(*viewport),"offset_y":offset*z,"children":children});
        }
        if count == 0 {
            return;
        }
        value["parts"] = Value::Array(
            self.items
                .iter()
                .take(count)
                .map(|p| {
                    let mut v = json!({"part":p.name,"rect":rect(p.rect)});
                    if let Some((r, size, clip)) = p.text {
                        v["text_rect"] = rect(r);
                        v["text_size"] = json!(size * z);
                        v["text_clip"] = rect(clip);
                    }
                    if let Some(icon) = p.icon {
                        v["icon_rect"] = rect(icon);
                    }
                    if let Some(selected) = p.selected {
                        v["selected"] = json!(selected);
                    }
                    if p.secondary {
                        v["secondary"] = json!(true);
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
            Shape::Rect(r) if !r.rect.intersect(clip).is_positive() => {}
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
        if let Some(&(r, size, clip)) = self
            .texts
            .iter()
            .find(|(r, _, clip)| contains(r.intersect(*clip)))
        {
            part.text = Some((r, size, clip));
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
    row_label: bool,
    sidebar_metadata: bool,
    secondary_cells: Vec<Rect>,
    secondary_columns: Vec<egui::Rangef>,
}

impl Capture {
    pub fn secondary_text(&mut self, rect: Rect) {
        self.secondary_cells.push(rect);
    }

    pub fn children<'a>(&mut self, children: impl Iterator<Item = &'a str>) {
        self.parts.children = children.take(PART_LIMIT).map(str::to_owned).collect();
    }

    pub fn row_layout(&mut self, align: Option<&str>, clickable: bool, label: bool) {
        self.parts.row = true;
        self.parts.row_align = align.map(str::to_owned);
        self.parts.clickable = clickable;
        self.row_label = clickable && label;
    }

    pub fn scroll<'a, R>(
        &mut self,
        ui: &Ui,
        shown: &egui::scroll_area::ScrollAreaOutput<R>,
        children: impl Iterator<Item = &'a str>,
    ) {
        self.parts.scroll = Some((
            shown.inner_rect,
            shown.state.clamped_offset().y,
            children.take(PART_LIMIT).map(str::to_owned).collect(),
        ));
        if let Some(bar) = toolkit::pane_scroll::vertical_track(ui, shown) {
            self.add("scrollbar", bar, None);
        }
    }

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
            "button" | "combo" | "field" | "label" | "checkbox" | "toggle" | "menu" | "dialog"
            | "number" | "multiline" | "link" | "collapse" => {
                if let Some(&r) = geometry.get(id) {
                    self.add(
                        props["role"].as_str().unwrap_or(&widget.kind),
                        r,
                        props["selected"].as_bool(),
                    );
                }
            }
            "toolbar" => {
                for item in props["items"].as_array().into_iter().flatten() {
                    if let Some(name) = item["id"].as_str()
                        && let Some(&rect) = geometry.get(&format!("{id}.{name}"))
                    {
                        self.add(name, rect, Some(value == name));
                    }
                }
            }
            "command-bar" | "menubar" => {
                let menu = widget.kind == "menubar";
                if !menu {
                    self.parts.bar_layout = Some(if props["vertical"] == true {
                        "vertical"
                    } else if props["hostable"] != false && props["style"] == "gold" {
                        "title"
                    } else if props["reverse"] == true {
                        "trailing"
                    } else {
                        "leading"
                    });
                }
                if !menu {
                    let title = props["style"] == "gold" && props["hostable"] != false;
                    self.parts.gap_size = Some(if props["vertical"] == true {
                        "space_xs"
                    } else if title {
                        "space_snug"
                    } else {
                        "space_md"
                    });
                }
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
                            let gap = if props["vertical"] == true {
                                Rect::from_min_max(
                                    egui::pos2(rect.left(), before.bottom()),
                                    egui::pos2(rect.right(), rect.top()),
                                )
                            } else {
                                Rect::from_min_max(
                                    egui::pos2(before.right().min(rect.right()), rect.top()),
                                    egui::pos2(before.left().max(rect.left()), rect.bottom()),
                                )
                            };
                            self.add("separator", gap, None);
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
            "radio" | "tabs" => {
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
                self.sidebar_metadata = !self.gold && props["style"] == "outline";
                let rows = value["rows"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                if let Some(cells) = widgets.table_rows.take() {
                    for (index, cell) in cells.0.into_inner() {
                        let row = &rows[index];
                        self.secondary_cells.extend(cell.secondary_cells);
                        if self.row(
                            row["key"].as_str().unwrap_or("row"),
                            cell.rect,
                            ui.clip_rect(),
                            Some(cell.selected),
                        ) {
                            self.parts.items.last_mut().unwrap().disclosure = cell.disclosure;
                        }
                    }
                    return;
                }
                for col in value["columns"].as_array().into_iter().flatten() {
                    if let Some(name) = col["id"].as_str()
                        && let Some(&r) = geometry.get(&format!("{id}.column.{name}"))
                    {
                        self.add("header", r, None);
                        if col["weak"] == true {
                            self.secondary_columns.push(r.x_range());
                        }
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
                        if !self.row(key, r, clip, Some(selected)) {
                            if self.parts.rows > LIMIT {
                                break;
                            }
                            continue;
                        }
                        self.parts.items.last_mut().unwrap().secondary =
                            self.sidebar_metadata && row["weak"] == true;
                        if row["branch"] == true {
                            let suffix = if props["style"] == "outline" {
                                key.into()
                            } else {
                                index.to_string()
                            };
                            if let Some(&r) = geometry.get(&format!("{id}.expand.{suffix}"))
                                && r.intersect(clip).is_positive()
                            {
                                self.parts.items.last_mut().unwrap().disclosure =
                                    Some(Disclosure::Toggle(r));
                            }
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
        if kind == "dock" {
            return self.parts;
        }
        let clip = ui.clip_rect().intersect(rect);
        if !clip.is_positive() {
            return self.parts;
        }
        if self.parts.items.is_empty()
            && self.menu.is_empty()
            && !self.row_label
            && !matches!(
                kind,
                "button" | "field" | "toggle" | "status-line" | "band" | "tree-table" | "list"
            )
        {
            return self.parts;
        }
        let mut paint = Paint::default();
        ui.ctx().graphics(|g| {
            if let Some(list) = g.get(ui.layer_id()) {
                for shape in list.all_entries().skip(self.start) {
                    paint.read(&shape.shape, shape.clip_rect.intersect(ui.clip_rect()));
                }
            }
        });
        paint
            .texts
            .sort_by(|a, b| a.0.left().total_cmp(&b.0.left()));
        let items = &mut self.parts.items;
        if (matches!(kind, "button" | "field" | "toggle") || self.row_label) && items.is_empty() {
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
            let mut headers = Vec::new();
            let header_height = toolkit::collection::height(ui, toolkit::collection::metrics(ui));
            for &(r, _, clip) in &paint.texts {
                if clip.bottom() <= top + 0.5
                    && clip.contains(r.center())
                    && clip.height() <= header_height + 0.5
                {
                    headers.push(Part::new("header", clip));
                }
            }
            self.parts.items.splice(..0, headers);
        }
        let items = &mut self.parts.items;
        if kind == "menubar" && items.is_empty() {
            let metrics = toolkit::chrome::Chrome::of(ui.ctx()).metrics;
            for (name, (r, _, _)) in self.menu.iter().zip(&paint.texts) {
                let size = toolkit::menu::title_size(r.size(), metrics);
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
        if action_header {
            self.parts.gap_size = Some("space_md");
        }
        for mut p in std::mem::take(items) {
            // A rail reports even the slots wholly outside its viewport, so
            // consumers can distinguish clipping from a missing command.
            if !p.rect.intersect(clip).is_positive()
                && self.parts.bar_layout != Some("vertical")
                && !(self.parts.scroll.is_some() && p.name == "scrollbar")
            {
                continue;
            }
            if p.row {
                let row = p.rect;
                let secondary = p.secondary;
                let disclosure = match p.disclosure {
                    Some(Disclosure::Toggle(r)) => Some(r),
                    Some(Disclosure::Marker(cell, index, count)) => {
                        let markers = paint.icons.iter().filter(|r| cell.contains(r.center()));
                        // Never reassign a clipped or unloaded marker's role.
                        (markers.clone().count() == count)
                            .then(|| markers.copied().nth(index))
                            .flatten()
                    }
                    None => None,
                };
                expanded.push(p);
                if let Some(r) = disclosure.filter(|r| r.intersect(clip).is_positive()) {
                    let mut toggle = Part::new("disclosure", r);
                    if self.gold {
                        toggle.icon = Some(r);
                    }
                    expanded.push(toggle);
                }
                for &r in paint.icons.iter().filter(|r| row.contains(r.center())) {
                    if disclosure == Some(r) {
                        continue;
                    }
                    let mut icon = Part::new("icon", r);
                    icon.icon = Some(r);
                    expanded.push(icon);
                }
                let texts = paint
                    .texts
                    .iter()
                    .filter(|(r, _, clip)| row.contains(r.intersect(*clip).center()))
                    .collect::<Vec<_>>();
                for (i, &&(r, size, clip)) in texts.iter().enumerate() {
                    let name = if self.counted && texts.len() > 1 && i + 1 == texts.len() {
                        "count"
                    } else if i == 0 {
                        "label"
                    } else {
                        "cell"
                    };
                    let mut text = Part::new(name, r);
                    text.text = Some((r, size, clip));
                    let centre = r.intersect(clip).center();
                    text.secondary = secondary
                        || (self.sidebar_metadata && i > 0)
                        || self
                            .secondary_cells
                            .iter()
                            .any(|cell| cell.contains(centre))
                        || self
                            .secondary_columns
                            .iter()
                            .any(|column| column.contains(centre.x));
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
    fn late_cells_still_extend_stored_rows() {
        let cells = TableRows::default();
        let first = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(60., 24.));
        for i in 0..LIMIT + 2 {
            cells.cell(i, first, Rect::EVERYTHING, false, false, &[]);
        }
        let last = first.translate(egui::vec2(60., 0.));
        cells.cell(0, last, Rect::EVERYTHING, false, false, &[]);
        let rows = cells.0.into_inner();
        assert_eq!(rows.len(), LIMIT + 1);
        assert_eq!(rows[&0].rect, first.union(last));
    }

    #[test]
    fn widget_and_reply_limits_mark_only_omitted_parts() {
        let parts = Parts {
            items: vec![Part::new("tab", Rect::ZERO); PART_LIMIT + 1],
            ..Default::default()
        };
        let mut remaining = PART_LIMIT + 3;
        for count in [PART_LIMIT, 3, 0] {
            let mut value = json!({"kind":"tabs"});
            parts.append(&mut value, &mut remaining);
            assert_eq!(value["parts"].as_array().map_or(0, Vec::len), count);
            assert_eq!(value["truncated"], true);
        }
    }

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
                let mut remaining = PART_LIMIT;
                parts.append(&mut value, &mut remaining);
                let items = value["parts"].as_array().unwrap();
                assert_eq!(items.len(), 3);
                let order = if left {
                    ["close", "minimize", "maximize"]
                } else {
                    ["minimize", "maximize", "close"]
                };
                let size = toolkit::chrome::Chrome::of(ui.ctx()).metrics.caption_glyph * 1.5;
                for (i, name) in order.iter().enumerate() {
                    let x = 30. + i as f32 * 60.;
                    let item = &items[i];
                    assert_eq!(item["part"], *name);
                    assert_eq!(item["rect"], json!({"x":x,"y":7.5,"w":60.0,"h":54.0}));
                    let icon = &item["icon_rect"];
                    assert_eq!(icon["w"], size);
                    assert_eq!(icon["h"], size);
                    assert_eq!(icon["x"], x + 30. - size / 2.);
                    assert_eq!(icon["y"], 34.5 - size / 2.);
                }
            }
        })
        .drop_without_applying_deltas();
    }
}
