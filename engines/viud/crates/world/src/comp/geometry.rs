// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Renderer-free window geometry executor, shared by the compositor and its
//! protocol fixtures. Callers resolve windows across their owning worlds before
//! borrowing the placement Space, and own redraw and pointer invalidation.

use std::{cmp::Reverse, collections::BTreeMap};

use crate::camera::transform::translate::slot;
use crate::comp::{
    CompState, FloatGeometry, Interactive, Placement, tile_layout, usable::Reserved,
};
use crate::window::interface::record::window::LoopWindow;
use dispatcher::state::PopupWindowBounds;
use dispatcher::wire::trait_::surface_event::InteractiveSource;
use protocols::window::shell;
use smithay::desktop::{Space, Window};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::{Logical, Point, Rectangle, Size};
use surfaces::SurfaceId;

/// Bus and keyboard placement share this renderer-free operation. The caller
/// resolves the owning world before passing its Space and window.
pub fn place_as(
    comp: &mut CompState,
    space: &mut Space<Window>,
    window: &Window,
    id: u64,
    generation: u64,
    placement: comp_model::request::PlacementKind,
    output: Option<&str>,
) -> comp_model::reply::ControlReply {
    use comp_model::reply::ControlReply;
    use comp_model::request::PlacementKind;
    use serde_json::json;
    let sid = match comp.registry.resolve_window_target(id, Some(generation)) {
        Ok(record) => record.id(),
        Err(error) => return ControlReply::WindowTarget { id, error },
    };
    if fullscreen_owns(window) {
        return ControlReply::refused("invalid_state", json!({"id": id, "state": "fullscreen"}));
    }
    let selected = match output {
        Some(requested) => match space.outputs().find(|o| {
            o.name() == requested || comp_model::snapshot::output_key(&o.name()) == requested
        }) {
            Some(output) => Some(output.name()),
            None => return ControlReply::refused("unknown_output", json!({"output": requested})),
        },
        None => None,
    };
    let before = comp.placement(sid);
    let next = match placement {
        PlacementKind::Floating => Placement::Floating,
        PlacementKind::Maximized | PlacementKind::Tiled { .. } => {
            let Some((output, area)) = target_on(comp, space, sid, window, selected.as_deref())
            else {
                return ControlReply::refused("unknown_output", json!({"output": selected}));
            };
            let (min, max) = size_hints(window);
            let fixed = (max.0 > 0 && min.0 >= max.0) || (max.1 > 0 && min.1 >= max.1);
            match placement {
                PlacementKind::Maximized => {
                    let content = decor::window::content_area(window, area);
                    if fixed
                        || min.0 > content.size.w
                        || min.1 > content.size.h
                        || (max.0 > 0 && max.0 < content.size.w)
                        || (max.1 > 0 && max.1 < content.size.h)
                    {
                        return ControlReply::refused("not_maximizable", json!({"id": id}));
                    }
                    Placement::Maximized { output }
                }
                PlacementKind::Tiled { slot } => {
                    if fixed {
                        return ControlReply::refused("not_resizable", json!({"id": id}));
                    }
                    let Some(slot) = super::TileSlot::from_name(slot) else {
                        return ControlReply::refused(
                            "invalid_argument",
                            json!({"argument": "slot"}),
                        );
                    };
                    Placement::Tiled { slot, output }
                }
                PlacementKind::Floating => unreachable!(),
            }
        }
    };
    if before != next && tile_layout::holds_placement(comp, sid, &next) {
        if let Placement::Tiled { output: from, .. } = &before
            && let Some(to) = next.output()
            && from != to
            && let Some((_, area)) = target_on(comp, space, sid, window, Some(to))
        {
            let floating = comp.float_geometry(sid).map_or_else(
                || decor::window::content_area(window, default_float(area)),
                |saved| {
                    let old = comp.usable.get(&saved.output).copied().unwrap_or(area);
                    Rectangle::new(remap_float(&saved, old, area), saved.size)
                },
            );
            finish_interactive(comp, sid);
            // Already mapped whole inside `area`: the rule has nothing to add.
            let floating = restore_floating_area(comp, space, window, floating, Some(area));
            comp.float_geometries.insert(
                sid,
                FloatGeometry {
                    location: floating.loc,
                    size: floating.size,
                    output: to.to_owned(),
                    usable: Some(area),
                },
            );
            comp.set_placement(sid, window, Placement::Floating);
            apply(space, window, floating, false);
            let mut reply = placement_reply(comp, sid, generation, true).wire_json();
            reply["output"] = json!(comp_model::snapshot::output_key(to));
            reply["reason"] = json!("tile_layout_held");
            return ControlReply::Body(reply);
        }
        return ControlReply::refused(
            "tile_layout_held",
            json!({"id": id, "hint": "Use comp.window.place_as with placement floating while the tile minimums conflict. Float an existing tile to make room before retrying."}),
        );
    }
    // Cancel an armed drag before applying explicit policy, so releasing its
    // button cannot overwrite this command later in the same dispatch.
    finish_interactive(comp, sid);
    set_placement(comp, space, sid, window, next);
    placement_reply(comp, sid, generation, before != comp.placement(sid))
}

/// A workspace move relabelled the record before geometry reconciliation.
pub fn float_held_arrival(
    comp: &mut CompState,
    space: &mut Space<Window>,
    id: SurfaceId,
    window: &Window,
) -> bool {
    if !held_workspace_arrival(comp, id) {
        return false;
    }
    finish_interactive(comp, id);
    set_placement(comp, space, id, window, Placement::Floating);
    true
}

pub fn held_workspace_arrival(comp: &CompState, id: SurfaceId) -> bool {
    tile_layout::held_workspace_arrival(comp, id)
}

fn placement_reply(
    comp: &CompState,
    id: SurfaceId,
    generation: u64,
    changed: bool,
) -> comp_model::reply::ControlReply {
    let placement = comp.placement(id);
    comp_model::reply::ControlReply::Body(serde_json::json!({
        "id": id.0, "generation": generation, "changed": changed,
        "placement": placement.name(), "maximized": placement.maximized(),
        "output": placement.output().map(comp_model::snapshot::output_key),
        "float_geometry": comp.float_snapshot(id),
    }))
}

/// The only quick-tile operation, reached by both Super+arrow and tile_key.
pub fn tile_key(
    comp: &mut CompState,
    space: &mut Space<Window>,
    window: &Window,
    id: u64,
    generation: u64,
    direction: comp_model::request::TileDirection,
) -> comp_model::reply::ControlReply {
    use super::placement::{TileTransition, adjacent_output, tile_transition};
    use comp_model::reply::ControlReply;
    let sid = match comp.registry.resolve_window_target(id, Some(generation)) {
        Ok(record) => record.id(),
        Err(error) => return ControlReply::WindowTarget { id, error },
    };
    if fullscreen_owns(window) {
        return ControlReply::refused(
            "invalid_state",
            serde_json::json!({"id": id, "state": "fullscreen"}),
        );
    }
    let current = comp.placement(sid);
    let (slot, output) = match tile_transition(&current, direction) {
        TileTransition::Slot(slot) => (slot, None),
        TileTransition::Cross { direction, slot } => {
            let areas: Vec<_> = space
                .outputs()
                .filter_map(|o| Some((o.name(), space.output_geometry(o)?)))
                .collect();
            let area = areas
                .iter()
                .find(|(name, _)| Some(name.as_str()) == current.output())
                .map(|(_, area)| *area);
            let adjacent = area.and_then(|area| {
                adjacent_output(
                    area,
                    direction,
                    areas.iter().map(|(name, area)| (name.as_str(), *area)),
                )
            });
            let Some(output) = adjacent else {
                return placement_reply(comp, sid, generation, false);
            };
            (slot, Some(output.to_owned()))
        }
    };
    place_as(
        comp,
        space,
        window,
        id,
        generation,
        comp_model::request::PlacementKind::Tiled { slot: slot.name() },
        output.as_deref(),
    )
}

