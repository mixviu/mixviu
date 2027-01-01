// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[test]
fn markdown_link_uses_apps_open_and_shows_a_refusal() {
    let broker = test_broker::Broker::start();
    let endpoint = |name: &str| {
        Endpoint::start(
            name.into(),
            broker.url.clone(),
            Vec::new(),
            "viu.quit".into(),
            Arc::new(|| {}),
        )
    };
    let mut host = create(review_bundle("on test.noop\nend\n"), Arc::new(|| {}));
    host.bus = endpoint("link-test");
    host.ready = true;
    let apps = endpoint("apps");
    let ctx = egui::Context::default();
    crate::appearance::install_theme(&ctx, &toolkit::Theme::embedded()).unwrap();
    let wait = |check: &mut dyn FnMut() -> bool, message: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !check() {
            assert!(Instant::now() < deadline, "{message}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait(
        &mut || host.bus.client().is_some() && apps.client().is_some(),
        "Bus endpoints did not register",
    );
    let next_open = |url: &str| {
        let mut request = None;
        wait(
            &mut || {
                request = apps.requests.try_recv().ok();
                request.is_some()
            },
            "The host did not send apps.open",
        );
        let request = request.unwrap();
        assert_eq!(request.command, "apps.open");
        assert_eq!(request.from, "link-test");
        assert_eq!(request.args, json!({"uri": url}));
        request
    };

    const URL: &str = "https://example.invalid/document?value=private";
    const REFUSAL: &str = "No app is set up to open web links.";
    let document = toolkit::markdown::Document::parse(&format!("[Open link]({URL})"));
    let mut frame = |events, hidden, extra_urls: &[&str]| {
        let mut raw = egui::RawInput {
            events,
            ..Default::default()
        };
        raw.viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .occluded = Some(hidden);
        ctx.run_ui(raw, |ui| {
            egui::Panel::top("link-test").show(ui, |ui| {
                toolkit::markdown::show(ui, &document);
            });
            host.frame(ui);
            for &url in extra_urls {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
        })
    };
    let first = frame(vec![], false, &[]);
    let pos = first
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == "Open link" => {
                Some(text.pos + text.galley.size() * 0.5)
            }
            _ => None,
        })
        .expect("painted Markdown link");
    first.drop_without_applying_deltas();
    let click = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame(
        vec![egui::Event::PointerMoved(pos), click(true)],
        false,
        &[],
    )
    .drop_without_applying_deltas();
    let clicked = frame(vec![click(false)], false, &[]);
    let request = next_open(URL);
    // The click may also report the text it selected. Only the link is taken.
    assert!(
        !clicked
            .platform_output
            .commands
            .iter()
            .any(|command| matches!(command, egui::OutputCommand::OpenUrl(_)))
    );
    clicked.drop_without_applying_deltas();
    // Remove the pointer so the Markdown hover tooltip cannot appear in
    // the frames used to inspect the host's error line.
    frame(vec![egui::Event::PointerGone], false, &[]).drop_without_applying_deltas();
    request
        .reply
        .send((14, json!({"error": "not_found", "message": URL})))
        .unwrap();

    let contains = |output: &egui::FullOutput, needle: &str| {
        output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text.contains(needle))
        })
    };
    let check_notice = |output: egui::FullOutput, message: &str| {
        let visible = contains(&output, message);
        assert!(!contains(&output, URL));
        output.drop_without_applying_deltas();
        visible
    };
    wait(
        &mut || check_notice(frame(vec![], false, &[]), REFUSAL),
        "refusal did not reach the window",
    );
    let blocked = frame(
        vec![],
        false,
        &["file:///home/user/file", "example:private"],
    );
    assert!(blocked.platform_output.commands.is_empty());
    blocked.drop_without_applying_deltas();
    // A covered window still sends its link, once. Success clears the refusal.
    let covered = "https://example.invalid/covered";
    let hidden = frame(vec![], true, &[covered]);
    assert!(hidden.platform_output.commands.is_empty());
    hidden.drop_without_applying_deltas();
    next_open(covered).reply.send((0, json!({}))).unwrap();
    wait(
        &mut || links::last(&ctx) == Some((2, "")),
        "the opened link did not clear the refusal",
    );
    assert!(!check_notice(frame(vec![], false, &[]), REFUSAL));

    // Use a different URI so a delayed duplicate of the click or a request
    // from either intervening frame fails the next request's assertion.
    let unanswered = "https://example.invalid/unanswered";
    frame(vec![], false, &[unanswered]).drop_without_applying_deltas();
    let held_reply = next_open(unanswered).reply;
    wait(
        &mut || check_notice(frame(vec![], false, &[]), "The app service did not answer."),
        "missing reply did not reach the window",
    );
    drop(held_reply);
    assert!(apps.requests.try_recv().is_err());
}

