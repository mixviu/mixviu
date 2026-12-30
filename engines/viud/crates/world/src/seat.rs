// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
pub mod gesture;
pub mod pointer;
mod release;
pub mod system;

use dispatcher::state::Dispatch;
use smithay::backend::input::ButtonState;
use smithay::input::pointer::{ButtonEvent, PointerHandle};
use smithay::reexports::wayland_server::Resource;

/// A pause may already have released the button. Only filter releases:
/// another press can be a second mouse or follow a lost release.
pub fn send_button(
    pointer: &PointerHandle<Dispatch>,
    dispatch: &mut Dispatch,
    event: &ButtonEvent,
) -> bool {
    let key = (pointer.clone(), event.button);
    let human_grab = event.state == ButtonState::Released
        && pointer.is_grabbed()
        && dispatch.seat.seat.get_pointer().as_ref() == Some(pointer);
    if event.state == ButtonState::Released {
        let previous = dispatch.button_clients.remove(&key);
        if !pointer.current_pressed().contains(&event.button) {
            return false;
        }
        // A motion can already have discarded the dead click grab. Compare
        // connections, so a popup closing over its parent still works.
        if let Some(owner) = previous
            && let Some(target) = pointer.current_focus().and_then(|s| s.client())
            && Some(target.id()) != owner
        {
            release::consume(pointer, dispatch, event);
            if human_grab && !pointer.is_grabbed() {
                dispatch.arm_drain();
            }
            return false;
        }
    }
    dispatch.hover.forwarding = Some(dispatcher::hover::Forwarding::Button(
        event.state,
        event.serial,
    ));
    pointer.button(dispatch, event);
    dispatch.hover.forwarding = None;
    if event.state == ButtonState::Pressed {
        if dispatch.seat.human_input_dispatch
            && dispatch.seat.seat.get_pointer().as_ref() == Some(pointer)
        {
            dispatch.hover.stray_press(event.serial);
        }
        // Popup grabs can restore focus before forwarding the press.
        // Read it after dispatch, including None for a focusless press.
        let owner = pointer.current_focus().and_then(|s| s.client());
        dispatch.button_clients.insert(key, owner.map(|c| c.id()));
    } else if human_grab && !pointer.is_grabbed() {
        // A queued launch can take focus after the implicit grab ends even
        // when the release owes no frame or pointer focus event.
        dispatch.arm_drain();
    }
    true
}

/// Timestamp for an input event the compositor produces itself: the one seat
/// time base, `dispatcher::state::event_time_ms`, which the dispatcher's own
/// synthesized events use too.
pub fn event_time_ms() -> u32 {
    dispatcher::state::event_time_ms()
}
