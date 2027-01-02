// SPDX-License-Identifier: MIT OR Apache-2.0
mod fixture {
    include!("support/documents.rs");
}
use fixture::{seed, settle};
use serde_json::json;
use viu::documents::Documents;
use viu::widgets::{Intent, Widget, Widgets};

#[derive(Default)]
struct Keyboard {
    ctx: egui::Context,
    widgets: Widgets,
    docs: Documents,
    /// The window itself has no focus.
    away: bool,
}

impl Keyboard {
    fn frame(&mut self, controls: &[Widget], text: &str) -> Vec<Intent> {
        let events = if text.is_empty() {
            Vec::new()
        } else {
            vec![egui::Event::Text(text.into())]
        };
        self.events(controls, events)
    }

    fn key(&mut self, controls: &[Widget], key: egui::Key) -> Vec<Intent> {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        self.events(controls, vec![event(true), event(false)])
    }

    fn click(&mut self, controls: &[Widget], id: &str) {
        self.click_at(controls, self.widgets.geometry[id].center(), false);
    }

    /// The press and the release come in one frame, or in one each.
    fn click_at(&mut self, controls: &[Widget], pos: egui::Pos2, at_once: bool) -> Vec<Intent> {
        let event = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let moved = egui::Event::PointerMoved(pos);
        if at_once {
            return self.events(controls, vec![moved, event(true), event(false)]);
        }
        let mut intents = self.events(controls, vec![moved, event(true)]);
        intents.extend(self.events(controls, vec![event(false)]));
        intents
    }

    fn events(&mut self, controls: &[Widget], events: Vec<egui::Event>) -> Vec<Intent> {
        self.widgets.set_documents(self.docs.clone());
        let mut intents = Vec::new();
        self.ctx
            .run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000.0, 720.0),
                    )),
                    events,
                    focused: !self.away,
                    ..Default::default()
                },
                |ui| {
                    self.widgets.begin_frame();
                    // An editor takes all the room there is: two of them get
                    // half the window each, under any bar.
                    let split = controls.iter().filter(|w| w.kind == "editor").count() > 1;
                    let mut top = 120.0;
                    for widget in controls {
                        let mut draw =
                            |ui: &mut egui::Ui| self.widgets.widget(ui, widget, &json!({}));
                        intents.extend(if split && widget.kind == "editor" {
                            let half = egui::Rect::from_min_size(
                                egui::pos2(0.0, top),
                                egui::vec2(1000.0, 300.0),
                            );
                            top += 300.0;
                            ui.scope_builder(
                                egui::UiBuilder::new().id_salt(&widget.id).max_rect(half),
                                draw,
                            )
                            .inner
                        } else {
                            draw(ui)
                        });
                    }
                    self.widgets.finish_frame().unwrap();
                },
            )
            .drop_without_applying_deltas();
        intents
    }

    fn text(&self, key: &str) -> serde_json::Value {
        self.docs.call("read", key, json!({})).unwrap()["text"].clone()
    }
}

fn document(key: &str) -> Widget {
    Widget::new("editor", "editor", "", json!({"document":key}))
        .with_properties(json!({"native_document":true}))
}

fn find() -> Widget {
    Widget::new(
        "find",
        "search-bar",
        "Find",
        json!({"pattern":"","replacement":"","case":true,"regex":false,"replace":false}),
    )
}

#[test]
fn document_focus_takes_text_on_open_without_a_click() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    let controls = [document("one")];
    h.frame(&controls, "");
    h.frame(&controls, "first");
    assert_eq!(h.text("one"), "first");
}

#[test]
fn document_focus_is_ready_when_a_loading_document_becomes_editable() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    let mut loading = document("one");
    loading.properties["read_only"] = json!(true);
    h.frame(&[loading], "");
    h.frame(&[document("one")], "ready");
    assert_eq!(h.text("one"), "ready");
}

#[test]
fn document_focus_follows_the_selected_tab() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    seed(&h.docs, "two", "/tmp/two.txt", "");
    h.frame(&[document("one")], "");
    h.frame(&[document("two")], "");
    h.frame(&[document("two")], "second");
    assert_eq!(h.text("two"), "second");
    assert_eq!(h.text("one"), "");
}

#[test]
fn document_focus_leaves_find_in_charge_and_does_not_retry_after_find_hides() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    h.frame(&[find()], "");
    let controls = [find(), document("one")];
    h.frame(&controls, "");
    let events = h.frame(&controls, "needle");
    assert!(
        events
            .iter()
            .any(|e| e.id == "find" && e.value["pattern"] == "needle")
    );
    assert_eq!(h.text("one"), "");

    let controls = [document("one")];
    h.frame(&controls, "");
    h.frame(&controls, "");
    h.frame(&controls, "ignored");
    assert_eq!(h.text("one"), "");
}

