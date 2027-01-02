// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `wl_touch` forwarding. When the first finger of a sequence lands on a client
//! surface (window or layer), the whole sequence is delivered to that client as
//! native multi-touch via smithay's `TouchHandle`. Compositor UI (UI) and empty
//! desktop are handled by the pointer-emulation / gesture paths instead.
use dispatcher::state::Dispatch;
use smithay::input::touch::{DownEvent, MotionEvent, TouchDownGrab, UpEvent};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use world::state::Loop;
use world::surface::interface::hit::{SurfaceHit, surface_under_filtered};

/// Topmost hit of any kind under a world point.
fn topmost(_loop: &mut Loop, world: Point<f64, Logical>) -> Option<SurfaceHit> {
    surface_under_filtered(_loop, world, &|_| true)
}

/// `wl_touch` focus (surface + its origin in world space) for a hit, or `None`
/// for UI/empty (those are handled by pointer emulation, not touch forwarding).
fn focus_of(hit: &SurfaceHit) -> Option<(WlSurface, Point<f64, Logical>)> {
    match hit {
        SurfaceHit::Window {
            surface, position, ..
        } => Some((surface.clone(), *position)),
        SurfaceHit::Layer {
            surface,
            position_space,
            ..
        } => Some((surface.clone(), *position_space)),
        _ => None,
    }
}

/// Should this touch sequence be delivered as native `wl_touch`? Only when the
/// topmost thing under the point is a client surface (window/layer, not an UI
/// overlay) AND that client actually bound `wl_touch` — e.g. Blender or a
/// touch-aware Chrome. Every other surface returns `false` and falls through to
/// pointer emulation, so ordinary apps behave exactly like they do under a
/// trackpad (and multi-finger gestures over them still reach the canvas).
pub fn is_client(_loop: &mut Loop, world: Point<f64, Logical>) -> bool {
    let Some((surface, _)) = topmost(_loop, world).as_ref().and_then(focus_of) else {
        return false;
    };
    _loop
        .state
        .seat
        .seat
        .get_touch()
        .map(|t| t.client_has_touch(&surface))
        .unwrap_or(false)
}

/// Is the topmost thing under this world point a window or layer surface? Used to
/// split single-finger touch: over a window/layer → click/drag; otherwise (empty
/// canvas / passthrough) → glide-pan.
pub fn over_window(_loop: &mut Loop, world: Point<f64, Logical>) -> bool {
    // `window()` rather than the `Window` variant, so a touch on the letterbox
    // bars counts as over the window and gets click/drag. It is the window's own
    // opaque pixels; glide-panning the canvas through them would be as wrong as
    // panning through its content. `focus_of` above still returns `None` there,
    // so the client is forwarded nothing either way.
    topmost(_loop, world).is_some_and(|h| h.window().is_some() || h.is_layer())
}

/// Is the topmost thing under this world point a compositor UI surface (the
/// touch pane, overview menu bar, selection toolbar, …)? Such UI must receive a
/// normal pointer tap in EVERY tool-mode — otherwise, e.g., the pane could not be
/// tapped to leave Hand mode (whose canvas taps are otherwise inert).
pub fn over_ui(_loop: &mut Loop, world: Point<f64, Logical>) -> bool {
    topmost(_loop, world).map(|h| h.is_ui()).unwrap_or(false)
}

/// Is the topmost thing under this point SCREEN-space compositor UI (the touch
/// pane, a docked toolbar)? Distinct from [`over_ui`], which also matches
/// WORLD-space UI (placeholders, group surfaces). Hand mode pans over world-space
/// content but must let a tap reach the SCREEN-space pane (to switch modes).
pub fn over_screen_ui(_loop: &mut Loop, world: Point<f64, Logical>) -> bool {
    matches!(
        topmost(_loop, world).and_then(|h| h.ui_space()),
        Some(ui_surface::UiSpace::Screen)
    )
}

fn slot(id: i32) -> smithay::backend::input::TouchSlot {
    if id >= 0 { Some(id as u32) } else { None }.into()
}

