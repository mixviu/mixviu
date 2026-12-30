// SPDX-License-Identifier: MIT OR Apache-2.0
//! Human focus policy. Pointer edges and map authority have independent lifetimes.
use smithay::backend::input::{ButtonState, KeyState};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::Serial;
use std::time::{Duration, Instant};

const MAP_PRESS_AGE: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq)]
pub struct Press {
    client: ClientId,
    x11: Option<u32>,
    serial: Serial,
    at: Instant,
}

/// Only during synchronous forwarding. The seat callback supplies the actual
/// recipient after grab routing, which can differ from the original focus.
#[derive(Clone, Copy)]
pub enum Forwarding {
    Key(KeyState, Serial),
    Button(ButtonState, Serial),
}

#[derive(Default)]
pub struct Hover {
    pub target: Option<WlSurface>,
    pub pending: Option<Instant>,
    pub forwarding: Option<Forwarding>,
    pub last_press: Option<Press>,
}

impl Hover {
    pub fn cancel(&mut self) {
        self.pending = None;
    }
    pub fn clear(&mut self) {
        self.cancel();
        self.target = None;
    }

    pub fn lock(&mut self) {
        self.clear();
        self.last_press = None;
    }

    fn delivered(&mut self, human: bool, client: ClientId, x11: Option<u32>) {
        if !human {
            return;
        }
        let Some(
            Forwarding::Key(KeyState::Pressed, serial)
            | Forwarding::Button(ButtonState::Pressed, serial),
        ) = self.forwarding
        else {
            return;
        };
        self.last_press = Some(Press {
            client,
            x11,
            serial,
            at: Instant::now(),
        });
    }

    pub fn permits_map(&self, focus: &WlSurface, x11: Option<u32>, enter: Serial) -> bool {
        self.last_press.as_ref().is_some_and(|press| {
            press.at.elapsed() <= MAP_PRESS_AGE
                && press.serial.is_no_older_than(&enter)
                && press.x11 == x11
                && focus.client().is_some_and(|c| c.id() == press.client)
        })
    }

    pub(crate) fn prune(&mut self, display: &DisplayHandle) {
        if self.last_press.as_ref().is_some_and(|press| {
            press.at.elapsed() > MAP_PRESS_AGE
                || display
                    .backend_handle()
                    .get_client_data(press.client.clone())
                    .is_err()
        }) {
            self.last_press = None;
        }
    }

    pub(crate) fn forget_x11(&mut self, window: u32) {
        if self
            .last_press
            .as_ref()
            .is_some_and(|p| p.x11 == Some(window))
        {
            self.last_press = None;
        }
    }
}

impl crate::state::Dispatch {
    pub(crate) fn note_forwarded_input(&mut self, human: bool, surface: &WlSurface) {
        let Some(edge) = self.hover.forwarding else {
            return;
        };
        if self.session_lock.phase().active() {
            return;
        }
        let Some(client) = surface.client() else {
            return;
        };
        let seat = &self.seat.seat;
        let bound = match edge {
            Forwarding::Key(..) => seat
                .get_keyboard()
                .is_some_and(|k| k.client_keyboards(&client).next().is_some()),
            Forwarding::Button(..) => seat
                .get_pointer()
                .is_some_and(|p| p.client_pointers(&client).next().is_some()),
        };
        if bound {
            self.hover.delivered(
                human,
                client.id(),
                x11_wm::focus::indexed(surface).map(|w| w.window_id()),
            );
        }
    }
}

#[test]
fn map_press_tracks_only_the_latest_delivered_human_press() {
    use smithay::reexports::wayland_server::Display;
    use std::{os::unix::net::UnixStream, sync::Arc};
    let display = Display::<()>::new().unwrap();
    let (a, _peer_a) = UnixStream::pair().unwrap();
    let (b, _peer_b) = UnixStream::pair().unwrap();
    let a = display.handle().insert_client(a, Arc::new(())).unwrap();
    let b = display.handle().insert_client(b, Arc::new(())).unwrap();
    let first = Serial::from(1);
    let next = Serial::from(2);
    let mut policy = Hover {
        forwarding: Some(Forwarding::Key(KeyState::Pressed, first)),
        ..Default::default()
    };
    policy.delivered(true, a.id(), None);
    let press = policy.last_press.clone().expect("key press");
    assert_eq!(press.client, a.id());
    assert_eq!(press.serial, first);
    for (human, edge) in [
        (true, Some(Forwarding::Key(KeyState::Released, next))),
        (true, Some(Forwarding::Button(ButtonState::Released, next))),
        (true, None), // motion
        (false, Some(Forwarding::Button(ButtonState::Pressed, next))),
    ] {
        policy.forwarding = edge;
        policy.delivered(human, b.id(), None);
        assert_eq!(policy.last_press.as_ref(), Some(&press));
    }
    policy.forwarding = Some(Forwarding::Button(ButtonState::Pressed, next));
    policy.delivered(true, b.id(), Some(42));
    let replaced = policy.last_press.as_ref().unwrap();
    assert_eq!(replaced.client, b.id());
    assert_eq!(replaced.serial, next);
    policy.lock();
    assert!(policy.last_press.is_none());
}