/// Tile membership is queried from placement, independent of focus or buffers.
pub fn tiles_get(
    comp: &CompState,
    space: &Space<Window>,
    output: Option<&str>,
    workspace: Option<u32>,
) -> comp_model::reply::ControlReply {
    use comp_model::reply::ControlReply;
    use serde_json::json;
    let (output, workspace, area) = match tiles_target(comp, space, output, workspace) {
        Ok(target) => target,
        Err(reply) => return reply,
    };
    let key = (output, workspace);
    let spec = comp.tile_specs.get(&key).copied().unwrap_or_default();
    let layout = comp.tile_clients.get(&key).copied();
    let (x, y) = tile_layout::split(spec.rule, layout, area.size);
    let (output, workspace) = key;
    let slots: serde_json::Map<_, _> = super::TileSlot::ALL
        .into_iter()
        .map(|slot| {
            let mut windows: Vec<_> = comp
                .registry
                .surface_rows()
                .filter(|record| record.mapped() && record.workspace() == Some(workspace))
                .filter(|record| {
                    comp.placement(record.id())
                        == (Placement::Tiled {
                            slot,
                            output: output.clone(),
                        })
                })
                .map(|record| (record.id().0, record.generation()))
                .collect();
            windows.sort_unstable();
            (
                slot.name().to_owned(),
                json!(
                    windows
                        .into_iter()
                        .map(|(id, generation)| json!({"id": id, "generation": generation}))
                        .collect::<Vec<_>>()
                ),
            )
        })
        .collect();
    ControlReply::Body(json!({
        "output": comp_model::snapshot::output_key(&output), "workspace": workspace,
        "split": {"x": x, "y": y}, "spec": spec.body(), "slots": slots,
    }))
}

pub fn tiles_split(
    comp: &mut CompState,
    space: &Space<Window>,
    output: Option<&str>,
    workspace: Option<u32>,
    spec: comp_model::tiling::SplitSpec,
) -> Result<(), comp_model::reply::ControlReply> {
    let (output, workspace, area) = tiles_target(comp, space, output, workspace)?;
    tile_layout::set_spec(comp, space, output, workspace, area, spec)
}

fn tiles_target(
    comp: &CompState,
    space: &Space<Window>,
    output: Option<&str>,
    workspace: Option<u32>,
) -> Result<(String, u32, Rectangle<i32, Logical>), comp_model::reply::ControlReply> {
    use comp_model::reply::ControlReply;
    use policy::workspaces::{DefaultOutput, WorkspaceState};
    use serde_json::json;
    let selected = space.outputs().find(|o| {
        output.is_none_or(|name| {
            o.name() == name || comp_model::snapshot::output_key(&o.name()) == name
        })
    });
    let default = selected.map(|o| DefaultOutput {
        key: comp_model::snapshot::output_key(&o.name()),
        name: o.name(),
    });
    let Some(key) = WorkspaceState::resolve_output(default.as_ref(), output) else {
        return Err(ControlReply::refused(
            "unknown_output",
            json!({"output": output}),
        ));
    };
    let selected = selected.expect("resolved output");
    let output = selected.name();
    let workspace = workspace.unwrap_or_else(|| comp.workspaces.current_for(Some(&key)));
    if !(1..=comp.workspaces.count).contains(&workspace) {
        return Err(ControlReply::refused(
            "invalid_argument",
            json!({"argument": "workspace", "count": comp.workspaces.count}),
        ));
    }
    let Some(outer) = space.output_geometry(selected) else {
        return Err(ControlReply::refused(
            "unknown_output",
            json!({"output": output}),
        ));
    };
    let reserved = comp.reserved.get(&output).copied().unwrap_or_default();
    Ok((output, workspace, usable_area(selected, outer, reserved)))
}

/// Work-area observation and actual window placement/configure changes are
/// separate: changing an empty output's usable area need not move a window.
/// `windows` reports a geometry application; an explicit request may still send
/// a protocol response without changing placement or its decided slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GeometryChange {
    pub usable: bool,
    pub windows: bool,
}

/// Super+Backspace leaves fullscreen first, otherwise restores floating
/// placement through the ordinary placement executor. The caller then raises
/// and focuses. This is independent of the Bus restore's un-minimise operation.
pub fn restore_focused_op(
    comp: &CompState,
    id: SurfaceId,
    generation: u64,
    window: &Window,
) -> Option<comp_model::request::WindowOp> {
    use comp_model::request::{PlacementKind, WindowOp, WindowState};
    if fullscreen_owns(window) {
        Some(WindowOp::State {
            id: id.0,
            generation,
            state: WindowState::Fullscreen,
            enabled: false,
            output: None,
        })
    } else if comp.placement(id).constrained() {
        Some(WindowOp::PlaceAs {
            id: id.0,
            generation,
            placement: PlacementKind::Floating,
            output: None,
        })
    } else {
        None
    }
}

/// Layer-shell exclusive zones, followed by compositor-owned docked panels.
pub fn usable_area(
    output: &Output,
    geometry: Rectangle<i32, Logical>,
    reserved: Reserved,
) -> Rectangle<i32, Logical> {
    let map = smithay::desktop::layer_map_for_output(output);
    let layered = if map.layers().next().is_none() {
        geometry
    } else {
        let zone = map.non_exclusive_zone();
        Rectangle::new(
            geometry.loc + zone.loc,
            (zone.size.w.max(0), zone.size.h.max(0)).into(),
        )
    };
    reserved.shrink(layered)
}

/// Pick the output for a window's position in its Space. Windows enter all
/// mapped outputs for rendering, so placement compares the window's box
/// with the output layout before any viewport pan or zoom.
pub fn window_output(space: &Space<Window>, window: &Window) -> Option<Output> {
    stable_output(space, space.element_bbox(window)?)
}

pub fn snapshot_popup_windows(
    comp: &CompState,
    space: &Space<Window>,
    snapshot: &mut Vec<PopupWindowBounds>,
) {
    snapshot.extend(space.elements().filter_map(|window| {
        let toplevel = window.toplevel()?;
        let origin = space.element_geometry(window)?.loc;
        let output = window_output(space, window)?;
        let geometry = space.output_geometry(&output)?;
        let area = if fullscreen_owns(window) {
            geometry
        } else {
            let reserved = comp
                .reserved
                .get(&output.name())
                .copied()
                .unwrap_or_default();
            usable_area(&output, geometry, reserved)
        };
        Some(PopupWindowBounds {
            surface: toplevel.wl_surface().clone(),
            area,
            origin,
        })
    }));
}

