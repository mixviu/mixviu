// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use viu::{
    bundle::Bundle,
    runtime::{Completion, Runtime},
};
mod fixture {
    include!("support/documents.rs");
}
struct JobsAccepted;
impl mix::BusHandler for JobsAccepted {
    fn send<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a mix::value::Value,
    ) -> mix::evaluator::BusFuture<'a, mix::MixResult<(i32, mix::value::Value)>> {
        Box::pin(async { Ok((0, mix::value::Value::Nil)) })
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
        Box::pin(async { Ok(false) })
    }
    fn next_incoming<'a>(
        &'a self,
    ) -> mix::evaluator::BusFuture<'a, Option<mix::evaluator::IncomingEvent>> {
        Box::pin(async { None })
    }
}

fn done(runtime: &Runtime, rx: &mpsc::Receiver<()>) -> Completion {
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    runtime.try_completion().unwrap()
}

#[test]
fn ced_tab_actions_use_the_current_schemes_light_ink_only_in_the_text_panes() {
    let mut bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced"),
        &[],
    )
    .unwrap();
    bundle.program.source.push_str(
        r#"
$state.tabs=[viu_document("state","one",{}),viu_document("state","two",{})]
$state.classified={one:true,two:true}
$ced_core.publish_ced($state)
"#,
    );
    let docs = viu::documents::Documents::default();
    let mut server = editor_model::fake::FakeEditd::new("12345678");
    server.create(Some("/tmp/one.md"), "# Rendered heading");
    let mut open = server.handle("ced", "edit.open", &json!({"path":"/tmp/one.md"}));
    open.body["language"] = json!("markdown");
    docs.call("open", "one", open.body).unwrap();
    fixture::settle(&docs, "one", &mut server);
    docs.call("preview", "one", json!({})).unwrap();
    let _two = fixture::seed(&docs, "two", "/tmp/two.txt", "Plain text");
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::with_services(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        Some(Box::new(|| std::rc::Rc::new(JobsAccepted))),
        viu::runtime::Services {
            documents: Some(docs.clone()),
            ..Default::default()
        },
    );
    runtime.load(bundle.program).unwrap();
    let initial = done(&runtime, &rx);
    let mut view = viu::gold_frame::mount(&bundle.scene, initial.model.unwrap()).unwrap();
    view.set_documents(docs);

    let ctx = egui::Context::default();
    let theme = toolkit::Theme::for_context(design::DesignContext {
        scheme: design::Scheme::Crimson,
        mode: design::Mode::Dark,
        ..Default::default()
    });
    let light_theme = theme
        .with_choice(&toolkit::theme::Choice {
            mode: Some(design::Mode::Light),
            ..Default::default()
        })
        .unwrap();
    viu::appearance::install_theme(&ctx, &theme).unwrap();
    let dark_fill = editor::Palette::from_theme(&theme).background;
    let light_fill = editor::Palette::from_theme(&light_theme).background;
    assert_ne!(light_fill, dark_fill);
    let frame = |view: &mut viu::view::SceneView| {
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(980.0, 800.0),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        );
        frame.textures_delta.clear();
        frame
    };
    let baseline = frame(&mut view);
    let mut event = |action: &str, value: &str| {
        if action == "settings" {
            runtime
                .event(
                    "viu.session".into(),
                    json!({"appearance":{"mode":"dark"},"state":{"binding":{"instance":"example","profile":"default"},
                        "confirmed":true,"incarnation":"test","revision":value,"lost":false,
                        "values":{"ced.editor.light":value=="2"}}}),
                )
                .unwrap();
        } else {
            runtime
                .event(
                    "ced.intent".into(),
                    json!({"id":"tabs","action":action,"value":value}),
                )
                .unwrap();
        }
        let update = done(&runtime, &rx);
        assert!(update.error.is_none(), "{update:?}");
        update.model.unwrap()
    };
    event("settings", "1");
    let pending = event("command", "view.text_light");
    assert_eq!(pending["tabs"]["initial"]["actions"][0]["checked"], false);
    let model = event("settings", "2");
    assert_eq!(model["tabs"]["initial"]["actions"][0]["checked"], true);
    view.apply_model(model).unwrap();
    let light = frame(&mut view);
    let at = view.geometry["editor"].center();
    let has_fill = |frame: &egui::FullOutput, pos, fill| {
        frame.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::Shape::Rect(rect) if rect.fill == fill && rect.rect.contains(pos))
                && clipped.clip_rect.contains(pos)
        })
    };
    assert!(has_fill(&baseline, at, dark_fill));
    assert!(has_fill(&light, at, light_fill));
    let fills_at = |frame: &egui::FullOutput, pos| {
        frame
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(rect)
                    if rect.fill != egui::Color32::TRANSPARENT
                        && rect.rect.contains(pos)
                        && clipped.clip_rect.contains(pos) =>
                {
                    Some(rect.fill)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    for region in ["gold-header", "tabs", "gold-status"] {
        let pos = view.geometry[region].center();
        assert_eq!(fills_at(&baseline, pos), fills_at(&light, pos), "{region}");
        assert!(!has_fill(&light, pos, light_fill), "{region}");
    }

    let preview = event("command", "view.markdown.preview");
    assert_eq!(preview["preview_mode"], "preview");
    assert_eq!(preview["tabs"]["initial"]["actions"][1]["checked"], true);
    view.apply_model(preview).unwrap();
    let painted = frame(&mut view);
    assert!(has_fill(
        &painted,
        view.geometry["preview"].center(),
        light_fill
    ));
    assert_eq!(
        event("command", "view.markdown.source")["preview_mode"],
        "source"
    );
    let plain = event("select", "1");
    assert_eq!(
        plain["tabs"]["initial"]["actions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(plain["tabs"]["initial"]["actions"][1]["id"], "file.new");
    event("command", "view.text_light");
    let dark = event("settings", "3");
    assert_eq!(dark["editor"]["properties"]["light"], false);
}

#[test]
fn ced_retains_independent_tab_drafts_and_preserves_recoverable_text_on_caption_close() {
    let mut bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced"),
        &[],
    )
    .unwrap();
    bundle.program.source.push_str(
        r#"
$state.tabs=[viu_document("state","one",{}),viu_document("state","two",{})]
$state.classified={one:true,two:true}
$ced_core.publish_ced($state)
"#,
    );
    let docs = viu::documents::Documents::default();
    let _one = fixture::seed(&docs, "one", "/tmp/one.rs", "original");
    let _two = fixture::seed(&docs, "two", "/tmp/two.mix", "second");
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::with_services(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        Some(Box::new(|| std::rc::Rc::new(JobsAccepted))),
        viu::runtime::Services {
            documents: Some(docs.clone()),
            timers: Some(Default::default()),
            ..Default::default()
        },
    );
    runtime.load(bundle.program).unwrap();
    let initial = done(&runtime, &rx);
    assert!(initial.error.is_none(), "{:?}", initial.error);
    let model = initial.model.unwrap();
    assert_eq!(model["values"]["editor"]["document"], "one");
    let mut view = viu::gold_frame::mount(&bundle.scene, model).unwrap();
    view.set_documents(docs.clone());
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(980.0, 800.0),
            )),
            ..Default::default()
        },
        |ui| {
            view.show(ui);
        },
    )
    .drop_without_applying_deltas();
    assert!(view.geometry["editor"].top() >= view.geometry["gold-header"].bottom());
    assert!(view.geometry["editor"].bottom() <= view.geometry["gold-status"].top());
    runtime
        .event("ced.draft".into(), json!({"text":"unsaved λ"}))
        .unwrap();
    assert!(done(&runtime, &rx).error.is_none());
    runtime
        .event(
            "ced.command".into(),
            json!({"op":"open","path":"/tmp/one.rs"}),
        )
        .unwrap();
    let reopened = done(&runtime, &rx);
    assert!(reopened.error.is_none(), "{:?}", reopened.error);
    assert_eq!(
        docs.call("read", "one", json!({})).unwrap()["text"],
        "unsaved λ"
    );
    runtime
        .event("ced.intent".into(), json!({"id":"tabs","value":"1"}))
        .unwrap();
    let second = done(&runtime, &rx);
    assert!(second.error.is_none(), "{:?}", second.error);
    assert_eq!(second.model.unwrap()["values"]["editor"]["document"], "two");
    runtime
        .event("ced.intent".into(), json!({"id":"tabs","value":"0"}))
        .unwrap();
    assert_eq!(
        {
            assert!(done(&runtime, &rx).error.is_none());
            docs.call("read", "one", json!({})).unwrap()["text"].clone()
        },
        "unsaved λ"
    );
    runtime.event("viu.frame.close".into(), json!({})).unwrap();
    let refused = done(&runtime, &rx);
    assert!(refused.error.is_none(), "{refused:?}");
    assert_eq!(
        docs.call("read", "one", json!({})).unwrap()["text"],
        "unsaved λ"
    );
    runtime
        .event(
            "viu.frame.intent".into(),
            json!({"value":{"command":"wrap"}}),
        )
        .unwrap();
    let wrapped = done(&runtime, &rx);
    assert!(wrapped.error.is_none(), "{:?}", wrapped.error);
    assert_eq!(
        wrapped.model.unwrap()["editor"]["properties"]["soft_wrap"],
        true
    );
    runtime
        .event(
            "viu.frame.intent".into(),
            json!({"value":{"command":"open"}}),
        )
        .unwrap();
    let requested = done(&runtime, &rx);
    assert!(requested.error.is_none(), "{requested:?}");
    assert_eq!(
        requested.model.unwrap()["values"]["open-dialog"]["open"],
        false
    );
    runtime.event("ced.specimen".into(), json!({})).unwrap();
    let state = done(&runtime, &rx).reply.unwrap().body;
    let chooser = state["running"]
        .as_object()
        .unwrap()
        .values()
        .find(|job| job["kind"] == "choose")
        .unwrap();
    runtime
        .event(
            "viu.job.completed".into(),
            json!({"tag":{"owner":chooser},"rc":0,"body":{"unavailable":"The DOpus requester service is unavailable."}}),
        )
        .unwrap();
    assert_eq!(
        done(&runtime, &rx).model.unwrap()["values"]["open-dialog"]["open"],
        true
    );
    runtime
        .event(
            "ced.intent".into(),
            json!({"id":"open-dialog","action":"edit","value":"/tmp/other.rs"}),
        )
        .unwrap();
    let edited = done(&runtime, &rx);
    assert!(edited.error.is_none(), "{:?}", edited.error);
    assert_eq!(
        edited.model.unwrap()["values"]["open-dialog"]["field"],
        "/tmp/other.rs"
    );
    runtime.event("ced.intent".into(), json!({"id":"open-dialog","action":"answer","value":{"field":"/tmp/other.rs","choice":"cancel"}})).unwrap();
    assert_eq!(
        done(&runtime, &rx).model.unwrap()["values"]["open-dialog"]["open"],
        false
    );
    runtime.event("viu.session".into(), json!({"appearance":{"scheme":"ocean","mode":"light","weight":700.0,"density":"compact","roundness":"square","text_scale":1.5},"state":{"revision":"3","lost":false,"values":{"appearance.mono_size":18,"ced.editor.font.size":42,"ced.editor.padding":16,"ced.editor.light":true}}})).unwrap();
    let changed = done(&runtime, &rx);
    assert!(changed.error.is_none(), "{:?}", changed.error);
    let model = changed.model.unwrap();
    assert_eq!(model["editor"]["properties"]["font_size"], 27.0);
    // The conflicting legacy font value above must not override the shared key.
    assert_eq!(model["editor"]["properties"]["padding"], 32.0);
    assert_eq!(model["editor"]["properties"]["padding_bottom"], 16.0);
    assert_eq!(model["editor"]["properties"]["light"], true);
    assert_eq!(
        docs.call("read", "one", json!({})).unwrap()["text"],
        "unsaved λ"
    );
    let appearance = viu::appearance::resolve(&model["appearance"]).unwrap();
    assert_eq!(appearance.body_weight, 700);
    view.apply_model(model).unwrap();
}
