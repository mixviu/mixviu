// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use std::collections::{BTreeMap, HashSet};

use dispatcher::state::{Dispatch, RedrawReason};
use dispatcher::wayland::grab::paired::PopupPointerGrab;
use dispatcher::wayland::{grab, layershell, sessionlock};
use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use smithay::desktop::{PopupKeyboardGrab, PopupUngrabStrategy, Window};
use smithay::output::{Output, Scale};
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size};
use uuid::Uuid;

use crate::state::{Loop, Orchestrator};
use crate::window::interface::record::window::LoopWindow;

pub const HINT: &str = "Use 100, 125, 150, 175, 200, 225, 250, 275 or 300 percent. Reset the key to use the startup scale.";

/// How much of a window's frame must show for a person to take hold of it.
const REACH: (i32, i32) = (64, 32);

pub struct OutputScales {
    pub startup: Scale,
    pub requested: BTreeMap<String, u32>,
    /// Refused values already queued, so each is reported once.
    reported: BTreeMap<String, u32>,
    refused: Vec<(String, u32)>,
    /// Floating windows an output change had to move, by window.
    rescued: BTreeMap<Uuid, Rescue>,
    /// Output rectangles seen before removal, including changes while dark.
    before_hotplug: Option<Vec<OutputArea>>,
    /// The human pointer still holds a position from the old scale.
    pub pointer_pending: bool,
}

type OutputArea = (String, Rectangle<i32, Logical>);

/// Both places are relative to their respective outputs. Zoom keeps the
/// destination on the same output, hotplug can put it on another.
struct Rescue {
    output: String,
    from: Point<i32, Logical>,
    destination: String,
    to: Point<i32, Logical>,
}

impl Default for OutputScales {
    fn default() -> Self {
        Self {
            startup: Scale::Integer(1),
            requested: BTreeMap::new(),
            reported: BTreeMap::new(),
            refused: Vec::new(),
            rescued: BTreeMap::new(),
            before_hotplug: None,
            pointer_pending: false,
        }
    }
}

struct StartScale(Scale);

fn configured_scale(percent: u32) -> Option<Scale> {
    ((100..=300).contains(&percent) && percent.is_multiple_of(25))
        .then(|| Scale::Fractional(f64::from(percent) / 100.0))
}

impl OutputScales {
    /// Use the physical connector when KMS is presenting through a reused
    /// offscreen output. Otherwise the Wayland output name is the connector.
    pub fn connector(output: &Output) -> String {
        output
            .user_data()
            .get::<ScaleConnector>()
            .map(|identity| identity.0.clone())
            .unwrap_or_else(|| output.name())
    }

    fn scale_change(&self, output: &Output) -> Result<Option<Scale>, u32> {
        let current = output.current_scale();
        let data = output.user_data();
        data.insert_if_missing(|| StartScale(current));
        let desired = match self.requested.get(&Self::connector(output)) {
            Some(&percent) => configured_scale(percent).ok_or(percent)?,
            None => data.get::<StartScale>().expect("startup scale").0,
        };
        if desired.fractional_scale() == current.fractional_scale()
            && desired.integer_scale() == current.integer_scale()
        {
            return Ok(None);
        }
        Ok(Some(desired))
    }

    pub fn apply(&self, output: &Output) -> Result<bool, u32> {
        let Some(desired) = self.scale_change(output)? else {
            return Ok(false);
        };
        output.change_current_state(None, None, Some(desired), None);
        layershell::dispatch::wire::output_scale_changed(output);
        Ok(true)
    }

    /// [`Self::apply`], with a refusal queued the first time its value meets
    /// this connector. An output can appear long after the setting was saved.
    pub fn apply_or_report(&mut self, output: &Output) -> bool {
        match self.apply(output) {
            Ok(changed) => changed,
            Err(percent) => {
                let connector = Self::connector(output);
                if self.reported.insert(connector.clone(), percent) != Some(percent) {
                    self.refused.push((connector, percent));
                }
                false
            }
        }
    }

    /// The refusals queued since the last call.
    pub fn take_refused(&mut self) -> Vec<(String, u32)> {
        std::mem::take(&mut self.refused)
    }

    fn request(&mut self, requested: BTreeMap<String, u32>) {
        self.reported
            .retain(|connector, percent| requested.get(connector) == Some(percent));
        self.requested = requested;
    }