pub(super) fn stable_output(
    space: &Space<Window>,
    bbox: Rectangle<i32, Logical>,
) -> Option<Output> {
    // Use the gap between the two rectangles on each axis to measure distance.
    let gap = |start: i32, size: i32, other_start: i32, other_size: i32| {
        let start = i128::from(start);
        let other_start = i128::from(other_start);
        (other_start - start - i128::from(size))
            .max(start - other_start - i128::from(other_size))
            .max(0)
    };
    space
        .outputs()
        .filter_map(|output| Some((output, space.output_geometry(output)?)))
        .min_by_key(|(output, geometry)| {
            let area = bbox
                .intersection(*geometry)
                .map_or(0, |r| i64::from(r.size.w) * i64::from(r.size.h));
            let dx = gap(bbox.loc.x, bbox.size.w, geometry.loc.x, geometry.size.w);
            let dy = gap(bbox.loc.y, bbox.size.h, geometry.loc.y, geometry.size.h);
            (Reverse(area), dx * dx + dy * dy, output.name())
        })
        .map(|(output, _)| output.clone())
}

/// The output a frame belongs to, as `window_output` picks it for a window.
pub(super) fn frame_output(
    space: &Space<Window>,
    frame: Rectangle<i32, Logical>,
) -> Option<Output> {
    stable_output(space, frame)
}

/// The output a window's floating place belongs to, and that output's usable
/// area figured fresh. Shared with the fullscreen record, which is taken on
/// the same place.
pub(crate) fn target(
    comp: &CompState,
    space: &Space<Window>,
    id: SurfaceId,
    window: &Window,
) -> Option<(String, Rectangle<i32, Logical>)> {
    target_on(comp, space, id, window, None)
}

fn target_on(
    comp: &CompState,
    space: &Space<Window>,
    id: SurfaceId,
    window: &Window,
    preferred: Option<&str>,
) -> Option<(String, Rectangle<i32, Logical>)> {
    let owner = comp.placement(id);
    // An explicit output disappearing must leave placement alone, never fall
    // back to an unrelated display between policy validation and execution.
    let explicit = match preferred {
        Some(name) => Some(
            space
                .outputs()
                .find(|o| o.name() == name && space.output_geometry(o).is_some())?
                .clone(),
        ),
        None => None,
    };
    let output = explicit
        .or_else(|| {
            owner.output().and_then(|name| {
                space
                    .outputs()
                    .find(|output| output.name() == name && space.output_geometry(output).is_some())
                    .cloned()
            })
        })
        .or_else(|| window_output(space, window))
        // Before an initial map there is no window position to measure.
        .or_else(|| {
            space
                .outputs()
                .find(|output| space.output_geometry(output).is_some())
                .cloned()
        })?;
    let name = output.name();
    let reserved = comp.reserved.get(&name).copied().unwrap_or_default();
    let outer = usable_area(&output, space.output_geometry(&output)?, reserved);
    Some((name, outer))
}

/// An explicit maximise/unmaximise request. With no available output, a new
/// maximise request makes no change; existing placement and float geometry survive.
pub fn set_maximized(
    comp: &mut CompState,
    space: &mut Space<Window>,
    id: SurfaceId,
    window: &Window,
    enabled: bool,
) -> GeometryChange {
    set_maximized_on(comp, space, id, window, enabled, None)
}

/// Explicit native output selection for saved maximised frames. Existing
/// restore geometry survives a retarget; neither focus nor workspace changes.
pub fn set_maximized_on(
    comp: &mut CompState,
    space: &mut Space<Window>,
    id: SurfaceId,
    window: &Window,
    enabled: bool,
    output: Option<&str>,
) -> GeometryChange {
    let placement = if enabled {
        let Some((output, _)) = target_on(comp, space, id, window, output) else {
            return GeometryChange::default();
        };
        Placement::Maximized { output }
    } else {
        Placement::Floating
    };
    set_placement(comp, space, id, window, placement)
}

/// Shared placement transition for drag, keyboard and Bus commands.
pub fn set_placement(
    comp: &mut CompState,
    space: &mut Space<Window>,
    id: SurfaceId,
    window: &Window,
    placement: Placement,
) -> GeometryChange {
    transition(comp, space, id, window, placement, true)
}

fn transition(
    comp: &mut CompState,
    space: &mut Space<Window>,
    id: SurfaceId,
    window: &Window,
    placement: Placement,
    save_float: bool,
) -> GeometryChange {
    let previous = comp.placement(id);
    let restoring_float = previous.constrained() && placement == Placement::Floating;
    if save_float && placement.constrained() && previous == Placement::Floating {
        let Some((output, area)) = target(comp, space, id, window) else {
            return GeometryChange::default();
        };
        comp.usable.entry(output.clone()).or_insert(area);
        let (location, size) = window.fullscreen().map_or_else(
            || {
                (
                    space.element_location(window).unwrap_or(area.loc),
                    slot::size_of(window).unwrap_or(window.geometry().size),
                )
            },
            |restore| (restore.restore_loc, restore.restore_size),
        );
        // A window initially mapped maximised may never have had a floating
        // buffer. Leave the geometry absent so drag-away uses the default.
        if size.w > 0 && size.h > 0 {
            // The record takes over whatever a covered title bar waits for.
            // A place from the full-screen record keeps the area it was
            // measured in.
            let waiting = restore_bounds(comp, id, &output, area);
            let usable = window
                .fullscreen()
                .and_then(|restore| restore.usable)
                .unwrap_or(waiting);
            comp.save_float_geometry(
                id,
                FloatGeometry {
                    location,
                    size,
                    output,
                    usable: Some(usable),
                },
            );
        }
    }
    comp.set_placement(id, window, placement);
    if fullscreen_owns(window) && window.fullscreen().is_some() {
        // Fullscreen retains the visible slot until exit. A transition back to
        // Floating changes where that exit must land, without moving it now.
        if restoring_float
            && let Some(mut restore) = window.fullscreen()
            && let Some((area, usable)) = floating_area(comp, space, id, window)
        {
            restore.restore_loc = area.loc;
            restore.restore_size = area.size;
            restore.usable = usable;
            window.set_fullscreen(Some(restore));
        }
        return GeometryChange::default();
    }
    // During exit-ack the fullscreen restore record is already gone. Apply
    // this follow-up now, even if the client's committed flag still says
    // Fullscreen; otherwise Floating drops out of subsequent re-fit passes.
    let area = if comp.placement(id) == Placement::Floating {
        if !previous.constrained() {
            shell::set_maximized(window, false);
            shell::send(window);
            return GeometryChange::default();
        }
        floating_area(comp, space, id, window).map(|(area, _)| area)
    } else {
        placement_area(comp, space, id, window)
    };
    let Some(area) = area else {
        return GeometryChange::default();
    };
    apply(space, window, area, comp.placement(id).maximized());
    // An external restore may arrive after a move captured the maximised frame
    // but before its first motion. Keep the host start on the restored frame;
    // the dispatcher still reports cumulative travel from the original press.
    if restoring_float
        && let Some(grab) = comp
            .interactive
            .as_mut()
            .filter(|grab| grab.id == id && grab.edges == 0)
    {
        grab.start = Some((area.loc, area.size));
    }
    GeometryChange {
        usable: false,
        windows: true,
    }
}

/// The floating place a constrained or fullscreen window comes back to, with
/// the usable bounds that place was measured against.
fn floating_area(
    comp: &CompState,
    space: &Space<Window>,
    id: SurfaceId,
    window: &Window,
) -> Option<(Rectangle<i32, Logical>, Option<Rectangle<i32, Logical>>)> {
    let (area, old) = saved_floating_area(comp, space, id, window)?;
    let place = restore_floating_area(comp, space, window, area, old);
    Some((place, old))
}