#[test]
fn closing_find_gives_the_keyboard_back_to_the_document() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    seed(&h.docs, "two", "/tmp/two.txt", "");
    let mut second = document("two");
    second.id = "second".into();
    let panes = [document("one"), second];
    h.frame(&panes, "");
    // The keyboard is in the second pane before the search.
    h.click(&panes, "second");
    h.frame(&panes, "x");
    assert_eq!(h.text("two"), "x", "the second pane has the keyboard");
    let [first, second] = panes.clone();
    let searching = [find(), first, second];
    h.frame(&searching, "");
    h.frame(&searching, "needle");
    assert_eq!(h.text("two"), "x", "the field has the keyboard");
    let closed = |events: &[Intent]| events.iter().any(|e| e.id == "find" && e.action == "close");
    let events = h.key(&searching, egui::Key::Escape);
    assert!(closed(&events));
    h.frame(&searching, "");
    h.frame(&panes, "back");
    assert_eq!(h.text("two"), "xback");
    assert_eq!(h.text("one"), "");

    // The Close button, reached and pressed by key.
    let [_, first, second] = searching;
    let mut again = find();
    again.initial["instance"] = json!(2);
    let searching = [again, first, second];
    h.frame(&searching, "");
    h.frame(&searching, "needle");
    assert_eq!(h.text("two"), "xback", "the field has the keyboard");
    let pressed = (0..8).any(|_| {
        h.key(&searching, egui::Key::Tab);
        closed(&h.key(&searching, egui::Key::Enter))
    });
    assert!(pressed, "Tab reaches Close");
    h.frame(&searching, "");
    h.frame(&panes, "again");
    assert_eq!(h.text("two"), "xbackagain");
    assert_eq!(h.text("one"), "");
}

#[test]
fn closing_find_from_a_field_outside_it_leaves_the_document_alone() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    h.frame(&[document("one")], "x");
    h.frame(&[document("one")], "x");
    let before = h.text("one");
    let form = || {
        Widget::new(
            "form",
            "form-fields",
            "",
            json!([{"id":"name","label":"Name","value":""}]),
        )
    };
    let controls = [find(), form(), document("one")];
    h.frame(&controls, "");
    let reached = (0..10).any(|_| {
        h.key(&controls, egui::Key::Tab);
        h.frame(&controls, "n").iter().any(|e| e.id == "form")
    });
    assert!(reached, "Tab reaches the form");
    let events = h.key(&controls, egui::Key::Escape);
    assert!(events.iter().any(|e| e.id == "find" && e.action == "close"));
    h.frame(&[form(), document("one")], "lost");
    assert_eq!(h.text("one"), before);

    // A click on nothing in the same frame does not change that.
    h.frame(&controls, "");
    let reached = (0..10).any(|_| {
        h.key(&controls, egui::Key::Tab);
        h.frame(&controls, "n").iter().any(|e| e.id == "form")
    });
    assert!(reached, "Tab reaches the form again");
    let before = h.text("one");
    let pos = egui::pos2(-50.0, -50.0);
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let escape = egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    let moved = egui::Event::PointerMoved(pos);
    let input = vec![escape, moved, button(true), button(false)];
    let events = h.events(&controls, input);
    assert!(events.iter().any(|e| e.id == "find" && e.action == "close"));
    h.frame(&[form(), document("one")], "");
    h.frame(&[form(), document("one")], "lost");
    assert_eq!(h.text("one"), before);
}

/// A click on Close takes the keyboard out of the field it was in.
#[test]
fn closing_find_with_the_mouse_gives_the_keyboard_back() {
    let form = Widget::new(
        "form",
        "form-fields",
        "",
        json!([{"id":"name","label":"Name","value":""}]),
    );
    let searching = [find(), form.clone(), document("one")];
    let closed = |events: &[Intent]| events.iter().any(|e| e.id == "find" && e.action == "close");
    let start = || {
        let mut h = Keyboard::default();
        seed(&h.docs, "one", "/tmp/one.txt", "");
        h.frame(&searching, "");
        h.frame(&searching, "");
        h
    };
    let mut h = start();
    let bar = h.widgets.geometry["find"];
    let close = (0..200)
        .map(|n| egui::pos2(bar.right() - 5.0 * n as f32, bar.center().y))
        .take_while(|pos| pos.x > bar.left())
        .find(|pos| closed(&h.click_at(&searching, *pos, false)))
        .expect("the bar has a Close button");
    for at_once in [false, true] {
        let mut h = start();
        let reached = (0..10).any(|_| {
            h.key(&searching, egui::Key::Tab);
            h.frame(&searching, "n").iter().any(|e| e.id == "form")
        });
        assert!(reached, "Tab reaches the form");
        let before = h.text("one");
        assert!(closed(&h.click_at(&searching, close, at_once)));
        let left = [form.clone(), document("one")];
        h.frame(&left, "");
        h.frame(&left, "back");
        assert_eq!(
            h.text("one"),
            format!("{}back", before.as_str().unwrap()),
            "press and release at once: {at_once}"
        );
    }
}

