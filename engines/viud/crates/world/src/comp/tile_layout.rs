// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::collections::{BTreeMap, HashMap};

use comp_model::observation::ObservationRecord;
use comp_model::reply::ControlReply;
use comp_model::snapshot::output_key;
use comp_model::tiling::{SPLIT_FORMS, SplitRule, SplitSide, SplitSpec};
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
        // An occupied slot can still be waiting for its first buffer.
        SplitRule::Client { slot } => (
            slot.horizontal(),
            slot.trailing(),
            f64::from(axes(slot, size).0) / 2.0,
        ),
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

// Match TileSlot::rectangle_at, including the trailing half of odd gaps.
fn gap_share(gap: i32, size: Size<i32, Logical>, trailing: bool) -> i32 {
    let gap = gap.clamp(0, size.w.max(size.h).max(0));
    if trailing { gap - gap / 2 } else { gap / 2 }
}

/// The last admitted split, including the half split before a first buffer.
/// While held, the windows keep their existing positions and decided sizes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ClientLayout {
    fit: Option<ClientFit>,
    // A buffer made for the whole screen or a fill, not for the tile.
    whole_area_buffer: Option<(SurfaceId, Size<i32, Logical>)>,
    size: Size<i32, Logical>,
    held: bool,
}

impl ClientLayout {
    fn pending(size: Size<i32, Logical>) -> Self {
        Self {
            fit: None,
            whole_area_buffer: None,
            size,
            held: false,
        }
    }
}

// Follow new sizes immediately, up to two changes for one shape. A commit of
// the size last decided is free, but gives nothing back: a client can repeat a
// frame at that size, then ask for the other one again without end. A third
// change pins the fit until the client's shape, the area, gap, rule, source or
// minimums change.
const MAX_FIT_CHANGES: u8 = 2;

/// Whether the ratio moved by more than 1/32, such as a rotated phone or
/// another video. The seam follows the ratio, so a client that only rounds or
/// overshoots its size stays below this and cannot rearm its budget. In a tiny
/// window one pixel is more than 1/32, so two pixels are never a new shape.
fn reshaped(from: Size<i32, Logical>, to: Size<i32, Logical>) -> bool {
    let before = i64::from(from.w) * i64::from(to.h);
    let after = i64::from(to.w) * i64::from(from.h);
    (before - after).abs() > before.min(after) / 32
        && ((from.w - to.w).abs() > 2 || (from.h - to.h).abs() > 2)
}

/// The first buffer supplies a ratio. Once the client answers the resulting
/// configure, keep its exact content size until the work area changes.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ClientFit {
    id: SurfaceId,
    available: Size<i32, Logical>,
    inset: i32,
    committed: Size<i32, Logical>,
    changes: u8,
    // None keeps the ordinary half split while the client cannot fit.
    extent: Option<i32>,
    exact: bool,
}

fn axes(side: SplitSide, size: Size<i32, Logical>) -> (i32, i32) {
    if side.horizontal() {
        (size.w, size.h)
    } else {
        (size.h, size.w)
    }
}

fn client_window<'a>(
    comp: &'a CompState,
    output: &str,
    index: u32,
    side: SplitSide,
) -> Option<(SurfaceId, &'a Window)> {
    let tile = match side {
        SplitSide::Left => TileSlot::Left,
        SplitSide::Right => TileSlot::Right,
        SplitSide::Top => TileSlot::Top,
        SplitSide::Bottom => TileSlot::Bottom,
    };
    // Expected placement precedes the first buffer. Prefer a mapped,
    // unminimised occupant and break stacked ties independently of focus.
    comp.placements
        .iter()
        .filter_map(|(&id, (placement, window))| {
            let Placement::Tiled { slot, output: name } = placement else {
                return None;
            };
            (*slot == tile && name == output && workspace(comp, id) == index)
                .then_some((id, window))
        })
        .min_by_key(|(id, _)| {
            let visible = comp
                .registry
                .get(*id)
                .is_some_and(|r| r.mapped() && !r.minimized());
            (!visible, id.0)
        })
}

