// SPDX-License-Identifier: MIT OR Apache-2.0
use egui::{Context, Event, FullOutput, ImeEvent, Modifiers, RawInput, Rect, pos2, vec2};
use serde_json::{Value, json};
use viu::view::SceneView;
use viu::widgets::{Intent, Widget, Widgets};

const CTRL: Modifiers = Modifiers::CTRL.plus(Modifiers::COMMAND);

fn key(name: &str, modifiers: Modifiers, pressed: bool) -> Event {
    Event::Key {
        key: toolkit::drive::key_name(name).unwrap(),
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    }
}

fn tap(name: &str, modifiers: Modifiers) -> Vec<Event> {
    vec![key(name, modifiers, true), key(name, modifiers, false)]
}

fn input(mut events: Vec<Event>, frame: u32) -> RawInput {
    let modifiers = events
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Key { modifiers, .. } => Some(*modifiers),
            _ => None,
        })
        .unwrap_or_default();
    events.insert(0, Event::ModifiersChanged(modifiers));
    RawInput {
        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 500.0))),
        time: Some(f64::from(frame) / 60.0),
        events,
        ..Default::default()
    }
}

struct Editor {
    ctx: Context,
    widgets: Widgets,
    widget: Widget,
    owner: String,
    frame: u32,
}

impl Editor {
    fn new(owner: &str, properties: Value, caret: usize) -> Self {
        let mut editor = Self {
            ctx: Context::default(),
            widgets: Widgets::default(),
            widget: Widget::new("draft", "editor", "", json!("")).with_properties(properties),
            owner: owner.into(),
            frame: 0,
        };
        editor
            .widgets
            .request_focus("draft", Some([caret, caret]))
            .unwrap();
        editor.tick(vec![]);
        editor
    }

    fn show(&mut self, events: Vec<Event>) -> (Vec<Intent>, FullOutput) {
        self.frame += 1;
        let model = json!({"values":{"draft":self.owner}});
        let mut intents = Vec::new();
        let output = self.ctx.run_ui(input(events, self.frame), |ui| {
            self.widgets.begin_frame();
            intents.extend(self.widgets.widget(ui, &self.widget, &model));
            self.widgets.finish_frame().unwrap();
        });
        (intents, output)
    }

    fn tick(&mut self, events: Vec<Event>) -> Vec<Intent> {
        let (intents, output) = self.show(events);
        output.drop_without_applying_deltas();
        intents
    }

    fn caret(&self) -> usize {
        let id = self
            .ctx
            .memory(|memory| memory.focused())
            .expect("editor retained focus");
        egui::TextEdit::load_state(&self.ctx, id)
            .unwrap()
            .cursor
            .char_range()
            .unwrap()
            .primary
            .index
            .into()
    }
}

fn values(intents: &[Intent], action: &str) -> Vec<Value> {
    intents
        .iter()
        .filter(|intent| intent.action == action)
        .map(|intent| intent.value.clone())
        .collect()
}

fn shift_submit() -> Value {
    json!({"rows":2,"plain":true,"submit_chord":"Shift+Enter"})
}

fn tracked_submit() -> Value {
    json!({"rows":2,"plain":true,"submit_chord":"Shift+Enter","submit_replies":[],"context":"first chat"})
}

impl Editor {
    fn submit(&mut self, expected: &str) -> Value {
        let intents = self.tick(tap("Enter", Modifiers::SHIFT));
        let values = values(&intents, "submit");
        assert_eq!(values.len(), 1);
        assert_eq!(values[0]["text"], expected);
        assert!(values[0]["submit_id"].is_string());
        values[0]["submit_id"].clone()
    }

    fn reply(&mut self, submit_id: Value, accepted: bool) {
        self.widget.properties["submit_replies"]
            .as_array_mut()
            .unwrap()
            .push(json!({"submit_id":submit_id,"accepted":accepted}));
    }