fn saved_floating_area(
    comp: &CompState,
    space: &Space<Window>,
    id: SurfaceId,
    window: &Window,
) -> Option<(Rectangle<i32, Logical>, Option<Rectangle<i32, Logical>>)> {
    comp.float_geometry(id)
        .map(|saved| {
            let place = Rectangle::new(saved.location, saved.size);
            (place, saved.usable)
        })
        .or_else(|| {
            target(comp, space, id, window).map(|(_, area)| {
                (
                    decor::window::content_area(window, default_float(area)),
                    Some(area),
                )
            })
        })
}

fn default_float(area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let size: Size<i32, Logical> =
        ((area.size.w * 2 / 3).max(1), (area.size.h * 2 / 3).max(1)).into();
    Rectangle::new(
        area.loc + Point::from(((area.size.w - size.w) / 2, (area.size.h - size.h) / 2)),
        size,
    )
}

/// Fresh content geometry for the placement; fullscreen exit uses this too.
pub fn placement_area(
    comp: &CompState,
    space: &Space<Window>,
    id: SurfaceId,
    window: &Window,
) -> Option<Rectangle<i32, Logical>> {
    placement_area_with_occupancy(comp, space, id, window, None)
}

fn placement_area_with_occupancy(
    comp: &CompState,
    space: &Space<Window>,
    id: SurfaceId,
    window: &Window,
    occupancy: Option<&tile_layout::FillOccupancy>,
) -> Option<Rectangle<i32, Logical>> {
    let (_, outer) = target(comp, space, id, window)?;
    match comp.placement(id) {
        Placement::Floating => None,
        Placement::Maximized { .. } => {
            let area = decor::window::content_area(window, outer);
            let (w, h) = clamp_size((area.size.w, area.size.h), size_hints(window));
            Some(Rectangle::new(area.loc, (w, h).into()))
        }
        Placement::Tiled { slot: tile, output } => {
            let area = decor::window::content_area(
                window,
                tile_layout::outer_rect(comp, space, id, window, (output, tile), outer, occupancy)?,
            );
            let (w, h) = clamp_size((area.size.w, area.size.h), size_hints(window));
            let usable = decor::window::content_area(window, outer);
            let right = matches!(
                tile,
                super::TileSlot::Right | super::TileSlot::TopRight | super::TileSlot::BottomRight
            );
            let bottom = matches!(
                tile,
                super::TileSlot::Bottom
                    | super::TileSlot::BottomLeft
                    | super::TileSlot::BottomRight
            );
            Some(Rectangle::new(
                (
                    tile_axis(
                        area.loc.x,
                        area.size.w,
                        w,
                        usable.loc.x,
                        usable.size.w,
                        right,
                    ),
                    tile_axis(
                        area.loc.y,
                        area.size.h,
                        h,
                        usable.loc.y,
                        usable.size.h,
                        bottom,
                    ),
                )
                    .into(),
                (w, h).into(),
            ))
        }
    }
}

/// Oversized clients grow towards the shared split from the slot's outer edge.
/// Keep the entire frame inside the usable output where possible. A smaller
/// max-size client retains its existing centred position within the tile.
fn tile_axis(start: i32, extent: i32, size: i32, low: i32, usable: i32, end: bool) -> i32 {
    let offset = if size <= extent {
        (extent - size) / 2
    } else if end {
        extent - size
    } else {
        0
    };
    (start + offset).clamp(low, low + (usable - size).max(0))
}

/// Live and saved floats stay on their output or fall back to the first by name.
pub(super) fn float_destination<'a, T>(
    outputs: &'a BTreeMap<String, T>,
    name: &str,
) -> Option<(&'a String, &'a T)> {
    outputs
        .get_key_value(name)
        .or_else(|| outputs.first_key_value())
}

/// The caller resolves constrained windows across worlds. Ordinary floats
/// have no placement record, so check the live Space when work areas change.
pub fn refresh_usable(
    comp: &mut CompState,
    space: &mut Space<Window>,
    windows: &[(SurfaceId, Window)],
) -> GeometryChange {
    let usable: BTreeMap<_, _> = space
        .outputs()
        .filter_map(|output| {
            let name = output.name();
            let reserved = comp.reserved.get(&name).copied().unwrap_or_default();
            Some((
                name,
                usable_area(output, space.output_geometry(output)?, reserved),
            ))
        })
        .collect();
    let changed = usable != comp.usable;
    let moved = refresh_floating_titles(comp, space, &usable, changed);
    if changed {
        // Retire a split on an actual removal. A restored connector that
        // has never appeared in the work-area map may still be discovered.
        comp.tile_specs.retain(|(output, _), _| {
            !comp.usable.contains_key(output) || space.outputs().any(|o| o.name() == *output)
        });
        // Restore geometry retains its size. Map its centre between usable
        // areas, including migration off a removed output, then clamp it.
        for saved in comp.float_geometries.values_mut() {
            let Some((name, new)) = float_destination(&usable, &saved.output) else {
                continue;
            };
            let old = comp.usable.get(&saved.output).copied().unwrap_or(*new);
            if old != *new || name != &saved.output {
                saved.location = remap_float(saved, old, *new);
                saved.output.clone_from(name);
            }
        }
        comp.usable = usable;
        comp.outputs_changed();
    }
    let mut change = GeometryChange {
        usable: changed,
        windows: moved,
    };
    tile_layout::refresh_clients(comp, space, changed);
    let occupancy = tile_layout::FillOccupancy::of(comp, space);
    for (id, window) in windows {
        let placement = comp.placement(*id);
        if !placement.constrained() {
            continue;
        }
        // A dormant world's window may be resolved by the caller, but this
        // reconciliation must not admit it into the current placement Space.
        if space.element_location(window).is_none() {
            continue;
        }
        // Fullscreen owns its geometry through delayed entry/exit commits.
        // Revisit on the next normal dispatch after it releases ownership,
        // even when the work-area map itself has not changed again.
        if fullscreen_owns(window) {
            continue;
        }
        let Some((output, _)) = target(comp, space, *id, window) else {
            continue;
        };
        if placement.output() != Some(output.as_str()) {
            // Output removal restores the saved float on a surviving display.
            // Never silently transfer a constrained placement to that display.
            set_placement(comp, space, *id, window, Placement::Floating);
            change.windows = true;
            continue;
        }
        let Some(content) =
            placement_area_with_occupancy(comp, space, *id, window, Some(&occupancy))
        else {
            continue;
        };
        let maximized = window.toplevel().map_or_else(
            || window.x11_surface().is_some_and(|x11| x11.is_maximized()),
            |toplevel| {
                toplevel.with_pending_state(|state| {
                    state.states.contains(xdg_toplevel::State::Maximized)
                })
            },
        );
        if space.element_location(window) != Some(content.loc)
            || slot::decided_size(window) != Some(content.size)
            || maximized != placement.maximized()
        {
            if !maximized
                && matches!(placement, Placement::Tiled { .. })
                && tile_layout::accepted(comp, *id, window, content.size)
            {
                // Accept the rounded buffer without starting another
                // configure and rounding cycle.
                slot::set_expected_size(window, content.size);
                space.map_element(window.clone(), content.loc, false);
            } else {
                apply(space, window, content, placement.maximized());
            }
            change.windows = true;
        }
    }
    comp.tile_specs
        .retain(|(_, index), _| (1..=comp.workspaces.count).contains(index));
    comp.tile_clients
        .retain(|key, _| comp.tile_specs.contains_key(key));
    change
}

