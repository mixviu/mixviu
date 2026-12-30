// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use settings::view::View;

fn two_outputs(state: &mut State) {
    state.outputs = json!({
        "o_first": {"name":"first","default":true},
        "o_second": {"name":"second","default":false}
    });
    state
        .contexts
        .insert(("second".into(), "bottom".into()), egui::Context::default());
}

fn mount_page(state: &mut State, edge: &str) {
    let source = format!(
        "---\nscene: 1\nname: witness\ncitizen: mode-witness\nwindow: {{\"kind\":\"edge\",\"edge\":\"{edge}\"}}\n---\n```mix\nroot: {{widget: text, text: hello}}\n```\n"
    );
    state
        .store
        .request_mounted(
            SceneCommand::Load,
            "",
            &json!({ "source": source }),
            Some(&SceneMount {
                output: "first",
                owner: "mode-witness",
                accepted_at: 1,
            }),
        )
        .unwrap();
    assert_eq!(
        state.effective_page("first", edge).as_deref(),
        Some("scene-witness")
    );
    assert!(state.effective_page("second", edge).is_none());
}

fn click(state: &Shared, corner: &str) {
    topic(
        state,
        "comp",
        "comp.corner.clicked.v2",
        &json!({"output":"o_second","corner":corner,"button":"left","seat":"agent"}),
        false,
    );
}

fn pin_on_second(state: &mut State, edge: &str, from: &str) -> (u8, Value) {
    let args = json!({"output":"o_second","edge":edge,"mode":"pinned"});
    let command = bus::IncomingCommand {
        generation: 0,
        from: from.into(),
        command: "shell.panel.mode".into(),
        id: None,
        args: args.clone(),
        body: args.to_string(),
        headers: BTreeMap::new(),
    };
    dispatch_inner(state, "shell", &command, &args)
}

async fn settings_corner(with_page: bool) {
    let state = managed_state(true);
    {
        let mut shared = state.lock().unwrap();
        two_outputs(&mut shared);
        if with_page {
            mount_page(&mut shared, "bottom");
        }
        shared.panel("first", "bottom");
        shared.panel("second", "bottom");
        assert_eq!(shared.mode_owner("bottom").as_str(), Some("settings"));
    }
    click(&state, "bl");
    assert_eq!(state.lock().unwrap().mode_writes.len(), 1);

    let broker = test_broker::Broker::start();
    let (settings, mut requests, settings_forward) = idle_bus::native(&broker, "settingsd").await;
    let (client, _incoming, forward) = idle_bus::native(&broker, "shell").await;
    let pending = state.clone();
    let task = tokio::spawn(async move {
        assert!(flush(&pending, &client).await.is_none());
        assert!(flush(&pending, &client).await.is_none());
    });
    let command = idle_bus::ready("corner settings apply", requests.recv())
        .await
        .unwrap();
    assert_eq!(command.command, "settings.apply");
    let request: settings::ApplyRequest = serde_json::from_str(&command.body).unwrap();
    assert_eq!(
        request.changes,
        BTreeMap::from([
            ("shell.panels.bottom.mode".into(), json!("overlay")),
            ("shell.panels.bottom.autohide".into(), json!(false)),
        ])
    );
    settings
        .respond_parts(
            command.generation,
            &command.from,
            &command.command,
            command.id.as_deref(),
            0,
            &json!({"receipt":{"revision":settings::Revision(2)}}).to_string(),
        )
        .await
        .unwrap();
    task.await.unwrap();
    {
        let mut shared = state.lock().unwrap();
        let mut echo = idle_bus::snapshot(2, "first");
        echo.values.extend(request.changes);
        adopted(&mut shared, &echo);
        shared.preferences =
            crate::preferences::Preferences::prepare(&settings::view::Panels::of(&echo.values))
                .unwrap();
        shared.settings_snapshot = Some(echo);
        shared.apply_stored_mode("bottom");
        for output in ["first", "second"] {
            assert_eq!(
                shared.panel(output, "bottom").snapshot().mode,
                PanelMode::Pinned
            );
        }
    }
    assert!(requests.try_recv().is_err());
    forward.abort();
    settings_forward.abort();
}

#[tokio::test]
async fn settings_corner_on_empty_second_display() {
    settings_corner(true).await;
}

#[tokio::test]
async fn settings_corner_on_edge_empty_everywhere() {
    settings_corner(false).await;
}

#[test]
fn settings_bus_receipt_on_edge_empty_everywhere() {
    let state = managed_state(true);
    let mut shared = state.lock().unwrap();
    two_outputs(&mut shared);
    let (rc, receipt) = pin_on_second(&mut shared, "bottom", "operator");
    assert_eq!(rc, 0);
    assert_eq!(receipt["pending"], true, "{receipt}");
}

