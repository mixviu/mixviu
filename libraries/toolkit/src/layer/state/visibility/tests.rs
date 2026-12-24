// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};

use wayland_client::{
    delegate_noop,
    globals::registry_queue_init,
    protocol::{wl_compositor, wl_surface},
};
use wayland_server::{
    Client, DataInit, Dispatch as ServerDispatch, Display, DisplayHandle, GlobalDispatch, New,
    protocol::{wl_compositor as server_compositor, wl_surface as server_surface},
};

use super::*;

#[allow(dead_code, non_camel_case_types, unused_imports, clippy::all)]
mod server {
    use wayland_server;
    use wayland_server::protocol::*;
    mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "../../engines/viud/crates/dispatcher/protocols/mixviu-surface-visibility-v1.xml"
        );
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!(
        "../../engines/viud/crates/dispatcher/protocols/mixviu-surface-visibility-v1.xml"
    );
}

use server::mixviu_surface_visibility_manager_v1::{
    self as sm, MixviuSurfaceVisibilityManagerV1 as ServerManager,
};
use server::mixviu_surface_visibility_v1::{
    self as sw, MixviuSurfaceVisibilityV1 as ServerWatcher,
};
use server_compositor::WlCompositor;
use server_surface::WlSurface;

struct Server;

wayland_server::delegate_global_dispatch!(Server: [WlCompositor: ()] => Bind);
wayland_server::delegate_global_dispatch!(Server: [ServerManager: ()] => Bind);

struct Bind;

impl<I> GlobalDispatch<I, (), Server> for Bind
where
    I: wayland_server::Resource + 'static,
    Server: ServerDispatch<I, ()>,
{
    fn bind(
        _: &mut Server,
        _: &DisplayHandle,
        _: &Client,
        id: New<I>,
        _: &(),
        init: &mut DataInit<'_, Server>,
    ) {
        init.init(id, ());
    }
}

impl ServerDispatch<WlCompositor, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlCompositor,
        request: server_compositor::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let server_compositor::Request::CreateSurface { id } = request else {
            panic!("unexpected compositor request")
        };
        init.init(id, ());
    }
}

impl ServerDispatch<WlSurface, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlSurface,
        request: server_surface::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        assert!(!matches!(request, server_surface::Request::Commit));
    }
}

impl ServerDispatch<ServerManager, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ServerManager,
        request: sm::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let sm::Request::GetVisibility { id, .. } = request {
            let watcher = init.init(id, ());
            watcher.visibility(0, sw::Reason::Covered);
            watcher.visibility(1, sw::Reason::Exposed);
        }
    }
}

impl ServerDispatch<ServerWatcher, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ServerWatcher,
        _: sw::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

#[derive(Default)]
struct Program(Vec<bool>);

impl LayerProgram for Program {
    fn setup(&mut self, _: &egui::Context) {}
    fn show(&mut self, _: &mut egui::Ui, _: &super::super::SurfaceInfo) {}
    fn visibility(&mut self, _: &egui::Context, visible: bool) {
        self.0.push(visible);
    }
}

#[derive(Default)]
struct ClientProbe {
    program: Program,
    ctx: egui::Context,
}

delegate_noop!(ClientProbe: ignore wl_compositor::WlCompositor);
delegate_noop!(ClientProbe: ignore wl_surface::WlSurface);
delegate_noop!(ClientProbe: ignore Manager);

impl
    Dispatch<
        wayland_client::protocol::wl_registry::WlRegistry,
        wayland_client::globals::GlobalListContents,
    > for ClientProbe
{
    fn event(
        _: &mut Self,
        _: &wayland_client::protocol::wl_registry::WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &wayland_client::globals::GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<Watcher, ()> for ClientProbe {
    fn event(
        state: &mut Self,
        _: &Watcher,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        apply(&mut state.program, &state.ctx, event);
    }
}

fn exercise(offer_visibility: bool) -> Vec<bool> {
    let (server, client) = UnixStream::pair().unwrap();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server_done = done.clone();
    let mut display = Display::<Server>::new().unwrap();
    let mut handle = display.handle();
    handle.insert_client(server, Arc::new(())).unwrap();
    handle.create_global::<Server, WlCompositor, ()>(1, ());
    if offer_visibility {
        handle.create_global::<Server, ServerManager, ()>(1, ());
    }
    let thread = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !server_done.load(std::sync::atomic::Ordering::Relaxed)
            && std::time::Instant::now() < deadline
        {
            display.dispatch_clients(&mut Server).unwrap();
            display.flush_clients().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let conn = Connection::from_socket(client).unwrap();
    let (globals, mut queue) = registry_queue_init::<ClientProbe>(&conn).unwrap();
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=1, ()).unwrap();
    let surface = compositor.create_surface(&qh, ());
    let manager: Option<Manager> = globals.bind(&qh, 1..=1, ()).ok();
    let _watcher = manager
        .as_ref()
        .map(|manager| manager.get_visibility(&surface, &qh, ()));
    let mut state = ClientProbe::default();
    let authoritative = manager.is_some();
    inferred(&mut state.program, &state.ctx, authoritative, false);
    queue.roundtrip(&mut state).unwrap();
    inferred(&mut state.program, &state.ctx, authoritative, true);
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    thread.join().unwrap();
    assert_eq!(authoritative, offer_visibility);
    state.program.0
}

#[test]
fn wire_visibility_resumes_a_client_that_never_commits() {
    assert_eq!(exercise(true), [false, true]);
}

#[test]
fn without_the_global_inference_still_drives_visibility() {
    assert_eq!(exercise(false), [false, true]);
}
