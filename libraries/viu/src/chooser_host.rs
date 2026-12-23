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
    collections::{BTreeMap, BTreeSet, VecDeque},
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
struct Window {
    id: String,
    ready: bool,
    worker: Runtime,
    view: Option<SceneView>,
    scene: String,
    model: Value,
    error: String,
    pending: BTreeSet<u64>,
    input: Input,
    requests: VecDeque<Request>,
    input_replies: Vec<Reply>,
    input_wait: bool,
    capture: crate::capture::Capture,
    capture_reply: Option<Reply>,
    effect: Option<Value>,
    seen_effect: u64,
    closed: bool,
    engine_pending: bool,
    input_error: Option<String>,
    created: std::time::Instant,
    mapped: bool,
    applied_focus: Option<Value>,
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
        let sequence=worker.event("chooser.open".into(),json!({"id":id,"caller":open.open.caller,"request":open.open.request.body().map_err(|e|e.message)?,"home":home,"profile":profile})).map_err(|e|format!("{e:?}"))?;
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
            model: json!({}),
            error: String::new(),
            pending: BTreeSet::from([sequence]),
            input: Input::default(),
            requests: VecDeque::new(),
            input_replies: Vec::new(),
            input_wait: false,
            capture: crate::capture::Capture::new(captures, wake),
            capture_reply: None,
            effect: None,
            seen_effect: 0,
            closed: false,
            engine_pending: false,
            input_error: None,
            created: std::time::Instant::now(),
            mapped: false,
            applied_focus: None,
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
    fn call(&mut self, args: Value) {
        match self.worker.event("chooser.call".into(), args) {
            Ok(seq) => {
                self.pending.insert(seq);
            }
            Err(error) => self.error = format!("BUSY: {error:?}"),
        }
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
            self.pending.remove(&result.sequence);
            if let Some(error) = result.error {
                return Err(error);
            }
            if let Some(reply) = result.reply
                && reply.rc >= 10
            {
                self.error = reply.body.to_string();
                if self.input_wait {
                    self.input_error = Some(self.error.clone());
                }
            }
            if let Some(model) = result.model {
                let style = (model["frame"].is_null()
                    && self.model["appearance"] != model["appearance"])
                    .then(|| crate::appearance::resolve(&model["appearance"]))
                    .transpose()?;
                if let Some(view) = &mut self.view {
                    view.apply_model(model.clone())?;
                } else {
                    self.view = Some(if model["frame"].is_object() {
                        crate::gold_frame::mount(&self.scene, model.clone())?
                    } else {
                        SceneView::with_model(&self.scene, model.clone())?
                    });
                }
                let serial = model["effect"]["serial"].as_u64().unwrap_or(0);
                if serial > self.seen_effect {
                    self.seen_effect = serial;
                    self.effect = Some(model["effect"].clone());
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
                let style = ctx.global_style();
                let mut projected = self.model.clone();
                projected["__viu_window_client"] = json!(crate::window_frame::is_client(&settings));
                let chrome = toolkit::chrome::Chrome::of(&ctx);
                projected["__viu_metrics"] = json!({
                    "item_spacing_x": style.spacing.item_spacing.x,
                    "item_spacing_y": style.spacing.item_spacing.y,
                    "control_row_height": toolkit::button::icon_button_of(&ctx).max(style.spacing.interact_size.y + 4.0),
                    "field_height": toolkit::field::height_of(&ctx),
                    "height": ctx.content_rect().height(),
                    "dialog_resize_max_share": chrome.style.dialog_resize_max_share,
                    "dialog_pad": chrome.style.space_md,
                    "dialog_field_gap": chrome.style.space_sm,
                });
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
            self.effect = Some(json!({"command":"cancel","body":{"request":self.id}}));
        }
        while let Some(request) = self.requests.pop_front() {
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
                let _ = reply.send((10, json!({"error_code":"NOT_READY"})));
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
                    self.input_replies.push(reply);
                    self.input_wait = true;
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
                self.call(args);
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
                self.effect = Some(json!({"command":"cancel","body":{"request":self.id}}));
            }
        }
        if let Some(view) = &mut self.view {
            if let Some(error) = view.take_focus_error() {
                self.error = error.clone();
                if self.input_wait {
                    self.input_error = Some(error);
                }
            }
            let focus = &self.model["focus"];
            if focus.is_null() {
                self.applied_focus = None;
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
                self.call(key);
            }
        }
        if self.input.now.is_empty() {
            if let Some(next) = self.input.later.pop_front() {
                self.input.now = next;
                ctx.request_repaint();
            } else if self.input_wait
                && self.pending.is_empty()
                && self.effect.is_none()
                && !self.engine_pending
                && !self
                    .view
                    .as_ref()
                    .is_some_and(|v| v.focus_pending() || !v.current_revision_drawn())
            {
                self.input_wait = false;
                let mut state = self.state();
                let rc = if let Some(error) = self.input_error.take() {
                    state["message"] = json!(error);
                    10
                } else {
                    0
                };
                for reply in self.input_replies.drain(..) {
                    let _ = reply.send((rc, state.clone()));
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
        for reply in self.input_replies.drain(..) {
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

fn unknown_command(command: &str) -> Value {
    json!({"error_code":"UNKNOWN_COMMAND","message":format!("The file requester has no command {command}"),"hint":"HELP lists the commands"})
}

enum Pending {
    External {
        reply: Reply,
        delivery: Arc<AtomicU8>,
        choose: bool,
    },
    Window(String),
    Internal,
}
struct Shell {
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
    fn window_answered(&self, id: &str, answer: (u8, Value)) {
        let Some(window) = self.windows.lock().unwrap().get(id).cloned() else {
            return;
        };
        let mut window = window.lock().unwrap();
        window.engine_pending = false;
        if answer.0 == 0 && !self.service.prepared().contains_key(id) {
            let mut state = window.state();
            state["closed"] = json!(true);
            state["outcome"] = answer.1;
            for reply in window.input_replies.drain(..) {
                let _ = reply.send((0, state.clone()));
            }
        } else {
            window.call(json!({"command":"result","rc":answer.0,"body":answer.1}));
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
            json!({"command":command,"body":body,"caller":caller,"topic":self.topic}),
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
        match command.as_str() {
            "files.view" => {
                if !request.args.is_object() {
                    let _ = request.reply.send((10, json!({"error_code":"INVALID_ARGUMENT","message":"files.view takes a JSON object","hint":"files.view {\"path\":\"/home/user/picture.png\"}"})));
                    return;
                }
                if self.viewers.len() >= MAX_VIEWERS {
                    let _ = request.reply.send((10, json!({"error_code":"BUSY","message":format!("{MAX_VIEWERS} viewers are open, the most there can be"),"hint":"Close one with files.view.close {\"viewport\":\"view-1\"}, giving the id its files.view reply had"})));
                    return;
                }
                self.next_viewer += 1;
                let id = format!("view-{}", self.next_viewer);
                match crate::bundle::Bundle::load(
                    &self.app_dir.join("viewer"),
                    &[request.args.to_string()],
                ) {
                    Ok(bundle) => {
                        let mut window =
                            crate::app_host::ProviderWindow::new(bundle, ctx, viewport(&id));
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
                    let _ = request.reply.send((10, json!({"error_code":"BUSY","message":format!("{MAX_REQUESTS} commands are already waiting for this file requester"),"hint":"Wait for their replies, then send the command again"})));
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
                input.events.append(&mut window.lock().unwrap().input.now);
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
        while let Ok(notice) = self.bus.notices.try_recv() {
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
                Pending::Window(id) => self.window_answered(&id, answer),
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
                let _ = self.engine_call(
                    "failed",
                    json!({"request":id,"message":error}),
                    "host".into(),
                    Pending::Internal,
                );
            }
            if let Some(effect) = window.effect.clone()
                && self
                    .engine_call(
                        effect["command"].as_str().unwrap_or(""),
                        effect["body"].clone(),
                        "host".into(),
                        Pending::Window(id.clone()),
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
            let locked = window.lock().unwrap();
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
            let size = dimensions("size", [640.0, 480.0]);
            let minimum = dimensions("minimum", [320.0, 240.0]);
            let app_id = viewport_model["app_id"]
                .as_str()
                .unwrap_or("viu.files")
                .to_owned();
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
    let topic = format!("{service_name}.chosen");
    eframe::run_native(
        "Viu file chooser",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_transparent(true)
                .with_visible(false)
                .with_app_id(&service_name),
            ..Default::default()
        },
        Box::new(move |cc| {
            crate::decorations::initialise(cc);
            toolkit::decorations::initialise_window(&cc.egui_ctx, cc.winit_window().cloned());
            crate::appearance::install(&cc.egui_ctx);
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

    fn offline_shell(ctx: &egui::Context) -> Shell {
        let wake: Wake = Arc::new(|| {});
        let bus = Endpoint::offline();
        Shell {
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

        let (first, _first) = waiting_window(&shell, &ctx, false);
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
            let to = |request, ctx: &egui::Context| shell.request(request, ctx);
            waiting.push(send(&ctx, "files.ui.click", click.clone(), to));
        }
        let body = refused(&mut shell, &ctx, "files.ui.click", click);
        assert_eq!(body["error_code"], "BUSY");

        let (second, _second) = waiting_window(&shell, &ctx, false);
        let body = refused(&mut shell, &ctx, tree, json!({}));
        assert_eq!(
            body["message"],
            "2 file requesters are open, so the viewport is needed"
        );
        let named = ask(&mut shell, &ctx, tree, json!({"viewport":second})).unwrap();
        assert_eq!((named.0, &named.1["request"]), (0, &json!(second)));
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

    /// Open one request, map its window and leave one driven input waiting.
    fn waiting_window(
        shell: &Shell,
        ctx: &egui::Context,
        engine_pending: bool,
    ) -> (String, tokio::sync::oneshot::Receiver<(u8, Value)>) {
        let opened = shell
            .service
            .command("choose", &json!({"mode":"open"}), "test");
        let id = opened["body"]["request"]
            .as_str()
            .unwrap_or_else(|| panic!("{opened}"))
            .to_owned();
        shell
            .service
            .command("ready", &json!({"request":id}), "host");
        let open = shell.service.prepared().remove(&id).unwrap();
        let mut window =
            Window::new(&open, &shell.app_dir, &shell.profile, &shell.home, ctx).unwrap();
        let (reply, result) = tokio::sync::oneshot::channel();
        window.input_replies.push(reply);
        window.input_wait = true;
        window.engine_pending = engine_pending;
        shell
            .windows
            .lock()
            .unwrap()
            .insert(id.clone(), Arc::new(Mutex::new(window)));
        (id, result)
    }

    #[test]
    fn the_input_that_closes_a_chooser_is_answered_as_a_success() {
        let ctx = egui::Context::default();
        let shell = offline_shell(&ctx);
        let (id, mut result) = waiting_window(&shell, &ctx, true);
        let answer = shell
            .service
            .command("cancel", &json!({"request":id}), "host");
        assert_eq!(answer["rc"], 0, "{answer}");
        // The service has dropped the request; the engine answer is still due.
        shell.retire_windows(&ctx, &shell.service.prepared());
        assert!(shell.windows.lock().unwrap().contains_key(&id));
        assert!(result.try_recv().is_err());

        shell.window_answered(&id, (0, answer["body"].clone()));
        let (rc, body) = result.try_recv().unwrap();
        assert_eq!(rc, 0, "{body}");
        assert_eq!(body["closed"], true, "{body}");
        assert_eq!(body["outcome"], answer["body"], "{body}");
        shell.retire_windows(&ctx, &shell.service.prepared());
        assert!(shell.windows.lock().unwrap().is_empty());
    }

    #[test]
    fn input_pending_when_the_caller_cancels_reports_the_closed_chooser() {
        let ctx = egui::Context::default();
        let shell = offline_shell(&ctx);
        let (id, mut result) = waiting_window(&shell, &ctx, false);
        shell
            .service
            .command("cancel", &json!({"request":id}), "host");
        shell.retire_windows(&ctx, &shell.service.prepared());
        assert!(shell.windows.lock().unwrap().is_empty());
        let (rc, body) = result.try_recv().unwrap();
        assert_eq!((rc, &body["error_code"]), (20, &json!("CHOOSER_CLOSED")));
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
}
