// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

const CORNERS: [(&str, &str); 4] = [
    ("tl", "left"),
    ("bl", "bottom"),
    ("br", "right"),
    ("tr", "top"),
];

fn fixture() -> Shared {
    let mut state = State::new();
    for (_, edge) in CORNERS {
        state
            .contexts
            .insert(("example".into(), edge.into()), egui::Context::default());
        state
            .panel("example", edge)
            .apply(Duration::ZERO, PanelInput::SetMode(PanelMode::Hidden))
            .unwrap();
    }
    Arc::new(Mutex::new(state))
}

fn click(state: &Shared, corner: &str, button: &str, modifiers: &[&str]) {
    topic(
        state,
        "comp",
        "comp.corner.clicked.v2",
        &json!({
            "output":"example", "corner":corner, "button":button, "modifiers":modifiers
        }),
        false,
    );
}

fn modes(state: &Shared, edge: &str, expected: PanelMode) {
    let mut state = state.lock().unwrap();
    for (_, candidate) in CORNERS {
        assert_eq!(
            state.panel("example", candidate).snapshot().mode,
            if candidate == edge {
                expected
            } else {
                PanelMode::Hidden
            },
            "{candidate}"
        );
    }
}

#[test]
fn seated_corner_modes_queue_once_and_transient_inputs_do_not_write() {
    for (corner, edge) in CORNERS {
        let state = fixture();
        {
            let mut shared = state.lock().unwrap();
            shared.outputs = json!({"o_default":{"name":"default","default":true},"o_example":{"name":"example"}});
            let source = format!(
                "---\nscene: 1\nname: base\ncitizen: scene-base\nwindow: {{\"kind\":\"edge\",\"edge\":\"{edge}\"}}\n---\n```mix\nroot: {{widget: text, text: base}}\n```\n"
            );
            shared
                .store
                .request_mounted(
                    SceneCommand::Load,
                    "",
                    &json!({"source":source}),
                    Some(&SceneMount {
                        output: "example",
                        owner: "scenes",
                        accepted_at: 1,
                    }),
                )
                .unwrap();
            shared.settings_snapshot = Some(idle_bus::snapshot(1, "first"));
            shared.scene_mode_owner = Some("scenes".into());
            for input in [
                PanelInput::Reveal,
                PanelInput::Hide,
                PanelInput::ToggleShown,
                PanelInput::CornerEntered,
                PanelInput::CornerLeft,
                PanelInput::HolderReveal,
                PanelInput::HolderConceal,
            ] {
                shared.input("example", edge, input);
            }
            assert_eq!(shared.mode_seq, 0);
        }
        for (seq, button, expected) in [
            (1, "left", PanelMode::Pinned),
            (2, "right", PanelMode::Docked),
            (3, "right", PanelMode::Hidden),
        ] {
            click(&state, corner, button, &[]);
            modes(&state, edge, expected);
            let shared = state.lock().unwrap();
            assert_eq!(shared.mode_seq, seq);
            assert_eq!(shared.mode_writes.len(), 1);
            assert_eq!(shared.mode_writes[0].edge, edge);
            assert!(!shared.panels.contains_key(&("default".into(), edge.into())));
        }
        let mut shared = state.lock().unwrap();
        shared.holds.insert(
            ("example".into(), edge.into()),
            PanelHold {
                owner: "scenes".into(),
                page: Some("scene-base".into()),
                anchor: None,
                opened_at: 0,
            },
        );
        drop(shared);
        click(&state, corner, "left", &[]);
        assert_eq!(state.lock().unwrap().mode_seq, 3);
    }
}

#[test]
fn corner_left_toggles_pin_with_any_modifiers() {
    for (corner, edge) in CORNERS {
        for modifiers in [
            vec![],
            vec!["shift"],
            vec!["ctrl", "alt", "command", "shift"],
        ] {
            let state = fixture();
            click(&state, corner, "left", &modifiers);
            modes(&state, edge, PanelMode::Pinned);
            click(&state, corner, "left", &modifiers);
            modes(&state, edge, PanelMode::Hidden);
        }
    }
}

#[test]
fn corner_right_toggles_dock_with_any_modifiers_and_cycles_to_pin() {
    for (corner, edge) in CORNERS {
        for modifiers in [
            vec![],
            vec!["shift"],
            vec!["ctrl", "alt", "command", "shift"],
        ] {
            let state = fixture();
            click(&state, corner, "right", &modifiers);
            modes(&state, edge, PanelMode::Docked);
            click(&state, corner, "right", &modifiers);
            // Existing DockToggle returns to Hidden when no pointer/hold is active.
            modes(&state, edge, PanelMode::Hidden);
            click(&state, corner, "left", &[]);
            modes(&state, edge, PanelMode::Pinned);
            click(&state, corner, "left", &[]);
            modes(&state, edge, PanelMode::Hidden);
        }
    }
}

