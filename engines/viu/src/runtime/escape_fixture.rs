// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

pub(crate) struct Bar {
    program: Program,
    receive: tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
    ctx: egui::Context,
    info: SurfaceInfo,
}

impl Bar {
    pub(crate) fn new(input: PanelInput) -> Self {
        Self::with_calendar(input, "top", "test", "right")
    }

    pub(crate) fn with_calendar(
        input: PanelInput,
        edge: &str,
        calendar_output: &str,
        calendar_edge: &str,
    ) -> Self {
        let mut state = State::new();
        state.outputs = json!({
            "o_test": {"name":"test","width":1280,"height":864},
            "o_other": {"name":"other","width":1280,"height":864},
        });
        let calendar = include_str!("../../../../share/scenes/calendar/scene.mix").replacen(
            "\"edge\":\"right\"",
            &format!("\"edge\":\"{calendar_edge}\""),
            1,
        );
        for (output, source, accepted_at) in [
            (
                "test",
                include_str!("../../../../share/scenes/topbar/scene.mix"),
                1,
            ),
            (
                "test",
                include_str!("../../../../share/scenes/launcher/scene.mix"),
                1,
            ),
            (calendar_output, calendar.as_str(), 2),
        ] {
            state
                .store
                .request_mounted(
                    SceneCommand::Load,
                    source,
                    &Value::Null,
                    Some(&SceneMount {
                        output,
                        owner: "scenes",
                        accepted_at,
                    }),
                )
                .unwrap();
        }
        state.input("test", edge, input);
        let (send, receive) = tokio::sync::mpsc::unbounded_channel();
        let mut bar = Self {
            program: Program {
                edge: edge.into(),
                state: Arc::new(Mutex::new(state)),
                send,
                views: BTreeMap::new(),
                last: BTreeMap::new(),
                cold: false,
                surface_origins: BTreeMap::new(),
                cold_frame: false,
            },
            receive,
            ctx: egui::Context::default(),
            info: SurfaceInfo {
                output: Some("test".into()),
                width: 1280,
                height: 36,
                scale: 1.0,
            },
        };
        bar.program.setup(&bar.ctx);
        bar.draw(Vec::new());
        bar
    }

    fn draw(&mut self, events: Vec<egui::Event>) -> Vec<(String, String, Value)> {
        self.ctx
            .run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(self.info.width as f32, self.info.height as f32),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| self.program.show(ui, &self.info),
            )
            .drop_without_applying_deltas();
        let mut calls = Vec::new();
        while let Ok(message) = self.receive.try_recv() {
            match message {
                // A key supplied by this fixture must never be classified as Bus input.
                Outgoing::Fire(service, command, args)
                | Outgoing::SceneInput(service, command, args, "physical") => {
                    calls.push((service, command, args))
                }
                Outgoing::Mode(output, edge, mode) => self.program.state.lock().unwrap().input(
                    &output,
                    &edge,
                    PanelInput::SetMode(PanelMode::parse(&mode).unwrap()),
                ),
                _ => panic!("unexpected outgoing message"),
            }
        }
        calls
    }

    pub(crate) fn click_clock(&mut self) {
        let pos = self.program.views["test"].1.layout().nodes["clock"].center();
        self.draw(vec![egui::Event::PointerMoved(pos)]);
        let calls = self.draw(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(
            calls.iter().any(|(_, command, args)| {
                command == "calendar" && args["node"] == "clock" && args["activation"] == "pointer"
            }),
            "{calls:?}"
        );
        self.draw(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        self.calendar_hold(true);
    }

    // Model the loader's applied hold and release through the host command.
    pub(crate) fn calendar_hold(&mut self, held: bool) {
        self.hold("o_test", "right", "scene-calendar", held);
    }

    pub(crate) fn hold(&mut self, output: &str, edge: &str, page: &str, held: bool) {
        self.hold_with_autofocus(output, edge, page, held, false);
    }

    fn hold_with_autofocus(
        &mut self,
        output: &str,
        edge: &str,
        page: &str,
        held: bool,
        autofocus: bool,
    ) {
        let command = bus::IncomingCommand {
            generation: 0,
            from: mode::loader_service(),
            command: "shell.panel.hold".into(),
            id: None,
            args: json!({}),
            body: "{}".into(),
            headers: BTreeMap::from([("broker_origin".into(), "local".into())]),
        };
        let (rc, reply) = dispatch_inner(
            &mut self.program.state.lock().unwrap(),
            "shell",
            &command,
            &json!({"output":output,"edge":edge,"owner":"scenes","held":held,"page":page,"autofocus":autofocus}),
        );
        assert_eq!(rc, 0, "{reply}");
    }

    pub(crate) fn open_apps_menu(&self) {
        let mut state = self.program.state.lock().unwrap();
        let (_, content) = state.content("test", "top").unwrap();
        let tree = &content.tree;
        let route = view::Route::new(tree, "apps_btn", &tree.nodes["apps_btn"]);
        window_menu::open_scene(
            &mut state,
            "o_test".into(),
            egui::Pos2::ZERO,
            &route,
            Vec::new(),
        );
    }

    pub(crate) fn menu_open(&self) -> bool {
        self.program.state.lock().unwrap().window_menu.is_some()
    }

    pub(crate) fn page(&self, edge: &str) -> Option<String> {
        self.program
            .state
            .lock()
            .unwrap()
            .effective_page("test", edge)
    }

    pub(crate) fn escape(&mut self) -> Vec<(String, String, Value)> {
        self.draw(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }])
    }

    pub(crate) fn top_input(&mut self, input: PanelInput) {
        self.program
            .state
            .lock()
            .unwrap()
            .input("test", "top", input);
    }

    pub(crate) fn snapshot(&mut self, edge: &str) -> edges::PanelSnapshot {
        self.snapshot_on("test", edge)
    }

    pub(crate) fn snapshot_on(&mut self, output: &str, edge: &str) -> edges::PanelSnapshot {
        self.program
            .state
            .lock()
            .unwrap()
            .panel(output, edge)
            .snapshot()
    }
}

