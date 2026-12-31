use egui::{Key, Rect, Vec2, accesskit::Role};
use egui_kittest::{Harness, kittest::Queryable};
use files::chooser::{Choice, Mode, OptionLabel, Request};
use std::time::{Duration, Instant};
use toolkit::file_chooser::{FileChooser, Outcome};

fn chooser(
    size: Vec2,
    choices: usize,
    dir: &tempfile::TempDir,
) -> Harness<'static, (FileChooser, Option<Outcome>)> {
    std::fs::create_dir_all(dir.path().join("Reports")).unwrap();
    let request = Request {
        mode: Mode::Open,
        title: "Choose a folder".into(),
        accept_label: "Open".into(),
        multiple: false,
        directory: true,
        filters: vec![],
        filter_menu: false,
        current_filter: None,
        choices: (0..choices)
            .map(|i| Choice {
                id: format!("choice-{i}"),
                label: format!("Choice {i}"),
                options: vec![
                    OptionLabel {
                        id: "yes".into(),
                        label: "Yes".into(),
                    },
                    OptionLabel {
                        id: "no".into(),
                        label: "No".into(),
                    },
                ],
                default: "yes".into(),
            })
            .collect(),
        current_folder: Some(dir.path().as_os_str().as_encoded_bytes().to_vec()),
        current_name: None,
        current_file: None,
        files: vec![],
        parent_window: String::new(),
        correlation: None,
        on_behalf_of: None,
    };
    let mut h = Harness::builder()
        .with_size(size)
        .with_context_setup(|ctx| {
            viu::appearance::install_theme(ctx, &toolkit::Theme::embedded()).unwrap();
        })
        .build_ui_state(
            |ui, (chooser, outcome)| {
                if outcome.is_none() {
                    *outcome = chooser.show(ui.ctx());
                }
            },
            (FileChooser::from_request(request), None::<Outcome>),
        );
    wait_for(&mut h, |h| h.query_by_label("Reports").is_some());
    h.run_steps(6);
    assert!(h.ctx.global_style().spacing.scroll.allocated_width() > 0.0);
    h
}

fn wait_for<S>(h: &mut Harness<'_, S>, ready: impl Fn(&Harness<'_, S>) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(h) {
        assert!(Instant::now() < deadline, "chooser worker timed out");
        std::thread::sleep(Duration::from_millis(10));
        h.run();
    }
}

fn check_footer(size: Vec2) {
    let dir = tempfile::tempdir().unwrap();
    for (label, outcome) in [
        (
            "Open",
            Outcome::Picked(vec![dir.path().canonicalize().unwrap()]),
        ),
        ("Cancel", Outcome::Cancelled),
    ] {
        let mut h = chooser(size, 16, &dir);
        for button in ["Open", "Cancel"] {
            let rect = h.get_by_label(button).rect();
            assert!(
                h.ctx.content_rect().contains_rect(rect),
                "{size:?}: {button} {rect:?}"
            );
        }
        let row = h.get_by_label("Reports").rect();
        let footer = h.get_by_label("Open").rect();
        let tracks: Vec<_> = h
            .query_all_by_role(Role::ScrollBar)
            .map(|bar| bar.rect())
            .collect();
        assert!(
            tracks.iter().any(|track| {
                track.height() > track.width()
                    && track.top() >= row.bottom()
                    && track.bottom() <= footer.top()
            }),
            "{size:?}: expected a vertical choices scrollbar between {row:?} and {footer:?}, got {tracks:?}"
        );
        let at = h.get_by_label(label).rect().center();
        h.hover_at(at);
        h.drag_at(at);
        h.drop_at(at);
        h.run();
        wait_for(&mut h, |h| h.state().1.is_some());
        assert_eq!(h.state().1, Some(outcome), "{size:?}, {label}");
    }
}

#[test]
fn many_choices_keep_both_buttons_clickable_at_the_compact_threshold() {
    check_footer(egui::vec2(1280.0, 480.0));
}

#[test]
fn many_choices_keep_both_buttons_clickable_below_the_compact_threshold() {
    check_footer(egui::vec2(1280.0, 479.0));
}

#[test]
fn many_choices_keep_both_buttons_clickable_above_the_compact_threshold() {
    check_footer(egui::vec2(1280.0, 481.0));
}

#[test]
fn many_choices_keep_both_buttons_clickable_at_the_minimum_window_size() {
    check_footer(Vec2::from(toolkit::window::MIN_SIZE));
}

#[test]
fn choices_that_fit_keep_their_geometry() {
    let dir = tempfile::tempdir().unwrap();
    let bounds = |rect: Rect| {
        [rect.left(), rect.top(), rect.right(), rect.bottom()].map(|point| {
            // The main-branch readback reports tenths of a point.
            (point * 10.0).round() / 10.0
        })
    };
    for choices in [0, 2] {
        let h = chooser(egui::vec2(900.0, 700.0), choices, &dir);
        let mut actual: Vec<_> = ["Reports", "Open", "Cancel"]
            .into_iter()
            .map(|label| bounds(h.get_by_label(label).rect()))
            .collect();
        actual.extend((0..choices).map(|i| {
            bounds(
                h.get_by_role_and_label(Role::ComboBox, &format!("Choice {i}"))
                    .rect(),
            )
        }));
        // The 70% body starts at y=102. Path and navigation each
        // take 32 + 4, followed by a 30 px list row. The 32 px footer
        // starts one region gap (12) below the 490 px body.
        let mut expected = vec![
            [135.0, 174.0, 765.0, 204.0],
            [681.0, 604.0, 765.0, 636.0],
            [591.0, 604.0, 675.0, 636.0],
        ];
        if choices == 2 {
            // Reserve 1.5 controls per choice, then the 4 px list gap.
            expected.extend([[193.8, 500.0, 313.8, 524.0], [191.1, 528.0, 311.1, 552.0]]);
        }
        assert_eq!(actual, expected, "{choices} choices");
    }
}

#[test]
fn tab_reveals_the_last_choice() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = chooser(egui::vec2(1280.0, 480.0), 16, &dir);
    let list = h.get_by_label("Reports").rect();
    let footer = h.get_by_label("Open").rect();
    let last_before = h.get_by_role_and_label(Role::ComboBox, "Choice 15").rect();
    for i in 0..16 {
        let label = format!("Choice {i}");
        for _ in 0..12 {
            if h.get_by_role_and_label(Role::ComboBox, &label).is_focused() {
                break;
            }
            h.key_press(Key::Tab);
            h.run();
        }
        assert!(
            h.get_by_role_and_label(Role::ComboBox, &label).is_focused(),
            "{label}"
        );
    }
    h.run_steps(30);
    let last = h.get_by_role_and_label(Role::ComboBox, "Choice 15").rect();
    assert!(h.ctx.content_rect().contains_rect(last), "{last:?}");
    assert!(last.top() < last_before.top());
    let options = h.get_by_role(Role::ScrollBar).rect();
    assert!(list.bottom() <= options.top() && options.bottom() <= footer.top());
    assert!(options.y_range().contains(last.top()) && options.y_range().contains(last.bottom()));
    assert_eq!(h.get_by_label("Reports").rect(), list);
    assert_eq!(h.get_by_label("Open").rect(), footer);
}
