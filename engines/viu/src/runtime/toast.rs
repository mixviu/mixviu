// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native presentation of the existing Mix-authored toast seat.
use super::*;

const MARGIN: i32 = 16;
const NOTES_FADE: Duration = Duration::from_millis(200);

pub(super) struct NotesReveal {
    note_id: u64,
    requested: Instant,
    ready: Option<Instant>,
}

pub(super) fn begin_handover(state: &mut State, output: &str) {
    let Some(seat) = state.store.toast_seat().filter(|seat| {
        seat.scene == "toast"
            && (seat.output == output || seat.output == comp_model::snapshot::output_key(output))
    }) else {
        return;
    };
    if let Some(note_id) = state
        .store
        .scene(&seat.scene)
        .and_then(|entry| entry.tree().model["id"].as_u64())
        .filter(|id| *id > 0)
    {
        state.notes_reveals.insert(
            output.into(),
            NotesReveal {
                note_id,
                requested: Instant::now(),
                ready: None,
            },
        );
    }
}

pub(super) fn advance_handover(state: &mut State, output: &str, ctx: &egui::Context) {
    let Some(snap) = state.notes_motion(output) else {
        state.notes_reveals.remove(output);
        return;
    };
    let Some(fade) = state.notes_reveals.get_mut(output) else {
        return;
    };
    if fade.ready.is_none() && snap.target_fraction > 0.0 {
        let first_id = state
            .store
            .scene("notes")
            .and_then(|entry| entry.tree().model["rows"][0]["id"].as_str())
            .and_then(|id| id.parse().ok());
        // Give the Mix behaviour time to place the toast's notification at
        // the top. The panel can still open if the notification has vanished.
        if first_id == Some(fade.note_id) || fade.requested.elapsed() >= Duration::from_millis(300)
        {
            fade.ready = Some(Instant::now());
        }
    }
    if fade.ready.is_some_and(|start| start.elapsed() >= NOTES_FADE) {
        state.notes_reveals.remove(output);
    } else {
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

pub(super) fn notes_fraction(state: &State, output: &str, snap: &edges::PanelSnapshot) -> f32 {
    state
        .notes_reveals
        .get(output)
        .map_or(snap.visible_fraction, |fade| {
            let progress = fade.ready.map_or(0.0, |start| {
                start.elapsed().as_secs_f32() / NOTES_FADE.as_secs_f32()
            });
            progress.min(snap.visible_fraction)
        })
}

#[derive(Clone)]
struct Card {
    name: String,
    content: Arc<Content>,
    size: (u32, u32),
    margin: (i32, i32, i32, i32),
}

fn card_bounds(width: u32, inset: f32, gutter: f32, header: f32, gap: f32) -> egui::Rect {
    let panel = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, 0.0));
    let (area, _) = crate::panels::inner_edge("right", panel);
    egui::Rect::from_min_max(
        egui::pos2(area.left() + inset, inset + header + gap),
        egui::pos2(area.right() - inset - gutter, inset + header + gap),
    )
}

fn notes_geometry(
    state: &State,
    output: &str,
    lengths: &viu::lengths::Lengths,
) -> Option<(u32, (i32, i32, i32, i32))> {
    let notes = state.store.scene("notes")?.tree();
    let mut window = mount::mount_config(notes)?;
    lengths.window(&mut window).ok()?;
    let fit = state.panel_fit(
        output,
        "right",
        Some("notes".into()),
        window["w"].as_f64()? as f32,
    );
    let width = state.fitted_thickness(output, "right", &fit) as u32;
    let length = |id: &str, port: &str| {
        let value = notes.nodes.get(id)?.ports.get(port)?;
        Some(value.as_f64().or_else(|| lengths.token(value))? as f32)
    };
    let style = state.look.as_ref().map_or_else(
        || toolkit::Theme::embedded().style(),
        |look| look.theme.style(),
    );
    let bounds = card_bounds(
        width,
        length("root", "padding")?,
        toolkit::style::scroll_style(&style).allocated_width(),
        length("nh", "max_height")?,
        length("root", "gap")?,
    );
    let snap =
        State::fresh_panel(&state.preferences, "right", state.output_geometry(output)).snapshot();
    let mut margin = state
        .panel_layout_for(output, edges::Edge::Right, &snap, true, true)
        .margin;
    margin.0 += state.bar_reservation(output, edges::Edge::Top) as i32;
    margin.0 += bounds.top().round() as i32;
    margin.1 += width as i32 - bounds.right().round() as i32;
    let width = (bounds.right().round() - bounds.left().round()).max(1.0) as u32;
    Some((width, margin))
}

