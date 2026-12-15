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
    #[serde(default)]
    workspaces: bool,
}

pub(super) struct Popup {
    output: String,
    anchor: egui::Pos2,
    requested_ms: f64,
    target: Value,
    menu: Menu,
    actions: Vec<(String, Option<u32>)>,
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
            paint.top_inset = shared.bar_inset(output, edges::Edge::Top, false);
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
        let picked = menu::anchored_picked(ui, &popup.menu, anchor, opening);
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
                if let Some((command, body)) = picked.as_deref().and_then(|id| popup.action(id)) {
                    let _ = self
                        .send
                        .send(Outgoing::Fire(self.comp.clone(), command, body));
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
            if let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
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

    #[test]
    fn window_menu_rows_clear_the_top_bar() {
        for mode in [PanelMode::Hidden, PanelMode::Pinned, PanelMode::Docked] {
            let mut shared = State::new();
            shared.outputs = json!({"o_test":{"name":"test","width":1280,"height":720}});
            shared
                .store
                .request_mounted(
                    SceneCommand::Load,
                    "",
                    &json!({"source": include_str!("../../../../share/scenes/topbar/scene.mix")}),
                    Some(&SceneMount {
                        output: "o_test",
                        owner: "scenes",
                        accepted_at: 1,
                    }),
                )
                .unwrap();
            shared.input("test", "top", PanelInput::SetMode(mode));
            shared.started -= Duration::from_secs(1);
            let state = Arc::new(Mutex::new(shared));
            let (send, _) = tokio::sync::mpsc::unbounded_channel();
            let mut bar = super::super::Program {
                edge: "top".into(),
                state: state.clone(),
                send: send.clone(),
                views: BTreeMap::new(),
                last: BTreeMap::new(),
                cold: false,
                cold_frame: false,
            };
            let mut info = SurfaceInfo {
                output: Some("test".into()),
                width: 1280,
                height: 720,
                scale: 2.5,
            };
            let bar = bar.presentation(&egui::Context::default(), &info);
            assert_eq!(bar.visible, mode != PanelMode::Hidden);
            let bar_bottom = if bar.visible {
                let height = bar.size.unwrap().1;
                assert!(height >= 36);
                bar.margin.unwrap().0 + height as i32
            } else {
                0
            };

            let mut program = Program {
                state: state.clone(),
                comp: "comp".into(),
                send,
                paint: BTreeMap::new(),
            };
            let ctx = egui::Context::default();
            program.setup(&ctx);
            let topic = topic("comp");
            assert!(delivery(&state, "comp", &topic, &open_event(&topic, 0)));
            let presentation = program.presentation(&ctx, &info);
            assert!(presentation.visible);
            // The menu layer ignores exclusive zones. Apply its own margins
            // to the full output as the layer-shell configure would.
            let (top, _, bottom, _) = presentation.margin.unwrap_or_default();
            info.height -= (top + bottom) as u32;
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
            let mut frame = ctx.run_ui(raw, |ui| program.show(ui, &info));
            frame.textures_delta.clear();
            for text in ["Keep above", "On all workspaces"] {
                let (bounds, clip) = frame
                    .shapes
                    .iter()
                    .find_map(|shape| label(&shape.shape, text).map(|r| (r, shape.clip_rect)))
                    .unwrap_or_else(|| panic!("{mode:?}: {text} missing from paint"));
                assert!(clip.contains_rect(bounds), "{mode:?}: {text} clipped");
                let y = bounds.top() * ctx.zoom_factor() + top as f32;
                assert!(
                    y >= bar_bottom as f32,
                    "{mode:?}: {text} at {y}, bar ends at {bar_bottom}"
                );
            }
            assert_eq!(top, bar_bottom, "{mode:?}: menu surface origin");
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
