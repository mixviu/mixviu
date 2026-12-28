// SPDX-License-Identifier: MIT OR Apache-2.0
//! Each seat gets its own offers. A leave after drop ends hover but the
//! transfer remains ours until EOF, failure or timeout.
use super::*;
use smithay_client_toolkit::reexports::calloop::{
    RegistrationToken,
    timer::{TimeoutAction, Timer},
};
use std::{
    io::{self, Read},
    os::fd::OwnedFd,
    time::Duration,
};
use wayland_client::protocol::wl_data_offer;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_PATHS: usize = 1024;

fn paths(bytes: &[u8]) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    for line in std::str::from_utf8(bytes).ok()?.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if paths.len() == MAX_PATHS || !line.get(..7)?.eq_ignore_ascii_case("file://") {
            return None;
        }
        // location checks authority, escapes, NUL and the 4096-byte path limit.
        let decoded = files::chooser::location(&serde_json::Value::String(line.into())).ok()?;
        if decoded.iter().any(u8::is_ascii_control) {
            return None;
        }
        paths.push(String::from_utf8(decoded).ok()?);
    }
    (!paths.is_empty()).then_some(paths)
}

#[derive(Default)]
struct Offer {
    uri: AtomicBool,
    copy: AtomicBool,
    chosen: AtomicBool,
}

impl Dispatch<WlDataOffer, Offer> for Worker {
    fn event(
        _: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        data: &Offer,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_offer::Event::Offer { mime_type } if mime_type == URI => {
                data.uri.store(true, Ordering::Relaxed)
            }
            wl_data_offer::Event::SourceActions {
                source_actions: WEnum::Value(actions),
            } => data
                .copy
                .store(actions.contains(DndAction::Copy), Ordering::Relaxed),
            wl_data_offer::Event::Action { dnd_action } => data.chosen.store(
                dnd_action == WEnum::Value(DndAction::Copy),
                Ordering::Relaxed,
            ),
            _ => (),
        }
    }
}

struct Transfer {
    route: Arc<Route>,
    offer: WlDataOffer,
    reader: RegistrationToken,
    timer: RegistrationToken,
}

#[derive(Default)]
pub(super) struct Target {
    hover: Option<(WlDataOffer, Arc<Route>, u64)>,
    reading: Option<Transfer>,
}

impl Target {
    fn leave(&mut self) {
        if let Some((offer, _, _)) = self.hover.take() {
            offer.destroy()
        }
    }

    pub(super) fn detach(&mut self, route: &Arc<Route>, handle: &LoopHandle<'static, Worker>) {
        if self
            .hover
            .as_ref()
            .is_some_and(|(_, r, _)| Arc::ptr_eq(r, route))
        {
            self.leave();
        }
        if self
            .reading
            .as_ref()
            .is_some_and(|t| Arc::ptr_eq(&t.route, route))
        {
            self.cancel(handle);
        }
    }

    pub(super) fn close(&mut self, handle: &LoopHandle<'static, Worker>) {
        self.leave();
        self.cancel(handle);
    }

    fn cancel(&mut self, handle: &LoopHandle<'static, Worker>) {
        if let Some(t) = self.reading.take() {
            handle.remove(t.timer);
            handle.remove(t.reader);
            t.offer.destroy();
        }
    }
}

