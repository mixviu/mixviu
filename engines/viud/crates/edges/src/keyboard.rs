// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Keyboard access to the shell: output targeting, the focus cycle through
//! persistent panels, and the directive a host turns into layer-shell
//! keyboard interactivity.

use super::{Edge, OutputKey};

/// The output a keyboard action targets: the one holding the focused window,
/// else the one under the pointer. `None` when neither is known.
///
/// The shell only receives keys while one of its own panel surfaces holds the
/// keyboard, so for a key it received the focused window is that panel and
/// its output always wins. The pointer fallback serves a global route (a
/// compositor-grabbed chord fired while an application or nothing is
/// focused), whose inputs are the compositor's focus and pointer
/// observations. Named activation aims through this same seam, fed by those
/// observations.
pub fn keyboard_target_output<'a>(
    focused_window: Option<&'a OutputKey>,
    pointer: Option<&'a OutputKey>,
) -> Option<&'a OutputKey> {
    focused_window.or(pointer)
}

/// One stop of the "cycle focus through shell panels" binding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FocusStop {
    Panel(Edge),
    /// Focus returns to the application (the compositor's choice of surface).
    Application,
}

/// The next stop after `current`: each visible pinned or docked panel on the
/// output in [`Edge::ALL`] order, then the application, then round again.
/// `visible` lists those panels; a focus that is not one of them (a transient
/// panel, or nothing) starts the walk from the first.
pub fn next_focus_stop(visible: &[Edge], current: Option<Edge>) -> FocusStop {
    let next = match current.and_then(|edge| visible.iter().position(|&v| v == edge)) {
        Some(index) => visible.get(index + 1),
        None => visible.first(),
    };
    next.map_or(FocusStop::Application, |&edge| FocusStop::Panel(edge))
}

/// What the shell currently asks of keyboard focus. Hosts map it to
/// layer-shell interactivity; the model clears it from observed focus.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FocusDirective {
    /// Ordinary policy: mapped panels take focus on demand (a click).
    #[default]
    Follow,
    /// Move keyboard focus into this panel and keep it there until the
    /// directive is cleared (Escape, the cycle moving on, or focus leaving).
    Panel(Edge),
    /// Give keyboard focus back. Release ends only when the host confirms
    /// the panel no longer holds the keyboard (None after an observed Some),
    /// or when the cancelled request provably never landed. Interim None
    /// is status quo, not confirmation. A holder's release stays sticky if
    /// its host stops reporting; silence cannot prove the keyboard was freed.
    Release,
}

impl FocusDirective {
    /// One-shot native layer request for this edge. Hosts feed observed
    /// focus back to ShellModel, which ends the directive after it lands.
    pub fn keyboard_request(self, edge: Edge) -> Option<bool> {
        match self {
            Self::Panel(target) if target == edge => Some(true),
            Self::Release => Some(false),
            _ => None,
        }
    }
}

/// Shared focus membership and directives for hosts with native edge surfaces.
/// Geometry, mapping and reveal decisions stay with the panel state machines.
#[derive(Clone, Debug, Default)]
pub struct KeyboardFocus {
    pub(crate) current: Option<Edge>,
    pub(crate) reported: bool,
    pub(crate) directive: FocusDirective,
}

impl KeyboardFocus {
    pub const fn current(&self) -> Option<Edge> {
        self.current
    }
    pub const fn directive(&self) -> FocusDirective {
        self.directive
    }
    pub const fn reported(&self) -> bool {
        self.reported
    }

    /// Returns whether membership changed, for idempotent native holder reports.
    pub fn observe(&mut self, edge: Option<Edge>) -> bool {
        let previous = std::mem::replace(&mut self.current, edge);
        self.reported = true;
        self.directive = match self.directive {
            FocusDirective::Panel(target) if previous == Some(target) && edge != Some(target) => {
                FocusDirective::Follow
            }
            FocusDirective::Release if edge.is_none() && previous.is_some() => {
                FocusDirective::Follow
            }
            directive => directive,
        };
        previous != edge
    }

