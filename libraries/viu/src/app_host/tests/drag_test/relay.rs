// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use std::{os::unix::net::UnixListener, time::Instant};

fn receiver() -> HostedApp {
    let fixture = tempfile::tempdir().unwrap();
    std::fs::write(
        fixture.path().join("scene.mix"),
        r#"---
scene: 1
name: receiver
citizen: receiver
---
```mix
{root:{widget:"button",label:"Receive",on_click:"receiver.press"}}
```
"#,
    )
    .unwrap();
    std::fs::write(
        fixture.path().join("app.mix"),
        r#"$ctx=viu_context()
fn report($args)
  send "viu-local" "scenes.model" body={generation:$ctx.generation,value:{received:$args}}
end
report(nil)
on viu.files.dropped
  report($event.args)
end
"#,
    )
    .unwrap();
    HostedApp::new(
        crate::app_host::Bundle::load(fixture.path(), &[]).unwrap(),
        fixture,
    )
}

fn display(conn: &Connection) -> RawDisplayHandle {
    RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(conn.backend().display_ptr().cast()).unwrap(),
    ))
}

fn attach(
    app: &mut HostedApp,
    conn: &Connection,
    child: bool,
) -> (
    WlSurface,
    wayland_client::EventQueue<Window>,
    mpsc::Receiver<()>,
) {
    let (globals, mut queue) = registry_queue_init::<Window>(conn).unwrap();
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 1..=1, ()).unwrap();
    let surface = compositor.create_surface(&qh, ());
    surface.frame(&qh, ());
    surface.commit();
    if child {
        compositor.create_surface(&qh, ()).commit();
    }
    queue.roundtrip(&mut Window::default()).unwrap();
    let (tx, rx) = mpsc::channel();
    // SAFETY: both workers are shut down before their windows.
    app.host.connect_file_drag(&app.ctx, || unsafe {
        toolkit::file_drag::Source::new(
            display(conn),
            RawWindowHandle::Wayland(WaylandWindowHandle::new(
                NonNull::new(surface.id().as_ptr().cast()).unwrap(),
            )),
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
    });
    (surface, queue, rx)
}

#[test]
fn no_device_without_files_or_handler() {
    let mut app = super::super::keyboard_scene();
    app.host
        .connect_file_drag(&app.ctx, || panic!("unexpected file worker"));
}

struct Peer(std::process::Child);
impl Drop for Peer {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn relay(mode: &str) {
    // On assertion failure the workers must still drop before their displays.
    let (origin, dest);
    let mut app = HostedApp::dopus_with_handler(mode == "return");
    let mut target = if mode == "no-handler" {
        HostedApp::dopus()
    } else {
        receiver()
    };
    let pos = app.host.view.geometry["left-tree.row.1"].center();
    let mut paths = vec![app.fixture.path().join("left/b")];
    if mode == "two" {
        app.click("left-tree.row.1");
        app.key(egui::Key::ArrowDown, egui::Modifiers::SHIFT);
        app.assert_selection(&["b", "c"]);
        paths.push(app.fixture.path().join("left/c"));
    }
    let socket = app.fixture.path().join("peer");
    let listener = UnixListener::bind(&socket).unwrap();
    let (server, client) = UnixStream::pair().unwrap();
    let child = Command::new(std::env::var_os("MIX_TEST_DRAG_EXE").unwrap())
        .args([
            "--ignored",
            "--exact",
            "file_drag::tests::relay::relay_between_apps",
            "--nocapture",
        ])
        .stdin(Stdio::from(OwnedFd::from(server)))
        .env(
            "MIX_TEST_DRAG_ROW",
            serde_json::json!([pos.x, pos.y]).to_string(),
        )
        .env("MIX_TEST_RELAY", mode)
        .env("MIX_TEST_TARGET", socket)
        .spawn()
        .unwrap();
    let mut peer = Peer(child);
    origin = Connection::from_socket(client).unwrap();
    dest = Connection::from_socket(listener.accept().unwrap().0).unwrap();
    let (first, mut a, awake) = attach(&mut app, &origin, false);
    let (second, mut b, dropped) = attach(&mut target, &dest, true);
    assert!(
        target.host.file_drag.is_some(),
        "a receiver or source needs a data device"
    );
    // SAFETY: kept alive until the paste worker is done.
    let mut clipboard = unsafe {
        crate::terminal::clipboard::Clipboard::new(Some(display(&dest)), Arc::new(|| {}))
    };
    let mut window = Window::default();
    while !window.0 {
        a.blocking_dispatch(&mut window).unwrap();
    }
    app.frame(vec![egui::Event::PointerMoved(pos)]);
    app.frame(vec![egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    }]);
    app.frame(vec![egui::Event::PointerMoved(pos + egui::vec2(20., 0.))]);
    app.frame(vec![egui::Event::PointerMoved(egui::pos2(1100., pos.y))]);
    let limit = Instant::now() + Duration::from_secs(8);
    let mut frames = 0;
    while awake.try_recv().is_err() {
        assert!(Instant::now() < limit, "no result for {mode}");
        target.frame(vec![]);
        frames += 1;
        std::thread::sleep(Duration::from_millis(10));
    }
    app.settle();
    if matches!(mode, "one" | "two") {
        dropped.recv_timeout(Duration::from_secs(2)).unwrap();
        target.settle();
        assert_eq!(
            target.host.model["received"],
            serde_json::json!({"paths":paths})
        );
        assert_eq!(
            app.host.model["info"],
            format!("Dropped {} item(s)", paths.len())
        );
    } else {
        if mode == "stall" {
            assert!(frames > 5);
        }
        assert_eq!(app.host.model["info"], "Drag cancelled");
        target.settle();
        assert!(target.host.model["received"].is_null());
    }
    let mut window = Window::default();
    while !window.0 {
        b.blocking_dispatch(&mut window).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        clipboard.read(1, false);
        let result = loop {
            if let Some((_, result)) = clipboard.take().pop() {
                break result;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        };
        if let Ok(text) = result {
            assert_eq!(text, "still here");
            break;
        }
        assert!(Instant::now() < deadline, "paste failed");
    }
    drop(clipboard);
    app.host.file_drag = None;
    target.host.file_drag = None;
    second.destroy();
    first.destroy();
    origin.flush().unwrap();
    assert!(peer.0.wait().unwrap().success());
}

#[test]
#[ignore = "needs toolkit peer"]
fn drop_to_mix_handler_then_paste() {
    relay("one")
}
#[test]
#[ignore = "needs toolkit peer"]
fn two_selected_rows() {
    relay("two")
}
#[test]
#[ignore = "needs toolkit peer"]
fn no_handler_refuses() {
    relay("no-handler")
}
#[test]
#[ignore = "needs toolkit peer"]
fn text_only_refused() {
    relay("text")
}
#[test]
#[ignore = "needs toolkit peer"]
fn silent_sender_times_out_while_frames_continue() {
    relay("stall")
}
#[test]
#[ignore = "needs toolkit peer"]
fn return_to_origin_refused() {
    relay("return")
}