    fn refuse(&mut self, submit_id: Value) {
        self.reply(submit_id, false);
    }

    /// An empty box paints no text of its own, so look for any draft instead.
    fn expect_draft_or_empty(&mut self, expected: &str) -> Vec<Intent> {
        if !expected.is_empty() {
            return self.expect_draft(expected);
        }
        let (intents, output) = self.show(vec![]);
        let drafts: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if !t.galley.job.text.is_empty() => {
                    Some(t.galley.job.text.clone())
                }
                _ => None,
            })
            .collect();
        output.drop_without_applying_deltas();
        assert!(drafts.is_empty(), "expected an empty box, got {drafts:?}");
        intents
    }

    fn expect_draft(&mut self, expected: &str) -> Vec<Intent> {
        let (intents, output) = self.show(vec![]);
        assert!(
            output
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == expected)),
            "expected draft {expected:?}"
        );
        output.drop_without_applying_deltas();
        intents
    }
}

fn two_submits() -> (Editor, Value, Value) {
    let mut editor = Editor::new("one", tracked_submit(), 3);
    let first = editor.submit("one");
    assert_eq!(
        values(&editor.tick(vec![Event::Text("two".into())]), "set"),
        [json!("two")]
    );
    let second = editor.submit("two");
    assert_ne!(first, second);
    (editor, first, second)
}

fn accepted_then_refused(same_frame: bool) {
    let (mut editor, first, second) = two_submits();
    editor.owner.clear();
    editor.reply(first, true);
    if !same_frame {
        assert!(editor.tick(vec![]).is_empty());
    }
    editor.owner = "two".into();
    editor.refuse(second);
    editor.expect_draft("two");
    assert_eq!(editor.caret(), 3);
    assert_eq!(values(&editor.tick(tap("Z", CTRL)), "set"), [json!("")]);
}

fn refused_then_accepted(same_frame: bool) {
    let (mut editor, first, second) = two_submits();
    editor.refuse(first);
    if !same_frame {
        editor.owner = "two".into();
        assert_eq!(values(&editor.expect_draft("one"), "set"), [json!("one")]);
    }
    editor.owner.clear();
    editor.reply(second, true);
    editor.expect_draft("one");
    assert_eq!(editor.caret(), 3);
    assert_eq!(
        values(&editor.tick(vec![Event::Text("!".into())]), "set"),
        [json!("one!")]
    );
}

#[test]
fn editor_accepts_first_and_refuses_second_across_frames() {
    accepted_then_refused(false);
}

#[test]
fn editor_accepts_first_and_refuses_second_in_one_frame() {
    accepted_then_refused(true);
}

#[test]
fn editor_refuses_first_and_accepts_second_across_frames() {
    refused_then_accepted(false);
}

#[test]
fn editor_refuses_first_and_accepts_second_in_one_frame() {
    refused_then_accepted(true);
}

#[test]
fn editor_ignores_echoes_from_before_a_submit_until_every_reply() {
    for (accept_first, accept_second, after_first, expected) in [
        (true, true, "", ""),
        (true, false, "", "two"),
        (false, true, "one", "one"),
        (false, false, "one", "one\ntwo"),
    ] {
        let mut editor = Editor::new("one", tracked_submit(), 3);
        let first = editor.submit("one");
        for key in ["t", "w", "o"] {
            editor.tick(vec![Event::Text(key.into())]);
        }
        let second = editor.submit("two");
        // The owner is behind: it answers the first submit, then takes each key.
        editor.owner = if accept_first { "" } else { "one" }.into();
        editor.reply(first, accept_first);
        let mut on_the_way = values(&editor.tick(vec![]), "set");
        for echo in ["t", "tw", "two"] {
            editor.owner = echo.into();
            on_the_way.extend(values(&editor.expect_draft_or_empty(after_first), "set"));
        }
        editor.owner = if accept_second { "" } else { "two" }.into();
        editor.reply(second, accept_second);
        on_the_way.extend(values(&editor.expect_draft_or_empty(expected), "set"));
        assert_eq!(editor.caret(), expected.chars().count());
        for text in on_the_way {
            editor.owner = text.as_str().unwrap().into();
            assert!(editor.expect_draft_or_empty(expected).is_empty());
        }
        assert_eq!(editor.owner, expected);
    }
}