fn content(state: &State, output: &str) -> Option<Card> {
    let seat = state.store.toast_seat()?;
    if seat.output != output && seat.output != comp_model::snapshot::output_key(output) {
        return None;
    }
    let entry = state.store.scene(&seat.scene)?;
    let lengths = state
        .look
        .as_ref()
        .map(|look| viu::lengths::Lengths::new(&look.length_style));
    let lengths = lengths.as_ref().unwrap_or_else(|| viu::lengths::defaults());
    let (w, max_h, _, _) = mount::toast_geometry_with_lengths(entry.tree(), lengths);
    let (w, margin) = if seat.scene == "toast" {
        notes_geometry(state, output, lengths)
    } else {
        None
    }
    .unwrap_or((w as u32, (MARGIN, MARGIN, MARGIN, MARGIN)));
    let height = seat.h.min(max_h);
    let height = state.output_geometry(output).map_or(height, |size| {
        height.min((size.height() - margin.0 as f32 - margin.2 as f32).max(1.0))
    });
    Some(Card {
        name: seat.scene.clone(),
        content: Arc::new(Content {
            tree: entry.tree().clone(),
            lists: entry.prepared().clone(),
            revision: entry.revision(),
            frame: None,
            dialog: false,
        }),
        size: (w, height.floor() as u32),
        margin,
    })
}

#[derive(Default)]
struct Handover {
    card: Option<Card>,
    opacity: f32,
    absorbing: bool,
    returning: Option<Instant>,
}

