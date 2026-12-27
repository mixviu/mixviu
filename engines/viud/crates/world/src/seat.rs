// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
pub mod gesture;
pub mod pointer;
pub mod system;

use dispatcher::state::Dispatch;
use smithay::backend::input::ButtonState;
use smithay::input::pointer::{ButtonEvent, PointerHandle};

/// A pause may already have released the button. Only filter releases:
/// another press can be a second mouse or follow a lost release.
pub fn send_button(
    pointer: &PointerHandle<Dispatch>,
    dispatch: &mut Dispatch,
    event: &ButtonEvent,
) -> bool {
    if event.state == ButtonState::Released && !pointer.current_pressed().contains(&event.button) {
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
