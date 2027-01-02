// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::{
    bundle::Bundle,
    input::Input,
    native_bus::{Endpoint, Request},
    runtime::Runtime,
    view::SceneView,
};
use eframe::egui;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
mod file_drag;
mod layout;
mod links;
mod osd;
#[cfg(test)]
mod startup_tests;
type Reply = tokio::sync::oneshot::Sender<(u8, Value)>;
enum SelectionWait {
    Platform(String),
    Osc52(crate::terminal::sessions::PaneClipboardReply),
}
/// Give the keyboard to the control that the model names in `native_focus`, once
/// for each `serial`. Call it when the scene has been drawn. True when it asked.
pub(crate) fn native_focus(view: &mut SceneView, model: &Value, served: &mut Value) -> bool {
    let wanted = &model["native_focus"];
    if wanted["serial"] == *served || !wanted["id"].is_string() {
        return false;
    }
    let mut target = json!({"id":wanted["id"]});
    if wanted["selection"].is_array() {
        target["selection"] = wanted["selection"].clone();
    }
    let _ = view.request_focus_value(&target);
    *served = wanted["serial"].clone();
    true
}
fn decode_overlay<'a>(
    overlay: &'a Value,
    lengths: &crate::lengths::Lengths,
) -> Result<(&'a str, crate::widgets::Widget), String> {
    let command = overlay["command"]
        .as_str()
        .ok_or("overlay requires an intent command")?;
    let mut definition = overlay["definition"].clone();
    let id = definition["id"].as_str().unwrap_or("overlay").to_owned();
    lengths
        .definition(&id, 1, &mut definition)
        .map_err(|error| error.message)?;
    let widget =
        crate::widgets::Widget::decode(&definition).map_err(|error| format!("{id}: {error}"))?;
    Ok((command, widget))
}

pub(crate) fn live_overlays(
    ctx: &egui::Context,
    model: &Value,
) -> (Vec<(String, crate::widgets::Widget)>, Vec<String>) {
    let mut ready = Vec::new();
    let mut errors = Vec::new();
    if let Some(overlays) = model["native_overlays"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        let lengths = crate::lengths::Lengths::new(&toolkit::chrome::Chrome::of(ctx).style);
        for overlay in overlays {
            match decode_overlay(overlay, &lengths).and_then(|(command, widget)| {
                widget
                    .validate_model(model)
                    .map_err(|error| format!("{}: {error}", widget.id))?;
                Ok((command, widget))
            }) {
                Ok((command, widget)) => ready.push((command.into(), widget)),
                Err(error) => errors.push(error),
            }
        }
    }
    (ready, errors)
}

pub(crate) fn validate_overlays(model: &Value) -> Result<(), String> {
    if let Some(overlays) = model.get("native_overlays") {
        let overlays = overlays
            .as_array()
            .filter(|a| a.len() <= 16)
            .ok_or("native overlays exceed budget")?;
        let mut ids = BTreeSet::new();
        for overlay in overlays {
            let (_, widget) = decode_overlay(overlay, crate::lengths::defaults())?;
            if !ids.insert(widget.id.clone()) {
                return Err("duplicate overlay identity".into());
            }
            widget.validate_model(model)?;
        }
    }
    Ok(())
}
#[cfg(feature = "test-support")]
#[path = "app_host_publication_audit.rs"]
mod publication_audit;
struct Host {
    clear_context: Option<egui::Context>,
    #[cfg(target_os = "linux")]
    window_handle: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    #[cfg(target_os = "linux")]
    window_export: Option<toolkit::window_parent::Export>,
    #[cfg(feature = "test-support")]
    publication_audit: Option<publication_audit::Audit>,
    initial_fullscreen: bool,
    widget_command: String,
    layout_command: Option<String>,
    layout_app_id: String,
    layout_queries: Vec<layout::Query>,
    osd_layout: bool,
    osd_layout_queries: Vec<layout::Query<Option<String>>>,
    widget_requests: Vec<Request>,
    require_bus: bool,
    forward_output: bool,
    quit_reply_closes: bool,
    windows: crate::child_windows::Windows,

    no_window: bool,
    deliveries: Vec<Arc<std::sync::atomic::AtomicU8>>,
    platform: crate::platform::Platform,
    native_selection: bool,
    selection: crate::terminal::clipboard::Clipboard,
    file_drag: Option<toolkit::file_drag::Source>,
    selection_sequence: u64,
    selection_waits: BTreeMap<u64, SelectionWait>,
    platform_results: std::collections::VecDeque<Value>,
    calls: crate::calls::Calls,
    close_replies: BTreeMap<String, Value>,
    http_streams: crate::http_stream::Streams,
    timers: crate::timers::Timers,
    timer_results: std::collections::VecDeque<Value>,
    documents: crate::documents::Documents,
    rasters: crate::raster::Rasters,
    terminals: crate::terminal::sessions::Sessions,
    videos: crate::video::play::Videos,
    ui_state: crate::ui_state::UiState,
    measurements: crate::ui_state::Measurements,
    input_at: Option<Instant>,
    native_pointer_presses: u64,
    native_drive: bool,
    host_macro_popup: bool,
    preserve_request_body: bool,
    service: String,
    settings_reload: u64,
    session_update: Option<Value>,
    deferred_replies: BTreeMap<String, (u64, Instant, String, bool)>,
    drive_replies: BTreeMap<u64, Reply>,
    drive_answers: std::collections::VecDeque<toolkit::drive::Answer>,
    drive_serial: u64,
    drive_geometry: Option<BTreeMap<String, egui::Rect>>,
    drive_revision: Option<u64>,
    drive_geometry_stable: bool,
    macros: macros::Session,
    macro_ui: toolkit::macros::State,
    macro_pending: Vec<(std::sync::mpsc::Receiver<macros::commands::Answer>, Reply)>,
    macro_finished: std::sync::mpsc::Receiver<Value>,
    headless: bool,
    startup_theme_installed: bool,
    drive: Option<String>,
    wire_deliveries: Vec<Arc<std::sync::atomic::AtomicU8>>,
    retained: BTreeMap<u64, Arc<std::sync::atomic::AtomicBool>>,
    session_notice: Option<Value>,
    local_ui: crate::local_ui::LocalUi,
    native_choice: Value,
    overlays: crate::widgets::Widgets,
    focus_serial: Value,
    facilities: crate::app_facilities::Facilities,
    session: Option<crate::session::Session>,
    session_appearance: Option<Value>,
    session_window: Option<Value>,
    retain_window_on_loss: bool,
    app: String,
    file_theme: toolkit::Theme,
    design_validation: crate::design_validation::Validation,
    last_ui: settings::model::CommonUi,
    session_dirty: bool,
    session_key: Value,
    framed: bool,
    title: String,
    unknown_command: Option<String>,
    unknown_reply: Option<Value>,
    unknown_handler: Option<String>,
    window_frame: crate::window_frame::WindowFrame,
    jobs: crate::jobs::Jobs,
    job_results: std::collections::VecDeque<Value>,
    clipboard: crate::thumbnail::Decoder<String>,
    clipboard_reply: Option<Reply>,
    local_clipboard: std::sync::mpsc::Receiver<crate::clipboard::Request>,
    commands: BTreeSet<String>,
    read_only: BTreeSet<String>,
    #[cfg(feature = "test-support")]
    legacy_draw_barrier: bool,
    #[cfg(feature = "test-support")]
    discovery_probe: Option<test_support::DiscoveryProbe>,
    scene_source: String,
    loaded: bool,
    active_scene: String,
    owner_close_pending: bool,
    model: Value,
    model_revision: Option<(u64, u64)>,
    model_revision_floor: Option<(u64, u64)>,
    model_refused: Option<u64>,
    model_bytes: usize,
    model_receipts: std::collections::VecDeque<(u64, String, Value)>,
    output: Option<String>,
    outputs: BTreeMap<String, Value>,
    runtime: Runtime,
    view: SceneView,
    bus: Endpoint,
    pending: BTreeMap<u64, String>,
    deferred: BTreeMap<u64, String>,
    held_requests: std::collections::VecDeque<Request>,
    inflight: BTreeSet<u64>,
    ui_inflight: BTreeSet<u64>,
    dispatching_ui: bool,
    input: Input,
    input_reply: Option<Reply>,
    input_awaiting_ui: bool,
    capture: crate::capture::Capture,
    capture_reply: Option<Reply>,
    ready: bool,
    error: String,
    tick: Option<Duration>,
    next_tick: Instant,
    /// The last tick answered `{"rest": true}` and no other event has finished
    /// since.
    tick_rests: bool,
    /// How many times the window had been shown again at the last tick.
    tick_shown: u64,
    last_viewport: Option<[f32; 3]>,
    notice_command: Option<String>,
    saved: Option<crate::saved_state::Saved>,
}

fn request_initial_fullscreen(ctx: &egui::Context, pending: &mut bool) {
    if std::mem::take(pending) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
    }
}

#[test]
fn fullscreen_is_requested_once_after_context_creation() {
    let ctx = egui::Context::default();
    let mut pending = true;
    for expected in [true, false] {
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            request_initial_fullscreen(ui.ctx(), &mut pending)
        });
        assert_eq!(
            output.viewport_output.values().any(|v| v
                .commands
                .contains(&egui::ViewportCommand::Fullscreen(true))),
            expected
        );
        output.drop_without_applying_deltas();
    }
}
impl Host {
    fn answer_widget_requests(&mut self) {
        for request in self.widget_requests.drain(..) {
            match self.view.widget_rectangles(&request.args) {
                Ok(body) => crate::widget_rects::reply(&self.bus, request, body),
                Err(message) => {
                    let _ = request
                        .reply
                        .send((10, json!({"error_code":"ARGUMENT","message":message})));
                }
            }
        }
    }

    fn publication_result(&mut self, generation: u64, revision: u64, result: Result<(), String>) {
        #[cfg(feature = "test-support")]
        if let Some(audit) = &mut self.publication_audit {
            audit.receipt(revision, &result);
        }
        let (command, body) = match result {
            Ok(()) => {
                self.model_refused = None;
                self.model_revision = Some((generation, revision));
                self.model_revision_floor = Some((generation, revision));
                (
                    "viu.model.applied",
                    json!({"generation":generation,"revision":revision}),
                )
            }
            Err(message) => {
                self.model_refused = Some(generation);
                self.error = message.clone();
                (
                    "viu.model.refused",
                    json!({"generation":generation,"revision":revision,"message":message}),
                )
            }
        };
        self.model_receipts
            .push_back((generation, command.into(), body));
        self.flush_model_receipts();
    }
    fn flush_model_receipts(&mut self) {
        while let Some((generation, command, body)) = self.model_receipts.front() {
            if *generation != self.runtime.generation() {
                self.model_receipts.pop_front();
                continue;
            }
            let Ok(sequence) = self.runtime.notify(command.clone(), body.clone()) else {
                break;
            };
            self.inflight.insert(sequence);
            self.model_receipts.pop_front();
        }
    }
    fn apply_incremental(
        &mut self,
        patch: &crate::model_patch::Patch,
        ctx: &egui::Context,
    ) -> Result<(), String> {
        if self.model_refused == Some(patch.generation) {
            return Err("model publication requires full resynchronisation".into());
        }
        if self.model_revision != Some((patch.generation, patch.base)) {
            return Err("stale model base; publish a full model".into());
        }
        if !self.loaded
            || self.no_window
            || self.model["native_root"].is_object()
            || self.model["surfaces"].is_object()
        {
            return Err("incremental publication requires a loaded ordinary root scene".into());
        }
        for key in patch.roots() {
            if key.starts_with("__viu_")
                || [
                    "presentation",
                    "native_root",
                    "native_windows",
                    "surfaces",
                    "appearance",
                    "theme_choice",
                    "window_settings",
                    "window_title",
                    "window_close",
                    "macros_open",
                    "native_overlays",
                    "native_focus",
                    "layer",
                    "local_theme",
                    "local_mode",
                    "theme_values",
                    "theme_refresh_key",
                    "settings_reload",
                    "keyboard_events",
                    "keyboard_capture",
                    "keyboard_repeat",
                    "text_events",
                    "on_shortcut",
                ]
                .contains(&key.as_str())
            {
                return Err(format!("{key} requires full model publication"));
            }
        }
        // Host settings may change independently of authored model data. A
        // patch cannot retain derived ports from an older host projection.
        if !self.host_fields_current(ctx) {
            return Err("host projection changed; publish a full model".into());
        }
        let edit = crate::model_patch::Edit::apply(&mut self.model, self.model_bytes, patch)?;
        #[cfg(feature = "test-support")]
        crate::view::profile_apply(
            self.discovery_probe
                .as_ref()
                .is_some_and(|p| p.profile_scene),
        );
        let result =
            validate_overlays(&self.model).and_then(|_| self.view.apply_model_patch(patch));
        #[cfg(feature = "test-support")]
        crate::view::profile_apply(false);
        if let Err(error) = result {
            edit.rollback(&mut self.model);
            return Err(error);
        }
        self.model_bytes = edit.bytes;
        if let Some(saved) = &mut self.saved
            && saved.announced
        {
            saved.apply(&self.model);
        }
        self.ready = true;
        ctx.request_repaint();
        Ok(())
    }
    fn model_close_ready(&self) -> bool {
        self.model["window_close"] == true
            && self.wire_deliveries.is_empty()
            && self.pending.is_empty()
            && self.deferred.is_empty()
            && self.deferred_replies.is_empty()
            && self.drive_replies.is_empty()
            && self.inflight.is_empty()
            && self.held_requests.is_empty()
    }
    fn queued_click(&self) -> bool {
        self.held_requests.front().is_some_and(|request| {
            request
                .command
                .strip_prefix(&format!("{}.", self.app))
                .or_else(|| request.command.strip_prefix("viu."))
                .is_some_and(|command| command == "ui.click")
        })
    }
    fn window_settings(&self, model: &Value) -> Value {
        let mut settings = if self.native_drive && model["window_settings"].is_object() {
            model["window_settings"].clone()
        } else {
            self.session_window
                .clone()
                .unwrap_or_else(|| model["window_settings"].clone())
        };
        for (axis, key) in [
            ("decorations", "window.decorations"),
            ("caption_side", "window.caption_side"),
        ] {
            if !self.native_choice[axis].is_null() {
                settings[key] = self.native_choice[axis].clone();
            }
        }
        settings
    }
    fn projection(&self, model: &Value, ctx: &egui::Context) -> Value {
        let mut projected = self
            .output
            .as_ref()
            .and_then(|output| model["surfaces"].get(output))
            .unwrap_or(model)
            .clone();
        if model["native_root"].is_object() {
            projected = model["native_root"]["model"].clone();
            projected["native_windows"] = model["native_windows"].clone();
            projected["native_root"] = model["native_root"].clone();
            projected["window_close"] = model["window_close"].clone();
            projected["__viu_root_key"] = model["native_root"]["key"].clone();
        }
        self.project_host_fields(&mut projected, ctx);
        projected
    }
    fn host_fields_current(&self, ctx: &egui::Context) -> bool {
        let mut inputs = json!({"window_settings":self.model["window_settings"]});
        self.project_host_fields(&mut inputs, ctx);
        let current = self.view.model();
        inputs["__viu_metrics"] == current["__viu_metrics"]
            && (!self.framed
                || (inputs["__viu_window_client"] == current["__viu_window_client"]
                    && inputs["__viu_header_hosted"] == current["__viu_header_hosted"]))
    }
    fn project_host_fields(&self, projected: &mut Value, ctx: &egui::Context) {
        let style = ctx.global_style();
        projected["__viu_metrics"] = json!({
            "item_spacing_x":style.spacing.item_spacing.x,
            "item_spacing_y":style.spacing.item_spacing.y,
            "control_row_height":toolkit::chrome::Chrome::of(ctx).style.control
        });

        if self.framed {
            projected["__viu_window_client"] = json!(crate::window_frame::is_client(
                &self.window_settings(projected)
            ));
            projected["__viu_header_hosted"] = json!(
                projected["__viu_window_client"] == false
                    && toolkit::menu::form(ctx)["hosted"] == true
                    && toolkit::titlebar::hosting::hosted(ctx)
            );
        }
    }
    fn state(&self) -> Value {
        let geometry: serde_json::Map<String, Value> = self
            .view
            .geometry
            .iter()
            .map(|(id, r)| {
                (
                    id.clone(),
                    json!({"min":[r.min.x,r.min.y],"max":[r.max.x,r.max.y]}),
                )
            })
            .collect();
        json!({"ready":self.ready,"model":self.view.model(),"revision":self.view.revision,"geometry":geometry,"outputs":self.outputs,"stats":self.ui_state.stats(),"error":self.error,"design_validation":self.design_validation.info(),"session":self.session.as_ref().map(|session| &session.snapshot)})
    }

    fn design_info(&self) -> Value {
        let mut info = self.design_validation.info();
        info["file_context"] = crate::native_theme::describe(&self.file_theme);
        info
    }

