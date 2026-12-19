// SPDX-License-Identifier: MIT OR Apache-2.0
//! One-shot handoff from a surface's paint pass to a local Bus caller.
use super::*;
use crate::view::readback::{Readback, rect_json};
use egui::{Pos2, Rect, Vec2, emath::TSTransform};
use std::collections::BTreeSet;
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) struct Layouts {
    shown: BTreeMap<Key, String>,
    waiting: BTreeMap<Key, BTreeMap<u64, oneshot::Sender<Arc<Frame>>>>,
    staged: BTreeMap<Key, (u64, Frame)>,
    next: u64,
    pub(super) captures: u64,
}

pub(super) struct Frame {
    pub(super) geometry: Readback,
    scene: String,
    content: Arc<Content>,
    output: String,
    surface: Rect,
    scale: f32,
    zoom: f32,
}

impl Frame {
    fn reply(&self, filter: Option<&BTreeSet<String>>) -> Value {
        let transform = TSTransform {
            scaling: self.zoom,
            translation: self.surface.min.to_vec2(),
        };
        let (nodes, rows) = self.geometry.reply(&self.content, transform, filter);
        let mut reply = json!({
            "scene": self.scene, "revision": self.content.revision,
            "output": self.output, "scale": self.scale, "surface": rect_json(self.surface),
            "nodes": nodes, "rows": rows
        });
        if !mount::is_toast(&self.content.tree) && !mount::is_dialog(&self.content.tree) {
            reply["page"] = json!(mount::page_id(&self.content.tree));
        }
        if let Some(opacity) = self.geometry.opacity {
            reply["opacity"] = json!(opacity);
        }
        let leaving = self.geometry.exits(transform, filter);
        if !leaving.is_empty() {
            reply["leaving"] = Value::Object(leaving);
        }
        reply
    }
}

impl Layouts {
    pub(super) fn visibility(&mut self, key: &Key, scene: Option<&str>) {
        if self
            .shown
            .get(key)
            .is_some_and(|shown| Some(shown.as_str()) == scene)
        {
            return;
        }
        self.shown.remove(key);
        self.waiting.remove(key);
        self.staged.remove(key);
    }

    pub(super) fn begin(&self, key: &Key, scene: &str) -> Option<u64> {
        if self.shown.get(key).is_some_and(|shown| shown == scene) {
            self.waiting.get(key)?.last_key_value().map(|(id, _)| *id)
        } else {
            None
        }
    }

    pub(super) fn stage(&mut self, key: Key, id: u64, frame: Frame) {
        if self
            .waiting
            .get(&key)
            .and_then(|waiters| waiters.first_key_value())
            .is_some_and(|(first, _)| *first <= id)
        {
            self.staged.insert(key, (id, frame));
        }
    }

    pub(super) fn skipped(&mut self, key: &Key) {
        self.staged.remove(key);
    }

    pub(super) fn presented(&mut self, key: Key, scene: &str) {
        if self.shown.get(&key).is_none_or(|shown| shown != scene) {
            self.shown.insert(key.clone(), scene.to_owned());
        }
        if let Some((id, frame)) = self.staged.remove(&key) {
            self.captures += 1;
            let frame = Arc::new(frame);
            if let Some(waiters) = self.waiting.get_mut(&key) {
                while waiters
                    .first_key_value()
                    .is_some_and(|(first, _)| *first <= id)
                {
                    let (_, sender) = waiters.pop_first().expect("checked first waiter");
                    let _ = sender.send(frame.clone());
                }
                if waiters.is_empty() {
                    self.waiting.remove(&key);
                }
            }
        }
    }

    fn cancel(&mut self, key: &Key, id: u64) {
        if let Some(waiters) = self.waiting.get_mut(key) {
            waiters.remove(&id);
            if waiters.is_empty() {
                self.waiting.remove(key);
                self.staged.remove(key);
            }
        }
    }
}