#[test]
fn corner_right_click_compatibility_topics_do_not_toggle_twice() {
    for (corner, edge) in CORNERS {
        let state = fixture();
        let body =
            json!({"output":"example", "corner":corner, "button":"right", "phase":"clicked"});
        topic(&state, "comp", "comp.corner.input", &body, false);
        modes(&state, edge, PanelMode::Hidden);
        click(&state, corner, "right", &[]);
        modes(&state, edge, PanelMode::Docked);
        topic(&state, "comp", "comp.corner.clicked", &body, false);
        topic(&state, "comp", "comp.corner.input", &body, false);
        modes(&state, edge, PanelMode::Docked);
    }
}

#[test]
fn corner_middle_click_does_nothing() {
    for (corner, edge) in CORNERS {
        let state = fixture();
        for mode in [PanelMode::Hidden, PanelMode::Pinned, PanelMode::Docked] {
            state
                .lock()
                .unwrap()
                .input("example", edge, PanelInput::SetMode(mode));
            for modifiers in [vec![], vec!["shift"]] {
                click(&state, corner, "middle", &modifiers);
                modes(&state, edge, mode);
            }
        }
    }
}

#[test]
fn panel_focus_report_retains_the_corner_seat_until_the_next_mode_transition() {
    let state = fixture();
    topic(
        &state,
        "comp",
        "comp.corner.clicked.v2",
        &json!({
            "output":"example", "corner":"tl", "button":"left", "seat":"agent"
        }),
        false,
    );
    modes(&state, "left", PanelMode::Pinned);
    let key = ("example".to_string(), "left".to_string());
    assert_eq!(state.lock().unwrap().panel_seats[&key], "agent");
    state
        .lock()
        .unwrap()
        .input("example", "left", PanelInput::HolderReveal);
    assert_eq!(state.lock().unwrap().panel_seats[&key], "agent");
    click(&state, "tl", "right", &[]);
    modes(&state, "left", PanelMode::Docked);
    assert_eq!(state.lock().unwrap().panel_seats[&key], "human");
}

fn panel_tips() -> TooltipProgram {
    let mut state = State::new();
    for output in ["DP-1", "DP-2"] {
        state.outputs[comp_model::snapshot::output_key(output)] =
            json!({"name":output, "width":1536, "height":864});
        state.tips.insert(
            output.into(),
            (
                "bottom".into(),
                view::tip::TipAt {
                    tip: view::tip::Tip {
                        title: "Clock".into(),
                        ..Default::default()
                    },
                    anchor: egui::Rect::from_min_size(
                        egui::pos2(1490.0, 6.0),
                        egui::vec2(40.0, 40.0),
                    ),
                },
            ),
        );
    }
    TooltipProgram {
        state: Arc::new(Mutex::new(state)),
        cards: BTreeMap::new(),
    }
}

fn tip_surface(output: &str) -> SurfaceInfo {
    SurfaceInfo {
        output: Some(output.into()),
        width: 320,
        height: 100,
        scale: 1.0,
    }
}

fn tip_visible(program: &mut TooltipProgram, output: &str) -> bool {
    program
        .presentation(&egui::Context::default(), &tip_surface(output))
        .visible
}

fn corner(program: &TooltipProgram, event: &str, seat: &str) {
    topic(
        &program.state,
        "comp",
        &format!("comp.corner.{event}"),
        &json!({"output":"o_dp_1", "seat":seat, "corner":"br"}),
        false,
    );
}

fn count_wakes(program: &mut TooltipProgram) -> impl Fn() -> usize + use<> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let count = Arc::new(AtomicUsize::new(0));
    let wakes = count.clone();
    program.set_waker(Arc::new(move || {
        wakes.fetch_add(1, Ordering::Relaxed);
    }));
    move || count.load(Ordering::Relaxed)
}

