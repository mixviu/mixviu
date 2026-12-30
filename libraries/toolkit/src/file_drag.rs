// SPDX-License-Identifier: MIT OR Apache-2.0
//! Copy-only file drags on the window's Wayland connection. The seat and
//! serial never leave the pointer queue. The UI supplies the press position
//! and origin surface, never a "last serial" from the keyboard or another seat.

mod incoming;
mod surfaces;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use smithay_client_toolkit::reexports::{
    calloop::{
        EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken, channel,
        generic::Generic,
    },
    calloop_wayland_source::WaylandSource,
};
use std::sync::atomic::AtomicU64;
use std::{
    collections::HashMap,
    fs::File,
    io::Write,
    os::fd::{AsFd, AsRawFd, FromRawFd},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
pub use surfaces::{SurfaceGuard, register_surface};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop, event_created_child,
    protocol::{
        wl_buffer::WlBuffer,
        wl_callback::WlCallback,
        wl_compositor::WlCompositor,
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{DndAction, WlDataDeviceManager},
        wl_data_offer::WlDataOffer,
        wl_data_source::{self, WlDataSource},
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};

const URI: &str = "text/uri-list";
const TEXT: &str = "text/plain";
const LEFT: u32 = 0x110;

/// Opaque ARGB pixels in native byte order.
pub struct Icon {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub struct Outcome {
    pub generation: u64,
    pub paths: Vec<String>,
    pub dropped: bool,
}

struct Request {
    route: Arc<Route>,
    generation: u64,
    press: egui::Pos2,
    bounds: egui::Rect,
    paths: Vec<String>,
    icon: Option<Icon>,
}

// A transfer retains this exact registration across enter, drop and EOF.
// A recycled surface number must never redirect it to a replacement window.
struct Route {
    surface: u32,
    alive: AtomicBool,
    receiver: AtomicU64,
    drops: mpsc::SyncSender<(u64, Vec<String>)>,
    answers: mpsc::Sender<Outcome>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

type Routes = Arc<std::sync::Mutex<HashMap<u32, Arc<Route>>>>;

pub struct Source {
    route: Arc<Route>,
    engine: std::sync::Weak<Engine>,
    drops: mpsc::Receiver<(u64, Vec<String>)>,
    rx: mpsc::Receiver<Outcome>,
}

enum Command {
    Start(Request),
    Close(Arc<Route>),
    Exit,
}

struct Engine {
    routes: Routes,
    ready: Arc<AtomicBool>,
    tx: channel::Sender<Command>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Engine {
    fn spawn(conn: Connection) -> Option<Self> {
        let (tx, requests) = channel::channel();
        let routes = Routes::default();
        let receivers = routes.clone();
        let ready = Arc::new(AtomicBool::new(false));
        let available = ready.clone();
        let thread = std::thread::Builder::new()
            .name("viu-file-drag".into())
            .spawn(move || {
                let Ok(mut events) = EventLoop::<Worker>::try_new() else {
                    return;
                };
                let queue = conn.new_event_queue::<Worker>();
                let qh = queue.handle();
                conn.display().get_registry(&qh, ());
                let handle = events.handle();
                let mut worker = Worker {
                    handle: handle.clone(),
                    conn: conn.clone(),
                    qh,
                    routes: receivers,
                    seats: HashMap::new(),
                    manager: None,
                    compositor: None,
                    shm: None,
                    current: HashMap::new(),
                    ready: available,
                    exit: false,
                };
                if WaylandSource::new(conn, queue)
                    .insert(handle.clone())
                    .is_err()
                {
                    return;
                }
                if handle
                    .insert_source(requests, |event, _, state| match event {
                        channel::Event::Msg(Command::Start(request)) => {
                            // Drain any pointer events already read by the window's
                            // queue before matching this request to an implicit grab.
                            state.conn.display().sync(&state.qh, request);
                        }
                        channel::Event::Msg(Command::Close(route)) => state.close(&route),
                        _ => state.exit = true,
                    })
                    .is_err()
                {
                    return;
                }
                while !worker.exit && events.dispatch(None, &mut worker).is_ok() {}
                worker.ready.store(false, Ordering::Release);
                for seat in worker.current.keys().copied().collect::<Vec<_>>() {
                    worker.finish(seat, false);
                }
                for seat in worker.seats.values_mut() {
                    seat.close(&worker.handle);
                }
                let _ = worker.conn.flush();
            })
            .ok()?;
        Some(Self {
            routes,
            ready,
            tx,
            thread: Some(thread),
        })
    }
}

impl Source {
    /// Call after drawing the source. Inside the viewport the normal row
    /// drag, including any same-window drop targets, remains untouched.
    /// Returns true when the request is queued and an outcome is due.
    pub fn hand_off(
        &self,
        ctx: &egui::Context,
        generation: u64,
        paths: &[String],
        icon: impl FnOnce() -> Option<Icon>,
    ) -> bool {
        let Some(engine) = self.engine.upgrade() else {
            return false;
        };
        if !self.live() || !engine.ready.load(Ordering::Acquire) || ctx.input(|i| i.any_touches()) {
            return false;
        }
        let Some((press, pos)) = ctx.input(|i| {
            i.pointer
                .primary_down()
                .then_some((i.pointer.press_origin()?, i.pointer.latest_pos()?))
        }) else {
            return false;
        };
        let bounds = ctx.viewport_rect();
        if paths.is_empty() || bounds.contains(pos) || !bounds.contains(press) {
            return false;
        }
        let zoom = ctx.zoom_factor();
        let request = Request {
            route: self.route.clone(),
            generation,
            press: press * zoom,
            bounds: bounds * zoom,
            paths: paths.to_vec(),
            icon: icon(),
        };
        if engine.tx.send(Command::Start(request)).is_ok() {
            // A Wayland leave clears hover but need not deliver button-up.
            // Retire the local grab now, without clicking a row on return.
            egui::DragAndDrop::clear_payload(ctx);
            ctx.stop_dragging();
            ctx.input_mut(|i| i.pointer = Default::default());
            ctx.request_repaint();
            return true;
        }
        false
    }

    pub fn outcomes(&self) -> impl Iterator<Item = Outcome> + '_ {
        self.rx.try_iter()
    }

    /// Zero disables reception. An old app's drops must not cross a reload.
    pub fn set_receiver(&self, generation: u64) {
        self.route.receiver.store(generation, Ordering::Release);
    }

    pub fn dropped_files(&self, generation: u64) -> Option<Vec<String>> {
        if !self.live() {
            return None;
        }
        self.drops
            .try_iter()
            .find_map(|(owner, paths)| (owner == generation).then_some(paths))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Exit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Seat {
    device: Option<WlDataDevice>,
    target: incoming::Target,
    seat: WlSeat,
    pointer: Option<WlPointer>,
    surface: Option<WlSurface>,
    pos: egui::Pos2,
    press: Option<(u32, egui::Pos2)>,
}

impl Seat {
    fn close(&mut self, handle: &LoopHandle<'static, Worker>) {
        self.target.close(handle);
        if let Some(device) = self.device.take() {
            device.release()
        }
        if let Some(pointer) = self.pointer.take()
            && pointer.version() >= 3
        {
            pointer.release()
        }
        if self.seat.version() >= 5 {
            self.seat.release()
        }
    }
}

struct Drag {
    route: Arc<Route>,
    generation: u64,
    // Allow concurrent format requests but bound the pipes a stalled target
    // can hold. Completed sends immediately free their slots.
    writers: [Option<RegistrationToken>; 4],
    plain: Option<Arc<[u8]>>,
    source: WlDataSource,
    icon: Option<WlSurface>,
    paths: Vec<String>,
    uris: Arc<[u8]>,
    performed: bool,
}

struct Worker {
    routes: Routes,
    handle: LoopHandle<'static, Self>,
    conn: Connection,
    qh: QueueHandle<Self>,
    seats: HashMap<u32, Seat>,
    manager: Option<WlDataDeviceManager>,
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    current: HashMap<u32, Drag>,
    ready: Arc<AtomicBool>,
    exit: bool,
}

impl Route {
    fn answer(&self, generation: u64, paths: Vec<String>, dropped: bool) {
        let _ = self.answers.send(Outcome {
            generation,
            paths,
            dropped,
        });
        (self.wake)();
    }
}

impl Worker {
    fn close(&mut self, route: &Arc<Route>) {
        for seat in self.seats.values_mut() {
            seat.target.detach(route, &self.handle);
        }
        let seats = self
            .current
            .iter()
            .filter_map(|(&seat, d)| Arc::ptr_eq(&d.route, route).then_some(seat))
            .collect::<Vec<_>>();
        for seat in seats {
            self.finish(seat, false);
        }
    }

    fn finish(&mut self, seat: u32, dropped: bool) {
        if let Some(drag) = self.current.remove(&seat) {
            for token in drag.writers.into_iter().flatten() {
                self.handle.remove(token);
            }
            drag.source.destroy();
            if let Some(icon) = drag.icon {
                icon.destroy()
            }
            drag.route.answer(drag.generation, drag.paths, dropped);
        }
    }

    fn start(&mut self, request: &Request) -> Option<()> {
        if !request.route.alive.load(Ordering::Acquire) {
            return None;
        }
        let manager = self.manager.as_ref()?;
        let mut matches = self.seats.iter().filter_map(|(&id, seat)| {
            let (serial, press) = seat.press?;
            let surface = seat.surface.as_ref()?;
            (surface.id().protocol_id() == request.route.surface
                && press.distance(request.press) < 1.0
                && !request.bounds.contains(seat.pos))
            .then_some((id, serial, seat, surface))
        });
        let (id, serial, seat, surface) = matches.next()?;
        if matches.next().is_some() || self.current.contains_key(&id) {
            return None;
        }
        let mut uris = String::new();
        let mut plain = Some(Vec::new());
        for path in &request.paths {
            let bytes = files::chooser::location(&serde_json::Value::String(path.clone())).ok()?;
            if bytes.contains(&b'\r')
                || bytes.contains(&b'\n')
                || std::str::from_utf8(&bytes).is_err()
            {
                plain = None;
            } else if let Some(text) = &mut plain {
                if !text.is_empty() {
                    text.push(b'\n');
                }
                text.extend_from_slice(&bytes);
            }
            uris.push_str(&files::chooser::file_uri(&bytes).ok()?);
            uris.push_str("\r\n");
        }
        let icon = request.icon.as_ref().and_then(|i| self.icon(i));
        let source = manager.create_data_source(&self.qh, id);
        source.offer(URI.into());
        if plain.is_some() {
            source.offer(TEXT.into());
        }
        source.set_actions(DndAction::Copy);
        seat.device.as_ref()?.start_drag(
            Some(&source),
            surface,
            icon.as_ref().map(|(s, _)| s),
            serial,
        );
        let icon = icon.map(|(s, b)| {
            s.attach(Some(&b), 0, 0);
            s.damage(0, 0, i32::MAX, i32::MAX);
            s.commit();
            b.destroy();
            s
        });
        self.seats.get_mut(&id)?.press = None;
        self.current.insert(
            id,
            Drag {
                route: request.route.clone(),
                generation: request.generation,
                writers: [None; 4],
                plain: plain.map(Arc::from),
                source,
                icon,
                paths: request.paths.clone(),
                uris: uris.into_bytes().into(),
                performed: false,
            },
        );
        Some(())
    }

    fn icon(&self, icon: &Icon) -> Option<(WlSurface, WlBuffer)> {
        let compositor = self.compositor.as_ref()?;
        let shm = self.shm.as_ref()?;
        let stride = icon.width.checked_mul(4)?;
        let len = icon.height.checked_mul(stride)?;
        if icon.width <= 0 || icon.height <= 0 || len as usize != icon.pixels.len() {
            return None;
        }
        // SAFETY: no borrowed memory, successful memfd_create returns an owned descriptor.
        let fd = unsafe { libc::memfd_create(c"drag-icon".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(&icon.pixels).ok()?;
        let pool = shm.create_pool(file.as_fd(), len, &self.qh, ());
        let buffer = pool.create_buffer(
            0,
            icon.width,
            icon.height,
            stride,
            wl_shm::Format::Argb8888,
            &self.qh,
            (),
        );
        pool.destroy();
        Some((compositor.create_surface(&self.qh, ()), buffer))
    }

    fn send(&mut self, id: u32, file: File, bytes: Arc<[u8]>) {
        let Some(drag) = self.current.get_mut(&id) else {
            return;
        };
        let Some(slot) = drag.writers.iter().position(Option::is_none) else {
            return;
        };
        // SAFETY: only the write end supplied for this transfer is changed.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return;
        }
        let mut offset = 0;
        drag.writers[slot] = self
            .handle
            .insert_source(
                Generic::new(file, Interest::WRITE, Mode::Level),
                move |_, file, state| {
                    let mut writer: &File = file;
                    match writer.write(&bytes[offset..]) {
                        Ok(0) => offset = bytes.len(),
                        Ok(n) => offset += n,
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                            ) =>
                        {
                            return Ok(PostAction::Continue);
                        }
                        Err(_) => offset = bytes.len(),
                    }
                    Ok(if offset == bytes.len() {
                        if let Some(drag) = state.current.get_mut(&id) {
                            drag.writers[slot] = None;
                        }
                        PostAction::Remove
                    } else {
                        PostAction::Continue
                    })
                },
            )
            .ok();
    }
}

impl Dispatch<WlCallback, Request> for Worker {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        _: wayland_client::protocol::wl_callback::Event,
        request: &Request,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.start(request).is_none() {
            request
                .route
                .answer(request.generation, request.paths.clone(), false);
        }
    }
}

impl Dispatch<WlRegistry, ()> for Worker {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_data_device_manager" if version >= 3 => {
                    state.manager = Some(registry.bind(name, 3, qh, ()))
                }
                "wl_compositor" => state.compositor = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_seat" => {
                    let seat = registry.bind(name, version.min(5), qh, name);
                    state.seats.insert(
                        name,
                        Seat {
                            device: None,
                            target: Default::default(),
                            seat,
                            pointer: None,
                            surface: None,
                            pos: egui::Pos2::ZERO,
                            press: None,
                        },
                    );
                }
                _ => (),
            },
            wl_registry::Event::GlobalRemove { name } => {
                state.finish(name, false);
                if let Some(mut seat) = state.seats.remove(&name) {
                    seat.close(&state.handle);
                }
            }
            _ => (),
        }
        state.update_ready();
    }
}

