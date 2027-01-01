// SPDX-License-Identifier: MIT OR Apache-2.0
//! Scene layout, binding/template preparation and event adaptation. Control
//! leaves and legacy text/field/toggle use the shared widget dispatch.
mod preparation;
use crate::templates::{PreparedLists, children, rows, text};
use crate::widgets::{Intent, Widget, Widgets};
use egui::emath::GuiRounding;
use egui::{Color32, Sense, Vec2};
use scene::{Node, ResolvedScene};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Data held by native virtual controls is independent of authored scene text
/// and of legacy template row expansion. Refuse before changing live state.
pub const MAX_MODEL_BYTES: usize = 8 * 1024 * 1024;

/// One readable line for a refused model update: the first error's own
/// message (else the first warning's), cut to its first line, and how many
/// more diagnostics there were.
fn model_refused(diagnostics: &[scene::Diagnostic]) -> String {
    let Some(first) = diagnostics
        .iter()
        .find(|d| d.severity == scene::Severity::Error)
        .or_else(|| diagnostics.first())
    else {
        return "Display update refused".into();
    };
    let message = first
        .message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    match diagnostics.len() - 1 {
        0 => format!("Display update refused: {message}"),
        more => format!("Display update refused: {message} (and {more} more)"),
    }
}

fn model_dependency_changed(deps: &BTreeSet<String>, before: &Value, after: &Value) -> bool {
    deps.iter().any(|dep| {
        dep.strip_prefix("model.")
            .and_then(|path| path.split('.').next())
            .is_none_or(|key| before.get(key) != after.get(key))
    })
}

#[cfg(feature = "test-support")]
thread_local! { static PROFILE_APPLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(feature = "test-support")]
pub(crate) fn profile_apply(enabled: bool) {
    PROFILE_APPLY.set(enabled);
}

fn validate_model_budget(model: &Value) -> Result<usize, String> {
    if !model.is_object() {
        return Err("scene model must be an object".into());
    }
    let bytes = serde_json::to_vec(model).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_MODEL_BYTES {
        return Err("scene model exceeds 8 MiB data budget".into());
    }
    Ok(bytes.len())
}

#[derive(Clone, Debug)]
pub struct Event {
    pub command: String,
    pub body: Value,
}

type MeasurementNodes = (
    u64,
    std::sync::Arc<BTreeMap<String, Node>>,
    std::sync::Arc<PreparedLists>,
);

/// A part of a row, grid or column that clips its content at its own edges.
#[derive(Clone, Copy)]
struct Cell {
    ui: egui::Id,
    clip: egui::Rect,
    /// The clip around this cell and the cells it is in: the window's, a scroll
    /// area's or a pane's.
    outer: egui::Rect,
}

pub struct SceneView {
    motion: toolkit::scene_motion::SceneMotion,
    numbers: crate::numbers::Numbers,
    backdrops: crate::backdrop::Backdrops,
    scene_images: crate::image_view::Images,
    motion_parent: Option<String>,
    /// The layout cell being drawn.
    cell: Option<Cell>,
    painted: PaintedGalleys,
    frame_palette: u64,
    context_claimed: bool,
    collect_widget_rects: bool,
    collect_widget_parts: bool,
    layout: Option<crate::scene_layout::Geometry>,
    widget_rects: Vec<crate::widget_rects::WidgetRect>,
    frame: Option<Box<SceneView>>,
    regions: BTreeMap<String, egui::Rect>,
    stretch_heights: BTreeMap<String, HeightAssignment>,
    natural_heights: BTreeMap<String, f32>,
    measurement_hashes: BTreeMap<String, (Node, u64)>,
    measurement_nodes: Option<MeasurementNodes>,
    appearance: preparation::Appearance,
    tree: ResolvedScene,
    bindings: scene::bindings::BindingSet,
    model_bytes: usize,
    lists: PreparedLists,
    pub revision: u64,
    pub geometry: BTreeMap<String, egui::Rect>,
    widgets: Widgets,
    focus_error: Option<String>,
    shown_revision: Option<u64>,
    font_families: Option<BTreeSet<String>>,
    slots: BTreeMap<String, egui::Rect>,
    overlays: BTreeSet<String>,
    /// The diagnostics of the last refused model, so an identical repeat
    /// (a feed resending the same bad model) does not flood the log.
    last_refused: Option<Vec<scene::Diagnostic>>,
    #[cfg(test)]
    evaluated_last_apply: usize,
    #[cfg(test)]
    scroll_layouts: Vec<(String, egui::Rect, egui::Vec2, f32)>,
}

/// What `panes` last drew: the window's width, the shares in the scene, the
/// shares in use, and those reported since the scene last had them.
#[derive(Clone)]
struct PaneShares {
    width: f32,
    narrow: bool,
    visible: [bool; 3],
    ports: [f32; 2],
    shares: [f32; 2],
    told: Vec<[f32; 2]>,
}

impl SceneView {
    fn list_part_rect(&self, key: &str) -> Option<&egui::Rect> {
        self.geometry
            .get(key)
            .or_else(|| self.widgets.geometry.get(key))
    }

    /// Capture geometry during the next pass only. Ordinary frames do no
    /// rectangle-table construction or readback.
    pub fn request_widget_rectangles(&mut self) {
        self.collect_widget_rects = true;
        if let Some(frame) = self.frame.as_mut() {
            frame.request_widget_rectangles();
        }
    }
    /// Include painted parts in the next rectangle capture.
    pub fn request_widget_parts(&mut self) {
        self.collect_widget_rects = true;
        self.collect_widget_parts = true;
        if let Some(frame) = self.frame.as_mut() {
            frame.request_widget_parts();
        }
    }
    /// Native captions are painted over the scene after its layout pass.
    pub(crate) fn caption_parts(&mut self, ui: &egui::Ui, geometry: &BTreeMap<String, egui::Rect>) {
        let view = match self.frame.as_deref_mut() {
            Some(frame) => frame,
            None => self,
        };
        if let Some(parts) = view
            .widget_rects
            .iter_mut()
            .find(|row| row.id == "gold-band")
            .and_then(|row| row.parts.as_mut())
        {
            parts.captions(ui, geometry);
        }
    }

    /// The most recent requested capture; the host requests a new pass before
    /// answering each batch of Bus queries.
    pub fn widget_rectangles(&self, args: &Value) -> Result<Value, String> {
        let mut rows = self.widget_rects.clone();
        if let Some(frame) = &self.frame {
            rows.extend(
                frame
                    .widget_rects
                    .iter()
                    .filter(|r| r.id != "root")
                    .cloned(),
            );
        }
        crate::widget_rects::query(&rows, args)
    }
    pub fn set_terminals(&mut self, terminals: crate::terminal::sessions::Sessions) {
        self.widgets.set_terminals(terminals.clone());
        if let Some(frame) = self.frame.as_mut() {
            frame.set_terminals(terminals);
        }
    }
    /// Only the content gets the players. The frame draws first with widgets
    /// of its own, and a pass that doesn't draw a player ends it.
    pub fn set_videos(&mut self, videos: crate::video::play::Videos) {
        self.widgets.set_videos(videos);
    }
    pub fn raster_states(&self) -> Value {
        self.widgets.raster_states()
    }
    pub fn set_rasters(&mut self, rasters: crate::raster::Rasters) {
        self.scene_images.set_rasters(Some(rasters.clone()));
        self.widgets.set_rasters(rasters.clone());
        if let Some(frame) = self.frame.as_mut() {
            frame.set_rasters(rasters);
        }
    }
    pub fn set_native_menus(&mut self, enabled: bool) {
        self.widgets.set_native_menus(enabled);
        if let Some(frame) = self.frame.as_mut() {
            frame.set_native_menus(enabled);
        }
    }
    pub fn set_documents(&mut self, documents: crate::documents::Documents) {
        self.widgets.set_documents(documents.clone());
        if let Some(frame) = self.frame.as_mut() {
            frame.set_documents(documents);
        }
    }
    pub fn allocated_region(&self, id: &str) -> Option<egui::Rect> {
        self.frame
            .as_ref()
            .and_then(|frame| frame.allocated_region(id))
            .or_else(|| self.regions.get(id).copied())
    }
    pub(crate) fn clear_measured_height(&mut self) {
        self.natural_heights.remove("root");
    }
    pub(crate) fn measured_height(&self) -> Option<f32> {
        self.natural_heights
            .get("root")
            .copied()
            .or_else(|| self.geometry.get("root").map(|r| r.height()))
            .filter(|h| h.is_finite() && *h > 0.0)
    }
    pub fn new(source: &str) -> Result<Self, String> {
        Self::prepare(source, None)
    }
    pub fn with_model(source: &str, model: Value) -> Result<Self, String> {
        Self::prepare(source, Some(model))
    }
    fn prepare(source: &str, model: Option<Value>) -> Result<Self, String> {
        let mut document = scene::parse(source).map_err(|e| scene::format_diagnostics(&e))?;
        if let Some(model) = model {
            validate_model_budget(&model)?;
            document.model = Some(model);
        } else if let Some(model) = &document.model {
            validate_model_budget(model)?;
        }
        let tree = scene::resolve(&document).map_err(|e| scene::format_diagnostics(&e))?;
        let appearance = preparation::Appearance::default();
        let (lists, drawing) = preparation::Drawing::revision(&tree, None, &appearance)?;
        let bindings = scene::bindings::BindingSet::from_resolved(&tree);
        let model_bytes = crate::model_patch::model_bytes(&tree.model);
        let mut view = Self {
            motion: toolkit::scene_motion::SceneMotion::default(),
            numbers: crate::numbers::Numbers::default(),
            backdrops: crate::backdrop::Backdrops::default(),
            scene_images: crate::image_view::Images::scene(),
            motion_parent: None,
            cell: None,
            painted: PaintedGalleys::default(),
            frame_palette: 0,
            context_claimed: false,
            frame: None,
            regions: BTreeMap::new(),
            stretch_heights: BTreeMap::new(),
            natural_heights: BTreeMap::new(),
            measurement_hashes: BTreeMap::new(),
            measurement_nodes: None,
            appearance,
            tree,
            bindings,
            model_bytes,
            lists,
            revision: 0,
            geometry: BTreeMap::new(),
            widget_rects: Vec::new(),
            collect_widget_rects: false,
            collect_widget_parts: false,
            layout: None,
            widgets: Widgets::default(),
            focus_error: None,
            shown_revision: None,
            font_families: None,
            slots: BTreeMap::new(),
            overlays: BTreeSet::new(),
            last_refused: None,
            #[cfg(test)]
            evaluated_last_apply: 0,
            #[cfg(test)]
            scroll_layouts: Vec::new(),
        };
        view.publish_drawing(drawing);
        Ok(view)
    }

    pub fn model(&self) -> &Value {
        &self.tree.model
    }

    pub(crate) fn remount_text_from(&mut self, previous: &mut Self, preserve_focus: bool) {
        let old = &previous.tree.nodes;
        let new = &self.tree.nodes;
        let matches = |id: &str| {
            let Some(before) = old.get(id).and_then(|node| node.ports.get("definition")) else {
                return false;
            };
            let Some(after) = new.get(id).and_then(|node| node.ports.get("definition")) else {
                return false;
            };
            matches!(
                before["kind"].as_str(),
                Some("field" | "multiline" | "editor")
            ) && before["kind"] == after["kind"]
                && before["properties"]["context"] == after["properties"]["context"]
        };
        self.widgets
            .remount_text_from(&mut previous.widgets, matches, preserve_focus);
    }

    pub(crate) fn take_remounted_text_focus(&mut self) -> bool {
        self.widgets.take_remounted_text_focus()
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn publication_equivalent(&self, other: &Self) -> bool {
        self.tree == other.tree
            && self.lists == other.lists
            && match (&self.frame, &other.frame) {
                (Some(a), Some(b)) => a.publication_equivalent(b),
                (None, None) => true,
                _ => false,
            }
    }
    /// Stage data edits and binding ports, validate, then commit the frame
    /// before the root. No fallible work follows the frame commit.
    pub(crate) fn apply_model_patch(
        &mut self,
        patch: &crate::model_patch::Patch,
    ) -> Result<(), String> {
        #[cfg(feature = "test-support")]
        let started = PROFILE_APPLY
            .get()
            .then(crate::app_host::test_support::thread_cpu);
        let edit = crate::model_patch::Edit::apply(&mut self.tree.model, self.model_bytes, patch)?;
        #[cfg(feature = "test-support")]
        let edited = started.map(|_| crate::app_host::test_support::thread_cpu());
        let mut displaced = BTreeMap::new();
        let result = (|| {
            let nodes =
                scene::bindings::prepare_model_roots(&self.tree, &self.bindings, &patch.roots())
                    .map_err(|e| scene::format_diagnostics(&e))?;
            for (id, node) in nodes {
                displaced.insert(id.clone(), self.tree.nodes.insert(id, node).unwrap());
            }
            #[cfg(feature = "test-support")]
            let rebound = started.map(|_| crate::app_host::test_support::thread_cpu());
            let (lists, drawing) = preparation::Drawing::revision(
                &self.tree,
                self.font_families.as_ref(),
                &self.appearance,
            )?;
            self.validate_hosted_overlays(&self.tree)?;
            #[cfg(feature = "test-support")]
            let validated = started.map(|_| crate::app_host::test_support::thread_cpu());
            if let Some(frame) = self.frame.as_mut() {
                frame.apply_model_patch(patch)?;
            }
            self.lists = lists;
            self.revision += 1;
            self.publish_drawing(drawing);
            #[cfg(feature = "test-support")]
            if let (Some(started), Some(edited), Some(rebound), Some(validated)) =
                (started, edited, rebound, validated)
            {
                let end = crate::app_host::test_support::thread_cpu();
                eprintln!(
                    "WORKSHOP_PATCH {}",
                    json!({"nodes":self.tree.nodes.len(),"model_bytes":edit.bytes,"edit_budget_cpu_us":(edited-started).as_micros(),"binding_copy_cpu_us":(rebound-edited).as_micros(),"templates_controls_cpu_us":(validated-rebound).as_micros(),"frame_commit_cpu_us":(end-validated).as_micros(),"total_cpu_us":(end-started).as_micros()})
                );
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.model_bytes = edit.bytes;
                Ok(())
            }
            Err(error) => {
                edit.rollback(&mut self.tree.model);
                for (id, node) in displaced {
                    self.tree.nodes.insert(id, node);
                }
                Err(error)
            }
        }
    }
    fn validate_hosted_overlays(&self, candidate: &ResolvedScene) -> Result<(), String> {
        for id in &self.overlays {
            if !candidate
                .nodes
                .get(id)
                .and_then(|n| n.ports.get("definition"))
                .is_some_and(|d| matches!(d["kind"].as_str(), Some("menubar" | "command-bar")))
            {
                return Err("hosted overlay control changed to an incompatible kind".into());
            }
        }
        Ok(())
    }
    /// Mount independently resolved scenes, preserving every application ID.
    /// The frame authors the content rectangle; no app node is rewritten.
    pub fn with_frame(source: &str, model: Value, frame_source: &str) -> Result<Self, String> {
        let mut view = Self::with_model(source, model.clone())?;
        let frame = Self::with_model(frame_source, model)?;
        if !frame.tree.nodes.contains_key("gold-content") {
            return Err("frame must declare gold-content".into());
        }
        if frame
            .tree
            .nodes
            .keys()
            .any(|id| id != "root" && view.tree.nodes.contains_key(id))
        {
            return Err("frame and application node identities overlap".into());
        }
        view.frame = Some(Box::new(frame));
        Ok(view)
    }
    /// Hosted controls retain the same identity, model and intent dispatch.
    /// Their popup layers draw independently of the detached client layout.
    pub fn set_overlay_controls(
        &mut self,
        ids: impl IntoIterator<Item = String>,
    ) -> Result<(), String> {
        let ids = ids.into_iter().collect::<BTreeSet<_>>();
        if ids
            .iter()
            .any(|id| !matches!(self.control_kind(id), Some("menubar" | "command-bar")))
        {
            return Err("only menu/command controls support native hosted overlays".into());
        }
        self.overlays = ids;
        Ok(())
    }
    pub fn control_kind(&self, id: &str) -> Option<&str> {
        if let Some(kind) = self.frame.as_ref().and_then(|frame| frame.control_kind(id)) {
            return Some(kind);
        }
        let node = self.tree.nodes.get(id)?;
        if node.family != "control" {
            return None;
        }
        node.ports.get("definition")?.get("kind")?.as_str()
    }
    pub fn has_control_kind(&self, kind: &str) -> bool {
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.has_control_kind(kind))
        {
            return true;
        }
        self.tree
            .nodes
            .keys()
            .any(|id| self.control_kind(id) == Some(kind))
    }
    pub fn has_slot(&self, name: &str) -> bool {
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.has_slot(name))
        {
            return true;
        }
        self.tree
            .nodes
            .values()
            .any(|node| node.ports.get("window_slot").and_then(Value::as_str) == Some(name))
    }
    /// Host geometry for scene-declared slots. An attached dock child draws
    /// there instead of consuming its ordinary edge; no app layout is inferred.
    pub fn set_slots(&mut self, slots: BTreeMap<String, egui::Rect>) -> Result<(), String> {
        if slots
            .iter()
            .any(|(name, rect)| !self.has_slot(name) || !rect.is_finite() || !rect.is_positive())
        {
            return Err("invalid or undeclared scene slot".into());
        }
        let slots = if let Some(frame) = self.frame.as_mut() {
            let (outer, inner) = slots
                .into_iter()
                .partition(|(name, _)| frame.has_slot(name));
            frame.set_slots(outer)?;
            inner
        } else {
            slots
        };
        if self.slots != slots {
            self.slots = slots;
            self.shown_revision = None;
        }
        Ok(())
    }
    /// Shared control admission uses the currently rendered definition/model.
    /// Applications still own the meaning and execution of admitted intents.
    pub fn admit_intent(&self, id: &str, action: &str, value: &Value) -> Result<(), String> {
        if let Some(frame) = self
            .frame
            .as_ref()
            .filter(|frame| id != "root" && frame.tree.nodes.contains_key(id))
        {
            return frame.admit_intent(id, action, value);
        }
        let node = self.tree.nodes.get(id).ok_or("unknown scene node")?;
        match node.family.as_str() {
            "control" => {
                if let Some((_, rendered, _)) = self
                    .measurement_nodes
                    .as_ref()
                    .filter(|(revision, _, _)| *revision == self.revision)
                    && let Some(node) = rendered.get(id)
                {
                    return Widget::decode(&node.ports["definition"])?.admit(
                        &self.tree.model,
                        action,
                        value,
                    );
                }
                let mut definition = node.ports["definition"].clone();
                crate::lengths::defaults()
                    .definition(id, node.line, &mut definition)
                    .map_err(|e| e.message)?;
                Widget::decode(&definition)?.admit(&self.tree.model, action, value)
            }
            "split" => {
                let min = num(node, "minimum").unwrap_or(0.1);
                let max = num(node, "maximum").unwrap_or(0.9);
                if action == "set"
                    && value
                        .as_f64()
                        .is_some_and(|v| v.is_finite() && (min..=max).contains(&(v as f32)))
                {
                    Ok(())
                } else {
                    Err("invalid split intent".into())
                }
            }
            "dock" => {
                let child = value["child"].as_str().ok_or("dock child required")?;
                let placement = &node.ports["placements"][child];
                let min = placement["min_fraction"].as_f64().unwrap_or(0.05) as f32;
                let max = placement["max_fraction"].as_f64().unwrap_or(0.8) as f32;
                if action == "set"
                    && placement["resizable"] == true
                    && value["fraction"]
                        .as_f64()
                        .is_some_and(|v| v.is_finite() && (min..=max).contains(&(v as f32)))
                {
                    Ok(())
                } else {
                    Err("invalid dock intent".into())
                }
            }
            _ => Err("scene node does not accept intents".into()),
        }
    }

    pub fn apply_model(&mut self, model: Value) -> Result<(), String> {
        #[cfg(feature = "test-support")]
        let probe = PROFILE_APPLY.get().then(|| {
            (
                std::time::Instant::now(),
                crate::app_host::test_support::thread_cpu(),
            )
        });
        // A budget refusal is a different refusal: the next diagnostic one
        // warns again.
        let model_bytes =
            validate_model_budget(&model).inspect_err(|_| self.last_refused = None)?;
        #[cfg(feature = "test-support")]
        let validated = probe.map(|_| {
            (
                std::time::Instant::now(),
                crate::app_host::test_support::thread_cpu(),
            )
        });
        let mut set = self.bindings.clone();
        // A full model replacement need not evaluate every binding. Compare
        // the top-level value containing each recorded dependency; whole-model
        // and dynamic reads remain conservative. Validation still runs below.
        set.order.retain(|path| {
            let binding = &set.bindings[path];
            model_dependency_changed(&binding.deps, &self.tree.model, &model)
        });
        let evaluated = if set.order.is_empty() {
            let mut tree = self.tree.clone();
            tree.model = model.clone();
            scene::bindings::ReEval {
                tree,
                diagnostics: vec![],
                changed: vec![],
                evaluated: vec![],
            }
        } else {
            scene::bindings::reevaluate_with_model_limit(
                &self.tree,
                &set,
                "model",
                &model,
                MAX_MODEL_BYTES,
            )
            .map_err(|e| scene::format_diagnostics(&e))?
        };
        #[cfg(test)]
        {
            self.evaluated_last_apply = evaluated.evaluated.len();
        }
        if !evaluated.diagnostics.is_empty() {
            // The detail goes to the log; whoever shows the error (an app's
            // status bar, a Bus reply) gets one readable line, never a Rust
            // Debug dump (ced status bar, example.com 2026-12-16).
            if self.last_refused.as_ref() == Some(&evaluated.diagnostics) {
                tracing::debug!("scene model refused again, same diagnostics");
            } else {
                tracing::warn!(diagnostics = ?evaluated.diagnostics, "scene model refused");
                self.last_refused = Some(evaluated.diagnostics.clone());
            }
            return Err(model_refused(&evaluated.diagnostics));
        }
        self.last_refused = None;
        let candidate = evaluated.tree;
        #[cfg(feature = "test-support")]
        let diffed = probe.map(|_| {
            (
                std::time::Instant::now(),
                crate::app_host::test_support::thread_cpu(),
            )
        });
        let (lists, drawing) = preparation::Drawing::revision(
            &candidate,
            self.font_families.as_ref(),
            &self.appearance,
        )?;
        #[cfg(feature = "test-support")]
        let rebuilt = probe.map(|_| {
            (
                std::time::Instant::now(),
                crate::app_host::test_support::thread_cpu(),
            )
        });
        self.validate_hosted_overlays(&candidate)?;
        if let Some(frame) = self.frame.as_mut() {
            frame.apply_model(model)?;
        }
        self.model_bytes = model_bytes;
        self.tree = candidate;
        self.lists = lists;
        self.revision += 1;
        self.publish_drawing(drawing);
        #[cfg(feature = "test-support")]
        if let (Some(start), Some(validated), Some(diffed), Some(rebuilt)) =
            (probe, validated, diffed, rebuilt)
        {
            let end = (
                std::time::Instant::now(),
                crate::app_host::test_support::thread_cpu(),
            );
            let span = |a: (std::time::Instant, std::time::Duration),
                        b: (std::time::Instant, std::time::Duration)| json!({"wall_us":b.0.duration_since(a.0).as_micros() as u64,"cpu_us":b.1.saturating_sub(a.1).as_micros() as u64});
            eprintln!(
                "WORKSHOP_APPLY {}",
                json!({"nodes":self.tree.nodes.len(),"model_bytes":serde_json::to_vec(&self.tree.model).unwrap().len(),"evaluated":evaluated.evaluated.len(),"changed":evaluated.changed.len(),"validate":span(start,validated),"bindings_diff":span(validated,diffed),"templates_controls":span(diffed,rebuilt),"frame_commit":span(rebuilt,end),"total":span(start,end)})
            );
        }
        Ok(())
    }

    /// Admit named text families against the renderer's actual bound font set.
    /// Retain that set for transactional model/patch validation without file IO.
    pub fn bind_fonts(&mut self, ctx: &egui::Context) -> Result<(), String> {
        if let Some(frame) = self.frame.as_mut() {
            frame.bind_fonts(ctx)?;
        }
        if !self
            .tree
            .nodes
            .values()
            .any(|node| node.ports.contains_key("font") || node.ports.contains_key("mono_font"))
        {
            return Ok(());
        }
        let families = ctx.fonts(|fonts| {
            fonts
                .definitions()
                .families
                .keys()
                .filter_map(|family| {
                    if let egui::FontFamily::Name(name) = family {
                        Some(name.to_string())
                    } else {
                        None
                    }
                })
                .collect::<BTreeSet<_>>()
        });
        if self.font_families.as_ref() != Some(&families) {
            validate_controls(
                &self.tree,
                &self.measurement_nodes.as_ref().unwrap().1,
                Some(&families),
            )?;
            self.font_families = Some(families);
        }
        Ok(())
    }

    pub(crate) fn app_key_focus(&self) -> bool {
        self.tree.key_focus == scene::KeyFocus::App
    }

    pub(crate) fn request_scene_layout(&mut self) {
        self.layout = Some(Default::default());
    }

    pub(crate) fn take_scene_layout(
        &mut self,
    ) -> Option<(String, u64, crate::scene_layout::Geometry)> {
        let mut geometry = self.layout.take()?;
        if !self.current_revision_drawn() {
            return None;
        }
        geometry.complete(&self.tree, &self.lists);
        Some((self.tree.name.clone(), self.revision, geometry))
    }

