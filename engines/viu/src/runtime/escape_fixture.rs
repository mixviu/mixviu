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

    fn pointer_pass(&self, down: Option<u32>, up: Option<u32>, other_action: bool) {
        self.ctx.data_mut(|data| {
            data.insert_temp(
                egui::Id::unique("toolkit-activation"),
                toolkit::layer::Activation {
                    down,
                    up,
                    other_action,
                    ..Default::default()
                },
            );
        });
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
        self.pointer_pass(None, None, false);
        let _ = toolkit::drive::logic(&self.ctx);
        let mut calls = Vec::new();
        while let Ok(message) = self.receive.try_recv() {
            match message {
                // A key supplied by this fixture must never be classified as Bus input.
                Outgoing::Fire(service, command, args)
                | Outgoing::SceneInput(service, command, args, "physical", _) => {
                    calls.push((service, command, args))
                }
                Outgoing::Mode(output, edge, mode) => self.program.state.lock().unwrap().input(
                    &output,
                    &edge,
                    PanelInput::SetMode(PanelMode::parse(&mode).unwrap()),
                ),
                Outgoing::SceneInput(service, command, args, "bus", ..) => {
                    calls.push((service, command, args))
                }
                Outgoing::PanelRelease((_, edge), serial) => calls.push((
                    "comp".into(),
                    "comp.panel.focus".into(),
                    json!({"edge":edge,"release_serial":serial}),
                )),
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
        self.hold_with_autofocus(output, edge, page, held, None);
    }

    fn hold_with_autofocus(
        &mut self,
        output: &str,
        edge: &str,
        page: &str,
        held: bool,
        autofocus: Option<&str>,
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
        toolkit::layer::set_human_keyboard(&self.ctx, true);
        let mut state = self.program.state.lock().unwrap();
        let (_, content) = state.content("test", "top").unwrap();
        let tree = &content.tree;
        let route = view::Route::new(tree, "apps_btn", &tree.nodes["apps_btn"]);
        window_menu::open_scene(
            &mut state,
            &self.ctx,
            &("test".into(), self.program.edge.clone()),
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

fn row_menu(bar: &Bar) {
    use toolkit::menu::{Entry, Row};
    let mut state = bar.program.state.lock().unwrap();
    let (_, content) = state.content("test", &bar.program.edge).unwrap();
    let tree = &content.tree;
    let node = if bar.program.edge == "top" {
        "apps_btn"
    } else {
        "search"
    };
    let mut route = view::Route::new(tree, node, &tree.nodes[node]);
    route.item = Some(json!({"id":42,"tip":"private","colour":"red"}));
    let leaf = |id, label, enabled| Entry::Row(Row::command(id, label, None, enabled));
    window_menu::open_scene(
        &mut state,
        &bar.ctx,
        &("test".into(), bar.program.edge.clone()),
        egui::Pos2::ZERO,
        &route,
        vec![
            leaf("off", "Disabled", false),
            Entry::Row(Row::submenu("More", vec![leaf("choose", "Choose", true)])),
            Entry::Separator,
            leaf("a", "Same", true),
            leaf("b", "Same", true),
            leaf("last", "Last", true),
        ],
    );
}

pub(crate) fn menu_painter(bar: &Bar) -> impl FnMut() -> Option<toolkit::menu::Current> + use<> {
    let mut paint = menu_with_input(bar);
    move || paint(vec![])
}

fn menu_with_input(
    bar: &Bar,
) -> impl FnMut(Vec<egui::Event>) -> Option<toolkit::menu::Current> + use<> {
    let mut menu = window_menu::test_program(bar.program.state.clone(), bar.program.send.clone());
    let ctx = egui::Context::default();
    menu.setup(&ctx);
    let info = SurfaceInfo {
        output: Some("test".into()),
        width: 1280,
        height: 720,
        scale: 1.0,
    };
    move |events| {
        let raw = egui::RawInput {
            events,
            ..Default::default()
        };
        ctx.run_ui(raw, |ui| menu.show(ui, &info))
            .drop_without_applying_deltas();
        toolkit::menu::current(&ctx)
    }
}

fn keys(keys: &[egui::Key]) -> Vec<egui::Event> {
    keys.iter()
        .map(|&key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        })
        .collect()
}

fn pressed_menu() -> Bar {
    let mut bar = Bar::new(PanelInput::Pin);
    toolkit::layer::set_human_keyboard(&bar.ctx, true);
    bar.program.presentation(&bar.ctx, &bar.info);
    assert!(matches!(bar.receive.try_recv(), Ok(Outgoing::Register(..))));
    bar.ctx.data_mut(|data| {
        data.insert_temp(egui::Id::unique("toolkit-pointer-keyboard"), true);
        data.insert_temp(egui::Id::unique("toolkit-press-serial"), Some(37_u32));
    });
    bar.pointer_pass(None, Some(37), false);
    row_menu(&bar);
    bar.pointer_pass(None, None, false);
    bar
}

#[test]
fn row_return_uses_the_opening_press_for_escape_outside_click_and_bus_close() {
    for dismissal in ["escape", "outside", "bus"] {
        let mut bar = pressed_menu();
        bar.ctx.data_mut(|data| {
            data.insert_temp(egui::Id::unique("toolkit-press-serial"), Some(42_u32));
        });
        if dismissal == "escape" {
            let mut paint = menu_painter(&bar);
            assert!(bar.escape().is_empty());
            paint();
        } else if dismissal == "outside" {
            let mut paint = menu_with_input(&bar);
            paint(vec![]);
            let pos = egui::pos2(900.0, 500.0);
            paint(vec![egui::Event::PointerMoved(pos)]);
            paint(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]);
        } else {
            let drive = |args| window_menu::drive(&bar.program.state, "comp", &args, "local:test");
            let (list, _) = drive(json!({"op":"list"})).unwrap();
            drive(json!({"op":"close","serial":list["serial"]})).unwrap();
        }
        assert!(!bar.menu_open());
        bar.program.presentation(&bar.ctx, &bar.info);
        let calls = bar.draw(vec![]);
        assert_eq!(calls.len(), 1, "{dismissal}: {calls:?}");
        assert_eq!(calls[0].1, "comp.panel.focus");
        assert_eq!(calls[0].2["release_serial"], 37);
    }
}

#[tokio::test]
async fn row_return_driven_pick_returns_focus_even_with_a_held_page() {
    use idle_bus::{native, ready};
    let broker = test_broker::Broker::start();
    let (citizen, mut requests, forward) = native(&broker, "scene-topbar").await;
    let (client, _incoming, shell) = native(&broker, "shell").await;
    let mut bar = pressed_menu();
    let state = bar.program.state.clone();
    let drive = |args| window_menu::drive(&state, "comp", &args, "local:agent").unwrap();
    let (list, _) = drive(json!({"op":"list"}));
    let (_, action) = drive(json!({"op":"pick","serial":list["serial"],"path":["Last"]}));
    let Some(Outgoing::BarPick(pick)) = action else {
        panic!("expected a driven bar pick");
    };
    let task = tokio::spawn(pick.run(state.clone(), Arc::new(client)));
    let request = ready("driven pick", requests.recv()).await.unwrap();
    assert_eq!(request.header("viu_input"), Some("bus"));
    hold_launcher(&mut bar, "scene-topbar");
    assert!(state.lock().unwrap().autofocus.is_empty());
    citizen
        .respond_parts(
            request.generation,
            &request.from,
            &request.command,
            request.id.as_deref(),
            0,
            "{}",
        )
        .await
        .unwrap();
    ready("driven reply", task).await.unwrap();
    bar.program.presentation(&bar.ctx, &bar.info);
    let calls = bar.draw(vec![]);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "comp.panel.focus");
    assert_eq!(calls[0].2["release_serial"], 37);
    forward.abort();
    shell.abort();
}

#[tokio::test]
async fn row_return_does_not_wait_for_an_unanswered_personal_pick() {
    use idle_bus::{native, ready};
    let broker = test_broker::Broker::start();
    let (_citizen, mut requests, forward) = native(&broker, "scene-topbar").await;
    let (client, _incoming, shell) = native(&broker, "shell").await;
    let mut bar = pressed_menu();
    let mut paint = menu_painter(&bar);
    bar.draw(keys(&[egui::Key::End, egui::Key::Enter]));
    paint();
    let Ok(Outgoing::BarPick(pick)) = bar.receive.try_recv() else {
        panic!("expected a personal bar pick");
    };
    let task = tokio::spawn(pick.run(bar.program.state.clone(), Arc::new(client)));
    let request = ready("personal pick", requests.recv()).await.unwrap();
    assert_eq!(request.header("viu_input"), Some("physical"));
    // Keep broker setup on real time. Only the missing reply needs a timer.
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(500)).await;
    tokio::time::timeout(Duration::from_millis(50), task)
        .await
        .expect("unanswered pick parked the keyboard")
        .unwrap();
    // A late hold must not cancel the return before the bar's next frame.
    hold_launcher(&mut bar, "scene-topbar");
    assert!(!bar.program.state.lock().unwrap().autofocus.is_empty());
    bar.program.presentation(&bar.ctx, &bar.info);
    let calls = bar.draw(vec![]);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].2["release_serial"], 37);
    forward.abort();
    shell.abort();
}