#[test]
fn output_resync_wakes_only_for_changed_outputs() {
    let mut program = panel_tips();
    corner(&program, "entered", "human");
    let wakes = count_wakes(&mut program);
    let mut state = program.state.lock().unwrap();
    let mut outputs = state.outputs.clone();
    state.sync_outputs(outputs.clone());
    assert_eq!(wakes(), 0);

    let notice = json!({"path":"services.registered","old":["comp"],"new":["comp","other"]});
    assert!(state.registry_changed("comp", &notice, false));
    state.sync_outputs(outputs.clone());
    assert_eq!(wakes(), 0);
    outputs["o_dp_1"]["width"] = json!(1920);
    state.sync_outputs(outputs);
    assert_eq!(wakes(), 1);
    drop(state);
    assert!(!tip_visible(&mut program, "DP-1"));
}

fn registry(old: &[&str], new: &[&str], reregistered: &[&str]) -> Value {
    json!({"path":"services.registered", "old":old, "new":new, "reregistered":reregistered})
}

#[test]
fn corner_reregistered_unrelated_leaves_tips_and_previews_alone() {
    let mut program = panel_tips();
    let wakes = count_wakes(&mut program);
    corner(&program, "entered", "human");
    assert!(!tip_visible(&mut program, "DP-1"));
    let mut state = program.state.lock().unwrap();
    state.window_previews = true;
    // Another service arrived; the field says the compositor did not move.
    assert!(!state.registry_changed("comp", &registry(&["comp"], &["comp", "other"], &[]), false));
    assert!(
        state.window_previews,
        "nothing is read again, so previews stand"
    );
    drop(state);
    assert!(!tip_visible(&mut program, "DP-1"));
    assert_eq!(wakes(), 1, "an unrelated registration wakes nothing");
}

#[test]
fn corner_reregistered_listed_keeps_a_waiting_tip_hidden() {
    let mut program = panel_tips();
    corner(&program, "entered", "human");
    assert!(!tip_visible(&mut program, "DP-1"));
    let mut state = program.state.lock().unwrap();
    state.window_previews = true;
    // Both lists hold the compositor: a restart inside noded's cap. The
    // resync decides previews again.
    assert!(state.registry_changed("comp", &registry(&["comp"], &["comp"], &["comp"]), false));
    assert!(!state.window_previews);
    drop(state);
    assert!(
        !tip_visible(&mut program, "DP-1"),
        "a restart with the compositor in both lists keeps the tip hidden, as before"
    );
    // Leaving drops what the shell held and sends nothing.
    let mut state = program.state.lock().unwrap();
    assert!(!state.registry_changed("comp", &registry(&["comp"], &[], &[]), false));
    drop(state);
    assert!(tip_visible(&mut program, "DP-1"));
}

#[test]
fn corner_reregistered_roster_judges_arrival_not_old() {
    let program = panel_tips();
    let mut state = program.state.lock().unwrap();
    let present = ["comp", "other"];
    // The compositor left while this shell watched.
    assert!(!state.registry_changed("comp", &registry(&["comp"], &["other"], &[]), false));
    // `old` says it was present all along, a state this subscriber never
    // saw (one that read mid-burst). Our roster says it left, so it
    // arrived and must be read again.
    assert!(state.registry_changed("comp", &registry(&present, &present, &[]), false));
    // Now it is ours. `old` without it is another such state: nothing moved.
    assert!(!state.registry_changed("comp", &registry(&["other"], &present, &[]), false));
    // A gap forgets the roster: the full resync covers every present
    // service, and the next notice reads `old` until it has one again.
    assert!(state.registry_changed("comp", &registry(&present, &present, &[]), true));
    assert!(!state.registry_changed("comp", &registry(&present, &present, &[]), false));
}

#[test]
fn corner_reregistered_other_noded_notices_keep_the_roster() {
    let program = panel_tips();
    let mut state = program.state.lock().unwrap();
    let present = ["comp", "other"];
    // The compositor left while this shell watched, then noded reports
    // something else, as it does all the time.
    assert!(!state.registry_changed("comp", &registry(&["comp"], &["other"], &[]), false));
    let traffic = json!({"path":"bus.activity", "old":1, "new":2});
    assert!(!state.registry_changed("comp", &traffic, false));
    // The shell still knows that the compositor had left: it arrived.
    assert!(state.registry_changed("comp", &registry(&present, &present, &[]), false));
}

#[test]
fn corner_reregistered_absent_after_a_resync_has_left() {
    let program = panel_tips();
    let mut state = program.state.lock().unwrap();
    // A resync read the compositor inside a burst: it came and went, so
    // neither list of the burst's notice holds it.
    state.forget_roster();
    state.window_previews = true;
    assert!(!state.registry_changed("comp", &registry(&["other"], &["other"], &[]), false));
    assert!(!state.window_previews, "its previews went with it");
}