impl Worker {
    fn update_ready(&mut self) {
        if let Some(manager) = &self.manager {
            for (&id, seat) in &mut self.seats {
                seat.device
                    .get_or_insert_with(|| manager.get_data_device(&seat.seat, &self.qh, id));
            }
        }
        self.ready.store(
            self.manager.is_some() && self.seats.values().any(|s| s.pointer.is_some()),
            Ordering::Release,
        );
    }
}

impl Dispatch<WlSeat, u32> for Worker {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
            && let Some(data) = state.seats.get_mut(id)
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                data.pointer
                    .get_or_insert_with(|| seat.get_pointer(qh, *id));
            } else {
                data.press = None;
                data.surface = None;
                if let Some(pointer) = data.pointer.take()
                    && pointer.version() >= 3
                {
                    pointer.release()
                }
                state.finish(*id, false);
            }
            state.update_ready();
        }
    }
}

impl Dispatch<WlPointer, u32> for Worker {
    fn event(
        state: &mut Self,
        pointer: &WlPointer,
        event: wl_pointer::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(seat) = state
            .seats
            .get_mut(id)
            .filter(|s| s.pointer.as_ref() == Some(pointer))
        else {
            return;
        };
        match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                seat.surface = Some(surface);
                seat.pos = egui::pos2(surface_x as f32, surface_y as f32);
                seat.press = None;
            }
            wl_pointer::Event::Leave { .. } => {
                seat.surface = None;
                seat.press = None;
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => seat.pos = egui::pos2(surface_x as f32, surface_y as f32),
            wl_pointer::Event::Button {
                serial,
                button: LEFT,
                state: WEnum::Value(button),
                ..
            } => {
                if button == wl_pointer::ButtonState::Pressed {
                    seat.press = Some((serial, seat.pos));
                    // The old implicit grab is gone. No timer can distinguish
                    // a slow target from a lost finish or an ignored serial.
                    state.finish(*id, false);
                } else {
                    seat.press = None;
                    if let Some(drag) = state.current.get(id)
                        && !drag.performed
                    {
                        // A stale serial may be silently ignored. Give any
                        // drop_performed queued with this release precedence.
                        state.conn.display().sync(qh, drag.source.clone());
                    }
                }
            }
            _ => (),
        }
    }
}