#[tokio::test]
async fn row_return_checks_for_a_page_after_the_citizen_answers() {
    use idle_bus::{native, ready};
    let broker = test_broker::Broker::start();
    let (citizen, mut requests, forward) = native(&broker, "scene-topbar").await;
    let (client, _incoming, shell) = native(&broker, "shell").await;
    let client = Arc::new(client);
    for opens in [false, true] {
        let mut bar = pressed_menu();
        let mut paint = menu_painter(&bar);
        bar.draw(keys(&[egui::Key::End, egui::Key::Enter]));
        paint();
        let Ok(Outgoing::BarPick(pick)) = bar.receive.try_recv() else {
            panic!("expected a bar pick");
        };
        let task = tokio::spawn(pick.run(bar.program.state.clone(), client.clone()));
        let request = ready("bar pick", requests.recv()).await.unwrap();
        assert_eq!(request.header("viu_input"), Some("physical"));
        assert_eq!(request.command, "last");
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body["release_serial"], 37);
        assert!(body.get("driver").is_none());
        bar.program.presentation(&bar.ctx, &bar.info);
        assert!(bar.receive.try_recv().is_err());
        if opens {
            hold_launcher(&mut bar, "scene-topbar");
            assert!(!bar.program.state.lock().unwrap().autofocus.is_empty());
        }
        citizen
            .respond_parts(
                request.generation,
                &request.from,
                &request.command,
                request.id.as_deref(),
                0,
                "{}",
            )
            .await
            .unwrap();
        ready("bar reply", task).await.unwrap();
        bar.program.presentation(&bar.ctx, &bar.info);
        let calls = bar.draw(vec![]);
        if opens {
            assert!(calls.is_empty());
        } else {
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].2["release_serial"], 37);
        }
    }
    forward.abort();
    shell.abort();
}

// Mirror the layer's seat order and pass flags before egui merges the input.
fn seat_keys(bar: &mut Bar, events: Vec<egui::Event>, seats: &[&str]) {
    assert_eq!(events.len(), seats.len());
    let other = seats.iter().any(|&seat| seat != "seat0");
    toolkit::layer::set_other_seat_input(&bar.ctx, other);
    bar.pointer_pass(None, None, other);
    let id = egui::Id::unique("toolkit-key-seats");
    let origins: Vec<_> = seats
        .iter()
        .map(|seat| egui::Id::unique(Some(*seat)))
        .collect();
    bar.ctx.data_mut(|data| data.insert_temp(id, origins));
    bar.draw(events);
    bar.ctx.data_mut(|data| data.remove::<Vec<egui::Id>>(id));
    toolkit::layer::set_other_seat_input(&bar.ctx, false);
}

fn key_up(key: egui::Key) -> egui::Event {
    repeat_and_release(key).pop().unwrap()
}

fn menu_with_agent_press(key: egui::Key, release: bool) -> Bar {
    let mut bar = Bar::new(PanelInput::Pin);
    toolkit::layer::set_human_keyboard(&bar.ctx, true);
    row_menu(&bar);
    let mut paint = menu_painter(&bar);
    seat_keys(&mut bar, keys(&[key]), &["agent"]);
    assert!(!bar.ctx.input(|i| i.key_pressed(key)));
    if release {
        seat_keys(&mut bar, vec![key_up(key)], &["agent"]);
        assert!(!bar.ctx.input(|i| i.key_released(key)));
    }
    assert_eq!(paint().unwrap().path, [None]);
    seat_keys(&mut bar, keys(&[egui::Key::Escape]), &["seat0"]);
    paint();
    assert!(!bar.menu_open());
    seat_keys(&mut bar, vec![key_up(egui::Key::Escape)], &["seat0"]);
    bar
}

#[test]
fn row_return_seat_agent_tap_during_menu_leaves_the_next_tap_intact() {
    use egui::Key::X;
    let mut bar = menu_with_agent_press(X, true);
    window_menu::assert_scene_keys_idle(&bar.ctx);
    seat_keys(&mut bar, keys(&[X]), &["agent"]);
    assert!(bar.ctx.input(|i| i.key_pressed(X)));
    seat_keys(&mut bar, vec![key_up(X)], &["agent"]);
    assert!(bar.ctx.input(|i| i.key_released(X)));
}

#[test]
fn row_return_seat_release_of_a_key_held_before_the_menu_reaches_the_page() {
    use egui::Key::X;
    let mut bar = Bar::new(PanelInput::Pin);
    toolkit::layer::set_human_keyboard(&bar.ctx, true);
    seat_keys(&mut bar, keys(&[X]), &["seat0"]);
    assert!(bar.ctx.input(|i| i.key_down(X)));
    row_menu(&bar);
    let mut paint = menu_painter(&bar);
    seat_keys(&mut bar, vec![key_up(X)], &["seat0"]);
    assert!(!bar.ctx.input(|i| i.key_down(X)));
    assert_eq!(paint().unwrap().path, [None]);
    assert!(bar.menu_open());
}