fn client_fit(
    comp: &CompState,
    side: SplitSide,
    area: Rectangle<i32, Logical>,
    (id, window): (SurfaceId, &Window),
    layout: ClientLayout,
) -> Option<ClientFit> {
    let previous = layout.fit.filter(|fit| fit.id == id);
    let current = window.geometry().size;
    if geometry::fullscreen_owns(window) {
        return previous;
    }
    if comp.commits(id) == 0 && window.toplevel().is_some() {
        return None;
    }
    let available = decor::window::content_area(window, area).size;
    let inset = axes(side, area.size)
        .0
        .saturating_sub(axes(side, available).0)
        .saturating_add(gap_share(gap(comp, window), area.size, side.trailing()));
    let same_area = previous.filter(|fit| fit.available == available && fit.inset == inset);
    // The client may still show the buffer it made for the whole screen or a
    // fill. Use the saved tiled dimensions until it commits a different size.
    let reusing_buffer = layout.whole_area_buffer == Some((id, current));
    let committed = if reusing_buffer {
        previous?.committed
    } else {
        current
    };
    if committed.w <= 0 || committed.h <= 0 {
        return None;
    }
    let (along, across) = axes(side, committed);
    let cross = axes(side, available).1;
    let mut changes = same_area.map_or(0, |fit| fit.changes);
    if let Some(fit) = same_area {
        if reshaped(fit.committed, committed) {
            changes = 0;
        } else if changes > MAX_FIT_CHANGES {
            return Some(fit);
        } else if fit.committed != committed && slot::decided_size(window) != Some(committed) {
            changes += 1;
            if changes > MAX_FIT_CHANGES {
                return Some(ClientFit { changes, ..fit });
            }
        }
    }
    let exact_extent = same_area.and_then(|fit| {
        let px = fit.extent?;
        let exact = if fit.committed == committed {
            fit.exact
        } else {
            !reshaped(fit.committed, committed)
                && along <= px.saturating_sub(inset).saturating_add(1)
                && across <= cross
        };
        // A client can ceil to the next pixel. Keep the requested seam for
        // that reply, while still giving an undershoot back to its neighbour.
        exact.then_some(px.min(along.saturating_add(inset)))
    });
    let extent = if cross <= 0 || axes(side, area.size).1 <= 0 {
        None
    } else if exact_extent.is_some() {
        exact_extent
    } else {
        // Integer ceiling avoids adding a pixel to an already exact ratio.
        let scaled = i64::from(along) * i64::from(cross) + i64::from(across - 1);
        let content = i32::try_from(scaled / i64::from(across)).unwrap_or(i32::MAX);
        Some(content.saturating_add(inset))
    };
    Some(ClientFit {
        id,
        available,
        inset,
        committed,
        changes,
        extent,
        exact: extent.is_some() && exact_extent.is_some(),
    })
}

fn resolved(rule: SplitRule, fit: Option<ClientFit>) -> SplitRule {
    match (rule, fit.and_then(|fit| fit.extent)) {
        (SplitRule::Client { slot }, Some(px)) => SplitRule::Pixels { slot, px },
        _ => rule,
    }
}

/// Every participant can change its minimum. Only the named side's
/// committed size drives the seam, even if the fill client rounds too.
pub(super) struct TileInput {
    workspace: u32,
    minimum: (i32, i32),
    source_size: Option<Size<i32, Logical>>,
}

/// Buffer events follow Window::on_commit. A repaint at the same size is
/// always quiet.
pub(super) fn on_buffer(comp: &mut CompState, id: SurfaceId) {
    let Some((Placement::Tiled { output, .. }, window)) = comp.placements.get(&id) else {
        return;
    };
    let input = comp.tile_inputs.get(&id);
    let source_size = input.and_then(|input| input.source_size);
    let current = source_size.map(|_| window.geometry().size);
    let source_changed = source_size != current;
    let minimum_changed =
        input.is_some_and(|input| input.minimum != geometry::size_hints(window).0);
    if (input.is_none() || source_changed) && geometry::fullscreen_owns(window) {
        let key = (output.clone(), workspace(comp, id));
        if let Some(spec) = comp.tile_specs.get(&key)
            && let SplitRule::Client { slot } = spec.rule
            && client_window(comp, &key.0, key.1, slot).is_some_and(|(source, _)| source == id)
        {
            let size = comp
                .usable
                .get(output)
                .map_or_else(Size::default, |area| area.size);
            comp.tile_clients
                .entry(key)
                .or_insert_with(|| ClientLayout::pending(size))
                .whole_area_buffer = Some((id, window.geometry().size));
            comp.tile_client_revision = None;
        }
    }
    if minimum_changed
        && let Some(fit) = comp
            .tile_clients
            .get_mut(&(output.clone(), workspace(comp, id)))
            .and_then(|layout| layout.fit.as_mut())
    {
        fit.changes = 0;
    }
    if source_changed || minimum_changed {
        comp.tile_client_revision = None;
    }
}