    /// A destroyed window's place is no longer kept.
    pub fn forget(&mut self, window: Uuid) {
        self.rescued.remove(&window);
    }

    /// Whether an output change moved this window and keeps its first place.
    pub fn remembers(&self, window: Uuid) -> bool {
        self.rescued.contains_key(&window)
    }

    /// A move cancels the trip home. The same check covers a window pushed
    /// inwards on its own output when that output grows again.
    fn returning(
        &mut self,
        window: &Window,
        at: Point<i32, Logical>,
        before: &[OutputArea],
    ) -> Option<&Rescue> {
        let id = window.uuid()?;
        let rescue = self.rescued.get(&id)?;
        let (_, area) = before
            .iter()
            .find(|(name, _)| *name == rescue.destination)?;
        if shift(area.loc, rescue.to, Point::default()) != at {
            self.forget(id);
            return None;
        }
        self.rescued.get(&id)
    }
}

pub struct ScaleConnector(pub String);

/// An output's size in physical pixels after rotation.
pub fn physical_size(output: &Output) -> Option<(f64, f64)> {
    let mode = output.current_mode()?;
    let size = output.current_transform().transform_size(mode.size);
    Some((f64::from(size.w), f64::from(size.h)))
}

/// One window before the change: its world, its output and that output's
/// position, and its own location, all in Space coordinates.
struct Placed {
    world: Uuid,
    window: Window,
    output: Output,
    origin: Point<i32, Logical>,
    location: Point<i32, Logical>,
}

/// Apply one admitted settings snapshot on the compositor thread. Returns
/// whether an output resized, and the newly refused settings.
pub fn apply(lp: &mut Loop, requested: BTreeMap<String, u32>) -> (bool, Vec<(String, u32)>) {
    let outputs = mapped_outputs(&mut lp.inner);
    let scales = &mut lp.inner.output_scales;
    scales.request(requested);
    // Zoom carries windows even while dark. Settle pending removals first,
    // while the saved layout and the windows still use the same coordinates.
    if scales.before_hotplug.is_some()
        && outputs
            .iter()
            .any(|(output, _)| matches!(scales.scale_change(output), Ok(Some(_))))
    {
        settle_hotplug(lp, &outputs);
    }
    let windows = placed_windows(lp);
    let agent = lp.inner.comp.injection.agent_pointer.and_then(|(x, y)| {
        // The far edges count: a clamped pointer may rest exactly on them.
        outputs.iter().find_map(|(output, geometry)| {
            let (local_x, local_y) = (x - f64::from(geometry.loc.x), y - f64::from(geometry.loc.y));
            ((0.0..=f64::from(geometry.size.w)).contains(&local_x)
                && (0.0..=f64::from(geometry.size.h)).contains(&local_y))
            .then(|| (output.clone(), local_x, local_y))
        })
    });
    let mut changed = false;
    for (output, _) in &outputs {
        if lp.inner.output_scales.apply_or_report(output) {
            sessionlock::output_scale_changed(&lp.state, output);
            changed = true;
        }
    }
    if changed {
        // A move or resize ends where the window stands: its travel is
        // counted in the old coordinates.
        if let Some(grab) = lp.inner.comp.interactive {
            super::geometry::finish_interactive(&mut lp.inner.comp, grab.id);
        }
        grab::interactive::finish(&mut lp.state, crate::seat::event_time_ms());
        // Popups were placed against the old bounds. Their clients open new ones.
        super::session_lock::dismiss_popups(lp);
        end_popup_grabs(lp);
        relocate_outputs(lp, &outputs);
        settle_windows(lp, windows);
        if let Some((output, x, y)) = agent
            && let Some(geometry) = geometry_of(lp, &output)
        {
            let end = geometry.size.to_f64();
            lp.inner.comp.injection.agent_pointer = Some((
                f64::from(geometry.loc.x) + x.clamp(0.0, end.w.next_down().max(0.0)),
                f64::from(geometry.loc.y) + y.clamp(0.0, end.h.next_down().max(0.0)),
            ));
        }
        crate::camera::pin::pin(&mut lp.inner);
        let raw = lp.inner.pointer().motion;
        if let Some(size) = physical_size(lp.inner.current_output()) {
            let point =
                super::corners::clamp_to_last_output_pixel(Point::from((raw.x, raw.y)), size);
            super::corners::sample(lp, point, size, (0.0, 0.0));
            super::corners::sample_agent(lp);
        }
        lp.inner.output_scales.pointer_pending = true;
        lp.state.fractional.output_scale_changed = true;
        lp.state.force_redraw(RedrawReason::Output);
    }
    (changed, lp.inner.output_scales.take_refused())
}