#[test]
fn row_return_seat_fresh_personal_press_in_a_mixed_pass_reaches_the_page_in_full() {
    use egui::Key::{ArrowDown, ArrowUp};
    let mut bar = menu_with_agent_press(ArrowDown, false);
    seat_keys(&mut bar, keys(&[ArrowUp, ArrowDown]), &["agent", "seat0"]);
    assert!(bar.ctx.input(|i| i.key_pressed(ArrowDown)));
    let events = repeat_and_release(ArrowDown);
    seat_keys(&mut bar, events.clone(), &["seat0", "seat0"]);
    bar.ctx.input(|i| assert_eq!(i.events, events));
    seat_keys(&mut bar, repeat_and_release(ArrowDown), &["agent", "agent"]);
    assert!(bar.ctx.input(|i| i.events.is_empty()));
    window_menu::assert_scene_keys_idle(&bar.ctx);
}

#[test]
fn row_return_seat_swallowed_repeat_leaves_another_seats_text_alone() {
    use egui::Key::Space;
    let mut bar = menu_with_agent_press(Space, false);
    let mut events = repeat_and_release(Space);
    events[1] = egui::Event::Text("é".into());
    seat_keys(&mut bar, events, &["agent", "seat0", "agent"]);
    bar.ctx
        .input(|i| assert_eq!(i.events, [egui::Event::Text("é".into())]));
    window_menu::assert_scene_keys_idle(&bar.ctx);
}

#[test]
fn row_return_other_release_does_not_end_the_persons_hold() {
    use egui::Key::Escape;
    let mut bar = Bar::new(PanelInput::Pin);
    toolkit::layer::set_human_keyboard(&bar.ctx, true);
    bar.calendar_hold(true);
    row_menu(&bar);
    let mut paint = menu_painter(&bar);
    seat_keys(&mut bar, keys(&[Escape]), &["seat0"]);
    paint();
    assert!(!bar.menu_open());

    seat_keys(&mut bar, vec![key_up(Escape)], &["agent"]);
    assert!(bar.ctx.input(|i| i.key_released(Escape)));
    seat_keys(&mut bar, repeat_and_release(Escape), &["seat0", "seat0"]);
    assert!(bar.ctx.input(|i| i.events.is_empty()));
    window_menu::assert_scene_keys_idle(&bar.ctx);
}

#[test]
fn row_return_bare_keys_from_another_seat_cannot_steer_the_menu() {
    use egui::Key::*;
    // Origin::queued marks both bits for a foreign key, even with no buttons.
    // Also exercise other_action alone so the second flag cannot mask it.
    for other_seat_input in [true, false] {
        let mut bar = pressed_menu();
        let mut paint = menu_painter(&bar);
        toolkit::layer::set_other_seat_input(&bar.ctx, other_seat_input);
        bar.pointer_pass(None, None, true);
        assert!(bar.draw(keys(&[ArrowDown, Enter])).is_empty());
        assert_eq!(paint().unwrap().path, [None]);
        assert!(bar.receive.try_recv().is_err());
    }
}

#[test]
fn row_return_swallowed_press_stays_filtered_after_escape() {
    let mut bar = Bar::new(PanelInput::Pin);
    toolkit::layer::set_human_keyboard(&bar.ctx, true);
    bar.calendar_hold(true);
    row_menu(&bar);
    let mut paint = menu_painter(&bar);
    toolkit::layer::set_other_seat_input(&bar.ctx, true);
    assert!(bar.draw(keys(&[egui::Key::ArrowDown])).is_empty());
    assert_eq!(paint().unwrap().path, [None]);
    press_escape(&mut bar, 47);
    paint();
    assert!(!bar.menu_open());
    toolkit::layer::set_other_seat_input(&bar.ctx, false);
    check_menu_repeat(&mut bar, egui::Key::ArrowDown);
}

#[test]
fn row_return_mixed_pass_keeps_the_swallowed_press_until_release() {
    use egui::Key::{ArrowDown, ArrowUp};
    let mut bar = Bar::new(PanelInput::Pin);
    toolkit::layer::set_human_keyboard(&bar.ctx, true);
    bar.calendar_hold(true);
    row_menu(&bar);
    let mut paint = menu_painter(&bar);
    // The person presses Down and the other seat presses Up in the same pass.
    seat_keys(&mut bar, keys(&[ArrowDown, ArrowUp]), &["seat0", "agent"]);
    assert_eq!(paint().unwrap().path, [None]);
    press_escape(&mut bar, 48);
    paint();
    assert!(!bar.menu_open());
    seat_keys(&mut bar, repeat_and_release(ArrowDown), &["seat0", "seat0"]);
    assert!(bar.ctx.input(|i| i.events.is_empty()));
    seat_keys(&mut bar, keys(&[ArrowDown]), &["seat0"]);
    assert!(bar.ctx.input(|i| i.key_pressed(ArrowDown)));

    // The other seat never released Up. The person's whole keystroke passes.
    seat_keys(&mut bar, keys(&[ArrowUp]), &["seat0"]);
    assert!(bar.ctx.input(|i| i.key_pressed(ArrowUp)));
    let events = repeat_and_release(ArrowUp);
    seat_keys(&mut bar, events.clone(), &["seat0", "seat0"]);
    bar.ctx.input(|i| assert_eq!(i.events, events));
    seat_keys(&mut bar, repeat_and_release(ArrowUp), &["agent", "agent"]);
    assert!(bar.ctx.input(|i| i.events.is_empty()));
}

fn repeat_and_release(key: egui::Key) -> Vec<egui::Event> {
    let event = |pressed| egui::Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut repeated = vec![event(true)];
    if key == egui::Key::Space {
        repeated.push(egui::Event::Text(" ".into()));
    }
    repeated.push(event(false));
    repeated
}

fn check_menu_repeat(bar: &mut Bar, key: egui::Key) {
    assert!(bar.draw(repeat_and_release(key)).is_empty());
    assert!(
        !bar.ctx
            .input(|i| i.events.iter().any(toolkit::menu::keyboard_event))
    );
    toolkit::layer::set_other_seat_input(&bar.ctx, false);
    bar.draw(keys(&[key]));
    assert!(bar.ctx.input(|i| i.key_pressed(key)));
}

#[test]
fn row_return_held_keys_stop_at_the_menu_until_key_up() {
    check_held_keys(false);
}

#[test]
fn row_return_held_keys_stay_filtered_during_other_seat_input() {
    check_held_keys(true);
}

fn check_held_keys(other: bool) {
    use egui::Key::*;
    for key in [Escape, Enter, Space] {
        let mut bar = Bar::new(PanelInput::Pin);
        toolkit::layer::set_human_keyboard(&bar.ctx, true);
        bar.calendar_hold(true);
        row_menu(&bar);
        let mut paint = menu_painter(&bar);
        bar.draw(keys(&[End, key]));
        paint();
        assert!(!bar.menu_open());
        bar.draw(vec![]);
        toolkit::layer::set_other_seat_input(&bar.ctx, other);
        check_menu_repeat(&mut bar, key);
    }
}

