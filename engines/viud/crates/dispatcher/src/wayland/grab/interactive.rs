// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The interactive move/resize grab (xdg `move` / `resize`).
//!
//! World-free like every handler here: the grab only reports where the pointer
//! is relative to where it began, as [`InteractiveOp`] registry events. The host
//! (policy-host `control::apply_interactive`, after the drain) moves or
//! resizes the window and sends the configures, so the grab never touches a
//! Space.

use smithay::input::pointer::{
    AxisFrame, ButtonEvent, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
    GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
    GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData, MotionEvent, PointerGrab,
    PointerInnerHandle, RelativeMotionEvent,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::get_parent;

use crate::state::Dispatch;
use crate::wire::trait_::surface_event::{
    InteractiveOp, InteractiveSource, SurfaceEvent, SurfaceHandle,
};

pub struct InteractiveGrab {
    start_data: GrabStartData<Dispatch>,
    handle: SurfaceHandle,
    ended: bool,
    shortcut: bool,
    edges: u32,
}

impl InteractiveGrab {
    fn end(&mut self, data: &mut Dispatch) {
        if !self.ended {
            self.ended = true;
            data.push_surface_event(SurfaceEvent::Interactive {
                handle: self.handle.clone(),
                op: InteractiveOp::End,
            });
        }
    }
}

/// Cancel only our own interactive grab. Unsetting reports End first; Cancel
/// follows it in the same ordered drain, so the host never commits a zone.
pub fn cancel(dispatch: &mut Dispatch, time: u32) -> bool {
    cancel_matching(dispatch, |_| true, time)
}

/// End our own interactive grab where the window stands, as a release would.
pub fn finish(dispatch: &mut Dispatch, time: u32) -> bool {
    revoke_matching(dispatch, |_| true, time).is_some()
}

/// Hiding a window must also revoke chrome grabs, whose start has no client
/// focus. Match the grab's window handle rather than its optional seat focus.
pub fn cancel_for(dispatch: &mut Dispatch, handle: &SurfaceHandle, time: u32) -> bool {
    cancel_matching(dispatch, |target| target == handle, time)
}

fn cancel_matching(
    dispatch: &mut Dispatch,
    matches: impl FnOnce(&SurfaceHandle) -> bool,
    time: u32,
) -> bool {
    let Some(handle) = revoke_matching(dispatch, |grab| matches(&grab.handle), time) else {
        return false;
    };
    dispatch.push_surface_event(SurfaceEvent::Interactive {
        handle,
        op: InteractiveOp::Cancel,
    });
    true
}

/// Drop the interactive grab if it matches. Unsetting queues End. A caller
/// can queue Abandon immediately after it, so the host drains both before
/// applying the move and the zone never commits.
fn revoke_matching(
    dispatch: &mut Dispatch,
    matches: impl FnOnce(&InteractiveGrab) -> bool,
    time: u32,
) -> Option<SurfaceHandle> {
    let pointer = dispatch.seat.seat.get_pointer()?;
    let handle = pointer
        .with_grab(|_, grab| {
            grab.downcast_ref::<InteractiveGrab>()
                .filter(|grab| matches(grab))
                .map(|grab| grab.handle.clone())
        })
        .flatten()?;
    pointer.unset_grab_without_focus_restore(dispatch, SERIAL_COUNTER.next_serial(), time);
    Some(handle)
}

/// The root of a surface tree (a subsurface's toplevel).
fn root_of(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    root
}

/// Start a grab on `surface` (the window's own surface; `handle` its record)
/// if the primary seat's pointer holds the implicit grab that `serial` names
/// (xdg) or any implicit grab (X11 `_NET_WM_MOVERESIZE`, which carries no
/// serial), and that grab began over this window. Returns whether it started.
pub fn start(
    dispatch: &mut Dispatch,
    surface: &WlSurface,
    handle: SurfaceHandle,
    serial: Option<Serial>,
    edges: u32,
) -> bool {
    let Some(pointer) = dispatch.seat.seat.get_pointer() else {
        return false;
    };
    if serial.is_some_and(|serial| !pointer.has_grab(serial)) {
        return false;
    }
    let Some(start_data) = pointer.grab_start_data() else {
        return false;
    };
    let over_window = start_data
        .focus
        .as_ref()
        .is_some_and(|(focus, _)| root_of(focus) == *surface);
    if !over_window {
        return false;
    }
    dispatch.hover.cancel();
    dispatch.push_surface_event(SurfaceEvent::Interactive {
        handle: handle.clone(),
        op: InteractiveOp::Begin {
            edges,
            pointer: start_data.location,
            source: InteractiveSource::Client,
        },
    });
    let grab = InteractiveGrab {
        start_data,
        handle,
        ended: false,
        shortcut: false,
        edges,
    };
    let serial = serial.unwrap_or_else(|| SERIAL_COUNTER.next_serial());
    pointer.set_grab(dispatch, grab, serial, Focus::Clear);
    true
}

/// Start the same grab from viud's own chrome (decor): a press on a
/// window's titlebar (`edges` 0, a move) or resize band (the edge bits). The
/// press hit compositor pixels, so the implicit click grab it opened has no
/// client focus and the `over_window` check of [`start`] cannot apply; the
/// chrome's own hit test already named the window. Any implicit grab will do
/// (a button is down: the chrome press just went to the seat). Returns
/// whether it started.
pub fn start_chrome(
    dispatch: &mut Dispatch,
    window: &smithay::desktop::Window,
    edges: u32,
) -> bool {
    start_compositor(dispatch, window, edges, CompositorGrab::Chrome)
}

/// Begin before the shortcut's press enters Smithay's client button path.
pub fn start_shortcut(
    dispatch: &mut Dispatch,
    window: &smithay::desktop::Window,
    edges: u32,
    button: u32,
) -> bool {
    start_compositor(dispatch, window, edges, CompositorGrab::Shortcut(button))
}

enum CompositorGrab {
    Chrome,
    Shortcut(u32),
}

fn start_compositor(
    dispatch: &mut Dispatch,
    window: &smithay::desktop::Window,
    edges: u32,
    origin: CompositorGrab,
) -> bool {
    if protocols::window::ident::states(window).fullscreen
        || window.toplevel().is_some_and(|toplevel| {
            toplevel.with_committed_state(|state| {
                state.is_some_and(|state| state.states.contains(State::Fullscreen))
            })
        })
    {
        return false;
    }
    let Some(handle) = SurfaceHandle::of_window(window) else {
        return false;
    };
    dispatch.hover.cancel();
    let Some(pointer) = dispatch.seat.seat.get_pointer() else {
        return false;
    };
    let (start_data, source) = match origin {
        CompositorGrab::Chrome => {
            let Some(start_data) = pointer.grab_start_data() else {
                return false;
            };
            (start_data, InteractiveSource::Chrome)
        }
        CompositorGrab::Shortcut(button) => (
            GrabStartData {
                focus: None,
                button,
                location: pointer.current_location(),
            },
            InteractiveSource::Shortcut,
        ),
    };
    dispatch.push_surface_event(SurfaceEvent::Interactive {
        handle: handle.clone(),
        op: InteractiveOp::Begin {
            edges,
            pointer: start_data.location,
            source,
        },
    });
    let grab = InteractiveGrab {
        start_data,
        handle,
        ended: false,
        shortcut: source == InteractiveSource::Shortcut,
        edges,
    };
    pointer.set_grab(dispatch, grab, SERIAL_COUNTER.next_serial(), Focus::Clear);
    true
}

/// The button of the move or resize [`start_shortcut`] has under way.
pub fn shortcut_button(dispatch: &Dispatch) -> Option<u32> {
    dispatch.seat.seat.get_pointer()?.with_grab(|_, grab| {
        grab.downcast_ref::<InteractiveGrab>()
            .filter(|grab| grab.shortcut)
            .map(|grab| grab.start_data.button)
    })?
}

/// The window of the move or resize [`start_shortcut`] has under way.
pub fn shortcut_window(dispatch: &Dispatch) -> Option<SurfaceHandle> {
    dispatch.seat.seat.get_pointer()?.with_grab(|_, grab| {
        grab.downcast_ref::<InteractiveGrab>()
            .filter(|grab| grab.shortcut)
            .map(|grab| grab.handle.clone())
    })?
}

/// End a shortcut move or resize that must not outlive the session lock, a
/// VT switch or its window: Cancel, so the host commits no zone, and the
/// presses it took keep their counts. True when one was under way.
pub fn cancel_shortcut(dispatch: &mut Dispatch, time: u32) -> bool {
    end_shortcut(dispatch, time, InteractiveOp::Cancel)
}

fn end_shortcut(dispatch: &mut Dispatch, time: u32, op: InteractiveOp) -> bool {
    dispatch.window_action_buttons.end_drag();
    let Some(handle) = shortcut_window(dispatch) else {
        return false;
    };
    let Some(pointer) = dispatch.seat.seat.get_pointer() else {
        return false;
    };
    pointer.unset_grab_without_focus_restore(dispatch, SERIAL_COUNTER.next_serial(), time);
    dispatch.push_surface_event(SurfaceEvent::Interactive { handle, op });
    true
}

/// The shortcut move or resize of `handle`'s window ends when that window
/// unmaps or goes away, so a window that maps again before the release is
/// never carried by the old drag. The dispatcher grab and the host's state
/// end together, and the host leaves the window alone (`Abandon`). Only a
/// shortcut grab: a client's own move or resize is the client's business.
/// True when one ended.
pub fn abandon_shortcut_of(dispatch: &mut Dispatch, handle: &SurfaceHandle) -> bool {
    if shortcut_window(dispatch).as_ref() != Some(handle) {
        return false;
    }
    end_shortcut(
        dispatch,
        crate::state::event_time_ms(),
        InteractiveOp::Abandon,
    )
}

/// Release a move without applying its last delta or committing a tiling
/// zone. Resizes use the normal End from pointer teardown.
pub(in crate::wayland) fn abandon_move(dispatch: &mut Dispatch, time: u32) {
    dispatch.window_action_buttons.end_drag();
    if let Some(handle) = revoke_matching(dispatch, |grab| grab.edges == 0, time) {
        dispatch.push_surface_event(SurfaceEvent::Interactive {
            handle,
            op: InteractiveOp::Abandon,
        });
    }
}

pub fn release_shortcut(dispatch: &mut Dispatch, button: u32, serial: Serial, time: u32) {
    let Some(pointer) = dispatch.seat.seat.get_pointer() else {
        return;
    };
    if pointer.with_grab(|_, grab| {
        grab.downcast_ref::<InteractiveGrab>()
            .is_some_and(|grab| grab.shortcut && grab.start_data.button == button)
    }) == Some(true)
    {
        pointer.unset_grab(dispatch, serial, time);
    }
}

impl PointerGrab<Dispatch> for InteractiveGrab {
    fn motion(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // No client focus while the window is carried.
        handle.motion(data, None, event);
        let delta = event.location - self.start_data.location;
        data.push_surface_event(SurfaceEvent::Interactive {
            handle: self.handle.clone(),
            op: InteractiveOp::Update {
                dx: delta.x,
                dy: delta.y,
            },
        });
    }
    fn relative_motion(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, None, event);
    }
    fn button(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if !self.shortcut && handle.current_pressed().is_empty() {
            self.end(data);
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }
    fn axis(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        details: AxisFrame,
    ) {
        handle.axis(data, details)
    }
    fn frame(&mut self, data: &mut Dispatch, handle: &mut PointerInnerHandle<'_, Dispatch>) {
        handle.frame(data);
    }
    fn gesture_swipe_begin(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event)
    }
    fn gesture_swipe_update(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event)
    }
    fn gesture_swipe_end(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event)
    }
    fn gesture_pinch_begin(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event)
    }
    fn gesture_pinch_update(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event)
    }
    fn gesture_pinch_end(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event)
    }
    fn gesture_hold_begin(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event)
    }
    fn gesture_hold_end(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event)
    }
    fn start_data(&self) -> &GrabStartData<Dispatch> {
        &self.start_data
    }
    fn unset(&mut self, data: &mut Dispatch) {
        self.end(data);
    }
}
