// SPDX-License-Identifier: MIT OR Apache-2.0
//! An anchored menu seat with no panel mode, page or reservation.
use super::*;
use comp_model::observation::{PLACEMENT_REQUESTED_TOPIC_SUFFIX, WINDOW_MENU_LAYER};
use scene::evaluator::{Compiled, DEFAULT_EVALUATOR, Limits};
use std::sync::{OnceLock, Weak};
use toolkit::menu::{self, Entry, Menu, Row};

const SOURCE: &str = include_str!("window_menu.mx");

fn policy() -> &'static (Arc<dyn Compiled>, Arc<dyn Compiled>) {
    static POLICY: OnceLock<(Arc<dyn Compiled>, Arc<dyn Compiled>)> = OnceLock::new();
    POLICY.get_or_init(|| {
        let (root, workspace) = SOURCE.split_once("\n\n").expect("window menu policy");
        (
            DEFAULT_EVALUATOR.compile(root).expect("window menu rows"),
            DEFAULT_EVALUATOR
                .compile(workspace)
                .expect("workspace menu row"),
        )
    })
}

#[derive(serde::Deserialize)]
struct Choice {
    label: String,
    command: Option<String>,
    index: Option<u32>,
    checked: Option<bool>,
    show: Option<bool>,
    remember: Option<bool>,
    #[serde(default)]
    workspaces: bool,
}

pub(super) struct Popup {
    output: String,
    anchor: egui::Pos2,
    requested_ms: f64,
    target: Value,
    menu: Menu,
    actions: Vec<(String, Value)>,
    citizen: Option<String>,
}

impl Popup {
    fn from_event(model: &Value) -> Result<Self, String> {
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
            let mut args = json!({});
            if let Some(index) = choice.index {
                args["index"] = json!(index);
            }
            if let Some(show) = choice.show {
                args["show"] = json!(show);
            }
            if let Some(remember) = choice.remember {
                args["remember"] = json!(remember);
            }
            actions.push((choice.command.unwrap_or_default(), args));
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
        let choices: Vec<Choice> = serde_json::from_value(
            root.eval(&globals, &limits)
                .map_err(|error| format!("menu policy: {error:?}"))?,
        )
        .map_err(|error| format!("menu rows: {error}"))?;
        let mut entries = Vec::new();
        for choice in choices {
            if choice.workspaces {
                let mut children = Vec::new();
                let names = model["workspaces"]
                    .as_array()
                    .ok_or("missing workspace list")?;
                for (index, name) in names.iter().enumerate() {
                    let index = index + 1;
                    let item = json!({"name":name,"index":index,"number":index.to_string()});
                    let value = workspace
                        .eval(&[globals[0], ("item", &item)], &limits)
                        .map_err(|error| format!("workspace policy: {error:?}"))?;
                    let choice = serde_json::from_value(value)
                        .map_err(|error| format!("workspace row: {error}"))?;
                    children.push(row(choice));
                }
                entries.push(Entry::Row(Row::submenu(choice.label, children)));
            } else {
                entries.push(row(choice));
            }
        }
        let anchor = &model["anchor"];
        Ok(Self {
            output: anchor["output"]
                .as_str()
                .ok_or("missing anchor output")?
                .to_owned(),
            anchor: egui::pos2(
                anchor["x"].as_f64().ok_or("invalid anchor x")? as f32,
                anchor["y"].as_f64().ok_or("invalid anchor y")? as f32,
            ),
            requested_ms: model["requested_ms"]
                .as_f64()
                .ok_or("missing request time")?,
            target: json!({
                "id": model["id"].as_u64().ok_or("missing window ID")?,
                "generation": model["generation"].as_u64().ok_or("missing window generation")?,
            }),
            menu: Menu {
                title: String::new(),
                entries,
            },
            actions,
            citizen: None,
        })
    }

    fn action(&self, pick: &str) -> Option<(String, Value)> {
        let (command, args) = self.actions.get(pick.parse::<usize>().ok()?)?;
        if command.is_empty() {
            return None;
        }
        let mut target = self.target.clone();
        target.as_object_mut()?.extend(args.as_object()?.clone());
        Some((command.clone(), target))
    }
}

