// SPDX-License-Identifier: MIT OR Apache-2.0
//! Screenshot's drag handle and its picture, on the real app: its own jobs
//! render the pictures.
use super::*;
use crate::annotation::{document::Point, viewport::Viewport};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Instant,
};

const HANDLE: &str = "file_actions.command.file.drag";
const WHITE: [u8; 4] = [255, 255, 255, 255];
/// Screenshot's default ink, which redaction paints opaque.
const INK: [u8; 4] = [194, 23, 37, 255];

/// Screenshot with nothing open. With `hold`, a copy of it whose render job
/// waits for as long as the `hold` file exists.
fn screenshot(hold: bool) -> HostedApp {
    let fixture = tempfile::tempdir_in("/var/tmp").unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let mut app = source.join("apps/screenshot");
    if hold {
        let copy = fixture.path().join("apps/screenshot");
        std::fs::create_dir_all(&copy).unwrap();
        for entry in std::fs::read_dir(&app).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), copy.join(entry.file_name())).unwrap();
        }
        std::os::unix::fs::symlink(source.join("libraries"), fixture.path().join("libraries"))
            .unwrap();
        let job = std::fs::read_to_string(copy.join("job.mix")).unwrap();
        let start = "  $a=$event.args\n";
        assert!(job.contains(start));
        let wait = format!(
            "{start}  if $a.op==\"render\" then while exists(\"{}\") sleep(0.01) end end\n",
            fixture.path().join("hold").display()
        );
        std::fs::write(copy.join("job.mix"), job.replace(start, &wait)).unwrap();
        app = copy;
    }
    let args = [
        "comp".to_owned(),
        fixture.path().join("saved").to_str().unwrap().to_owned(),
        fixture.path().join("raw").to_str().unwrap().to_owned(),
    ];
    let mut bundle = crate::bundle::Bundle::load(&app, &args).unwrap();
    bundle.program.source.push_str(
        "\non test.open\n  $state=$op.work($state,{op:\"open\",path:$event.args.path},false);$state=publish_model($state)\nend\n",
    );
    HostedApp::new(bundle, fixture)
}

/// The handle as the model has it; null without one.
fn handle(app: &HostedApp) -> Value {
    app.host.model["values"]["file_actions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["id"] == "file.drag")
        .cloned()
        .unwrap_or_default()
}

/// The file an enabled handle offers.
fn offered(app: &HostedApp) -> Option<PathBuf> {
    let item = handle(app);
    (item["enabled"] == true)
        .then(|| item["drag_paths"][0].as_str().map(PathBuf::from))
        .flatten()
}

/// Run frames until the handle offers a file other than `old`, then lay it out.
fn offers_after(app: &mut HostedApp, old: Option<&Path>) -> PathBuf {
    let limit = Instant::now() + Duration::from_secs(60);
    let path = loop {
        if let Some(path) = offered(app).filter(|path| Some(path.as_path()) != old) {
            break path;
        }
        assert!(
            Instant::now() < limit,
            "no new picture: {} {}",
            app.host.model["status_detail"],
            handle(app)
        );
        app.frame(vec![]);
        std::thread::sleep(Duration::from_millis(5));
    };
    app.frame(vec![]);
    app.frame(vec![]);
    path
}

/// Open a plain white picture, and return what the handle then offers.
fn open_picture(app: &mut HostedApp) -> PathBuf {
    assert!(handle(app).is_null(), "a handle without a picture");
    let path = app.fixture.path().join("picture.png");
    image::RgbaImage::from_pixel(64, 48, image::Rgba(WHITE))
        .save(&path)
        .unwrap();
    app.host.dispatch(
        "test.open".into(),
        json!({"path":path}),
        Default::default(),
        None,
    );
    app.settle();
    offers_after(app, None)
}

fn intent(app: &mut HostedApp, body: Value) {
    app.host
        .dispatch("screenshot.intent".into(), body, Default::default(), None);
    app.settle();
}

fn command(app: &mut HostedApp, command: &str) {
    intent(
        app,
        json!({"id":"tools","action":"command","value":{"command":command}}),
    );
}

/// Annotate the picture as a drag on the canvas does.
fn redact(app: &mut HostedApp, from: u32, to: u32) {
    command(app, "tool.redact");
    intent(
        app,
        json!({"id":"preview","action":"gesture","value":{"scale":1.0,
            "points":[{"x":from,"y":from},{"x":to,"y":to}]}}),
    );
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    }
}