struct ToastProgram {
    state: Shared,
    send: tokio::sync::mpsc::UnboundedSender<Outgoing>,
    views: BTreeMap<String, (String, SceneUi, u64)>,
    handovers: BTreeMap<String, Handover>,
}
impl LayerProgram for ToastProgram {
    fn set_waker(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.state.lock().unwrap().wakes.push(wake);
    }
    fn setup(&mut self, ctx: &egui::Context) {
        toolkit::install(ctx, &toolkit::Theme::embedded());
    }
    fn strict_frame_callbacks(&self) -> bool {
        true
    }
    fn frame_interval(&self) -> Duration {
        Duration::from_millis(16)
    }
    fn presentation(&mut self, ctx: &egui::Context, info: &SurfaceInfo) -> LayerPresentation {
        let output = info.output.as_deref().unwrap_or("default");
        let mut state = self.state.lock().unwrap();
        state
            .contexts
            .insert((output.into(), "toast".into()), ctx.clone());
        let candidate = content(&state, output);
        let handover = self.handovers.entry(output.into()).or_default();
        let notes = state.notes_motion(output).filter(|_| {
            candidate
                .as_ref()
                .or(handover.card.as_ref())
                .is_none_or(|card| card.name == "toast")
        });
        let absorbing = notes.is_some_and(|snap| snap.target_fraction > 0.0);
        let fraction = notes.map_or(0.0, |snap| notes_fraction(&state, output, &snap));
        if absorbing {
            handover.returning = None;
            if fraction == 1.0 {
                handover.card = None;
            }
        } else if let Some(card) = candidate {
            if handover.absorbing && handover.card.is_none() {
                handover.returning = Some(Instant::now());
            }
            handover.card = Some(card);
        } else {
            handover.card = None;
        }
        // Keep the last painted card during absorption, even after the Mix
        // behaviour releases its seat. It must immediately stop taking input.
        if absorbing || notes.is_some() {
            handover.absorbing = true;
        } else if handover.card.is_some() {
            handover.absorbing = false;
        }
        // Let the notes surface reach full opacity beneath the toast before
        // fading the toast itself. Closing uses the same curve in reverse.
        handover.opacity = ((1.0 - fraction) * 2.0).min(1.0);
        if let Some(start) = handover.returning {
            let progress = (start.elapsed().as_secs_f32() / 0.12).clamp(0.0, 1.0);
            handover.opacity = handover.opacity.min(progress);
            if progress == 1.0 {
                handover.returning = None;
            }
        }
        if handover.returning.is_some()
            || notes.is_some_and(|snap| fraction != snap.target_fraction)
        {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        LayerPresentation {
            visible: handover.card.is_some(),
            exclusive_zone: Some(-1),
            size: handover.card.as_ref().map(|card| card.size),
            margin: handover.card.as_ref().map(|card| card.margin),
            input_passthrough: handover.absorbing,
            ..Default::default()
        }
    }
    fn show(&mut self, ui: &mut egui::Ui, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default").to_owned();
        let (look, look_revision) = {
            let state = self.state.lock().unwrap();
            (state.look.clone(), state.look_revision)
        };
        let Some(handover) = self.handovers.get(&output) else {
            return;
        };
        let Some(Card { name, content, .. }) = handover.card.clone() else {
            return;
        };
        ui.set_opacity(handover.opacity);
        let entry = self.views.entry(output.clone()).or_insert_with(|| {
            let mut view = SceneUi::new(content.clone());
            view.setup(ui.ctx());
            (name.clone(), view, u64::MAX)
        });
        if entry.0 != name {
            let mut view = SceneUi::new(content.clone());
            view.setup(ui.ctx());
            *entry = (name.clone(), view, u64::MAX);
        }
        if entry.1.revision() != content.revision {
            entry.1.update(SceneMessage::Replace(content));
        }
        if entry.2 != look_revision {
            if let Some(look) = look {
                entry.1.update(SceneMessage::Appearance(look));
            }
            entry.2 = look_revision;
        }
        let mut messages = Vec::new();
        entry.1.show(ui, &mut messages);
        if !handover.absorbing
            && let Some(error) = self.state.lock().unwrap().errors.get(&name)
            && crate::dev_loop::error_strip(ui, &format!("{error} — open Scene Editor"))
        {
            let _ = self.send.send(Outgoing::Fire(
                crate::dev_loop::scenes_service(),
                "scenes.editor.open".into(),
                json!({"scene":name}),
            ));
        }
        for message in messages.into_iter().filter(|_| !handover.absorbing) {
            if let Some((to, command, mut body)) = view::event_of(&message) {
                stamp_output(&mut body, &self.state.lock().unwrap(), &output);
                let _ = self
                    .send
                    .send(Outgoing::Fire(to.into(), command.into(), body));
            }
            entry.1.update(message);
        }
    }
    fn presented(&mut self, info: &SurfaceInfo) {
        if let Some((name, view, _)) = self.views.get(info.output.as_deref().unwrap_or("default")) {
            let _ = self.send.send(Outgoing::Presented(
                name.clone(),
                info.output.clone().unwrap_or_default(),
                view.revision(),
            ));
        }
    }
    fn frame(&mut self, info: &SurfaceInfo, time: u32) {
        if let Some((name, _, _)) = self.views.get(info.output.as_deref().unwrap_or("default")) {
            let _ = self.send.send(Outgoing::Frame(name.clone(), time));
        }
    }
    fn removed(&mut self, _: &egui::Context, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default");
        self.state
            .lock()
            .unwrap()
            .contexts
            .remove(&(output.into(), "toast".into()));
        self.views.remove(output);
        self.handovers.remove(output);
    }
}

pub(super) fn start(
    state: Shared,
    send: tokio::sync::mpsc::UnboundedSender<Outgoing>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let options = LayerOptions {
            namespace: "viu-toast".into(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::RIGHT,
            keyboard: KeyboardInteractivity::None,
            exclusive_zone: -1,
            size: (360, 132),
            outputs: Outputs::Each,
        };
        if let Err(error) = layer::run(
            options,
            ToastProgram {
                state,
                send,
                views: BTreeMap::new(),
                handovers: BTreeMap::new(),
            },
        ) {
            eprintln!("viu toast: {error}");
            std::process::exit(1);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = include_str!("../../../../share/scenes/toast/scene.mix");

    fn source(body_lines: usize, summary_lines: usize, actions: bool) -> String {
        let model = json!({
            "app":"Dev ship", "more":"", "summary":"Restart?",
            "summary_lines":["Restart desk4 for a dev ship?", "A longer summary", "Last summary line"],
            "summary_shown":(0..3).map(|i| i < summary_lines).collect::<Vec<_>>(),
            "has_body":body_lines > 0,
            "lines":["First body line", "Second body line", "Third body line", "Fourth body line", "Fifth body line", "Sixth body line"],
            "line_shown":(0..6).map(|i| i < body_lines).collect::<Vec<_>>(),
            "labels":["Restart now", "Cancel", "", ""],
            "shown":[actions, actions, false, false]
        });
        let old = SOURCE
            .lines()
            .find(|line| line.starts_with("model:"))
            .unwrap();
        SOURCE.replace(old, &format!("model: {model}"))
    }

    fn load(state: &mut State, source: &str) {
        let result = state.store.dispatch(
            SceneCommand::Load,
            source,
            &Value::Null,
            &mut SceneMount {
                output: "o_test",
                owner: "loader",
                accepted_at: 1,
            },
        );
        assert_eq!(result.rc, 0, "{}", result.body);
    }

    fn program(output_height: u32) -> ToastProgram {
        let mut state = State::new();
        state.outputs = json!({"o_test":{"name":"test", "width":1280, "height":output_height}});
        let (send, _) = tokio::sync::mpsc::unbounded_channel();
        ToastProgram {
            state: Arc::new(Mutex::new(state)),
            send,
            views: BTreeMap::new(),
            handovers: BTreeMap::new(),
        }
    }

    #[test]
    fn toast_geometry_matches_the_first_notes_card_before_the_panel_opens() {
        let program = program(864);
        let mut state = program.state.lock().unwrap();
        let source = include_str!("../../../../share/scenes/notes/scene.mix").replace(
            "model: {\"count\":0,\"empty\":true,\"rows\":[],\"older\":false,\"newer\":false}",
            r#"model: {"count":1,"empty":false,"rows":[{"id":"1","cells":["Test","Restart?","Some details"],"labels":["OK","Cancel","",""],"shown":[true,true,false,false]}],"older":false,"newer":false}"#,
        );
        load(&mut state, &source);
        let mut view = SceneUi::new(state.content("test", "right").unwrap().1);
        let ctx = egui::Context::default();
        view.setup(&ctx);
        let lengths = viu::lengths::Lengths::new(&view.theme().style());
        for requested in [380., 440., 512.] {
            state.fit_panel("test", "right", Some("notes".into()), 380.);
            state
                .panel("test", "right")
                .restore_thickness(requested)
                .unwrap();
            let snap = state.panel("test", "right").snapshot();
            let right = state.panel_layout("test", edges::Edge::Right, &snap, true);
            let (width, margin) = notes_geometry(&state, "test", &lengths).unwrap();
            let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(requested, 700.));
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(rect),
                    ..Default::default()
                },
                |ui| {
                    let (area, _) = crate::panels::inner_edge("right", ui.max_rect());
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
                    view.show(&mut child, &mut Vec::new());
                },
            )
            .drop_without_applying_deltas();
            let row = view.layout().instances["n_list"]["1"];
            let toast_right = requested - (margin.1 - right.margin.1) as f32;
            assert!(
                (toast_right - row.right()).abs() <= 1.0,
                "{row:?}, right={toast_right}"
            );
            assert!((toast_right - width as f32 - row.left()).abs() <= 1.0);
            assert!(((margin.0 - right.margin.0) as f32 - row.top()).abs() <= 1.0);
        }
    }

