// SPDX-License-Identifier: MIT OR Apache-2.0
//! The toolkit test binary owns the headless server and the other client.
//! Set MIX_TEST_DRAG_EXE to the toolkit --lib test executable built with
//! feature layer and run this lib-viu test with --ignored.
use super::HostedApp;
mod relay;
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

#[test]
#[ignore = "needs the toolkit --lib test executable with layer"]
fn dopus_drag_to_another_wayland_client() {
    let (server, client) = UnixStream::pair().unwrap();
    let window = Connection::from_socket(client).unwrap();
    let mut app = HostedApp::dopus();
    assert!(crate::tree_table::offers_files(&app.ctx));
    let pos = app.host.view.geometry["left-tree.row.1"].center();
    let path = app.fixture.path().join("left/b");
    let mut peer = Command::new(std::env::var_os("MIX_TEST_DRAG_EXE").unwrap())
        .args([
            "--ignored",
            "--exact",
            "file_drag::tests::receive_dopus_drag",
        ])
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
    let (tx, rx) = mpsc::channel();
    // SAFETY: the source is dropped before surface and window.
    app.host.file_drag = unsafe {
        toolkit::file_drag::Source::new(
            RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
                NonNull::new(window.backend().display_ptr().cast()).unwrap(),
            )),
            RawWindowHandle::Wayland(WaylandWindowHandle::new(
                NonNull::new(surface.id().as_ptr().cast()).unwrap(),
            )),
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
    };
    let mut state = Window::default();
    while !state.0 {
        queue.blocking_dispatch(&mut state).unwrap();
    }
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
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    app.host.file_drag_events();
    resume.send(()).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !app.host.runtime.has_capacity() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    app.settle();
    assert_eq!(app.host.model["info"], "Dropped 1 item(s)");
    app.host.file_drag = None;
    surface.destroy();
    window.flush().unwrap();
    assert!(peer.wait().unwrap().success());
    assert!(path.exists());
}
