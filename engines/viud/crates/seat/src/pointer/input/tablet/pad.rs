// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Pad-button routing, called from the native libinput pad handler (the pad
//! `SpecialEvent` is non-generic, so it lives in the kernel closure). Resolves the
//! user's per-button binding: an unbound button (`Passthrough`) forwards the native
//! `zwp_tablet_pad_v2` button to the focused client; a bound one runs its action
//! (toggle hand mode / open touch menu / key combo / click) and is NOT forwarded.

use crate::pointer::input::tablet::action;
use model::environment::preference::base::PenAction;
use world::state::Loop;

/// Handle one pad-button edge for device `key`, button index `button`.
pub fn button(_loop: &mut Loop, key: &str, button: u32, pressed: bool, time: u32) {
    let _input = world::comp::panels::input::Scope::begin(
        &mut _loop.inner.comp,
        world::comp::panels::input::Kind::Revoke,
        surfaces::SeatKind::Human,
    );
    let bound = _loop.inner.preference.pen.pad_action(key, button);
    match bound {
        PenAction::Passthrough => {
            _loop.state.tablet.pad_button(key, button, pressed, time);
        }
        other => action::execute(_loop, &other, pressed, time),
    }
}