    fn present(
        program: &mut ToastProgram,
        source: &str,
        requested: f32,
        expected: u32,
        actions: bool,
    ) {
        {
            let mut state = program.state.lock().unwrap();
            load(&mut state, source);
            state
                .store
                .set_toast_visible("toast", true, "o_test", Some(requested))
                .unwrap();
            // A late loader snapshot must keep the size of the notification
            // just shown, including when a short notice replaces a question.
            load(&mut state, source);
        }
        let ctx = egui::Context::default();
        program.setup(&ctx);
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 360,
            height: 132,
            scale: 2.5,
        };
        let size = program.presentation(&ctx, &info).size.unwrap();
        assert_eq!(size, (360, expected));
        let window =
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size.0 as f32, size.1 as f32));
        for _ in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(window),
                    ..Default::default()
                },
                |ui| {
                    program.show(
                        ui,
                        &SurfaceInfo {
                            width: size.0,
                            height: size.1,
                            ..info.clone()
                        },
                    );
                },
            )
            .drop_without_applying_deltas();
        }
        let layout = program.views["test"].1.layout();
        if actions && layout.lists.contains_key("t_text") {
            assert!(layout.lists["t_text"].rect.bottom() <= layout.nodes["t_actions"].top());
        }
        for id in if actions {
            vec!["t_close", "b0", "b1"]
        } else {
            vec!["t_close"]
        } {
            let rect = layout.nodes[id];
            assert!(
                window.contains_rect(rect),
                "{id}: {rect:?} outside {window:?}"
            );
            assert!(rect.height() >= 24., "{id} shrank: {rect:?}");
        }
    }

    #[test]
    fn toast_content_six_body_lines_and_two_actions_fit_then_shrink_and_grow() {
        let mut program = program(768);
        present(&mut program, &source(6, 1, true), 232., 232, true);
        present(&mut program, &source(0, 1, false), 78., 78, false);
        present(&mut program, &source(6, 1, true), 232., 232, true);
    }

    #[test]
    fn toast_content_long_card_is_capped_with_full_controls() {
        present(&mut program(768), &source(6, 3, true), 270., 240, true);
    }

    #[test]
    fn toast_content_output_height_caps_before_controls() {
        present(&mut program(180), &source(6, 1, true), 232., 148, true);
        present(&mut program(120), &source(6, 3, true), 270., 88, true);
    }

    #[test]
    fn toast_content_legacy_authored_height_is_a_cap() {
        let source = source(6, 1, true).replace("\"h\":240", "\"h\":132");
        present(&mut program(768), &source, 232., 132, true);
    }

    #[test]
    fn toast_content_reload_keeps_requested_height() {
        let mut program = program(768);
        let source = source(6, 1, true);
        present(&mut program, &source, 232., 232, true);
        let mut state = program.state.lock().unwrap();
        load(&mut state, &source);
        assert_eq!(state.store.toast_seat().unwrap().h, 232.);
    }

    #[test]
    fn toast_content_uses_live_design_cap_on_show_and_reload() {
        let source = source(6, 3, true).replace("\"h\":240", "\"h\":\"design.tool_bar\"");
        for (cap, expected) in [(300., 270), (148., 148)] {
            let mut program = program(768);
            let mut look = (*crate::appearance::fixture("dark", 1.)).clone();
            look.length_style.tool_bar = cap;
            {
                let mut state = program.state.lock().unwrap();
                state.store.lengths = Some(viu::lengths::Lengths::new(&look.length_style));
                state.look = Some(Arc::new(look));
            }
            present(&mut program, &source, 270., expected, true);
        }
    }

    #[test]
    fn toast_content_live_length_changes_preserve_content_and_output_caps() {
        let program = program(180);
        let source = source(6, 1, true)
            .replace("\"h\":240", "\"h\":\"design.tool_bar\"")
            .replace("\"w\":360", "\"w\":\"design.tools_width\"");
        let mut state = program.state.lock().unwrap();
        let mut look = (*crate::appearance::fixture("dark", 1.)).clone();
        look.length_style.tool_bar = 360.;
        state.store.lengths = Some(viu::lengths::Lengths::new(&look.length_style));
        state.look = Some(Arc::new(look.clone()));
        load(&mut state, &source);
        state
            .store
            .set_toast_visible("toast", true, "o_test", Some(232.))
            .unwrap();
        assert_eq!(
            content(&state, "test").map(|card| card.size),
            Some((360, 148))
        );
        // A new look resolves the authored width and cap without restoring
        // the authored height over the accepted content height.
        look.length_style.tool_bar = 420.;
        state.look = Some(Arc::new(look.clone()));
        assert_eq!(
            content(&state, "test").map(|card| card.size),
            Some((420, 148))
        );
        state.outputs["o_test"]["height"] = json!(768);
        assert_eq!(
            content(&state, "test").map(|card| card.size),
            Some((420, 232))
        );
        look.length_style.tool_bar = 132.;
        state.look = Some(Arc::new(look));
        assert_eq!(
            content(&state, "test").map(|card| card.size),
            Some((240, 132))
        );
    }
}