    /// Before the first session delivery, the file theme is the complete
    /// validated startup input. Never decode the session's initial `{}` as a
    /// partially constructed settings snapshot.
    fn theme_base(&self) -> Result<toolkit::Theme, String> {
        if let Some(session) = self
            .session
            .as_ref()
            .filter(|session| session.snapshot["state"]["values"].is_object())
        {
            crate::appearance::session_base(
                &session.snapshot,
                &self.app,
                &self.file_theme,
                &self.last_ui,
            )
            .map(|value| value.0)
        } else {
            Ok(self.file_theme.clone())
        }
    }
    fn surface_theme_failure(&mut self, failure: &crate::native_theme::Failure) {
        match failure {
            crate::native_theme::Failure::Design { digest, message } => {
                self.design_validation.refused(digest, message)
            }
            crate::native_theme::Failure::Adapter(message) => self.error = message.clone(),
            crate::native_theme::Failure::Argument(_) => {}
        }
    }
    fn checked_theme_choice(
        &mut self,
        choice: &toolkit::theme::Choice,
    ) -> Result<toolkit::Theme, crate::native_theme::Failure> {
        use crate::native_theme::Failure;
        let result = self
            .theme_base()
            .map_err(Failure::Adapter)
            .and_then(|base| base.with_choice(choice).map_err(Failure::from));
        if let Err(error) = &result {
            self.surface_theme_failure(error);
        }
        result
    }
    fn dismiss_design_notice(&mut self) {
        if self.error == self.design_validation.notice {
            self.error.clear();
        }
        self.design_validation.dismiss();
    }
    fn dispatch(
        &mut self,
        command: String,
        body: Value,
        headers: BTreeMap<String, String>,
        reply: Option<Reply>,
    ) {
        self.dispatch_body(command, body, None, (headers, None, 0), reply);
    }
    fn dispatch_body(
        &mut self,
        command: String,
        mut body: Value,
        raw: Option<String>,
        // Headers, the verified caller and the connection it came over (0: none).
        metadata: (BTreeMap<String, String>, Option<Value>, u64),
        reply: Option<Reply>,
    ) {
        let (mut headers, caller, generation) = metadata;
        if reply.is_none()
            && !headers.contains_key("viu-call")
            && body.is_object()
            && let Some(key) = self.model["__viu_root_key"].as_str()
        {
            body["window"] = json!(key);
        }
        // Only the host supplies this receipt. A Bus caller cannot forge it.
        let token = if let Some(reply) = reply {
            match self
                .calls
                .begin(reply, Arc::new(std::sync::atomic::AtomicBool::new(false)))
            {
                Ok(token) => Some(token),
                Err(reply) => {
                    let _ = reply.send((10, json!({"error_code":"BUSY"})));
                    return;
                }
            }
        } else {
            headers.get("viu-call").cloned()
        };
        if let Some(token) = &token {
            headers.insert("viu-call".into(), token.clone());
        }
        let submitted = self.runtime.event_with_metadata(
            command,
            raw.unwrap_or_else(|| body.to_string()),
            headers,
            caller,
            generation,
        );
        match submitted {
            Ok(seq) => {
                self.inflight.insert(seq);
                if self.dispatching_ui {
                    self.ui_inflight.insert(seq);
                }
                if let Some(token) = token {
                    self.pending.insert(seq, token);
                }
            }
            Err(e) => {
                if let Some(token) = token {
                    self.calls.finish(
                        &token,
                        10,
                        json!({"error_code":"BUSY","error":format!("{e:?}")}),
                        false,
                    );
                }
            }
        }
    }
    fn request(&mut self, mut r: Request, ctx: &egui::Context) {
        if !r.dispatch.begin() {
            return;
        }
        if self.layout_command.as_ref() == Some(&r.command) {
            if self.osd_layout {
                layout::Query::enqueue(&mut self.osd_layout_queries, r, |args| {
                    match args.get("output") {
                        None | Some(Value::Null) => Ok(None),
                        Some(Value::String(name)) if !name.is_empty() => Ok(Some(name.clone())),
                        _ => Err("output must be a nonempty connector name or output key"),
                    }
                });
            } else {
                layout::Query::queue(&mut self.layout_queries, r, ctx);
            }
            return;
        }
        if r.command == self.widget_command {
            if let Err(message) = crate::widget_rects::validate(&r.args) {
                let _ = r
                    .reply
                    .send((10, json!({"error_code":"ARGUMENT","message":message})));
            } else if self.headless || self.no_window {
                let _ = r.reply.send((0, json!([])));
            } else {
                self.widget_requests.retain(|r| !r.reply.is_closed());
                if self.widget_requests.len() >= 32 {
                    let _ = r.reply.send((10, json!({"error_code":"BUSY"})));
                    return;
                }
                self.widget_requests.push(r);
                ctx.request_repaint();
            }
            return;
        }
        if self.no_window {
            self.deliveries
                .retain(|d| d.load(std::sync::atomic::Ordering::Acquire) == 0);
            self.deliveries.push(r.delivery.clone());
            if !self.commands.contains(&r.command) {
                if let Some(handler) = self.unknown_handler.clone() {
                    if !self.ready {
                        let _ = r.reply.send((10, not_ready(&self.error)));
                        return;
                    }
                    // Preserve authored admission policy without running any
                    // window facility for an undeclared headless command.
                    r.headers.insert("viu-unknown-command".into(), r.command);
                    let raw = self.preserve_request_body.then_some(r.body);
                    let origin = (r.headers, r.caller, r.generation);
                    self.dispatch_body(handler, r.args, raw, origin, Some(r.reply));
                    return;
                }
                let _ = r.reply.send((
                    10,
                    self.unknown_reply
                        .clone()
                        .unwrap_or_else(|| json!({"error_code":"UNKNOWN_COMMAND"})),
                ));
                return;
            }
        }
        self.wire_deliveries.push(r.delivery.clone());
        r.headers.insert("viu_input".into(), "bus".into());
        r.headers.insert("from".into(), r.from.clone());
        let mut close_reply = None;

        if self.native_drive
            && self.commands.contains(&format!("{}.quit", self.app))
            && r.command == format!("{}.window", self.app)
            && r.args["action"] == "close"
        {
            close_reply =
                toolkit::drive::request(ctx, 0, "window.state", &json!({})).map(|answer| {
                    let mut body = answer.body;
                    body["requested"] = json!("close");
                    body
                });
            r.command = format!("{}.quit", self.app);
        }
        if r.command.starts_with("viu.")
            && let Some(key) = r.args["window"].as_str().map(str::to_owned)
        {
            if self.model["__viu_root_key"] == key {
                r.args.as_object_mut().unwrap().remove("window");
            } else {
                self.windows.request(&key, r, ctx);
                return;
            }
        }
        if !self.no_window
            && r.args["bar"] == true
            && r.command == format!("{}.ui.menu.list", self.app)
        {
            let menus = match r.args.get("viewport") {
                None => Some(self.view.menu_list(ctx)),
                Some(Value::String(key)) if self.view.model()["__viu_root_key"] == *key => {
                    Some(self.view.menu_list(ctx))
                }
                Some(Value::String(key)) => self.windows.menu_list(key, ctx),
                _ => None,
            };
            let _ = r.reply.send(match menus {
                Some(menus) => (0, menus),
                None => (
                    10,
                    json!({"error_code":"NOT_FOUND","message":"viewport is not open","hint":"Omit viewport for the app window or supply an open child viewport."}),
                ),
            });
            return;
        }
        let success_body = if self.native_drive {
            crate::window_frame::root_close_reply(ctx, &self.app, &r.command, &r.args)
        } else {
            None
        };
        if success_body.is_some() {
            r.command = "app.quit".into();
        }
        let Some(mut r) = self.facilities.request(r, ctx) else {
            return;
        };
        if self.quit_reply_closes
            && (r.command == format!("{}.quit", self.app)
                || (r.command == format!("{}.execute", self.app)
                    && matches!(r.args["id"].as_str(), Some("file.quit" | "app.quit"))))
        {
            r.close_after_reply
                .store(true, std::sync::atomic::Ordering::Release);
        }

        if !self.commands.contains(&r.command) {
            if let Some(handler) = &self.unknown_handler {
                // Application-owned refusal policy. The original canonical
                // command is host supplied, never a caller-selected header.
                r.headers
                    .insert("viu-unknown-command".into(), r.command.clone());
                r.command = handler.clone();
            } else {
                let _ = r.reply.send((
                    10,
                    self.unknown_reply.clone().unwrap_or_else(|| {
                        self.unknown_command.as_ref().map_or_else(
                            || json!({"error_code":"UNKNOWN_COMMAND","command":r.command}),
                            |message| if message.contains("{command}") { json!({"error_code":"UNKNOWN_COMMAND","message":message.replace("{command}",&r.command),"command":r.command}) } else { json!({"error_code":"UNKNOWN_COMMAND","message":message}) },
                        )
                    }),
                ));
                return;
            }
        }
        if let Some((rc, body)) = crate::debug::request(&self.app, &r.command, &r.args.to_string())
        {
            let _ = r.reply.send((rc, body));
            return;
        }
        let prefix = format!("{}.", self.app);
        if let Some(suffix) = r.command.strip_prefix(&prefix) {
            if toolkit::drive::COMMANDS.contains(&suffix) {
                if self.no_window {
                    let _=r.reply.send((10,json!({"error_code":"HEADLESS","message":"a headless instance has no window"})));
                    return;
                }
                if suffix == "window"
                    && r.args["action"] == "close"
                    && r.args.get("viewport").is_none()
                {
                    self.dispatch("viu.frame.close".into(), json!({}), BTreeMap::new(), None);
                    if self.drive.is_some() {
                        if let Some(mut a) =
                            toolkit::drive::request(ctx, 0, "window.state", &json!({}))
                        {
                            a.body["requested"] = json!("close");
                            let _ = r.reply.send((a.rc, a.body));
                        }
                    } else {
                        let _ = r.reply.send((0, json!({"action":"close"})));
                    }
                    return;
                }
                self.drive_serial += 1;
                let id = self.drive_serial;
                if let Some(mut answer) = toolkit::drive::request(ctx, id, suffix, &r.args) {
                    crate::app_facilities::remap(ctx, &mut answer.body);
                    let _ = r.reply.send((answer.rc, answer.body));
                } else {
                    self.drive_replies.insert(id, r.reply);
                }
                return;
            }
            if let Some(command) = suffix
                .strip_prefix("macros.")
                .filter(|_| !self.facilities.owns_macro_command(&r.command))
            {
                match macros::commands::handle(&self.macros, command, &r.args) {
                    macros::commands::Reply::Immediate(answer) => {
                        let _ = r.reply.send(macro_answer(answer));
                    }
                    macros::commands::Reply::Deferred(answer) => {
                        self.macro_pending.push((answer, r.reply))
                    }
                }
                return;
            }
        }
        match r.command.as_str() {
            "viu.state" | "viu.ui.tree" => {
                let _ = r.reply.send((0, self.state()));
            }
            "viu.quit" => {
                let _ = r.reply.send((0, json!({"ok":true})));
            }
            "viu.clipboard.image" => {
                let path = r.args["path"].as_str().unwrap_or("");
                if self.clipboard_reply.is_some()
                    || !std::path::Path::new(path).is_absolute()
                    || !self
                        .clipboard
                        .replace(&path.to_owned(), std::path::Path::new(path), ctx)
                {
                    let _ = r
                        .reply
                        .send((10, json!({"error":"clipboard busy or invalid image path"})));
                } else {
                    self.clipboard_reply = Some(r.reply);
                }
            }
            "viu.capture" if self.output.is_some() => {
                let _=r.reply.send((10,json!({"error_code":"LAYER_CAPTURE_UNAVAILABLE","message":"Use the compositor capture endpoint for layer surfaces"})));
            }
            "viu.capture" => match self.capture.request(ctx, r.args["name"].as_str()) {
                Ok(_) => self.capture_reply = Some(r.reply),
                Err(e) => {
                    let _ = r.reply.send((10, json!({"error":e})));
                }
            },
            _ if !self.ready => {
                let _ = r.reply.send((10, not_ready(&self.error)));
            }
            command if command.starts_with("viu.ui.") => {
                let result = if self.input_reply.is_some() {
                    Err("BUSY".into())
                } else {
                    self.input.queue(&command[7..], &r.args, &mut self.view)
                };
                match result {
                    Ok(()) => {
                        self.input_reply = Some(r.reply);
                        ctx.request_repaint();
                    }
                    Err(e) => {
                        let _ = r.reply.send((10, json!({"error":e})));
                    }
                }
            }
            _ => match self.calls.begin_full(
                r.reply,
                r.close_after_reply,
                r.deferred.clone(),
                success_body,
            ) {
                Ok(token) => {
                    if let Some(body) = close_reply {
                        self.close_replies.insert(token.clone(), body);
                    }
                    let mut headers = r.headers;
                    headers.insert("viu-request-caller".into(), r.from);
                    let before = self.runtime.sequence();
                    headers.insert("viu-call".into(), token);
                    let raw = self.preserve_request_body.then_some(r.body);
                    let origin = (headers, r.caller, r.generation);
                    self.dispatch_body(r.command, r.args, raw, origin, None);
                    let after = self.runtime.sequence();
                    if after != before {
                        self.retained.insert(after, r.deferred);
                    }
                }
                Err(reply) => {
                    let _ = reply.send((10, json!({"error_code":"BUSY"})));
                }
            },
        }
    }
}
impl eframe::App for Host {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        let surface = self
            .clear_context
            .as_ref()
            .filter(|_| self.framed)
            .map_or(visuals.panel_fill, |ctx| {
                crate::appearance::root_surface(ctx, visuals)
            });
        crate::appearance::clear_color(surface, self.framed)
    }

    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        // Request after the surface exists: restored geometry can override the
        // initial viewport builder on Wayland.
        request_initial_fullscreen(ctx, &mut self.initial_fullscreen);
        if self.framed
            && self.ready
            && !self
                .bus
                .close_requested
                .load(std::sync::atomic::Ordering::Acquire)
            && self.model["window_close"] != true
            && ctx.input(|i| i.viewport().close_requested())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.owner_close_pending = true;
        }
        self.pump(ctx);
        if self.owner_close_pending && !toolkit::drive::pending(ctx) {
            self.owner_close_pending = false;
            self.dispatch("viu.frame.close".into(), json!({}), BTreeMap::new(), None);
        }
    }
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.selection.input(ctx, raw);
        if self.windows.raw_input(raw) {
            return;
        }
        crate::input::key_focus_for_viewport(ctx, raw.viewport_id, self.view.app_key_focus());
        raw.dropped_files.append(&mut self.input.dropped);
        if !raw.dropped_files.is_empty() {
            let paths = raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            if !paths.is_empty() {
                self.files_dropped(paths);
            }
        }
        if raw.events.contains(&egui::Event::WindowFocused(true)) {
            self.dispatch(
                "viu.window.focused".into(),
                json!({}),
                BTreeMap::new(),
                None,
            );
        }
        self.input_awaiting_ui |= self.input.inject(raw);
        let keys = raw
            .events
            .iter()
            .filter(|e| matches!(e, egui::Event::Key { pressed: true, .. }))
            .count();
        self.measurements.keys += keys as u64;
        if !raw.events.is_empty() {
            self.input_at = Some(Instant::now());
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.frame(ui);
    }
}
impl Host {
    fn pump(&mut self, ctx: &egui::Context) {
        self.file_drag_events();
        layout::Query::expire(&mut self.layout_queries);
        // A refused first model must still have the accepted file/session
        // surface, fonts and captions, including transparent native windows.
        if !self.startup_theme_installed {
            if crate::appearance::theme_installed(ctx, &self.file_theme) {
                toolkit::fonts::retry_optional(ctx, &self.file_theme);
            } else if self.framed {
                let _ = crate::appearance::install_theme(ctx, &self.file_theme);
            }
            self.startup_theme_installed = true;
        }
        self.design_validation.poll();
        // Acceptance is protocol state, not a lossy UI notification. Admit
        // retained receipts before job/event producers refill the mailbox.
        self.flush_model_receipts();
        self.wire_deliveries
            .retain(|s| s.load(std::sync::atomic::Ordering::Acquire) == 0);
        while let Ok(request) = self.local_clipboard.try_recv() {
            if self.clipboard_reply.is_none()
                && self
                    .clipboard
                    .replace(&request.path, std::path::Path::new(&request.path), ctx)
            {
                self.clipboard_reply = Some(request.reply)
            } else {
                let _ = request.reply.send((10, json!({"error_code":"BUSY"})));
            }
        }
        if !self.facilities.native_ui() {
            self.drive_answers.extend(toolkit::drive::logic(ctx));
        }
        if self.inflight.is_empty() && self.view.current_revision_drawn() {
            while let Some(mut answer) = self.drive_answers.pop_front() {
                if let Some(reply) = self.drive_replies.remove(&answer.id) {
                    crate::app_facilities::remap(ctx, &mut answer.body);
                    let _ = reply.send((answer.rc, answer.body));
                }
            }
        }
        let mut waiting = Vec::new();
        for (receiver, reply) in self.macro_pending.drain(..) {
            match receiver.try_recv() {
                Ok(answer) => {
                    let _ = reply.send(macro_answer(answer));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => waiting.push((receiver, reply)),
                Err(_) => {
                    let _ = reply.send((
                        10,
                        json!({"error_code":"INTERNAL","message":"macro worker closed"}),
                    ));
                }
            }
        }
        self.macro_pending = waiting;
        while let Ok(body) = self.macro_finished.try_recv() {
            if self.facilities.macros.is_none() {
                self.facilities
                    .event(format!("{}.macros.finished", self.app), body);
            }
        }
        let receiver = self.runtime.file_receiver();
        self.windows.listen_for_drops(ctx, receiver);
        while self.runtime.has_capacity() {
            let Some((key, event)) = self.windows.next_event(ctx, receiver) else {
                break;
            };
            match self.runtime.event(event.command, event.body) {
                Ok(sequence) => {
                    self.inflight.insert(sequence);
                    self.windows.submitted(sequence, key);
                }
                Err(_) => self.windows.rejected(&key),
            }
        }
        if self.ready {
            while let Some(job) = self.terminals.layout_bridge().take() {
                if self
                    .runtime
                    .native_event("viu.terminal.control".into(), json!({}), job.context())
                    .is_err()
                {
                    job.complete(crate::terminal::protocol::Reply::error("RESOURCE_LIMIT"));
                }
            }
            let handles = self.terminals.take_changes();
            if !handles.is_empty()
                && self
                    .runtime
                    .notify("viu.terminal.changed".into(), json!({"handles":handles}))
                    .is_err()
            {
                self.terminals.retry_changes(handles);
            }
        }
        self.facilities.prepare(ctx, &self.bus);
        for request in self.platform.take() {
            if !self.native_selection && request["kind"] == "copy" {
                ctx.copy_text(request["body"]["text"].as_str().unwrap_or("").into());
                continue;
            }
            if request["kind"] == "copy" {
                self.selection.write(
                    ctx,
                    request["body"]["text"].as_str().unwrap_or("").into(),
                    request["body"]["primary"] == true,
                );
            } else {
                self.selection_sequence = self
                    .selection_sequence
                    .checked_add(1)
                    .expect("selection id exhausted");
                self.selection_waits.insert(
                    self.selection_sequence,
                    SelectionWait::Platform(request["id"].as_str().unwrap_or("").into()),
                );
                self.selection
                    .read(self.selection_sequence, request["body"]["primary"] == true);
            }
        }
        for request in self.terminals.take_clipboard_requests() {
            use crate::terminal::sessions::WindowClipboardRequest;
            match request {
                WindowClipboardRequest::Write { primary, text } => {
                    self.selection.write(ctx, text, primary)
                }
                WindowClipboardRequest::Read { primary, reply } => {
                    self.selection_sequence = self
                        .selection_sequence
                        .checked_add(1)
                        .expect("selection id exhausted");
                    self.selection_waits
                        .insert(self.selection_sequence, SelectionWait::Osc52(reply));
                    self.selection.read(self.selection_sequence, primary);
                }
            }
        }
        // Only native selection owners can get unsolicited write errors.
        let answers = if self.native_selection || !self.selection_waits.is_empty() {
            self.selection.take(ctx)
        } else {
            Vec::new()
        };
        for (sequence, result) in answers {
            use crate::terminal::selection_worker::ReadError;
            if let Some(owner) = self.selection_waits.remove(&sequence) {
                match owner {
                    SelectionWait::Platform(id) => self.platform_results.push_back(match result {
                        Ok(text) => json!({"id":id,"text":text}),
                        // Keep the original timeout spelling for non-Term apps.
                        Err(ReadError::TimedOut) if !self.native_selection => {
                            json!({"id":id,"text":"","reason":"timeout"})
                        }
                        Err(reason) => json!({"id":id,"text":"","reason":format!("{reason:?}")}),
                    }),
                    SelectionWait::Osc52(reply) => match result {
                        Ok(text) => {
                            if let Err(error) = reply.answer(&text) {
                                eprintln!("viu: OSC 52 reply: {error}");
                            }
                        }
                        Err(reason) => eprintln!("viu: OSC 52 read refused: {reason:?}"),
                    },
                }
            } else if sequence == crate::terminal::WRITE_ANSWER
                && let Err(reason) = result
            {
                self.platform_results
                    .push_back(json!({"kind":"copy","reason":format!("{reason:?}")}));
            }
        }
        while let Some(result) = self.platform_results.front() {
            if self
                .runtime
                .notify("viu.platform.completed".into(), result.clone())
                .is_err()
            {
                break;
            }
            self.platform_results.pop_front();
        }
        for token in self.calls.cancelled() {
            let seqs = self
                .pending
                .iter()
                .filter_map(|(seq, t)| (t == &token).then_some(*seq))
                .collect::<Vec<_>>();
            for seq in seqs {
                let _ = self.runtime.forget_reply(seq);
                self.pending.remove(&seq);
                self.retained.remove(&seq);
            }
            let _ = self
                .runtime
                .notify("viu.call.cancelled".into(), json!({"token":token}));
        }
        self.http_streams
            .deliver(self.runtime.generation(), |body| {
                self.runtime.notify("viu.http.stream".into(), body).is_ok()
            });
        let (due, deadline) = self.timers.poll();
        self.timer_results.extend(due);
        if let Some(at) = deadline {
            ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
        }
        while let Some(body) = self.timer_results.front() {
            if self
                .runtime
                .notify("viu.timer".into(), body.clone())
                .is_err()
            {
                ctx.request_repaint();
                break;
            }
            self.timer_results.pop_front();
        }

        self.deferred.retain(|_, token| self.calls.contains(token));
        while let Ok(request) = self.local_ui.requests.try_recv() {
            let mut error_code = "ARGUMENT";
            let answer = match request.command.as_str() {
                // This match services only the in-process LocalUi channel,
                // never external Bus requests. The query cannot mutate input.
                "native.pointer.presses" => Ok(json!(self.native_pointer_presses)),
                "native.defer" => request.args["id"]
                    .as_u64()
                    .ok_or("request id must be an integer".into())
                    .and_then(|id| {
                        let reply = self.pending.remove(&id).ok_or("request is not pending")?;
                        self.calls.hold(&reply);
                        if let Some(flag) = self.retained.get(&id) {
                            flag.store(true, std::sync::atomic::Ordering::Release);
                        }
                        self.deferred.insert(id, reply);
                        Ok(json!({"deferred":id}))
                    }),
                "native.reply" => request.args["id"]
                    .as_u64()
                    .zip(request.args["rc"].as_u64().filter(|rc| *rc <= 255))
                    .ok_or("request id and byte rc required".into())
                    .and_then(|(id, rc)| {
                        let value = match request.args.get("value_json") {
                            Some(Value::String(text)) if text.len() <= 16 * 1024 * 1024 => {
                                serde_json::from_str(text).map_err(|e| e.to_string())?
                            }
                            Some(_) => return Err("value_json must be bounded JSON text".into()),
                            None => request.args["value"].clone(),
                        };
                        let reply = self.deferred.remove(&id).ok_or("request is not deferred")?;
                        if !self.calls.finish(&reply, rc as u8, value, false) {
                            return Err("request was cancelled".to_owned());
                        }
                        Ok(json!({"replied":id}))
                    }),
                "native.executed" => self.facilities.record(&request.args),
                "native.saved" => self
                    .saved
                    .as_mut()
                    .ok_or("saved state is not enabled".into())
                    .map(|saved| {
                        saved.apply(&request.args);
                        saved.tick(ctx, &self.app, false);
                        saved.store.describe()
                    }),
                "native.bindings" => crate::shortcuts::resolve(&request.args),
                "native.theme.file" => Ok(crate::native_theme::describe(&toolkit::Theme::load())),
                "native.copy" => match request.args["text"]
                    .as_str()
                    .filter(|s| s.len() <= 1_048_576)
                {
                    Some(text) => {
                        ctx.copy_text(text.into());
                        Ok(json!({"copied":true}))
                    }
                    None => Err("text must be bounded text".into()),
                },
                "native.focus" => request.args["id"]
                    .as_str()
                    .ok_or("id required".into())
                    .and_then(|id| self.view.request_focus(id))
                    .map(|_| json!({"focused":true})),
                "native.theme" => crate::native_theme::choice(&request.args).and_then(|choice| {
                    let theme = self.checked_theme_choice(&choice).map_err(|error| {
                        error_code = error.code();
                        error.to_string()
                    })?;
                    crate::appearance::install_theme(ctx, &theme).inspect_err(|message| {
                        error_code = crate::native_theme::Failure::Adapter(message.clone()).code();
                    })?;
                    self.native_choice = request.args.clone();
                    Ok(crate::native_theme::describe(&theme))
                }),
                _ => Err("unknown native operation".into()),
            };
            let _ = request.reply.send(match answer {
                Ok(body) => (0, body),
                Err(message) => (10, json!({"error_code":error_code,"message":message})),
            });
        }
        for (_, image) in self.clipboard.drain() {
            if let Some(reply) = self.clipboard_reply.take() {
                let result = if let Some(image) = image {
                    ctx.copy_image(image);
                    (
                        0,
                        json!({"submitted":true,"endpoint":"native clipboard submission; readback is separate"}),
                    )
                } else {
                    (10, json!({"error":"image decode refused"}))
                };
                let _ = reply.send(result);
            }
        }
        for done in self.jobs.poll() {
            self.job_results.push_back(
                json!({"tag":done.tag,"rc":done.rc,"body":done.body,"elapsed_us":done.elapsed_us}),
            );
        }
        while let Some(body) = self.job_results.front() {
            if self
                .runtime
                .notify("viu.job.completed".into(), body.clone())
                .is_err()
            {
                break;
            }
            self.job_results.pop_front();
            #[cfg(feature = "test-support")]
            if let Some(probe) = &mut self.discovery_probe {
                probe.steps += 1;
            }
        }
        if self
            .bus
            .close_requested
            .load(std::sync::atomic::Ordering::Acquire)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // Bound retained receipts to the evaluator mailbox width. Leave
        // further completions in its existing result queue under pressure.
        while self.model_receipts.len() < self.runtime.capacity() {
            let Some(done) = self.runtime.try_completion() else {
                break;
            };
            #[cfg(feature = "test-support")]
            let _retire_probe = self
                .discovery_probe
                .as_ref()
                .map(|_| test_support::PhaseProbe::new(format!("retire {}", done.command)));
            #[cfg(feature = "test-support")]
            if let Some(probe) = &mut self.discovery_probe {
                probe.callbacks.push(done.elapsed.as_micros() as u64);
                if matches!(done.command.as_str(), "viu.tick" | "viu.model.applied") {
                    if let Some(patch) = &done.model_patch {
                        probe
                            .tick_model_bytes
                            .push(serde_json::to_vec(patch).expect("patch JSON").len() as u64);
                    }
                    if let Some(model) = &done.model {
                        probe
                            .tick_model_bytes
                            .push(serde_json::to_vec(model).expect("tick model JSON").len() as u64);
                    }
                }
                for line in done
                    .stdout
                    .lines()
                    .filter(|l| l.starts_with("WORKSHOP_BUILD "))
                {
                    eprintln!("WORKSHOP_BUILD_CALLBACK {} {}", done.command, line);
                }
                probe
                    .by_command
                    .entry(done.command.clone())
                    .or_default()
                    .push(done.elapsed.as_micros() as u64);
                probe.discovery_steps +=
                    done.stdout.matches("WORKSHOP_DISCOVERY_STEP").count() as u64;
                probe
                    .callback_cpu
                    .entry(done.command.clone())
                    .or_default()
                    .push(done.cpu_elapsed.as_micros() as u64);
                if done.command == "workshop.info" && done.reply.as_ref().is_some_and(|r| r.rc == 0)
                {
                    for line in done.stdout.lines() {
                        if let Some(text) = line.strip_prefix("WORKSHOP_HELPER ") {
                            let value: Value =
                                serde_json::from_str(text).expect("helper probe JSON");
                            let name = value["name"].as_str().unwrap().to_owned();
                            probe
                                .helper_cpu
                                .entry(name.clone())
                                .or_default()
                                .push(value["cpu_us"].as_f64().unwrap().round() as u64);
                            probe
                                .helper_wall
                                .entry(name)
                                .or_default()
                                .push(value["wall_us"].as_f64().unwrap().round() as u64);
                        }
                    }
                }
            }
            if let Some((code, message)) = self.ui_state.take_exit() {
                if !message.is_empty() {
                    eprintln!("{}: {message}", self.app);
                }
                std::process::exit(i32::from(code));
            }
            if self.forward_output {
                use std::io::Write;
                print!("{}", done.stdout);
                let _ = std::io::stdout().flush();
                eprint!("{}", done.stderr);
            }
            self.measurements
                .model(done.elapsed.as_micros().min(u64::MAX as u128) as u64);
            self.inflight.remove(&done.sequence);
            self.ui_inflight.remove(&done.sequence);
            if !self.runtime.accepts(&done) {
                continue;
            }
            self.rest_or_resume(&done);
            if !done.stderr.is_empty() {
                tracing::warn!(callback = done.sequence, message = %done.stderr, "Mix callback diagnostic");
            }
            if !done.stdout.is_empty() {
                tracing::info!(callback = done.sequence, message = %done.stdout, "Mix callback output");
            }
            if let Some(error) = done.error.as_ref() {
                eprintln!("viu callback {}: {error}", done.sequence);
                // A refusal only repeats why the behaviour stopped: keep the
                // first error for the window and for `NOT_READY`.
                if !done.refused || self.error.is_empty() {
                    self.error = error.clone();
                }
            } else if done.model.is_some() || done.model_patch.is_some() {
                self.error.clear();
            }
            #[cfg(feature = "test-support")]
            if let Some(audit) = &mut self.publication_audit {
                for (command, body) in &done.publications {
                    audit
                        .observe(command, body, &self.model)
                        .unwrap_or_else(|error| panic!("{error}"));
                }
            }
            if let Some(patch) = done.model_patch.as_ref() {
                #[cfg(feature = "test-support")]
                let patch_started = test_support::thread_cpu();
                #[cfg(feature = "test-support")]
                let refuse = self
                    .publication_audit
                    .as_mut()
                    .is_some_and(|audit| std::mem::take(&mut audit.refuse_next));
                #[cfg(not(feature = "test-support"))]
                let refuse = false;
                let result = if refuse {
                    Err("injected publication refusal".into())
                } else {
                    self.apply_incremental(patch, ctx)
                };
                #[cfg(feature = "test-support")]
                if let Some(probe) = self.discovery_probe.as_mut() {
                    probe.patch_apply_cpu.push(
                        test_support::thread_cpu()
                            .saturating_sub(patch_started)
                            .as_micros() as u64,
                    );
                    probe.retained_model_bytes.push(self.model_bytes as u64);
                }
                #[cfg(feature = "test-support")]
                if result.is_ok()
                    && self
                        .discovery_probe
                        .as_ref()
                        .is_some_and(|p| p.verify_incremental)
                {
                    let model = self.projection(&self.model, ctx);
                    let full = if self.framed {
                        crate::gold_frame::mount(&self.active_scene, model)
                    } else {
                        SceneView::with_model(&self.active_scene, model)
                    }
                    .expect("full publication oracle");
                    assert!(
                        self.view.publication_equivalent(&full),
                        "incremental publication differs from full rendered state"
                    );
                }
                self.publication_result(done.generation, patch.revision, result);
            } else if done.error.is_some()
                && let Some(revision) = done.model_revision
            {
                self.publication_result(done.generation, revision, Err(self.error.clone()));
            }
            if self.error.is_empty()
                && let Some(model) = done.model
            {
                let revision_error = done
                    .model_revision
                    .and_then(|revision| {
                        self.model_revision_floor.filter(|(generation, old)| {
                            *generation == done.generation && revision <= *old
                        })
                    })
                    .is_some();
                if revision_error {
                    self.publication_result(
                        done.generation,
                        done.model_revision.unwrap(),
                        Err("full publication revision must advance".into()),
                    );
                } else {
                    if self.no_window {
                        self.ready = true;
                        self.model = model;
                        self.model_bytes = if done.model_revision.is_some() {
                            crate::model_patch::model_bytes(&self.model)
                        } else {
                            0
                        };
                        if let Some(revision) = done.model_revision {
                            self.publication_result(done.generation, revision, Ok(()));
                        } else {
                            self.model_revision = None;
                            self.model_refused = None;
                        }
                    } else {
                        self.session_dirty |= self.model["theme_choice"] != model["theme_choice"];
                        let projected = self.projection(&model, ctx);
                        let source = model["presentation"]["scene"]
                            .as_str()
                            .or_else(|| model["native_root"]["scene"].as_str())
                            .unwrap_or(&self.scene_source)
                            .to_owned();
                        let appearance = if self.framed && !model["appearance"].is_object() {
                            Err("design context must be an object".to_owned())
                        } else if self.framed
                            && self.session_appearance.is_none()
                            && (!self.loaded || self.model["appearance"] != model["appearance"])
                        {
                            crate::appearance::resolve(&model["appearance"]).map(Some)
                        } else {
                            Ok(None)
                        };
                        let mut refused_design = false;
                        let result = appearance.as_ref().map_err(Clone::clone).and_then(|_| {
                            crate::appearance::theme_choice(&model["theme_choice"])?;
                            if self.model["theme_choice"] != model["theme_choice"] {
                                let empty = json!({});
                                let choice = if model["theme_choice"].is_null() {
                                    &empty
                                } else {
                                    &model["theme_choice"]
                                };
                                self.checked_theme_choice(&crate::native_theme::choice(choice)?)
                                    .map_err(|error| {
                                        refused_design = matches!(
                                            error,
                                            crate::native_theme::Failure::Design { .. }
                                        );
                                        error.to_string()
                                    })?;
                            }
                            validate_overlays(&projected)?;
                            if model["native_root"].is_object() {
                                self.windows.validate(
                                    &json!({"native_windows":[model["native_root"].clone()]}),
                                )?;
                            }
                            self.windows.validate(&model)?;
                            if self.loaded && self.active_scene == source {
                                #[cfg(feature = "test-support")]
                                let _apply_probe = self.discovery_probe.as_ref().map(|_| {
                                    test_support::PhaseProbe::new(format!(
                                        "scene.apply {}",
                                        done.command
                                    ))
                                });
                                #[cfg(feature = "test-support")]
                                if self
                                    .discovery_probe
                                    .as_ref()
                                    .is_some_and(|p| p.profile_scene)
                                    && done.command == "viu.tick"
                                {
                                    eprintln!("WORKSHOP_DOCUMENT bytes={}", source.len());
                                    crate::view::profile_apply(true);
                                }
                                let result = self.view.apply_model(projected);
                                #[cfg(feature = "test-support")]
                                crate::view::profile_apply(false);
                                result
                            } else {
                                (if self.framed {
                                    crate::gold_frame::mount(&source, projected)
                                } else {
                                    SceneView::with_model(&source, projected)
                                })
                                .and_then(|mut view| {
                                    view.bind_fonts(ctx)?;
                                    self.view = view;
                                    self.view.set_documents(self.documents.clone());
                                    self.view.set_rasters(self.rasters.clone());
                                    self.view.set_terminals(self.terminals.clone());
                                    self.view.set_videos(self.videos.clone());
                                    self.view.set_native_menus(self.native_drive);
                                    self.loaded = true;
                                    self.active_scene = source;
                                    Ok(())
                                })
                            }
                        });
                        match result {
                            Ok(()) => {
                                if self.model["theme_choice"] != model["theme_choice"] {
                                    self.session_dirty = true;
                                }
                                if let Some(style) = appearance.expect("validated appearance") {
                                    crate::appearance::install_style(
                                        ctx,
                                        &model["appearance"],
                                        style,
                                    );
                                }
                                self.ready = true;
                                self.windows.sync(
                                    ctx,
                                    &self.app,
                                    &model,
                                    &self.documents,
                                    self.native_drive,
                                );
                                if let Some(root) =
                                    model.get("native_root").filter(|v| v.is_object())
                                {
                                    let key = root["key"].as_str().unwrap();
                                    toolkit::drive::register_viewport(
                                        ctx,
                                        egui::ViewportId::ROOT,
                                        key,
                                        egui::ViewportId::ROOT,
                                    );
                                    let title = root["title"].as_str().unwrap();
                                    if self.title != title {
                                        self.title = title.into();
                                        ctx.send_viewport_cmd(egui::ViewportCommand::Title(
                                            title.into(),
                                        ));
                                        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(
                                            egui::vec2(
                                                root["size"][0].as_f64().unwrap() as f32,
                                                root["size"][1].as_f64().unwrap() as f32,
                                            ),
                                        ));
                                    }
                                    self.model = self.projection(&model, ctx);
                                } else {
                                    self.model = model;
                                }
                                self.model_bytes = if done.model_revision.is_some() {
                                    crate::model_patch::model_bytes(&self.model)
                                } else {
                                    0
                                };
                                if let Some(revision) = done.model_revision {
                                    self.publication_result(done.generation, revision, Ok(()));
                                } else {
                                    self.model_revision = None;
                                    self.model_refused = None;
                                }
                                ctx.request_repaint();
                                if let Some(saved) = &mut self.saved
                                    && saved.announced
                                {
                                    saved.apply(&self.model);
                                }
                            }
                            Err(e) => {
                                if let Some(revision) = done.model_revision {
                                    self.publication_result(
                                        done.generation,
                                        revision,
                                        Err(e.clone()),
                                    );
                                    if refused_design {
                                        self.error = e;
                                    }
                                } else {
                                    self.error = e;
                                }
                            }
                        }
                    }
                }
            }
            self.windows.completed(done.sequence);
            for (seq, answer) in done.answers {
                if let Some(token) = self.pending.remove(&seq) {
                    self.calls.finish(&token, answer.rc, answer.body, false);
                    self.retained.remove(&seq);
                }
            }
            for answer in done.deferred_answers {
                if let Some((generation, _, reply, _)) = self.deferred_replies.remove(&answer.token)
                {
                    if generation == done.generation {
                        self.calls
                            .finish(&reply, answer.reply.rc, answer.reply.body, false);
                    } else {
                        self.calls.finish(&reply,10,json!({"error_code":"STALE_GENERATION","message":"deferred request owner changed"}),false);
                    }
                }
            }
            if done.deferred && self.error.is_empty() {
                if let Some(flag) = self.retained.get(&done.sequence) {
                    flag.store(true, std::sync::atomic::Ordering::Release);
                }
                continue;
            }
            self.retained.remove(&done.sequence);
            if !self.error.is_empty()
                && let Some(token) = self.deferred.remove(&done.sequence)
            {
                let error = done.error.as_ref().unwrap_or(&self.error);
                self.calls.finish(&token, 10, json!({"error":error}), false);
            }

            if let Some(reply) = self.pending.remove(&done.sequence) {
                if self.error.is_empty()
                    && let Some(token) = done.deferred_token
                {
                    if self.deferred_replies.len() >= 32
                        || self.deferred_replies.contains_key(&token)
                    {
                        self.calls.finish(&reply,10,json!({"error_code":"BUSY","message":"deferred request budget or token collision"}),false);
                    } else {
                        self.deferred_replies.insert(
                            token,
                            (
                                done.generation,
                                Instant::now() + Duration::from_secs(90),
                                reply,
                                self.read_only.contains(&done.command),
                            ),
                        );
                    }
                    continue;
                }
                let answer = if !self.error.is_empty() {
                    (
                        10,
                        json!({"error":done.error.as_ref().unwrap_or(&self.error)}),
                    )
                } else if let Some(r) = done.reply {
                    (r.rc, r.body)
                } else {
                    (0, self.state())
                };
                let mut body = self
                    .close_replies
                    .remove(&reply)
                    .filter(|_| answer.0 == 0)
                    .unwrap_or(answer.1);
                if done.command == format!("{}.info", self.service) && body.is_object() {
                    body["design_validation"] = self.design_info();
                }
                self.calls.complete(&reply, answer.0, body);
            }
            if !done.behaviour_available {
                self.retained.clear();
                for (_, reply) in std::mem::take(&mut self.pending) {
                    self.calls
                        .finish(&reply, 20, json!({"error_code":"OWNER_CLOSED"}), false);
                }
            }
        }
        let expired: Vec<_> = self
            .deferred_replies
            .iter()
            .filter(|(_, (_, at, _, _))| *at <= Instant::now())
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            if let Some((_, _, reply, reads)) = self.deferred_replies.remove(&key) {
                self.calls.finish(
                    &reply,
                    20,
                    crate::native_bus::timeout_body("TIMEOUT", true, reads),
                    false,
                );
            }
        }
        if let Some(deadline) = self
            .deferred_replies
            .values()
            .map(|(_, at, _, _)| *at)
            .min()
        {
            ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
        }
        if let Some(saved) = &mut self.saved {
            if self.ready && !saved.announced {
                saved.store.widgets.install(ctx);
                saved.store.install_windows(ctx, &self.app);
                if self
                    .runtime
                    .notify("viu.saved.loaded".into(), saved.notice())
                    .is_ok()
                {
                    saved.announced = true;
                }
            }
            if saved.announced {
                saved.restore(self.bus.client());
                if self.model["window_close"] == true {
                    saved.capture_exit(self.bus.client());
                }
                saved.tick(ctx, &self.app, self.model["window_close"] == true);
            }
        }
        for _ in self.held_requests.len()..32 {
            match self.bus.requests.try_recv() {
                Ok(r) => self.held_requests.push_back(r),
                Err(_) => break,
            }
        }
        while !self.held_requests.is_empty() {
            if !self.runtime.has_capacity() {
                break;
            }
            // Planned drive input fixes its target before later passes press
            // it. No caller may change (or read) state across that fence.
            if toolkit::drive::pending(ctx) || !self.drive_answers.is_empty() {
                break;
            }
            let undrawn = self.ready && !self.headless && !self.view.current_revision_drawn();
            let queued_click =
                self.queued_click() && (!self.inflight.is_empty() || !self.drive_geometry_stable);
            let mut earlier_held = false;
            let position = self.held_requests.iter().position(|request| {
                let command = request
                    .command
                    .strip_prefix(&format!("{}.", self.app))
                    .or_else(|| request.command.strip_prefix("viu."))
                    .unwrap_or(&request.command);
                let geometry = (toolkit::drive::COMMANDS.contains(&command)
                    && command != "ui.stats")
                    || request.command == "viu.state"
                    || request.command.starts_with("viu.ui.")
                    || command == "capture";
                let bypass = self.read_only.contains(&request.command) && !geometry;
                #[cfg(feature = "test-support")]
                let bypass = bypass && !self.legacy_draw_barrier;
                // An earlier callback may still publish a new revision. Do
                // not snapshot geometry between its admission and completion.
                let admitted = bypass
                    || (!undrawn
                        && !queued_click
                        && !earlier_held
                        && (!geometry || self.inflight.is_empty()));
                earlier_held = true;
                admitted
            });
            let Some(position) = position else {
                ctx.request_repaint();
                break;
            };
            let request = self.held_requests.remove(position).unwrap();
            self.request(request, ctx);
        }
        let mut taken = 0;
        while taken < crate::notice_queue::PER_FRAME {
            if !self.runtime.has_capacity() {
                break;
            }
            taken += 1;
            match self.bus.notices.try_recv() {
                Some(n) => {
                    self.facilities.notice(&n);
                    if self.drive.is_some() && n.command == "bus.connected" {
                        toolkit::drive::set_service(ctx, Some(&self.service));
                    }
                    if self.drive.is_some() && n.command == "bus.disconnected" {
                        toolkit::drive::set_service(ctx, None);
                    }
                    if let Some(session) = &mut self.session {
                        session.notice(&n);
                    }
                    let (command, args) = match &self.notice_command {
                        Some(command) => {
                            (command.clone(), json!({"command":n.command,"args":n.args}))
                        }
                        None => (n.command, n.args),
                    };
                    if self
                        .runtime
                        .notify_delivery(command, args, n.headers, n.generation)
                        .is_err()
                    {
                        // There was room, and nobody else sends: the worker
                        // has ended, and no handler is left to be told.
                        self.bus.notices.lost(1);
                        break;
                    }
                }
                None => break,
            }
        }
        // The rest in the next frame. A busy worker wakes us when it has
        // finished something; until then there is nothing to draw for.
        if taken == crate::notice_queue::PER_FRAME
            && self.runtime.has_capacity()
            && !self.bus.notices.is_empty()
        {
            ctx.request_repaint();
        }
        if let Some(projected) = self
            .output
            .as_ref()
            .and_then(|output| self.model["surfaces"].get(output))
            .or_else(|| self.output.as_ref().map(|_| &self.model))
        {
            if self.ready && !self.loaded {
                match SceneView::with_model(&self.scene_source, projected.clone()).and_then(
                    |mut view| {
                        view.bind_fonts(ctx)?;
                        Ok(view)
                    },
                ) {
                    Ok(view) => {
                        self.view = view;
                        self.view.set_rasters(self.rasters.clone());
                        self.view.set_videos(self.videos.clone());
                        self.loaded = true;
                    }
                    Err(e) => self.error = e,
                }
            } else if self.loaded
                && self.view.model() != projected
                && let Err(e) = self.view.apply_model(projected.clone())
            {
                self.error = e;
            }
        }
        if self.ready
            && let Some(session) = &mut self.session
        {
            let refresh_key = self.model.get("theme_refresh_key");
            let key_changed = refresh_key.is_some_and(|key| key != &self.session_key);
            let polled = session.poll();
            let session_changed = polled.is_some();
            if let Some(snapshot) = polled
                .or_else(|| (self.session_dirty || key_changed).then(|| session.snapshot.clone()))
            {
                let appearance = snapshot["appearance"].clone();
                let mut authored = snapshot.clone();
                if self.model["theme_values"].is_object() {
                    authored["state"]["values"] = self.model["theme_values"].clone();
                    authored["state"]["lost"] = Value::Bool(false);
                }
                let installed = if refresh_key.is_none() || key_changed || session_changed {
                    crate::appearance::checked_session_choice(
                        ctx,
                        &authored,
                        &self.app,
                        &self.file_theme,
                        &self.last_ui,
                        &self.model["theme_choice"],
                    )
                } else {
                    Ok(self.last_ui.clone())
                };
                match installed {
                    Ok(common_ui) => {
                        self.session_key = refresh_key.cloned().unwrap_or(Value::Null);
                        use settings::view::View;
                        if snapshot["state"]["lost"] != true
                            && let Ok(values) = serde_json::from_value::<settings::registry::Values>(
                                snapshot["state"]["values"].clone(),
                            )
                        {
                            let keymap = settings::view::Keymaps::of(&values).app(&self.app);
                            let _ = self
                                .runtime
                                .notify("viu.keymap.changed".into(), json!(keymap));
                        }
                        self.last_ui = common_ui;
                        self.session_dirty = false;
                        // A local choice can come before the first settings.
                        // Its theme is applied, but there is no session to
                        // tell the application about yet: the notices carry
                        // the snapshot, never the model's own theme_values.
                        let delivered = snapshot["state"]["values"].is_object();
                        if delivered {
                            self.session_update =
                                Some(crate::appearance::session_update(ctx, &snapshot));
                            self.session_notice = Some(snapshot.clone());
                            self.session_appearance = Some(appearance);
                        }
                        let mut window =
                            if snapshot["state"]["lost"] == true && self.retain_window_on_loss {
                                self.session_window
                                    .clone()
                                    .unwrap_or_else(|| self.model["window_settings"].clone())
                            } else {
                                snapshot["state"]["values"].clone()
                            };
                        for (axis, key) in [
                            ("decorations", "window.decorations"),
                            ("caption_side", "window.caption_side"),
                        ] {
                            if self.model["theme_choice"][axis].is_string() {
                                window[key] = self.model["theme_choice"][axis].clone();
                            }
                        }
                        if delivered {
                            self.session_window = Some(window);
                        }
                        if (refresh_key.is_none() || key_changed)
                            && !self.model["theme_choice"].is_object()
                            && self
                                .native_choice
                                .as_object()
                                .is_some_and(|c| !c.is_empty())
                            && let Ok(choice) = crate::native_theme::choice(&self.native_choice)
                            && let Ok((base, _)) = crate::appearance::session_base(
                                &snapshot,
                                &self.app,
                                &self.file_theme,
                                &self.last_ui,
                            )
                            && let Ok(theme) = base.with_choice(&choice)
                        {
                            let _ = crate::appearance::install_theme(ctx, &theme);
                        }
                        if refresh_key.is_none() || key_changed {
                            // Followers need the effective theme even when
                            // no local override is selected (for example,
                            // to switch the light/dark toolbar glyph).
                            let _ = self.runtime.notify(
                                "viu.theme.changed".into(),
                                crate::native_theme::describe(&crate::appearance::session_theme(
                                    ctx,
                                )),
                            );
                        }
                    }
                    Err(error) => match &error {
                        crate::native_theme::Failure::Design { digest, message } => {
                            self.design_validation.refused(digest, message)
                        }
                        _ => self.error = error.to_string(),
                    },
                }
            }
            if let Some(at) = session.deadline() {
                ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
            }
        }
        if let Some(snapshot) = &self.session_notice {
            if self
                .runtime
                .notify("viu.session.changed".into(), snapshot.clone())
                .is_ok()
            {
                self.session_notice = None;
            } else {
                ctx.request_repaint();
            }
        }
        if let Some(update) = &self.session_update {
            if self
                .runtime
                .notify("viu.session".into(), update.clone())
                .is_ok()
            {
                self.session_update = None;
            } else {
                ctx.request_repaint();
            }
        }
        // Full publications and patches already update the ordinary root
        // together with its model. Between publications only the host fields
        // can change. Avoid cloning the entire scene on each PTY wake.
        if self.ready
            && self.framed
            && (!self.loaded
                || self.output.is_some()
                || self.model["native_root"].is_object()
                || !self.host_fields_current(ctx))
        {
            let projected = self.projection(&self.model, ctx);
            if self.view.model() != &projected {
                if let Err(error) = self.view.apply_model(projected) {
                    self.error = error;
                } else {
                    ctx.request_repaint();
                }
            }
        }
        self.settle(ctx);
        // Toolkit steps are injected by an egui plugin inside run_ui, after
        // eframe chooses the pass. Hidden windows also need to cross the
        // geometry barrier before admitting a queued input request.
        if (!self.held_requests.is_empty()
            || toolkit::drive::pending(ctx)
            || (!self.view.current_revision_drawn()
                && (self.input_reply.is_some() || !self.drive_answers.is_empty())))
            && ctx.input(|i| i.viewport().visible() == Some(false))
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            ctx.request_repaint();
        }
    }
    fn settle(&mut self, ctx: &egui::Context) {
        if let Some(error) = self.view.take_focus_error() {
            self.error = error;
        }
        if self.inflight.is_empty()
            && self.ui_inflight.is_empty()
            && self.view.current_revision_drawn()
        {
            self.facilities.settle_answers();
        }
        if !self.input_awaiting_ui
            && self.input.now.is_empty()
            && self.input.later.is_empty()
            && self.inflight.is_empty()
            && self.view.current_revision_drawn()
        {
            if let Some(reply) = self.input_reply.take() {
                let _ = reply.send((if self.error.is_empty() { 0 } else { 10 }, self.state()));
            }
        } else if !self.input.now.is_empty() || !self.input.later.is_empty() {
            ctx.request_repaint();
        }
        if let Some((_, result)) = self.capture.poll(ctx)
            && let Some(reply) = self.capture_reply.take()
        {
            let _ = reply.send(match result {
                Ok(v) => (0, v),
                Err(e) => (10, json!({"error":e})),
            });
        }
        let hidden = toolkit::decorations::window_hidden(ctx);
        self.videos.set_window_hidden(ctx, hidden);
        if hidden {
            for event in self.videos.drain_hidden_events() {
                self.dispatch(event.command, event.body, BTreeMap::new(), None);
            }
        }
        // Someone looks at the window again: its state is as old as the rest.
        // Counted, because no pass ran while it was being hidden.
        let times_shown = toolkit::decorations::times_shown(ctx);
        let shown = !hidden && self.tick_shown != times_shown;
        if shown {
            self.tick_rests = false;
        }
        if let Some(tick) = self.tick.filter(|_| !self.tick_rests) {
            if self.ready && (shown || Instant::now() >= self.next_tick) && self.inflight.is_empty()
            {
                self.tick_shown = times_shown;
                self.dispatch(
                    "viu.tick".into(),
                    json!({ "hidden": hidden }),
                    BTreeMap::new(),
                    None,
                );
                self.next_tick = Instant::now() + tick;
            }
            let wait = self.next_tick.saturating_duration_since(Instant::now());
            ctx.request_repaint_after(if wait.is_zero() { tick } else { wait });
        }
    }
    /// A tick that answers `{"rest": true}` has nothing left to wait for, so
    /// the ticks stop, and with them the redraws. Whatever finishes next (a
    /// topic, a job, a timer, input) may have given the application work, so
    /// they start again. Events queue behind a running tick: none is missed.
    /// `next_tick` stays, so after a rest the first tick is due at once, and
    /// ticks never come faster than their period, except the one for a window
    /// that is shown again.
    fn rest_or_resume(&mut self, done: &crate::runtime::Completion) {
        self.tick_rests = done.command == "viu.tick"
            && done.error.is_none()
            && done
                .reply
                .as_ref()
                .is_some_and(|r| r.rc == 0 && r.body["rest"] == true);
    }
    /// When the next tick is due; `None` without ticks or while they rest.
    fn tick_due(&self) -> Option<Instant> {
        (self.tick.is_some() && !self.tick_rests).then_some(self.next_tick)
    }
    fn native_shortcuts(&mut self, ctx: &egui::Context, list_focused: bool) {
        if toolkit::menu::is_open(ctx)
            || toolkit::titlebar::window_menu_open(ctx, ctx.viewport_id())
        {
            return;
        }
        let (Some(bindings), Some(command)) = (
            self.model["shortcuts"].as_array(),
            self.model["on_shortcut"].as_str(),
        ) else {
            return;
        };
        let bindings = bindings.clone();
        let command = command.to_owned();
        let editor_focus = ctx
            .data(|d| d.get_temp::<bool>(egui::Id::unique("viu-editor-focused")))
            .unwrap_or(false);
        let focused = ctx.data(|d| d.get_temp::<String>(egui::Id::unique("viu-focused-widget")));
        let blocked = !editor_focus
            && !list_focused
            && (self.view.text_input_active() || ctx.memory(|m| m.focused().is_some()));
        for binding in bindings {
            if blocked
                && !binding["text_scopes"].as_array().is_some_and(|scopes| {
                    focused
                        .as_deref()
                        .is_some_and(|id| scopes.iter().any(|v| v == id))
                })
            {
                continue;
            }
            if binding["enabled"] == false {
                continue;
            }
            if let (Some(chord), Some(id)) = (
                binding["chord"]
                    .as_str()
                    .and_then(toolkit::keymap::parse_chord),
                binding["id"].as_str(),
            ) {
                use egui::Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, End, Home, Tab};
                let key = chord.logical_key;
                let arrow = matches!(key, ArrowDown | ArrowLeft | ArrowRight | ArrowUp);
                let (taken, run) = ctx.input_mut(|input| {
                    let run = crate::shortcuts::runs(&binding, input, &chord);
                    let taken = if arrow || matches!(key, Home | End | Tab) {
                        // Preserve Shift+Tab traversal and Shift+navigation ranges.
                        let before = input.events.len();
                        input.events.retain(|event| {
                            !matches!(event, egui::Event::Key {
                                key: pressed, modifiers, pressed: true, ..
                            } if *pressed == key && modifiers.matches_exact(chord.modifiers))
                        });
                        input.events.len() != before
                    } else {
                        input.consume_shortcut(&chord)
                    };
                    (taken, run)
                });
                if taken {
                    // Egui recorded a pending focus move before the frame began.
                    if list_focused && (arrow || key == Tab) {
                        ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
                    }
                    if run {
                        self.dispatch(command.clone(), json!({"id":id}), BTreeMap::new(), None);
                    }
                }
            }
        }
    }

    fn frame(&mut self, ui: &mut egui::Ui) {
        links::install(ui.ctx(), &self.bus);
        // An app-owned modal may claim keys before native widgets consume them.
        // Keep normal editor/widget-first delivery when capture is disabled.
        let captured = (self.model["keyboard_capture"] == true).then(|| {
            let keyboard = self.model["keyboard_events"] == true;
            let text = self.model["text_events"] == true;
            let typing = self.view.text_input_active();
            crate::input::capture_scene_events(ui.ctx(), keyboard, text, typing)
        });
        let rect = ui.ctx().content_rect();
        let viewport = [rect.width(), rect.height(), ui.ctx().pixels_per_point()];
        if self.last_viewport != Some(viewport)
            && self
                .runtime
                .notify(
                    "viu.viewport.changed".into(),
                    json!({"width":viewport[0],"height":viewport[1],"scale":viewport[2]}),
                )
                .is_ok()
        {
            self.last_viewport = Some(viewport);
        }
        if self.ready {
            // Window choices overlay the session for framed apps regardless
            // of whether they expose the native drive API.
            if self.framed || self.native_drive {
                if self.model["local_theme"].is_object() {
                    if let Err(error) =
                        crate::appearance::local_choice(ui.ctx(), &self.model["local_theme"])
                    {
                        self.error = error;
                    }
                } else if let Some(mode) = self.model["local_mode"].as_str()
                    && let Err(error) = crate::appearance::local_mode(ui.ctx(), mode)
                {
                    self.error = error;
                }
            }
            if self.facilities.macros.is_none() {
                self.macro_ui.open = self.model["macros_open"] == true;
                let was_open = self.macro_ui.open;
                self.macro_ui.show(ui.ctx());
                if self.macro_ui.open != was_open {
                    self.dispatch("viu.macros.closed".into(), json!({}), BTreeMap::new(), None);
                }
            }

            if self.framed {
                ui.painter().rect_filled(
                    ui.max_rect(),
                    0.0,
                    crate::appearance::root_surface(ui.ctx(), ui.visuals()),
                );
                let settings = self.window_settings(&self.model);
                if let Some(title) = self.model["window_title"].as_str() {
                    crate::window_frame::set_title(ui.ctx(), title);
                }
                crate::rich::configure_menu(ui.ctx(), &settings, None);
                self.window_frame
                    .show_scene_frame(ui, &self.title, &settings);
                if let Some(outcome) = self.window_frame.changed_outcome()
                    && self
                        .runtime
                        .notify("viu.decorations.changed".into(), outcome)
                        .is_err()
                {
                    self.window_frame.rearm_outcome();
                    ui.ctx().request_repaint();
                }
                let slots = self
                    .window_frame
                    .geometry
                    .get("window.header")
                    .map(|rect| {
                        let key = if self.view.has_slot("window.header.content") {
                            "window.header.content"
                        } else {
                            "window.header"
                        };
                        let rect = self.window_frame.geometry.get(key).unwrap_or(rect);
                        BTreeMap::from([(key.into(), *rect)])
                    })
                    .unwrap_or_default();
                if let Err(e) = self.view.set_slots(slots) {
                    self.error = e;
                }
                self.window_frame.content_edges(ui);
            }
            let (overlays, overlay_errors) = live_overlays(ui.ctx(), &self.model);
            let notices = [links::notice(ui.ctx()), self.error.as_str()]
                .into_iter()
                .chain(overlay_errors.iter().map(String::as_str))
                .filter(|message| !message.is_empty())
                .collect::<Vec<_>>();
            error_line(ui, &notices.join("\n"));
            let error_shown = self.error.clone();
            let started = Instant::now();
            let mut input_headers = self.facilities.input_headers(ui.ctx());
            if self.input_reply.is_some() {
                input_headers.insert("viu_input".into(), "bus".into());
            }
            self.dispatching_ui = true;
            let list_focused =
                self.native_drive && crate::tree_table::begin_shortcut_frame(ui.ctx());
            if list_focused {
                self.native_shortcuts(ui.ctx(), true);
            }
            let parts = self.widget_requests.iter().any(|r| r.args["parts"] == true);
            if parts {
                self.view.request_widget_parts();
            } else if !self.widget_requests.is_empty() {
                self.view.request_widget_rectangles();
            }
            if !self.layout_queries.is_empty() {
                self.view.request_scene_layout();
            }
            // Generic authored presentation canvas: letterbox in the available
            // viewport, keeping scene coordinates independent of output scale.
            let canvas = self.model["presentation"]["size"].as_array().and_then(|s| {
                let w = s.first()?.as_f64()? as f32;
                let h = s.get(1)?.as_f64()? as f32;
                (w.is_finite()
                    && h.is_finite()
                    && w >= 1.0
                    && h >= 1.0
                    && w <= 8192.0
                    && h <= 8192.0)
                    .then_some(egui::vec2(w, h))
            });
            let events = if let Some(size) = canvas {
                let available = ui.available_rect_before_wrap();
                let scale = (available.width() / size.x).min(available.height() / size.y);
                let origin = available.center() - size * scale * 0.5;
                let layer =
                    egui::LayerId::new(ui.layer_id().order, ui.scope_id().with("presentation"));
                ui.ctx().set_sublayer(ui.layer_id(), layer);
                ui.ctx().set_transform_layer(
                    layer,
                    egui::emath::TSTransform {
                        scaling: scale,
                        translation: origin.to_vec2(),
                    },
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .layer_id(layer)
                        .max_rect(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    |ui| {
                        ui.set_clip_rect(egui::Rect::from_min_size(egui::Pos2::ZERO, size));
                        self.view.show(ui)
                    },
                )
                .inner
            } else {
                self.view.show(ui)
            };
            for event in events {
                self.dispatch(event.command, event.body, input_headers.clone(), None);
            }
            if self.model["presentation"]["clock"] == true && self.inflight.is_empty() {
                let time = ui.input(|i| i.time);
                self.dispatch(
                    "viu.presentation".into(),
                    json!({"time":time,"serial":self.model["presentation"]["serial"]}),
                    BTreeMap::new(),
                    None,
                );
                ui.ctx().request_repaint();
            }
            if !parts {
                self.answer_widget_requests();
            }
            self.measurements.view(started.elapsed().as_micros() as u64);
            if let Some(at) = self.input_at.take() {
                self.measurements.next(at.elapsed().as_micros() as u64);
            }
            self.overlays.begin_frame();
            for (command, widget) in overlays {
                for intent in self.overlays.widget(ui, &widget, &self.model) {
                    self.dispatch(
                        command.clone(),
                        widget.encode_intent(&intent, &self.model),
                        input_headers.clone(),
                        None,
                    );
                }
            }
            self.view.geometry.extend(self.overlays.geometry.clone());
            if crate::input::frame_app_focus(ui.ctx())
                || self.model["keyboard_events"] == true
                || self.model["text_events"] == true
            {
                let events = captured.unwrap_or_else(|| {
                    crate::input::scene_events(
                        ui.ctx(),
                        self.model["keyboard_events"] == true,
                        self.model["text_events"] == true,
                        self.view.text_input_active(),
                    )
                });
                let held = if self.model["keyboard_events"] == true
                    && self.model["keyboard_capture"] != true
                {
                    let typing = self.view.text_input_active();
                    ui.input(|i| {
                        crate::input::held_events(&i.events, &self.model["keyboard_repeat"], typing)
                    })
                } else {
                    Vec::new()
                };
                for (command, body) in events.into_iter().chain(held) {
                    self.dispatch(command.into(), body, BTreeMap::new(), None);
                }
            }
            if self.host_macro_popup
                && self.facilities.macros.is_some()
                && toolkit::macros::show_app(ui.ctx(), &self.app, self.model["macros_open"] == true)
            {
                self.dispatch(
                    "viu.macros.changed".into(),
                    json!({"open":false}),
                    BTreeMap::new(),
                    None,
                );
            }
            if native_focus(&mut self.view, &self.model, &mut self.focus_serial) {
                ui.ctx().request_repaint();
            }
            if self.native_drive {
                let reload = self.model["settings_reload"].as_u64().unwrap_or(0);
                if reload != self.settings_reload {
                    self.settings_reload = reload;
                    self.reload_file_theme();
                    if let Some(session) = &mut self.session {
                        session.hint("theme.changed", &json!({}));
                    }
                    ui.ctx().request_repaint();
                }
                if !list_focused {
                    self.native_shortcuts(ui.ctx(), false);
                }
            } else {
                if !toolkit::menu::is_open(ui.ctx()) {
                    for command in crate::shortcuts::pressed(ui.ctx(), &self.model["shortcuts"]) {
                        self.dispatch(
                        "viu.frame.intent".into(),
                        json!({"id":"shortcut","value":{"command":command,"origin":"shortcut"}}),
                        input_headers.clone(),
                        None,
                    );
                    }
                }
            }
            if self.framed {
                let reserved = self.view.allocated_region("gold-captions");
                self.window_frame.finish_captions(ui, reserved);
                if parts {
                    self.view.caption_parts(ui, &self.window_frame.geometry);
                }
                self.window_frame.edges(ui);
                self.view
                    .geometry
                    .extend(self.window_frame.geometry.clone());
                if self.window_frame.close_requested {
                    self.owner_close_pending = true;
                    ui.ctx().request_repaint();
                }
                if self.model["window_close"] == true
                    && self.wire_deliveries.is_empty()
                    && self.drive_replies.is_empty()
                {
                    self.facilities.finish(ui.ctx());
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            if parts {
                self.answer_widget_requests();
            }
            self.dispatching_ui = false;
            if self.error != error_shown {
                ui.ctx().request_repaint();
            }
            if let Some((scene, revision, geometry)) = self.view.take_scene_layout()
                && !ui.ctx().will_discard()
            {
                layout::Frame {
                    geometry,
                    scene,
                    revision,
                    viewport: ui.ctx().viewport_rect(),
                    zoom: ui.ctx().zoom_factor(),
                }
                .reply(
                    &self.bus,
                    &self.layout_app_id,
                    std::mem::take(&mut self.layout_queries),
                );
            }
        }
        self.bind_file_drag(ui.ctx());
        // Let pending edits reach the model first and leave room for the
        // ownership notification ahead of any subsequent edit or close.
        if let Some(paths) = crate::drag_paths::hand_off(
            ui,
            self.file_drag.as_ref(),
            self.runtime.generation(),
            self.inflight.is_empty() && self.runtime.has_capacity(),
        ) {
            self.dispatch(
                "viu.files.drag_started".into(),
                json!({"paths":paths}),
                Default::default(),
                None,
            );
        }
        self.windows.show(ui, &self.app);
        self.ui_state.set(
            ui.ctx().content_rect(),
            &self.view.geometry,
            self.measurements.snapshot(),
        );
        // A model's first layout can still use egui's previous grid sizes.
        // Resolve native input only after two matching control passes, so its
        // AccessKit target cannot move between resolution and the press pass.
        let unchanged = self.drive_geometry.as_ref() == Some(&self.view.geometry);
        self.drive_geometry_stable = self.drive_revision == Some(self.view.revision) && unchanged;
        self.drive_revision = Some(self.view.revision);
        if !unchanged {
            self.drive_geometry = Some(self.view.geometry.clone());
        }
        if self.queued_click() && !self.drive_geometry_stable {
            ui.ctx().request_repaint();
        }
        self.input_awaiting_ui = false;
        self.settle(ui.ctx());
        if !self.ready && self.framed && !self.error.is_empty() {
            ui.painter()
                .rect_filled(ui.max_rect(), 0.0, ui.visuals().panel_fill);
            let settings = self.window_settings(&self.model);
            self.window_frame.show(ui, &self.title, &settings);
            self.window_frame.content_edges(ui);
            let sizes = toolkit::chrome::Chrome::of(ui.ctx()).style;
            ui.add_space(sizes.space_xl as f32);
            // Clear of the resize strips at the window's edges, which would take
            // a press at the start of the text.
            egui::Frame::NONE
                .inner_margin(egui::Margin::same(sizes.space_lg.round() as i8))
                .show(ui, |ui| open_error(ui, &self.error));
            self.window_frame.edges(ui);
            if self.window_frame.close_requested {
                self.bus
                    .close_requested
                    .store(true, std::sync::atomic::Ordering::Release);
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else if !self.ready && !self.error.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.error);
        }
        if !self.design_validation.notice.is_empty() {
            egui::Area::new(egui::Id::unique("viu-design-notice"))
                .anchor(egui::Align2::CENTER_BOTTOM, [0., -12.])
                .order(egui::Order::Foreground)
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_max_width(620.);
                        ui.label(&self.design_validation.notice);
                        if ui.small_button("Dismiss").clicked() {
                            self.dismiss_design_notice();
                        }
                    });
                });
        }
        if self.ready && self.view.current_revision_drawn() {
            crate::design_validation::drain(ui.ctx(), &mut self.design_validation);
            self.design_validation.after_frame();
            // Attach readback to the shapes above, after consumed input and
            // the selected model/theme have crossed the paint boundary.
            if self.capture.waiting_for_paint()
                && self.input.now.is_empty()
                && self.input.later.is_empty()
                && self.inflight.is_empty()
            {
                self.capture.painted(ui.ctx(), json!({
                    "frame":ui.ctx().cumulative_frame_nr(),
                    "scene_revision":self.view.revision,
                    "model_revision":self.model_revision,
                    "theme":crate::native_theme::describe(&crate::appearance::session_theme(ui.ctx()))
                }));
            }
        }
    }

    fn reload_file_theme(&mut self) {
        let candidate = toolkit::Theme::load();
        self.accept_file_theme(candidate);
    }

    fn accept_file_theme(&mut self, candidate: toolkit::Theme) {
        self.design_validation.observe(&candidate);
        if candidate.load_error().is_none() {
            self.file_theme = candidate;
        }
    }
}

