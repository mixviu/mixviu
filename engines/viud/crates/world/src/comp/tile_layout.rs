// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::collections::{BTreeMap, HashMap};

use comp_model::observation::ObservationRecord;
use comp_model::reply::ControlReply;
use comp_model::snapshot::output_key;
use comp_model::tiling::{SPLIT_FORMS, SplitRule, SplitSpec};
use serde_json::{Value, json};
use smithay::desktop::{Space, Window};
use smithay::utils::{Logical, Rectangle, Size};
use surfaces::SurfaceId;

use super::{CompState, Placement, TileSlot, geometry};
use crate::camera::transform::translate::slot;
use crate::window::interface::record::window::LoopWindow;

fn demand(rule: SplitRule, size: Size<i32, Logical>) -> (bool, bool, f64) {
    match rule {
        SplitRule::Fraction { fraction } => (true, false, f64::from(size.w) * fraction),
        SplitRule::Pixels { slot, px } => (slot.horizontal(), slot.trailing(), f64::from(px)),
        SplitRule::Aspect { slot, aspect } => {
            let extent = if slot.horizontal() {
                f64::from(size.h) * aspect
            } else {
                f64::from(size.w) / aspect
            };
            (slot.horizontal(), slot.trailing(), extent)
        }
    }
}

pub(super) fn boundaries(rule: SplitRule, size: Size<i32, Logical>) -> (i32, i32) {
    let (horizontal, trailing, extent) = demand(rule, size);
    let whole = if horizontal { size.w } else { size.h }.max(0);
    // Use Smithay's ceiling convention for logical sizes. Round the requested
    // slot once and give its complement the exact remainder. On later work
    // area changes, keep at least one pixel per side whenever possible.
    let extent = (extent.ceil() as i32).clamp(whole.min(1), (whole - 1).max(whole.min(1)));
    let seam = if trailing { whole - extent } else { extent };
    let half = |size: i32| {
        let size = size.max(0);
        size / 2 + size % 2
    };
    if horizontal {
        (seam, half(size.h))
    } else {
        (half(size.w), seam)
    }
}

fn workspace(comp: &CompState, id: SurfaceId) -> u32 {
    comp.registry
        .get(id)
        .and_then(|record| record.workspace())
        .unwrap_or_else(|| comp.current_workspace())
}

fn visible(comp: &CompState, space: &Space<Window>, id: SurfaceId, window: &Window) -> bool {
    !comp.hidden_id(id) && visible_on_workspace(comp, space, id, window)
}

fn visible_on_workspace(
    comp: &CompState,
    space: &Space<Window>,
    id: SurfaceId,
    window: &Window,
) -> bool {
    window.fullscreen().is_none()
        && comp.visually_visible(id)
        && comp
            .registry
            .get(id)
            .is_some_and(|record| record.mapped() && !record.minimized())
        && super::window_is_live(comp, space, window)
}

fn gap(comp: &CompState, window: &Window) -> i32 {
    // Only a visible server title bar contributes a half-gap at the seam.
    if matches!(decor::title_bar::resolved(window), Some((true, _))) {
        comp.tile_gap()
    } else {
        0
    }
}

#[derive(Default)]
pub(super) struct FillOccupancy(HashMap<String, HashMap<u32, Option<SurfaceId>>>);

impl FillOccupancy {
    pub(super) fn of(comp: &CompState, space: &Space<Window>) -> Self {
        let mut occupancy = Self::default();
        if !comp.tile_specs.values().any(|spec| spec.fill) {
            return occupancy;
        }
        for (&id, (placement, window)) in &comp.placements {
            let Placement::Tiled { output, .. } = placement else {
                continue;
            };
            let index = workspace(comp, id);
            if comp.tile_spec(output, index).fill && visible_on_workspace(comp, space, id, window) {
                occupancy
                    .0
                    .entry(output.clone())
                    .or_default()
                    .entry(index)
                    .and_modify(|lone| *lone = None)
                    .or_insert(Some(id));
            }
        }
        occupancy
    }
}

/// Count tiles that would be visible on their workspace, including stacked
/// tiles. A lone visible tile fills. If none would be visible, every tile
/// gets its prospective fill geometry.
fn can_fill(
    comp: &CompState,
    space: &Space<Window>,
    id: SurfaceId,
    output: &str,
    index: u32,
    occupancy: Option<&FillOccupancy>,
) -> bool {
    if let Some(occupancy) = occupancy {
        return occupancy
            .0
            .get(output)
            .and_then(|groups| groups.get(&index))
            .is_none_or(|lone| *lone == Some(id));
    }
    !comp
        .placements
        .iter()
        .any(|(&other_id, (placement, other))| {
            other_id != id
                && matches!(placement, Placement::Tiled { output: name, .. } if name == output)
                && workspace(comp, other_id) == index
                && visible_on_workspace(comp, space, other_id, other)
        })
}

