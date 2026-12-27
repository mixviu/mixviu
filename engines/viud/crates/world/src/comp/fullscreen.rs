// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Fullscreen fills an output.
//!
//! With the camera pinned to identity world coordinates are output-logical,
//! so a fullscreen window covers one output's
//! whole geometry (not the usable area; panels do not shrink it). Which
//! output: the one `comp.window.fullscreen {output}` selected (policy's
//! `Effect::SetFullscreenOutput`, held here by output name), else the output the
//! window overlaps, else the first. The engine's `fullscreen_set` asks [`target`]
//! for the rectangle (the engine call-out) and restores the pre-fullscreen
//! rectangle it stored. A bottom-band window is lifted to the normal band
//! while fullscreen and gets its band back after ([`service`]); a window
//! already fullscreen moves to a newly selected output ([`retarget`]).

use std::collections::HashMap;

use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use smithay::desktop::Window;
use smithay::output::Output;
use smithay::utils::{Logical, Point, Size};
use surfaces::{StackBand, SurfaceId};

use crate::state::Loop;
use crate::window::interface::record::window::LoopWindow;
pub mod reveal;

#[derive(Debug, Default)]
pub struct FullscreenOutputs {
    pending: std::cell::RefCell<Vec<Window>>,
    /// The output (smithay name) a window's fullscreen was asked for.
    selected: HashMap<SurfaceId, String>,
    /// Each fullscreen window's band to return to on leaving; a non-normal
    /// band is lifted to normal meanwhile.
    restore_band: HashMap<SurfaceId, StackBand>,
    restore_windows: HashMap<SurfaceId, Window>,
}

impl FullscreenOutputs {
    pub fn set_pending(&self, window: &Window, value: bool) {
        let mut pending = self.pending.borrow_mut();
        pending.retain(|candidate| candidate != window);
        if value {
            pending.push(window.clone());
        }
        crate::window::interface::draw::fullscreen::mark_pending(window, value);
    }

    pub fn cancel_handle(&self, handle: &SurfaceHandle) {
        self.pending.borrow_mut().retain(|window| {
            let keep = SurfaceHandle::of_window(window).as_ref() != Some(handle);
            if !keep {
                crate::window::interface::draw::fullscreen::mark_pending(window, false);
            }
            keep
        });
    }
    /// `Effect::SetFullscreenOutput` (`None` clears the selection).
    pub fn select(&mut self, id: SurfaceId, output: Option<String>) {
        match output {
            Some(key) => {
                self.selected.insert(id, key);
            }
            None => {
                self.selected.remove(&id);
            }
        }
    }

    /// The output name selected for `id`, if any.
    pub fn selected(&self, id: SurfaceId) -> Option<&str> {
        self.selected.get(&id).map(String::as_str)
    }

    pub fn forget(&mut self, id: SurfaceId) {
        self.selected.remove(&id);
        self.restore_band.remove(&id);
        self.restore_windows.remove(&id);
    }

    /// The band a fullscreen window returns to (`None`: not fullscreen).
    pub fn lifted(&self, id: SurfaceId) -> Option<StackBand> {
        self.restore_band.get(&id).copied()
    }

    /// A band set while lifted: what the window returns to.
    pub fn set_restore_band(&mut self, id: SurfaceId, band: StackBand) {
        self.restore_band.insert(id, band);
    }
}

/// The output window `window` goes fullscreen on: the selected one, else the
/// one it overlaps, else the first.
fn output_for(lp: &Loop, window: &Window) -> Option<Output> {
    let space =
        &crate::comp::live_window_space(&lp.inner.comp, lp.inner.all_world_spaces(), window)?.state;
    let selected = SurfaceHandle::of_window(window)
        .and_then(|handle| lp.inner.comp.registry.id_for_handle(&handle))
        .and_then(|id| lp.inner.comp.fullscreen.selected(id).map(str::to_string));
    output_in_space(space, window, selected.as_deref())
}

pub fn output_in_space(
    space: &smithay::desktop::Space<Window>,
    window: &Window,
    selected: Option<&str>,
) -> Option<Output> {
    if let Some(name) = selected
        && let Some(output) = space.outputs().find(|output| output.name() == name)
    {
        return Some(output.clone());
    }
    overlapping_output(space, window).or_else(|| space.outputs().next().cloned())
}