#[test]
fn editor_puts_a_refused_line_before_an_edited_earlier_one() {
    let (mut editor, first, second) = two_submits();
    editor.refuse(first);
    editor.expect_draft("one");
    editor.tick(tap("Backspace", Modifiers::NONE));
    editor.owner = "two".into();
    editor.refuse(second);
    assert_eq!(
        values(&editor.expect_draft("two\non"), "set"),
        [json!("two\non")]
    );
}

#[test]
fn editor_keeps_text_added_to_a_refused_line_with_that_line() {
    let (mut editor, first, second) = two_submits();
    editor.refuse(first);
    editor.expect_draft("one");
    editor.tick(vec![Event::Text("!".into())]);
    editor.owner = "two".into();
    editor.refuse(second);
    assert_eq!(
        values(&editor.expect_draft("one!\ntwo"), "set"),
        [json!("one!\ntwo")]
    );
}

#[test]
fn editor_keeps_the_order_when_only_the_text_after_a_refused_line_changes() {
    let (mut editor, first, second) = two_submits();
    editor.tick(vec![Event::Text("x".into())]);
    editor.refuse(first);
    editor.expect_draft("onex");
    editor.tick(tap("Backspace", Modifiers::NONE));
    editor.owner = "two".into();
    editor.refuse(second);
    assert_eq!(
        values(&editor.expect_draft("one\ntwo"), "set"),
        [json!("one\ntwo")]
    );
}

#[test]
fn editor_shows_a_line_returned_with_its_reply_after_later_edits() {
    for (deleted, returned) in [(false, "one\nx"), (true, "one")] {
        let mut editor = Editor::new("one", tracked_submit(), 3);
        let line = editor.submit("one");
        editor.tick(vec![Event::Text("x".into())]);
        if deleted {
            editor.tick(tap("Backspace", Modifiers::NONE));
        }
        // The owner accepted the line and put it back before the editor drew.
        editor.owner = returned.into();
        editor.reply(line, true);
        assert!(editor.expect_draft(returned).is_empty());
        assert!(editor.expect_draft(returned).is_empty());
    }
}

#[test]
fn editor_keeps_a_returned_line_behind_an_older_refused_one() {
    for (typed, owner, shown) in [
        ("", "two", "one\ntwo"),
        ("three", "two\nthree", "one\ntwo\nthree"),
        ("three", "two", "one\ntwo\nthree"),
    ] {
        let (mut editor, first, second) = two_submits();
        if !typed.is_empty() {
            editor.tick(vec![Event::Text(typed.into())]);
        }
        editor.owner = owner.into();
        editor.refuse(first);
        editor.reply(second, true);
        assert_eq!(values(&editor.expect_draft(shown), "set"), [json!(shown)]);
        assert!(editor.expect_draft(shown).is_empty());
    }
}

#[test]
fn editor_keeps_a_refused_line_that_was_typed_again() {
    let (mut editor, first, second) = two_submits();
    for key in ["t", "w", "o"] {
        editor.tick(vec![Event::Text(key.into())]);
    }
    editor.owner = "two".into();
    editor.refuse(first);
    editor.refuse(second);
    assert_eq!(
        values(&editor.expect_draft("one\ntwotwo"), "set"),
        [json!("one\ntwotwo")]
    );
    for echo in ["t", "tw", "two", "one\ntwotwo"] {
        editor.owner = echo.into();
        assert!(editor.expect_draft("one\ntwotwo").is_empty());
    }
}

