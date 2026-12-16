// SPDX-License-Identifier: MIT OR Apache-2.0
//! Human pointer edges and the cancellable, one-shot focus proposal.
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use std::time::Instant;

#[derive(Default)]
pub struct Hover {
    pub target: Option<WlSurface>,
    pub pending: Option<Instant>,
}

impl Hover {
    pub fn cancel(&mut self) {
        self.pending = None;
    }
    pub fn clear(&mut self) {
        self.cancel();
        self.target = None;
    }
}
