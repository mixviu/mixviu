// SPDX-License-Identifier: MIT OR Apache-2.0
//! Thin native viewport/Bus host for the Mix-authored chooser scene. The
//! imported files engine runs on an existing Viu evaluator worker.
use crate::input::Input;
type Reply = tokio::sync::oneshot::Sender<(u8, serde_json::Value)>;
use crate::{
    native_bus::{Endpoint, Request},
    runtime::{Program, Runtime, Services, Wake},
    view::SceneView,
};
use eframe::egui;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
};
fn viewport(id: &str) -> egui::ViewportId {
    egui::ViewportId::from_hash_of(("viu-files", id))
}
type Windows = Arc<Mutex<BTreeMap<String, Arc<Mutex<Window>>>>>;

struct Effect {
    args: Value,
    driven: bool,
}

/// The live sizes a chooser scene reads as `__viu_metrics`.
pub fn metrics(ctx: &egui::Context) -> Value {
    let style = ctx.global_style();
    let chrome = toolkit::chrome::Chrome::of(ctx);
    json!({
        "item_spacing_x": style.spacing.item_spacing.x,
        "item_spacing_y": style.spacing.item_spacing.y,
        "control_row_height": chrome.style.control,
        "field_height": toolkit::field::height_of(ctx),
        "height": ctx.content_rect().height(),
        "dialog_resize_max_share": chrome.style.dialog_resize_max_share,
        "dialog_pad": chrome.style.space_md,
        "dialog_field_gap": chrome.style.space_sm,
    })
}
/// The least height of a chooser window at the installed text size. `minimum`
/// is the model's, for text at the default size. The strip under the list may
/// take up to 48% of the dock below the title bar. Allow five window points
/// per extra field point for the name, one choice and the growing path.
pub fn minimum_height(ctx: &egui::Context, minimum: f32) -> f32 {
    let body = egui::TextStyle::Body.resolve(&ctx.global_style()).size;
    let grown =
        toolkit::field::text_height(ctx, body, 1) - toolkit::field::text_height(ctx, 0.0, 1);
    minimum + 5.0 * grown
}
fn is_driven_input(command: &str) -> bool {
    command.starts_with("files.ui.") && !matches!(command, "files.ui.tree" | "files.ui.capture")
}