/// Why the application did not open, as text to select and a button that copies
/// all of it. A long reason scrolls, so the button stays in the window.
fn open_error(ui: &mut egui::Ui, message: &str) {
    ui.heading("Could not open application");
    if ui
        .add(toolkit::button::PushButton::secondary("Copy"))
        .clicked()
    {
        ui.ctx().copy_text(message.to_owned());
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.add(egui::Label::new(message).selectable(true).wrap());
        });
}

/// The application's own error, on a line of its own at the foot of the window.
///
/// Called before the page, which is then laid out in the room that is left, so
/// the line never lies over a status bar. At most three rows; the rest of a
/// longer message shows on hover.
pub(crate) fn error_line(ui: &mut egui::Ui, message: &str) {
    if message.is_empty() {
        // The panel below takes one automatic id. Take it here too, or the ids
        // of the page's widgets would shift when an error comes or goes, and a
        // field would lose the keyboard.
        ui.skip_ahead_auto_ids(1);
        return;
    }
    let sizes = toolkit::chrome::Chrome::of(ui.ctx()).style;
    let margin =
        egui::Margin::symmetric(sizes.space_md.round() as i8, sizes.space_snug.round() as i8);
    let mut job = egui::text::LayoutJob::simple(
        message.into(),
        egui::TextStyle::Body.resolve(ui.style()),
        ui.visuals().error_fg_color,
        (ui.available_width() - margin.sum().x).max(0.0),
    );
    job.wrap.max_rows = 3;
    let text = ui.painter().layout_job(job);
    egui::Panel::bottom("viu-app-error")
        .exact_size((text.size().y + margin.sum().y).ceil())
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .inner_margin(margin)
                .fill(crate::appearance::root_surface(ui.ctx(), ui.visuals())),
        )
        .show(ui, |ui| ui.label(text));
}