pub fn down(_loop: &mut Loop, id: i32, world: Point<f64, Logical>, time: u32) {
    let Some(hit) = topmost(_loop, world) else {
        return;
    };
    let serial = world::comp::panels::input::serial();
    // A tap raises + activates + keyboard-focuses the surface, exactly like a
    // click — `TouchHandle::down` alone only sets *touch* focus.
    let keyboard = _loop.state.seat.seat.get_keyboard().unwrap();
    crate::pointer::input::native_press::press::apply_focus(_loop, &hit, &keyboard, serial, world);
    let focus = focus_of(&hit);
    // The X STACK too, before the down goes out — the touch counterpart of the raise the
    // pointer rim does on a crossing (`native_motion`): the X server hit-tests its own
    // tree, so a tap on an overlapped X11 window has to find it on top. A no-op for
    // anything that is not X11.
    _loop
        .state
        .raise_x11_for_pointer(focus.as_ref().map(|(surface, _)| surface));
    let Some(touch) = _loop.state.seat.seat.get_touch() else {
        return;
    };
    let grabbed = touch.is_grabbed();
    touch.down(
        &mut _loop.state,
        focus,
        &DownEvent {
            slot: slot(id),
            location: world,
            serial,
            time,
        },
    );
    // Smithay installs the implicit tracking grab after delivering the first
    // down. A grab already in place may intercept the event.
    if !grabbed
        && touch
            .with_grab(|started, grab| started == serial && grab.is::<TouchDownGrab<Dispatch>>())
            .unwrap_or(true)
        && let Some((surface, _)) = touch.current_focus(slot(id))
    {
        world::comp::panels::note_touch_down(&mut _loop.inner.comp, &surface, serial);
    }
}

pub fn motion(_loop: &mut Loop, id: i32, world: Point<f64, Logical>, time: u32) {
    // Focus is only used for DnD hit-testing during motion; keep it current.
    let mut focus = topmost(_loop, world).as_ref().and_then(focus_of);
    let Some(touch) = _loop.state.seat.seat.get_touch() else {
        return;
    };
    if let Some((surface, _)) = touch.current_focus(slot(id)) {
        if world::surface::interface::hit::grabbed_surface_suppressed(_loop, &surface) {
            touch.cancel(&mut _loop.state);
            return;
        } else if let Some(origin) =
            world::surface::interface::hit::grabbed_surface_origin(_loop, &surface, world)
        {
            focus = Some((surface, origin));
        }
    }
    let serial = world::comp::panels::input::serial();
    // Normal client motion is delivered through Smithay's implicit down grab.
    // An explicit grab can intercept motion without changing the slot focus.
    let can_confirm = || {
        touch
            .with_grab(|_, grab| grab.is::<TouchDownGrab<Dispatch>>())
            .unwrap_or(true)
    };
    let slot_route = can_confirm();
    touch.motion(
        &mut _loop.state,
        focus,
        &MotionEvent {
            slot: slot(id),
            location: world,
            time,
        },
    );
    if slot_route
        && can_confirm()
        && let Some((surface, _)) = touch.current_focus(slot(id))
    {
        world::comp::panels::note_delivery(&mut _loop.inner.comp, &surface, serial);
    }
}

pub fn up(_loop: &mut Loop, id: i32, time: u32) {
    let Some(touch) = _loop.state.seat.seat.get_touch() else {
        return;
    };
    let focus = touch.current_focus(slot(id));
    let serial = world::comp::panels::input::serial();
    let grabbed = touch.is_grabbed();
    touch.up(
        &mut _loop.state,
        &UpEvent {
            slot: slot(id),
            serial,
            time,
        },
    );
    if !grabbed
        && !touch.is_grabbed()
        && let Some((surface, _)) = focus
    {
        world::comp::panels::note_input(&mut _loop.inner.comp, &surface, serial);
    }
}

/// End of an input batch — flush queued down/motion/up to the client.
pub fn frame(_loop: &mut Loop) {
    if let Some(touch) = _loop.state.seat.seat.get_touch() {
        touch.frame(&mut _loop.state);
    }
}

/// Abort the whole touch stream (the compositor claimed it as a gesture).
pub fn cancel(_loop: &mut Loop) {
    if let Some(touch) = _loop.state.seat.seat.get_touch() {
        touch.cancel(&mut _loop.state);
    }
}
