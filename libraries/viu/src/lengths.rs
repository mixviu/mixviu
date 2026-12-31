// SPDX-License-Identifier: MIT OR Apache-2.0
//! Scene geometry resolves once, after expressions and before measurement,
//! layout and paint. Callers retain the authored tree and repeat this pass
//! when the resolved style changes. Values are logical pixels; this pass
//! neither applies modifiers nor scales numeric literals.

use design::{ResolvedStyle, StyleValueSource};
use scene::{Diagnostic, Node, ResolvedScene, Severity};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub struct Lengths(BTreeMap<String, f64>);

/// Shared scene text steps that resolve as logical points and scale like typed sizes.
const AUTHORED_TEXT_STEPS: &[&str] = &[
    "text_caption",
    "text_small",
    "text_label",
    "text_title",
    "text_subheading",
    "text_heading",
    "text_display",
];

impl Lengths {
    /// Supply the style AFTER geometry::apply (normally Theme::style()).
    pub fn new(style: &ResolvedStyle) -> Self {
        let mut values: BTreeMap<_, _> = style
            .values()
            .into_iter()
            .filter_map(|(k, v)| {
                if let StyleValueSource::Number(n) = v {
                    Some((k, n))
                } else {
                    None
                }
            })
            .collect();
        // Retain the old scene vocabulary where it names a composite metric
        // or an existing token by another name. No second spacing scale.
        for (name, value) in [
            ("mark_slot", style.mark + style.mark_gap + style.space_mid),
            ("collapsed_dock", style.control + 2.0 * style.space_md),
            ("status_height", style.pane_footer),
            ("options_height", style.pane_header),
            ("tools_width", style.tool_bar),
            ("bar_inset", style.space_md),
            // The toast starts at a whole logical surface coordinate. Use
            // that same rounding for the header above the Notes card so its
            // fractional height cannot shift the card's descendant rounding.
            ("notes_header_height", style.row.round()),
        ] {
            values.insert(name.into(), value);
        }
        Self(values)
    }

    pub fn token(&self, value: &Value) -> Option<f64> {
        self.0
            .get(design::size_names::canonical(
                value.as_str()?.strip_prefix("design.")?,
            ))
            .copied()
    }

    fn nearest(&self, name: &str) -> Option<&str> {
        self.0
            .keys()
            .min_by_key(|candidate| edit_distance(name, candidate))
            .map(String::as_str)
    }

    fn value(
        &self,
        id: &str,
        port: &str,
        line: usize,
        value: &mut Value,
    ) -> Result<(), Diagnostic> {
        let Some(name) = value.as_str().and_then(|s| s.strip_prefix("design.")) else {
            return Ok(());
        };
        let number = self.token(value).filter(|n| n.is_finite()).ok_or_else(|| {
            let hint = self
                .nearest(name)
                .map(|nearest| format!(" (nearest: design.{nearest})"))
                .unwrap_or_default();
            Diagnostic {
                severity: Severity::Error,
                code: "length-token".into(),
                line,
                message: format!("unknown or nonnumeric length {value} on {id}.{port}{hint}"),
            }
        })?;
        *value = json!(number);
        Ok(())
    }

    pub(crate) fn overlay(
        &self,
        id: &str,
        definition: &mut Value,
    ) -> Result<crate::widgets::Widget, String> {
        self.definition(id, 1, definition).map_err(|e| e.message)?;
        crate::widgets::Widget::decode(definition)
    }