fn overlapping_output(space: &smithay::desktop::Space<Window>, window: &Window) -> Option<Output> {
    // Canvas windows enter every mapped output (Orchestrator::refresh_space),
    // independent of geometric overlap. That membership is also refreshed
    // separately from placement. Its HashMap order must never choose which
    // output a newly placed window fills; use its current slot instead.
    let location = space.element_location(window)?;
    let size = crate::camera::transform::translate::slot::expected_size(window)
        .unwrap_or_else(|| window.geometry().size);
    let slot = smithay::utils::Rectangle::new(location, size);
    let candidate = space
        .outputs()
        .filter_map(|output| {
            let area = slot.intersection(space.output_geometry(output)?)?;
            Some((
                i64::from(area.size.w) * i64::from(area.size.h),
                output.clone(),
            ))
        })
        .max_by_key(|(area, output)| (*area, output.name()));
    candidate.map(|(_, output)| output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::output::{Mode, PhysicalProperties, Subpixel};
    use smithay::utils::Rectangle;
    use smithay::xwayland::{X11Surface, xwm::Atoms};
    use std::sync::{Arc, Weak, atomic::AtomicBool};

    #[test]
    fn fullscreen_output_uses_placement_not_broadcast_membership() {
        let mut space = smithay::desktop::Space::<Window>::default();
        let outputs: Vec<_> = (0..2)
            .map(|n| {
                let output = Output::new(
                    format!("headless-{n}"),
                    PhysicalProperties {
                        size: (0, 0).into(),
                        subpixel: Subpixel::Unknown,
                        make: "Example".into(),
                        model: "Virtual".into(),
                        serial_number: n.to_string(),
                    },
                );
                output.change_current_state(
                    Some(Mode {
                        size: (320, 240).into(),
                        refresh: 60_000,
                    }),
                    None,
                    None,
                    None,
                );
                space.map_output(&output, (n * 1920, 0));
                output
            })
            .collect();
        // SAFETY: the generated atom table contains only u32 atom fields.
        let atoms: Atoms = unsafe { std::mem::zeroed() };
        let x11 = X11Surface::new(
            None,
            1,
            false,
            Weak::new(),
            atoms,
            None,
            Rectangle::new((0, 0).into(), (100, 100).into()),
            Arc::new(AtomicBool::new(false)),
        );
        let window = Window::new_x11_window(x11);
        crate::camera::transform::translate::slot::set_expected_size(&window, (320, 240).into());
        space.map_element(window.clone(), (0, 0), false);
        assert!(space.outputs_for_element(&window).is_empty());
        assert_eq!(
            overlapping_output(&space, &window),
            Some(outputs[0].clone())
        );

        // The production canvas deliberately advertises every mapped output.
        // Membership is not an overlap oracle, even after a complete refresh.
        space.refresh_outputs_with(|_, _| Some(Rectangle::new((0, 0).into(), (320, 240).into())));
        assert_eq!(space.outputs_for_element(&window).len(), 2);
        assert_eq!(
            overlapping_output(&space, &window),
            Some(outputs[0].clone())
        );

        // Model the previous pass's membership on output 1, then relocate
        // without refreshing it, exactly as lifecycle placement does.
        space.map_element(window.clone(), (1920, 0), false);
        space.refresh_outputs_with(|_, output| {
            (output == &outputs[1]).then_some(Rectangle::new((0, 0).into(), (320, 240).into()))
        });
        space.map_element(window.clone(), (0, 0), false);
        assert_eq!(space.outputs_for_element(&window), vec![outputs[1].clone()]);
        assert_eq!(
            overlapping_output(&space, &window),
            Some(outputs[0].clone())
        );
    }
}

/// The engine's `fullscreen_set` entering: the rectangle the fullscreen `window`
/// takes (owning Space, logical; its output's whole geometry, `None` with no
/// output). A window in a non-normal band is lifted to the normal one for
/// the duration (a bottom-band video must not stay behind other windows).
pub fn target(lp: &mut Loop, window: &Window) -> Option<(Point<i32, Logical>, Size<i32, Logical>)> {
    let output = output_for(lp, window)?;
    let geometry =
        crate::comp::live_window_space(&lp.inner.comp, lp.inner.all_world_spaces(), window)?
            .state
            .output_geometry(&output)?;
    // Every fullscreen window holds its band to return to, so a band set
    // while fullscreen lands there instead of demoting it (band::set).
    if let Some(id) = record_id(lp, window)
        && lp.inner.comp.fullscreen.lifted(id).is_none()
        && let Some(band) = lp.inner.comp.registry.get(id).map(|record| record.band())
    {
        lp.inner.comp.fullscreen.set_restore_band(id, band);
        lp.inner
            .comp
            .fullscreen
            .restore_windows
            .insert(id, window.clone());
        if band != StackBand::Normal {
            super::band::apply(lp, id, StackBand::Normal, "comp.window");
        }
    }
    Some((geometry.loc, geometry.size))
}

/// One loop pass: a window that left fullscreen (by any path: the command, the
/// client's own request, an X11 state change) gets its band back. Read off
/// the windows rather than hooked into the engine's `fullscreen_set`, so every path
/// is covered by one rule.
pub trait FullscreenService {
    fn fullscreen_state(&self) -> &FullscreenOutputs;
    fn apply_pending_fullscreen(&mut self, window: Window);
    fn maintain_fullscreen(&mut self) {}
}

impl FullscreenService for Loop {
    fn fullscreen_state(&self) -> &FullscreenOutputs {
        &self.inner.comp.fullscreen
    }
    fn apply_pending_fullscreen(&mut self, window: Window) {
        crate::window::interface::draw::fullscreen::fullscreen_set(self, window, true);
    }
    fn maintain_fullscreen(&mut self) {
        reveal::service(self);
        restore_bands(self);
    }
}

pub fn service(host: &mut impl FullscreenService) {
    host.maintain_fullscreen();
    // Empty in the steady state: never walk every world for retry work.
    let waiting = host.fullscreen_state().pending.borrow().clone();
    if waiting.is_empty() {
        return;
    }
    for window in waiting {
        host.apply_pending_fullscreen(window);
    }
}

fn restore_bands(lp: &mut Loop) {
    if lp.inner.comp.fullscreen.restore_band.is_empty() {
        return;
    }
    let left: Vec<(SurfaceId, StackBand)> = lp
        .inner
        .comp
        .fullscreen
        .restore_band
        .iter()
        .filter(|(id, _)| {
            !lp.inner
                .comp
                .fullscreen
                .restore_windows
                .get(id)
                .is_some_and(|window| window.is_fullscreen())
        })
        .map(|(id, band)| (*id, *band))
        .collect();
    for (id, band) in left {
        lp.inner.comp.fullscreen.restore_band.remove(&id);
        lp.inner.comp.fullscreen.restore_windows.remove(&id);
        let alive = lp
            .inner
            .comp
            .registry
            .get(id)
            .is_some_and(|record| record.mapped());
        if alive && band != StackBand::Normal {
            super::band::apply(lp, id, band, "comp.window");
        }
    }
}

/// Top furniture is covered only on the output occupied by the active
/// fullscreen toplevel. Share this rule between rendering and input; leave
/// layer arrangement and exclusive zones intact.
pub fn covers_top(space: &smithay::desktop::Space<Window>, output: &Output) -> bool {
    !reveal::visible(output) && focused_fullscreen(space, output)
}

fn focused_fullscreen(space: &smithay::desktop::Space<Window>, output: &Output) -> bool {
    let Some(geometry) = space.output_geometry(output) else {
        return false;
    };
    space.elements().any(|window| {
        window.is_fullscreen()
            && protocols::window::ident::surface(window).is_some_and(|surface| {
                protocols::window::ident::keyboard_focused(&surface)
                    && protocols::window::ident::fullscreen_cover_allowed(&surface)
            })
            && protocols::window::ident::is_shown(window)
            && space.element_location(window) == Some(geometry.loc)
            && crate::camera::transform::translate::slot::expected_size(window)
                == Some(geometry.size)
    })
}

/// `comp.window.fullscreen {output}` on a window that is already fullscreen
/// re-targets it: it moves to the selected output's whole geometry.
/// The engine's `fullscreen_set` returns early for an already-fullscreen window, so
/// the move is made here.
pub fn retarget(lp: &mut Loop, window: &Window) {
    fit(lp, window, true);
}

/// Fit a fullscreen window to its output after that output changed size. Its
/// place in the stack and the active window stay as they are.
pub fn refit(lp: &mut Loop, window: &Window) {
    fit(lp, window, false);
}

fn fit(lp: &mut Loop, window: &Window, raise: bool) {
    let Some(output) = output_for(lp, window) else {
        return;
    };
    let Some(owner) =
        crate::comp::live_window_space(&lp.inner.comp, lp.inner.all_world_spaces(), window)
    else {
        return;
    };
    let Some(geometry) = owner.state.output_geometry(&output) else {
        return;
    };
    let Some(owner_world) = lp.inner.world_of_window(window) else {
        return;
    };
    let activate = owner_world == lp.inner.worlds.spawn_target();
    let space = &mut lp.inner.space_of_mut(owner_world).state;
    if raise {
        space.map_element(window.clone(), geometry.loc, activate);
    } else {
        space.relocate_element(window, geometry.loc);
    }
    crate::camera::transform::translate::slot::set_expected_size(window, geometry.size);
    protocols::window::shell::stage(window, geometry.size, false);
    protocols::window::shell::send(window);
    lp.state
        .schedule_redraw(dispatcher::state::RedrawReason::WindowState);
}

fn record_id(lp: &Loop, window: &Window) -> Option<SurfaceId> {
    SurfaceHandle::of_window(window)
        .and_then(|handle| lp.inner.comp.registry.id_for_handle(&handle))
}