fn remap_float(
    saved: &FloatGeometry,
    old: Rectangle<i32, Logical>,
    new: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let axis =
        |position: i32, size: i32, old_start: i32, old_extent: i32, start: i32, extent: i32| {
            let fraction = (f64::from(position - old_start) + f64::from(size) / 2.0)
                / f64::from(old_extent.max(1));
            let mapped = (f64::from(start) + fraction * f64::from(extent) - f64::from(size) / 2.0)
                .round() as i32;
            mapped.clamp(start, start + (extent - size).max(0))
        };
    (
        axis(
            saved.location.x,
            saved.size.w,
            old.loc.x,
            old.size.w,
            new.loc.x,
            new.size.w,
        ),
        axis(
            saved.location.y,
            saved.size.h,
            old.loc.y,
            old.size.h,
            new.loc.y,
            new.size.h,
        ),
    )
        .into()
}

pub(super) fn fullscreen_owns(window: &Window) -> bool {
    window.is_fullscreen()
        || protocols::window::ident::states(window).fullscreen
        || fullscreen_committed(window)
}

pub(super) fn fullscreen_committed(window: &Window) -> bool {
    window.toplevel().is_some_and(|toplevel| {
        toplevel.with_committed_state(|state| {
            state.is_some_and(|state| state.states.contains(xdg_toplevel::State::Fullscreen))
        })
    })
}

pub fn size_hints(window: &Window) -> ((i32, i32), (i32, i32)) {
    if let Some(x11) = window.x11_surface() {
        return (
            x11.min_size().map_or((0, 0), |s| (s.w, s.h)),
            x11.max_size().map_or((0, 0), |s| (s.w, s.h)),
        );
    }
    window
        .toplevel()
        .map(|toplevel| {
            // Even sixteen 8K displays side by side fit within this logical
            // size. Leave signed coordinate sums and scaling ample headroom.
            const MAX_HINT: i32 = 131_072;
            let bound =
                |size: Size<i32, Logical>| (size.w.clamp(0, MAX_HINT), size.h.clamp(0, MAX_HINT));
            smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
                let mut cached = states
                    .cached_state
                    .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
                let current = cached.current();
                (bound(current.min_size), bound(current.max_size))
            })
        })
        .unwrap_or_default()
}

pub fn clamp_size(size: (i32, i32), (min, max): ((i32, i32), (i32, i32))) -> (i32, i32) {
    let axis = |value: i32, min: i32, max: i32| {
        let value = value.max(min.max(1));
        if max > 0 {
            value.min(max.max(min.max(1)))
        } else {
            value
        }
    };
    (axis(size.0, min.0, max.0), axis(size.1, min.1, max.1))
}

fn clamp_floating_size(window: &Window, size: Size<i32, Logical>) -> Size<i32, Logical> {
    if window.toplevel().is_none() {
        return size;
    }
    clamp_size((size.w, size.h), size_hints(window)).into()
}

/// The floating place `area` comes back to: its size within the client's
/// hints, a title bar that grew back in reach, and, when `old` is the usable
/// bounds the record was taken in, the docked-bar rule against the area as it
/// is now, each axis by itself.
pub(crate) fn restore_floating_area(
    comp: &CompState,
    space: &Space<Window>,
    window: &Window,
    mut area: Rectangle<i32, Logical>,
    old: Option<Rectangle<i32, Logical>>,
) -> Rectangle<i32, Logical> {
    let previous = area.size;
    area.size = clamp_floating_size(window, previous);
    keep_grown_titlebar_usable(comp, space, window, &mut area, previous);
    if let Some(old) = old
        && let Some((_, today)) = usable_around(comp, space, area)
        && old != today
    {
        area.loc = keep_titlebar_within(window, area, old, today);
    }
    area
}

/// The usable bounds a restore record of `id` is taken in on `output`: what
/// its title bar still waits for after a bar covered it while the window
/// could not move, else `today`. The record takes the wait over, so the scan
/// stops carrying it.
pub(crate) fn restore_bounds(
    comp: &mut CompState,
    id: SurfaceId,
    output: &str,
    today: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    comp.deferred_titlebars
        .remove(&id)
        .filter(|(name, _)| name.as_str() == output)
        .map_or(today, |(_, bounds)| bounds)
}

/// The output a floating box is on, and its usable area figured fresh: never
/// the map a pass refreshes, since an exit may run between passes.
pub(super) fn usable_around(
    comp: &CompState,
    space: &Space<Window>,
    bbox: Rectangle<i32, Logical>,
) -> Option<(String, Rectangle<i32, Logical>)> {
    let output = stable_output(space, bbox)?;
    let reserved = comp
        .reserved
        .get(&output.name())
        .copied()
        .unwrap_or_default();
    Some((
        output.name(),
        usable_area(&output, space.output_geometry(&output)?, reserved),
    ))
}

#[derive(Default)]
struct CommittedMinimum(std::cell::Cell<Option<(i32, i32)>>);

/// Check the latest committed minimum after a commit, map or grab release.
/// Leave it unread while another path owns the slot.
pub fn apply_floating_minimum(
    comp: &CompState,
    space: &mut Space<Window>,
    window: &Window,
) -> bool {
    use dispatcher::wire::trait_::surface_event::SurfaceHandle;

    let Some(top) = window.toplevel() else {
        return false;
    };
    let Some(id) = comp
        .registry
        .id_for_handle(&SurfaceHandle::wl(top.wl_surface()))
    else {
        return false;
    };
    let mapped = comp.registry.get(id).is_some_and(|record| record.mapped());
    if !mapped || comp.interactive.as_ref().is_some_and(|grab| grab.id == id) {
        // During a grab, forget only a minimum the client moves away from: the
        // grab can resize against a lower one before the client restores it.
        if let Some(minimum) = window.user_data().get::<CommittedMinimum>()
            && (!mapped || minimum.0.get() != Some(size_hints(window).0))
        {
            minimum.0.set(None);
        }
        return false;
    }
    if slot::is_auto(window) || comp.placement(id).constrained() || fullscreen_owns(window) {
        return false;
    }
    let Some(mut area) = slot::rect(space, window) else {
        return false;
    };
    let hints = size_hints(window);
    let previous = window
        .user_data()
        .get_or_insert(CommittedMinimum::default)
        .0
        .replace(Some(hints.0));
    let (min_w, min_h) = hints.0;
    let mut current_size = area.size;
    if previous.is_none() {
        // A remap can retain its old slot but commit a smaller buffer.
        let content = window.geometry().size;
        current_size.w = current_size.w.min(content.w);
        current_size.h = current_size.h.min(content.h);
    }
    let previous = previous.unwrap_or_default();
    if !(min_w > previous.0 && min_w > current_size.w
        || min_h > previous.1 && min_h > current_size.h)
    {
        return false;
    }
    let previous_size = area.size;
    area.size = clamp_size((previous_size.w, previous_size.h), hints).into();
    keep_grown_titlebar_usable(comp, space, window, &mut area, previous_size);
    apply(space, window, area, false);
    true
}

fn keep_grown_titlebar_usable(
    comp: &CompState,
    space: &Space<Window>,
    window: &Window,
    area: &mut Rectangle<i32, Logical>,
    previous: Size<i32, Logical>,
) {
    if area.size.w <= previous.w && area.size.h <= previous.h {
        return;
    }
    if let Some((_, bounds)) = usable_around(comp, space, Rectangle::new(area.loc, previous)) {
        area.loc = keep_titlebar_usable(window, *area, bounds);
    }
}