    /// Resolve the bar on demand, independent of what popup was last painted.
    pub fn menu_list(&self, ctx: &egui::Context) -> Value {
        let tree = &self.frame.as_deref().unwrap_or(self).tree;
        let mut menus = tree.nodes.values().filter_map(|node| {
            let def = node.ports.get("definition")?;
            (def["kind"] == "menubar" && node.ports.get("hidden") != Some(&Value::Bool(true)))
                .then_some(def)
        });
        // Gold frames have an authored menu node. In other scenes a single
        // visible menubar can be read without guessing among multiple bars.
        let definition = if self.frame.is_some() {
            tree.nodes
                .get("gold-menu")
                .and_then(|node| node.ports.get("definition"))
        } else {
            menus.next().filter(|_| menus.next().is_none())
        };
        definition
            .and_then(|def| {
                let widget = Widget::decode(def).ok()?;
                let items = widget.value(&tree.model);
                let model = crate::rich::menu_model(ctx, items);
                let mut result = toolkit::drive::menu_list(&model);
                // The native Menu has no enabled field on its title.
                for (index, item) in items.as_array()?.iter().enumerate() {
                    result["menus"][index]["enabled"] = item["enabled"].clone();
                }
                Some(result)
            })
            .unwrap_or_else(|| toolkit::drive::menu_list(&[]))
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Vec<Event> {
        crate::input::key_focus(ui.ctx(), self.app_key_focus());
        if let Err(error) = self.bind_fonts(ui.ctx()) {
            ui.colored_label(Color32::RED, error);
            return Vec::new();
        }
        toolkit::scene_motion::install(ui.ctx());
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::unique("viu-editor-focused"), false));
        if let Some(mut frame) = self.frame.take() {
            if let Some(description) = frame.tree.model["frame"]["accessible_description"]
                .as_str()
                .filter(|description| !description.is_empty())
            {
                ui.ctx()
                    .accesskit_node_builder(egui::accesskit_root_id(), |node| {
                        node.set_description(description);
                    });
            }
            let mut events = frame.show(ui);
            if let Some(rect) = frame.regions.get("gold-content").copied() {
                events.extend(
                    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                        // Native panels apply their own paint margins. Let a
                        // dock opt into that contract at the frame boundary.
                        if !self.tree.nodes.get("root").is_some_and(|node| {
                            node.family == "dock"
                                && node.ports.get("clip") == Some(&Value::Bool(false))
                        }) {
                            ui.set_clip_rect(ui.clip_rect().intersect(rect));
                        }
                        self.show_content(ui)
                    })
                    .inner,
                );
            } else {
                self.geometry.clear();
                self.widget_rects.clear();
                self.collect_widget_rects = false;
                self.collect_widget_parts = false;
                self.shown_revision = None;
            }
            self.geometry.extend(
                frame
                    .geometry
                    .iter()
                    .filter(|(id, _)| id.as_str() != "root")
                    .map(|(id, rect)| (id.clone(), *rect)),
            );
            self.frame = Some(frame);
            crate::input::key_focus(ui.ctx(), self.app_key_focus());
            return events;
        }
        self.show_content(ui)
    }
    fn show_content(&mut self, ui: &mut egui::Ui) -> Vec<Event> {
        if let Err(error) = self.sync_appearance(ui) {
            self.focus_error = Some(error);
        }
        if self.app_key_focus()
            && !toolkit::titlebar::window_menu_open(ui.ctx(), ui.ctx().viewport_id())
            && !toolkit::menu::is_open(ui.ctx())
        {
            ui.memory_mut(|m| m.stop_text_input());
        }
        // Read before the fonts lock: ui_scale::of takes the context data
        // lock, and taking it inside ui.fonts deadlocks.
        let text_scale = toolkit::ui_scale::of(ui.ctx()).text_scale;
        let font_state = ui.fonts(|f| {
            use std::hash::{Hash, Hasher};
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            for (name, data) in &f.definitions().font_data {
                name.hash(&mut hash);
                std::sync::Arc::as_ptr(data).hash(&mut hash);
            }
            for (family, names) in &f.definitions().families {
                family.hash(&mut hash);
                names.hash(&mut hash);
            }
            // Scene text sizes take the text scale (spans::job), so a scale
            // change must miss every cached galley and measurement.
            text_scale.to_bits().hash(&mut hash);
            hash.finish()
        });
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::unique("scene-font-state"), font_state));
        self.frame_palette = palette_key(ui);
        self.painted.begin();
        self.motion.begin(ui);
        self.numbers.begin();
        self.backdrops.begin();
        self.scene_images.begin();
        if self.collect_widget_rects {
            self.widget_rects.clear();
            ui.ctx()
                .data_mut(|d| d.remove::<String>(crate::widgets::focus_key()));
        }
        let mut events = Vec::new();
        self.context_claimed = false;
        self.regions.clear();
        self.geometry.clear();
        self.widgets.begin_frame();
        let nodes = self.measurement_nodes.as_ref().unwrap().1.clone();
        self.node(ui, "root", &nodes, None, 0, &mut events);
        self.painted.end();
        self.motion.end(ui);
        self.numbers.end();
        self.backdrops.end();
        self.scene_images.finish();
        for id in &self.overlays {
            let node = &nodes[id];
            if let Ok(widget) = Widget::decode(&node.ports["definition"]) {
                egui::Area::new(ui.scope_id().with(("viu-hosted-overlay", id)))
                    .fixed_pos(ui.ctx().content_rect().left_top())
                    .order(egui::Order::Foreground)
                    .show(ui.ctx(), |ui| {
                        for intent in self.widgets.widget(ui, &widget, &self.tree.model) {
                            if let Some(command) =
                                node.ports.get("on_intent").and_then(Value::as_str)
                            {
                                events.push(Event::from_control_intent(
                                    command,
                                    &self.tree.name,
                                    &widget,
                                    &self.tree.model,
                                    &intent,
                                ));
                            }
                        }
                    });
            }
        }
        self.geometry
            .extend(self.widgets.geometry.iter().map(|(id, r)| (id.clone(), *r)));
        self.focus_error = self.widgets.finish_frame().err();
        if self.collect_widget_rects {
            let focused = ui
                .ctx()
                .data(|d| d.get_temp::<String>(crate::widgets::focus_key()));
            let zoom = ui.ctx().zoom_factor();
            let logical = |rect: egui::Rect| {
                egui::Rect::from_min_max(
                    (rect.min.to_vec2() * zoom).to_pos2(),
                    (rect.max.to_vec2() * zoom).to_pos2(),
                )
            };
            for row in &mut self.widget_rects {
                row.focused = focused.as_deref() == Some(row.id.as_str());
                if let Some(rect) = self.geometry.get(&row.id) {
                    row.rect = *rect;
                }
                row.rect = logical(row.rect);
                row.clip = logical(row.clip);
                if let Some(parts) = &mut row.parts {
                    parts.zoom = zoom;
                }
            }
            self.collect_widget_rects = false;
            self.collect_widget_parts = false;
        }
        self.shown_revision = Some(self.revision);
        events
    }
    /// A model-ready endpoint precedes the native control pass. Hosts can
    /// fence input replies on this without claiming GPU or physical display.
    pub fn current_revision_drawn(&self) -> bool {
        self.shown_revision == Some(self.revision)
            && self
                .frame
                .as_ref()
                .is_none_or(|frame| frame.current_revision_drawn())
    }
    pub fn request_focus(&mut self, id: &str) -> Result<(), String> {
        if let Some(frame) = self
            .frame
            .as_mut()
            .filter(|frame| frame.control_kind(id).is_some())
        {
            return frame.request_focus(id);
        }
        if !self.geometry.contains_key(id) {
            return Err("focus target not visible".into());
        }
        if self.tree.nodes.get(id).is_some_and(|node| {
            node.family == "field" && node.ports.get("enabled") == Some(&Value::Bool(false))
        }) {
            return Err("focus target disabled".into());
        }
        self.widgets.request_focus(id, None)?;
        Ok(())
    }
    /// Renderer-neutral character selection. The application chooses the
    /// range; it carries no filename, path or other application interpretation.
    pub fn request_focus_value(&mut self, value: &Value) -> Result<(), String> {
        let target = value.as_str().or_else(|| value["id"].as_str());
        if let Some(frame) = self
            .frame
            .as_mut()
            .filter(|frame| target.is_some_and(|id| frame.control_kind(id).is_some()))
        {
            return frame.request_focus_value(value);
        }
        if let Some(id) = value.as_str() {
            return self.request_focus(id);
        }
        let object = value.as_object().ok_or("focus requires an ID or object")?;
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "id" | "selection"))
        {
            return Err("unknown focus option".into());
        }
        let id = value["id"].as_str().ok_or("focus requires an ID")?;
        let selection = if let Some(selection) = value.get("selection") {
            let range = selection
                .as_array()
                .filter(|r| r.len() == 2)
                .ok_or("selection requires two character offsets")?;
            let start = range[0]
                .as_u64()
                .ok_or("selection start must be an integer")?;
            let end = range[1]
                .as_u64()
                .ok_or("selection end must be an integer")?;
            if start > end || end > 1_048_576 {
                return Err("invalid selection range".into());
            }
            let node = self.tree.nodes.get(id).ok_or("unknown focus target")?;
            let kind = node
                .ports
                .get("definition")
                .and_then(|v| v["kind"].as_str());
            if !matches!(kind, Some("field" | "multiline" | "editor")) {
                return Err("selection target must be a text field".into());
            }
            let widget = Widget::decode(
                node.ports
                    .get("definition")
                    .ok_or("text field definition missing")?,
            )?;
            let len = widget
                .value(&self.tree.model)
                .as_str()
                .map(|s| s.chars().count())
                .unwrap_or(0);
            Some([(start as usize).min(len), (end as usize).min(len)])
        } else {
            None
        };
        self.request_focus(id)?;
        self.widgets.request_focus(id, selection)?;
        Ok(())
    }
    pub fn take_focus_error(&mut self) -> Option<String> {
        self.focus_error.take().or_else(|| {
            self.frame
                .as_mut()
                .and_then(|frame| frame.take_focus_error())
        })
    }
    pub fn focus_pending(&self) -> bool {
        self.widgets.focus.is_some()
            || self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.focus_pending())
    }
    pub fn text_input_active(&self) -> bool {
        self.widgets.text_input_active
            || self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.text_input_active())
    }
    pub fn image_states(&self) -> Value {
        self.widgets.image_states()
    }

    /// How far a scaled entrance in `ui` may paint: past the edges of the layout
    /// cells it is in, but not past a scroll area or a pane.
    fn paint_limit(&self, ui: &egui::Ui) -> egui::Rect {
        let clip = ui.clip_rect();
        match self.cell {
            // A scroll area that fills its cell has the same clip as the cell.
            Some(cell)
                if cell.clip == clip
                    && !ui
                        .stack()
                        .iter()
                        .take_while(|part| part.unique_id != cell.ui)
                        .any(|part| part.kind() == Some(egui::UiKind::ScrollArea)) =>
            {
                cell.outer
            }
            _ => clip,
        }
    }

    /// Draw in `ui`, a layout cell of `parent` that clips at its own edges.
    fn in_cell(
        &mut self,
        parent: &egui::Ui,
        ui: &mut egui::Ui,
        draw: impl FnOnce(&mut Self, &mut egui::Ui),
    ) {
        let cell = Cell {
            ui: ui.unique_id(),
            clip: ui.clip_rect(),
            outer: self.paint_limit(parent),
        };
        let around = self.cell.replace(cell);
        draw(self, ui);
        self.cell = around;
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "scene node renderers share one traversal signature"
    )]
    fn cell_node(
        &mut self,
        parent: &egui::Ui,
        cell: &mut egui::Ui,
        id: &str,
        nodes: &BTreeMap<String, Node>,
        route: Option<(&str, &Node, &Value)>,
        depth: usize,
        events: &mut Vec<Event>,
    ) {
        self.in_cell(parent, cell, |view, cell| {
            view.node(cell, id, nodes, route, depth, events);
        });
    }

    fn node(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        nodes: &BTreeMap<String, Node>,
        route: Option<(&str, &Node, &Value)>,
        depth: usize,
        events: &mut Vec<Event>,
    ) {
        let Some(node) = nodes.get(id) else {
            return;
        };
        let list_row = route.is_some_and(|(_, list, _)| text(list, "row") == id);
        if !list_row
            && self.motion_parent.is_none()
            && ![
                "enter",
                "exit",
                "opacity",
                "pulse_hz",
                "offset",
                "transition",
                "paint_effect",
            ]
            .iter()
            .any(|p| node.ports.contains_key(*p))
        {
            self.node_contents(ui, id, nodes, route, depth, events);
            return;
        }
        if node.ports.get("hidden") == Some(&Value::Bool(true)) {
            return;
        }
        let key = route.map_or_else(
            || id.to_owned(),
            |(_, _, item)| format!("{}#{id}", item["id"].as_str().unwrap_or("")),
        );
        let start = ui.ctx().graphics_mut(|g| g.entry(ui.layer_id()).next_idx());
        let enabled = node.ports.get("motion") != Some(&Value::Bool(false))
            && ui.style().animation_time != 0.0;
        let opacity = toolkit::scene_motion::value(
            ui.ctx(),
            &key,
            "opacity",
            node.ports.get("opacity").unwrap_or(&json!(1.0)),
            node.ports.get("transition"),
            enabled,
        )
        .as_f64()
        .unwrap_or(1.0)
            * toolkit::scene_motion::pulse_opacity(ui.ctx(), node.ports.get("pulse_hz"), enabled);
        let offset = toolkit::scene_motion::value(
            ui.ctx(),
            &key,
            "offset",
            node.ports.get("offset").unwrap_or(&json!([0.0, 0.0])),
            node.ports.get("transition"),
            enabled,
        );
        let inherited_motion = self
            .tree
            .nodes
            .get("root") // Conventional scene root id.
            .and_then(|n| n.ports.get("enter"))
            .filter(|v| {
                v.as_str()
                    .or_else(|| v.get("preset").and_then(Value::as_str))
                    == Some(toolkit::scene_motion::MENU_PRESET)
            })
            .cloned()
            .unwrap_or_else(|| json!("fade"));
        let mut capture = self.motion.capture(
            ui,
            &key,
            self.motion_parent.as_deref(),
            node.ports.get("enter").or(if list_row {
                Some(&inherited_motion)
            } else {
                None
            }),
            node.ports.get("exit").or(if list_row {
                Some(&inherited_motion)
            } else {
                Some(&Value::Null)
            }),
            node.ports.get("motion") != Some(&Value::Bool(false)),
        );
        let offset = [
            offset[0].as_f64().unwrap_or(0.),
            offset[1].as_f64().unwrap_or(0.),
        ];
        let layer = self
            .motion
            .layer(ui, &mut capture, ui.available_rect_before_wrap(), offset)
            .or_else(|| toolkit::scene_motion::offset_layer(ui, &key, offset));
        let parent = self.motion_parent.clone();
        if capture.is_some() {
            self.motion_parent = Some(key.clone());
        }
        let paint_start = ui
            .ctx()
            .graphics_mut(|g| g.entry(layer.unwrap_or(ui.layer_id())).next_idx());
        ui.scope_builder(
            egui::UiBuilder::new().layer_id(layer.unwrap_or(ui.layer_id())),
            |ui| {
                ui.multiply_opacity(opacity.clamp(0., 1.) as f32);
                self.node_contents(ui, id, nodes, route, depth, events);
            },
        );
        self.motion_parent = parent;
        let painted_rect = self.geometry.get(&key).copied().unwrap_or(ui.min_rect());
        if let Some(spec) = node.ports.get("paint_effect") {
            toolkit::scene_motion::paint_effect(
                ui,
                &key,
                layer.unwrap_or(ui.layer_id()),
                paint_start,
                painted_rect,
                self.paint_limit(ui),
                spec,
            );
        }
        toolkit::scene_motion::highlight(
            ui,
            layer.unwrap_or(ui.layer_id()),
            if layer.is_some() {
                egui::layers::ShapeIdx(0)
            } else {
                start
            },
            &key,
            node.ports.get("transition"),
            enabled,
        );
        self.motion.painted(ui, capture, painted_rect);
        if let Some(layer) = layer
            && let Some(rect) = self.geometry.get_mut(&key)
        {
            *rect = ui
                .ctx()
                .layer_transform_to_global(layer)
                .unwrap_or_default()
                .mul_rect(*rect);
        }
    }

    fn node_contents(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        nodes: &BTreeMap<String, Node>,
        route: Option<(&str, &Node, &Value)>,
        depth: usize,
        events: &mut Vec<Event>,
    ) {
        let Some(node) = nodes.get(id) else {
            return;
        };
        if node.ports.get("hidden") == Some(&Value::Bool(true)) {
            return;
        }
        let width = if matches!(node.family.as_str(), "column" | "row") {
            num(node, "width").or_else(|| {
                if node.ports.get("fill") == Some(&Value::Bool(true))
                    || ["grow", "shrink", "basis"]
                        .iter()
                        .any(|p| num(node, p).unwrap_or(0.) > 0.)
                {
                    Some(ui.available_width())
                } else if node.family == "row"
                    && node.ports.contains_key("cross_align")
                    && text(node, "align") != "end"
                    && text(node, "justify") != "between"
                    && !children(node).filter_map(|c| nodes.get(c)).any(|n| {
                        n.ports.get("hidden") != Some(&Value::Bool(true))
                            && (n.ports.get("fill") == Some(&Value::Bool(true))
                                || ["grow", "basis"]
                                    .iter()
                                    .any(|p| num(n, p).unwrap_or(0.) > 0.))
                    })
                    && row_measurable(node, nodes, 0)
                {
                    Some(
                        intrinsic_text_width(
                            ui,
                            node,
                            nodes,
                            &self.tree.model,
                            &mut self.numbers,
                            false,
                            0,
                        )
                        .min(ui.available_width()),
                    )
                } else {
                    None
                }
            })
        } else {
            None
        };
        if let Some(width) = width.filter(|_| ui.layout().is_vertical()) {
            let width = bounded_layout(width, 1e6)
                .max(num(node, "min_width").unwrap_or(0.))
                .min(num(node, "max_width").unwrap_or(1e6));
            let available = ui.available_rect_before_wrap();
            let x = match ui.layout().horizontal_placement() {
                egui::Align::Center => available.center().x - width / 2.,
                egui::Align::Max => available.right() - width,
                _ => available.left(),
            };
            let rect = egui::Rect::from_min_size(
                egui::pos2(x, available.top()),
                egui::vec2(width, finite_available_height(ui)),
            );
            let mut cell = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            cell.set_clip_rect(ui.clip_rect().intersect(egui::Rect::from_min_max(
                egui::pos2(x, ui.clip_rect().top()),
                egui::pos2(x + width, ui.clip_rect().bottom()),
            )));
            self.in_cell(ui, &mut cell, |view, cell| {
                view.node_surface(cell, id, nodes, route, depth, events);
            });
            let height = cell.min_rect().height();
            ui.allocate_rect(
                egui::Rect::from_min_size(rect.min, egui::vec2(width, height)),
                Sense::hover(),
            );
        } else {
            self.node_surface(ui, id, nodes, route, depth, events);
        }
    }

    fn node_surface(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        nodes: &BTreeMap<String, Node>,
        route: Option<(&str, &Node, &Value)>,
        depth: usize,
        events: &mut Vec<Event>,
    ) {
        if depth > 128 {
            return;
        }
        let Some(node) = nodes.get(id) else {
            return;
        };
        let mut painted_node = std::borrow::Cow::Borrowed(node);
        for prop in ["color", "background", "hover"]
            .into_iter()
            .filter(|_| node.ports.contains_key("transition"))
        {
            if let Some(target) = node.ports.get(prop) {
                painted_node.to_mut().ports.insert(
                    prop.into(),
                    toolkit::scene_motion::value(
                        ui.ctx(),
                        id,
                        prop,
                        target,
                        node.ports.get("transition"),
                        node.ports.get("motion") != Some(&Value::Bool(false))
                            && ui.style().animation_time != 0.0,
                    ),
                );
            }
        }
        let node = &painted_node;
        if self.overlays.contains(id) {
            return;
        }
        if node.ports.get("hidden").and_then(Value::as_bool) == Some(true) {
            return;
        }
        if node
            .ports
            .get("slot_only")
            .and_then(Value::as_str)
            .is_some_and(|name| !self.slots.contains_key(name))
        {
            return;
        }
        let allocated = ui.available_rect_before_wrap();
        if node.family == "dock" && node.ports.get("enabled") != Some(&Value::Bool(false)) {
            paint_outline(ui, node, allocated);
        }
        let key = route.map_or_else(
            || id.to_owned(),
            |(_, _, item)| format!("{}#{id}", item["id"].as_str().unwrap_or("")),
        );
        let assignment = self.stretch_heights.get(id).copied();
        let mut capture = (self.collect_widget_parts && route.is_none())
            .then(|| crate::widget_rects::Capture::start(ui));
        let clickable_row = node.family == "row" && node.ports.contains_key("on_click");
        if let Some(c) = &mut capture {
            c.children(children(node));
            if node.family == "row" {
                c.row_layout(
                    node.ports
                        .get("cross_align")
                        .and_then(Value::as_str)
                        .or_else(|| (text(node, "align") == "baseline").then_some("baseline")),
                    clickable_row,
                    children(node).all(|id| nodes.get(id).is_some_and(|n| n.family == "text")),
                );
            }
        }
        let mut accessibility_id = None;
        let mut response = ui
            .push_id(&key, |ui| {
                // The scene scope is the stable automation address; its
                // descendants retain their native accessibility actions.
                accessibility_id = Some(ui.unique_id());
                if node.ports.get("motion") == Some(&Value::Bool(false)) { ui.style_mut().animation_time = 0.0; }
                let _surface_policy=toolkit::scene_motion::policy(ui);
                if node.ports.get("enabled") == Some(&Value::Bool(false)) { ui.disable(); if node.family == "dock" { paint_outline(ui,node,allocated); } }
                if let Some(width) = num(node, "width").or(num(node, "min_width")) {
                    ui.set_width(width);
                }
                let min_height = if matches!(assignment, Some(HeightAssignment::Measure)) {
                    None
                } else {
                    if let Some(height) = num(node, "max_height") { ui.set_max_height(height); }
                    num(node, "min_height")
                };
                if let Some(height) = min_height { ui.set_min_height(height); }
                if let Some(reserve) = num(node, "reserve_height") {
                    ui.set_height((ui.available_height()-reserve).max(min_height.unwrap_or(0.)));
                }
                if matches!(node.family.as_str(),"panes"|"content"|"section"|"sides") || node.ports.get("native_spacing")==Some(&Value::Bool(true)) {
                    ui.spacing_mut().item_spacing=ui.ctx().global_style().spacing.item_spacing;
                } else if node.family!="control" {
                    ui.spacing_mut().item_spacing=Vec2::new(num(node,"column_gap").or(num(node,"gap")).unwrap_or_else(|| toolkit::chrome::Chrome::of(ui.ctx()).style.space_sm as f32),num(node,"row_gap").or(num(node,"gap")).unwrap_or_else(|| toolkit::chrome::Chrome::of(ui.ctx()).style.space_sm as f32));
                }
                match node.family.as_str() {
                    "sides"=>{
                        let children=children(node).collect::<Vec<_>>();
                        let draw=std::cell::RefCell::new((&mut *self,&mut *events));
                        let sides=if node.ports.get("wrap")==Some(&Value::Bool(true)){egui::Sides::new().wrap()}else{egui::Sides::new()};
                        sides.show(ui,|ui|{let mut draw=draw.borrow_mut();let (view,events)=&mut *draw;view.node(ui,children[0],nodes,route,depth+1,events);},|ui|{let mut draw=draw.borrow_mut();let (view,events)=&mut *draw;view.node(ui,children[1],nodes,route,depth+1,events);});
                    },
                    "panes"=>self.panes(ui,&key,node,nodes,route,depth,events),
                    "content"=>{
                        let content:settings::content::Content=serde_json::from_value(node.ports.get("settings").cloned().unwrap_or_else(|| json!({}))).expect("validated prose content");
                        let fill=if node.ports.get("surface").and_then(Value::as_str)==Some("editor") {ui.ctx().data(|d|d.get_temp::<editor::Palette>(egui::Id::unique("viu-gold-editor-palette"))).map(|p|p.background).unwrap_or(ui.visuals().panel_fill)} else if content.light {toolkit::chrome::Chrome::for_theme(toolkit::content::light_theme()).palette.canvas}else{ui.visuals().panel_fill};
                        toolkit::content::surface_filled(ui,&content,fill,|ui|{
                            let mut draw=|ui:&mut egui::Ui|for child in children(node){self.node(ui,child,nodes,route,depth+1,events);};
                            if node.ports.get("scroll")!=Some(&Value::Bool(false)){
                                let marker=egui::Id::unique((&key,"keyboard-scroll"));
                                let mut scroll=egui::ScrollArea::vertical().id_salt((&key,"body")).auto_shrink(false);
                                if let Some(target)=node.ports.get("keyboard_scroll").and_then(|v|v["focus"].as_str())
                                    && ui.memory(|m|m.has_focus(egui::Id::unique(target))) {
                                        let line=node.ports["keyboard_scroll"]["line"].as_f64().unwrap_or(48.0) as f32;
                                        let page=ui.available_height()*node.ports["keyboard_scroll"]["page_fraction"].as_f64().unwrap_or(0.9) as f32;
                                        let step=ui.input_mut(|i|{
                                            let mut step=0.0;
                                            for (key,delta) in [(egui::Key::ArrowDown,line),(egui::Key::ArrowUp,-line),(egui::Key::PageDown,page),(egui::Key::PageUp,-page)] {
                                                if i.consume_key(egui::Modifiers::NONE,key){step+=delta;}
                                            }
                                            step
                                        });
                                        if step!=0.0
                                            && let Some(id)=ui.ctx().data(|d|d.get_temp::<egui::Id>(marker))
                                                && let Some(state)=egui::scroll_area::State::load(ui.ctx(),id){scroll=scroll.vertical_scroll_offset((state.clamped_offset().y+step).max(0.0));}
                                    }
                                let shown=toolkit::pane_scroll::show(ui,scroll,draw);
                                ui.ctx().data_mut(|d|d.insert_temp(marker,shown.id));
                            }else{draw(ui);}
                        });
                    },
                    "section"=>{
                        ui.spacing_mut().item_spacing=ui.ctx().global_style().spacing.item_spacing;
                        let titles=node.ports["titles"].as_array().expect("validated section titles").iter().map(|v|v.as_str().expect("validated section title")).collect::<Vec<_>>();
                        let mut draw=|ui:&mut egui::Ui| {
                            let mut actions=Vec::new();
                            let leading=text(node,"leading");
                            let leading_node=nodes.get(leading).filter(|n|n.ports.get("hidden")!=Some(&json!(true)));
                            let leading_width=leading_node
                                .and_then(|n|Widget::decode(&n.ports["definition"]).ok())
                                .and_then(|widget|widget.intrinsic_width(ui,&self.tree.model).ok())
                                .unwrap_or(0.0);
                            let reserved=if leading_width>0.0 {leading_width+toolkit::panel::item_gap(ui)}else{0.0};
                            let shown={
                                let actions_header=node.ports.get("actions").and_then(Value::as_array).map(|items| {
                                    let actions=&mut actions;
                                    let capture_ref=&mut capture;
                                    move |ui: &mut egui::Ui|{
                                        let labels=section_labels_fit(ui,items);
                                        for item in items {
                                            if item["separator"]==true {
                                                let before=capture_ref.as_ref().map(|_|ui.cursor().min);
                                                let gap=toolkit::panel::group_gap(ui);
                                                ui.add_space(gap);
                                                if let (Some(c),Some(min))=(capture_ref.as_mut(),before) {
                                                    c.add("separator",egui::Rect::from_min_size(min,egui::vec2(gap,ui.max_rect().height())),None);
                                                }
                                                continue;
                                            }
                                            if let Some(icon)=item["icon"].as_str().and_then(crate::icons::Icon::from_name) {
                                                if let Some(children)=item["children"].as_array() {
                                                    let button=ui.add_enabled(item["enabled"]!=false,toolkit::button::IconButton::toolbar(ui,icon));
                                                    if let Some(c) = capture_ref.as_mut() { c.item(item,button.rect); }
                                                    toolkit::menu::button_popup(ui, &button).show(|ui|for child in children {
                                                        if ui.add_enabled(child["enabled"]!=false,egui::Button::new(child["label"].as_str().unwrap_or(""))).clicked(){actions.push(child["id"].clone());}
                                                    });
                                                    continue;
                                                }
                                                let (enabled,label)=(item["enabled"]!=false,item["label"].as_str().unwrap_or(""));
                                                let r=if labels {ui.add_enabled(enabled,toolkit::button::Link::pane(icon,label))}
                                                else{ui.add_enabled(enabled,toolkit::button::IconButton::toolbar(ui,icon).tooltip(label))};
                                                if let Some(c) = capture_ref.as_mut() { c.item(item,r.rect); }
                                                if r.clicked(){actions.push(item["id"].clone());}
                                            }
                                        }
                                    }
                                });
                                toolkit::panel::group_with_header(ui,&key,&titles,reserved,actions_header,|ui,_|{
                                    for child in children(node).filter(|child|*child!=leading){self.node(ui,child,nodes,route,depth+1,events);}
                                })
                            };
                            if leading_width>0.0 {
                                let rect=egui::Rect::from_min_size(shown.header.min,egui::vec2(leading_width.min(shown.header.width()),shown.header.height()));
                                let mut header=toolkit::panel::header_row(ui,rect);
                                self.child_rect(&mut header,leading,rect,nodes,route,depth,events);
                            }
                            if let Some(c) = &mut capture {
                                c.add("header",shown.header,None);
                                if node.ports.get("actions").is_some_and(Value::is_array) {
                                    c.add("menu",shown.menu.rect,None);
                                } else {
                                    if titles.len()>1 {
                                        for i in 0..titles.len() {
                                            if let Some(r)=ui.ctx().read_response(ui.make_persistent_id(&key).with(("pill",i))) {
                                                c.add("tab",r.rect,Some(i==shown.state.selected));
                                            }
                                        }
                                    }
                                }
                                if shown.inner.is_some() {
                                    let content=children(node).filter(|child|*child!=leading).filter_map(|id| self.widgets.geometry.get(id).or_else(||self.geometry.get(id))).copied().filter(|r|r.is_positive()).reduce(egui::Rect::union);
                                    if let Some(r)=content { c.add("content",r,None); }
                                }
                            }
                            if let Some(command)=node.ports.get("on_action").and_then(Value::as_str) {
                                for action in actions {events.push(Event{command:command.into(),body:json!({"id":action,"origin":"panel"})});}
                            }
                            if shown.handle.drag_stopped()
                                && let Some(command)=node.ports.get("on_change").and_then(Value::as_str) {
                                    events.push(Event{command:command.into(),body:json!({"id":key,"selected":shown.state.selected,"collapsed":shown.state.collapsed})});
                                }
                        };
                        if text(node,"frame")=="sidebar" {
                            let focused=node.ports.get("focused")==Some(&Value::Bool(true));
                            if titles.len()==1 && text(node,"leading").is_empty() && !node.ports.get("actions").is_some_and(Value::is_array) {
                                crate::settings_browser::sidebar_section(ui,&key,focused,Some(titles[0]),|ui|{
                                    for child in children(node){self.node(ui,child,nodes,route,depth+1,events);}
                                });
                            }else{
                                crate::settings_browser::sidebar_section(ui,&key,focused,None,draw);
                            }
                        }else if text(node,"frame")=="dock" {
                            let focused=node.ports.get("focused")==Some(&Value::Bool(true));
                            let ring=focused_pane_ring(ui.ctx(),focused);
                            let frame=toolkit::bars::dock_frame(ui.ctx()).inner_margin(0);
                            let rect=frame.show(ui,|ui|draw(ui)).response.rect;
                            if ring!=Color32::TRANSPARENT {
                                ui.painter().rect_stroke(rect,0,egui::Stroke::new(1.0,ring),egui::StrokeKind::Inside);
                            }
                        }else{draw(ui);}
                    },
                    "column" if !text(node,"group_title").is_empty() => {
                        let title=text(node,"group_title");
                        let group_key=if text(node,"group_key").is_empty(){&key}else{text(node,"group_key")};
                        let draw=|ui:&mut egui::Ui| {
                            ui.spacing_mut().item_spacing=ui.ctx().global_style().spacing.item_spacing;
                            let mut group = |ui: &mut egui::Ui| toolkit::saved::widgets::group(ui, group_key, &[title], |ui,_| {
                                for child in children(node) {
                                    self.node(ui, child, nodes, route, depth+1, events);
                                }
                            });
                            if node.ports.get("group_frame")==Some(&Value::Bool(false)){ui.scope(|ui|group(ui)).response.rect}else{toolkit::bars::dock_frame(ui.ctx()).show(ui, |ui| group(ui)).response.rect}
                        };
                        let rect=if node.ports.get("scroll").and_then(Value::as_bool)==Some(true) {
                            let mut draw=draw;
                            egui::ScrollArea::vertical().id_salt((&key,"group-scroll")).auto_shrink([false,false]).show(ui,|ui| draw(ui)).inner
                        } else { let mut draw=draw; draw(ui) };
                        ui.interact(rect,ui.scope_id().with((&key,"group")),Sense::hover());
                    }
                    "column" if node.ports.get("scroll").and_then(Value::as_bool)==Some(true)
                        && (node.ports.contains_key("scroll_key") || node.ports.get("native_frame")==Some(&Value::Bool(true))) => {
                        let mut draw_scroll=|ui: &mut egui::Ui| {
                        let height=ui.available_height();
                        let context=node.ports.get("scroll_key").and_then(Value::as_str).filter(|s|!s.is_empty());
                        let ready=node.ports.get("scroll_ready").and_then(Value::as_bool)!=Some(false);
                        let after=if node.ports.get("reserve_panel_after").and_then(Value::as_bool)==Some(true){toolkit::chrome::Chrome::of(ui.ctx()).style.space_snug as f32}else{0.};
                        let shown=toolkit::saved::widgets::scroll(ui,&key,context,ready,egui::ScrollArea::vertical().auto_shrink(false).max_height(height),|ui|{
                            ui.set_max_height((height-after).max(0.));
                            for child in children(node){self.node(ui,child,nodes,route,depth+1,events);}
                        });
                        if let Some(c) = &mut capture {
                            c.scroll(ui, &shown, children(node));
                        }
                        #[cfg(test)]
                        self.scroll_layouts.push((key.clone(),shown.inner_rect,shown.content_size,shown.state.clamped_offset().y));
                        shown.inner_rect
                        };
                        let frame = if node.ports.get("native_frame")==Some(&Value::Bool(true)) {
                            toolkit::bars::dock_frame(ui.ctx())
                        } else {
                            let background = scene_paint(ui.ctx(),text(node,"background")).unwrap_or(Color32::TRANSPARENT);
                            egui::Frame::new().fill(background).corner_radius(num(node,"radius").unwrap_or(0.0))
                        };
                        let rect=if node.ports.get("native_frame")==Some(&Value::Bool(true)) { frame.show(ui,|ui|draw_scroll(ui)).inner } else { padded_frame(frame,ui,node,|ui|draw_scroll(ui)).inner };
                        ui.interact(rect,ui.scope_id().with((&key,"scroll")),Sense::hover());
                    }

                    "dock"=>self.dock(ui,&key,node,nodes,route,depth,events,capture.as_mut()),
                    "band"=>{
                        let area=ui.available_rect_before_wrap();
                        let measure=|child:&str,minimum:bool| -> Result<f32, String> {
                            let node=&nodes[child];
                            let widget=if node.family=="control" {Widget::decode(&node.ports["definition"])?}else{Widget::new(child,"label","",json!(text(node,"text"))).with_properties(json!({"size":num(node,"size").unwrap_or(13.0),"bold":node.ports.get("bold"),"mono":node.ports.get("mono")}))};
                            if minimum {widget.minimum_width(ui,&self.tree.model)}else{widget.intrinsic_width(ui,&self.tree.model)}
                        };
                        let groups=match band_groups(node,crate::window_frame::Metrics::of(ui.ctx()).caption_width*3.0,ui.ctx().data(|d| d.get_temp::<design::title_band::Alignment>(egui::Id::unique("viu-caption-alignment"))).unwrap_or_else(|| toolkit::chrome::Chrome::of(ui.ctx()).captions.alignment(design::title_band::Alignment::Right)),Some(ui.ctx()),&measure) {
                            Ok(groups)=>groups,
                            Err(error)=>{ui.colored_label(Color32::RED,error);return;}
                        };
                        let mut active=children(node).zip(groups).filter(|(child,_)|nodes.get(*child).is_some_and(|child|child.ports.get("hidden").and_then(Value::as_bool)!=Some(true)&&child.ports.get("slot_only").and_then(Value::as_str).is_none_or(|name|self.slots.contains_key(name)))).collect::<Vec<_>>();
                        if self.tree.name == "gold-frame" && key == "gold-band" {
                            crate::gold_frame::fit_band(
                                ui.ctx(), area.width(), &mut active,
                                self.tree.model["frame"]["prefer_standard_room"] == true
                                    && node.ports["groups"]["gold-toolbar"]["minimum"] == "content.minimum",
                                || measure("gold-menu", true).unwrap_or_default(),
                            );
                        }
                        let groups=active.iter().map(|(_,group)|*group).collect::<Vec<_>>();
                        let rectangles=design::title_band::layout(area.width(),&groups);
                        let ctx=ui.ctx().clone();
                        toolkit::titlebar::pointer_only(&ctx,crate::window_frame::client_of(&ctx),|| {
                            for ((child,_),rect) in active.into_iter().zip(rectangles) {
                                let rect=egui::Rect::from_min_size(egui::pos2(area.left()+rect.x,area.top()),Vec2::new(rect.width,area.height()));
                                self.child_rect(ui,child,rect,nodes,route,depth,events);
                                if let Some(c)=&mut capture {
                                    let name=if nodes[child].ports.get("definition").is_some_and(|d|d["properties"]["role"]=="title") {"title"} else {child};
                                    c.add(name,rect,None);
                                }
                            }
                        });
                        ui.allocate_rect(area,Sense::hover());
                    },
                    "split"=>self.split(ui,&key,node,nodes,route,depth,events),
                    "grid" => {
                        let columns=grid_columns(node,bounded_layout(ui.available_width(),1e6));
                        let gap=num(node,"column_gap").unwrap_or_default();
                        let width=((bounded_layout(ui.available_width(),1e6)-gap*(columns-1) as f32)/columns as f32).max(num(node,"min_column_width").unwrap_or(0.0));
                        let active:Vec<_>=children(node).collect();
                        let mut widths=vec![width;columns];
                        if text(node,"columns")!="auto" && node.ports.get("content_columns")==Some(&Value::Bool(true)){widths.fill(0.);for (i,c) in active.iter().enumerate(){if let Some(child)=nodes.get(*c){widths[i%columns]=widths[i%columns].max(intrinsic_text_width(ui,child,nodes,&self.tree.model,&mut self.numbers,false,0));}}let total=widths.iter().sum::<f32>();let floor=num(node,"min_column_width").unwrap_or(0.);let budget=(bounded_layout(ui.available_width(),1e6)-gap*(columns-1) as f32).max(floor*columns as f32);for w in &mut widths{*w=if total>0.{floor+(budget-floor*columns as f32)*(*w)/total}else{budget/columns as f32};}}
                        let origin=ui.available_rect_before_wrap().min;
                        let mut top=origin.y;
                        for group in active.chunks(columns) {
                            let equal=node.ports.get("equal_height")==Some(&Value::Bool(true));
                            let keys:Vec<_>=if equal {group.iter().enumerate().map(|(i,c)|layout_height_key(ui,&nodes[*c],&format!("{key}/{c}"),widths[i],self.frame_palette)).collect()}else{Vec::new()};
                            let cross=if equal {keys.iter().filter_map(|k|measure_get::<f32>(ui,*k)).fold(0.,f32::max)}else{0.};

                            let mut height=0.0_f32;
                            for (column,child) in group.iter().enumerate() {
                                let width=widths[column];let left=origin.x+widths[..column].iter().sum::<f32>()+column as f32*gap;
                                let rect=egui::Rect::from_min_size(egui::pos2(left,top),egui::vec2(width,if ui.available_height().is_finite(){(ui.available_height()-(top-origin.y)).max(0.)}else{ui.clip_rect().height()}));
                                let mut cell=ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
                                cell.set_width(width);
                                cell.set_clip_rect(ui.clip_rect().intersect(egui::Rect::from_min_max(egui::pos2(rect.left(),ui.clip_rect().top()),egui::pos2(rect.right(),ui.clip_rect().bottom()))));
                                let stretch=equal && num(&nodes[*child],"height").is_none();
                                if stretch {self.natural_heights.remove(*child);self.stretch_heights.insert((*child).into(),HeightAssignment::Stretch(bounded_layout(cross,1e6)));}
                                self.cell_node(ui,&mut cell,child,nodes,route,depth+1,events);
                                if equal {
                                    if stretch {self.stretch_heights.remove(*child);}
                                    let natural=bounded_layout(if stretch{self.natural_heights.get(*child).copied().unwrap_or(cell.min_rect().height())}else{cell.min_rect().height()},1e6);
                                    let previous=measure_get::<f32>(ui,keys[column]);
                                    if previous.is_none_or(|p|(p-natural).abs()>0.01){measure_put(ui,keys[column],natural);ui.ctx().request_discard("equal grid height");}
                                }
                                height=height.max(cell.min_rect().height().max(cross));
                            }

                            if let Some(colour)=color(text(node,"row_rule")){ui.painter().hline(origin.x..=origin.x+widths.iter().sum::<f32>()+gap*(columns-1) as f32,top+height-0.5,egui::Stroke::new(1.,colour));}
                            top+=height+num(node,"row_gap").unwrap_or_default();
                        }
                        let height=if active.is_empty(){0.}else{top-origin.y-num(node,"row_gap").unwrap_or_default()};
                        ui.allocate_space(egui::vec2(widths.iter().sum::<f32>()+gap*(columns-1) as f32,height));
                    }
                    "control" => {
                        // Container gaps arrange children; they must not
                        // rewrite the native control's internal theme metrics.
                        let spacing=ui.ctx().global_style().spacing.item_spacing;
                        ui.spacing_mut().item_spacing=spacing;
                        match Widget::decode(&node.ports["definition"]) {
                            Ok(widget)=> {
                                if capture.is_some() && widget.kind=="tree-table" && widget.properties["style"]=="gold" {
                                    self.widgets.table_rows=Some(Default::default());
                                }
                                for intent in self.widgets.widget(ui,&widget,&self.tree.model) {
                                    if let Some(command)=node.ports.get("on_intent").and_then(Value::as_str) {
                                        events.push(Event::from_control_intent(command,&self.tree.name,&widget,&self.tree.model,&intent));
                                    }
                                }
                                if widget.kind == "video"
                                    && let Some(command) = node.ports.get("on_intent").and_then(Value::as_str)
                                {
                                    let context = widget.properties["context"].as_str().map(str::to_owned);
                                    self.widgets.videos().register_route(&widget.id, command, &self.tree.name, context);
                                }
                                if let Some(c)=&mut capture {
                                    c.control(ui,&widget,&self.tree.model,&mut self.widgets);
                                }
                            }
                            Err(error)=>{ ui.colored_label(Color32::RED,error); }
                        }
                    }
                    "text" => {

                        let colour=node_colour(ui.ctx(),node).unwrap_or(if node.ports.get("bold")==Some(&Value::Bool(true)){ui.visuals().strong_text_color()}else{ui.visuals().text_color()});
                        let number = rendered_number(ui, node, &mut self.numbers);
                        let width=num(node,"max_width").unwrap_or(ui.available_width()).min(ui.available_width()).max(0.);
                        let wrapped=node.ports.get("wrap")==Some(&Value::Bool(true));
                        let elided=node.ports.get("elide")==Some(&Value::Bool(true)) && !wrapped;
                            let cache=natural_size_key(node).with(("paint",if wrapped || elided {width.to_bits()}else{0},self.frame_palette,ui.pixels_per_point().to_bits(),font_state_key(ui),colour.to_array(),number.as_deref()));
                        let paint_id=route.map_or_else(||key.clone(),|(list,_,_)|format!("{list}/{key}"));
                        let galley=self.painted.get(&paint_id,cache).unwrap_or_else(||{
                            record_measurement_work();
                            let plain=json!([{"text":number.as_deref().unwrap_or_else(||text(node,"text"))}]);
                            let spans=node.ports.get("spans").unwrap_or(&plain);
                            let family=(node.ports.get("font").and_then(Value::as_str),num(node,"weight").unwrap_or(if node.ports.get("bold")==Some(&Value::Bool(true)){700.}else{400.}),node.ports.get("mono_font").and_then(Value::as_str));
                            let mut job=crate::spans::job(ui,spans,num(node,"size").unwrap_or(13.),node.ports.get("mono")==Some(&Value::Bool(true)),node.ports.get("bold")==Some(&Value::Bool(true)),colour,family);
                            job.halign=match text(node,"align"){ "center"=>egui::Align::Center,"right"=>egui::Align::Max,_=>egui::Align::Min};
                            for section in &mut job.sections{section.format.extra_letter_spacing=num(node,"letter_spacing").unwrap_or(0.);section.format.line_height=num(node,"line_height").map(|v|v.clamp(0.1,4096.));}
                            job.justify=false;job.wrap.max_width=if wrapped || elided {width}else{f32::INFINITY};
                            if elided {job.wrap.max_rows=1;job.wrap.break_anywhere=true;job.wrap.overflow_character=Some('…');}
                            let galley=ui.fonts_mut(|f|f.layout_job(job));self.painted.put(paint_id,cache,galley.clone());galley
                        });
                        let label=egui::Label::new(galley);
                        let label=if node.ports.get("wrap")==Some(&Value::Bool(true)){label.wrap()}else{label.extend()};
                        if node.ports.get("fill")==Some(&Value::Bool(true)){ui.add_sized(egui::vec2(width,0.),label);}else{ui.add(label);}
                    }
                    "button" => {
                        use toolkit::tooltip::TooltipResponse;
                        let (button, layout) = scene_button(ui, node, ui.available_width());
                        let response = ui.add_enabled(button.enabled, |ui: &mut egui::Ui| {
                            button.inline(ui, layout)
                        });
                        let response = if button.label().is_empty() {
                            response.with_tooltip(&button.name)
                        } else {
                            response
                        };
                        let response = if let Some(paths) = node.ports.get("drag_paths") {
                            crate::drag_paths::button(response, &key, &json!({"drag_paths":paths}))
                        } else {
                            response
                        };
                        self.widgets.remember(ui, &key, &response);
                        let target = route.map(|(list_id, list, item)| {
                            if node.ports.contains_key("on_click") {
                                (id, &**node, item)
                            } else {
                                (list_id, list, item)
                            }
                        });
                        for activation in button.activations(&response) {
                            let start = events.len();
                            route_event(&self.tree.name,id,node,target,events);
                            if activation == toolkit::button::Activation::PointerPress {
                                for event in &mut events[start..] { event.body["activation"] = json!("pointer"); }
                            }
                        }
                        let own = node.ports.contains_key("on_context") || crate::native_menu::has_context_menu(node);
                        let (owner, source, item) = match route {
                            Some((list_id, list, item)) if !own => (list_id, list, Some(item)),
                            route => (id, &**node, route.map(|(_, _, item)| item)),
                        };
                        let at = response.secondary_clicked().then(|| response.interact_pointer_pos()).flatten();
                        let entries = context_entries(source);
                        let body = || context_body(&self.tree.name, owner, item);
                        self.context_claimed |= response.secondary_clicked();
                        if response.enabled() && !entries.is_empty() {
                            if let Some(command) = toolkit::menu::context_over(ui, response.id.with("context-menu"), at, &entries) {
                                events.push(Event { command: command.into_owned(), body: body() });
                            }
                        } else if at.is_some()
                            && let Some(command) = source.ports.get("on_context").and_then(Value::as_str)
                        {
                            events.push(Event { command: command.into(), body: body() });
                        }
                    }
                    "field" | "toggle" => {
                        let mut properties = json!({"text":text(node,"label"),"placeholder":text(node,"placeholder"),"password":node.ports.get("password")});
                        if node.family == "field" {
                            for name in ["search", "enabled", "invalid", "rows", "field_style"] {
                                if let Some(value) = node.ports.get(name) {
                                    properties[name] = value.clone();
                                }
                            }
                        }
                        let widget=Widget::new(&key,&node.family,"",node.ports["value"].clone()).with_properties(properties);
                        for intent in self.widgets.widget(ui,&widget,&json!({})) {
                            let port=if intent.action=="submit" {"on_submit"} else {"on_change"};
                            if let Some(command)=node.ports.get(port).and_then(Value::as_str) {
                                events.push(Event{command:command.into(),body:json!({"scene":self.tree.name,"node":id,"kind":if intent.action=="submit" {"submit"} else {"change"},"value":intent.value})});
                            }
                        }
                    }
                    "drawing" => {
                        crate::drawing::show(ui, &key, node);
                    }
                    "image" => {
                        if text(node,"src")=="brand:cyclops" {
                            let size=image_extent(node);let w=size.x;let h=size.y;
                            ui.add(egui::Image::from_bytes("bytes://viu/cyclops.svg",include_bytes!("../../../share/brand/logos/alien-cyclops.svg").as_slice()).fit_to_exact_size(Vec2::new(w,h)));
                        } else if let Some(icon)=self.scene_icon(node) {
                            let size=image_extent(node);let w=size.x;let h=size.y;
                            let colour=node_colour(ui.ctx(),node).unwrap_or(ui.visuals().text_color());
                            ui.add(icon.image(ui.ctx(),colour).fit_to_exact_size(Vec2::new(w,h)));
                        } else if text(node,"src").starts_with("raster:") {
                            let size=image_extent(node);let w=size.x;let h=size.y;
                            ui.allocate_ui(Vec2::new(w,h), |ui| {
                                self.scene_images.draw(ui,id,&json!({"phase":"ready","handle":text(node,"src"),"scene_size":[w,h]}));
                            });
                        }
                    }
                    "spacer" => {
                        ui.add_space(num(node,"size").unwrap_or_else(|| toolkit::chrome::Chrome::of(ui.ctx()).style.space_md as f32));
                    }
                    "list" => {
                        let horizontal = text(node, "flow") == "horizontal";
                        let wrapping = text(node, "flow") == "wrap";
                        let lists=self.measurement_nodes.as_ref().unwrap().2.clone();let empty=crate::templates::ListData::default();let data=lists.get(id).unwrap_or(&empty);
                        let list_rows = rows(node);
                        let scroll_request = node.ports.get("scroll_to").cloned().unwrap_or(Value::Null);
                        let request_key = ui.scope_id().with((&key, "scroll-request"));
                        let scroll_target = if ui.ctx().data(|d| d.get_temp::<Value>(request_key)).as_ref() != Some(&scroll_request) {
                            ui.ctx().data_mut(|d| d.insert_temp(request_key, scroll_request.clone()));
                            scroll_request["id"].as_str().map(str::to_owned)
                        } else { None };
                        let mut draw = |ui: &mut egui::Ui| {
                            for item in list_rows {
                                if let Some(instance) =
                                    item["id"].as_str().and_then(|id| data.instances.get(id))
                                {
                                    if wrapping {
                                        let template = text(node, "row");
                                        let width = intrinsic_text_width(ui, &instance[template], instance, &self.tree.model, &mut self.numbers, false, 0);
                                        // Reserve the compound tile before drawing its subtree,
                                        // so the outer placer can wrap at the viewport edge.
                                        ui.allocate_ui_with_layout(Vec2::new(width, num(node, "row_height").unwrap_or_else(|| toolkit::chrome::Chrome::of(ui.ctx()).style.control_small as f32)), egui::Layout::top_down(egui::Align::Min), |ui| {
                                            self.node(ui, template, instance, Some((id, node, item)), depth + 1, events);
                                        });
                                    } else {
                                        let top = ui.cursor().min;
                                        self.node(
                                            ui,
                                            text(node, "row"),
                                            instance,
                                            Some((id, node, item)),
                                            depth + 1,
                                            events,
                                        );
                                        if item["id"].as_str() == scroll_target.as_deref() && scroll_target.is_some() {
                                            ui.scroll_to_rect_animation(egui::Rect::from_min_max(top, egui::pos2(ui.max_rect().right(), ui.cursor().min.y)), Some(egui::Align::Center), egui::style::ScrollAnimation::none());
                                        }
                                    }
                                    if let Some(c)=&mut capture {
                                        let row_key=format!("{}#{}",item["id"].as_str().unwrap_or_default(),text(node,"row"));
                                        if let Some(rect)=self.list_part_rect(&row_key) {
                                            let item_id=item["id"].as_str().unwrap_or("row");
                                            if c.row(item_id,*rect,ui.clip_rect(),Some(item["selected"]==true)) {
                                                for (id, node) in instance.iter() {
                                                    if node.ports.get("__design_caption")==Some(&Value::Bool(true)) && let Some(rect)=self.list_part_rect(&format!("{item_id}#{id}")) {
                                                        c.secondary_text(*rect);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        };
                        if wrapping {
                            let gap = num(node, "gap").unwrap_or(0.);
                            ui.scope(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::splat(gap);
                                ui.horizontal_wrapped(|ui| draw(ui));
                            });
                        } else if horizontal {
                            ui.horizontal(|ui| draw(ui));
                        } else if node.ports.get("scroll")==Some(&Value::Bool(false)) {
                            draw(ui);
                        } else {
                            let viewport=node.ports.get("viewport")==Some(&Value::Bool(true));
                            let shown=egui::ScrollArea::vertical()
                                .max_height(if viewport {ui.available_height()} else {280.0})
                                .auto_shrink(if viewport {[false, false]} else {[true, true]})
                                .stick_to_bottom(node.ports.get("stick_to_bottom")==Some(&Value::Bool(true)))
                                .id_salt(id)
                                .show(ui, |ui| draw(ui));
                            #[cfg(test)]
                            self.scroll_layouts.push((key.clone(),shown.inner_rect,shown.content_size,shown.state.clamped_offset().y));
                            let _=shown;
                        }
                    }
                    "row" | "column" => {
                        if text(node,"packing")=="toolbar" {
                            ui.spacing_mut().item_spacing=ui.ctx().global_style().spacing.item_spacing;
                            ui.allocate_ui_with_layout(ui.available_size_before_wrap(),egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let end=text(node,"end");
                                if nodes.get(end).is_some_and(|n|n.ports.get("hidden")!=Some(&json!(true))) {
                                    self.node(ui,end,nodes,route,depth+1,events);
                                    ui.add_space(toolkit::chrome::Chrome::of(ui.ctx()).style.space_md as f32);
                                }
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    ui.set_clip_rect(ui.max_rect().intersect(ui.clip_rect()));
                                    let flex=text(node,"flex");
                                    let reserve=nodes.get(flex).filter(|n|n.ports.get("hidden")!=Some(&json!(true))).map_or(0.0, |_|80.0+ui.spacing().item_spacing.x);
                                    for child in children(node).filter(|c|*c!=end) {
                                        let n=&nodes[child];
                                        if n.ports.get("hidden")==Some(&json!(true)) {continue;}
                                        if node.ports.get("fit").and_then(Value::as_array).is_some_and(|items|items.iter().any(|v|v==child)) {
                                            let width=Widget::decode(&n.ports["definition"]).and_then(|widget| widget.intrinsic_width(ui,&self.tree.model));
                                            if width.is_ok_and(|width| ui.available_width()<width+ui.spacing().item_spacing.x+reserve) {continue;}
                                        }
                                        if child==flex {
                                            let width=(ui.available_width()-2.0).clamp(80.0,220.0);
                                            let area=egui::Rect::from_min_size(ui.cursor().min,egui::vec2(width,finite_available_height(ui)));
                                            self.child_rect(ui,child,area,nodes,route,depth,events);
                                            ui.allocate_rect(area,egui::Sense::hover());
                                        } else {self.node(ui,child,nodes,route,depth+1,events);}
                                    }
                                });
                            });
                            return;
                        }
                        if ["options","tools"].contains(&text(node,"bar")) {
                            let mut draw=|ui:&mut egui::Ui| {
                                for child in children(node) {self.node(ui,child,nodes,route,depth+1,events);}
                            };
                            if text(node,"bar")=="options" {toolkit::bars::options(ui,&mut draw);}else{toolkit::bars::scrolling_tools(ui,&mut draw);}
                            return;
                        }
                        let is_list_row = route.is_some_and(|(_, list, _)| text(list, "row") == id);
                        let has_row_button = is_list_row && has_button(node, nodes, 0);
                        let list_row_hit = has_row_button
                            .then(|| {
                                // Register before the children so their hits take priority.
                                // Set the final extent on the same Ui without adding a tab stop.
                                let origin = ui.available_rect_before_wrap().min;
                                ui.new_child(egui::UiBuilder::new()
                                    .id_salt("list-row-click")
                                    .max_rect(egui::Rect::from_min_max(origin, origin))
                                    .sense(Sense::click()))
                            });
                        let background = scene_paint(ui.ctx(),text(node,"background")).unwrap_or(Color32::TRANSPARENT);
                        let radial_shape = ui.painter().add(egui::Shape::Noop);
                        let frame_width = num(node,"width").or(num(node,"min_width")).or_else(|| (node.ports.get("fill")==Some(&Value::Bool(true)) || num(node,"grow").unwrap_or(0.)>0. || num(node,"shrink").unwrap_or(0.)>0. || num(node,"basis").unwrap_or(0.)>0.).then(||ui.available_width())).map(|width|constrained_width(node,width));
                        let bound_width=num(node,"width").or_else(||(node.ports.get("fill")==Some(&Value::Bool(true)) || num(node,"grow").unwrap_or(0.)>0. || num(node,"shrink").unwrap_or(0.)>0. || num(node,"basis").unwrap_or(0.)>0.).then(||ui.available_width().max(num(node,"min_width").unwrap_or(0.)))).map(|width|constrained_width(node,width));
                        let frame = egui::Frame::new()
                            .fill(Color32::TRANSPARENT)
                            .corner_radius(num(node, "radius").unwrap_or(0.0));
                        let mut response = padded_frame(frame, ui, node, |ui| {
                                if let Some(width)=frame_width {
                                    let inner=(width-scene_padding(node,"padding_left")-scene_padding(node,"padding_right")).max(0.);
                                    ui.set_min_width(inner);
                                }
                                if let Some(width)=bound_width {
                                    let inner=(width-scene_padding(node,"padding_left")-scene_padding(node,"padding_right")).max(0.);
                                    ui.set_max_width(inner);

                                }
                                if let Some(height) = num(node, "height") {
                                    ui.set_min_height(height);
                                }
                                if children(node).next().is_none() {
                                    ui.allocate_space(Vec2::new(
                                        num(node, "min_width")
                                            .or(num(node, "width"))
                                            .unwrap_or(0.0),
                                        num(node, "height").unwrap_or(0.0),
                                    ));
                                }
                                let assigned_height = assignment.and_then(HeightAssignment::height);
                                let inner_height = if let Some(HeightAssignment::Flex(height)) = assignment {
                                    Some(unpadded_height(node,height))
                                } else {
                                    column_inner_height(node, assigned_height)
                                };
                                let flex_height = inner_height.filter(|_| self.column_grows(node,nodes));
                                let stretch_last=flex_height.is_none() && node.ports.get("stretch_last")==Some(&Value::Bool(true));
                                let last_key=stretch_last.then(||layout_height_key(ui,node,&key,ui.available_width(),self.frame_palette));
                                let previous_last=last_key.and_then(|k|measure_get::<(f32,f32)>(ui,k));
                                let last=if stretch_last {children(node).filter(|c|nodes.get(*c).is_some_and(|n|n.ports.get("hidden")!=Some(&Value::Bool(true)))).last()}else{None};
                                let greedy = if node.family == "row" {
                                    self.greedy_children(node, nodes)
                                } else {
                                    Vec::new()
                                };
                                let lone_fill = lone_fill_starves(node, nodes, &greedy);
                                let mut last_natural=0.;
                                let mut last_layout_growth=0.;
                                let mut draw = |ui: &mut egui::Ui| {
                                    if let Some(height) = flex_height {
                                        self.draw_flex_column(ui,node,nodes,route,depth,events,(id,&key),height);
                                        return;
                                    }
                                    for child in children(node) {
                                        if Some(child)!=last {self.node(ui,child,nodes,route,depth+1,events);continue;}
                                        let old=self.stretch_heights.get(child).copied();
                                        let mut assigned=false;
                                        if let Some((content,natural))=previous_last.filter(|_|num(&nodes[child],"height").is_none()) {
                                            let budget=inner_height.unwrap_or(content);
                                            let growth=bounded_layout((budget-content).max(0.),1e6);
                                            if growth>0. {self.natural_heights.remove(child);self.stretch_heights.insert(child.into(),HeightAssignment::Stretch(bounded_layout(natural+growth,1e6)));assigned=true;}
                                        }
                                        // Justification can turn an assignment into real layout space.
                                        // Prefer this passes recorded natural column height in that case.
                                        let actual=ui.scope(|ui|self.node(ui,child,nodes,route,depth+1,events)).response.rect.height();
                                        last_natural=bounded_layout(if assigned{self.natural_heights.get(child).copied().unwrap_or(actual)}else{actual},1e6);
                                        if assigned{last_layout_growth=(actual-last_natural).max(0.);}
                                        restore_height(&mut self.stretch_heights,child,old);
                                    }
                                };
                                if node.family == "row" {
                                    let measured_buttons = children(node).any(|id| {
                                        nodes.get(id).is_some_and(|child| {
                                            child.family == "button"
                                                && child.ports.get("hidden") != Some(&Value::Bool(true))
                                        })
                                    });
                                    if !row_measurable(node,nodes,0) {

                                    if node.ports.get("wrap").and_then(Value::as_bool)==Some(true) {
                                        ui.horizontal_wrapped(|ui| {
                                            for child in children(node) {
                                                let Some(control)=nodes.get(child) else {continue};
                                                if control.ports.get("hidden")==Some(&Value::Bool(true)){continue;}
                                                if node.ports.get("native_spacing")==Some(&Value::Bool(true)) && control.family=="control" {
                                                    match Widget::decode(&control.ports["definition"]) {
                                                        Ok(widget)=>for intent in self.widgets.widget_inline(ui,&widget,&self.tree.model) {
                                                            if let Some(command)=control.ports.get("on_intent").and_then(Value::as_str){events.push(Event::from_control_intent(command,&self.tree.name,&widget,&self.tree.model,&intent));}
                                                        },
                                                        Err(error)=>{ui.colored_label(Color32::RED,error);}
                                                    }
                                                } else {self.node(ui,child,nodes,route,depth+1,events);}
                                            }
                                        });
                                    } else if text(node,"justify")=="between" && node.ports.get("equal_height")!=Some(&Value::Bool(true)) {
                                        let active:Vec<_>=children(node).filter(|child|nodes.get(*child).is_some_and(|n|n.ports.get("hidden").and_then(Value::as_bool)!=Some(true))).collect();
                                        ui.horizontal(|ui| {if let Some(first)=active.first(){self.node(ui,first,nodes,route,depth+1,events);ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{for child in active.iter().skip(1).rev(){self.node(ui,child,nodes,route,depth+1,events);}});}});
                                    } else if children(node).any(|child|nodes.get(child).is_some_and(|n|num(n,"grow").unwrap_or(0.)>0. || n.ports.get("fill")==Some(&Value::Bool(true)))) {
                                        let active:Vec<_>=children(node).filter(|child|nodes.get(*child).is_some_and(|n|n.ports.get("hidden").and_then(Value::as_bool)!=Some(true))).collect();
                                        let child_grow = |n: &Node| {
                                            num(n, "grow")
                                                .filter(|v| *v > 0.)
                                                .unwrap_or(if n.ports.get("fill") == Some(&Value::Bool(true)) {
                                                    1.
                                                } else {
                                                    0.
                                                })
                                        };
                                        // Natural fixed cells (for example arrows) keep their width.
                                        // Cache that measurement so the grow budget includes it on the
                                        // settling pass, without a duplicate control/event traversal.
                                        let row_id = ui.scope_id();
                                        let fixed: Vec<f32> = active.iter().map(|child| {
                                            let n = &nodes[*child];
                                            if child_grow(n) > 0. { return 0.; }
                                            num(n,"width").or(num(n,"min_width")).unwrap_or_else(|| {
                                                if n.family == "control" {
                                                    Widget::decode(&n.ports["definition"]).and_then(|w|w.intrinsic_width(ui,&self.tree.model)).unwrap_or(0.)
                                                } else {
                                                    ui.ctx().data(|d|d.get_temp::<f32>(row_id.with(("fixed-width",child)))).unwrap_or(0.)
                                                }
                                            })
                                        }).collect();
                                        let weight: f32 = active.iter().map(|child|child_grow(&nodes[*child]).max(0.)).sum();
                                        let remaining = (ui.available_width()-fixed.iter().sum::<f32>()-ui.spacing().item_spacing.x*active.len().saturating_sub(1) as f32).max(0.);
                                        let mut cells = |ui: &mut egui::Ui| for (i,child) in active.iter().enumerate() {
                                            let grow = child_grow(&nodes[*child]);
                                            let width = if grow > 0. { remaining*grow/weight } else { fixed[i] };
                                            let cell = row_id.with(("cross-size",child));
                                            let height = ui.ctx().data(|d|d.get_temp::<f32>(cell)).unwrap_or(0.);
                                            let actual = if grow <= 0. {
                                                let response = ui.allocate_ui(egui::vec2(width,height),|ui|self.node(ui,child,nodes,route,depth+1,events));
                                                let measured = response.response.rect.width();
                                                let width_key = row_id.with(("fixed-width",child));
                                                let previous = ui.ctx().data(|d|d.get_temp::<f32>(width_key)).unwrap_or(0.);
                                                if (previous-measured).abs() > 0.01 {
                                                    ui.ctx().data_mut(|d|d.insert_temp(width_key,measured));
                                                    ui.ctx().request_repaint();
                                                }
                                                response.response.rect.height()
                                            } else {
                                                // A child's intrinsic minimum must not advance the row
                                                // cursor beyond its weighted allocation. Unbreakable
                                                // nested content is clipped to that cell's horizontal edge.
                                                let (rect,_) = ui.allocate_exact_size(egui::vec2(width,height),Sense::hover());
                                                let mut cell_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
                                                cell_ui.set_min_width(width);
                                                cell_ui.set_max_width(width);
                                                cell_ui.set_clip_rect(ui.clip_rect().intersect(egui::Rect::from_min_max(rect.min,egui::pos2(rect.right(),ui.clip_rect().bottom()))));
                                                self.cell_node(ui,&mut cell_ui,child,nodes,route,depth+1,events);
                                                cell_ui.min_rect().height()
                                            };
                                            if (height-actual).abs() > 0.01 {
                                                ui.ctx().data_mut(|d|d.insert_temp(cell,actual));
                                                ui.ctx().request_repaint();
                                            }
                                        };
                                        if text(node,"align")=="center" {egui::Grid::new((&key,"cross-center")).num_columns(active.len()).min_col_width(0.).min_row_height(0.).spacing(ui.spacing().item_spacing).striped(false).show(ui,|ui|cells(ui));} else {ui.horizontal_top(|ui|cells(ui));}
                                    } else if text(node,"align")=="end" {
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|for child in children(node).collect::<Vec<_>>().into_iter().rev(){self.node(ui,child,nodes,route,depth+1,events);});
                                    } else if let Some(height) = num(node, "height") {
 ui.allocate_ui_with_layout(Vec2::new(ui.available_width(),height),egui::Layout::left_to_right(egui::Align::Center),|ui|draw(ui));
 } else { ui.horizontal(|ui| draw(ui)); }
                                    } else                                     if node.ports.get("wrap").and_then(Value::as_bool)==Some(true) && node.ports.get("equal_height")!=Some(&Value::Bool(true)) && (node.ports.get("native_spacing")!=Some(&Value::Bool(true)) || node.ports.contains_key("cross_align")) {
                                        let origin=ui.available_rect_before_wrap().min;let available=bounded_layout(ui.available_width(),1e6);let gap=ui.spacing().item_spacing;
                                        let active:Vec<_>=children(node).filter(|c|nodes.get(*c).is_some_and(|n|n.ports.get("hidden")!=Some(&Value::Bool(true)))).collect();
                                        let sizes:Vec<egui::Vec2>=active.iter().map(|c|{let old=ui.ctx().data(|d|d.get_temp::<egui::Vec2>(ui.scope_id().with((&key,"wrap-size",c)))).unwrap_or_default();egui::vec2(if nodes[*c].ports.get("fill")==Some(&Value::Bool(true)){available}else{intrinsic_text_width(ui,&nodes[*c],nodes,&self.tree.model,&mut self.numbers,false,0).min(available)},old.y)}).collect();
                                        let mut rows:Vec<Vec<usize>>=vec![];let mut current=vec![];let mut used=0.;
                                        for (i,size) in sizes.iter().enumerate(){if !current.is_empty() && used+size.x>available+0.01{rows.push(std::mem::take(&mut current));used=0.;}current.push(i);used+=size.x+gap.x;}
                                        if !current.is_empty(){rows.push(current);}
                                        let mut y=origin.y;let mut total_width=0.0_f32;
                                        for row in rows {
                                            let cross=row.iter().map(|i|sizes[*i].y).fold(0.0_f32,f32::max);let mut x=origin.x;let mut actual_height=0.0_f32;
                                            for i in row {
                                                let child=active[i];let size=sizes[i];let top=y+match cross_align(node,"center"){"center"=>(cross-size.y).max(0.)/2.,"end"=>(cross-size.y).max(0.),_=>0.};
                                                let rect=egui::Rect::from_min_size(egui::pos2(x,top),egui::vec2(size.x,finite_available_height(ui).max(size.y)));
                                                let mut cell=ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));cell.set_clip_rect(ui.clip_rect().intersect(egui::Rect::from_min_max(egui::pos2(rect.left(),ui.clip_rect().top()),egui::pos2(rect.right(),ui.clip_rect().bottom()))));
                                                self.cell_node(ui,&mut cell,child,nodes,route,depth+1,events);let actual=cell.min_rect().size();
                                                ui.ctx().data_mut(|d|{d.insert_temp(ui.scope_id().with((&key,"wrap-size",child)),actual);});
                                                if (actual.y-size.y).abs()>0.01{ui.ctx().request_discard("wrapped compound height");}
                                                actual_height=actual_height.max(actual.y);x+=size.x+gap.x;
                                            }
                                            total_width=total_width.max(x-origin.x-gap.x);y+=actual_height+gap.y;
                                        }
                                        let height=(y-origin.y-gap.y).max(0.);
                                        ui.allocate_space(egui::vec2(if node.ports.get("fill")==Some(&Value::Bool(true)){available}else{total_width},height));
                                    } else if node.ports.get("wrap").and_then(Value::as_bool)==Some(true) && node.ports.get("equal_height")!=Some(&Value::Bool(true)) {
                                        ui.horizontal_wrapped(|ui| {
                                            for child in children(node) {
                                                let Some(control)=nodes.get(child) else {continue};
                                                if control.ports.get("hidden")==Some(&Value::Bool(true)){continue;}
                                                if node.ports.get("native_spacing")==Some(&Value::Bool(true)) && control.family=="control" {
                                                    match Widget::decode(&control.ports["definition"]) {
                                                        Ok(widget)=>for intent in self.widgets.widget_inline(ui,&widget,&self.tree.model) {
                                                            if let Some(command)=control.ports.get("on_intent").and_then(Value::as_str){events.push(Event::from_control_intent(command,&self.tree.name,&widget,&self.tree.model,&intent));}
                                                        },
                                                        Err(error)=>{ui.colored_label(Color32::RED,error);}
                                                    }
                                                } else {self.node(ui,child,nodes,route,depth+1,events);}
                                            }
                                        });
                                    } else if text(node,"justify")=="between" && (node.ports.contains_key("cross_align") || between_fill_starves(&greedy)) && node.ports.get("equal_height")!=Some(&Value::Bool(true)) {
                                        let active:Vec<_>=children(node).filter(|child|nodes.get(*child).is_some_and(|n|n.ports.get("hidden").and_then(Value::as_bool)!=Some(true))).collect();
                                        let fill_count=active.iter().filter(|c|nodes[**c].ports.get("fill")==Some(&Value::Bool(true))).count();
                                        let fixed:f32=active.iter().filter(|c|nodes[**c].ports.get("fill")!=Some(&Value::Bool(true))).map(|c|intrinsic_text_width(ui,&nodes[*c],nodes,&self.tree.model,&mut self.numbers,false,0)).sum();
                                        let sizes:Vec<egui::Vec2>=active.iter().map(|child|{let old=ui.ctx().data(|d|d.get_temp::<egui::Vec2>(ui.scope_id().with((&key,"between-size",child)))).unwrap_or_default();egui::vec2(if nodes[*child].ports.get("fill")==Some(&Value::Bool(true)){(bounded_layout(ui.available_width(),1e6)-fixed-ui.spacing().item_spacing.x*active.len().saturating_sub(1) as f32).max(0.)/fill_count.max(1) as f32}else{intrinsic_text_width(ui,&nodes[*child],nodes,&self.tree.model,&mut self.numbers,false,0)},old.y)}).collect();
                                        let available=bounded_layout(ui.available_width(),1e6);
                                        let gap=ui.spacing().item_spacing.x;let split_gap=(available-sizes.iter().map(|s|s.x).sum::<f32>()-gap*active.len().saturating_sub(1) as f32).max(0.);
                                        let cross=sizes.iter().map(|s|s.y).fold(0.0_f32,f32::max);
                                        let origin=ui.available_rect_before_wrap().min;
                                        let mut x=origin.x;
                                        let mut height=0.0_f32;
                                        for (index,(child,size)) in active.iter().zip(&sizes).enumerate() {
                                            let rect=egui::Rect::from_min_size(egui::pos2(x,origin.y+match cross_align(node,"center"){"start"=>0.,"end"=>cross-size.y,_=>(cross-size.y)/2.}),*size);
                                            let measure=egui::Rect::from_min_size(rect.min,egui::vec2(size.x,finite_available_height(ui).max(size.y)));
                                            let mut cell=ui.new_child(egui::UiBuilder::new().max_rect(measure).layout(egui::Layout::top_down(egui::Align::Min)));
                                            cell.set_clip_rect(ui.clip_rect().intersect(measure));
                                            self.cell_node(ui,&mut cell,child,nodes,route,depth+1,events);
                                            let actual=cell.min_rect().size();

                                            if (actual.y-size.y).abs()>0.01 {ui.ctx().data_mut(|d|d.insert_temp(ui.scope_id().with((&key,"between-size",child)),actual));ui.ctx().request_discard("scene layout measurement");}
                                            height=height.max(actual.y);
                                            x+=size.x+gap;if index==0{x+=split_gap;}
                                        }
                                        ui.allocate_space(egui::vec2(available,height));
                                    } else if text(node,"justify")=="between" && node.ports.get("equal_height")!=Some(&Value::Bool(true)) {
                                        ui.horizontal(|ui|{let active:Vec<_>=children(node).filter(|c|nodes.get(*c).is_some_and(|n|n.ports.get("hidden")!=Some(&Value::Bool(true)))).collect();if let Some(first)=active.first(){self.node(ui,first,nodes,route,depth+1,events);ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|for child in active.iter().skip(1).rev(){self.node(ui,child,nodes,route,depth+1,events);});}});
                                    } else if node.ports.get("equal_height")==Some(&Value::Bool(true))
                                        || node.ports.contains_key("cross_align")
                                        || measured_buttons
                                        || children(node).any(|c|nodes.get(c).is_some_and(|n|n.ports.get("hidden")!=Some(&Value::Bool(true)) && ["grow","shrink","basis"].iter().any(|p|num(n,p).unwrap_or(0.)>0.)))
                                        // Sibling fills must share the row before any child is drawn.
                                        || children(node)
                                            .filter_map(|child| nodes.get(child))
                                            .filter(|child| {
                                                child.ports.get("hidden") != Some(&Value::Bool(true))
                                                    && child.ports.get("fill") == Some(&Value::Bool(true))
                                            })
                                            .nth(1)
                                            .is_some()
                                        || children(node)
                                            .filter_map(|child| nodes.get(child))
                                            .any(|child| {
                                                child.family == "control"
                                                    && child.ports.get("hidden")
                                                        != Some(&Value::Bool(true))
                                                    && child.ports.get("fill")
                                                        == Some(&Value::Bool(true))
                                            })
                                        || lone_fill
                                    {
                                        let active:Vec<_>=children(node).filter(|c|nodes.get(*c).is_some_and(|n|n.ports.get("hidden")!=Some(&Value::Bool(true)))).collect();
                                        let available=(bounded_layout(ui.available_width(),1e6)-ui.spacing().item_spacing.x*active.len().saturating_sub(1) as f32).max(0.);
                                        let natural:Vec<f32>=active.iter().map(|c|intrinsic_text_width(ui,&nodes[*c],nodes,&self.tree.model,&mut self.numbers,false,0)).collect();
                                        let minimum:Vec<f32>=active.iter().map(|c|intrinsic_text_width(ui,&nodes[*c],nodes,&self.tree.model,&mut self.numbers,true,0)).collect();
                                        let has_grow=active.iter().any(|c|num(&nodes[*c],"grow").unwrap_or(0.)>0.);
                                        let grow:Vec<f32>=active.iter().map(|c|bounded_layout(num(&nodes[*c],"grow").filter(|v|*v>0.).unwrap_or(if nodes[*c].ports.get("fill")==Some(&Value::Bool(true)){1.}else{0.}),1000.)).collect();
                                        let mut widths:Vec<f32>=active.iter().enumerate().map(|(i,c)|num(&nodes[*c],"basis").map(|n|bounded_layout(n,available)).unwrap_or(if grow[i]>0. {0.}else{natural[i]})).collect();
                                        let extra=(available-widths.iter().sum::<f32>()).max(0.);
                                        let total_grow=grow.iter().sum::<f32>();
                                        if total_grow>0. {for i in 0..widths.len() {widths[i]+=extra*grow[i]/total_grow;}}
                                        for _ in 0..active.len().min(32) {
                                            let excess=(widths.iter().sum::<f32>()-available).max(0.);if excess<0.01 {break;}
                                            let weights:Vec<f32>=active.iter().enumerate().map(|(i,c)|if widths[i]>minimum[i]+0.01 {bounded_layout(num(&nodes[*c],"shrink").unwrap_or(0.),1000.)*natural[i].max(1.)}else{0.}).collect();
                                            let total=weights.iter().sum::<f32>();if total<=0. {break;}
                                            for i in 0..widths.len() {widths[i]=(widths[i]-excess*weights[i]/total).max(minimum[i].min(widths[i]));}
                                        }
                                        // Explicit bases reserve a bounded budget, even without grow.
                                        let fixed: f32=active.iter().enumerate().filter(|(_,c)|!nodes[**c].ports.contains_key("basis")).map(|(i,_)|widths[i]).sum();
                                        let based: f32=active.iter().enumerate().filter(|(_,c)|nodes[**c].ports.contains_key("basis")).map(|(i,_)|widths[i]).sum();
                                        let budget=(available-fixed).max(0.);
                                        if based>budget && based>0. {for (i,c) in active.iter().enumerate() {if nodes[*c].ports.contains_key("basis") {widths[i]*=budget/based;}}}
                                        for (i,c) in active.iter().enumerate() {widths[i]=widths[i].max(num(&nodes[*c],"min_width").unwrap_or(0.)).min(num(&nodes[*c],"max_width").unwrap_or(1e6));}
                                        let origin=ui.available_rect_before_wrap().min;let row_id=ui.scope_id();
                                        let equal=node.ports.get("equal_height")==Some(&Value::Bool(true));
                                        let equal_keys:Vec<_>=if equal{active.iter().zip(&widths).map(|(c,w)|layout_height_key(ui,&nodes[*c],&format!("{key}/{c}"),*w,self.frame_palette)).collect()}else{Vec::new()};
                                        let cross_min = if measured_buttons || lone_fill || node.ports.contains_key("cross_align") {
                                            num(node, "height")
                                                .unwrap_or(0.)
                                                .max(num(node, "min_height").map_or(0., |h| unpadded_height(node, h)))
                                        } else {
                                            0.
                                        };
                                        let cross=active.iter().enumerate().map(|(i,c)|if equal{measure_get::<f32>(ui,equal_keys[i]).unwrap_or(0.)}else{ui.ctx().data(|d|d.get_temp::<f32>(row_id.with(("flex-height",c)))).unwrap_or(0.)}).fold(cross_min,f32::max);
                                        let cross=if equal{bounded_layout(cross,1e6)}else{cross};
                                        let cross=match assignment {
                                            Some(HeightAssignment::Flex(height)) if cross_align(node,text(node,"align"))=="stretch" =>
                                                unpadded_height(node,height),
                                            // A row given a column flex height places its children within it.
                                            Some(HeightAssignment::Flex(height)) if matches!(cross_align(node,text(node,"align")),"center"|"end") =>
                                                cross.max(unpadded_height(node,height)),
                                            _=>cross,
                                        };
                                        let occupied=widths.iter().sum::<f32>()+ui.spacing().item_spacing.x*active.len().saturating_sub(1) as f32;
                                        let mut x=origin.x+if text(node,"align")=="end"{(bounded_layout(ui.available_width(),1e6)-occupied).max(0.)}else{0.};let mut height=0.0_f32;
                                        for (i,(child,width)) in active.iter().zip(&widths).enumerate() {
                                            let cache=if equal{equal_keys[i]}else{row_id.with(("flex-height",child))};let previous=if equal{measure_get::<f32>(ui,cache).unwrap_or(0.)}else{ui.ctx().data(|d|d.get_temp::<f32>(cache)).unwrap_or(0.)};
                                            let top=origin.y+match if node.ports.get("equal_height")==Some(&Value::Bool(true)){"start"}else{cross_align(node,if text(node,"align")=="center" || (!has_grow && text(node,"align")!="stretch"){"center"}else{"start"})}{"center"=>(cross-previous).max(0.)/2.,"end"=>(cross-previous).max(0.),_=>0.};
                                            let rect=egui::Rect::from_min_size(egui::pos2(x,top),egui::vec2(*width,finite_available_height(ui).max(previous)));
                                            let mut cell=ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
                                            cell.set_max_width(*width);
                                            cell.set_clip_rect(ui.clip_rect().intersect(egui::Rect::from_min_max(egui::pos2(x,ui.clip_rect().top()),egui::pos2(x+width,ui.clip_rect().bottom()))));
                                            let stretch=(equal || cross_align(node,text(node,"align"))=="stretch") && num(&nodes[*child],"height").is_none();
                                            if stretch {if equal{self.natural_heights.remove(*child);}self.stretch_heights.insert((*child).into(),HeightAssignment::Stretch(if equal{bounded_layout(cross,1e6)}else{cross}));}
                                            if nodes[*child].family=="spacer"{cell.allocate_space(egui::vec2(*width,0.));self.geometry.insert((*child).into(),egui::Rect::from_min_size(rect.min,egui::vec2(*width,0.)));}else{self.cell_node(ui,&mut cell,child,nodes,route,depth+1,events);}
                                            if stretch {self.stretch_heights.remove(*child);}
                                            let actual=cell.min_rect().height();
                                            let natural=if equal{bounded_layout(if stretch{self.natural_heights.get(*child).copied().unwrap_or(actual)}else{actual},1e6)}else if stretch{self.natural_heights.get(*child).copied().unwrap_or(actual)}else{actual};
                                            if (natural-previous).abs()>0.01 || (equal && measure_get::<f32>(ui,cache).is_none()) {if equal{measure_put(ui,cache,natural);}else{ui.ctx().data_mut(|d|d.insert_temp(cache,natural));}ui.ctx().request_discard("flex cross size");}

                                            height=height.max(actual);x+=width+ui.spacing().item_spacing.x;
                                        }
                                        ui.allocate_space(egui::vec2(if node.ports.get("fill")==Some(&Value::Bool(true)) || total_grow>0. || text(node,"align")=="end"{bounded_layout(ui.available_width(),1e6)}else{occupied},height));
                                    } else if text(node,"align")=="baseline" && children(node).filter(|c|nodes.get(*c).is_some_and(|n|n.ports.get("hidden")!=Some(&Value::Bool(true)))).all(|c|nodes.get(c).is_some_and(|n|n.family=="text")) {
                                        let active:Vec<_>=children(node).filter(|c|nodes.get(*c).is_some_and(|n|n.ports.get("hidden")!=Some(&Value::Bool(true)))).collect();
                                        let bases:Vec<f32>=active.iter().map(|c|text_baseline(ui,&nodes[*c],&mut self.numbers)).collect();
                                        let baseline=bases.iter().copied().fold(0.0_f32,f32::max);let origin=ui.available_rect_before_wrap().min;let mut x=origin.x;let mut height=0.0_f32;
                                        for (child,base) in active.iter().zip(bases) {let width=intrinsic_text_width(ui,&nodes[*child],nodes,&self.tree.model,&mut self.numbers,false,0);let offset=baseline-base;let pos=egui::pos2(x,origin.y+offset);let mut cell=ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(pos,egui::vec2(width,finite_available_height(ui)))).layout(egui::Layout::top_down(egui::Align::Min)));self.cell_node(ui,&mut cell,child,nodes,route,depth+1,events);height=height.max(offset+cell.min_rect().height());x+=width+ui.spacing().item_spacing.x;}
                                        ui.allocate_space(egui::vec2((x-origin.x-ui.spacing().item_spacing.x).max(0.),height));
                                    } else if text(node,"align")=="end" {
                                        ui.with_layout(egui::Layout::right_to_left(match cross_align(node,"center"){"start"=>egui::Align::Min,"end"=>egui::Align::Max,_=>egui::Align::Center}),|ui|for child in children(node).collect::<Vec<_>>().into_iter().rev(){self.node(ui,child,nodes,route,depth+1,events);});
                                    } else if let Some(height) = num(node, "height") {
 ui.allocate_ui_with_layout(Vec2::new(ui.available_width(),height),egui::Layout::left_to_right(egui::Align::Center),|ui|draw(ui));
 } else { ui.horizontal(|ui| draw(ui)); }
                                } else if node.ports.get("scroll")==Some(&Value::Bool(true)) {
                                    let scroll=egui::ScrollArea::vertical()
                                        .id_salt(&key)
                                        .auto_shrink([node.ports.get("fill")!=Some(&Value::Bool(true)),true])
                                        .min_scrolled_height(0.0)
                                        .max_height(flex_height.unwrap_or_else(||ui.available_height()));
                                    let overflow_key=ui.scope_id().with((&key,"scroll-overflow"));
                                    let overflow_before=ui.data(|d| d.get_temp::<bool>(overflow_key)).unwrap_or(false);
                                    let gutter=overflow_before.then(||ui.spacing().scroll.allocated_width());
                                    let show=|ui: &mut egui::Ui| {
                                        toolkit::pane_scroll::show_viewport(ui,scroll,gutter,|ui,_| { ui.vertical(|ui| draw(ui)); })
                                    };
                                    let shown=if background==Color32::TRANSPARENT {
                                        show(ui)
                                    } else {
                                        ui.scope_builder(egui::UiBuilder::new().scope_id(ui.scope_id())
                                            .ui_stack_info(toolkit::pane_scroll::surface(background)),show).inner
                                    };
                                    let overflow=shown.content_size.y>shown.inner_rect.height().ceil();
                                    if overflow!=overflow_before {
                                        ui.data_mut(|d| d.insert_temp(overflow_key,overflow));
                                        ui.ctx().request_discard("scene scroll gutter");
                                    }
                                    if let Some(c) = &mut capture {
                                        c.scroll(ui, &shown, children(node));
                                    }
                                    #[cfg(test)]
                                    self.scroll_layouts.push((key.clone(),shown.inner_rect,shown.content_size,shown.state.clamped_offset().y));
                                    if flex_height.is_none() {
                                        self.natural_heights.insert(id.into(),shown.content_size.y+scene_padding(node,"padding_top")+scene_padding(node,"padding_bottom"));
                                    }


                                } else {
                                    let mode=text(node,"justify");
                                    let centre=flex_height.is_none() && !stretch_last && matches!(mode,"center"|"end"|"between"|"around"|"evenly") && (!matches!(mode,"between"|"around"|"evenly") || children(node).filter(|c|nodes.get(*c).is_some_and(|n|n.ports.get("hidden")!=Some(&Value::Bool(true)))).all(|c|nodes.get(c).is_some_and(|n|n.family=="text"))) && inner_height.is_some_and(|h|h.is_finite());
                                    let count=children(node).filter(|c|nodes.get(*c).is_some_and(|n|n.ports.get("hidden")!=Some(&Value::Bool(true)))).count();
                                    let old_gap=ui.spacing().item_spacing.y;let mut extra=0.;
                                    let cache = ui.scope_id().with((&key,"column-content-height"));
                                    if centre {
                                        let content = ui.ctx().data_mut(|d| d.get_temp::<f32>(cache)).unwrap_or(0.);
                                        if content>0. {let height=inner_height.unwrap_or(ui.available_height());let free=(height-content).max(0.);let leading=match mode{"end"=>free,"between"=>{extra=if count>1{free/(count-1) as f32}else{0.};0.},"around"=>{extra=free/count.max(1) as f32;extra/2.},"evenly"=>{extra=free/(count+1) as f32;extra},_=>free/2.};if leading>0.{ui.add_space(leading);}ui.spacing_mut().item_spacing.y=old_gap+extra;}
                                    }
                                    let content = if text(node,"align")=="center" { ui.vertical_centered(|ui| draw(ui)) } else { ui.vertical(|ui| draw(ui)) }.response.rect.height()-extra*count.saturating_sub(1) as f32;
                                    // Remove real layout growth introduced by the assigned last childs justify.
                                    let content=(content-last_layout_growth).max(0.);
                                    if let Some(cache)=last_key {let measured=(bounded_layout(content,1e6),last_natural);if previous_last.is_none_or(|p|(p.0-measured.0).abs()>0.01 || (p.1-measured.1).abs()>0.01){measure_put(ui,cache,measured);ui.ctx().request_discard("last child natural height");}}
                                    if flex_height.is_none() {
                                        self.natural_heights.insert(id.into(),content+scene_padding(node,"padding_top")+scene_padding(node,"padding_bottom"));
                                    }
                                    ui.spacing_mut().item_spacing.y=old_gap;
                                    if centre {
                                        let changed=ui.ctx().data_mut(|d| {
                                            let old=d.get_temp::<f32>(cache);
                                            d.insert_temp(cache,content);
                                            old.is_none_or(|old|(old-content).abs()>0.01)
                                        });
                                        if changed {ui.ctx().request_discard("scene layout measurement");}
                                    }
                                }
                            })
                            .response;
                        if let Some(width)=bound_width {response.rect.max.x=response.rect.min.x+constrained_width(node,width);}
                        if let Some(assignment)=assignment {
                            assignment.apply(&mut response.rect);
                        }
                        if !node.ports.contains_key("background_radials") {let mut background_rect=response.rect;if let Some(a)=node.ports.get("background_inset").and_then(Value::as_array).filter(|a|a.len()==4){let v:Vec<f32>=a.iter().map(|v|bounded_layout(v.as_f64().unwrap_or(0.) as f32,1e6)).collect();background_rect.min+=egui::vec2(v[3],v[0]);background_rect.max-=egui::vec2(v[1],v[2]);background_rect.max=background_rect.max.max(background_rect.min);}ui.painter().set(radial_shape,egui::Shape::rect_filled(background_rect,num(node,"radius").unwrap_or(0.),background));}
                        if let Some(radials)=node.ports.get("background_radials") { ui.painter().set(radial_shape,self.backdrops.shape(ui.ctx(),&key,response.rect,background,radials)); }
                        if is_list_row
                            || node.ports.contains_key("on_click")
                            || node.ports.contains_key("on_hover")
                            || node.ports.contains_key("on_leave")
                        {
                            let hit = if let Some(mut row) = list_row_hit {
                                row.expand_to_include_rect(response.rect);
                                let hit = row.unique_id();
                                drop(row);
                                ui.ctx().read_response(hit).expect("list row hit area")
                            } else {
                                ui.interact(response.rect, response.id.with("click"), Sense::click())
                            };
                            // In a list every click sends the command of the list, so
                            // the whole row is one button.
                            let button = match route {
                                Some((_, list, _)) => list.ports.contains_key("on_click") && text(list, "row") == id,
                                None => node.ports.contains_key("on_click"),
                            };
                            if button {
                                hit.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, hit.enabled(), clickable_name(node, nodes, route.is_some())));
                            }
                            if hit.has_focus() && hit.enabled() {
                                let chrome = toolkit::chrome::Chrome::of(ui.ctx());
                                let radius = num(node, "radius").unwrap_or(chrome.style.control_radius as f32);
                                toolkit::chrome::control_focus_ring(ui, response.rect, radius, &chrome);
                            }
                            if (hit.hovered() || has_row_button && hit.contains_pointer())
                                && !ui.input(|i| i.pointer.any_down())
                                && let Some(hover) = scene_paint(ui.ctx(),text(node,"hover")) {
                                ui.painter().set(radial_shape,egui::Shape::rect_filled(response.rect,num(node,"radius").unwrap_or(0.),hover));
                            }
                            let on_press = node.ports.get("activate_on_press") == Some(&Value::Bool(true));
                            let pointer_press = on_press && hit.hovered() && ui.input(|i| i.pointer.primary_pressed());
                            if pointer_press
                                || (hit.clicked() && (!on_press || !ui.input(|i| i.pointer.button_released(egui::PointerButton::Primary)))) {
                                let start = events.len();
                                route_event(&self.tree.name, id, node, route, events);
                                if pointer_press {
                                    for event in &mut events[start..] { event.body["activation"] = json!("pointer"); }
                                }
                            }
                            let body = |kind| {
                                let mut body = json!({"scene":self.tree.name,"node":route.map_or(id, |(id,_,_)| id),"kind":kind});
                                if let Some((_,_,item)) = route { body["item"] = item.clone(); }
                                body
                            };
                            let hover_id = hit.id.with("hover-enter");
                            // Remember drag-over: releasing on a title must not
                            // switch menus until the pointer leaves and re-enters.
                            // This is per-pass state: a future host discarding a
                            // hover pass must preserve its events or replay entry.
                            let was = ui.ctx().data_mut(|d| {
                                let was = d.get_temp::<bool>(hover_id).unwrap_or(false);
                                d.insert_temp(hover_id, hit.hovered());
                                was
                            });
                            if was && !hit.hovered() && let Some(command) = node.ports.get("on_leave").and_then(Value::as_str) {
                                events.push(Event { command: command.into(), body: body("leave") });
                            }
                            if hit.hovered() && !was && !ui.input(|i| i.pointer.any_down()) && let Some(command) = node.ports.get("on_hover").and_then(Value::as_str) {
                                events.push(Event { command: command.into(), body: body("hover") });
                            }
                        }
                    }
                    _ => {
                        ui.colored_label(
                            Color32::RED,
                            format!("Unsupported widget: {}", node.family),
                        );
                    }
                }
            })
            .response;
        if let Some(assignment) = assignment {
            assignment.apply(&mut response.rect);
        }
        if matches!(node.family.as_str(), "column" | "row")
            && let Some(width) = num(node, "width").or_else(|| {
                (node.ports.get("fill") == Some(&Value::Bool(true))
                    || num(node, "grow").unwrap_or(0.) > 0.
                    || num(node, "shrink").unwrap_or(0.) > 0.
                    || num(node, "basis").unwrap_or(0.) > 0.)
                    .then(|| allocated.width().max(num(node, "min_width").unwrap_or(0.)))
            })
        {
            response.rect.max.x = response.rect.min.x + constrained_width(node, width);
        }
        let row_context = route.filter(|(_, list, _)| text(list, "row") == id);
        let own_context =
            crate::native_menu::has_context_menu(node) || node.ports.contains_key("on_context");
        let (owner, source) = if !own_context {
            row_context.map_or((id, &**node), |(list_id, list, _)| (list_id, list))
        } else {
            (id, &**node)
        };
        if response.enabled()
            && node.family != "button"
            && (crate::native_menu::has_context_menu(source)
                || source.ports.contains_key("on_context"))
        {
            let entries = context_entries(source);
            let at = ui
                .input(|i| {
                    i.pointer
                        .secondary_clicked()
                        .then(|| i.pointer.interact_pos())
                        .flatten()
                })
                .filter(|pos| {
                    !self.context_claimed
                        && response.rect.intersect(ui.clip_rect()).contains(*pos)
                        && ui.ctx().layer_id_at(*pos) == Some(ui.layer_id())
                });
            self.context_claimed |= at.is_some();
            let item = route.map(|(_, _, item)| item);
            if entries.is_empty() {
                if at.is_some()
                    && let Some(command) = source.ports.get("on_context").and_then(Value::as_str)
                {
                    events.push(Event {
                        command: command.into(),
                        body: context_body(&self.tree.name, owner, item),
                    });
                }
            } else if let Some(command) =
                toolkit::menu::context_over(ui, response.id.with("context-menu"), at, &entries)
            {
                events.push(Event {
                    command: command.into_owned(),
                    body: item.map_or_else(
                        || json!({}),
                        |item| context_body(&self.tree.name, owner, Some(item)),
                    ),
                });
            }
        }
        if !matches!(node.family.as_str(), "dock" | "button") {
            paint_outline(ui, node, response.rect);
        }
        if let Some(accessibility_id) = accessibility_id {
            ui.ctx().accesskit_node_builder(accessibility_id, |node| {
                node.set_author_id(key.clone());
                node.set_bounds(egui::accesskit::Rect {
                    x0: response.rect.left() as f64,
                    y0: response.rect.top() as f64,
                    x1: response.rect.right() as f64,
                    y1: response.rect.bottom() as f64,
                });
            });
        }
        let bounds = if node.family == "dock" {
            allocated
        } else {
            response.rect
        };
        if node.family != "control" {
            self.geometry.insert(key, bounds);
        }
        if let Some(layout) = &mut self.layout
            && !ui.is_sizing_pass()
        {
            let bounds = if node.family == "control" {
                node.ports
                    .get("definition")
                    .and_then(|definition| definition["id"].as_str())
                    .and_then(|id| self.widgets.geometry.get(id))
                    .copied()
                    .unwrap_or(bounds)
            } else {
                bounds
            };
            let rect = ui
                .ctx()
                .layer_transform_to_global(ui.layer_id())
                .unwrap_or_default()
                .mul_rect(bounds.intersect(ui.clip_rect()));
            if let Some((list_id, list, item)) = route {
                if let Some(item) = item["id"].as_str() {
                    // Include the template root in the row node map and use
                    // its painted box as the enclosing row.
                    if text(list, "row") == id {
                        layout.row_node(list_id, item, id, true, rect);
                    }
                    layout.row_node(list_id, item, id, false, rect);
                }
            } else {
                layout.node(id, rect);
            }
        }
        // Template instances do not have a unique scene id. Internal control
        // children likewise have no scene node and are deliberately omitted.
        if self.collect_widget_rects && route.is_none() {
            let rect = if node.family == "control" {
                node.ports
                    .get("definition")
                    .and_then(|v| v["id"].as_str())
                    .and_then(|id| self.widgets.geometry.get(id))
                    .copied()
            } else {
                self.geometry.get(id).copied()
            };
            if let Some(rect) = rect.filter(|r| r.is_finite()) {
                let definition = node.ports.get("definition");
                let enabled = ui.is_enabled()
                    && node.ports.get("enabled") != Some(&Value::Bool(false))
                    && definition.is_none_or(|v| v["properties"]["enabled"] != false);
                let row = crate::widget_rects::WidgetRect {
                    id: id.into(),
                    kind: definition
                        .and_then(|v| v["kind"].as_str())
                        .unwrap_or(&node.family)
                        .into(),
                    label: node
                        .ports
                        .get("label")
                        .or_else(|| node.ports.get("text"))
                        .or_else(|| definition.and_then(|v| v.get("label")))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    rect,
                    clip: ui.clip_rect(),
                    enabled,
                    focused: false,
                    parts: capture.map(|c| Box::new(c.finish(ui, rect, &node.family))),
                };
                self.widget_rects.push(row);
            }
        }
    }

    fn column_grows(&self, node: &Node, nodes: &BTreeMap<String, Node>) -> bool {
        node.family == "column"
            && column_children(node, nodes)
                .any(|(id, child)| self.column_child_visible(id, child) && grows(child))
    }

    /// For each child that a row draws, whether it takes all the room it is
    /// given. In a row that is not measured, only these families fill, and a
    /// width of the child's own comes before its `fill`.
    fn greedy_children(&self, node: &Node, nodes: &BTreeMap<String, Node>) -> Vec<bool> {
        children(node)
            .filter_map(|id| Some((id, nodes.get(id)?)))
            .filter(|(id, child)| {
                child.ports.get("hidden") != Some(&Value::Bool(true))
                    && self.column_child_visible(id, child)
            })
            .map(|(_, child)| {
                matches!(child.family.as_str(), "text" | "row" | "column" | "control")
                    // A titled group draws its own frame, without a fill.
                    && text(child, "group_title").is_empty()
                    && child.ports.get("fill") == Some(&Value::Bool(true))
                    && ["width", "min_width", "max_width"]
                        .iter()
                        .all(|port| num(child, port).is_none())
            })
            .collect()
    }

    fn column_child_visible(&self, id: &str, node: &Node) -> bool {
        !self.overlays.contains(id)
            && node
                .ports
                .get("slot_only")
                .and_then(Value::as_str)
                .is_none_or(|slot| self.slots.contains_key(slot))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "passes the scene traversal context"
    )]
    fn draw_flex_column(
        &mut self,
        ui: &mut egui::Ui,
        node: &Node,
        nodes: &BTreeMap<String, Node>,
        route: Option<(&str, &Node, &Value)>,
        depth: usize,
        events: &mut Vec<Event>,
        (parent_id, key): (&str, &str),
        height: f32,
    ) {
        let area = ui.available_rect_before_wrap();
        let cells: Vec<_> = column_children(node, nodes)
            .filter(|(id, child)| self.column_child_visible(id, child))
            .map(|(id, child)| {
                let cache = layout_height_key(
                    ui,
                    child,
                    &format!("{key}/{id}"),
                    area.width(),
                    self.frame_palette,
                )
                .with("column-basis");
                let basis = num(child, "basis").or_else(|| measure_get(ui, cache));
                (id, child, cache, basis)
            })
            .collect();
        let gap = ui.spacing().item_spacing.y;
        let gaps = gap * cells.len().saturating_sub(1) as f32;
        let available = (height - gaps).max(0.);
        let mut sizes: Vec<_> = cells
            .iter()
            .map(|(_, child, _, basis)| FlexHeight::new(child, basis.unwrap_or(0.)))
            .collect();
        // The first pass for a new intrinsic size draws normally and records
        // the bases. Each child is traversed once per pass.
        let measured = cells.iter().all(|(_, _, _, basis)| basis.is_some());
        let mut y = area.top();
        let mut spacing = gap;
        if measured {
            distribute_heights(&mut sizes, available);
            let free = (available - sizes.iter().map(|cell| cell.height).sum::<f32>()).max(0.);
            let (leading, extra) = match text(node, "justify") {
                "center" => (free / 2., 0.),
                "end" => (free, 0.),
                "between" if cells.len() > 1 => (0., free / (cells.len() - 1) as f32),
                "around" => (
                    free / (2 * cells.len().max(1)) as f32,
                    free / cells.len().max(1) as f32,
                ),
                "evenly" => {
                    let space = free / (cells.len() + 1) as f32;
                    (space, space)
                }
                _ => (0., 0.),
            };
            y += leading;
            spacing += extra;
        }
        let mut natural = gaps;
        for ((id, child, cache, basis), size) in cells.into_iter().zip(sizes) {
            let cell_height = if measured {
                size.height
            } else {
                // A child that fills its space must not be measured, and
                // remembered, above its own maximum.
                (area.bottom() - y).max(0.).min(size.max)
            };
            let rect = egui::Rect::from_min_size(
                egui::pos2(area.left(), y),
                egui::vec2(area.width(), cell_height),
            );
            let mut cell = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(id)
                    .max_rect(rect)
                    .layout(*ui.layout()),
            );
            let assignment = if measured {
                Some(HeightAssignment::Flex(cell_height))
            } else {
                basis.is_none().then_some(HeightAssignment::Measure)
            };
            let old = assignment
                .and_then(|assignment| self.stretch_heights.insert(id.into(), assignment));
            if measured && child.ports.get("clip") != Some(&Value::Bool(false)) {
                let clip = ui.clip_rect();
                cell.set_clip_rect(clip.intersect(egui::Rect::from_min_max(
                    egui::pos2(clip.left(), rect.top()),
                    egui::pos2(clip.right(), rect.bottom()),
                )));
            }
            self.cell_node(ui, &mut cell, id, nodes, route, depth + 1, events);
            if assignment.is_some() {
                restore_height(&mut self.stretch_heights, id, old);
            }
            let actual = cell.min_rect();
            let used = if measured {
                cell_height
            } else {
                let natural = bounded_layout(actual.height(), 1e6);
                if basis.is_none() {
                    measure_put(ui, cache, natural);
                }
                natural
            };
            ui.advance_cursor_after_rect(egui::Rect::from_min_max(
                egui::pos2(actual.left(), y),
                egui::pos2(actual.right(), y + used),
            ));
            natural += basis.unwrap_or(used).clamp(size.min, size.max);
            y += used + spacing;
        }
        if !measured {
            ui.ctx().request_discard("column flex basis");
            // A discard can be dropped once the frame has used its passes;
            // an idle window must still get the measured frame.
            ui.ctx().request_repaint();
        }
        natural += scene_padding(node, "padding_top") + scene_padding(node, "padding_bottom");
        self.natural_heights.insert(parent_id.into(), natural);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "scene node renderers share one traversal signature"
    )]
    fn child_rect(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        rect: egui::Rect,
        nodes: &BTreeMap<String, Node>,
        route: Option<(&str, &Node, &Value)>,
        depth: usize,
        events: &mut Vec<Event>,
    ) {
        self.regions
            .insert(id.into(), rect.intersect(ui.clip_rect()));
        if let Some(node) = nodes.get(id)
            && let Some(background) = scene_paint(ui.ctx(), text(node, "background"))
        {
            ui.painter().rect_filled(
                rect.intersect(ui.clip_rect()),
                num(node, "radius").unwrap_or(0.0),
                background,
            );
        }
        let around = self.cell;
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect).id_salt(id), |ui| {
            if nodes.get(id).is_none_or(|node| {
                node.ports.get("clip") != Some(&Value::Bool(false))
                    || num(node, "clip_below")
                        .is_some_and(|width| ui.ctx().content_rect().width() < width)
            }) {
                ui.set_clip_rect(ui.clip_rect().intersect(rect));
                self.cell = None;
            }
            self.node(ui, id, nodes, route, depth + 1, events);
        });
        self.cell = around;
    }

    fn layout_change(&self, node: &Node, id: &str, value: Value, events: &mut Vec<Event>) {
        if let Some(command) = node.ports.get("on_change").and_then(Value::as_str) {
            events.push(Event::from_intent(
                command,
                &self.tree.name,
                Intent::set(id, value),
            ));
        }
    }

    /// Report a measured size once. The app answers with a new scene, which
    /// brings us back here: if it rounds, limits or refuses the size, sending
    /// the same one again on each frame would never let either side rest.
    /// `current` is what the scene holds now, so a later change is sent.
    /// No `value` means the two agree, or nobody is resizing: forget the last
    /// report, so the same size counts as news if they part again.
    #[expect(
        clippy::too_many_arguments,
        reason = "scene node renderers share one traversal signature"
    )]
    fn layout_measured(
        &self,
        ui: &egui::Ui,
        node: &Node,
        key: &str,
        part: &str,
        current: Value,
        value: Option<Value>,
        events: &mut Vec<Event>,
    ) {
        let id = egui::Id::unique((ui.ctx().viewport_id(), key, part, "size-sent"));
        let Some(value) = value else {
            ui.data_mut(|data| data.remove::<(Value, Value)>(id));
            return;
        };
        let now = (current, value);
        if ui.data(|data| data.get_temp::<(Value, Value)>(id)).as_ref() == Some(&now) {
            return;
        }
        self.layout_change(node, key, now.1.clone(), events);
        ui.data_mut(|data| data.insert_temp(id, now));
    }

    /// Native resizable navigation/detail panes. Applications provide every
    /// child and persist the returned fractions; this owns only layout.
    #[expect(
        clippy::too_many_arguments,
        reason = "scene node renderers share one traversal signature"
    )]
    fn panes(
        &mut self,
        ui: &mut egui::Ui,
        key: &str,
        node: &Node,
        nodes: &BTreeMap<String, Node>,
        route: Option<(&str, &Node, &Value)>,
        depth: usize,
        events: &mut Vec<Event>,
    ) {
        if node.ports.get("clip") == Some(&Value::Bool(false)) {
            // Frames may show past the sides; below the panes is the status line.
            let mut clip = ui.ctx().content_rect();
            clip.max.y = clip
                .max
                .y
                .min(ui.clip_rect().bottom())
                .min(ui.available_rect_before_wrap().bottom());
            ui.set_clip_rect(clip);
        }
        let children = children(node).collect::<Vec<_>>();
        let width = ui.available_width();
        let compact = width < num(node, "compact_below").unwrap_or(0.0);
        if node.ports.get("report_compact") == Some(&Value::Bool(true)) {
            let id = egui::Id::unique((ui.ctx().viewport_id(), key, "pane-compact"));
            let changed = ui.data_mut(|data| {
                let changed = data.get_temp::<bool>(id) != Some(compact);
                data.insert_temp(id, compact);
                changed
            });
            if changed {
                self.layout_change(node, key, json!({"compact":compact}), events);
            }
        }
        let mut visible = ["left_visible", "center_visible", "right_visible"]
            .map(|port| node.ports.get(port) != Some(&Value::Bool(false)));
        if visible == [false; 3] {
            visible[1] = true;
        }
        let names = ["left", "center", "right"];
        let open: Vec<_> = names
            .into_iter()
            .zip(visible)
            .filter_map(|(name, visible)| visible.then_some(name))
            .collect();
        let model_focus = text(node, "focus");
        let mut focus = if open.contains(&model_focus) {
            model_focus
        } else if visible[1] {
            "center"
        } else {
            open[0]
        };
        if node.ports.get("keyboard") == Some(&Value::Bool(true)) && !ui.ctx().text_edit_focused() {
            let targets = node.ports.get("focus_targets").cloned().unwrap_or_default();
            // A compact pane is mounted on the frame after its intent is
            // applied. Retake its focus then: the target was absent in the
            // frame that consumed Tab, so egui may have retired that request.
            let marker = egui::Id::unique((ui.ctx().viewport_id(), key, "pane-model-focus"));
            let previous_model = ui.ctx().data_mut(|d| {
                let previous = d.get_temp::<String>(marker);
                d.insert_temp(marker, focus.to_owned());
                previous
            });
            if previous_model.is_some_and(|previous| previous != focus)
                && let Some(target) = targets[focus].as_str()
            {
                if let Some(id) = target.strip_prefix("table:") {
                    toolkit::datatable::focus(ui.ctx(), id);
                } else {
                    ui.memory_mut(|m| m.request_focus(egui::Id::unique(target)));
                }
            }
            let previous = ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab));
            let next =
                !previous && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab));
            if previous || next {
                let count = open.len();
                let at = open.iter().position(|n| *n == focus).unwrap_or(0);
                focus = open[(at + if next { 1 } else { count - 1 }) % count];
                if let Some(target) = targets[focus].as_str() {
                    if let Some(id) = target.strip_prefix("table:") {
                        toolkit::datatable::focus(ui.ctx(), id);
                    } else {
                        ui.memory_mut(|m| m.request_focus(egui::Id::unique(target)));
                    }
                }
            } else {
                for name in &open {
                    if let Some(target) = targets[*name].as_str() {
                        let focused = if let Some(id) = target.strip_prefix("table:") {
                            toolkit::datatable::is_focused(ui.ctx(), id)
                        } else {
                            ui.memory(|m| m.has_focus(egui::Id::unique(target)))
                        };
                        if focused {
                            focus = name;
                            break;
                        }
                    }
                }
            }
            if focus != model_focus {
                self.layout_change(node, key, json!({"focus":focus}), events);
            }
        }
        let pane_ctx = ui.ctx().clone();
        let frame = |which: &str| {
            let child = children[match which {
                "left" => 0,
                "right" => 2,
                _ => 1,
            }];
            if nodes
                .get(child)
                .is_some_and(|node| text(node, "frame") == "sidebar")
            {
                // The card supplies the tint and focus ring. Keep the same
                // outer geometry as panes containing a column of sections.
                return pane_dock_frame(&pane_ctx)
                    .fill(Color32::TRANSPARENT)
                    .stroke(egui::Stroke::new(1.0, Color32::TRANSPARENT));
            }
            let ring = focused_pane_ring(&pane_ctx, text(node, "focus") == which);
            pane_dock_frame(&pane_ctx).stroke(egui::Stroke::new(1.0, ring))
        };
        let left_frame = frame("left");
        let right_frame = frame("right");
        let center_frame = frame("center");
        if compact {
            egui::Panel::top(egui::Id::unique((key, "compact-panes"))).show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (i, label) in ["Left", "Centre", "Right"].into_iter().enumerate() {
                        if !visible[i] {
                            continue;
                        }
                        let name = names[i];
                        let label = node
                            .ports
                            .get("pane_labels")
                            .and_then(|v| v[name].as_str())
                            .unwrap_or(label);
                        if toolkit::selectable(ui, focus == name, label).clicked() {
                            self.layout_change(node, key, json!({"focus":name}), events);
                        }
                    }
                });
            });
            egui::CentralPanel::default()
                .frame(frame(focus))
                .show(ui, |ui| {
                    self.pane(
                        ui,
                        children[if focus == "left" {
                            0
                        } else if focus == "right" {
                            2
                        } else {
                            1
                        }],
                        nodes,
                        route,
                        depth,
                        events,
                    );
                });
            return;
        }
        let narrow = width < num(node, "narrow_below").unwrap_or(0.0);
        // A panel keeps its width in points. The scene gives shares of the window,
        // so place the panels again when its width, or a share, has changed.
        let ports = [
            num(node, "left_fraction").unwrap_or(0.18),
            num(node, "right_fraction").unwrap_or(0.42),
        ];
        let dividers = [
            visible[0] && (visible[1] || visible[2]),
            visible[1] && visible[2],
        ];
        let viewport = ui.ctx().viewport_id();
        let panel_ids = if narrow {
            ["left-narrow", "right-narrow"]
        } else {
            ["left", "right"]
        }
        .map(|side| egui::Id::unique((viewport, key, side)));
        // Whether somebody moves each of these dividers, by pointer or
        // through accessibility. The ID is the one egui gives a panel's edge.
        let resized = std::array::from_fn(|i| {
            if !dividers[i] {
                return false;
            }
            use egui::accesskit::Action;
            let edge = ui
                .scope_id()
                .with_salt(egui::IdSalt::new(panel_ids[i]))
                .with("__resize");
            ui.ctx()
                .read_response(edge)
                .is_some_and(|r| r.dragged() || r.drag_stopped())
                || ui.input(|i| {
                    [Action::Increment, Action::Decrement, Action::SetValue]
                        .into_iter()
                        .any(|action| i.has_accesskit_action_request(edge, action))
                })
        });
        let shares_id = egui::Id::unique((viewport, key, "pane-shares"));
        let last = ui.data(|d| d.get_temp::<PaneShares>(shares_id));
        let near = |a: [f32; 2], b: [f32; 2]| (0..2).all(|i| (a[i] - b[i]).abs() <= 0.005);
        let mut shares = match &last {
            // The scene says what it said before, or repeats a report.
            Some(last)
                if resized != [false, false]
                    || last.ports == ports
                    || near(last.shares, ports)
                    || last.told.iter().any(|told| near(*told, ports)) =>
            {
                last.shares
            }
            _ => ports,
        };
        let place = last.as_ref().is_none_or(|last| {
            (last.width - width).abs() > 0.1
                || last.narrow != narrow
                || last.visible != visible
                || last.shares != shares
        });
        let mut left_panel = egui::Panel::left(panel_ids[0])
            .resizable(true)
            .default_size(width * shares[0])
            .frame(left_frame);
        if narrow {
            let range = node
                .ports
                .get("narrow_left_range")
                .cloned()
                .unwrap_or_default();
            let low = range[0].as_f64().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
            let high = range[1].as_f64().unwrap_or(1.0).clamp(low as f64, 1.0) as f32;
            left_panel = left_panel.size_range(width * low..=width * high);
            if place {
                left_panel = left_panel.exact_size(width * shares[0].clamp(low, high));
            }
        } else if place {
            left_panel = left_panel.exact_size(width * shares[0]);
        }
        let mut measured = shares;
        if dividers[0] {
            let left = left_panel.show(ui, |ui| {
                self.pane(ui, children[0], nodes, route, depth, events)
            });
            measured[0] = left.response.rect.width() / width.max(1.0);
        }
        if dividers[1] {
            let remaining = ui.available_width();
            let mut right_panel = egui::Panel::right(panel_ids[1])
                .resizable(true)
                .default_size(remaining * shares[1])
                .frame(right_frame);
            if narrow {
                let range = node
                    .ports
                    .get("narrow_right_range")
                    .cloned()
                    .unwrap_or_default();
                let low = range[0].as_f64().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
                let high = range[1].as_f64().unwrap_or(1.0).clamp(low as f64, 1.0) as f32;
                right_panel = right_panel.size_range(remaining * low..=remaining * high);
                if place {
                    right_panel = right_panel.exact_size(remaining * shares[1].clamp(low, high));
                }
            } else if place {
                right_panel = right_panel.exact_size(remaining * shares[1]);
            }
            let right = right_panel.show(ui, |ui| {
                self.pane(ui, children[2], nodes, route, depth, events)
            });
            measured[1] = right.response.rect.width() / remaining.max(1.0);
        }
        let (fill, fill_frame) = if visible[1] {
            (1, center_frame)
        } else if visible[2] {
            (2, right_frame)
        } else {
            (0, left_frame)
        };
        egui::CentralPanel::default()
            .frame(fill_frame)
            .show(ui, |ui| {
                self.pane(ui, children[fill], nodes, route, depth, events)
            });
        // Only a drag changes a share. A width that content or a small window
        // forced on a panel is nobody's choice.
        // The left divider also changes what the right share is a share of. In a
        // narrow window the other panel may be held at its limit: leave it.
        if !place {
            for i in 0..2 {
                if resized[i] || (resized[0] && !narrow) {
                    shares[i] = measured[i];
                }
            }
        }
        // The scene answers a report some frames later, when a drag has gone on.
        let moved = !narrow && !near(shares, ports);
        let mut told = last.map(|last| last.told).unwrap_or_default();
        if !moved {
            told.clear();
        } else if told.last() != Some(&shares) {
            if told.len() == 256 {
                told.remove(0);
            }
            told.push(shares);
        }
        ui.data_mut(|d| {
            d.insert_temp(
                shares_id,
                PaneShares {
                    width,
                    narrow,
                    visible,
                    ports,
                    shares,
                    told,
                },
            );
        });
        if !narrow {
            self.layout_measured(
                ui,
                node,
                key,
                "panes",
                json!([
                    node.ports.get("left_fraction"),
                    node.ports.get("right_fraction")
                ]),
                moved.then(|| json!({"left":shares[0],"right":shares[1]})),
                events,
            );
        }
    }

    /// One of `panes`. A panel adds a gap below itself; at the end of a pane it
    /// would push the pane's outline past the bottom, so it is not counted.
    fn pane(
        &mut self,
        ui: &mut egui::Ui,
        child: &str,
        nodes: &BTreeMap<String, Node>,
        route: Option<(&str, &Node, &Value)>,
        depth: usize,
        events: &mut Vec<Event>,
    ) {
        let area = ui.available_rect_before_wrap();
        let frame = ui.stack().frame();
        let right = (area.right() + f32::from(frame.inner_margin.right) + frame.stroke.width)
            .min(ui.clip_rect().right());
        // All siblings start on the same line, including the one touching
        // the rounded window edge.
        let area = toolkit::pane_scroll::pane_area(ui, area);
        let mut inner = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(area)
                .ui_stack_info(toolkit::pane_scroll::boundary(right)),
        );
        self.node(&mut inner, child, nodes, route, depth + 1, events);
        let mut used = inner.min_rect();
        used.max.y = used.max.y.min(area.max.y);
        ui.advance_cursor_after_rect(used);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "scene node renderers share one traversal signature"
    )]
    fn split(
        &mut self,
        ui: &mut egui::Ui,
        key: &str,
        node: &Node,
        nodes: &BTreeMap<String, Node>,
        route: Option<(&str, &Node, &Value)>,
        depth: usize,
        events: &mut Vec<Event>,
    ) {
        let area = ui.available_rect_before_wrap();
        let child = children(node).collect::<Vec<_>>();
        if child.len() != 2 {
            return;
        }
        let active = child
            .iter()
            .filter(|id| {
                nodes
                    .get(**id)
                    .is_some_and(|node| node.ports.get("hidden") != Some(&Value::Bool(true)))
            })
            .copied()
            .collect::<Vec<_>>();
        if active.len() < 2 {
            if let Some(child) = active.first() {
                self.child_rect(ui, child, area, nodes, route, depth, events);
            }
            ui.advance_cursor_after_rect(area);
            return;
        }
        let horizontal = text(node, "axis") != "vertical";
        let divider = num(node, "divider").unwrap_or(6.0).min(
            if horizontal {
                area.width()
            } else {
                area.height()
            }
            .max(0.0),
        );
        let min = num(node, "minimum").unwrap_or(0.1);
        let max = num(node, "maximum").unwrap_or(0.9);
        let ratio = num(node, "ratio").unwrap_or(0.5).clamp(min, max);
        let length = if horizontal {
            area.width()
        } else {
            area.height()
        };
        let first = ((length - divider).max(0.0) * ratio).round();
        let (a, grip, b) = if horizontal {
            let a = egui::Rect::from_min_size(area.min, Vec2::new(first, area.height()));
            let grip = egui::Rect::from_min_size(
                egui::pos2(a.right(), area.top()),
                Vec2::new(divider, area.height()),
            );
            (
                a,
                grip,
                egui::Rect::from_min_max(egui::pos2(grip.right(), area.top()), area.max),
            )
        } else {
            let a = egui::Rect::from_min_size(area.min, Vec2::new(area.width(), first));
            let grip = egui::Rect::from_min_size(
                egui::pos2(area.left(), a.bottom()),
                Vec2::new(area.width(), divider),
            );
            (
                a,
                grip,
                egui::Rect::from_min_max(egui::pos2(area.left(), grip.bottom()), area.max),
            )
        };
        let response = ui.interact(
            grip,
            egui::Id::unique((ui.ctx().viewport_id(), key, "divider")),
            // For the pointer only: no key moves it, so Tab must not stop here.
            Sense::CLICK | Sense::DRAG,
        );
        self.geometry.insert(format!("{key}.divider"), grip);
        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(if horizontal {
                egui::CursorIcon::ResizeHorizontal
            } else {
                egui::CursorIcon::ResizeVertical
            });
        }
        if response.double_clicked() {
            self.layout_change(
                node,
                key,
                json!(0.5f64.clamp(min as f64, max as f64)),
                events,
            );
        } else if response.dragged()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let along = |pos: egui::Pos2| if horizontal { pos.x } else { pos.y };
            // Keep the point of the divider that was under the pointer when
            // the drag began there: (that point, the ratio last sent).
            let drag_id = response.id.with("drag");
            let (held, sent) = ui
                .data(|data| data.get_temp::<(f32, Option<f32>)>(drag_id))
                .filter(|_| !response.drag_started())
                .unwrap_or_else(|| {
                    let press = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
                    (along(press) - along(grip.min), None)
                });
            let offset = along(pointer) - held - along(area.min);
            let ratio = (offset / (length - divider).max(1.0)).clamp(min, max);
            // The app redraws the scene for each ratio, which brings us back
            // here. Sending the same one again would never let that settle.
            if sent != Some(ratio) {
                ui.data_mut(|data| data.insert_temp(drag_id, (held, Some(ratio))));
                self.layout_change(node, key, json!(ratio), events);
            }
        }
        // The grip is the gap between the panes; the resize cursor shows it.
        self.child_rect(ui, child[0], a, nodes, route, depth, events);
        self.child_rect(ui, child[1], b, nodes, route, depth, events);
        ui.allocate_rect(area, Sense::hover());
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "scene node renderers share one traversal signature"
    )]
    fn dock(
        &mut self,
        ui: &mut egui::Ui,
        key: &str,
        node: &Node,
        nodes: &BTreeMap<String, Node>,
        route: Option<(&str, &Node, &Value)>,
        depth: usize,
        events: &mut Vec<Event>,
        mut capture: Option<&mut crate::widget_rects::Capture>,
    ) {
        if let Some(target) = node.ports.get("focus_target").and_then(Value::as_str) {
            let area = ui.max_rect();
            let id = egui::Id::unique(target);
            let back = ui.interact(area, id, Sense::focusable_noninteractive());
            if ui.input(|i| i.pointer.primary_pressed()) && ui.rect_contains_pointer(area) {
                back.request_focus();
            }
            if ui.memory(|m| m.has_focus(id)) {
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        id,
                        egui::EventFilter {
                            tab: true,
                            horizontal_arrows: true,
                            vertical_arrows: true,
                            ..Default::default()
                        },
                    )
                });
            }
        }
        let area = ui.available_rect_before_wrap();
        let mut remaining = area;
        let placements = &node.ports["placements"];
        if node.ports.get("clip") == Some(&Value::Bool(true)) {
            ui.set_clip_rect(ui.clip_rect().intersect(area));
        }
        if node.ports.get("passthrough_single") == Some(&Value::Bool(true)) {
            let visible = children(node)
                .filter(|id| {
                    nodes
                        .get(*id)
                        .is_some_and(|n| n.ports.get("hidden") != Some(&Value::Bool(true)))
                })
                .collect::<Vec<_>>();
            if visible.len() == 1 && placements[visible[0]]["edge"] == "fill" {
                self.node(ui, visible[0], nodes, route, depth + 1, events);
                return;
            }
        }
        for child in children(node) {
            if nodes
                .get(child)
                .is_some_and(|n| n.ports.get("hidden") == Some(&Value::Bool(true)))
            {
                continue;
            }
            // A missing slot normally falls back to the authored dock size.
            // A bare window must also drop that fallback, including child windows.
            if nodes.get(child).is_some_and(|node| {
                matches!(
                    node.ports.get("window_slot").and_then(Value::as_str),
                    Some("window.header" | "window.header.content")
                )
            }) && toolkit::titlebar::hidden(ui.ctx())
            {
                continue;
            }
            if let Some(rect) = nodes
                .get(child)
                .and_then(|node| node.ports.get("window_slot"))
                .and_then(Value::as_str)
                .and_then(|slot| self.slots.get(slot))
                .copied()
            {
                self.child_rect(ui, child, rect, nodes, route, depth, events);
                continue;
            }
            let placement = &placements[child];
            let edge = placement["edge"].as_str().unwrap_or("fill");
            let sidebar = nodes
                .get(child)
                .is_some_and(|node| text(node, "frame") == "sidebar");
            if sidebar && let Some(capture) = capture.as_deref_mut() {
                capture.add(&format!("sidebar-slot/{child}"), remaining, None);
            }
            if edge == "fill" && placement["passthrough"] == true {
                self.node(ui, child, nodes, route, depth + 1, events);
                continue;
            }
            if edge == "fill" && placement["panel"] == true {
                let mut panel_ui = ui.new_child(egui::UiBuilder::new().max_rect(remaining));
                let panel = egui::CentralPanel::default();
                let panel = if placement["frame"] == "native" {
                    panel
                } else {
                    panel.frame(pane_dock_frame(ui.ctx()))
                };
                panel.show(&mut panel_ui, |ui| {
                    self.node(ui, child, nodes, route, depth + 1, events)
                });
                continue;
            }
            if placement["minimum_window_width"]
                .as_f64()
                .is_some_and(|w| (area.width() as f64) < w)
            {
                continue;
            }
            if matches!(edge, "top" | "bottom" | "left" | "right") && placement["panel"] == true {
                let horizontal = matches!(edge, "left" | "right");
                let dimension = if horizontal {
                    area.width()
                } else {
                    area.height()
                };
                let measured = placement["measure"]
                    .as_str()
                    .and_then(|id| nodes.get(id))
                    .and_then(|node| Widget::decode(&node.ports["definition"]).ok())
                    .and_then(|widget| widget.intrinsic_width(ui, &self.tree.model).ok());
                let default_size = measured.unwrap_or_else(|| {
                    placement["size"]
                        .as_f64()
                        .map(|n| n as f32)
                        .unwrap_or_else(|| {
                            dimension * placement["fraction"].as_f64().unwrap_or(0.2) as f32
                        })
                });
                let high = dimension * placement["max_fraction"].as_f64().unwrap_or(0.3) as f32;
                // The width reported below has to pass admission.
                let low = if horizontal && placement["resizable"] == true {
                    dimension * placement["min_fraction"].as_f64().unwrap_or(0.05) as f32
                } else {
                    0.0
                }
                .max(placement["min_size"].as_f64().unwrap_or(0.0) as f32)
                .min(high);
                let mut panel_ui = ui.new_child(egui::UiBuilder::new().max_rect(remaining));
                let id = egui::Id::unique((key, child));
                let panel = match edge {
                    "left" => egui::Panel::left(id),
                    "right" => egui::Panel::right(id),
                    "top" => egui::Panel::top(id),
                    _ => egui::Panel::bottom(id),
                };
                let panel = panel.resizable(placement["resizable"] == true);
                let panel = if placement["size"] == "content" && !horizontal {
                    panel
                } else {
                    panel.default_size(default_size)
                };
                let panel = if placement["exact"] == true {
                    panel.exact_size(default_size)
                } else {
                    panel.size_range(low..=high)
                };
                let panel = if placement["frame"] == "native" {
                    panel
                } else {
                    panel.frame(if horizontal {
                        pane_dock_frame(ui.ctx())
                    } else {
                        toolkit::bars::dock_frame(ui.ctx())
                    })
                };
                let shown = panel.show(&mut panel_ui, |ui| {
                    self.node(ui, child, nodes, route, depth + 1, events)
                });
                if horizontal && placement["resizable"] == true {
                    let fraction = shown.response.rect.width() / area.width().max(1.0);
                    // A saved width under `min_size` is only shown wider. It is
                    // not a resize, so the app keeps its own value.
                    let mut held = placement["fraction"].as_f64().unwrap_or(0.2) as f32;
                    if placement["min_size"].is_number() {
                        held = held.max(low / area.width().max(1.0));
                    }
                    let moved = (fraction - held).abs() > 1.0 / area.width().max(1.0);
                    self.layout_measured(
                        ui,
                        node,
                        key,
                        child,
                        placement["fraction"].clone(),
                        moved.then(|| json!({"child":child,"fraction":serde_json::from_str::<Value>(&fraction.to_string()).expect("finite panel fraction")})),
                        events,
                    );
                }
                remaining = panel_ui.available_rect_before_wrap();
                continue;
            }
            if edge == "fill" && placement["native_panel"] == true {
                egui::CentralPanel::default()
                    .frame(pane_dock_frame(ui.ctx()))
                    .show(ui, |ui| {
                        self.node(ui, child, nodes, route, depth + 1, events)
                    });
                continue;
            }
            if placement["minimum_window_width"]
                .as_f64()
                .is_some_and(|w| (area.width() as f64) < w)
            {
                continue;
            }
            let horizontal = ["left", "right"].contains(&edge);
            if edge == "bottom" && placement["size"] == "content" && placement["measure"] == true {
                let limit =
                    remaining.height() * placement["max_fraction"].as_f64().unwrap_or(1.0) as f32;
                let marker =
                    egui::Id::unique((ui.ctx().viewport_id(), "viu.dock.intrinsic-height"));
                ui.ctx().data_mut(|d| d.insert_temp(marker, limit));
                let mut measure = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt((child, "measure"))
                        .max_rect(remaining)
                        .layout(egui::Layout::top_down(egui::Align::Min))
                        .invisible()
                        .sizing_pass(),
                );
                let focus = self.widgets.hold_focus();
                self.node(
                    &mut measure,
                    child,
                    nodes,
                    route,
                    depth + 1,
                    &mut Vec::new(),
                );
                self.widgets.restore_focus(focus);
                let height = measure.min_rect().height().ceil().min(limit);
                // Content that does not fit moves the panel's own top down.
                let top = remaining.max.y - height;
                let mut panel_ui = ui.new_child(egui::UiBuilder::new().max_rect(remaining));
                let panel = egui::Panel::bottom(egui::Id::unique((key, child, "intrinsic")))
                    .frame(egui::Frame::new())
                    .show_separator_line(placement["separator"] != false)
                    .exact_size(height)
                    .show(&mut panel_ui, |ui| {
                        self.node(ui, child, nodes, route, depth + 1, events);
                    });
                ui.ctx().data_mut(|d| {
                    d.remove::<f32>(marker);
                });
                remaining = panel_ui.available_rect_before_wrap();
                remaining.max.y = remaining.max.y.min(panel.response.rect.top()).min(top);
                continue;
            }
            if edge == "bottom" && placement["size"] == "content" {
                // Reserve the last measured height, then repaint at the new
                // height when live text or typography changes the footer.
                let marker = egui::Id::unique((ui.ctx().viewport_id(), key, child, "dock-height"));
                let height = ui.ctx().data(|d| d.get_temp::<f32>(marker)).unwrap_or(0.0);
                let mut rect = remaining;
                rect.min.y = (rect.max.y - height).max(rect.min.y);
                let mut child_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(rect)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                child_ui.set_clip_rect(remaining.intersect(ui.clip_rect()));
                self.node(&mut child_ui, child, nodes, route, depth + 1, events);
                let measured = child_ui.min_rect().height().min(remaining.height());
                if (measured - height).abs() > 0.1 {
                    ui.ctx().data_mut(|d| d.insert_temp(marker, measured));
                    ui.ctx().request_repaint();
                }
                remaining.max.y = rect.min.y;
                continue;
            }
            // A top strip may follow its intrinsic content height. This keeps
            // forms and search rows correct when live typography changes.
            if edge == "top" && placement["size"] == "content" {
                if let Some(background) = nodes
                    .get(child)
                    .and_then(|node| scene_paint(ui.ctx(), text(node, "background")))
                {
                    ui.painter().rect_filled(remaining, 0.0, background);
                }
                let mut child_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(remaining)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                child_ui.set_clip_rect(remaining.intersect(ui.clip_rect()));
                self.node(&mut child_ui, child, nodes, route, depth + 1, events);
                remaining.min.y = child_ui
                    .min_rect()
                    .bottom()
                    .clamp(remaining.top(), remaining.bottom());
                if placement["native_spacing"] == true {
                    remaining.min.y = (remaining.min.y
                        + ui.ctx().global_style().spacing.item_spacing.y)
                        .min(remaining.max.y);
                }
                continue;
            }
            let dimension = placement["reference_extent"]
                .as_f64()
                .map(|n| n as f32)
                .unwrap_or_else(|| {
                    if horizontal {
                        area.width()
                    } else {
                        area.height()
                    }
                });
            let requested = placement["size"]
                .as_f64()
                .map(|v| v as f32)
                .unwrap_or_else(|| {
                    placement["fraction"].as_f64().unwrap_or(0.2) as f32 * dimension
                });
            if placement["native_panel"] == true && edge != "fill" {
                let name = placement["name"].as_str().unwrap_or(child);
                let panel = match edge {
                    "left" => egui::Panel::left(name),
                    "right" => egui::Panel::right(name),
                    "top" => egui::Panel::top(name),
                    _ => egui::Panel::bottom(name),
                }
                .frame(if sidebar {
                    pane_dock_frame(ui.ctx())
                } else {
                    toolkit::bars::dock_frame(ui.ctx())
                });
                if placement["resizable"] == true {
                    let (_, changed) = toolkit::saved::widgets::panel(
                        ui,
                        name,
                        panel,
                        dimension,
                        placement["fraction"].as_f64().unwrap_or(0.2) as f32,
                        placement["minimum"].as_f64().unwrap_or(0.05) as f32
                            ..=placement["maximum"].as_f64().unwrap_or(0.8) as f32,
                        horizontal,
                        |ui| self.node(ui, child, nodes, route, depth + 1, events),
                    );
                    if let (Some(fraction), Some(command)) =
                        (changed, node.ports["on_change"].as_str())
                    {
                        events.push(Event { command: command.into(), body: json!({"node":key,"kind":"dock","value":{"child":child,"fraction":fraction}}) });
                    }
                } else {
                    panel.resizable(false).exact_size(requested).show(ui, |ui| {
                        self.node(ui, child, nodes, route, depth + 1, events)
                    });
                }
                remaining = ui.available_rect_before_wrap();
                continue;
            }
            let maximum = (if horizontal {
                remaining.width()
            } else {
                remaining.height()
            })
            .max(0.0);
            // A declared largest share bounds a size or a fraction as it bounds a
            // drag: a share of `dimension`, the base of every fraction here.
            let maximum = placement["max_fraction"].as_f64().map_or(maximum, |share| {
                maximum.min((share as f32 * dimension).max(0.0))
            });
            let size = requested.clamp(0.0, maximum);
            let mut rect = remaining;
            match edge {
                "left" => {
                    rect.max.x = rect.min.x + size;
                    remaining.min.x = rect.max.x;
                }
                "right" => {
                    rect.min.x = rect.max.x - size;
                    remaining.max.x = rect.min.x;
                }
                "top" => {
                    rect.max.y = rect.min.y + size;
                    remaining.min.y = rect.max.y;
                }
                "bottom" => {
                    rect.min.y = rect.max.y - size;
                    if placement["__status_height"] == true {
                        use egui::emath::GuiRounding;
                        rect = rect.round_ui();
                    }
                    remaining.max.y = rect.min.y;
                }
                _ => {}
            }
            // Native panels round their outer bounds before placing contents.
            // Keep the neighbouring scene regions on the same layout grid.
            rect = rect.round_ui();
            match edge {
                "left" => remaining.min.x = rect.max.x,
                "right" => remaining.max.x = rect.min.x,
                "top" => remaining.min.y = rect.max.y,
                "bottom" => remaining.max.y = rect.min.y,
                _ => {}
            }
            let assign_fill_height = edge == "fill"
                && nodes
                    .get(child)
                    .is_some_and(|node| self.column_grows(node, nodes));
            let old_height = assign_fill_height
                .then(|| {
                    self.stretch_heights.insert(
                        child.into(),
                        HeightAssignment::Stretch(bounded_layout(rect.height(), 1e6)),
                    )
                })
                .flatten();
            if placement["clip"] == false || placement["clip"] == "vertical" {
                ui.scope_builder(egui::UiBuilder::new().max_rect(rect).id_salt(child), |ui| {
                    if placement["clip"] == "vertical" {
                        let mut clip = ui.clip_rect();
                        clip.min.y = clip.min.y.max(rect.min.y);
                        clip.max.y = clip.max.y.min(rect.max.y);
                        ui.set_clip_rect(clip);
                    }
                    self.node(ui, child, nodes, route, depth + 1, events);
                });
            } else {
                self.child_rect(ui, child, rect, nodes, route, depth, events);
            }
            if assign_fill_height {
                restore_height(&mut self.stretch_heights, child, old_height);
            }

            if edge == "bottom" && placement["__status_height"] == true {
                // The native panel rounds its frame and integer margins after
                // applying live scale. Reserve its painted bounds, rather than
                // leaving a fractional strip between it and the document.
                if let Some(top) = nodes
                    .values()
                    .filter_map(|node| node.ports.get("definition"))
                    .filter(|definition| definition["kind"] == "status-line")
                    .filter_map(|definition| definition["id"].as_str())
                    .filter_map(|id| self.widgets.geometry.get(id))
                    .filter(|bounds| bounds.top() >= rect.top() && bounds.bottom() <= rect.bottom())
                    .map(egui::Rect::top)
                    .min_by(f32::total_cmp)
                {
                    remaining.max.y = top;
                }
            }
            if placement["resizable"] == true && edge != "fill" {
                let line = match edge {
                    "left" => egui::Rect::from_min_max(
                        egui::pos2(rect.right() - 3.0, rect.top()),
                        egui::pos2(rect.right() + 3.0, rect.bottom()),
                    ),
                    "right" => egui::Rect::from_min_max(
                        egui::pos2(rect.left() - 3.0, rect.top()),
                        egui::pos2(rect.left() + 3.0, rect.bottom()),
                    ),
                    "top" => egui::Rect::from_min_max(
                        egui::pos2(rect.left(), rect.bottom() - 3.0),
                        egui::pos2(rect.right(), rect.bottom() + 3.0),
                    ),
                    _ => egui::Rect::from_min_max(
                        egui::pos2(rect.left(), rect.top() - 3.0),
                        egui::pos2(rect.right(), rect.top() + 3.0),
                    ),
                };
                let response = ui.interact(
                    line,
                    egui::Id::unique((ui.ctx().viewport_id(), key, child, "resize")),
                    // For the pointer only, as the divider of a split.
                    Sense::DRAG,
                );
                self.geometry.insert(format!("{child}.divider"), line);
                if response.hovered() || response.dragged() {
                    ui.ctx().set_cursor_icon(if horizontal {
                        egui::CursorIcon::ResizeHorizontal
                    } else {
                        egui::CursorIcon::ResizeVertical
                    });
                }
                if !response.dragged() {
                    self.layout_measured(ui, node, key, child, Value::Null, None, events);
                } else if let Some(pointer) = response.interact_pointer_pos() {
                    let pixels = match edge {
                        "left" => pointer.x - rect.left(),
                        "right" => rect.right() - pointer.x,
                        "top" => pointer.y - rect.top(),
                        _ => rect.bottom() - pointer.y,
                    };
                    let min = placement["min_fraction"].as_f64().unwrap_or(0.05) as f32;
                    let max = placement["max_fraction"].as_f64().unwrap_or(0.8) as f32;
                    let fraction = (pixels / dimension.max(1.0)).clamp(min, max);
                    self.layout_measured(
                        ui,
                        node,
                        key,
                        child,
                        placement["fraction"].clone(),
                        Some(json!({"child":child,"fraction":fraction})),
                        events,
                    );
                }
            }
        }
        ui.allocate_rect(area, Sense::hover());
    }
}

