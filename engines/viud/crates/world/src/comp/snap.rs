// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Interactive snapping in output-layout logical coordinates.

use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use smithay::desktop::{Space, Window};
use smithay::utils::{IsAlive, Logical, Rectangle};
use surfaces::SurfaceId;

use super::{CompState, Placement, geometry, tiling};
use crate::camera::transform::translate::slot;

type Rect = Rectangle<i32, Logical>;

#[derive(Clone, Copy)]
pub struct Zones {
    edge_px: u32,
    window_px: u32,
}

impl Zones {
    pub fn new(edge_px: u32, window_px: u32) -> Self {
        Self {
            edge_px: edge_px.min(64),
            window_px: window_px.min(64),
        }
    }
}

impl Default for Zones {
    fn default() -> Self {
        Self::new(10, 10)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Moving {
    Fixed,
    Start,
    End,
    Both,
}

#[derive(Clone, Copy)]
enum EdgesMoving {
    Move,
    Resize(u32),
}

struct WindowTarget {
    frame: Rect,
    decorated: bool,
}

struct Targets<'a> {
    screen: Rect,
    windows: &'a [WindowTarget],
    decorated: bool,
    gap: i32,
}

#[derive(Clone, Copy)]
struct Span {
    start: i32,
    end: i32,
}

#[derive(Clone, Copy)]
enum Axis {
    X,
    Y,
}

impl Axis {
    fn spans(self, rect: Rect) -> (Span, Span) {
        let x = Span {
            start: rect.loc.x,
            end: rect.loc.x + rect.size.w,
        };
        let y = Span {
            start: rect.loc.y,
            end: rect.loc.y + rect.size.h,
        };
        match self {
            Self::X => (x, y),
            Self::Y => (y, x),
        }
    }

    fn moving(self, edges: EdgesMoving) -> Moving {
        let EdgesMoving::Resize(edges) = edges else {
            return Moving::Both;
        };
        let (start, end) = match self {
            Self::X => (4, 8),
            Self::Y => (1, 2),
        };
        if edges & start != 0 {
            Moving::Start
        } else if edges & end != 0 {
            Moving::End
        } else {
            Moving::Fixed
        }
    }