/// The dismissed popups' grabs end now, as at lock entry, and not when each
/// client gets round to destroying its popup: until then a popup grab would
/// keep the pointer and keyboard on a client that no longer has a menu open.
/// A held button's own grab stays with the window it was pressed on.
fn end_popup_grabs(lp: &mut Loop) {
    let serial = SERIAL_COUNTER.next_serial();
    let time = crate::seat::event_time_ms();
    // Each seat with the popup stack it grabbed for.
    let seats = [
        (Some(lp.state.seat.seat.clone()), lp.state.popup_grab.take()),
        (
            lp.state.seat.agent.clone(),
            lp.state.agent_popup_grab.take(),
        ),
    ];
    for (seat, grab) in seats {
        // The menus are already dismissed, so this sends nothing more; what is
        // left is the window the menus were opened from.
        let root = grab.and_then(|mut grab| grab.ungrab(PopupUngrabStrategy::All));
        let Some(seat) = seat else { continue };
        if let Some(pointer) = seat.get_pointer()
            && pointer
                .with_grab(|_, grab| grab.is::<PopupPointerGrab<Dispatch>>())
                .unwrap_or(false)
        {
            // Its `unset` also ends the keyboard half and refocuses the root.
            pointer.unset_grab(&mut lp.state, serial, time);
        }
        // A keyboard grab the pointer did not take with it.
        if let Some(keyboard) = seat.get_keyboard()
            && keyboard
                .with_grab(|_, grab| grab.is::<PopupKeyboardGrab<Dispatch>>())
                .unwrap_or(false)
        {
            keyboard.unset_grab(&mut lp.state);
            lp.state.focus_keyboard_guarded(&keyboard, root, serial);
        }
    }
}

/// Every mapped output once, with its geometry. A world made since the last
/// hotplug can hold none, so no single world's Space is asked.
fn mapped_outputs(inner: &mut Orchestrator) -> Vec<(Output, Rectangle<i32, Logical>)> {
    let mut outputs: Vec<(Output, Rectangle<i32, Logical>)> = Vec::new();
    inner.for_each_space(|_, space| {
        for output in space.outputs() {
            if let Some(geometry) = space.output_geometry(output)
                && !outputs.iter().any(|(known, _)| known == output)
            {
                outputs.push((output.clone(), geometry));
            }
        }
    });
    outputs
}

fn geometry_of(lp: &mut Loop, output: &Output) -> Option<Rectangle<i32, Logical>> {
    let mut found = None;
    lp.inner.for_each_space(|_, space| {
        found = found.or_else(|| space.output_geometry(output));
    });
    found
}

/// Every window of every world: hidden, minimised and off-workspace windows
/// keep their place in the Space.
fn placed_windows(lp: &mut Loop) -> Vec<Placed> {
    let mut windows = Vec::new();
    lp.inner.for_each_space(|world, space| {
        for window in space.elements() {
            if let Some(location) = space.element_location(window)
                && let Some(output) = super::geometry::window_output(space, window)
                && let Some(geometry) = space.output_geometry(&output)
            {
                windows.push(Placed {
                    world,
                    window: window.clone(),
                    output,
                    origin: geometry.loc,
                    location,
                });
            }
        }
    });
    windows
}

/// Keep the outputs edge to edge: each moves by the width its neighbours to
/// the left gained or lost. The pointer's crossing layout is the saved
/// arrangement of the monitors, which no scale changes.
fn relocate_outputs(lp: &mut Loop, before: &[(Output, Rectangle<i32, Logical>)]) {
    for (output, old) in before {
        let shift: i32 = before
            .iter()
            .filter(|(other, geometry)| {
                other != output
                    && geometry.loc.x + geometry.size.w <= old.loc.x
                    && geometry.loc.y < old.loc.y + old.size.h
                    && old.loc.y < geometry.loc.y + geometry.size.h
            })
            .filter_map(|(other, geometry)| Some(other.logical_size()?.w - geometry.size.w))
            .sum();
        if shift == 0 {
            continue;
        }
        let location = old.loc + Point::from((shift, 0));
        output.change_current_state(None, None, None, Some(location));
        lp.inner.for_each_space(|_, space| {
            if space.output_geometry(output).is_some() {
                space.map_output(output, location);
            }
        });
    }
}