fn press_escape(bar: &mut Bar, serial: u32) {
    let id = egui::Id::unique("toolkit-escape-serial");
    bar.ctx.data_mut(|data| data.insert_temp(id, Some(serial)));
    assert!(bar.escape().is_empty());
    bar.ctx.data_mut(|data| data.remove::<Option<u32>>(id));
}

#[test]
fn row_return_person_can_escape_while_another_seat_holds_a_button() {
    let mut bar = pressed_menu();
    let mut paint = menu_painter(&bar);
    toolkit::layer::set_other_seat_input(&bar.ctx, true);
    bar.pointer_pass(None, None, true);
    press_escape(&mut bar, 45);
    assert!(paint().is_some(), "another seat cannot dismiss the menu");
    bar.pointer_pass(None, None, false);
    press_escape(&mut bar, 46);
    paint();
    assert!(!bar.menu_open());
}

#[test]
fn row_menu_uses_the_persons_keys_and_the_mouse_pick_path() {
    use egui::Key::*;
    let mut bar = Bar::new(PanelInput::Pin);
    toolkit::layer::set_human_keyboard(&bar.ctx, true);
    bar.click_clock();
    row_menu(&bar);
    let mut paint = menu_painter(&bar);
    assert_eq!(paint().unwrap().path, [None]);
    toolkit::layer::set_other_seat_input(&bar.ctx, true);
    assert!(bar.draw(keys(&[ArrowDown, Enter, Escape])).is_empty());
    assert_eq!(paint().unwrap().path, [None]);
    toolkit::layer::set_other_seat_input(&bar.ctx, false);
    assert!(bar.draw(keys(&[ArrowDown, ArrowRight])).is_empty());
    assert_eq!(paint().unwrap().depth, 1);
    assert!(bar.escape().is_empty());
    assert_eq!(paint().unwrap().path, [Some("More".into())]);
    assert!(bar.draw(keys(&[ArrowRight, ArrowLeft, ArrowUp])).is_empty());
    assert_eq!(paint().unwrap().path, [Some("Last".into())]);
    assert!(bar.draw(keys(&[Home, ArrowRight, Enter])).is_empty());
    paint();
    assert!(!bar.menu_open());
    let calls = bar.draw(vec![]);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "scene-topbar");
    assert_eq!(calls[0].1, "choose");
    assert!(calls[0].2.get("driver").is_none());
    assert_eq!(calls[0].2["item"]["id"], 42);
    assert_eq!(bar.snapshot("right").target_fraction, 1.0);
}

#[test]
fn row_menu_keeps_keys_out_of_search_then_leaves_the_page_its_keyboard() {
    let mut page = launcher();
    grant_launcher_keyboard(&mut page);
    toolkit::layer::set_human_keyboard(&page.ctx, true);
    row_menu(&page);
    let mut paint = menu_painter(&page);
    let mut events = keys(&[egui::Key::End, egui::Key::Space]);
    events.push(egui::Event::Text(" ".into()));
    assert!(page.draw(events).is_empty());
    paint();
    assert!(!page.menu_open());
    let calls = page.draw(vec![]);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "last");
    let calls = page.draw(vec![egui::Event::Text("x".into())]);
    assert!(
        calls
            .iter()
            .any(|(_, cmd, body)| cmd == "filter" && body["value"] == "x")
    );
}

#[test]
fn foreign_hover_cannot_supply_a_physical_bar_pick() {
    let mut bar = pressed_menu();
    let mut menu = window_menu::test_program(bar.program.state.clone(), bar.program.send.clone());
    let ctx = egui::Context::default();
    menu.setup(&ctx);
    let info = SurfaceInfo {
        height: 720,
        ..bar.info.clone()
    };
    let [last] = window_menu::painted_rows(&mut menu, &ctx, &info, 0, ["Last"]);
    let pos = (last.center().to_vec2() / ctx.zoom_factor()).to_pos2();
    let mut paint = |other, events| {
        toolkit::layer::set_other_seat_input(&ctx, other);
        let raw = egui::RawInput {
            events,
            ..Default::default()
        };
        ctx.run_ui(raw, |ui| menu.show(ui, &info))
            .drop_without_applying_deltas();
    };
    paint(true, vec![egui::Event::PointerMoved(pos)]);
    bar.draw(keys(&[egui::Key::Enter]));
    paint(false, vec![]);
    if let Ok(Outgoing::BarPick(pick)) = bar.receive.try_recv() {
        panic!(
            "Return ran the other seat's row (physical={})",
            pick.physical()
        );
    }
    assert!(bar.menu_open());

    for pressed in [true, false] {
        paint(
            true,
            vec![egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }],
        );
    }
    assert!(matches!(bar.receive.try_recv(), Ok(Outgoing::BarPick(pick)) if !pick.physical()));
}

#[test]
fn foreign_hover_bus_open_leaves_no_action_for_return() {
    let mut bar = pressed_menu();
    let mut paint = menu_painter(&bar);
    bar.draw(keys(&[egui::Key::End]));
    assert_eq!(paint().unwrap().path, [Some("Last".into())]);
    let state = bar.program.state.clone();
    let drive = |args| window_menu::drive(&state, "comp", &args, "local:agent");
    let (list, _) = drive(json!({"op":"list"})).unwrap();
    let serial = &list["serial"];
    for path in [json!(["Last"]), json!(["More", "Choose"])] {
        assert!(drive(json!({"op":"open","serial":serial,"path":path})).is_err());
    }
    drive(json!({"op":"open","serial":serial,"path":["More"]})).unwrap();
    bar.draw(keys(&[egui::Key::Enter]));
    paint();
    let current = paint().unwrap();
    assert_eq!(current.path, [Some("More".into()), None]);
    assert_eq!(current.depth, 1);
    assert!(bar.receive.try_recv().is_err());
}

#[test]
fn row_menu_paths_and_serial_belong_to_one_opening() {
    let bar = Bar::new(PanelInput::Pin);
    let drive = |args| window_menu::drive(&bar.program.state, "comp", &args, "local:agent");
    row_menu(&bar);
    let (list, _) = drive(json!({"op":"list"})).unwrap();
    assert_eq!(
        list["target"],
        json!({"scene":"topbar","node":"apps_btn","item":42,"kind":"context","output":"o_test"})
    );
    assert_eq!(list["menus"][0]["rows"][1]["label"], "More");
    let serial = &list["serial"];
    let mut paint = menu_painter(&bar);
    drive(json!({"op":"open","serial":serial,"path":["More"]})).unwrap();
    paint();
    assert_eq!(paint().unwrap().depth, 1);
    for label in ["Disabled", "Same", "More", "Missing"] {
        assert!(drive(json!({"op":"pick","serial":serial,"path":[label]})).is_err());
    }
    row_menu(&bar);
    let (next, _) = drive(json!({"op":"list"})).unwrap();
    assert_ne!(next["serial"], *serial);
    for op in ["open", "pick", "close"] {
        assert!(matches!(
            drive(json!({"op":op,"serial":serial,"path":["Last"]})),
            Err(window_menu::SCENE_STALE)
        ));
    }
    drive(json!({"op":"close","serial":next["serial"]})).unwrap();
    assert!(!bar.menu_open());
}