#[test]
fn editor_keeps_a_returned_line_in_front_of_a_refused_one() {
    // The owner's draft is the refused text or a later edit, here also an empty one.
    for (typed, deleted, owner, shown) in [
        ("", false, "one\ntwo", "one\ntwo"),
        ("three", false, "one\ntwo", "one\ntwothree"),
        ("three", false, "one\nthree", "one\ntwothree"),
        ("x", true, "one\nx", "one\ntwo"),
        ("x", true, "one", "one\ntwo"),
    ] {
        let (mut editor, first, second) = two_submits();
        if !typed.is_empty() {
            editor.tick(vec![Event::Text(typed.into())]);
        }
        if deleted {
            editor.tick(tap("Backspace", Modifiers::NONE));
        }
        let sent = if typed.is_empty() {
            vec![]
        } else {
            vec![json!(shown)]
        };
        editor.owner = owner.into();
        editor.reply(first, true);
        editor.refuse(second);
        assert_eq!(values(&editor.expect_draft(shown), "set"), sent);
        assert!(editor.expect_draft(shown).is_empty());
    }
}

#[test]
fn editor_restores_coalesced_refusals_before_the_current_draft() {
    let (mut editor, first, second) = two_submits();
    editor.tick(vec![Event::Text("three".into())]);
    editor.owner = "three".into();
    editor.refuse(second);
    editor.refuse(first);
    assert_eq!(
        values(&editor.expect_draft("one\ntwothree"), "set"),
        [json!("one\ntwothree")]
    );
    assert!(editor.expect_draft("one\ntwothree").is_empty());
}

#[test]
fn editor_restores_separate_refusals_in_the_order_of_the_submits() {
    for second_first in [false, true] {
        let (mut editor, first, second) = two_submits();
        editor.tick(vec![Event::Text("three".into())]);
        editor.owner = "three".into();
        editor.tick(vec![]);
        let (one, other, shown) = if second_first {
            (second, first, "twothree")
        } else {
            (first, second, "onethree")
        };
        editor.refuse(one);
        editor.expect_draft(shown);
        editor.refuse(other);
        assert_eq!(
            values(&editor.expect_draft("one\ntwothree"), "set"),
            [json!("one\ntwothree")]
        );
        assert_eq!(editor.caret(), 12);
    }
}

#[test]
fn editor_shows_a_line_that_is_returned_together_with_its_reply() {
    for echoed in [true, false] {
        let mut editor = Editor::new("", tracked_submit(), 0);
        editor.tick(vec![Event::Text("line".into())]);
        if echoed {
            editor.owner = "line".into();
            editor.tick(vec![]);
        }
        let line = editor.submit("line");
        assert!(editor.tick(vec![]).is_empty());
        editor.owner = "line".into();
        editor.reply(line, true);
        assert!(editor.expect_draft("line").is_empty());
    }
}

#[test]
fn editor_shows_a_returned_line_after_a_refusal_folded_with_a_clear() {
    let (mut editor, first, second) = two_submits();
    editor.refuse(first);
    editor.reply(second, true);
    editor.owner.clear();
    editor.expect_draft("one");
    editor.owner = "one".into();
    editor.tick(vec![]);
    // The owner accepted the second line, and now puts it back.
    editor.owner = "two".into();
    editor.expect_draft("two");
}

#[test]
fn editor_shows_a_returned_line_after_a_refused_empty_submit() {
    for reply_seen in [false, true] {
        let mut editor = Editor::new("one", tracked_submit(), 3);
        let line = editor.submit("one");
        if reply_seen {
            editor.owner.clear();
            editor.reply(line.clone(), true);
            editor.tick(vec![]);
        }
        let empty = editor.submit("");
        if !reply_seen {
            editor.reply(line, true);
        }
        // The owner puts the line back in the update that refuses the empty one.
        editor.owner = "one".into();
        editor.refuse(empty);
        assert!(editor.expect_draft("one").is_empty());
        assert!(editor.expect_draft("one").is_empty());
    }
}