struct Window {
    id: String,
    ready: bool,
    worker: Runtime,
    view: Option<SceneView>,
    scene: String,
    active_scene: String,
    active_framed: bool,
    #[cfg(test)]
    scene_parses: usize,
    model: Value,
    error: String,
    pending: BTreeMap<u64, bool>,
    input: Input,
    requests: VecDeque<Request>,
    input_reply: Option<Reply>,
    driven_pass: bool,
    capture: crate::capture::Capture,
    capture_reply: Option<Reply>,
    effect: Option<Effect>,
    seen_effect: u64,
    closed: bool,
    engine_pending: bool,
    input_error: Option<String>,
    created: std::time::Instant,
    mapped: bool,
    /// The size the window opened at. A later change would resize it.
    opened: Option<[f32; 2]>,
    applied_focus: Option<Value>,
    focus_before_remount: Option<Value>,
    fatal: Option<String>,
    frame: crate::window_frame::WindowFrame,
    session_values: Value,
    session_snapshot: Value,
    style_snapshot: Value,
    app: String,
    file_theme: toolkit::Theme,
    last_ui: settings::model::CommonUi,
}
impl Window {
    fn new(
        open: &crate::chooser::Prepared,
        app_dir: &std::path::Path,
        profile: &std::path::Path,
        home: &Value,
        ctx: &egui::Context,
    ) -> Result<Self, String> {
        let id = open.open.id.clone();
        let context = ctx.clone();
        let vid = viewport(&id);
        let wake: Wake = Arc::new(move || {
            context.request_repaint_of(vid);
            context.request_repaint_of(egui::ViewportId::ROOT);
        });
        let mut worker = Runtime::new(32, wake.clone(), None);
        let path = app_dir.join("chooser.mix");
        worker
            .load(Program {
                source: std::fs::read_to_string(&path).map_err(|e| e.to_string())?,
                path,
                scene: "chooser".into(),
                citizen: "files-window".into(),
            })
            .map_err(|e| format!("{e:?}"))?;
        let mut request = open.open.request.body().map_err(|e| e.message)?;
        if let Some(body) = request.as_object_mut() {
            body.remove("parent_window");
        }
        let sequence = worker
            .event(
                "chooser.open".into(),
                json!({"id":id,"caller":open.open.caller,"request":request,"home":home,"profile":profile}),
            )
            .map_err(|e| format!("{e:?}"))?;
        let captures = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("viu-chooser-captures")
            .join(&id);
        Ok(Self {
            id,
            ready: open.ready,
            worker,
            view: None,
            scene: std::fs::read_to_string(app_dir.join("chooser.scene.mix"))
                .map_err(|e| e.to_string())?,
            active_scene: String::new(),
            active_framed: false,
            #[cfg(test)]
            scene_parses: 0,
            model: json!({}),
            error: String::new(),
            pending: BTreeMap::from([(sequence, false)]),
            input: Input::default(),
            requests: VecDeque::new(),
            input_reply: None,
            driven_pass: false,
            capture: crate::capture::Capture::new(captures, wake),
            capture_reply: None,
            effect: None,
            seen_effect: 0,
            closed: false,
            engine_pending: false,
            input_error: None,
            created: std::time::Instant::now(),
            mapped: false,
            opened: None,
            applied_focus: None,
            focus_before_remount: None,
            fatal: None,
            frame: crate::window_frame::WindowFrame::undecorated(),
            session_values: json!({}),
            session_snapshot: json!({}),
            style_snapshot: Value::Null,
            app: app_dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("files")
                .into(),
            file_theme: toolkit::Theme::load(),
            last_ui: Default::default(),
        })
    }
    fn state(&self) -> Value {
        let geometry: BTreeMap<_, _> = self
            .view
            .as_ref()
            .into_iter()
            .flat_map(|v| &v.geometry)
            .map(|(id, r)| {
                (
                    id.clone(),
                    json!({"min":[r.min.x,r.min.y],"max":[r.max.x,r.max.y]}),
                )
            })
            .collect();
        json!({"settings":self.session_values,"ready":self.ready&&self.mapped&&self.view.as_ref().is_some_and(|view|view.current_revision_drawn()),"request":self.id,"model":self.model,"geometry":geometry,"error":self.error,"pending":self.pending.len(),"endpoint":"model applied/native input consumed; physical presentation unmeasured"})
    }
    fn call(&mut self, args: Value, driven: bool) {
        match self.worker.event("chooser.call".into(), args) {
            Ok(seq) => {
                self.pending.insert(seq, driven);
            }
            Err(error) => self.error = format!("BUSY: {error:?}"),
        }
    }
    fn not_ready(&self) -> Value {
        crate::app_host::not_ready(self.fatal.as_deref().unwrap_or_default())
    }
    fn poll(&mut self, ctx: &egui::Context) -> Result<(), String> {
        if let Some(error) = &self.fatal {
            return Err(error.clone());
        }
        let result = self.poll_inner(ctx);
        if let Err(error) = &result {
            self.fatal = Some(error.clone());
        }
        result
    }
    fn poll_inner(&mut self, ctx: &egui::Context) -> Result<(), String> {
        for result in self.worker.drain() {
            let driven = self.pending.remove(&result.sequence).unwrap_or(false);
            if let Some(error) = result.error {
                return Err(error);
            }
            if let Some(reply) = result.reply
                && reply.rc >= 10
            {
                self.error = reply.body.to_string();
                if driven {
                    self.input_error = Some(self.error.clone());
                }
            }
            if let Some(model) = result.model {
                let style = (model["frame"].is_null()
                    && self.model["appearance"] != model["appearance"])
                    .then(|| crate::appearance::resolve(&model["appearance"]))
                    .transpose()?;
                let source = model["presentation"]["scene"]
                    .as_str()
                    .unwrap_or(&self.scene);
                let framed = model["frame"].is_object();
                if self.view.is_some()
                    && self.active_scene == source
                    && self.active_framed == framed
                {
                    self.view.as_mut().unwrap().apply_model(model.clone())?;
                } else {
                    let mut view = if framed {
                        crate::gold_frame::mount(source, model.clone())?
                    } else {
                        SceneView::with_model(source, model.clone())?
                    };
                    let same_focus = model["focus"] == self.model["focus"];
                    if let Some(previous) = &mut self.view {
                        view.remount_text_from(previous, same_focus);
                    }
                    let applied = self
                        .applied_focus
                        .take()
                        .or(self.focus_before_remount.take());
                    self.focus_before_remount = applied.filter(|_| same_focus);
                    self.view = Some(view);
                    self.active_scene = source.to_owned();
                    self.active_framed = framed;
                    #[cfg(test)]
                    {
                        self.scene_parses += 1;
                    }
                }
                let serial = model["effect"]["serial"].as_u64().unwrap_or(0);
                if serial > self.seen_effect {
                    self.seen_effect = serial;
                    self.effect = Some(Effect {
                        args: model["effect"].clone(),
                        driven,
                    });
                }
                self.model = model;
                if let Some(style) = style {
                    crate::appearance::install_style(ctx, &self.model["appearance"], style);
                }
            }
        }
        Ok(())
    }
    fn show(&mut self, ui: &mut egui::Ui) {
        self.mapped = true;
        let driven = std::mem::take(&mut self.driven_pass);
        let ctx = ui.ctx().clone();
        let framed = self.model["frame"].is_object();
        let style_key = json!({"values":self.session_snapshot["state"]["values"],"lost":self.session_snapshot["state"]["lost"]});
        if framed && style_key["values"].is_object() && self.style_snapshot != style_key {
            match crate::appearance::install_session(
                &ctx,
                &self.session_snapshot,
                &self.app,
                &self.file_theme,
                &self.last_ui,
            ) {
                Ok(common) => {
                    self.last_ui = common;
                    self.style_snapshot = style_key;
                    ctx.request_repaint();
                }
                Err(error) => self.error = error,
            }
        }
        if !framed {
            ui.painter().rect_filled(
                ui.max_rect(),
                0.0,
                crate::appearance::root_surface(&ctx, ui.visuals()),
            );
        }
        if framed {
            let mut settings = self.session_values.clone();
            if let Some(values) = self.model["window_settings"].as_object() {
                for (key, value) in values {
                    settings[key] = value.clone();
                }
            }
            if self.model["window_settings"]["window.decorations"] == "csd" {
                toolkit::chrome::client_side(&ctx);
            }
            crate::rich::configure_menu(&ctx, &settings, None);
            let title = self.model["window_title"].as_str().unwrap_or_default();
            self.frame
                .show_with_chrome(ui, title, &settings, true, true);
            if let Some(view) = &mut self.view {
                let slots = self
                    .frame
                    .geometry
                    .get("window.header.content")
                    .map(|rect| BTreeMap::from([("window.header.content".into(), *rect)]))
                    .unwrap_or_default();
                if let Err(error) = view.set_slots(slots) {
                    self.error = error;
                }
                let mut projected = self.model.clone();
                projected["__viu_window_client"] = json!(crate::window_frame::is_client(&settings));
                projected["__viu_metrics"] = metrics(&ctx);
                if let Err(error) = view.apply_model(projected) {
                    self.error = error;
                }
            }
        }
        if let Some((_, result)) = self.capture.poll(&ctx)
            && let Some(reply) = self.capture_reply.take()
        {
            let _ = reply.send(match result {
                Ok(body) => (0, body),
                Err(error) => (20, json!({"error_code":"CAPTURE_FAILED","message":error})),
            });
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.closed {
            self.closed = true;
            self.effect = Some(Effect {
                args: json!({"command":"cancel","body":{"request":self.id}}),
                driven: false,
            });
        }
        while let Some(request) = self.requests.pop_front() {
            if is_driven_input(&request.command)
                && (self.input_reply.is_some() || self.engine_pending || self.effect.is_some())
            {
                self.requests.push_front(request);
                break;
            }
            let Request {
                command,
                args,
                reply,
                ..
            } = request;
            let suffix = command.strip_prefix("files.ui.").unwrap_or("");
            if suffix == "tree" {
                let _ = reply.send((0, self.state()));
                continue;
            }
            if !self.ready || self.view.is_none() {
                let _ = reply.send((10, self.not_ready()));
                continue;
            }
            if suffix == "capture" {
                match self.capture.request(&ctx, args["name"].as_str()) {
                    Ok(_) => self.capture_reply = Some(reply),
                    Err(error) => {
                        let _ = reply
                            .send((10, json!({"error_code":"CAPTURE_REFUSED","message":error})));
                    }
                }
                continue;
            }
            if command == "files.window.state" {
                let v = ctx.input(|i| i.viewport().clone());
                let _=reply.send((0,json!({"inner_rect":v.inner_rect.map(|r|[r.min.x,r.min.y,r.width(),r.height()]),"focused":v.focused})));
                continue;
            }
            if command == "files.window" {
                if let Some(size) = args["size"].as_array().filter(|a| a.len() == 2)
                    && let (Some(w), Some(h)) = (size[0].as_f64(), size[1].as_f64())
                    && w.is_finite()
                    && h.is_finite()
                    && (320.0..=8000.0).contains(&w)
                    && (240.0..=8000.0).contains(&h)
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                        w as f32, h as f32,
                    )));
                    let _ = reply.send((0, json!({"accepted":true})));
                    continue;
                }
                let _ = reply.send((10, json!({"error_code":"INVALID_ARGUMENT","message":"files.window needs a size of 320 to 8000 by 240 to 8000","hint":"files.window {\"size\":[960,640]}"})));
                continue;
            }
            match self.input.queue(suffix, &args, self.view.as_mut().unwrap()) {
                Ok(()) => {
                    self.input_reply = Some(reply);
                    self.input_error = None;
                    ctx.request_repaint();
                }
                Err(error) => {
                    let mut body = json!({"error_code":"INPUT_REFUSED","message":error});
                    if matches!(suffix, "click" | "hover" | "scroll" | "drag" | "pointer") {
                        body["hint"] = json!(
                            "Target a scene key listed under geometry in files.ui.tree, for example files.ui.click {\"key\":\"cancel\"}, or pass x and y"
                        );
                    }
                    let _ = reply.send((10, body));
                }
            }
        }
        if framed {
            self.frame.content_edges(ui);
        }
        if let Some(view) = &mut self.view {
            let events = ui.add_enabled_ui(self.ready, |ui| view.show(ui)).inner;
            for event in events {
                if let Err(error) = self.view.as_ref().unwrap().admit_intent(
                    event.body["id"].as_str().unwrap_or(""),
                    event.body["action"].as_str().unwrap_or(""),
                    &event.body["value"],
                ) {
                    self.error = error;
                    continue;
                }
                let mut args = event.body;
                args["command"] = json!("intent");
                self.call(args, driven);
            }
        } else {
            ui.label("Loading chooser…");
        }
        if framed {
            let reserved = self
                .view
                .as_ref()
                .and_then(|v| v.allocated_region("gold-captions"));
            self.frame.finish_captions(ui, reserved);
            self.frame.edges(ui);
            if let Some(view) = &mut self.view {
                view.geometry.extend(self.frame.geometry.clone());
            }
            if self.frame.close_requested && !self.closed {
                self.closed = true;
                self.effect = Some(Effect {
                    args: json!({"command":"cancel","body":{"request":self.id}}),
                    driven,
                });
            }
        }
        if let Some(view) = &mut self.view {
            if let Some(error) = view.take_focus_error() {
                self.error = error.clone();
                if self.input_reply.is_some() {
                    self.input_error = Some(error);
                }
            }
            let focus = &self.model["focus"];
            let restored = view.take_remounted_text_focus();
            let prior = self.focus_before_remount.take();
            if focus.is_null() {
                self.applied_focus = None;
            } else if restored && prior.as_ref() == Some(focus) {
                self.applied_focus = prior;
            } else if self.applied_focus.as_ref() != Some(focus)
                && view.request_focus_value(focus).is_ok()
            {
                self.applied_focus = Some(focus.clone());
                ctx.request_repaint();
            }
        }
        if self.ready
            && self.model["values"]["form"]["open"] != true
            && !self.view.as_ref().is_some_and(|v| v.text_input_active())
        {
            let keys:Vec<_>=ctx.input(|input|input.events.iter().filter_map(|event|{
                if let egui::Event::Key{key,pressed:true,repeat:false,modifiers,..}=event{Some(json!({"command":"key","key":crate::input::key_name(*key),"ctrl":modifiers.ctrl,"shift":modifiers.shift,"alt":modifiers.alt}))}else{None}
            }).collect());
            for key in keys {
                self.call(key, driven);
            }
        }
        if self.input.now.is_empty() {
            if let Some(next) = self.input.later.pop_front() {
                self.input.now = next;
                ctx.request_repaint();
            } else if self.pending.is_empty()
                && self.effect.is_none()
                && !self.engine_pending
                && !self
                    .view
                    .as_ref()
                    .is_some_and(|v| v.focus_pending() || !v.current_revision_drawn())
                && let Some(reply) = self.input_reply.take()
            {
                let mut state = self.state();
                let rc = if let Some(error) = self.input_error.take() {
                    state["message"] = json!(error);
                    10
                } else {
                    0
                };
                let _ = reply.send((rc, state));
                if !self.requests.is_empty() {
                    ctx.request_repaint();
                }
            }
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        for request in self.requests.drain(..) {
            let _ = request
                .reply
                .send((20, json!({"error_code":"OWNER_CLOSED"})));
        }
        if let Some(reply) = self.input_reply.take() {
            let _ = reply.send((20, json!({"error_code":"CHOOSER_CLOSED"})));
        }
        if let Some(reply) = self.capture_reply.take() {
            let _ = reply.send((20, json!({"error_code":"CHOOSER_CLOSED"})));
        }
    }
}
/// Viewer windows open at once.
const MAX_VIEWERS: usize = 8;
/// Bus commands one chooser window holds until its next frame.
const MAX_REQUESTS: usize = 32;

/// The options of `files.view`. The viewer checks their values; its own list in
/// `apps/dopus/viewer/core.mix` is the same.
const VIEW_OPTIONS: [&str; 6] = ["path", "paths", "index", "fullscreen", "autoplay", "at_ms"];

/// The refusal of an option that `files.view` does not have, before a window opens for it.
fn unknown_view_option(args: &Value) -> Option<Value> {
    let name = args
        .as_object()?
        .keys()
        .find(|name| !VIEW_OPTIONS.contains(&name.as_str()))?;
    Some(
        json!({"error_code":"INVALID_ARGUMENT","message":format!("files.view has no option {name:?}"),"hint":format!("Its options are {}, e.g. files.view {{\"path\":\"/home/user/picture.png\"}}", VIEW_OPTIONS.join(", "))}),
    )
}

fn unknown_command(command: &str) -> Value {
    json!({"error_code":"UNKNOWN_COMMAND","message":format!("The file requester has no command {command}"),"hint":"HELP lists the commands"})
}

