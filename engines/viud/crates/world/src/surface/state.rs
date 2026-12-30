// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use ui_surface::UiSurfaces;

pub struct SurfaceState {
    // The wgpu GPU context is shared driver data (kernel `UI_CONTEXT`), not
    // per-world. This world owns only its registry, built lazily from it.
    pub registry: Option<Box<dyn UiSurfaces>>,

    pub test_dmabuf_done: bool,
    pub test_example_done: bool,
}

impl Default for SurfaceState {
    fn default() -> Self {
        Self::new()
    }
}

impl SurfaceState {
    pub fn new() -> Self {
        Self {
            registry: None,
            test_dmabuf_done: false,
            test_example_done: false,
        }
    }
}
