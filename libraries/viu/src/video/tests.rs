// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

pub(super) fn picture(ms: i64, pixel: u8) -> Frame {
    Frame {
        width: 2,
        height: 2,
        timestamp_ns: ms * 1_000_000,
        planes: [vec![pixel; 4], vec![128], vec![128]],
        primaries: 1,
        transfer: 1,
        matrix: 1,
        full_range: false,
    }
}

#[test]
fn colour_defaults_and_refusals() {
    let mut frame = picture(0, 16);
    frame.matrix = 2;
    frame.height = 719;
    assert_eq!(gpu::coefficients(&frame), Ok((0.299, 0.114)));
    frame.height = 720;
    assert_eq!(gpu::coefficients(&frame), Ok((0.2126, 0.0722)));
    frame.matrix = 10;
    assert_eq!(gpu::coefficients(&frame), Ok((0.2627, 0.0593)));
    for (matrix, transfer, property) in [(8, 1, "YCgCo"), (1, 16, "PQ"), (1, 18, "HLG")] {
        frame.matrix = matrix;
        frame.transfer = transfer;
        assert!(gpu::coefficients(&frame).unwrap_err().contains(property));
    }
}

#[test]
fn texture_refusal_stops_decoder_and_preserves_reason() {
    let ctx = egui::Context::default();
    let player = Player {
        path: "test.webm".into(),
        source: Arc::default(),
        ctx: ctx.clone(),
    };
    let stream = &player.source.stream;
    let mut frame = picture(0, 16);
    frame.width = usize::MAX;
    stream.state.lock().unwrap().current = Some(Arc::new(frame));
    let mut output = ctx.run_ui(Default::default(), |ui| {
        let error = player.paint(ui, ui.max_rect(), Fit::Tile, 1.0).unwrap_err();
        assert!(error.contains("texture size"));
    });
    output.textures_delta.clear();
    assert!(stream.ready(Duration::ZERO).is_err());
    stream.fail("stopped".into());
    let s = stream.state.lock().unwrap();
    assert!(s.current.is_none() && s.error.as_ref().unwrap().contains("texture size"));
}

#[test]
fn missing_format_fails_the_stream_for_next_paint() {
    let source = Source::default();
    source.stream.state.lock().unwrap().current = Some(Arc::new(picture(0, 16)));
    assert!(source.surface_format(&Default::default()).is_none());
    let s = source.stream.state.lock().unwrap();
    assert!(s.current.is_none());
    assert!(s.error.as_ref().unwrap().contains("surface format"));
}

#[test]
fn stall_resets_clock_at_newest_due_picture() {
    let stream = Stream::default();
    let mut time = Timeline::default();
    for ms in [0, 40, 80] {
        time.picture(&stream, picture(ms, ms as u8)).unwrap();
    }
    let mut s = stream.state.lock().unwrap();
    let epoch = Instant::now();
    s.epoch = Some(epoch);
    assert!(s.advance(Duration::from_millis(500)));
    assert_eq!(s.current.as_ref().unwrap().planes[0][0], 80);
    assert_eq!(s.epoch, Some(epoch + Duration::from_millis(420)));
}

#[test]
fn second_timestamp_must_not_precede_first() {
    let stream = Stream::default();
    let mut time = Timeline::default();
    time.picture(&stream, picture(10, 16)).unwrap();
    assert!(time.picture(&stream, picture(9, 16)).is_err());
}

#[test]
fn decoder_panic_releases_presenter_and_restores_poster() {
    let stream = Arc::new(Stream::default());
    stream.state.lock().unwrap().current = Some(Arc::new(picture(0, 16)));
    let clock = stream.clone();
    let presenter = thread::spawn(move || clock.present());
    let worker = stream.clone();
    let result = thread::spawn(move || {
        worker.run_decoder("test.webm", |_, _| panic!("bad packet"));
    })
    .join();
    let mut s = stream.state.lock().unwrap();
    let error = s.error.clone();
    let cleared = s.current.is_none();
    // Release the clock even if the failure path is broken.
    if error.is_none() {
        s.cancelled = true;
        stream.event.notify_all();
    }
    drop(s);
    presenter.join().unwrap();
    assert!(error.unwrap_or_default().contains("Showing poster"));
    assert!(cleared && result.is_ok());
}