#[test]
fn a_link_without_a_bus_says_the_service_is_unavailable() {
    let mut host = create(review_bundle("on test.noop\nend\n"), Arc::new(|| {}));
    host.ready = true;
    assert!(host.bus.client().is_none());
    let ctx = egui::Context::default();
    crate::appearance::install_theme(&ctx, &toolkit::Theme::embedded()).unwrap();
    let mut frame = |url: Option<&str>| {
        ctx.run_ui(Default::default(), |ui| {
            host.frame(ui);
            if let Some(url) = url {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
        })
    };
    // The notice is written from inside the output hook, so this frame also
    // proves that the hook holds no context lock.
    let sent = frame(Some("https://example.invalid/"));
    assert!(sent.platform_output.commands.is_empty());
    sent.drop_without_applying_deltas();
    let painted = (0..5).any(|_| {
        let output = frame(None);
        let found = output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.job.text.contains("The app service is unavailable."))
        });
        output.drop_without_applying_deltas();
        found
    });
    assert!(painted);
}

#[test]
fn capture_immediately_after_theme_change_uses_the_next_painted_revision() {
    let mut host = create(review_bundle("on test.noop\nend\n"), Arc::new(|| {}));
    let ctx = egui::Context::default();
    let dir = tempfile::tempdir().unwrap();
    host.capture = crate::capture::Capture::new(dir.path().into(), Arc::new(|| {}));
    host.ready = true;
    host.model = json!({"label":"Ocean"});
    host.view = crate::view::SceneView::with_model(
        "---\nscene: 1\nname: capture\ncitizen: test\n---\n```mix\n{root:{widget:\"text\",text:\"= $model.label\"}}\n```\n",
        host.model.clone(),
    ).unwrap();
    let theme = |scheme| {
        toolkit::Theme::for_context(design::DesignContext {
            scheme,
            mode: design::Mode::Light,
            ..Default::default()
        })
    };
    crate::appearance::install_theme(&ctx, &theme(design::Scheme::Ocean)).unwrap();
    ctx.run_ui(Default::default(), |ui| host.frame(ui))
        .drop_without_applying_deltas();
    let previous_revision = host.view.revision;

    host.model["label"] = "Crimson".into();
    host.view.apply_model(host.model.clone()).unwrap();
    let crimson = theme(design::Scheme::Crimson);
    crate::appearance::install_theme(&ctx, &crimson).unwrap();
    // No draw or elapsed-time wait between selection and capture admission.
    host.capture.request(&ctx, Some("crimson.png")).unwrap();
    let before_paint = ctx.run_ui(Default::default(), |_| {});
    assert!(before_paint.viewport_output.values().all(|v| {
        v.commands
            .iter()
            .all(|c| !matches!(c, egui::ViewportCommand::Screenshot(_)))
    }));
    before_paint.drop_without_applying_deltas();
    assert!(host.capture.poll(&ctx).is_none());
    let painted = ctx.run_ui(Default::default(), |ui| host.frame(ui));
    let callbacks = painted
        .viewport_output
        .values()
        .flat_map(|v| &v.commands)
        .filter_map(|c| {
            if let egui::ViewportCommand::Screenshot(callback) = c {
                Some(callback.clone())
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(callbacks.len(), 1);
    // Model the renderer callback with the colour role from this painted pass.
    // The test above fails if readback is issued against the old surface.
    let colour = ctx.global_style().visuals.panel_fill;
    assert_eq!(colour, toolkit::style::visuals(&crimson).panel_fill);
    callbacks[0]
        .clone()
        .complete(Arc::new(egui::ColorImage::filled([1, 1], colour)));
    let receipt = host.capture.poll(&ctx).unwrap().1.unwrap();
    assert_eq!(receipt["painted"]["theme"]["scheme"], "crimson");
    assert!(receipt["painted"]["scene_revision"].as_u64().unwrap() > previous_revision);
    assert_eq!(
        crate::image_view::decode_surface(&dir.path().join("crimson.png"))
            .unwrap()
            .pixels[0],
        colour
    );
    painted.drop_without_applying_deltas();
}

#[test]
fn malformed_native_theme_has_no_design_notice() {
    let bundle = review_bundle(
        r#"
send "viu-local" "native.theme" body={scheme:"spoofed"}
if $rc == 0 or $reply.error_code != "ARGUMENT" then raise("TEST","malformed native choice must be ARGUMENT") end
send "viu-local" "scenes.model" body={generation:viu_context().generation,value:{label:"native argument refused"}}
on viu.model.applied
end
"#,
    );
    let mut host = create(bundle, Arc::new(|| {}));
    let ctx = egui::Context::default();
    settle(&mut host, &ctx);
    assert!(host.error.is_empty(), "{}", host.error);
    assert_eq!(host.model["label"], "native argument refused");
    assert!(host.design_validation.notice.is_empty());
    assert_eq!(host.design_validation.info()["errors"], json!({}));
}

#[test]
fn design_refusals_are_typed_and_dismissal_clears_only_the_duplicate() {
    use crate::native_theme::Failure;
    let mut host = create(review_bundle("on test.noop\nend\n"), Arc::new(|| {}));
    host.surface_theme_failure(&Failure::Argument("bad axis".into()));
    assert_eq!(host.design_validation.info()["errors"], json!({}));
    assert!(host.design_validation.notice.is_empty());
    host.surface_theme_failure(&Failure::Adapter("session decode failed".into()));
    assert_eq!(
        host.error, "session decode failed",
        "pre-use base failure must be surfaced"
    );
    assert_eq!(host.design_validation.info()["errors"], json!({}));
    let digest = design::source_digest("failed source");
    let refusal = Failure::Design {
        digest: digest.clone(),
        message: "compile failed".into(),
    };
    assert_eq!(refusal.code(), "DESIGN_VALIDATION");
    host.surface_theme_failure(&refusal);
    assert_eq!(
        host.design_validation.info()["errors"][&digest],
        "compile failed"
    );
    host.error = host.design_validation.notice.clone();
    host.dismiss_design_notice();
    assert!(host.error.is_empty());
    assert!(host.design_validation.notice.is_empty());
    assert_eq!(
        host.design_validation.info()["errors"][&digest],
        "compile failed"
    );
    host.surface_theme_failure(&refusal);
    host.error = "unrelated error".into();
    host.dismiss_design_notice();
    assert_eq!(host.error, "unrelated error");
}

fn review_bundle(source: &str) -> Bundle {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/workshop");
    let mut bundle = Bundle::load(&root, &["--headless".into()]).unwrap();
    bundle.manifest.bus = false;
    bundle.manifest.require_bus = false;
    bundle.manifest.follow_settings = false;
    bundle.manifest.saved_version = None;
    bundle.manifest.frame = None;
    bundle.manifest.tick_ms = None;
    bundle.manifest.native_drive = false;
    bundle.scene="---\nscene: 1\nname: review\ncitizen: test\n---\n```mix\nroot: {widget: \"text\", text: \"= $model.label ?? \\\"data\\\"\"}\n```\n".into();
    bundle.program.source = source.into();
    bundle
}

#[test]
fn mix_differ_publishes_deep_models_and_long_keys_without_refusal() {
    let bundle = review_bundle(
        r#"
$ctx=viu_context();$pub=require("../../libraries/viu/mix/model-publication.mix")
$before=0;$after=1
for $i=1 to 40 $before={child:$before};$after={child:$after} end
$key="";for $i=1 to 150 $key=$key.."é" end
$nested={};$nested[$key]=true
$nested_model={nested:$nested};$changed=$nested_model;$changed.nested[$key]=false
$list_before={id:"leaf",value:0};$list_after={id:"leaf",value:1}
for $i=1 to 40 $list_before={id:to_string($i),rows:[$list_before]};$list_after={id:to_string($i),rows:[$list_after]} end
fn publish_review($old,$next,$base,$full,$depth)
  if $pub.requires_full($old,$next)!=$full then raise("TEST","unexpected full-publication decision") end
  if $full then
    send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:$base+1,value:$next}
  else
    $ops=$pub.difference($old,$next)
    if len($ops)!=1 or len($ops[0].path)!=$depth then raise("TEST","path was not collapsed at the expected parent") end
    send "viu-local" "scenes.model.patch" body={generation:$ctx.generation,base:$base,revision:$base+1,operations:$ops}
  end
  if $rc!=0 then raise("TEST","publication send was refused") end
end
send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:1,value:$before}
on test.deep
  publish_review($before,$after,1,false,8)
end
on test.long
  $next=$after;$next[$key]=true
  publish_review($after,$next,2,true,0)
end
on test.nested.seed
  send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:4,value:$nested_model}
end
on test.nested.change
  publish_review($nested_model,$changed,4,false,1)
end
on test.nested.remove
  publish_review($changed,{nested:{}},5,false,1)
end
on test.nested.add
  publish_review({nested:{}},$nested_model,6,false,1)
end
on test.list.seed
  send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:8,value:$list_before}
end
on test.list.change
  publish_review($list_before,$list_after,8,false,8)
end
on viu.model.applied
end
on viu.model.refused
  raise("TEST","publication was refused by the owner")
end
"#,
    );
    let mut host = create(bundle, Arc::new(|| {}));
    let ctx = egui::Context::default();
    settle(&mut host, &ctx);
    for (command, revision) in [
        ("test.deep", 2),
        ("test.long", 3),
        ("test.nested.seed", 4),
        ("test.nested.change", 5),
        ("test.nested.remove", 6),
        ("test.nested.add", 7),
        ("test.list.seed", 8),
        ("test.list.change", 9),
    ] {
        host.dispatch(command.into(), json!({}), BTreeMap::new(), None);
        settle(&mut host, &ctx);
        assert!(host.error.is_empty(), "{}", host.error);
        assert_eq!(host.model_revision.unwrap().1, revision);
        if revision == 3 {
            assert_eq!(host.model["é".repeat(150)], true);
        }
        if revision == 5 {
            assert_eq!(host.model["nested"]["é".repeat(150)], false);
        }
    }
    let mut leaf = &host.model;
    for _ in 0..40 {
        leaf = &leaf["rows"][0];
    }
    assert_eq!(leaf["value"], 1);
}

