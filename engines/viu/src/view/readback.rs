// SPDX-License-Identifier: MIT OR Apache-2.0
//! Furniture paint adapter for the shared scene rectangle map.
use super::flex::{Placed, Source};
use egui::{Rect, emath::TSTransform};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use viu::scene_layout::Geometry;

#[derive(Default)]
pub(crate) struct Readback {
    pub(super) geometry: Geometry,
    leaving: BTreeMap<String, Rect>,
    pub opacity: Option<f64>,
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
            .map(|(key, rect)| {
                (
                    key.clone(),
                    viu::scene_layout::rect_json(transform.mul_rect(*rect)),
                )
            })
            .collect()
    }

    pub(super) fn record(&mut self, item: &Placed, rect: Rect, clip: Rect, transform: TSTransform) {
        let rect = transform.mul_rect(viu::list_cells::Cell { rect, clip }.visible());
        match &item.source {
            Source::Tree => self.geometry.node(&item.id, rect),
            Source::Row { list, item: key } => {
                self.geometry.row_node(list, key, &item.id, item.cell, rect);
            }
        }
    }

    pub(crate) fn complete(&mut self, content: &super::Content) {
        self.geometry.complete(&content.tree, &content.lists);
    }

    pub(crate) fn reply(
        &self,
        transform: TSTransform,
        filter: Option<&BTreeSet<String>>,
    ) -> (Map<String, Value>, Map<String, Value>) {
        self.geometry.reply(transform, filter)
    }
}