    /// Resolve `design.*` tokens in the declared size keys of one control
    /// definition (`properties` and `initial`, plus nested structured tables).
    /// Non-size keys (labels, paths, mail subjects) are never modified.
    pub fn definition(
        &self,
        id: &str,
        line: usize,
        definition: &mut Value,
    ) -> Result<(), Diagnostic> {
        let Some(kind) = definition["kind"].as_str().map(str::to_owned) else {
            return Ok(());
        };
        let keys = crate::widgets::length_keys(&kind);
        if let Some(properties) = definition
            .get_mut("properties")
            .and_then(Value::as_object_mut)
        {
            if kind == "canvas"
                && let Some(shapes) = properties.get_mut("shapes").and_then(Value::as_array_mut)
            {
                for (i, shape) in shapes.iter_mut().enumerate() {
                    if shape["kind"] == "circle"
                        && let Some(v) = shape.get_mut("radius")
                    {
                        self.value(
                            id,
                            &format!("definition.properties.shapes[{i}].radius"),
                            line,
                            v,
                        )?;
                    }
                }
            }
            for key in keys.properties {
                if let Some(v) = properties.get_mut(*key) {
                    self.value(id, &format!("definition.properties.{key}"), line, v)?;
                }
            }
        }
        if let Some(initial) = definition.get_mut("initial") {
            if let Some(object) = initial.as_object_mut() {
                for key in keys.initial {
                    if let Some(v) = object.get_mut(*key) {
                        let whole_icon = kind == "icon" && *key == "size" && v.is_string();
                        self.value(id, &format!("definition.initial.{key}"), line, v)?;
                        if whole_icon && let Some(n) = v.as_f64() {
                            *v = json!(n.round());
                        }
                    }
                }
            }
            match kind.as_str() {
                "block-list" => {
                    for (i, block) in initial.as_array_mut().into_iter().flatten().enumerate() {
                        for key in ["space", "body_max_width"] {
                            if (key == "space" || block["kind"] == "collapse")
                                && let Some(v) = block.get_mut(key)
                            {
                                self.value(id, &format!("definition.initial[{i}].{key}"), line, v)?;
                            }
                        }
                    }
                }
                "cell-grid" => {
                    for (i, row) in initial.as_array_mut().into_iter().flatten().enumerate() {
                        for (j, cell) in row.as_array_mut().into_iter().flatten().enumerate() {
                            if cell.get("collapse").is_some()
                                && let Some(v) = cell.get_mut("max_width")
                            {
                                self.value(
                                    id,
                                    &format!("definition.initial[{i}][{j}].max_width"),
                                    line,
                                    v,
                                )?;
                            }
                        }
                    }
                }
                "widget-row" => {
                    for side in ["left", "right"] {
                        if let Some(items) = initial.get_mut(side).and_then(Value::as_array_mut) {
                            for (index, child) in items.iter_mut().enumerate() {
                                let child_id =
                                    child["id"].as_str().filter(|s| !s.is_empty()).map_or_else(
                                        || format!("{id}.definition.initial.{side}[{index}]"),
                                        |s| format!("{id}.{s}"),
                                    );
                                self.definition(&child_id, line, child)?;
                            }
                        }
                    }
                }
                "tree-table" => {
                    if let Some(columns) = initial.get_mut("columns") {
                        self.table_columns(id, "definition.initial.columns", line, columns)?;
                    }
                }
                "dashboard" => {
                    if let Some(blocks) = initial.get_mut("blocks") {
                        self.dashboard_blocks(id, "definition.initial.blocks", line, blocks, 0)?;
                    }
                }
                "settings-browser" => {
                    if let Some(sections) =
                        initial.get_mut("sections").and_then(Value::as_array_mut)
                    {
                        for (s, section) in sections.iter_mut().enumerate() {
                            if let Some(rows) =
                                section.get_mut("rows").and_then(Value::as_array_mut)
                            {
                                for (r, row) in rows.iter_mut().enumerate() {
                                    if row["kind"] == "choice"
                                        && row["presentation"] == "colour-grid"
                                    {
                                        for ptr in [
                                            "/chip/width",
                                            "/chip/height",
                                            "/item/padding",
                                            "/item/radius",
                                            "/item/height",
                                            "/item/outline_width",
                                            "/name/size",
                                            "/layout/gap",
                                            "/column/gap",
                                        ] {
                                            if let Some(v) =
                                                row.get_mut("grid").and_then(|g| g.pointer_mut(ptr))
                                            {
                                                self.value(id, &format!("definition.initial.sections[{s}].rows[{r}].grid{ptr}"), line, v)?;
                                            }
                                        }
                                    }
                                    let is_fragment = row["kind"] == "scene-fragment";
                                    if let Some(map) = row.as_object_mut() {
                                        if let Some(v) = map.get_mut("space_after") {
                                            self.value(
                                                id,
                                                &format!(
                                                    "definition.initial.sections[{s}].rows[{r}].space_after"
                                                ),
                                                line,
                                                v,
                                            )?;
                                        }
                                        if is_fragment && let Some(v) = map.get_mut("height") {
                                            self.value(
                                                id,
                                                &format!(
                                                    "definition.initial.sections[{s}].rows[{r}].height"
                                                ),
                                                line,
                                                v,
                                            )?;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                "composition" => {
                    if let Some(nodes) = initial.get_mut("nodes") {
                        self.composition_nodes(id, "definition.initial.nodes", line, nodes, 0)?;
                    } else {
                        self.composition_nodes(id, "definition.initial", line, initial, 0)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn table_columns(
        &self,
        id: &str,
        prefix: &str,
        line: usize,
        columns: &mut Value,
    ) -> Result<(), Diagnostic> {
        if let Some(list) = columns.as_array_mut() {
            for (index, column) in list.iter_mut().enumerate() {
                if let Some(map) = column.as_object_mut() {
                    for key in ["width", "min_width"] {
                        if let Some(v) = map.get_mut(key) {
                            self.value(id, &format!("{prefix}[{index}].{key}"), line, v)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn dashboard_blocks(
        &self,
        id: &str,
        prefix: &str,
        line: usize,
        blocks: &mut Value,
        depth: usize,
    ) -> Result<(), Diagnostic> {
        if depth > 8 {
            return Ok(());
        }
        let Some(list) = blocks.as_array_mut() else {
            return Ok(());
        };
        for (index, block) in list.iter_mut().enumerate() {
            let path = format!("{prefix}[{index}]");
            let kind = block["kind"].as_str().unwrap_or("").to_owned();
            if let Some(map) = block.as_object_mut() {
                for key in ["height", "size"] {
                    if let Some(v) = map.get_mut(key) {
                        self.value(id, &format!("{path}.{key}"), line, v)?;
                    }
                }
            }
            match kind.as_str() {
                "chart" => {
                    if let Some(v) = block.get_mut("chart").and_then(|c| c.get_mut("height")) {
                        self.value(id, &format!("{path}.chart.height"), line, v)?;
                    }
                }
                "table" => {
                    if let Some(cols) = block.get_mut("table").and_then(|t| t.get_mut("columns")) {
                        self.table_columns(id, &format!("{path}.table.columns"), line, cols)?;
                    }
                }
                "columns" => {
                    if let Some(nested) = block.get_mut("blocks") {
                        self.dashboard_blocks(
                            id,
                            &format!("{path}.blocks"),
                            line,
                            nested,
                            depth + 1,
                        )?;
                    }
                }
                "figures" | "sparklines" | "meters" | "chips" => {
                    if let Some(items) = block.get_mut("items").and_then(Value::as_array_mut) {
                        for (item_idx, item) in items.iter_mut().enumerate() {
                            if let Some(v) = item.get_mut("width") {
                                self.value(
                                    id,
                                    &format!("{path}.items[{item_idx}].width"),
                                    line,
                                    v,
                                )?;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn composition_nodes(
        &self,
        id: &str,
        prefix: &str,
        line: usize,
        nodes: &mut Value,
        depth: usize,
    ) -> Result<(), Diagnostic> {
        if depth > 16 {
            return Ok(());
        }
        let Some(list) = nodes.as_array_mut() else {
            return Ok(());
        };
        for (index, node) in list.iter_mut().enumerate() {
            let path = format!("{prefix}[{index}]");
            let kind = node["kind"].as_str().unwrap_or("").to_owned();
            if let Some(map) = node.as_object_mut() {
                let keys: &[&str] = match kind.as_str() {
                    "scroll" => &["max_height"],
                    "space" => &["height", "bottom"],
                    "plot" => &["height", "height_available_minus"],
                    _ => &[],
                };
                for &key in keys {
                    if let Some(v) = map.get_mut(key) {
                        self.value(id, &format!("{path}.{key}"), line, v)?;
                    }
                }
                if kind == "plot"
                    && let Some(series) = map.get_mut("series").and_then(Value::as_array_mut)
                {
                    for (i, item) in series.iter_mut().enumerate() {
                        if item["kind"] == "points"
                            && let Some(v) = item.get_mut("radius")
                        {
                            self.value(id, &format!("{path}.series[{i}].radius"), line, v)?;
                        }
                    }
                }
            }
            if let Some(cols) = node.get_mut("columns").and_then(Value::as_array_mut) {
                for (c, col) in cols.iter_mut().enumerate() {
                    self.composition_nodes(
                        id,
                        &format!("{path}.columns[{c}]"),
                        line,
                        col,
                        depth + 1,
                    )?;
                }
            }
            if let Some(children) = node.get_mut("children") {
                self.composition_nodes(id, &format!("{path}.children"), line, children, depth + 1)?;
            }
        }
        Ok(())
    }

    pub fn node(&self, id: &str, node: &mut Node) -> Result<(), Diagnostic> {
        if node.family == "text"
            && node
                .ports
                .get("size")
                .and_then(Value::as_str)
                // Scene text steps and the pager label scale like typed sizes.
                .and_then(|s| s.strip_prefix("design."))
                .is_some_and(|name| {
                    !AUTHORED_TEXT_STEPS.contains(&design::size_names::canonical(name))
                })
        {
            node.ports.insert("__design_size".into(), json!(true));
        }
        for (port, value) in &mut node.ports {
            if scene::is_length_port(port) {
                self.value(id, port, node.line, value)?;
            }
            if node.family == "text"
                && port == "fit"
                && let Some(fit) = value.as_object_mut()
            {
                for key in ["min", "max"] {
                    if let Some(v) = fit.get_mut(key) {
                        self.value(id, &format!("fit.{key}"), node.line, v)?;
                    }
                }
            }
            if port == "background_inset"
                && let Some(insets) = value.as_array_mut()
            {
                for (index, v) in insets.iter_mut().enumerate() {
                    self.value(id, &format!("background_inset[{index}]"), node.line, v)?;
                }
            }
            if node.family == "control" && port == "definition" {
                self.definition(id, node.line, value)?;
            }
            // Dock and title-band metrics are nested geometry, not arbitrary
            // application data such as a control definition or model.
            if matches!(port.as_str(), "placements" | "groups")
                && let Some(groups) = value.as_object_mut()
            {
                for (child, group) in groups {
                    if port == "placements" && group["size"] == "design.status_height" {
                        group["__status_height"] = json!(true);
                    }
                    for key in if port == "placements" {
                        &["size", "min_size"][..]
                    } else {
                        &["preferred", "minimum"][..]
                    } {
                        if let Some(v) = group.get_mut(*key) {
                            self.value(id, &format!("{port}.{child}.{key}"), node.line, v)?;
                        }
                    }
                }
            }
        }
        if let Some(error) = scene::validate_lengths(id, node).into_iter().next() {
            return Err(error);
        }
        Ok(())
    }

    pub fn scene(&self, tree: &mut ResolvedScene) -> Result<(), Diagnostic> {
        for (id, node) in &mut tree.nodes {
            self.node(id, node)?;
        }
        if let Some(window) = tree.window.as_mut() {
            self.window(window)?;
        }
        Ok(())
    }

    pub fn window(&self, window: &mut Value) -> Result<(), Diagnostic> {
        for key in ["w", "h"] {
            if let Some(value) = window.get_mut(key) {
                self.value("window", key, 1, value)?;
            }
        }
        Ok(())
    }
}

/// Ingress validation also covers token results in instantiated list rows.
/// Resolution at render time uses the live style instead of this default.
pub fn validate(tree: &ResolvedScene) -> Result<(), Diagnostic> {
    let lengths = defaults();
    for (id, node) in &tree.nodes {
        lengths.node(id, &mut node.clone())?;
    }
    if let Some(mut window) = tree.window.clone() {
        lengths.window(&mut window)?;
    }
    Ok(())
}

pub fn defaults() -> &'static Lengths {
    static LENGTHS: std::sync::OnceLock<Lengths> = std::sync::OnceLock::new();
    LENGTHS.get_or_init(|| Lengths::new(&toolkit::Theme::embedded().style()))
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests;