/// Native reconciliation removes outputs through `unmap_output_everywhere`
/// before mapping replacements. Keep the first layout for untouched windows
/// and include later rectangles for windows moved while the display was off.
pub(crate) fn before_hotplug(inner: &mut Orchestrator, removing: bool) {
    let scales = &inner.output_scales;
    if !removing && (scales.before_hotplug.is_some() || scales.rescued.is_empty()) {
        return;
    }
    let outputs = mapped_outputs(inner);
    let before = inner.output_scales.before_hotplug.get_or_insert_default();
    for (output, area) in outputs {
        let entry = (output.name(), area);
        if !before.contains(&entry) {
            before.push(entry);
        }
    }
}

fn floating(comp: &super::CompState, window: &Window) -> bool {
    !window
        .x11_surface()
        .is_some_and(|x| x.is_override_redirect())
        && !SurfaceHandle::of_window(window)
            .and_then(|handle| comp.registry.id_for_handle(&handle))
            .is_some_and(|id| comp.placement(id).constrained())
}

/// Run before constrained windows restore their own saved floats. While
/// dark, defer floating placement until display-on or a zoom relayout.
pub fn finish_hotplug(lp: &mut Loop) -> bool {
    if lp.inner.output_scales.before_hotplug.is_none()
        || *lp.inner.kernel.get(&drivers::lid::base::DISPLAY_OFF)
    {
        return false;
    }
    let outputs = mapped_outputs(&mut lp.inner);
    settle_hotplug(lp, &outputs)
}

fn settle_hotplug(lp: &mut Loop, outputs: &[(Output, Rectangle<i32, Logical>)]) -> bool {
    if outputs.is_empty() {
        return false;
    }
    let Some(before) = lp.inner.output_scales.before_hotplug.take() else {
        return false;
    };
    let outputs: BTreeMap<_, _> = outputs
        .iter()
        .map(|(output, area)| {
            let name = output.name();
            let reserved = lp
                .inner
                .comp
                .reserved
                .get(&name)
                .copied()
                .unwrap_or_default();
            let usable = super::geometry::usable_area(output, *area, reserved);
            (name, (*area, usable))
        })
        .collect();
    let mut moved = false;
    for placed in placed_windows(lp) {
        let window = placed.window;
        if !floating(&lp.inner.comp, &window) {
            continue;
        }
        let restore = window.fullscreen();
        if restore.is_some()
            && before.iter().any(|(name, old)| {
                old.loc == placed.location && outputs.get(name).is_none_or(|(area, _)| area != old)
            })
        {
            super::fullscreen::refit(lp, &window);
        }
        let (at, size) = match restore {
            Some(r) => (r.restore_loc, r.restore_size),
            None => (placed.location, window_size(&window)),
        };
        // A different monitor on the same connector counts as a return. Fit it anew.
        let returning = lp.inner.output_scales.returning(&window, at, &before);
        let (source, from, destination) = if let Some(r) = returning
            && let Some((name, _)) = outputs.get_key_value(&r.output)
        {
            (name, r.from, name)
        } else {
            // A growing survivor can cover the departed monitor's windows.
            // Leave a frame alone only if it was already within reach here.
            let in_reach = |area| fit(&window, Point::default(), at, size, area) == at;
            if outputs.iter().any(|(key, (area, usable))| {
                in_reach(*usable)
                    && before.iter().any(|(name, old)| {
                        name == key && old.loc == area.loc && (old == area || in_reach(*old))
                    })
            }) {
                continue;
            }
            let frame = Rectangle::new(at, size);
            // max_by_key takes the last tie. Prefer the original layout.
            let Some((name, old)) = before
                .iter()
                .rev()
                .filter_map(|(name, area)| Some((name, area, frame.intersection(*area)?.size)))
                .max_by_key(|(_, _, shown)| i64::from(shown.w) * i64::from(shown.h))
                .map(|(name, area, _)| (name, area))
            else {
                continue;
            };
            let Some((destination, _)) = super::geometry::float_destination(&outputs, name) else {
                continue;
            };
            (name, shift(at, Point::default(), old.loc), destination)
        };
        let (area, usable) = outputs[destination];
        let to = settle(
            lp,
            &window,
            (source, from),
            destination,
            size,
            area.loc,
            usable,
        );
        let location = shift(area.loc, to, Point::default());
        if let Some(mut restore) = restore {
            restore.restore_loc = location;
            window.set_fullscreen(Some(restore));
        } else {
            let (_, space) = lp.inner.comp_space_of_mut(placed.world);
            space.relocate_element(&window, location);
        }
        moved |= location != at;
    }
    moved
}

