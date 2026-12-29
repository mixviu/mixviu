// SPDX-License-Identifier: MIT OR Apache-2.0
//! Drive the native boundary, before Drive injects any supplied events.
use super::super::{Bundle, Host, create};
use crate::terminal::{
    clipboard::Clipboard,
    selection_worker::{Answer, ReadError, Request},
};
use egui::{Context, Event, Id, Key, Modifiers, RawInput};
use smithay_client_toolkit::reexports::calloop::channel;
use std::sync::{Arc, mpsc};

struct Window {
    host: Host,
    ctx: Context,
    requests: channel::Channel<Request>,
    answers: mpsc::Sender<Answer>,
    fields: [String; 2],
}

fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        modifiers,
        pressed: true,
        repeat: false,
    }
}

fn paste() -> Event {
    key(Key::V, Modifiers::COMMAND)
}

impl Window {
    fn new() -> Self {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/calc");
        let mut host = create(Bundle::load(&root, &[]).unwrap(), Arc::new(|| {}));
        let (worker, requests) = channel::channel();
        let answers;
        (host.selection, answers) = Clipboard::with_worker(worker);
        let mut window = Self {
            host,
            ctx: Context::default(),
            requests,
            answers,
            fields: Default::default(),
        };
        window.frame(vec![]);
        window.focus(0);
        window.frame(vec![]);
        window
    }

    fn focus(&self, field: usize) {
        self.ctx.memory_mut(|m| m.request_focus(Id::unique(field)));
    }

    fn frame(&mut self, events: Vec<Event>) {
        let mut input = RawInput {
            events,
            ..Default::default()
        };
        eframe::App::raw_input_hook(&mut self.host, &self.ctx, &mut input);
        self.ctx.run_ui(input, |ui| {
            for (i, field) in self.fields.iter_mut().enumerate() {
                ui.add(egui::TextEdit::singleline(field).id(Id::unique(i)));
            }
        }).drop_without_applying_deltas();
    }

    fn read(&self) -> u64 {
        let Ok(Request::Read { id, primary: false, .. }) = self.requests.try_recv() else {
            panic!("paste did not submit a non-blocking clipboard read");
        };
        id
    }

    fn answer(&self, id: u64, result: Result<&str, ReadError>) {
        self.answers.send(Answer { id, result: result.map(Into::into) }).unwrap();
    }
}

#[test]
fn silent_owner_drops_repeat_and_recovers() {
    let mut w = Window::new();
    w.frame(vec![paste()]);
    let id = w.read();
    for _ in 0..8 {
        w.frame(vec![paste()]);
        assert_eq!(w.fields, ["", ""]);
        assert!(w.requests.try_recv().is_err());
    }
    w.answer(id, Err(ReadError::TimedOut));
    w.frame(vec![]);
    assert_eq!(w.fields, ["", ""]);
    assert!(w.requests.try_recv().is_err());
    w.frame(vec![paste()]);
    w.answer(w.read(), Ok("live"));
    w.frame(vec![]);
    assert_eq!(w.fields, ["live", ""]);
}

#[test]
fn late_answer_cannot_follow_focus() {
    let mut w = Window::new();
    w.frame(vec![paste()]);
    let id = w.read();
    w.focus(1);
    w.answer(id, Ok("private"));
    w.frame(vec![]);
    assert_eq!(w.fields, ["", ""]);
}

#[test]
fn late_answer_cannot_follow_window() {
    let mut w = Window::new();
    w.frame(vec![paste()]);
    let id = w.read();
    w.frame(vec![Event::WindowFocused(false)]);
    w.answer(id, Ok("private"));
    w.frame(vec![Event::WindowFocused(true)]);
    assert_eq!(w.fields, ["", ""]);
}

#[test]
fn paste_before_typing_even_in_one_batch() {
    let mut w = Window::new();
    w.frame(vec![paste(), Event::Text("a".into())]);
    w.frame(vec![Event::Text("b".into())]);
    assert_eq!(w.fields[0], "");
    w.answer(w.read(), Ok("first"));
    w.frame(vec![Event::Text("c".into())]);
    assert_eq!(w.fields[0], "firstabc");
}

#[test]
fn timeout_releases_typing() {
    let mut w = Window::new();
    w.frame(vec![paste(), Event::Text("kept".into())]);
    assert_eq!(w.fields[0], "");
    w.answer(w.read(), Err(ReadError::TimedOut));
    w.frame(vec![]);
    assert_eq!(w.fields[0], "kept");
}

#[test]
fn live_answers_in_order_even_when_second_key_arrives_with_first_answer() {
    let mut w = Window::new();
    w.frame(vec![key(Key::Insert, Modifiers::SHIFT)]);
    w.answer(w.read(), Ok("one"));
    w.frame(vec![key(Key::Paste, Modifiers::NONE)]);
    w.answer(w.read(), Ok("two"));
    w.frame(vec![]);
    assert_eq!(w.fields, ["onetwo", ""]);
}