#[test]
fn closing_find_leaves_the_keyboard_with_a_field_that_takes_it() {
    let form = |instance: u8| {
        Widget::new(
            "form",
            "form-fields",
            "",
            json!([{"id":"name","label":"Name","value":"",
                    "focus":instance > 0,"focus_instance":instance}]),
        )
    };
    let closed = |events: &[Intent]| events.iter().any(|e| e.id == "find" && e.action == "close");
    let typed = |events: &[Intent]| events.iter().any(|e| e.id == "form");
    // As Find closes. The form comes first: a field after the bar gets
    // another ID once the bar has gone.
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    h.frame(&[form(0), document("one")], "");
    h.frame(&[form(0), find(), document("one")], "");
    h.frame(&[form(0), find(), document("one")], "needle");
    let events = h.key(&[form(1), find(), document("one")], egui::Key::Escape);
    assert!(closed(&events));
    let left = [form(1), document("one")];
    assert!(typed(&h.frame(&left, "n")), "the field has the keyboard");
    h.key(&left, egui::Key::Escape);
    h.frame(&left, "");
    h.frame(&left, "lost");
    assert_eq!(h.text("one"), "");

    // One frame before, in a field drawn after the bar.
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    h.frame(&[find(), form(0), document("one")], "");
    h.frame(&[find(), form(0), document("one")], "needle");
    let asked = [find(), form(1), document("one")];
    h.frame(&asked, "");
    assert!(closed(&h.key(&asked, egui::Key::Escape)));
    h.frame(&asked, "");
    h.frame(&asked, "lost");
    assert_eq!(h.text("one"), "");
}

#[test]
fn closing_find_prefers_the_last_document_to_a_new_one() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    seed(&h.docs, "two", "/tmp/two.txt", "");
    seed(&h.docs, "three", "/tmp/three.txt", "");
    let mut second = document("two");
    second.id = "second".into();
    let panes = [document("one"), second.clone()];
    h.frame(&panes, "");
    h.click(&panes, "second");
    h.frame(&panes, "x");
    assert_eq!(h.text("two"), "x", "the second pane has the keyboard");
    let searching = [find(), document("one"), second.clone()];
    h.frame(&searching, "");
    h.frame(&searching, "needle");
    assert_eq!(h.text("two"), "x", "the field has the keyboard");
    // The first pane changes its document as Find closes.
    h.key(
        &[find(), document("three"), second.clone()],
        egui::Key::Escape,
    );
    h.frame(&[document("three"), second], "back");
    assert_eq!(h.text("three"), "");
    assert_eq!(h.text("two"), "xback");
}

#[test]
fn closing_find_after_the_window_was_away_gives_the_keyboard_back() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    let searching = [find(), document("one")];
    h.frame(&[document("one")], "");
    h.frame(&searching, "");
    h.click(&searching, "editor");
    h.frame(&searching, "x");
    assert_eq!(h.text("one"), "x", "the document has the keyboard");
    // The window loses the focus for a frame; Escape comes as it returns.
    h.away = true;
    h.frame(&searching, "");
    h.away = false;
    h.key(&searching, egui::Key::Escape);
    h.frame(&searching, "");
    h.frame(&[document("one")], "back");
    assert_eq!(h.text("one"), "xback");
}

#[test]
fn closing_find_with_a_modifier_held_gives_the_keyboard_back() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    let searching = [find(), document("one")];
    h.frame(&[document("one")], "");
    h.frame(&searching, "");
    h.frame(&searching, "needle");
    // egui itself lets go of the keyboard only on a bare Escape.
    let events = h.events(
        &searching,
        vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::SHIFT,
        }],
    );
    assert!(events.iter().any(|e| e.id == "find" && e.action == "close"));
    // The app takes a few frames to hide the bar.
    for _ in 0..5 {
        h.frame(&searching, "");
    }
    h.frame(&[document("one")], "back");
    assert_eq!(h.text("one"), "back");
}

#[test]
fn closing_find_under_a_dialog_gives_the_keyboard_back_after_it() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    h.frame(&[document("one")], "");
    h.frame(&[find(), document("one")], "");
    h.frame(&[find(), document("one")], "needle");
    let controls = [find(), document("one"), dialog("ask")];
    h.frame(&controls, "");
    h.frame(&controls, "");
    let events = h.key(&controls, egui::Key::Escape);
    assert!(events.iter().any(|e| e.id == "find" && e.action == "close"));
    for _ in 0..3 {
        h.frame(&[document("one")], "");
    }
    h.frame(&[document("one")], "back");
    assert_eq!(h.text("one"), "back");
}

#[test]
fn document_focus_leaves_later_frames_to_the_field() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    h.frame(&[document("one")], "");
    let controls = [find(), document("one")];
    h.frame(&controls, "");
    h.frame(&controls, "");
    let events = h.frame(&controls, "new focus");
    assert!(
        events
            .iter()
            .any(|e| e.id == "find" && e.value["pattern"] == "new focus")
    );
    assert_eq!(h.text("one"), "");
}

fn dialog(id: &str) -> Widget {
    Widget::new(
        id,
        "dialog-form",
        "",
        json!({"open":true,"title":"Name","body":"","instance":1,"field":"","field_fill":true,
               "choices":[{"id":"ok","label":"OK","default":true,"enabled":true}]}),
    )
    .with_properties(json!({"style":"gold"}))
}