fn window_size(window: &Window) -> Size<i32, Logical> {
    crate::camera::transform::translate::slot::size_of(window)
        .unwrap_or_else(|| window.geometry().size)
}

/// Carry each window with its output, then bring back the floating ones the
/// new size left out of reach. Maximised and tiled windows follow the usable
/// area in `refresh_usable`.
fn settle_windows(lp: &mut Loop, windows: Vec<Placed>) {
    let live: HashSet<Uuid> = windows.iter().filter_map(|w| w.window.uuid()).collect();
    lp.inner
        .output_scales
        .rescued
        .retain(|uuid, _| live.contains(uuid));
    for placed in windows {
        let Placed {
            world,
            window,
            output,
            origin,
            location,
        } = placed;
        let (comp, space) = lp.inner.comp_space_of_mut(world);
        let Some(geometry) = space.output_geometry(&output) else {
            continue;
        };
        let name = output.name();
        let reserved = comp.reserved.get(&name).copied().unwrap_or_default();
        let usable = super::geometry::usable_area(&output, geometry, reserved);
        let floating = floating(comp, &window);
        // Window places are taken as they are, at any i32: every sum saturates.
        let none = Point::default();
        let carried = shift(location, geometry.loc, origin);
        if let Some(mut restore) = window.fullscreen() {
            // It fills the output, and lands somewhere reachable when it leaves.
            space.relocate_element(&window, carried);
            let (mut at, size) = (
                shift(restore.restore_loc, none, origin),
                restore.restore_size,
            );
            if floating {
                at = settle(lp, &window, (&name, at), &name, size, geometry.loc, usable);
            }
            restore.restore_loc = shift(geometry.loc, at, none);
            window.set_fullscreen(Some(restore));
            super::fullscreen::refit(lp, &window);
            continue;
        }
        let size = window_size(&window);
        let to = if floating && size.w > 0 && size.h > 0 {
            let at = shift(location, none, origin);
            let to = settle(lp, &window, (&name, at), &name, size, geometry.loc, usable);
            shift(geometry.loc, to, none)
        } else {
            carried
        };
        if to != location {
            let (_, space) = lp.inner.comp_space_of_mut(world);
            space.relocate_element(&window, to);
        }
    }
}

/// Where a floating window at `at` belongs now, relative to its output. An
/// untouched window that an earlier change moved is judged from its first
/// place, so zooming out and back returns it there.
fn settle(
    lp: &mut Loop,
    window: &Window,
    (source, at): (&str, Point<i32, Logical>),
    destination: &str,
    size: Size<i32, Logical>,
    origin: Point<i32, Logical>,
    usable: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let rescued = &mut lp.inner.output_scales.rescued;
    let previous = window
        .uuid()
        .and_then(|uuid| rescued.remove(&uuid))
        .filter(|rescue| rescue.destination == source && rescue.to == at);
    let (output, from) = previous
        .as_ref()
        .map_or((source, at), |r| (r.output.as_str(), r.from));
    let to = fit(window, origin, from, size, usable);
    if (output != destination || to != from)
        && let Some(uuid) = window.uuid()
    {
        rescued.insert(
            uuid,
            Rescue {
                output: output.to_owned(),
                from,
                destination: destination.to_owned(),
                to,
            },
        );
    }
    to
}

fn fit(
    window: &Window,
    origin: Point<i32, Logical>,
    from: Point<i32, Logical>,
    size: Size<i32, Logical>,
    usable: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    // The chrome sits outside the content the Space places.
    let probe = Rectangle::new((0, 0).into(), (1000, 1000).into());
    let content = decor::window::content_area(window, probe);
    let chrome = Size::from((probe.size.w - content.size.w, probe.size.h - content.size.h));
    bring_back(origin, from, content.loc, size, chrome, usable)
}

