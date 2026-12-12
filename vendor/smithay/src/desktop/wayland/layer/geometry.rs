// SPDX-License-Identifier: MIT
//! Pure layer placement, shared with the compositor's edge regression tests.

use std::num::Saturating;

/// Reserve horizontal panels before side panels, then place overlays.
pub(super) fn arrangement_order(exclusive: bool, horizontal: bool) -> u8 {
    match (exclusive, horizontal) {
        (true, true) => 0,
        (true, false) => 1,
        (false, _) => 2,
    }
}

/// Rectangles are [x, y, width, height]; anchors and margins are top/right/bottom/left.
pub(super) fn layer_geometry(
    output: [i32; 4],
    zone: [i32; 4],
    anchor: [bool; 4],
    requested: [i32; 2],
    margin: [i32; 4],
    ignore_zone: bool,
) -> [i32; 4] {
    let [top, right, bottom, left] = anchor;
    let [mt, mr, mb, ml] = margin.map(Saturating);
    let [mut x, y, mut w, h] = (if ignore_zone { output } else { zone }).map(Saturating);
    // A horizontal panel spans the output even when a side reserves space.
    // This also covers pinned (non-exclusive) top and bottom panels.
    if left && right && (top != bottom) {
        x = Saturating(output[0]);
        w = Saturating(output[2]);
    }
    let w = w - if left { ml } else { Saturating(0) }
        - if right { mr } else { Saturating(0) };
    let h = h - if top { mt } else { Saturating(0) }
        - if bottom { mb } else { Saturating(0) };
    let [mut width, mut height] = requested.map(Saturating);
    width = width.min(w);
    height = height.min(h);
    if width.0 == 0 {
        width.0 = w.0 / 2;
    }
    if height.0 == 0 {
        height.0 = h.0 / 2;
    }
    if left && right {
        width = w;
    }
    if top && bottom {
        height = h;
    }
    let x = if left {
        x + ml
    } else if right {
        x + (w - width)
    } else {
        x + Saturating(w.0 / 2 - width.0 / 2)
    };
    let y = if top {
        y + mt
    } else if bottom {
        y + (h - height)
    } else {
        y + Saturating(h.0 / 2 - height.0 / 2)
    };
    [x.0, y.0, width.0.max(0), height.0.max(0)]
}
