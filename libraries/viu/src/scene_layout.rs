// SPDX-License-Identifier: MIT OR Apache-2.0
//! Request-scoped rectangle map shared by the app and furniture painters.
use crate::templates::{PreparedLists, rows, template_ids};
use egui::{Rect, emath::TSTransform};
use scene::ResolvedScene;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Geometry {
    // Nested keys encode identity, not the order their parents were drawn.
    paint_order: BTreeMap<String, usize>,
    parents: BTreeMap<String, (String, usize, crate::templates::ParentRow)>,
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
        let instances = self.rows.entry(list.into()).or_default();
        if cell && list.starts_with('@') && !self.paint_order.contains_key(list) {
            self.paint_order.insert(list.into(), self.paint_order.len());
        }
        let row = instances.entry(item.into()).or_default();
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
        self.parents.clear();
        let order = std::mem::take(&mut self.paint_order);
        self.rows.retain(|list, instances| {
            let Some(data) = lists.get(list) else {
                return false;
            };
            let Some(template) = data.owner(tree, lists) else {
                return false;
            };
            if let Some(parent) = &data.parent {
                let Some(&index) = order.get(list) else {
                    return false;
                };
                self.parents
                    .insert(list.clone(), (data.node.clone(), index, parent.clone()));
            }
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
        let mut lists = self.rows.iter().collect::<Vec<_>>();
        lists.sort_by_key(|(list, _)| self.parents.get(*list).map(|p| p.1));
        let mut rows = Map::new();
        for (list, instances) in lists {
            let parent = self.parents.get(list);
            let name = parent.map_or(list, |p| &p.0);
            let target = rows
                .entry(name.clone())
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .unwrap();
            let mut ordered: Vec<_> = instances.iter().collect();
            ordered.sort_unstable_by_key(|(_, row)| row.index);
            for (item, row) in ordered {
                let Some(bounds) = row.rect else { continue };
                let mut reply = json!({"item":item,"index":row.index,"rect":rect(bounds),"nodes":node_map(&row.nodes)});
                if let Some((_, _, parent)) = parent {
                    reply["ancestors"] = parent.path();
                }
                target.push(reply);
            }
        }
        (node_map(&self.nodes), rows)
    }
}

pub fn rect_json(rect: Rect) -> Value {
    json!({"x":rect.left(),"y":rect.top(),"width":rect.width(),"height":rect.height()})
}

#[cfg(test)]
#[test]
fn nested_readback_follows_paint_order_and_forgets_retired_parents() {
    let source = r#"---
scene: 1
name: parents
citizen: test
---
```mix
root: {widget:column, children:[z,a]}
z: {widget:list, row:group, rows:[ROWS]}
a: {widget:list, row:group, rows:[{id:last}]}
group: {widget:column, children:[actions]}
actions: {widget:list, rows:[{id:go}], row:tile}
tile: {widget:text, text:Go}
```
"#
    .replace(
        "ROWS",
        &(0..500)
            .map(|i| format!("{{id:r{i}}}"))
            .collect::<Vec<_>>()
            .join(","),
    );
    let tree = scene::resolve(&scene::parse(&source).unwrap()).unwrap();
    let lists = crate::templates::validate_templates(&tree).unwrap();
    let mut geometry = Geometry::default();
    for list in ["z", "a"] {
        for item in rows(&tree.nodes[list]) {
            let item = item["id"].as_str().unwrap();
            let inner = crate::templates::nested_key(list, item, "actions");
            geometry.row_node(
                &inner,
                "go",
                "tile",
                true,
                Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(10., 10.)),
            );
        }
    }
    geometry.complete(&tree, &lists);
    let (_, reply) = geometry.reply(TSTransform::IDENTITY, None);
    geometry.complete(&tree, &PreparedLists::new());
    let last = &reply["actions"][500]["ancestors"][0]["list"];
    assert_eq!(last, "a");
    assert!(geometry.parents.is_empty());
    assert!(geometry.paint_order.is_empty());
}

pub fn node_filter(args: &Value) -> Result<Option<BTreeSet<String>>, &'static str> {
    id_filter(args, "nodes")
}

const FILTER_LIMIT: usize = 1024;
const FILTER_LIMIT_ERROR: &str = "Layout filters accept at most 1024 IDs each";
/// Longest scene, output, node or list name a layout query accepts. The
/// refusal for a longer name is [`name_too_long`]. Real
/// names are short; the bound keeps a caller from making replies (and the
/// refusals that echo a name) arbitrarily large.
pub const NAME_LIMIT_BYTES: usize = 256;
const NAME_LIMIT_ERROR: &str = "Layout query names are at most 256 bytes each";

pub fn bad_layout_argument(message: &str) -> (u8, Value) {
    let mut body = json!({"error_code":"BAD_ARGUMENT","message":message});
    if message == FILTER_LIMIT_ERROR {
        body["hint"] = json!("Split the IDs into filters of at most 1024 entries.");
    } else if message == NAME_LIMIT_ERROR {
        body["hint"] =
            json!("Use the scene, node and list IDs the scene declares; they are short names.");
    }
    (10, body)
}

/// The refusal for a scene or output name over [`NAME_LIMIT_BYTES`].
pub fn name_too_long() -> (u8, Value) {
    bad_layout_argument(NAME_LIMIT_ERROR)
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
        Some(Value::Array(ids))
            if ids
                .iter()
                .filter_map(Value::as_str)
                .any(|id| id.len() > NAME_LIMIT_BYTES) =>
        {
            Err(NAME_LIMIT_ERROR)
        }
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

    #[test]
    fn layout_filter_ids_are_bounded_in_bytes() {
        for key in ["nodes", "lists"] {
            let mut args = json!({});
            args[key] = json!(["a".repeat(NAME_LIMIT_BYTES)]);
            assert_eq!(id_filter(&args, key).unwrap().unwrap().len(), 1);
            args[key] = json!(["a".repeat(NAME_LIMIT_BYTES + 1)]);
            let (rc, reply) = bad_layout_argument(id_filter(&args, key).unwrap_err());
            assert_eq!(rc, 10);
            assert_eq!(reply["error_code"], "BAD_ARGUMENT");
            assert!(reply["hint"].is_string());
        }
        let (rc, reply) = name_too_long();
        assert_eq!(
            (rc, reply["error_code"].as_str()),
            (10, Some("BAD_ARGUMENT"))
        );
        assert!(reply["hint"].is_string());
    }
}