pub(super) fn reset_fit_budgets(comp: &mut CompState) {
    for layout in comp.tile_clients.values_mut() {
        if let Some(fit) = layout.fit.as_mut() {
            fit.changes = 0;
        }
    }
}

pub(super) fn refresh_clients(comp: &mut CompState, space: &Space<Window>, usable_changed: bool) {
    // Content covers close, minimise, workspace moves and placement changes.
    // Buffer sizes and usable geometry can also change independently.
    let revision = Some((comp.content, comp.tile_gap));
    if !usable_changed && comp.tile_client_revision == revision {
        return;
    }
    comp.tile_client_revision = revision;
    comp.tile_inputs.clear();
    for (key, spec) in &comp.tile_specs {
        let SplitRule::Client { slot } = spec.rule else {
            continue;
        };
        let Some(&area) = comp.usable.get(&key.0) else {
            continue;
        };
        let saved = comp.tile_clients.get(key).copied();
        let mut old = saved.unwrap_or_else(|| ClientLayout::pending(area.size));
        if old.size.w == 0 || old.size.h == 0 {
            old.size = area.size;
        }
        let source = client_window(comp, &key.0, key.1, slot);
        old.whole_area_buffer = old.whole_area_buffer.filter(|&(id, size)| {
            source.is_some_and(|(owner, window)| owner == id && window.geometry().size == size)
        });
        // A client can round its answer to a fill, but an answer of another
        // shape is its own.
        let answers_fill = |id, window: &Window| {
            let whole = decor::window::content_area(window, area).size;
            spec.fill
                && slot::decided_size(window) == Some(whole)
                && !reshaped(whole, window.geometry().size)
                && can_fill(comp, space, id, &key.0, key.1, None)
        };
        if let Some((id, window)) = source
            && (geometry::fullscreen_committed(window) || answers_fill(id, window))
        {
            old.whole_area_buffer = Some((id, window.geometry().size));
        }
        if usable_changed && let Some(fit) = old.fit.as_mut() {
            fit.changes = 0;
        }
        let mut fit = source.and_then(|source| client_fit(comp, slot, area, source, old));
        if let Some(candidate) = &mut fit {
            let requested = candidate.extent;
            candidate.extent = bounded_extent(comp, space, key, area, *spec, slot, requested);
            candidate.exact &= candidate.extent.is_some() && candidate.extent == requested;
        }
        // A missing extent resolves to the half split. It must pass the
        // same checks before replacing any previously accepted geometry.
        let rule = resolved(spec.rule, fit);
        let next = if validate_split(comp, space, key, area, spec.fill, rule).is_ok() {
            if fit.is_some_and(|fit| fit.extent.is_none())
                && old.fit.is_some_and(|fit| fit.extent.is_some())
            {
                warn!("client tile cannot fit on {key:?}, using the fill split");
            }
            ClientLayout {
                fit,
                size: area.size,
                held: false,
                ..old
            }
        } else {
            if !old.held {
                warn!("tile minimums cannot fit on {key:?}, keeping the last valid layout");
            }
            ClientLayout { held: true, ..old }
        };
        let owner = source.map(|(id, _)| id);
        for (&id, (placement, window)) in &comp.placements {
            if matches!(placement, Placement::Tiled { output, .. } if output == &key.0)
                && workspace(comp, id) == key.1
            {
                comp.tile_inputs.insert(
                    id,
                    TileInput {
                        workspace: key.1,
                        minimum: geometry::size_hints(window).0,
                        source_size: (owner == Some(id)).then(|| window.geometry().size),
                    },
                );
            }
        }
        if saved != Some(next) {
            comp.tile_clients.insert(key.clone(), next);
        }
    }
}