#[test]
fn receipt_limit_tracks_configured_runtime_width() {
    use std::sync::{Mutex, mpsc};
    struct Release(Option<mpsc::Sender<()>>);
    impl Drop for Release {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }
    let bundle = review_bundle(
        "send \"viu-local\" \"scenes.model\" body={generation:viu_context().generation,value:{label:\"ready\"}}\non test.noop\nend\non viu.model.applied\nend\n",
    );
    let program = bundle.program.clone();
    let mut host = create(bundle, Arc::new(|| {}));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(Some(release_rx));
    host.runtime = Runtime::new(
        8,
        Arc::new(move || {
            if let Some(rx) = release_rx.lock().unwrap().take() {
                let _ = entered_tx.send(());
                let _ = rx.recv();
            }
        }),
        None,
    );
    let release = Release(Some(release_tx));
    host.runtime.load(program).unwrap();
    entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let generation = host.runtime.generation();
    while host.runtime.notify("test.noop".into(), json!({})).is_ok() {}
    for revision in 1..=8 {
        host.publication_result(generation, revision, Ok(()));
    }
    assert_eq!(host.model_receipts.len(), 8);
    let ctx = egui::Context::default();
    host.pump(&ctx);
    assert!(
        !host.ready,
        "width-eight receipt saturation must pause completion retirement"
    );
    assert_eq!(host.model_receipts.len(), 8);
    drop(release);
    settle(&mut host, &ctx);
    assert!(host.ready);
    assert!(host.model_receipts.is_empty());
}

