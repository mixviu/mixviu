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

pub(super) fn display(conn: &Connection) -> RawDisplayHandle {
    RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(conn.backend().display_ptr().cast()).unwrap(),
    ))
}

pub(super) fn window(surface: &WlSurface) -> RawWindowHandle {
    RawWindowHandle::Wayland(WaylandWindowHandle::new(
        NonNull::new(surface.id().as_ptr().cast()).unwrap(),
    ))
}

fn attach(
    app: &mut HostedApp,
    conn: &Connection,
    mode: &str,
) -> (
    WlSurface,
    wayland_client::EventQueue<Window>,
    mpsc::Receiver<()>,
    Option<(WlSurface, toolkit::file_drag::SurfaceGuard)>,
    toolkit::file_drag::SurfaceGuard,
) {
    let (globals, mut queue) = registry_queue_init::<Window>(conn).unwrap();
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 1..=1, ()).unwrap();
    let surface = compositor.create_surface(&qh, ());
    surface.frame(&qh, ());
    surface.commit();
    let child = if mode != "source" {
        let child = compositor.create_surface(&qh, ());
        child.commit();
        let id = egui::ViewportId::from_hash_of(("receiver", "compose"));
        let guard = unsafe {
            toolkit::file_drag::register_surface(&app.ctx, id, window(&child), display(conn))
                .unwrap()
        };
        Some((child, guard))
    } else {
        None
    };
    queue.roundtrip(&mut Window::default()).unwrap();
    let (tx, rx) = mpsc::channel();
    // SAFETY: both workers are shut down before their windows.
    let guard = unsafe {
        toolkit::file_drag::register_surface(
            &app.ctx,
            egui::ViewportId::ROOT,
            window(&surface),
            display(conn),
        )
        .unwrap()
    };
    if mode != "child-hidden" {
        app.host.connect_file_drag(&app.ctx, || {
            toolkit::file_drag::Source::for_viewport(
                &app.ctx,
                egui::ViewportId::ROOT,
                Arc::new(move || {
                    let _ = tx.send(());
                }),
            )
        });
    }
    (surface, queue, rx, child, guard)
}

fn provider(
    ctx: &egui::Context,
    id: egui::ViewportId,
    mode: &str,
) -> crate::app_host::ProviderWindow {
    let viewer = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/dopus/viewer");
    let bundle = if mode == "child-hidden" {
        crate::bundle::Bundle::load(&viewer, &[]).unwrap()
    } else {
        let empty = super::super::keyboard_scene();
        crate::bundle::Bundle::load(empty.fixture.path(), &[]).unwrap()
    };
    crate::app_host::ProviderWindow::new(bundle, ctx, id)
}