enum Pending {
    External {
        reply: Reply,
        delivery: Arc<AtomicU8>,
        choose: bool,
    },
    Window {
        id: String,
        driven: bool,
    },
    Internal,
}
struct Shell {
    selection: crate::terminal::clipboard::Clipboard,
    clear_context: egui::Context,
    app_dir: PathBuf,
    profile: PathBuf,
    topic: String,
    home: Value,
    bus: Endpoint,
    service: crate::chooser::Service,
    engine: Runtime,
    pending: BTreeMap<u64, Pending>,
    delivery: BTreeMap<String, Arc<AtomicU8>>,
    windows: Windows,
    viewers: BTreeMap<String, Arc<Mutex<crate::app_host::ProviderWindow>>>,
    next_viewer: u64,
    quitting: Option<Reply>,
    error: String,
    session: crate::session::Session,
    file_theme: toolkit::Theme,
    last_ui: settings::model::CommonUi,
    app: String,
}
impl Shell {
    /// Hand an engine answer to the window whose effect asked for it. When the
    /// effect ended the request, the input that caused it succeeded.
    fn window_answered(&self, id: &str, driven: bool, answer: (u8, Value)) {
        let Some(window) = self.windows.lock().unwrap().get(id).cloned() else {
            return;
        };
        let mut window = window.lock().unwrap();
        window.engine_pending = false;
        // The engine includes the id only when this call produced the terminal
        // outcome. A repeated cancel can return rc 0 with no such record.
        let (rc, mut body) = answer;
        let ended = body["closed_request"].as_str() == Some(id);
        if let Some(effect_body) = body.as_object_mut().and_then(|reply| reply.remove("body")) {
            body = effect_body;
        }
        if ended || !self.service.prepared().contains_key(id) {
            let mut state = window.state();
            state["closed"] = json!(true);
            if let Some(reply) = window.input_reply.take() {
                let mut reply_state = state.clone();
                if ended && driven {
                    reply_state["outcome"] = body;
                }
                let _ = reply.send((0, reply_state));
            }
            for request in window.requests.drain(..) {
                let result = if is_driven_input(&request.command) {
                    (0, state.clone())
                } else {
                    (20, json!({"error_code":"OWNER_CLOSED"}))
                };
                let _ = request.reply.send(result);
            }
        } else {
            window.call(json!({"command":"result","rc":rc,"body":body}), driven);
        }
    }

    /// Close windows whose request has ended. The service drops a request
    /// before the engine answer that ended it is drained, so a window still
    /// waiting for its own answer stays until `window_answered` has replied.
    fn retire_windows(
        &self,
        ctx: &egui::Context,
        prepared: &BTreeMap<String, crate::chooser::Prepared>,
    ) {
        self.windows.lock().unwrap().retain(|id, window| {
            if prepared.contains_key(id) || window.lock().unwrap().engine_pending {
                return true;
            }
            #[cfg(target_os = "linux")]
            toolkit::window_parent::clear_parent(ctx, viewport(id));
            ctx.send_viewport_cmd_to(viewport(id), egui::ViewportCommand::Close);
            false
        });
    }

    fn apply_session(&mut self, ctx: &egui::Context, snapshot: &Value) {
        match crate::appearance::install_session(
            ctx,
            snapshot,
            &self.app,
            &self.file_theme,
            &self.last_ui,
        ) {
            Ok(ui) => self.last_ui = ui,
            Err(error) => self.error = error,
        }
        // The hidden root can poll settings without running its UI callback.
        // Deliver the snapshot directly to each already registered viewport.
        for (id, window) in &self.viewers {
            window.lock().unwrap().follow_session(snapshot);
            ctx.request_repaint_of(viewport(id));
        }
        ctx.request_repaint();
    }

    fn show_viewers(&self, ctx: &egui::Context) {
        for (id, window) in &self.viewers {
            let window = window.clone();
            ctx.show_viewport_deferred(
                viewport(id),
                toolkit::titlebar::viewport("mix.viewer", "Image — Dopus")
                    .with_inner_size([1040., 720.]),
                move |ui, _| window.lock().unwrap().show(ui),
            );
        }
    }

    /// Viewers that are staying. A closed one is kept until its last frame.
    fn open_viewers(&self) -> Vec<&String> {
        self.viewers
            .iter()
            .filter(|(_, window)| {
                let window = window.lock().unwrap();
                !window.closed && !window.closing
            })
            .map(|(id, _)| id)
            .collect()
    }

    /// The viewer that a command without a viewport means.
    fn only_viewer(&self) -> Option<String> {
        match self.open_viewers()[..] {
            [id] => Some(id.clone()),
            _ => None,
        }
    }

