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
        let input = RawInput {
            focused: !events.contains(&Event::WindowFocused(false)),
            events,
            ..Default::default()
        };
        self.frame_input(input);
    }

    fn frame_input(&mut self, mut input: RawInput) {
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
        let (tx, rx) = mpsc::channel();
        let mut state = State(Reads::new(tx, Arc::new(|| {})));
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
        let reply = rx.try_recv().unwrap();
        if image && let Ok(event) = &reply.result {
            assert!(
                matches!(event, Event::PasteImage(_)),
                "worker must decode the image"
            );
        }
        answers.send(reply).unwrap();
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

fn release(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn blur_replays_typing_before_clearing_keys() {
    let mut w = Window::new();
    w.frame(vec![paste(), Event::Text("ab".into())]);
    let id = w.read();
    w.frame(vec![
        Event::Text("c".into()),
        key(Key::K, Modifiers::NONE),
        Event::ModifiersChanged(Modifiers::CTRL),
    ]);
    w.frame(vec![Event::WindowFocused(false)]);
    assert_eq!(w.fields, ["abc", ""]);
    assert!(
        w.ctx
            .input(|i| !i.key_down(Key::K) && i.modifiers.is_none())
    );
    w.answer(id, Ok("late"));
    w.frame(vec![Event::WindowFocused(true)]);
    assert_eq!(w.fields, ["abc", ""]);
}

#[test]
fn programmatic_focus_change_keeps_typing_and_key_release_with_original_field() {
    let mut w = Window::new();
    w.frame(vec![
        key(Key::K, Modifiers::NONE),
        Event::ModifiersChanged(Modifiers::CTRL),
    ]);
    w.frame(vec![
        paste(),
        release(Key::K),
        Event::ModifiersChanged(Modifiers::NONE),
        Event::Text("abc".into()),
    ]);
    let id = w.read();
    w.focus(1);
    w.frame(vec![Event::Text("d".into())]);
    w.answer(id, Ok("late"));
    w.frame(vec![]);
    assert_eq!(w.fields, ["abc", "d"]);
    assert!(
        w.ctx
            .input(|i| !i.key_down(Key::K) && i.modifiers.is_none())
    );
}

fn press(pos: egui::Pos2, button: egui::PointerButton) -> Event {
    Event::PointerButton {
        pos,
        button,
        pressed: true,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn typing_precedes_click_tab_or_escape() {
    for key_event in [None, Some(Key::Tab), Some(Key::Escape)] {
        let mut w = Window::new();
        let pos = w
            .ctx
            .read_response(Id::unique(1usize))
            .unwrap()
            .rect
            .center();
        let mut events = vec![paste(), Event::Text("x".into())];
        if let Some(k) = key_event {
            events.push(key(k, Modifiers::NONE));
        } else {
            events.extend([
                Event::PointerMoved(pos),
                press(pos, egui::PointerButton::Primary),
            ]);
        }
        w.frame(events);
        w.answer(w.read(), Ok("late"));
        w.frame(vec![]);
        assert_eq!(w.fields, ["x", ""], "{key_event:?}");
    }
}

#[test]
fn middle_click_matches_immediate_primary_in_either_field() {
    for target in [1usize, 0] {
        let mut w = Window::new();
        let mut baseline = Window::new();
        let pos = w
            .ctx
            .read_response(Id::unique(target))
            .unwrap()
            .rect
            .center();
        let click = vec![
            Event::PointerMoved(pos),
            press(pos, egui::PointerButton::Middle),
        ];
        // Main's egui-winit supplies the press and text in the same batch.
        baseline
            .ctx
            .run_ui(
                RawInput {
                    events: [
                        click.clone(),
                        vec![Event::MiddleClickPaste {
                            pos,
                            text: "primary".into(),
                        }],
                    ]
                    .concat(),
                    ..Default::default()
                },
                |ui| {
                    for (i, field) in baseline.fields.iter_mut().enumerate() {
                        ui.add(egui::TextEdit::singleline(field).id(Id::unique(i)));
                    }
                },
            )
            .drop_without_applying_deltas();
        assert_eq!(baseline.fields[target], "primary");
        w.frame(click);
        let Ok(Request::Read {
            id,
            primary: true,
            images: false,
        }) = w.requests.try_recv()
        else {
            panic!("no primary read")
        };
        w.answer(id, Ok("primary"));
        w.frame(vec![]);
        assert_eq!(w.fields, baseline.fields, "target {target}");
    }
}

#[test]
fn no_focus_shortcut_needs_no_owner() {
    let mut w = Window::new();
    w.ctx.memory_mut(|m| m.surrender_focus(Id::unique(0usize)));
    let keys = vec![paste(), key(Key::S, Modifiers::COMMAND)];
    w.frame(keys.clone());
    assert!(w.requests.try_recv().is_err());
    assert_eq!(w.ctx.input(|i| i.events.clone()), keys);
}

#[test]
fn dead_worker_releases_text_and_platform_requests() {
    let mut w = Window::new();
    w.frame(vec![paste(), Event::Text("typed".into())]);
    w.read();
    let (tx, _) = mpsc::channel();
    drop(std::mem::replace(&mut w.answers, tx));
    w.frame(vec![]);
    assert_eq!(w.fields[0], "typed");
    let (worker, _requests) = channel::channel();
    let (mut clipboard, answers) = Clipboard::with_worker(worker);
    clipboard.read(42, false);
    drop(answers);
    assert!(matches!(
        clipboard.take(&w.ctx).as_slice(),
        [(42, Err(ReadError::Failed(_)))]
    ));
}

#[test]
fn deadline_frees_silent_read_and_ignores_its_late_reply() {
    use std::time::Duration;
    let timeout = crate::terminal::selection_worker::READ_TIMEOUT;
    assert_eq!(timeout, Duration::from_secs(5));
    let mut w = Window::new();
    let (tx, rx) = mpsc::channel();
    w.ctx.set_repaint_observer(move |info| {
        if info.delay > timeout && info.delay < timeout + Duration::from_secs(1) {
            tx.send(()).unwrap();
        }
    });
    w.frame(vec![paste(), Event::Text("typed".into())]);
    let first = w.read();
    assert!(rx.try_recv().is_ok(), "missing window deadline");
    let (worker, _requests) = channel::channel();
    let (mut platform, _answers) = Clipboard::with_worker(worker);
    let ctx = Context::default();
    platform.read(1, false);
    std::thread::sleep(timeout + Duration::from_secs(1));
    assert_eq!(platform.take(&ctx), vec![(1, Err(ReadError::TimedOut))]);
    w.frame(vec![paste()]);
    let second = w.read();
    w.answer(first, Ok("late"));
    w.answer(second, Ok("live"));
    w.frame(vec![]);
    assert_eq!(w.fields[0], "typedlive");
}

#[test]
fn unanswered_child_repaint_cannot_block_root() {
    let mut w = Window::new();
    let child = egui::ViewportId::from_hash_of("child");
    let mut raw = RawInput {
        viewport_id: child,
        events: vec![key(Key::Paste, Modifiers::NONE)],
        ..Default::default()
    };
    raw.viewports.insert(child, Default::default());
    eframe::App::raw_input_hook(&mut w.host, &w.ctx, &mut raw);
    w.answer(w.read(), Ok("child"));
    raw.viewport_id = egui::ViewportId::ROOT;
    raw.viewports.get_mut(&child).unwrap().minimized = Some(true);
    raw.events = vec![key(Key::Paste, Modifiers::NONE)];
    eframe::App::raw_input_hook(&mut w.host, &w.ctx, &mut raw);
    assert!(raw.events.is_empty());
    w.answer(w.read(), Ok("root"));
    // The minimised child stays registered but never gets another pass.
    w.frame_input(raw);
    assert_eq!(w.fields[0], "root");
}
