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
        let mut state = State::new();
        state.outputs = json!({"o_test":{"name":"test","width":1280,"height":864}});
        let mount = SceneMount {
            output: "test",
            owner: "scenes",
            accepted_at: 1,
        };
        for source in [
            include_str!("../../../../share/scenes/topbar/scene.mix"),
            include_str!("../../../../share/scenes/calendar/scene.mix"),
        ] {
            state
                .store
                .request_mounted(SceneCommand::Load, source, &Value::Null, Some(&mount))
                .unwrap();
        }
        state.input("test", "top", input);
        let (send, receive) = tokio::sync::mpsc::unbounded_channel();
        let mut bar = Self {
            program: Program {
                edge: "top".into(),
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
                Outgoing::Fire(service, command, args) => calls.push((service, command, args)),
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
        let command = bus::IncomingCommand {
            generation: 0,
            from: "scenes".into(),
            command: "shell.panel.hold".into(),
            id: None,
            args: json!({}),
            body: "{}".into(),
            headers: BTreeMap::new(),
        };
        let (rc, reply) = dispatch_inner(
            &mut self.program.state.lock().unwrap(),
            "shell",
            &command,
            &json!({"output":"o_test","edge":"right","owner":"scenes","held":held,"page":"scene-calendar"}),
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
        self.program
            .state
            .lock()
            .unwrap()
            .panel("test", edge)
            .snapshot()
    }
}
