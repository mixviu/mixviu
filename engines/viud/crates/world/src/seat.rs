// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
pub mod gesture;
pub mod pointer;
pub mod system;

use dispatcher::state::Dispatch;
use smithay::backend::input::ButtonState;
use smithay::input::pointer::{ButtonEvent, PointerHandle};

/// Forward only changes to this seat's button state. A pause may already
/// have released the button. Smithay clears every hold of the same code on
/// the first release, so overlapping presses must share one down as well.
/// Keep compositor bookkeeping outside this check.
pub fn send_button(
    pointer: &PointerHandle<Dispatch>,
    dispatch: &mut Dispatch,
    event: &ButtonEvent,
) -> bool {
    let held = pointer.current_pressed().contains(&event.button);
    if held == (event.state == ButtonState::Pressed) {
        return false;
    }
    pointer.button(dispatch, event);
    true
}

/// Timestamp for an input event the compositor produces itself: the one seat
/// time base, `dispatcher::state::event_time_ms`, which the dispatcher's own
/// synthesized events use too.
pub fn event_time_ms() -> u32 {
    dispatcher::state::event_time_ms()
}
