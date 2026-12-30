// SPDX-License-Identifier: MIT OR Apache-2.0
//! Headless Wayland file transfer tests.
use super::*;
mod relay;
use s::{
    wl_compositor, wl_data_device as device, wl_data_device_manager as manager,
    wl_data_offer as offer, wl_data_source as source, wl_pointer as pointer, wl_seat as seat,
    wl_surface,
};
use std::{
    io::Read,
    os::unix::net::UnixStream,
    ptr::NonNull,
    sync::Mutex,
    time::{Duration, Instant},
};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_server::{
    Client, DataInit, Display, DisplayHandle, GlobalDispatch, New, protocol as s,
};

#[derive(Default)]
struct State {
    relay: relay::Relay,
    ready: Option<s::wl_callback::WlCallback>,
    pointers: Vec<(seat::WlSeat, pointer::WlPointer)>,
    closed: bool,
    origin: Option<wl_surface::WlSurface>,
    target: Option<wl_surface::WlSurface>,
    device: Option<device::WlDataDevice>,
    source: Option<source::WlDataSource>,
    types: Vec<String>,
    copy: bool,
    started: bool,
    destroyed: bool,
}

#[derive(Default)]
struct Server(Arc<Mutex<State>>);

macro_rules! global {
    ($kind:ty, $bound:expr) => {
        impl GlobalDispatch<$kind, ()> for Server {
            fn bind(
                _: &mut Self,
                _: &DisplayHandle,
                _: &Client,
                id: New<$kind>,
                _: &(),
                init: &mut DataInit<'_, Self>,
            ) {
                let value = init.init(id, ());
                $bound(value);
            }
        }
    };
}
global!(wl_compositor::WlCompositor, drop);
global!(manager::WlDataDeviceManager, drop);
global!(seat::WlSeat, |seat: seat::WlSeat| seat.capabilities(
    seat::Capability::Pointer | seat::Capability::Keyboard
));

macro_rules! requests {
    ($kind:ty,$req:ty,|$state:ident,$item:ident,$request:ident,$init:ident| $body:block) => {
        impl wayland_server::Dispatch<$kind, ()> for Server {
            fn request(
                server: &mut Self,
                _: &Client,
                $item: &$kind,
                $request: $req,
                _: &(),
                _: &DisplayHandle,
                $init: &mut DataInit<'_, Self>,
            ) {
                let mut guard = server.0.lock().unwrap();
                let $state = &mut *guard;
                $body
            }
        }
    };
}
requests!(
    wl_compositor::WlCompositor,
    wl_compositor::Request,
    |state, _item, request, init| {
        if let wl_compositor::Request::CreateSurface { id } = request {
            let surface = init.init(id, ());
            if state.origin.is_none() {
                state.origin = Some(surface)
            } else if state.target.is_none() {
                state.target = Some(surface)
            } else {
                state.relay.child = Some(surface)
            }
        }
    }
);
requests!(
    wl_surface::WlSurface,
    wl_surface::Request,
    |state, item, request, init| {
        match request {
            wl_surface::Request::Frame { callback } => {
                let cb = init.init(callback, ());
                state.relay.callbacks.push(cb.clone());
                state.ready = Some(cb);
            }
            wl_surface::Request::Destroy if state.origin.as_ref() == Some(item) => {
                state.closed = true;
            }
            _ => (),
        }
    }
);
requests!(
    s::wl_callback::WlCallback,
    s::wl_callback::Request,
    |_s, _i, _r, _init| {}
);
requests!(pointer::WlPointer, pointer::Request, |_s, _i, _r, _init| {});
requests!(
    s::wl_keyboard::WlKeyboard,
    s::wl_keyboard::Request,
    |_s, _i, _r, _init| {}
);
requests!(seat::WlSeat, seat::Request, |state, item, request, init| {
    match request {
        seat::Request::GetPointer { id } => state.pointers.push((item.clone(), init.init(id, ()))),
        seat::Request::GetKeyboard { id } => state.relay.keyboards.push(init.init(id, ())),
        _ => (),
    }
});
requests!(
    manager::WlDataDeviceManager,
    manager::Request,
    |state, _item, request, init| {
        match request {
            manager::Request::GetDataDevice { id, seat } => {
                use wayland_server::Resource;
                let device = init.init(id, ());
                if let Some(target) = &state.target
                    && target.client().unwrap().id() == device.client().unwrap().id()
                {
                    state.device.get_or_insert(device.clone());
                }
                state.relay.devices.push((seat, device));
            }
            manager::Request::CreateDataSource { id } => state.source = Some(init.init(id, ())),
            _ => (),
        }
    }
);
requests!(
    source::WlDataSource,
    source::Request,
    |state, _item, request, _init| {
        match request {
            source::Request::Offer { mime_type } => state.types.push(mime_type),
            source::Request::SetActions { dnd_actions } => {
                state.copy = dnd_actions == wayland_server::WEnum::Value(manager::DndAction::Copy)
            }
            source::Request::Destroy => state.destroyed = true,
            _ => (),
        }
    }
);
requests!(
    device::WlDataDevice,
    device::Request,
    |state, _item, request, _init| {
        if let device::Request::StartDrag {
            serial,
            origin,
            source,
            ..
        } = request
        {
            let (seat, _) = state
                .relay
                .devices
                .iter()
                .find(|(_, d)| d == _item)
                .unwrap();
            assert!(state.pointers.iter().any(|(s, _)| s == seat));
            if state.relay.callbacks.len() < 2 {
                assert_eq!(seat, &state.pointers[0].0);
            }
            assert_eq!(serial, 42);
            assert_eq!(state.origin.as_ref(), Some(&origin));
            assert_eq!(state.source, source);
            assert!(state.copy);
            state.started = true;
        }
    }
);
requests!(
    offer::WlDataOffer,
    offer::Request,
    |state, _item, request, _init| {
        let source = state.source.as_ref().unwrap();
        if state.relay.callbacks.len() == 2 {
            state.relay.handle(_item, request, source);
            return;
        }
        match request {
            offer::Request::Receive { mime_type, fd } => source.send(mime_type, fd.as_fd()),
            offer::Request::Finish => source.dnd_finished(),
            _ => (),
        }
    }
);

