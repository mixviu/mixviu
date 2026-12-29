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
    image: Option<Arc<egui::ColorImage>>,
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
            image: None,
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
        for event in &input.events {
            if let Event::PasteImage(image) = event {
                self.image = Some(image.clone());
            }
        }
        self.ctx
            .run_ui(input, |ui| {
                for (i, field) in self.fields.iter_mut().enumerate() {
                    ui.add(egui::TextEdit::singleline(field).id(Id::unique(i)));
                }
            })
            .drop_without_applying_deltas();
    }

    fn read(&self) -> u64 {
        let Ok(Request::Read {
            id, primary: false, ..
        }) = self.requests.try_recv()
        else {
            panic!("paste did not submit a non-blocking clipboard read");
        };
        id
    }

    fn answer(&self, id: u64, result: Result<&str, ReadError>) {
        self.answers
            .send(Answer {
                id,
                result: result.map(|s| Event::Paste(s.into())),
            })
            .unwrap();
    }
}

// Run the same non-blocking pipe and timer as a Wayland offer. Keeping
// the peer open with no bytes models a stopped clipboard owner.
fn transfer(w: &mut Window, mime: &str, data: Option<&[u8]>) {
    use crate::terminal::selection_worker::{HasReads, Reads, paste_type};
    use smithay_client_toolkit::{data_device_manager::ReadPipe, reexports::calloop::EventLoop};
    use std::{io::Write, os::fd::OwnedFd, os::unix::net::UnixStream, time::Duration};

    struct State(Reads);
    impl HasReads for State {
        fn reads(&mut self) -> &mut Reads {
            &mut self.0
        }
    }
    w.frame(vec![paste()]);
    let Ok(Request::Read {
        id,
        images,
        primary: false,
    }) = w.requests.try_recv()
    else {
        panic!("no read");
    };
    let (_, image) = paste_type(&[mime.to_owned()], images).expect("offer refused");
    let (read, write) = UnixStream::pair().unwrap();
    let mut owner = Some(write);
    if let Some(bytes) = data {
        owner.take().unwrap().write_all(bytes).unwrap();
    }
    let answers = w.answers.clone();
    let (started, ready) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut events = EventLoop::<State>::try_new().unwrap();
        let mut state = State(Reads::new(answers, Arc::new(|| {})));
        Reads::start(
            &events.handle(),
            &mut state,
            id,
            ReadPipe::from(OwnedFd::from(read)),
            Duration::from_millis(150),
            image,
        );
        assert!(state.0.busy());
        started.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while state.0.busy() {
            assert!(std::time::Instant::now() < deadline, "read never timed out");
            events
                .dispatch(Some(Duration::from_secs(1)), &mut state)
                .unwrap();
        }
    });
    ready.recv_timeout(Duration::from_secs(3)).unwrap();
    if data.is_none() {
        for _ in 0..5 {
            w.frame(vec![]);
            assert_eq!(w.fields, ["", ""]);
            assert!(w.image.is_none());
        }
    }
    worker.join().unwrap();
    drop(owner);
    w.frame(vec![]);
}

#[test]
fn silent_image_owner_keeps_frames_running_and_next_png_arrives() {
    let mut w = Window::new();
    transfer(&mut w, "image/png", None);
    assert!(w.image.is_none());
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(2, 1)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    transfer(&mut w, "image/png", Some(bytes.get_ref()));
    assert_eq!(w.image.unwrap().size, [2, 1]);
}

#[test]
fn silent_text_pipe_times_out_then_live_text_arrives() {
    let mut w = Window::new();
    transfer(&mut w, "text/plain", None);
    assert_eq!(w.fields, ["", ""]);
    transfer(&mut w, "text/plain", Some(b"live"));
    assert_eq!(w.fields, ["live", ""]);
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
    w.frame(vec![
        paste(),
        key(Key::A, Modifiers::NONE),
        Event::Text("a".into()),
    ]);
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
