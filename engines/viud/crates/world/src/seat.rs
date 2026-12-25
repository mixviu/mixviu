// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
pub mod gesture;
pub mod pointer;
pub mod system;

/// Timestamp for an input event the compositor produces itself: the one seat
/// time base, `dispatcher::state::event_time_ms`, which the dispatcher's own
/// synthesized events use too.
pub fn event_time_ms() -> u32 {
    dispatcher::state::event_time_ms()
}