impl Event {
    pub fn from_intent(command: &str, scene: &str, intent: Intent) -> Self {
        Self::with_intent_body(command, scene, &intent.id, intent.encode())
    }

    fn from_control_intent(
        command: &str,
        scene: &str,
        widget: &Widget,
        model: &Value,
        intent: &Intent,
    ) -> Self {
        Self::with_intent_body(
            command,
            scene,
            &intent.id,
            widget.encode_intent(intent, model),
        )
    }

    fn with_intent_body(command: &str, scene: &str, id: &str, mut body: Value) -> Self {
        body["scene"] = json!(scene);
        body["node"] = json!(id);
        Self {
            command: command.into(),
            body,
        }
    }
}

fn validate_controls(
    tree: &ResolvedScene,
    nodes: &BTreeMap<String, Node>,
    families: Option<&BTreeSet<String>>,
) -> Result<(), String> {
    let templates = crate::templates::template_ids(tree);
    if let Some(families) = families {
        for node in nodes.values() {
            let weight = num(node, "weight").unwrap_or(
                if node.ports.get("bold") == Some(&Value::Bool(true)) {
                    700.
                } else {
                    400.
                },
            );
            for port in ["font", "mono_font"] {
                if let Some(name) = node.ports.get(port).and_then(Value::as_str) {
                    let family = toolkit::fonts::optional::family(name, weight);
                    if let egui::FontFamily::Name(name) = family
                        && !families.contains(name.as_ref())
                    {
                        return Err(format!("required font family not bound: {name}"));
                    }
                }
            }
        }
    }
    let mut slots = std::collections::BTreeSet::new();
    for node in nodes.values() {
        if let Some(slot) = node.ports.get("window_slot") {
            let name = slot
                .as_str()
                .filter(|name| !name.is_empty() && name.len() <= 128)
                .ok_or("invalid scene slot name")?;
            if !slots.insert(name) {
                return Err("duplicate scene slot declaration".into());
            }
        }
    }
    for (id, node) in nodes {
        if node
            .ports
            .get("slot_only")
            .is_some_and(|slot| slot.as_str().is_none_or(|name| !slots.contains(name)))
        {
            return Err("slot-only node requires a declared scene slot".into());
        }
        if node.ports.contains_key("window_slot")
            && !nodes
                .values()
                .any(|parent| parent.family == "dock" && children(parent).any(|child| child == id))
        {
            return Err("scene slots must attach a dock child".into());
        }
        match node.family.as_str() {
            "row" if text(node, "packing") == "toolbar" => {
                let kids = children(node).collect::<Vec<_>>();
                for name in ["end", "flex"] {
                    if node
                        .ports
                        .get(name)
                        .is_some_and(|v| v.as_str().is_none_or(|s| !kids.contains(&s)))
                    {
                        return Err("toolbar role must name a child".into());
                    }
                }
                if node
                    .ports
                    .get("fit")
                    .and_then(Value::as_array)
                    .is_some_and(|items| {
                        items.iter().any(|v| {
                            v.as_str().is_none_or(|s| {
                                !kids.contains(&s)
                                    || ![Some("combo"), Some("swatches")].contains(
                                        &tree.nodes[s].ports["definition"]["kind"].as_str(),
                                    )
                            })
                        })
                    })
                {
                    return Err("toolbar fit requires combo or swatches children".into());
                }
            }
            "row" | "column"
                if node
                    .ports
                    .get("bar")
                    .is_some_and(|v| ![Some("options"), Some("tools")].contains(&v.as_str())) =>
            {
                return Err("unknown native bar role".into());
            }
            "band" => {
                band_groups(
                    node,
                    0.0,
                    design::title_band::Alignment::Right,
                    None,
                    &|_, _| Ok(0.0),
                )?;
                for child in children(node) {
                    let group = &node.ports["groups"][child];
                    if group["preferred"] == "content" || group["minimum"] == "content" {
                        let child = &nodes[child];
                        if child.family != "text"
                            && !(child.family == "control"
                                && child.ports.get("definition").is_some_and(|definition| {
                                    matches!(
                                        definition["kind"].as_str(),
                                        Some("label" | "command-bar" | "menubar")
                                    )
                                }))
                        {
                            return Err(
                                "intrinsic band content requires a text or label child".into()
                            );
                        }
                        if child.family == "text" && text(child, "text").len() > 4096 {
                            return Err(
                                "intrinsic band text exceeds the native label budget".into()
                            );
                        }
                    }
                }
            }
            "split" => {
                if children(node).count() != 2
                    || num(node, "minimum").unwrap_or(0.1) > num(node, "maximum").unwrap_or(0.9)
                {
                    return Err(format!(
                        "split {id}: two children and ordered bounds required"
                    ));
                }
            }
            "dock" => {
                let children = children(node).collect::<Vec<_>>();
                let placements = node
                    .ports
                    .get("placements")
                    .and_then(Value::as_object)
                    .ok_or("dock placements must be an object")?;
                if placements.len() != children.len() {
                    return Err(format!("dock {id}: each child requires one placement"));
                }
                let mut fill = 0;
                for (index, child) in children.iter().enumerate() {
                    let p = placements
                        .get(*child)
                        .ok_or("dock child missing placement")?;
                    let edge = p["edge"].as_str().ok_or("dock edge required")?;
                    if !["top", "bottom", "left", "right", "fill"].contains(&edge) {
                        return Err("invalid dock edge".into());
                    }
                    if !p["reference_extent"].is_null()
                        && p["reference_extent"]
                            .as_f64()
                            .is_none_or(|n| !n.is_finite() || n <= 0.0)
                    {
                        return Err("dock reference_extent must be a positive finite number".into());
                    }
                    if edge == "fill" {
                        fill += 1;
                        if index + 1 != children.len() {
                            return Err("dock fill must be last".into());
                        }
                    }
                    for key in [
                        "size",
                        "fraction",
                        "minimum_window_width",
                        "min_size",
                        "min_fraction",
                        "max_fraction",
                    ] {
                        if let Some(v) = p.get(key) {
                            if key == "size" && v == "content" && matches!(edge, "top" | "bottom") {
                                continue;
                            }
                            if matches!(key, "size" | "min_size")
                                && crate::lengths::defaults().token(v).is_some()
                            {
                                continue;
                            }
                            if v.as_f64().is_none_or(|n| {
                                !n.is_finite() || n < 0.0 || (key.contains("fraction") && n > 1.0)
                            }) {
                                return Err(format!("invalid dock {key}"));
                            }
                        }
                    }
                    if p["min_fraction"].as_f64().unwrap_or(0.05)
                        > p["max_fraction"].as_f64().unwrap_or(0.8)
                    {
                        return Err("dock bounds are reversed".into());
                    }
                    if p.get("min_size").is_some()
                        && !(p["panel"] == true && matches!(edge, "left" | "right"))
                    {
                        return Err("dock min_size needs a left or right panel edge".into());
                    }
                    if p.get("resizable").is_some_and(|v| !v.is_boolean()) {
                        return Err("dock resizable must be bool".into());
                    }
                    if p.get("separator").is_some_and(|v| !v.is_boolean()) {
                        return Err("dock separator must be bool".into());
                    }
                }
                if fill != 1 {
                    return Err("dock requires one fill child".into());
                }
            }
            "control" => {
                // Item bindings are checked on each prepared instance,
                // where the definition exists, rather than on its template.
                if templates.contains(id) {
                    continue;
                }
                let widget = Widget::decode(
                    node.ports
                        .get("definition")
                        .ok_or("control definition is required")?,
                )?;
                if &widget.id != id {
                    return Err(format!("control ID {} differs from node {id}", widget.id));
                }
                widget.validate_model(&tree.model)?;
            }
            "image" => {
                for key in ["w", "h"] {
                    if num(node, key).is_some_and(|n| !(1.0..=16384.0).contains(&n)) {
                        return Err(format!("image {id}: {key} must be 1..16384"));
                    }
                }
                if text(node, "src")
                    .strip_prefix("icon:")
                    .and_then(crate::icons::Icon::from_name)
                    .is_none()
                    && !text(node, "src").starts_with("raster:")
                    && text(node, "src") != "brand:cyclops"
                {
                    return Err(format!(
                        "image {id}: expected known icon: or retained raster: source"
                    ));
                }
            }
            "button" => {
                // A template's ports are bound per instance, and checked there.
                if !templates.contains(id) {
                    crate::drag_paths::validate(node.ports.get("drag_paths"))?;
                }
            }
            "text" | "field" | "toggle" | "row" | "column" | "list" | "spacer" | "grid"
            | "drawing" => {}
            "panes" => {
                if children(node).count() != 3 {
                    return Err("panes requires left, center, right children".into());
                }
                for key in ["left_fraction", "right_fraction"] {
                    if num(node, key).is_none_or(|v| !(0.05..=0.95).contains(&v)) {
                        return Err("pane fractions must be 0.05..0.95".into());
                    }
                }
            }
            "sides" => {
                if children(node).count() != 2 {
                    return Err("sides requires left and right children".into());
                }
            }
            "content" => {
                let content: settings::content::Content = serde_json::from_value(
                    node.ports
                        .get("settings")
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                )
                .map_err(|e| e.to_string())?;
                if !content.font.size.is_finite()
                    || !(6.0..=48.0).contains(&content.font.size)
                    || ![1, 2, 4, 8, 16].contains(&content.padding)
                    || content
                        .font
                        .family
                        .as_deref()
                        .is_some_and(|f| !["Inter", "JetBrains Mono"].contains(&f))
                {
                    return Err("invalid prose content settings".into());
                }
            }
            "section" => {
                if let Some(leading) = node.ports.get("leading").and_then(Value::as_str)
                    && (!children(node).any(|child| child == leading)
                        || nodes
                            .get(leading)
                            .is_none_or(|child| child.family != "control"))
                {
                    return Err("section leading must name a control child".into());
                }
                let titles = node
                    .ports
                    .get("titles")
                    .and_then(Value::as_array)
                    .filter(|t| !t.is_empty() && t.len() <= 32)
                    .ok_or("section requires 1..32 titles")?;
                if titles
                    .iter()
                    .any(|t| t.as_str().is_none_or(|s| s.len() > 4096))
                {
                    return Err("invalid section title".into());
                }
            }
            family => return Err(format!("unsupported scene content family {family}")),
        }
    }
    Ok(())
}