fn scene_state() -> State {
    let mut state = State::new();
    two_outputs(&mut state);
    state.settings_snapshot = Some(idle_bus::snapshot(1, "first"));
    state.scene_mode_owner = Some("scenes".into());
    state
}

#[test]
fn scene_corner_borrows_first_display_page_and_keeps_click_attribution() {
    let mut shared = scene_state();
    mount_page(&mut shared, "left");
    let state = Arc::new(Mutex::new(shared));
    click(&state, "tl");
    let mut shared = state.lock().unwrap();
    let (owner, args) = start_scene_write(&mut shared).expect("queued scene write");
    assert_eq!(owner, "scenes");
    assert_eq!(args["output"], "o_second");
    assert_eq!(args["page"], "scene-witness");
    assert_eq!(args["mode"], "pinned");
    assert_eq!(args["seat"], "agent");
    assert_eq!(
        shared.panel_seats[&("second".into(), "left".into())],
        "agent"
    );
}

#[test]
fn an_owner_that_takes_over_in_flight_applies_its_own_mode() {
    for (rc, reply) in [
        (0, json!({"edge":"bottom","mode":"pinned","stored":true})),
        (10, json!({"error_code":"SCENES_WRITE"})),
    ] {
        let mut state = scene_state();
        // The default settings own the bottom edge, so start without their records.
        state.preferences = crate::preferences::Preferences::default();
        assert_eq!(state.mode_owner("bottom").as_str(), Some("scenes"));
        mount_page(&mut state, "bottom");
        state.panel("second", "bottom");
        state.input_at("first", "bottom", PanelInput::Pin, Some(Source::human()));
        start_scene_write(&mut state).expect("queued scene write");
        let snapshot = state.settings_snapshot.clone().unwrap();
        state.preferences =
            crate::preferences::Preferences::prepare(&settings::view::Panels::of(&snapshot.values))
                .unwrap();
        assert_eq!(state.mode_owner("bottom").as_str(), Some("settings"));
        state.apply_stored_mode("bottom");
        assert_eq!(
            state.panel("first", "bottom").snapshot().mode,
            PanelMode::Pinned
        );
        assert_eq!(finish_scene_write(&mut state, rc, &reply), rc == 0);
        for output in ["first", "second"] {
            assert_eq!(
                state.panel(output, "bottom").snapshot().mode,
                PanelMode::Docked,
                "{output} after rc {rc}"
            );
        }
    }
}

#[test]
fn a_shown_mode_is_saved_unless_that_choice_is_in_flight() {
    // The bottom edge shows pinned on this display; docked is stored.
    for (edge, mode, queued) in [
        ("left", PanelMode::Pinned, 1),
        ("bottom", PanelMode::Hidden, 1),
        ("bottom", PanelMode::Pinned, 0),
    ] {
        let state = managed_state(false);
        let mut state = state.lock().unwrap();
        two_outputs(&mut state);
        state
            .panel("first", "bottom")
            .apply(Duration::ZERO, PanelInput::Pin)
            .unwrap();
        assert_eq!(state.stored_mode("bottom"), Some(PanelMode::Docked));
        state.mode_flight = Some(Flight {
            choices: vec![(edge.into(), mode)],
            revision: None,
            incarnation: "first".into(),
            deadline: Instant::now() + Duration::from_secs(3),
        });
        state.input_at("first", "bottom", PanelInput::Pin, Some(Source::human()));
        assert_eq!(state.mode_writes.len(), queued, "{edge} {mode:?} in flight");
    }
}

#[test]
fn a_newer_choice_queued_in_flight_survives_both_replies() {
    for (rc, reply) in [
        (0, json!({"edge":"left","mode":"pinned","stored":true})),
        (10, json!({"error_code":"SCENES_WRITE"})),
    ] {
        let mut state = scene_state();
        mount_page(&mut state, "left");
        state.input_at("first", "left", PanelInput::Pin, Some(Source::human()));
        start_scene_write(&mut state).expect("first write");
        state.input_at("first", "left", PanelInput::Dock, Some(Source::human()));
        assert_eq!(finish_scene_write(&mut state, rc, &reply), rc == 0);
        assert_eq!(
            state.panel("first", "left").snapshot().mode,
            PanelMode::Docked,
            "after rc {rc}"
        );
        let (_, args) = start_scene_write(&mut state).expect("newer write");
        assert_eq!(args["mode"], "docked");
    }
}

