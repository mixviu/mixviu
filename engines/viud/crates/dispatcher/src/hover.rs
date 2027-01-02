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
    /// The first press of the unbroken run on this client.
    run: Serial,
    at: Instant,
    live: bool,
    minted: bool,
}

/// Only during synchronous forwarding. The seat callback supplies the actual
/// recipient after grab routing, which can differ from the original focus.
#[derive(Clone, Copy)]
pub enum Forwarding {
    Key(KeyState, Serial),
    Button(ButtonState, Serial),
}

/// One transfer from the keyboard enter caused by a launch or first map.
/// Xwayland may only be able to deliver that enter at surface association.
struct DialogGrant {
    at: Instant,
    enter: Option<Serial>,
    owner: DialogOwner,
}

enum DialogOwner {
    Wayland(ClientId),
    X11 { window: u32, base: u32 },
}

impl DialogOwner {
    fn accepts(&self, client: &ClientId, x11: Option<&smithay::xwayland::X11Surface>) -> bool {
        match self {
            Self::Wayland(owner) => client == owner,
            Self::X11 { base, .. } => x11.and_then(|w| w.x_client_base()) == Some(*base),
        }
    }
}

#[derive(Default)]
pub struct Hover {
    pub target: Option<WlSurface>,
    pub pending: Option<Instant>,
    pub forwarding: Option<Forwarding>,
    pub last_press: Option<Press>,
    dialog: Option<DialogGrant>,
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
        self.dialog = None;
    }

    pub fn clear_dialog(&mut self) {
        self.dialog = None;
    }

    pub fn grant_dialog(
        &mut self,
        window: &smithay::desktop::Window,
        enter: Option<Serial>,
        at: Instant,
    ) {
        let owner = if let Some(x11) = window.x11_surface() {
            x11.x_client_base().map(|base| DialogOwner::X11 {
                window: x11.window_id(),
                base,
            })
        } else {
            window
                .toplevel()
                .and_then(|top| top.wl_surface().client())
                .map(|client| DialogOwner::Wayland(client.id()))
        };
        self.dialog = owner.map(|owner| DialogGrant { at, enter, owner });
    }

    pub(crate) fn dialog_associated(&mut self, id: u32, serial: Serial) {
        if let Some(grant) = &mut self.dialog
            && grant.enter.is_none()
            && matches!(grant.owner, DialogOwner::X11 { window, .. } if window == id)
        {
            grant.enter = Some(serial);
        }
    }

    pub fn permits_dialog(&self, enter: Serial, now: Instant) -> bool {
        self.dialog.as_ref().is_some_and(|grant| {
            grant.enter == Some(enter)
                && now.duration_since(grant.at) < policy::window::ACTIVATION_MAX_AGE
        })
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
        let run = self
            .last_press
            .as_ref()
            .filter(|press| press.client == client)
            .map_or(serial, |press| press.run);
        self.last_press = Some(Press {
            client,
            x11,
            serial,
            run,
            at: Instant::now(),
            live: true,
            minted: false,
        });
    }

    /// A Human button press that reached no client, such as one on a title bar
    /// the compositor draws, ends the run: nothing mints from the older press,
    /// and a launch minted from it stays cancelled. A delivered press has just
    /// left a record with this serial, which stays as it is.
    pub fn stray_press(&mut self, serial: Serial) {
        if let Some(press) = &mut self.last_press
            && press.serial != serial
        {
            press.run = serial;
            press.minted = true;
        }
    }

    pub fn permits_map(&self, focus: &WlSurface, x11: Option<u32>, enter: Serial) -> bool {
        self.last_press.as_ref().is_some_and(|press| {
            press.live
                && press.at.elapsed() <= MAP_PRESS_AGE
                && press.serial.is_no_older_than(&enter)
                && press.x11 == x11
                && focus.client().is_some_and(|c| c.id() == press.client)
        })
    }

    /// Whether every press since `serial` went to `client`. A press on another
    /// client cancels the launch for good, even if `client` is pressed again.
    pub fn launch_press(&self, serial: Serial, client: &ClientId) -> bool {
        self.last_press.as_ref().is_some_and(|press| {
            press.client == *client
                && press.serial.is_no_older_than(&serial)
                && serial.is_no_older_than(&press.run)
        })
    }

    fn take_launch_press(&mut self, owner: &ClientId) -> Option<Serial> {
        let press = self.last_press.as_mut().filter(|press| {
            !press.minted
                && press.live
                && press.client == *owner
                && press.at.elapsed() <= MAP_PRESS_AGE
        })?;
        press.minted = true;
        Some(press.serial)
    }

    /// Whether this press is the newest one, on any client.
    pub fn newest_press(&self, serial: Serial) -> bool {
        self.last_press
            .as_ref()
            .is_some_and(|press| press.live && press.serial == serial)
    }

    pub(crate) fn prune(&mut self, display: &DisplayHandle) {
        // Expire short-lived map authority while keeping the newest recipient
        // available to decide a pending launch grant.
        if let Some(press) = &mut self.last_press
            && press.live
            && (press.at.elapsed() > MAP_PRESS_AGE
                || display
                    .backend_handle()
                    .get_client_data(press.client.clone())
                    .is_err())
        {
            press.live = false;
        }
    }

    pub(crate) fn forget_x11(&mut self, window: u32) {
        if let Some(grant) = &self.dialog
            && matches!(grant.owner, DialogOwner::X11 { window: id, .. } if id == window)
        {
            self.dialog = None;
        }
        if let Some(press) = &mut self.last_press
            && press.x11 == Some(window)
        {
            press.live = false;
        }
    }
}