fn band_groups(
    node: &Node,
    caption_width: f32,
    caption_side: design::title_band::Alignment,
    ctx: Option<&egui::Context>,
    content_width: &dyn Fn(&str, bool) -> Result<f32, String>,
) -> Result<Vec<design::title_band::Group>, String> {
    use design::title_band::{Alignment, Group};
    let groups = node
        .ports
        .get("groups")
        .and_then(Value::as_object)
        .ok_or("band groups must be an object")?;
    let children = children(node).collect::<Vec<_>>();
    if groups.len() != children.len() {
        return Err("band requires one group per child".into());
    }
    children.into_iter().map(|child|{
        let group=groups.get(child).ok_or("band child missing group")?;
        let length=|name:&str|if group[name]=="window.captions"{Ok(caption_width)}else if group[name]=="content"{content_width(child,false)}else if group[name]=="content.minimum"{content_width(child,true)}else{group[name].as_f64().filter(|n|n.is_finite()&&*n>=0.0&&(*n as f32).is_finite()).map(|n|n as f32).ok_or_else(||format!("band {name} must be a finite nonnegative length, content, or window.captions metric"))};
        let chrome=ctx.map(toolkit::chrome::Chrome::of);
        let align=match group["align"].as_str(){Some("window.captions")=>caption_side,Some("window.menu")=>chrome.as_ref().map_or(Alignment::Left,|c|c.menu_side.alignment()),Some("window.actions")=>chrome.as_ref().map_or(Alignment::Right,|c|c.band.actions.alignment()),Some("window.title")=>chrome.as_ref().map_or(Alignment::Center,|c|c.band.title.alignment(c.band.style.title_alignment())),Some("left")=>Alignment::Left,Some("center")=>Alignment::Center,Some("right")=>Alignment::Right,_=>return Err("band alignment must be left, center, right or a native window alignment".into())};
        let integer=|name:&str|group[name].as_f64().filter(|n|n.is_finite()&&n.fract()==0.0&&(0.0..=255.0).contains(n)).map(|n|n as u8).ok_or_else(||format!("band {name} must be an integer 0..255"));
        let shrink=if group["shrink"].is_null(){None}else{Some(integer("shrink")?)};
        let order=integer("order")?;
        Ok(Group{preferred:length("preferred")?,minimum:length("minimum")?,align,shrink,order})
    }).collect()
}

