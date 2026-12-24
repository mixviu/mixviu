// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
use std::time::Duration;

use edges::{Edge, LogicalSize, OutputKey, PanelInput, PanelMode, ShellModel};

// Exercise the production layer arranger's pure geometry without introducing
// a compositor/Wayland dependency into the renderer-independent edge model.
#[path = "../../../../../vendor/smithay/src/desktop/wayland/layer/geometry.rs"]
mod geometry;

fn horizontal(edge: Edge) -> bool {
    matches!(edge, Edge::Top | Edge::Bottom)
}

fn arrange(model: &ShellModel, mut order: [Edge; 4]) -> ([[i32; 4]; 4], [i32; 4]) {
    let output = [
        0,
        0,
        model.geometry().width() as i32,
        model.geometry().height() as i32,
    ];
    let mut zone = output;
    let mut rects = [[0; 4]; 4];
    order.sort_by_key(|&edge| {
        geometry::arrangement_order(model.panel(edge).exclusive_zone_px > 0.0, horizontal(edge))
    });
    for edge in order {
        let panel = model.panel(edge);
        if !panel.mapped {
            continue;
        }
        let anchor = match edge {
            Edge::Top => [true, true, false, true],
            Edge::Right => [true, true, true, false],
            Edge::Bottom => [false, true, true, true],
            Edge::Left => [true, false, true, true],
        };
        let thickness = panel.thickness_px as i32;
        rects[edge.index()] = geometry::layer_geometry(
            output,
            zone,
            anchor,
            if horizontal(edge) {
                [0, thickness]
            } else {
                [thickness, 0]
            },
            [0; 4],
            false,
        );
        // Feed the same accumulated exclusive zone as LayerMap::arrange.
        let amount = panel.exclusive_zone_px as i32;
        match edge {
            Edge::Top => {
                zone[1] += amount;
                zone[3] -= amount;
            }
            Edge::Bottom => zone[3] -= amount,
            Edge::Left => {
                zone[0] += amount;
                zone[2] -= amount;
            }
            Edge::Right => zone[2] -= amount,
        }
    }
    (rects, zone)
}

#[test]
fn side_panels_mirror_between_horizontal_zones_in_every_mapping_order() {
    for (width, height) in [(1920, 1080), (800, 600)] {
        for top_mode in [PanelMode::Hidden, PanelMode::Pinned, PanelMode::Docked] {
            for bottom_mode in [PanelMode::Hidden, PanelMode::Pinned, PanelMode::Docked] {
                for side_mode in [PanelMode::Pinned, PanelMode::Docked] {
                    let mut model = ShellModel::new(
                        OutputKey::new("fixture").unwrap(),
                        LogicalSize::new(width as f32, height as f32).unwrap(),
                        Duration::ZERO,
                        Duration::from_millis(800),
                        Duration::from_millis(200),
                    )
                    .unwrap();
                    for (edge, thickness, mode) in [
                        (Edge::Top, 40.0, top_mode),
                        (Edge::Bottom, 80.0, bottom_mode),
                        (Edge::Right, 200.0, side_mode),
                        (Edge::Left, 160.0, side_mode),
                    ] {
                        model.restore_thickness(edge, thickness).unwrap();
                        model
                            .panel_input(edge, Duration::ZERO, PanelInput::SetMode(mode))
                            .unwrap();
                    }
                    model.tick(Duration::from_secs(1)).unwrap();
                    let top = model.panel(Edge::Top).exclusive_zone_px as i32;
                    let bottom = model.panel(Edge::Bottom).exclusive_zone_px as i32;
                    // Mapping order is independent of mode-change order: viu's
                    // four layer threads may connect in any of these 24 orders.
                    for a in Edge::ALL {
                        for b in Edge::ALL.into_iter().filter(|&edge| edge != a) {
                            for c in Edge::ALL.into_iter().filter(|&edge| edge != a && edge != b) {
                                let d = Edge::ALL
                                    .into_iter()
                                    .find(|&edge| edge != a && edge != b && edge != c)
                                    .unwrap();
                                let order = [a, b, c, d];
                                let (rects, zone) = arrange(&model, order);
                                assert_eq!(
                                    rects[Edge::Right.index()],
                                    [width - 200, top, 200, height - top - bottom],
                                    "right: {order:?}, {top_mode:?}/{bottom_mode:?}/{side_mode:?}"
                                );
                                assert_eq!(
                                    rects[Edge::Left.index()],
                                    [0, top, 160, height - top - bottom],
                                    "left: {order:?}, {top_mode:?}/{bottom_mode:?}/{side_mode:?}"
                                );
                                if top_mode != PanelMode::Hidden {
                                    assert_eq!(
                                        rects[Edge::Top.index()],
                                        [0, 0, width, 40],
                                        "top: {order:?}"
                                    );
                                }
                                if bottom_mode != PanelMode::Hidden {
                                    assert_eq!(
                                        rects[Edge::Bottom.index()],
                                        [0, height - 80, width, 80],
                                        "bottom: {order:?}"
                                    );
                                }
                                let (left, right) = if side_mode == PanelMode::Docked {
                                    (160, 200)
                                } else {
                                    (0, 0)
                                };
                                assert_eq!(
                                    zone,
                                    [left, top, width - left - right, height - top - bottom]
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn ordinary_layers_keep_margin_and_ignore_zone_geometry() {
    let output = [0, 0, 800, 600];
    let zone = [160, 40, 440, 480];
    let anchors = [true, false, false, true];
    assert_eq!(
        geometry::layer_geometry(output, zone, anchors, [100, 50], [3, 0, 0, 5], false),
        [165, 43, 100, 50]
    );
    assert_eq!(
        geometry::layer_geometry(output, zone, anchors, [100, 50], [3, 0, 0, 5], true),
        [5, 3, 100, 50]
    );
    assert_eq!(
        geometry::layer_geometry(
            output,
            zone,
            [true, true, false, true],
            [0, 30],
            [3, 7, 0, 5],
            false
        ),
        [5, 43, 788, 30]
    );
}
