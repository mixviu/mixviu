// SPDX-License-Identifier: MIT OR Apache-2.0
//! Dopus uses the generic runtime and frame, with no file-manager Rust host.
use serde_json::json;
use std::{
    path::PathBuf,
    rc::Rc,
    sync::{Arc, mpsc},
    time::Duration,
};
use viu::runtime::{Completion, Runtime};

/// A context with the interface text at 18 points, times `text_scale`, and its
/// chooser metrics as the host gives them. Without motion, so that a scroll
/// ends in the frame after it starts.
fn chooser_look(text_scale: f64, height: f32) -> (egui::Context, serde_json::Value, f32) {
    let ctx = egui::Context::default();
    let theme = toolkit::Theme::embedded()
        .with_overlay(toolkit::theme::Overlay {
            size: Some(18.0),
            ..Default::default()
        })
        .unwrap()
        .with_ui(settings::model::CommonUi {
            text_scale,
            reduced_motion: true,
            ..Default::default()
        });
    viu::appearance::install_theme(&ctx, &theme).unwrap();
    // The window is never shorter than the host lets it be.
    let height = height.max(viu::chooser_host::minimum_height(&ctx, 240.0));
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(615.0, height),
        )),
        ..Default::default()
    };
    ctx.run_ui(input, |_| {}).drop_without_applying_deltas();
    let metrics = viu::chooser_host::metrics(&ctx);
    assert_eq!(metrics["height"], json!(height));
    (ctx, metrics, height)
}

fn chooser_frame(
    source: &str,
    model: serde_json::Value,
    description: &str,
) -> (viu::view::SceneView, egui::Context, egui::accesskit::NodeId) {
    assert_eq!(model["frame"]["title_tooltip"], description);
    let mut view = viu::gold_frame::mount(source, model).unwrap();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    viu::appearance::install(&ctx);
    let output = show_chooser_frame(&ctx, &mut view, 615.0);
    let update = output.platform_output.accesskit_update.as_ref().unwrap();
    let root = update.tree.as_ref().unwrap().root;
    let (_, window) = update.nodes.iter().find(|(id, _)| *id == root).unwrap();
    assert_eq!(window.role(), egui::accesskit::Role::Window);
    assert_eq!(window.description(), Some(description));
    output.drop_without_applying_deltas();
    (view, ctx, root)
}

fn show_chooser_frame(
    ctx: &egui::Context,
    view: &mut viu::view::SceneView,
    width: f32,
) -> egui::FullOutput {
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 450.),
            )),
            ..Default::default()
        },
        |ui| {
            view.show(ui);
        },
    )
}

fn done(runtime: &Runtime, wakes: &mpsc::Receiver<()>) -> Completion {
    wakes.recv_timeout(Duration::from_secs(30)).unwrap();
    let result = runtime.try_completion().unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    result
}

struct FileOpsBus {
    reject_start: bool,
    publications: mpsc::Sender<serde_json::Value>,
    refuse_first_publish: std::cell::Cell<bool>,
}

impl mix::BusHandler for FileOpsBus {
    fn send<'a>(
        &'a self,
        target: &'a str,
        command: &'a str,
        args: &'a mix::value::Value,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<(i32, mix::value::Value)>> {
        Box::pin(async move {
            match (target, command) {
                ("viu-local", "jobs.start") => Ok(if self.reject_start {
                    (
                        10,
                        viu::runtime::from_json(json!({"error_code":"INVALID_JOB"}))?,
                    )
                } else {
                    (0, mix::value::Value::Nil)
                }),
                ("noded", "topic.publish") => {
                    let args = viu::runtime::to_json(args)?;
                    assert_eq!(args["name"], "dopus.job.completed");
                    let frame = args["body"].as_str().unwrap();
                    let payload = frame
                        .strip_prefix("---\ncommand: dopus.job.completed\n---\n")
                        .unwrap();
                    self.publications
                        .send(serde_json::from_str(payload).unwrap())
                        .unwrap();
                    Ok((
                        if self.refuse_first_publish.replace(false) {
                            10
                        } else {
                            0
                        },
                        mix::value::Value::Nil,
                    ))
                }
                ("viu-local", "native.executed") => Ok((0, mix::value::Value::Nil)),
                _ => panic!("unexpected Bus call {target} {command}"),
            }
        })
    }

    fn emit<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a mix::value::Value,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn port_exists<'a>(
        &'a self,
        _: &'a str,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn next_incoming<'a>(
        &'a self,
    ) -> mix::evaluator::BusFuture<'a, Option<mix::evaluator::IncomingEvent>> {
        Box::pin(async { None })
    }
}