#[cfg(feature = "test-support")]
#[test]
fn flush_publication_is_measured_by_protocol_guard() {
    let bundle = review_bundle(
        r#"
$g=viu_context().generation
send "viu-local" "scenes.model" body={generation:$g,revision:1,value:{label:"initial"}}
on viu.model.applied
  if $event.args.revision==1 then
    send "viu-local" "scenes.model.patch" body={generation:$g,base:1,revision:2,operations:[{op:"set",path:["label"],value:"flushed"}]}
  end
end
"#,
    );
    let mut host = test_support::Harness::new(bundle);
    host.probe_discovery();
    host.guard_workshop_publications();
    host.discovery_numeric_bounds(u64::MAX);
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        host.pump();
        if host.state()["model"]["label"] == "flushed" {
            break;
        }
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(host.discovery_measurements()["tick_model_bytes"]["n"], 1);
}

#[test]
fn publication_receipt_survives_a_full_evaluator_mailbox() {
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    struct Release(Option<mpsc::Sender<()>>);
    impl Drop for Release {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/workshop");
    let mut bundle = Bundle::load(&root, &["--headless".into()]).unwrap();
    bundle.manifest.bus = false;
    bundle.manifest.require_bus = false;
    bundle.manifest.follow_settings = false;
    bundle.manifest.saved_version = None;
    bundle.manifest.frame = None;
    bundle.manifest.tick_ms = None;
    bundle.manifest.native_drive = false;
    bundle.scene="---\nscene: 1\nname: publication\ncitizen: test\n---\n```mix\nroot: {widget: \"text\", text: \"= $model.label\"}\n```\n".into();
    bundle.program.source=r#"
$ctx=viu_context()
send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:1,value:{label:"initial"}}
on test.noop
end
on viu.model.applied
  send "viu-local" "scenes.model" body={generation:$ctx.generation,value:{label:to_string($event.args.revision)}}
end
"#.into();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let blocked = AtomicBool::new(false);
    let mut host = create(
        bundle,
        Arc::new(move || {
            if !blocked.swap(true, Ordering::SeqCst) {
                let _ = entered_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            }
        }),
    );
    let release = Release(Some(release_tx));
    entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let ctx = egui::Context::default();
    host.pump(&ctx);
    let generation = host.runtime.generation();
    let mut queued = 0;
    while host.runtime.notify("test.noop".into(), json!({})).is_ok() {
        queued += 1;
    }
    assert!(queued > 0);
    host.publication_result(generation, 2, Ok(()));
    assert_eq!(
        host.model_receipts.len(),
        1,
        "full mailbox must retain its acceptance"
    );
    drop(release);
    settle(&mut host, &ctx);
    assert!(host.model_receipts.is_empty());
    assert_eq!(
        host.view.model()["label"],
        "2",
        "retained acceptance must reach the evaluator"
    );
}