impl Dispatch<WlDataDevice, u32> for Worker {
    fn event(
        state: &mut Self,
        device: &WlDataDevice,
        event: wl_data_device::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wl_data_device::Event;
        let mut target = state
            .seats
            .get_mut(id)
            .filter(|s| s.device.as_ref() == Some(device))
            .map(|s| &mut s.target);
        match event {
            // This is the selection copy on our own device. The clipboard
            // has its own offer and is the only reader of the selection.
            Event::Selection { id: Some(offer) } => offer.destroy(),
            Event::Enter {
                surface,
                serial,
                id: offer,
                ..
            } => {
                if let Some(target) = target.as_deref_mut() {
                    target.leave()
                }
                let Some(offer) = offer else { return };
                let route = state
                    .routes
                    .lock()
                    .unwrap()
                    .get(&surface.id().protocol_id())
                    .cloned();
                if let Some(target) = target
                    && let Some(route) = route
                    && let generation = route.receiver.load(Ordering::Acquire)
                    && generation != 0
                    && !state
                        .current
                        .get(id)
                        .is_some_and(|d| Arc::ptr_eq(&d.route, &route))
                    && target.reading.is_none()
                    && let Some(data) = offer.data::<Offer>()
                    && data.uri.load(Ordering::Relaxed)
                    && data.copy.load(Ordering::Relaxed)
                {
                    offer.accept(serial, Some(URI.into()));
                    offer.set_actions(DndAction::Copy, DndAction::Copy);
                    target.hover = Some((offer, route, generation));
                } else {
                    offer.accept(serial, None);
                    offer.destroy();
                }
            }
            Event::Leave => {
                if let Some(target) = target {
                    target.leave()
                }
            }
            Event::Drop => {
                let Some(target) = target else { return };
                let Some((offer, route, generation)) = target.hover.take() else {
                    return;
                };
                if route.alive.load(Ordering::Acquire)
                    && route.receiver.load(Ordering::Acquire) == generation
                    && offer
                        .data::<Offer>()
                        .is_some_and(|data| data.chosen.load(Ordering::Relaxed))
                    && let Some(transfer) = receive(&state.handle, *id, &offer, route, generation)
                {
                    target.reading = Some(transfer);
                } else {
                    offer.destroy();
                }
            }
            _ => (),
        }
    }
    event_created_child!(Worker,WlDataDevice,[wl_data_device::EVT_DATA_OFFER_OPCODE=>(WlDataOffer,Offer::default())]);
}

fn receive(
    handle: &LoopHandle<'static, Worker>,
    id: u32,
    offer: &WlDataOffer,
    route: Arc<Route>,
    generation: u64,
) -> Option<Transfer> {
    let (read, write) = io::pipe().ok()?;
    let file = File::from(OwnedFd::from(read));
    // SAFETY: only the read end of our private pipe is changed.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return None;
    }
    let mut bytes = Vec::new();
    let reader = handle
        .insert_source(
            Generic::new(file, Interest::READ, Mode::Level),
            move |_, file, state| {
                let mut chunk = [0u8; 16384];
                let mut stream: &File = file;
                let paths = match stream.read(&mut chunk) {
                    Ok(0) => paths(&bytes),
                    Ok(n) if bytes.len() + n <= MAX_BYTES => {
                        bytes.extend_from_slice(&chunk[..n]);
                        return Ok(PostAction::Continue);
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        return Ok(PostAction::Continue);
                    }
                    _ => None,
                };
                if let Some(t) = state
                    .seats
                    .get_mut(&id)
                    .and_then(|s| s.target.reading.take())
                {
                    state.handle.remove(t.timer);
                    if let Some(paths) = paths
                        && t.route.alive.load(Ordering::Acquire)
                        && t.route.receiver.load(Ordering::Acquire) == generation
                        && t.route.drops.try_send((generation, paths)).is_ok()
                    {
                        t.offer.finish();
                        (t.route.wake)();
                    }
                    t.offer.destroy();
                }
                Ok(PostAction::Remove)
            },
        )
        .ok()?;
    let Ok(timer) = handle.insert_source(
        Timer::from_duration(Duration::from_secs(2)),
        move |_, _, state| {
            if let Some(t) = state
                .seats
                .get_mut(&id)
                .and_then(|s| s.target.reading.take())
            {
                state.handle.remove(t.reader);
                t.offer.destroy();
            }
            TimeoutAction::Drop
        },
    ) else {
        handle.remove(reader);
        return None;
    };
    offer.receive(URI.into(), write.as_fd());
    Some(Transfer {
        route,
        offer: offer.clone(),
        reader,
        timer,
    })
}

#[test]
fn decoded_controls_refuse_the_whole_offer() {
    for escape in ["%0A", "%0D", "%09", "%7F"] {
        assert!(paths(format!("file:///good\nfile:///bad{escape}name").as_bytes()).is_none());
    }
    assert_eq!(paths(b"file:///a\nfile:///a").unwrap(), ["/a", "/a"]);
}

#[test]
fn uri_list_is_bounded_and_local() {
    assert_eq!(
        paths(b"# comment\r\nfile:///a%20b\r\nfile://localhost/c%23\n").unwrap(),
        ["/a b", "/c#"]
    );
    for bad in [
        "/local",
        "https://example.org",
        "file://remote/share",
        "file:///a%00",
        "file:///a%FF",
        "file:///a%",
        "file:///a\nfile://remote/b",
        "# empty",
    ] {
        assert!(paths(bad.as_bytes()).is_none(), "{bad}");
    }
    assert!(paths(&b"file:///a\n".repeat(1025)).is_none());
    assert!(paths(format!("file:///{}", "a".repeat(4096)).as_bytes()).is_none());
}
