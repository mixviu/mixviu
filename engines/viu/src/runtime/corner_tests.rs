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
        topic(&state, "comp", "comp.corner.input", &body);
        modes(&state, edge, PanelMode::Hidden);
        click(&state, corner, "right", &[]);
        modes(&state, edge, PanelMode::Docked);
        topic(&state, "comp", "comp.corner.clicked", &body);
        topic(&state, "comp", "comp.corner.input", &body);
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