#[test]
fn editor_does_not_restore_a_sent_line_when_the_owner_resets() {
    let mut editor = Editor::new("first", tracked_submit(), 5);
    let first = editor.submit("first");
    editor.refuse(first);
    editor.expect_draft("first");
    editor.submit("first");
    editor.owner.clear();
    editor.widget.properties["submit_replies"] = json!([]);
    assert!(editor.tick(vec![]).is_empty());
    editor.refuse(json!("unknown-submit"));
    assert!(editor.tick(vec![]).is_empty());
    assert_eq!(
        values(&editor.tick(vec![Event::Text("next".into())]), "set"),
        [json!("next")]
    );
}

#[test]
fn editor_shows_a_line_the_owner_returns_after_accepting_it() {
    let mut editor = Editor::new("sent", tracked_submit(), 4);
    let sent = editor.submit("sent");
    editor.owner.clear();
    editor.reply(sent, true);
    assert!(editor.tick(vec![]).is_empty());
    editor.tick(vec![Event::Text("line".into())]);
    editor.owner = "line".into();
    let line = editor.submit("line");
    editor.owner.clear();
    editor.reply(line, true);
    assert!(editor.tick(vec![]).is_empty());
    // The server refused the send, so the owner puts the line back.
    editor.owner = "line".into();
    assert!(editor.expect_draft("line").is_empty());
    let set = values(&editor.tick(vec![Event::Text("!".into())]), "set");
    assert_eq!(set.len(), 1);
    assert!(set[0].as_str().unwrap().contains("line"));
}

#[test]
fn editor_drops_all_submits_when_context_changes_with_a_refusal() {
    let (mut editor, first, second) = two_submits();
    editor.owner = "other".into();
    editor.widget.properties["context"] = json!("another chat");
    editor.refuse(first);
    assert!(editor.expect_draft("other").is_empty());
    assert!(editor.expect_draft("other").is_empty());
    editor.refuse(second);
    assert!(editor.expect_draft("other").is_empty());
}

#[test]
fn editor_distinguishes_an_empty_draft_echo_from_a_submit_reply() {
    let mut editor = Editor::new("first", tracked_submit(), 5);
    let first = editor.submit("first");
    editor.tick(vec![Event::Text("x".into())]);
    assert_eq!(
        values(&editor.tick(tap("Backspace", Modifiers::NONE)), "set"),
        [json!("")]
    );
    editor.owner.clear();
    assert!(editor.tick(vec![]).is_empty());
    editor.refuse(first);
    assert_eq!(
        values(&editor.expect_draft("first"), "set"),
        [json!("first")]
    );
}

#[test]
fn editor_shift_enter_submits_unchanged_text_once_with_focus() {
    for name in ["Enter", "NumpadEnter"] {
        let mut editor = Editor::new("one\n\ntwo", shift_submit(), 8);
        let first = editor.tick(vec![key(name, Modifiers::SHIFT, true)]);
        assert_eq!(values(&first, "submit"), [json!("one\n\ntwo")]);
        assert!(values(&first, "set").is_empty());
        assert_eq!(editor.caret(), 0);
        for _ in 0..8 {
            assert!(
                editor
                    .tick(vec![key(name, Modifiers::SHIFT, true)])
                    .is_empty()
            );
        }
        editor.tick(vec![key(name, Modifiers::SHIFT, false)]);
        assert_eq!(
            values(&editor.tick(vec![Event::Text("next".into())]), "set"),
            [json!("next")]
        );
        assert_eq!(
            values(&editor.tick(tap(name, Modifiers::SHIFT)), "submit"),
            [json!("next")]
        );
    }
}

