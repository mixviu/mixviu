use super::*;
use toolkit::choose::{Mode, Outcome};

fn form(chooser: Value) -> Value {
    json!({"attach_label":"Attach…","chooser":chooser})
}
fn chosen(path: &std::path::Path, replace: bool) -> Outcome {
    Outcome::Chosen {
        paths: vec![path.to_owned()],
        replace,
        choices: Default::default(),
        current_filter: None,
    }
}

#[test]
fn each_mode_asks_the_shared_requester() {
    let attach =
        chooser_request(&form(json!({"title":"Attach files","directory":"/tmp"}))).unwrap();
    assert_eq!(attach.mode, Mode::Open);
    assert!(attach.multiple);
    assert_eq!(attach.accept_label, "Attach…");
    assert_eq!(attach.current_folder.as_deref(), Some(&b"/tmp"[..]));
    let open = chooser_request(&form(
        json!({"mode":"open","title":"Open","confirm":"Open","directory":"/tmp"}),
    ))
    .unwrap();
    assert_eq!((open.mode, open.multiple), (Mode::Open, false));
    let save = chooser_request(&form(
        json!({"mode":"save","title":"Save","confirm":"Save","directory":"/tmp"}),
    ))
    .unwrap();
    assert_eq!(
        (save.mode, save.accept_label.as_str()),
        (Mode::Save, "Save")
    );
}

#[test]
fn answers_become_form_intents() {
    let here = std::env::current_exe().unwrap();
    // The file exists both times: only the person's agreement counts.
    for replace in [true, false] {
        assert_eq!(
            chooser_answer(true, chosen(&here, replace)),
            ("saved", json!({"path":here,"replace":replace}))
        );
    }
    assert_eq!(
        chooser_answer(false, chosen(&here, false)),
        ("picked", json!([here]))
    );
    for ended in [Outcome::Cancelled, Outcome::Failed("gone".into())] {
        assert_eq!(chooser_answer(false, ended), ("cancel", Value::Null));
    }
}

#[test]
fn an_opening_is_asked_once_and_a_new_one_replaces_it() {
    let mut choosers = FormChoosers::default();
    let id = Id::unique("form");
    let opening = |mode: &str, instance: u32| json!({"open":true,"mode":mode,"instance":instance,"title":"Mail","directory":"/tmp"});
    let open = form(opening("open", 1));
    assert_eq!(ask(&mut choosers, id, &open), None);
    assert!(choosers.forms[&id].handle.is_some());

    // Answered, while the owner has yet to set `open` false.
    choosers.forms.get_mut(&id).unwrap().handle = None;
    assert_eq!(ask(&mut choosers, id, &open), None);
    assert!(choosers.forms[&id].handle.is_none(), "asked a second time");

    // Save As before Open is answered: one request remains, and its answer is
    // read as a save. The same holds when only the mode or instance differs.
    for next in [opening("save", 2), opening("open", 2), opening("open", 3)] {
        choosers.forms.get_mut(&id).unwrap().handle = None;
        assert_eq!(ask(&mut choosers, id, &form(next.clone())), None);
        assert_eq!(choosers.forms.len(), 1);
        assert!(choosers.forms[&id].handle.is_some(), "not asked for {next}");
        assert_eq!(
            choosers.forms[&id].asked,
            json!([next["instance"], next["mode"]])
        );
    }

    // A refused request is reported once, not on every frame.
    let refused = form(json!({"open":true,"instance":4,"title":7,"directory":"/tmp"}));
    assert!(ask(&mut choosers, id, &refused).is_some());
    assert_eq!(ask(&mut choosers, id, &refused), None);
}

#[test]
fn a_closed_window_cannot_ask_again_until_it_is_reopened() {
    let ctx = egui::Context::default();
    let window = egui::ViewportId::from_hash_of("compose");
    let id = Id::unique("form");
    let open = form(json!({"open":true,"instance":1,"title":"Attach","directory":"/tmp"}));
    let ask_from = |viewport| {
        let choosers = choosers(&ctx, viewport);
        let mut choosers = choosers.lock().unwrap();
        assert_eq!(ask(&mut choosers, id, &open), None);
        choosers.forms.len()
    };
    assert_eq!(ask_from(window), 1);
    assert_eq!(ask_from(egui::ViewportId::ROOT), 1);
    close_choosers(&ctx, window);
    assert!(choosers(&ctx, window).lock().unwrap().forms.is_empty());
    // The last frame still says `open`.
    assert_eq!(ask_from(window), 0);
    let root = choosers(&ctx, egui::ViewportId::ROOT);
    assert_eq!(root.lock().unwrap().forms.len(), 1, "another window's");
    open_choosers(&ctx, window);
    assert_eq!(ask_from(window), 1);
}

/// A measured dock edge draws its content twice and drops what the first pass
/// says, so an answer must wait for the second.
#[test]
fn a_measuring_pass_leaves_the_answer_for_the_real_one() {
    let ctx = egui::Context::default();
    crate::appearance::install(&ctx);
    crate::icons::install(&ctx);
    let v = json!({"enabled":true,"chooser_only":true,"identity":"files","fields":[],"attachments":[],
        "attachment_label":"Files","attach_label":"Add","remove_label":"Remove",
        "chooser":{"open":true,"title":"Add files","directory":"/","instance":1}});
    let mut handle = toolkit::choose::choose(chooser_request(&v).unwrap());
    handle.cancel();
    let id = Id::unique(("foot", "chooser", &v["identity"]));
    let asked = json!([v["chooser"]["instance"], v["chooser"]["mode"]]);
    choosers(&ctx, egui::ViewportId::ROOT)
        .lock()
        .unwrap()
        .forms
        .insert(
            id,
            PendingChooser {
                asked,
                handle: Some(handle),
            },
        );
    let (mut measured, mut real) = (Vec::new(), Vec::new());
    ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.scope_builder(egui::UiBuilder::new().sizing_pass(), |ui| {
            draw(ui, "foot", &v, &mut measured)
        });
        draw(ui, "foot", &v, &mut real);
    })
    .drop_without_applying_deltas();
    let actions = |events: &[Intent]| events.iter().map(|e| e.action.clone()).collect::<Vec<_>>();
    assert_eq!(actions(&measured), [""; 0]);
    assert_eq!(actions(&real), ["cancel"]);
}
