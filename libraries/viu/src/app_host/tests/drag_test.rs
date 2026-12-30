// SPDX-License-Identifier: MIT OR Apache-2.0
//! The toolkit test binary owns the headless server and the other client.
//! Set MIX_TEST_DRAG_EXE to the toolkit --lib test executable built with
//! feature layer and run this lib-viu test with --ignored.
use super::HostedApp;
mod relay;
mod screenshot;
use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};
use std::{
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Command, Stdio},
    ptr::NonNull,
    sync::{Arc, mpsc},
    time::Duration,
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_callback, wl_compositor::WlCompositor, wl_registry, wl_surface::WlSurface},
};

#[derive(Default)]
struct Window(bool);
delegate_noop!(Window: ignore WlCompositor);
delegate_noop!(Window: ignore WlSurface);
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Window {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<wl_callback::WlCallback, ()> for Window {
    fn event(
        window: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        window.0 = true;
    }
}

/// The window's Wayland connection, and the toolkit test process that serves
/// it and receives the drag as another client.
struct Outside {
    peer: std::process::Child,
    window: Connection,
    surface: WlSurface,
    guard: toolkit::file_drag::SurfaceGuard,
    woken: mpsc::Receiver<()>,
}

impl Outside {
    /// The peer presses at `pos`, and a receiving peer expects `path`.
    fn new(app: &mut HostedApp, test: &str, pos: egui::Pos2, path: &std::path::Path) -> Self {
        let (server, client) = UnixStream::pair().unwrap();
        let window = Connection::from_socket(client).unwrap();
        let peer = Command::new(std::env::var_os("MIX_TEST_DRAG_EXE").unwrap())
            .args(["--ignored", "--exact", test])
            .stdin(Stdio::from(OwnedFd::from(server)))
            .env(
                "MIX_TEST_DRAG_ROW",
                serde_json::json!([pos.x, pos.y, path]).to_string(),
            )
            .spawn()
            .unwrap();
        let (globals, mut queue) = registry_queue_init::<Window>(&window).unwrap();
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&qh, ());
        surface.frame(&qh, ());
        surface.commit();
        let (tx, woken) = mpsc::channel();
        // SAFETY: the source is dropped before surface and window.
        let guard = unsafe {
            toolkit::file_drag::register_surface(
                &app.ctx,
                egui::ViewportId::ROOT,
                relay::window(&surface),
                relay::display(&window),
            )
            .unwrap()
        };
        app.host.file_drag = toolkit::file_drag::Source::for_viewport(
            &app.ctx,
            egui::ViewportId::ROOT,
            Arc::new(move || {
                let _ = tx.send(());
            }),
        );
        let mut state = Window::default();
        while !state.0 {
            queue.blocking_dispatch(&mut state).unwrap();
        }
        Self {
            peer,
            window,
            surface,
            guard,
            woken,
        }
    }

    /// The peer checks what it saw and exits once the window is gone.
    fn close(mut self, app: &mut HostedApp) {
        app.host.file_drag = None;
        drop(self.guard);
        self.surface.destroy();
        self.window.flush().unwrap();
        assert!(self.peer.wait().unwrap().success());
    }
}

#[test]
#[ignore = "needs the toolkit --lib test executable with layer"]
fn dopus_drag_to_another_wayland_client() {
    let mut app = HostedApp::dopus();
    assert!(crate::drag_paths::offers_files(&app.ctx));
    let pos = app.host.view.geometry["left-tree.row.1"].center();
    let path = app.fixture.path().join("left/b");
    let outside = Outside::new(
        &mut app,
        "file_drag::tests::receive_hosted_drag",
        pos,
        &path,
    );
    app.frame(vec![egui::Event::PointerMoved(pos)]);
    app.frame(vec![egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    }]);
    app.frame(vec![egui::Event::PointerMoved(pos + egui::vec2(20., 0.))]);
    assert!(app.ctx.input(|i| i.pointer.primary_down()));
    // Hold the evaluator so delivery faces a full mailbox on the first pump.
    let (resume, blocked) = mpsc::channel();
    let (entered, started) = mpsc::channel();
    let noop = "test.noop".to_owned();
    let runtime = &mut app.host.runtime;
    runtime
        .native_event(
            noop.clone(),
            Default::default(),
            Box::new(move || {
                entered.send(()).unwrap();
                let _ = blocked.recv_timeout(Duration::from_secs(5));
                Box::new(())
            }),
        )
        .unwrap();
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    while runtime.has_capacity() {
        runtime.notify(noop.clone(), Default::default()).unwrap();
    }
    app.frame(vec![egui::Event::PointerMoved(egui::pos2(1100., pos.y))]);
    assert!(!app.ctx.input(|i| i.pointer.primary_down()));
    outside.woken.recv_timeout(Duration::from_secs(5)).unwrap();
    app.host.file_drag_events();
    resume.send(()).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !app.host.runtime.has_capacity() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    app.settle();
    assert_eq!(app.host.model["info"], "Dropped 1 item");
    outside.close(&mut app);
    assert!(path.exists());
}
