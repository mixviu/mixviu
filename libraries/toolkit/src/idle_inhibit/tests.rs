// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Unit tests for `toolkit::idle_inhibit` against an in-process `wayland-server`.

use super::*;
use std::{
    os::unix::net::UnixStream,
    ptr::NonNull,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_compositor, wl_registry as client_registry, wl_surface as client_surface},
};
use wayland_server::{
    Client, DataInit, Dispatch as ServerDispatch, Display, DisplayHandle, GlobalDispatch, New,
    Resource,
    backend::ClientData,
    protocol::{wl_compositor as server_compositor, wl_surface as server_surface},
};

#[allow(dead_code, non_camel_case_types, unused_imports, clippy::all)]
mod server_protocol {
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/idle-inhibit-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/idle-inhibit-unstable-v1.xml");
}

use server_protocol::{
    zwp_idle_inhibit_manager_v1::{self as sm, ZwpIdleInhibitManagerV1 as ServerManager},
    zwp_idle_inhibitor_v1::{self as si, ZwpIdleInhibitorV1 as ServerInhibitor},
};

#[derive(Default)]
struct ServerState {
    created: usize,
    destroyed: usize,
    active_surfaces: Vec<u32>,
}

impl ServerState {
    fn active(&self) -> usize {
        self.active_surfaces.len()
    }
}

struct Server(Arc<Mutex<ServerState>>);

struct NoopClientData;
impl ClientData for NoopClientData {
    fn initialized(&self, _: wayland_server::backend::ClientId) {}
    fn disconnected(
        &self,
        _: wayland_server::backend::ClientId,
        _: wayland_server::backend::DisconnectReason,
    ) {
    }
}

impl GlobalDispatch<server_compositor::WlCompositor, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<server_compositor::WlCompositor>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl GlobalDispatch<ServerManager, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<ServerManager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl ServerDispatch<server_compositor::WlCompositor, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &server_compositor::WlCompositor,
        request: server_compositor::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let server_compositor::Request::CreateSurface { id } = request {
            init.init(id, ());
        }
    }
}

impl ServerDispatch<server_surface::WlSurface, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &server_surface::WlSurface,
        _: server_surface::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl ServerDispatch<ServerManager, ()> for Server {
    fn request(
        server: &mut Self,
        _: &Client,
        _: &ServerManager,
        request: sm::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let sm::Request::CreateInhibitor { id, surface } = request {
            let sid = surface.id().protocol_id();
            {
                let mut st = server.0.lock().unwrap();
                st.created += 1;
                st.active_surfaces.push(sid);
            }
            init.init(id, sid);
        }
    }
}

impl ServerDispatch<ServerInhibitor, u32> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ServerInhibitor,
        _: si::Request,
        _: &u32,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        server: &mut Self,
        _: wayland_server::backend::ClientId,
        _: &ServerInhibitor,
        sid: &u32,
    ) {
        let mut st = server.0.lock().unwrap();
        st.destroyed += 1;
        if let Some(pos) = st.active_surfaces.iter().position(|id| id == sid) {
            st.active_surfaces.swap_remove(pos);
        }
    }
}

#[derive(Default)]
struct ClientApp;

