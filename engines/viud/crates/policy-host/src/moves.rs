// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Holds back window positions while a person drags or resizes a window.
//!
//! A drag moves the registry revision on every frame, and each pass publishes
//! one `props.changed` record per moved leaf to every subscriber: 120 passes a
//! second, six records each, on a 120 Hz output. While a drag runs, changes
//! that are only the dragged window's geometry publish at most once per [`INTERVAL`]. The
//! caller keeps its baseline when a pass is held, so the next record runs from
//! the last published value to the newest one.
//!
//! The first move, the last one, and any pass that has something else to say
//! publish at once. Other windows are never held: an agent may move one while a
//! person drags another.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use comp_model::observation::PendingPropChanges;
use comp_model::snapshot::surface_key;

/// The shortest time between two geometry publications of one drag.
pub const INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Default)]
pub struct MoveHold {
    /// When this drag last published.
    published: Option<Instant>,
    /// When the held changes must publish; `Some` only while some are held.
    due: Option<Instant>,
    /// The causes noted for held paths. The engine clears its notes after
    /// every pass, held or not.
    causes: BTreeMap<String, &'static str>,
}

impl MoveHold {
    /// When the loop must turn again, if changes are held.
    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }

    /// Whether held changes must be looked at now, though the registry has not
    /// moved: their time has come, the drag is over, or (`alone` is false) the
    /// pass publishes another record, which they must not trail.
    pub fn owes(&self, grab: Option<u64>, alone: bool, now: Instant) -> bool {
        self.due
            .is_some_and(|due| grab.is_none() || !alone || due <= now)
    }

    /// The cause noted for `path` in a pass that was held.
    pub fn cause(&self, path: &str) -> Option<&'static str> {
        self.causes.get(path).copied()
    }

    /// Whether to hold `changes` back while window `grab` is dragged. `alone`:
    /// the pass has no other record to publish. On `true` the caller publishes
    /// no change and keeps its baseline; on `false` it publishes them all.
    pub fn hold(
        &mut self,
        changes: &PendingPropChanges,
        grab: Option<u64>,
        alone: bool,
        now: Instant,
    ) -> bool {
        let Some(grab) = grab else {
            *self = Self::default();
            return false;
        };
        let key = surface_key(grab);
        let next = self.published.map(|at| at + INTERVAL);
        if let Some(next) = next.filter(|next| now < *next)
            && alone
            && !changes.is_empty()
            && changes.keys().all(|path| window_geometry(path, &key))
        {
            self.due = Some(next);
            // Replaced, not merged: the baseline has not moved, so `changes`
            // holds everything held so far.
            self.causes = changes
                .iter()
                .map(|(path, (_, _, cause))| (path.clone(), *cause))
                .collect();
            return true;
        }
        self.due = None;
        self.causes.clear();
        if changes.keys().any(|path| window_geometry(path, &key)) {
            self.published = Some(now);
        }
        false
    }

    /// Forget everything: nobody watches any more.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// `windows.<key>.<leaf>` and `surfaces.<key>.<leaf>` where the leaf is a