pub(super) fn paint(
    state: &Shared,
    key: Key,
    scene: &str,
    view: &mut SceneUi,
    ui: &mut egui::Ui,
    messages: &mut Vec<SceneMessage>,
    surface: (&SurfaceInfo, impl FnOnce() -> Option<Vec2>),
) {
    let (info, locate) = surface;
    let request = state.lock().unwrap().layouts.begin(&key, scene);
    let Some((id, origin)) = request.and_then(|id| locate().map(|origin| (id, origin))) else {
        view.show(ui, messages);
        return;
    };
    let mut geometry = Readback::default();
    view.show_with_readback(ui, messages, Some(&mut geometry));
    let frame = Frame {
        geometry,
        scene: scene.to_owned(),
        content: view.content().clone(),
        output: key.0.clone(),
        surface: Rect::from_min_size(
            Pos2::ZERO + origin,
            egui::vec2(info.width as f32, info.height as f32),
        ),
        scale: info.scale,
        zoom: ui.ctx().zoom_factor(),
    };
    state.lock().unwrap().layouts.stage(key, id, frame);
}

fn refused(scene: &str, hint: &str) -> (u8, Value) {
    (
        10,
        json!({
            "error_code":"SCENE_NOT_RENDERED", "scene":scene,
            "message":format!("Scene {scene} has no presented frame available on the requested output"),
            "hint":hint
        }),
    )
}

pub(super) async fn query(state: &Shared, args: &Value) -> (u8, Value) {
    let Some(scene) = args["scene"].as_str().filter(|name| !name.is_empty()) else {
        return (
            10,
            json!({"error_code":"BAD_ARGUMENT","message":"scene must be a non-empty string"}),
        );
    };
    let output = match args.get("output") {
        None => None,
        Some(Value::String(output)) => Some(output.as_str()),
        _ => {
            return (
                10,
                json!({"error_code":"BAD_ARGUMENT","message":"output must be a string"}),
            );
        }
    };
    let filter: Option<BTreeSet<String>> = match args.get("nodes") {
        None => None,
        Some(Value::Array(nodes)) if nodes.iter().all(Value::is_string) => Some(
            nodes
                .iter()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect(),
        ),
        _ => {
            return (
                10,
                json!({"error_code":"BAD_ARGUMENT","message":"nodes must be an array of node IDs"}),
            );
        }
    };
    let (key, context, id, rx, hint) = {
        let mut state = state.lock().unwrap();
        let hint = match state.store.scene(scene) {
            Some(entry) if mount::is_toast(entry.tree()) => "Show the toast with shell.toast.show.",
            Some(entry) if mount::is_dialog(entry.tree()) => {
                "Open the scene as a dialog in a host that presents dialogs."
            }
            Some(_) => {
                "Select the scene's panel page with shell.panel.page.set and open its edge with shell.panel.show."
            }
            None => "Load the scene with shell.scene.load and show it.",
        };
        let output = output.map(|name| {
            state
                .outputs
                .get(name)
                .and_then(|row| row["name"].as_str())
                .unwrap_or(name)
        });
        let Some((key, context)) = state
            .layouts
            .shown
            .iter()
            .find(|(key, name)| *name == scene && output.is_none_or(|output| output == key.0))
            .and_then(|(key, _)| {
                state
                    .contexts
                    .get(key)
                    .map(|ctx| (key.clone(), ctx.clone()))
            })
        else {
            return refused(scene, hint);
        };
        let id = state.layouts.next;
        state.layouts.next += 1;
        let (tx, rx) = oneshot::channel();
        let waiters = state.layouts.waiting.entry(key.clone()).or_default();
        if waiters.len() >= 32 {
            return (
                10,
                json!({"error_code":"BUSY","message":"Too many pending layout requests"}),
            );
        }
        waiters.insert(id, tx);
        (key, context, id, rx, hint)
    };
    // A timed repaint uses egui's one-shot path for this context.
    context.request_repaint_after(Duration::from_millis(1));
    match tokio::time::timeout(Duration::from_millis(100), rx).await {
        Ok(Ok(frame)) => (0, frame.reply(filter.as_ref())),
        _ => {
            state.lock().unwrap().layouts.cancel(&key, id);
            refused(scene, hint)
        }
    }
}