fn macro_answer(answer: macros::commands::Answer) -> (u8, Value) {
    match answer {
        Ok(body) => (0, body),
        Err(error) => (10, json!({"error_code":error.code,"message":error.message})),
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.runtime.shutdown();
        self.terminals.shutdown();
        self.videos.shutdown();
        for (_, (_, _, reply, reads)) in std::mem::take(&mut self.deferred_replies) {
            self.calls.finish(
                &reply,
                20,
                crate::native_bus::timeout_body("TIMEOUT", true, reads),
                false,
            );
        }
        if let Err(error) = self.macros.shutdown() {
            tracing::warn!(%error, "macro shutdown");
        }
    }
}

fn create(bundle: Bundle, wake: crate::runtime::Wake) -> Host {
    create_with_probe(
        bundle,
        wake,
        #[cfg(feature = "test-support")]
        false,
    )
}
fn create_with_probe(
    bundle: Bundle,
    wake: crate::runtime::Wake,
    #[cfg(feature = "test-support")] test_cpu_probe: bool,
) -> Host {
    create_with_theme(
        bundle,
        wake,
        #[cfg(feature = "test-support")]
        test_cpu_probe,
        None,
        None,
    )
}

fn create_with_theme(
    bundle: Bundle,
    wake: crate::runtime::Wake,
    #[cfg(feature = "test-support")] test_cpu_probe: bool,
    file_theme: Option<toolkit::Theme>,
    terminal_wake: Option<crate::runtime::Wake>,
) -> Host {
    create_with_bus(
        bundle,
        wake,
        #[cfg(feature = "test-support")]
        test_cpu_probe,
        file_theme,
        terminal_wake,
        None,
    )
}