#[test]
fn editor_enter_inserts_at_the_caret_and_ctrl_enter_keeps_its_contract() {
    for name in ["Enter", "NumpadEnter"] {
        for properties in [shift_submit(), json!({"rows":2})] {
            let mut editor = Editor::new("abcd", properties, 2);
            let intents = editor.tick(tap(name, Modifiers::NONE));
            assert_eq!(values(&intents, "set"), [json!("ab\ncd")]);
            assert!(values(&intents, "submit").is_empty());
            assert_eq!(editor.caret(), 3);
            assert!(editor.tick(tap(name, CTRL)).is_empty());
        }
    }
    let mut editor = Editor::new("abcd", json!({"rows":2}), 2);
    let mut intents = editor.tick(vec![key("Enter", Modifiers::SHIFT, true)]);
    intents.extend(editor.tick(vec![key("Enter", Modifiers::SHIFT, true)]));
    assert_eq!(
        values(&intents, "set"),
        [json!("ab\ncd"), json!("ab\n\ncd")]
    );
    assert!(values(&intents, "submit").is_empty());

    let mut editor = Editor::new("abcd", json!({"rows":2,"submit_chord":"Ctrl+Enter"}), 2);
    let intents = editor.tick(tap("Enter", CTRL));
    assert_eq!(values(&intents, "submit"), [json!("abcd")]);
    assert_eq!(editor.caret(), 2);
    assert!(values(&intents, "set").is_empty());
}

#[test]
fn editor_composition_owns_enter_and_shift_enter() {
    for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
        for commit_first in [false, true] {
            let mut editor = Editor::new("", shift_submit(), 0);
            editor.tick(vec![Event::Ime(ImeEvent::Preedit {
                text: "ni".into(),
                active_range_chars: None,
            })]);
            let mut events = tap("Enter", modifiers);
            let index = if commit_first { 0 } else { events.len() };
            events.insert(index, Event::Ime(ImeEvent::Commit("你".into())));
            let intents = editor.tick(events);
            assert!(values(&intents, "submit").is_empty());
            assert_eq!(values(&intents, "set"), [json!("你")]);
            assert_eq!(
                values(&editor.tick(tap("Enter", Modifiers::SHIFT)), "submit"),
                [json!("你")]
            );
        }
    }
    let mut editor = Editor::new("", json!({"rows":2}), 0);
    editor.tick(vec![Event::Ime(ImeEvent::Preedit {
        text: "ni".into(),
        active_range_chars: None,
    })]);
    let intents = editor.tick(vec![
        Event::Ime(ImeEvent::Commit("你".into())),
        key("Enter", Modifiers::NONE, true),
    ]);
    assert!(values(&intents, "submit").is_empty());
    assert_eq!(values(&intents, "set"), [json!("你\n")]);
}

#[test]
fn editor_retains_the_next_draft_across_a_delayed_clear() {
    for delay in [1, 5, 30] {
        for echo_before_clear in [false, true] {
            let mut editor = Editor::new("", shift_submit(), 0);
            let edit = editor.tick(vec![Event::Text("abc".into())]);
            assert_eq!(values(&edit, "set"), [json!("abc")]);
            editor.owner = "abc".into();
            let mut events = tap("Enter", Modifiers::SHIFT);
            events.push(Event::Text("d".into()));
            let mut intents = editor.tick(events);
            for frame in 1..=delay + 5 {
                if frame == delay {
                    editor.owner.clear();
                }
                let events = match frame {
                    1 => vec![Event::Text("e".into())],
                    2 => vec![Event::Text("f".into())],
                    _ => vec![],
                };
                let edits = editor.tick(events);
                if (frame >= delay || echo_before_clear)
                    && let Some(text) = values(&edits, "set").last()
                {
                    editor.owner = text.as_str().unwrap().into();
                }
                intents.extend(edits);
            }
            assert_eq!(values(&intents, "submit"), [json!("abc")]);
            assert_eq!(editor.owner, "def");
            let (_, output) = editor.show(vec![]);
            assert!(
                output.shapes.iter().any(
                    |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == "def")
                )
            );
            output.drop_without_applying_deltas();
            assert_eq!(editor.caret(), 3);
            assert_eq!(
                values(&editor.tick(vec![Event::Text("!".into())]), "set"),
                [json!("def!")]
            );
        }
    }
}

