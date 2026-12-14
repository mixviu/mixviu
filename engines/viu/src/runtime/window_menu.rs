// SPDX-License-Identifier: MIT OR Apache-2.0
//! An anchored menu seat with no panel mode, page or reservation.
use super::*;
use comp_model::observation::{PLACEMENT_REQUESTED_TOPIC_SUFFIX, WINDOW_MENU_LAYER};
use scene::evaluator::{Compiled, DEFAULT_EVALUATOR, Limits};
use std::sync::OnceLock;
use toolkit::menu::{self, Entry, Menu, Row};

const SOURCE: &str = include_str!("../../../../share/scenes/placement/menu.mix");

fn policy() -> &'static (Arc<dyn Compiled>, Arc<dyn Compiled>) {
    static POLICY: OnceLock<(Arc<dyn Compiled>, Arc<dyn Compiled>)> = OnceLock::new();
    POLICY.get_or_init(|| {
        let (root, workspace) = SOURCE.split_once("\n\n").expect("window menu policy");
        (
            DEFAULT_EVALUATOR.compile(root).expect("window menu rows"),
            DEFAULT_EVALUATOR.compile(workspace).expect("workspace menu row"),
        )
    })
}

#[derive(serde::Deserialize)]
struct Choice {
    label: String,
    command: Option<String>,
    index: Option<u32>,
    checked: Option<bool>,
    #[serde(default)]
    workspaces: bool,
}

pub(super) struct Popup {
    seq: u64,
    output: String,
    anchor: egui::Pos2,
    requested_ms: f64,
    target: Value,
    menu: Menu,
    actions: Vec<(String, Option<u32>)>,
}

impl Popup {
    fn from_event(model: &Value) -> Option<Self> {
        let (root, workspace) = policy();
        let limits = Limits {
            max_string_len: 4096,
            max_list_len: 256,
            max_map_len: 64,
            time_limit: Duration::from_millis(4),
        };
        let mut actions = Vec::new();
        let mut row = |choice: Choice| {
            let id = actions.len().to_string();
            let enabled = choice.command.is_some();
            actions.push((choice.command.unwrap_or_default(), choice.index));
            Entry::Row(Row {
                id: Some(id.into()),
                label: choice.label,
                shortcut: None,
                enabled,
                checked: choice.checked,
                children: Vec::new(),
            })
        };
        let globals = [("model", model)];
        let choices: Vec<Choice> = serde_json::from_value(root.eval(&globals, &limits).ok()?).ok()?;
        let mut entries = Vec::new();
        for choice in choices {
            if choice.workspaces {
                let mut children = Vec::new();
                for (index, name) in model["workspaces"].as_array()?.iter().enumerate() {
                    let index = index + 1;
                    let item = json!({"name":name,"index":index,"number":index.to_string()});
                    let value = workspace.eval(&[globals[0], ("item", &item)], &limits).ok()?;
                    children.push(row(serde_json::from_value(value).ok()?));
                }
                entries.push(Entry::Row(Row::submenu(choice.label, children)));
            } else {
                entries.push(row(choice));
            }
        }
        let anchor = &model["anchor"];
        Some(Self {
            seq: model["event_seq"].as_u64()?,
            output: anchor["output"].as_str()?.to_owned(),
            anchor: egui::pos2(anchor["x"].as_f64()? as f32, anchor["y"].as_f64()? as f32),
            requested_ms: model["requested_ms"].as_f64()?,
            target: json!({"id": model["id"].as_u64()?, "generation": model["generation"].as_u64()?}),
            menu: Menu { title: String::new(), entries },
            actions,
        })
    }

    fn action(&self, pick: &str) -> Option<(String, Value)> {
        let (command, index) = self.actions.get(pick.parse::<usize>().ok()?)?;
        let mut target = self.target.clone();
        if let Some(index) = index {
            target["index"] = json!(index);
        }
        Some((command.clone(), target))
    }
}

/// The existing shell connection delivers this topic beside its normal command
/// loop, so settings and panel replies cannot block painting a menu.
pub(super) fn delivery(state: &Shared, comp: &str, topic: &str, command: &bus::IncomingCommand) -> bool {
    if command.topic() != Some(topic) {
        return false;
    }
    if command.header("broker_service") == Some(comp) && command.header("broker_origin") == Some("local") {
        let popup = serde_json::from_str::<Value>(&command.body).ok().and_then(|body| {
            (body["open"] == true).then(|| Popup::from_event(&body)).flatten()
        });
        let mut shared = state.lock().unwrap();
        shared.window_menu = popup.map(Arc::new);
        shared.wake();
    }
    true
}

