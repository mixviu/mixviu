// SPDX-License-Identifier: MIT OR Apache-2.0
//! Forward a real Dopus offer to another hosted app. Send distinct objects
//! to the two data devices on the target's connection, as the compositor does.
use super::*;
use wayland_server::Resource;

#[derive(Default)]
pub(super) struct Relay {
    pub child: Option<wl_surface::WlSurface>,
    pub keyboards: Vec<s::wl_keyboard::WlKeyboard>,
    pub devices: Vec<(seat::WlSeat, device::WlDataDevice)>,
    pub callbacks: Vec<s::wl_callback::WlCallback>,
    selections: Vec<offer::WlDataOffer>,
    offers: Vec<offer::WlDataOffer>,
    accepted: Option<bool>,
    chosen: Option<offer::WlDataOffer>,
    stalled: Option<File>,
    timed_out: bool,
    finished: bool,
    pasted: bool,
}

impl Relay {
    pub fn handle(
        &mut self,
        item: &offer::WlDataOffer,
        request: offer::Request,
        src: &source::WlDataSource,
    ) {
        match request {
            offer::Request::Accept { serial, mime_type } => {
                if serial == 44 {
                    assert!(mime_type.is_none());
                    return;
                }
                assert_eq!(serial, 45);
                assert!(self.accepted.is_none());
                self.accepted = Some(mime_type.is_some());
                if let Some(mime) = mime_type {
                    assert_eq!(mime, URI);
                }
            }
            offer::Request::SetActions {
                dnd_actions,
                preferred_action,
            } => {
                let copy = wayland_server::WEnum::Value(manager::DndAction::Copy);
                assert_eq!(dnd_actions, copy);
                assert_eq!(preferred_action, copy);
                self.chosen = Some(item.clone());
                item.action(manager::DndAction::Copy);
            }
            offer::Request::Receive { mime_type, fd } if self.selections.contains(item) => {
                assert_eq!(mime_type, TEXT);
                File::from(fd).write_all(b"still here").unwrap();
                self.pasted = true;
            }
            offer::Request::Receive { mime_type, fd } => {
                assert_eq!(mime_type, URI);
                assert_eq!(Some(item), self.chosen.as_ref());
                if matches!(
                    std::env::var("MIX_TEST_DRAG_RELAY").unwrap().as_str(),
                    "stall" | "child-close"
                ) {
                    self.stalled = Some(File::from(fd));
                } else {
                    src.send(mime_type, fd.as_fd());
                }
            }
            offer::Request::Finish => {
                assert_eq!(Some(item), self.chosen.as_ref());
                assert!(self.stalled.is_none());
                self.finished = true;
                src.dnd_finished();
            }
            offer::Request::Destroy => {
                // An unfinished transfer is cancelled on the last device's
                // destroy, even if the other device never asked for data.
                self.offers.retain(|o| o != item);
                if self.offers.is_empty() && self.stalled.is_some() && !self.timed_out {
                    self.timed_out = true;
                    src.cancelled();
                }
            }
            _ => (),
        }
    }
}