#[test]
fn document_focus_returns_after_one_dialog_replaces_another() {
    for replacement_drawn_first in [false, true] {
        let mut h = Keyboard::default();
        seed(&h.docs, "one", "/tmp/one.txt", "");
        h.frame(&[document("one")], "");
        for _ in 0..3 {
            h.frame(&[document("one"), dialog("first")], "");
        }
        let mut closed = dialog("first");
        closed.initial["open"] = json!(false);
        let second = dialog("second");
        let controls = if replacement_drawn_first {
            [document("one"), second, closed]
        } else {
            [document("one"), closed, second]
        };
        for text in ["", "", "name"] {
            h.frame(&controls, text);
        }
        assert_eq!(h.text("one"), "");
        h.frame(&[document("one")], "");
        h.frame(&[document("one")], "back");
        assert_eq!(h.text("one"), "back");
    }
}

#[test]
fn document_focus_reaches_the_tab_shown_when_a_dialog_closes() {
    let mut h = Keyboard::default();
    seed(&h.docs, "one", "/tmp/one.txt", "");
    seed(&h.docs, "two", "/tmp/two.txt", "");
    h.frame(&[document("one")], "");
    h.frame(&[document("one")], "first");
    assert_eq!(h.text("one"), "first");
    let dialog = dialog("ask");
    for _ in 0..3 {
        h.frame(&[document("one"), dialog.clone()], "");
    }
    // The tab changes behind the open dialog, which keeps the keys.
    for text in ["", "", "name"] {
        h.frame(&[document("two"), dialog.clone()], text);
    }
    assert_eq!(h.text("two"), "");
    h.frame(&[document("two")], "");
    h.frame(&[document("two")], "second");
    assert_eq!(h.text("two"), "second");
    assert_eq!(h.text("one"), "first");
}

/// The field that had the keys when the dialog opened may be gone or disabled
/// when it closes. The keys then go to the document, not to nothing.
#[test]
fn document_focus_returns_when_the_dialog_opener_has_gone() {
    let disabled = find().with_properties(json!({"enabled":false}));
    for opener in [Some(find()), None, Some(disabled)] {
        let find_stays = opener
            .as_ref()
            .is_some_and(|w| w.properties["enabled"] != false);
        let mut h = Keyboard::default();
        seed(&h.docs, "one", "/tmp/one.txt", "");
        h.frame(&[find()], "");
        h.frame(&[find(), document("one")], "");
        let events = h.frame(&[find(), document("one")], "needle");
        assert!(events.iter().any(|e| e.id == "find"));
        for _ in 0..3 {
            h.frame(&[find(), document("one"), dialog("ask")], "");
        }
        let mut controls = vec![document("one")];
        if let Some(opener) = opener {
            controls.insert(0, opener);
        }
        let mut asking = controls.clone();
        asking.push(dialog("ask"));
        for text in ["", "", "name"] {
            h.frame(&asking, text);
        }
        assert_eq!(h.text("one"), "");
        h.frame(&controls, "");
        let events = h.frame(&controls, "back");
        assert_eq!(events.iter().any(|e| e.id == "find"), find_stays);
        assert_eq!(h.text("one"), if find_stays { "" } else { "back" });
    }
}

#[test]
fn document_focus_keeps_mail_header_requests_and_read_only_views_respect_them() {
    for read_only in [false, true] {
        let mut h = Keyboard::default();
        seed(&h.docs, "one", "/tmp/one.txt", "");
        let header = Widget::new(
            "headers",
            "header-form",
            "Mail headers",
            json!({
                "enabled":true,"focus_instance":1,
                "fields":[{"id":"subject","label":"Subject","value":"","visible":true,"actions":[],"focus":true}],
                "attachments":[],"attachment_label":"Attachments","attach_label":"Attach…","remove_label":"Remove",
                "chooser":{"open":false,"title":"Attach…","directory":"/"}
            }),
        );
        let mut editor = document("one");
        editor.properties["read_only"] = json!(read_only);
        let controls = [header, editor];
        h.frame(&controls, "");
        let events = h.frame(&controls, "subject");
        assert!(
            events
                .iter()
                .any(|e| e.id == "headers" && e.value["subject"] == "subject")
        );
        assert_eq!(h.text("one"), "");
    }
}

fn recipient(h: &mut Keyboard) -> [Widget; 1] {
    let controls = [Widget::new(
        "headers",
        "header-form",
        "Mail headers",
        json!({
            "enabled":true,"focus_instance":1,
            "fields":[
                {"id":"to","label":"To","value":"","visible":true,"actions":[],"focus":true,
                 "suggestions":[{"email":"alex@example.org"}],"cursor":0},
                {"id":"subject","label":"Subject","value":"","visible":true,"actions":[]}
            ],
            "attachments":[],"attachment_label":"","attach_label":"","remove_label":"",
            "chooser":{"open":false,"title":"","directory":"/"}
        }),
    )];
    h.frame(&controls, "");
    assert_eq!(h.frame(&controls, "al")[0].value, json!({"to":"al"}));
    controls
}

