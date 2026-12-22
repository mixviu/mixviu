// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Initial placement of unparented Wayland windows.

use crate::x11::Area;

pub const CASCADE_STEP: i32 = 48;
const OCCUPIED_DISTANCE: u32 = 24;
const STEPS_PER_DIRECTION: i32 = 5;

/// Try the centred origin, then step down-right and up-left, stopping each
/// direction at the usable edge. Fall back to the original origin.
pub fn step_aside(
    base: (i32, i32),
    size: (i32, i32),
    usable: Area,
    occupied: &[(i32, i32)],
) -> (i32, i32) {
    let taken = |(x, y): (i32, i32)| {
        occupied.iter().any(|&(ox, oy)| {
            x.abs_diff(ox) < OCCUPIED_DISTANCE && y.abs_diff(oy) < OCCUPIED_DISTANCE
        })
    };
    if !taken(base) {
        return base;
    }
    let left = f64::from(usable.x);
    let top = f64::from(usable.y);
    let right = left + f64::from(usable.width);
    let bottom = top + f64::from(usable.height);
    for step in [CASCADE_STEP, -CASCADE_STEP] {
        for k in 1..=STEPS_PER_DIRECTION {
            let offset = k * step;
            let Some(slot) = base.0.checked_add(offset).zip(base.1.checked_add(offset)) else {
                break;
            };
            let (x, y) = (f64::from(slot.0), f64::from(slot.1));
            if x < left
                || y < top
                || x + f64::from(size.0) > right
                || y + f64::from(size.1) > bottom
            {
                break;
            }
            if !taken(slot) {
                return slot;
            }
        }
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: (i32, i32) = (318, 152);
    const SIZE: (i32, i32) = (900, 560);
    const USABLE: Area = Area {
        x: 0.0,
        y: 0.0,
        width: 1536.0,
        height: 864.0,
    };

    #[test]
    fn empty_area_keeps_the_centred_origin() {
        assert_eq!(step_aside(BASE, SIZE, USABLE, &[]), BASE);
    }

    #[test]
    fn matching_origin_steps_down_and_right() {
        assert_eq!(step_aside(BASE, SIZE, USABLE, &[BASE]), (366, 200));
    }

    #[test]
    fn occupancy_requires_both_axes_to_be_within_24_pixels() {
        assert_eq!(step_aside(BASE, SIZE, USABLE, &[(328, 142)]), (366, 200));
        for origin in [(342, 152), (318, 128), (343, 152)] {
            assert_eq!(step_aside(BASE, SIZE, USABLE, &[origin]), BASE);
        }
    }

    #[test]
    fn skips_taken_slots_and_wraps_at_the_usable_edge() {
        let occupied = [BASE, (366, 200)];
        assert_eq!(step_aside(BASE, SIZE, USABLE, &occupied), (414, 248));
        let shorter = Area {
            height: 800.0,
            ..USABLE
        };
        assert_eq!(step_aside(BASE, SIZE, shorter, &occupied), (270, 104));
    }

    #[test]
    fn a_free_base_wins_over_an_occupied_step() {
        assert_eq!(step_aside(BASE, SIZE, USABLE, &[(366, 200)]), BASE);
    }

    #[test]
    fn no_room_to_step_keeps_the_base() {
        let area = Area {
            x: 20.0,
            y: 30.0,
            width: 920.0,
            height: 580.0,
        };
        assert_eq!(step_aside((30, 40), SIZE, area, &[(30, 40)]), (30, 40));
        assert_eq!(
            step_aside((20, 30), (1200, 700), area, &[(20, 30)]),
            (20, 30)
        );
    }

    #[test]
    fn all_eleven_slots_taken_keeps_the_base() {
        let base = (300, 300);
        let size = (200, 160);
        let occupied: Vec<_> = (-5..=5).map(|k| (300 + k * 48, 300 + k * 48)).collect();
        assert_eq!(step_aside(base, size, USABLE, &occupied), base);
    }

    #[test]
    fn covering_a_smaller_window_with_a_different_origin_keeps_the_base() {
        assert_eq!(step_aside(BASE, SIZE, USABLE, &[(400, 220)]), BASE);
    }
}