pub(super) fn split(
    rule: SplitRule,
    layout: Option<ClientLayout>,
    size: Size<i32, Logical>,
) -> (f64, f64) {
    let size = layout
        .filter(|state| state.held)
        .map_or(size, |state| state.size);
    let (x, y) = boundaries(resolved(rule, layout.and_then(|state| state.fit)), size);
    (
        f64::from(x) / f64::from(size.w.max(1)),
        f64::from(y) / f64::from(size.h.max(1)),
    )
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
    (output, tile): (String, TileSlot),
    area: Rectangle<i32, Logical>,
    occupancy: Option<&FillOccupancy>,
) -> Option<Rectangle<i32, Logical>> {
    let index = workspace(comp, id);
    let key = (output, index);
    let spec = comp.tile_specs.get(&key).copied().unwrap_or_default();
    let layout = comp.tile_clients.get(&key);
    if layout.is_some_and(|state| state.held) {
        // Leave the actual rectangles alone, before clamp_size could
        // enlarge one side independently of the shared seam.
        return None;
    }
    if spec.fill && can_fill(comp, space, id, &key.0, index, occupancy) {
        return Some(area);
    }
    let fit = layout.and_then(|state| state.fit);
    let boundary = boundaries(resolved(spec.rule, fit), area.size);
    let mut rect = tile.rectangle_at(area, boundary, gap(comp, window));
    if let SplitRule::Client { slot } = spec.rule
        && let Some(fit) = fit
        && fit.id == id
        && fit.exact
    {
        // Keep the leading cross-axis origin. The frame and hit target end
        // with the content, leaving any spare height below the window.
        let content = decor::window::content_area(window, rect);
        if slot.horizontal() {
            rect.size.h -= (content.size.h - fit.committed.h).max(0);
        } else {
            rect.size.w -= (content.size.w - fit.committed.w).max(0);
        }
    }
    Some(rect)
}

/// Compare content with content. The seam inset was removed by rectangle_at
/// and placement_area_with_occupancy has already removed the frame.
pub(super) fn accepted(
    comp: &CompState,
    id: SurfaceId,
    window: &Window,
    content: Size<i32, Logical>,
) -> bool {
    let Some((Placement::Tiled { output, .. }, _)) = comp.placements.get(&id) else {
        return false;
    };
    let key = (output.clone(), workspace(comp, id));
    let Some(SplitRule::Client { slot }) = comp.tile_specs.get(&key).map(|spec| spec.rule) else {
        return false;
    };
    let actual = window.geometry().size;
    let (along, across) = axes(slot, actual);
    let (requested, cross) = axes(slot, content);
    comp.tile_clients
        .get(&key)
        .and_then(|layout| layout.fit)
        .is_some_and(|fit| {
            fit.id == id
                && fit.exact
                && fit.committed == actual
                && across == cross
                && (requested..=requested.saturating_add(1)).contains(&along)
        })
}

pub(super) fn holds_placement(comp: &CompState, id: SurfaceId, placement: &Placement) -> bool {
    let Placement::Tiled { output, .. } = placement else {
        return false;
    };
    comp.tile_clients
        .get(&(output.clone(), workspace(comp, id)))
        .is_some_and(|layout| layout.held)
}

pub(super) fn held_workspace_arrival(comp: &CompState, id: SurfaceId) -> bool {
    comp.tile_inputs
        .get(&id)
        .is_none_or(|input| input.workspace != workspace(comp, id))
        && holds_placement(comp, id, &comp.placement(id))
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
        comp.tile_client_revision = None;
        comp.tile_clients.remove(&(output.clone(), index));
        comp.tile_specs.remove(&(output, index));
        return Ok(());
    }
    // Even a retry needs an occupant. Reflow picks up a replacement at the
    // next refresh, which the split command runs before returning tiles.get.
    let source = if let SplitRule::Client { slot } = spec.rule {
        let Some(source) = client_window(comp, &output, index, slot) else {
            return Err(ControlReply::refused(
                "empty_slot",
                json!({"slot":slot, "hint":"Tile a window in this slot with comp.window.place_as before using aspect: client."}),
            ));
        };
        Some((slot, source))
    } else {
        None
    };
    // A retry leaves the stored rule and its geometry unchanged. Reflow
    // already fits that rule to the current area and client size hints.
    let current = comp.tile_spec(&output, index);
    if current == spec {
        return Ok(());
    }
    let key = (output.clone(), index);
    let mut layout = ClientLayout::pending(area.size);
    if let Some((slot, window)) = source {
        if let Some(old) = comp.tile_clients.get(&key) {
            layout.whole_area_buffer = old.whole_area_buffer;
            layout.fit = old.fit.filter(|_| current.rule == spec.rule);
            if let Some(fit) = layout.fit.as_mut() {
                fit.changes = 0;
            }
        }
        layout.fit = client_fit(comp, slot, area, window, layout);
    }
    let fit = layout.fit;
    validate_split(comp, space, &key, area, spec.fill, resolved(spec.rule, fit))?;
    comp.tile_client_revision = None;
    if matches!(spec.rule, SplitRule::Client { .. }) {
        if fit.is_some_and(|fit| fit.extent.is_none()) {
            warn!("client tile cannot fit on {key:?}, using the fill split");
        }
        comp.tile_clients.insert(key.clone(), layout);
    } else {
        comp.tile_clients.remove(&key);
    }
    comp.tile_specs.insert(key, spec);
    Ok(())
}