/// Where content at `from` on an output at `origin` belongs now. Its frame
/// starts `inset` before the content and spans `size` plus the `chrome`; it is
/// moved only on an axis that shows too little of it in `usable` to take hold
/// of. A frame larger than the area starts at its edge.
///
/// `size` is the client's window geometry, which can be anything up to
/// `i32::MAX`: the sums are taken in `i64` and the answer saturates.
fn bring_back(
    origin: Point<i32, Logical>,
    from: Point<i32, Logical>,
    inset: Point<i32, Logical>,
    size: Size<i32, Logical>,
    chrome: Size<i32, Logical>,
    usable: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let axis = |origin: i32, from: i32, inset: i32, extent: (i32, i32), area: (i32, i32), reach| {
        let wide = i64::from;
        let at = wide(origin) + wide(from) - wide(inset);
        let extent = wide(extent.0) + wide(extent.1);
        let to = reachable(at, extent, wide(area.0), wide(area.1), wide(reach));
        saturate(to + wide(inset) - wide(origin))
    };
    (
        axis(
            origin.x,
            from.x,
            inset.x,
            (size.w, chrome.w),
            (usable.loc.x, usable.size.w),
            REACH.0,
        ),
        axis(
            origin.y,
            from.y,
            inset.y,
            (size.h, chrome.h),
            (usable.loc.y, usable.size.h),
            REACH.1,
        ),
    )
        .into()
}

/// One axis of a frame at `at`, `extent` long, in an area from `low`, `room`
/// long: kept while `reach` of it shows, else brought inside.
fn reachable(at: i64, extent: i64, low: i64, room: i64, reach: i64) -> i64 {
    let shown = (at + extent).min(low + room) - at.max(low);
    if shown >= reach.min(extent) {
        at
    } else {
        at.clamp(low, low + (room - extent).max(0))
    }
}

/// `a + b - c`, saturating at the i32 limits.
fn shift(
    a: Point<i32, Logical>,
    b: Point<i32, Logical>,
    c: Point<i32, Logical>,
) -> Point<i32, Logical> {
    let axis = |a: i32, b: i32, c: i32| saturate(i64::from(a) + i64::from(b) - i64::from(c));
    (axis(a.x, b.x, c.x), axis(a.y, b.y, c.y)).into()
}

fn saturate(value: i64) -> i32 {
    i32::try_from(value).unwrap_or(if value < 0 { i32::MIN } else { i32::MAX })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second output at 250%, with a 30-high title bar above the content.
    fn bring(from: (i32, i32), size: (i32, i32)) -> Point<i32, Logical> {
        bring_back(
            (1536, 0).into(),
            from.into(),
            (0, 30).into(),
            size.into(),
            (0, 30).into(),
            Rectangle::new((1536, 0).into(), (1536, 834).into()),
        )
    }

    #[test]
    fn client_sized_geometry_at_the_i32_limits_neither_panics_nor_wraps() {
        // An ordinary window past the right edge comes back inside.
        assert_eq!(bring((3400, 100), (340, 200)), (1196, 100).into());
        // A frame as large as i32 allows, starting inside, shows enough.
        assert_eq!(bring((100, 100), (i32::MAX, i32::MAX)), (100, 100).into());
        // Placed at the far ends of i32: brought back to the area's edges.
        assert_eq!(bring((i32::MAX, i32::MIN), (340, 200)), (1196, 30).into());
        assert_eq!(
            bring((i32::MIN, i32::MAX), (340, 200)),
            (0, 834 - 200).into()
        );
        for from in [(i32::MAX, i32::MAX), (i32::MIN, i32::MIN)] {
            assert_eq!(
                bring(from, (i32::MAX, i32::MAX)),
                (0, 30).into(),
                "{from:?}"
            );
        }
        assert_eq!(saturate(i64::from(i32::MAX) + 1), i32::MAX);
        assert_eq!(saturate(i64::from(i32::MIN) - 1), i32::MIN);
        let at = |x, y| Point::<i32, Logical>::from((x, y));
        assert_eq!(
            shift(at(i32::MAX, i32::MIN), at(659, -1), at(0, 0)),
            at(i32::MAX, i32::MIN)
        );
        assert_eq!(
            shift(at(i32::MIN, i32::MAX), at(0, 0), at(1536, -1536)),
            at(i32::MIN, i32::MAX)
        );
        assert_eq!(shift(at(100, 50), at(659, 0), at(1536, 0)), at(-777, 50));
    }
}