fn scene_button(
    ui: &egui::Ui,
    node: &Node,
    available: f32,
) -> (
    std::sync::Arc<toolkit::button::SceneButton>,
    toolkit::button::ButtonLayout,
) {
    use toolkit::button::SceneButton;
    let key = natural_size_key(node).with("scene-button");
    let button = measure_get::<std::sync::Arc<SceneButton>>(ui, key).unwrap_or_else(|| {
        let button = std::sync::Arc::new(SceneButton::parse(|key| node.ports.get(key)));
        measure_put(ui, key, button.clone());
        button
    });
    let layout = button.inline_layout(ui, available);
    (button, layout)
}

#[cfg(test)]
mod model_refused_tests {
    use super::*;

    fn diagnostic(message: &str) -> scene::Diagnostic {
        scene::Diagnostic {
            severity: scene::Severity::Warning,
            code: "binding-type".into(),
            line: 7,
            message: message.into(),
        }
    }

    #[test]
    fn refused_model_reads_as_one_line_not_a_debug_dump() {
        let one = model_refused(&[diagnostic(
            "binding evaluation failed for body.divider: binding-type",
        )]);
        assert_eq!(
            one,
            "Display update refused: binding evaluation failed for body.divider: binding-type"
        );
        assert!(!one.contains("Diagnostic {") && !one.contains("severity"));
        let three = model_refused(&[diagnostic("a"), diagnostic("b"), diagnostic("c")]);
        assert_eq!(three, "Display update refused: a (and 2 more)");
        assert_eq!(model_refused(&[]), "Display update refused");
    }

