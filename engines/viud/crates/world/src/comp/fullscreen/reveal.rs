// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Compositor-owned edge dwell. Clients never arbitrate its deadline or verdict.
use crate::state::Loop;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::shell::wlr_layer::{Anchor, Layer};
use smithay::{
    desktop::{WindowSurfaceType, layer_map_for_output},
    output::Output,
};
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

const DWELL: Duration = Duration::from_millis(300);

/// Absolute devices start a fresh relative intent on every output.
pub fn absolute(lp: &mut Loop) {
    lp.state.seat.fullscreen_edge = false;
    for output in lp.inner.space_state().state.outputs() {
        if let Some(state) = output.user_data().get::<RefCell<Reveal>>() {
            state.borrow_mut().attempt = None;
        }
    }
}

fn panel_eligible(panel: &smithay::desktop::LayerSurface) -> bool {
    panel.namespace().starts_with("viu-panel-")
        && !crate::comp::panels::concealed(panel.wl_surface())
}

fn panel_at_edge(
    panel: &smithay::desktop::LayerSurface,
    at: Point<f64, Logical>,
    size: smithay::utils::Size<i32, Logical>,
) -> bool {
    panel_eligible(panel) && on_edge(at, size, panel.cached_state().anchor)
}

/// Sample attempted motion before confinement, just as hot corners do. Giving
/// the edge the pointer lets the ordinary dwell timer and panel hit test run.
/// A locked pointer cannot reach an edge; Super+Escape is the guaranteed exit.
pub fn release_confine(
    lp: &mut Loop,
    candidate: smithay::utils::Point<f64, smithay::utils::Logical>,
) -> Option<smithay::utils::Point<f64, smithay::utils::Logical>> {
    use smithay::wayland::pointer_constraints::{PointerConstraint, with_pointer_constraint};
    lp.state.seat.fullscreen_edge = false;
    if crate::comp::session_lock::active(lp) {
        return None;
    }
    let pointer = lp.state.seat.seat.get_pointer()?;
    let surface = pointer.current_focus();
    let mut confined = false;
    if let Some(surface) = &surface {
        let mut locked = false;
        with_pointer_constraint(surface, &pointer, |constraint| {
            if let Some(c) = constraint.filter(|c| c.is_active()) {
                locked = matches!(&*c, PointerConstraint::Locked(_));
                confined = matches!(&*c, PointerConstraint::Confined(_));
            }
        });
        if locked {
            return None;
        }
    }
    let current = pointer.current_location();
    let edge = lp.inner.space_state().state.outputs().find_map(|output| {
        let space = &lp.inner.space_state().state;
        let geo = space.output_geometry(output)?;
        if !geo.to_f64().contains(current) {
            return None;
        }
        if !super::focused_fullscreen(space, output) {
            return None;
        }
        output
            .user_data()
            .insert_if_missing(|| RefCell::new(Reveal::default()));
        let mut state = output
            .user_data()
            .get::<RefCell<Reveal>>()
            .unwrap()
            .borrow_mut();
        let previous = state
            .attempt
            .take()
            .filter(|(owner, _)| Some(owner) == surface.as_ref());
        let attempted = if confined {
            // Confinement rewinds the real cursor. Keep outward intent across
            // small pushes; reversing direction returns to the real cursor.
            let delta = candidate - current;
            let previous = previous.map_or(current, |(_, point)| point);
            let offset = previous - current;
            let point = if offset.x * delta.x < 0.0 || offset.y * delta.y < 0.0 {
                candidate
            } else {
                previous + delta
            };
            state.attempt = surface.clone().map(|owner| (owner, point));
            point
        } else {
            candidate
        };
        let mut at = attempted - geo.loc.to_f64();
        at.x = at.x.clamp(0.0, f64::from((geo.size.w - 1).max(0)));
        at.y = at.y.clamp(0.0, f64::from((geo.size.h - 1).max(0)));
        let contact = layer_map_for_output(output)
            .layers_on(Layer::Top)
            .any(|panel| panel_at_edge(panel, at, geo.size));
        contact.then_some(geo.loc.to_f64() + at)
    });
    lp.state.seat.fullscreen_edge = edge.is_some();
    let point = edge?;
    let Some(surface) = pointer.current_focus() else {
        return Some(point);
    };
    if confined {
        lp.state.deactivate_constraint_for(&surface, &pointer);
        lp.state.seat.constraint_deferred = true;
    }
    Some(point)
}