#[test]
fn file_job_refusals_and_completion_use_the_dopus_bus_contract() {
    let fixture = tempfile::tempdir().unwrap();
    let left = fixture.path().join("left");
    let right = fixture.path().join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    std::fs::write(left.join("selected.txt"), "fixture").unwrap();
    std::fs::write(
        fixture.path().join("config.conf.mix"),
        json!({"left":{"path":left,"previews":false},"right":{"path":right,"previews":false}})
            .to_string(),
    )
    .unwrap();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/dopus");
    let path = root.join("app.mix");
    let source = format!(
        "$app_args=nil\n{}\non test.complete\n  $completion=$event.args\n  $completion.tag.owner=viu_context().generation\n  dp_job_completed($completion)\n  dp_job_completed($completion)\n  reply(0,\"{{}}\")\nend\n",
        std::fs::read_to_string(&path).unwrap()
    );
    for reject_start in [true, false] {
        let (wake, wakes) = mpsc::channel();
        let (publications, published) = mpsc::channel();
        let mut runtime = Runtime::new(
            8,
            Arc::new(move || {
                let _ = wake.send(());
            }),
            Some(Box::new(move || {
                Rc::new(FileOpsBus {
                    reject_start,
                    publications,
                    refuse_first_publish: std::cell::Cell::new(true),
                })
            })),
        );
        runtime
            .load(viu::runtime::Program {
                source: source.clone(),
                path: path.clone(),
                scene: "file-ops".into(),
                citizen: "file-ops".into(),
            })
            .unwrap();
        done(&runtime, &wakes);
        let mut call = |command: &str, args| {
            runtime.event(command.into(), args).unwrap();
            done(&runtime, &wakes).reply.unwrap()
        };
        call(
            "dopus.initialise",
            json!({"profile":fixture.path(),"app_dir":root,"paths":[left,right]}),
        );
        let rename = call(
            "dopus.execute",
            json!({"id":"file.rename","params":{"from":"selected.txt","pane":"left"}}),
        );
        assert_eq!(rename.rc, 0, "{:?}", rename.body);
        assert!(rename.body["result"].is_null());
        let dialog = call("dopus.dialog", json!({}));
        assert_eq!(dialog.body["dialog"]["name"], "selected.txt");
        call("dopus.dialog", json!({"answer":"cancel"}));
        let missing = call(
            "dopus.execute",
            json!({"id":"file.rename","params":{"from":"missing","name":"selected.txt","pane":"left"}}),
        );
        assert_eq!(missing.body["error_code"], "NOT_FOUND");
        call(
            "dopus.execute",
            json!({"id":"selection.first","params":{"pane":"left"}}),
        );
        let copy = json!({"id":"file.copy-other-pane","params":{"pane":"left"}});
        let queued = call("dopus.execute", copy.clone());
        if reject_start {
            assert_eq!(queued.rc, 10);
            assert_eq!(queued.body["error_code"], "JOB_START_FAILED");
            assert!(
                queued.body["hint"]["reason"]
                    .as_str()
                    .unwrap()
                    .contains("local Viu job service")
            );
            assert_eq!(
                call("dopus.execute", copy).body["error_code"],
                "JOB_START_FAILED"
            );
            assert!(published.try_recv().is_err());
            continue;
        }
        assert_eq!(queued.rc, 0, "{:?}", queued.body);
        assert_eq!(call("dopus.execute", copy).body["error_code"], "BUSY");
        let selected = call(
            "dopus.select",
            json!({"names":["selected.txt"],"pane":"left"}),
        );
        assert_eq!(selected.rc, 0, "{:?}", selected.body);
        let id = &queued.body["result"]["job"];
        let sources: Vec<_> = (0..9).map(|i| format!("/source/{i}")).collect();
        let items: Vec<_> = sources
            .iter()
            .map(|path| json!({"path":path,"ok":true}))
            .collect();
        let outcome = json!({"op":"copy","sources":sources,"destination":right,"items":items});
        call(
            "test.complete",
            json!({"tag":{"id":id},"rc":0,"body":{"ok":true,"result":outcome}}),
        );
        let first = published.try_recv().unwrap();
        assert_eq!(first["job"], *id);
        assert_eq!(first["result"]["truncated"], true);
        assert_eq!(first["result"]["item_count"], 9);
        assert_eq!(first["result"]["items"], json!(items[..8]));
        let fallback = published.try_recv().unwrap();
        assert_eq!(
            fallback,
            json!({
                "job":id,"ok":false,"error_code":"COMPLETION_PUBLISH_FAILED",
                "hint":{"reason":"Read dopus.job.receipt with this job ID for the operation outcome."}
            })
        );
        assert!(
            published.try_recv().is_err(),
            "duplicate completion republished"
        );
        let page = call(
            "dopus.job.receipt",
            json!({"job":id,"offset":first["result"]["next_offset"]}),
        );
        assert_eq!(page.rc, 0);
        assert_eq!(page.body["ok"], true);
        assert_eq!(page.body["result"]["items"], json!(items[8..]));
        assert_eq!(page.body["result"]["sources"], json!(sources[8..]));
        assert!(page.body["result"]["next_offset"].is_null());
    }
}

