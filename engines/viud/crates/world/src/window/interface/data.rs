// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use smithay::utils::{Logical, Point, Rectangle, Size};
use uuid::Uuid;

pub struct WindowData {
    pub uuid: Uuid,
}

/// Present in a toplevel `wl_surface`'s data_map when the selection toolbar's
/// Shift-close asked that this window leave NO placeholder on destroy.
/// Rides the surface (like `WindowData`) instead of the `Placeholder` record so
/// the record stays pure and the mark can never reach persistence.
pub struct DiscardPlaceholder;

/// Set on a window while it is fullscreen. Holds the world geometry to
/// restore to once fullscreen is cleared. Stored in the window's `user_data`
/// inside a `RefCell<Option<..>>` so it can be toggled through a shared ref.
#[derive(Clone, Copy, Debug)]
pub struct WindowFullscreen {
    pub restore_loc: Point<i32, Logical>,
    pub restore_size: Size<i32, Logical>,
    /// The usable area of the output the window went full screen on: what
    /// `restore_loc` was placed against. `None` when that was never known.
    pub usable: Option<Rectangle<i32, Logical>>,
}
