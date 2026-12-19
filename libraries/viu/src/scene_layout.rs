// SPDX-License-Identifier: MIT OR Apache-2.0
//! Request-scoped rectangle map shared by the app and furniture painters.
use crate::templates::{PreparedLists, rows, template_ids};
use egui::{Rect, emath::TSTransform};
use scene::ResolvedScene;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Geometry {
    nodes: BTreeMap<String, Option<Rect>>,
    rows: BTreeMap<String, BTreeMap<String, Row>>,
}

#[derive(Default)]
struct Row {
    rect: Option<Rect>,
    index: usize,
    nodes: BTreeMap<String, Option<Rect>>,
}

impl Geometry {
    pub fn node(&mut self, id: &str, rect: Rect) {
        if rect.is_finite() && !rect.is_negative() {
            self.nodes.insert(id.into(), Some(rect));
        }
    }

    pub fn row_node(&mut self, list: &str, item: &str, id: &str, cell: bool, rect: Rect) {
        if !rect.is_finite() || rect.is_negative() {
            return;
        }
        let row = self
            .rows
            .entry(list.into())
            .or_default()
            .entry(item.into())
            .or_default();
        if cell {
            row.rect = Some(rect);
        } else {
            row.nodes.insert(id.into(), Some(rect));
        }
    }

    /// Add hidden nodes and authored row indices while the painted scene is
    /// available. The resulting snapshot owns geometry only.
    pub fn complete(&mut self, tree: &ResolvedScene, lists: &PreparedLists) {
        let templates = template_ids(tree);
        self.nodes
            .retain(|id, _| tree.nodes.contains_key(id) && !templates.contains(id));
        for id in tree.nodes.keys().filter(|id| !templates.contains(*id)) {
            self.nodes.entry(id.clone()).or_default();
        }
        self.rows.retain(|list, instances| {
            let Some(template) = tree.nodes.get(list) else {
                return false;
            };
            let Some(data) = lists.get(list) else {
                return false;
            };
            let mut visible = BTreeMap::new();
            for (index, item) in rows(template).iter().enumerate() {
                let Some(item) = item["id"].as_str() else {
                    continue;
                };
                let Some(mut row) = instances.remove(item) else {
                    continue;
                };
                if !row.rect.is_some_and(|r| r.is_positive()) {
                    continue;
                }
                let Some(nodes) = data.instances.get(item) else {
                    continue;
                };
                for id in nodes.keys() {
                    row.nodes.entry(id.clone()).or_default();
                }
                row.index = index;
                visible.insert(item.to_owned(), row);
            }
            *instances = visible;
            true
        });
    }

    pub fn reply(
        &self,
        transform: TSTransform,
        filter: Option<&BTreeSet<String>>,
    ) -> (Map<String, Value>, Map<String, Value>) {
        let rect = |r| rect_json(transform.mul_rect(r));
        let node_map = |nodes: &BTreeMap<String, Option<Rect>>| {
            nodes
                .iter()
                .filter(|(id, _)| filter.is_none_or(|ids| ids.contains(*id)))
                .map(|(id, bounds)| {
                    let value = bounds.map_or_else(
                        || {
                            let mut value = rect(Rect::ZERO);
                            value["hidden"] = json!(true);
                            value
                        },
                        rect,
                    );
                    (id.clone(), value)
                })
                .collect::<Map<_, _>>()
        };
        let rows = self.rows.iter().map(|(list, instances)| {
            let mut ordered: Vec<_> = instances.iter().collect();
            ordered.sort_unstable_by_key(|(_, row)| row.index);
            let rows: Vec<_> = ordered.into_iter().filter_map(|(item, row)| {
                Some(json!({"item":item,"index":row.index,"rect":rect(row.rect?),"nodes":node_map(&row.nodes)}))
            }).collect();
            (list.clone(), json!(rows))
        }).collect();
        (node_map(&self.nodes), rows)
    }
}

pub fn rect_json(rect: Rect) -> Value {
    json!({"x":rect.left(),"y":rect.top(),"width":rect.width(),"height":rect.height()})
}

pub fn node_filter(args: &Value) -> Result<Option<BTreeSet<String>>, &'static str> {
    id_filter(args, "nodes")
}

const FILTER_LIMIT: usize = 1024;
const FILTER_LIMIT_ERROR: &str = "Layout filters accept at most 1024 IDs each";

pub fn bad_layout_argument(message: &str) -> (u8, Value) {
    let mut body = json!({"error_code":"BAD_ARGUMENT","message":message});
    if message == FILTER_LIMIT_ERROR {
        body["hint"] = json!("Split the IDs into filters of at most 1024 entries.");
    }
    (10, body)
}

pub fn layout_busy() -> (u8, Value) {
    (
        10,
        json!({"error_code":"BUSY","message":"Too many pending layout requests",
            "hint":"Wait for pending layout requests to finish before retrying."}),
    )
}

pub fn id_filter(args: &Value, key: &str) -> Result<Option<BTreeSet<String>>, &'static str> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Array(ids)) if ids.len() > FILTER_LIMIT => Err(FILTER_LIMIT_ERROR),
        Some(Value::Array(nodes)) if nodes.iter().all(Value::is_string) => Ok(Some(
            nodes
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        )),
        _ => Err(if key == "nodes" {
            "nodes must be an array of node IDs"
        } else {
            "lists must be an array of list IDs"
        }),
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    #[test]
    fn layout_filter_bounds_count_ids_before_deduplication() {
        for key in ["nodes", "lists"] {
            let mut args = json!({});
            args[key] = json!(vec!["same"; 1024]);
            assert_eq!(id_filter(&args, key).unwrap().unwrap().len(), 1);
            args[key].as_array_mut().unwrap().push(json!("same"));
            let (rc, reply) = bad_layout_argument(id_filter(&args, key).unwrap_err());
            assert_eq!(rc, 10);
            assert_eq!(reply["error_code"], "BAD_ARGUMENT");
            assert!(reply["hint"].is_string());
        }
    }
}