pub(super) fn outer_rect(
    comp: &CompState,
    space: &Space<Window>,
    id: SurfaceId,
    window: &Window,
    (output, tile): (&str, TileSlot),
    area: Rectangle<i32, Logical>,
    occupancy: Option<&FillOccupancy>,
) -> Rectangle<i32, Logical> {
    let index = workspace(comp, id);
    let spec = comp.tile_spec(output, index);
    if spec.fill && can_fill(comp, space, id, output, index, occupancy) {
        return area;
    }
    tile.rectangle_at(area, boundaries(spec.rule, area.size), gap(comp, window))
}

pub(super) fn set_spec(
    comp: &mut CompState,
    space: &Space<Window>,
    output: String,
    index: u32,
    area: Rectangle<i32, Logical>,
    spec: SplitSpec,
) -> Result<(), ControlReply> {
    // Restoring the stock layout keeps the legacy size-hint behaviour.
    if spec == SplitSpec::default() {
        comp.tile_specs.remove(&(output, index));
        return Ok(());
    }
    // A retry leaves the stored rule and its geometry unchanged. Reflow
    // already fits that rule to the current area and client size hints.
    if comp.tile_spec(&output, index) == spec {
        return Ok(());
    }
    let (horizontal, _, extent) = demand(spec.rule, area.size);
    let whole = if horizontal { area.size.w } else { area.size.h };
    if extent.ceil() < 1.0 || extent.ceil() >= f64::from(whole) {
        return Err(ControlReply::refused(
            "split_out_of_range",
            json!({"hint": SPLIT_FORMS}),
        ));
    }
    let seam = boundaries(spec.rule, area.size);
    for (&id, (placement, window)) in &comp.placements {
        let Placement::Tiled { slot, output: name } = placement else {
            continue;
        };
        if name != &output
            || workspace(comp, id) != index
            || !comp.registry.get(id).is_some_and(|r| r.mapped())
        {
            continue;
        }
        let outer = if spec.fill && can_fill(comp, space, id, &output, index, None) {
            area
        } else {
            slot.rectangle_at(area, seam, gap(comp, window))
        };
        let content = decor::window::content_area(window, outer);
        let (min, _) = geometry::size_hints(window);
        if (horizontal && content.size.w < min.0.max(1))
            || (!horizontal && content.size.h < min.1.max(1))
        {
            return Err(ControlReply::refused(
                "split_too_narrow",
                json!({
                    "id": id.0, "slot": slot.name(), "hint": SPLIT_FORMS,
                    "minimum": if horizontal { min.0.max(1) } else { min.1.max(1) },
                    "available": if horizontal { content.size.w } else { content.size.h },
                }),
            ));
        }
    }
    comp.tile_specs.insert((output, index), spec);
    Ok(())
}

pub(super) fn observe(
    comp: &mut CompState,
    space: &Space<Window>,
    locked: bool,
) -> Vec<ObservationRecord> {
    if locked || (comp.tile_specs.is_empty() && !comp.has_tile_layout()) {
        return Vec::new();
    }
    let mut groups: BTreeMap<(String, u32), Vec<(u64, Value)>> = comp
        .tile_specs
        .keys()
        .filter(|(output, _)| comp.usable.contains_key(output))
        .map(|key| (key.clone(), Vec::new()))
        .collect();
    for (&id, (placement, window)) in &comp.placements {
        let Placement::Tiled { slot: tile, output } = placement else {
            continue;
        };
        let index = workspace(comp, id);
        if !comp.usable.contains_key(output)
            || !(1..=comp.workspaces.count).contains(&index)
            || !visible(comp, space, id, window)
        {
            continue;
        }
        // Placement maps the content origin after insetting the frame.
        // Report the assigned content size while the client catches up.
        let (Some(loc), Some(size)) = (space.element_location(window), slot::decided_size(window))
        else {
            continue;
        };
        groups.entry((output.clone(), index)).or_default().push((
            id.0,
            json!({
                "id": id.0, "slot": tile.name(),
                "rect": {"x": loc.x, "y": loc.y, "width": size.w, "height": size.h}
            }),
        ));
    }
    let mut next = BTreeMap::new();
    for ((output, index), mut windows) in groups {
        windows.sort_unstable_by_key(|(id, _)| *id);
        let payload = view(
            &output,
            index,
            comp.tile_spec(&output, index),
            windows.into_iter().map(|(_, window)| window).collect(),
        );
        next.insert((output, index), payload);
    }
    let mut events = Vec::new();
    for (key, payload) in &next {
        if comp.tile_views.get(key) != Some(payload) {
            events.push(ObservationRecord::TilesChanged {
                payload: payload.clone(),
                event_seq: 0,
            });
        }
    }
    for (key, old) in &comp.tile_views {
        if !next.contains_key(key) {
            let (output, index) = key;
            let payload = view(output, *index, comp.tile_spec(output, *index), Vec::new());
            if &payload != old {
                events.push(ObservationRecord::TilesChanged {
                    payload,
                    event_seq: 0,
                });
            }
        }
    }
    comp.tile_views = next;
    events
}