#[test]
fn launcher_autofocus_waits_for_reveal_and_grant() {
    // A physical button activation and keyboard activation carry the same
    // directed reveal hint. A hover-driven hold has no such hint.
    for (activation, grants) in [
        ("press", true),
        ("key", true),
        ("hover", false),
        ("refused", false),
    ] {
        let mut bar = Bar::with_calendar(PanelInput::Hide, "left", "test", "right");
        bar.info.width = 440;
        bar.info.height = 864;
        bar.hold_with_autofocus(
            "o_test",
            "left",
            "scene-launcher",
            true,
            activation != "hover",
        );
        assert!(bar.snapshot("left").visible_fraction < 1.0);
        bar.program.presentation(&bar.ctx, &bar.info);
        assert!(matches!(bar.receive.try_recv(), Ok(Outgoing::Register(..))));
        assert!(
            bar.receive.try_recv().is_err(),
            "{activation} requested before settling"
        );

        bar.program.state.lock().unwrap().started -= Duration::from_secs(1);
        bar.program.presentation(&bar.ctx, &bar.info);
        if activation != "hover" {
            let Ok(Outgoing::PanelKeyboard(key, Some(ticket))) = bar.receive.try_recv() else {
                panic!("{activation} did not request focus after settling");
            };
            assert_eq!(key, ("test".into(), "left".into()));
            assert!(
                !bar.ctx
                    .memory(|memory| memory.has_focus(view::field_id("search")))
            );
            finish_panel_autofocus(&mut bar.program.state.lock().unwrap(), key, ticket, grants);
        }
        bar.program.presentation(&bar.ctx, &bar.info);
        assert!(
            bar.receive.try_recv().is_err(),
            "{activation} generated an extra request"
        );
        bar.draw(Vec::new());
        assert_eq!(
            bar.ctx
                .memory(|memory| memory.has_focus(view::field_id("search"))),
            grants
        );
        if !grants {
            let pos = bar.program.views["test"].1.layout().nodes["search"].center();
            for pressed in [true, false] {
                bar.draw(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
        }
        let events = bar.draw(vec![egui::Event::Text("a".into())]);
        assert!(
            events
                .iter()
                .any(|(_, command, body)| command == "filter" && body["value"] == "a"),
            "{activation}: {events:?}"
        );

        bar.hold("o_test", "left", "scene-launcher", false);
        bar.program.presentation(&bar.ctx, &bar.info);
        assert!(matches!(
            bar.receive.try_recv(),
            Ok(Outgoing::PanelKeyboard(_, None))
        ));
        bar.program.presentation(&bar.ctx, &bar.info);
        assert!(bar.receive.try_recv().is_err());
    }
}
