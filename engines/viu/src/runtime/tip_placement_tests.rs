// SPDX-License-Identifier: MIT OR Apache-2.0
//! Exercise the actual presentation, including the configured-panel trap.
use super::*;

#[test]
fn panel_tips_use_full_output_logical_geometry_at_fractional_scales() {
    for scale in [1.0, 1.25, 2.5] {
        for edge in ["bottom", "top"] {
            let mut state = State::new();
            state.outputs = json!({"o": {
                "name": "o", "width": 1536, "height": 864, "scale": scale
            }});
            state.panel("o", edge).restore_thickness(52.0).unwrap();
            let shared = Arc::new(Mutex::new(state));
            let (send, _receive) = tokio::sync::mpsc::unbounded_channel();
            let mut panel = Program {
                edge: "bottom".into(),
                state: shared.clone(),
                send,
                views: BTreeMap::new(),
                last: BTreeMap::new(),
                cold: false,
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
                        anchor: (100.0, 6.0, 40.0, 40.0),
                        size: (120.0, 40.0),
                        thumb: None,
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
            let margin = crate::tooltip::MARGIN;
            assert_eq!(left as f32 + margin, 60.0);
            assert_eq!(width as f32 - 2.0 * margin, 120.0);
            let card_top = top as f32 + margin;
            let card_bottom = top as f32 + height as f32 - margin;
            // Layer-shell coordinates remain logical. On the real output,
            // viud multiplies the arranged origin and card extent once.
            let physical_gap = if edge == "bottom" {
                (864.0 - 52.0) * scale - card_bottom * scale
            } else {
                card_top * scale - 52.0 * scale
            };
            assert_eq!(physical_gap, crate::tooltip::GAP * scale);
        }
    }
}