fn on_edge(
    at: smithay::utils::Point<f64, smithay::utils::Logical>,
    size: smithay::utils::Size<i32, smithay::utils::Logical>,
    anchor: Anchor,
) -> bool {
    at.x >= 0.0
        && at.y >= 0.0
        && at.x < f64::from(size.w)
        && at.y < f64::from(size.h)
        && ((anchor.contains(Anchor::LEFT) && !anchor.contains(Anchor::RIGHT) && at.x < 1.0)
            || (anchor.contains(Anchor::RIGHT)
                && !anchor.contains(Anchor::LEFT)
                && at.x >= f64::from(size.w - 1))
            || (anchor.contains(Anchor::TOP) && !anchor.contains(Anchor::BOTTOM) && at.y < 1.0)
            || (anchor.contains(Anchor::BOTTOM)
                && !anchor.contains(Anchor::TOP)
                && at.y >= f64::from(size.h - 1)))
}

#[derive(Default)]
struct Reveal {
    since: Option<Instant>,
    visible: bool,
    attempt: Option<(WlSurface, Point<f64, Logical>)>,
}

pub fn visible(output: &Output) -> bool {
    output
        .user_data()
        .get::<RefCell<Reveal>>()
        .is_some_and(|state| state.borrow().visible)
}

pub fn service(lp: &mut Loop) {
    let outputs: Vec<_> = lp.inner.space_state().state.outputs().cloned().collect();
    if !outputs
        .iter()
        .any(|output| super::focused_fullscreen(&lp.inner.space_state().state, output))
    {
        lp.state.seat.fullscreen_edge = false;
    }
    for output in outputs {
        let Some(geo) = lp.inner.space_state().state.output_geometry(&output) else {
            continue;
        };
        let map = layer_map_for_output(&output);
        let panels: Vec<_> = map
            .layers_on(Layer::Top)
            .filter(|layer| panel_eligible(layer))
            .collect();
        let belongs =
            |surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface| {
                map.layer_for_surface(surface, WindowSurfaceType::ALL)
                    .is_some_and(|layer| panels.contains(&layer))
            };
        let mut edge = false;
        let mut inside = false;
        let mut held = false;
        for seat in std::iter::once(&lp.state.seat.seat).chain(lp.state.seat.agent.iter()) {
            if let Some(pointer) = seat.get_pointer() {
                let at = pointer.current_location() - geo.loc.to_f64();
                for panel in &panels {
                    if let Some(rect) = map.layer_geometry(panel) {
                        inside |= rect.to_f64().contains(at);
                    }
                    edge |= panel_at_edge(panel, at, geo.size);
                }
                held |= pointer.current_focus().as_ref().is_some_and(&belongs);
                held |= pointer
                    .grab_start_data()
                    .and_then(|g| g.focus)
                    .is_some_and(|(surface, _)| belongs(&surface));
            }
            if let Some(keyboard) = seat.get_keyboard() {
                held |= keyboard.current_focus().as_ref().is_some_and(&belongs);
                held |= keyboard
                    .grab_start_data()
                    .and_then(|g| g.focus)
                    .as_ref()
                    .is_some_and(&belongs);
            }
        }
        output
            .user_data()
            .insert_if_missing(|| RefCell::new(Reveal::default()));
        let mut state = output
            .user_data()
            .get::<RefCell<Reveal>>()
            .unwrap()
            .borrow_mut();
        let was = state.visible;
        if lp
            .state
            .seat
            .seat
            .get_pointer()
            .is_none_or(|pointer| !geo.to_f64().contains(pointer.current_location()))
        {
            state.attempt = None;
        }
        let mut arm = false;
        if !super::focused_fullscreen(&lp.inner.space_state().state, &output) {
            state.visible = false;
            state.since = None;
            state.attempt = None;
        } else if state.visible {
            state.visible = inside || held || edge;
            state.since = None;
        } else if edge {
            let now = Instant::now();
            if let Some(since) = state.since {
                state.visible = now.duration_since(since) >= DWELL;
            } else {
                state.since = Some(now);
                arm = true;
            }
        } else {
            state.since = None;
        }
        if state.visible != was {
            // The newly exposed panel must receive a stationary pointer's click.
            lp.inner.comp.mark_input_geometry_dirty();
            lp.state
                .schedule_redraw(dispatcher::state::RedrawReason::Focus);
        }
        if arm {
            use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
            let _ = lp
                .loop_handle
                .insert_source(Timer::from_duration(DWELL), |_, _, lp| {
                    service(lp);
                    TimeoutAction::Drop
                });
        }
    }
}