    #[test]
    fn refused_model_leads_with_the_error_and_one_line() {
        let mut error = diagnostic("unknown binding\n  at body.price");
        error.severity = scene::Severity::Error;
        assert_eq!(
            model_refused(&[diagnostic("old binding syntax"), error]),
            "Display update refused: unknown binding (and 1 more)"
        );
        assert_eq!(
            model_refused(&[diagnostic("\n  bad value\nmore")]),
            "Display update refused: bad value"
        );
    }
}

#[cfg(test)]
mod scene_button_tests {
    use super::*;

    #[test]
    fn compound_list_caption_uses_widget_geometry_when_present() {
        let source = "---\nscene: 1\nname: list\ncitizen: test\n---\n```mix\nroot: {widget:text, text: Details}\n```\n";
        let mut view = SceneView::new(source).unwrap();
        let row = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100., 30.));
        let detail = row.shrink(4.);
        view.geometry.insert("one#row".into(), row);
        view.widgets.geometry.insert("one#detail".into(), detail);
        assert_eq!(view.list_part_rect("one#row"), Some(&row));
        assert_eq!(view.list_part_rect("one#detail"), Some(&detail));
    }
    use egui::{Event as InputEvent, PointerButton, RawInput, Rect, Shape};

    fn button_view(ports: &str) -> SceneView {
        SceneView::new(&format!(
            "---\nscene: 1\nname: button-test\ncitizen: test\n---\n```mix\n{{root:{{widget:\"button\",label:\"Remove\",on_click:\"test.remove\",{ports}}}}}\n```\n"
        )).unwrap()
    }

    #[test]
    fn launcher_buttons_follow_each_published_tab_model() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mix = std::env::var_os("MIX_TEST_MIX_EXE").unwrap_or_else(|| "mix".into());
        let output = std::process::Command::new(mix)
            .current_dir(root)
            .args([
                "share/scenes/launcher/applications-test.mix",
                "--tab-models",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let models: Vec<Value> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .filter(|line| line.starts_with('{'))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(models.len(), 4);
        let document =
            scene::parse(include_str!("../../../share/scenes/launcher/scene.mix")).unwrap();
        let mut tree = scene::resolve(&document).unwrap();
        let bindings = scene::bindings::BindingSet::from_resolved(&tree);
        for (model, expected) in models
            .into_iter()
            .zip(["mixviu", "other", "craft", "mixviu"])
        {
            let frame = scene::bindings::reevaluate(&tree, &bindings, "model", &model).unwrap();
            assert!(frame.diagnostics.is_empty(), "{:?}", frame.diagnostics);
            tree = frame.tree;
            for tab in ["mixviu", "other", "craft"] {
                let node = &tree.nodes[&format!("tab_{tab}")];
                assert_eq!(node.family, "button");
                assert_eq!(node.ports["button_style"], "pill");
                assert_eq!(node.ports["selected"], tab == expected);
            }
        }
    }

    #[test]
    fn scene_button_paints_the_panel_face_and_destructive_tone_with_the_authored_icon_size() {
        let theme = toolkit::Theme::embedded();
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &theme);
        let mut view =
            button_view("button_style:\"panel\",tone:\"danger\",icon:\"check\",icon_size:22");
        let cell = theme.design().tables().button.cell(design::ButtonCellKey {
            variant: design::ButtonVariant::Destructive,
            size: design::ButtonSize::Md,
            interaction: design::InteractionState::Resting,
            focus_visible: false,
        });
        let c = cell.pair.surface;
        let expected_fill: egui::Color32 = egui::Rgba::from_rgba_unmultiplied(
            c.red as f32,
            c.green as f32,
            c.blue as f32,
            c.alpha as f32,
        )
        .into();
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            assert!(view.show(ui).is_empty());
        });
        output.textures_delta.clear();
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            Shape::Rect(rect) if rect.fill == expected_fill
                && rect.rect.width() == rect.rect.height()
                && rect.rect.width() >= 22.0
                && rect.corner_radius == egui::CornerRadius::same(cell.radius.round() as u8)
        )));
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            Shape::Rect(rect) if rect.brush.is_some() && rect.rect.size() == egui::Vec2::splat(22.0)
        )));
    }

    #[test]
    fn a_clickable_row_is_a_button_named_by_its_text_or_its_tip() {
        let mut view = SceneView::new(concat!(
            "---\nscene: 1\nname: row-test\ncitizen: test\n---\n```mix\n{",
            "root:{widget:\"column\",children:[\"seven\",\"nested\",\"outer\",\"tip\",\"plain\",\"apps\"]},",
            "seven:{widget:\"row\",on_click:\"test.key\",children:[\"seven_t\"]},",
            "seven_t:{widget:\"text\",text:\"7\"},",
            "nested:{widget:\"row\",on_click:\"test.open\",children:[\"stack\"]},",
            "stack:{widget:\"column\",children:[\"title\",\"gone\",\"when\"]},",
            "title:{widget:\"text\",text:\"Backup\"},",
            "gone:{widget:\"text\",text:\"Hidden\",hidden:true},",
            "when:{widget:\"text\",text:\"\",spans:[{text:\"to\"},{text:\"day\"}]},",
            "outer:{widget:\"row\",on_click:\"test.card\",children:[\"outer_t\",\"inner\"]},",
            "outer_t:{widget:\"text\",text:\"Card\"},",
            "inner:{widget:\"row\",on_click:\"test.close\",children:[\"inner_t\"]},",
            "inner_t:{widget:\"text\",text:\"Close\"},",
            "apps:{widget:\"list\",on_click:\"test.pick\",row:\"app\",row_height:24,rows:[{id:\"one\",cells:[\"Ced\"]},{id:\"two\",cells:[\"Term\"]}]},",
            "app:{widget:\"row\",children:[\"app_t\",\"more\"]},",
            "app_t:{widget:\"text\",text:\"{cells[0]}\"},",
            "more:{widget:\"row\",on_click:\"test.more\",children:[\"more_t\"]},",
            "more_t:{widget:\"text\",text:\"Details\"},",
            "tip:{widget:\"row\",height:20,on_click:\"test.sound\",tooltip:{title:\" \"},tip:{title:\"Sound\"},children:[]},",
            "plain:{widget:\"row\",on_hover:\"test.hover\",children:[\"plain_t\"]},",
            "plain_t:{widget:\"text\",text:\"Only text\"}",
            "}\n```\n"
        ))
        .unwrap();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        let mut buttons = Vec::new();
        for _ in 0..2 {
            let mut output = ctx.run_ui(RawInput::default(), |ui| {
                assert!(view.show(ui).is_empty());
            });
            let update = output.platform_output.accesskit_update.take().unwrap();
            output.textures_delta.clear();
            buttons = update
                .nodes
                .iter()
                .filter(|(_, node)| node.role() == egui::accesskit::Role::Button)
                .map(|(_, node)| node.label().unwrap_or("no name").to_owned())
                .collect();
        }
        buttons.sort();
        assert_eq!(
            buttons,
            [
                "7",
                "Backup today",
                "Card",
                "Ced Details",
                "Close",
                "Sound",
                "Term Details"
            ]
        );
    }

    #[test]
    fn scene_button_refuses_bad_selection_and_offset_without_replacing_the_model() {
        let source = "---\nscene: 1\nname: choice\ncitizen: test\n---\n```mix\nroot: {widget:button,label:Save,selected:\"= $model.on\",outline_offset:\"= $model.gap\"}\n```\n";
        let model = json!({"on":true, "gap":-2});
        let mut view = SceneView::with_model(source, model.clone()).unwrap();
        for (key, value, hint) in [
            ("on", json!(1), "true or false"),
            ("gap", json!(1025), "1024"),
        ] {
            let patch = serde_json::from_value(json!({
                "base":1,"revision":2,"generation":1,
                "operations":[{"op":"set","path":[key],"value":value}]
            }))
            .unwrap();
            let error = view.apply_model_patch(&patch).unwrap_err();
            assert!(error.contains(hint), "{error}");
            assert_eq!(view.tree.model, model);
        }
        view.apply_model(json!({"on":false,"gap":"design.space_md"}))
            .unwrap();
        assert_eq!(view.tree.nodes["root"].ports["selected"], false);
    }

    #[test]
    fn disabled_scene_button_cannot_activate() {
        for enabled in [false, true] {
            let ctx = egui::Context::default();
            toolkit::install(&ctx, &toolkit::Theme::embedded());
            let mut view = button_view(&format!("enabled:{enabled}"));
            let mut hit = Rect::NOTHING;
            ctx.run_ui(RawInput::default(), |ui| {
                assert!(view.show(ui).is_empty());
                hit = view.geometry["root"];
            })
            .drop_without_applying_deltas();
            let mut activation = Vec::new();
            for pressed in [true, false] {
                let pos = hit.center();
                ctx.run_ui(
                    RawInput {
                        events: vec![
                            InputEvent::PointerMoved(pos),
                            InputEvent::PointerButton {
                                pos,
                                button: PointerButton::Primary,
                                pressed,
                                modifiers: Default::default(),
                            },
                        ],
                        ..Default::default()
                    },
                    |ui| activation.extend(view.show(ui)),
                )
                .drop_without_applying_deltas();
            }
            assert_eq!(activation.len(), usize::from(enabled));
            if enabled {
                assert_eq!(activation[0].command, "test.remove");
            }
        }
    }

    #[test]
    fn app_dock_paints_the_authored_outline_offset() {
        let src = "---\nscene: 1\nname: dock-test\ncitizen: test\n---\n```mix\nroot: {widget:dock,children:[body],placements:{body:{edge:fill}},outline:\"#ff00ff\",outline_offset:4}\nbody: {widget:spacer,size:10}\n```\n";
        let mut view = SceneView::new(src).unwrap();
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        let output = ctx.run_ui(Default::default(), |ui| {
            view.show(ui);
        });
        let expected = view.geometry["root"].shrink(0.5).expand(4.);
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            Shape::Rect(r) if r.stroke.color == Color32::MAGENTA && r.rect == expected)));
        output.drop_without_applying_deltas();
    }

    #[test]
    fn scene_button_menu_keeps_the_row_item_through_command_pick() {
        let source = "---\nscene: 1\nname: menu-test\ncitizen: test\n---\n```mix\nroot:{widget:list,rows:[{id:one,cells:[]}],row:item,scroll:false,context_menu:[{id:choose,label:Choose}]}\nitem:{widget:row,children:[action]}\naction:{widget:button,label:More}\n```\n";
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        let mut view = SceneView::new(source).unwrap();
        let mut draw = |events| {
            let mut result = Vec::new();
            ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    result = view.show(ui);
                },
            )
            .drop_without_applying_deltas();
            (view.geometry["one#action"].center(), result)
        };
        let pos = draw(vec![]).0;
        draw(vec![InputEvent::PointerMoved(pos)]);
        for pressed in [true, false] {
            draw(vec![InputEvent::PointerButton {
                pos,
                pressed,
                button: PointerButton::Secondary,
                modifiers: Default::default(),
            }]);
        }
        assert!(toolkit::menu::is_open(&ctx));
        let mut picked = Vec::new();
        for key in [egui::Key::ArrowDown, egui::Key::Enter] {
            picked.extend(
                draw(vec![InputEvent::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }])
                .1,
            );
        }
        assert_eq!(picked.len(), 1, "{picked:?}");
        assert_eq!(picked[0].command, "choose");
        assert_eq!(picked[0].body["node"], "root");
        assert_eq!(picked[0].body["item"]["id"], "one");
    }

    #[test]
    fn scene_button_list_row_and_child_each_get_one_tab_stop() {
        let source = "---\nscene: 1\nname: tab-test\ncitizen: test\n---\n```mix\nroot:{widget:column,children:[list,done]}\nlist:{widget:list,rows:[{id:one,cells:[]}],row:item,scroll:false,on_click:choose}\nitem:{widget:row,children:[action]}\naction:{widget:button,label:More,on_click:more}\ndone:{widget:button,label:Done,on_click:done}\n```\n";
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        let mut view = SceneView::new(source).unwrap();
        let mut draw = |events| {
            ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                },
            )
            .drop_without_applying_deltas();
        };
        draw(vec![]);
        let mut stops = std::collections::HashSet::new();
        for _ in 0..3 {
            draw(
                [true, false]
                    .map(|pressed| InputEvent::Key {
                        key: egui::Key::Tab,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: Default::default(),
                    })
                    .to_vec(),
            );
            assert!(stops.insert(ctx.memory(|m| m.focused()).unwrap()));
        }
    }

    #[test]
    fn scene_button_checks_outline_token_range_after_resolution() {
        let mut view = button_view("outline_offset:\"design.space_md\"");
        let mut style = toolkit::Theme::embedded().style();
        style.space_md = 1025.;
        let error = crate::lengths::Lengths::new(&style)
            .scene(&mut view.tree)
            .unwrap_err();
        assert_eq!(error.code, "port-max");
        assert!(error.message.contains("1024"));
    }
}