/// Press on the handle, move, and cross the window's edge.
fn drag_out(app: &mut HostedApp, pos: egui::Pos2) {
    begin_drag(app, pos);
    app.frame(vec![egui::Event::PointerMoved(egui::pos2(1100., pos.y))]);
}

fn begin_drag(app: &mut HostedApp, pos: egui::Pos2) {
    app.frame(vec![egui::Event::PointerMoved(pos)]);
    app.frame(vec![press(pos, true)]);
    app.frame(vec![egui::Event::PointerMoved(pos + egui::vec2(20., 0.))]);
}

#[test]
fn screenshot_withdraws_a_held_picture_before_crossing_the_edge() {
    for canvas in [false, true] {
        let mut app = screenshot(false);
        let plain = open_picture(&mut app);
        let pos = if canvas {
            on_picture(&app, 40., 40.)
        } else {
            app.host.view.geometry[HANDLE].center()
        };
        begin_drag(&mut app, pos);
        assert!(egui::DragAndDrop::has_any_payload(&app.ctx));
        redact(&mut app, 8, 24);
        offers_after(&mut app, Some(&plain));
        app.frame(vec![egui::Event::PointerMoved(egui::pos2(1100., pos.y))]);
        assert!(
            !egui::DragAndDrop::has_any_payload(&app.ctx),
            "canvas={canvas}"
        );
    }
}

#[test]
#[ignore = "needs the toolkit --lib test executable with layer"]
fn screenshot_close_before_drag_ended_keeps_the_handed_file() {
    let mut app = screenshot(false);
    let path = open_picture(&mut app);
    let pos = app.host.view.geometry[HANDLE].center();
    let outside = Outside::new(
        &mut app,
        "file_drag::tests::receive_hosted_drag",
        pos,
        &path,
    );
    begin_drag(&mut app, pos);
    // Withhold the outcome from the host's next pump until after quit.
    let input = egui::RawInput {
        screen_rect: Some(app.ctx.viewport_rect()),
        events: vec![egui::Event::PointerMoved(egui::pos2(1100., pos.y))],
        ..Default::default()
    };
    app.ctx
        .run_ui(input, |ui| app.host.frame(ui))
        .drop_without_applying_deltas();
    let source = app.host.file_drag.take();
    outside.woken.recv_timeout(Duration::from_secs(5)).unwrap();
    command(&mut app, "file.quit");
    drop(source);
    outside.close(&mut app);
    assert_picture(&path, &[(16, WHITE)]);
}

#[test]
fn screenshot_zoom_before_the_drag_threshold_keeps_the_press_hit() {
    let mut app = screenshot(false);
    let plain = open_picture(&mut app);
    command(&mut app, "tool.rectangle");
    intent(
        &mut app,
        json!({"id":"preview","action":"gesture","value":{"scale":10.0,
            "points":[{"x":8,"y":8},{"x":24,"y":24}]}}),
    );
    offers_after(&mut app, Some(&plain));
    command(&mut app, "tool.select");
    app.frame(vec![]);
    let before = selection(&app);
    // Within six points at press, outside that margin after a 25% zoom.
    let pos = on_picture(&app, 24., 16.) + egui::vec2(5.5, 0.);
    app.frame(vec![egui::Event::PointerMoved(pos)]);
    app.frame(vec![press(pos, true)]);
    assert!(!egui::DragAndDrop::has_any_payload(&app.ctx));
    command(&mut app, "view.zoom_in");
    app.frame(vec![]);
    let end = pos + egui::vec2(40., 0.);
    app.frame(vec![egui::Event::PointerMoved(end)]);
    assert!(
        !egui::DragAndDrop::has_any_payload(&app.ctx),
        "zoom turned an annotation press into a file offer",
    );
    app.frame(vec![press(end, false)]);
    assert!(!selection(&app).is_null(), "zoom lost the hit");
    assert_ne!(selection(&app)["points"], before["points"]);
}