fn create_with_bus(
    bundle: Bundle,
    wake: crate::runtime::Wake,
    #[cfg(feature = "test-support")] test_cpu_probe: bool,
    file_theme: Option<toolkit::Theme>,
    terminal_wake: Option<crate::runtime::Wake>,
    shared_bus: Option<(crate::runtime::BackendFactory, crate::runtime::BackendMaker)>,
) -> Host {
    let headless = bundle.manifest.surface == "headless" && bundle.startup.is_some();
    let service = bundle.manifest.service.clone();
    let saved = bundle.manifest.saved_version.map(|v| {
        let mut saved = crate::saved_state::Saved::load(
            bundle.manifest.app(),
            v,
            bundle.launch["headless"] == true,
        );
        if bundle.launch["headless"] != true {
            saved.configure(
                bundle
                    .manifest
                    .bus_surface
                    .as_ref()
                    .and_then(|s| s["app_id"].as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("mix.{service}")),
                bundle.launch["comp"].as_str().unwrap_or("comp").to_owned(),
            );
        }
        saved
    });
    let native_choice = saved
        .as_ref()
        .map(|saved| {
            let mut v = serde_json::to_value(&saved.store.window.theme).unwrap();
            v["caption_side"] = v["captions"].take();
            v
        })
        .unwrap_or_else(|| json!({}));
    let mut facilities = crate::app_facilities::Facilities::new(&bundle.manifest, wake.clone());
    let app = bundle.manifest.app();
    let osd_layout = bundle.manifest.surface == "osd";
    let osd_descriptor = osd_layout.then(|| {
        json!({"name":layout::command(app),"args":{"output":"string?"},
            "description":"Painted OSD layout in output-local logical pixels","read_only":true})
    });
    if let Some(descriptor) = &osd_descriptor
        && let Some(commands) = facilities
            .surface
            .as_mut()
            .and_then(|s| s["commands"].as_array_mut())
    {
        commands.push(descriptor.clone());
    }
    let mut commands = bundle.manifest.commands.clone();
    if let Some(surface) = &facilities.surface {
        commands.extend(
            surface["commands"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|c| c["name"].as_str().map(str::to_owned)),
        );
    }
    commands.push(format!("{app}.widgets"));
    let layout_command = (osd_layout
        || (!matches!(bundle.manifest.surface.as_str(), "headless" | "background")
            && bundle.launch["headless"] != true))
        .then(|| layout::command(app));
    if !osd_layout || facilities.surface.is_none() {
        commands.extend(layout_command.iter().cloned());
    }
    let layout_app_id = crate::launch::app_id(&bundle);
    if !headless {
        commands.extend(toolkit::drive::COMMANDS.map(|suffix| format!("{app}.{suffix}")));
    }
    commands.extend(macros::commands::SUFFIXES.map(|suffix| format!("{app}.macros.{suffix}")));
    commands.extend(["debug", "debug.set", "debug.recent"].map(|suffix| format!("{app}.{suffix}")));
    if !headless {
        commands.extend(
            [
                "viu.state",
                "viu.ui.tree",
                "viu.ui.click",
                "viu.ui.focus",
                "viu.ui.text",
                "viu.ui.key",
                "viu.ui.ime",
                "viu.ui.hover",
                "viu.ui.scroll",
                "viu.ui.drag",
                "viu.ui.drop",
                "viu.ui.clipboard",
                "viu.capture",
                "viu.quit",
                "viu.clipboard.image",
            ]
            .map(String::from),
        );
    }
    let mut command_names = BTreeSet::new();
    commands.retain(|name| command_names.insert(name.clone()));
    let declared = commands.iter().cloned().collect();
    let descriptors: Vec<bus::CommandDescriptor> = {
        let mut described = bundle.manifest.command_descriptors.clone();
        for entry in bundle.manifest.command_metadata.iter().chain(
            facilities
                .surface
                .as_ref()
                .and_then(|s| s["commands"].as_array())
                .into_iter()
                .flatten(),
        ) {
            described.push(bus::CommandDescriptor {
                name: entry["name"].as_str().unwrap().into(),
                args: entry["args"]
                    .as_object()
                    .map(|a| a.keys().cloned().collect())
                    .unwrap_or_default(),
                description: entry["description"].as_str().unwrap_or("").into(),
                read_only: entry["read_only"] == true,
            });
        }
        let mut native = vec![crate::widget_rects::descriptor(bundle.manifest.app())];
        if layout_command.is_some() && (!osd_layout || facilities.surface.is_none()) {
            native.push(osd_descriptor.unwrap_or_else(|| layout::descriptor(app)));
        }
        if bundle.manifest.native_drive {
            native.extend(toolkit::drive::describe(&bundle.manifest.service));
        } else {
            native.extend(
                toolkit::drive::describe(&bundle.manifest.service)
                    .into_iter()
                    .filter(|d| d["name"].as_str().is_some_and(|n| n.ends_with(".ui.stats"))),
            );
        }
        if bundle.manifest.macros {
            native.extend(macros::commands::describe(&bundle.manifest.service));
        }
        for value in native {
            described.push(bus::CommandDescriptor {
                name: value["name"].as_str().unwrap().into(),
                args: value["args"]
                    .as_object()
                    .map(|a| a.keys().cloned().collect())
                    .unwrap_or_default(),
                description: value["description"].as_str().unwrap_or("").into(),
                read_only: value["read_only"] == true,
            });
        }
        commands
            .into_iter()
            .map(|name| {
                described
                    .iter()
                    .find(|d| d.name == name)
                    .cloned()
                    .unwrap_or_else(|| {
                        bus::CommandDescriptor::new(&name, &[], "Mix bundle command", false)
                    })
            })
            .collect()
    };
    let read_only = descriptors
        .iter()
        .filter(|d| d.read_only)
        .map(|d| d.name.clone())
        .collect();
    let bus = if !bundle.manifest.bus {
        Endpoint::offline()
    } else {
        Endpoint::start_policy(
            std::env::var("MIX_VIU_SERVICE").unwrap_or(service),
            bundle.manifest.bus_url(),
            descriptors,
            "viu.quit".into(),
            wake.clone(),
            crate::native_bus::RequestPolicy {
                help: facilities.surface.as_ref().map(|s| s["commands"].clone()),
                owner_help: bundle.manifest.owner_help || bundle.manifest.authored_discovery,
                timeout: Duration::from_secs(bundle.manifest.reply_timeout_secs),
                transport: crate::native_bus::Policy {
                    pid_fallback: bundle.manifest.registration_pid_fallback,
                    namespace: bundle.manifest.command_namespace.clone(),
                    text_replies: bundle.manifest.text_replies,
                    unknown_reply: bundle.manifest.unknown_reply.clone(),
                    bus_metadata_v2: bundle.manifest.bus_metadata_v2,
                    #[cfg(feature = "test-support")]
                    broker_options: bundle.broker_options.clone(),
                },
                // No running instance took the files (see the activation
                // above), so this new one opens them once it is registered.
                startup_calls: match (
                    &bundle.manifest.open,
                    bundle.launch_plan["paths"].as_array(),
                ) {
                    (Some(open), Some(paths)) if !paths.is_empty() => {
                        vec![json!({"command": open, "body": {"paths": paths}})]
                    }
                    _ => Vec::new(),
                },
            },
        )
    };
    let documents = crate::documents::Documents::default();
    let rasters = crate::raster::Rasters::default();
    let terminal_wake = terminal_wake.unwrap_or_else(|| wake.clone());
    let terminals = crate::terminal::sessions::Sessions::with_native(terminal_wake);
    let videos = crate::video::play::Videos::with_wake(wake.clone());
    let http_streams = crate::http_stream::Streams::new(wake.clone());
    let timers = crate::timers::Timers::default();
    let calls = crate::calls::Calls::default();
    let ui_state = crate::ui_state::UiState::default();
    let platform = crate::platform::Platform::default();
    let roots = macros::Roots::resolve().map(|mut roots| {
        roots.mix = std::env::current_exe().expect("own macro interpreter artifact");
        roots
    });
    let macros = facilities
        .macros
        .clone()
        .unwrap_or_else(|| macros::Session::with_roots(&bundle.manifest.service, roots));
    let (macro_tx, macro_finished) = std::sync::mpsc::channel();
    let macro_wake = wake.clone();
    macros.add_finish_hook(Arc::new(move |body| {
        let _ = macro_tx.send(body);
        macro_wake();
    }));
    let (clipboard, local_clipboard) = crate::clipboard::Clipboard::channel(wake.clone());
    let services = crate::runtime::Services {
        incremental_models: bundle.manifest.surface != "headless",
        #[cfg(feature = "test-support")]
        test_cpu_probe,
        clipboard: Some(clipboard),
        options: json!({"title":bundle.manifest.title,"headless":bundle.manifest.surface=="headless" || bundle.launch["headless"]==true}),
        max_string_bytes: bundle.manifest.max_string_bytes,
        platform: Some(platform.clone()),
        ui_state: Some(ui_state.clone()),
        macros: Some(macros.clone()),
        calls: Some(calls.clone()),
        http_streams: Some(http_streams.clone()),
        timers: Some(timers.clone()),
        documents: Some(documents.clone()),
        rasters: Some(rasters.clone()),
        terminals: Some(terminals.clone()),
        videos: Some(videos.clone()),
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    let window_handle = services.window_handle.clone();
    let mut jobs = crate::jobs::Jobs::new(bundle.manifest.job_limit, wake.clone());
    let local_ui = crate::local_ui::LocalUi::new(wake.clone());
    let (bus_factory, bus_maker) =
        shared_bus.unwrap_or_else(|| (bus.backend(), bus.backend_maker()));
    jobs.set_native_backend(bus_maker);
    let mut job_services = services.clone();
    // Stream events belong to the root evaluator, not short-lived job evaluators.
    job_services.http_streams = None;
    jobs.set_services(job_services);
    let mut runtime = Runtime::with_services(
        32,
        wake.clone(),
        Some(jobs.backend(Some(local_ui.backend(bus_factory)))),
        services,
    );
    runtime.load(bundle.program).expect("load behaviour");
    let capture_root = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("viu-captures");
    let file_theme = file_theme.unwrap_or_else(toolkit::Theme::load);
    let mut design_validation = crate::design_validation::Validation::default();
    design_validation.observe(&file_theme);
    Host {
        clear_context: None,
        #[cfg(target_os = "linux")]
        window_handle,
        #[cfg(target_os = "linux")]
        window_export: None,
        initial_fullscreen: bundle.manifest.fullscreen,
        widget_command: format!("{}.widgets", bundle.manifest.app()),
        widget_requests: Vec::new(),
        layout_command,
        layout_app_id,
        layout_queries: Vec::new(),
        osd_layout,
        osd_layout_queries: Vec::new(),
        require_bus: bundle.manifest.require_bus,
        forward_output: bundle.manifest.forward_output,
        quit_reply_closes: bundle.manifest.quit_reply_closes,
        windows: Default::default(),

        no_window: headless,
        deliveries: Vec::new(),
        native_selection: bundle.manifest.native_selection,
        platform,
        selection: crate::terminal::clipboard::Clipboard::none(),
        file_drag: None,
        selection_sequence: 0,
        selection_waits: BTreeMap::new(),
        platform_results: Default::default(),
        calls,
        close_replies: Default::default(),
        http_streams,
        timers,
        timer_results: Default::default(),
        documents,
        rasters,
        terminals,
        videos,
        ui_state,
        measurements: Default::default(),
        input_at: None,
        native_pointer_presses: 0,
        native_drive: bundle.manifest.native_drive,
        preserve_request_body: bundle.manifest.preserve_request_body,
        host_macro_popup: !bundle.manifest.native_drive || bundle.manifest.host_macro_popup,
        service: std::env::var("MIX_VIU_SERVICE")
            .unwrap_or_else(|_| bundle.manifest.service.clone()),
        settings_reload: 0,
        session_update: None,
        deferred_replies: BTreeMap::new(),
        drive_replies: BTreeMap::new(),
        drive_answers: Default::default(),
        drive_serial: 0,
        drive_geometry: None,
        drive_revision: None,
        drive_geometry_stable: false,
        macro_ui: toolkit::macros::State::for_session(&bundle.manifest.service, macros.clone()),
        macros,
        macro_pending: Vec::new(),
        macro_finished,
        headless: bundle.manifest.surface == "headless" || bundle.launch["headless"] == true,
        startup_theme_installed: false,
        drive: bundle.manifest.drive.clone(),

        wire_deliveries: Vec::new(),
        session_notice: None,
        local_ui,
        native_choice,
        overlays: Default::default(),
        focus_serial: Value::Null,
        facilities,
        app: bundle.manifest.app().to_owned(),
        file_theme,
        design_validation,
        last_ui: settings::model::CommonUi::default(),
        session_dirty: false,
        session_key: Value::Null,
        session: (bundle.manifest.frame.is_some() || bundle.manifest.follow_settings).then(|| {
            crate::session::Session::embedded_with_settings(
                bundle.manifest.app(),
                &settings::session::app_instance().unwrap_or_else(|error| {
                    tracing::warn!(message = %error.message, "settings instance unresolved; binding \"default\"");
                    "default".into()
                }),
                &bundle.manifest.settings,
                wake.clone(),
                bus.backend(),
            )
            .expect("embedded session worker")
            .with_appearance_retention(bundle.manifest.retain_appearance_on_loss)
        }),
        session_appearance: None,
        session_window: None,
        retain_window_on_loss: bundle.manifest.retain_window_on_loss,
        framed: bundle.manifest.frame.is_some(),
        title: bundle.manifest.title.clone(),
        unknown_command: bundle.manifest.unknown_command.clone(),
        unknown_reply: bundle.manifest.unknown_reply.clone(),
        unknown_handler: bundle.manifest.unknown_handler.clone(),
        window_frame: crate::window_frame::WindowFrame::default(),
        clipboard: crate::thumbnail::Decoder::with_decoder(
            "viu-clipboard-decode",
            crate::image_view::decode_document,
        ),
        clipboard_reply: None,
        local_clipboard,
        jobs,
        job_results: std::collections::VecDeque::new(),
        commands: declared,
        read_only,
        #[cfg(feature = "test-support")]
        legacy_draw_barrier: false,
        #[cfg(feature = "test-support")]
        discovery_probe: None,
        #[cfg(feature = "test-support")]
        publication_audit: None,
        scene_source: bundle.scene,
        loaded: false,
        active_scene: String::new(),
        owner_close_pending: false,
        model: json!({}),
        model_revision: None,
        model_revision_floor: None,
        model_refused: None,
        model_bytes: 2,
        model_receipts: std::collections::VecDeque::new(),
        output: None,
        outputs: BTreeMap::new(),
        runtime,
        view: loading_view(),
        bus,
        pending: BTreeMap::new(),
        deferred: BTreeMap::new(),
        held_requests: std::collections::VecDeque::new(),
        retained: BTreeMap::new(),
        inflight: BTreeSet::new(),
        ui_inflight: BTreeSet::new(),
        dispatching_ui: false,
        input: Input::default(),
        input_reply: None,
        input_awaiting_ui: false,
        capture: crate::capture::Capture::new(capture_root, wake),
        capture_reply: None,
        ready: false,
        error: String::new(),
        tick: bundle.manifest.tick_ms.map(Duration::from_millis),
        next_tick: Instant::now(),
        tick_rests: false,
        tick_shown: 0,
        last_viewport: None,
        notice_command: bundle.manifest.notice_command.clone(),
        saved,
    }
}

/// One ordinary Mix bundle embedded in an on-demand provider viewport. Uses
/// the same admission, jobs, raster, input and capture path as a standalone app;
/// the provider owns transport and window lifetime, with no second Bus citizen.
pub struct ProviderWindow {
    host: Host,
    requests: std::collections::VecDeque<Request>,
    pub closed: bool,
    /// A close was accepted; the window goes once its app has answered.
    pub closing: bool,
    fullscreen: Option<bool>,
    pending_session: Option<Value>,
    /// Requests are held until the app is ready, but never past this point.
    hold_until: Instant,
}
/// How long a provider window holds early requests for a slow first frame.
const PROVIDER_READY_HOLD: Duration = Duration::from_secs(10);
impl ProviderWindow {
    pub fn new(bundle: Bundle, ctx: &egui::Context, id: egui::ViewportId) -> Self {
        Self::new_with_bus(bundle, ctx, id, None)
    }

    pub fn new_with_bus(
        mut bundle: Bundle,
        ctx: &egui::Context,
        id: egui::ViewportId,
        shared_bus: Option<(crate::runtime::BackendFactory, crate::runtime::BackendMaker)>,
    ) -> Self {
        bundle.manifest.bus = false;
        bundle.manifest.follow_settings = false;
        let context = ctx.clone();
        let mut host = create_with_bus(
            bundle,
            Arc::new(move || {
                context.request_repaint_of(id);
                context.request_repaint_of(egui::ViewportId::ROOT);
            }),
            #[cfg(feature = "test-support")]
            false,
            None,
            None,
            shared_bus,
        );
        host.session = None;
        Self {
            host,
            requests: std::collections::VecDeque::new(),
            closed: false,
            closing: false,
            fullscreen: None,
            pending_session: None,
            hold_until: Instant::now() + PROVIDER_READY_HOLD,
        }
    }
    pub fn state(&self) -> Value {
        let mut state = self.host.state();
        if let Some(fields) = self.host.model["viewer_state"].as_object() {
            for (key, value) in fields {
                state[key] = value.clone();
            }
        }
        if state["kind"] == "video" {
            state["media"] = self.host.videos.state_of("film");
        }
        state
    }
    pub fn request(&mut self, request: Request) {
        if self.requests.len() >= 32 {
            let _ = request.reply.send((10, json!({"error_code":"BUSY"})));
        } else {
            self.closing |= request.command == "viewer.close";
            self.requests.push_back(request);
        }
    }
    pub fn raw_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        crate::input::key_focus_for_viewport(ctx, raw.viewport_id, self.host.view.app_key_focus());
        self.host.input_awaiting_ui |= self.host.input.inject(raw);
        raw.dropped_files.append(&mut self.host.input.dropped);
        if !raw.dropped_files.is_empty() {
            let paths: Vec<_> = raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_string_lossy().into_owned())
                .collect();
            self.host.dispatch(
                "viu.files.dropped".into(),
                json!({"paths":paths}),
                BTreeMap::new(),
                None,
            );
        }
    }
    pub fn follow_session(&mut self, snapshot: &Value) {
        if snapshot["state"]["values"].is_object() {
            self.pending_session = Some(snapshot.clone());
        }
    }

    #[cfg(feature = "test-support")]
    pub fn set_video_helper(&self, program: std::path::PathBuf, prefix_args: Vec<String>) {
        self.host.videos.set_helper(program, prefix_args);
    }

    #[cfg(feature = "test-support")]
    pub fn set_video_ready_timeout(&self, timeout: Duration) {
        self.host.videos.set_ready_timeout(timeout);
    }

    #[cfg(feature = "test-support")]
    pub fn video_helper_pid(&self, id: &str) -> Option<u32> {
        self.host.videos.helper_pid(id)
    }

    #[cfg(feature = "test-support")]
    pub fn is_ready(&self) -> bool {
        self.host.ready
    }

    #[cfg(feature = "test-support")]
    pub fn model(&self) -> &Value {
        &self.host.model
    }

    #[cfg(feature = "test-support")]
    pub fn inject_key(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        self.host.input.now.push(egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        });
    }

    #[cfg(feature = "test-support")]
    pub fn call_viewer(
        &mut self,
        command: &str,
        args: Value,
    ) -> tokio::sync::oneshot::Receiver<(u8, Value)> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        let body = args.to_string();
        self.request(Request {
            dispatch: Arc::new(crate::native_bus::Dispatch::default()),
            from: "test".into(),
            command: command.into(),
            args,
            body,
            headers: BTreeMap::new(),
            caller: None,
            generation: 0,
            reply,
            close_after_reply: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            delivery: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            deferred: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        rx
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.host.pump(&ctx);
        if let Some(snapshot) = &self.pending_session
            && let Ok(common) = crate::appearance::install_session(
                &ctx,
                snapshot,
                &self.host.app,
                &self.host.file_theme,
                &self.host.last_ui,
            )
        {
            self.host.last_ui = common;
            self.host.session_window = Some(snapshot["state"]["values"].clone());
            self.host.session_appearance = Some(snapshot["appearance"].clone());
            self.pending_session = None;
        }
        // A command sent in the same step as `files.view` arrives before the
        // provider's first frame. Hold it until the app is ready instead of
        // refusing it NOT_READY; a startup error releases the queue so each
        // caller gets the host's refusal rather than a timeout, and so does
        // the hold deadline (an app that never reaches READY).
        if self.host.ready || !self.host.error.is_empty() || Instant::now() >= self.hold_until {
            while let Some(request) = self.requests.pop_front() {
                self.host.request(request, &ctx);
            }
        } else {
            self.requests.retain(|r| !r.reply.is_closed());
            if !self.requests.is_empty() {
                ctx.request_repaint_after(
                    self.hold_until.saturating_duration_since(Instant::now()),
                );
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.closed {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.host.ready {
                self.host
                    .dispatch("viu.frame.close".into(), json!({}), BTreeMap::new(), None);
            } else {
                self.closed = true;
            }
        }
        let fullscreen = self.host.model["fullscreen"].as_bool().unwrap_or(false);
        if self.fullscreen != Some(fullscreen) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(fullscreen));
            self.fullscreen = Some(fullscreen);
        }
        self.host.frame(ui);
        if self.host.owner_close_pending {
            self.host.owner_close_pending = false;
            if self.host.ready {
                self.host
                    .dispatch("viu.frame.close".into(), json!({}), BTreeMap::new(), None);
            } else {
                self.closed = true;
            }
        }
        if self.closed
            || self.host.model_close_ready()
            || self
                .host
                .bus
                .close_requested
                .load(std::sync::atomic::Ordering::Acquire)
        {
            self.closed = true;
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    }
}

pub fn run(args: Vec<String>) -> eframe::Result {
    run_from(args, Instant::now())
}

/// Run with the monotonic origin captured on entry to the executable.
pub fn run_from(mut args: Vec<String>, started: Instant) -> eframe::Result {
    if args.first().is_some_and(|arg| arg == "--validate-design") {
        let source = match args.get(1).map(String::as_str) {
            Some("--embedded") if args.len() == 2 => Ok(design::EMBEDDED_DEFAULT_SOURCE.to_owned()),
            Some(path) if args.len() == 2 => {
                std::fs::read_to_string(path).map_err(|e| e.to_string())
            }
            _ => Err("usage: viu --validate-design FILE|--embedded".into()),
        };
        if let Err(error) =
            source.and_then(|source| crate::design_admission::validate_source(&source))
        {
            eprintln!("design admission refused: {error}");
            std::process::exit(1);
        }
        println!(
            "{}",
            json!({"valid":true,"source_sha":buildinfo::build_info!().git_sha_full})
        );
        return Ok(());
    }
    if args.first().map(String::as_str) != Some("run")
        && let Err(error) = crate::debug::init("warn", &mut args)
    {
        eprintln!("viu: {error}");
        std::process::exit(2);
    }
    if args.first().is_some_and(|arg| arg == "--macro") {
        let Some(path) = args.get(1) else {
            eprintln!("usage: viu --macro SCRIPT [ARG...]");
            std::process::exit(2);
        };
        std::process::exit(crate::macro_host::run(path.into(), args[2..].to_vec()));
    }
    if let Some(path) = args
        .first()
        .filter(|path| path.ends_with(".mix") && std::path::Path::new(path).is_file())
    {
        std::process::exit(crate::macro_host::run(path.into(), args[1..].to_vec()));
    }
    if args.first().map(String::as_str) != Some("run") || args.len() < 2 {
        eprintln!("usage: viu run APP_DIR [ARGS]");
        std::process::exit(2);
    }
    let root = std::path::Path::new(&args[1]);
    if args[2..].iter().any(|arg| arg == "--choose-service") {
        let chooser_args = args[2..]
            .iter()
            .filter(|arg| arg.as_str() != "--choose-service")
            .cloned()
            .collect::<Vec<_>>();
        let options = crate::launch::parse(&chooser_args)
            .map_err(|error| eframe::Error::AppCreation(Box::new(std::io::Error::other(error))))?;
        let profile = options.args.first().map(PathBuf::from).unwrap_or_else(|| {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
                })
                .join("files")
        });
        let root = root
            .canonicalize()
            .map_err(|error| eframe::Error::AppCreation(Box::new(error)))?;
        return crate::chooser_host::run(
            root,
            profile,
            options.service.unwrap_or_else(|| "files".into()),
            options
                .url
                .unwrap_or_else(bus::client_helpers::resolve_noded_url),
        );
    }
    let preview = Bundle::load(root, &[]).unwrap_or_else(|e| {
        eprintln!("viu: {e}");
        std::process::exit(2)
    });
    crate::app_crash::install(preview.manifest.app());
    let mut logging_args = std::iter::once("viu".to_owned())
        .chain(args.iter().cloned())
        .collect::<Vec<_>>();
    let _logging = toolkit::debug::init(
        preview.manifest.app(),
        preview.manifest.log_filter.as_deref().unwrap_or("warn"),
        &mut logging_args,
    )
    .unwrap_or_else(|e| {
        eprintln!("viu logging: {e}");
        std::process::exit(2)
    });
    if preview.manifest.startup.is_none()
        && logging_args
            .iter()
            .skip(3)
            .any(|a| matches!(a.as_str(), "--help" | "-h"))
    {
        if let Some(help) = &preview.manifest.help {
            print!("{help}");
            return Ok(());
        }

        println!(
            "Usage: viu run APP_DIR [--service NAME] [--comp NAME] [--noded-url URL] [APP_ARGS]"
        );
        println!("{}", toolkit::debug::HELP);
        return Ok(());
    }
    if preview.manifest.startup.is_none()
        && logging_args.get(3).map(String::as_str) == Some("--version")
    {
        println!(
            "{} {} (generic viu)",
            preview.manifest.app(),
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }
    let mut bundle_read = 0.0;
    let mut bundle = crate::launch::load_with_bundle_read(root, &logging_args[3..], || {
        bundle_read = elapsed_ms(started);
    })
    .unwrap_or_else(|e| {
        eprintln!("viu: {e}");
        std::process::exit(i32::from(preview.manifest.argument_error_exit))
    });
    if let Some(program) = &bundle.startup {
        let choice = crate::startup::evaluate(program).unwrap_or_else(|e| {
            eprintln!("viu startup: {e}");
            std::process::exit(2)
        });
        if let Some((code, stdout, stderr)) = crate::startup::prepare(&mut bundle, choice)
            .unwrap_or_else(|e| {
                eprintln!("viu startup: {e}");
                std::process::exit(2)
            })
        {
            use std::io::Write;
            let out = std::io::stdout().write_all(stdout.as_bytes());
            let err = std::io::stderr().write_all(stderr.as_bytes());
            std::process::exit(if out.is_err() || err.is_err() {
                1
            } else {
                code.into()
            });
        }
    }
    // Once more, as a precaution: a startup program has run since. It may not
    // set a variable (`StartupPolicy`).
    if let Err(e) = crate::launch::check_service(
        &bundle.manifest.service,
        crate::launch::env_service().as_deref(),
        None,
    ) {
        eprintln!("viu: {e}");
        std::process::exit(2)
    }
    // Authored early exits precede this native lifetime boundary. A descriptor
    // remains available to its intended owner but cannot leak to new children.
    crate::terminal::session_fd::quarantine_inherited();
    if let Some(output) = bundle.launch_plan["stdout"].as_str() {
        print!("{output}");
    }
    if bundle.launch_plan["exit"] == true {
        return Ok(());
    }
    if bundle.launch["headless"] == true {
        return run_headless(bundle);
    }
    if bundle.manifest.surface == "headless" && bundle.startup.is_some() {
        return run_terminal_headless(bundle)
            .map_err(|e| eframe::Error::AppCreation(Box::new(std::io::Error::other(e))));
    }
    if bundle.manifest.surface == "headless" {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let wake: crate::runtime::Wake = Arc::new(move || {
            let _ = tx.try_send(());
        });
        let repaint = wake.clone();
        ctx.set_request_repaint_callback(move |_| repaint());
        let size = bundle.manifest.size;
        let mut host = create(bundle, wake);
        loop {
            host.pump(&ctx);
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(size[0], size[1]),
                    )),
                    ..Default::default()
                },
                |ui| host.frame(ui),
            )
            .drop_without_applying_deltas();
            if host
                .bus
                .close_requested
                .load(std::sync::atomic::Ordering::Acquire)
                || host.model["window_close"] == true
                    && host.wire_deliveries.is_empty()
                    && host.pending.is_empty()
            {
                break;
            }
            let _ = rx.recv_timeout(Duration::from_millis(100));
        }

        return Ok(());
    }
    if bundle.manifest.surface == "osd" {
        osd::run(bundle);
        return Ok(());
    }
    if bundle.manifest.surface == "background" {
        let mut options = crate::layer::LayerOptions::background(&bundle.manifest.service);
        options.exclusive_zone = 0;
        let layer = LayerHost {
            bundle: Some(bundle),
            host: None,
            views: BTreeMap::new(),
            contexts: Arc::new(std::sync::Mutex::new(Vec::new())),
            reported: BTreeMap::new(),
        };
        if let Err(e) = crate::layer::run(options, layer) {
            eprintln!("viu layer: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let activation = bundle.launch_plan["activation"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| (row["command"].as_str().unwrap(), row["body"].clone()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| {
            bundle
                .manifest
                .activation
                .as_ref()
                .map(|command| vec![(command.as_str(), json!({}))])
                .unwrap_or_default()
        });
    if !activation.is_empty() && bundle.launch_plan["headless"] != true {
        match crate::native_bus::activate_existing_commands(
            &std::env::var("MIX_VIU_SERVICE").unwrap_or_else(|_| bundle.manifest.service.clone()),
            &activation,
            &bundle.manifest.bus_url(),
        ) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(error) => {
                eprintln!("viu activation: {error}");
                std::process::exit(1);
            }
        }
    }
    if bundle.launch_plan["headless"] == true {
        bundle.manifest.native_ui = false;
        bundle.manifest.native_drive = false;
        bundle.manifest.frame = None;
        let prefix = format!("{}.", bundle.manifest.app());
        if let Some(commands) = bundle
            .manifest
            .bus_surface
            .as_mut()
            .and_then(|surface| surface["commands"].as_array_mut())
        {
            commands.retain(|row| {
                row["name"]
                    .as_str()
                    .and_then(|name| name.strip_prefix(&prefix))
                    .is_none_or(|suffix| !toolkit::drive::COMMANDS.contains(&suffix))
            });
        }
        let thread = std::thread::current();
        let mut host = create(bundle, Arc::new(move || thread.unpark()));
        let context = egui::Context::default();
        crate::appearance::install(&context);
        loop {
            host.pump(&context);
            if let Some(error) = host
                .bus
                .startup_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                return Err(eframe::Error::AppCreation(Box::new(std::io::Error::other(
                    error,
                ))));
            }
            if !host.error.is_empty() {
                return Err(eframe::Error::AppCreation(Box::new(std::io::Error::other(
                    host.error.clone(),
                ))));
            }
            if host.model["window_close"] == true
                || host
                    .bus
                    .close_requested
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                break;
            }
            std::thread::park_timeout(Duration::from_millis(20));
        }
        return Ok(());
    }
    let title = bundle.manifest.title.clone();
    let service = bundle.manifest.app().to_owned();
    let live_service =
        std::env::var("MIX_VIU_SERVICE").unwrap_or_else(|_| bundle.manifest.service.clone());
    let app_id = crate::launch::app_id(&bundle);
    let saved = bundle.manifest.saved_version.map(|version| {
        crate::saved_state::Saved::load(bundle.manifest.app(), version, false)
            .store
            .window
    });
    let viewport = window_viewport(&bundle.manifest, app_id, saved.as_ref());
    let policy_ready = elapsed_ms(started);
    eframe::run_native(
        &title,
        eframe::NativeOptions {
            clipboard_shortcuts: false,
            viewport,
            ..Default::default()
        },
        Box::new(move |cc| {
            let graphics_ready = elapsed_ms(started);
            toolkit::decorations::initialise(cc);
            toolkit::decorations::initialise_window(&cc.egui_ctx, cc.winit_window().cloned());
            crate::appearance::install(&cc.egui_ctx);
            toolkit::drive::install(&cc.egui_ctx, &service);
            toolkit::drive::set_service(&cc.egui_ctx, Some(&live_service));
            if let Some(state) = cc.wgpu_render_state.as_ref() {
                state
                    .renderer
                    .write()
                    .callback_resources
                    .insert(state.target_format);
            }
            let wake = owner_wake(cc.egui_ctx.clone());
            let mut host = create_with_theme(
                bundle,
                wake.clone(),
                #[cfg(feature = "test-support")]
                false,
                None,
                Some(terminal_wake(cc.egui_ctx.clone())),
            );
            host.clear_context = Some(cc.egui_ctx.clone());
            #[cfg(target_os = "linux")]
            if let Some(export) = cc
                .winit_window()
                .cloned()
                .and_then(toolkit::window_parent::Export::new)
            {
                *host.window_handle.lock().unwrap() = Some(export.handle().to_owned());
                host.window_export = Some(export);
            }
            crate::appearance::install_theme(&cc.egui_ctx, &host.file_theme)
                .map_err(std::io::Error::other)?;
            host.selection = crate::terminal::clipboard::Clipboard::window(cc);
            register_window_stats(
                &host,
                &cc.egui_ctx,
                started,
                [bundle_read, policy_ready, graphics_ready],
            );
            Ok(Box::new(host))
        }),
    )
}

