// SPDX-License-Identifier: MIT OR Apache-2.0
//! Work requested by the scene on this test thread.
use std::cell::Cell;
pub(super) use viu::flex::text::LAYOUTS;

thread_local! {
    pub(crate) static ROLES: Cell<usize> = const { Cell::new(0) };
    pub(super) static SCENE_LAYOUTS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn take() -> [usize; 4] {
    #[cfg(debug_assertions)]
    let (comparisons, toolkit_roles) = (
        toolkit::theme::FULL_COMPARISONS.take(),
        toolkit::style::ROLE_RESOLUTIONS.take(),
    );
    #[cfg(not(debug_assertions))]
    let (comparisons, toolkit_roles) = (0, 0);
    [
        comparisons,
        ROLES.take() + toolkit_roles,
        LAYOUTS.take(),
        SCENE_LAYOUTS.take(),
    ]
}