#[test]
fn screenshot_drag_handle_uses_the_file_buttons_frame() {
    let mut app = screenshot(false);
    open_picture(&mut app);
    let input = egui::RawInput {
        screen_rect: Some(app.ctx.viewport_rect()),
        ..Default::default()
    };
    let mut output = app.ctx.run_ui(input, |ui| app.host.frame(ui));
    output.textures_delta.clear();
    // A fill marks the button; high contrast adds an outline.
    let frame = |id: &str| {
        let bounds = app.host.view.geometry[id];
        let painted: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if rect.rect == bounds
                        && (rect.fill != egui::Color32::TRANSPARENT || !rect.stroke.is_empty()) =>
                {
                    Some((rect.fill, rect.stroke, rect.corner_radius))
                }
                _ => None,
            })
            .collect();
        assert!(!painted.is_empty(), "{id} has no frame at rest");
        (painted, bounds.height())
    };
    assert_eq!(frame(HANDLE), frame("file_actions.command.file.copy"));
    assert_eq!(frame(HANDLE), frame("file_actions.command.file.save"));
    let bounds = app.host.view.geometry[HANDLE];
    assert_eq!(bounds.width(), bounds.height());
    app.click(HANDLE);
    assert_eq!(
        app.host.model["status_detail"],
        "Drag this handle onto another app to give it the picture"
    );
}

/// The full-size picture at `path`, private, with these pixels.
fn assert_picture(path: &Path, pixels: &[(u32, [u8; 4])]) {
    let mode = std::fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{}", path.display());
    let picture = image::open(path).unwrap().into_rgba8();
    assert_eq!(picture.dimensions(), (64, 48));
    for &(at, colour) in pixels {
        assert_eq!(picture.get_pixel(at, at).0, colour, "pixel {at}");
    }
}

#[test]
#[ignore = "needs the toolkit --lib test executable with layer"]
fn screenshot_picture_reaches_another_wayland_client() {
    let mut app = screenshot(false);
    let plain = open_picture(&mut app);
    assert!(crate::drag_paths::offers_files(&app.ctx));
    assert_picture(&plain, &[(16, WHITE)]);
    redact(&mut app, 8, 24);
    let path = offers_after(&mut app, Some(&plain));
    assert!(path.starts_with(app.fixture.path().join("raw")));

    let pos = app.host.view.geometry[HANDLE].center();
    let outside = Outside::new(
        &mut app,
        "file_drag::tests::receive_hosted_drag",
        pos,
        &path,
    );
    drag_out(&mut app, pos);
    outside.woken.recv_timeout(Duration::from_secs(5)).unwrap();
    app.frame(vec![]);
    assert_eq!(app.host.model["status_detail"], "Picture dropped");
    outside.close(&mut app);
    assert_picture(&path, &[(16, INK), (40, WHITE)]);

    // Newer pictures and closing the app leave the file the target was given.
    let mut newest = path.clone();
    for edit in 0..4 {
        redact(&mut app, 30 + edit, 34 + edit);
        newest = offers_after(&mut app, Some(&newest));
    }
    intent(
        &mut app,
        json!({"id":"gold-menu","action":"command","value":{"command":"file.quit"}}),
    );
    let instance = app.host.model["values"]["dialog"]["instance"].clone();
    intent(
        &mut app,
        json!({"id":"dialog","action":"answer",
            "value":{"instance":instance,"choice":"discard","field":null}}),
    );
    assert!(!newest.exists(), "closing left an undropped preview");
    assert_picture(&path, &[(16, INK), (32, WHITE)]);
}

#[test]
#[ignore = "needs the toolkit --lib test executable with layer"]
fn screenshot_cancelled_drag_keeps_nothing_back() {
    let mut app = screenshot(false);
    let path = open_picture(&mut app);
    let pos = app.host.view.geometry[HANDLE].center();
    let outside = Outside::new(&mut app, "file_drag::tests::cancel_hosted_drag", pos, &path);
    drag_out(&mut app, pos);
    outside.woken.recv_timeout(Duration::from_secs(5)).unwrap();
    app.frame(vec![]);
    assert_eq!(app.host.model["status_detail"], "Drag cancelled");
    outside.close(&mut app);
    // The same picture is still on offer, and is cleared away like any other.
    assert_eq!(offered(&app), Some(path.clone()));
    let mut newest = path.clone();
    for edit in 0..3 {
        redact(&mut app, 30 + edit, 34 + edit);
        newest = offers_after(&mut app, Some(&newest));
    }
    assert!(!path.exists(), "a cancelled drag kept its picture");
}