/// The window of a Mix app. It gets the shared least size, or its own first
/// size on an axis where that is smaller. A saved size below it is raised.
fn window_viewport(
    manifest: &crate::bundle::Manifest,
    app_id: String,
    saved: Option<&toolkit::saved::Frame>,
) -> egui::ViewportBuilder {
    let first = egui::Vec2::from(manifest.size);
    let mut viewport = egui::ViewportBuilder::default()
        .with_fullscreen(manifest.fullscreen)
        .with_transparent(manifest.frame.is_some())
        .with_decorations(manifest.frame.is_none())
        .with_inner_size(first)
        .with_app_id(app_id);
    if let Some(saved) = saved {
        viewport = saved.viewport(viewport);
    }
    if !manifest.fullscreen {
        let minimum = first.min(toolkit::window::MIN_SIZE.into());
        viewport.inner_size = viewport.inner_size.map(|size| size.max(minimum));
        viewport = viewport.with_min_inner_size(minimum);
    }
    viewport
}

fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

fn register_window_stats(
    host: &Host,
    ctx: &egui::Context,
    started: Instant,
    [bundle_read, policy_ready, graphics_ready]: [f64; 3],
) {
    toolkit::drive::record_launch(
        ctx,
        started,
        [
            bundle_read,
            policy_ready,
            graphics_ready,
            elapsed_ms(started),
        ],
    );
    host.bus.stats_surface(String::new(), ctx.clone());
}
/// Headless access to the real owner for integration tests. Never opens a
/// native window; only available with the existing test-support feature.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod test_support {
    use super::*;
    // This opt-in diagnostic is outside runtime.rs: both production vocabulary
    // generators scan that file's literal registration sites, not test helpers.
    pub(crate) fn register_cpu_probe(eval: &mut mix::evaluator::Evaluator) {
        eval.register(
            "viu_test_cpu",
            mix::sync_ext(|args| {
                if !args.is_empty() {
                    return Err(mix::MixError::RuntimeError {
                        msg: "viu_test_cpu takes no arguments".into(),
                        span: None,
                    });
                }
                crate::runtime::from_json(json!(thread_cpu().as_secs_f64()))
            }),
        );
    }
    pub(crate) fn thread_cpu() -> Duration {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // CLOCK_THREAD_CPUTIME_ID separates actual work from CBC preemption.
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) },
            0
        );
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }
    pub(super) struct PhaseProbe(String, Instant, Duration);
    impl PhaseProbe {
        pub(super) fn new(name: String) -> Self {
            Self(name, Instant::now(), thread_cpu())
        }
    }
    impl Drop for PhaseProbe {
        fn drop(&mut self) {
            let cpu = thread_cpu().saturating_sub(self.2).as_micros();
            if cpu > 50_000 {
                eprintln!(
                    "WORKSHOP_HOST_PHASE {} cpu_us={} wall_us={}",
                    self.0,
                    cpu,
                    self.1.elapsed().as_micros()
                );
            }
        }
    }
    #[derive(Default)]
    pub struct DiscoveryProbe {
        patch_cpu_bound: Option<u64>,
        pub(super) verify_incremental: bool,
        pub(super) patch_apply_cpu: Vec<u64>,
        pub(super) retained_model_bytes: Vec<u64>,
        numeric_bounds: Option<u64>,
        pub(super) tick_model_bytes: Vec<u64>,
        pub(super) profile_scene: bool,
        pub(super) steps: u64,
        pumps: Vec<u64>,
        per_pump: Vec<u64>,
        pub(super) callbacks: Vec<u64>,
        pub(super) by_command: BTreeMap<String, Vec<u64>>,
        pub(super) callback_cpu: BTreeMap<String, Vec<u64>>,
        pub(super) helper_cpu: BTreeMap<String, Vec<u64>>,
        pub(super) helper_wall: BTreeMap<String, Vec<u64>>,
        pump_cpu: Vec<u64>,
        pub(super) discovery_steps: u64,
        completed_per_pump: Vec<u64>,
        calls: BTreeMap<String, Vec<u64>>,
    }
    fn distribution(values: &[u64]) -> Value {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        if sorted.is_empty() {
            return json!({"n":0});
        }
        json!({"n":sorted.len(),"median":sorted[sorted.len()/2],
            "p99":sorted[(sorted.len()*99/100).min(sorted.len()-1)],"max":sorted.last()})
    }
    pub struct Harness {
        host: Host,
        pub ctx: egui::Context,
    }
    impl Drop for Harness {
        fn drop(&mut self) {
            if std::thread::panicking()
                && let Some(audit) = &self.host.publication_audit
            {
                eprintln!("WORKSHOP_PUBLICATION_FAILURE {}", audit.summary());
            }
            if self.host.discovery_probe.is_some() {
                eprintln!("WORKSHOP_PROBE {}", self.discovery_measurements());
            }
        }
    }
    impl Harness {
        pub fn new(bundle: Bundle) -> Self {
            Self::with_theme(bundle, None)
        }
        pub fn with_theme_file(bundle: Bundle, path: &std::path::Path) -> Self {
            Self::with_theme(bundle, Some(toolkit::Theme::load_from(path)))
        }
        fn with_theme(bundle: Bundle, theme: Option<toolkit::Theme>) -> Self {
            let ctx = egui::Context::default();
            crate::appearance::install(&ctx);
            toolkit::drive::install(&ctx, bundle.manifest.app());
            Self {
                host: create_with_theme(bundle, Arc::new(|| {}), true, theme, None),
                ctx,
            }
        }
        pub fn pump(&mut self) {
            let start = Instant::now();
            let cpu_start = thread_cpu();
            let before = self.host.discovery_probe.as_ref().map_or(0, |p| p.steps);
            let completed_before = self
                .host
                .discovery_probe
                .as_ref()
                .map_or(0, |p| p.discovery_steps);
            self.host.pump(&self.ctx);
            if let Some(p) = &mut self.host.discovery_probe {
                let elapsed = start.elapsed().as_micros() as u64;
                if elapsed > 100_000 {
                    eprintln!("WORKSHOP_LONG_PUMP us={elapsed} steps={}", p.steps - before);
                }
                p.pumps.push(elapsed);
                p.pump_cpu
                    .push(thread_cpu().saturating_sub(cpu_start).as_micros() as u64);
                p.per_pump.push(p.steps - before);
                p.completed_per_pump
                    .push(p.discovery_steps - completed_before);
                if let Some(bound) = p.patch_cpu_bound {
                    let observed = p.patch_apply_cpu.iter().copied().max().unwrap_or(0);
                    assert!(
                        observed <= bound,
                        "patch apply CPU: observed_us={observed}, bound_us={bound}"
                    );
                }
                if let Some(pump_us) = p.numeric_bounds {
                    let measured_model_bytes =
                        p.tick_model_bytes.iter().copied().max().unwrap_or(0);
                    assert!(
                        elapsed <= pump_us,
                        "single pump hold: observed_us={elapsed}, standalone_bound_us={pump_us}, tick_model_bytes={measured_model_bytes}"
                    );
                }
            }
        }
        pub fn probe_discovery(&mut self) {
            self.host.discovery_probe = Some(DiscoveryProbe::default());
        }
        pub fn guard_workshop_publications(&mut self) {
            self.host.publication_audit = Some(super::publication_audit::Audit::default());
        }
        pub fn refuse_next_publication(&mut self) {
            self.host.publication_audit.as_mut().unwrap().refuse_next = true;
        }
        pub fn publication_summary(&self) -> Value {
            self.host.publication_audit.as_ref().unwrap().summary()
        }
        pub fn discovery_numeric_bounds(&mut self, pump_us: u64) {
            self.host.discovery_probe.as_mut().unwrap().numeric_bounds = Some(pump_us);
        }
        pub fn profile_scene_apply(&mut self) {
            self.host.discovery_probe.as_mut().unwrap().profile_scene = true;
        }
        pub fn verify_incremental_publications(&mut self) {
            self.host
                .discovery_probe
                .as_mut()
                .unwrap()
                .verify_incremental = true;
        }
        pub fn patch_cpu_bound(&mut self, bound: u64) {
            self.host.discovery_probe.as_mut().unwrap().patch_cpu_bound = Some(bound);
        }
        pub fn record_call(&mut self, command: &str, elapsed: Duration) {
            if let Some(p) = &mut self.host.discovery_probe {
                p.calls
                    .entry(command.into())
                    .or_default()
                    .push(elapsed.as_micros() as u64);
            }
        }
        pub fn discovery_measurements(&self) -> Value {
            let p = self.host.discovery_probe.as_ref().unwrap();
            json!({"pump_us":distribution(&p.pumps),"steps_per_pump":distribution(&p.per_pump),
                "tick_model_bytes":distribution(&p.tick_model_bytes),
                "patch_apply_cpu_us":distribution(&p.patch_apply_cpu),
                "retained_model_bytes":distribution(&p.retained_model_bytes),
                "pump_cpu_us":distribution(&p.pump_cpu),
                "callback_cpu_us":p.callback_cpu.iter().map(|(k,v)|(k.clone(),distribution(v))).collect::<BTreeMap<_,_>>(),
                "helper_cpu_us":p.helper_cpu.iter().map(|(k,v)|(k.clone(),distribution(v))).collect::<BTreeMap<_,_>>(),
                "helper_wall_us":p.helper_wall.iter().map(|(k,v)|(k.clone(),distribution(v))).collect::<BTreeMap<_,_>>(),
                "discovery_completions_per_pump":distribution(&p.completed_per_pump),
                "calls_us":p.calls.iter().map(|(k,v)|(k.clone(),distribution(v))).collect::<BTreeMap<_,_>>(),
                "callback_us":distribution(&p.callbacks),
                "commands_us":p.by_command.iter().map(|(k,v)|(k.clone(),distribution(v))).collect::<BTreeMap<_,_>>()})
        }
        pub fn draw(&mut self) {
            self.draw_input(Vec::new());
        }
        /// Feed the platform RawInput path, including all installed input hooks.
        pub fn draw_input(&mut self, events: Vec<egui::Event>) {
            let mut raw = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100., 760.),
                )),
                ..Default::default()
            };
            eframe::App::raw_input_hook(&mut self.host, &self.ctx, &mut raw);
            self.ctx
                .run_ui(raw, |ui| self.host.frame(ui))
                .drop_without_applying_deltas();
        }
        pub fn active_context(&self) -> Value {
            crate::native_theme::describe(&crate::appearance::session_theme(&self.ctx))
        }
        /// Install an accepted settingsd snapshot at the session boundary,
        /// without a live settings service replacing the fixture during pump.
        pub fn session_snapshot(&mut self, snapshot: Value) {
            self.host.session = None;
            self.host.last_ui = crate::appearance::install_session(
                &self.ctx,
                &snapshot,
                &self.host.app,
                &self.host.file_theme,
                &self.host.last_ui,
            )
            .unwrap();
            self.host.session_appearance = Some(snapshot["appearance"].clone());
            self.owner_event("viu.session", snapshot);
        }
        /// The time before the first settings arrive, for as long as wanted.
        pub fn withhold_session(&mut self) {
            self.host.session.as_mut().unwrap().withhold();
        }
        /// Whether the application has been told about a session.
        pub fn session_told(&self) -> bool {
            self.host.session_appearance.is_some()
        }
        pub fn dark_visuals(&self) -> bool {
            self.ctx.global_style().visuals.dark_mode
        }
        pub fn design_info(&self) -> Value {
            self.host.design_info()
        }
        pub fn reload_theme_file(&mut self, path: &std::path::Path) {
            self.host.accept_file_theme(toolkit::Theme::load_from(path));
            self.host.session_dirty = true;
        }
        pub fn drawn_text(&mut self) -> String {
            fn text(shape: &egui::Shape, output: &mut String) {
                match shape {
                    egui::Shape::Text(text) => {
                        output.push_str(&text.galley.job.text);
                        output.push('\n');
                    }
                    egui::Shape::Vec(shapes) => {
                        for shape in shapes {
                            text(shape, output);
                        }
                    }
                    _ => {}
                }
            }
            let output = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100., 760.),
                    )),
                    ..Default::default()
                },
                |ui| self.host.frame(ui),
            );
            let mut painted = String::new();
            for shape in &output.shapes {
                text(&shape.shape, &mut painted);
            }
            output.drop_without_applying_deltas();
            painted
        }
        pub fn ready(&self) -> bool {
            self.host.ready && self.host.bus.client().is_some()
        }
        pub fn callbacks_idle(&self) -> bool {
            self.host.inflight.is_empty()
                && self.host.ui_inflight.is_empty()
                && self.host.jobs.pending() == 0
                && self.host.job_results.is_empty()
        }
        pub fn windowed(&mut self) {
            self.host.headless = false;
        }
        pub fn legacy_draw_barrier(&mut self) {
            self.host.legacy_draw_barrier = true;
        }
        pub fn error(&self) -> &str {
            &self.host.error
        }
        /// Owner event injection for authored integration fixtures. This does
        /// not expose a Bus command or add a production evaluator primitive.
        pub fn owner_event(&mut self, command: &str, args: Value) {
            self.host
                .dispatch(command.into(), args, BTreeMap::new(), None);
        }
        pub fn held(&self) -> Vec<String> {
            self.host
                .held_requests
                .iter()
                .map(|r| r.command.clone())
                .collect()
        }
        pub fn drawn(&self) -> bool {
            self.host.view.current_revision_drawn()
        }
        pub fn state(&self) -> Value {
            self.host.state()
        }
    }
}

fn run_headless(bundle: Bundle) -> eframe::Result {
    let (tx, rx) = std::sync::mpsc::channel();
    let wake: crate::runtime::Wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let mut host = create(bundle, wake);
    let ctx = egui::Context::default();
    crate::appearance::install(&ctx);
    loop {
        let output = ctx.run_ui(egui::RawInput::default(), |ui| host.pump(ui.ctx()));
        if host
            .bus
            .close_requested
            .load(std::sync::atomic::Ordering::Acquire)
            || host.model_close_ready()
        {
            output.drop_without_applying_deltas();
            break;
        }
        let repaint = output
            .viewport_output
            .values()
            .map(|o| o.repaint_delay)
            .min()
            .unwrap_or(Duration::MAX);
        let delay = host
            .tick_due()
            .map(|at| at.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::MAX)
            .min(repaint);
        output.drop_without_applying_deltas();
        if delay == Duration::MAX {
            if rx.recv().is_err() {
                break;
            }
        } else {
            let _ = rx.recv_timeout(delay);
        }
    }
    let failed = host
        .bus
        .startup_error
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(error) = failed {
        return Err(eframe::Error::AppCreation(Box::new(std::io::Error::other(
            error,
        ))));
    }
    Ok(())
}

fn run_terminal_headless(bundle: Bundle) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let wake: crate::runtime::Wake = Arc::new(move || {
        let _ = tx.try_send(());
    });
    let mut host = create(bundle, wake);
    let ctx = egui::Context::default();
    loop {
        host.pump(&ctx);
        if !host.error.is_empty() {
            return Err(host.error.clone());
        }
        host.deliveries
            .retain(|d| d.load(std::sync::atomic::Ordering::Acquire) == 0);
        if host
            .bus
            .close_requested
            .load(std::sync::atomic::Ordering::Acquire)
            || (host.model["window_close"] == true
                && host.pending.is_empty()
                && host.inflight.is_empty()
                && host.deliveries.is_empty())
        {
            return Ok(());
        }
        let deadline = host
            .timers
            .deadline()
            .into_iter()
            .chain(
                host.tick_due()
                    .filter(|_| host.ready && host.inflight.is_empty()),
            )
            .min();
        match deadline {
            Some(at) => {
                let _ = rx.recv_timeout(at.saturating_duration_since(Instant::now()));
            }
            None => rx.recv().map_err(|e| e.to_string())?,
        }
    }
}
// Bus, runtime and clipboard completions are consumed by Host::logic on the
// root window. A deferred viewport may be current when a worker posts work.
// Ambient request_repaint() would then wake only that child, leaving the owner
// queue asleep until unrelated root input arrives.
fn owner_wake(ctx: egui::Context) -> crate::runtime::Wake {
    Arc::new(move || ctx.request_repaint_of(egui::ViewportId::ROOT))
}

// egui schedules a second settling pass for a zero delay. PTY pixels
// are ready on the first pass. Keep model and input wakes independent.
fn terminal_wake(ctx: egui::Context) -> crate::runtime::Wake {
    Arc::new(move || ctx.request_repaint_after_for(Duration::from_nanos(1), egui::ViewportId::ROOT))
}