fn refresh_floating_titles(
    comp: &mut CompState,
    space: &mut Space<Window>,
    usable: &BTreeMap<String, Rectangle<i32, Logical>>,
    changed: bool,
) -> bool {
    use dispatcher::wire::trait_::surface_event::SurfaceHandle;

    let blocked = |id| comp.hidden_id(id) || comp.interactive.is_some_and(|grab| grab.id == id);
    if comp.usable.is_empty() || (!changed && comp.deferred_titlebars.keys().all(|&id| blocked(id)))
    {
        return false;
    }
    let mut deferred = std::collections::HashMap::new();
    let mut moves = Vec::new();
    for window in space.elements() {
        let Some(id) = SurfaceHandle::of_window(window)
            .and_then(|handle| comp.registry.id_for_handle(&handle))
        else {
            continue;
        };
        let Some(record) = comp.registry.get(id) else {
            continue;
        };
        if !record.mapped() || !record.role().managed_toplevel() {
            continue;
        }
        if comp.placement(id).constrained() || fullscreen_owns(window) {
            // A record the compositor made took the wait over
            // (`restore_bounds`); one made without bounds keeps it here
            // until the window floats again.
            if let Some(waiting) = comp.deferred_titlebars.get(&id) {
                deferred.insert(id, waiting.clone());
            }
            continue;
        }
        let Some(area) = slot::rect(space, window) else {
            continue;
        };
        let Some(output) = stable_output(space, area) else {
            continue;
        };
        let name = output.name();
        let previous = comp
            .deferred_titlebars
            .get(&id)
            .filter(|(output, _)| *output == name)
            .map(|(_, bounds)| bounds)
            .or_else(|| comp.usable.get(&name));
        let (Some(&old), Some(&new)) = (previous, usable.get(&name)) else {
            continue;
        };
        if old == new {
            continue;
        }
        let to = keep_titlebar_within(window, area, old, new);
        if to != area.loc {
            if blocked(id) {
                deferred.insert(id, (name, old));
            } else {
                moves.push((window.clone(), to));
            }
        }
    }
    comp.deferred_titlebars = deferred;
    let moved = !moves.is_empty();
    for (window, to) in moves {
        // Keep the stacking order: `map_element` would raise the window.
        space.relocate_element(&window, to);
    }
    moved
}

/// Where `area` moves so its title bar stays in reach after the usable area
/// went from `old` to `new`: the one rule, for a bar that docks under a
/// floating window and for a window restored from a record.
fn keep_titlebar_within(
    window: &Window,
    area: Rectangle<i32, Logical>,
    old: Rectangle<i32, Logical>,
    new: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    titlebar_within(titlebar_extents(window), area, old, new)
}

/// The rule, each axis by itself: a title bar inside `old` goes inside `new`;
/// one that already hung over an edge of `old` on purpose stays as it was,
/// but only while some of it still shows: when the bar hides the last of it,
/// the window moves until all of it does.
/// `extents` is the chrome's `(left, top, right)`; without chrome the title
/// bar is the window's top row.
fn titlebar_within(
    extents: (i32, i32, i32),
    area: Rectangle<i32, Logical>,
    old: Rectangle<i32, Logical>,
    new: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let (left, top, right) = extents;
    let before = titlebar_place(extents, area, old);
    let mut to = titlebar_place(extents, area, new);
    let bar = (
        (
            area.loc.x.saturating_sub(left),
            area.size.w.saturating_add(left + right),
        ),
        (area.loc.y.saturating_sub(top), top.max(1)),
    );
    let old_x = (old.loc.x, old.size.w);
    let new_x = (new.loc.x, new.size.w);
    let old_y = (old.loc.y, old.size.h);
    let new_y = (new.loc.y, new.size.h);
    if before.x != area.loc.x && keep_overhang(bar.0, old_x, new_x) {
        to.x = area.loc.x;
    }
    if before.y != area.loc.y && keep_overhang(bar.1, old_y, new_y) {
        to.y = area.loc.y;
    }
    to
}

/// An overhang stays while some of the title bar `bar` still shows in the new
/// area, or the bar was not what hid it: none showed in the old one either.
fn keep_overhang(bar: (i32, i32), old: (i32, i32), new: (i32, i32)) -> bool {
    shows(bar, new) || !shows(bar, old)
}

/// Whether the strip from `at`, `extent` long, shows inside `low..low+room`.
fn shows((at, extent): (i32, i32), (low, room): (i32, i32)) -> bool {
    let wide = i64::from;
    (wide(at) + wide(extent)).min(wide(low) + wide(room)) > wide(at).max(wide(low))
}

fn titlebar_extents(window: &Window) -> (i32, i32, i32) {
    decor::window::placement_extents(window).map_or((0, 0, 0), |e| {
        (
            e.left.ceil() as i32,
            e.top.ceil() as i32,
            e.right.ceil() as i32,
        )
    })
}

fn keep_titlebar_usable(
    window: &Window,
    area: Rectangle<i32, Logical>,
    usable: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    titlebar_place(titlebar_extents(window), area, usable)
}

/// The content origin that puts the window's title bar inside `usable`.
fn titlebar_place(
    (left, top, right): (i32, i32, i32),
    area: Rectangle<i32, Logical>,
    usable: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let at = (f64::from(area.loc.x - left), f64::from(area.loc.y - top));
    let titlebar = (area.size.w.saturating_add(left + right), top.max(1)).into();
    let (x, y) = super::usable::inside_area(usable, at, titlebar);
    (x as i32 + left, y as i32 + top).into()
}

/// End a grab for an explicit policy operation, without committing a drag zone.
/// The caller applies the ended grab and redraws to hide any preview.
pub fn finish_interactive(comp: &mut CompState, id: SurfaceId) -> bool {
    let Some(grab) = comp.interactive.as_mut().filter(|grab| grab.id == id) else {
        return false;
    };
    grab.ended = true;
    grab.updated = false;
    if let Some(drag) = comp.drag.as_mut() {
        drag.disarm();
    }
    true
}

/// Apply the host's coalesced delta. The dispatcher's pointer start stays immutable.
/// Restore and movement share one map operation, before a frame can be drawn.
pub fn apply_interactive(
    comp: &mut CompState,
    space: &mut Space<Window>,
    window: &Window,
    grab: &mut Interactive,
) -> bool {
    let pointer = grab.pointer_start + Point::from(grab.delta);
    apply_interactive_at(comp, space, window, grab, pointer, false)
}

/// Host input uses the physical cursor converted to output-layout logical
/// coordinates. Dispatcher deltas remain in the window's world for movement.
pub fn apply_interactive_at(
    comp: &mut CompState,
    space: &mut Space<Window>,
    window: &Window,
    grab: &mut Interactive,
    pointer: Point<f64, Logical>,
    shift: bool,
) -> bool {
    let changed = apply_grab_step(comp, space, window, grab, pointer, shift);
    if !grab.ended {
        return changed;
    }
    if grab.edges != 0 {
        shell::unstage_resizing(window);
    }
    let grew = apply_floating_minimum(comp, space, window);
    if grab.edges != 0 && !grew {
        shell::send(window);
    }
    changed || grew
}