#[test]
fn editor_restores_an_immediately_refused_submit() {
    let mut editor = Editor::new("café", tracked_submit(), 2);
    let submit = editor.submit("café");
    assert_eq!(editor.caret(), 0);

    editor.refuse(submit);
    let (_, output) = editor.show(vec![]);
    assert!(
        output
            .shapes
            .iter()
            .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == "café"))
    );
    output.drop_without_applying_deltas();
    assert_eq!(editor.caret(), 4);
    assert_eq!(
        values(&editor.tick(vec![Event::Text("!".into())]), "set"),
        [json!("café!")]
    );
}

#[test]
fn editor_restores_a_delayed_refusal_before_later_keys() {
    let mut editor = Editor::new("first", tracked_submit(), 5);
    let submit = editor.submit("first");
    let edits = editor.tick(vec![Event::Text(" and".into())]);
    assert_eq!(values(&edits, "set"), [json!(" and")]);
    for _ in 0..30 {
        let (_, output) = editor.show(vec![]);
        assert!(
            output
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == " and"))
        );
        output.drop_without_applying_deltas();
    }

    editor.refuse(submit);
    assert_eq!(
        values(&editor.tick(vec![Event::Text(" last".into())]), "set"),
        [json!("first and last")]
    );
    assert_eq!(editor.caret(), 14);
    assert_eq!(
        values(&editor.tick(vec![Event::Text("!".into())]), "set"),
        [json!("first and last!")]
    );
}

#[test]
fn editor_typing_back_to_the_stale_owner_keeps_later_edits() {
    let mut editor = Editor::new("", json!({"rows":2}), 0);
    editor.tick(vec![Event::Text("a".into())]);
    editor.tick(tap("Backspace", Modifiers::NONE));
    editor.tick(vec![]);
    editor.owner = "a".into();
    let intents = editor.tick(vec![Event::Text("b".into())]);
    assert_eq!(values(&intents, "set"), [json!("b")]);
    assert_eq!(editor.caret(), 1);
}

fn lines(count: usize) -> String {
    (1..=count)
        .map(|n| format!("Line {n}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn editor_grows_to_eight_rows_scrolls_to_the_caret_and_shrinks() {
    let properties = json!({"rows":2,"max_rows":8,"plain":true,"placeholder":"Write a draft"});
    let mut editor = Editor::new("", properties, 0);
    let two_rows = editor.widgets.geometry["draft"].height();
    let text = lines(30);
    let intents = editor.tick(vec![Event::Paste(text.clone())]);
    assert_eq!(values(&intents, "set"), [json!(text)]);
    assert_eq!(editor.caret(), text.chars().count());
    let (_, output) = editor.show(vec![]);
    assert!(editor.widgets.geometry["draft"].height() > two_rows + 40.0);
    let drawn = output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.job.text == text => Some((t, s.clip_rect)),
            _ => None,
        })
        .expect("pasted text is painted");
    let on_screen = |index| {
        let caret = drawn
            .0
            .galley
            .pos_from_cursor(egui::text::CCursor::new(index));
        drawn
            .1
            .expand(1.0)
            .contains(caret.center() + drawn.0.pos.to_vec2())
    };
    let line_starts = std::iter::once(0).chain(
        text.chars()
            .enumerate()
            .filter_map(|(index, c)| (c == '\n').then_some(index + 1)),
    );
    assert_eq!(line_starts.filter(|index| on_screen(*index)).count(), 8);
    let caret = output
        .platform_output
        .ime
        .expect("focused editor caret")
        .cursor_rect;
    assert!(
        drawn.1.expand(1.0).contains(caret.center()),
        "caret {caret:?} is outside text clip {:?}; text starts at {:?}, editor bounds {:?}",
        drawn.1,
        drawn.0.pos,
        editor.widgets.geometry["draft"]
    );
    assert!(
        drawn.0.pos.y < drawn.1.top(),
        "the first lines must scroll out of view"
    );
    output.drop_without_applying_deltas();
    editor.owner = text;
    editor.tick(vec![]);
    editor.owner.clear();
    editor.tick(vec![]);
    assert!((editor.widgets.geometry["draft"].height() - two_rows).abs() <= 1.0);
    assert_eq!(editor.caret(), 0);
}