#[test]
#[ignore = "peer for two hosted apps"]
fn relay_between_apps() {
    let mode = std::env::var("MIX_TEST_DRAG_RELAY").unwrap();
    let (x, y): (f64, f64) =
        serde_json::from_str(&std::env::var("MIX_TEST_DRAG_ROW").unwrap()).unwrap();
    let mut server = Server::default();
    let state = server.0.clone();
    let mut display = Display::new().unwrap();
    let mut dh = display.handle();
    dh.create_global::<Server, wl_compositor::WlCompositor, ()>(1, ());
    dh.create_global::<Server, seat::WlSeat, ()>(5, ());
    dh.create_global::<Server, manager::WlDataDeviceManager, ()>(3, ());
    let input = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
    let sender = dh
        .insert_client(UnixStream::from(input), Arc::new(()))
        .unwrap();
    let socket = UnixStream::connect(std::env::var_os("MIX_TEST_DRAG_TARGET").unwrap()).unwrap();
    let receiver = dh.insert_client(socket, Arc::new(())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut wait = |name: &str, condition: fn(&State) -> bool| {
        loop {
            display.dispatch_clients(&mut server).unwrap();
            display.flush_clients().unwrap();
            if condition(&state.lock().unwrap()) {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {name}");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    wait("two apps and clipboard", |s| {
        s.relay.callbacks.len() == 2 && !s.relay.keyboards.is_empty() && s.pointers.len() >= 3
    });
    {
        let s = state.lock().unwrap();
        let origin = s.origin.as_ref().unwrap();
        let ptr = &s
            .pointers
            .iter()
            .find(|(seat, _)| seat.client().unwrap().id() == sender.id())
            .unwrap()
            .1;
        ptr.enter(40, origin, x, y);
        ptr.button(42, 10, LEFT, pointer::ButtonState::Pressed);
        ptr.motion(11, 1100., y);
        ptr.frame();
        s.relay.callbacks[0].done(11);
    }
    wait("start_drag", |s| s.started);
    {
        // Keep the clipboard selection alive across enter, drop and leave.
        let mut s = state.lock().unwrap();
        let surface = s.target.as_ref().unwrap();
        s.relay.keyboards[0].enter(51, surface, vec![]);
        for (_, device) in s.relay.devices.clone() {
            if device.client().unwrap().id() != receiver.id() {
                continue;
            }
            let offer = receiver
                .create_resource::<offer::WlDataOffer, _, Server>(&dh, 3, ())
                .unwrap();
            device.data_offer(&offer);
            offer.offer(TEXT.into());
            device.selection(Some(&offer));
            s.relay.selections.push(offer);

            if mode.starts_with("child-") {
                continue;
            }
            // Crossing a child surface cannot authorise the root to receive.
            let child = receiver
                .create_resource::<offer::WlDataOffer, _, Server>(&dh, 3, ())
                .unwrap();
            device.data_offer(&child);
            child.offer(URI.into());
            child.source_actions(manager::DndAction::Copy);
            device.enter(44, s.relay.child.as_ref().unwrap(), 1., 1., Some(&child));
            device.leave();
        }
    }
    let refuse = matches!(
        mode.as_str(),
        "text" | "no-handler" | "return" | "child-refuse"
    );
    let target = if mode == "return" { &sender } else { &receiver };
    let devices = {
        let mut s = state.lock().unwrap();
        let surface = if mode == "return" {
            s.origin.clone()
        } else if mode.starts_with("child-") {
            s.relay.child.clone()
        } else {
            s.target.clone()
        };
        let devices = s
            .relay
            .devices
            .iter()
            .filter(|(_, d)| d.client().unwrap().id() == target.id())
            .map(|(_, d)| d.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            devices.len(),
            if mode == "return" { 1 } else { 2 },
            "each worker needs its own device"
        );
        for device in &devices {
            let offer = target
                .create_resource::<offer::WlDataOffer, _, Server>(&dh, 3, ())
                .unwrap();
            device.data_offer(&offer);
            for mime in &s.types {
                if mode != "text" || mime == TEXT {
                    offer.offer(mime.clone());
                }
            }
            offer.source_actions(manager::DndAction::Copy);
            device.enter(45, surface.as_ref().unwrap(), 1., 1., Some(&offer));
            s.relay.offers.push(offer);
        }
        devices
    };
    wait("accept or refuse", |s| {
        s.relay.accepted == Some(false) || s.relay.chosen.is_some()
    });
    {
        let s = state.lock().unwrap();
        assert_eq!(s.relay.accepted, Some(!refuse));
        let src = s.source.as_ref().unwrap();
        if refuse {
            src.cancelled()
        } else {
            for device in &devices {
                device.drop();
            }
            src.dnd_drop_performed();
        }
        for device in &devices {
            device.leave();
        }
    }
    if mode == "child-close" {
        wait("read started", |s| s.relay.stalled.is_some());
        state.lock().unwrap().relay.callbacks[1].done(52);
    }
    let started = Instant::now();
    wait("source completion", |s| s.destroyed);
    {
        let s = state.lock().unwrap();
        assert_eq!(
            s.relay.timed_out,
            matches!(mode.as_str(), "stall" | "child-close")
        );
        assert_eq!(s.relay.finished, !refuse && !s.relay.timed_out);
        if mode == "child-close" {
            assert!(started.elapsed() < Duration::from_secs(1));
        } else {
            s.relay.callbacks[1].done(52);
        }
    }
    wait("paste then close", |s| s.relay.pasted && s.closed);
}