fn apply_grab_step(
    comp: &mut CompState,
    space: &mut Space<Window>,
    window: &Window,
    grab: &mut Interactive,
    pointer: Point<f64, Logical>,
    shift: bool,
) -> bool {
    if grab.edges != 0 {
        return move_window(comp, space, window, grab, None);
    }
    if fullscreen_owns(window) {
        grab.ended = true;
        return comp.drag.take().is_some();
    }
    let mut drag = comp.drag.take().unwrap_or_else(|| {
        super::tiling::Drag::new(comp.placement(grab.id), comp.float_geometry(grab.id))
    });
    let start = *drag.start.get_or_insert_with(|| {
        Rectangle::new(
            space.element_location(window).unwrap_or_default(),
            slot::size_of(window).unwrap_or(window.geometry().size),
        )
    });
    if drag.start_output.is_none() {
        drag.start_output = target(comp, space, grab.id, window).map(|(name, area)| {
            comp.usable.entry(name.clone()).or_insert(area);
            name
        });
    }
    if grab.cancelled {
        comp.set_placement(grab.id, window, drag.placement.clone());
        apply(space, window, start, drag.placement.maximized());
        restore_saved(comp, grab.id, drag.float_geometry);
        return true;
    }
    // A coalesced Begin/Update/End still evaluates the final travel. An End
    // alone commits the last armed zone, without re-sampling modifiers.
    let sample = grab.updated || !grab.ended;
    // Before the move, so a tile zone can suppress snapping. The zone depends
    // on the pointer and the outputs, never on where the window is.
    let candidate = sample
        .then(|| {
            super::tiling::armed(
                comp,
                space,
                window,
                grab.id,
                pointer,
                shift,
                (&drag.placement, start),
            )
        })
        .flatten();
    let changed = move_window(comp, space, window, grab, candidate.as_ref());
    let before = drag.preview_rectangle;
    let now = comp.clock.now();
    if sample {
        let location = space.element_location(window).unwrap_or_default();
        let size = slot::size_of(window).unwrap_or(window.geometry().size);
        let frame = decor::window::parts(window, location, size)
            .map(|parts| parts.frame.to_i32_round())
            .unwrap_or_else(|| Rectangle::new(location, size));
        drag.sample(candidate, frame, comp.tiling, now);
    }
    drag.tick(now);
    let preview_changed = drag.preview_rectangle != before;
    if grab.ended {
        if let Some(armed) = drag.armed {
            if tile_layout::holds_placement(comp, grab.id, &armed.placement) {
                if armed.placement == drag.placement {
                    comp.set_placement(grab.id, window, drag.placement);
                    apply(space, window, start, false);
                    restore_saved(comp, grab.id, drag.float_geometry);
                    return true;
                }
                return changed || before.is_some();
            }
            let saved = if drag.placement == Placement::Floating {
                drag.start_output.map(|output| {
                    let today = comp.usable.get(&output).copied().unwrap_or_default();
                    let usable = restore_bounds(comp, grab.id, &output, today);
                    FloatGeometry {
                        location: start.loc,
                        size: start.size,
                        usable: Some(usable),
                        output,
                    }
                })
            } else {
                drag.float_geometry
            };
            transition(comp, space, grab.id, window, armed.placement, false);
            restore_saved(comp, grab.id, saved);
            return true;
        }
        return changed || before.is_some();
    }
    comp.drag = Some(drag);
    changed || preview_changed
}

fn restore_saved(comp: &mut CompState, id: SurfaceId, saved: Option<FloatGeometry>) {
    match saved {
        Some(saved) => {
            comp.float_geometries.insert(id, saved);
        }
        None => {
            comp.float_geometries.remove(&id);
        }
    }
}

fn move_window(
    comp: &mut CompState,
    space: &mut Space<Window>,
    window: &Window,
    grab: &mut Interactive,
    tile_zone: Option<&super::tiling::Candidate>,
) -> bool {
    let constrained_resize = grab.edges != 0 && comp.placement(grab.id).constrained();
    let refuses_resize = constrained_resize && grab.source != InteractiveSource::Shortcut;
    if fullscreen_owns(window) || refuses_resize {
        grab.ended = true;
        return false;
    }
    let (mut origin, mut size) = *grab.start.get_or_insert_with(|| {
        (
            space.element_location(window).unwrap_or_default(),
            slot::size_of(window).unwrap_or(window.geometry().size),
        )
    });
    let extents = decor::window::extents(window);
    let (left, top, right, bottom) = extents.map_or((0.0, 0.0, 0.0, 0.0), |e| {
        (
            f64::from(e.left),
            f64::from(e.top),
            f64::from(e.right),
            f64::from(e.bottom),
        )
    });
    let (fx, fy) = *grab.anchor.get_or_insert_with(|| {
        (
            ((grab.pointer_start.x - f64::from(origin.x) + left)
                / (f64::from(size.w) + left + right).max(1.0))
            .clamp(0.0, 1.0),
            ((grab.pointer_start.y - f64::from(origin.y) + top)
                / (f64::from(size.h) + top + bottom).max(1.0))
            .clamp(0.0, 1.0),
        )
    });
    if !grab.updated {
        return false;
    }
    grab.updated = false;
    let (dx, dy) = (grab.delta.0.round() as i32, grab.delta.1.round() as i32);
    if constrained_resize {
        if dx == 0 && dy == 0 {
            return false;
        }
        comp.set_placement(grab.id, window, Placement::Floating);
        shell::set_maximized(window, false);
    }
    if grab.edges == 0 {
        let mut restore_size = None;
        if (dx != 0 || dy != 0) && comp.placement(grab.id).constrained() {
            let (restored, anchor, keep_titlebar) =
                if let Some(saved) = comp.float_geometry(grab.id) {
                    (saved.size, (fx, fy), true)
                } else {
                    let Some((_, area)) = target(comp, space, grab.id, window) else {
                        return false;
                    };
                    (
                        decor::window::content_area(window, default_float(area)).size,
                        (0.5, 0.5),
                        false,
                    )
                };
            restore_size = Some(restored);
            let restored = clamp_floating_size(window, restored);
            let (w, h) = (restored.w.max(1), restored.h.max(1));
            let restored = Size::from((w, h));
            let pointer = grab.pointer_start + Point::from(grab.delta);
            // Content origins include the chrome inset. Fractions refer to the frame.
            let anchor_y = anchor.1 * (f64::from(h) + top + bottom);
            let anchor_y =
                if keep_titlebar && top > 0.0 && grab.pointer_start.y < f64::from(origin.y) {
                    anchor_y.min((top - 1.0).max(0.0))
                } else {
                    anchor_y
                };
            let location = Point::from((
                (pointer.x - anchor.0 * (f64::from(w) + left + right) + left).round() as i32,
                (pointer.y - anchor_y + top).round() as i32,
            ));
            comp.set_placement(grab.id, window, Placement::Floating);
            shell::stage(window, restored, false);
            shell::set_maximized(window, false);
            shell::send(window);
            slot::set_expected_size(window, restored);
            origin = location - Point::from((dx, dy));
            size = restored;
            grab.start = Some((origin, restored));
        }
        let proposed = Rectangle::new(origin + Point::from((dx, dy)), size);
        let mut snapped = super::snap::move_rect(comp, space, window, grab.id, proposed, tile_zone);
        if let Some(previous) = restore_size {
            keep_grown_titlebar_usable(comp, space, window, &mut snapped, previous);
        }
        space.map_element(window.clone(), snapped.loc, false);
    } else {
        let (top, bottom, left, right) = (
            grab.edges & 1 != 0,
            grab.edges & 2 != 0,
            grab.edges & 4 != 0,
            grab.edges & 8 != 0,
        );
        let wanted = (
            size.w
                + if right {
                    dx
                } else if left {
                    -dx
                } else {
                    0
                },
            size.h
                + if bottom {
                    dy
                } else if top {
                    -dy
                } else {
                    0
                },
        );
        let hints = size_hints(window);
        let (w, h) = clamp_size(wanted, hints);
        let location = Point::from((
            if left {
                origin.x + size.w - w
            } else {
                origin.x
            },
            if top { origin.y + size.h - h } else { origin.y },
        ));
        let proposed = Rectangle::new(location, (w, h).into());
        let snapped =
            super::snap::resize_rect(comp, space, window, grab.id, proposed, grab.edges, hints);
        let (location, size) = (snapped.loc, snapped.size);
        shell::stage(window, size, true);
        if !grab.ended {
            shell::send(window);
        }
        slot::set_expected_size(window, size);
        space.map_element(window.clone(), location, false);
        grab.last_size = Some(size);
    }
    true
}