#[tokio::test]
async fn row_menu_bus_pick_has_a_driver_and_no_autofocus() {
    use idle_bus::{Service, native, ready};
    let broker = test_broker::Broker::start();
    let _settings = Service::start(&broker, "settingsd").await;
    let comp = Service::start(&broker, "comp").await;
    let (_citizen, mut requests, citizen_task) = native(&broker, "scene-topbar").await;
    let (agent, _incoming, agent_task) = native(&broker, "agent").await;
    let (client, incoming, forward) = native(&broker, "shell").await;
    let mut bar = pressed_menu();
    let outputs = bar.program.state.lock().unwrap().outputs.clone();
    comp.responses
        .lock()
        .unwrap()
        .insert("comp.props.get".into(), outputs);
    let (_send, recv) = tokio::sync::mpsc::unbounded_channel();
    let worker = tokio::spawn(worker_connected(
        client,
        "shell".into(),
        "comp".into(),
        bar.program.state.clone(),
        recv,
        incoming,
    ));
    note_edge_event(&bar, "scene-topbar", "click", "top");
    let list = agent
        .call("shell", "shell.ui.menu", json!({"op":"list"}))
        .await
        .unwrap();
    bar.pointer_pass(None, Some(38), false);
    row_menu(&bar);
    let stale = json!({"op":"pick","serial":list["serial"],"path":["Last"]}).to_string();
    let (rc, reply, _) = agent
        .call_with_headers_raw("shell", "shell.ui.menu", &BTreeMap::new(), &stale)
        .await
        .unwrap();
    let refusal: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(rc, 10);
    assert_eq!(refusal["error_code"], "MENU_REFUSED");
    assert_eq!(refusal["reason"], "STALE");
    let list = agent
        .call("shell", "shell.ui.menu", json!({"op":"list"}))
        .await
        .unwrap();
    agent
        .call(
            "shell",
            "shell.ui.menu",
            json!({"op":"pick","serial":list["serial"],"path":["More","Choose"]}),
        )
        .await
        .unwrap();
    let request = ready("scene pick", requests.recv()).await.unwrap();
    assert_eq!(request.header("viu_input"), Some("bus"));
    assert_eq!(request.command, "choose");
    let body: Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(body["driver"], "local:agent");
    assert_eq!(body["item"]["id"], 42);
    assert_eq!(body["item"]["tip"], "private");
    assert!(!bar.menu_open());
    hold_launcher(&mut bar, "scene-topbar");
    assert!(bar.program.state.lock().unwrap().autofocus.is_empty());
    // The driven pick owes the return even before the citizen replies.
    bar.program.presentation(&bar.ctx, &bar.info);
    let calls = bar.draw(vec![]);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].2["release_serial"], 38);
    worker.abort();
    for task in [citizen_task, agent_task, forward] {
        task.abort();
    }
}

#[test]
fn clock_and_escape_name_their_own_press() {
    let mut bar = Bar::new(PanelInput::Pin);
    toolkit::layer::set_human_keyboard(&bar.ctx, true);
    let pos = bar.program.views["test"].1.layout().nodes["clock"].center();
    bar.draw(vec![egui::Event::PointerMoved(pos)]);
    bar.ctx.data_mut(|data| {
        data.insert_temp(egui::Id::unique("toolkit-pointer-keyboard"), true);
        data.insert_temp(egui::Id::unique("toolkit-press-serial"), Some(37_u32));
    });
    bar.pointer_pass(Some(37), None, false);
    let calls = bar.draw(vec![egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    }]);
    let click = calls.iter().find(|(_, cmd, _)| cmd == "calendar").unwrap();
    assert_eq!(click.2["release_serial"], 37);
    bar.pointer_pass(None, Some(37), false);
    let up = bar.draw(vec![egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    assert!(!up.iter().any(|(_, cmd, _)| cmd == "comp.panel.focus"));
    bar.calendar_hold(true);
    bar.ctx.data_mut(|data| {
        data.insert_temp(egui::Id::unique("toolkit-escape-serial"), Some(42_u32));
    });
    assert_eq!(bar.escape()[0].2["release_serial"], 42);
}

#[test]
fn mixed_seat_bar_return_follows_only_the_human_release() {
    let mut bar = Bar::new(PanelInput::Pin);
    toolkit::layer::set_human_keyboard(&bar.ctx, true);
    let pos = egui::pos2(450.0, 18.0);
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    bar.ctx.data_mut(|data| {
        data.insert_temp(egui::Id::unique("toolkit-pointer-keyboard"), true);
        data.insert_temp(egui::Id::unique("toolkit-press-serial"), Some(51_u32));
    });
    bar.pointer_pass(Some(51), None, false);
    bar.draw(vec![egui::Event::PointerMoved(pos), button(true)]);
    toolkit::layer::set_other_seat_input(&bar.ctx, true);
    bar.pointer_pass(None, Some(51), false);
    let calls = bar.draw(vec![egui::Event::PointerMoved(pos), button(false)]);
    assert!(
        calls
            .iter()
            .any(|(_, cmd, args)| { cmd == "comp.panel.focus" && args["release_serial"] == 51 })
    );

    bar.pointer_pass(None, None, true);
    let agent = bar.draw(vec![button(true), button(false)]);
    assert!(!agent.iter().any(|(_, cmd, _)| cmd == "comp.panel.focus"));
}

#[test]
fn another_seat_puts_the_persons_return_off_for_one_pass_only() {
    let mut bar = Bar::new(PanelInput::Pin);
    toolkit::layer::set_human_keyboard(&bar.ctx, true);
    bar.ctx.data_mut(|data| {
        data.insert_temp(egui::Id::unique("toolkit-pointer-keyboard"), true);
    });
    // The other seat keeps its button down, and clicks on, for the whole test.
    toolkit::layer::set_other_seat_input(&bar.ctx, true);
    let key = ("test".into(), "top".into());
    bar.pointer_pass(None, Some(53), true);
    bar.program.finish_bar_press(&bar.ctx, &key, true);
    assert!(bar.receive.try_recv().is_err());
    bar.pointer_pass(None, None, true);
    bar.program.finish_bar_press(&bar.ctx, &key, true);
    let calls = bar.draw(vec![]);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "comp.panel.focus");
    assert_eq!(calls[0].2["release_serial"], 53);
    assert!(bar.draw(vec![]).is_empty());
}

#[test]
fn a_press_that_another_seat_may_have_fired_is_judged_by_the_holds() {
    for open in [false, true] {
        let mut bar = Bar::new(PanelInput::Pin);
        toolkit::layer::set_human_keyboard(&bar.ctx, true);
        bar.ctx.data_mut(|data| {
            data.insert_temp(egui::Id::unique("toolkit-pointer-keyboard"), true);
        });
        let key = ("test".into(), "top".into());
        bar.pointer_pass(Some(61), None, true);
        bar.program.finish_bar_press(&bar.ctx, &key, true);
        // The button comes up while the page's hold is still on its way.
        bar.pointer_pass(None, Some(61), false);
        bar.program.finish_bar_press(&bar.ctx, &key, false);
        assert!(bar.receive.try_recv().is_err());
        if open {
            bar.calendar_hold(true);
        }
        bar.pointer_pass(None, None, false);
        bar.program.finish_bar_press(&bar.ctx, &key, false);
        let returned = std::iter::from_fn(|| bar.receive.try_recv().ok())
            .any(|message| matches!(message, Outgoing::PanelRelease(_, Some(61))));
        assert_eq!(returned, !open);
    }
}

