// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Popup and drag grabs forward buttons to the current pointer focus.
//! A different client may have received one of the still-held presses.

use smithay::input::pointer::*;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};

use crate::state::Dispatch;

pub struct Paired<G>(pub(crate) G);
pub type PopupPointerGrab<D> = Paired<smithay::desktop::PopupPointerGrab<D>>;

impl Dispatch {
    /// Keep the grab installed. Smithay removes the button before calling
    /// the grab synchronously, so only its forwarding needs suppressing.
    pub fn release_to_grab(&mut self, pointer: &PointerHandle<Self>, event: &ButtonEvent) {
        let previous = self.foreign_release.replace(event.serial);
        pointer.button(self, event);
        self.foreign_release = previous;
    }
}

macro_rules! forward {
    ($($name:ident($($arg:ident: $ty:ty),*);)*) => {
        $(fn $name(&mut self, data: &mut Dispatch, handle: &mut PointerInnerHandle<'_, Dispatch>, $($arg: $ty),*) {
            self.0.$name(data, handle, $($arg),*);
        })*
    };
}

impl<G: PointerGrab<Dispatch> + 'static> PointerGrab<Dispatch> for Paired<G> {
    fn button(
        &mut self,
        data: &mut Dispatch,
        handle: &mut PointerInnerHandle<'_, Dispatch>,
        event: &ButtonEvent,
    ) {
        if data.foreign_release == Some(event.serial) {
            let grab: &dyn PointerGrab<Dispatch> = self;
            if !handle.current_pressed().is_empty() || grab.is::<PopupPointerGrab<Dispatch>>() {
                return;
            }
            // If the drag button went up first, Smithay needs this last
            // release to finish the drop. Clear only wl_pointer focus,
            // bypassing the drag's motion handler and its drop targeting.
            let motion = MotionEvent {
                location: handle.current_location(),
                serial: event.serial,
                time: event.time,
            };
            handle.motion(data, None, &motion);
        }
        self.0.button(data, handle, event);
    }

    fn start_data(&self) -> &GrabStartData<Dispatch> {
        self.0.start_data()
    }

    fn unset(&mut self, data: &mut Dispatch) {
        self.0.unset(data);
    }

    forward! {
        motion(focus: Option<(WlSurface, Point<f64, Logical>)>, event: &MotionEvent);
        relative_motion(focus: Option<(WlSurface, Point<f64, Logical>)>, event: &RelativeMotionEvent);
        axis(frame: AxisFrame);
        frame();
        gesture_swipe_begin(event: &GestureSwipeBeginEvent);
        gesture_swipe_update(event: &GestureSwipeUpdateEvent);
        gesture_swipe_end(event: &GestureSwipeEndEvent);
        gesture_pinch_begin(event: &GesturePinchBeginEvent);
        gesture_pinch_update(event: &GesturePinchUpdateEvent);
        gesture_pinch_end(event: &GesturePinchEndEvent);
        gesture_hold_begin(event: &GestureHoldBeginEvent);
        gesture_hold_end(event: &GestureHoldEndEvent);
    }
}
