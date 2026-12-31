// SPDX-License-Identifier: MIT OR Apache-2.0
//! Exercise the actual presentation, including the configured-panel trap.
use super::*;

fn with_top_bar(mode: PanelMode) -> State {
    let mut state = State::new();
    state
        .store
        .request_mounted(
            SceneCommand::Load,
            "",
            &json!({"source": "---\nscene: 1\nname: proof-bar\ncitizen: loader\nwindow: {\"kind\":\"edge\",\"edge\":\"top\"}\n---\n```mix\nroot: {widget: text, text: Bar}\n```\n"}),
            Some(&SceneMount { output: "o", owner: "loader", accepted_at: 1 }),
        )
        .unwrap();
    let bar = state.panel("o", "top");
    bar.restore_thickness(40.0).unwrap();
    bar.apply(Duration::ZERO, PanelInput::SetMode(mode))
        .unwrap();
    bar.tick(Duration::from_secs(1)).unwrap();
    state
}

#[test]
fn launcher_anchors_include_the_top_bar_reservation() {
    let mut state = with_top_bar(PanelMode::Docked);
    state.panel("o", "left").restore_thickness(52.0).unwrap();
    assert_eq!(state.panel_tip_origin("o", "left", (1536.0, 864.0)).y, 40.0);
}

#[test]
fn a_held_side_panel_counts_the_top_bar_once() {
    for (mode, top_margin) in [(PanelMode::Docked, 0), (PanelMode::Pinned, 40)] {
        let mut state = with_top_bar(mode);
        for edge in [edges::Edge::Left, edges::Edge::Right] {
            let name = edge.as_str();
            let side = state.panel("o", name);
            side.restore_thickness(52.0).unwrap();
            let snapshot = side.snapshot();
            state.holds.insert(
                ("o".into(), name.into()),
                PanelHold {
                    owner: "loader".into(),
                    page: Some("held-page".into()),
                    anchor: None,
                    opened_at: 1,
                },
            );
            assert_eq!(
                state.panel_layout("o", edge, &snapshot, true).margin.0,
                top_margin
            );
            assert_eq!(state.panel_tip_origin("o", name, (1536.0, 864.0)).y, 40.0);
        }
    }
}

#[test]
fn every_side_page_starts_under_the_top_bar() {
    // An ordinary page (no hold, not notes) shares the notes frame, so
    // switching pages never moves the panel top (lookdiff --pair panel).
    for (mode, top_margin) in [(PanelMode::Docked, 0), (PanelMode::Pinned, 40)] {
        let mut state = with_top_bar(mode);
        for edge in [edges::Edge::Left, edges::Edge::Right] {
            let side = state.panel("o", edge.as_str());
            side.restore_thickness(52.0).unwrap();
            let snapshot = side.snapshot();
            let plain = state
                .panel_layout_for("o", edge, &snapshot, true, false)
                .margin;
            let notes = state
                .panel_layout_for("o", edge, &snapshot, true, true)
                .margin;
            // Same top and bottom for every page: no jump when switching.
            assert_eq!(
                (plain.0, notes.0),
                (top_margin, top_margin),
                "{mode:?} {edge:?}"
            );
            assert_eq!(plain.2, notes.2, "{mode:?} {edge:?} bottom");
        }
    }
}

