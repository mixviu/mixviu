// SPDX-License-Identifier: MIT OR Apache-2.0
//! A list walks prepared instances in model order. The inline placer supplies
//! natural rectangles, flex supplies solved rectangles. Both register the
//! clipped target in layer coordinates before any readback transform.
use crate::flex::{SceneLayout, flag, number};
use crate::templates::{ListData, rows, text};
use egui::{Id, Rect, Response, Sense, Ui};
use scene::Node;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Flow {
    Vertical,
    Horizontal,
    Wrap,
}

#[derive(Clone, Copy)]
pub(crate) enum Viewport {
    Expanded,
    Inline { fill: bool, stick: bool },
    Panel,
}

pub(crate) struct Cells<'a> {
    pub template: &'a str,
    pub flow: Flow,
    pub viewport: Viewport,
    pub gap: f32,
    items: &'a [Value],
    data: &'a ListData,
}

impl<'a> Cells<'a> {
    pub fn new(node: &'a Node, data: &'a ListData, viewport: Viewport) -> Self {
        let flow = match text(node, "flow") {
            "horizontal" => Flow::Horizontal,
            "wrap" => Flow::Wrap,
            _ => Flow::Vertical,
        };
        Self {
            template: text(node, "row"),
            flow,
            viewport: if flow == Flow::Vertical && scrolls(node) {
                viewport
            } else {
                Viewport::Expanded
            },
            gap: number(node, "gap").unwrap_or_default(),
            items: rows(node),
            data,
        }
    }

    pub fn iter(
        &self,
    ) -> impl Iterator<Item = (&'a str, &'a Value, &'a BTreeMap<String, Node>)> + '_ {
        self.items.iter().filter_map(|item| {
            let id = item["id"].as_str()?;
            let nodes = self.data.instances.get(id)?;
            (!flag(nodes.get(self.template)?, "hidden")).then_some((id, item, nodes))
        })
    }
}

pub(crate) fn scrolls(node: &Node) -> bool {
    node.ports.get("scroll") != Some(&Value::Bool(false))
}

/// Solved surfaces own offsets. Inline ScrollAreas already supply translated
/// bounds and handle the wheel in egui, including saved positions.
pub fn scroll(
    layout: &SceneLayout,
    offsets: &mut BTreeMap<String, f32>,
    bounds: Rect,
    pointer: Option<egui::Pos2>,
    wheel: f32,
) {
    offsets.retain(|id, offset| {
        let Some(area) = layout.lists.get(id) else {
            return false;
        };
        *offset = offset.clamp(0., area.max_scroll());
        true
    });
    let Some(at) = pointer.filter(|_| wheel != 0.) else {
        return;
    };
    // Paint order puts the innermost overflowing viewport last.
    for item in layout.placed.iter().rev() {
        let id = item.scroll_id();
        let Some(area) = layout.lists.get(id).filter(|area| area.max_scroll() > 0.) else {
            continue;
        };
        let (rect, clip) = item.scrolled(layout, offsets, bounds);
        if (Cell { rect, clip }).visible().contains(at) {
            let offset = offsets.entry(id.to_owned()).or_default();
            *offset = (*offset - wheel).clamp(0., area.max_scroll());
            break;
        }
    }
}

#[derive(Clone, Copy)]
pub struct Cell {
    pub rect: Rect,
    pub clip: Rect,
}

impl Cell {
    /// Keep pointer and context hits without a dead keyboard stop.
    pub fn sense(owner: &Node) -> Sense {
        if owner.ports.contains_key("on_click") {
            Sense::click()
        } else {
            Sense::click() - Sense::focusable_noninteractive()
        }
    }

    pub fn id(ui: &Ui, scene: &str, list: &str, item: &str) -> Id {
        ui.make_persistent_id(("scene-cell", ui.ctx().viewport_id(), scene, list, item))
    }

    pub fn visible(self) -> Rect {
        self.rect.intersect(self.clip)
    }

    /// Reserve the parent before interactive descendants. Its final size
    /// becomes known only after the inline subtree has been laid out.
    pub(crate) fn reserve(ui: &mut Ui, id: Id, sense: Sense) -> Ui {
        let origin = ui.available_rect_before_wrap().min;
        ui.new_child(
            egui::UiBuilder::new()
                .scope_id(id)
                .max_rect(Rect::from_min_max(origin, origin))
                .sense(sense),
        )
    }

    pub fn interact(self, ui: &mut Ui, id: Id, reserved: Option<Ui>, sense: Sense) -> Response {
        if let Some(mut row) = reserved {
            row.expand_to_include_rect(self.rect);
            drop(row);
            ui.ctx().read_response(id).expect("list row hit area")
        } else {
            ui.interact(self.visible(), id, sense)
        }
    }
}

pub fn label(response: &Response, root: &Node, nodes: &BTreeMap<String, Node>) {
    response.widget_info(|| {
        let name = match root.family.as_str() {
            "text" => text(root, "text").to_owned(),
            "button" => text(root, "label").to_owned(),
            _ => crate::view::clickable_name(root, nodes, true),
        };
        egui::WidgetInfo::labeled(egui::Role::Button, response.enabled(), name)
    });
}
