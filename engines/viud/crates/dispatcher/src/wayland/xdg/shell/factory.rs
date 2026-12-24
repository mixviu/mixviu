// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::state::DispatchWire;
use protocols::xdg::shell::state::XDGShell;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::WmCapabilities;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_wm_base::XdgWmBase;
use smithay::reexports::wayland_server::{DisplayHandle, GlobalDispatch};
use smithay::wayland::GlobalData;
use smithay::wayland::shell::xdg::XdgShellState;

pub fn new<I>(display_handle: &DisplayHandle) -> XDGShell
where
    I: DispatchWire,
    I: GlobalDispatch<XdgWmBase, GlobalData> + 'static,
{
    // Initialize the XDG Shell protocol.
    // Side-effect: Triggers window mapping/unmapping. When a client requests a new Toplevel,
    // it dispatches an event in your XDG delegate to assign the window a position in the `Space`.
    //
    // xdg-shell clients use this list to choose which controls to draw.
    let xdg_shell_state = XdgShellState::new_with_capabilities::<I>(
        display_handle,
        [
            WmCapabilities::Fullscreen,
            WmCapabilities::Maximize,
            WmCapabilities::Minimize,
            WmCapabilities::WindowMenu,
        ],
    );
    XDGShell {
        state: xdg_shell_state,
    }
}