struct LayerHost {
    bundle: Option<Bundle>,
    host: Option<Host>,
    views: BTreeMap<String, (SceneView, bool)>,
    contexts: Arc<std::sync::Mutex<Vec<egui::Context>>>,
    reported: BTreeMap<String, crate::layer::SurfaceInfo>,
}
impl crate::layer::LayerProgram for LayerHost {
    fn strict_frame_callbacks(&self) -> bool {
        self.host
            .as_ref()
            .is_some_and(|h| h.model["layer"]["strict_callbacks"] == true)
    }
    fn frame_interval(&self) -> Duration {
        Duration::from_millis(
            self.host
                .as_ref()
                .and_then(|h| h.model["layer"]["frame_ms"].as_u64())
                .unwrap_or(0),
        )
    }
    fn visibility(&mut self, ctx: &egui::Context, visible: bool) {
        crate::video::visibility(ctx, visible);
        if let (Some(host), Some(output)) = (
            &mut self.host,
            ctx.data(|d| d.get_temp::<String>(egui::Id::unique("viu-layer-output"))),
        ) {
            let changed = host
                .outputs
                .get(&output)
                .is_none_or(|state| state["visible"] != visible);
            if let Some(state) = host.outputs.get_mut(&output) {
                state["visible"] = json!(visible);
            }
            host.ui_state.set_outputs(&host.outputs);
            if changed {
                let _ = host.runtime.notify(
                    "viu.layer.visibility".into(),
                    json!({"output":output,"visible":visible}),
                );
            }
        }
    }
    fn should_close(&self) -> bool {
        if self.host.as_ref().is_some_and(|h| {
            h.require_bus
                && h.bus
                    .registration_failed
                    .load(std::sync::atomic::Ordering::Acquire)
        }) {
            std::process::exit(1);
        }
        self.host.as_ref().is_some_and(|h| {
            h.bus
                .close_requested
                .load(std::sync::atomic::Ordering::Acquire)
        })
    }
    fn setup(&mut self, ctx: &egui::Context) {
        crate::icons::install(ctx);
        self.contexts.lock().unwrap().push(ctx.clone());
        if let Some(bundle) = self.bundle.take() {
            let contexts = self.contexts.clone();
            self.host = Some(create(bundle, contexts_wake(contexts)));
        }
        if let Some(host) = &self.host {
            let _ = crate::appearance::install_theme(ctx, &host.file_theme);
        }
    }
    fn show(&mut self, ui: &mut egui::Ui, surface: &crate::layer::SurfaceInfo) {
        let host = self.host.as_mut().unwrap();
        let output = surface.output.clone().unwrap_or_default();
        host.bus.stats_surface(output.clone(), ui.ctx().clone());
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::unique("viu-layer-output"), output.clone()));
        let frames = host
            .outputs
            .get(&output)
            .and_then(|o| o["presented_frames"].as_u64())
            .unwrap_or(0);
        let state = host
            .outputs
            .entry(output.clone())
            .or_insert_with(|| json!({}));
        let changed = state["width"] != surface.width
            || state["height"] != surface.height
            || state["scale"] != surface.scale;
        state["width"] = json!(surface.width);
        state["height"] = json!(surface.height);
        state["scale"] = json!(surface.scale);
        state["presented_frames"] = json!(frames);
        host.ui_state.set_outputs(&host.outputs);
        if changed {
            let _=host.runtime.notify("viu.layer.configure".into(),json!({"output":output,"width":surface.width,"height":surface.height,"scale":surface.scale}));
        }
        let (view, loaded) = self
            .views
            .entry(output.clone())
            .or_insert_with(|| (loading_view(), false));
        std::mem::swap(&mut host.view, view);
        std::mem::swap(&mut host.loaded, loaded);
        host.output = Some(output);
        // Layer hosts use the same owner loop; eframe's Frame is not needed.
        host.pump(ui.ctx());
        if host.model["layer"]["observe_input"] == true
            && let Some(pos) = ui.input(|i| {
                i.pointer
                    .button_pressed(egui::PointerButton::Primary)
                    .then(|| i.pointer.interact_pos())
                    .flatten()
            })
        {
            let _ = host.runtime.notify(
                "viu.layer.input".into(),
                json!({"output":host.output,"x":pos.x,"y":pos.y}),
            );
        }
        if let Some(session) = &host.session
            && session.snapshot["state"].is_object()
        {
            let stamp = json!([
                session.snapshot["state"]["incarnation"],
                session.snapshot["state"]["revision"],
                session.snapshot["state"]["lost"]
            ]);
            let key = egui::Id::unique("viu-layer-look-revision");
            if ui.ctx().data(|d| d.get_temp::<Value>(key)).as_ref() != Some(&stamp)
                && let Ok(common) = crate::appearance::install_session(
                    ui.ctx(),
                    &session.snapshot,
                    &host.app,
                    &host.file_theme,
                    &host.last_ui,
                )
            {
                host.last_ui = common;
                ui.ctx().data_mut(|d| d.insert_temp(key, stamp));
            }
        }
        host.frame(ui);
        if let Some(state) = host.outputs.get_mut(host.output.as_ref().unwrap()) {
            let raster = host.view.raster_states();
            if let Some(shows) = host.model["layer"]["content"].as_str() {
                state["shows"] = json!(shows);
                state["error"] = Value::Null;
            } else if raster["root"].is_object() {
                for key in ["shows", "error", "fit"] {
                    state[key] = raster["root"][key].clone();
                }
            }
        }
        std::mem::swap(&mut host.view, view);
        std::mem::swap(&mut host.loaded, loaded);
    }
    fn removed(&mut self, ctx: &egui::Context, surface: &crate::layer::SurfaceInfo) {
        let output = surface.output.clone().unwrap_or_default();
        self.views.remove(&output);
        if let Some(host) = &mut self.host {
            host.bus.remove_stats_surface(&output);
            host.outputs.remove(&output);
            let _ = host
                .runtime
                .notify("viu.layer.removed".into(), json!({"output":output}));
            host.ui_state.set_outputs(&host.outputs);
        }
        self.contexts.lock().unwrap().retain(|c| c != ctx);
    }
    fn presented(&mut self, surface: &crate::layer::SurfaceInfo) {
        let output = surface.output.clone().unwrap_or_default();
        if let Some(host) = &mut self.host {
            if host.model["layer"]["observe_presentation"] == true
                && self.reported.get(&output) != Some(surface)
            {
                self.reported.insert(output.clone(), surface.clone());
                let _=host.runtime.notify("viu.layer.presented".into(),json!({"output":output,"width":surface.width,"height":surface.height,"scale":surface.scale}));
            }
            if let Some(state) = host.outputs.get_mut(&output) {
                state["presented_view_frames"] =
                    json!(if state["_presented_shows"] == state["shows"] {
                        state["presented_view_frames"].as_u64().unwrap_or(0) + 1
                    } else {
                        1
                    });
                state["_presented_shows"] = state["shows"].clone();
                state["presented_frames"] =
                    json!(state["presented_frames"].as_u64().unwrap_or(0) + 1);
                state["presented_revision"] = json!(
                    self.views
                        .get(&output)
                        .map(|(v, _)| v.model()["serial"].as_u64().unwrap_or(v.revision))
                );
            }
            host.ui_state.set_outputs(&host.outputs);
        }
    }
}
fn loading_view() -> SceneView {
    SceneView::new("---\nscene: 1\nname: loading\ncitizen: loading\n---\n```mix\n{root:{widget:\"text\",text:\"Loading…\"}}\n```\n").expect("static loading scene")
}

fn contexts_wake(
    contexts: Arc<std::sync::Mutex<Vec<egui::Context>>>,
) -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(move || {
        // Match toolkit's macros wake: release our registry before egui's lock.
        let contexts = contexts.lock().unwrap().clone();
        for ctx in contexts {
            ctx.request_repaint();
        }
    })
}

/// The refusal before the first model. Once the behaviour has failed, say why:
/// the caller cannot see the window or the journal. Until then, say to wait.
pub(crate) fn not_ready(error: &str) -> Value {
    if error.is_empty() {
        json!({"error_code":"NOT_READY","message":"Still starting","hint":"Send the same command again in a moment"})
    } else {
        json!({"error_code":"NOT_READY","message":crate::runtime::brief(error)})
    }
}

#[cfg(test)]
mod tests {
    mod drag_test;
    mod paste;
    #[test]
    fn a_mix_app_window_has_the_shared_least_size() {
        let view = |size, fullscreen, saved: Option<[f32; 2]>| {
            let manifest = crate::bundle::Manifest {
                size,
                fullscreen,
                ..Default::default()
            };
            let saved = saved.map(|size| toolkit::saved::Frame {
                size: Some(size),
                ..Default::default()
            });
            let view = super::window_viewport(&manifest, "mix.example".into(), saved.as_ref());
            (
                view.inner_size.map(<[f32; 2]>::from),
                view.min_inner_size.map(<[f32; 2]>::from),
            )
        };
        let least = toolkit::window::MIN_SIZE;
        assert_eq!(
            view([900.0, 560.0], false, None),
            (Some([900.0, 560.0]), Some(least))
        );
        // An app that opens smaller keeps its own size on that axis.
        assert_eq!(
            view([300.0, 560.0], false, None),
            (Some([300.0, 560.0]), Some([300.0, least[1]]))
        );
        // A saved title-bar-sized window opens at the least size again.
        assert_eq!(
            view([900.0, 560.0], false, Some([170.0, 28.0])),
            (Some(least), Some(least))
        );
        assert_eq!(
            view([900.0, 560.0], false, Some([700.0, 500.0])),
            (Some([700.0, 500.0]), Some(least))
        );
        assert_eq!(view([1600.0, 900.0], true, None).1, None);
    }

    struct HostedApp {
        host: super::Host,
        ctx: egui::Context,
        fixture: tempfile::TempDir,
    }

    impl HostedApp {
        fn dopus() -> Self {
            Self::dopus_with_handler(false)
        }

        fn dopus_with_handler(receive: bool) -> Self {
            let fixture = tempfile::tempdir_in("/var/tmp").unwrap();
            let left = fixture.path().join("left");
            let right = fixture.path().join("right");
            std::fs::create_dir(&left).unwrap();
            std::fs::create_dir(&right).unwrap();
            std::fs::create_dir(left.join("a")).unwrap();
            for name in ["b", "c", "d"] {
                std::fs::write(left.join(name), "").unwrap();
            }
            let app = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/dopus");
            let args = [
                "--profile".into(),
                fixture.path().to_str().unwrap().into(),
                left.to_str().unwrap().into(),
                right.to_str().unwrap().into(),
            ];
            let mut bundle = crate::launch::load(&app, &args).unwrap();
            if receive {
                bundle.program.source.push_str(
                    "\non viu.files.dropped\n  raise(\"SELF_DROP\",\"self drop\")\nend\n",
                );
            }
            Self::new(bundle, fixture)
        }

        fn new(mut bundle: super::Bundle, fixture: tempfile::TempDir) -> Self {
            bundle.manifest.bus = false;
            let host = super::create_with_theme(
                bundle,
                std::sync::Arc::new(|| {}),
                #[cfg(feature = "test-support")]
                false,
                Some(toolkit::Theme::embedded()),
                None,
            );
            let ctx = egui::Context::default();
            toolkit::install(&ctx, &toolkit::Theme::embedded());
            let mut app = Self { host, ctx, fixture };
            app.settle();
            app.frame(vec![]);
            app.frame(vec![]);
            app
        }