fn view(output: &str, workspace: u32, spec: SplitSpec, windows: Vec<Value>) -> Value {
    json!({"output": output_key(output), "workspace": workspace, "spec": spec.body(), "windows": windows})
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};

    #[test]
    fn split_forms_share_one_seam_at_all_nine_output_scales() {
        let output = Output::new(
            "test".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Test".into(),
                model: "Test".into(),
                serial_number: String::new(),
            },
        );
        let mode = Mode {
            size: (3840, 2160).into(),
            refresh: 60_000,
        };
        for stop in 4..=12 {
            let scale = f64::from(stop) / 4.0;
            output.change_current_state(Some(mode), None, Some(Scale::Fractional(scale)), None);
            let size = output.logical_size().unwrap();
            assert_eq!(size.w, (3840.0 / scale).ceil() as i32);
            assert_eq!(size.h, (2160.0 / scale).ceil() as i32);
            let area = Rectangle::new((-7, 23).into(), (size.w, size.h - 31).into());
            let (w, h) = (f64::from(area.size.w), f64::from(area.size.h));
            for (form, slot, extent) in [
                (
                    json!({"fraction":0.31}),
                    TileSlot::Left,
                    (w * 0.31).ceil() as i32,
                ),
                (
                    json!({"slot":"right","aspect":0.45}),
                    TileSlot::Right,
                    (h * 0.45).ceil() as i32,
                ),
                (
                    json!({"slot":"bottom","aspect":4.3}),
                    TileSlot::Bottom,
                    (w / 4.3).ceil() as i32,
                ),
                (json!({"slot":"right","px":345}), TileSlot::Right, 345),
                (json!({"slot":"bottom","px":245}), TileSlot::Bottom, 245),
            ] {
                let rule = SplitSpec::parse(&form).unwrap().rule;
                let seam = boundaries(rule, area.size);
                let [left, right, top, bottom] = [
                    TileSlot::Left,
                    TileSlot::Right,
                    TileSlot::Top,
                    TileSlot::Bottom,
                ]
                .map(|slot| slot.rectangle_at(area, seam, 0));
                assert_eq!(left.loc, area.loc);
                assert_eq!(top.loc, area.loc);
                assert_eq!(left.loc.x + left.size.w, right.loc.x);
                assert_eq!(top.loc.y + top.size.h, bottom.loc.y);
                assert_eq!(right.loc.x + right.size.w, area.loc.x + area.size.w);
                assert_eq!(bottom.loc.y + bottom.size.h, area.loc.y + area.size.h);
                for (quarter, column, row) in [
                    (TileSlot::TopLeft, TileSlot::Left, TileSlot::Top),
                    (TileSlot::TopRight, TileSlot::Right, TileSlot::Top),
                    (TileSlot::BottomLeft, TileSlot::Left, TileSlot::Bottom),
                    (TileSlot::BottomRight, TileSlot::Right, TileSlot::Bottom),
                ] {
                    for gap in [0, 9] {
                        let column = column.rectangle_at(area, seam, gap);
                        let row = row.rectangle_at(area, seam, gap);
                        assert_eq!(
                            quarter.rectangle_at(area, seam, gap),
                            Rectangle::new(
                                (column.loc.x, row.loc.y).into(),
                                (column.size.w, row.size.h).into()
                            ),
                            "scale {scale}, {form}, {quarter:?}, gap {gap}"
                        );
                    }
                }
                assert_eq!(
                    match slot {
                        TileSlot::Left => left.size.w,
                        TileSlot::Right => right.size.w,
                        TileSlot::Bottom => bottom.size.h,
                        _ => unreachable!(),
                    },
                    extent,
                    "scale {scale}, {form}"
                );
            }
        }
    }
}
