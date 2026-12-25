// SPDX-License-Identifier: MIT OR Apache-2.0
//! The presses the window shortcuts (Super/Alt + button) take, so no client
//! sees the release of a press it never got.
//!
//! Each taken press is held by its device and button until that device
//! releases that button. Another device's press or release of the same button
//! never erases it, and a refused press erases only its own device's stale
//! count: the same device pressing the same button again proves its last
//! release was lost.

use std::collections::BTreeMap;

type Key = (String, u32);

#[derive(Debug, Default)]
pub struct ShortcutPresses {
    taken: BTreeMap<Key, u32>,
    drag: Option<Key>,
}

impl ShortcutPresses {
    /// A press while a shortcut move or resize owns the pointer: the drag
    /// takes it. True when it is the drag's own button again (a second
    /// device, or a release that was lost), which ends the drag.
    pub fn press_in_drag(&mut self, device: &str, button: u32, own: u32) -> bool {
        *self.taken.entry((device.to_owned(), button)).or_default() += 1;
        let ends = own == button;
        if ends {
            self.drag = None;
        }
        ends
    }

    /// A press outside a drag, before the shortcuts judge it. Only this
    /// device's count for this button goes: its last release was lost.
    pub fn press_free(&mut self, device: &str, button: u32) {
        self.taken.remove(&(device.to_owned(), button));
    }

    /// The shortcuts took this press; `drag` when it started a move or resize.
    pub fn take(&mut self, device: &str, button: u32, drag: bool) {
        let key = (device.to_owned(), button);
        if drag {
            self.drag = Some(key.clone());
        }
        self.taken.insert(key, 1);
    }

    /// The drag ended some other way (the lock, a VT switch, its window
    /// gone). The presses it took keep their counts, so their releases still
    /// reach no client.
    pub fn end_drag(&mut self) {
        self.drag = None;
    }

    /// Forget every press: a VT switch hands the held buttons' releases to
    /// another session, so none of them will come back here.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// A release. `None` when this device has no taken press of this button
    /// outstanding: the release belongs to whoever saw the press. `Some(ends)`
    /// when it is consumed; `ends` when it releases the press that started
    /// the drag, which then ends.
    pub fn release(&mut self, device: &str, button: u32) -> Option<bool> {
        let key = (device.to_owned(), button);
        let presses = self.taken.get_mut(&key)?;
        *presses -= 1;
        if *presses == 0 {
            self.taken.remove(&key);
        }
        let ends = self.drag.as_ref() == Some(&key);
        if ends {
            self.drag = None;
        }
        Some(ends)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: u32 = 0x110;
    const RIGHT: u32 = 0x111;
    const MIDDLE: u32 = 0x112;

    /// The seat as `seat::pointer::input::window_actions` drives it, and one
    /// client that counts the presses and releases it receives per button.
    #[derive(Default)]
    struct Seat {
        presses: ShortcutPresses,
        drag: Option<u32>,
        logo: bool,
        client: BTreeMap<u32, u32>,
        lone_releases: u32,
    }

    impl Seat {
        fn press(&mut self, device: &str, button: u32) {
            if let Some(own) = self.drag {
                if self.presses.press_in_drag(device, button, own) {
                    self.drag = None;
                }
                return;
            }
            self.presses.press_free(device, button);
            // A button the client holds is Smithay's click grab: no start.
            let grabbed = self.client.values().any(|held| *held > 0);
            if self.logo && !grabbed && matches!(button, LEFT | RIGHT | MIDDLE) {
                let drag = button != RIGHT;
                self.presses.take(device, button, drag);
                if drag {
                    self.drag = Some(button);
                }
                return;
            }
            *self.client.entry(button).or_default() += 1;
        }

        fn release(&mut self, device: &str, button: u32) {
            match self.presses.release(device, button) {
                Some(true) => self.drag = None,
                Some(false) => {}
                // The shortcut grab has no focus: nobody sees the release.
                None if self.drag.is_some() => {}
                None => match self.client.get_mut(&button) {
                    Some(held) if *held > 0 => *held -= 1,
                    _ => self.lone_releases += 1,
                },
            }
        }

        fn paired(&self) -> bool {
            self.lone_releases == 0 && self.client.values().all(|held| *held == 0)
        }
    }

    #[test]
    fn another_devices_press_keeps_a_taken_menu_press() {
        for keep_logo in [true, false] {
            let mut seat = Seat {
                logo: true,
                ..Seat::default()
            };
            seat.press("mouse", RIGHT);
            seat.logo = keep_logo;
            seat.press("trackpad", RIGHT);
            seat.release("mouse", RIGHT);
            seat.release("trackpad", RIGHT);
            assert!(seat.paired(), "logo held {keep_logo}: {:?}", seat.client);
        }
    }

    #[test]
    fn a_press_taken_in_a_drag_survives_a_later_press() {
        for keep_logo in [true, false] {
            let mut seat = Seat {
                logo: true,
                ..Seat::default()
            };
            seat.press("mouse", LEFT);
            seat.press("mouse", RIGHT);
            seat.release("mouse", LEFT);
            assert_eq!(seat.drag, None);
            seat.logo = keep_logo;
            seat.press("trackpad", RIGHT);
            seat.release("mouse", RIGHT);
            seat.release("trackpad", RIGHT);
            assert!(seat.paired(), "logo held {keep_logo}: {:?}", seat.client);
        }
    }

    #[test]
    fn another_devices_release_does_not_end_the_drag() {
        let mut seat = Seat {
            logo: true,
            ..Seat::default()
        };
        // The mouse's left press went to viud's own chrome (a title bar
        // button), so nobody counted it, and the trackpad starts a move.
        seat.press("trackpad", LEFT);
        assert_eq!(seat.drag, Some(LEFT));
        seat.release("mouse", LEFT);
        assert_eq!(seat.drag, Some(LEFT), "the trackpad still drags");
        seat.release("trackpad", LEFT);
        assert_eq!(seat.drag, None);
        assert!(seat.paired(), "{:?}", seat.client);
    }

    #[test]
    fn the_same_devices_press_after_a_lost_release_reaches_the_client() {
        let mut seat = Seat {
            logo: true,
            ..Seat::default()
        };
        seat.press("mouse", RIGHT);
        // Its release is lost.
        seat.logo = false;
        seat.press("mouse", RIGHT);
        assert_eq!(seat.client.get(&RIGHT), Some(&1));
        seat.release("mouse", RIGHT);
        assert!(seat.paired(), "{:?}", seat.client);
    }

    #[test]
    fn the_drags_own_button_again_ends_it_and_takes_both_releases() {
        let mut seat = Seat {
            logo: true,
            ..Seat::default()
        };
        seat.press("mouse", LEFT);
        seat.logo = false;
        seat.press("trackpad", LEFT);
        assert_eq!(seat.drag, None);
        seat.release("mouse", LEFT);
        seat.release("trackpad", LEFT);
        seat.press("mouse", LEFT);
        seat.release("mouse", LEFT);
        assert!(seat.paired(), "{:?}", seat.client);
        assert_eq!(
            seat.client.get(&LEFT),
            Some(&0),
            "the click reached the app"
        );
    }
}