#[test]
fn recipient_escape_closes_suggestions_and_keeps_typing() {
    let mut h = Keyboard::default();
    let mut controls = recipient(&mut h);
    let focus = h.ctx.memory(|m| m.focused().unwrap());
    let events = h.key(&controls, egui::Key::Escape);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].action, "completion_close");
    assert_eq!(events[0].value, json!({"field":"to"}));
    assert!(h.ctx.memory(|m| m.has_focus(focus)));
    controls[0].initial["fields"][0]["suggestions"] = json!([]);
    assert!(h.frame(&controls, "").is_empty());
    assert_eq!(h.frame(&controls, "ex")[0].value, json!({"to":"alex"}));

    // With the suggestions gone, Escape only commits the field on focus loss.
    let events = h.key(&controls, egui::Key::Escape);
    assert!(events.iter().all(|e| e.action == "commit"), "{events:?}");
    assert!(h.ctx.memory(|m| m.focused().is_none()));
}

#[test]
fn recipient_suggestion_keys_move_and_complete() {
    use egui::Key;
    for key in [Key::Enter, Key::Tab] {
        let mut h = Keyboard::default();
        let controls = recipient(&mut h);
        let focus = h.ctx.memory(|m| m.focused().unwrap());
        for (arrow, delta) in [(Key::ArrowDown, 1), (Key::ArrowUp, -1)] {
            let events = h.key(&controls, arrow);
            assert_eq!(events.len(), 1, "{events:?}");
            assert_eq!(events[0].action, "completion_move");
            assert_eq!(events[0].value, json!({"field":"to","delta":delta}));
        }
        let events = h.key(&controls, key);
        assert_eq!(events[0].action, "complete");
        assert_eq!(events[0].value, json!({"field":"to","index":0}));
        if key == Key::Tab {
            assert!(!h.ctx.memory(|m| m.has_focus(focus)));
        }
    }
}

#[test]
fn large_mirror_stays_out_of_scene_models_and_edits_are_in_process_until_mix_drains() {
    let docs = Documents::default();
    let text = "// Unicode λ long line\n".repeat(400_000);
    let mut server = seed(&docs, "large", "/tmp/large.rs", &text);
    let before = docs.call("state", "large", json!({})).unwrap();
    assert_eq!(before["bytes"], text.len());
    assert!(serde_json::to_vec(&before).unwrap().len() < 4096);
    docs.call("select", "large", json!({"anchor":0,"head":0}))
        .unwrap();
    docs.call(
        "command",
        "large",
        json!({"name":"insert","text":"local λ\n"}),
    )
    .unwrap();
    assert_eq!(
        server.rev(before["buffer"].as_str().unwrap()),
        0,
        "no implicit transport"
    );
    let page = docs
        .call("read", "large", json!({"start":0,"max_bytes":64}))
        .unwrap();
    assert!(page["text"].as_str().unwrap().starts_with("local λ\n"));
    assert!(page["next"].is_number());
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    let mut widgets = viu::widgets::Widgets::default();
    widgets.set_documents(docs.clone());
    let widget = viu::widgets::Widget::new("editor", "editor", "", json!({"document":"large"}))
        .with_properties(json!({"native_document":true}));
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 720.0),
            )),
            ..Default::default()
        },
        |ui| {
            let events = widgets.widget(ui, &widget, &json!({}));
            assert!(
                serde_json::to_vec(&events.iter().map(|e| e.encode()).collect::<Vec<_>>())
                    .unwrap()
                    .len()
                    < 8192
            );
        },
    );
    assert!(output.shapes.len() < 2000, "only visible rows are painted");
    output.drop_without_applying_deltas();
    settle(&docs, "large", &mut server);
    assert!(
        server
            .text(before["buffer"].as_str().unwrap())
            .starts_with("local λ\n")
    );
    docs.call("command", "large", json!({"name":"undo"}))
        .unwrap();
    settle(&docs, "large", &mut server);
    assert_eq!(server.text(before["buffer"].as_str().unwrap()), text);
}

