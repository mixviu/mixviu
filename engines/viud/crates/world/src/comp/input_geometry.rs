// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Applied client shape notifications for stationary pointer reconciliation.
//! No buffer identity, damage or commit counter: unchanged repaints are quiet.
//! Close saves read the last shape seen while the window was drawn.

use std::sync::Mutex;

use smithay::desktop::{Space, Window};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::seat::WaylandFocus;

use super::CompState;

impl CompState {
    /// Observe applied geometry through the same commit hook in viud and testkit.
    pub fn observe_committed_window(
        &mut self,
        space: &mut Space<Window>,
        window: &Window,
        surface: &WlSurface,
    ) {
        let resized = window
            .toplevel()
            .is_some_and(|top| top.wl_surface() == surface)
            && super::geometry::apply_floating_minimum(self, space, window);
        if observe(window) || resized {
            self.mark_input_geometry_dirty();
        }
    }

    pub fn mark_input_geometry_dirty(&mut self) {
        self.input_geometry_dirty = true;
    }

    pub fn input_geometry_dirty(&self) -> bool {
        self.input_geometry_dirty
    }

    pub fn clear_input_geometry_dirty(&mut self) {
        self.input_geometry_dirty = false;
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Shape {
    drawn: bool,
    geometry: Rectangle<i32, Logical>,
    root_destination: Option<Size<i32, Logical>>,
    bounds: Rectangle<i32, Logical>,
    decorated: bool,
}

#[derive(Default)]
struct Observed(Mutex<Observation>);

#[derive(Default)]
struct Observation {
    shape: Option<Shape>,
    last_drawn: Option<LastDrawn>,
}

/// What a window looked like when it was last drawn, relative to its surface.
#[derive(Clone, Copy)]
pub(crate) struct LastDrawn {
    geometry: Rectangle<i32, Logical>,
    bounds: Rectangle<i32, Logical>,
}

impl LastDrawn {
    pub(crate) fn size(self) -> Size<i32, Logical> {
        self.geometry.size
    }

    /// The bounds as `Space::element_bbox` gave them, for a window at `location`.
    pub(crate) fn bounds_at(self, location: Point<i32, Logical>) -> Rectangle<i32, Logical> {
        Rectangle::new(
            self.bounds.loc + location - self.geometry.loc,
            self.bounds.size,
        )
    }
}

pub(crate) fn last_drawn(window: &Window) -> Option<LastDrawn> {
    window
        .user_data()
        .get::<Observed>()?
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .last_drawn
}

/// Called only after the commit drain applies the root's state and bbox.
/// Pending synchronised-child state cannot stand in for the applied root.
fn observe(window: &Window) -> bool {
    let shape = Shape {
        drawn: protocols::window::ident::is_drawn(window),
        geometry: window.geometry(),
        root_destination: window
            .wl_surface()
            .as_deref()
            .and_then(crate::surface::interface::core::hit::root_dst),
        bounds: window.bbox(),
        decorated: decor::window::decorated(window),
    };
    // Window-owned state also survives an X11 surface re-association; window
    // destruction retires it without a separate cleanup table.
    window
        .user_data()
        .insert_if_missing_threadsafe(Observed::default);
    let Some(observed) = window.user_data().get::<Observed>() else {
        return false;
    };
    let mut previous = observed.0.lock().unwrap_or_else(|error| error.into_inner());
    if previous.shape.as_ref() == Some(&shape) {
        return false;
    }
    if shape.drawn {
        previous.last_drawn = Some(LastDrawn {
            geometry: shape.geometry,
            bounds: shape.bounds,
        });
    }
    previous.shape = Some(shape);
    true
}