#[test]
fn screenshot_handle_waits_for_the_picture_being_drawn() {
    let mut app = screenshot(true);
    let plain = open_picture(&mut app);
    let pos = app.host.view.geometry[HANDLE].center();

    // A click only says what the handle is for.
    app.click(HANDLE);
    app.frame(vec![]);
    assert_eq!(
        app.host.model["status_detail"],
        "Drag this handle onto another app to give it the picture"
    );
    assert_eq!(offered(&app), Some(plain.clone()));

    let hold = app.fixture.path().join("hold");
    std::fs::write(&hold, "").unwrap();
    redact(&mut app, 8, 24);
    app.frame(vec![]);
    app.frame(vec![]);
    let item = handle(&app);
    assert_eq!(item["enabled"], false, "{item}");
    assert_eq!(item["drag_paths"], json!([]));
    app.frame(vec![egui::Event::PointerMoved(pos)]);
    app.frame(vec![press(pos, true)]);
    app.frame(vec![egui::Event::PointerMoved(pos + egui::vec2(20., 0.))]);
    assert!(!egui::DragAndDrop::has_any_payload(&app.ctx));
    app.frame(vec![press(pos + egui::vec2(20., 0.), false)]);

    std::fs::remove_file(&hold).unwrap();
    let path = offers_after(&mut app, Some(&plain));
    assert_picture(&path, &[(16, INK), (40, WHITE)]);
    // The same gesture now starts a drag.
    let pos = app.host.view.geometry[HANDLE].center();
    app.frame(vec![egui::Event::PointerMoved(pos)]);
    app.frame(vec![press(pos, true)]);
    app.frame(vec![egui::Event::PointerMoved(pos + egui::vec2(20., 0.))]);
    assert!(egui::DragAndDrop::has_any_payload(&app.ctx));
    app.frame(vec![press(pos + egui::vec2(20., 0.), false)]);
}

/// Where the picture's pixel `(x, y)` is drawn.
fn on_picture(app: &HostedApp, x: f32, y: f32) -> egui::Pos2 {
    let rect = app.host.view.geometry["preview"];
    let view = Viewport::fit(
        (64, 48),
        (rect.width(), rect.height()),
        1.0,
        Point { x: 0., y: 0. },
    );
    rect.min
        + egui::vec2(
            view.origin.x + x * view.scale,
            view.origin.y + y * view.scale,
        )
}

/// A picture redacted from pixel 8 to 24, then `tool`. Returns the redacted
/// picture's file, which is what is on offer.
fn redacted(app: &mut HostedApp, tool: &str) -> PathBuf {
    let plain = open_picture(app);
    redact(app, 8, 24);
    let path = offers_after(app, Some(&plain));
    command(app, tool);
    app.frame(vec![]);
    app.frame(vec![]);
    path
}

/// The selected annotation as the canvas has it.
fn selection(app: &HostedApp) -> Value {
    app.host.model["values"]["preview"]["selection"].clone()
}