#[test]
fn repeated_planes_leave_one_upload_and_late_pictures_coalesce() {
    let stream = Stream::default();
    let mut time = Timeline::default();
    for ms in [10, 20, 60] {
        time.picture(&stream, picture(ms, 16)).unwrap();
    }
    assert_eq!(stream.state.lock().unwrap().queue.len(), 1);
    time.picture(&stream, picture(70, 17)).unwrap();
    time.picture(&stream, picture(90, 18)).unwrap();
    let mut s = stream.state.lock().unwrap();
    assert!(s.advance(Duration::from_millis(80)));
    assert_eq!(s.current.as_ref().unwrap().planes[0][0], 18);
    assert!(!s.advance(Duration::from_secs(1)));
}

#[test]
fn vfr_rewind_holds_last_until_prerolled_first_is_due() {
    let stream = Stream::default();
    let mut time = Timeline::default();
    for ms in [10, 20, 60] {
        time.picture(&stream, picture(ms, ms as u8)).unwrap();
    }
    time.rewind(None, Duration::ZERO).unwrap();
    time.picture(&stream, picture(10, 10)).unwrap();
    let mut s = stream.state.lock().unwrap();
    assert!(s.advance(Duration::from_millis(89)));
    assert_eq!(s.current.as_ref().unwrap().planes[0][0], 60);
    assert!(s.advance(Duration::from_millis(90)));
    assert_eq!(s.current.as_ref().unwrap().planes[0][0], 10);
}

#[test]
fn only_last_output_pauses_decode_and_clock_until_visibility_edge() {
    let ctx = egui::Context::default();
    let other = egui::Context::default();
    let stream = Arc::new(Stream::default());
    let epoch = Instant::now();
    stream.state.lock().unwrap().epoch = Some(epoch);
    for output in [&ctx, &other] {
        output.data_mut(|data| {
            data.get_temp_mut_or_default::<Output>(key())
                .streams
                .push(Arc::downgrade(&stream));
        });
        stream
            .state
            .lock()
            .unwrap()
            .outputs
            .push((output.clone(), true));
        visibility(output, true);
    }
    visibility(&ctx, false);
    assert!(stream.state.lock().unwrap().paused.is_none());
    visibility(&other, false);
    let paused = stream.state.lock().unwrap().paused.unwrap();
    let worker = stream.clone();
    let job = thread::spawn(move || Timeline::default().picture(&worker, picture(0, 16)));
    thread::sleep(Duration::from_millis(20));
    assert!(!job.is_finished());
    assert!(stream.state.lock().unwrap().queue.is_empty());
    for _ in 0..3 {
        ctx.run_ui(Default::default(), |_| {})
            .textures_delta
            .clear();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    ctx.set_request_repaint_callback(move |_| {
        let _ = tx.send(());
    });
    let before = Instant::now();
    visibility(&ctx, true);
    assert!(rx.try_recv().is_ok());
    job.join().unwrap().unwrap();
    let s = stream.state.lock().unwrap();
    assert!(s.epoch.unwrap() >= epoch + (before - paused));
    assert_eq!(s.queue.len(), 1);
    assert_eq!(s.visible(), [ctx]);
}

#[test]
fn empty_or_truncated_webm_returns_to_poster() {
    for bytes in [b"".as_slice(), b"\x1a\x45\xdf\xa3\xff"] {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), bytes).unwrap();
        let ctx = egui::Context::default();
        let player = Player::new(file.path().to_str().unwrap(), &ctx);
        let stream = &player.source.stream;
        let s = stream.state.lock().unwrap();
        let (s, _) = stream
            .event
            .wait_timeout_while(s, Duration::from_secs(2), |s| s.error.is_none())
            .unwrap();
        assert!(s.error.as_ref().unwrap().contains("Showing poster"));
        assert!(s.current.is_none());
    }
}