fn apply(
    space: &mut Space<Window>,
    window: &Window,
    area: Rectangle<i32, Logical>,
    maximized: bool,
) {
    shell::stage(window, area.size, false);
    shell::set_maximized(window, maximized);
    shell::send(window);
    slot::set_expected_size(window, area.size);
    space.map_element(window.clone(), area.loc, false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::output::{Mode, PhysicalProperties, Subpixel};

    fn two_outputs() -> Space<Window> {
        let mut space = Space::default();
        for index in [1, 0] {
            let output = Output::new(
                format!("headless-{index}"),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "Example".into(),
                    model: "Virtual".into(),
                    serial_number: index.to_string(),
                },
            );
            output.change_current_state(
                Some(Mode {
                    size: (100, 100).into(),
                    refresh: 60_000,
                }),
                None,
                None,
                None,
            );
            space.map_output(&output, (index * 100, 0));
        }
        space
    }

    #[test]
    fn output_uses_largest_overlap_then_name() {
        let space = two_outputs();
        for (x, expected) in [
            (10, "headless-0"),
            (110, "headless-1"),
            (90, "headless-1"),
            (80, "headless-0"),
        ] {
            let bbox = Rectangle::new((x, 10).into(), (40, 40).into());
            assert_eq!(stable_output(&space, bbox).unwrap().name(), expected);
        }
    }

    #[test]
    fn output_uses_nearest_rectangle_when_there_is_no_overlap() {
        let space = two_outputs();
        for (x, expected) in [(10, "headless-0"), (130, "headless-1"), (80, "headless-0")] {
            let bbox = Rectangle::new((x, 125).into(), (40, 40).into());
            assert_eq!(stable_output(&space, bbox).unwrap().name(), expected);
        }
    }

    fn area(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    /// No chrome: the title bar is the window's top row.
    const CSD: (i32, i32, i32) = (0, 0, 0);
    /// 30 of title bar above the content, a border of 1 each side.
    const TITLED: (i32, i32, i32) = (1, 30, 1);

    /// The rule's answer as plain coordinates.
    fn within(
        extents: (i32, i32, i32),
        area: Rectangle<i32, Logical>,
        old: Rectangle<i32, Logical>,
        new: Rectangle<i32, Logical>,
    ) -> (i32, i32) {
        let to = titlebar_within(extents, area, old, new);
        (to.x, to.y)
    }

    #[test]
    fn a_title_bar_inside_the_old_area_moves_into_the_new_one() {
        let pinned = area(0, 0, 1000, 1000);
        let docked = area(0, 40, 1000, 960);
        let near = area(300, 4, 700, 420);
        let low = area(300, 500, 700, 420);
        assert_eq!(within(CSD, near, pinned, docked), (300, 40));
        // Only the axis the bar covers: a window well below it stays.
        assert_eq!(within(CSD, low, pinned, docked), (300, 500));
        // Nothing changed: nothing moves.
        assert_eq!(within(CSD, near, pinned, pinned), (300, 4));
    }

    #[test]
    fn an_intentional_overhang_stays_on_its_own_axis() {
        let pinned = area(0, 0, 1000, 1000);
        let docked = area(0, 40, 1000, 960);
        let left_bar = area(40, 0, 960, 1000);
        let over_left = area(-80, 4, 340, 200);
        let over_top = area(100, -8, 340, 200);
        let clear = area(4, 100, 340, 200);
        // Over the left edge on purpose: x stays, y clears the bar.
        assert_eq!(within(CSD, over_left, pinned, docked), (-80, 40));
        // Over the top edge on purpose: y stays.
        assert_eq!(within(CSD, over_top, pinned, docked), (100, -8));
        // A left bar instead: that window keeps y, and x clears the bar.
        assert_eq!(within(CSD, over_top, pinned, left_bar), (100, -8));
        assert_eq!(within(CSD, clear, pinned, left_bar), (40, 100));
    }

    #[test]
    fn an_overhang_the_bar_hides_entirely_is_given_up() {
        let pinned = area(0, 0, 1000, 1000);
        let bar20 = area(0, 20, 1000, 980);
        let bar40 = area(0, 40, 1000, 960);
        // 30 of title bar; the frame hangs 8 over the top, and 22 show.
        let over = area(300, 22, 600, 420);
        let edge = area(300, -8, 600, 420);
        let below = area(-80, 100, 600, 420);
        // A 20 bar leaves 2 showing: the overhang stays.
        assert_eq!(within(TITLED, over, pinned, bar20), (300, 22));
        // A 40 bar hides the last of it: the window moves until all shows.
        assert_eq!(within(TITLED, over, pinned, bar40), (300, 70));
        // The top row of a window without chrome, 8 over the edge, never
        // showed: not the bar's doing, so it stays.
        assert_eq!(within(CSD, edge, pinned, bar40), (300, -8));
        // Over the left edge, the title bar below the bar: x stays.
        assert_eq!(within(TITLED, below, pinned, bar40), (-80, 100));
    }

    #[test]
    fn a_title_bar_with_chrome_is_measured_above_the_content() {
        let pinned = area(0, 0, 1000, 1000);
        let docked = area(0, 40, 1000, 960);
        let near = area(300, 34, 600, 420);
        let over = area(300, 4, 600, 420);
        let edge = area(300, 0, 600, 420);
        // 30 of title bar above the content: the content lands 70 down.
        assert_eq!(within(TITLED, near, pinned, docked), (300, 70));
        // The content at y=4 keeps 4 of its title bar on screen while the
        // bar is pinned; a 40 bar hides that too, so the window moves.
        assert_eq!(within(TITLED, over, pinned, docked), (300, 70));
        // The content at the top edge has its title bar whole off screen,
        // never shown: not the bar's doing, so the window stays.
        assert_eq!(within(TITLED, edge, pinned, docked), (300, 0));
        // The chrome is outside the content, so the content origin is inset.
        let to = titlebar_place(TITLED, over, pinned);
        assert_eq!((to.x, to.y), (300, 30));
        // A window wider than the area opens at the area's edge.
        let wide = area(300, 4, 2000, 420);
        let to = titlebar_place(CSD, wide, docked);
        assert_eq!((to.x, to.y), (0, 40));
    }
}