    fn snap(self, rect: Rect, moving: Moving, targets: &Targets<'_>, zones: Zones) -> Span {
        let (mut span, cross) = self.spans(rect);
        if moving == Moving::Fixed {
            return span;
        }
        let mut best = None;
        let mut consider = |start, end, zone| {
            for (delta, edge) in [(start, Moving::Start), (end, Moving::End)] {
                if moving != edge && moving != Moving::Both {
                    continue;
                }
                if (moving == Moving::Start && span.start + delta >= span.end)
                    || (moving == Moving::End && span.end + delta <= span.start)
                {
                    continue;
                }
                let distance = i32::unsigned_abs(delta);
                // Screen candidates run first, so strict replacement gives them ties.
                if zone > 0 && distance <= zone && best.is_none_or(|(d, _)| distance < d) {
                    best = Some((distance, delta));
                }
            }
        };
        let (screen, _) = self.spans(targets.screen);
        consider(
            screen.start - span.start,
            screen.end - span.end,
            zones.edge_px,
        );
        for window in targets.windows {
            let (other, other_cross) = self.spans(window.frame);
            if cross.start >= other_cross.end || other_cross.start >= cross.end {
                continue;
            }
            let gap = if targets.decorated && window.decorated {
                targets.gap
            } else {
                0
            };
            consider(
                other.end + gap - span.start,
                other.start - gap - span.end,
                zones.window_px,
            );
        }
        if let Some((_, delta)) = best {
            if moving != Moving::End {
                span.start += delta;
            }
            if moving != Moving::Start {
                span.end += delta;
            }
        }
        span
    }
}

fn snap(
    proposed_rect: Rect,
    edges_moving: EdgesMoving,
    targets: Targets<'_>,
    zones: Zones,
) -> Rect {
    let x = Axis::X.snap(proposed_rect, Axis::X.moving(edges_moving), &targets, zones);
    let y = Axis::Y.snap(proposed_rect, Axis::Y.moving(edges_moving), &targets, zones);
    Rectangle::new(
        (x.start, y.start).into(),
        (x.end - x.start, y.end - y.start).into(),
    )
}

fn outer_frame(content: Rect, extents: Option<decor::layout::DecoExtents>) -> Rect {
    extents.map_or(content, |e| {
        let (left, top) = (e.left.ceil() as i32, e.top.ceil() as i32);
        let (right, bottom) = (e.right.ceil() as i32, e.bottom.ceil() as i32);
        Rectangle::new(
            (content.loc.x - left, content.loc.y - top).into(),
            (content.size.w + left + right, content.size.h + top + bottom).into(),
        )
    })
}

pub(super) fn move_rect(
    comp: &CompState,
    space: &Space<Window>,
    window: &Window,
    id: SurfaceId,
    proposed: Rect,
    tile_zone: Option<&tiling::Candidate>,
) -> Rect {
    if tile_zone.is_some() {
        return proposed;
    }
    interactive(comp, space, window, id, proposed, EdgesMoving::Move)
}

pub(super) fn resize_rect(
    comp: &CompState,
    space: &Space<Window>,
    window: &Window,
    id: SurfaceId,
    proposed: Rect,
    edges: u32,
    hints: ((i32, i32), (i32, i32)),
) -> Rect {
    let mut snapped = interactive(
        comp,
        space,
        window,
        id,
        proposed,
        EdgesMoving::Resize(edges),
    );
    let (w, h) = geometry::clamp_size((snapped.size.w, snapped.size.h), hints);
    if snapped.size.w != w {
        snapped.loc.x = proposed.loc.x;
        snapped.size.w = proposed.size.w;
    }
    if snapped.size.h != h {
        snapped.loc.y = proposed.loc.y;
        snapped.size.h = proposed.size.h;
    }
    snapped
}

fn interactive(
    comp: &CompState,
    space: &Space<Window>,
    window: &Window,
    id: SurfaceId,
    proposed: Rect,
    edges: EdgesMoving,
) -> Rect {
    let zones = comp.snap_zones;
    if (zones.edge_px == 0 && zones.window_px == 0) || comp.placement(id) != Placement::Floating {
        return proposed;
    }
    let extents = decor::window::extents(window);
    let frame = outer_frame(proposed, extents);
    let Some(output) = geometry::stable_output(space, frame) else {
        return proposed;
    };
    let Some(area) = space.output_geometry(&output) else {
        return proposed;
    };
    let name = output.name();
    let screen = geometry::usable_area(
        &output,
        area,
        comp.reserved.get(&name).copied().unwrap_or_default(),
    );
    let workspace = comp.current_workspace();
    let mut windows = Vec::new();
    if zones.window_px > 0 {
        for other in space
            .elements()
            .filter(|other| *other != window && other.alive())
        {
            let Some(handle) = SurfaceHandle::of_window(other) else {
                continue;
            };
            let Some(other_id) = comp.registry.id_for_handle(&handle) else {
                continue;
            };
            let Some(record) = comp.registry.get(other_id) else {
                continue;
            };
            if !record.role().managed_toplevel()
                || !policy::workspaces::presentable(&comp.registry, record, workspace)
                || !comp.visually_visible(other_id)
            {
                continue;
            }
            let Some(content) = slot::rect(space, other) else {
                continue;
            };
            let extents = decor::window::extents(other);
            let other_frame = outer_frame(content, extents);
            let placement = comp.placement(other_id);
            let same_output = placement.output().map_or_else(
                || geometry::stable_output(space, other_frame).as_ref() == Some(&output),
                |owner| owner == name,
            );
            if same_output {
                windows.push(WindowTarget {
                    frame: other_frame,
                    decorated: extents.is_some(),
                });
            }
        }
    }
    let snapped = snap(
        frame,
        edges,
        Targets {
            screen,
            windows: &windows,
            decorated: extents.is_some(),
            gap: comp.tile_gap(),
        },
        zones,
    );
    Rectangle::new(
        proposed.loc + (snapped.loc - frame.loc),
        (
            snapped.size.w - (frame.size.w - proposed.size.w),
            snapped.size.h - (frame.size.h - proposed.size.h),
        )
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn targets(windows: &[WindowTarget], decorated: bool) -> Targets<'_> {
        Targets {
            screen: rect(20, 30, 1000, 800),
            windows,
            decorated,
            gap: 8,
        }
    }

    #[test]
    fn screen_edges_are_flush_on_both_axes() {
        for (proposed, expected) in [
            (rect(25, 40, 100, 100), rect(20, 30, 100, 100)),
            (rect(915, 735, 100, 100), rect(920, 730, 100, 100)),
            (rect(31, 41, 100, 100), rect(31, 41, 100, 100)),
        ] {
            assert_eq!(
                snap(
                    proposed,
                    EdgesMoving::Move,
                    targets(&[], true),
                    Zones::default()
                ),
                expected
            );
        }
    }

    #[test]
    fn window_snap_requires_positive_overlap_and_uses_the_pair_gap() {
        for (drag_decorated, target_decorated, expected_x) in [
            (false, false, 200),
            (true, false, 200),
            (false, true, 200),
            (true, true, 192),
        ] {
            let windows = [WindowTarget {
                frame: rect(300, 200, 100, 100),
                decorated: target_decorated,
            }];
            for (y, x) in [(100, 195), (101, expected_x), (300, 195)] {
                assert_eq!(
                    snap(
                        rect(195, y, 100, 100),
                        EdgesMoving::Move,
                        targets(&windows, drag_decorated),
                        Zones::default(),
                    ),
                    rect(x, y, 100, 100)
                );
            }
        }
    }

    #[test]
    fn nearer_window_wins_and_equal_distance_goes_to_screen() {
        for (left, expected_x) in [(215, 115), (213, 120), (214, 120)] {
            let windows = [WindowTarget {
                frame: rect(left, 70, 100, 200),
                decorated: false,
            }];
            // Compare a nearby window on the right with the left screen edge.
            let mut target = targets(&windows, false);
            target.screen.loc.x = 120;
            assert_eq!(
                snap(
                    rect(117, 100, 100, 100),
                    EdgesMoving::Move,
                    target,
                    Zones::default()
                )
                .loc
                .x,
                expected_x
            );
        }
    }

    #[test]
    fn zero_disables_each_zone_independently() {
        let windows = [WindowTarget {
            frame: rect(305, 30, 100, 100),
            decorated: false,
        }];
        let proposed = rect(200, 35, 100, 100);
        for (zones, expected) in [
            (Zones::new(0, 0), proposed),
            (Zones::new(10, 0), rect(200, 30, 100, 100)),
            (Zones::new(0, 10), rect(205, 35, 100, 100)),
        ] {
            assert_eq!(
                snap(proposed, EdgesMoving::Move, targets(&windows, false), zones),
                expected
            );
        }
    }

    #[test]
    fn resize_only_changes_grabbed_edges() {
        let proposed = rect(25, 35, 990, 790);
        for (edges, expected) in [
            (1 | 4, rect(20, 30, 995, 795)),
            (2 | 8, rect(25, 35, 995, 795)),
            (4, rect(20, 35, 995, 790)),
        ] {
            assert_eq!(
                snap(
                    proposed,
                    EdgesMoving::Resize(edges),
                    targets(&[], false),
                    Zones::default()
                ),
                expected
            );
        }
    }
}