#[test]
fn empty_press_and_cancelled_button_return_on_release() {
    for on_button in [false, true] {
        let mut bar = Bar::new(PanelInput::Pin);
        toolkit::layer::set_human_keyboard(&bar.ctx, true);
        let layout = bar.program.views["test"].1.layout();
        let empty = egui::pos2(
            (layout.nodes["settings_btn"].right() + layout.nodes["clock"].left()) / 2.0,
            18.0,
        );
        let start = if on_button {
            layout.nodes["term_btn"].center()
        } else {
            empty
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        bar.draw(vec![egui::Event::PointerMoved(start)]);
        bar.ctx.data_mut(|data| {
            data.insert_temp(egui::Id::unique("toolkit-pointer-keyboard"), true);
            data.insert_temp(egui::Id::unique("toolkit-press-serial"), Some(51_u32));
        });
        bar.pointer_pass(Some(51), None, false);
        let down = bar.draw(vec![button(start, true)]);
        assert!(!down.iter().any(|(_, cmd, _)| cmd == "comp.panel.focus"));
        bar.draw(vec![egui::Event::PointerMoved(empty)]);
        assert!(toolkit::layer::pointer_keyboard(&bar.ctx));
        bar.pointer_pass(None, Some(51), false);
        let up = bar.draw(vec![button(empty, false)]);
        let release = up.iter().find(|(_, cmd, _)| cmd == "comp.panel.focus");
        let release = release.unwrap_or_else(|| panic!("{start:?} to {empty:?}: {down:?} {up:?}"));
        assert_eq!(release.2["release_serial"], 51);

        bar.calendar_hold(true);
        bar.ctx.data_mut(|data| {
            data.insert_temp(egui::Id::unique("toolkit-press-serial"), Some(52_u32));
        });
        bar.pointer_pass(Some(52), None, false);
        bar.draw(vec![button(empty, true)]);
        bar.pointer_pass(None, Some(52), false);
        let up = bar.draw(vec![button(empty, false)]);
        assert!(!up.iter().any(|(_, cmd, _)| cmd == "comp.panel.focus"));
    }
}

fn launcher() -> Bar {
    let mut bar = Bar::with_calendar(PanelInput::Hide, "left", "test", "left");
    bar.info.width = 440;
    bar.info.height = 864;
    bar
}

fn activate_apps(bar: &Bar, activation: &str) {
    let mut opener = Bar::new(PanelInput::Reveal);
    opener.program.state = bar.program.state.clone();
    toolkit::drive::install(&opener.ctx, "shell");
    opener.draw(vec![]);
    let layout = opener.program.views["test"].1.layout();
    let button = layout
        .placed
        .iter()
        .find(|item| item.id == "apps_btn")
        .unwrap();
    let focus = egui::Id::unique(("scene-node", &button.key));
    let pos = layout.nodes["apps_btn"].center();
    let calls = match activation {
        "hover" => opener.draw(vec![egui::Event::PointerMoved(pos)]),
        "press" => {
            opener.draw(vec![egui::Event::PointerMoved(pos)]);
            opener.draw(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }])
        }
        "key" | "bus" => {
            opener.ctx.memory_mut(|m| m.request_focus(focus));
            if activation == "key" {
                opener.draw(vec![egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }])
            } else {
                assert!(
                    toolkit::drive::request(&opener.ctx, 1, "ui.key", &json!({"key":"Space"}))
                        .is_none()
                );
                (0..6).flat_map(|_| opener.draw(vec![])).collect()
            }
        }
        _ => unreachable!(),
    };
    let (citizen, _, body) = calls
        .iter()
        .find(|(_, command, body)| {
            command
                == if activation == "hover" {
                    "popup_hover"
                } else {
                    "apps"
                }
                && body["node"] == "apps_btn"
        })
        .unwrap_or_else(|| panic!("{activation}: {calls:?}"));
    assert_eq!(citizen, "scene-topbar");
    assert_eq!(body["activation"] == "pointer", activation == "press");
}

fn hold_launcher(bar: &mut Bar, citizen: &str) {
    bar.hold_with_autofocus("o_test", "left", "scene-launcher", true, Some(citizen));
    assert_eq!(bar.page("left").as_deref(), Some("scene-launcher"));
    assert_eq!(bar.snapshot("left").target_fraction, 1.0);
}

#[test]
fn launcher_autofocus_waits_for_reveal_and_grant() {
    for (activation, grants) in [
        ("press", true),
        ("key", true),
        ("hover", false),
        ("refused", false),
    ] {
        let mut bar = launcher();
        activate_apps(
            &bar,
            if activation == "refused" {
                "press"
            } else {
                activation
            },
        );
        hold_launcher(&mut bar, "scene-topbar");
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
            let Ok(Outgoing::PanelAcquire(key, ticket)) = bar.receive.try_recv() else {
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
            Ok(Outgoing::PanelRelease(_, None))
        ));
        bar.program.presentation(&bar.ctx, &bar.info);
        assert!(bar.receive.try_recv().is_err());
    }
}

#[test]
fn launcher_autofocus_checks_the_scene_and_spends_a_fresh_physical_event() {
    for denied in [
        "other citizen",
        "newer click",
        "already used",
        "expired",
        "bus event",
    ] {
        let mut bar = launcher();
        activate_apps(&bar, "press");
        match denied {
            "already used" => {
                hold_launcher(&mut bar, "scene-topbar");
                bar.hold("o_test", "left", "scene-launcher", false);
            }
            "expired" => {
                bar.program
                    .state
                    .lock()
                    .unwrap()
                    .autofocus_events
                    .0
                    .get_mut("scene-topbar")
                    .unwrap()
                    .deadline -= AUTOFOCUS_EVENT_AGE;
            }
            "bus event" => activate_apps(&bar, "bus"),
            "newer click" => note_edge_event(&bar, "scene-calendar", "click", "top"),
            _ => {}
        }
        hold_launcher(
            &mut bar,
            if denied == "other citizen" {
                "scene-calendar"
            } else {
                "scene-topbar"
            },
        );
        if denied == "newer click" {
            present_launcher(&mut bar);
            assert!(
                bar.receive.try_recv().is_err(),
                "the older click asked for focus"
            );
        }
        let key = ("test".into(), "left".into());
        assert!(
            !bar.program
                .state
                .lock()
                .unwrap()
                .autofocus
                .contains_key(&key),
            "{denied}"
        );
    }
    let mut bar = launcher();
    activate_apps(&bar, "press");
    activate_apps(&bar, "hover");
    hold_launcher(&mut bar, "scene-topbar");
    present_launcher(&mut bar);
    assert!(
        matches!(bar.receive.try_recv(), Ok(Outgoing::PanelAcquire(_, _))),
        "hover cleared the click"
    );
}