fn has_button(node: &Node, nodes: &BTreeMap<String, Node>, depth: usize) -> bool {
    depth < 128
        && (node.family == "button"
            || children(node)
                .filter_map(|child| nodes.get(child))
                .any(|child| has_button(child, nodes, depth + 1)))
}

fn context_entries(node: &Node) -> Vec<toolkit::menu::Entry> {
    node.ports
        .get("context_menu")
        .map_or_else(Vec::new, |items| {
            crate::native_menu::context_entries(items, None)
        })
}

fn context_body(scene: &str, owner: &str, item: Option<&Value>) -> Value {
    let mut body = json!({"scene":scene,"node":owner,"kind":"context"});
    if let Some(item) = item {
        body["item"] = item.clone();
    }
    body
}

fn route_event(
    scene: &str,
    id: &str,
    node: &Node,
    route: Option<(&str, &Node, &Value)>,
    events: &mut Vec<Event>,
) {
    let (route_id, node, item) =
        route.map_or((id, node, None), |(id, node, item)| (id, node, Some(item)));
    if let Some(command) = node.ports.get("on_click").and_then(Value::as_str) {
        let mut body = json!({"scene":scene,"node":route_id,"kind":"click"});
        if let Some(item) = item {
            body["item"] = item.clone();
        }
        events.push(Event {
            command: command.into(),
            body,
        });
    }
}
/// Whether a section header has room for its actions with their labels. If not,
/// they are drawn as icons with the label as the tooltip, clear of the panel menu.
fn section_labels_fit(ui: &egui::Ui, items: &[Value]) -> bool {
    let mut total = 0.0;
    let mut count = 0;
    for item in items {
        if item["separator"] == true {
            total += toolkit::panel::group_gap(ui);
            continue;
        }
        // Without a known icon an action is not drawn.
        let known = item["icon"]
            .as_str()
            .is_some_and(|name| crate::icons::Icon::from_name(name).is_some());
        if !known {
            continue;
        }
        if count > 0 {
            total += toolkit::panel::item_gap(ui);
        }
        count += 1;
        total += if item["children"].is_array() {
            toolkit::button::IconButton::toolbar_side(ui)
        } else {
            toolkit::button::Link::pane_width(ui, item["label"].as_str().unwrap_or(""))
        };
    }
    total <= ui.available_width()
}

fn num(node: &Node, port: &str) -> Option<f32> {
    node.ports.get(port)?.as_f64().map(|n| {
        let v = n as f32;
        if port == "letter_spacing" {
            return v.clamp(-100., 4096.);
        }
        if matches!(
            port,
            "width"
                | "min_width"
                | "max_width"
                | "column_gap"
                | "min_column_width"
                | "height"
                | "row_gap"
                | "gap"
                | "size"
                | "padding"
                | "padding_top"
                | "padding_right"
                | "padding_bottom"
                | "padding_left"
                | "padding_x"
                | "padding_y"
                | "outline_width"
                | "radius"
                | "w"
                | "h"
        ) {
            bounded_layout(v, 1e6)
        } else {
            v
        }
    })
}
/// The `color` port of a text or symbolic icon: hex, `panel.*` or `design.*`.
/// `None` when it is missing or unknown, so the painter keeps its own ink.
fn node_colour(ctx: &egui::Context, node: &Node) -> Option<Color32> {
    let name = text(node, "color");
    color(name).or_else(|| {
        let role = if name.starts_with("panel.") {
            name
        } else {
            name.strip_prefix("design.")?
        };
        crate::appearance::colour(ctx, role)
    })
}
fn color(s: &str) -> Option<Color32> {
    let s = s.strip_prefix('#')?;
    if !s.is_ascii() || (s.len() != 6 && s.len() != 8) {
        return None;
    }
    let byte = |i| u8::from_str_radix(&s[i..i + 2], 16).ok();
    Some(Color32::from_rgba_unmultiplied(
        byte(0)?,
        byte(2)?,
        byte(4)?,
        if s.len() == 8 { byte(6)? } else { 255 },
    ))
}

fn rendered_number(
    ui: &egui::Ui,
    node: &Node,
    numbers: &mut crate::numbers::Numbers,
) -> Option<String> {
    node.ports.get("number").map(|spec| {
        // Use the stable, list-scoped identity, independent of the animation sample.
        let identity = node
            .ports
            .get("__measure_identity")
            .and_then(Value::as_u64)
            .unwrap_or(node as *const Node as usize as u64);
        numbers.text(
            ui,
            &identity.to_string(),
            spec,
            node.ports.get("motion") != Some(&Value::Bool(false)),
        )
    })
}

fn text_baseline(ui: &egui::Ui, node: &Node, numbers: &mut crate::numbers::Numbers) -> f32 {
    let number = rendered_number(ui, node, numbers);
    let cache = natural_size_key(node).with((
        "baseline",
        number.as_deref(),
        ui.pixels_per_point().to_bits(),
        font_state_key(ui),
    ));
    if let Some(v) = measure_get::<f32>(ui, cache) {
        return v;
    }
    let bounded_runs = measurement_runs(node, true, number.as_deref());
    let bold = node.ports.get("bold") == Some(&Value::Bool(true));
    let mut job = crate::spans::job(
        ui,
        &bounded_runs,
        num(node, "size").unwrap_or(13.),
        node.ports.get("mono") == Some(&Value::Bool(true)),
        bold,
        Color32::WHITE,
        (
            node.ports.get("font").and_then(Value::as_str),
            num(node, "weight").unwrap_or(if bold { 700. } else { 400. }),
            node.ports.get("mono_font").and_then(Value::as_str),
        ),
    );
    for s in &mut job.sections {
        s.format.line_height = num(node, "line_height").map(|v| v.clamp(0.1, 4096.));
    }
    record_measurement_work();
    let g = ui.fonts_mut(|f| f.layout_job(job));
    let value = g
        .rows
        .first()
        .and_then(|r| r.glyphs.first().map(|glyph| r.pos.y + glyph.pos.y))
        .unwrap_or(0.);
    measure_put(ui, cache, value);
    value
}

fn bounded_layout(value: f32, maximum: f32) -> f32 {
    let maximum = if maximum.is_finite() {
        maximum.clamp(0., 1e6)
    } else {
        1e6
    };
    if value.is_finite() {
        value.clamp(0., maximum.max(0.))
    } else {
        maximum.max(0.)
    }
}
fn constrained_width(node: &Node, value: f32) -> f32 {
    bounded_layout(value, 1e6)
        .max(num(node, "min_width").unwrap_or(0.))
        .min(num(node, "max_width").unwrap_or(1e6))
}

// One bounded cache per value type and context. Hash borrowed content directly;
// never debug-format the ports map or retain a new Context entry per text value.
fn measurement_content_hash(id: &str, node: &Node) -> u64 {
    measurement_hash(id, node, false)
}
fn measurement_hash(id: &str, node: &Node, layout: bool) -> u64 {
    record_measurement_work();
    use std::hash::{Hash, Hasher};
    fn value(v: &Value, h: &mut impl Hasher) {
        match v {
            Value::String(s) => s.hash(h),
            Value::Array(a) => {
                for v in a {
                    value(v, h)
                }
            }
            Value::Object(m) => {
                for (k, v) in m {
                    k.hash(h);
                    value(v, h)
                }
            }
            _ => v.to_string().hash(h),
        }
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut h);
    node.family.hash(&mut h);
    for (key, v) in &node.ports {
        // A drawing's bounds come from w/h, not its paint clock. Deck ticks
        // sample even static bullet dots; that must not cool ancestor heights.
        if layout
            && ((node.family == "drawing" && key == "sample_time")
                || matches!(
                    key.as_str(),
                    "opacity"
                        | "offset"
                        | "paint_effect"
                        | "enter"
                        | "exit"
                        | "transition"
                        | "motion"
                        | "__measure_key"
                ))
        {
            continue;
        }
        key.hash(&mut h);
        value(v, &mut h);
    }
    h.finish()
}
fn natural_size_key(node: &Node) -> egui::Id {
    egui::Id::unique(
        node.ports
            .get("__measure_key")
            .and_then(Value::as_u64)
            .unwrap_or(node as *const Node as usize as u64),
    )
}
// Height caches are only queried by the opt-in layout paths. Descendant hashes
// are prepared once per scene/model revision, never by traversing per frame.
fn layout_height_key(
    ui: &egui::Ui,
    node: &Node,
    route: &str,
    width: f32,
    palette: u64,
) -> egui::Id {
    egui::Id::unique(node.ports.get("__measure_identity").and_then(Value::as_u64)).with((
        "layout-height",
        route,
        node.ports.get("__layout_revision").and_then(Value::as_u64),
        bounded_layout(width, 1e6).to_bits(),
        ui.ctx().pixels_per_point().to_bits(),
        font_state_key(ui),
        palette,
    ))
}

// Authored height is an inner/content height and takes priority. A parent's
// stretch assignment is an outer height, so subtract this column's padding.
fn column_inner_height(node: &Node, assigned: Option<f32>) -> Option<f32> {
    num(node, "height")
        .or_else(|| assigned.map(|height| unpadded_height(node, height)))
        .map(|h| bounded_layout(h, 1e6))
}

fn unpadded_height(node: &Node, height: f32) -> f32 {
    (height - scene_padding(node, "padding_top") - scene_padding(node, "padding_bottom")).max(0.)
}

#[derive(Clone, Copy)]
enum HeightAssignment {
    Stretch(f32),
    Flex(f32),
    // Measure the basis before applying the flex bounds.
    Measure,
}

impl HeightAssignment {
    fn height(self) -> Option<f32> {
        match self {
            Self::Stretch(height) | Self::Flex(height) => Some(height),
            Self::Measure => None,
        }
    }

    fn apply(self, rect: &mut egui::Rect) {
        rect.max.y = match self {
            Self::Stretch(height) => rect.bottom().max(rect.top() + height),
            Self::Flex(height) => rect.top() + height,
            Self::Measure => rect.bottom(),
        };
    }
}

fn restore_height(
    assignments: &mut BTreeMap<String, HeightAssignment>,
    id: &str,
    old: Option<HeightAssignment>,
) {
    if let Some(assignment) = old {
        assignments.insert(id.into(), assignment);
    } else {
        assignments.remove(id);
    }
}

fn column_children<'a>(
    node: &'a Node,
    nodes: &'a BTreeMap<String, Node>,
) -> impl Iterator<Item = (&'a str, &'a Node)> {
    children(node)
        .filter_map(|id| nodes.get(id).map(|child| (id, child)))
        .filter(|(_, child)| child.ports.get("hidden") != Some(&Value::Bool(true)))
}

/// What a clickable row or column is called: the text drawn in it, else the
/// title of its hover tip, as when it shows only an icon. A row inside it with a
/// click of its own is left out, except in a list, where the whole row is one
/// button.
fn clickable_name(node: &Node, nodes: &BTreeMap<String, Node>, in_list: bool) -> String {
    fn collect(
        node: &Node,
        nodes: &BTreeMap<String, Node>,
        in_list: bool,
        depth: usize,
        texts: &mut Vec<String>,
    ) {
        for (_, child) in column_children(node, nodes) {
            match child.family.as_str() {
                "text" => texts.push(match child.ports.get("spans").and_then(Value::as_array) {
                    Some(spans) => spans.iter().filter_map(|s| s["text"].as_str()).collect(),
                    None => text(child, "text").to_owned(),
                }),
                "row" | "column"
                    if depth < 16 && (in_list || !child.ports.contains_key("on_click")) =>
                {
                    collect(child, nodes, in_list, depth + 1, texts);
                }
                _ => {}
            }
        }
    }
    let mut texts = Vec::new();
    collect(node, nodes, in_list, 0, &mut texts);
    let name = texts
        .iter()
        .map(|text| text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if !name.is_empty() {
        return name;
    }
    ["tooltip", "tip"]
        .iter()
        .filter_map(|port| node.ports.get(*port)?["title"].as_str())
        .map(str::trim)
        .find(|title| !title.is_empty())
        .unwrap_or("")
        .to_owned()
}

fn grows(node: &Node) -> bool {
    num(node, "grow").unwrap_or(0.) > 0.
}

struct FlexHeight {
    basis: f32,
    min: f32,
    max: f32,
    grow: f32,
    shrink: f32,
    height: f32,
    weight: f32,
    violation: f32,
}

impl FlexHeight {
    fn new(node: &Node, basis: f32) -> Self {
        let basis = bounded_layout(basis, 1e6);
        let min = bounded_layout(num(node, "min_height").unwrap_or(0.), 1e6);
        let max = bounded_layout(num(node, "max_height").unwrap_or(1e6), 1e6).max(min);
        Self {
            basis,
            min,
            max,
            grow: bounded_layout(num(node, "grow").unwrap_or(0.), 1000.),
            shrink: bounded_layout(num(node, "shrink").unwrap_or(0.), 1000.) * basis.max(1.),
            height: basis.clamp(min, max),
            weight: 0.,
            violation: 0.,
        }
    }
}

fn distribute_heights(cells: &mut [FlexHeight], available: f32) {
    let growing = cells.iter().map(|cell| cell.height).sum::<f32>() < available;
    for cell in &mut *cells {
        cell.weight = if growing && cell.basis <= cell.max {
            cell.grow
        } else if !growing && cell.basis >= cell.min {
            cell.shrink
        } else {
            0.
        };
    }
    loop {
        let total_weight = cells.iter().map(|cell| cell.weight).sum::<f32>();
        if total_weight == 0. {
            break;
        }
        let used = cells
            .iter()
            .map(|cell| {
                if cell.weight == 0. {
                    cell.height
                } else {
                    cell.basis
                }
            })
            .sum::<f32>();
        let free = available - used;
        let mut violation = 0.;
        for cell in cells.iter_mut().filter(|cell| cell.weight > 0.) {
            let share = cell.basis + free * (cell.weight / total_weight);
            cell.height = share.clamp(cell.min, cell.max);
            cell.violation = cell.height - share;
            violation += cell.violation;
        }
        if violation.abs() < 0.001 {
            break;
        }
        // Freeze the bounds that caused the net violation. The other cells
        // share the budget again from their bases, including opposite bounds.
        for cell in cells.iter_mut().filter(|cell| cell.weight > 0.) {
            if cell.violation * violation > 0. {
                cell.weight = 0.;
            }
        }
    }
}
#[derive(Clone)]
struct MeasurementCache<T> {
    values: std::collections::HashMap<egui::Id, T>,
    order: std::collections::VecDeque<egui::Id>,
}
impl<T> Default for MeasurementCache<T> {
    fn default() -> Self {
        Self {
            values: Default::default(),
            order: Default::default(),
        }
    }
}
fn measure_get<T: Clone + Send + Sync + 'static>(ui: &egui::Ui, key: egui::Id) -> Option<T> {
    ui.ctx().data_mut(|d| {
        d.get_temp_mut_or_default::<MeasurementCache<T>>(egui::Id::unique("scene-measurements"))
            .values
            .get(&key)
            .cloned()
    })
}
fn measure_put<T: Clone + Send + Sync + 'static>(ui: &egui::Ui, key: egui::Id, value: T) {
    ui.ctx().data_mut(|d| {
        let cache = d
            .get_temp_mut_or_default::<MeasurementCache<T>>(egui::Id::unique("scene-measurements"));
        if cache.values.len() >= 4096
            && !cache.values.contains_key(&key)
            && let Some(old) = cache.order.pop_front()
        {
            cache.values.remove(&old);
        }
        if !cache.values.contains_key(&key) {
            cache.order.push_back(key);
        }
        cache.values.insert(key, value);
    });
}

#[cfg(test)]
mod length_tests;

#[cfg(test)]
mod measurement_cache_tests {
    use serde_json::{Value, json};
    #[test]
    fn graph_revision_covers_deep_chains_and_cycles_in_one_hash_per_node() {
        fn revision(count: usize, cycle: bool, changed: bool) -> u64 {
            let mut nodes = std::collections::BTreeMap::new();
            for i in 0..count {
                let children = if cycle {
                    vec![
                        format!("n{}", (i + 1) % count),
                        format!("n{}", (i + 2) % count),
                    ]
                } else if i + 1 < count {
                    vec![format!("n{}", i + 1)]
                } else {
                    vec![]
                };
                let mut ports = json!({"children":children});
                if i == 0 {
                    ports["stretch_last"] = json!(true);
                }
                if i == count - 1 {
                    ports["height"] = json!(if changed { 21 } else { 20 });
                }
                nodes.insert(
                    format!("n{i}"),
                    serde_json::from_value::<scene::Node>(
                        json!({"family":"column","ports":ports,"line":1,"is_template":false}),
                    )
                    .unwrap(),
                );
            }
            super::MEASUREMENT_WORK.set(0);
            super::prepare_measurements(
                &mut nodes,
                "deep-graph",
                &json!({}),
                &mut Default::default(),
                &mut Default::default(),
            );
            assert_eq!(
                super::MEASUREMENT_WORK.get(),
                count * 2,
                "one content hash and one layout hash per node, including cycles"
            );
            nodes["n0"].ports["__layout_revision"].as_u64().unwrap()
        }
        assert_ne!(
            revision(300, false, false),
            revision(300, false, true),
            "a leaf below depth 128 must rekey the root"
        );
        assert_ne!(
            revision(1024, true, false),
            revision(1024, true, true),
            "cyclic graphs must terminate and include every node"
        );
        let cyclic = "---\nscene: 1\nname: invalid-cycle\ncitizen: test\n---\n```mix\n{root:{widget:\"column\",children:[\"root\"]}}\n```\n";
        assert!(
            super::SceneView::new(cyclic).is_err(),
            "cycles are refused before rendering"
        );
    }
    #[test]
    fn height_keys_cover_identity_descendants_visibility_route_and_paint_inputs() {
        let source = r#"---
scene: 1
name: height-keys
citizen: test
---
```mix
{root:{widget:"grid",columns:2,equal_height:true,children:["a","b"]},
 a:{widget:"column",children:["at"]},b:{widget:"column",children:["bt"]},
 at:{widget:"text",text:"= $model.text",hidden:"= $model.hide"},bt:{widget:"text",text:"Different\ncontent"}}
```
"#;
        let mut view =
            super::SceneView::with_model(source, json!({"text":"short","hide":false})).unwrap();
        let ctx = egui::Context::default();
        let mut keys = Vec::new();
        let mut siblings = Vec::new();
        for model in [
            json!({"text":"short","hide":false}),
            json!({"text":"new\ncontent","hide":false}),
            json!({"text":"new\ncontent","hide":true}),
        ] {
            view.apply_model(model).unwrap();
            let mut current = None;
            ctx.run_ui(egui::RawInput::default(), |ui| {
                view.show(ui);
                let nodes = &view.measurement_nodes.as_ref().unwrap().1;
                let key = super::layout_height_key(ui, &nodes["a"], "root/a", 200., 1);
                assert_ne!(
                    key,
                    super::layout_height_key(ui, &nodes["b"], "root/b", 200., 1)
                );
                assert_ne!(
                    key,
                    super::layout_height_key(ui, &nodes["a"], "another-route/a", 200., 1)
                );
                assert_ne!(
                    key,
                    super::layout_height_key(ui, &nodes["a"], "root/a", 201., 1)
                );
                assert_ne!(
                    key,
                    super::layout_height_key(ui, &nodes["a"], "root/a", 200., 2)
                );
                ui.ctx()
                    .data_mut(|d| d.insert_temp(egui::Id::unique("scene-font-state"), 123_u64));
                assert_ne!(
                    key,
                    super::layout_height_key(ui, &nodes["a"], "root/a", 200., 1)
                );
                current = Some((
                    key,
                    super::layout_height_key(ui, &nodes["b"], "root/b", 200., 1),
                ));
            })
            .drop_without_applying_deltas();
            let (key, sibling) = current.unwrap();
            keys.push(key);
            siblings.push(sibling);
        }
        assert_ne!(keys[0], keys[1]);
        assert_ne!(keys[1], keys[2]);
        assert_eq!(siblings[0], siblings[1], "unrelated card keys remain warm");
        assert_eq!(
            siblings[1], siblings[2],
            "unrelated visibility changes do not rekey this card"
        );
    }
    #[test]
    fn animated_number_baseline_cache_tracks_the_rendered_sample() {
        let source = "---\nscene: 1\nname: number-cache\ncitizen: test\n---\n```mix\n{root:{widget:\"row\",align:\"baseline\",children:[\"n\",\"next\"]},n:{widget:\"text\",text:\"fallback\",number:{to:123456,ms:1000,delay_ms:0}},next:{widget:\"text\",text:\"Next\"}}\n```\n";
        let mut view = super::SceneView::new(source).unwrap();
        let ctx = egui::Context::default();
        for (time, rendered) in [(0., "0"), (2., "123,456")] {
            ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui);
                    let node = &view.measurement_nodes.as_ref().unwrap().1["n"];
                    let key = super::natural_size_key(node).with((
                        "baseline",
                        Some(rendered),
                        ui.pixels_per_point().to_bits(),
                        super::font_state_key(ui),
                    ));
                    assert!(
                        super::measure_get::<f32>(ui, key).is_some(),
                        "missing baseline sample {rendered}"
                    );
                },
            )
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn three_hundred_texts_do_no_measurement_or_shaping_work_after_settling() {
        let mut nodes = serde_json::Map::new();
        let mut children = Vec::new();
        for i in 0..300 {
            let id = format!("text-{i}");
            children.push(id.clone());
            nodes.insert(
                id,
                json!({"widget":"text","text":format!("Measured label {i}"),"size":14}),
            );
        }
        nodes.insert(
            "root".into(),
            json!({"widget":"grid","columns":3,"content_columns":true,"children":children}),
        );
        let source = format!(
            "---\nscene: 1\nname: cache-300\ncitizen: test\n---\n```mix\n{}\n```\n",
            Value::Object(nodes)
        );
        let mut view = super::SceneView::new(&source).unwrap();
        let ctx = egui::Context::default();
        for frame in 0..12 {
            super::MEASUREMENT_WORK.set(0);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                view.show(ui);
            });
            out.textures_delta.clear();
            if frame > 4 {
                assert_eq!(super::MEASUREMENT_WORK.get(), 0, "frame {frame}");
            }
        }
    }
    #[test]
    fn changing_content_cannot_grow_measurement_storage_without_bound() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for i in 0..8192 {
                super::measure_put(ui, egui::Id::unique(i), i as f32);
            }
            let count = ctx.data_mut(|d| {
                d.get_temp_mut_or_default::<super::MeasurementCache<f32>>(egui::Id::unique(
                    "scene-measurements",
                ))
                .values
                .len()
            });
            assert_eq!(count, 4096);
        });
        output.textures_delta.clear();
    }
}

// Shape the original spans once. Word bounds are read from the natural glyph
// positions (bounded scan), rather than shaping every word on every frame.
fn finite_available_height(ui: &egui::Ui) -> f32 {
    let height = ui.available_height();
    if height.is_finite() {
        height.max(0.)
    } else {
        ui.clip_rect().height().max(0.)
    }
}

fn grid_columns(node: &Node, available_width: f32) -> usize {
    if text(node, "columns") == "auto" {
        let gap = num(node, "column_gap").unwrap_or_default();
        // CSS floors an auto-repeat track to one logical pixel when counting
        // repetitions, so a zero minimum cannot divide by zero.
        let minimum = num(node, "min_column_width").unwrap_or(0.0).max(1.0);
        ((available_width + gap) / (minimum + gap)).floor().max(1.0) as usize
    } else {
        (num(node, "columns").unwrap_or(2.0) as usize).clamp(1, 16)
    }
}

fn horizontal_spacing(ui: &egui::Ui, node: &Node) -> f32 {
    if node.ports.get("native_spacing") == Some(&Value::Bool(true))
        || text(node, "packing") == "toolbar"
        || ["options", "tools"].contains(&text(node, "bar"))
    {
        ui.ctx().global_style().spacing.item_spacing.x
    } else {
        num(node, "column_gap")
            .or(num(node, "gap"))
            .unwrap_or_else(|| toolkit::chrome::Chrome::of(ui.ctx()).style.space_sm as f32)
    }
}

fn intrinsic_text_width(
    ui: &egui::Ui,
    node: &Node,
    nodes: &BTreeMap<String, Node>,
    model: &Value,
    numbers: &mut crate::numbers::Numbers,
    words: bool,
    depth: usize,
) -> f32 {
    if depth > 32 || node.ports.get("hidden") == Some(&Value::Bool(true)) {
        return 0.;
    }
    if node.family == "text" {
        let number = rendered_number(ui, node, numbers);
        let cache = natural_size_key(node).with((
            "text-widths",
            number.as_deref(),
            ui.pixels_per_point().to_bits(),
            font_state_key(ui),
        ));
        let sizes = measure_get::<(f32, f32)>(ui, cache).unwrap_or_else(|| {
            let runs = measurement_runs(node, false, number.as_deref());
            let bold = node.ports.get("bold") == Some(&Value::Bool(true));
            let mut job = crate::spans::job(
                ui,
                &runs,
                num(node, "size").unwrap_or(13.),
                node.ports.get("mono") == Some(&Value::Bool(true)),
                bold,
                Color32::WHITE,
                (
                    node.ports.get("font").and_then(Value::as_str),
                    num(node, "weight").unwrap_or(if bold { 700. } else { 400. }),
                    node.ports.get("mono_font").and_then(Value::as_str),
                ),
            );
            for s in &mut job.sections {
                s.format.extra_letter_spacing = num(node, "letter_spacing").unwrap_or(0.);
            }
            record_measurement_work();
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            let natural = galley.size().x;
            let mut minimum = 0.0_f32;
            let mut start = None;
            let mut seen = 0;
            'rows: for row in &galley.rows {
                for glyph in &row.glyphs {
                    seen += 1;
                    if seen > 4096 {
                        minimum = natural;
                        break 'rows;
                    }
                    if glyph.chr.is_whitespace() {
                        start = None;
                    } else {
                        let begin = *start.get_or_insert(glyph.pos.x);
                        minimum = minimum.max(glyph.max_x() - begin);
                    }
                }
                start = None;
            }
            let result = (natural, minimum);
            measure_put(ui, cache, result);
            result
        });
        return (if words { sizes.1 } else { sizes.0 })
            .max(num(node, "min_width").unwrap_or(0.))
            .min(num(node, "max_width").unwrap_or(1e6));
    }

    let constrain = |v: f32| {
        bounded_layout(v, 1e6)
            .max(num(node, "min_width").unwrap_or(0.))
            .min(num(node, "max_width").unwrap_or(1e6))
    };
    let explicit = num(node, "width").or(num(node, "w"));
    if let Some(width) = explicit {
        return constrain(width);
    }
    if node.family == "control" {
        let key = natural_size_key(node).with((
            "control-width",
            ui.pixels_per_point().to_bits(),
            font_state_key(ui),
        ));
        if let Some(width) = measure_get::<f32>(ui, key) {
            return constrain(width);
        }
        let width = Widget::decode(&node.ports["definition"])
            .ok()
            .and_then(|w| w.intrinsic_width(ui, model).ok());
        if let Some(width) = width {
            measure_put(ui, key, width);
        }
        return constrain(width.unwrap_or(80.));
    }
    if !matches!(node.family.as_str(), "column" | "row" | "grid") {
        let width = match node.family.as_str() {
            "image" => image_extent(node).x,
            "drawing" => num(node, "w").unwrap_or(280.),
            "spacer" => num(node, "size").unwrap_or(8.),
            "field" => ui.spacing().text_edit_width,
            _ => {
                let key = natural_size_key(node).with((
                    "button-width",
                    ui.pixels_per_point().to_bits(),
                    font_state_key(ui),
                ));
                if let Some(v) = measure_get::<f32>(ui, key) {
                    return constrain(v);
                }
                let width = if node.family == "button" {
                    scene_button(ui, node, f32::INFINITY).1.size.x
                } else {
                    ui.fonts_mut(|f| {
                        f.layout_no_wrap(
                            text(node, "label").chars().take(4096).collect(),
                            egui::FontId::proportional(14.),
                            Color32::WHITE,
                        )
                    })
                    .size()
                    .x + 2. * ui.spacing().button_padding.x
                };
                measure_put(ui, key, width);
                width
            }
        };
        return constrain(width);
    }
    let widths: Vec<f32> = children(node)
        .filter_map(|c| nodes.get(c))
        .filter(|n| node.family == "grid" || n.ports.get("hidden") != Some(&Value::Bool(true)))
        .map(|n| intrinsic_text_width(ui, n, nodes, model, numbers, words, depth + 1))
        .collect();
    let content = if node.family == "row" {
        widths.iter().sum::<f32>()
            + horizontal_spacing(ui, node) * widths.len().saturating_sub(1) as f32
    } else if node.family == "grid" {
        // An auto grid can narrow to one track. Its current track count is
        // chosen only when it has the parent's actual available width.
        let columns = grid_columns(node, 0.0);
        let mut maxima = vec![num(node, "min_column_width").unwrap_or(0.); columns];
        for (i, w) in widths.iter().enumerate() {
            maxima[i % columns] = maxima[i % columns].max(*w);
        }
        if node.ports.get("content_columns") != Some(&Value::Bool(true)) {
            let maximum = maxima.iter().copied().fold(0., f32::max);
            maxima.fill(maximum);
        }
        maxima.iter().sum::<f32>()
            + num(node, "column_gap").unwrap_or_default() * columns.saturating_sub(1) as f32
    } else {
        widths.into_iter().fold(0.0_f32, f32::max)
    };
    (content + scene_padding(node, "padding_left") + scene_padding(node, "padding_right"))
        .max(num(node, "min_width").unwrap_or(0.))
        .min(num(node, "max_width").unwrap_or(1e6))
}

/// The window header already sets the top edge for side-by-side panes.
fn pane_dock_frame(ctx: &egui::Context) -> egui::Frame {
    let mut frame = toolkit::bars::dock_frame(ctx);
    frame.inner_margin.top = 0;
    frame
}

