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
    let mut choosers = Default::default();
    let id = Id::unique("form");
    let open = form(json!({"open":true,"mode":"open","instance":1,"title":"Open"}));
    assert_eq!(ask(&mut choosers, id, &open), None);
    assert!(choosers[&id].handle.is_some());

    // Answered, while the owner has yet to set `open` false.
    choosers.get_mut(&id).unwrap().handle = None;
    assert_eq!(ask(&mut choosers, id, &open), None);
    assert!(choosers[&id].handle.is_none(), "asked a second time");

    // Save As before Open is answered: one request remains, and its answer is
    // read as a save. The same holds when only the mode or instance differs.
    for next in [
        json!({"open":true,"mode":"save","instance":2,"title":"Save"}),
        json!({"open":true,"mode":"open","instance":2,"title":"Open"}),
        json!({"open":true,"mode":"open","instance":3,"title":"Open"}),
    ] {
        choosers.get_mut(&id).unwrap().handle = None;
        assert_eq!(ask(&mut choosers, id, &form(next.clone())), None);
        assert_eq!(choosers.len(), 1);
        assert!(choosers[&id].handle.is_some(), "not asked for {next}");
        assert_eq!(choosers[&id].asked, json!([next["instance"], next["mode"]]));
    }

    // A refused request is reported once, not on every frame.
    let refused = form(json!({"open":true,"instance":4,"title":7}));
    assert!(ask(&mut choosers, id, &refused).is_some());
    assert_eq!(ask(&mut choosers, id, &refused), None);
}