fn note_edge_event(bar: &Bar, citizen: &str, kind: &str, edge: &str) {
    bar.program.state.lock().unwrap().autofocus_events.note(
        &bar.ctx,
        citizen,
        &json!({"kind": kind}),
        Some(&("test".into(), edge.into())),
    );
}

fn present_launcher(bar: &mut Bar) {
    bar.program.presentation(&bar.ctx, &bar.info);
    bar.program.state.lock().unwrap().started -= Duration::from_secs(1);
    bar.program.presentation(&bar.ctx, &bar.info);
    assert!(matches!(bar.receive.try_recv(), Ok(Outgoing::Register(..))));
}

fn grant_launcher_keyboard(bar: &mut Bar) -> (Key, u64) {
    activate_apps(bar, "press");
    hold_launcher(bar, "scene-topbar");
    present_launcher(bar);
    let Ok(Outgoing::PanelAcquire(key, ticket)) = bar.receive.try_recv() else {
        panic!("launcher did not ask for keyboard");
    };
    finish_panel_autofocus(
        &mut bar.program.state.lock().unwrap(),
        key.clone(),
        ticket,
        true,
    );
    bar.draw(vec![]);
    assert!(bar.ctx.memory(|m| m.has_focus(view::field_id("search"))));
    (key, ticket)
}

#[test]
fn page_change_releases_launcher_keyboard() {
    for press in [false, true] {
        let mut bar = launcher();
        let (key, _) = grant_launcher_keyboard(&mut bar);
        if press {
            activate_apps(&bar, "press");
        }
        bar.hold("o_test", "left", "scene-calendar", true);
        assert_eq!(bar.page("left").as_deref(), Some("scene-calendar"));
        bar.program.presentation(&bar.ctx, &bar.info);
        assert!(
            matches!(bar.receive.try_recv(), Ok(Outgoing::PanelRelease(released, None)) if released == key),
            "page change did not release the keyboard (sibling press: {press})"
        );
        bar.hold("o_test", "left", "scene-calendar", false);
        bar.program.presentation(&bar.ctx, &bar.info);
        assert!(bar.receive.try_recv().is_err(), "close released twice");
    }
}

fn mount_replacement(bar: &Bar) {
    let source = include_str!("../../../../share/scenes/launcher/scene.mix")
        .replace("name: launcher", "name: replacement")
        .replace("citizen: scene-launcher", "citizen: scene-replacement")
        .replace("search", "second_field");
    bar.program
        .state
        .lock()
        .unwrap()
        .store
        .request_mounted(
            SceneCommand::Load,
            &source,
            &Value::Null,
            Some(&SceneMount {
                output: "test",
                owner: "scenes",
                accepted_at: 3,
            }),
        )
        .unwrap();
}

fn keyboard_messages(bar: &mut Bar) -> Vec<(Key, bool)> {
    let mut sent = Vec::new();
    while let Ok(message) = bar.receive.try_recv() {
        match message {
            Outgoing::PanelAcquire(key, _) => sent.push((key, true)),
            Outgoing::PanelRelease(key, _) => sent.push((key, false)),
            _ => {}
        }
    }
    sent
}

#[test]
fn a_held_page_that_is_away_for_a_moment_still_earns_the_keyboard() {
    for back in [true, false] {
        let mut bar = launcher();
        mount_replacement(&bar);
        let (key, _) = grant_launcher_keyboard(&mut bar);
        activate_apps(&bar, "press");
        bar.hold_with_autofocus(
            "o_test",
            "left",
            "scene-replacement",
            true,
            Some("scene-topbar"),
        );
        let hold_page = |bar: &Bar, page: &str| {
            let mut state = bar.program.state.lock().unwrap();
            state.holds.get_mut(&key).unwrap().page = Some(page.into());
        };
        // A hold names only a page that is there, so take it away afterwards.
        hold_page(&bar, "scene-away");
        bar.program.presentation(&bar.ctx, &bar.info);
        assert!(
            keyboard_messages(&mut bar).is_empty(),
            "decided without the page"
        );
        if back {
            hold_page(&bar, "scene-replacement");
        } else {
            let mut state = bar.program.state.lock().unwrap();
            let Some(PanelAutofocus::Reveal(request)) = state.autofocus.get_mut(&key) else {
                panic!("the request did not wait for the page");
            };
            request.deadline -= AUTOFOCUS_EVENT_AGE;
        }
        bar.program.presentation(&bar.ctx, &bar.info);
        bar.program.state.lock().unwrap().started -= Duration::from_secs(1);
        bar.program.presentation(&bar.ctx, &bar.info);
        // A page that is back asks; one that stays away gives the keyboard back.
        assert_eq!(keyboard_messages(&mut bar), [(key.clone(), back)]);
    }
}

#[test]
fn page_change_to_an_autofocus_page_keeps_the_keyboard() {
    for outcome in ["grant", "refuse", "expire"] {
        let mut bar = launcher();
        mount_replacement(&bar);
        let (key, first_ticket) = grant_launcher_keyboard(&mut bar);
        activate_apps(&bar, "press");
        bar.hold_with_autofocus(
            "o_test",
            "left",
            "scene-replacement",
            true,
            Some("scene-topbar"),
        );
        assert_eq!(bar.page("left").as_deref(), Some("scene-replacement"));
        if outcome == "expire" {
            let mut state = bar.program.state.lock().unwrap();
            let Some(PanelAutofocus::Reveal(request)) = state.autofocus.get_mut(&key) else {
                panic!("replacement has no pending autofocus");
            };
            request.deadline -= AUTOFOCUS_EVENT_AGE;
        }
        bar.program.presentation(&bar.ctx, &bar.info);
        if outcome != "expire" {
            let Ok(Outgoing::PanelAcquire(next, ticket)) = bar.receive.try_recv() else {
                panic!("replacement did not acquire before releasing");
            };
            assert_eq!(next, key);
            assert_ne!(ticket, first_ticket);
            assert!(bar.receive.try_recv().is_err());
            finish_panel_autofocus(
                &mut bar.program.state.lock().unwrap(),
                key.clone(),
                ticket,
                outcome == "grant",
            );
        }
        if outcome == "grant" {
            bar.draw(vec![]);
            assert!(
                bar.ctx
                    .memory(|m| m.has_focus(view::field_id("second_field")))
            );
        } else {
            bar.program.presentation(&bar.ctx, &bar.info);
            assert!(
                matches!(bar.receive.try_recv(), Ok(Outgoing::PanelRelease(released, None)) if released == key),
                "{outcome} did not release the keyboard"
            );
        }
        assert!(bar.receive.try_recv().is_err());
    }
}