#[test]
fn epoch_reattach_preserves_a_differing_local_draft_until_keep_or_take() {
    for keep in [false, true] {
        let docs = Documents::default();
        let old = seed(&docs, "draft", "/tmp/recovery.rs", "old\n");
        docs.call("select", "draft", json!({"anchor":0,"head":0}))
            .unwrap();
        docs.call(
            "command",
            "draft",
            json!({"name":"insert","text":"mine λ\n"}),
        )
        .unwrap();
        // No reply or event for this edit: the process died with a local draft.
        assert_eq!(
            old.text(
                docs.call("state", "draft", json!({})).unwrap()["buffer"]
                    .as_str()
                    .unwrap()
            ),
            "old\n"
        );
        docs.call("epoch", "draft", json!({})).unwrap();
        let detached = docs.call("state", "draft", json!({})).unwrap();
        assert_eq!(detached["reattach_needed"], true);
        assert_eq!(
            docs.call("read", "draft", json!({})).unwrap()["text"],
            "mine λ\nold\n"
        );
        let mut server = editor_model::fake::FakeEditd::new("87654321");
        server.create(Some("/tmp/recovery.rs"), "theirs\n");
        let open = server.handle("ced", "edit.open", &json!({"path":"/tmp/recovery.rs"}));
        docs.call("reattach", "draft", open.body).unwrap();
        settle(&docs, "draft", &mut server);
        assert_eq!(
            docs.call("state", "draft", json!({})).unwrap()["detached_copy"],
            true
        );
        assert_eq!(
            docs.call("read", "draft", json!({})).unwrap()["text"],
            "theirs\n"
        );
        docs.call(
            if keep { "keep-mine" } else { "take-theirs" },
            "draft",
            json!({}),
        )
        .unwrap();
        settle(&docs, "draft", &mut server);
        assert_eq!(
            docs.call("read", "draft", json!({})).unwrap()["text"],
            if keep { "mine λ\nold\n" } else { "theirs\n" }
        );
        assert_eq!(
            docs.call("state", "draft", json!({})).unwrap()["detached_copy"],
            false
        );
        docs.call(
            "restore-view",
            "draft",
            json!({"caret":999999,"first_line":999999}),
        )
        .unwrap();
        let restored = docs.call("state", "draft", json!({})).unwrap();
        assert_eq!(restored["selection"]["head"]["offset"], restored["bytes"]);
        assert_eq!(restored["first_line"], restored["lines"]);
    }
}

#[test]
fn reopening_retains_saved_revision_and_recovered_metadata() {
    let docs = Documents::default();
    let mut server = seed(&docs, "first", "/tmp/dirty.rs", "on disk");
    docs.call(
        "command",
        "first",
        json!({"name":"insert","text":"unsaved "}),
    )
    .unwrap();
    settle(&docs, "first", &mut server);
    let open = server.handle("ced", "edit.open", &json!({"path":"/tmp/dirty.rs"}));
    docs.call("open", "second", open.body).unwrap();
    let list = server.handle("ced", "edit.list", &json!({}));
    docs.call("saved", "second", list.body).unwrap();
    settle(&docs, "second", &mut server);
    let reopened = docs.call("state", "second", json!({})).unwrap();
    assert_eq!(reopened["dirty"], true);
    assert_eq!(reopened["saved_rev"], 0);
    assert_eq!(
        docs.call("read", "second", json!({})).unwrap()["text"],
        "unsaved on disk"
    );
}

struct Preview {
    ctx: egui::Context,
    widgets: Widgets,
    docs: Documents,
    server: editor_model::fake::FakeEditd,
    widget: Widget,
    time: f64,
    width: f32,
}

impl Preview {
    fn new(text: &str, mode: &str) -> Self {
        let ctx = egui::Context::default();
        viu::appearance::install(&ctx);
        let docs = Documents::default();
        let server = seed(&docs, "md", "/tmp/preview.md", text);
        docs.call("preview", "md", json!({})).unwrap();
        let mut widgets = Widgets::default();
        widgets.set_documents(docs.clone());
        Self {
            ctx,
            widgets,
            docs,
            server,
            widget: Widget::new("preview", "markdown", "", json!({"document":"md"}))
                .with_properties(json!({"native_document":true,"preview_mode":mode})),
            time: 0.0,
            width: 440.0,
        }
    }

    fn select(&self, line: usize, col: usize) {
        let point = json!({"line":line,"col":col});
        self.docs
            .call("select", "md", json!({"anchor":point,"head":point}))
            .unwrap();
    }

    /// Turn the wheel well away from the caret's block, and let it settle.
    fn scroll_up(&mut self) -> Vec<(String, f32)> {
        self.draw(vec![
            egui::Event::PointerMoved(egui::pos2(100.0, 100.0)),
            egui::Event::MouseWheel {
                source: egui::MouseWheelSource::Wheel,
                phase: egui::TouchPhase::Move,
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 600.0),
                modifiers: Default::default(),
            },
        ]);
        for _ in 0..60 {
            self.draw(vec![]);
        }
        self.draw(vec![])
    }

    /// Someone else inserts `text`; the new parse is still on its way.
    fn other_inserts_unparsed(&mut self, at: usize, text: &str) {
        let state = self.docs.call("state", "md", json!({})).unwrap();
        let reply = self.server.handle(
            "local:agent",
            "edit.insert",
            &json!({"buffer":state["buffer"],"at":at,"text":text,"origin":"agent:other"}),
        );
        assert_eq!(reply.rc, 0);
        for event in self.server.take_events() {
            self.docs
                .call("event", "md", serde_json::to_value(event).unwrap())
                .unwrap();
        }
    }

    /// Someone else inserts `text`, and the new parse arrives.
    fn other_inserts(&mut self, at: usize, text: &str) -> Vec<(String, f32)> {
        self.other_inserts_unparsed(at, text);
        self.parsed()
    }

    fn parsed(&mut self) -> Vec<(String, f32)> {
        self.docs.call("preview", "md", json!({})).unwrap();
        self.draw(vec![]);
        self.draw(vec![])
    }

    fn draw(&mut self, events: Vec<egui::Event>) -> Vec<(String, f32)> {
        self.time += 1.0 / 60.0;
        let output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(self.width, 190.0),
                )),
                time: Some(self.time),
                events,
                ..Default::default()
            },
            |ui| {
                assert!(self.widgets.widget(ui, &self.widget, &json!({})).is_empty());
            },
        );
        let visible = output
            .shapes
            .iter()
            .filter_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else {
                    return None;
                };
                let centre = text.galley.rect.translate(text.pos.to_vec2()).center();
                shape
                    .clip_rect
                    .contains(centre)
                    .then(|| (text.galley.text().to_owned(), text.pos.y))
            })
            .collect();
        output.drop_without_applying_deltas();
        visible
    }
}