        fn settle(&mut self) {
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                self.host.pump(&self.ctx);
                assert!(self.host.error.is_empty(), "{}", self.host.error);
                if self.host.ready && self.host.inflight.is_empty() {
                    break;
                }
                assert!(std::time::Instant::now() < limit, "App did not settle");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> usize {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(980.0, 640.0),
                )),
                events,
                ..Default::default()
            };
            eframe::App::raw_input_hook(&mut self.host, &self.ctx, &mut input);
            self.ctx
                .run_ui(input, |ui| self.host.frame(ui))
                .drop_without_applying_deltas();
            let dispatched = self.host.ui_inflight.len();
            self.settle();
            dispatched
        }

        fn click(&mut self, target: &str) -> usize {
            let pos = self.host.view.geometry[target].center();
            let mut dispatched = 0;
            for pressed in [true, false] {
                dispatched += self.frame(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
            dispatched
        }

        fn key(&mut self, key: egui::Key, modifiers: egui::Modifiers) -> usize {
            [true, false]
                .into_iter()
                .map(|pressed| {
                    self.frame(vec![egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers,
                    }])
                })
                .sum()
        }

        fn assert_selection(&self, names: &[&str]) {
            let paths: Vec<_> = self.host.model["values"]["left-tree"]["selected_keys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|key| key.as_str().unwrap().rsplit('/').next().unwrap())
                .collect();
            assert_eq!(paths, names);
        }

        fn assert_text_keys(&mut self, end: usize) {
            use egui::{Key, Modifiers};
            let field = self.ctx.memory(|m| m.focused()).unwrap();
            for (key, modifiers, primary, secondary) in [
                (Key::End, Modifiers::NONE, end, end),
                (Key::ArrowLeft, Modifiers::NONE, end - 1, end - 1),
                (Key::ArrowRight, Modifiers::NONE, end, end),
                (Key::Home, Modifiers::NONE, 0, 0),
                (Key::ArrowDown, Modifiers::COMMAND, end, end),
                (Key::ArrowUp, Modifiers::COMMAND, 0, 0),
                (Key::A, Modifiers::COMMAND, end, 0),
            ] {
                self.key(key, modifiers);
                assert_eq!(self.ctx.memory(|m| m.focused()), Some(field), "{key:?}");
                let cursor = egui::text_edit::TextEditState::load(&self.ctx, field)
                    .unwrap()
                    .cursor
                    .char_range()
                    .unwrap();
                assert_eq!(
                    (cursor.primary.index.0, cursor.secondary.index.0),
                    (primary, secondary),
                    "{key:?}"
                );
                self.assert_selection(&["b"]);
            }
        }
    }

    fn keyboard_scene() -> HostedApp {
        let fixture = tempfile::tempdir().unwrap();
        std::fs::write(
            fixture.path().join("scene.mix"),
            r#"---
scene: 1
name: keyboard
citizen: keyboard
---
```mix
{root:{widget:"button",label:"Press",on_click:"keyboard.press"}}
```
"#,
        )
        .unwrap();
        std::fs::write(
            fixture.path().join("app.mix"),
            r#"$ctx = viu_context()
fn report($action)
  send "viu-local" "scenes.model" body={generation:$ctx.generation,value:{keyboard_events:true,last:$action}}
end
report("")
on keyboard.press
  report("button")
end
on viu.key
  report($event.args.key)
end
"#,
        )
        .unwrap();
        HostedApp::new(super::Bundle::load(fixture.path(), &[]).unwrap(), fixture)
    }

    #[test]
    fn a_held_chord_flips_a_dopus_pane_once_and_still_moves_the_selection() {
        let mut app = HostedApp::dopus();
        let places = |app: &HostedApp| {
            app.host.model["actions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|action| action["id"] == "view.toggle-places")
                .unwrap()["checked"]
                .as_bool()
                .unwrap()
        };
        let hold = |app: &mut HostedApp, key, modifiers| -> usize {
            [true, true, true, false]
                .into_iter()
                .map(|pressed| {
                    app.frame(vec![egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers,
                    }])
                })
                .sum()
        };
        let before = places(&app);
        assert_eq!(hold(&mut app, egui::Key::B, egui::Modifiers::COMMAND), 1);
        assert_eq!(places(&app), !before);
        assert_eq!(hold(&mut app, egui::Key::B, egui::Modifiers::COMMAND), 1);
        assert_eq!(places(&app), before, "a new press flips it back");
        app.key(egui::Key::Home, egui::Modifiers::NONE);
        assert_eq!(
            hold(&mut app, egui::Key::ArrowDown, egui::Modifiers::NONE),
            3
        );
        app.assert_selection(&["d"]);
    }

    #[test]
    fn host_key_enter_activates_only_the_button() {
        let mut app = keyboard_scene();
        app.key(egui::Key::Tab, egui::Modifiers::NONE);
        assert_eq!(app.key(egui::Key::Enter, egui::Modifiers::NONE), 1);
        assert_eq!(app.host.model["last"], "button");
    }

    #[test]
    fn host_key_space_activates_only_the_button() {
        let mut app = keyboard_scene();
        app.key(egui::Key::Tab, egui::Modifiers::NONE);
        assert_eq!(app.key(egui::Key::Space, egui::Modifiers::NONE), 1);
        assert_eq!(app.host.model["last"], "button");
    }

    #[test]
    fn host_key_drive_activates_only_the_button() {
        let mut app = keyboard_scene();
        toolkit::drive::install(&app.ctx, "keyboard");
        app.key(egui::Key::Tab, egui::Modifiers::NONE);
        for (id, key) in [(1, "Enter"), (2, "Space")] {
            let args = serde_json::json!({"key":key});
            assert!(toolkit::drive::request(&app.ctx, id, "ui.key", &args).is_none());
            let mut dispatched = 0;
            for _ in 0..8 {
                dispatched += app.frame(vec![]);
                let _ = toolkit::drive::logic(&app.ctx);
            }
            assert_eq!(dispatched, 1, "{key}");
            assert_eq!(app.host.model["last"], "button");
        }
    }

    #[test]
    fn host_key_button_focus_keeps_other_keys() {
        use egui::{Key, Modifiers};
        let mut app = keyboard_scene();
        app.key(Key::Tab, Modifiers::NONE);
        for key in [
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::Home,
            Key::End,
            Key::Plus,
            Key::Minus,
            Key::Escape,
        ] {
            assert!(app.ctx.memory(|m| m.focused()).is_some());
            assert_eq!(app.key(key, Modifiers::NONE), 1);
            assert_eq!(app.host.model["last"], crate::input::key_name(key));
        }
    }

    #[test]
    fn host_key_without_focus_reaches_the_app_once() {
        let mut app = keyboard_scene();
        for key in [egui::Key::Enter, egui::Key::Space] {
            assert!(app.ctx.memory(|m| m.focused()).is_none());
            assert_eq!(app.key(key, egui::Modifiers::NONE), 1);
            assert_eq!(app.host.model["last"], key.name());
        }
    }

    #[test]
    fn host_key_viewer_toolbar_and_picture_each_act_once() {
        use egui::{Key, Modifiers};
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("picture.png");
        image::RgbaImage::new(32, 32).save(&path).unwrap();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/dopus/viewer");
        let args = [serde_json::json!({"path":path}).to_string()];
        let mut app = HostedApp::new(super::Bundle::load(&root, &args).unwrap(), fixture);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.host.model["viewer_state"]["busy"] == true {
            assert!(std::time::Instant::now() < deadline);
            app.frame(vec![]);
        }
        assert_eq!(app.host.model["values"]["picture"]["phase"], "ready");
        app.frame(vec![]);
        assert_eq!(app.key(Key::Num1, Modifiers::NONE), 1);
        assert_eq!(app.host.model["viewer_state"]["actual"], true);
        assert_eq!(app.host.model["fullscreen"], false);
        assert_eq!(app.key(Key::F, Modifiers::SHIFT), 1);
        assert_eq!(app.host.model["viewer_state"]["actual"], true);
        assert_eq!(app.key(Key::F, Modifiers::NONE), 1);
        assert_eq!(app.host.model["viewer_state"]["actual"], false);
        assert_eq!(app.host.model["fullscreen"], false);
        assert_eq!(app.click("gold-toolbar.command.actual"), 1);
        assert_eq!(app.host.model["viewer_state"]["actual"], true);
        assert_eq!(app.host.model["fullscreen"], false);

        let picture_rect = app.host.view.geometry["picture"];
        let focused_rect = |app: &HostedApp| {
            app.ctx
                .memory(|m| m.focused())
                .and_then(|id| app.ctx.read_response(id))
                .map(|r| r.rect)
        };
        for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
            let mut reached_picture = false;
            for _ in 0..8 {
                app.key(Key::Tab, modifiers);
                if let Some(rect) = focused_rect(&app) {
                    assert_eq!(rect, picture_rect);
                    reached_picture = true;
                }
            }
            assert!(reached_picture, "{modifiers:?}");
        }

        app.host.view.request_focus("picture").unwrap();
        app.frame(vec![]);
        let focused = app.ctx.memory(|m| m.focused()).unwrap();
        let picture = app.ctx.read_response(focused).unwrap();
        assert_eq!(picture.rect, app.host.view.geometry["picture"]);
        assert!(picture.sense.senses_click() && picture.sense.senses_drag());
        assert_eq!(app.key(Key::Enter, Modifiers::NONE), 1);
        assert_eq!(app.host.model["fullscreen"], true);
    }

    #[test]
    fn dopus_arrow_down_selects_next_after_click() {
        let mut app = HostedApp::dopus();
        app.click("left-tree.row.0");
        app.assert_selection(&["a"]);
        let focused = app.ctx.memory(|m| m.focused()).unwrap();
        app.key(egui::Key::ArrowDown, egui::Modifiers::NONE);
        app.assert_selection(&["b"]);
        assert_eq!(app.ctx.memory(|m| m.focused()), Some(focused));
    }

    #[test]
    fn dopus_extends_and_selects_all_after_click() {
        use egui::{Key, Modifiers};
        let mut app = HostedApp::dopus();
        app.click("left-tree.row.0");
        app.key(Key::ArrowDown, Modifiers::SHIFT);
        app.assert_selection(&["a", "b"]);
        app.key(Key::ArrowDown, Modifiers::SHIFT);
        app.assert_selection(&["a", "b", "c"]);
        app.key(Key::ArrowUp, Modifiers::SHIFT);
        app.assert_selection(&["a", "b"]);
        app.key(Key::End, Modifiers::SHIFT);
        app.assert_selection(&["a", "b", "c", "d"]);
        app.key(Key::Home, Modifiers::SHIFT);
        app.assert_selection(&["a"]);
        let focused = app.host.model["values"]["left-tree"]["focused_key"].clone();
        app.key(Key::A, Modifiers::COMMAND);
        app.assert_selection(&["a", "b", "c", "d"]);
        assert_eq!(
            app.host.model["values"]["left-tree"]["focused_key"],
            focused
        );

        app.click("right-tree.background");
        assert_eq!(app.host.model["values"]["right-tree"]["active"], true);
        app.key(Key::Tab, Modifiers::NONE);
        assert_eq!(app.host.model["values"]["left-tree"]["active"], true);
    }

    #[test]
    fn dopus_tab_switches_panes_and_shift_tab_moves_focus() {
        use egui::{Key, Modifiers};
        let mut app = HostedApp::dopus();
        app.click("left-tree.row.0");
        let row = app.ctx.memory(|m| m.focused()).unwrap();
        assert_eq!(app.key(Key::Tab, Modifiers::NONE), 1);
        assert_eq!(app.host.model["values"]["right-tree"]["active"], true);
        assert_eq!(app.ctx.memory(|m| m.focused()), Some(row));
        assert_eq!(app.key(Key::Tab, Modifiers::SHIFT), 0);
        assert_eq!(app.host.model["values"]["right-tree"]["active"], true);
        let focused = app.ctx.memory(|m| m.focused()).unwrap();
        assert_ne!(focused, row);
    }

    #[test]
    fn app_overlays_decode_with_live_icon_sizes() {
        let mut app = HostedApp::dopus();
        let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
            density: 0.85,
            ..Default::default()
        });
        crate::appearance::install_theme(&app.ctx, &theme).unwrap();
        for (size, valid) in [("design.icon_button", true), ("design.space_md", false)] {
            app.host.model["native_overlays"] = serde_json::json!([{
                "command":"intent","definition":{"id":"overlay-icon","kind":"icon","label":"","initial":{
                    "name":"plus","size":size,"colour":[0,0,0],"enabled":true,"selected":false
                }}
            }]);
            super::validate_overlays(&app.host.model).unwrap();
            let output = app.ctx.run_ui(Default::default(), |ui| app.host.frame(ui));
            let error = output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text().contains("overlay-icon"))
            });
            output.drop_without_applying_deltas();
            assert_eq!(error, !valid, "{size}");
            assert_eq!(
                app.host.overlays.geometry.contains_key("overlay-icon"),
                valid,
                "{size}"
            );
        }
    }

    #[test]
    fn an_app_error_takes_its_own_room_below_the_page() {
        let mut app = HostedApp::dopus();
        app.click("left-tree.row.0");
        let focused = app.ctx.memory(|m| m.focused());
        assert!(focused.is_some());
        let before = app.host.view.geometry.clone();
        // One pass, and where the text that starts with "broken" was painted.
        let draw_in = |app: &mut HostedApp, size: egui::Vec2| {
            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let input = egui::RawInput {
                screen_rect: Some(window),
                ..Default::default()
            };
            let output = app.ctx.run_ui(input, |ui| app.host.frame(ui));
            let line = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.text().starts_with("broken") => {
                        Some((text.visual_bounding_rect(), text.galley.rows.len()))
                    }
                    _ => None,
                });
            output.drop_without_applying_deltas();
            line
        };
        let draw = |app: &mut HostedApp| {
            let line = draw_in(app, egui::vec2(980.0, 640.0));
            assert_eq!(app.ctx.memory(|m| m.focused()), focused);
            line
        };
        for (message, rows) in [
            ("broken".to_owned(), 1),
            ("broken promise ".repeat(80), 3),
            ("broken\n".repeat(9), 3),
        ] {
            app.host.error = message;
            draw(&mut app);
            let (line, shown) = draw(&mut app).expect("the error is painted");
            assert_eq!(shown, rows);
            // The foot of the page moves up by a strip that holds the line,
            // with no gap but the 6 px margin.
            let page = app.host.view.geometry["root"];
            assert_eq!(page.top(), before["root"].top());
            let strip = 640.0 - (before["root"].bottom() - page.bottom());
            assert!(strip <= line.top(), "{page:?} {line:?}");
            assert!(line.top() - strip < 12.0, "{page:?} {line:?}");
            assert!(line.bottom() <= 640.0 && line.right() <= 980.0, "{line:?}");
            let row = "left-tree.row.0";
            assert_eq!(app.host.view.geometry[row], before[row]);
        }
        app.host.error.clear();
        draw(&mut app);
        assert!(draw(&mut app).is_none());
        assert_eq!(app.host.view.geometry["root"], before["root"]);
        // A window with less room than the line needs does not panic.
        app.host.error = "broken promise ".repeat(80);
        for size in [egui::vec2(200.0, 60.0), egui::vec2(10.0, 10.0)] {
            draw_in(&mut app, size);
            draw_in(&mut app, size);
        }
    }

    #[test]
    fn dopus_places_focus_keeps_enter_and_delete_local() {
        use egui::{Key, Modifiers};
        let mut app = HostedApp::dopus();
        app.click("left-tree.row.0");
        let places = app.host.view.geometry["places"];
        let places_focused = |ctx: &egui::Context| {
            ctx.memory(|m| m.focused())
                .and_then(|id| ctx.read_response(id))
                .is_some_and(|response| places.contains(response.rect.center()))
        };
        for _ in 0..24 {
            if places_focused(&app.ctx) {
                break;
            }
            app.key(Key::Tab, Modifiers::SHIFT);
        }
        assert!(places_focused(&app.ctx));
        assert_eq!(app.key(Key::Delete, Modifiers::NONE), 0);
        app.assert_selection(&["a"]);
        assert_eq!(app.host.model["values"]["form"]["open"], false);
        assert_eq!(app.key(Key::Enter, Modifiers::NONE), 1);
        let model = &app.host.model["values"];
        let folder = &model["left-tree"]["key"];
        assert_ne!(folder, app.fixture.path().join("left/a").to_str().unwrap());
        let rows = model["places"]["rows"].as_array().unwrap();
        assert!(rows.iter().any(|row| &row["path"] == folder));
        app.assert_selection(&[]);
    }

    #[test]
    fn dopus_enter_answers_delete_confirmation_after_click() {
        use egui::{Key, Modifiers};
        let mut app = HostedApp::dopus();
        app.click("left-tree.row.0");
        let folder = app.host.model["values"]["left-tree"]["key"].clone();
        assert_eq!(app.key(Key::Delete, Modifiers::NONE), 1);
        assert_eq!(app.host.model["values"]["form"]["title"], "Confirm");
        assert_eq!(app.key(Key::Enter, Modifiers::NONE), 1);
        assert_eq!(app.host.model["values"]["form"]["open"], false);
        assert_eq!(app.host.model["values"]["left-tree"]["key"], folder);
        app.assert_selection(&["a"]);
    }

    #[test]
    fn dopus_text_fields_keep_their_keys() {
        use egui::{Key, Modifiers};
        let mut app = HostedApp::dopus();
        app.click("left-tree.row.1");
        app.click("left-location");
        let end = app.host.model["values"]["left-location"]
            .as_str()
            .unwrap()
            .chars()
            .count();
        app.assert_text_keys(end);

        app.click("left-tree.row.1");
        app.key(Key::E, Modifiers::COMMAND);
        app.frame(vec![]);
        app.frame(vec![]);
        assert_eq!(app.host.model["values"]["form"]["title"], "Rename");
        app.assert_text_keys(1);
    }

    #[test]
    fn dopus_enter_opens_a_row_once_with_or_without_a_click() {
        use egui::{Key, Modifiers};
        for click in [false, true] {
            let mut app = HostedApp::dopus();
            if click {
                app.click("left-tree.row.0");
            } else {
                app.key(Key::Home, Modifiers::NONE);
                assert_eq!(app.ctx.memory(|m| m.focused()), None);
            }
            app.assert_selection(&["a"]);
            assert_eq!(app.key(Key::Enter, Modifiers::NONE), 1);
            assert_eq!(
                app.host.model["values"]["left-tree"]["key"],
                app.fixture.path().join("left/a").to_str().unwrap()
            );
        }
    }

    #[test]
    fn dopus_delete_and_unbound_f2_before_any_click() {
        use egui::{Key, Modifiers};
        let mut app = HostedApp::dopus();
        app.key(Key::Home, Modifiers::NONE);
        app.assert_selection(&["a"]);
        assert_eq!(app.key(Key::F2, Modifiers::NONE), 0);
        app.key(Key::Delete, Modifiers::NONE);
        assert_eq!(app.host.model["values"]["form"]["title"], "Confirm");
    }

    #[test]
    fn email_quit_shortcut_still_works_with_a_focused_row() {
        use serde_json::json;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/email");
        let bundle = crate::launch::load(&path, &["--fixture".into()]).unwrap();
        let mut app = HostedApp::new(bundle, tempfile::tempdir_in("/var/tmp").unwrap());
        app.host.dispatch(
            "email.fixture".into(),
            json!({"messages":[{"id":"sample","subject":"Sample message"}]}),
            Default::default(),
            None,
        );
        app.settle();
        app.frame(vec![]);
        app.frame(vec![]);
        app.click("messages.row.0");
        assert_eq!(app.host.model["table"]["initial"]["focused_key"], "sample");
        let row_focus = app
            .ctx
            .memory(|m| m.focused())
            .and_then(|id| app.ctx.read_response(id))
            .unwrap();
        assert_eq!(row_focus.rect, app.host.view.geometry["messages.row.0"]);
        assert_eq!(app.key(egui::Key::Q, egui::Modifiers::COMMAND), 1);
        assert_eq!(app.host.model["window_close"], true);
    }

    #[test]
    fn not_ready_names_the_failure_once_there_is_one() {
        assert_eq!(
            super::not_ready(""),
            serde_json::json!({"error_code":"NOT_READY","message":"Still starting","hint":"Send the same command again in a moment"})
        );
        assert_eq!(
            super::not_ready("core.mix:13: cannot access field language on nil"),
            serde_json::json!({"error_code":"NOT_READY","message":"core.mix:13: cannot access field language on nil"})
        );
        let long = super::not_ready(&"é".repeat(5000));
        let message = long["message"].as_str().unwrap();
        assert_eq!(message.chars().count(), 1001);
        assert!(message.ends_with('…'));
    }

    /// A window whose application did not open.
    struct Refused {
        host: super::Host,
        ctx: egui::Context,
    }

    impl Refused {
        fn new(reason: &str) -> Self {
            let app = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
            let bundle = super::Bundle::load(&app, &[]).unwrap();
            let mut host = super::create(bundle, std::sync::Arc::new(|| {}));
            assert!(host.framed && !host.ready);
            host.error = reason.into();
            let ctx = egui::Context::default();
            toolkit::install(&ctx, &toolkit::Theme::embedded());
            let mut refused = Self { host, ctx };
            refused.frame(vec![]);
            refused.frame(vec![]);
            refused
        }

        /// One pass: the texts it painted, each with its place and the area it is
        /// clipped to, and what it copied.
        fn frame(
            &mut self,
            events: Vec<egui::Event>,
        ) -> (Vec<(String, egui::Rect, egui::Rect)>, Option<String>) {
            let mut raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(480.0, 320.0),
                )),
                events,
                ..Default::default()
            };
            eframe::App::raw_input_hook(&mut self.host, &self.ctx, &mut raw);
            let output = self.ctx.run_ui(raw, |ui| self.host.frame(ui));
            let texts = output
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) => Some((
                        text.galley.text().to_owned(),
                        text.visual_bounding_rect(),
                        clipped.clip_rect,
                    )),
                    _ => None,
                })
                .collect();
            let copied = output
                .platform_output
                .commands
                .iter()
                .find_map(|command| match command {
                    egui::OutputCommand::CopyText(text) => Some(text.clone()),
                    _ => None,
                });
            output.drop_without_applying_deltas();
            (texts, copied)
        }

        fn place(&mut self, start: &str) -> egui::Rect {
            self.place_and_clip(start).0
        }

        fn place_and_clip(&mut self, start: &str) -> (egui::Rect, egui::Rect) {
            let texts = self.frame(vec![]).0;
            let (_, place, clip) = texts
                .iter()
                .find(|(text, _, _)| text.starts_with(start))
                .unwrap_or_else(|| panic!("{start} is not painted: {texts:?}"));
            (*place, *clip)
        }

        fn button(&mut self, pos: egui::Pos2, pressed: bool) -> Option<String> {
            self.frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ])
            .1
        }
    }

    #[test]
    fn the_reason_an_app_did_not_open_can_be_selected() {
        let mut refused = Refused::new("unknown widget option");
        let text = refused.place("unknown widget");
        refused.button(text.left_center() + egui::vec2(1.0, 0.0), true);
        let end = text.right_center() - egui::vec2(1.0, 0.0);
        refused.frame(vec![egui::Event::PointerMoved(end)]);
        refused.button(end, false);
        let copied = refused.frame(vec![egui::Event::Copy]).1;
        assert_eq!(copied.as_deref(), Some("unknown widget option"));
    }

    #[test]
    fn the_reason_an_app_did_not_open_has_a_copy_button() {
        // Longer than the window, so the button must not be pushed out of it.
        let reason = "unknown widget option\n".repeat(60);
        let mut refused = Refused::new(&reason);
        let at = refused.place("Copy").center();
        let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 320.0));
        assert!(window.contains(at), "{at:?}");
        refused.button(at, true);
        assert_eq!(refused.button(at, false).as_deref(), Some(reason.as_str()));
    }

    #[test]
    fn a_long_reason_scrolls_to_its_end_under_the_copy_button() {
        // No line break at the end, so the last line has something to see.
        let reason = ["unknown widget option"; 60].join("\n");
        let mut refused = Refused::new(&reason);
        let button = refused.place("Copy");
        let (text, clip) = refused.place_and_clip("unknown widget");
        assert!(text.bottom() > clip.bottom(), "{text:?} {clip:?}");
        // Clear of the window's bottom edge, where the resize strip is.
        assert!(clip.bottom() < 320.0, "{clip:?}");
        refused.frame(vec![
            egui::Event::PointerMoved(egui::pos2(
                button.center().x,
                (button.bottom() + clip.bottom()) / 2.0,
            )),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -5000.0),
                modifiers: egui::Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            },
        ]);
        // The wheel is smoothed over several frames.
        for _ in 0..120 {
            refused.frame(vec![]);
        }
        // The last line is all inside the scroll area, and just above its end.
        let (text, clip) = refused.place_and_clip("unknown widget");
        assert!(text.bottom() <= clip.bottom(), "{text:?} {clip:?}");
        assert!(text.bottom() > clip.bottom() - 20.0, "{text:?} {clip:?}");
        assert_eq!(refused.place("Copy"), button);
    }

    #[test]
    fn a_reason_without_a_space_stays_inside_the_window() {
        // A path or a token can be wider than the window with nowhere to wrap.
        let mut refused = Refused::new(&format!("cannot open {}", "x".repeat(300)));
        let (text, clip) = refused.place_and_clip("cannot open");
        assert!(text.right() <= clip.right(), "{text:?} {clip:?}");
        assert!(text.right() <= 480.0, "{text:?}");
        assert!(text.height() > 40.0, "it did not wrap: {text:?}");
    }

    #[test]
    fn a_refused_callback_does_not_replace_the_first_error() {
        let app = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
        let mut bundle = super::Bundle::load(&app, &[]).unwrap();
        bundle.program.source = "raise(\"LAB\",\"first cause\")".into();
        let mut host = super::create(bundle, std::sync::Arc::new(|| {}));
        let ctx = egui::Context::default();
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while host.error.is_empty() {
            assert!(std::time::Instant::now() < limit, "the load never failed");
            std::thread::sleep(std::time::Duration::from_millis(5));
            host.pump(&ctx);
        }
        let first = host.error.clone();
        assert!(first.contains("first cause"), "{first}");
        assert!(!first.contains("behaviour_unavailable"), "{first}");
        for _ in 0..2 {
            host.dispatch(
                "bump".into(),
                serde_json::json!({}),
                Default::default(),
                None,
            );
            assert!(!host.inflight.is_empty(), "the event was not queued");
            while !host.inflight.is_empty() {
                assert!(std::time::Instant::now() < limit, "no refusal arrived");
                std::thread::sleep(std::time::Duration::from_millis(5));
                host.pump(&ctx);
            }
            assert_eq!(host.error, first);
        }
        assert_eq!(super::not_ready(&host.error)["message"], first.as_str());
    }

    #[test]
    fn retained_root_checks_metrics_even_without_a_publication() {
        let app = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
        let bundle = super::Bundle::load(&app, &[]).unwrap();
        let mut host = super::create(bundle, std::sync::Arc::new(|| {}));
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        host.model = serde_json::json!({"window_settings":{"window.decorations":"csd"}});
        let projected = host.projection(&host.model, &ctx);
        host.view.apply_model(projected).unwrap();
        assert!(host.host_fields_current(&ctx));
        ctx.global_style_mut(|style| style.spacing.item_spacing.y += 1.0);
        assert!(!host.host_fields_current(&ctx));
        let refreshed = host.projection(&host.model, &ctx);
        host.view.apply_model(refreshed).unwrap();
        assert!(host.host_fields_current(&ctx));
    }

    #[test]
    fn client_frame_gives_the_scene_the_full_viewport_width() {
        let app = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
        let bundle = super::Bundle::load(&app, &[]).unwrap();
        let mut host = super::create(bundle, std::sync::Arc::new(|| {}));
        host.ready = true;
        host.model = serde_json::json!({"window_settings":{"window.decorations":"csd"}});
        host.view = crate::view::SceneView::new(
            "---\nscene: 1\nname: full-width\ncitizen: calc\n---\n```mix\nroot:{widget:\"column\",fill:true,children:[\"body\"]}\nbody:{widget:\"text\",text:\"Body\"}\n```\n",
        )
        .unwrap();
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 240.0));
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            },
            |ui| host.frame(ui),
        )
        .drop_without_applying_deltas();
        assert!(host.window_frame.geometry.contains_key("window.resize.e"));
        assert_eq!(host.view.geometry["root"].x_range(), viewport.x_range());
    }

    #[test]
    fn map_focus_restore_and_remap_focus_notifications_are_not_presence() {
        let broker = test_broker::Broker::start();
        let supervisor = crate::terminal::session_actor::Supervisor::with_options(
            broker.options(),
            broker.url.clone(),
        )
        .unwrap();
        let native = supervisor.handle.clone();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
        let bundle = super::Bundle::load(&root, &[]).unwrap();
        let mut host = super::create(bundle, std::sync::Arc::new(|| {}));
        host.terminals.install_test_supervisor(supervisor);
        let ctx = egui::Context::default();
        // Initial map, comp.window.focus, restore and remap all arrive at
        // this boundary as WindowFocused(true); none carries human provenance.
        for cause in ["map", "comp.window.focus", "comp.window.restore", "remap"] {
            let mut raw = egui::RawInput {
                events: vec![egui::Event::WindowFocused(true)],
                ..Default::default()
            };
            eframe::App::raw_input_hook(&mut host, &ctx, &mut raw);
            assert_eq!(native.presence_for_test(), 0, "{cause}");
            assert!(native.never_minted(1), "{cause}");
        }
    }
    #[test]
    fn raw_input_hook_refreshes_scene_focus_before_the_next_batch() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
        let bundle = super::Bundle::load(&root, &[]).unwrap();
        let mut host = super::create(bundle, std::sync::Arc::new(|| {}));
        let ctx = egui::Context::default();
        for app in [true, false] {
            let mode = if app { "app" } else { "host" };
            host.view = crate::view::SceneView::new(&format!(
                "---\nscene: 1\nname: focus\ncitizen: focus\nkey_focus: \"{mode}\"\n---\n```mix\n{{root:{{widget:\"text\",text:\"Focus\"}}}}\n```\n"
            )).unwrap();
            // Simulate a scene accepted after the previous pass. No view is
            // drawn before this batch, and the cached policy is deliberately stale.
            crate::input::key_focus(&ctx, !app);
            let mut raw = egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            };
            eframe::App::raw_input_hook(&mut host, &ctx, &mut raw);
            ctx.run_ui(raw, |ui| {
                assert_eq!(crate::input::frame_app_focus(ui.ctx()), app);
                assert_eq!(ui.input(|i| i.key_pressed(egui::Key::Tab)), !app);
                let events = crate::input::scene_events(ui.ctx(), false, false, false);
                assert_eq!(events.len(), usize::from(app));
                if app {
                    assert_eq!(events[0].1["key"], "Tab");
                }
            })
            .drop_without_applying_deltas();
        }
    }

    // Verified against egui 0.37.0 context.rs: request_repaint_of calls
    // ContextImpl::request_repaint under Context::write, which invokes the
    // repaint callback synchronously. The start/completion handshake below
    // therefore brackets the registry push inside that Context write scope.
    fn registry_during_repaint(held_guard: bool) -> bool {
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::Duration;
        let ctx = egui::Context::default();
        for _ in 0..3 {
            ctx.run_ui(Default::default(), |_| {})
                .drop_without_applying_deltas();
        }
        let contexts = Arc::new(Mutex::new(vec![ctx.clone()]));
        let registry = contexts.clone();
        let (result_tx, result_rx) = mpsc::channel();
        let (join_tx, join_rx) = mpsc::channel();
        ctx.set_request_repaint_callback(move |_| {
            let registry = registry.clone();
            let (tx, rx) = mpsc::channel();
            let (start_tx, start_rx) = mpsc::channel();
            let user = std::thread::spawn(move || {
                start_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                // Same registry operation as setup, concurrent with wake.
                registry.lock().unwrap().push(egui::Context::default());
                let _ = tx.send(());
            });
            start_tx.send(()).unwrap();
            let completed = if held_guard {
                // Only the deliberately held-guard control uses a short
                // bound. Its user cannot complete until this callback exits.
                assert!(matches!(
                    rx.recv_timeout(Duration::from_millis(200)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ));
                false
            } else {
                // Completion must precede callback exit. Two seconds is a
                // hang backstop, not a timing discriminator for success.
                rx.recv_timeout(Duration::from_secs(2))
                    .expect("registry push did not complete inside repaint callback");
                true
            };
            result_tx.send(completed).unwrap();
            join_tx.send(user).unwrap();
        });
        let wake = if held_guard {
            Arc::new(move || {
                for ctx in contexts.lock().unwrap().iter() {
                    ctx.request_repaint();
                }
            }) as Arc<dyn Fn() + Send + Sync>
        } else {
            super::contexts_wake(contexts)
        };
        let worker = std::thread::spawn(move || wake());
        let completed = result_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        worker.join().unwrap();
        // The negative control releases both locks after its bounded wait;
        // no detached deadlock or delayed epaint detector panic remains.
        join_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .join()
            .unwrap();
        completed
    }

    #[test]
    fn wake_releases_registry_before_context_write() {
        assert!(registry_during_repaint(false));
    }

    #[test]
    fn held_registry_negative_control_times_out() {
        assert!(!registry_during_repaint(true));
    }

    #[test]
    fn terminal_damage_wakes_from_idle_and_during_a_pass() {
        use std::time::Duration;

        let ctx = egui::Context::default();
        let terminal = crate::terminal::Terminal::from_test_vt(80, 24, b"");
        terminal.set_wake(super::terminal_wake(ctx.clone()));
        for _ in 0..3 {
            ctx.run_ui(egui::RawInput::default(), |_| {})
                .drop_without_applying_deltas();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        ctx.set_request_repaint_callback(move |info| tx.send(info).unwrap());
        let damage = || {
            let listener = terminal.listener.clone();
            std::thread::spawn(move || listener.wake()).join().unwrap();
        };
        damage();
        for during_pass in [true, false] {
            // Like eframe's RequestRepaint handler, only run on a callback
            // for this pass (idle) or the one just finished (mid-pass).
            let request = rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert_eq!(request.viewport_id, egui::ViewportId::ROOT);
            assert_eq!(request.delay, Duration::from_nanos(1));
            let age = ctx.cumulative_pass_nr() - request.current_cumulative_pass_nr;
            assert_eq!(age, u64::from(!during_pass));
            let out = ctx.run_ui(egui::RawInput::default(), |_| {
                if during_pass {
                    damage();
                }
            });
            let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            out.drop_without_applying_deltas();
            let expected = if during_pass {
                request.delay
            } else {
                Duration::MAX
            };
            assert_eq!(delay, expected);
        }
        assert!(rx.try_recv().is_err());
        assert!(!ctx.has_requested_repaint());
    }

    #[test]
    fn worker_completion_during_child_pass_wakes_root_owner() {
        let ctx = egui::Context::default();
        for _ in 0..3 {
            ctx.run_ui(egui::RawInput::default(), |_| {})
                .drop_without_applying_deltas();
        }
        let wake = super::owner_wake(ctx.clone());
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = requests.clone();
        ctx.set_request_repaint_callback(move |request| {
            recorded.lock().unwrap().push(request.viewport_id);
        });
        let child = egui::ViewportId::from_hash_of("completion-child");
        let mut input = egui::RawInput {
            viewport_id: child,
            ..Default::default()
        };
        input.viewports.insert(child, Default::default());
        ctx.run_ui(input, |ui| {
            assert_eq!(ui.ctx().viewport_id(), child);
            requests.lock().unwrap().clear();
            let wake = wake.clone();
            std::thread::spawn(move || wake()).join().unwrap();
            assert_eq!(*requests.lock().unwrap(), vec![egui::ViewportId::ROOT]);
        })
        .drop_without_applying_deltas();
    }
}

#[cfg(test)]
#[path = "app_host_model_tests.rs"]
mod model_publication_tests;