/// Resolve a scene inset for layout, measurement and paint in both renderers.
/// A side overrides its axis, which overrides the all-sides padding.
/// Length tokens must already be resolved by `Lengths` before layout.
pub fn scene_padding(node: &Node, side: &str) -> f32 {
    let axis = match side {
        "padding_left" | "padding_right" => "padding_x",
        "padding_top" | "padding_bottom" => "padding_y",
        _ => return 0.0,
    };
    [side, axis, "padding"]
        .into_iter()
        .find_map(|port| num(node, port))
        .unwrap_or(0.0)
        .clamp(0.0, 1024.0)
}

// Scene padding is a logical-pixel length, including fractional values. egui's
// Frame margin is i8; keep the inset in f32 and let the frame paint its extent.
fn padded_frame<R>(
    frame: egui::Frame,
    ui: &mut egui::Ui,
    node: &Node,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let [left, right, top, bottom] = [
        "padding_left",
        "padding_right",
        "padding_top",
        "padding_bottom",
    ]
    .map(|side| scene_padding(node, side));
    // Preserve native frame layout and IDs for the existing integral range.
    if [left, right, top, bottom]
        .iter()
        .all(|n| *n <= 127.0 && n.fract() == 0.0)
    {
        return frame
            .inner_margin(egui::Margin {
                left: left as i8,
                right: right as i8,
                top: top as i8,
                bottom: bottom as i8,
            })
            .show(ui, contents);
    }
    frame.inner_margin(0).show(ui, |ui| {
        let outer = ui.available_rect_before_wrap();
        let start = outer.min
            + egui::vec2(
                scene_padding(node, "padding_left"),
                scene_padding(node, "padding_top"),
            );
        let end = outer.max
            - egui::vec2(
                scene_padding(node, "padding_right"),
                scene_padding(node, "padding_bottom"),
            );
        let inner = egui::Rect::from_min_max(start, end.max(start));
        let result = ui.scope_builder(egui::UiBuilder::new().max_rect(inner), contents);
        let used = egui::Rect::from_min_max(
            outer.min,
            result.response.rect.max
                + egui::vec2(
                    scene_padding(node, "padding_right"),
                    scene_padding(node, "padding_bottom"),
                ),
        );
        ui.allocate_rect(used, egui::Sense::hover());
        result.inner
    })
}

/// A background, hover or outline: `#rrggbb`, a `design.` role or a `panel.` role.
fn scene_paint(ctx: &egui::Context, value: &str) -> Option<Color32> {
    color(value).or_else(|| {
        let role = value
            .strip_prefix("design.")
            .or_else(|| value.starts_with("panel.").then_some(value))?;
        crate::appearance::colour(ctx, role)
    })
}

/// Panes have no outline; high contrast keeps the focused one's.
fn focused_pane_ring(ctx: &egui::Context, focused: bool) -> Color32 {
    let chrome = toolkit::chrome::Chrome::of(ctx);
    if focused && chrome.high_contrast {
        let palette = &chrome.palette;
        palette.card_border.lerp_to_gamma(palette.accent, 0.25)
    } else {
        Color32::TRANSPARENT
    }
}

fn paint_outline(ui: &egui::Ui, node: &Node, rect: egui::Rect) {
    if node.family == "dock" {
        let focused = node.ports.get("focused") == Some(&Value::Bool(true));
        let ring = focused_pane_ring(ui.ctx(), focused);
        if ring != Color32::TRANSPARENT {
            ui.painter().rect_stroke(
                rect.shrink(0.5),
                2.0,
                egui::Stroke::new(1.0, ring),
                egui::StrokeKind::Inside,
            );
        }
    }
    if let Some(outline) = scene_paint(ui.ctx(), text(node, "outline")) {
        toolkit::button::paint_outline(
            ui.painter(),
            rect.shrink(0.5),
            num(node, "radius").unwrap_or_else(|| {
                toolkit::chrome::Chrome::of(ui.ctx()).style.control_radius as f32
            }),
            num(node, "outline_offset").unwrap_or_default(),
            egui::Stroke::new(num(node, "outline_width").unwrap_or(1.0), outline),
        );
    }
}

#[cfg(test)]
#[path = "view_menu_timing_tests.rs"]
mod menu_timing_tests;
#[cfg(test)]
#[path = "view_motion_identity_tests.rs"]
mod motion_identity_tests;

#[cfg(test)]
#[path = "view_binding_tests.rs"]
mod binding_tests;
#[cfg(test)]
#[path = "view_icon_colour_tests.rs"]
mod icon_colour_tests;
#[cfg(test)]
#[path = "view_list_scroll_tests.rs"]
mod list_scroll_tests;
fn image_extent(node: &Node) -> egui::Vec2 {
    // Share the image painter's sizing contract with intrinsic layout.
    let default = if text(node, "src").starts_with("raster:") {
        320.
    } else if text(node, "src").starts_with("icon:") {
        24.
    } else {
        200.
    };
    let w = num(node, "w")
        .or_else(|| {
            text(node, "src")
                .starts_with("icon:")
                .then(|| num(node, "h"))
                .flatten()
        })
        .unwrap_or(default);
    egui::vec2(
        w,
        num(node, "h").unwrap_or(if text(node, "src").starts_with("raster:") {
            180.
        } else {
            w
        }),
    )
}
fn prepare_measurements(
    nodes: &mut BTreeMap<String, Node>,
    scene: &str,
    model: &Value,
    memo: &mut BTreeMap<String, (Node, u64)>,
    alive: &mut BTreeSet<String>,
) {
    for (id, node) in nodes.iter_mut() {
        if node.family == "control"
            && let Some(definition) = node.ports.get("definition")
        {
            let key = definition["id"].as_str().unwrap_or(id);
            let value = model["values"].get(key).map_or(Value::Null, |value| {
                if definition["kind"] == "tree-table" && definition["properties"]["style"] == "gold"
                {
                    gold_table_measure_value(value)
                } else {
                    value.clone()
                }
            });
            node.ports.insert("__measure_value".into(), value);
        }
        let name = format!("{scene}/{id}");
        {
            use std::hash::{Hash, Hasher};
            let mut identity = std::collections::hash_map::DefaultHasher::new();
            name.hash(&mut identity);
            node.ports
                .insert("__measure_identity".into(), json!(identity.finish()));
        }
        alive.insert(name.clone());
        let hash = if let Some((old, hash)) = memo.get(&name).filter(|(old, _)| old == &*node) {
            let _ = old;
            *hash
        } else {
            let hash = measurement_content_hash(&name, node);
            memo.insert(name, (node.clone(), hash));
            hash
        };
        node.ports.insert("__measure_key".into(), json!(hash));
    }
    if nodes.values().any(|n| {
        (n.family == "column" && column_children(n, nodes).any(|(_, child)| grows(child)))
            || ["equal_height", "stretch_last"]
                .iter()
                .any(|p| n.ports.get(*p) == Some(&Value::Bool(true)))
    }) {
        // Iterative DFS finalises each node once and visits every edge once.
        // A visiting marker terminates malformed cycles; validated scenes are
        // acyclic. No paint-depth cutoff or native call-stack recursion here.
        use std::hash::{Hash, Hasher};
        type Work = (
            String,
            Vec<String>,
            usize,
            std::collections::hash_map::DefaultHasher,
        );
        fn begin(id: &str, nodes: &BTreeMap<String, Node>) -> Work {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            id.hash(&mut h);
            let edges = if let Some(node) = nodes.get(id) {
                // Paint samples change on every presentation tick, including
                // after settling. They must not invalidate natural heights.
                measurement_hash(id, node, true).hash(&mut h);
                children(node).map(str::to_owned).collect()
            } else {
                Vec::new()
            };
            (id.into(), edges, 0, h)
        }
        let mut hashes = std::collections::HashMap::<String, u64>::new();
        let mut visiting = std::collections::HashSet::<String>::new();
        for root in nodes.keys() {
            if hashes.contains_key(root) {
                continue;
            }
            visiting.insert(root.clone());
            let mut stack = vec![begin(root, nodes)];
            while let Some((id, edges, mut next, mut h)) = stack.pop() {
                if let Some(child) = edges.get(next).cloned() {
                    next += 1;
                    if let Some(hash) = hashes.get(&child) {
                        hash.hash(&mut h);
                    } else if visiting.contains(&child) {
                        ("cycle", &child).hash(&mut h);
                    } else {
                        stack.push((id, edges, next, h));
                        visiting.insert(child.clone());
                        stack.push(begin(&child, nodes));
                        continue;
                    }
                    stack.push((id, edges, next, h));
                } else {
                    let hash = h.finish();
                    hashes.insert(id.clone(), hash);
                    visiting.remove(&id);
                    if let Some((_, _, _, parent)) = stack.last_mut() {
                        hash.hash(parent);
                    }
                }
            }
        }
        for (id, hash) in hashes {
            if let Some(node) = nodes.get_mut(&id) {
                node.ports.insert("__layout_revision".into(), json!(hash));
            }
        }
    }
}

fn gold_table_measure_value(value: &Value) -> Value {
    let Some(table) = value.as_object() else {
        return value.clone();
    };
    // Gold lays out the table in its allocated viewport. Row text can move
    // its internal columns but cannot change the outer measurement.
    let mut measure: serde_json::Map<_, _> = table
        .iter()
        .filter(|(key, _)| *key != "rows")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if let Some(rows) = table.get("rows").and_then(Value::as_array) {
        let compact = rows
            .iter()
            .filter(|row| row.get("divider").is_some() || row.get("action").is_some())
            .count();
        measure.insert("rows".into(), json!([rows.len(), compact]));
    }
    Value::Object(measure)
}

#[test]
fn gold_table_cell_edits_keep_the_outer_measurement() {
    let mut table =
        json!({"rows":[{"key":"a","cells":["Yesterday"]}],"state":{"density":"compact"}});
    let measured = gold_table_measure_value(&table);
    table["rows"][0]["cells"][0] = json!("Tomorrow 18:57");
    assert_eq!(gold_table_measure_value(&table), measured);
    table["rows"][0] = json!({"key":"a","divider":"Now"});
    assert_ne!(gold_table_measure_value(&table), measured);
}
#[cfg(test)]
thread_local! {static MEASUREMENT_WORK:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};}
fn record_measurement_work() {
    #[cfg(test)]
    MEASUREMENT_WORK.set(MEASUREMENT_WORK.get() + 1);
}
fn font_state_key(ui: &egui::Ui) -> u64 {
    ui.ctx()
        .data(|d| d.get_temp::<u64>(egui::Id::unique("scene-font-state")))
        .unwrap_or(0)
}
fn measurement_runs(node: &Node, first_line: bool, number: Option<&str>) -> Value {
    let mut left = 4096;
    let mut out = Vec::new();
    if let Some(runs) = node.ports.get("spans").and_then(Value::as_array) {
        for run in runs.iter().take(64) {
            let source = run["text"].as_str().unwrap_or("");
            let text: String = source
                .chars()
                .take(left)
                .take_while(|c| !first_line || *c != '\n')
                .collect();
            left -= text.chars().count();
            let mut bounded = serde_json::Map::new();
            for key in ["bold", "mono", "role", "color", "highlight", "strike"] {
                if let Some(v) = run.get(key) {
                    bounded.insert(key.into(), v.clone());
                }
            }
            bounded.insert("text".into(), json!(text));
            out.push(Value::Object(bounded));
            if left == 0 || first_line && source.as_bytes().iter().take(4096).any(|c| *c == b'\n') {
                break;
            }
        }
    } else {
        let text: String = number
            .unwrap_or_else(|| text(node, "text"))
            .chars()
            .take(4096)
            .take_while(|c| !first_line || *c != '\n')
            .collect();
        out.push(json!({"text":text}));
    }
    Value::Array(out)
}
fn cross_align<'a>(node: &'a Node, fallback: &'a str) -> &'a str {
    node.ports
        .get("cross_align")
        .and_then(Value::as_str)
        .unwrap_or(fallback)
}
fn palette_key(ui: &egui::Ui) -> u64 {
    #[cfg(test)]
    PALETTE_PASSES.set(PALETTE_PASSES.get() + 1);
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    ui.ctx().data(|d| {
        if let Some(colours) = d.get_temp::<std::sync::Arc<BTreeMap<String, Color32>>>(
            egui::Id::unique("viu-design-colours"),
        ) {
            for (name, colour) in colours.iter() {
                name.hash(&mut hash);
                colour.to_array().hash(&mut hash);
            }
        }
    });
    ui.visuals().selection.bg_fill.to_array().hash(&mut hash);
    hash.finish()
}
const PAINTED_BYTES: usize = 32 * 1024 * 1024;
#[derive(Default)]
struct PaintedGalleys {
    entries: BTreeMap<String, (egui::Id, std::sync::Arc<egui::Galley>, usize, u64)>,
    seen: BTreeSet<String>,
    bytes: usize,
    clock: u64,
    admit: bool,
}
impl PaintedGalleys {
    fn begin(&mut self) {
        self.seen.clear();
        self.clock += 1;
        self.admit = true;
    }
    fn end(&mut self) {
        self.entries.retain(|key, (_, _, bytes, _)| {
            if self.seen.contains(key) {
                true
            } else {
                self.bytes -= *bytes;
                false
            }
        });
    }
    fn get(&mut self, node: &str, key: egui::Id) -> Option<std::sync::Arc<egui::Galley>> {
        self.seen.insert(node.into());
        let entry = self.entries.get_mut(node)?;
        if entry.0 != key {
            return None;
        }
        entry.3 = self.clock;
        Some(entry.1.clone())
    }
    fn put(&mut self, node: String, key: egui::Id, galley: std::sync::Arc<egui::Galley>) {
        if let Some(old) = self.entries.remove(&node) {
            self.bytes -= old.2;
        }
        if !self.admit {
            return;
        }
        // Charge owned capacities, including row glyph/mesh buffers and section metadata.
        let bytes = std::mem::size_of::<egui::Galley>()
            + galley.job.text.capacity()
            + galley.job.sections.capacity()
                * (std::mem::size_of::<egui::text::LayoutSection>() + 1024)
            + galley.rows.capacity() * 256
            + galley
                .rows
                .iter()
                .map(|r| {
                    r.glyphs.capacity() * 128
                        + r.visuals.mesh.vertices.capacity()
                            * std::mem::size_of::<egui::epaint::Vertex>()
                        + r.visuals.mesh.indices.capacity() * std::mem::size_of::<u32>()
                })
                .sum::<usize>();
        if bytes > PAINTED_BYTES {
            return;
        }
        while self.bytes + bytes > PAINTED_BYTES {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, e)| e.3 < self.clock)
                .min_by_key(|(_, e)| e.3)
                .map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                self.bytes -= self.entries.remove(&oldest).unwrap().2;
            } else {
                self.admit = false;
                return;
            }
        }
        self.seen.insert(node.clone());
        self.bytes += bytes;
        self.entries.insert(node, (key, galley, bytes, self.clock));
    }
}

#[cfg(test)]
mod round7_tests {
    use super::*;
    use std::sync::Arc;
    #[test]
    fn oversized_galley_does_not_block_later_admissions() {
        let ctx = egui::Context::default();
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let small = ui.painter().layout_no_wrap(
                "small".into(),
                egui::FontId::default(),
                Color32::WHITE,
            );
            let mut oversized = small.as_ref().clone();
            // Exercise the capacity charge without laying out megabytes of text.
            oversized.rows.reserve(PAINTED_BYTES / 256 + 1);
            let mut cache = PaintedGalleys::default();
            cache.begin();
            cache.put(
                "large".into(),
                egui::Id::unique("large"),
                Arc::new(oversized),
            );
            assert!(cache.entries.is_empty());
            assert_eq!(cache.bytes, 0);
            let key = egui::Id::unique("small");
            cache.put("small".into(), key, small.clone());
            assert!(Arc::ptr_eq(&cache.get("small", key).unwrap(), &small));
            assert!(cache.bytes <= PAINTED_BYTES);
        });
        out.drop_without_applying_deltas();
    }
    #[test]
    fn number_without_prepared_measurement_identity_renders() {
        let mut view = SceneView::new("---\nscene: 1\nname: number\ncitizen: test\n---\n```mix\n{root:{widget:\"text\",text:\"number\"}}\n```\n").unwrap();
        let node = view.tree.nodes.get_mut("root").unwrap();
        node.ports.shift_remove("__measure_identity");
        node.ports
            .insert("number".into(), json!({"from":42,"to":42}));
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(
                rendered_number(ui, node, &mut view.numbers).as_deref(),
                Some("42")
            );
        });
        output.textures_delta.clear();
    }

    #[test]
    fn changing_100kb_text_retains_one_galley_for_500_frames_then_prunes() {
        let source = "---\nscene: 1\nname: retention\ncitizen: test\n---\n```mix\n{root:{widget:\"text\",text:\"= $model.text\"}}\n```\n";
        let mut view = SceneView::new(source).unwrap();
        let ctx = egui::Context::default();
        for frame in 0..500 {
            view.apply_model(json!({"text":format!("{} {frame}","a".repeat(100_000))}))
                .unwrap();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                view.show(ui);
            });
            output.textures_delta.clear();
            assert_eq!(view.painted.entries.len(), 1, "frame {frame}");
            assert!(view.painted.bytes <= PAINTED_BYTES);
        }
        view.tree
            .nodes
            .get_mut("root")
            .unwrap()
            .ports
            .insert("hidden".into(), json!(true));
        view.revision += 1;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            view.show(ui);
        });
        out.textures_delta.clear();
        assert!(view.painted.entries.is_empty());
        assert_eq!(view.painted.bytes, 0);
    }
    #[test]
    fn span_palette_change_invalidates_painted_galley() {
        let mut view=SceneView::new("---\nscene: 1\nname: palette\ncitizen: test\n---\n```mix\n{root:{widget:\"text\",text:\"accent\",color:\"#ffffff\",spans:[{text:\"accent\",role:\"acc\"}]}}\n```\n").unwrap();
        let ctx = egui::Context::default();
        for colour in [Color32::RED, Color32::GREEN] {
            let map: BTreeMap<String, Color32> = BTreeMap::from([("accent".into(), colour)]);
            ctx.data_mut(|d| {
                d.insert_temp(
                    egui::Id::unique("viu-design-colours"),
                    std::sync::Arc::new(map),
                )
            });
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                view.show(ui);
            });
            out.textures_delta.clear();
            assert_eq!(
                view.painted.entries.values().next().unwrap().1.job.sections[0]
                    .format
                    .color,
                colour
            );
        }
    }
    #[test]
    fn hostile_side_padding_is_finite_in_paint_even_without_schema() {
        let mut view=SceneView::new("---\nscene: 1\nname: padding\ncitizen: test\n---\n```mix\n{root:{widget:\"row\",align:\"stretch\",children:[\"child\"]},child:{widget:\"column\",grow:1,children:[]}}\n```\n").unwrap();
        view.tree
            .nodes
            .get_mut("child")
            .unwrap()
            .ports
            .insert("padding_top".into(), json!(1e300));
        let ctx = egui::Context::default();
        for _ in 0..12 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                view.show(ui);
            });
            out.textures_delta.clear();
        }
        for rect in view.geometry.values() {
            assert!(rect.is_finite(), "{rect:?}");
        }
    }

    #[test]
    fn scene_frame_padding_keeps_large_and_fractional_lengths() {
        for family in ["row", "column"] {
            for padding in [138.0, 138.5, 1024.0] {
                let source = format!(
                    "---\nscene: 1\nname: padding\ncitizen: test\n---\n```mix\n{{root:{{widget:\"{family}\",padding_top:{padding},padding_left:{padding},children:[\"child\"]}},child:{{widget:\"drawing\",w:10,h:10,primitives:[]}}}}\n```\n"
                );
                let mut view = SceneView::new(&source).unwrap();
                let ctx = egui::Context::default();
                ctx.set_pixels_per_point(2.0);
                for _ in 0..3 {
                    ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(3000., 3000.),
                            )),
                            ..Default::default()
                        },
                        |ui| {
                            view.show(ui);
                        },
                    )
                    .drop_without_applying_deltas();
                }
                let root = view.geometry["root"];
                let child = view.geometry["child"];
                assert_eq!(child.top() - root.top(), padding, "{family}");
                assert_eq!(child.left() - root.left(), padding, "{family}");
            }
        }
    }

    #[test]
    fn axis_padding_is_shared_by_intrinsic_width_and_assigned_height() {
        let source = "---\nscene: 1\nname: padding\ncitizen: test\n---\n```mix\nroot:{widget:\"column\",padding:2,padding_x:10,padding_y:4,padding_left:0,padding_bottom:1,children:[\"child\"]}\nchild:{widget:\"text\",text:\"X\"}\n```\n";
        let view = SceneView::new(source).unwrap();
        let nodes: BTreeMap<_, _> = view.tree.nodes.clone().into_iter().collect();
        let node = &nodes["root"];
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(column_inner_height(node, Some(60.)), Some(55.));
            let mut numbers = Default::default();
            let width =
                intrinsic_text_width(ui, node, &nodes, &view.tree.model, &mut numbers, false, 0);
            let child = intrinsic_text_width(
                ui,
                &nodes["child"],
                &nodes,
                &view.tree.model,
                &mut numbers,
                false,
                0,
            );
            assert_eq!(width, child + 10.);
        })
        .drop_without_applying_deltas();
    }

    fn show_column_scene(ctx: &egui::Context, view: &mut SceneView, height: f32) {
        for _ in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(500., height),
                    )),
                    ..Default::default()
                },
                |ui| assert!(view.show(ui).is_empty()),
            )
            .drop_without_applying_deltas();
        }
    }

    fn check_column_heights(ports: [&str; 3], expected: [f32; 3]) {
        let [a, b, c] = ports;
        let source = format!(
            "---\nscene: 1\nname: column-grow\ncitizen: test\n---\n```mix\n\
             {{root:{{widget:\"column\",height:400,gap:0,children:[\"a\",\"b\",\"c\"]}},\
             a:{{widget:\"column\",children:[],{a}}},\
             b:{{widget:\"column\",children:[],{b}}},\
             c:{{widget:\"column\",children:[],{c}}}}}\n```\n"
        );
        let mut view = SceneView::new(&source).unwrap();
        show_column_scene(&egui::Context::default(), &mut view, 600.);
        let mut top = view.geometry["root"].top();
        for (id, height) in ["a", "b", "c"].into_iter().zip(expected) {
            let rect = view.geometry[id];
            assert!((rect.top() - top).abs() < 0.01, "{id}: {rect:?}");
            assert!((rect.height() - height).abs() < 0.01, "{id}: {rect:?}");
            top += height;
        }
        assert_eq!(view.geometry["root"].height(), 400.);
    }

    #[test]
    fn column_shares_fixed_height_by_grow_weight() {
        check_column_heights(["grow:1", "grow:1", "grow:2"], [100., 100., 200.]);
    }

    #[test]
    fn column_reserves_natural_height_for_fixed_child() {
        check_column_heights(["grow:1", "height:100", "grow:2"], [100., 100., 200.]);
    }

    #[test]
    fn column_redistributes_height_at_min_and_max_bounds() {
        check_column_heights(
            ["grow:1,min_height:200", "grow:1,max_height:60", "grow:1"],
            [200., 60., 140.],
        );
    }

    #[test]
    fn column_starts_growth_from_basis_or_natural_height() {
        check_column_heights(
            [
                "grow:1,basis:80,height:30",
                "grow:1,height:20",
                "height:100",
            ],
            [180., 120., 100.],
        );
    }

    #[test]
    fn column_shrinks_overfull_children_and_redistributes_at_minimum() {
        check_column_heights(
            [
                "grow:1,shrink:1,height:200,min_height:180",
                "shrink:1,height:200",
                "height:100",
            ],
            [180., 120., 100.],
        );
    }

    #[test]
    fn column_without_growing_children_keeps_natural_layout() {
        check_column_heights(["height:25", "height:50", "height:75"], [25., 50., 75.]);
    }

    #[test]
    fn dock_strips_keep_to_their_largest_share() {
        // A share of the whole dock, or of `reference_extent` where the scene
        // gives one, not of the room the head leaves. With no share set, only
        // that room bounds the strip.
        for (foot, tops) in [
            ("size:300,max_fraction:0.25", [1300., 600., 375.]),
            ("fraction:0.5,max_fraction:0.25", [1200., 600., 375.]),
            (
                "size:300,max_fraction:0.25,reference_extent:400",
                [1500., 700., 400.],
            ),
            ("size:1290", [310., 300., 300.]),
        ] {
            let source = r#"---
scene: 1
name: dock-share
citizen: test
---
```mix
{root:{widget:"dock",children:["head","foot","body"],placements:{head:{edge:"top",size:300},foot:{edge:"bottom",FOOT},body:{edge:"fill"}}},
 head:{widget:"column",children:[]},
 foot:{widget:"column",children:[]},
 body:{widget:"column",children:[]}}
```
"#
            .replace("FOOT", foot);
            let mut view = SceneView::new(&source).unwrap();
            let ctx = egui::Context::default();
            for (height, top) in [1600., 800., 500.].into_iter().zip(tops) {
                show_column_scene(&ctx, &mut view, height);
                assert_eq!(view.geometry["foot"].top(), top, "{foot} in {height}");
                assert_eq!(view.geometry["body"].top(), 300.);
            }
        }
    }

    #[test]
    fn dock_fill_reflows_rows_and_their_stretched_children() {
        let mut view = SceneView::new(
            r#"---
scene: 1
name: column-grow
citizen: test
---
```mix
{root:{widget:"dock",children:["top","body"],placements:{top:{edge:"top",size:"content"},body:{edge:"fill"}}},
 top:{widget:"column",height:50,children:[]},
 body:{widget:"column",padding_y:10,gap:8,children:["one","hidden","two"]},
 one:{widget:"row",grow:1,basis:0,align:"stretch",children:["key"]},
 two:{widget:"row",grow:1,basis:0,children:[]},
 hidden:{widget:"row",grow:20,hidden:true,children:[]},
 key:{widget:"column",grow:1,justify:"center",children:["label"]},
 label:{widget:"text",text:"+"}}
```
"#,
        )
        .unwrap();
        let ctx = egui::Context::default();
        for height in [400., 600.] {
            show_column_scene(&ctx, &mut view, height);
            let body = view.geometry["body"];
            let one = view.geometry["one"];
            let two = view.geometry["two"];
            assert_eq!(one.top(), body.top() + 10.);
            assert_eq!(two.top(), one.bottom() + 8.);
            assert_eq!(two.bottom(), body.bottom() - 10.);
            assert_eq!(one.height(), two.height());
            assert_eq!(view.geometry["key"].height(), one.height());
            assert!(!view.geometry.contains_key("hidden"));
        }
    }
}

/// Whether one fill takes the room of children that a row draws after it.
/// `align: "end"` draws from the right, so there it is the children before it.
/// A baseline row of texts gives each its natural width, and has no fault.
/// Rows that are measured for another reason are left as they are.
fn lone_fill_starves(node: &Node, nodes: &BTreeMap<String, Node>, greedy: &[bool]) -> bool {
    let measured = node.ports.get("equal_height") == Some(&Value::Bool(true))
        || children(node).filter_map(|c| nodes.get(c)).any(|n| {
            n.ports.get("hidden") != Some(&Value::Bool(true))
                && ["grow", "shrink", "basis"]
                    .iter()
                    .any(|p| num(n, p).unwrap_or(0.) > 0.)
        });
    if measured {
        return false;
    }
    let mut at = greedy.iter().enumerate().filter(|(_, greedy)| **greedy);
    let (Some((fill, _)), None) = (at.next(), at.next()) else {
        return false;
    };
    match text(node, "align") {
        "end" => fill > 0,
        "baseline" => false,
        _ => fill + 1 < greedy.len(),
    }
}

/// A `justify: "between"` row draws its first child, then the others from the
/// right. A fill then takes all the room of the children drawn after it.
fn between_fill_starves(greedy: &[bool]) -> bool {
    greedy.len() > 1 && (greedy[0] || greedy.iter().skip(2).any(|greedy| *greedy))
}

fn row_measurable(node: &Node, nodes: &BTreeMap<String, Node>, depth: usize) -> bool {
    if depth > 32 {
        return false;
    }
    if node.ports.get("hidden") == Some(&Value::Bool(true)) {
        return true;
    }
    match node.family.as_str() {
        "text" | "image" | "drawing" | "spacer" | "field" | "button" | "control" => true,
        "row" | "column" | "grid" => children(node).all(|c| {
            nodes
                .get(c)
                .is_some_and(|n| row_measurable(n, nodes, depth + 1))
        }),
        _ => false,
    }
}

#[cfg(test)]
thread_local! {static PALETTE_PASSES:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};}

#[cfg(test)]
mod round8_tests {
    use super::*;
    #[test]
    fn above_budget_live_text_keeps_cached_galleys_across_frames() {
        let mut nodes = serde_json::Map::new();
        let mut kids = Vec::new();
        for i in 0..4 {
            let id = format!("t{i}");
            kids.push(id.clone());
            nodes.insert(id, json!({"widget":"text","text":format!("= $model.t{i}")}));
        }
        nodes.insert("root".into(), json!({"widget":"column","children":kids}));
        let mut view = SceneView::new(&format!(
            "---\nscene: 1\nname: budget\ncitizen: test\n---\n```mix\n{}\n```\n",
            Value::Object(nodes)
        ))
        .unwrap();
        let mut model = serde_json::Map::new();
        for i in 0..4 {
            model.insert(
                format!("t{i}"),
                json!(format!("{} {i}", "a".repeat(100_000))),
            );
        }
        view.apply_model(Value::Object(model)).unwrap();
        let ctx = egui::Context::default();
        let mut retained = BTreeMap::new();
        for frame in 0..5 {
            MEASUREMENT_WORK.set(0);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                view.show(ui);
            });
            out.textures_delta.clear();
            assert!(view.painted.bytes <= PAINTED_BYTES);
            assert!(
                !view.painted.entries.is_empty() && view.painted.entries.len() < 4,
                "live set exceeds budget"
            );
            if frame == 0 {
                retained = view
                    .painted
                    .entries
                    .iter()
                    .map(|(k, e)| (k.clone(), e.1.clone()))
                    .collect();
            } else {
                assert_eq!(MEASUREMENT_WORK.get(), 4 - retained.len());
                for (k, galley) in &retained {
                    assert!(
                        std::sync::Arc::ptr_eq(galley, &view.painted.entries[k].1),
                        "cached node reshaped: {k}"
                    );
                }
            }
        }
    }
    #[test]
    fn palette_hash_runs_once_per_frame_for_many_text_nodes() {
        let mut nodes = serde_json::Map::new();
        let mut kids = Vec::new();
        for i in 0..100 {
            let id = format!("t{i}");
            kids.push(id.clone());
            nodes.insert(id, json!({"widget":"text","text":"label"}));
        }
        nodes.insert("root".into(), json!({"widget":"column","children":kids}));
        let mut view = SceneView::new(&format!(
            "---\nscene: 1\nname: palette-count\ncitizen: test\n---\n```mix\n{}\n```\n",
            Value::Object(nodes)
        ))
        .unwrap();
        let ctx = egui::Context::default();
        for _ in 0..3 {
            PALETTE_PASSES.set(0);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                view.show(ui);
            });
            out.textures_delta.clear();
            assert_eq!(PALETTE_PASSES.get(), 1);
        }
    }
    #[test]
    fn sibling_lists_with_shared_item_ids_keep_separate_paint_entries() {
        let mut view=SceneView::new("---\nscene: 1\nname: list-scopes\ncitizen: test\n---\n```mix\n{root:{widget:\"column\",children:[\"left\",\"right\"]},left:{widget:\"list\",row:\"t\",row_height:24,rows:[{id:\"one\",cells:[\"Alpha\"]}]},right:{widget:\"list\",row:\"t\",row_height:24,rows:[{id:\"one\",cells:[\"Beta\"]}]},t:{widget:\"text\",text:\"{cells[0]}\"}}\n```\n").unwrap();
        let ctx = egui::Context::default();
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                view.show(ui);
            });
            out.textures_delta.clear();
            assert_eq!(view.painted.entries.len(), 2);
        }
        let texts: Vec<_> = view
            .painted
            .entries
            .values()
            .map(|e| e.1.job.text.as_str())
            .collect();
        assert!(texts.contains(&"Alpha") && texts.contains(&"Beta"));
    }
}