/// Open the same output menu seat from a mounted scene. Commands return to
/// the scene's citizen with its original row identity and output.
pub(super) fn open_scene(
    state: &mut State,
    output: String,
    anchor: egui::Pos2,
    route: &view::Route,
    entries: Vec<Entry>,
) {
    let mut target =
        json!({"scene":route.scene,"node":route.node,"kind":"context","output":output});
    if let Some(item) = &route.item {
        target["item"] = item.clone();
    }
    state.window_menu = Some(Arc::new(Popup {
        output,
        anchor,
        requested_ms: 0.0,
        target,
        menu: Menu {
            title: String::new(),
            entries,
        },
        actions: Vec::new(),
        citizen: Some(route.citizen.clone()),
    }));
    state.wake_window_menu();
}

pub(super) fn dismiss_scene(state: &mut State, output: &str, scene: &str) -> bool {
    let Some(menu) = &state.window_menu else {
        return false;
    };
    if menu.citizen.is_none()
        || menu.target["scene"] != scene
        || state.resolve_output(Some(output)).as_ref() != Some(&menu.output)
    {
        return false;
    }
    state.window_menu = None;
    state.wake_window_menu();
    true
}

/// The existing shell connection delivers this topic beside its normal command
/// loop, so settings and panel replies cannot block painting a menu.
pub(super) fn delivery(
    state: &Shared,
    comp: &str,
    topic: &str,
    command: &bus::IncomingCommand,
) -> bool {
    if command.topic() != Some(topic) {
        return false;
    }
    let publisher = command.header("broker_service");
    let origin = command.header("broker_origin");
    if publisher != Some(comp) || origin != Some("local") {
        eprintln!(
            "INFO window menu refused: topic={topic} publisher={publisher:?} origin={origin:?}"
        );
        return true;
    }
    let popup = serde_json::from_str::<Value>(&command.body)
        .map_err(|error| format!("invalid event JSON: {error}"))
        .and_then(|body| match body["open"].as_bool() {
            Some(true) => Popup::from_event(&body).map(|popup| Some(Arc::new(popup))),
            Some(false) => Ok(None),
            None => Err("event has no open flag".into()),
        });
    match popup {
        Ok(popup) => {
            let mut shared = state.lock().unwrap();
            if popup.is_none()
                && shared
                    .window_menu
                    .as_ref()
                    .is_some_and(|current| current.citizen.is_some())
            {
                return true;
            }
            shared.window_menu = popup;
            shared.wake_window_menu();
        }
        Err(error) => eprintln!("INFO window menu refused: {error}"),
    }
    true
}

pub(super) fn topic(comp: &str) -> String {
    format!("{comp}.{PLACEMENT_REQUESTED_TOPIC_SUFFIX}")
}

#[derive(Default)]
struct Paint {
    popup: Weak<Popup>,
    opened: bool,
    submenu_started: Option<Instant>,
    look_revision: u64,
    top_inset: i32,
}

