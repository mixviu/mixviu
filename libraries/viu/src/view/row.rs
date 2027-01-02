// SPDX-License-Identifier: MIT OR Apache-2.0
//! Row and column surfaces. The host resolves roles in its installed palette.
use crate::{flex::number, templates::text};
use egui::{Color32, Painter, Rect, Stroke, vec2};
use scene::Node;
use serde_json::Value;

pub struct Colours {
    pub normal: Option<Color32>,
    pub hover: Option<Color32>,
    pub selected: bool,
}

impl Colours {
    pub fn read(node: &Node, lookup: impl Fn(&str) -> Option<Color32>) -> Self {
        let background = text(node, "background");
        Self {
            normal: lookup(background),
            hover: lookup(text(node, "hover")),
            selected: background == "panel.selected",
        }
    }

    /// The panel pairs selected ink with a contrasting hover surface. The
    /// inline host only replaces a background when a hover fill was authored.
    pub fn panel(node: &Node, lookup: impl Fn(&str) -> Option<Color32>) -> Self {
        let mut colours = Self::read(node, &lookup);
        colours.hover = colours.hover.or(colours.normal);
        if colours.normal == lookup("panel.selected") && colours.hover == lookup("panel.hover") {
            colours.hover = lookup("panel.selected-hover");
        }
        colours
    }
}

pub fn background_rect(node: &Node, mut rect: Rect) -> Rect {
    if let Some(values) = node
        .ports
        .get("background_inset")
        .and_then(Value::as_array)
        .filter(|v| v.len() == 4)
    {
        let side = |i: usize| values[i].as_f64().unwrap_or(0.).clamp(0., 1e6) as f32;
        rect.min += vec2(side(3), side(0));
        rect.max -= vec2(side(1), side(2));
        rect.max = rect.max.max(rect.min);
    }
    rect
}

pub fn outline(painter: &Painter, node: &Node, rect: Rect, radius: f32, colour: Color32) {
    toolkit::button::paint_outline(
        painter,
        rect,
        radius,
        number(node, "outline_offset").unwrap_or_default(),
        Stroke::new(number(node, "outline_width").unwrap_or(1.0), colour),
    );
}
