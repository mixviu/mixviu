// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `zwp_tablet_tool_v2` proximity in/out. Registers the tablet + tool lazily (both
//! idempotent), then — on `In` over a tablet-aware window — forwards `proximity_in`
//! so the client gets hover (brush preview / hover cursor). Hover is never a pan.

use crate::pointer::input::tablet::{client, coords, cursor, hand_active};
use dispatcher::state::Dispatch;
use smithay::backend::input::{
    Event, InputBackend, ProximityState, TabletToolEvent, TabletToolProximityEvent,
};
use smithay::input::tablet::TabletDescriptor;
use smithay::utils::SERIAL_COUNTER;
use world::state::Loop;

pub fn proximity<I: InputBackend>(event: &I::TabletToolProximityEvent, _loop: &mut Loop) {
    let _input = world::comp::panels::input::Scope::begin(
        &mut _loop.inner.comp,
        world::comp::panels::input::Kind::Revoke,
        surfaces::SeatKind::Human,
    );
    let tool = event.tool();
    let device = event.device();
    let tablet = TabletDescriptor::from(&device);
    let time = event.time_msec();
    let dh = _loop.inner.loader.display_handle.clone();
    _loop.state.tablet.add_tablet::<Dispatch>(&dh, &tablet);
    _loop.state.tablet.add_tool::<Dispatch>(&dh, &tool);

    let (screen, world) = coords::world::<I, _>(event, _loop);
    match event.state() {
        ProximityState::In => {
            // Position the cursor at the pen, then forward hover to a tablet-aware
            // surface (brush preview / hover cursor) — unless a navigation tool (Hand
            // grab or touch Hand/Select) is on, where the pen only drives the canvas.
            cursor::follow(_loop, screen, world, time);
            if hand_active(_loop) || crate::pointer::input::tablet::select_active(_loop) {
                return;
            }
            if let Some(focus) = client::tablet_focus(_loop, world) {
                let serial = SERIAL_COUNTER.next_serial();
                _loop
                    .state
                    .tablet
                    .tool_proximity_in(&tool, &tablet, world, focus, serial, time);
            }
        }
        ProximityState::Out => {
            _loop.state.tablet.tool_proximity_out(&tool, time);
            super::revoke::flush(_loop, time);
        }
    }
}