/// 100 notices wait and a frame is drawn only when somebody asks for one: the
/// behaviour hears every notice in order, no frame is asked for while the
/// worker is busy, and at the end all rests.
#[test]
fn a_long_queue_is_taken_frame_by_frame_and_then_rests() {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    let asked = Arc::new(AtomicUsize::new(0));
    // Holding this stops the worker where it has just finished an event.
    let hold = Arc::new(Mutex::new(()));
    // The events that the worker has left behind for good.
    let finished = Arc::new(AtomicUsize::new(0));
    let (count, gate, done) = (asked.clone(), hold.clone(), finished.clone());
    let mut host = create(
        review_bundle(
            r#"
$ctx=viu_context();$heard=0;$wrong=0
send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:1,value:{label:"0"}}
on test.event
  if $event.args.n!=$heard then $wrong=$wrong+1 end
  $heard=$heard+1
  send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:$heard+1,value:{label:to_string($heard).." "..to_string($wrong)}}
end
"#,
        ),
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            if std::thread::current().name() == Some("viu-mix") {
                drop(gate.lock());
                done.fetch_add(1, Ordering::SeqCst);
            }
        }),
    );
    // The bundle is Workshop's, which takes all notices as one command.
    host.notice_command = None;
    let ctx = egui::Context::default();
    let count = asked.clone();
    ctx.set_request_repaint_callback(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
    });
    settle(&mut host, &ctx);
    // As in an app: egui tells of one request for each pass.
    let frame = |host: &mut Host| {
        asked.store(0, Ordering::SeqCst);
        ctx.run_ui(egui::RawInput::default(), |ui| host.pump(ui.ctx()))
            .drop_without_applying_deltas();
    };
    // Frames until one asks for no other.
    let rests = |host: &mut Host| {
        (0..50).any(|_| {
            frame(host);
            asked.load(Ordering::SeqCst) == 0
        })
    };
    let end = Instant::now() + Duration::from_secs(10);
    // The worker hands over a result before it wakes us. It is done when it has
    // woken us for the load and for every event.
    let done = |host: &Host| {
        while finished.load(Ordering::SeqCst) as u64 != host.runtime.sequence() + 1 {
            assert!(Instant::now() < end, "the worker never rests");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    // Or it would stop at an old event.
    done(&host);
    let held = hold.lock().unwrap();
    // One event stops the worker with nothing waiting for it, so that one
    // frame's share fills it to the last place.
    asked.store(0, Ordering::SeqCst);
    host.runtime.notify("test.noop".into(), json!({})).unwrap();
    while asked.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < end, "the worker never stops");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        rests(&mut host),
        "the stopped worker leaves nothing to draw"
    );
    assert_eq!(host.runtime.capacity(), crate::notice_queue::PER_FRAME);
    for n in 0..100 {
        host.bus.notices.push(
            crate::native_bus::Notice {
                command: "test.event".into(),
                args: json!({ "n": n }),
                headers: BTreeMap::new(),
                generation: 1,
            },
            8,
        );
    }
    for _ in 0..2 {
        frame(&mut host);
        assert!(!host.runtime.has_capacity(), "one frame fills the worker");
        assert!(!host.bus.notices.is_empty(), "a frame takes its share");
        assert_eq!(
            asked.load(Ordering::SeqCst),
            0,
            "no frame for a busy worker"
        );
    }
    drop(held);
    // The worker that goes on asks for the first one.
    while host.view.model()["label"] != "100 0" {
        if asked.load(Ordering::SeqCst) > 0 {
            frame(&mut host);
        }
        assert!(
            Instant::now() < end,
            "heard {}: {}",
            host.view.model()["label"],
            host.error
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // The host still hears that its last models were taken.
    settle(&mut host, &ctx);
    done(&host);
    assert!(rests(&mut host), "nothing left, no frame");
}

/// Pump until the ticks rest, or fail.
fn settle_resting(host: &mut Host, ctx: &egui::Context) {
    let end = Instant::now() + Duration::from_secs(5);
    while !(host.tick_rests && host.inflight.is_empty()) {
        host.pump(ctx);
        assert!(Instant::now() < end, "ticks never rest: {}", host.error);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_tick_with_nothing_to_wait_for_rests_until_the_next_event() {
    let mut bundle = review_bundle(
        r#"
$ctx=viu_context();$ticks=0;$wants=2
send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:1,value:{label:"0"}}
on viu.tick
  $ticks=$ticks+1;$wants=max($wants-1,0)
  reply(0,json_encode({rest:$wants==0}))
end
on test.count
  send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:$event.args.revision,value:{label:to_string($ticks)}}
end
on test.want
  $wants=3
end
"#,
    );
    bundle.manifest.tick_ms = Some(100);
    let mut host = create(bundle, Arc::new(|| {}));
    let ctx = egui::Context::default();
    // The first tick still wants one more, so the second is the one that rests.
    settle_resting(&mut host, &ctx);
    assert_eq!(host.tick_due(), None);
    let end = Instant::now() + Duration::from_millis(350);
    while Instant::now() < end {
        host.pump(&ctx);
        std::thread::sleep(Duration::from_millis(5));
    }
    let count = |host: &mut Host, revision: u64| {
        host.dispatch(
            "test.count".into(),
            json!({ "revision": revision }),
            BTreeMap::new(),
            None,
        );
        settle(host, &ctx);
        host.view.model()["label"].clone()
    };
    assert_eq!(count(&mut host, 2), "2", "no tick while they rest");
    // Any event starts them again, and one with nothing to do rests again.
    settle_resting(&mut host, &ctx);
    assert_eq!(count(&mut host, 3), "3");
    settle_resting(&mut host, &ctx);
    // Work given by an event gets as many ticks as it takes.
    host.dispatch("test.want".into(), json!({}), BTreeMap::new(), None);
    settle(&mut host, &ctx);
    settle_resting(&mut host, &ctx);
    assert_eq!(count(&mut host, 4), "7");
    assert!(host.error.is_empty(), "{}", host.error);
}

#[test]
fn a_tick_without_an_answer_goes_on() {
    let mut bundle = review_bundle(
        r#"
$ctx=viu_context();$ticks=0
send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:1,value:{label:"0"}}
on viu.tick
  $ticks=$ticks+1
  if $ticks==3 then send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:2,value:{label:"3"}} end
end
"#,
    );
    bundle.manifest.tick_ms = Some(100);
    let mut host = create(bundle, Arc::new(|| {}));
    let ctx = egui::Context::default();
    let end = Instant::now() + Duration::from_secs(5);
    while host.view.model()["label"] != "3" {
        host.pump(&ctx);
        assert!(!host.tick_rests, "only an answer rests the ticks");
        assert!(Instant::now() < end, "ticks stopped: {}", host.error);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_tick_says_whether_anyone_can_see_the_window() {
    let mut bundle = review_bundle(
        r#"
$ctx=viu_context();$revision=1
send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:1,value:{label:"none"}}
on viu.tick
  $revision=$revision+1
  send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:$revision,value:{label:if $event.args.hidden then "hidden" else "seen" end}}
end
"#,
    );
    bundle.manifest.tick_ms = Some(100);
    let mut host = create(bundle, Arc::new(|| {}));
    let ctx = egui::Context::default();
    let until = |host: &mut Host, label: &str| {
        let end = Instant::now() + Duration::from_secs(5);
        while host.view.model()["label"] != label {
            host.pump(&ctx);
            assert!(Instant::now() < end, "never {label}: {}", host.error);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    // Nothing has said that the window is hidden, so it counts as seen.
    until(&mut host, "seen");
    let hide = |hidden| {
        let root = egui::ViewportId::ROOT;
        ctx.data_mut(|d| toolkit::decorations::set_window_hidden(d, root, hidden));
    };
    hide(true);
    until(&mut host, "hidden");
    // Shown again, it is told at once, not when the next tick is due.
    host.tick = Some(Duration::from_secs(60));
    host.next_tick = Instant::now() + Duration::from_secs(60);
    // Also when the application had nothing left to do and its ticks rest.
    host.tick_rests = true;
    hide(false);
    until(&mut host, "seen");
    // Also when its ticks rested before the window was hidden, so that no
    // tick and no pass ever saw it hidden.
    settle(&mut host, &ctx);
    host.tick_rests = true;
    let revision = host.model_revision;
    for _ in 0..20 {
        host.pump(&ctx);
    }
    assert_eq!(host.model_revision, revision, "the ticks rest");
    hide(true);
    for _ in 0..20 {
        host.pump(&ctx);
    }
    assert_eq!(host.model_revision, revision, "hiding ends no rest");
    hide(false);
    host.pump(&ctx);
    assert!(!host.tick_rests, "shown again");
    settle(&mut host, &ctx);
    assert_ne!(host.model_revision, revision, "a tick at once");
}

fn settle(host: &mut Host, ctx: &egui::Context) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        host.pump(ctx);
        if host.ready && host.inflight.is_empty() && host.model_receipts.is_empty() {
            break;
        }
        assert!(
            Instant::now() < end,
            "host failed to settle: {}",
            host.error
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn native_publication_fences_rejection_callback_failure_and_full_recovery() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/workshop");
    let mut bundle = Bundle::load(&root, &["--headless".into()]).unwrap();
    bundle.manifest.bus = false;
    bundle.manifest.require_bus = false;
    bundle.manifest.follow_settings = false;
    bundle.manifest.saved_version = None;
    bundle.manifest.frame = None;
    bundle.manifest.tick_ms = None;
    bundle.manifest.native_drive = false;
    bundle.scene="---\nscene: 1\nname: publication\ncitizen: test\n---\n```mix\nroot: {widget: \"text\", text: \"= $model.label ?? \\\"waiting\\\"\"}\n```\n".into();
    bundle.program.source=r#"
$ctx=viu_context()
send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:1,value:{label:"initial"}}
on test.patch
  $a=$event.args
  send "viu-local" "scenes.model.patch" body={generation:$a.generation ?? $ctx.generation,base:$a.base,revision:$a.revision,operations:[{op:"set",path:["label"],value:$a.label}]}
end
on test.full
  send "viu-local" "scenes.model" body={generation:$ctx.generation,revision:$event.args.revision,value:{label:$event.args.label}}
end
on test.legacy
  send "viu-local" "scenes.model" body={generation:$ctx.generation,value:{label:"legacy"}}
end
on test.fail
  send "viu-local" "scenes.model.patch" body={generation:$ctx.generation,base:$event.args.base,revision:$event.args.revision,operations:[{op:"set",path:["label"],value:"must not escape failed callback"}]}
  raise("TEST","callback failed after publication")
end
on test.twice
  $body={generation:$ctx.generation,base:$event.args.base,revision:$event.args.revision,operations:[{op:"set",path:["label"],value:"must not escape mixed callback"}]}
  send "viu-local" "scenes.model.patch" body=$body
  send "viu-local" "scenes.model.patch" body=$body
end
on viu.model.applied
end
on viu.model.refused
end
"#.into();
    let mut host = create(bundle, Arc::new(|| {}));
    let ctx = egui::Context::default();
    settle(&mut host, &ctx);
    let generation = host.model_revision.unwrap().0;
    assert_eq!(host.model_revision, Some((generation, 1)));
    host.dispatch(
        "test.patch".into(),
        json!({"base":1,"revision":2,"label":"changed"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    assert!(host.error.is_empty(), "{}", host.error);
    assert_eq!(host.model_revision, Some((generation, 2)));
    assert_eq!(host.view.model()["label"], "changed");
    let revision = host.view.revision;
    host.dispatch(
        "test.patch".into(),
        json!({"base":1,"revision":2,"label":"stale"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    assert!(host.error.contains("stale model base"));
    assert_eq!(host.model_revision, Some((generation, 2)));
    assert_eq!(host.view.revision, revision);
    assert_eq!(host.view.model()["label"], "changed");
    host.dispatch(
        "test.patch".into(),
        json!({"base":2,"revision":3,"label":"must wait for resync"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    assert!(host.error.contains("requires full resynchronisation"));
    assert_eq!(host.model_revision, Some((generation, 2)));
    assert_eq!(host.view.model()["label"], "changed");
    host.dispatch(
        "test.full".into(),
        json!({"revision":4,"label":"resynchronised"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    assert_eq!(host.model_revision, Some((generation, 4)));
    assert!(host.error.is_empty());
    for command in ["test.fail", "test.twice"] {
        host.dispatch(
            command.into(),
            json!({"base":4,"revision":5}),
            BTreeMap::new(),
            None,
        );
        settle(&mut host, &ctx);
        assert_eq!(host.model_revision, Some((generation, 4)));
        assert_eq!(host.view.model()["label"], "resynchronised");
    }
    host.dispatch(
        "test.full".into(),
        json!({"revision":6,"label":"recovered"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    assert_eq!(host.model_revision, Some((generation, 6)));
    assert!(host.error.is_empty());
    host.dispatch(
        "test.patch".into(),
        json!({"generation":generation+1,"base":6,"revision":7,"label":"wrong generation"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    assert_eq!(host.model_revision, Some((generation, 6)));
    assert_eq!(host.view.model()["label"], "recovered");
    host.dispatch("test.legacy".into(), json!({}), BTreeMap::new(), None);
    settle(&mut host, &ctx);
    assert_eq!(host.model_revision, None);
    host.dispatch(
        "test.full".into(),
        json!({"revision":1,"label":"must not reuse a retired revision"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    assert!(host.error.contains("revision must advance"));
    assert_eq!(host.view.model()["label"], "legacy");
    assert_eq!(host.model_refused, Some(generation));
    host.dispatch("test.legacy".into(), json!({}), BTreeMap::new(), None);
    settle(&mut host, &ctx);
    assert_eq!(host.model_refused, None);
    assert_eq!(host.model_revision, None);
    host.dispatch(
        "test.full".into(),
        json!({"revision":7,"label":"new base"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    assert!(host.error.is_empty());
    assert_eq!(host.model_revision, Some((generation, 7)));
    let mut style = (*ctx.global_style()).clone();
    style.spacing.item_spacing.x += 1.0;
    ctx.set_global_style(style);
    host.dispatch(
        "test.patch".into(),
        json!({"base":7,"revision":8,"label":"must not retain old host metrics"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    assert!(host.error.contains("host projection changed"));
    assert_eq!(host.model_revision, Some((generation, 7)));
    assert_eq!(host.view.model()["label"], "new base");
    host.dispatch(
        "test.full".into(),
        json!({"revision":9,"label":"new host projection"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    assert!(host.error.is_empty());
    assert_eq!(host.model_revision, Some((generation, 9)));
    host.dispatch(
        "test.full".into(),
        json!({"revision":crate::model_patch::MAX_REVISION,"label":"terminal"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    host.dispatch(
        "test.full".into(),
        json!({"revision":crate::model_patch::MAX_REVISION,"label":"refused"}),
        BTreeMap::new(),
        None,
    );
    settle(&mut host, &ctx);
    assert!(host.error.contains("revision must advance"));
    assert_eq!(host.view.model()["label"], "terminal");
    host.dispatch("test.legacy".into(), json!({}), BTreeMap::new(), None);
    settle(&mut host, &ctx);
    assert!(host.error.is_empty());
    assert_eq!(host.model_refused, None);
    assert_eq!(
        host.view.model()["__viu_metrics"]["item_spacing_x"],
        json!(ctx.global_style().spacing.item_spacing.x)
    );
}