fn preview_source() -> String {
    let items: String = (1..=100).map(|n| format!("> - Item {n}\n")).collect();
    format!("# Start\n\n{items}")
}

#[test]
fn split_markdown_preview_follows_only_a_new_local_block_or_parse() {
    let source = preview_source();
    let mut h = Preview::new(&source, "split");
    h.draw(vec![]);
    let top = h.draw(vec![]);
    assert!(top.iter().any(|(text, _)| text == "Start"));
    h.select(4, 6);
    assert_eq!(h.draw(vec![]), top, "a different visible block");

    h.select(80, 6);
    h.draw(vec![]);
    let selected = h.draw(vec![]);
    assert!(selected.iter().any(|(text, _)| text == "Item 78"));
    assert!(!selected.iter().any(|(text, _)| text == "Item 1"));
    let y =
        |seen: &[(String, f32)], item: &str| seen.iter().find(|(text, _)| text == item).unwrap().1;
    // The window is 190 high: a line and its room below, then the same above.
    assert!(y(&selected, "Item 78") < 158.0, "clear of the bottom edge");
    h.select(40, 6);
    h.draw(vec![]);
    assert!(
        y(&h.draw(vec![]), "Item 38") > 16.0,
        "clear of the top edge"
    );
    h.select(80, 6);
    h.draw(vec![]);
    assert_eq!(h.draw(vec![]), selected);
    h.select(80, 8);
    assert_eq!(
        h.draw(vec![]),
        selected,
        "movement within the visible block"
    );

    let manual = h.scroll_up();
    assert_ne!(manual, selected);
    assert!(!manual.iter().any(|(text, _)| text == "Item 78"));
    h.select(80, 9);
    assert_eq!(h.draw(vec![]), manual, "same block after hand scrolling");
    h.width += 100.0;
    h.widget.properties["content_mode"] = json!("light");
    assert_eq!(h.draw(vec![]), manual, "resize and theme change");

    let state = h.docs.call("state", "md", json!({})).unwrap();
    let remote = source.find("Item 99").unwrap();
    h.docs
        .call(
            "event",
            "md",
            json!({"event":"cursor","buffer":state["buffer"],"epoch":state["epoch"],
                "rev":state["rev"],"event_seq":1,"origin":"human:other",
                "selections":[{"anchor":remote,"head":remote}]}),
        )
        .unwrap();
    assert_eq!(h.draw(vec![]), manual, "remote caret");

    h.docs
        .call(
            "command",
            "md",
            json!({"name":"insert","text":"\n>\n> Updated paragraph"}),
        )
        .unwrap();
    assert_eq!(h.draw(vec![]), manual, "the current parse is still pending");
    h.docs.call("preview", "md", json!({})).unwrap();
    h.draw(vec![]);
    assert!(
        h.draw(vec![])
            .iter()
            .any(|(text, _)| text.starts_with("Updated paragraph"))
    );
}

#[test]
fn readme_html_preview_follows_the_caret() {
    let items: String = (1..=100).map(|n| format!("<p>Item {n}</p>\n\n")).collect();
    let mut h = Preview::new(&format!("<h1>Start</h1>\n\n{items}"), "split");
    h.widget.properties["readme_html"] = json!(true);
    h.docs
        .call("preview", "md", json!({"readme_html":true}))
        .unwrap();
    h.draw(vec![]);
    assert!(h.draw(vec![]).iter().any(|(text, _)| text == "Start"));
    h.select(157, 5);
    h.draw(vec![]);
    let selected = h.draw(vec![]);
    assert!(selected.iter().any(|(text, _)| text == "Item 78"));
    assert!(!selected.iter().any(|(text, _)| text == "Start"));
}

#[test]
fn an_edit_by_someone_else_leaves_the_preview_where_the_reader_put_it() {
    let shows = |seen: &[(String, f32)], item: &str| seen.iter().any(|(text, _)| text == item);
    let source = preview_source();
    let mut h = Preview::new(&source, "split");
    h.select(80, 6);
    h.draw(vec![]);
    assert!(shows(&h.draw(vec![]), "Item 78"));
    let manual = h.scroll_up();
    assert!(!shows(&manual, "Item 78"));
    assert_eq!(
        h.other_inserts(source.len(), "\nEnd\n"),
        manual,
        "after the caret"
    );
    // Before the caret, so its byte and its block's number both change.
    let seen = h.other_inserts(0, "New\n\n");
    assert!(!shows(&seen, "Item 78"));
    h.select(82, 8);
    h.draw(vec![]);
    assert!(!shows(&h.draw(vec![]), "Item 78"), "the same block");
    h.select(83, 6);
    h.draw(vec![]);
    assert!(shows(&h.draw(vec![]), "Item 79"), "their own move");
    // Their own typing brings it back, also when someone else edits before the parse.
    assert!(!shows(&h.scroll_up(), "Item 79"));
    h.docs
        .call("command", "md", json!({"name":"insert","text":"x"}))
        .unwrap();
    let seen = h.other_inserts(0, "Newer\n\n");
    assert!(seen.iter().any(|(text, _)| text.contains("79")), "{seen:?}");
}

