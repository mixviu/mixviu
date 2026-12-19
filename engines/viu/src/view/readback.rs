// SPDX-License-Identifier: MIT OR Apache-2.0
//! Geometry from the scene paint pass, in egui points until it leaves the host.
use super::{
    Content,
    flex::{Placed, Source},
};
use egui::{Rect, emath::TSTransform};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(crate) struct Readback {
    nodes: BTreeMap<String, Rect>,
    rows: BTreeMap<String, BTreeMap<String, Row>>,
    leaving: BTreeMap<String, Rect>,
    pub opacity: Option<f64>,
}

#[derive(Default)]
struct Row {
    rect: Option<Rect>,
    nodes: BTreeMap<String, Rect>,
}

impl Readback {
    pub(super) fn record_exit(&mut self, key: &str, rect: Rect, opacity: f64) {
        self.leaving.insert(key.to_owned(), rect);
        if key == "/root" && opacity != 1.0 {
            self.opacity = Some(opacity);
        }
    }

    pub(crate) fn exits(
        &self,
        transform: TSTransform,
        filter: Option<&BTreeSet<String>>,
    ) -> Map<String, Value> {
        self.leaving
            .iter()
            .filter(|(key, _)| {
                filter.is_none_or(|ids| key.rsplit('/').next().is_some_and(|id| ids.contains(id)))
            })
            .map(|(key, rect)| (key.clone(), rect_json(transform.mul_rect(*rect))))
            .collect()
    }

    pub(super) fn record(&mut self, item: &Placed, rect: Rect, clip: Rect, transform: TSTransform) {
        let rect = transform.mul_rect(rect.intersect(clip));
        if !rect.is_finite() || rect.is_negative() {
            return;
        }
        match &item.source {
            Source::Tree => {
                self.nodes.insert(item.id.clone(), rect);
            }
            Source::Row { list, item: key } => {
                let row = self
                    .rows
                    .entry(list.clone())
                    .or_default()
                    .entry(key.clone())
                    .or_default();
                if item.cell {
                    row.rect = Some(rect);
                } else {
                    row.nodes.insert(item.id.clone(), rect);
                }
            }
        }
    }

    pub(crate) fn reply(
        &self,
        content: &Content,
        transform: TSTransform,
        filter: Option<&BTreeSet<String>>,
    ) -> (Map<String, Value>, Map<String, Value>) {
        let wanted = |id: &String| filter.is_none_or(|ids| ids.contains(id));
        let rect = |r: Rect| rect_json(transform.mul_rect(r));
        let hidden = || {
            let mut value = rect(Rect::ZERO);
            value["hidden"] = json!(true);
            value
        };
        let templates = crate::templates::template_ids(&content.tree);
        let nodes = content
            .tree
            .nodes
            .keys()
            .filter(|id| wanted(id) && !templates.contains(*id))
            .map(|id| {
                (
                    id.clone(),
                    self.nodes.get(id).copied().map_or_else(hidden, rect),
                )
            })
            .collect();
        let rows =
            self.rows
                .iter()
                .map(|(list, instances)| {
                    let row_order = crate::templates::rows(&content.tree.nodes[list]);
                    let rows: Vec<_> = row_order.iter().enumerate().filter_map(|(index, item)| {
                let item = item["id"].as_str().unwrap_or_default();
                let row = instances.get(item)?;
                let box_rect = row.rect?;
                if !box_rect.is_positive() {
                    return None;
                }
                let nodes: Map<_, _> = content.lists[list].instances[item].keys()
                    .filter(|id| wanted(id))
                    .map(|id| (id.clone(), row.nodes.get(id).copied().map_or_else(hidden, rect)))
                    .collect();
                Some(json!({"item":item,"index":index,"rect":rect(box_rect),"nodes":nodes}))
            }).collect();
                    (list.clone(), json!(rows))
                })
                .collect();
        (nodes, rows)
    }
}

pub(crate) fn rect_json(rect: Rect) -> Value {
    json!({"x":rect.left(),"y":rect.top(),"width":rect.width(),"height":rect.height()})
}
