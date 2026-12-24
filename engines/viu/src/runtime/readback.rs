// SPDX-License-Identifier: MIT OR Apache-2.0
//! One-shot handoff from a surface's paint pass to a local Bus caller.
use super::*;
use crate::view::readback::Readback;
use egui::{Pos2, Rect, Vec2, emath::TSTransform};
use std::collections::BTreeSet;
use tokio::sync::oneshot;
use viu::scene_layout::{
    NAME_LIMIT_BYTES, bad_layout_argument, name_too_long, node_filter, rect_json,
};

const MAX_PENDING: usize = 32;
const FRAME_TIMEOUT: Duration = Duration::from_millis(500);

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
        let (nodes, rows) = self.geometry.reply(transform, filter);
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

    fn enqueue(&mut self, key: &Key) -> Result<(u64, oneshot::Receiver<Arc<Frame>>), (u8, Value)> {
        if self.waiting.values().map(BTreeMap::len).sum::<usize>() >= MAX_PENDING {
            return Err(viu::scene_layout::layout_busy());
        }
        let id = self.next;
        self.next += 1;
        let (tx, rx) = oneshot::channel();
        self.waiting.entry(key.clone()).or_default().insert(id, tx);
        Ok((id, rx))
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
    geometry.complete(view.content());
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

pub(super) fn refused(scene: &str, hint: &str) -> (u8, Value) {
    // Never echo more than the accepted name length back to a caller.
    let mut end = scene.len().min(NAME_LIMIT_BYTES);
    while !scene.is_char_boundary(end) {
        end -= 1;
    }
    let scene = &scene[..end];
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
    // Bounded before any refusal echoes it back.
    if scene.len() > NAME_LIMIT_BYTES
        || args["output"]
            .as_str()
            .is_some_and(|output| output.len() > NAME_LIMIT_BYTES)
    {
        return name_too_long();
    }
    let output = match args.get("output") {
        None | Some(Value::Null) => None,
        Some(Value::String(output)) => Some(output.as_str()),
        _ => {
            return (
                10,
                json!({"error_code":"BAD_ARGUMENT","message":"output must be a string"}),
            );
        }
    };
    let filter = match node_filter(args) {
        Ok(filter) => filter,
        Err(message) => return bad_layout_argument(message),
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
        let (id, rx) = match state.layouts.enqueue(&key) {
            Ok(waiter) => waiter,
            Err(reply) => return reply,
        };
        (key, context, id, rx, hint)
    };
    // A timed repaint uses egui's one-shot path for this context.
    context.request_repaint_after(Duration::from_millis(1));
    match tokio::time::timeout(FRAME_TIMEOUT, rx).await {
        Ok(Ok(frame)) => (0, frame.reply(filter.as_ref())),
        _ => {
            state.lock().unwrap().layouts.cancel(&key, id);
            refused(scene, hint)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_capture_limit_is_shared_across_surfaces() {
        let mut layouts = Layouts::default();
        let top = ("test".into(), "top".into());
        let right = ("test".into(), "right".into());
        let toast = ("test".into(), "toast".into());
        let pending: Vec<_> = (0..MAX_PENDING)
            .map(|index| {
                layouts
                    .enqueue(if index % 2 == 0 { &top } else { &right })
                    .unwrap()
            })
            .collect();
        let (rc, reply) = layouts.enqueue(&toast).err().unwrap();
        assert_eq!(rc, 10);
        assert_eq!(reply["error_code"], "BUSY");
        assert!(reply["hint"].is_string());
        layouts.cancel(&top, pending[0].0);
        assert!(layouts.enqueue(&toast).is_ok());
    }

    #[tokio::test]
    async fn null_output_is_equivalent_to_omission() {
        let state = Arc::new(Mutex::new(State::new()));
        let omitted = query(&state, &json!({"scene":"notes"})).await;
        let null = query(&state, &json!({"scene":"notes","output":null})).await;
        assert_eq!(omitted.1["error_code"], "SCENE_NOT_RENDERED");
        assert_eq!(null, omitted);
    }

    #[tokio::test]
    async fn long_scene_or_output_names_are_refused_not_echoed() {
        let state = Arc::new(Mutex::new(State::new()));
        let long = "s".repeat(NAME_LIMIT_BYTES + 1);
        for args in [
            json!({"scene": long}),
            json!({"scene":"notes","output": long}),
        ] {
            let (rc, reply) = query(&state, &args).await;
            assert_eq!(rc, 10);
            assert_eq!(reply["error_code"], "BAD_ARGUMENT");
            assert!(!reply.to_string().contains(&long), "{reply}");
        }
        let ok = query(&state, &json!({"scene": "s".repeat(NAME_LIMIT_BYTES)})).await;
        assert_eq!(ok.1["error_code"], "SCENE_NOT_RENDERED");
        // The refusal itself is bounded for every caller, multibyte included:
        // 3-byte chars put the cap mid-character (256 = 3 * 85 + 1), so the
        // boundary walk must step back to byte 255.
        let name = "€".repeat(NAME_LIMIT_BYTES);
        assert!(!name.is_char_boundary(NAME_LIMIT_BYTES));
        let (_, reply) = refused(&name, "hint");
        let echoed = reply["scene"].as_str().unwrap();
        assert_eq!(echoed.len(), NAME_LIMIT_BYTES - 1);
        assert!(name.starts_with(echoed));
    }
}
