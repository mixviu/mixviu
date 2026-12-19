// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native presentation of the existing Mix-authored toast seat.
use super::*;

const MARGIN: i32 = 16;

fn content(state: &State, output: &str) -> Option<(String, Arc<Content>, u32, u32)> {
    let seat = state.store.toast_seat()?;
    if seat.output != output && seat.output != comp_model::snapshot::output_key(output) {
        return None;
    }
    let entry = state.store.scene(&seat.scene)?;
    let lengths = state
        .look
        .as_ref()
        .map(|look| viu::lengths::Lengths::new(&look.length_style));
    let (w, max_h, _, _) = mount::toast_geometry_with_lengths(
        entry.tree(),
        lengths.as_ref().unwrap_or_else(|| viu::lengths::defaults()),
    );
    let height = seat.h.min(max_h);
    let height = state.output_geometry(output).map_or(height, |size| {
        height.min((size.height() - 2.0 * MARGIN as f32).max(1.0))
    });
    Some((
        seat.scene.clone(),
        Arc::new(Content {
            tree: entry.tree().clone(),
            lists: entry.prepared().clone(),
            revision: entry.revision(),
            frame: None,
            dialog: false,
        }),
        w as u32,
        height.floor() as u32,
    ))
}

struct ToastProgram {
    state: Shared,
    send: tokio::sync::mpsc::UnboundedSender<Outgoing>,
    views: BTreeMap<String, (String, SceneUi, u64)>,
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
        let key = (output.into(), "toast".into());
        state
            .contexts
            .entry(key.clone())
            .or_insert_with(|| ctx.clone());
        let candidate = content(&state, output);
        state.layouts.visibility(
            &key,
            candidate.as_ref().map(|(name, _, _, _)| name.as_str()),
        );
        LayerPresentation {
            visible: candidate.is_some(),
            exclusive_zone: Some(-1),
            size: candidate.map(|(_, _, w, h)| (w, h)),
            margin: Some((MARGIN, MARGIN, MARGIN, MARGIN)),
            ..Default::default()
        }
    }
    fn show(&mut self, ui: &mut egui::Ui, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default").to_owned();
        let (candidate, look, look_revision) = {
            let state = self.state.lock().unwrap();
            (
                content(&state, &output),
                state.look.clone(),
                state.look_revision,
            )
        };
        let Some((name, content, _, _)) = candidate else {
            self.views.remove(&output);
            return;
        };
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
        readback::paint(
            &self.state,
            (output.clone(), "toast".into()),
            &name,
            &mut entry.1,
            ui,
            &mut messages,
            (info, || {
                let size = self.state.lock().unwrap().output_geometry(&output)?;
                Some(egui::vec2(
                    size.width() - info.width as f32 - MARGIN as f32,
                    MARGIN as f32,
                ))
            }),
        );
        if let Some(error) = self.state.lock().unwrap().errors.get(&name) {
            if crate::dev_loop::error_strip(ui, &format!("{error} — open Scene Editor")) {
                let _ = self.send.send(Outgoing::Fire(
                    crate::dev_loop::scenes_service(),
                    "scenes.editor.open".into(),
                    json!({"scene":name}),
                ));
            }
        }
        for message in messages {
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
        let output = info.output.as_deref().unwrap_or("default");
        if let Some((name, view, _)) = self.views.get(output) {
            self.state
                .lock()
                .unwrap()
                .layouts
                .presented((output.into(), "toast".into()), name);
            let _ = self.send.send(Outgoing::Presented(
                name.clone(),
                info.output.clone().unwrap_or_default(),
                view.revision(),
            ));
        }
    }
    fn paint_skipped(&mut self, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default");
        self.state
            .lock()
            .unwrap()
            .layouts
            .skipped(&(output.into(), "toast".into()));
    }
    fn frame(&mut self, info: &SurfaceInfo, time: u32) {
        if let Some((name, _, _)) = self.views.get(info.output.as_deref().unwrap_or("default")) {
            let _ = self.send.send(Outgoing::Frame(name.clone(), time));
        }
    }
    fn removed(&mut self, _: &egui::Context, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default");
        let key = (output.into(), "toast".into());
        let mut state = self.state.lock().unwrap();
        state.contexts.remove(&key);
        state.layouts.visibility(&key, None);
        self.views.remove(output);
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
    fn layout_query_waits_for_a_submitted_toast_frame() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut program = program(768);
            let args = json!({"scene":"toast", "output":"o_test", "nodes":["head", "b1"]});
            let (rc, error) = readback::query(&program.state, &args).await;
            assert_eq!(rc, 10);
            assert_eq!(error["error_code"], "SCENE_NOT_RENDERED");

            present(&mut program, &source(6, 1, true), 232., 232, true);
            let info = SurfaceInfo {
                output: Some("test".into()),
                width: 360,
                height: 232,
                scale: 2.5,
            };
            program.presented(&info);
            let state = program.state.clone();
            let pending = tokio::spawn(async move { readback::query(&state, &args).await });
            tokio::task::yield_now().await;

            let key = ("test".into(), "toast".into());
            let ctx = program.state.lock().unwrap().contexts[&key].clone();
            let draw = |program: &mut ToastProgram| {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(360., 232.),
                        )),
                        ..Default::default()
                    },
                    |ui| program.show(ui, &info),
                )
                .drop_without_applying_deltas();
            };
            draw(&mut program);
            program.paint_skipped(&info);
            assert_eq!(program.state.lock().unwrap().layouts.captures, 0);
            assert!(!pending.is_finished());
            draw(&mut program);
            program.presented(&info);
            let (rc, reply) = pending.await.unwrap();
            assert_eq!(rc, 0, "{reply}");
            assert_eq!(
                reply["surface"],
                json!({"x":904.0,"y":16.0,"width":360.0,"height":232.0})
            );
            assert_eq!(reply["scale"], 2.5);
            assert_eq!(reply["nodes"].as_object().unwrap().len(), 2);
            assert!(reply["nodes"]["head"]["x"].as_f64().unwrap() > 904.0);
            draw(&mut program);
            program.presented(&info);
            assert_eq!(program.state.lock().unwrap().layouts.captures, 1);
        });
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
            content(&state, "test").map(|(_, _, w, h)| (w, h)),
            Some((360, 148))
        );
        // A new look resolves the authored width and cap without restoring
        // the authored height over the accepted content height.
        look.length_style.tool_bar = 420.;
        state.look = Some(Arc::new(look.clone()));
        assert_eq!(
            content(&state, "test").map(|(_, _, w, h)| (w, h)),
            Some((420, 148))
        );
        state.outputs["o_test"]["height"] = json!(768);
        assert_eq!(
            content(&state, "test").map(|(_, _, w, h)| (w, h)),
            Some((420, 232))
        );
        look.length_style.tool_bar = 132.;
        state.look = Some(Arc::new(look));
        assert_eq!(
            content(&state, "test").map(|(_, _, w, h)| (w, h)),
            Some((240, 132))
        );
    }
}
