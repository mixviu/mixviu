// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use std::collections::BTreeMap;

use dispatcher::state::RedrawReason;
use dispatcher::wayland::{grab, layershell, sessionlock};
use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use smithay::desktop::Window;
use smithay::output::{Output, Scale};
use smithay::utils::{Logical, Point, Rectangle, Size};
use uuid::Uuid;

use crate::state::Loop;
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
    /// Floating windows a scale change had to move, by window.
    rescued: BTreeMap<Uuid, Rescue>,
    /// The human pointer still holds a position from the old scale.
    pub pointer_pending: bool,
}

/// Where a moved window came from and where it was put, both relative to its
/// output. While it is still where it was put, nobody has touched it.
struct Rescue {
    output: String,
    from: Point<i32, Logical>,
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

    pub fn apply(&self, output: &Output) -> Result<bool, u32> {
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
            return Ok(false);
        }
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
    let outputs = mapped_outputs(lp);
    let windows = placed_windows(lp);
    let agent = lp.inner.comp.injection.agent_pointer.and_then(|(x, y)| {
        // The far edges count: a clamped pointer may rest exactly on them.
        outputs.iter().find_map(|(output, geometry)| {
            let (local_x, local_y) = (
                x - f64::from(geometry.loc.x),
                y - f64::from(geometry.loc.y),
            );
            ((0.0..=f64::from(geometry.size.w)).contains(&local_x)
                && (0.0..=f64::from(geometry.size.h)).contains(&local_y))
            .then(|| (output.clone(), local_x, local_y))
        })
    });
    lp.inner.output_scales.request(requested);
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

/// Every mapped output once, with its geometry. A world made since the last
/// hotplug can hold none, so no single world's Space is asked.
fn mapped_outputs(lp: &mut Loop) -> Vec<(Output, Rectangle<i32, Logical>)> {
    let mut outputs: Vec<(Output, Rectangle<i32, Logical>)> = Vec::new();
    lp.inner.for_each_space(|_, space| {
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

/// Carry each window with its output, then bring back the floating ones the
/// new size left out of reach. Maximised and tiled windows follow the usable
/// area in `refresh_usable`.
fn settle_windows(lp: &mut Loop, windows: Vec<Placed>) {
    let live: Vec<Uuid> = windows.iter().filter_map(|w| w.window.uuid()).collect();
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
        let constrained = SurfaceHandle::of_window(&window)
            .and_then(|handle| comp.registry.id_for_handle(&handle))
            .is_some_and(|id| comp.placement(id).constrained());
        let floating = !constrained
            && !window
                .x11_surface()
                .is_some_and(|x11| x11.is_override_redirect());
        let carried = location + (geometry.loc - origin);
        if let Some(mut restore) = window.fullscreen() {
            // It fills the output, and lands somewhere reachable when it leaves.
            space.relocate_element(&window, carried);
            let (mut at, size) = (restore.restore_loc - origin, restore.restore_size);
            if floating {
                at = settle(lp, &window, &name, at, size, geometry.loc, usable);
            }
            restore.restore_loc = geometry.loc + at;
            window.set_fullscreen(Some(restore));
            super::fullscreen::refit(lp, &window);
            continue;
        }
        let size = crate::camera::transform::translate::slot::size_of(&window)
            .unwrap_or_else(|| window.geometry().size);
        let to = if floating && size.w > 0 && size.h > 0 {
            let at = location - origin;
            geometry.loc + settle(lp, &window, &name, at, size, geometry.loc, usable)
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
    output: &str,
    at: Point<i32, Logical>,
    size: Size<i32, Logical>,
    origin: Point<i32, Logical>,
    usable: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let rescued = &mut lp.inner.output_scales.rescued;
    let from = window
        .uuid()
        .and_then(|uuid| rescued.remove(&uuid))
        .filter(|rescue| rescue.output == output && rescue.to == at)
        .map_or(at, |rescue| rescue.from);
    // The chrome sits outside the content the Space places.
    let probe = Rectangle::new((0, 0).into(), (1000, 1000).into());
    let content = decor::window::content_area(window, probe);
    let chrome = Size::from((probe.size.w - content.size.w, probe.size.h - content.size.h));
    let frame = Rectangle::new(origin + from - content.loc, size + chrome);
    let to = reachable(frame, usable) + content.loc - origin;
    if to != from
        && let Some(uuid) = window.uuid()
    {
        let output = output.to_owned();
        rescued.insert(uuid, Rescue { output, from, to });
    }
    to
}

/// `frame`'s position, changed only on an axis that shows too little of it in
/// `usable` to take hold of. A frame larger than the area starts at its edge.
fn reachable(
    frame: Rectangle<i32, Logical>,
    usable: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let axis = |at: i32, extent: i32, low: i32, room: i32, reach: i32| {
        let shown = (at + extent).min(low + room) - at.max(low);
        if shown >= reach.min(extent) {
            at
        } else {
            at.clamp(low, low + (room - extent).max(0))
        }
    };
    (
        axis(
            frame.loc.x,
            frame.size.w,
            usable.loc.x,
            usable.size.w,
            REACH.0,
        ),
        axis(
            frame.loc.y,
            frame.size.h,
            usable.loc.y,
            usable.size.h,
            REACH.1,
        ),
    )
        .into()
}