/// Reserve the minimum content, frame and gap of every participant on
/// the split axis. A quarter constrains the same seam as its whole side.
fn bounded_extent(
    comp: &CompState,
    space: &Space<Window>,
    key: &(String, u32),
    area: Rectangle<i32, Logical>,
    spec: SplitSpec,
    side: SplitSide,
    requested: Option<i32>,
) -> Option<i32> {
    use TileSlot::*;

    let px = requested?;
    let whole = axes(side, area.size).0;
    let mut lower = 1;
    let mut upper = whole.saturating_sub(1);
    for (&id, (placement, window)) in &comp.placements {
        let Placement::Tiled { slot, output } = placement else {
            continue;
        };
        let trailing = match (side.horizontal(), slot) {
            (true, Left | TopLeft | BottomLeft) | (false, Top | TopLeft | TopRight) => false,
            (true, Right | TopRight | BottomRight) | (false, Bottom | BottomLeft | BottomRight) => {
                true
            }
            // A full-span slot's size is independent of this seam.
            _ => continue,
        };
        if output != &key.0
            || workspace(comp, id) != key.1
            || !comp.registry.get(id).is_some_and(|r| r.mapped())
            || (spec.fill && can_fill(comp, space, id, output, key.1, None))
        {
            continue;
        }
        let content = decor::window::content_area(window, area).size;
        let room =
            axes(side, content)
                .0
                .saturating_sub(gap_share(gap(comp, window), area.size, trailing));
        let minimum = axes(side, geometry::size_hints(window).0.into()).0.max(1);
        let spare = room.saturating_sub(minimum);
        if trailing == side.trailing() {
            lower = lower.max(whole.saturating_sub(spare));
        } else {
            upper = upper.min(spare);
        }
    }
    (lower <= upper).then(|| px.clamp(lower, upper))
}

fn validate_split(
    comp: &CompState,
    space: &Space<Window>,
    (output, index): &(String, u32),
    area: Rectangle<i32, Logical>,
    fill: bool,
    rule: SplitRule,
) -> Result<(), ControlReply> {
    let (horizontal, _, extent) = demand(rule, area.size);
    let whole = if horizontal { area.size.w } else { area.size.h };
    if extent.ceil() < 1.0 || extent.ceil() >= f64::from(whole) {
        return Err(ControlReply::refused(
            "split_out_of_range",
            json!({"hint": SPLIT_FORMS}),
        ));
    }
    let seam = boundaries(rule, area.size);
    for (&id, (placement, window)) in &comp.placements {
        let Placement::Tiled { slot, output: name } = placement else {
            continue;
        };
        if name != output
            || workspace(comp, id) != *index
            || !comp.registry.get(id).is_some_and(|r| r.mapped())
        {
            continue;
        }
        let outer = if fill && can_fill(comp, space, id, output, *index, None) {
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
    fn rounding_is_no_new_shape_at_any_size() {
        for (from, to, expected) in [
            ((31, 40), (32, 40), false),
            ((32, 16), (31, 15), false),
            ((62, 40), (64, 40), false),
            ((60, 40), (64, 40), true),
            ((30, 40), (30, 36), true),
            ((814, 1080), (818, 1080), false),
            ((450, 1000), (486, 1080), false),
            ((30, 40), (40, 30), true),
            ((300, 400), (400, 300), true),
            ((1600, 400), (1600, 600), true),
            ((1440, 1080), (1920, 1080), true),
        ] {
            assert_eq!(
                reshaped(from.into(), to.into()),
                expected,
                "{from:?} {to:?}"
            );
            assert_eq!(
                reshaped(to.into(), from.into()),
                expected,
                "{to:?} {from:?}"
            );
        }
    }

    #[test]
    fn pending_client_gets_the_odd_pixel_on_its_own_axis() {
        for (slot, expected) in [
            (SplitSide::Left, (51, 40)),
            (SplitSide::Right, (50, 40)),
            (SplitSide::Top, (51, 40)),
            (SplitSide::Bottom, (51, 39)),
        ] {
            let rule = SplitRule::Client { slot };
            assert_eq!(boundaries(rule, (101, 79).into()), expected);
        }
    }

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