#[test]
fn corner_crossing_without_a_tip_does_not_wake() {
    let mut program = panel_tips();
    program.state.lock().unwrap().tips.remove("DP-1");
    let wakes = count_wakes(&mut program);
    corner(&program, "entered", "human");
    corner(&program, "left", "human");
    assert_eq!(wakes(), 0);
    corner(&program, "entered", "agent");
    let gap = json!({"gap":true});
    topic(&program.state, "comp", "comp.corner.left", &gap, true);
    assert_eq!(wakes(), 0);
}

#[test]
fn only_the_first_entry_and_last_leave_wake_a_waiting_tip() {
    let mut program = panel_tips();
    let wakes = count_wakes(&mut program);
    corner(&program, "entered", "human");
    assert_eq!(wakes(), 1);
    corner(&program, "entered", "human");
    corner(&program, "entered", "agent");
    corner(&program, "left", "human");
    assert_eq!(wakes(), 1);
    corner(&program, "left", "agent");
    assert_eq!(wakes(), 2);
}

#[test]
fn corner_hides_panel_tips_only_on_its_output() {
    let mut program = panel_tips();
    assert!(tip_visible(&mut program, "DP-1"));
    corner(&program, "entered", "human");
    assert!(!tip_visible(&mut program, "DP-1"));
    assert!(tip_visible(&mut program, "DP-2"));
}

#[test]
fn corner_leave_restores_only_a_still_requested_tip() {
    let mut program = panel_tips();
    corner(&program, "entered", "human");
    assert!(!tip_visible(&mut program, "DP-1"));
    corner(&program, "left", "human");
    assert!(tip_visible(&mut program, "DP-1"));

    corner(&program, "entered", "human");
    program.state.lock().unwrap().tips.remove("DP-1");
    corner(&program, "left", "human");
    assert!(!tip_visible(&mut program, "DP-1"));
}

#[test]
fn corner_does_not_survive_output_removal_or_restart() {
    let mut program = panel_tips();
    let state = program.state.clone();
    state.lock().unwrap().set_bus_connected(true);
    let row = state.lock().unwrap().outputs["o_dp_1"].clone();
    corner(&program, "entered", "human");
    assert!(!tip_visible(&mut program, "DP-1"));
    for new in [Value::Null, row] {
        topic(
            &state,
            "comp",
            "comp.props.changed",
            &json!({"path":"outputs.o_dp_1", "new":new}),
            false,
        );
    }
    assert!(tip_visible(&mut program, "DP-1"));

    corner(&program, "entered", "human");
    assert!(!tip_visible(&mut program, "DP-1"));
    state.lock().unwrap().set_bus_connected(false);
    state.lock().unwrap().set_bus_connected(true);
    assert!(tip_visible(&mut program, "DP-1"));

    corner(&program, "entered", "human");
    let registry = |old: &[&str], new: &[&str]| {
        state.lock().unwrap().registry_changed(
            "comp",
            &json!({"path":"services.registered", "old":old, "new":new}),
            false,
        );
    };
    registry(&["comp"], &["comp", "other"]);
    assert!(!tip_visible(&mut program, "DP-1"));
    registry(&["comp", "other"], &["comp", "other"]);
    assert!(!tip_visible(&mut program, "DP-1"));
    registry(&["comp", "other"], &["other"]);
    assert!(tip_visible(&mut program, "DP-1"));
    corner(&program, "entered", "human");
    registry(&["other"], &["comp", "other"]);
    assert!(tip_visible(&mut program, "DP-1"));

    corner(&program, "entered", "human");
    assert!(!tip_visible(&mut program, "DP-1"));
    let gap = json!({"gap":true});
    topic(&state, "comp", "comp.corner.left", &gap, true);
    assert!(tip_visible(&mut program, "DP-1"));

    corner(&program, "entered", "human");
    assert!(!tip_visible(&mut program, "DP-1"));
    program.removed(&egui::Context::default(), &tip_surface("DP-1"));
    assert!(tip_visible(&mut program, "DP-1"));
}

#[test]
fn corner_waits_for_both_seats_to_leave() {
    let mut program = panel_tips();
    corner(&program, "entered", "human");
    corner(&program, "entered", "agent");
    corner(&program, "left", "human");
    assert!(!tip_visible(&mut program, "DP-1"));
    corner(&program, "left", "agent");
    assert!(tip_visible(&mut program, "DP-1"));
}