#[derive(Default)]
struct ClientApp(Option<WlDataOffer>);
impl Dispatch<WlRegistry, GlobalListContents> for ClientApp {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(ClientApp: ignore WlCompositor);
delegate_noop!(ClientApp: ignore WlSurface);
delegate_noop!(ClientApp: ignore WlDataDeviceManager);
delegate_noop!(ClientApp: ignore WlSeat);
delegate_noop!(ClientApp: ignore WlDataOffer);
impl Dispatch<WlDataDevice, ()> for ClientApp {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::Enter { id, .. } = event {
            state.0 = id;
        }
    }
    event_created_child!(ClientApp,WlDataDevice,[wl_data_device::EVT_DATA_OFFER_OPCODE=>(WlDataOffer,())]);
}

enum Case {
    Writers,
    Drop,
    Refuse,
    Cancel,
    Close,
    Hosted,
    HostedCancel,
    Touch,
    Unready,
    Newline,
    Stale,
    Unfinished,
}
fn exercise(case: Case) {
    use std::os::fd::AsFd;
    // The window and its pointer belong to a lib-viu test on stdin.
    let hosted = matches!(case, Case::Hosted | Case::HostedCancel);
    let (x, y, path): (f64, f64, String) = if hosted {
        serde_json::from_str(&std::env::var("MIX_TEST_DRAG_ROW").unwrap()).unwrap()
    } else {
        (10., 10., String::new())
    };
    let mut server = Server::default();
    let state = server.0.clone();
    let mut display = Display::new().unwrap();
    let mut dh = display.handle();
    dh.create_global::<Server, wl_compositor::WlCompositor, ()>(1, ());
    dh.create_global::<Server, seat::WlSeat, ()>(5, ());
    dh.create_global::<Server, seat::WlSeat, ()>(5, ());
    let version = if matches!(case, Case::Unready) { 2 } else { 3 };
    dh.create_global::<Server, manager::WlDataDeviceManager, ()>(version, ());
    let (socket, window) = if hosted {
        let fd = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
        (UnixStream::from(fd), None)
    } else {
        let (a, b) = UnixStream::pair().unwrap();
        (a, Some(Connection::from_socket(b).unwrap()))
    };
    dh.insert_client(socket, Arc::new(())).unwrap();
    let (a, b) = UnixStream::pair().unwrap();
    let other = dh.insert_client(a, Arc::new(())).unwrap();
    let receiver = Connection::from_socket(b).unwrap();
    let (stop, done) = mpsc::channel();
    let deadline = Instant::now() + Duration::from_secs(8);
    let thread = std::thread::spawn(move || {
        while matches!(done.try_recv(), Err(mpsc::TryRecvError::Empty)) && Instant::now() < deadline
        {
            display.dispatch_clients(&mut server).unwrap();
            display.flush_clients().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let wait = |check: fn(&State) -> bool| {
        while !check(&state.lock().unwrap()) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let surface = if let Some(window) = &window {
        let (globals, mut queue) = registry_queue_init::<ClientApp>(window).unwrap();
        let compositor: WlCompositor = globals.bind(&queue.handle(), 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&queue.handle(), ());
        queue.roundtrip(&mut ClientApp::default()).unwrap();
        Some((surface, window))
    } else {
        wait(|s| s.ready.is_some());
        None
    };
    let (globals, mut target_queue) = registry_queue_init::<ClientApp>(&receiver).unwrap();
    let qh = target_queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 1..=1, ()).unwrap();
    let _target = compositor.create_surface(&qh, ());
    let seat: WlSeat = globals.bind(&qh, 1..=5, ()).unwrap();
    let manager: WlDataDeviceManager = globals.bind(&qh, 2..=3, ()).unwrap();
    let _device = manager.get_data_device(&seat, &qh, ());
    let mut target = ClientApp::default();
    target_queue.roundtrip(&mut target).unwrap();

    let (wake, awake) = mpsc::channel();
    // SAFETY: window and surface outlive the joined worker.
    let context = egui::Context::default();
    let guard = surface.as_ref().map(|(surface, window)| unsafe {
        register_surface(
            &context,
            egui::ViewportId::ROOT,
            RawWindowHandle::Wayland(raw_window_handle::WaylandWindowHandle::new(
                NonNull::new(surface.id().as_ptr().cast()).unwrap(),
            )),
            RawDisplayHandle::Wayland(raw_window_handle::WaylandDisplayHandle::new(
                NonNull::new(window.backend().display_ptr().cast()).unwrap(),
            )),
        )
        .unwrap()
    });
    let source = guard.as_ref().map(|_| {
        Source::for_viewport(
            &context,
            egui::ViewportId::ROOT,
            Arc::new(move || {
                let _ = wake.send(());
            }),
        )
        .unwrap()
    });
    wait(|s| s.pointers.len() == 2);
    {
        let s = state.lock().unwrap();
        let ptr = &s.pointers[0].1;
        ptr.enter(40, s.origin.as_ref().unwrap(), x, y);
        ptr.button(42, 10, LEFT, pointer::ButtonState::Pressed);
        ptr.motion(11, 1100., y);
        ptr.frame();
        // A later press on the other seat must not supply the device or serial.
        let other = &s.pointers[1].1;
        other.enter(43, s.origin.as_ref().unwrap(), 2., 2.);
        other.button(44, 12, LEFT, pointer::ButtonState::Pressed);
        other.frame();
        if let Some(ready) = &s.ready {
            ready.done(11);
        }
    }
    let paths = if matches!(case, Case::Newline) {
        vec!["file:///tmp/a%0Ab".to_string()]
    } else {
        vec![
            "file:///tmp/a%20%23%25.txt".to_string(),
            "/tmp/é".to_string(),
        ]
    };
    if let Some(source) = &source {
        let ctx = egui::Context::default();
        let start = egui::pos2(10., 10.);
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(100., 100.),
            )),
            events: vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton {
                    pos: start,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                egui::Event::PointerMoved(egui::pos2(200., 10.)),
            ],
            ..Default::default()
        };
        if matches!(case, Case::Touch) {
            input.events.push(egui::Event::Touch {
                device_id: egui::TouchDeviceId(0),
                id: egui::TouchId(1),
                phase: egui::TouchPhase::Start,
                pos: start,
                force: None,
            });
        }
        ctx.run_ui(input, |ui| {
            if ui.input(|i| i.pointer.primary_down()) {
                egui::DragAndDrop::set_payload(ui.ctx(), paths.clone());
                source.hand_off(ui.ctx(), 7, &paths, || None);
            }
        })
        .drop_without_applying_deltas();
        if matches!(case, Case::Touch | Case::Unready) {
            assert!(ctx.input(|i| i.pointer.primary_down()));
            assert!(egui::DragAndDrop::payload::<Vec<String>>(&ctx).is_some());
            stop.send(()).unwrap();
            thread.join().unwrap();
            return;
        }
        assert!(!ctx.input(|i| i.pointer.primary_down()));
        assert!(egui::DragAndDrop::payload::<Vec<String>>(&ctx).is_none());
    }
    wait(|s| s.started);
    let mut blocked = Vec::new();
    {
        let s = state.lock().unwrap();
        let src = s.source.as_ref().unwrap();
        if matches!(case, Case::Newline) {
            assert_eq!(s.types, [URI]);
        } else {
            assert_eq!(s.types, [URI, TEXT]);
        }
        match case {
            Case::Writers => {
                for _ in 0..10 {
                    let (read, mut write) = UnixStream::pair().unwrap();
                    write.set_nonblocking(true).unwrap();
                    while write.write(&[1; 16384]).is_ok() {}
                    src.send(URI.into(), write.as_fd());
                    blocked.push(read);
                }
            }
            Case::Touch | Case::Unready => unreachable!(),
            Case::Stale | Case::Unfinished => {
                let ptr = &s.pointers[0].1;
                ptr.leave(46, s.origin.as_ref().unwrap());
                if matches!(case, Case::Unfinished) {
                    src.dnd_drop_performed();
                }
                ptr.enter(47, s.origin.as_ref().unwrap(), x, y);
                ptr.button(48, 20, LEFT, pointer::ButtonState::Pressed);
                ptr.frame();
            }
            Case::Newline | Case::Refuse | Case::HostedCancel => src.cancelled(),
            Case::Cancel => {
                src.dnd_drop_performed();
                src.cancelled();
            }
            Case::Close => (),
            Case::Drop | Case::Hosted => {
                let offer = other
                    .create_resource::<offer::WlDataOffer, _, Server>(&dh, 3, ())
                    .unwrap();
                let device = s.device.as_ref().unwrap();
                device.data_offer(&offer);
                for mime in &s.types {
                    offer.offer(mime.clone());
                }
                device.enter(45, s.target.as_ref().unwrap(), 1., 1., Some(&offer));
                src.dnd_drop_performed();
                device.drop();
            }
        }
    }
    if matches!(case, Case::Writers) {
        let mut last = blocked.pop().unwrap();
        last.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut body = Vec::new();
        last.read_to_end(&mut body).unwrap();
        let refused = body.iter().all(|b| *b == 1);
        state.lock().unwrap().source.as_ref().unwrap().cancelled();
        wait(|s| s.destroyed);
        for mut stream in blocked {
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut data = Vec::new();
            stream.read_to_end(&mut data).unwrap();
            assert!(
                data.iter().all(|b| *b == 1),
                "cancelled writer remained registered"
            );
        }
        assert!(refused, "unbounded pending writers");
    }
    if matches!(case, Case::Drop | Case::Hosted) {
        target_queue.roundtrip(&mut target).unwrap();
        let offer = target.0.unwrap();
        let file_uri = format!("file://{path}\r\n");
        let expected = if hosted {
            [(URI, file_uri.as_str()), (TEXT, path.as_str())]
        } else {
            [
                (URI, "file:///tmp/a%20%23%25.txt\r\nfile:///tmp/%C3%A9\r\n"),
                (TEXT, "/tmp/a #%.txt\n/tmp/é"),
            ]
        };
        for (mime, expected) in expected {
            let (mut read, write) = UnixStream::pair().unwrap();
            read.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            offer.receive(mime.into(), write.as_fd());
            drop(write);
            receiver.flush().unwrap();
            let mut body = String::new();
            read.read_to_string(&mut body).unwrap();
            assert_eq!(body, expected);
        }
        offer.finish();
        receiver.flush().unwrap();
    }
    if let Some(source) = &source
        && !matches!(case, Case::Close)
    {
        awake.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            source.outcomes().collect::<Vec<_>>(),
            [Outcome {
                generation: 7,
                paths,
                dropped: matches!(case, Case::Drop)
            }]
        );
    }
    drop(source);
    drop(guard);
    wait(|s| s.destroyed);
    if hosted {
        wait(|s| s.closed);
    }
    stop.send(()).unwrap();
    thread.join().unwrap();
}
#[test]
fn unread_writers_are_bounded_and_removed() {
    exercise(Case::Writers)
}
#[test]
fn second_client_receives_paths() {
    exercise(Case::Drop)
}
#[test]
fn touch_keeps_local_drag() {
    exercise(Case::Touch)
}
#[test]
fn unavailable_manager_keeps_local_drag() {
    exercise(Case::Unready)
}
#[test]
fn newline_has_no_text_offer() {
    exercise(Case::Newline)
}
#[test]
fn stale_serial_retires_on_next_press() {
    exercise(Case::Stale)
}
#[test]
fn unfinished_drop_retires_on_next_press() {
    exercise(Case::Unfinished)
}
#[test]
fn refused_start() {
    exercise(Case::Refuse)
}
#[test]
fn cancelled_after_release() {
    exercise(Case::Cancel)
}
#[test]
fn app_closes_mid_drag() {
    exercise(Case::Close)
}
#[test]
#[ignore = "peer for the lib-viu hosted app tests"]
fn receive_hosted_drag() {
    exercise(Case::Hosted)
}
#[test]
#[ignore = "peer for the lib-viu hosted app tests"]
fn cancel_hosted_drag() {
    exercise(Case::HostedCancel)
}
