// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The compositor's dispatch layer: the calloop event-loop data (`Wire`), the
//! concrete `Dispatch` state that hosts every smithay handler impl, the Wayland
//! global factories, and the X11 window-manager hooks.

#[macro_use]
extern crate model;

pub mod exit_capture;
pub mod frame;
pub mod hover;
pub mod idle;
pub mod idle_inhibit;
pub mod protocol_input;
pub mod state;
pub mod wayland;
pub mod window_actions;
pub mod wire;
pub mod xwm;