impl crate::state::Dispatch {
    pub fn mint_launch_token(&mut self, owner: ClientId) -> Option<String> {
        use protocols::xdg::activation::request::{ActivationGrant, LaunchGrant};
        use smithay::wayland::xdg_activation::XdgActivationTokenData;

        let serial = self.hover.take_launch_press(&owner)?;
        crate::wayland::xdg::activation::dispatch::wire::prune_tokens(self);
        let data = XdgActivationTokenData {
            client_id: Some(owner.clone()),
            ..Default::default()
        };
        data.user_data.insert_if_missing_threadsafe(|| {
            ActivationGrant::launch(LaunchGrant {
                serial,
                owner,
                lock_generation: self.session_lock.generation(),
            })
        });
        let (token, _) = self
            .xdg_activation
            .xdg_activation
            .create_external_token(data);
        Some(token.clone().into())
    }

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
        if bound && human {
            let x11 = x11_wm::focus::indexed(surface);
            // Cancel at delivery. Looking at just the latest press would let
            // a return to this client revive a cancelled transfer.
            if matches!(
                edge,
                Forwarding::Key(KeyState::Pressed, _) | Forwarding::Button(ButtonState::Pressed, _)
            ) && let Some(grant) = &self.hover.dialog
                && !grant.owner.accepts(&client.id(), x11.as_ref())
            {
                self.hover.clear_dialog();
            }
            self.hover
                .delivered(human, client.id(), x11.map(|w| w.window_id()));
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

#[test]
fn launch_press_mints_once_and_outlives_map_prune_until_lock() {
    use smithay::reexports::wayland_server::Display;
    use std::{os::unix::net::UnixStream, sync::Arc};
    let display = Display::<()>::new().unwrap();
    let (stream, _peer) = UnixStream::pair().unwrap();
    let owner = display
        .handle()
        .insert_client(stream, Arc::new(()))
        .unwrap()
        .id();
    let serial = Serial::from(1);
    let next = Serial::from(2);
    let mut hover = Hover {
        forwarding: Some(Forwarding::Key(KeyState::Pressed, serial)),
        ..Default::default()
    };
    hover.delivered(true, owner.clone(), None);
    assert_eq!(hover.take_launch_press(&owner), Some(serial));
    assert_eq!(hover.take_launch_press(&owner), None);
    hover.forwarding = Some(Forwarding::Key(KeyState::Pressed, next));
    hover.delivered(true, owner.clone(), None);
    assert!(hover.newest_press(next) && !hover.newest_press(serial));
    assert_eq!(hover.take_launch_press(&owner), Some(next));
    hover.last_press.as_mut().unwrap().at -= MAP_PRESS_AGE + Duration::from_nanos(1);
    hover.prune(&display.handle());
    assert!(hover.launch_press(serial, &owner));
    assert!(hover.launch_press(next, &owner));
    assert_eq!(hover.take_launch_press(&owner), None);
    hover.lock();
    assert!(!hover.launch_press(serial, &owner));
}

#[test]
fn a_press_on_another_client_cancels_a_launch_for_good() {
    use smithay::reexports::wayland_server::Display;
    use std::{os::unix::net::UnixStream, sync::Arc};
    let display = Display::<()>::new().unwrap();
    let mut peers = Vec::new();
    let mut client = || {
        let (stream, peer) = UnixStream::pair().unwrap();
        peers.push(peer);
        display
            .handle()
            .insert_client(stream, Arc::new(()))
            .unwrap()
            .id()
    };
    let (owner, other) = (client(), client());
    let mut hover = Hover::default();
    let press = |hover: &mut Hover, to: &ClientId, serial: u32| {
        let serial = Serial::from(serial);
        hover.forwarding = Some(Forwarding::Button(ButtonState::Pressed, serial));
        hover.delivered(true, to.clone(), None);
        serial
    };
    let first = press(&mut hover, &owner, 1);
    assert!(hover.launch_press(first, &owner));
    press(&mut hover, &owner, 2);
    assert!(hover.launch_press(first, &owner));
    press(&mut hover, &other, 3);
    assert!(!hover.launch_press(first, &owner));
    let again = press(&mut hover, &owner, 4);
    assert!(!hover.launch_press(first, &owner));
    assert!(hover.launch_press(again, &owner));
}

#[test]
fn a_press_that_reaches_no_client_ends_the_run() {
    use smithay::reexports::wayland_server::Display;
    use std::{os::unix::net::UnixStream, sync::Arc};
    let display = Display::<()>::new().unwrap();
    let (stream, _peer) = UnixStream::pair().unwrap();
    let owner = display
        .handle()
        .insert_client(stream, Arc::new(()))
        .unwrap()
        .id();
    let mut hover = Hover::default();
    let press = |hover: &mut Hover, serial: u32| {
        let serial = Serial::from(serial);
        hover.forwarding = Some(Forwarding::Button(ButtonState::Pressed, serial));
        hover.delivered(true, owner.clone(), None);
        serial
    };
    let first = press(&mut hover, 1);
    hover.stray_press(Serial::from(2));
    assert!(!hover.launch_press(first, &owner));
    assert_eq!(hover.take_launch_press(&owner), None);
    let again = press(&mut hover, 3);
    hover.stray_press(again); // The same press, delivered.
    assert!(!hover.launch_press(first, &owner));
    assert!(hover.launch_press(again, &owner));
    assert_eq!(hover.take_launch_press(&owner), Some(again));
}