pub(super) fn topic(comp: &str) -> String {
    format!("{comp}.{PLACEMENT_REQUESTED_TOPIC_SUFFIX}")
}

#[derive(Default)]
struct Paint {
    seq: Option<u64>,
    opened: bool,
    submenu_started: Option<Instant>,
    look_revision: u64,
}

struct Program {
    state: Shared,
    comp: String,
    send: tokio::sync::mpsc::UnboundedSender<Outgoing>,
    paint: BTreeMap<String, Paint>,
}

fn output_key(info: &SurfaceInfo) -> String {
    comp_model::snapshot::output_key(info.output.as_deref().unwrap_or_default())
}

impl LayerProgram for Program {
    fn set_waker(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.state.lock().unwrap().wakes.push(wake);
    }

    fn setup(&mut self, ctx: &egui::Context) {
        toolkit::install(ctx, &toolkit::Theme::embedded());
    }

    fn presentation(&mut self, _: &egui::Context, info: &SurfaceInfo) -> LayerPresentation {
        let key = output_key(info);
        LayerPresentation {
            visible: self.state.lock().unwrap().window_menu.as_ref().is_some_and(|popup| popup.output == key),
            ..Default::default()
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, info: &SurfaceInfo) {
        let started = Instant::now();
        let key = output_key(info);
        let (popup, look, revision) = {
            let shared = self.state.lock().unwrap();
            (shared.window_menu.clone(), shared.look.clone(), shared.look_revision)
        };
        let Some(popup) = popup.filter(|popup| popup.output == key) else { return };
        let paint = self.paint.entry(key).or_default();
        if paint.look_revision != revision && let Some(look) = look {
            appearance::install(ui.ctx(), &look.theme, look.text_scale, false);
            paint.look_revision = revision;
        }
        let opening = paint.seq != Some(popup.seq);
        if opening {
            paint.seq = Some(popup.seq);
            paint.opened = false;
            paint.submenu_started = None;
        }
        let before = menu::painted_levels(ui.ctx());
        let anchor = (popup.anchor.to_vec2() / ui.ctx().zoom_factor()).to_pos2();
        let picked = menu::anchored_picked(ui, &popup.menu, anchor, opening);
        if menu::painted_levels(ui.ctx()) > 1 && before < 2 {
            paint.submenu_started = Some(started);
        }
        if !menu::is_open(ui.ctx()) || ui.input(|i| i.events.contains(&egui::Event::WindowFocused(false))) {
            let mut shared = self.state.lock().unwrap();
            if shared.window_menu.as_ref().is_some_and(|current| Arc::ptr_eq(current, &popup)) {
                shared.window_menu = None;
                shared.wake();
                if let Some((command, body)) = picked.as_deref().and_then(|id| popup.action(id)) {
                    let _ = self.send.send(Outgoing::Fire(self.comp.clone(), command, body));
                }
            }
            ui.ctx().request_discard("dismissed window menu");
        }
    }

    fn presented(&mut self, info: &SurfaceInfo) {
        let key = output_key(info);
        let shared = self.state.lock().unwrap();
        let Some(popup) = shared.window_menu.as_ref().filter(|popup| popup.output == key) else { return };
        let Some(paint) = self.paint.get_mut(&key).filter(|paint| paint.seq == Some(popup.seq)) else { return };
        if !paint.opened {
            paint.opened = true;
            if let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
                tracing::info!(ms = now.as_secs_f64() * 1000.0 - popup.requested_ms, "window menu first paint");
            }
        }
        if let Some(started) = paint.submenu_started.take() {
            tracing::info!(ms = started.elapsed().as_secs_f64() * 1000.0, "window menu submenu paint");
        }
    }

    fn removed(&mut self, _: &egui::Context, info: &SurfaceInfo) {
        let key = output_key(info);
        self.paint.remove(&key);
        let mut shared = self.state.lock().unwrap();
        if shared.window_menu.as_ref().is_some_and(|popup| popup.output == key) {
            shared.window_menu = None;
        }
    }
}

pub(super) fn start(state: Shared, comp: String, send: tokio::sync::mpsc::UnboundedSender<Outgoing>) -> std::thread::JoinHandle<()> {
    let _ = policy();
    std::thread::spawn(move || {
        let options = LayerOptions {
            namespace: WINDOW_MENU_LAYER.into(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            keyboard: KeyboardInteractivity::None,
            exclusive_zone: -1,
            size: (0, 0),
            outputs: Outputs::Each,
        };
        if let Err(error) = layer::run(options, Program { state, comp, send, paint: BTreeMap::new() }) {
            eprintln!("viu window menu: {error}");
            std::process::exit(1);
        }
    })
}