impl State {
    pub(super) fn wake_window_menu(&self) {
        if let Some(wake) = &self.window_menu_wake {
            wake();
        }
    }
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
        self.state.lock().unwrap().window_menu_wake = Some(wake);
    }

    fn setup(&mut self, ctx: &egui::Context) {
        toolkit::install(ctx, &toolkit::Theme::embedded());
    }

    fn presentation(&mut self, ctx: &egui::Context, info: &SurfaceInfo) -> LayerPresentation {
        let key = output_key(info);
        let shared = self.state.lock().unwrap();
        let paint = self.paint.entry(key.clone()).or_default();
        if paint.look_revision != shared.look_revision
            && let Some(look) = &shared.look
        {
            appearance::install(ctx, &look.theme, look.text_scale, false);
            paint.look_revision = shared.look_revision;
        }
        let visible = shared
            .window_menu
            .as_ref()
            .is_some_and(|popup| popup.output == key);
        if visible {
            let output = info.output.as_deref().unwrap_or("default");
            // This overlay ignores layer-shell reservations, including a docked bar.
            paint.top_inset = if shared
                .window_menu
                .as_ref()
                .is_some_and(|popup| popup.citizen.is_some())
            {
                0
            } else {
                shared.bar_inset(output, edges::Edge::Top, false)
            };
        }
        LayerPresentation {
            visible,
            margin: Some((paint.top_inset, 0, 0, 0)),
            ..Default::default()
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, info: &SurfaceInfo) {
        let started = Instant::now();
        let key = output_key(info);
        let popup = self.state.lock().unwrap().window_menu.clone();
        let Some(popup) = popup.filter(|popup| popup.output == key) else {
            return;
        };
        let paint = self.paint.entry(key).or_default();
        let identity = Arc::downgrade(&popup);
        let opening = !paint.popup.ptr_eq(&identity);
        if opening {
            paint.popup = identity;
            paint.opened = false;
            paint.submenu_started = None;
        }
        let before = menu::painted_levels(ui.ctx());
        let local_anchor = popup.anchor - egui::vec2(0.0, paint.top_inset as f32);
        let anchor = (local_anchor.to_vec2() / ui.ctx().zoom_factor()).to_pos2();
        let picked = menu::context_at(ui, &popup.menu, anchor, opening);
        if menu::painted_levels(ui.ctx()) > 1 && before < 2 {
            paint.submenu_started = Some(started);
        }
        if !menu::is_open(ui.ctx())
            || ui.input(|i| i.events.contains(&egui::Event::WindowFocused(false)))
        {
            let mut shared = self.state.lock().unwrap();
            if shared
                .window_menu
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &popup))
            {
                shared.window_menu = None;
                shared.wake_window_menu();
                if let Some(id) = picked.as_deref() {
                    let action = if let Some(citizen) = &popup.citizen {
                        Some((citizen.clone(), id.to_owned(), popup.target.clone()))
                    } else {
                        popup
                            .action(id)
                            .map(|(command, body)| (self.comp.clone(), command, body))
                    };
                    if let Some((citizen, command, body)) = action {
                        let event = if popup.citizen.is_some() {
                            Outgoing::SceneInput(citizen, command, body, "bus", None)
                        } else {
                            Outgoing::Fire(citizen, command, body)
                        };
                        let _ = self.send.send(event);
                    }
                }
            }
            ui.ctx().request_discard("dismissed window menu");
        }
    }

    fn presented(&mut self, info: &SurfaceInfo) {
        let key = output_key(info);
        let shared = self.state.lock().unwrap();
        let Some(popup) = shared
            .window_menu
            .as_ref()
            .filter(|popup| popup.output == key)
        else {
            return;
        };
        let Some(paint) = self
            .paint
            .get_mut(&key)
            .filter(|paint| paint.popup.ptr_eq(&Arc::downgrade(popup)))
        else {
            return;
        };
        if !paint.opened {
            paint.opened = true;
            if popup.citizen.is_none()
                && let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            {
                let elapsed = now.as_secs_f64() * 1000.0 - popup.requested_ms;
                eprintln!("VIU_WINDOW_MENU_OPEN_PAINT_MS={elapsed:.3}");
            }
        }
        if let Some(started) = paint.submenu_started.take() {
            let elapsed = started.elapsed().as_secs_f64() * 1000.0;
            eprintln!("VIU_WINDOW_MENU_SUBMENU_PAINT_MS={elapsed:.3}");
        }
    }

    fn removed(&mut self, _: &egui::Context, info: &SurfaceInfo) {
        let key = output_key(info);
        self.paint.remove(&key);
        let mut shared = self.state.lock().unwrap();
        if shared
            .window_menu
            .as_ref()
            .is_some_and(|popup| popup.output == key)
        {
            eprintln!("INFO window menu dismissed: output {key} was removed");
            shared.window_menu = None;
        }
    }
}