/// position or a size, of the content or (`window_*`) of the whole frame.
fn window_geometry(path: &str, key: &str) -> bool {
    let mut parts = path.split('.');
    matches!(parts.next(), Some("windows" | "surfaces"))
        && parts.next() == Some(key)
        && matches!(
            parts.next(),
            Some(
                "x" | "y"
                    | "width"
                    | "height"
                    | "window_x"
                    | "window_y"
                    | "window_width"
                    | "window_height"
                    | "float_geometry"
            )
        )
        && parts.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use comp_model::observation::{PropValue, queue_prop_change};

    fn moved(path: &str, x: f32) -> PendingPropChanges {
        let mut changes = PendingPropChanges::new();
        let (old, new) = (PropValue::F32(0.0), PropValue::F32(x));
        queue_prop_change(&mut changes, path.into(), old, new, "comp.window");
        changes
    }

    #[test]
    fn a_drag_publishes_its_first_move_then_once_per_interval() {
        let mut hold = MoveHold::default();
        let start = Instant::now();
        let mut published = 0;
        // One second of a 120 Hz drag.
        for frame in 0..120u32 {
            let now = start + Duration::from_micros(8_333) * frame;
            let held = hold.hold(
                &moved("windows.s3.x", frame as f32 + 1.0),
                Some(3),
                true,
                now,
            );
            assert!(frame != 0 || !held, "the first move goes at once");
            assert_eq!(held, hold.deadline().is_some());
            published += u32::from(!held);
        }
        assert!((9..=11).contains(&published), "{published} in one second");
    }

    #[test]
    fn a_pointer_that_stops_mid_drag_still_publishes_where_the_window_is() {
        let mut hold = MoveHold::default();
        let start = Instant::now();
        assert!(!hold.hold(&moved("windows.s3.x", 1.0), Some(3), true, start));
        let held_at = start + Duration::from_millis(8);
        assert!(hold.hold(&moved("windows.s3.x", 2.0), Some(3), true, held_at));
        assert!(!hold.owes(Some(3), true, held_at));
        assert_eq!(hold.deadline(), Some(start + INTERVAL));
        // The timer fires with no further registry change.
        let due = start + INTERVAL;
        assert!(hold.owes(Some(3), true, due));
        assert!(!hold.hold(&moved("windows.s3.x", 2.0), Some(3), true, due));
        assert_eq!(hold.deadline(), None);
        assert!(
            !hold.owes(Some(3), true, due),
            "a fired timer leaves nothing owed"
        );
    }

    #[test]
    fn the_release_publishes_the_last_position_at_once() {
        let mut hold = MoveHold::default();
        let start = Instant::now();
        assert!(!hold.hold(&moved("windows.s3.x", 1.0), Some(3), true, start));
        let now = start + Duration::from_millis(8);
        assert!(hold.hold(&moved("windows.s3.x", 2.0), Some(3), true, now));
        assert!(hold.owes(None, true, now));
        assert!(!hold.hold(&moved("windows.s3.x", 2.0), None, true, now));
        assert_eq!(hold.deadline(), None);
    }

    #[test]
    fn a_command_or_glide_is_never_held() {
        let mut hold = MoveHold::default();
        let start = Instant::now();
        for frame in 0..10 {
            let now = start + Duration::from_millis(8) * frame;
            assert!(!hold.hold(&moved("windows.s3.x", 1.0), None, true, now));
        }
    }

    #[test]
    fn any_other_change_flushes_the_held_position_with_it() {
        let mut hold = MoveHold::default();
        let start = Instant::now();
        assert!(!hold.hold(&moved("windows.s3.x", 1.0), Some(3), true, start));
        let now = start + Duration::from_millis(8);
        let mut changes = moved("windows.s3.x", 2.0);
        assert!(hold.hold(&changes, Some(3), true, now));
        let (old, new) = (PropValue::Bool(true), PropValue::Bool(false));
        queue_prop_change(
            &mut changes,
            "windows.s4.focused".into(),
            old,
            new,
            "wayland.focus",
        );
        assert!(!hold.hold(&changes, Some(3), true, now));
        assert_eq!(hold.deadline(), None);
    }

    #[test]
    fn another_window_moved_during_a_drag_is_never_held() {
        let mut hold = MoveHold::default();
        let start = Instant::now();
        assert!(!hold.hold(&moved("windows.s3.x", 1.0), Some(3), true, start));
        for frame in 1..10 {
            let now = start + Duration::from_millis(8) * frame;
            let mut changes = moved("windows.s3.x", 2.0);
            changes.extend(moved("windows.s4.x", frame as f32));
            assert!(!hold.hold(&changes, Some(3), true, now));
        }
    }

    #[test]
    fn another_record_in_the_pass_takes_the_held_position_with_it() {
        let mut hold = MoveHold::default();
        let start = Instant::now();
        assert!(!hold.hold(&moved("windows.s3.x", 1.0), Some(3), true, start));
        let now = start + Duration::from_millis(8);
        assert!(hold.hold(&moved("windows.s3.x", 2.0), Some(3), true, now));
        assert!(
            hold.owes(Some(3), false, now),
            "even if the registry is quiet"
        );
        assert!(!hold.hold(&moved("windows.s3.x", 2.0), Some(3), false, now));
        assert_eq!(hold.deadline(), None);
    }

    #[test]
    fn a_held_change_keeps_its_cause_until_it_is_published() {
        let mut hold = MoveHold::default();
        let start = Instant::now();
        assert!(!hold.hold(&moved("windows.s3.x", 1.0), Some(3), true, start));
        assert_eq!(hold.cause("windows.s3.x"), None);
        let now = start + Duration::from_millis(8);
        assert!(hold.hold(&moved("windows.s3.x", 2.0), Some(3), true, now));
        assert_eq!(hold.cause("windows.s3.x"), Some("comp.window"));
        assert!(!hold.hold(&moved("windows.s3.x", 2.0), Some(3), true, start + INTERVAL));
        assert_eq!(hold.cause("windows.s3.x"), None);
    }

    #[test]
    fn a_window_dragged_back_to_where_it_was_owes_nothing() {
        let mut hold = MoveHold::default();
        let start = Instant::now();
        assert!(!hold.hold(&moved("windows.s3.x", 1.0), Some(3), true, start));
        let now = start + Duration::from_millis(8);
        assert!(hold.hold(&moved("windows.s3.x", 2.0), Some(3), true, now));
        assert!(!hold.hold(&PendingPropChanges::new(), Some(3), true, now));
        assert_eq!(hold.deadline(), None);
    }

    #[test]
    fn only_window_and_surface_geometry_counts() {
        for path in [
            "windows.s3.x",
            "windows.s3.height",
            "windows.s3.window_x",
            "windows.s3.window_height",
            "windows.s3.float_geometry",
            "surfaces.s3.y",
        ] {
            assert!(window_geometry(path, "s3"), "{path}");
        }
        for path in [
            "windows.s3",
            "windows.s30.x",
            "surfaces.s4.x",
            "windows.s3.visible",
            "outputs.o_a.width",
            "surfaces.s3.occlusion.x",
            "stack",
        ] {
            assert!(!window_geometry(path, "s3"), "{path}");
        }
    }
}