#[test]
fn panel_tips_use_full_output_logical_geometry_at_fractional_scales() {
    for scale in [1.0, 1.25, 2.5] {
        for edge in ["bottom", "top"] {
            let mut state = State::new();
            let margin = 18.0;
            let mut snapshot = crate::appearance::snapshot_of(settings::Desktop::default());
            snapshot
                .values
                .insert("tune.style.tooltip_shadow_margin".into(), json!(margin));
            state.look = Some(Arc::new(crate::appearance::build(&snapshot).unwrap()));
            state.outputs = json!({"o": {
                "name": "o", "width": 1536, "height": 864, "scale": scale
            }});
            let bar = state.panel("o", edge);
            bar.restore_thickness(52.0).unwrap();
            bar.apply(Duration::ZERO, PanelInput::SetMode(PanelMode::Docked))
                .unwrap();
            bar.tick(Duration::from_secs(1)).unwrap();
            let shared = Arc::new(Mutex::new(state));
            let (send, _receive) = tokio::sync::mpsc::unbounded_channel();
            let mut panel = Program {
                edge: "bottom".into(),
                state: shared.clone(),
                send,
                views: BTreeMap::new(),
                last: BTreeMap::new(),
                cold: false,
                surface_origins: BTreeMap::new(),
                cold_frame: false,
            };
            panel.presentation(
                &egui::Context::default(),
                &SurfaceInfo {
                    output: Some("o".into()),
                    width: 1536,
                    height: 52,
                    scale,
                },
            );
            panel.edge = "left".into();
            // A panel configure is a surface extent, potentially reduced by
            // other exclusive zones. It must never supply output dimensions.
            panel.presentation(
                &egui::Context::default(),
                &SurfaceInfo {
                    output: Some("o".into()),
                    width: 440,
                    height: 320,
                    scale,
                },
            );
            shared.lock().unwrap().tips.insert(
                "o".into(),
                (
                    edge.into(),
                    view::tip::TipAt {
                        tip: view::tip::Tip {
                            title: "Launcher".into(),
                            ..Default::default()
                        },
                        anchor: egui::Rect::from_min_size(
                            egui::pos2(100.0, 6.0),
                            egui::vec2(40.0, 40.0),
                        ),
                    },
                ),
            );
            let mut program = TooltipProgram {
                state: shared,
                cards: BTreeMap::new(),
            };
            let presentation = program.presentation(
                &egui::Context::default(),
                &SurfaceInfo {
                    output: Some("o".into()),
                    width: 320,
                    height: 100,
                    scale,
                },
            );
            assert!(presentation.visible);
            let (top, _, _, left) = presentation.margin.unwrap();
            let (width, height) = presentation.size.unwrap();
            assert_eq!(left as f32 + margin, 100.0);
            assert!(width as f32 - 2.0 * margin < 1536.0 * design::tooltip::WIDTH_SHARE);
            let card_top = top as f32 + margin;
            let card_bottom = top as f32 + height as f32 - margin;
            // Layer-shell coordinates remain logical. On the real output,
            // viud multiplies the arranged origin and card extent once.
            let physical_gap = if edge == "bottom" {
                (864.0 - 52.0 + 6.0) * scale - card_bottom * scale
            } else {
                card_top * scale - 46.0 * scale
            };
            assert_eq!(physical_gap, 0.0);
        }
    }
}

/// The compositor cuts a surface that would pass the output's far edge, so a
/// tip pushed against it lost the end of its text to its own shadow margin.
#[test]
fn a_tip_by_the_right_edge_keeps_its_whole_card() {
    let present = |edge: &str, x: f32| {
        let mut state = with_top_bar(PanelMode::Docked);
        state.panel("o", "bottom").restore_thickness(52.0).unwrap();
        state.tips.insert(
            "o".into(),
            (
                edge.into(),
                view::tip::TipAt {
                    tip: view::tip::Tip {
                        title: "Saturday 19 December 2026".into(),
                        ..Default::default()
                    },
                    anchor: egui::Rect::from_min_size(egui::pos2(x, 6.0), egui::vec2(28.0, 28.0)),
                },
            ),
        );
        state.outputs = json!({"o": {
            "name": "o", "width": 1536, "height": 864, "scale": 2.5
        }});
        let mut program = TooltipProgram {
            state: Arc::new(Mutex::new(state)),
            cards: BTreeMap::new(),
        };
        let shown = program.presentation(
            &egui::Context::default(),
            &SurfaceInfo {
                output: Some("o".into()),
                width: 320,
                height: 100,
                scale: 2.5,
            },
        );
        let (top, _, _, left) = shown.margin.unwrap();
        let (width, height) = shown.size.unwrap();
        (left, top, width as i32, height as i32)
    };
    for edge in ["top", "bottom"] {
        let (_, _, whole, tall) = present(edge, 100.0);
        let (left, top, width, height) = present(edge, 1500.0);
        assert_eq!((width, height), (whole, tall), "{edge}");
        assert!(left + width <= 1536, "{edge}: {left} + {width}");
        assert!(top + height <= 864, "{edge}: {top} + {height}");
    }
}