    fn engine_call(
        &mut self,
        command: &str,
        body: Value,
        caller: String,
        pending: Pending,
    ) -> Result<(), Pending> {
        match self.engine.event(
            "engine.call".into(),
            json!({"command":command,"body":body,"caller":caller,"topic":self.topic,"window_effect":matches!(pending, Pending::Window { .. })}),
        ) {
            Ok(seq) => {
                self.pending.insert(seq, pending);
                Ok(())
            }
            Err(_) => Err(pending),
        }
    }
    fn request(&mut self, request: Request, ctx: &egui::Context) {
        if !request.dispatch.begin() {
            return;
        }
        let command = request.command.clone();
        if let Some(example) = window_arguments(&command)
            && !object_or_none(&request)
        {
            let _ = request.reply.send((10, json!({"error_code":"INVALID_ARGUMENT","message":format!("{command} takes a JSON object"),"hint":format!("{command} {example}")})));
            return;
        }
        match command.as_str() {
            "files.view" => {
                if !request.args.is_object() {
                    let _ = request.reply.send((10, json!({"error_code":"INVALID_ARGUMENT","message":"files.view takes a JSON object","hint":"files.view {\"path\":\"/home/user/picture.png\"}"})));
                    return;
                }
                if let Some(refusal) = unknown_view_option(&request.args) {
                    let _ = request.reply.send((10, refusal));
                    return;
                }
                if self.viewers.len() >= MAX_VIEWERS {
                    let _ = request.reply.send((10, json!({"error_code":"BUSY","message":format!("{MAX_VIEWERS} viewers are open, the most there can be"),"hint":"Close one with files.view.close {\"viewport\":\"view-1\"}, giving the id its files.view reply had"})));
                    return;
                }
                self.next_viewer += 1;
                let id = format!("view-{}", self.next_viewer);
                let host_meta = json!({
                    "viewport": id,
                    "topic_prefix": format!("{}.view", self.bus.service()),
                });
                match crate::bundle::Bundle::load(
                    &self.app_dir.join("viewer"),
                    &[request.args.to_string(), host_meta.to_string()],
                ) {
                    Ok(bundle) => {
                        let mut window = crate::app_host::ProviderWindow::new_with_bus(
                            bundle,
                            ctx,
                            viewport(&id),
                            Some((self.bus.backend(), self.bus.backend_maker())),
                        );
                        window.follow_session(&self.session.snapshot);
                        self.viewers
                            .insert(id.clone(), Arc::new(Mutex::new(window)));
                        let _ = request
                            .reply
                            .send((0, json!({"viewport":id,"accepted":true})));
                        ctx.request_repaint();
                    }
                    Err(message) => {
                        let _ = request
                            .reply
                            .send((10, json!({"error_code":"VIEW_FAILED","message":message})));
                    }
                }
            }
            command if command.starts_with("files.view.") => {
                let id = match &request.args["viewport"] {
                    Value::String(id) => Some(id.clone()),
                    Value::Null => self.only_viewer(),
                    _ => None,
                };
                if let Some((id, window)) = id.and_then(|id| self.viewers.get(&id).map(|w| (id, w)))
                {
                    let mut window = window.lock().unwrap();
                    if command == "files.view.state" {
                        let mut state = window.state();
                        state["viewport"] = json!(id);
                        let _ = request.reply.send((0, state));
                    } else if command == "files.view.close" && window.state()["ready"] != true {
                        window.closed = true;
                        let _ = request.reply.send((0, json!({"ok":true})));
                        ctx.request_repaint();
                    } else {
                        let mut request = request;
                        request.command = match command.strip_prefix("files.view.").unwrap() {
                            "actions" => "viewer.actions".into(),
                            "execute" => "viewer.execute".into(),
                            "close" => "viewer.close".into(),
                            "capture" => "viu.capture".into(),
                            suffix if suffix.starts_with("ui.") => format!("viu.{suffix}"),
                            _ => {
                                let _ = request.reply.send((10, unknown_command(command)));
                                return;
                            }
                        };
                        window.request(request);
                        ctx.request_repaint_of(viewport(&id));
                    }
                } else {
                    let message = if request.args["viewport"].is_string() {
                        "No open viewer has that viewport".to_owned()
                    } else if !request.args["viewport"].is_null() {
                        "The viewport must be text".to_owned()
                    } else {
                        match self.open_viewers().len() {
                            0 => "No viewer is open".to_owned(),
                            open => format!("{open} viewers are open, so the viewport is needed"),
                        }
                    };
                    let _ = request
                        .reply
                        .send((10, json!({"error_code":"INVALID_VIEWPORT","message":message,"hint":"Pass the viewport id from the files.view reply, e.g. {\"viewport\":\"view-1\"}; it may be omitted only while exactly one viewer is open"})));
                }
            }
            "HELP" | "app.describe" => {
                let _=request.reply.send((0,json!({"commands":commands(),"contract":"files.choose / files.view","topic":self.topic,"view":"shared Viu widgets / Mix behaviour"})));
            }
            "files.quit" => {
                for (id, window) in &self.viewers {
                    window.lock().unwrap().closed = true;
                    ctx.send_viewport_cmd_to(viewport(id), egui::ViewportCommand::Close);
                }
                self.viewers.clear();
                if self.quitting.is_some() {
                    let _ = request.reply.send((10, json!({"error_code":"CLOSING","message":"The file requester is already closing"})));
                    return;
                }
                let ids: Vec<_> = self.service.prepared().keys().cloned().collect();
                for id in ids {
                    if self
                        .engine_call(
                            "cancel",
                            json!({"request":id}),
                            "host".into(),
                            Pending::Internal,
                        )
                        .is_err()
                    {
                        self.error = "Shutdown admission full".into();
                    }
                }
                self.quitting = Some(request.reply);
            }
            command if command.starts_with("files.choose") => {
                let suffix = command.strip_prefix("files.choose.").unwrap_or("choose");
                let caller = caller_key(&request);
                let pending = Pending::External {
                    reply: request.reply,
                    delivery: request.delivery,
                    choose: suffix == "choose",
                };
                if let Err(Pending::External { reply, .. }) =
                    self.engine_call(suffix, request.args, caller, pending)
                {
                    let _ = reply.send((10, json!({"error_code":"BUSY","message":"The file requester cannot take another call now","hint":"Send the same command again in a moment"})));
                }
            }
            command
                if !command.starts_with("files.ui.")
                    && !matches!(command, "files.window" | "files.window.state") =>
            {
                let _ = request.reply.send((10, unknown_command(command)));
            }
            _ => {
                let windows = self.windows.lock().unwrap();
                let id = match &request.args["viewport"] {
                    Value::String(id) => Some(id.clone()),
                    Value::Null if windows.len() == 1 => windows.keys().next().cloned(),
                    _ => None,
                };
                if let Some(window) = id.and_then(|id| windows.get(&id)) {
                    let mut window = window.lock().unwrap();
                    if command == "files.ui.tree" {
                        let _ = request.reply.send((0, window.state()));
                        return;
                    }
                    if window.requests.len() < MAX_REQUESTS {
                        window.requests.push_back(request);
                        ctx.request_repaint_of(viewport(&window.id));
                        return;
                    }
                    let _ = request.reply.send((10, json!({"error_code":"BUSY","message":format!("{MAX_REQUESTS} commands are already waiting for this file requester"),"hint":"Send the same command again in a moment"})));
                    return;
                }
                let message = match (&request.args["viewport"], windows.len()) {
                    (Value::String(_), _) => "No open file requester has that viewport".to_owned(),
                    (Value::Null, 0) => "No file requester is open".to_owned(),
                    (Value::Null, open) => {
                        format!("{open} file requesters are open, so the viewport is needed")
                    }
                    _ => "The viewport must be text".to_owned(),
                };
                let _ = request.reply.send((10, json!({"error_code":"INVALID_VIEWPORT","message":message,"hint":"Pass the request id from the files.choose reply as the viewport; it may be omitted only while exactly one file requester is open"})));
            }
        }
    }
}
/// Example arguments for a command that acts on an open window.
fn window_arguments(command: &str) -> Option<&'static str> {
    if command.starts_with("files.view.") {
        Some("{\"viewport\":\"view-1\"}, giving the id the files.view reply had")
    } else if command == "files.window" {
        Some(
            "{\"viewport\":\"ID\",\"size\":[960,640]}, giving the request id the files.choose reply had",
        )
    } else if command.starts_with("files.ui.") || command == "files.window.state" {
        Some("{\"viewport\":\"ID\"}, giving the request id the files.choose reply had")
    } else {
        None
    }
}
/// Whether the arguments are an object, or none were sent. A body that is not
/// JSON arrives as null arguments, so a bare id would pass for no viewport.
fn object_or_none(request: &Request) -> bool {
    request.args.is_object() || request.args.is_null() && request.body.trim() == "null"
}
// Same broker-origin identity rule used by the original native chooser. Caller
// claims never replace the broker's connection/service facts for rate limits.
fn caller_key(request: &Request) -> String {
    let h = &request.headers;
    match h.get("broker_origin").map(String::as_str) {
        Some("local") if !request.from.is_empty() => format!("local:{}", request.from),
        Some("local") => h
            .get("broker_connection")
            .map(|c| format!("local:connection:{c}"))
            .unwrap_or("anon".into()),
        Some("mesh") => format!(
            "mesh:{}@{}",
            h.get("broker_service")
                .map(String::as_str)
                .unwrap_or("unknown"),
            h.get("broker_peer")
                .map(String::as_str)
                .unwrap_or("unknown")
        ),
        _ => "anon".into(),
    }
}
impl eframe::App for Shell {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        crate::appearance::clear_color(
            crate::appearance::root_surface(&self.clear_context, visuals),
            true,
        )
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.selection.input(ctx, input);
        for (id, window) in &self.viewers {
            if viewport(id) == input.viewport_id {
                window.lock().unwrap().raw_input(ctx, input);
                return;
            }
        }
        for (id, window) in self.windows.lock().unwrap().iter() {
            // The Context still names the preceding pass here. RawInput is
            // authoritative before egui enters the addressed child viewport.
            if viewport(id) == input.viewport_id {
                let mut window = window.lock().unwrap();
                if !window.input.now.is_empty() {
                    // Keep native events in their own pass so their callbacks
                    // cannot pick up the driven input's reply.
                    if input.events.is_empty() && !input.viewport().close_requested() {
                        input.events.append(&mut window.input.now);
                        window.driven_pass = true;
                    } else {
                        ctx.request_repaint_of(input.viewport_id);
                    }
                }
                break;
            }
        }
    }
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.viewers.retain(|id, window| {
            if window.lock().unwrap().closed {
                ctx.send_viewport_cmd_to(viewport(id), egui::ViewportCommand::Close);
                false
            } else {
                true
            }
        });
        while let Some(notice) = self.bus.notices.try_recv() {
            self.session.hint(&notice.command, &notice.args);
        }
        if let Some(snapshot) = self.session.poll() {
            self.apply_session(ctx, &snapshot);
        }
        if let Some(deadline) = self.session.deadline() {
            ctx.request_repaint_after(
                deadline.saturating_duration_since(std::time::Instant::now()),
            );
        }
        while let Ok(request) = self.bus.requests.try_recv() {
            self.request(request, ctx);
        }
        for result in self.engine.drain() {
            if !result.stdout.is_empty() {
                eprint!("{}", result.stdout);
            }
            if !result.stderr.is_empty() {
                eprint!("{}", result.stderr);
            }
            let Some(pending) = self.pending.remove(&result.sequence) else {
                if let Some(error) = result.error {
                    self.error = error;
                }
                continue;
            };
            let mut answer = if let Some(error) = result.error {
                (20, json!({"error_code":"ENGINE_FAILED","message":error}))
            } else {
                result
                    .reply
                    .map(|r| (r.rc, r.body))
                    .unwrap_or((20, json!({"error_code":"MISSING_REPLY"})))
            };
            match pending {
                Pending::External {
                    reply,
                    delivery,
                    choose,
                } => {
                    if choose && answer.0 == 0 {
                        // A renamed comparison citizen advertises its own
                        // native topic; the canonical provider remains files.
                        answer.1["topic"] = json!(self.topic);
                        if let Some(id) = answer.1["request"].as_str() {
                            self.delivery.insert(id.into(), delivery);
                        }
                    }
                    let _ = reply.send(answer);
                }
                Pending::Window { id, driven } => self.window_answered(&id, driven, answer),
                Pending::Internal => {
                    if answer.0 != 0 {
                        self.error = answer.1.to_string();
                    }
                }
            }
        }
        let deliveries: Vec<_> = self
            .delivery
            .iter()
            .filter_map(|(id, ack)| {
                let state = ack.load(Ordering::Acquire);
                (state != 0).then(|| (id.clone(), state))
            })
            .collect();
        for (id, state) in deliveries {
            if self
                .engine_call(
                    if state == 1 { "ready" } else { "lost" },
                    json!({"request":id}),
                    "host".into(),
                    Pending::Internal,
                )
                .is_ok()
            {
                self.delivery.remove(&id);
            }
        }
        let prepared = self.service.prepared();
        self.retire_windows(ctx, &prepared);
        for (id, open) in prepared {
            // The engine accepts failure only after the choose reply has been
            // delivered. Do not start a presenter which can fail before then.
            if !open.ready {
                continue;
            }
            if !self.windows.lock().unwrap().contains_key(&id) {
                match Window::new(&open, &self.app_dir, &self.profile, &self.home, ctx) {
                    Ok(window) => {
                        #[cfg(target_os = "linux")]
                        toolkit::window_parent::set_parent(
                            ctx,
                            viewport(&id),
                            &open.open.request.parent_window,
                        );
                        self.windows
                            .lock()
                            .unwrap()
                            .insert(id.clone(), Arc::new(Mutex::new(window)));
                        ctx.request_repaint_after(std::time::Duration::from_secs(5));
                    }
                    Err(error) => {
                        let _ = self.engine_call(
                            "failed",
                            json!({"request":id,"message":error}),
                            "host".into(),
                            Pending::Internal,
                        );
                        continue;
                    }
                }
            }
            let window = self.windows.lock().unwrap().get(&id).cloned().unwrap();
            let mut window = window.lock().unwrap();
            window.session_snapshot = self.session.snapshot.clone();
            let values = &self.session.snapshot["state"]["values"];
            if values.is_object() && window.session_values != *values {
                window.session_values = values.clone();
                ctx.request_repaint_of(viewport(&id));
            }
            if window.ready != open.ready {
                window.ready = open.ready;
                ctx.request_repaint_of(viewport(&id));
            }
            if open.ready
                && !window.mapped
                && window.created.elapsed() > std::time::Duration::from_secs(5)
            {
                let _=self.engine_call("failed",json!({"request":id,"message":"Native chooser window did not map within five seconds"}),"host".into(),Pending::Internal);
                continue;
            }
            if let Err(error) = window.poll(ctx) {
                if window.view.is_none() {
                    let body = window.not_ready();
                    for request in window.requests.drain(..) {
                        let _ = request.reply.send((10, body.clone()));
                    }
                }
                let _ = self.engine_call(
                    "failed",
                    json!({"request":id,"message":error}),
                    "host".into(),
                    Pending::Internal,
                );
            }
            if !window.engine_pending
                && let Some(effect) = &window.effect
                && self
                    .engine_call(
                        effect.args["command"].as_str().unwrap_or(""),
                        effect.args["body"].clone(),
                        "host".into(),
                        Pending::Window {
                            id: id.clone(),
                            driven: effect.driven,
                        },
                    )
                    .is_ok()
            {
                window.effect = None;
                window.engine_pending = true;
            }
        }
        if self.quitting.is_some() && self.pending.is_empty() && self.service.prepared().is_empty()
        {
            let _ = self
                .quitting
                .take()
                .unwrap()
                .send((0, json!({"quitting":true})));
        }
        if self.bus.close_requested.load(Ordering::Acquire) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.show_viewers(ui.ctx());
        let windows: Vec<_> = self
            .windows
            .lock()
            .unwrap()
            .iter()
            .map(|(id, w)| (id.clone(), w.clone()))
            .collect();
        for (id, window) in windows {
            let mut locked = window.lock().unwrap();
            if locked.view.is_none() {
                continue;
            }
            let title = locked.model["window_title"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let viewport_model = &locked.model["viewport"];
            let dimensions = |key: &str, default: [f32; 2]| -> [f32; 2] {
                viewport_model[key]
                    .as_array()
                    .filter(|v| v.len() == 2)
                    .and_then(|v| Some([v[0].as_f64()? as f32, v[1].as_f64()? as f32]))
                    .filter(|v| {
                        v.iter()
                            .all(|n| n.is_finite() && (160.0..=8000.0).contains(n))
                    })
                    .unwrap_or(default)
            };
            let mut size = dimensions("size", [640.0, 480.0]);
            let mut minimum = dimensions("minimum", [320.0, 240.0]);
            minimum[1] = minimum_height(ui.ctx(), minimum[1]);
            size[1] = size[1].max(minimum[1]);
            let app_id = viewport_model["app_id"]
                .as_str()
                .unwrap_or("viu.files")
                .to_owned();
            let size = *locked.opened.get_or_insert(size);
            drop(locked);
            ui.ctx().show_viewport_deferred(
                viewport(&id),
                toolkit::titlebar::viewport(&app_id, &title)
                    .with_inner_size(size)
                    .with_min_inner_size(minimum)
                    .with_app_id(app_id),
                move |ui, _| window.lock().unwrap().show(ui),
            );
        }
    }
}
fn commands() -> Vec<String> {
    [
        "HELP",
        "app.describe",
        "files.quit",
        "files.choose",
        "files.view",
        "files.view.state",
        "files.view.actions",
        "files.view.execute",
        "files.view.close",
        "files.view.capture",
        "files.view.ui.key",
        "files.view.ui.scroll",
        "files.view.ui.drag",
        "files.view.ui.click",
        "files.choose.result",
        "files.choose.cancel",
        "files.choose.list",
        "files.choose.accept",
        "files.ui.tree",
        "files.ui.focus",
        "files.ui.click",
        "files.ui.pointer",
        "files.ui.scroll",
        "files.ui.key",
        "files.ui.type",
        "files.ui.hover",
        "files.ui.drag",
        "files.ui.capture",
        "files.window",
        "files.window.state",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}
pub fn run(
    app_dir: PathBuf,
    profile: PathBuf,
    service_name: String,
    bus_url: String,
) -> eframe::Result {
    // The chooser starts its endpoint itself, without `launch::load`.
    let checked = if crate::launch::service_name(&service_name) {
        crate::launch::check_service(&service_name, None, Some("files-2"))
    } else {
        Err("invalid service name".into())
    };
    checked.map_err(|error| eframe::Error::AppCreation(Box::new(std::io::Error::other(error))))?;
    let topic = format!("{service_name}.chosen");
    eframe::run_native(
        "Viu file chooser",
        eframe::NativeOptions {
            clipboard_shortcuts: false,
            viewport: egui::ViewportBuilder::default()
                .with_transparent(true)
                .with_visible(false)
                .with_app_id(&service_name),
            ..Default::default()
        },
        Box::new(move |cc| {
            crate::decorations::initialise(cc);
            toolkit::decorations::initialise_window(&cc.egui_ctx, cc.winit_window().cloned());
            #[cfg(target_os = "linux")]
            if let Some(window) = cc.winit_window().cloned() {
                toolkit::window_parent::install_importer(&cc.egui_ctx, window);
            }
            crate::appearance::install(&cc.egui_ctx);
            if let Some(state) = cc.wgpu_render_state.as_ref() {
                state
                    .renderer
                    .write()
                    .callback_resources
                    .insert(state.target_format);
            }
            cc.egui_ctx.set_embed_viewports(false);
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            let context = cc.egui_ctx.clone();
            let wake: Wake = Arc::new(move || context.request_repaint_of(egui::ViewportId::ROOT));
            let bus = Endpoint::start(
                service_name,
                bus_url,
                commands()
                    .into_iter()
                    .map(|name| {
                        bus::CommandDescriptor::new(
                            &name,
                            &[],
                            "Native files chooser and image provider / shared Viu widgets",
                            name.ends_with("result")
                                || name.ends_with("list")
                                || name.ends_with("tree")
                                || name.ends_with("state")
                                || name.ends_with("actions"),
                        )
                    })
                    .collect(),
                "files.quit".into(),
                wake.clone(),
            );
            let app = app_dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("files")
                .to_owned();
            let file_theme = toolkit::Theme::load();
            crate::appearance::install_theme(&cc.egui_ctx, &file_theme)
                .map_err(std::io::Error::other)?;
            let instance = settings::session::app_instance()
                .map_err(|error| std::io::Error::other(error.message))?;
            let session =
                crate::session::Session::embedded(&app, &instance, wake.clone(), bus.backend())
                    .map_err(std::io::Error::other)?;
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| PathBuf::from("/"));
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64
                ^ std::process::id() as u64;
            let service = crate::chooser::Service::new(
                nonce,
                home.as_os_str().as_encoded_bytes().to_vec(),
                wake.clone(),
            )
            .map_err(std::io::Error::other)?;
            let mut engine = Runtime::with_services(
                32,
                wake,
                Some(bus.backend()),
                Services {
                    chooser: Some(service.clone()),
                    ..Default::default()
                },
            );
            let path = app_dir.join("chooser-engine.mix");
            engine
                .load(Program {
                    source: std::fs::read_to_string(&path)?,
                    path,
                    scene: "files-engine".into(),
                    citizen: "files-engine".into(),
                })
                .map_err(|e| std::io::Error::other(format!("{e:?}")))?;
            Ok(Box::new(Shell {
                selection: crate::terminal::clipboard::Clipboard::window(cc),
                clear_context: cc.egui_ctx.clone(),
                app_dir,
                profile,
                topic,
                home: json!(home),
                bus,
                service,
                engine,
                pending: BTreeMap::new(),
                delivery: BTreeMap::new(),
                windows: Arc::default(),
                viewers: BTreeMap::new(),
                next_viewer: 0,
                quitting: None,
                error: String::new(),
                session,
                file_theme,
                last_ui: Default::default(),
                app,
            }))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::App as _;

    fn offline_shell(ctx: &egui::Context) -> Shell {
        let wake: Wake = Arc::new(|| {});
        let bus = Endpoint::offline();
        Shell {
            selection: crate::terminal::clipboard::Clipboard::none(),
            clear_context: ctx.clone(),
            app_dir: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/dopus"),
            profile: PathBuf::new(),
            topic: "files.chosen".into(),
            home: json!("/"),
            service: crate::chooser::Service::new(1, b"/".to_vec(), wake.clone()).unwrap(),
            engine: Runtime::new(32, wake.clone(), None),
            pending: BTreeMap::new(),
            delivery: BTreeMap::new(),
            windows: Arc::default(),
            viewers: BTreeMap::new(),
            next_viewer: 0,
            quitting: None,
            error: String::new(),
            session: crate::session::Session::embedded("dopus", "default", wake, bus.backend())
                .unwrap(),
            bus,
            file_theme: toolkit::Theme::embedded(),
            last_ui: Default::default(),
            app: "dopus".into(),
        }
    }

    #[test]
    fn a_closing_viewer_is_not_the_one_a_bare_command_means() {
        let ctx = egui::Context::default();
        let mut shell = offline_shell(&ctx);
        let bare = |shell: &mut Shell| ask(shell, &ctx, "files.view.state", json!({}));
        let (rc, body) = bare(&mut shell).unwrap();
        assert_eq!((rc, &body["message"]), (10, &json!("No viewer is open")));

        ask(&mut shell, &ctx, "files.view", json!({})).unwrap();
        assert_eq!(bare(&mut shell).unwrap().1["viewport"], "view-1");
        // A viewport that is not text is a mistake, not a missing one.
        for wrong in [json!(1), json!(["view-1"]), json!({"id":"view-1"})] {
            let (rc, body) = ask(
                &mut shell,
                &ctx,
                "files.view.close",
                json!({"viewport":wrong}),
            )
            .unwrap();
            assert_eq!(
                (rc, &body["message"]),
                (10, &json!("The viewport must be text"))
            );
            assert!(body["hint"].as_str().unwrap().contains("view-1"));
        }
        assert_eq!(bare(&mut shell).unwrap().1["viewport"], "view-1");
        // Not drawn yet, so it closes at once; it stays listed until a frame.
        assert_eq!(
            ask(&mut shell, &ctx, "files.view.close", json!({}))
                .unwrap()
                .0,
            0
        );
        ask(&mut shell, &ctx, "files.view", json!({})).unwrap();
        assert_eq!(shell.viewers.len(), 2);
        assert_eq!(bare(&mut shell).unwrap().1["viewport"], "view-2");

        // A running app answers the close itself, some frames later.
        let _answer = send(&ctx, "viewer.close", json!({}), |close, _| {
            shell.viewers["view-2"].lock().unwrap().request(close)
        });
        ask(&mut shell, &ctx, "files.view", json!({})).unwrap();
        assert_eq!(bare(&mut shell).unwrap().1["viewport"], "view-3");
        let (rc, body) = ask(
            &mut shell,
            &ctx,
            "files.view.state",
            json!({"viewport":"view-2"}),
        )
        .unwrap();
        assert_eq!((rc, &body["viewport"]), (0, &json!("view-2")));

        ask(&mut shell, &ctx, "files.view", json!({})).unwrap();
        let (rc, body) = bare(&mut shell).unwrap();
        assert_eq!(
            (rc, &body["message"]),
            (10, &json!("2 viewers are open, so the viewport is needed"))
        );
    }

    fn refused(shell: &mut Shell, ctx: &egui::Context, command: &str, args: Value) -> Value {
        let (rc, body) = ask(shell, ctx, command, args).unwrap();
        assert_eq!(rc, 10, "{command}: {body}");
        assert!(body["message"].is_string(), "{command}: {body}");
        assert!(body["hint"].is_string(), "{command}: {body}");
        body
    }

    #[test]
    fn a_refused_requester_command_says_which_mistake_it_was() {
        let ctx = egui::Context::default();
        let mut shell = offline_shell(&ctx);
        let tree = "files.ui.tree";
        let body = refused(&mut shell, &ctx, tree, json!({}));
        assert_eq!(body["error_code"], "INVALID_VIEWPORT");
        assert_eq!(body["message"], "No file requester is open");

        let first = open_chooser(&mut shell, &ctx);
        assert_eq!(ask(&mut shell, &ctx, tree, json!({})).unwrap().0, 0);
        // A viewport that is not text is a mistake, not a missing one.
        for wrong in [json!(1), json!([first]), json!({"id":first})] {
            let body = refused(&mut shell, &ctx, tree, json!({"viewport":wrong}));
            assert_eq!(body["message"], "The viewport must be text");
        }
        let body = refused(&mut shell, &ctx, tree, json!({"viewport":"gone"}));
        assert_eq!(body["message"], "No open file requester has that viewport");

        // Its queue is emptied by a frame, and none is drawn here.
        let click = json!({"viewport":first,"key":"cancel"});
        let mut waiting = Vec::new();
        for _ in 0..MAX_REQUESTS {
            waiting.push(queue(&mut shell, &ctx, "files.ui.click", click.clone()));
        }
        let body = refused(&mut shell, &ctx, "files.ui.click", click);
        assert_eq!(body["error_code"], "BUSY");

        let second = open_chooser(&mut shell, &ctx);
        let body = refused(&mut shell, &ctx, tree, json!({}));
        assert_eq!(
            body["message"],
            "2 file requesters are open, so the viewport is needed"
        );
        let named = ask(&mut shell, &ctx, tree, json!({"viewport":second})).unwrap();
        assert_eq!((named.0, &named.1["request"]), (0, &json!(second)));
    }

    /// With one window open, a bare id would act on it whatever it named.
    #[test]
    fn arguments_that_are_not_an_object_are_refused() {
        let ctx = egui::Context::default();
        let mut shell = offline_shell(&ctx);
        ask(&mut shell, &ctx, "files.view", json!({})).unwrap();
        let chooser = open_chooser(&mut shell, &ctx);
        for command in ["files.view.close", "files.ui.tree", "files.window.state"] {
            for wrong in [json!("view-9"), json!([chooser]), json!(1), json!(false)] {
                let body = refused(&mut shell, &ctx, command, wrong);
                assert_eq!(body["error_code"], "INVALID_ARGUMENT");
                assert_eq!(body["message"], format!("{command} takes a JSON object"));
            }
        }
        // Text that is not JSON arrives with null arguments and its own body.
        let mut answer = send(&ctx, "files.view.close", Value::Null, |mut request, ctx| {
            request.body = "view-9".into();
            shell.request(request, ctx)
        });
        assert_eq!(
            answer.try_recv().unwrap().1["error_code"],
            "INVALID_ARGUMENT"
        );
        assert_eq!(shell.open_viewers().len(), 1);
        let body = refused(&mut shell, &ctx, "files.window", json!([960, 640]));
        assert!(body["hint"].as_str().unwrap().contains("\"size\":"));
        let body = refused(&mut shell, &ctx, "files.window.close", json!(chooser));
        assert_eq!(body["error_code"], "UNKNOWN_COMMAND");

        for command in ["files.view.state", "files.ui.tree"] {
            for none in [json!({}), Value::Null] {
                assert_eq!(ask(&mut shell, &ctx, command, none).unwrap().0, 0);
            }
        }
    }

    #[test]
    fn unknown_commands_and_a_full_set_of_viewers_are_named() {
        let ctx = egui::Context::default();
        let mut shell = offline_shell(&ctx);
        let body = refused(&mut shell, &ctx, "files.nonsense", json!({}));
        assert_eq!(body["error_code"], "UNKNOWN_COMMAND");
        assert!(body["message"].as_str().unwrap().contains("files.nonsense"));
        let body = refused(&mut shell, &ctx, "files.view", json!([]));
        assert_eq!(body["error_code"], "INVALID_ARGUMENT");
        for _ in 0..MAX_VIEWERS {
            assert_eq!(ask(&mut shell, &ctx, "files.view", json!({})).unwrap().0, 0);
        }
        let body = refused(&mut shell, &ctx, "files.view", json!({}));
        assert_eq!(body["error_code"], "BUSY");
        let body = refused(
            &mut shell,
            &ctx,
            "files.view.nonsense",
            json!({"viewport":"view-1"}),
        );
        assert_eq!(body["error_code"], "UNKNOWN_COMMAND");
    }

    #[test]
    fn an_unknown_view_option_opens_no_window() {
        let ctx = egui::Context::default();
        let mut shell = offline_shell(&ctx);
        let body = refused(
            &mut shell,
            &ctx,
            "files.view",
            json!({"path":"/home/user/picture.png","new_window":true}),
        );
        assert_eq!(body["error_code"], "INVALID_ARGUMENT");
        assert!(body["message"].as_str().unwrap().contains("new_window"));
        for name in VIEW_OPTIONS {
            assert!(body["hint"].as_str().unwrap().contains(name), "{name}");
        }
        assert!(shell.viewers.is_empty());
        for name in VIEW_OPTIONS {
            assert_eq!(unknown_view_option(&json!({name: null})), None, "{name}");
        }
    }

    #[test]
    fn the_viewer_has_the_same_options() {
        let core = include_str!("../../../apps/dopus/viewer/core.mix");
        let list = format!("reject_unknown($r,{},\"files.view\")", json!(VIEW_OPTIONS));
        assert!(core.contains(&list), "{list}");
    }

    #[test]
    fn input_pending_when_the_caller_cancels_reports_the_closed_chooser() {
        let ctx = egui::Context::default();
        let mut shell = offline_shell(&ctx);
        let id = ready_chooser(&mut shell, &ctx);
        let mut result = queue(&mut shell, &ctx, "files.ui.key", json!({"key":"Escape"}));
        draw_chooser(&mut shell, &ctx, &id, false);
        shell
            .service
            .command("cancel", &json!({"request":id}), "host");
        finish_close(&mut shell, &ctx);
        let (rc, body) = result.try_recv().unwrap();
        assert_eq!((rc, &body["error_code"]), (20, &json!("CHOOSER_CLOSED")));
    }

    fn tick(shell: &mut Shell, ctx: &egui::Context) {
        let _ = ctx.run_logic(&egui::RawInput::default(), |ctx| {
            shell.logic(ctx, &mut eframe::Frame::_new_kittest());
        });
    }

    fn until(mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !done() {
            assert!(
                std::time::Instant::now() < deadline,
                "chooser did not settle"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn draw_chooser(shell: &mut Shell, ctx: &egui::Context, id: &str, close: bool) {
        let child = viewport(id);
        let mut raw = egui::RawInput {
            viewport_id: child,
            ..Default::default()
        };
        let info = raw.viewports.entry(child).or_default();
        if close {
            info.events.push(egui::ViewportEvent::Close);
        }
        let window = shell.windows.lock().unwrap()[id].clone();
        shell.raw_input_hook(ctx, &mut raw);
        ctx.run_ui(raw, |ui| window.lock().unwrap().show(ui))
            .drop_without_applying_deltas();
    }

    fn open_chooser(shell: &mut Shell, ctx: &egui::Context) -> String {
        let opened = shell
            .service
            .command("choose", &json!({"mode":"open"}), "test");
        let id = opened["body"]["request"].as_str().unwrap().to_owned();
        let ready = shell
            .service
            .command("ready", &json!({"request":id}), "host");
        assert_eq!(ready["rc"], 0, "{ready}");
        tick(shell, ctx);
        id
    }

    fn ready_chooser(shell: &mut Shell, ctx: &egui::Context) -> String {
        ctx.set_embed_viewports(false);
        let id = open_chooser(shell, ctx);
        until(|| {
            tick(shell, ctx);
            let window = shell.windows.lock().unwrap()[&id].clone();
            let window = window.lock().unwrap();
            assert!(window.fatal.is_none(), "{:?}", window.fatal);
            window.view.is_some()
        });
        draw_chooser(shell, ctx, &id, false);
        id
    }

    // Hold calls until both sides of the race are in the mailbox, then hold the
    // winning reply so logic can see a closed service request with a live window.
    fn gated_engine(shell: &mut Shell, gate: &std::path::Path) {
        shell.engine = Runtime::with_services(
            32,
            Arc::new(|| {}),
            Some(shell.bus.backend()),
            Services {
                chooser: Some(shell.service.clone()),
                ..Default::default()
            },
        );
        let path = shell.app_dir.join("chooser-engine.mix");
        let source = std::fs::read_to_string(&path)
            .unwrap()
            .replace(
                "on engine.call\n",
                &format!("on engine.call\n  wait_for({})\n", json!(gate)),
            )
            .replace(
                "if $answer.outcome!=nil then\n",
                &format!(
                    "if $answer.outcome!=nil then\n    wait_for({})\n",
                    json!(gate.with_extension("reply"))
                ),
            );
        let source = format!(
            "fn wait_for($path)\n  for $i in range(0, 5000)\n    if is_file($path) then return nil end\n    sleep(0.001)\n  end\nend\n{source}"
        );
        shell
            .engine
            .load(Program {
                source,
                path,
                scene: "files-engine".into(),
                citizen: "files-engine".into(),
            })
            .unwrap();
    }

    fn queue(shell: &mut Shell, ctx: &egui::Context, command: &str, args: Value) -> Answer {
        send(ctx, command, args, |request, ctx| {
            shell.request(request, ctx)
        })
    }

    fn dispatch_escape(shell: &mut Shell, ctx: &egui::Context, id: &str) {
        draw_chooser(shell, ctx, id, false);
        draw_chooser(shell, ctx, id, false);
        until(|| {
            tick(shell, ctx);
            shell.windows.lock().unwrap()[id]
                .lock()
                .unwrap()
                .engine_pending
        });
    }

    fn finish_close(shell: &mut Shell, ctx: &egui::Context) {
        until(|| {
            tick(shell, ctx);
            shell.pending.is_empty() && shell.windows.lock().unwrap().is_empty()
        });
    }

    #[test]
    fn only_the_winner_of_a_caller_cancel_race_gets_the_outcome() {
        for caller_first in [false, true] {
            let ctx = egui::Context::default();
            let mut shell = offline_shell(&ctx);
            let dir = tempfile::tempdir().unwrap();
            let gate = dir.path().join("run-engine");
            gated_engine(&mut shell, &gate);
            let id = ready_chooser(&mut shell, &ctx);
            let mut input = queue(&mut shell, &ctx, "files.ui.key", json!({"key":"Escape"}));
            let cancel = |shell: &mut Shell| {
                queue(shell, &ctx, "files.choose.cancel", json!({"request":id}))
            };
            let mut caller = if caller_first {
                let reply = cancel(&mut shell);
                dispatch_escape(&mut shell, &ctx, &id);
                reply
            } else {
                dispatch_escape(&mut shell, &ctx, &id);
                cancel(&mut shell)
            };
            std::fs::write(&gate, "").unwrap();
            until(|| shell.service.prepared().is_empty());
            tick(&mut shell, &ctx);
            assert!(shell.windows.lock().unwrap().contains_key(&id));
            assert_eq!(
                input.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            );
            std::fs::write(gate.with_extension("reply"), "").unwrap();
            finish_close(&mut shell, &ctx);
            assert_eq!(caller.try_recv().unwrap(), (0, json!({})));
            let (rc, body) = input.try_recv().unwrap();
            assert_eq!(rc, 0, "{body}");
            assert_eq!(body["closed"], true, "{body}");
            assert_eq!(
                body.get("outcome"),
                (!caller_first).then_some(&json!({})),
                "{body}"
            );
        }
    }

    #[test]
    fn a_queued_input_only_learns_that_the_requester_closed() {
        let ctx = egui::Context::default();
        let mut shell = offline_shell(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let gate = dir.path().join("run-engine");
        gated_engine(&mut shell, &gate);
        let id = ready_chooser(&mut shell, &ctx);
        let mut first = queue(&mut shell, &ctx, "files.ui.key", json!({"key":"Escape"}));
        let mut second = queue(&mut shell, &ctx, "files.ui.key", json!({"key":"Escape"}));
        dispatch_escape(&mut shell, &ctx, &id);
        std::fs::write(gate.with_extension("reply"), "").unwrap();
        std::fs::write(gate, "").unwrap();
        finish_close(&mut shell, &ctx);
        let (rc, body) = first.try_recv().unwrap();
        assert_eq!(
            (rc, &body["closed"], body.get("outcome")),
            (0, &json!(true), Some(&json!({}))),
            "{body}"
        );
        let (rc, body) = second.try_recv().unwrap();
        assert_eq!(
            (rc, &body["closed"], body.get("outcome")),
            (0, &json!(true), None),
            "{body}"
        );
    }

    #[test]
    fn a_window_sends_only_one_effect_while_its_engine_reply_is_due() {
        let ctx = egui::Context::default();
        let mut shell = offline_shell(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let gate = dir.path().join("run-engine");
        gated_engine(&mut shell, &gate);
        let id = ready_chooser(&mut shell, &ctx);
        let mut reply = queue(&mut shell, &ctx, "files.ui.key", json!({"key":"Escape"}));
        dispatch_escape(&mut shell, &ctx, &id);
        draw_chooser(&mut shell, &ctx, &id, true);
        tick(&mut shell, &ctx);
        let in_flight = shell.pending.len();
        std::fs::write(gate.with_extension("reply"), "").unwrap();
        std::fs::write(gate, "").unwrap();
        finish_close(&mut shell, &ctx);
        assert_eq!(in_flight, 1);
        assert_eq!(reply.try_recv().unwrap().1["closed"], true);
    }

    #[test]
    fn not_ready_includes_the_behaviour_load_error_once_known() {
        let ctx = egui::Context::default();
        let mut shell = offline_shell(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chooser.mix");
        std::fs::write(&path, "on chooser.open\n  reply(0, \"{}\")\nend\n").unwrap();
        std::fs::write(dir.path().join("chooser.scene.mix"), "").unwrap();
        shell.app_dir = dir.path().to_owned();
        let id = open_chooser(&mut shell, &ctx);
        let mut early = queue(&mut shell, &ctx, "files.ui.key", json!({"key":"Escape"}));
        draw_chooser(&mut shell, &ctx, &id, false);
        let starting = crate::app_host::not_ready("");
        assert_eq!(early.try_recv().unwrap(), (10, starting));
        let window = shell.windows.lock().unwrap()[&id].clone();
        window
            .lock()
            .unwrap()
            .worker
            .load(Program {
                source: "raise(\"TEST\", \"chooser load failed\")".into(),
                path,
                scene: "chooser".into(),
                citizen: "files-window".into(),
            })
            .unwrap();
        until(|| {
            tick(&mut shell, &ctx);
            window.lock().unwrap().fatal.is_some()
        });
        let mut late = queue(&mut shell, &ctx, "files.ui.key", json!({"key":"Escape"}));
        draw_chooser(&mut shell, &ctx, &id, false);
        let (rc, body) = late.try_recv().unwrap();
        assert_eq!((rc, &body["error_code"]), (10, &json!("NOT_READY")));
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|message| message.contains("chooser load failed")),
            "{body}"
        );
        let mut undrawn = queue(&mut shell, &ctx, "files.ui.key", json!({"key":"Escape"}));
        tick(&mut shell, &ctx);
        assert_eq!(undrawn.try_recv().unwrap(), (10, body));
    }

    type Answer = tokio::sync::oneshot::Receiver<(u8, Value)>;

    fn send(
        ctx: &egui::Context,
        command: &str,
        args: Value,
        to: impl FnOnce(Request, &egui::Context),
    ) -> Answer {
        let (reply, result) = tokio::sync::oneshot::channel();
        to(
            Request {
                command: command.into(),
                body: args.to_string(),
                args,
                from: "test".into(),
                headers: Default::default(),
                caller: None,
                generation: 1,
                reply,
                close_after_reply: Default::default(),
                dispatch: Default::default(),
                delivery: Default::default(),
                deferred: Default::default(),
            },
            ctx,
        );
        result
    }

    fn ask(
        shell: &mut Shell,
        ctx: &egui::Context,
        command: &str,
        args: Value,
    ) -> Option<(u8, Value)> {
        let to = |request, ctx: &egui::Context| shell.request(request, ctx);
        send(ctx, command, args, to).try_recv().ok()
    }

    fn provider_text_scale_follows(key: &str) {
        let ctx = egui::Context::default();
        ctx.set_embed_viewports(false);
        let mut shell = offline_shell(&ctx);
        shell.session.snapshot = json!({"state":{"values":{}},"appearance":{}});
        let (rc, body) = ask(&mut shell, &ctx, "files.view", json!({})).unwrap();
        assert_eq!(rc, 0, "{body}");
        let id = body["viewport"].as_str().unwrap();
        let child = viewport(id);
        let window = shell.viewers[id].clone();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| shell.show_viewers(ui.ctx()));
        let draw = output.viewport_output[&child]
            .viewport_ui_cb
            .clone()
            .unwrap();
        output.drop_without_applying_deltas();
        let mut input = egui::RawInput {
            viewport_id: child,
            ..Default::default()
        };
        input.viewports.insert(child, Default::default());

        for scale in [1.5, 1.0] {
            let mut snapshot = json!({"state":{"values":{}},"appearance":{}});
            snapshot["state"]["values"][key] = json!(scale);
            // The hidden root runs logic, so the original callback stays registered.
            let _ = ctx.run_logic(&egui::RawInput::default(), |ctx| {
                shell.apply_session(ctx, &snapshot);
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                ctx.run_ui(input.clone(), |ui| {
                    draw(ui);
                    assert_eq!(toolkit::ui_scale::of(ui.ctx()).text_scale, scale, "{key}");
                })
                .drop_without_applying_deltas();
                let state = window.lock().unwrap().state();
                if state["ready"] == true {
                    break;
                }
                assert_eq!(state["error"], "", "{state}");
                assert!(std::time::Instant::now() < deadline, "{state}");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    #[test]
    fn provider_follows_accessibility_text_scale() {
        provider_text_scale_follows("accessibility.text_scale");
    }

    #[test]
    fn provider_follows_app_text_scale() {
        provider_text_scale_follows("apps.viewer.text_scale");
    }

    #[test]
    fn chooser_remount_keeps_live_edit_through_late_acknowledgement() {
        let ctx = egui::Context::default();
        let mut shell = offline_shell(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let original = r#"---
scene: 1
name: editing
citizen: files
---
```mix
root: {widget: "column", children: ["save_name"]}
save_name: {widget: "control", on_intent: "intent", definition: "= $model.field"}
```
"#;
        let reparented = original.replace(
            "children: [\"save_name\"]}",
            "children: [\"wrapper\"]}\nwrapper: {widget: \"column\", children: [\"save_name\"]}",
        );
        std::fs::write(dir.path().join("chooser.scene.mix"), original).unwrap();
        let behaviour = r#"
fn publish_chooser_model($step, $source, $frame, $owner, $edit)
  if $frame != nil then
    $frame = {groups: {
      "gold-menu": {preferred: 80, minimum: 0, align: "left", order: 0, shrink: 1},
      "gold-title": {preferred: 80, minimum: 0, align: "center", order: 1, shrink: 1},
      "gold-toolbar": {preferred: 80, minimum: 0, align: "right", order: 2, shrink: 1},
      "gold-captions": {preferred: "window.captions", minimum: "window.captions", align: "window.captions", order: 3, shrink: nil}
    }}
  end
  $field = {id: "save_name", kind: "field", label: "Name", initial: $owner, properties: {context: "save"}}
  $model = {step: $step, field: $field, edit: $edit, frame: $frame, presentation: {scene: $source}, focus: {id: "save_name", selection: [1, 3]}}
  send "viu-local" "scenes.model" body={generation: viu_context().generation, value: $model}
end
on chooser.open
  publish_chooser_model("open", $original, nil, "abcd", nil)
  reply(0, "{}")
end
on chooser.call
  $step = $event.args.step
  if $step == "move" then
    publish_chooser_model($step, $moved, nil, "abcd", nil)
  elif $step == "frame" then
    publish_chooser_model($step, $moved, {}, "abcd", nil)
  elif $step == "ack" then
    publish_chooser_model($step, $moved, {}, "aXd", nil)
  elif $event.args.action == "set" then
    if $event.args.value == "aXd" then
      publish_chooser_model("edit", $original, nil, "abcd", $event.args.value)
    else
      publish_chooser_model("edit", $moved, {}, "abcd", $event.args.value)
    end
  end
  reply(0, "{}")
end
"#;
        std::fs::write(
            dir.path().join("chooser.mix"),
            format!(
                "$original = {}\n$moved = {}\n{behaviour}",
                serde_json::to_string(original).unwrap(),
                serde_json::to_string(&reparented).unwrap(),
            ),
        )
        .unwrap();
        shell.app_dir = dir.path().to_owned();
        let id = open_chooser(&mut shell, &ctx);
        let window = shell.windows.lock().unwrap()[&id].clone();
        let await_step = |step: &str| {
            until(|| {
                let mut window = window.lock().unwrap();
                window.poll(&ctx).unwrap();
                window.model["step"] == step
            });
        };
        let draw = |events| {
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    window.lock().unwrap().show(ui);
                },
            )
            .drop_without_applying_deltas();
        };
        let focused = || ctx.memory(|m| m.focused()).expect("save field kept focus");
        let range = || {
            egui::TextEdit::load_state(&ctx, focused())
                .unwrap()
                .cursor
                .char_range()
                .unwrap()
        };
        await_step("open");
        draw(vec![]);
        draw(vec![]);
        draw(vec![egui::Event::Text("X".into())]);
        await_step("edit");
        assert_eq!(window.lock().unwrap().model["edit"], "aXd");
        assert_eq!(range().primary.index.0, 2);
        let original_id = focused();
        let mut state = egui::TextEdit::load_state(&ctx, original_id).unwrap();
        let selection =
            egui::text::CCursorRange::two(egui::text::CCursor::new(2), egui::text::CCursor::new(1));
        state.cursor.set_char_range(Some(selection));
        state.store(&ctx, original_id);

        for step in ["move", "frame"] {
            window.lock().unwrap().call(json!({"step":step}), false);
            await_step(step);
            draw(vec![]);
            draw(vec![]);
            let moved_focus = ctx.memory(|memory| memory.focused());
            assert!(moved_focus.is_some(), "{step} lost focus after remount");
            assert_ne!(moved_focus, Some(original_id), "{step}");
            let cursor = range();
            assert_eq!(
                (cursor.primary.index.0, cursor.secondary.index.0),
                (1, 2),
                "{step}"
            );
        }
        draw(vec![egui::Event::Text("Y".into())]);
        await_step("edit");
        assert_eq!(window.lock().unwrap().model["edit"], "aYd");
        window.lock().unwrap().call(json!({"step":"ack"}), false);
        await_step("ack");
        draw(vec![]);
        assert_eq!(range().primary.index.0, 2);
        draw(vec![egui::Event::Text("Z".into())]);
        await_step("edit");
        assert_eq!(window.lock().unwrap().model["edit"], "aYZd");
    }

    #[test]
    fn chooser_honours_presentation_scene_without_reparsing_unchanged_scene() {
        let ctx = egui::Context::default();
        let mut shell = offline_shell(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let fallback_scene = "---\nscene: 1\nname: fallback\ncitizen: files\n---\n```mix\nroot: {widget: \"column\", children: [\"fallback_box\"]}\nfallback_box: {widget: \"row\", height: 20, children: []}\n```\n";
        let scene_a = "---\nscene: 1\nname: custom-a\ncitizen: files\n---\n```mix\nroot: {widget: \"column\", children: [\"marker\", \"caption\"]}\nmarker: {widget: \"row\", height: 42, children: []}\ncaption: {widget: \"text\", text: \"= $model.caption ?? ''\"}\n```\n";
        let scene_b = "---\nscene: 1\nname: custom-b\ncitizen: files\n---\n```mix\nroot: {widget: \"column\", children: [\"replacement\"]}\nreplacement: {widget: \"row\", height: 74, children: []}\n```\n";
        std::fs::write(dir.path().join("chooser.scene.mix"), fallback_scene).unwrap();
        std::fs::write(
            dir.path().join("chooser.mix"),
            format!(
                "$scene_a = {}\n$scene_b = {}\nfn publish_chooser_model($m)\n  send \"viu-local\" \"scenes.model\" body={{generation: viu_context().generation, value: $m}}\nend\non chooser.open\n  publish_chooser_model({{caption: \"first\", presentation: {{scene: $scene_a}}}})\n  reply(0, \"{{}}\")\nend\non chooser.call\n  $step = $event.args.step ?? \"same\"\n  if $step == \"same\" then\n    publish_chooser_model({{caption: \"second\", presentation: {{scene: $scene_a}}}})\n  else\n    publish_chooser_model({{caption: \"third\", presentation: {{scene: $scene_b}}}})\n  end\n  reply(0, \"{{}}\")\nend\n",
                serde_json::to_string(scene_a).unwrap(),
                serde_json::to_string(scene_b).unwrap(),
            ),
        )
        .unwrap();
        shell.app_dir = dir.path().to_owned();
        let id = open_chooser(&mut shell, &ctx);
        let window = shell.windows.lock().unwrap()[&id].clone();
        until(|| {
            tick(&mut shell, &ctx);
            window.lock().unwrap().view.is_some()
        });
        draw_chooser(&mut shell, &ctx, &id, false);
        let state_a = window.lock().unwrap().state();
        let marker_a = &state_a["geometry"]["marker"];
        assert!(
            marker_a.is_object(),
            "chooser should draw presentation.scene node `marker`, got {state_a}"
        );
        assert_eq!(window.lock().unwrap().scene_parses, 1);
        let rev_before = window.lock().unwrap().view.as_ref().unwrap().revision;
        window.lock().unwrap().call(json!({"step": "same"}), false);
        until(|| {
            tick(&mut shell, &ctx);
            window.lock().unwrap().model["caption"] == "second"
        });
        draw_chooser(&mut shell, &ctx, &id, false);
        let rev_same = window.lock().unwrap().view.as_ref().unwrap().revision;
        assert_eq!(window.lock().unwrap().scene_parses, 1);
        assert!(
            rev_same > rev_before,
            "unchanged presentation.scene must apply_model without reparsing (rev {rev_before} -> {rev_same})"
        );
        window.lock().unwrap().call(json!({"step": "other"}), false);
        until(|| {
            tick(&mut shell, &ctx);
            window.lock().unwrap().model["caption"] == "third"
        });
        draw_chooser(&mut shell, &ctx, &id, false);
        let state_b = window.lock().unwrap().state();
        assert!(state_b["geometry"]["replacement"].is_object(), "{state_b}");
        assert!(state_b["geometry"]["marker"].is_null(), "{state_b}");
        assert_eq!(window.lock().unwrap().scene_parses, 2);
    }
}
