// SPDX-License-Identifier: MIT OR Apache-2.0
//! Work requested by the scene on this test thread.
use std::cell::Cell;

thread_local! {
    pub(crate) static ROLES: Cell<usize> = const { Cell::new(0) };
    pub(super) static LAYOUTS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn take() -> [usize; 3] {
    [
        toolkit::theme::FULL_COMPARISONS.take(),
        ROLES.take() + toolkit::style::ROLE_RESOLUTIONS.take(),
        LAYOUTS.take(),
    ]
}