fn draw(ctx: &egui::Context, id: egui::ViewportId, provider: &mut crate::app_host::ProviderWindow) {
    let mut raw = egui::RawInput {
        viewport_id: id,
        ..Default::default()
    };
    raw.viewports.insert(id, Default::default());
    ctx.run_ui(raw, |ui| provider.show(ui))
        .drop_without_applying_deltas();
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
    if mode == "child-hidden" {
        image::RgbaImage::new(2, 2)
            .save_with_format(&paths[0], image::ImageFormat::Png)
            .unwrap();
    }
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
        .env("MIX_TEST_DRAG_RELAY", mode)
        .env("MIX_TEST_DRAG_TARGET", socket)
        .spawn()
        .unwrap();
    let mut peer = Peer(child);
    origin = Connection::from_socket(client).unwrap();
    dest = Connection::from_socket(listener.accept().unwrap().0).unwrap();
    let (first, mut a, awake, _, origin_guard) = attach(&mut app, &origin, "source");
    let (second, mut b, dropped, mut child, dest_guard) = attach(&mut target, &dest, mode);
    let id = egui::ViewportId::from_hash_of(("receiver", "compose"));
    let mut viewer =
        matches!(mode, "child-hidden" | "child-refuse").then(|| provider(&target.ctx, id, mode));
    if let Some(viewer) = &mut viewer {
        let limit = Instant::now() + Duration::from_secs(4);
        while !viewer.host.ready {
            draw(&target.ctx, id, viewer);
            assert!(Instant::now() < limit, "{:?}", viewer.state());
        }
        draw(&target.ctx, id, viewer);
    }
    if matches!(mode, "child-open" | "child-close") {
        let scene = std::fs::read_to_string(target.fixture.path().join("scene.mix")).unwrap();
        let model = serde_json::json!({"frame":{"groups":{
            "gold-menu":{"preferred":80,"minimum":0,"align":"left","order":0,"shrink":1},
            "gold-title":{"preferred":80,"minimum":0,"align":"center","order":1,"shrink":1},
            "gold-toolbar":{"preferred":80,"minimum":0,"align":"right","order":2,"shrink":1},
            "gold-captions":{"preferred":"window.captions","minimum":"window.captions","align":"window.captions","order":3,"shrink":null}
        }}});
        let windows = serde_json::json!({"native_windows":[{
            "key":"compose","title":"Compose","size":[400,300],"scene":scene,"model":model
        }]});
        target.host.windows.validate(&windows).unwrap();
        target.host.windows.sync(
            &target.ctx,
            "receiver",
            &windows,
            &Default::default(),
            false,
        );
        target.settle();
    }
    assert!(
        target.host.file_drag.is_some()
            || viewer.as_ref().is_some_and(|v| v.host.file_drag.is_some()),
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
    if mode == "child-close" {
        let mut ready = Window::default();
        while !ready.0 {
            b.blocking_dispatch(&mut ready).unwrap();
        }
        let (surface, guard) = child.take().unwrap();
        drop(guard);
        surface.destroy();
        dest.flush().unwrap();
    }
    let limit = Instant::now() + Duration::from_secs(8);
    let mut frames = 0;
    while awake.try_recv().is_err() {
        assert!(Instant::now() < limit, "no result for {mode}");
        if mode.starts_with("child-") {
            target.settle();
        } else {
            target.frame(vec![]);
        }
        frames += 1;
        std::thread::sleep(Duration::from_millis(10));
    }
    if mode == "reload" {
        let bundle = crate::bundle::Bundle::load(target.fixture.path(), &[]).unwrap();
        app.host.runtime.load(bundle.program).unwrap();
        let seq = app.host.runtime.sequence();
        app.host.file_drag_events();
        assert_eq!(
            app.host.runtime.sequence(),
            seq,
            "old outcome reached new runtime"
        );
    } else {
        app.settle();
    }
    if mode == "child-hidden" {
        let viewer = viewer.as_mut().unwrap();
        while viewer.state()["image"].is_null() {
            draw(&target.ctx, id, viewer);
            assert!(Instant::now() < limit, "{:?}", viewer.state());
        }
        assert_eq!(viewer.state()["path"], serde_json::json!(paths[0]));
        assert_eq!(
            viewer.state()["image"]["original_size"],
            serde_json::json!([2, 2])
        );
        assert!(target.host.model["received"].is_null());
    } else if mode == "child-open" {
        target.settle();
        assert_eq!(
            target.host.model["received"],
            serde_json::json!({"paths":paths,"window":"compose"})
        );
        assert!(dropped.try_recv().is_err(), "root also received the drop");
    } else if matches!(mode, "one" | "two" | "reload") {
        dropped.recv_timeout(Duration::from_secs(2)).unwrap();
        target.settle();
        assert_eq!(
            target.host.model["received"],
            serde_json::json!({"paths":paths})
        );
        if mode != "reload" {
            let said = ["", "Dropped 1 item", "Dropped 2 items"][paths.len()];
            assert_eq!(app.host.model["info"], said);
        }
    } else {
        if mode == "stall" {
            assert!(frames > 5);
        }
        assert_eq!(app.host.model["info"], "Drag cancelled");
        target.settle();
        assert!(target.host.model["received"].is_null());
    }
    let mut window = Window::default();
    while mode != "child-close" && !window.0 {
        b.blocking_dispatch(&mut window).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    let ctx = egui::Context::default();
    loop {
        clipboard.read(&ctx, 1, false);
        let result = loop {
            if let Some((_, result)) = clipboard.take(&ctx).pop() {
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
    drop(viewer);
    drop(child);
    drop(dest_guard);
    drop(origin_guard);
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

#[test]
#[ignore = "needs toolkit peer"]
fn viewer_under_hidden_shell() {
    relay("child-hidden")
}
#[test]
#[ignore = "needs toolkit peer"]
fn only_composer_gets_window_field() {
    relay("child-open")
}
#[test]
#[ignore = "needs toolkit peer"]
fn closing_child_aborts_read() {
    relay("child-close")
}
#[test]
#[ignore = "needs toolkit peer"]
fn unhandled_child_refuses() {
    relay("child-refuse")
}
#[test]
#[ignore = "needs toolkit peer"]
fn reload_discards_drag_result() {
    relay("reload")
}