#[test]
fn a_refused_scene_write_leaves_the_other_display_alone() {
    let mut state = scene_state();
    mount_page(&mut state, "left");
    state.scene_modes.insert("left".into(), PanelMode::Docked);
    state.panel("first", "left");
    state.panel("second", "left");
    state.apply_stored_mode("left");
    state.input_at("second", "left", PanelInput::Pin, Some(Source::human()));
    start_scene_write(&mut state).expect("queued scene write");
    // A restored popup page changes the first display live, without a write.
    state.input_at("first", "left", PanelInput::Pin, None);
    assert!(!finish_scene_write(
        &mut state,
        10,
        &json!({"error_code":"SCENES_WRITE"})
    ));
    for (output, mode) in [("first", PanelMode::Pinned), ("second", PanelMode::Docked)] {
        assert_eq!(
            state.panel(output, "left").snapshot().mode,
            mode,
            "{output}"
        );
    }
}

#[test]
fn scene_bus_mode_on_edge_empty_everywhere_is_live_only() {
    let mut state = scene_state();
    let (rc, receipt) = pin_on_second(&mut state, "left", "operator");
    assert_eq!(rc, 0);
    assert_eq!(receipt["reason"], "EDGE_EMPTY");
    assert_eq!(receipt["persisted"], false);
    assert_eq!(receipt["mode"], "pinned");
    assert!(state.mode_writes.is_empty());
}

#[test]
fn choice_without_owner_or_page_waits_for_settings() {
    let mut shared = scene_state();
    shared.settings_snapshot = None;
    let state = Arc::new(Mutex::new(shared));
    click(&state, "tl");
    let mut shared = state.lock().unwrap();
    assert_eq!(shared.mode_writes.len(), 1);
    assert!(start_scene_write(&mut shared).is_none());
    assert_eq!(shared.mode_writes.len(), 1);
}

fn early_page_less_intent() -> State {
    let mut state = scene_state();
    let snapshot = state.settings_snapshot.take();
    queue(
        &mut state,
        "left",
        "o_second".into(),
        String::new(),
        PanelMode::Hidden,
        PanelMode::Pinned,
        Source::human(),
    );
    state
        .panel("second", "left")
        .apply(Duration::ZERO, PanelInput::Pin)
        .unwrap();
    state.settings_snapshot = snapshot;
    state
}

#[test]
fn early_page_less_intent_borrows_page_at_scene_submission() {
    let mut state = early_page_less_intent();
    mount_page(&mut state, "left");
    let (_, args) = start_scene_write(&mut state).expect("queued scene write");
    assert_eq!(args["page"], "scene-witness");
}

#[test]
fn early_page_less_intent_without_lender_is_dropped_live() {
    let mut state = early_page_less_intent();
    assert!(start_scene_write(&mut state).is_none());
    assert!(state.mode_writes.is_empty());
    assert!(state.scene_mode_flight.is_none());
    assert_eq!(
        state.panel("second", "left").snapshot().mode,
        PanelMode::Pinned
    );
}

fn held_lender() -> State {
    let mut state = scene_state();
    mount_page(&mut state, "left");
    state.holds.insert(
        ("first".into(), "left".into()),
        PanelHold {
            owner: "mode-witness".into(),
            page: Some("scene-witness".into()),
            anchor: None,
            opened_at: 1,
        },
    );
    state
}

#[test]
fn held_lender_blocks_corner_without_changing_seat() {
    let state = Arc::new(Mutex::new(held_lender()));
    click(&state, "tl");
    let mut shared = state.lock().unwrap();
    assert_eq!(
        shared.panel("second", "left").snapshot().mode,
        PanelMode::Hidden
    );
    assert!(shared.mode_writes.is_empty());
    assert!(
        !shared
            .panel_seats
            .contains_key(&("second".into(), "left".into()))
    );
}

#[test]
fn held_lender_blocks_direct_input() {
    let mut state = held_lender();
    state.input("second", "left", PanelInput::Pin);
    assert_eq!(
        state.panel("second", "left").snapshot().mode,
        PanelMode::Hidden
    );
    assert!(state.mode_writes.is_empty());
}

#[test]
fn held_lender_gives_its_close_hint_for_bus_mode() {
    let mut state = held_lender();
    let (rc, receipt) = pin_on_second(&mut state, "left", "operator");
    assert_eq!(rc, 10, "{receipt}");
    assert_eq!(receipt["error_code"], "PANEL_HELD");
    assert_eq!(receipt["hint"], r#"scenes.close {name: "witness"}"#);
}

#[test]
fn scene_citizen_cannot_pin_its_edge_from_another_display() {
    let mut state = scene_state();
    mount_page(&mut state, "left");
    let (rc, receipt) = pin_on_second(&mut state, "left", "mode-witness");
    assert_eq!(rc, 0);
    assert_eq!(receipt["reason"], "SCENE_SELF_MODE");
    assert_eq!(receipt["applied"], false);
    assert_eq!(
        state.panel("second", "left").snapshot().mode,
        PanelMode::Hidden
    );
    assert!(state.mode_writes.is_empty());
}
