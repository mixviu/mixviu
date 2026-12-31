// SPDX-License-Identifier: MIT OR Apache-2.0
//! App inputs and caches for the shared preparation pass.
use super::*;
use crate::lengths::Lengths;
use crate::preparation::{Rows, TextScale, prepare};
use std::borrow::Cow;
use std::sync::Arc;

type Icons = BTreeMap<String, BTreeMap<u32, crate::icons::PreparedIcon>>;

#[derive(Clone, Copy, PartialEq)]
struct Inputs {
    style: design::ResolvedStyle,
    density: f64,
    scale: f64,
    icons: crate::icons::Style,
}

pub(super) struct Drawing {
    nodes: BTreeMap<String, Node>,
    lists: PreparedLists,
    icons: Icons,
}

fn icons<'a>(
    nodes: impl Iterator<Item = &'a Node>,
    lists: &'a PreparedLists,
    style: crate::icons::Style,
) -> Icons {
    let mut icons = Icons::new();
    let rows = lists
        .values()
        .flat_map(|list| list.instances.values())
        .flat_map(|nodes| nodes.values());
    for node in nodes.chain(rows) {
        let src = text(node, "src");
        if node.family == "image"
            && let Some(icon) = src
                .strip_prefix("icon:")
                .and_then(crate::icons::Icon::from_name)
        {
            let width = image_extent(node).x;
            icons
                .entry(src.to_owned())
                .or_default()
                .entry(width.to_bits())
                .or_insert_with(|| crate::icons::PreparedIcon::new(icon, width, style));
        }
    }
    icons
}

impl Drawing {
    pub(super) fn revision(
        tree: &ResolvedScene,
        families: Option<&BTreeSet<String>>,
        appearance: &Appearance,
    ) -> Result<(PreparedLists, Self), String> {
        let (lists, drawing) = Self::resolve(
            tree,
            Rows::Instantiate(tree),
            &appearance.lengths,
            appearance.inputs,
        )?;
        validate_controls(tree, &drawing.nodes, families)?;
        Ok((lists.into_owned(), drawing))
    }

    fn resolve<'a>(
        tree: &ResolvedScene,
        rows: Rows<'a>,
        lengths: &Lengths,
        inputs: Option<Inputs>,
    ) -> Result<(Cow<'a, PreparedLists>, Self), String> {
        // Keep the model (up to 8 MiB) and binding sources in the authored tree.
        let mut draft = ResolvedScene {
            name: tree.name.clone(),
            citizen: tree.citizen.clone(),
            key_focus: tree.key_focus,
            window: tree.window.clone(),
            subscribe: None,
            nodes: tree.nodes.clone(),
            templates: tree.templates.clone(),
            model: Value::Null,
            bindings: Default::default(),
        };
        let request = |scene: &ResolvedScene, lists: &PreparedLists| {
            inputs.map_or_else(Icons::new, |i| icons(scene.nodes.values(), lists, i.icons))
        };
        let prepared = prepare(&mut draft, rows, lengths, TextScale::App, request)
            .map_err(|error| crate::templates::template_error(tree, error).to_string())?;
        let drawing = Self {
            nodes: draft.nodes.into_iter().collect(),
            lists: prepared.lists,
            icons: prepared.images,
        };
        Ok((prepared.authored, drawing))
    }
}

pub(super) struct Appearance {
    inputs: Option<Inputs>,
    lengths: Lengths,
    icons: Icons,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            inputs: None,
            lengths: crate::lengths::defaults().clone(),
            icons: Icons::new(),
        }
    }
}

impl SceneView {
    pub(super) fn publish_drawing(&mut self, mut drawing: Drawing) {
        let mut alive = BTreeSet::new();
        let mut measure = |nodes: &mut BTreeMap<String, Node>, name: &str| {
            prepare_measurements(
                nodes,
                name,
                &self.tree.model,
                &mut self.measurement_hashes,
                &mut alive,
            );
        };
        measure(&mut drawing.nodes, &self.tree.name);
        for (list_id, list) in &mut drawing.lists {
            for (item_id, nodes) in &mut list.instances {
                measure(nodes, &format!("{}/{list_id}/{item_id}", self.tree.name));
            }
        }
        self.measurement_hashes.retain(|id, _| alive.contains(id));
        self.measurement_nodes = Some((
            self.revision,
            Arc::new(drawing.nodes),
            Arc::new(drawing.lists),
        ));
        self.appearance.icons = drawing.icons;
    }

    pub(super) fn sync_appearance(&mut self, ui: &egui::Ui) -> Result<(), String> {
        let scale = toolkit::ui_scale::of(ui.ctx());
        let inputs = Inputs {
            style: toolkit::chrome::Chrome::of(ui.ctx()).style,
            density: scale.density,
            scale: scale.text_scale,
            icons: crate::icons::style(ui.ctx()),
        };
        let previous = self.appearance.inputs;
        let (revision, nodes, lists) = self.measurement_nodes.as_ref().unwrap();
        if previous == Some(inputs) && *revision == self.revision {
            return Ok(());
        }
        let mut lengths = Lengths::new(&inputs.style);
        let collection = toolkit::collection::metrics(ui);
        lengths.collections(collection, toolkit::collection::height(ui, collection));
        if *revision != self.revision
            || lengths != self.appearance.lengths
            || previous.is_some_and(|p| p.scale != inputs.scale || p.density != inputs.density)
        {
            let rows = Rows::Checked(&self.lists);
            let (_, drawing) = Drawing::resolve(&self.tree, rows, &lengths, Some(inputs))?;
            self.publish_drawing(drawing);
        } else if previous.is_none_or(|p| p.icons != inputs.icons) {
            self.appearance.icons = icons(nodes.values(), lists, inputs.icons);
        }
        self.appearance.inputs = Some(inputs);
        self.appearance.lengths = lengths;
        Ok(())
    }

    pub(super) fn scene_icon(&self, node: &Node) -> Option<&crate::icons::PreparedIcon> {
        self.appearance
            .icons
            .get(text(node, "src"))?
            .get(&image_extent(node).x.to_bits())
    }
}
