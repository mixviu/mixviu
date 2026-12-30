// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Let Smithay retire a held button without sending it to a different client.

use dispatcher::state::Dispatch;
use smithay::input::SeatHandler;
use smithay::input::pointer::*;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};

pub(super) fn consume(
    pointer: &PointerHandle<Dispatch>,
    dispatch: &mut Dispatch,
    event: &ButtonEvent,
) {
    // Explicit grabs (move, resize, drag and popup) own their termination.
    // A new click on another button can already be in progress on this seat.
    let click = pointer.with_grab(|serial, grab| {
        grab.is::<ClickGrab<Dispatch>>()
            .then(|| (serial, grab.start_data().clone()))
    });
    if matches!(click, Some(None)) {
        dispatch.release_to_grab(pointer, event);
        return;
    }
    let grab = ConsumeRelease(GrabStartData {
        focus: None,
        button: event.button,
        location: pointer.current_location(),
    });
    pointer.set_grab(dispatch, grab, event.serial, Focus::Keep);
    pointer.button(dispatch, event);
    if let Some(Some((serial, start))) = click
        && !pointer.current_pressed().is_empty()
    {
        let grab = dispatch.click_grab(start);
        pointer.set_grab(dispatch, grab, serial, Focus::Keep);
    }
}

struct ConsumeRelease(GrabStartData<Dispatch>);

// Installed for exactly one synchronous button call. No focus transition,
// constraint deactivation or replay of a cached focus is needed.
macro_rules! unused_events {
    ($($name:ident($($arg:ty),*);)*) => {
        $(fn $name(&mut self, _: &mut Dispatch, _: &mut PointerInnerHandle<'_, Dispatch>, $(_: $arg),*) {})*
    };
}

impl PointerGrab<Dispatch> for ConsumeRelease {
    fn button(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        event: &ButtonEvent,
    ) {
        handle.unset_grab(self, data, event.serial, event.time, false);
    }

    fn start_data(&self) -> &GrabStartData<Dispatch> {
        &self.0
    }

    fn unset(&mut self, _: &mut Dispatch) {}

    unused_events! {
        motion(Option<(WlSurface, Point<f64, Logical>)>, &MotionEvent);
        relative_motion(Option<(WlSurface, Point<f64, Logical>)>, &RelativeMotionEvent);
        axis(AxisFrame);
        frame();
        gesture_swipe_begin(&GestureSwipeBeginEvent);
        gesture_swipe_update(&GestureSwipeUpdateEvent);
        gesture_swipe_end(&GestureSwipeEndEvent);
        gesture_pinch_begin(&GesturePinchBeginEvent);
        gesture_pinch_update(&GesturePinchUpdateEvent);
        gesture_pinch_end(&GesturePinchEndEvent);
        gesture_hold_begin(&GestureHoldBeginEvent);
        gesture_hold_end(&GestureHoldEndEvent);
    }
}