impl Dispatch<client_registry::WlRegistry, GlobalListContents> for ClientApp {
    fn event(
        _: &mut Self,
        _: &client_registry::WlRegistry,
        _: client_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(ClientApp: ignore wl_compositor::WlCompositor);
delegate_noop!(ClientApp: ignore client_surface::WlSurface);

struct TestCompositor {
    state: Arc<Mutex<ServerState>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    conn: Connection,
    surface: client_surface::WlSurface,
}

impl TestCompositor {
    fn start(advertise_inhibit: bool) -> Self {
        let (server_sock, client_sock) = UnixStream::pair().unwrap();
        let state = Arc::new(Mutex::new(ServerState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let server_state = state.clone();
        let server_stop = stop.clone();

        let thread = thread::spawn(move || {
            let mut display: Display<Server> = Display::new().unwrap();
            let mut dh = display.handle();
            dh.create_global::<Server, server_compositor::WlCompositor, ()>(1, ());
            if advertise_inhibit {
                dh.create_global::<Server, ServerManager, ()>(1, ());
            }
            dh.insert_client(server_sock, Arc::new(NoopClientData))
                .unwrap();
            let mut server = Server(server_state);
            let fd = display.backend().poll_fd().as_raw_fd();
            while !server_stop.load(Ordering::Acquire) {
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `pfd` is valid for this single-descriptor poll.
                let _ = unsafe { libc::poll(&mut pfd, 1, 5) };
                let _ = display.dispatch_clients(&mut server);
                let _ = display.flush_clients();
            }
        });

        let conn = Connection::from_socket(client_sock).unwrap();
        let (globals, mut queue) = registry_queue_init::<ClientApp>(&conn).unwrap();
        let compositor: wl_compositor::WlCompositor =
            globals.bind(&queue.handle(), 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&queue.handle(), ());
        queue.roundtrip(&mut ClientApp).unwrap();

        Self {
            state,
            stop,
            thread: Some(thread),
            conn,
            surface,
        }
    }

    fn raw_handles(&self) -> (RawWindowHandle, RawDisplayHandle) {
        (
            RawWindowHandle::Wayland(raw_window_handle::WaylandWindowHandle::new(
                NonNull::new(self.surface.id().as_ptr().cast()).unwrap(),
            )),
            RawDisplayHandle::Wayland(raw_window_handle::WaylandDisplayHandle::new(
                NonNull::new(self.conn.backend().display_ptr().cast()).unwrap(),
            )),
        )
    }

    fn wait_for(&self, label: &str, pred: impl Fn(&ServerState) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if pred(&self.state.lock().unwrap()) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {label}");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for TestCompositor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[test]
fn holds_one_inhibitor_for_surface_and_releases_on_drop() {
    let comp = TestCompositor::start(true);
    let ctx = egui::Context::default();
    let (win, disp) = comp.raw_handles();
    // SAFETY: `comp` outlives `_guard`.
    let _guard = unsafe { register_surface(&ctx, egui::ViewportId::ROOT, win, disp) }.unwrap();

    let lease1 = hold(&ctx, egui::ViewportId::ROOT);
    assert!(lease1.is_active());
    comp.wait_for("first inhibitor created", |s| {
        s.active() == 1 && s.created == 1
    });

    // A second lease on the same window must share the single inhibitor.
    let lease2 = hold(&ctx, egui::ViewportId::ROOT);
    assert!(lease2.is_active());
    thread::sleep(Duration::from_millis(20));
    {
        let st = comp.state.lock().unwrap();
        assert_eq!(st.created, 1, "only one inhibitor per window");
        assert_eq!(st.active(), 1);
    }

    // Dropping one of two leases keeps the inhibitor alive.
    drop(lease1);
    thread::sleep(Duration::from_millis(20));
    assert!(lease2.is_active());
    assert_eq!(comp.state.lock().unwrap().active(), 1);

    // Dropping the last lease releases the compositor inhibitor immediately.
    drop(lease2);
    comp.wait_for("inhibitor destroyed", |s| {
        s.active() == 0 && s.destroyed == 1
    });

    // Re-acquiring creates a fresh inhibitor and drops cleanly again.
    let lease3 = hold(&ctx, egui::ViewportId::ROOT);
    assert!(lease3.is_active());
    comp.wait_for("inhibitor re-created", |s| {
        s.active() == 1 && s.created == 2
    });
    drop(lease3);
    comp.wait_for("inhibitor destroyed again", |s| {
        s.active() == 0 && s.destroyed == 2
    });
}

#[test]
fn window_closing_first_releases_inhibitor_safely_before_surface_drops() {
    let comp = TestCompositor::start(true);
    let ctx = egui::Context::default();
    let (win, disp) = comp.raw_handles();
    // SAFETY: `guard` is dropped before `comp` (window and display).
    let guard = unsafe { register_surface(&ctx, egui::ViewportId::ROOT, win, disp) }.unwrap();

    let lease = hold(&ctx, egui::ViewportId::ROOT);
    assert!(lease.is_active());
    comp.wait_for("inhibitor active", |s| s.active() == 1);

    // Window closes while the lease is still held: guard drop must destroy the
    // inhibitor before the native surface/display go away.
    drop(guard);
    assert!(!lease.is_active());
    comp.wait_for("inhibitor destroyed on window close", |s| {
        s.active() == 0 && s.destroyed == 1
    });

    // Dropping the compositor/window first, then dropping the stale lease, must
    // not touch any Wayland pointer or panic.
    drop(comp);
    drop(lease);
}

#[test]
fn hold_before_surface_registration_acquires_when_surface_arrives() {
    let comp = TestCompositor::start(true);
    let ctx = egui::Context::default();

    let lease = hold(&ctx, egui::ViewportId::ROOT);
    assert!(!lease.is_active());

    let (win, disp) = comp.raw_handles();
    // SAFETY: `comp` outlives `_guard`.
    let _guard = unsafe { register_surface(&ctx, egui::ViewportId::ROOT, win, disp) }.unwrap();
    assert!(lease.is_active());
    comp.wait_for("deferred inhibitor created", |s| {
        s.active() == 1 && s.created == 1
    });

    drop(lease);
    comp.wait_for("deferred inhibitor destroyed", |s| {
        s.active() == 0 && s.destroyed == 1
    });
}

#[test]
fn missing_global_or_no_wayland_display_is_noop_and_records_once() {
    // No Wayland display / surface registered at all.
    let ctx_none = egui::Context::default();
    let lease_a = hold(&ctx_none, egui::ViewportId::ROOT);
    assert!(!lease_a.is_active());
    assert!(
        slot_for(&ctx_none, egui::ViewportId::ROOT)
            .state
            .lock()
            .unwrap()
            .logged_unavailable
    );
    drop(lease_a);

    // Compositor without `zwp_idle_inhibit_manager_v1`.
    let comp = TestCompositor::start(false);
    let ctx = egui::Context::default();
    let (win, disp) = comp.raw_handles();
    // SAFETY: `comp` outlives `_guard`.
    let _guard = unsafe { register_surface(&ctx, egui::ViewportId::ROOT, win, disp) }.unwrap();
    let lease1 = hold(&ctx, egui::ViewportId::ROOT);
    assert!(!lease1.is_active());
    assert!(
        slot_for(&ctx, egui::ViewportId::ROOT)
            .state
            .lock()
            .unwrap()
            .logged_no_global
    );
    drop(lease1);
    let lease2 = hold(&ctx, egui::ViewportId::ROOT);
    assert!(!lease2.is_active());
    drop(lease2);
    assert_eq!(comp.state.lock().unwrap().created, 0);
}
