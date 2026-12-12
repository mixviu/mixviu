// SPDX-License-Identifier: MIT OR Apache-2.0
use edges::{Edge, PanelConfig, PanelInput, PanelMode, PanelStateMachine, panel_layout};
use std::time::Duration;

#[test]
fn floating_panels_inset_each_screen_edge_and_reserve_the_inset_once() {
    let mut panel = PanelStateMachine::new(
        PanelConfig::new(40.0, Duration::ZERO, Duration::from_millis(200)).unwrap(),
        Duration::ZERO,
    )
    .unwrap();
    panel
        .apply(Duration::ZERO, PanelInput::SetMode(PanelMode::Docked))
        .unwrap();
    panel.tick(Duration::from_millis(100)).unwrap();
    let entering = panel_layout(Edge::Bottom, &panel.snapshot(), 8, true);
    assert!(entering.reserved_px > 0.0 && entering.reserved_px < 48.0);
    assert_eq!(
        entering.reserved_px,
        (entering.exclusive_zone + entering.margin.2) as f32
    );
    panel.tick(Duration::from_secs(1)).unwrap();
    let shown = panel.snapshot();
    for (edge, margin) in [
        (Edge::Left, (8, 0, 8, 8)),
        (Edge::Right, (8, 8, 8, 0)),
        (Edge::Bottom, (0, 8, 8, 8)),
        (Edge::Top, (0, 0, 0, 0)),
    ] {
        let layout = panel_layout(edge, &shown, 8, true);
        assert_eq!(layout.margin, margin);
        assert_eq!(layout.exclusive_zone, 40);
        let anchored_margin = match edge {
            Edge::Left => margin.3,
            Edge::Right => margin.1,
            Edge::Top => margin.0,
            Edge::Bottom => margin.2,
        };
        assert_eq!(layout.reserved_px, (40 + anchored_margin) as f32);
        assert_eq!(panel_layout(edge, &shown, 8, false).reserved_px, 0.0);
        assert_eq!(panel_layout(edge, &shown, 0, true).margin, (0, 0, 0, 0));
    }
    panel
        .apply(
            Duration::from_secs(1),
            PanelInput::SetMode(PanelMode::Pinned),
        )
        .unwrap();
    let overlay = panel_layout(Edge::Bottom, &panel.snapshot(), 4, true);
    assert_eq!(overlay.margin, (0, 4, 4, 4));
    assert_eq!(overlay.reserved_px, 0.0);
    panel
        .apply(
            Duration::from_secs(1),
            PanelInput::SetMode(PanelMode::Hidden),
        )
        .unwrap();
    panel.tick(Duration::from_secs(2)).unwrap();
    let hidden = panel_layout(Edge::Bottom, &panel.snapshot(), 8, true);
    assert_eq!(
        hidden.margin.2, -40,
        "conceal the inset as well as the panel"
    );
    assert_eq!(hidden.exclusive_zone, 0);
}