#[test]
fn press_inside_the_panel_keeps_the_keyboard_across_a_page_change() {
    let mut bar = launcher();
    let (key, _) = grant_launcher_keyboard(&mut bar);
    let pos = bar.program.views["test"].1.layout().nodes["tab_craft"].center();
    bar.draw(vec![egui::Event::PointerMoved(pos)]);
    let calls: Vec<_> = [true, false]
        .into_iter()
        .flat_map(|pressed| {
            bar.draw(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }])
        })
        .collect();
    assert!(
        calls
            .iter()
            .any(|(citizen, command, body)| citizen == "scene-launcher"
                && command == "tab"
                && body["kind"] == "click"),
        "{calls:?}"
    );
    bar.hold("o_test", "left", "scene-calendar", true);
    assert_eq!(bar.page("left").as_deref(), Some("scene-calendar"));
    bar.program.presentation(&bar.ctx, &bar.info);
    assert!(
        bar.receive.try_recv().is_err(),
        "page change released after a press inside"
    );
    bar.hold("o_test", "left", "scene-calendar", false);
    bar.program.presentation(&bar.ctx, &bar.info);
    assert!(
        matches!(bar.receive.try_recv(), Ok(Outgoing::PanelRelease(released, None)) if released == key)
    );
    bar.program.presentation(&bar.ctx, &bar.info);
    assert!(bar.receive.try_recv().is_err());
}

#[test]
fn launcher_autofocus_waits_for_the_field_to_be_available() {
    let mut bar = launcher();
    let source = include_str!("../../../../share/scenes/launcher/scene.mix");
    let disabled = source.replacen("search: {\"", "search: {\"enabled\":false,\"", 1);
    let load = |bar: &Bar, source| {
        bar.program
            .state
            .lock()
            .unwrap()
            .store
            .request_mounted(
                SceneCommand::Load,
                source,
                &Value::Null,
                Some(&SceneMount {
                    output: "test",
                    owner: "scenes",
                    accepted_at: 1,
                }),
            )
            .unwrap();
    };
    load(&bar, &disabled);
    activate_apps(&bar, "press");
    hold_launcher(&mut bar, "scene-topbar");
    bar.program.presentation(&bar.ctx, &bar.info);
    bar.program.state.lock().unwrap().started -= Duration::from_secs(1);
    bar.program.presentation(&bar.ctx, &bar.info);
    assert!(matches!(bar.receive.try_recv(), Ok(Outgoing::Register(..))));
    let Ok(Outgoing::PanelAcquire(key, ticket)) = bar.receive.try_recv() else {
        panic!("launcher did not ask for keyboard");
    };
    finish_panel_autofocus(&mut bar.program.state.lock().unwrap(), key, ticket, true);
    bar.draw(vec![]);
    assert!(!bar.ctx.memory(|m| m.has_focus(view::field_id("search"))));

    load(&bar, source);
    bar.draw(vec![]);
    assert!(bar.ctx.memory(|m| m.has_focus(view::field_id("search"))));
}

#[tokio::test]
async fn slow_launcher_grant_does_not_block_the_shell_or_outlive_close() {
    let broker = test_broker::Broker::start();
    let _settings = idle_bus::Service::start(&broker, "settingsd").await;
    let (comp, mut commands, comp_forward) = idle_bus::native(&broker, "comp").await;
    let comp = Arc::new(comp);
    let reply_client = comp.clone();
    let outputs = launcher().program.state.lock().unwrap().outputs.clone();
    let (focus_send, mut focus_recv) = tokio::sync::mpsc::unbounded_channel();
    let comp_task = tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            if command.command == "comp.panel.focus" {
                focus_send.send(command).unwrap();
            } else if !command.is_topic_delivery() {
                let body = if command.command == "comp.props.get" {
                    outputs.to_string()
                } else {
                    "{}".into()
                };
                reply_client
                    .respond_parts(
                        command.generation,
                        &command.from,
                        &command.command,
                        command.id.as_deref(),
                        0,
                        &body,
                    )
                    .await
                    .unwrap();
            }
        }
    });
    let mut bar = launcher();
    let (shell, incoming, forward) = idle_bus::native(&broker, "shell").await;
    let (_, receive) = tokio::sync::mpsc::unbounded_channel();
    let outgoing = std::mem::replace(&mut bar.receive, receive);
    let task = tokio::spawn(worker_connected(
        shell,
        "shell".into(),
        "comp".into(),
        bar.program.state.clone(),
        outgoing,
        incoming,
    ));
    let key = ("test".into(), "left".into());
    for change in ["close", "replace", "press", "reopen"] {
        activate_apps(&bar, "press");
        hold_launcher(&mut bar, "scene-topbar");
        bar.program.presentation(&bar.ctx, &bar.info);
        bar.program.state.lock().unwrap().started -= Duration::from_secs(1);
        bar.program.presentation(&bar.ctx, &bar.info);
        let acquire = idle_bus::ready(
            &format!("in-flight acquire before {change}"),
            focus_recv.recv(),
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&acquire.body).unwrap()["acquire"],
            true
        );

        let receipt = idle_bus::ready(
            "shell while compositor waits",
            comp.call("shell", "test.checkpoint", json!({})),
        )
        .await
        .unwrap();
        assert_eq!(receipt, json!({"settled":true}));
        assert!(matches!(
            bar.program.state.lock().unwrap().autofocus.get(&key),
            Some(PanelAutofocus::Requested(..))
        ));

        if change == "replace" {
            bar.hold("o_test", "left", "scene-calendar", true);
        } else {
            bar.hold("o_test", "left", "scene-launcher", false);
        }
        bar.program.presentation(&bar.ctx, &bar.info);
        if matches!(change, "reopen" | "press") {
            activate_apps(&bar, if change == "press" { "press" } else { "hover" });
            hold_launcher(&mut bar, "scene-topbar");
            bar.program.state.lock().unwrap().started -= Duration::from_secs(1);
            bar.program.presentation(&bar.ctx, &bar.info);
        }
        let acknowledge = |command: bus::IncomingCommand, rc, body: &'static str| {
            let responder = comp.clone();
            async move {
                responder
                    .respond_parts(
                        command.generation,
                        &command.from,
                        &command.command,
                        command.id.as_deref(),
                        rc,
                        body,
                    )
                    .await
                    .unwrap();
            }
        };
        if change != "reopen" {
            acknowledge(acquire, 0, r#"{"accepted":true}"#).await;
        }
        // A timed-out reply still leaves an admitted request ahead of release.
        let release = idle_bus::ready("ordered release", focus_recv.recv())
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&release.body).unwrap()["acquire"],
            false
        );
        acknowledge(release, 10, r#"{"error":"busy"}"#).await;
        let retry = idle_bus::ready("release retry", focus_recv.recv())
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&retry.body).unwrap()["acquire"],
            false
        );
        acknowledge(retry, 0, r#"{"accepted":true}"#).await;

        if change == "press" {
            // A real reopening was already queued when the release got busy.
            let next = idle_bus::ready("acquire after retry", focus_recv.recv())
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&next.body).unwrap()["acquire"],
                true
            );
            acknowledge(next, 0, r#"{"accepted":true}"#).await;
            bar.hold("o_test", "left", "scene-launcher", false);
            bar.program.presentation(&bar.ctx, &bar.info);
            let close = idle_bus::ready("second close", focus_recv.recv())
                .await
                .unwrap();
            acknowledge(close, 0, r#"{"accepted":true}"#).await;
        }

        bar.draw(vec![]);
        assert!(!bar.ctx.memory(|m| m.has_focus(view::field_id("search"))));
        assert!(
            !bar.program
                .state
                .lock()
                .unwrap()
                .autofocus
                .contains_key(&key)
        );
    }
    task.abort();
    forward.abort();
    comp_task.abort();
    comp_forward.abort();
}