pub(super) fn start(
    state: Shared,
    comp: String,
    send: tokio::sync::mpsc::UnboundedSender<Outgoing>,
) -> std::thread::JoinHandle<()> {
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
        if let Err(error) = layer::run(
            options,
            Program {
                state,
                comp,
                send,
                paint: BTreeMap::new(),
            },
        ) {
            eprintln!("viu window menu: {error}");
            std::process::exit(1);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_bar_rows_send_the_choice_to_the_window_generation() {
        let event = open_event("comp.window.menu.changed", 20);
        let mut model: Value = serde_json::from_str(&event.body).unwrap();
        let row = |popup: &Popup, label| {
            popup
                .menu
                .entries
                .iter()
                .find_map(|entry| match entry {
                    Entry::Row(row) if row.label == label => Some(row.clone()),
                    _ => None,
                })
                .unwrap()
        };
        for (state, label, show) in [
            ("shown", "Hide title bar", false),
            ("hidden", "Show title bar", true),
        ] {
            model["title_bar"] = json!(state);
            model["title_bar_app_hidden"] = json!(show);
            let popup = Popup::from_event(&model).unwrap();
            let toggle = row(&popup, label);
            assert!(toggle.enabled);
            let remember = row(&popup, "Always hide for this app");
            assert_eq!(remember.checked, Some(show));
            for (item, remember) in [(toggle, false), (remember, true)] {
                let id = item.id.unwrap();
                let (command, args) = popup.action(id.as_ref()).unwrap();
                assert_eq!(command, "comp.window.decorations");
                assert_eq!(args["id"], 7);
                assert_eq!(args["generation"], 3);
                assert_eq!(args["show"], show);
                assert_eq!(args.get("remember").is_some(), remember);
            }
        }
        model["title_bar"] = json!("client");
        model["title_bar_reason"] = json!("This app draws its own title bar");
        model["title_bar_app_reason"] = model["title_bar_reason"].clone();
        let popup = Popup::from_event(&model).unwrap();
        assert!(!row(&popup, "This app draws its own title bar").enabled);
        assert!(!row(&popup, "Always hide for this app").enabled);
    }

    fn label(shape: &egui::Shape, text: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(shape) if shape.galley.text() == text => {
                Some(egui::Rect::from_min_size(shape.pos, shape.galley.size()))
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| label(shape, text)),
            _ => None,
        }
    }

    fn open_event(topic: &str, y: i32) -> bus::IncomingCommand {
        bus::IncomingCommand {
            generation: 1,
            from: "comp".into(),
            command: PLACEMENT_REQUESTED_TOPIC_SUFFIX.into(),
            id: None,
            args: Value::Null,
            body: json!({
                "open":true,"id":7,"generation":3,"event_seq":1,"requested_ms":0.0,
                "keep_above":true,"all_workspaces":false,"maximized":true,
                "workspaces":["", "Work", "Mail"],"window_workspace":2,"current_workspace":1,
                "anchor":{"x":45,"y":y,"output":"o_test"}
            })
            .to_string(),
            headers: BTreeMap::from([
                ("topic".into(), topic.into()),
                ("broker_origin".into(), "local".into()),
                ("broker_service".into(), "comp".into()),
            ]),
        }
    }

    fn mount_scene(state: &mut State, output: &str, source: &str) {
        let output = comp_model::snapshot::output_key(output);
        state
            .store
            .request_mounted(
                SceneCommand::Load,
                "",
                &json!({"source": source}),
                Some(&SceneMount {
                    output: &output,
                    owner: "scenes",
                    accepted_at: 1,
                }),
            )
            .unwrap();
    }

    fn panel_program(state: &Shared, edge: &str) -> super::super::Program {
        let (send, _) = tokio::sync::mpsc::unbounded_channel();
        super::super::Program {
            edge: edge.into(),
            state: state.clone(),
            send,
            views: BTreeMap::new(),
            last: BTreeMap::new(),
            cold: false,
            surface_origins: BTreeMap::new(),
            cold_frame: false,
        }
    }

    fn top_bar(output: &str, height: u32, mode: PanelMode, gap: i32) -> (Shared, i32, i32) {
        let mut state = State::new();
        state.outputs = json!({
            "o_test":{"name":"test","width":1280,"height":height},
            "o_other":{"name":"other","width":1280,"height":height},
        });
        state.preferences =
            crate::preferences::Preferences::prepare(&crate::preferences::panels_of(&[
                ("shell.panels.top.enabled", json!(true)),
                ("shell.panels.top.autohide", json!(true)),
                ("shell.panels.top.gap", json!(gap > 0)),
                ("window.gaps", json!(gap)),
            ]))
            .unwrap();
        mount_scene(
            &mut state,
            output,
            include_str!("../../../../share/scenes/topbar/scene.mix"),
        );
        state.input(output, "top", PanelInput::SetMode(mode));
        state.started -= Duration::from_secs(1);
        let state = Arc::new(Mutex::new(state));
        let info = SurfaceInfo {
            output: Some(output.into()),
            width: 1280,
            height,
            scale: 2.5,
        };
        let bar = panel_program(&state, "top").presentation(&egui::Context::default(), &info);
        assert_eq!(bar.visible, mode != PanelMode::Hidden);
        let top = bar.margin.unwrap().0;
        let zone = bar.exclusive_zone.unwrap();
        if bar.visible {
            assert_eq!(top, gap);
            let height = bar.size.unwrap().1;
            assert!(height >= 36);
            (
                state,
                top + height as i32,
                if zone > 0 { top + zone } else { 0 },
            )
        } else {
            (state, 0, 0)
        }
    }

    fn painted_rows<const N: usize>(
        program: &mut impl LayerProgram,
        ctx: &egui::Context,
        info: &SurfaceInfo,
        top: i32,
        labels: [&str; N],
    ) -> [egui::Rect; N] {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(info.width as f32, info.height as f32),
            )),
            ..Default::default()
        };
        raw.viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(info.scale);
        let mut frame = ctx.run_ui(raw, |ui| program.show(ui, info));
        frame.textures_delta.clear();
        labels.map(|text| {
            let (bounds, clip) = frame
                .shapes
                .iter()
                .find_map(|shape| label(&shape.shape, text).map(|r| (r, shape.clip_rect)))
                .unwrap_or_else(|| panic!("{text} missing from paint"));
            assert!(clip.contains_rect(bounds), "{text} clipped at {bounds:?}");
            let zoom = ctx.zoom_factor();
            let origin = egui::vec2(0.0, top as f32);
            egui::Rect::from_min_max(bounds.min * zoom + origin, bounds.max * zoom + origin)
        })
    }

    fn menu_rows(state: Shared, height: u32, anchor_y: i32) -> (i32, [egui::Rect; 3]) {
        let (send, _) = tokio::sync::mpsc::unbounded_channel();
        let topic = topic("comp");
        assert!(delivery(
            &state,
            "comp",
            &topic,
            &open_event(&topic, anchor_y)
        ));
        let mut program = Program {
            state,
            comp: "comp".into(),
            send,
            paint: BTreeMap::new(),
        };
        let ctx = egui::Context::default();
        program.setup(&ctx);
        let mut info = SurfaceInfo {
            output: Some("test".into()),
            width: 1280,
            height,
            scale: 2.5,
        };
        let presentation = program.presentation(&ctx, &info);
        assert!(presentation.visible);
        // The menu overlay ignores exclusive zones. Apply its layer-shell margins.
        let (top, _, bottom, _) = presentation.margin.unwrap();
        info.height -= (top + bottom) as u32;
        (
            top,
            painted_rows(
                &mut program,
                &ctx,
                &info,
                top,
                ["Keep above", "On all workspaces", "Close"],
            ),
        )
    }

    #[test]
    fn window_menu_rows_clear_the_top_bar_with_a_gap() {
        for mode in [PanelMode::Hidden, PanelMode::Pinned, PanelMode::Docked] {
            let (state, bar_bottom, _) = top_bar("test", 720, mode, 16);
            let (top, rows) = menu_rows(state, 720, 0);
            for row in rows {
                assert!(
                    row.top() >= bar_bottom as f32,
                    "{mode:?}: {row:?}, bar ends at {bar_bottom}"
                );
            }
            assert_eq!(top, bar_bottom, "{mode:?}: menu surface origin");
        }
    }

    #[test]
    fn window_menu_near_the_bottom_stays_on_a_short_output() {
        let height = 320;
        let (state, bar_bottom, _) = top_bar("test", height, PanelMode::Pinned, 16);
        let (_, rows) = menu_rows(state, height, height as i32 - 4);
        for row in rows {
            assert!(
                row.top() >= bar_bottom as f32 && row.bottom() <= height as f32,
                "{row:?}"
            );
        }
    }

    #[test]
    fn window_menu_ignores_a_bar_on_another_output() {
        let (state, bar_bottom, _) = top_bar("other", 720, PanelMode::Pinned, 16);
        assert!(bar_bottom > 0);
        let (top, rows) = menu_rows(state, 720, 0);
        let (hidden, _, _) = top_bar("test", 720, PanelMode::Hidden, 16);
        assert_eq!((top, rows), menu_rows(hidden, 720, 0));
        assert_eq!(top, 0);
    }

    #[test]
    fn window_menu_keeps_its_anchor_below_a_pinned_bar() {
        let (pinned, bar_bottom, _) = top_bar("test", 720, PanelMode::Pinned, 16);
        let (hidden, _, _) = top_bar("test", 720, PanelMode::Hidden, 16);
        let anchor = bar_bottom + 30;
        assert_eq!(
            menu_rows(pinned, 720, anchor).1,
            menu_rows(hidden, 720, anchor).1
        );
    }

    #[test]
    fn held_left_popup_clears_the_top_bar_once() {
        let mut hidden_row = None;
        for mode in [PanelMode::Hidden, PanelMode::Pinned, PanelMode::Docked] {
            let (state, bar_bottom, reserved) = top_bar("test", 720, mode, 16);
            {
                let mut shared = state.lock().unwrap();
                mount_scene(
                    &mut shared,
                    "test",
                    include_str!("../../../../share/scenes/launcher/scene.mix"),
                );
                shared.holds.insert(
                    ("test".into(), "left".into()),
                    super::super::PanelHold {
                        owner: "scenes".into(),
                        page: Some("scene-launcher".into()),
                        anchor: None,
                        opened_at: 1,
                    },
                );
                shared.input("test", "left", PanelInput::Hold(true));
                shared.started -= Duration::from_secs(1);
            }
            let mut program = panel_program(&state, "left");
            let ctx = egui::Context::default();
            program.setup(&ctx);
            let mut info = SurfaceInfo {
                output: Some("test".into()),
                width: 440,
                height: 720,
                scale: 2.5,
            };
            let presentation = program.presentation(&ctx, &info);
            assert!(presentation.visible);
            let (top, _, bottom, _) = presentation.margin.unwrap();
            let origin = top + reserved;
            assert_eq!(origin, bar_bottom, "{mode:?}: popup surface origin");
            info.height -= (origin + bottom) as u32;
            let [row] = painted_rows(&mut program, &ctx, &info, origin, ["Applications"]);
            let baseline = *hidden_row.get_or_insert(row.top());
            assert_eq!(
                row.top(),
                baseline + bar_bottom as f32,
                "{mode:?}: first painted row"
            );
        }
    }

    #[test]
    fn window_menu_paints_both_levels_from_one_event() {
        let state = Arc::new(Mutex::new(State::new()));
        let (send, mut outgoing) = tokio::sync::mpsc::unbounded_channel();
        let mut program = Program {
            state: state.clone(),
            comp: "comp".into(),
            send,
            paint: BTreeMap::new(),
        };
        let ctx = egui::Context::default();
        program.setup(&ctx);
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 1280,
            height: 720,
            scale: 1.0,
        };
        let input = |time, events| egui::RawInput {
            time: Some(time),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280., 720.),
            )),
            events,
            ..Default::default()
        };
        // Fonts and surface setup are complete before the compositor event.
        ctx.run_ui(input(0., vec![]), |_| {})
            .drop_without_applying_deltas();
        let topic = topic("comp");
        let mut event = open_event(&topic, 80);
        let _ = policy();
        let start = Instant::now();
        assert!(delivery(&state, "comp", &topic, &event));
        assert!(program.presentation(&ctx, &info).visible);
        {
            let shared = state.lock().unwrap();
            let popup = shared.window_menu.as_ref().unwrap();
            let Entry::Row(workspaces) = &popup.menu.entries[2] else {
                panic!("workspace submenu missing");
            };
            let rows: Vec<_> = workspaces
                .children
                .iter()
                .map(|entry| match entry {
                    Entry::Row(row) => (row.label.as_str(), row.checked),
                    _ => panic!("expected a workspace row"),
                })
                .collect();
            assert_eq!(
                rows,
                [
                    ("Workspace 1", Some(false)),
                    ("Work", Some(true)),
                    ("Mail", Some(false))
                ]
            );
        }
        let first = ctx.run_ui(input(1., vec![]), |ui| program.show(ui, &info));
        let open_ms = start.elapsed().as_secs_f64() * 1000.0;
        let position = |out: &egui::FullOutput, text| {
            out.shapes
                .iter()
                .find_map(|shape| label(&shape.shape, text))
                .unwrap_or_else(|| panic!("{text} missing from paint"))
                .center()
        };
        let move_to = position(&first, "Move to workspace");
        position(&first, "Restore");
        first.drop_without_applying_deltas();
        let start = Instant::now();
        let second = ctx.run_ui(
            input(1.016, vec![egui::Event::PointerMoved(move_to)]),
            |ui| program.show(ui, &info),
        );
        let submenu_ms = start.elapsed().as_secs_f64() * 1000.0;
        position(&second, "Workspace 1");
        position(&second, "Work");
        let mail = position(&second, "Mail");
        second.drop_without_applying_deltas();
        assert!(
            outgoing.try_recv().is_err(),
            "opening either level sends no command"
        );
        println!("WINDOW_MENU_RENDER open_ms={open_ms:.3} submenu_ms={submenu_ms:.3}");
        // Painting both levels from one event is proved structurally above.
        // Wall-clock time in a debug build under the parallel test pool is
        // not a latency measurement (62.65 ms seen on #719's gate), so only a
        // gross ceiling stays here; the desk measures real paint latency
        // through VIU_WINDOW_MENU_OPEN_PAINT_MS / _SUBMENU_PAINT_MS.
        assert!(
            open_ms < 500. && submenu_ms < 500.,
            "window menu paint stalled: open {open_ms:.3} ms, submenu {submenu_ms:.3} ms"
        );

        for (time, events) in [
            (1.032, vec![egui::Event::PointerMoved(mail)]),
            (
                1.048,
                vec![egui::Event::PointerButton {
                    pos: mail,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                }],
            ),
            (
                1.064,
                vec![egui::Event::PointerButton {
                    pos: mail,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                }],
            ),
        ] {
            ctx.run_ui(input(time, events), |ui| program.show(ui, &info))
                .drop_without_applying_deltas();
        }
        match outgoing
            .try_recv()
            .expect("picking Mail must send a window action")
        {
            Outgoing::Fire(service, command, args) => {
                assert_eq!(service, "comp");
                assert_eq!(command, "comp.window.send_to_workspace");
                assert_eq!(args, json!({"id":7,"generation":3,"index":3}));
            }
            _ => panic!("expected a compositor window action"),
        }
        assert!(outgoing.try_recv().is_err());
        assert!(!program.presentation(&ctx, &info).visible);

        let panel_state = state.lock().unwrap().panel_snapshot("o_test");
        let owner = event.headers.remove("broker_service").unwrap();
        assert!(delivery(&state, "comp", &topic, &event));
        assert!(!program.presentation(&ctx, &info).visible);
        event.headers.insert("broker_service".into(), owner);
        assert!(delivery(&state, "comp", &topic, &event));
        assert!(program.presentation(&ctx, &info).visible);
        event.body = json!({"open":false,"id":7,"event_seq":2}).to_string();
        assert!(delivery(&state, "comp", &topic, &event));
        assert!(!program.presentation(&ctx, &info).visible);
        assert_eq!(state.lock().unwrap().panel_snapshot("o_test"), panel_state);
    }
}