impl Dispatch<WlCallback, WlDataSource> for Worker {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        _: wayland_client::protocol::wl_callback::Event,
        source: &WlDataSource,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(id) = source.data::<u32>()
            && state
                .current
                .get(id)
                .is_some_and(|drag| drag.source == *source && !drag.performed)
        {
            state.finish(*id, false)
        }
    }
}

impl Dispatch<WlDataSource, u32> for Worker {
    fn event(
        state: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(drag) = state
            .current
            .get_mut(id)
            .filter(|drag| drag.source == *source)
        else {
            return;
        };
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                let bytes = match mime_type.as_str() {
                    URI => drag.uris.clone(),
                    TEXT => {
                        let Some(text) = &drag.plain else { return };
                        text.clone()
                    }
                    _ => return,
                };
                state.send(*id, File::from(fd), bytes);
            }
            wl_data_source::Event::Cancelled => state.finish(*id, false),
            wl_data_source::Event::DndDropPerformed => drag.performed = true,
            wl_data_source::Event::DndFinished => state.finish(*id, true),
            _ => (),
        }
    }
}

delegate_noop!(Worker: ignore WlCompositor);
delegate_noop!(Worker: ignore WlSurface);
delegate_noop!(Worker: ignore WlShm);
delegate_noop!(Worker: ignore WlShmPool);
delegate_noop!(Worker: ignore WlBuffer);
delegate_noop!(Worker: ignore WlDataDeviceManager);

#[cfg(test)]
mod tests;
