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
            (
                "mark_slot",
                style.mark + style.mark_gap + style.title_bar_margin,
            ),
            (
                "collapsed_dock",
                style.icon_button + 2.0 * style.dock_margin,
            ),
            ("status_height", style.status_bar),
            ("options_height", style.options_bar),
            ("tools_width", style.tool_bar),
            ("bar_inset", style.bars_bar_inset),
            // Fixed scene lengths keep the reviewed panel layout at every density.
            ("panel_card_inset", 16.0),
            ("panel_card_gap", 6.0),
            ("panel_section_gap", 10.0),
            ("panel_inline_gap", 8.0),
            ("panel_action_size", 28.0),
            ("panel_action_radius", 6.0),
            // Toast and notification panel card corners: one value so the
            // toast and the card it hands over to keep the same shape.
            ("notification_radius", 4.0),
            ("notification_line_height", 18.0),
            ("notification_summary_height", 20.0),
            // The toast starts at a whole logical surface coordinate. Use
            // that same rounding for the header above the Notes card so its
            // fractional height cannot shift the card's descendant rounding.
            ("notes_header_height", style.menu_row_height.round()),
            ("notes_pager_height", 30.0),
            ("notes_pager_label", 12.0),
            ("calendar_column_min", 38.0),
            ("calendar_week_height", 48.0),
        ] {
            values.insert(name.into(), value);
        }
        let mut lengths = Self(values);
        lengths.collections(design::collection::COMPACT, design::collection::COMPACT.row);
        lengths
    }

    pub fn collections(&mut self, metrics: design::collection::Metrics, height: f32) {
        for (name, value) in [
            ("collection_row", height),
            ("collection_padding", metrics.pad),
            ("collection_gap", metrics.gap),
            ("collection_radius", design::collection::ROW_RADIUS),
            ("collection_text", metrics.body),
            ("collection_caption", metrics.caption),
        ] {
            self.0.insert(name.into(), value.into());
        }
    }

    pub fn token(&self, value: &Value) -> Option<f64> {
        self.0
            .get(value.as_str()?.strip_prefix("design.")?)
            .copied()
    }

    fn value(
        &self,
        id: &str,
        port: &str,
        line: usize,
        value: &mut Value,
    ) -> Result<(), Diagnostic> {
        if !value.as_str().is_some_and(|s| s.starts_with("design.")) {
            return Ok(());
        }
        let number = self
            .token(value)
            .filter(|n| n.is_finite())
            .ok_or_else(|| Diagnostic {
                severity: Severity::Error,
                code: "length-token".into(),
                line,
                message: format!("unknown or nonnumeric length {value} on {id}.{port}"),
            })?;
        *value = json!(number);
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
                    !AUTHORED_TEXT_STEPS.contains(&name) && name != "notes_pager_label"
                })
        {
            node.ports.insert("__design_size".into(), json!(true));
        }
        for (port, value) in &mut node.ports {
            if scene::is_length_port(port) {
                self.value(id, port, node.line, value)?;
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
                        &["size"][..]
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

#[cfg(test)]
mod tests;
