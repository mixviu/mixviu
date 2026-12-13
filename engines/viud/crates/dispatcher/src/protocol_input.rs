// SPDX-License-Identifier: MIT OR Apache-2.0
//! Protocol injection is revoke-only, never deliberate panel authority.
use crate::{state::Dispatch, wire::trait_::surface_event::SurfaceEvent};
use smithay::reexports::{
    wayland_protocols_misc::{
        zwp_input_method_v2::server::zwp_input_method_v2,
        zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_v1,
    },
    wayland_server::{Client, DisplayHandle, Resource},
};
use smithay::wayland::{PreRequest, RequestInterposer};
use std::any::Any;

fn injects_input(request: &dyn Any) -> bool {
    request
        .downcast_ref::<zwp_virtual_keyboard_v1::Request>()
        .is_some_and(|r| {
            matches!(
                r,
                zwp_virtual_keyboard_v1::Request::Key { .. }
                    | zwp_virtual_keyboard_v1::Request::Modifiers { .. }
            )
        })
        || request
            .downcast_ref::<zwp_input_method_v2::Request>()
            .is_some_and(|r| {
                matches!(
                    r,
                    zwp_input_method_v2::Request::CommitString { .. }
                        | zwp_input_method_v2::Request::SetPreeditString { .. }
                        | zwp_input_method_v2::Request::DeleteSurroundingText { .. }
                        | zwp_input_method_v2::Request::Commit { .. }
                )
            })
}

/// Revoke at protocol entry, before direct Smithay delivery.
pub fn note_injected_input(state: &mut Dispatch, request: &dyn Any) {
    if injects_input(request) {
        // Ordered with all other protocol events, before Smithay forwards
        // keys/text. No Scope: this cannot mint panel authority.
        state.surface_events.push(SurfaceEvent::InputRouted(
            smithay::utils::SERIAL_COUNTER.next_serial(),
        ));
    }
}

impl RequestInterposer for Dispatch {
    fn pre_request<I>(
        &mut self,
        _client: &Client,
        resource: &I,
        request: &I::Request,
        _display: &DisplayHandle,
    ) -> PreRequest
    where
        I: Resource + 'static,
        I::Request: 'static,
    {
        use smithay::wayland::{
            input_method::InputMethodUserData, virtual_keyboard::VirtualKeyboardUserData,
        };
        let human = if let Some(data) = resource.data::<VirtualKeyboardUserData<Self>>() {
            data.seat() == &self.seat.seat
        } else if let Some(data) = resource.data::<InputMethodUserData<Self>>() {
            self.seat.seat.get_keyboard().as_ref() == Some(data.keyboard())
        } else {
            false
        };
        if human {
            note_injected_input(self, request);
        }
        PreRequest::Continue
    }
}

#[test]
fn virtual_and_ime_injection_is_revoke_only() {
    assert!(injects_input(&zwp_virtual_keyboard_v1::Request::Key {
        time: 1,
        key: 30,
        state: 1
    }));
    assert!(injects_input(
        &zwp_virtual_keyboard_v1::Request::Modifiers {
            mods_depressed: 0,
            mods_latched: 0,
            mods_locked: 0,
            group: 0
        }
    ));
    assert!(injects_input(&zwp_input_method_v2::Request::CommitString {
        text: "a".into()
    }));
    assert!(injects_input(&zwp_input_method_v2::Request::Commit {
        serial: 1
    }));
    assert!(!injects_input(&zwp_virtual_keyboard_v1::Request::Destroy));
}