#[test]
fn block_list_follows_only_at_the_end_as_the_editor_grows() {
    let source = r#"---
scene: 1
name: resizable-editor
citizen: test
---
```mix
{root:{widget:"dock",children:["draft","blocks"],placements:{
    draft:{edge:"bottom",size:"content",measure:true,separator:false},
    blocks:{edge:"fill"}}},
 draft:{widget:"control",definition:{id:"draft",kind:"editor",label:"Draft",initial:"",properties:{rows:2,max_rows:8,plain:true}},on_intent:"edited"},
 blocks:{widget:"control",definition:'= $model.blocks'}}
```
"#;
    let model = json!({"blocks":{"id":"blocks","kind":"block-list","label":"Rows",
        "initial":(0..100).map(|i| json!({"id":i.to_string(),"kind":"text","text":i.to_string()})).collect::<Vec<_>>(),
        "properties":{"anchor":true,"stick_to_bottom":true}}});
    for scrolled_up in [false, true] {
        let ctx = Context::default();
        let mut view = SceneView::with_model(source, model.clone()).unwrap();
        let mut frame = 0;
        let mut tick = |view: &mut SceneView, events| {
            frame += 1;
            ctx.run_ui(input(events, frame), |ui| {
                view.show(ui);
            })
            .drop_without_applying_deltas();
        };
        tick(&mut view, vec![]);
        view.request_focus("draft").unwrap();
        for _ in 0..4 {
            tick(&mut view, vec![]);
        }
        if scrolled_up {
            let point = view.geometry["blocks"].center();
            tick(
                &mut view,
                vec![
                    Event::PointerMoved(point),
                    Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: vec2(0.0, 470.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
            for _ in 0..40 {
                tick(&mut view, vec![]);
            }
        }
        let bounds = view.geometry["blocks"];
        let id = (0..100)
            .map(|i| format!("blocks.{i}"))
            .find(|id| view.geometry[id].intersects(bounds))
            .unwrap();
        let first_y = view.geometry[&id].top();
        let footer_height = view.geometry["draft"].height();
        if scrolled_up {
            assert!(view.geometry["blocks.99"].bottom() > bounds.bottom() + 100.0);
        }
        tick(&mut view, vec![Event::Paste(lines(30))]);
        tick(&mut view, vec![]);
        assert!(view.geometry["draft"].height() > footer_height + 40.0);
        assert!(view.geometry["blocks"].height() < bounds.height() - 40.0);
        if scrolled_up {
            assert!((view.geometry[&id].top() - first_y).abs() <= 1.0);
        } else {
            assert!(
                (view.geometry["blocks.99"].bottom() - view.geometry["blocks"].bottom()).abs()
                    <= 1.0
            );
        }
    }
}

#[test]
fn editor_refuses_invalid_chords_and_row_limits() {
    for (properties, message) in [
        (json!({"submit_chord":"Enter"}), "Shift+Enter or Ctrl+Enter"),
        (json!({"rows":3,"max_rows":2}), "max_rows"),
        (json!({"rows":2,"max_rows":8.5}), "max_rows"),
        (json!({"rows":2,"max_rows":101}), "max_rows"),
        (json!({"rows":2,"max_rows":"8"}), "max_rows"),
    ] {
        let widget = Widget::new("draft", "editor", "", json!("")).with_properties(properties);
        assert!(widget.validate(&json!("")).unwrap_err().contains(message));
    }
}