/// Run frames until the app has answered with something `done` accepts.
fn wait_for(app: &mut HostedApp, done: impl Fn(&HostedApp) -> bool) {
    let limit = Instant::now() + Duration::from_secs(60);
    while !done(app) {
        assert!(
            Instant::now() < limit,
            "the app never answered: {} {}",
            app.host.model["status_detail"],
            selection(app)
        );
        app.frame(vec![]);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Drag from `pos` out of the window and back, and let go 40 points along.
/// Returns whether anything was on offer while the pointer was outside.
fn drag_out_and_back(app: &mut HostedApp, pos: egui::Pos2) -> bool {
    drag_out(app, pos);
    let offered = egui::DragAndDrop::has_any_payload(&app.ctx);
    let end = pos + egui::vec2(40., 0.);
    app.frame(vec![egui::Event::PointerMoved(end)]);
    app.frame(vec![press(end, false)]);
    offered
}

#[test]
#[ignore = "needs the toolkit --lib test executable with layer"]
fn screenshot_select_drags_the_picture_from_an_empty_part() {
    let mut app = screenshot(false);
    let path = redacted(&mut app, "tool.select");
    let selected = selection(&app);
    assert!(!selected.is_null());

    let pos = on_picture(&app, 40., 40.);
    let outside = Outside::new(
        &mut app,
        "file_drag::tests::receive_hosted_drag",
        pos,
        &path,
    );
    drag_out(&mut app, pos);
    outside.woken.recv_timeout(Duration::from_secs(5)).unwrap();
    app.frame(vec![]);
    assert_eq!(app.host.model["status_detail"], "Picture dropped");
    // The canvas let go: nothing moved or lost its selection, and no stroke is
    // left half-drawn.
    assert_eq!(selection(&app), selected);
    let stroke = egui::Id::unique(("canvas-points", "preview"));
    let left = app
        .ctx
        .data(|data| data.get_temp::<(Vec<Point>, f32)>(stroke));
    assert!(
        left.is_none_or(|(points, _)| points.is_empty()),
        "a stroke is left"
    );
    outside.close(&mut app);
    assert_picture(&path, &[(16, INK), (40, WHITE)]);
}

#[test]
fn screenshot_select_moves_an_annotation_dragged_from_it() {
    let mut app = screenshot(false);
    redacted(&mut app, "tool.select");
    let before = selection(&app);
    let pos = on_picture(&app, 16., 16.);
    assert!(!drag_out_and_back(&mut app, pos), "the picture left");
    wait_for(&mut app, |app| {
        !selection(app).is_null() && selection(app)["points"] != before["points"]
    });
}

#[test]
fn screenshot_arrow_dragged_past_the_edge_stays_an_arrow() {
    let mut app = screenshot(false);
    redacted(&mut app, "tool.arrow");
    let pos = on_picture(&app, 40., 40.);
    assert!(!drag_out_and_back(&mut app, pos), "the picture left");
    wait_for(&mut app, |app| selection(app)["kind"] == "arrow");
}

#[test]
fn screenshot_select_drag_that_stays_in_the_window_is_as_before() {
    let mut app = screenshot(false);
    let path = redacted(&mut app, "tool.select");
    let status = app.host.model["status_detail"].clone();
    let pos = on_picture(&app, 40., 40.);
    let end = pos + egui::vec2(40., 0.);
    app.frame(vec![egui::Event::PointerMoved(pos)]);
    app.frame(vec![press(pos, true)]);
    app.frame(vec![egui::Event::PointerMoved(end)]);
    assert!(
        egui::DragAndDrop::has_any_payload(&app.ctx),
        "the picture is not held"
    );
    app.frame(vec![press(end, false)]);
    // Letting go on empty picture deselects, and edits nothing.
    wait_for(&mut app, |app| selection(app).is_null());
    assert!(!egui::DragAndDrop::has_any_payload(&app.ctx));
    assert_eq!(offered(&app), Some(path));
    assert_eq!(app.host.model["status_detail"], status);
}

/// A scene button's paths are checked when the model arrives.
#[test]
fn a_scene_offering_a_relative_path_is_refused() {
    let fixture = tempfile::tempdir().unwrap();
    std::fs::write(
        fixture.path().join("scene.mix"),
        r#"---
scene: 1
name: offer
citizen: offer
model: {"paths":[]}
---
```mix
{root:{widget:"button",label:"Offer",drag_paths:"= $model.paths"}}
```
"#,
    )
    .unwrap();
    std::fs::write(
        fixture.path().join("app.mix"),
        r#"$ctx=viu_context()
fn offer($paths)
  send "viu-local" "scenes.model" body={generation:$ctx.generation,value:{paths:$paths}}
end
offer(["/home/user/picture.png"])
on offer.relative
  offer(["picture.png"])
end
"#,
    )
    .unwrap();
    let mut app = HostedApp::new(
        crate::bundle::Bundle::load(fixture.path(), &[]).unwrap(),
        fixture,
    );
    assert!(crate::drag_paths::offers_files(&app.ctx));
    app.host
        .dispatch("offer.relative".into(), json!({}), Default::default(), None);
    let limit = Instant::now() + Duration::from_secs(20);
    while app.host.error.is_empty() || !app.host.inflight.is_empty() {
        app.host.pump(&app.ctx);
        assert!(Instant::now() < limit, "the relative path was accepted");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        app.host
            .error
            .contains("drag_paths must contain absolute local paths"),
        "{}",
        app.host.error
    );
    assert_eq!(
        app.host.model["paths"],
        json!(["/home/user/picture.png"]),
        "the refused model replaced the good one"
    );
}
