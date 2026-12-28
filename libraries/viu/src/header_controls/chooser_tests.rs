use super::*;
use toolkit::choose::{Mode, Outcome};

fn form(chooser: Value) -> Value {
    json!({"attach_label":"Attach…","chooser":chooser})
}
fn chosen(path: &std::path::Path) -> Outcome {
    Outcome::Chosen {
        paths: vec![path.to_owned()],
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
    let save = form(json!({"mode":"save","open":true}));
    let here = std::env::current_exe().unwrap();
    assert_eq!(
        chooser_answer(&save, chosen(&here)),
        ("saved", json!({"path":here,"replace":true}))
    );
    let new = here.with_file_name("no such draft.eml");
    assert_eq!(
        chooser_answer(&save, chosen(&new)),
        ("saved", json!({"path":new,"replace":false}))
    );
    let attach = form(json!({"open":true}));
    assert_eq!(
        chooser_answer(&attach, chosen(&here)),
        ("picked", json!([here]))
    );
    for ended in [Outcome::Cancelled, Outcome::Failed("gone".into())] {
        assert_eq!(chooser_answer(&attach, ended), ("cancel", Value::Null));
    }
}