    pub fn request(&mut self, edge: Edge) {
        self.directive = FocusDirective::Panel(edge);
    }
    pub fn release(&mut self) {
        self.directive = self.release_directive();
    }
    /// End an ungranted request or its cancellation at the host's deadline.
    /// Hosts must stop that deadline once any grant is observed during Release.
    pub fn expire_request(&mut self) {
        self.directive = FocusDirective::Follow;
    }
    pub(crate) fn release_directive(&self) -> FocusDirective {
        // Cancel an outstanding native grant even before membership lands.
        // Otherwise Escape during entrance lets the late grant steal focus.
        if self.current.is_some() || self.directive != FocusDirective::Follow {
            FocusDirective::Release
        } else {
            FocusDirective::Follow
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_directive_table() {
        use FocusDirective::{Follow, Panel, Release};
        for (current, directive, expected) in [
            (None, Follow, Follow),
            (None, Panel(Edge::Left), Release),
            (None, Panel(Edge::Right), Release),
            (None, Release, Release),
            (Some(Edge::Left), Follow, Release),
            (Some(Edge::Left), Panel(Edge::Left), Release),
            (Some(Edge::Left), Panel(Edge::Right), Release),
            (Some(Edge::Left), Release, Release),
        ] {
            let mut focus = KeyboardFocus {
                current,
                directive,
                ..KeyboardFocus::default()
            };
            assert_eq!(
                focus.release_directive(),
                expected,
                "{current:?}/{directive:?}"
            );
            focus.release();
            assert_eq!(focus.directive(), expected);
        }
    }

    #[test]
    fn pending_grant_escape_releases_until_native_focus_leaves() {
        let mut focus = KeyboardFocus::default();
        focus.request(Edge::Top);
        // The host can report no membership while the request is in flight.
        assert!(!focus.observe(None));
        assert_eq!(focus.directive(), FocusDirective::Panel(Edge::Top));
        focus.release();
        assert_eq!(focus.directive().keyboard_request(Edge::Top), Some(false));
        focus.release();
        assert_eq!(focus.directive().keyboard_request(Edge::Top), Some(false));
        assert!(!focus.observe(None));
        assert_eq!(focus.directive().keyboard_request(Edge::Top), Some(false));
        // A late grant must not clear the cancellation.
        assert!(focus.observe(Some(Edge::Top)));
        assert_eq!(focus.directive(), FocusDirective::Release);
        assert!(!focus.observe(Some(Edge::Top)));
        assert!(focus.observe(None));
        assert_eq!(focus.directive(), FocusDirective::Follow);
    }

    #[test]
    fn observed_directive_table() {
        use FocusDirective::{Follow as F, Panel, Release as R};
        let left = Some(Edge::Left);
        let right = Some(Edge::Right);
        let l = Panel(Edge::Left);
        let r = Panel(Edge::Right);
        // Columns: Follow, Panel(Left), Panel(Right), Release.
        for (previous, next, expected) in [
            (None, None, [F, l, r, R]),
            (None, left, [F, l, r, R]),
            (None, right, [F, l, r, R]),
            (left, None, [F, F, r, F]),
            (left, left, [F, l, r, R]),
            (left, right, [F, F, r, R]),
            (right, None, [F, l, F, F]),
            (right, left, [F, l, F, R]),
            (right, right, [F, l, r, R]),
        ] {
            for (directive, expected) in [F, l, r, R].into_iter().zip(expected) {
                let mut focus = KeyboardFocus {
                    current: previous,
                    directive,
                    ..KeyboardFocus::default()
                };
                assert_eq!(focus.observe(next), previous != next);
                assert_eq!(focus.current(), next);
                assert!(focus.reported());
                assert_eq!(focus.directive(), expected);
            }
        }
    }

    #[test]
    fn keyboard_targets_focused_window_output_else_pointer() {
        let focused = OutputKey::new("DP-1").unwrap();
        let pointer = OutputKey::new("HDMI-A-1").unwrap();
        assert_eq!(
            keyboard_target_output(Some(&focused), Some(&pointer)),
            Some(&focused)
        );
        assert_eq!(keyboard_target_output(None, Some(&pointer)), Some(&pointer));
        assert_eq!(keyboard_target_output(Some(&focused), None), Some(&focused));
        assert_eq!(keyboard_target_output(None, None), None);
    }

    #[test]
    fn next_focus_stop_walks_visible_panels_then_the_application() {
        let visible = [Edge::Left, Edge::Right];
        assert_eq!(
            next_focus_stop(&visible, None),
            FocusStop::Panel(Edge::Left)
        );
        assert_eq!(
            next_focus_stop(&visible, Some(Edge::Left)),
            FocusStop::Panel(Edge::Right)
        );
        assert_eq!(
            next_focus_stop(&visible, Some(Edge::Right)),
            FocusStop::Application
        );
        // A transient panel is not a stop: the walk starts from the first.
        assert_eq!(
            next_focus_stop(&visible, Some(Edge::Bottom)),
            FocusStop::Panel(Edge::Left)
        );
        assert_eq!(
            next_focus_stop(&[], Some(Edge::Top)),
            FocusStop::Application
        );
    }
}