#[test]
fn chooser_mix_mounts_shared_frame_and_keeps_native_save_focus_and_rows() {
    let fixture = tempfile::tempdir().unwrap();
    let profile = tempfile::tempdir().unwrap();
    std::fs::write(fixture.path().join("notes.txt"), "fixture").unwrap();
    let preference = profile.path().join("places-open.conf.mix");
    std::fs::write(&preference, "true").unwrap();
    let apps = tempfile::tempdir().unwrap();
    let dopus = config::AppDirs::resolve_with("dopus", |key| {
        (key == "MIX_APPS_HOME").then(|| apps.path().to_path_buf())
    })
    .unwrap();
    std::fs::create_dir_all(dopus.config()).unwrap();
    std::fs::write(
        dopus.config().join("config.conf.mix"),
        "places: {width: 0.2, open: true}",
    )
    .unwrap();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/dopus");
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::with_services(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
        viu::runtime::Services {
            application_roots: Some(apps.path().to_path_buf()),
            ..Default::default()
        },
    );
    runtime
        .load(viu::runtime::Program {
            source: std::fs::read_to_string(root.join("chooser.mix")).unwrap(),
            path: root.join("chooser.mix"),
            scene: "chooser".into(),
            citizen: "files-window".into(),
        })
        .unwrap();
    done(&runtime, &rx);
    let save = json!({"id":"request-test","caller":"local:test","home":fixture.path(),"profile":profile.path(),"request":{"mode":"save","title":"Save file","accept_label":"Save","current_folder":fixture.path(),"current_name":"draft.txt","on_behalf_of":"Example","choices":[]}});
    runtime.event("chooser.open".into(), save.clone()).unwrap();
    let completion = done(&runtime, &rx);
    assert_eq!(completion.reply.unwrap().rc, 0);
    let model = completion.model.unwrap();
    assert_eq!(
        model["values"]["files"]["rows"].as_array().unwrap().len(),
        1
    );
    assert_eq!(model["focus"], json!({"id":"name","selection":[0,5]}));
    assert_eq!(model["viewport"]["size"], json!([615, 450]));
    assert_eq!(model["frame"]["status_hidden"], true);
    assert_eq!(model["places_hidden"], true);
    assert_eq!(model["option_rows"], 0);
    assert_eq!(
        model["values"]["gold-title"],
        "Save file — for Example (says local:test)"
    );
    assert_eq!(model["window_title"], "Save file");
    let source = std::fs::read_to_string(root.join("chooser.scene.mix")).unwrap();
    let mut doc = scene::parse(&source).unwrap();
    doc.model = Some(model);
    let resolved = scene::resolve(&doc).unwrap();
    assert!(
        resolved.nodes["root"]
            .ports
            .get("placements")
            .is_some_and(|v| v.is_object()),
        "{:?}",
        resolved
    );
    let description = "Requested by local:test\nFor Example, says local:test";
    let toggle = json!({"command":"intent","id":"places-toggle","action":"activate","value":null});
    runtime
        .event("chooser.call".into(), toggle.clone())
        .unwrap();
    let toggled = done(&runtime, &rx);
    assert_eq!(toggled.reply.unwrap().rc, 0);
    let model = toggled.model.unwrap();
    assert_eq!(model["places_hidden"], false);
    assert_eq!(std::fs::read_to_string(&preference).unwrap(), "true");
    let (mut view, ctx, window_id) = chooser_frame(&source, model, description);
    for id in ["gold-header", "places", "files", "name", "cancel", "accept"] {
        assert!(view.geometry.contains_key(id), "{id}");
    }
    assert!(view.geometry["places-toggle"].right() <= view.geometry["location"].left());
    assert!(!view.geometry.contains_key("identity-pane"));
    assert!(!view.geometry.contains_key("gold-status"));

    let mut narrow_model = view.model().clone();
    let prefix = "The caller's long title ".repeat(8);
    let cue = " — for Example (says local:test)";
    narrow_model["values"]["gold-title"] = json!(format!("{prefix}{cue}"));
    narrow_model["window_title"] = json!(prefix);
    view.apply_model(narrow_model).unwrap();
    let output = show_chooser_frame(&ctx, &mut view, 360.0);
    assert!(output.shapes.iter().any(|shape| {
        matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.text() == prefix && text.galley.elided)
    }));
    assert!(output.shapes.iter().any(|shape| {
        matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.text() == cue && !text.galley.elided
                && text.pos.x + text.galley.size().x <= shape.clip_rect.right() + 1.0)
    }));
    output.drop_without_applying_deltas();

    let mut long_claim = save.clone();
    long_claim["id"] = json!("request-long-claim");
    long_claim["request"]["on_behalf_of"] = json!("W".repeat(128));
    runtime.event("chooser.open".into(), long_claim).unwrap();
    view.apply_model(done(&runtime, &rx).model.unwrap())
        .unwrap();
    let output = show_chooser_frame(&ctx, &mut view, 360.0);
    let metrics = toolkit::chrome::Chrome::of(&ctx).metrics;
    let floor = metrics.body_size.min(metrics.title_size);
    assert!(output.shapes.iter().any(|shape| {
        matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.text().starts_with("for W") && text.galley.elided
                && text.galley.rows[0].glyphs.last().is_some_and(|glyph| glyph.chr == '…'))
    }));
    assert!(output.shapes.iter().any(|shape| {
        matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.text() == "(says local:test)" && !text.galley.elided
                && text.galley.job.sections[0].format.font_id.size >= floor
                && text.pos.x + text.galley.size().x <= shape.clip_rect.right() + 1.0)
    }));
    output.drop_without_applying_deltas();

    let mut without_identity = save.clone();
    without_identity["id"] = json!("request-no-identity");
    without_identity["caller"] = json!("local:portald");
    without_identity["request"]
        .as_object_mut()
        .unwrap()
        .remove("on_behalf_of");
    runtime
        .event("chooser.open".into(), without_identity)
        .unwrap();
    let model = done(&runtime, &rx).model.unwrap();
    assert_eq!(model["frame"]["accessible_description"], "");
    view.apply_model(model).unwrap();
    let output = show_chooser_frame(&ctx, &mut view, 615.0);
    let update = output.platform_output.accesskit_update.as_ref().unwrap();
    let (_, window) = update
        .nodes
        .iter()
        .find(|(id, _)| *id == window_id)
        .unwrap();
    assert_eq!(window.role(), egui::accesskit::Role::Window);
    assert_eq!(window.description(), None);
    output.drop_without_applying_deltas();

    std::fs::remove_file(&preference).unwrap();
    let mut open = save;
    open["request"]["mode"] = json!("open");
    open["request"]["title"] = json!("Open file");
    open["request"]["accept_label"] = json!("Open");
    open["request"]["current_name"] = serde_json::Value::Null;
    runtime.event("chooser.open".into(), open.clone()).unwrap();
    let completion = done(&runtime, &rx);
    assert_eq!(completion.reply.unwrap().rc, 0);
    let model = completion.model.unwrap();
    assert_eq!(model["places_hidden"], true);
    chooser_frame(&source, model, description);

    runtime.event("chooser.call".into(), toggle).unwrap();
    let toggled = done(&runtime, &rx);
    assert_eq!(toggled.reply.unwrap().rc, 0);
    assert_eq!(toggled.model.unwrap()["places_hidden"], false);
    assert!(!preference.exists());

    // The list keeps its room, and the buttons stay in view, with every number
    // of extra choices and with large text.
    for (mode, count, height, text_scale) in [
        ("open", 16, 450.0, 1.0),
        ("open", 16, 240.0, 1.0),
        ("save", 16, 450.0, 3.0),
        ("save", 1, 450.0, 3.0),
        ("save", 1, 240.0, 3.0),
        ("open", 2, 450.0, 1.0),
        ("open", 0, 450.0, 1.0),
    ] {
        let (ctx, metrics, height) = chooser_look(text_scale, height);
        let case = format!("{mode}, {count} choices at {height}, text {text_scale}");
        let options = json!([{"id":"yes","label":"Yes"},{"id":"no","label":"No"}]);
        open["request"]["mode"] = json!(mode);
        open["request"]["choices"] = (0..count)
            .map(|i| json!({"id":format!("c{i}"),"label":format!("Choice {i}"),"options":options,"default":"yes"}))
            .collect();
        runtime.event("chooser.open".into(), open.clone()).unwrap();
        let mut model = done(&runtime, &rx).model.unwrap();
        assert_eq!(model["option_rows"], count, "{case}");
        model["__viu_metrics"] = metrics;
        let mut view = viu::gold_frame::mount(&source, model).unwrap();
        let mut time = 0.0;
        // Whether the last choice is in view, whole, in this frame.
        let mut frame = |view: &mut viu::view::SceneView, tab: bool| {
            time += 0.1;
            let events = [true, false]
                .into_iter()
                .filter(|_| tab)
                .map(|pressed| egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .collect();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(615.0, height),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                view.show(ui);
            });
            let last = format!("Choice {}", count - 1);
            let shown = output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text)
                    if text.galley.text() == last
                        && shape.clip_rect.contains(text.pos)
                        && shape.clip_rect.contains(text.pos + text.galley.size()))
            });
            output.drop_without_applying_deltas();
            shown
        };
        for _ in 0..3 {
            frame(&mut view, false);
        }
        let placed = |view: &viu::view::SceneView| {
            ["location", "files", "cancel", "accept"].map(|id| view.geometry[id])
        };
        let before = placed(&view);
        let [location, files, cancel, accept] = before;
        let header = view.geometry["gold-header"];
        assert!(header.bottom() <= location.top(), "{case}");
        assert!(location.bottom() <= files.top(), "{case}");
        assert!(files.bottom() <= accept.top(), "{case}");
        assert!(files.bottom() <= cancel.top(), "{case}");
        assert!(accept.bottom() <= height, "{case}");
        let room = height - location.bottom();
        let share = files.height() / room;
        assert!(share >= 0.35, "{case}: the list has {share} of {room}");
        if count == 16 {
            assert!(!frame(&mut view, false), "{case}");
            // Tab reaches the last choice, which comes into view and stays.
            let reached = (0..60).any(|_| {
                frame(&mut view, true);
                frame(&mut view, false);
                frame(&mut view, false)
            });
            assert!(reached, "{case}");
        } else if count > 0 {
            assert!(frame(&mut view, false), "{case}");
        }
        assert_eq!(placed(&view), before, "{case}");
    }

    // Save selects the stem of the name, so typing replaces it. A refusal comes
    // into view past the choices, twice when it is refused twice.
    open["request"]["current_name"] = json!("draft.txt");
    let options = json!([{"id":"yes","label":"Yes"}]);
    open["request"]["mode"] = json!("save");
    open["request"]["choices"] = (0..16)
        .map(|i| json!({"id":format!("c{i}"),"label":format!("Choice {i}"),"options":options,"default":"yes"}))
        .collect();
    for (text_scale, height) in [(1.0, 450.0), (3.0, 240.0)] {
        let (ctx, metrics, height) = chooser_look(text_scale, height);
        let case = format!("text {text_scale} at {height}");
        runtime.event("chooser.open".into(), open.clone()).unwrap();
        let mut model = done(&runtime, &rx).model.unwrap();
        assert_eq!(model["focus"], json!({"id":"name","selection":[0,5]}));
        model["__viu_metrics"] = metrics.clone();
        let mut view = viu::gold_frame::mount(&source, model.clone()).unwrap();
        // What the view sends, and whether `text` is in view, whole.
        let draw = |view: &mut viu::view::SceneView, events: Vec<egui::Event>, text: &str| {
            let mut sent = Vec::new();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(615.0, height),
                )),
                events,
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                sent.extend(
                    view.show(ui)
                        .into_iter()
                        .map(|event| event.body.to_string()),
                );
            });
            let shown = output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(drawn)
                    if drawn.galley.text() == text
                        // Text starts at a whole point, and the clip need not.
                        && shape.clip_rect.expand(1.0).contains(drawn.pos)
                        && shape
                            .clip_rect
                            .expand(1.0)
                            .contains(drawn.pos + drawn.galley.size()))
            });
            output.drop_without_applying_deltas();
            (sent, shown)
        };
        draw(&mut view, Vec::new(), "");
        view.request_focus_value(&model["focus"]).unwrap();
        draw(&mut view, Vec::new(), "");
        assert_eq!(view.take_focus_error(), None);
        let (sent, _) = draw(&mut view, vec![egui::Event::Text("new".into())], "");
        assert!(
            sent.iter().any(|body| body.contains("new.txt")),
            "{case}: {sent:?}"
        );

        let refuse = json!({"command":"result","rc":20,"body":{"message":"Choose a file"}});
        for turn in 1..=2 {
            runtime
                .event("chooser.call".into(), refuse.clone())
                .unwrap();
            let mut model = done(&runtime, &rx).model.unwrap();
            model["__viu_metrics"] = metrics.clone();
            view.apply_model(model).unwrap();
            let shown = (0..3).any(|_| draw(&mut view, Vec::new(), "Choose a file").1);
            assert!(shown, "{case}: refusal {turn}");
            // Back to the first choice, as with the wheel.
            let at = view.geometry["controls-scroll"].center();
            let wheel = vec![
                egui::Event::PointerMoved(at),
                egui::Event::MouseWheel {
                    source: egui::MouseWheelSource::Unknown,
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, 5000.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            draw(&mut view, wheel, "");
            // The wheel is smoothed over frames. All of it has to be spent, or
            // the rest would undo the next reveal.
            for _ in 0..120 {
                draw(&mut view, Vec::new(), "");
            }
            let (_, first) = draw(&mut view, Vec::new(), "Choice 0");
            let (_, refusal) = draw(&mut view, Vec::new(), "Choose a file");
            assert!(first && !refusal, "{case}: after the wheel, {turn}");
        }
    }
}