#[test]
fn a_caret_move_inside_its_block_before_the_parse_leaves_the_preview() {
    let shows = |seen: &[(String, f32)], item: &str| seen.iter().any(|(text, _)| text == item);
    let mut h = Preview::new(&preview_source(), "split");
    h.select(80, 6);
    h.draw(vec![]);
    assert!(shows(&h.draw(vec![]), "Item 78"));
    assert!(!shows(&h.scroll_up(), "Item 78"));
    // Someone else's edit, then the reader's own small move, then the parse.
    h.other_inserts_unparsed(0, "New\n\n");
    h.draw(vec![]);
    h.select(82, 8);
    h.draw(vec![]);
    assert!(!shows(&h.parsed(), "Item 78"), "the edit came first");
    // The other way round, with nothing drawn in between.
    h.select(82, 6);
    h.other_inserts_unparsed(0, "Newer\n\n");
    assert!(!shows(&h.parsed(), "Item 78"), "the move came first");
    // A move to another block in that gap still counts.
    h.other_inserts_unparsed(0, "Newest\n\n");
    h.select(87, 6);
    h.draw(vec![]);
    assert!(shows(&h.parsed(), "Item 79"), "another block");
}

#[test]
fn markdown_without_a_source_pane_keeps_its_initial_offset() {
    for mode in ["preview", ""] {
        let mut h = Preview::new(&preview_source(), mode);
        h.draw(vec![]);
        let top = h.draw(vec![]);
        assert!(top.iter().any(|(text, _)| text == "Start"));
        h.select(80, 6);
        h.draw(vec![]);
        assert_eq!(h.draw(vec![]), top);
    }
}

#[test]
fn regex_replacement_is_one_server_transaction_and_diagnostics_invalidate_covered_lines() {
    let docs = Documents::default();
    let mut server = seed(&docs, "tools", "/tmp/tools.rs", "one 12\ntwo 34\n");
    let found = docs
        .call(
            "find",
            "tools",
            json!({"pattern":"([0-9]+)","regex":true,"case":true,"kind":"next"}),
        )
        .unwrap();
    assert_eq!(found["matches"], 2);
    assert_eq!(
        docs.call("selected", "tools", json!({})).unwrap()["text"],
        "12"
    );
    let request = json!({"source":"test","diagnostics":[{"line":1,"severity":"warning","code":"TEST","message":"first"},{"line":2,"col":1,"severity":"error","code":"TEST2","message":"second"}]});
    assert_eq!(
        docs.call("diagnostics", "tools", request).unwrap()["shown"],
        2
    );
    docs.call("select", "tools", json!({"anchor":0,"head":0}))
        .unwrap();
    docs.call(
        "command",
        "tools",
        json!({"name":"insert","text":"changed "}),
    )
    .unwrap();
    let problems = docs.call("problems", "tools", json!({})).unwrap();
    assert_eq!(problems.as_array().unwrap().len(), 1);
    assert_eq!(problems[0]["message"], "second");
    settle(&docs, "tools", &mut server);
    let found=docs.call("find","tools",json!({"pattern":"([0-9]+)","regex":true,"kind":"replace-all","replacement":"<$1>","expand":true,"caller":"local:tester"})).unwrap();
    assert_eq!(found["replaced"], 2);
    assert!(found["op_id"].is_string());
    settle(&docs, "tools", &mut server);
    assert_eq!(
        docs.call("read", "tools", json!({})).unwrap()["text"],
        "changed one <12>\ntwo <34>\n"
    );
    docs.call(
        "command",
        "tools",
        json!({"name":"undo","caller":"local:tester"}),
    )
    .unwrap();
    settle(&docs, "tools", &mut server);
    assert_eq!(
        docs.call("read", "tools", json!({})).unwrap()["text"],
        "changed one 12\ntwo 34\n"
    );
    let stale=docs.call("diagnostics","tools",json!({"source":"test","digest":"0000000000000000000000000000000000000000000000000000000000000000","diagnostics":[{"line":1,"severity":"warning","code":"TEST","message":"stale"}]})).unwrap();
    assert_eq!(stale["stale"], true);
    assert_eq!(stale["shown"], 0);
    assert!(
        docs.call(
            "diagnostics",
            "tools",
            json!({"source":"lint","diagnostics":[]})
        )
        .is_err()
    );
    assert!(
        docs.call("find", "tools", json!({"pattern":"(","regex":true}))
            .unwrap_err()
            .contains("bad_regex")
    );
}