#[test]
fn generic_bundle_mounts_frame_and_preserves_both_panes_on_scan_refusal() {
    let fixture = tempfile::tempdir().unwrap();
    let left = fixture.path().join("left");
    let right = fixture.path().join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    std::fs::write(left.join("selected.txt"), "fixture").unwrap();
    std::fs::write(
        fixture.path().join("config.conf.mix"),
        json!({
            "schema_version":2,"left":{"path":left,"previews":false},
            "right":{"path":right,"previews":false}
        })
        .to_string(),
    )
    .unwrap();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/dopus");
    let mut bundle = viu::launch::load(
        &root,
        &[
            "--profile".into(),
            fixture.path().to_string_lossy().into_owned(),
        ],
    )
    .unwrap();
    assert_eq!(bundle.manifest.frame.as_deref(), Some("gold"));
    bundle.program.source.push_str(
        r#"
on budget-test
  $state.panes[1].scan_budget={rows:1,depth:0}
  reply(0,"{}")
end
on operation-test
  $state.job="test-operation";$state.busy=true
  dp_job_completed({tag:{id:"test-operation",owner:viu_context().generation},rc:$event.args.rc ?? 0,body:{message:"Operation failed"}})
  reply(0,"{}")
end
"#,
    );
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    runtime.load(bundle.program).unwrap();
    let model = done(&runtime, &rx).model.unwrap();
    assert_eq!(model["panes"][0]["rows"], 1);
    let idle_info = model["info"].as_str().unwrap();
    assert_eq!(model["values"]["gold-title"], "MixViu DOpus");
    assert_eq!(model["values"]["caption-title"], "MixViu DOpus");
    assert_eq!(model["window_title"], "MixViu DOpus");
    // The application host adds these sizes to every model.
    let mut framed = model.clone();
    framed["__viu_metrics"] =
        json!({"item_spacing_x":8,"item_spacing_y":8,"control_row_height":32});
    let mut view = viu::gold_frame::mount(&bundle.scene, framed).unwrap();
    assert!(view.has_control_kind("navigation-list"));
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    // Row heights settle over the first frames.
    for _ in 0..3 {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1040., 680.),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        )
        .drop_without_applying_deltas();
    }
    assert!(view.geometry.contains_key("gold-header"));
    assert!(view.geometry.contains_key("left-tree"));
    // Each pane's folder and file count stays above the pane's outline.
    for side in ["left", "right"] {
        let pane = view.geometry[&format!("{side}-pane")];
        let table = view.geometry[&format!("{side}-tree.background")];
        let summary = view.geometry[&format!("{side}-summary-row")];
        let address = view.geometry[&format!("{side}-location")];
        assert!(
            pane.top() <= address.top() && address.bottom() <= table.top(),
            "{side}: address {address:?} above table {table:?}"
        );
        assert!(
            table.bottom() <= summary.top() && summary.bottom() <= pane.bottom(),
            "{side}: table {table:?}, summary {summary:?}, pane {pane:?}"
        );
        assert!(
            pane.bottom() - summary.bottom() < 2.0,
            "{side}: the table fills the pane"
        );
    }
    assert!(!view.geometry.contains_key("topbar"));
    runtime.event("dopus.actions".into(), json!({})).unwrap();
    let actions = done(&runtime, &rx).reply.unwrap().body;
    for id in ["nav.pane-left", "nav.pane-right"] {
        assert!(
            actions["actions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| { a["id"] == id && a["enabled"] == true && a["keys"] == json!([]) })
        );
    }
    // Repeated explicit actions choose the same pane, including an empty one.
    // Exercise the real Bus handlers and verify the next action's target.
    for (id, active, rows) in [
        ("nav.pane-right", 1, 0),
        ("nav.pane-right", 1, 0),
        ("nav.pane-left", 0, 1),
        ("nav.pane-left", 0, 1),
    ] {
        runtime
            .event("dopus.execute".into(), json!({"id":id}))
            .unwrap();
        let completion = done(&runtime, &rx);
        assert_eq!(completion.reply.unwrap().rc, 0);
        let selected = completion.model.unwrap();
        assert_eq!(selected["active"], active);
        assert_eq!(selected["panes"][active]["rows"], rows);
        runtime
            .event("dopus.execute".into(), json!({"id":"selection.first"}))
            .unwrap();
        let selected = done(&runtime, &rx).model.unwrap();
        assert_eq!(selected["active"], active);
        if active == 0 {
            assert_eq!(
                selected["panes"][0]["selected"],
                json!(left.join("selected.txt"))
            );
        } else {
            assert_eq!(selected["panes"][1]["selected"], json!(null));
        }
        assert_eq!(selected["values"]["gold-title"], "MixViu DOpus");
        assert_eq!(
            selected["info"],
            if active == 0 {
                "selected.txt — TXT file — 7 B"
            } else {
                idle_info
            }
        );
        assert_eq!(selected["panes"][0]["summary"], "0 folders, 1 file (7 B)");
        runtime
            .event("dopus.execute".into(), json!({"id":"file.new-folder"}))
            .unwrap();
        let prompt = done(&runtime, &rx).model.unwrap();
        assert_eq!(prompt["active"], active);
        let instance = prompt["values"]["form"]["instance"].clone();
        runtime
            .event(
                "dopus.dialog.answer".into(),
                json!({"instance":instance,"choice":"cancel"}),
            )
            .unwrap();
        done(&runtime, &rx);
    }
    // A second file in each pane exercises pointer toggles, keyboard ranges,
    // active-pane changes and deselection through the actual bundle handlers.
    std::fs::write(left.join("second.txt"), "123").unwrap();
    std::fs::write(right.join("photo.jpg"), "12345").unwrap();
    let steps = [
        ("dopus.execute", json!({"id":"view.refresh"}), idle_info),
        ("operation-test", json!({"rc":10}), "Operation failed"),
        (
            "dopus.intent",
            json!({"id":"left-tree","action":"select","value":{"key":left.join("selected.txt")}}),
            "selected.txt — TXT file — 7 B",
        ),
        (
            "dopus.intent",
            json!({"id":"left-tree","action":"select","value":{"key":left.join("second.txt"),"ctrl":true}}),
            "2 selected — 10 B",
        ),
        (
            "dopus.intent",
            json!({"id":"left-tree","action":"select","value":{"key":left.join("second.txt"),"ctrl":true}}),
            "selected.txt — TXT file — 7 B",
        ),
        (
            "dopus.intent",
            json!({"id":"left-tree","action":"select","value":{"key":left.join("selected.txt"),"ctrl":true}}),
            idle_info,
        ),
        (
            "dopus.execute",
            json!({"id":"selection.first"}),
            "second.txt — TXT file — 3 B",
        ),
        (
            "dopus.intent",
            json!({"id":"left-tree","action":"navigate","value":{"key":"End","shift":true}}),
            "2 selected — 10 B",
        ),
        ("dopus.execute", json!({"id":"nav.pane-right"}), idle_info),
        ("dopus.execute", json!({"id":"view.refresh"}), idle_info),
        (
            "dopus.execute",
            json!({"id":"selection.first"}),
            "photo.jpg — JPG file — 5 B",
        ),
        (
            "dopus.execute",
            json!({"id":"nav.pane-left"}),
            "2 selected — 10 B",
        ),
        (
            "dopus.execute",
            json!({"id":"nav.pane-right"}),
            "photo.jpg — JPG file — 5 B",
        ),
        ("operation-test", json!({}), idle_info),
    ];
    for (command, args, info) in steps {
        runtime.event(command.into(), args).unwrap();
        let model = done(&runtime, &rx).model.unwrap();
        assert_eq!(model["info"], info, "{command}");
        assert_eq!(model["values"]["status"], info);
        assert_eq!(model["values"]["gold-status-text"]["left"], info);
        assert_eq!(model["values"]["gold-title"], "MixViu DOpus");
        assert_eq!(model["window_title"], "MixViu DOpus");
    }
    runtime.event("budget-test".into(), json!({})).unwrap();
    done(&runtime, &rx);
    // First navigation succeeds in the candidate; second exhausts its budget.
    // Neither pane nor the published model may commit the partial request.
    let broad = fixture.path().join("broad");
    std::fs::create_dir(&broad).unwrap();
    for name in ["a", "b"] {
        std::fs::write(broad.join(name), "fixture").unwrap();
    }
    runtime
        .event("dopus.open".into(), json!({"paths":[right,broad]}))
        .unwrap();
    let refusal = done(&runtime, &rx);
    assert!(refusal.model.is_none());
    assert_eq!(refusal.reply.unwrap().body["error_code"], "SCAN_BUDGET");
    runtime.event("dopus.state".into(), json!({})).unwrap();
    let state = done(&runtime, &rx).reply.unwrap().body;
    assert_eq!(state["panes"][0]["path"], json!(left));
    assert_eq!(state["panes"][1]["path"], json!(right));
    // The same live-session notice must update the published surface and Bus
    // state through authority loss and recovery, without replacing the app.
    for appearance in [
        json!({"mode":"light","scheme":"ocean"}),
        json!({}),
        json!({"mode":"dark","scheme":"pro"}),
    ] {
        runtime
            .event(
                "viu.session".into(),
                json!({"state":{"values":{}},"appearance":appearance}),
            )
            .unwrap();
        let model = done(&runtime, &rx).model.unwrap();
        let expected = if appearance.as_object().unwrap().is_empty() {
            json!({"mode":"dark","scheme":"mono"})
        } else {
            appearance
        };
        assert_eq!(model["appearance"]["mode"], expected["mode"]);
        assert_eq!(model["appearance"]["scheme"], expected["scheme"]);
        runtime.event("dopus.state".into(), json!({})).unwrap();
        let state = done(&runtime, &rx).reply.unwrap().body;
        assert_eq!(state["theme_mode"], expected["mode"]);
        assert_eq!(state["theme_scheme"], expected["scheme"]);
    }
}

#[test]
fn headless_dopus_select_uses_the_live_pane_listing() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let fixture = tempfile::tempdir().unwrap();
    let left = fixture.path().join("left");
    let right = fixture.path().join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    let photo = right.join("harbour.jpg");
    let hidden = right.join(".hidden");
    let raw = right.join(OsStr::from_bytes(b"raw\xff.txt"));
    for path in [&photo, &hidden, &raw] {
        std::fs::write(path, "fixture").unwrap();
    }
    std::fs::write(
        fixture.path().join("config.conf.mix"),
        json!({"schema_version":2,"left":{"path":left,"previews":false},"right":{"path":right,"previews":false}})
            .to_string(),
    )
    .unwrap();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/dopus");
    let bundle = viu::launch::load(
        &root,
        &[
            "--headless".into(),
            "--profile".into(),
            fixture.path().to_string_lossy().into_owned(),
        ],
    )
    .unwrap();
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(8, Arc::new(move || tx.send(()).unwrap()), None);
    runtime.load(bundle.program).unwrap();
    done(&runtime, &rx);
    let mut call = |command: &str, args| {
        runtime.event(command.into(), args).unwrap();
        done(&runtime, &rx).reply.unwrap()
    };
    assert_eq!(call("dopus.ping", json!({})).body["headless"], true);
    let selected = call(
        "dopus.select",
        json!({"pane":"right","names":["harbour.jpg"]}),
    );
    assert_eq!(selected.rc, 0, "{:?}", selected.body);
    assert_eq!(
        selected.body,
        json!({"pane":1,"count":1,"selected":[photo]})
    );
    let before = call("dopus.state", json!({})).body;
    assert_eq!(before["panes"][0]["active"], true);
    assert_eq!(before["panes"][1]["selected"], json!(photo));

    let refused = call(
        "dopus.select",
        json!({"pane":1,"names":["raw�.txt","missing.jpg"],"extend":true}),
    );
    assert_eq!(refused.rc, 10);
    assert_eq!(refused.body["error_code"], "NOT_FOUND");
    assert!(
        refused.body["message"]
            .as_str()
            .unwrap()
            .contains("missing.jpg")
    );
    assert_eq!(refused.body["hint"]["command"], "dopus.state");
    assert_eq!(call("dopus.state", json!({})).body, before);
    for (args, field) in [
        (json!({}), "names"),
        (json!({"names":["harbour.jpg"],"glob":"*"}), "glob"),
        (json!({"names":[1]}), "names"),
        (json!({"glob":"a".repeat(257)}), "glob"),
        (json!({"glob":"*","pane":true}), "pane"),
        (json!({"glob":"*","extend":null}), "extend"),
        (json!({"glob":"*","id":12}), "id"),
    ] {
        let invalid = call("dopus.select", args);
        assert_eq!(invalid.body["error_code"], "INVALID_ARGUMENT");
        assert!(invalid.body["message"].as_str().unwrap().contains(field));
    }
    // A wrong name used to answer rc 0 and open nothing. The refusal names
    // the field and shows a body that works; the launcher's empty list stays.
    let place = call("dopus.state", json!({})).body;
    let wrong = call("dopus.open", json!({"path":"/"}));
    assert_eq!(wrong.rc, 10, "{:?}", wrong.body);
    assert_eq!(wrong.body["error_code"], "INVALID_ARGUMENT");
    let message = wrong.body["message"].as_str().unwrap();
    assert!(message.contains("Unknown field: path."), "{message}");
    assert!(message.contains(r#"{"paths":["/home/user"]}"#), "{message}");
    assert_eq!(call("dopus.state", json!({})).body, place);
    let launched = call("dopus.open", json!({"paths":[]}));
    assert_eq!(launched.rc, 0, "{:?}", launched.body);
    assert_eq!(launched.body["accepted"], 0);

    let args = json!({"pane":1,"glob":".hid*"});
    let refused = call("dopus.select", args.clone());
    assert_eq!(refused.body["error_code"], "NOT_FOUND");
    assert!(
        refused.body["message"]
            .as_str()
            .unwrap()
            .contains("Hidden files are off")
    );
    assert_eq!(call("dopus.state", json!({})).body, before);
    let hint = &refused.body["hint"];
    let toggled = call(hint["command"].as_str().unwrap(), hint["body"].clone());
    assert_eq!(toggled.rc, 0, "{:?}", toggled.body);
    let selected = call("dopus.select", args);
    assert_eq!(selected.body["selected"], json!([hidden]));
    let state = call("dopus.state", json!({})).body;
    assert_eq!(state["panes"][0]["active"], true);
    assert_eq!(state["panes"][0]["show_hidden"], false);
    assert_eq!(state["panes"][1]["show_hidden"], true);
    assert_eq!(state["panes"][1]["selected_paths"], json!([hidden]));

    let opened = call("dopus.execute", json!({"id":"file.new-folder"}));
    assert_eq!(opened.rc, 0, "{:?}", opened.body);
    let selected = call("dopus.select", json!({"pane":1,"names":["raw�.txt"]}));
    assert_eq!(selected.rc, 0, "{:?}", selected.body);
    let token = selected.body["selected"][0].as_str().unwrap();
    assert_eq!(viu::file_data::decode_path(token).unwrap(), raw);
    assert_eq!(call("dopus.dialog", json!({"answer":"cancel"})).rc, 0);
}

#[test]
fn mix_launch_plan_preserves_literal_paths_and_print_config_stays_before_the_host() {
    let fixture = tempfile::tempdir().unwrap();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/dopus");
    let profile = fixture.path().to_string_lossy().into_owned();
    let bundle = viu::launch::load(
        &root,
        &[
            "--profile".into(),
            profile.clone(),
            "--headless".into(),
            "--".into(),
            "--literal-path".into(),
        ],
    )
    .unwrap();
    assert_eq!(bundle.launch_plan["headless"], true);
    assert_eq!(
        bundle.launch_plan["activation"][0]["body"]["paths"][0],
        std::env::current_dir()
            .unwrap()
            .join("--literal-path")
            .to_string_lossy()
            .as_ref()
    );
    let printed = viu::launch::load(
        &root,
        &["--profile".into(), profile, "--print-config".into()],
    )
    .unwrap();
    assert_eq!(printed.launch_plan["exit"], true);
    let config: serde_json::Value =
        serde_json::from_str(printed.launch_plan["stdout"].as_str().unwrap()).unwrap();
    assert_eq!(config["schema_version"], 2);
    assert!(viu::launch::load(&root, &["--unknown".into()]).is_err());
    // Mix expands tildes in double-quoted strings. Matching a literal tilde
    // must never mistake an absolute child of HOME for the shorthand.
    let home_child =
        std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join("activation-fixture");
    let absolute = viu::launch::load(&root, &[home_child.to_string_lossy().into_owned()]).unwrap();
    assert_eq!(
        absolute.launch_plan["activation"][0]["body"]["paths"][0],
        json!(home_child)
    );
}
